//! main.rs —— 无终端单文件 exe 入口
//!
//! 启用 windows_subsystem = "windows"，双击运行不弹出黑框终端；
//! 仅在 exe 同目录维护 boss-deliver.log、boss-deliver.db 与 extension/，
//! 并自动打开本地网页控制台 http://127.0.0.1:8776。

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod bridge;
mod browser;
mod config;
mod db;
mod worker;
mod security;
use security::LocalAccess;
use axum::{Extension, http::{HeaderMap,StatusCode}};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State, WebSocketUpgrade},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use base64::Engine;
use bridge::BrowserBridge;
use config::{
    DeliverConfig, build_search_url, city_display_name, effective_cities, normalize_platform,
    split_keywords,
};
use db::JobDb;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use worker::AppState;

const INDEX_HTML: &str = include_str!("../web/index.html");

#[derive(Deserialize)]
struct LaunchReq {
    browser: String,
    platform: Option<String>,
}

#[derive(Deserialize)]
struct PlatformQuery {
    platform: Option<String>,
    #[serde(default)]
    include_history: bool,
}

#[derive(Deserialize)]
struct StartReq {
    mode: String,
    #[serde(default)]
    ids: Vec<i64>,
    #[serde(default)]
    confirmed: bool,
    config: DeliverConfig,
    #[serde(default)]
    platforms: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct QueueEdit {
    platform: String,
    action: String,
    #[serde(default)]
    ids: Vec<i64>,
    words: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct ClearDeliveredReq {
    platform: Option<String>,
}

#[derive(Deserialize)]
struct UploadResumeReq {
    filename: String,
    base64: String,
}

async fn api_pending_jobs(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PlatformQuery>,
) -> Json<Value> {
    let cfg = state.db.load_config();
    let platform = normalize_platform(q.platform.as_deref().unwrap_or(&cfg.platform));
    match state.db.list_job_rows(platform, q.include_history) {
        Ok(rows) => {
            let items: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    let cname = city_display_name(platform, &cfg, &r.city_code);
                    json!({
                        "id": r.id, "bucket": r.bucket, "cohort_hint": r.cohort_hint, "area": r.area,
                        "url": r.url,
                        "title": r.title,
                        "company": r.company,
                        "salary": r.salary,
                        "city_code": r.city_code,
                        "city_name": cname,
                        "keyword": r.keyword,
                        "collected_at": r.collected_at,
                        "delivered_at": r.delivered_at,
                        "fail_count": r.fail_count
                    })
                })
                .collect();
            let total = items.len();
            match state.db.rules() {
                Ok(words) => Json(json!({"ok":true,"platform":platform,"total":total,"jobs":items,"words":words})),
                Err(e) => Json(json!({"ok":false,"error":e})),
            }
        }
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

#[derive(Deserialize)]
struct CheckChatReq {
    id: i64,
}

async fn api_check_chat(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CheckChatReq>,
) -> Json<Value> {
    if state.status.lock().await.running {
        return Json(json!({"ok":false,"error":"请等任务结束后再检查聊天。"}));
    }
    let Ok(rows) = state.db.list_pending_rows("boss") else {
        return Json(json!({"ok":false,"error":"无法读取岗位列表。"}));
    };
    let Some(job) = rows.iter().find(|r| r.id == req.id) else {
        return Json(json!({"ok":false,"error":"请重新选择一个 BOSS 岗位。"}));
    };
    Json(state.bridge.call("boss_check_chat", json!({
        "title":job.title, "company":job.company
    }), 12).await)
}

async fn api_edit_queue(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueueEdit>,
) -> Json<Value> {
    let lock = state.status.lock().await;
    if lock.running {
        return Json(json!({"ok":false,"error":"任务进行中，请停止或等任务结束后再调整岗位。"}));
    }
    let platform = normalize_platform(&req.platform);
    let result = if req.action == "rules" {
        req.words.ok_or_else(|| "缺少公司名单".to_owned())
            .and_then(|words| state.db.set_rules(&words)).map(|_| 0)
    } else {
        state.db.change_bucket(platform, &req.ids, &req.action)
    };
    drop(lock);
    match result {
        Ok(count) => {
            state.refresh_counts_for(platform).await;
            Json(json!({"ok":true,"count":count}))
        }
        Err(e) => Json(json!({"ok":false,"error":e})),
    }
}

const EXPECTED_EXT_VERSION: &str = env!("CARGO_PKG_VERSION");
async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    Extension(access): Extension<Arc<LocalAccess>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse,StatusCode> {
    if !access.allow_extension(&headers) {return Err(StatusCode::FORBIDDEN)}
    Ok(ws.max_message_size(16 * 1024 * 1024)
        .on_upgrade(move |mut socket| async move {
            if !access.authenticate(&mut socket).await {return}
            let log_state = state.clone();
            state
                .bridge
                .clone()
                .handle_socket(socket, move |msg| {
                    let s = log_state.clone();
                    tokio::spawn(async move {
                        s.push_log("info", msg).await;
                    });
                })
                .await;
        }))
}

// Optional user-supplied local mapping. Only validated names and codes enter the page.
fn city_map(text: &str) -> String {
    let Ok(mut entries) = serde_json::from_str::<std::collections::BTreeMap<String,String>>(text)
        else {return "{}".into()};
    entries.retain(|name, code| {
        !name.is_empty() && name.chars().count()<=40 &&
        name.chars().all(|c|c.is_alphanumeric() || matches!(c,'·'|'-'|' ')) &&
        code.len()==9 && code.bytes().all(|b|b.is_ascii_digit())
    });
    serde_json::to_string(&entries).unwrap_or_else(|_|"{}".into())
}

#[test]
fn validates_optional_city_map() {
    assert_eq!(city_map(r#"{"示例":"101000000","坏数据":"abc","</script>":"100000000"}"#),
        r#"{"示例":"101000000"}"#);
    assert_eq!(city_map("bad"),"{}");
}

async fn index_page(Extension(access): Extension<Arc<LocalAccess>>) -> Html<String> {
    let path=browser::exe_dir().join("boss-cities.json");
    let codes=if path.metadata().is_ok_and(|m|m.is_file() && m.len()<=256*1024) {
        city_map(&fs::read_to_string(path).unwrap_or_default())
    } else { "{}".into() };
    Html(INDEX_HTML.replace("__LOCAL_TOKEN__", &access.token).replace("/*BOSS_CITY_CODES*/{}", &codes)
        .replace("/*GRADUATION_RULES*/", include_str!("../extension/graduation.js")))
}

async fn api_status(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PlatformQuery>,
) -> Json<Value> {
    let mut st = state.status.lock().await.clone();
    if let Some(p) = q.platform.as_deref() {
        let norm = normalize_platform(p);
        let (pending, delivered, delivered_today) = state.db.count_stats(norm);
        st.queue_total = pending;
        st.delivered_total = delivered;
        st.delivered_today = delivered_today;
    }
    let logs: Vec<_> = state.logs.lock().await.iter().cloned().collect();
    Json(json!({
        "connected": state.bridge.is_connected(),
        "env": browser::detect_env_info(),
        "status": st,
        "logs": logs
    }))
}

async fn api_get_config(State(state): State<Arc<AppState>>) -> Json<DeliverConfig> {
    Json(state.db.load_config())
}

async fn api_save_config(
    State(state): State<Arc<AppState>>,
    Json(cfg): Json<DeliverConfig>,
) -> Json<Value> {
    let platform = normalize_platform(&cfg.platform);
    match state.db.save_config(&cfg) {
        Ok(_) => {
            state.refresh_counts_for(platform).await;
            let cities = effective_cities(platform, &cfg);
            let kws = split_keywords(&cfg.keywords);
            let mut preview_urls = Vec::new();
            for c in &cities {
                for kw in &kws {
                    preview_urls.push(build_search_url(platform, &cfg, c, kw));
                }
            }
            Json(json!({ "ok": true, "preview_urls": preview_urls }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn api_launch_browser(
    State(state): State<Arc<AppState>>,
    Extension(access): Extension<Arc<LocalAccess>>,
    Json(req): Json<LaunchReq>,
) -> Json<Value> {
    let platform = normalize_platform(req.platform.as_deref().unwrap_or("boss"));
    let start_url = match platform {
        "liepin" => "https://www.liepin.com/zhaopin/",
        "shixiseng" => "https://www.shixiseng.com/interns",
        "job51" => "https://we.51job.com/pc/search",
        "zhilian" => "https://www.zhaopin.com/sou/jl635/p1",
        "nowcoder" => "https://www.nowcoder.com/jobs/intern/center",
        _ => "https://www.zhipin.com/web/geek/jobs",
    };
    match browser::launch_browser_with_extension(&req.browser, start_url, &access) {
        Ok(msg) => {
            state.push_log("ok", &msg).await;
            Json(json!({ "ok": true, "message": msg }))
        }
        Err(err) => {
            state.push_log("error", &err).await;
            Json(json!({ "ok": false, "error": err }))
        }
    }
}

async fn api_open_ext_folder(Extension(access): Extension<Arc<LocalAccess>>) -> Json<Value> {
    match browser::extract_embedded_extension(&access) {
        Ok(dir) => {
            browser::open_folder_in_explorer(&dir);
            Json(json!({ "ok": true, "dir": dir.to_string_lossy() }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn api_upload_resume(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UploadResumeReq>,
) -> Json<Value> {
    let clean_name = Path::new(&req.filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("resume.png");
    let raw_b64 = req
        .base64
        .split_once(',')
        .map(|(_, data)| data)
        .unwrap_or(&req.base64);

    match base64::engine::general_purpose::STANDARD.decode(raw_b64) {
        Ok(bytes) => {
            if clean_name.contains(':') || clean_name!=req.filename || clean_name.contains('\\') {
                return Json(json!({"ok":false,"error":"请使用普通图片文件名。"}));
            }
            if let Err(error)=worker::resume_mime(Path::new(clean_name),&bytes) {
                return Json(json!({"ok":false,"error":error}));
            }
            let target = browser::resumes_dir().join(clean_name);
            if let Err(e) = fs::write(&target, bytes) {
                return Json(json!({ "ok": false, "error": format!("保存图片失败: {}", e) }));
            }
            let path_str = target.to_string_lossy().to_string();
            state
                .push_log("ok", format!("已保存图片简历：{}", path_str))
                .await;
            Json(json!({ "ok": true, "path": path_str }))
        }
        Err(e) => Json(json!({ "ok": false, "error": format!("图片解码失败: {}", e) })),
    }
}

async fn api_start(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartReq>,
) -> Json<Value> {
    let mut st = state.status.lock().await;
    if st.running {
        return Json(json!({"ok":false,"error":"已有任务正在运行。"}));
    }
    let mut cfg = req.config;
    if let Some(plats) = req.platforms && !plats.is_empty() {
        cfg.selected_platforms = plats;
    }
    if req.mode == "deliver" {
        if !req.confirmed || req.ids.is_empty() {
            return Json(json!({"ok":false,"error":"先选择岗位并确认投递。"}));
        }
        let platform = normalize_platform(&cfg.platform);
        if platform != cfg.platform {
            return Json(json!({"ok":false,"error":"平台无法识别，请重新选择。"}));
        }
        match state.db.selected_jobs(platform, &req.ids) {
            Ok(items) if items.len() == req.ids.len() => (),
            _ => return Json(json!({"ok":false,"error":"部分岗位已移出待投列表。请刷新后重新确认。"})),
        }
        cfg.delivery_ids = req.ids;
    } else if req.mode != "collect" {
        return Json(json!({"ok":false,"error":"请先采集，再到岗位列表确认投递范围。"}));
    }
    if !state.bridge.is_connected() {
        return Json(json!({"ok":false,"error":"请先在浏览器中加载新版 extension 文件夹。"}));
    }
    {
        let info = state.bridge.call("ext_info", json!({}), 4).await;
        if info["ext_version"] != EXPECTED_EXT_VERSION {
            return Json(json!({"ok":false,"error":"请在浏览器扩展管理页刷新求职助手扩展，再启动任务。"}));
        }
    }
    if let Err(e) = state.db.save_config(&cfg) {
        return Json(json!({"ok":false,"error":e}));
    }
    if req.mode == "deliver" {
        cfg.selected_platforms = vec![cfg.platform.clone()];
    }
    st.daily_limit = cfg.daily_limit;
    st.running = true;
    state.stop_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    drop(st);
    let task_state = state.clone();
    let mode = req.mode;
    tokio::spawn(async move {
        worker::run_job_mode(task_state, cfg, mode).await;
    });

    Json(json!({ "ok": true }))
}

async fn api_pause(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.request_pause();
    Json(json!({ "ok": true }))
}

async fn api_resume(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.request_resume();
    Json(json!({ "ok": true }))
}

async fn api_stop(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.request_stop();
    state.push_log("warn", "已发出停止指令，正在保存并结束当前任务...").await;
    Json(json!({ "ok": true }))
}

async fn api_resolve_verification(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.request_manual_resolved();
    {
        let mut st = state.status.lock().await;
        st.waiting_verification = false;
        st.verification_msg.clear();
    }
    state
        .push_log(
            "ok",
            "已点击「已解决」，将当前岗位标记为投递完成并继续下一个岗位...",
        )
        .await;
    Json(json!({ "ok": true }))
}

async fn api_clear_delivered(
    State(state): State<Arc<AppState>>,
    body: Option<Json<ClearDeliveredReq>>,
) -> Json<Value> {
    let cfg = state.db.load_config();
    let platform = normalize_platform(
        body.as_ref()
            .and_then(|b| b.platform.as_deref())
            .unwrap_or(&cfg.platform),
    );
    match state.db.clear_delivered(platform) {
        Ok(_) => {
            state.refresh_counts_for(platform).await;
            state
                .push_log("info", format!("已清空平台 [{}] 的历史投递去重记录。", platform))
                .await;
            Json(json!({ "ok": true }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn api_shutdown(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.request_stop();
    state.push_log("info", "用户请求退出程序，正在关闭后台服务...").await;
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        std::process::exit(0);
    });
    Json(json!({ "ok": true }))
}

#[tokio::main]
async fn main() {
    let Ok(access) = LocalAccess::new(&browser::exe_dir()).map(Arc::new) else {return};
    let console_url = format!("http://127.0.0.1:{}",access.port);
    // Never open a service belonging to another application when the port is busy.
    let Ok(web_listener)=tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,access.port)).await else {return};
    let Ok(ws_listener)=tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,access.port-1)).await else {return};
    if browser::extract_embedded_extension(&access).is_err() {return}

    // 2. 初始化同目录 SQLite 数据库，并静默迁移旧版去重记录
    let db = match JobDb::open(&browser::db_file_path()) {
        Ok(d) => Arc::new(d),
        Err(_) => return,
    };
    db.migrate_legacy_delivered(&browser::exe_dir().join("delivered_urls.json"));

    let bridge = BrowserBridge::new();
    let state = AppState::new(bridge, db);
    state
        .push_log(
            "info",
            format!(
                "程序已启动（日志文件：{} | 数据库：{}）",
                browser::log_file_path().display(),
                browser::db_file_path().display()
            ),
        )
        .await;

    // 3. 启动 8775 端口供 Chrome/Edge 扩展连接
    let ws_app = Router::new()
        .route("/", get(ws_upgrade))
        .layer(Extension(access.clone()))
        .with_state(state.clone());

    tokio::spawn(async move {
        let _ = axum::serve(ws_listener, ws_app).await;
    });

    // 4. 启动 8776 端口提供本地网页控制台
    let web_app = Router::new()
        .route("/", get(index_page))
        .route("/api/status", get(api_status))
        .route("/api/config", get(api_get_config).post(api_save_config))
        .route("/api/launch", post(api_launch_browser))
        .route("/api/open-ext-folder", post(api_open_ext_folder))
        .route(
            "/api/upload-resume",
            post(api_upload_resume).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/start", post(api_start))
        .route("/api/pause", post(api_pause))
        .route("/api/resume", post(api_resume))
        .route("/api/stop", post(api_stop))
        .route("/api/resolve-verification", post(api_resolve_verification))
        .route("/api/pending-jobs", get(api_pending_jobs))
        .route("/api/check-chat", post(api_check_chat))
        .route("/api/queue", post(api_edit_queue))
        .route("/api/clear-delivered", post(api_clear_delivered))
        .route("/api/shutdown", post(api_shutdown))
        .layer(Extension(access.clone()))
        .layer(axum::middleware::from_fn_with_state(access,security::guard))
        .with_state(state);

    if std::env::var_os("JOBDELIVER_NO_OPEN").is_none() { browser::open_url_in_default_browser(&console_url); }
    let _ = axum::serve(web_listener, web_app).await;
}
