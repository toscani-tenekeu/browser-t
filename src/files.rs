//! The downloads folder: listing, serving with Range, direct "fetch URL" downloads, quota and cleanup.
use crate::auth::Authed;
use crate::{net, App};
use anyhow::{anyhow, bail, Result};
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use tracing::{info, warn};

/// Running jobs (files, videos, torrents) and how they were asked to stop.
#[derive(Default)]
pub struct Fetches(Mutex<HashMap<i64, CancellationToken>>, Mutex<HashMap<i64, Stop>>);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stop {
    /// Keep what was downloaded so the job can resume.
    Pause,
    /// Delete what was downloaded and drop the job.
    Discard,
}

impl Fetches {
    pub fn insert(&self, id: i64, t: CancellationToken) {
        self.0.lock().unwrap().insert(id, t);
    }
    pub fn remove(&self, id: i64) {
        self.0.lock().unwrap().remove(&id);
    }
    pub fn running(&self, id: i64) -> bool {
        self.0.lock().unwrap().contains_key(&id)
    }
    pub fn stop(&self, id: i64, how: Stop) -> bool {
        let map = self.0.lock().unwrap();
        match map.get(&id) {
            Some(t) => {
                self.1.lock().unwrap().insert(id, how);
                t.cancel();
                true
            }
            None => false,
        }
    }
    fn take_stop(&self, id: i64) -> Option<Stop> {
        self.1.lock().unwrap().remove(&id)
    }
}

/// The end of every job. `Ok(note)` is a success with an optional note for the list.
/// A failure keeps what was downloaded, so the job can be resumed.
pub async fn job_ended(app: &App, id: i64, res: Result<Option<String>>) {
    let stop = app.fetches.take_stop(id);
    match (res, stop) {
        (Ok(note), _) => app.db.fetch_finish(id, "done", note.as_deref()),
        (Err(_), Some(Stop::Discard)) => {
            purge(app, id, true).await;
            app.db.fetch_delete(id);
        }
        (Err(_), Some(Stop::Pause)) => app.db.fetch_finish(id, "paused", None),
        (Err(e), None) => {
            warn!("job {id}: {e:#}");
            app.db.fetch_finish(id, "failed", Some(&e.to_string()));
        }
    }
    app.fetches.remove(id);
}

/// Delete a job's partial data, and with `result` also the files it produced.
pub async fn purge(app: &App, id: i64, result: bool) {
    let Some(r) = app.db.fetch_get(id) else { return };
    let dir = app.cfg.downloads();
    match r.kind.as_str() {
        "file" if !r.name.is_empty() => {
            let _ = tokio::fs::remove_file(dir.join(format!(".{}.part", r.name))).await;
        }
        "video" => {
            let _ = tokio::fs::remove_dir_all(dir.join(".yt-tmp").join(id.to_string())).await;
        }
        "torrent" => {
            let _ = tokio::fs::remove_dir_all(dir.join(".torrents").join(id.to_string())).await;
        }
        _ => {}
    }
    if result && r.status == "done" {
        let names: Vec<String> = r.files.as_deref().and_then(|f| serde_json::from_str(f).ok()).unwrap_or_else(|| vec![r.name.clone()]);
        for n in names {
            if let Some(p) = file_path(app, &n) {
                let _ = tokio::fs::remove_file(p).await;
                crate::video::remove_meta(app, &n);
            }
        }
    }
}

pub fn free_bytes(path: &std::path::Path) -> u64 {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else { return 0 };
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return 0;
    }
    s.f_bavail as u64 * s.f_frsize as u64
}

pub fn used_bytes(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

/// Only plain names of files that exist in the downloads folder.
fn file_path(app: &App, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return None;
    }
    let p = app.cfg.downloads().join(name);
    p.is_file().then_some(p)
}

pub async fn list(_: Authed, State(app): State<Arc<App>>) -> impl IntoResponse {
    let dir = app.cfg.downloads();
    let mut files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let mtime = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let partial = name.ends_with(".crdownload");
            files.push(serde_json::json!({"name": name, "size": m.len(), "mtime": mtime, "partial": partial}));
        }
    }
    files.sort_by(|a, b| b["mtime"].as_u64().cmp(&a["mtime"].as_u64()));
    Json(serde_json::json!({
        "files": files,
        "used": used_bytes(&dir),
        "quota": app.cfg.quota_bytes,
        "free": free_bytes(&dir),
        "keep_days": app.cfg.keep_days,
    }))
}

#[derive(Deserialize)]
pub struct ServeQuery {
    inline: Option<u8>,
}

pub async fn serve(
    _: Authed,
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    Query(q): Query<ServeQuery>,
    req: Request,
) -> Response {
    let Some(path) = file_path(&app, &name) else { return StatusCode::NOT_FOUND.into_response() };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let mut res = match tower_http::services::ServeFile::new_with_mime(&path, &mime).oneshot(req).await {
        Ok(r) => r.map(Body::new),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let enc = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC).to_string();
    let kind = if q.inline == Some(1) { "inline" } else { "attachment" };
    if let Ok(v) = HeaderValue::from_str(&format!("{kind}; filename*=UTF-8''{enc}")) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    res.into_response()
}

pub async fn delete(_: Authed, State(app): State<Arc<App>>, Path(name): Path<String>) -> StatusCode {
    match file_path(&app, &name) {
        Some(p) if std::fs::remove_file(&p).is_ok() => {
            crate::video::remove_meta(&app, &name);
            StatusCode::NO_CONTENT
        }
        _ => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
pub struct FetchReq {
    url: String,
}

pub async fn fetch_start(_: Authed, State(app): State<Arc<App>>, Json(req): Json<FetchReq>) -> Response {
    let err = |s: &str| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": s}))).into_response();
    let Ok(url) = reqwest::Url::parse(req.url.trim()) else { return err("That is not a valid URL.") };
    if !net::url_allowed(&url) {
        return err("Only public http and https addresses can be fetched.");
    }
    let dir = app.cfg.downloads();
    if free_bytes(&dir) < app.cfg.min_free_bytes {
        return err("The server is low on disk space. Delete some files first.");
    }
    if used_bytes(&dir) >= app.cfg.quota_bytes {
        return err("The download quota is full. Delete some files first.");
    }
    let id = match app.db.fetch_add(url.as_str(), "file") {
        Ok(id) => id,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    spawn_fetch(app, id, url, false);
    Json(serde_json::json!({"id": id})).into_response()
}

fn spawn_fetch(app: Arc<App>, id: i64, url: reqwest::Url, resume: bool) {
    let token = CancellationToken::new();
    app.fetches.insert(id, token.clone());
    tokio::spawn(async move {
        let r = run_fetch(&app, id, url, token, resume).await.map(|_| None);
        job_ended(&app, id, r).await;
    });
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    /// 1: also delete the downloaded data (partial or finished) from the disk.
    files: Option<u8>,
}

pub async fn fetch_list(_: Authed, State(app): State<Arc<App>>) -> Response {
    match app.db.fetch_list() {
        Ok(rows) => Json(rows).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Running job: stop it (with `files=1`, also delete its data and drop it).
/// Finished, paused or failed job: remove it from the list, with `files=1` also from the disk.
pub async fn fetch_cancel(_: Authed, State(app): State<Arc<App>>, Path(id): Path<i64>, Query(q): Query<DeleteQuery>) -> StatusCode {
    let with_files = q.files == Some(1);
    if app.fetches.stop(id, if with_files { Stop::Discard } else { Stop::Pause }) {
        return StatusCode::NO_CONTENT;
    }
    if with_files {
        purge(&app, id, true).await;
    }
    if app.db.fetch_remove(id) { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND }
}

pub async fn fetch_pause(_: Authed, State(app): State<Arc<App>>, Path(id): Path<i64>) -> StatusCode {
    if app.fetches.stop(id, Stop::Pause) { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND }
}

/// Resume a paused or failed job from where it stopped.
pub async fn fetch_resume(_: Authed, State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    let err = |c: StatusCode, s: &str| (c, Json(serde_json::json!({"error": s}))).into_response();
    let Some(r) = app.db.fetch_get(id) else { return err(StatusCode::NOT_FOUND, "This download no longer exists.") };
    if app.fetches.running(id) || r.status == "running" && app.fetches.running(id) {
        return err(StatusCode::CONFLICT, "It is already running.");
    }
    if r.status == "done" {
        return err(StatusCode::CONFLICT, "It is already finished.");
    }
    if free_bytes(&app.cfg.downloads()) < app.cfg.min_free_bytes {
        return err(StatusCode::BAD_REQUEST, "The server is low on disk space. Delete some files first.");
    }
    app.db.fetch_restart(id);
    match r.kind.as_str() {
        "file" => match reqwest::Url::parse(&r.url) {
            Ok(u) => spawn_fetch(app, id, u, true),
            Err(_) => return err(StatusCode::BAD_REQUEST, "This download can't be resumed."),
        },
        "video" => crate::video::resume(app, id, &r),
        "torrent" => crate::torrent::resume(app, id),
        _ => return err(StatusCode::BAD_REQUEST, "This download can't be resumed."),
    }
    StatusCode::NO_CONTENT.into_response()
}

pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() || c == ':' { '_' } else { c })
        .collect();
    let s = s.trim().trim_start_matches('.').to_string();
    let s: String = s.chars().take(180).collect();
    if s.is_empty() { "download".into() } else { s }
}

fn name_from(resp: &reqwest::Response) -> String {
    if let Some(cd) = resp.headers().get(header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()) {
        for part in cd.split(';').map(str::trim) {
            if let Some(v) = part.strip_prefix("filename*=") {
                let v = v.split("''").nth(1).unwrap_or(v);
                if let Ok(d) = percent_encoding::percent_decode_str(v).decode_utf8() {
                    return sanitize(&d);
                }
            }
        }
        for part in cd.split(';').map(str::trim) {
            if let Some(v) = part.strip_prefix("filename=") {
                return sanitize(v.trim_matches('"'));
            }
        }
    }
    let last = resp.url().path_segments().and_then(|s| s.filter(|x| !x.is_empty()).last()).unwrap_or("");
    let dec = percent_encoding::percent_decode_str(last).decode_utf8_lossy();
    sanitize(&dec)
}

fn unique(dir: &std::path::Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..1000).map(|n| format!("{stem} ({n}){ext}")).find(|n| !dir.join(n).exists()).unwrap_or_else(|| format!("{stem}-{}{ext}", crate::db::now()))
}

async fn run_fetch(app: &App, id: i64, url: reqwest::Url, token: CancellationToken, resume: bool) -> Result<()> {
    let dir = app.cfg.downloads();
    // Resume: continue the partial file with a Range request when the server allows it.
    let prev = if resume { app.db.fetch_get(id).map(|r| r.name).filter(|n| !n.is_empty()) } else { None };
    let offset = prev.as_ref().and_then(|n| std::fs::metadata(dir.join(format!(".{n}.part"))).ok()).map(|m| m.len()).unwrap_or(0);
    let mut req = app.http.get(url);
    if offset > 0 {
        req = req.header(header::RANGE, format!("bytes={offset}-"));
    }
    let resp = tokio::select! {
        r = req.send() => r?,
        _ = token.cancelled() => bail!("cancelled"),
    };
    let resp = resp.error_for_status()?;
    if let Some(addr) = resp.remote_addr() {
        if !net::is_public(addr.ip()) {
            bail!("blocked address");
        }
    }
    let append = offset > 0 && resp.status() == StatusCode::PARTIAL_CONTENT;
    let name = match (&prev, append) {
        (Some(n), true) => n.clone(),
        _ => {
            if let Some(n) = &prev {
                let _ = std::fs::remove_file(dir.join(format!(".{n}.part")));
            }
            unique(&dir, &name_from(&resp))
        }
    };
    let start = if append { offset } else { 0 };
    let size = resp.content_length().map(|n| (n + start) as i64);
    let room = app.cfg.quota_bytes.saturating_sub(used_bytes(&dir));
    if let Some(s) = size {
        // The partial file already counts in `used_bytes`; only what is left must fit.
        let left = (s as u64).saturating_sub(start);
        if left > room {
            bail!("file is larger than the remaining quota");
        }
        if left.saturating_add(app.cfg.min_free_bytes / 2) > free_bytes(&dir) {
            bail!("not enough disk space");
        }
    }
    app.db.fetch_update(id, &name, size, start as i64);
    if let Some(h) = resp.url().host_str() {
        app.db.fetch_info(id, h);
    }
    info!("fetch {id}: {name}");
    let part = dir.join(format!(".{name}.part"));
    let mut f = if append {
        tokio::fs::OpenOptions::new().append(true).open(&part).await?
    } else {
        tokio::fs::File::create(&part).await?
    };
    let mut body = resp.bytes_stream();
    let mut done: u64 = start;
    let mut last = std::time::Instant::now();
    let res: Result<()> = async {
        loop {
            let chunk = tokio::select! {
                c = body.next() => c,
                _ = token.cancelled() => bail!("cancelled"),
            };
            let Some(chunk) = chunk else { break };
            let chunk = chunk?;
            f.write_all(&chunk).await?;
            done += chunk.len() as u64;
            if done - start > room {
                bail!("quota reached");
            }
            if last.elapsed() > Duration::from_millis(700) {
                last = std::time::Instant::now();
                app.db.fetch_update(id, &name, size, done as i64);
            }
        }
        f.flush().await?;
        Ok(())
    }
    .await;
    if let Err(e) = res {
        // Keep the partial file: the download can resume from here.
        let _ = f.flush().await;
        app.db.fetch_update(id, &name, size, done as i64);
        return Err(e);
    }
    app.db.fetch_update(id, &name, size, done as i64);
    tokio::fs::rename(&part, dir.join(&name)).await.map_err(|e| anyhow!("save: {e}"))?;
    Ok(())
}

/// Every 15 s: stop Chrome downloads that would fill the disk or quota. Every hour: delete old files.
pub async fn janitor(app: Arc<App>) {
    let dir = app.cfg.downloads();
    let mut tick = 0u64;
    loop {
        let low_disk = free_bytes(&dir) < app.cfg.min_free_bytes / 2;
        let over = used_bytes(&dir) > app.cfg.quota_bytes;
        if low_disk || over {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.ends_with(".crdownload") || n.ends_with(".part") {
                        warn!("removing {n}: {}", if low_disk { "disk almost full" } else { "quota exceeded" });
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
        if tick % 240 == 0 {
            let max_age = Duration::from_secs(app.cfg.keep_days * 86400);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|a| a > max_age).unwrap_or(false);
                    let is_file = e.metadata().map(|m| m.is_file()).unwrap_or(false);
                    if old && is_file {
                        info!("removing old download {:?}", e.file_name());
                        let _ = std::fs::remove_file(e.path());
                        crate::video::remove_meta(&app, &e.file_name().to_string_lossy());
                    }
                }
            }
            app.db.fetch_cleanup(crate::db::now() - (app.cfg.keep_days as i64) * 86400);
            // Partial data of jobs left paused or failed for longer than the keep period.
            for sub in [".yt-tmp", ".torrents"] {
                if let Ok(rd) = std::fs::read_dir(dir.join(sub)) {
                    for e in rd.flatten() {
                        let id: i64 = e.file_name().to_string_lossy().parse().unwrap_or(-1);
                        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|a| a > max_age).unwrap_or(false);
                        if old && !app.fetches.running(id) {
                            info!("removing abandoned partial data {sub}/{id}");
                            let _ = std::fs::remove_dir_all(e.path());
                        }
                    }
                }
            }
        }
        tick += 1;
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitize_names() {
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize(".hidden"), "hidden");
        assert_eq!(sanitize(""), "download");
        assert_eq!(sanitize("a:b.zip"), "a_b.zip");
    }
}
