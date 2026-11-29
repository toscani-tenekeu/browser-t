mod auth;
mod clip;
mod config;
mod db;
mod desktop;
mod files;
mod input;
mod net;
mod netmeter;
mod stream;
mod torrent;
mod video;
mod ws;

use anyhow::{Context, Result};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rust_embed::Embed;
use serde::Deserialize;
use std::io::BufRead;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};

/// Messages pushed to connected viewers.
#[derive(Clone, Debug)]
pub enum Push {
    Msg(Arc<str>),
    Restart,
    Kick(u64),
}

pub struct App {
    pub cfg: config::Config,
    pub db: db::Db,
    pub desktop: Arc<desktop::Desktop>,
    pub input: input::InputHandle,
    pub clip: clip::ClipHandle,
    pub events: broadcast::Sender<Push>,
    pub limiter: auth::Limiter,
    pub next_viewer: AtomicU64,
    pub http: reqwest::Client,
    pub fetches: files::Fetches,
    pub videos: video::Jobs,
    /// Latest GitHub release (tag, page), checked at most once an hour.
    pub latest: std::sync::Mutex<Option<(std::time::Instant, String, String)>>,
    /// mpv playing a saved video inside the remote screen ("Play in the stream").
    pub player: tokio::sync::Mutex<Option<tokio::process::Child>>,
}

#[derive(Embed)]
#[folder = "web/"]
struct Assets;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cfg = config::Config::from_env();
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("set-password") => set_password(&cfg),
        Some("serve") | None => {
            // Children and GStreamer/X11 read these; set them before any thread starts.
            std::env::set_var("DISPLAY", cfg.display_name());
            std::env::set_var("XAUTHORITY", cfg.xauth());
            tokio::runtime::Runtime::new()?.block_on(serve(cfg))
        }
        Some("--version") | Some("-V") => {
            println!("browser-t {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprintln!("usage: browser-t [serve | set-password | --version]");
            std::process::exit(2);
        }
    }
}

fn set_password(cfg: &config::Config) -> Result<()> {
    std::fs::create_dir_all(&cfg.data_dir)?;
    let db = db::Db::open(&cfg.db_path())?;
    eprintln!("New password (at least 10 characters), then Enter:");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let pw = line.trim_end_matches(['\r', '\n']);
    if pw.chars().count() < 10 {
        anyhow::bail!("password too short");
    }
    db.set("password_hash", &auth::hash_password(pw)?)?;
    db.clear_sessions()?;
    eprintln!("Password saved. All sessions were signed out.");
    Ok(())
}

async fn serve(cfg: config::Config) -> Result<()> {
    for d in [cfg.data_dir.clone(), cfg.downloads(), cfg.profile(), cfg.run_dir.clone()] {
        std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
    }
    let db = db::Db::open(&cfg.db_path())?;
    if db.get("password_hash").is_none() {
        warn!("no password is set yet: run `browser-t set-password`");
    }
    db.fetch_cleanup(db::now() - cfg.keep_days as i64 * 86400);
    gst::init()?;

    let (events, _) = broadcast::channel(256);
    let desktop = desktop::Desktop::spawn(cfg.clone(), db.clone(), events.clone());
    let input = input::InputHandle::spawn(cfg.display_name());
    let clip = clip::ClipHandle::spawn(cfg.display_name(), events.clone());
    let http = reqwest::Client::builder()
        .dns_resolver(Arc::new(net::PublicResolver))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() > 10 || !net::url_allowed(a.url()) {
                a.error("redirect not allowed")
            } else {
                a.follow()
            }
        }))
        .user_agent(concat!("browser-t/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()?;

    let app = Arc::new(App {
        cfg: cfg.clone(),
        db,
        desktop,
        input,
        clip,
        events,
        limiter: auth::Limiter::default(),
        next_viewer: AtomicU64::new(0),
        http,
        fetches: files::Fetches::default(),
        videos: video::Jobs::default(),
        latest: std::sync::Mutex::new(None),
        player: tokio::sync::Mutex::new(None),
    });
    tokio::spawn(files::janitor(app.clone()));
    netmeter::spawn(app.db.clone(), app.events.clone());

    let router = Router::new()
        .route("/", get(index))
        .route("/login", get(login_page))
        .route("/assets/{*path}", get(asset))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/state", get(state))
        .route("/api/settings", post(settings))
        .route("/api/browser/restart", post(restart_browser))
        .route("/api/files", get(files::list))
        .route("/api/files/{name}", delete(files::delete))
        .route("/files/{name}", get(files::serve))
        .route("/api/fetch", post(files::fetch_start))
        .route("/api/fetches", get(files::fetch_list))
        .route("/api/fetches/{id}", delete(files::fetch_cancel))
        .route("/api/fetches/{id}/pause", post(files::fetch_pause))
        .route("/api/fetches/{id}/resume", post(files::fetch_resume))
        .route("/api/speedtest", get(speedtest))
        .route("/api/version", get(|| async { Json(serde_json::json!({"version": env!("CARGO_PKG_VERSION"), "repo": REPO_URL})) }))
        .route("/api/update", get(update_info).post(update_start))
        .route("/api/video", post(video::start))
        .route("/api/video/{id}", get(video::status))
        .route("/api/video/{id}/live", get(video::live))
        .route("/api/library", get(video::library))
        .route("/api/search", get(video::search))
        .route("/api/rthumb", get(video::rthumb))
        .route("/api/torrent", post(torrent::start).layer(axum::extract::DefaultBodyLimit::max(12 << 20)))
        .route("/api/thumb/{name}", get(video::thumb))
        .route("/api/audio/{file}", get(video::audio_file))
        .route("/api/library/{name}/audio", post(video::audio_prepare))
        .route("/api/library/{name}/stream", post(video::stream_play))
        .route("/api/player", delete(video::stream_stop).get(video::stream_status))
        .route("/ws", get(ws::handler))
        .with_state(app);

    let listener = tokio::net::TcpListener::bind(&cfg.bind).await.with_context(|| format!("bind {}", cfg.bind))?;
    info!("browser-t listening on {}", cfg.bind);
    axum::serve(listener, router).await?;
    Ok(())
}

fn page(name: &str) -> Response {
    match Assets::get(name) {
        Some(f) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], f.data).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn index(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if auth::is_authed(&app, &headers) { page("app.html") } else { Redirect::to("/login").into_response() }
}

async fn login_page(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if auth::is_authed(&app, &headers) { Redirect::to("/").into_response() } else { page("login.html") }
}

async fn asset(Path(path): Path<String>) -> Response {
    match Assets::get(&path) {
        Some(f) if !path.ends_with(".html") => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, "no-cache".to_string())], f.data).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct LoginReq {
    password: String,
}

async fn login(State(app): State<Arc<App>>, headers: HeaderMap, Json(req): Json<LoginReq>) -> Response {
    let ip = auth::client_ip(&headers);
    if app.limiter.blocked(&ip) {
        return (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({"error": "Too many attempts. Wait 15 minutes."}))).into_response();
    }
    let Some(hash) = app.db.get("password_hash") else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error": "No password is set. Run: browser-t set-password"}))).into_response();
    };
    let pw = req.password;
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&pw, &hash)).await.unwrap_or(false);
    if !ok {
        app.limiter.fail(&ip);
        warn!("failed login from {ip}");
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error": "Wrong password."}))).into_response();
    }
    app.limiter.clear(&ip);
    let token = auth::new_token();
    if app.db.add_session(&auth::token_hash(&token), auth::SESSION_TTL).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    info!("login from {ip}");
    let cookie = format!("{}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}", auth::COOKIE, auth::SESSION_TTL);
    ([(header::SET_COOKIE, cookie)], Json(serde_json::json!({"ok": true}))).into_response()
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Some(t) = auth::cookie_value(&headers, auth::COOKIE) {
        app.db.delete_session(&auth::token_hash(t));
    }
    let cookie = format!("{}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0", auth::COOKIE);
    ([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response()
}

async fn state(_: auth::Authed, State(app): State<Arc<App>>) -> Response {
    let (w, h) = app.db.screen();
    Json(serde_json::json!({
        "width": w, "height": h,
        "fps": app.db.get_u32("fps", 60),
        "scale": app.db.scale(),
        "kbps": app.db.get_u32("kbps", 10000),
        "ready": app.desktop.current().is_some(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SettingsReq {
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    kbps: Option<u32>,
    scale: Option<f64>,
}

async fn settings(_: auth::Authed, State(app): State<Arc<App>>, Json(s): Json<SettingsReq>) -> Response {
    if let Some(f) = s.fps {
        let _ = app.db.set("fps", &f.clamp(10, 60).to_string());
    }
    if let Some(k) = s.kbps {
        let _ = app.db.set("kbps", &k.clamp(300, 40_000).to_string());
    }
    let mut restart = false;
    if let (Some(w), Some(h)) = (s.width, s.height) {
        let w = (w.clamp(640, 3840) / 8) * 8;
        let h = (h.clamp(400, 2160) / 8) * 8;
        if (w, h) != app.db.screen() {
            let _ = app.db.set("width", &w.to_string());
            let _ = app.db.set("height", &h.to_string());
            restart = true;
        }
    }
    if let Some(sc) = s.scale {
        let sc = (sc.clamp(0.5, 3.0) * 100.0).round() / 100.0;
        if (sc - app.db.scale()).abs() > 0.001 {
            let _ = app.db.set("scale", &sc.to_string());
            restart = true;
        }
    }
    if restart {
        app.desktop.restart();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn restart_browser(_: auth::Authed, State(app): State<Arc<App>>) -> StatusCode {
    app.desktop.restart_chrome();
    StatusCode::NO_CONTENT
}

/// Incompressible bytes for measuring the viewer's download speed (up to 16 MB per request).
async fn speedtest(_: auth::Authed, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>) -> Response {
    use rand::RngCore;
    static BLOCK: std::sync::OnceLock<axum::body::Bytes> = std::sync::OnceLock::new();
    let block = BLOCK
        .get_or_init(|| {
            let mut b = vec![0u8; 256 * 1024];
            rand::thread_rng().fill_bytes(&mut b);
            b.into()
        })
        .clone();
    let total: usize = q.get("bytes").and_then(|v| v.parse().ok()).unwrap_or(4 << 20).min(16 << 20);
    let n = total.div_ceil(block.len());
    let stream = futures_util::stream::iter((0..n).map(move |_| Ok::<_, std::io::Error>(block.clone())));
    (
        [(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-store")],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

const REPO_URL: &str = "https://github.com/toscani-tenekeu/browser-t";

/// Newer version than ours? Compares "1.2.3" style versions.
fn newer(latest: &str, current: &str) -> bool {
    let p = |v: &str| v.trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(latest) > p(current)
}

/// Installed version, latest release, and the state of the last update.
async fn update_info(_: auth::Authed, State(app): State<Arc<App>>) -> Response {
    let cached = app.latest.lock().unwrap().clone();
    let (tag, page) = match cached {
        Some((t, tag, page)) if t.elapsed() < std::time::Duration::from_secs(3600) => (tag, page),
        _ => {
            let r = app
                .http
                .get("https://api.github.com/repos/toscani-tenekeu/browser-t/releases/latest")
                .header("accept", "application/vnd.github+json")
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await;
            let v: serde_json::Value = match r {
                Ok(r) if r.status().is_success() => r.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
                _ => serde_json::Value::Null,
            };
            let tag = v["tag_name"].as_str().unwrap_or("").to_string();
            let page = v["html_url"].as_str().unwrap_or(REPO_URL).to_string();
            if !tag.is_empty() {
                *app.latest.lock().unwrap() = Some((std::time::Instant::now(), tag.clone(), page.clone()));
            }
            (tag, page)
        }
    };
    let state: serde_json::Value = std::fs::read(app.cfg.data_dir.join("update.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let current = env!("CARGO_PKG_VERSION");
    Json(serde_json::json!({
        "current": current,
        "latest": tag.trim_start_matches('v'),
        "available": !tag.is_empty() && newer(&tag, current),
        "notes": page,
        "state": state,
    }))
    .into_response()
}

/// Ask the root updater (browser-t-update.path) to install the latest release.
async fn update_start(_: auth::Authed, State(app): State<Arc<App>>) -> Response {
    let req = app.cfg.data_dir.join("update-request");
    match std::fs::write(&req, db::now().to_string()) {
        Ok(()) => {
            let _ = std::fs::write(app.cfg.data_dir.join("update.json"), br#"{"state":"requested"}"#);
            StatusCode::ACCEPTED.into_response()
        }
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "The updater is not installed on this server."}))).into_response(),
    }
}
