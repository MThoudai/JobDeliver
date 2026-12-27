//! bridge.rs —— Rust 与 Chrome/Edge 扩展之间的 WebSocket 双向通信桥接层
//!
//! 工作机制与 Python 版 BrowserBridge 一致：
//! - 每次调用 call() 分配一个递增的 req_id，并在 pending 表里注册一个 tokio::sync::oneshot 通道；
//! - 扩展处理完毕后回传带有相同 id 的 JSON，接收循环按 id 唤醒对应的 oneshot，将结果返回给调用方。

use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};

pub struct BrowserBridge {
    /// 向当前已连接扩展发送文本消息的异步队列（None 表示当前无扩展在线）
    outbound: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// 请求等待表：{ req_id -> 一次性回传通道 }
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    /// 递增请求编号
    next_id: AtomicU64,
    /// 当前是否有扩展在线
    connected: AtomicBool,
}

impl BrowserBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            outbound: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            connected: AtomicBool::new(false),
        })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// 接管一个新的 Chrome/Edge 扩展 WebSocket 连接，拆分为读写两个并发任务
    pub async fn handle_socket(
        self: Arc<Self>,
        mut socket: WebSocket,
        on_event: impl Fn(String) + Send + Sync + 'static,
    ) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        {
            let mut guard = self.outbound.lock().await;
            if guard.is_some(){return}
            *guard = Some(tx);
        }
        self.connected.store(true, Ordering::SeqCst);
        on_event("Chrome/Edge 扩展已与本地服务完成配对".to_string());

        loop {
            tokio::select! {
                // 分支 1：有待发往扩展的指令，写入 WebSocket
                Some(text) = rx.recv() => {
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                // 分支 2：收到扩展发回的消息（ping / hello / 指令执行结果）
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Text(raw))) => {
                            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                                if matches!(val.get("type").and_then(|v| v.as_str()), Some("ping" | "hello")) {
                                    continue;
                                }
                                if let Some(req_id) = val.get("id").and_then(|v| v.as_u64()) {
                                    let mut map = self.pending.lock().await;
                                    if let Some(sender) = map.remove(&req_id) {
                                        let _ = sender.send(val);
                                    }
                                }
                            }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        // 连接关闭时清理状态并唤醒所有残留等待者，防止调用方无限等待
        self.connected.store(false, Ordering::SeqCst);
        {
            let mut guard = self.outbound.lock().await;
            *guard = None;
        }
        {
            let mut map = self.pending.lock().await;
            for (_, sender) in map.drain() {
                let _ = sender.send(json!({ "ok": false, "error": "浏览器扩展连接已断开" }));
            }
        }
        on_event("Chrome/Edge 扩展连接已断开（若刷新扩展，2 秒内会自动重连）".to_string());
    }

    /// 向浏览器扩展发送指令并等待回包
    pub async fn call(&self, cmd: &str, mut params: Value, timeout_secs: u64) -> Value {
        let sender = {
            let guard = self.outbound.lock().await;
            match guard.as_ref() {
                Some(tx) => tx.clone(),
                None => {
                    return json!({
                        "ok": false,
                        "error": "Chrome/Edge 扩展尚未连接！请先在上方点击启动浏览器或手动加载扩展。"
                    });
                }
            }
        };

        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel::<Value>();
        {
            let mut map = self.pending.lock().await;
            map.insert(req_id, tx);
        }

        if let Some(obj) = params.as_object_mut() {
            obj.insert("id".to_string(), json!(req_id));
            obj.insert("cmd".to_string(), json!(cmd));
        } else {
            params = json!({ "id": req_id, "cmd": cmd });
        }

        if sender.send(params.to_string()).is_err() {
            let mut map = self.pending.lock().await;
            map.remove(&req_id);
            return json!({ "ok": false, "error": "发送指令到扩展失败，连接已关闭" });
        }

        match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
            Ok(Ok(val)) => val,
            Ok(Err(_)) => json!({ "ok": false, "error": "扩展回传通道异常关闭" }),
            Err(_) => {
                let mut map = self.pending.lock().await;
                map.remove(&req_id);
                json!({ "ok": false, "error": format!("指令 {} 等待超过 {} 秒无响应", cmd, timeout_secs) })
            }
        }
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use crate::config::{DeliverConfig, JobItem};
    use crate::db::JobDb;
    use crate::worker::{AppState, deliver_queue};
    use std::path::Path;

    // Exercise the production queue against an in-memory database and scripted
    // extension responses. Never connect to a browser or open a real URL.
    async fn simulate(steps: Vec<(&str, Value)>, ids: Vec<i64>) -> (Result<(), String>, Vec<String>) {
        let db = Arc::new(JobDb::open(Path::new(":memory:")).unwrap());
        let jobs: Vec<JobItem> = (1..=2).map(|id| serde_json::from_value(json!({
            "title":"test", "url":format!("https://example.invalid/job/{id}")
        })).unwrap()).collect();
        db.insert_collected_jobs("boss", &jobs).unwrap();
        let bridge = BrowserBridge::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        *bridge.outbound.lock().await = Some(tx);
        let state = AppState::new(bridge.clone(), db.clone());
        let cfg = DeliverConfig { platform:"boss".into(), delivery_ids:ids, ..Default::default() };
        let worker = tokio::spawn(deliver_queue(state, cfg, false));
        let mut script = vec![
            ("open_tab", json!({"ok":true,"tab_id":42})),
            ("check_risk_challenge", json!({"ok":true,"is_challenge":false})),
        ];
        let mut refreshed = false;
        script.extend(steps);
        for (expected, reply) in script {
            let raw = tokio::time::timeout(Duration::from_secs(3),rx.recv()).await.unwrap().unwrap();
            let req: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(req["cmd"],expected);
            if expected == "boss_prepare" {
                assert_eq!(req["reopen"],true);
                assert_eq!(req["title"],"test");
            }
            if expected == "boss_refresh_detail" {
                assert!(!refreshed);
                assert_eq!(req["tab_id"],42);
                assert_eq!(req["url"],"https://example.invalid/job/1");
                refreshed = true;
            }
            if expected == "check_job" && refreshed {
                assert_eq!(req["require_reopen"],true);
                assert_eq!(req["url"],"https://example.invalid/job/1");
                assert_eq!(req["tab_id"],42);
            }
            if expected == "check_job" && reply["status"] != "clicked" {
                assert_ne!(req["click"],true);
            }
            let id = req["id"].as_u64().unwrap();
            bridge.pending.lock().await.remove(&id).unwrap().send(reply).unwrap();
        }
        let result = tokio::time::timeout(Duration::from_secs(3),worker).await.unwrap().unwrap();
        assert!(rx.try_recv().is_err());
        let buckets = db.list_pending_rows("boss").unwrap().into_iter().map(|r|r.bucket).collect();
        (result,buckets)
    }

    #[tokio::test]
    async fn uncertain_chat_stops_before_next_job_and_leaves_tab_open() {
        let (result,buckets) = simulate(vec![
            ("check_job",json!({"ok":true,"status":"ready"})),
            ("check_job",json!({"ok":true,"status":"clicked"})),
            ("query_selector",json!({"ok":true,"found":false})),
            ("query_selector",json!({"ok":true,"found":true})),
            ("boss_prepare",json!({"ok":true,"status":"prepared"})),
            ("boss_send_text",json!({"ok":false,"error":"test failure"})),
        ], vec![1,2]).await;
        assert!(result.unwrap_err().contains("test failure"));
        assert_eq!(buckets,["review","pending"]);
    }

    #[tokio::test]
    async fn reopened_chat_checks_history_before_sending() {
        for contacted in [true, false] {
            let mut script = vec![
                ("check_job",json!({"ok":true,"status":"ready","reopen":true})),
                ("check_job",json!({"ok":true,"status":"clicked","reopen":true})),
                ("query_selector",json!({"ok":true,"found":false})),
                ("query_selector",json!({"ok":true,"found":true})),
            ];
            if contacted {
                script.push(("boss_prepare",json!({"ok":true,"status":"contacted"})));
            } else {
                script.push(("boss_prepare",json!({"ok":true,"status":"prepared"})));
                script.push(("boss_send_text",json!({"ok":true,"status":"text_seen"})));
            }
            script.push(("close_tab",json!({"ok":true})));
            let (result,buckets) = simulate(script,vec![1]).await;
            result.unwrap();
            if contacted { assert_eq!(buckets,["contacted","pending"]); }
            else { assert_eq!(buckets,["pending"]); }
        }
    }

    #[tokio::test]
    async fn first_popup_requires_verified_continue_before_sending() {
        let start = vec![
            ("check_job",json!({"ok":true,"status":"ready","reopen":false})),
            ("check_job",json!({"ok":true,"status":"clicked","reopen":false})),
            ("query_selector",json!({"ok":true,"found":false})),
            ("query_selector",json!({"ok":true,"found":true,"url":"https://www.zhipin.com/job_detail/test.html"})),
            ("boss_refresh_detail",json!({"ok":true,"status":"refreshed"})),
            ("check_risk_challenge",json!({"ok":true,"is_challenge":false})),
        ];
        let mut stop = start.clone();
        stop.push(("check_job",json!({"ok":true,"status":"ready","reopen":false})));
        let (result,buckets) = simulate(stop,vec![1,2]).await;
        assert!(result.unwrap_err().contains("不会再次发起沟通"));
        assert_eq!(buckets,["review","pending"]);

        let mut success = start;
        success.extend([
            ("check_job",json!({"ok":true,"status":"loading"})),
            ("check_job",json!({"ok":true,"status":"ready","reopen":true})),
            ("check_job",json!({"ok":true,"status":"clicked","reopen":true})),
            ("query_selector",json!({"ok":true,"found":true,"url":"https://www.zhipin.com/web/geek/chat"})),
            ("boss_prepare",json!({"ok":true,"status":"prepared"})),
            ("boss_send_text",json!({"ok":true,"status":"text_seen"})),
            ("close_tab",json!({"ok":true})),
        ]);
        let (result,buckets) = simulate(success,vec![1]).await;
        result.unwrap();
        assert_eq!(buckets,["pending"]);
    }

    #[tokio::test]
    async fn require_consistent_closure_label() {
        let closed = json!({"ok":true,"status":"closed","closed_label":"职位已关闭"});
        for (reply,expected) in [
            (closed.clone(),"closed"),
            (json!({"ok":true,"status":"ready"}),"review"),
            (json!({"ok":true,"status":"closed","closed_label":"已下线"}),"review"),
        ] {
            let (result,buckets) = simulate(vec![
                ("check_job",closed.clone()),
                ("check_job",reply),
                ("close_tab",json!({"ok":true})),
            ],vec![1]).await;
            result.unwrap();
            assert_eq!(buckets,[expected,"pending"]);
        }
    }
}
