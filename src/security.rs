//! Loopback-only console, per-launch API token and per-installation extension pairing.
use axum::{
    extract::{Request, State, ws::{Message, WebSocket}},
    http::{HeaderMap, Method, StatusCode},
    middleware::Next,
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{fs, io, path::Path, sync::Arc, time::Duration};

fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(STANDARD.encode(bytes))
}

pub struct LocalAccess {
    pub port: u16,
    pub token: String,
    pub pairing: String,
}

impl LocalAccess {
    pub fn new(dir: &Path) -> io::Result<Self> {
        let port = match std::env::var("JOBDELIVER_PORT") {
            Ok(s) => s.parse::<u16>().ok().filter(|&p|p>1024)
                .ok_or_else(||io::Error::other("Invalid JOBDELIVER_PORT"))?,
            Err(_) => 8776,
        };
        let path = dir.join(".jobdeliver-key");
        let pairing = match fs::read_to_string(&path) {
            Ok(s) if STANDARD.decode(&s).is_ok_and(|k| k.len()==32) => s,
            Ok(_) => return Err(io::Error::other("Invalid pairing file")),
            Err(e) if e.kind()==io::ErrorKind::NotFound => {
                use std::io::Write;
                let key = random_token()?;
                fs::File::create_new(&path)?.write_all(key.as_bytes())?;
                key
            }
            Err(e) => return Err(e),
        };
        Ok(Self{port,token:random_token()?,pairing})
    }

    pub fn allow_extension(&self, h:&HeaderMap) -> bool {
        h.get("host").is_some_and(|x|x==format!("127.0.0.1:{}",self.port-1).as_str())
            && h.get("origin").and_then(|v|v.to_str().ok())
            .and_then(|v|v.strip_prefix("chrome-extension://"))
            .is_some_and(|id| id.len()==32 && id.bytes().all(|b|matches!(b,b'a'..=b'p')))
    }

    fn allow_console(&self,req:&Request) -> bool {
        let host = format!("127.0.0.1:{}",self.port);
        let origin = format!("http://{host}");
        let h=req.headers();
        if h.get("host").is_none_or(|v|v!=host.as_str())
            || h.get("origin").is_some_and(|v|v!=origin.as_str()) {return false}
        if req.uri().path()=="/" {
            return req.method()==Method::GET
                && h.get("sec-fetch-site").is_none_or(|v| v=="none" || v=="same-origin" ||
                    h.get("sec-fetch-mode").is_some_and(|m|m=="navigate"));
        }
        h.get("x-jobdeliver-token").is_some_and(|v|v==self.token.as_str())
            && h.get("sec-fetch-site").is_none_or(|v|v=="same-origin")
            && (req.method()==Method::GET || h.contains_key("origin"))
    }

    // Bind both proofs to two fresh challenges. Never send the shared key over the socket.
    async fn handshake(&self,socket:&mut WebSocket)->Option<()> {
        let server=random_token().ok()?;
        socket.send(Message::Text(server.clone().into())).await.ok()?;
        let Message::Text(msg)=socket.recv().await?.ok()? else{return None};
        if msg.len()>128 {return None}
        let (client,tag)=msg.split_once('.')?;
        if STANDARD.decode(client).ok()?.len()!=32 {return None}
        let key=STANDARD.decode(&self.pairing).ok()?;
        let proof=|role:&str|{
            let mut mac=Hmac::<Sha256>::new_from_slice(&key).expect("HMAC accepts 32-byte keys");
            mac.update(format!("JobDeliver/v1/{role}/{server}/{client}").as_bytes());
            mac
        };
        proof("extension").verify_slice(&STANDARD.decode(tag).ok()?).ok()?;
        let tag=STANDARD.encode(proof("app").finalize().into_bytes());
        socket.send(Message::Text(tag.into())).await.ok()?;
        let Message::Text(reply)=socket.recv().await?.ok()? else{return None};
        (reply.len()<128 && serde_json::from_str::<serde_json::Value>(&reply).ok()?["type"]=="hello").then_some(())
    }

    pub async fn authenticate(&self,socket:&mut WebSocket)->bool {
        matches!(tokio::time::timeout(Duration::from_secs(5),self.handshake(socket)).await, Ok(Some(())))
    }
}

pub async fn guard(State(access):State<Arc<LocalAccess>>,req:Request,next:Next)->Result<Response,StatusCode>{
    if !access.allow_console(&req){return Err(StatusCode::FORBIDDEN)}
    let mut response=next.run(req).await;
    for (k,v) in [
        ("cache-control","no-store"),
        ("x-frame-options","DENY"),
        ("referrer-policy","no-referrer"),
        ("x-content-type-options","nosniff"),
        ("cross-origin-resource-policy","same-origin"),
        ("content-security-policy","default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
    ]{response.headers_mut().insert(k,v.parse().unwrap());}
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    #[test]
    fn local_only() {
        let a=LocalAccess{port:8776,token:"test".into(),pairing:String::new()};
        let mut req=Request::builder().uri("/api/status").header("host","127.0.0.1:8776").body(Body::empty()).unwrap();
        assert!(!a.allow_console(&req));
        req.headers_mut().insert("x-jobdeliver-token","test".parse().unwrap());
        assert!(a.allow_console(&req));
        *req.method_mut()=Method::POST;
        assert!(!a.allow_console(&req));
        req.headers_mut().insert("origin","http://127.0.0.1:8776".parse().unwrap());
        assert!(a.allow_console(&req));
        req.headers_mut().insert("origin","https://example.invalid".parse().unwrap());
        assert!(!a.allow_console(&req));
        req.headers_mut().insert("host","127.0.0.1:8775".parse().unwrap());
        assert!(!a.allow_extension(req.headers()));
        req.headers_mut().insert("origin","chrome-extension://abcdefghijklmnopabcdefghijklmnop".parse().unwrap());
        assert!(a.allow_extension(req.headers()));
    }
}
