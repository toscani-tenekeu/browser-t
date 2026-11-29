//! "Watch in HD": fetch the original video of a page with yt-dlp at server speed, then the viewer
//! plays the file in their own browser's player (buffered, full quality, no live re-encoding).
use crate::auth::Authed;
use crate::input::InEv;
use crate::{files, net, App};
use anyhow::{bail, Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

#[derive(Deserialize)]
pub struct VideoReq {
    /// Page URL; when missing, the address of the tab open in the remote browser is used.
    url: Option<String>,
    /// Highest picture height: 480, 720, 1080 or 1440.
    height: Option<u32>,
}

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg}))).into_response()
}

pub async fn start(_: Authed, State(app): State<Arc<App>>, Json(req): Json<VideoReq>) -> Response {
    let url = match req.url.filter(|u| !u.trim().is_empty()) {
        Some(u) => u.trim().to_string(),
        None => {
            // Copy the address bar of the remote Chrome and read it from the clipboard.
            let seq = app.clip.remote_seq();
            app.input.send(InEv::CopyUrl);
            match app.clip.wait_remote(seq, Duration::from_millis(2500)).await {
                Some(t) => t.trim().to_string(),
                None => return bad("Could not read the address of the open tab. Click on the page and try again."),
            }
        }
    };
    let Ok(parsed) = reqwest::Url::parse(&url) else { return bad("The open tab is not a web page with a video.") };
    if !net::url_allowed(&parsed) {
        return bad("Only public http and https pages can be used.");
    }
    let dir = app.cfg.downloads();
    if files::free_bytes(&dir) < app.cfg.min_free_bytes {
        return bad("The server is low on disk space. Delete some files first.");
    }
    let room = app.cfg.quota_bytes.saturating_sub(files::used_bytes(&dir));
    if room < 50 << 20 {
        return bad("The download quota is full. Delete some files first.");
    }
    let height = match req.height.unwrap_or(1080) {
        h if h <= 480 => 480,
        h if h <= 720 => 720,
        h if h <= 1080 => 1080,
        _ => 1440,
    };
    let id = match app.db.fetch_add(parsed.as_str()) {
        Ok(id) => id,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let token = CancellationToken::new();
    app.fetches.insert(id, token.clone());
    let app2 = app.clone();
    tokio::spawn(async move {
        match run(&app2, id, parsed.as_str(), height, room, token).await {
            Ok(()) => app2.db.fetch_finish(id, "done", None),
            Err(e) => {
                warn!("video {id}: {e:#}");
                app2.db.fetch_finish(id, "failed", Some(&e.to_string()));
            }
        }
        app2.fetches.remove(id);
    });
    Json(serde_json::json!({"id": id, "url": url})).into_response()
}

async fn run(app: &App, id: i64, url: &str, height: u32, room: u64, token: CancellationToken) -> Result<()> {
    let dir = app.cfg.downloads();
    let tmp = dir.join(".yt-tmp");
    let _ = std::fs::create_dir_all(&tmp);
    app.db.fetch_update(id, "Getting video information…", None, 0);
    info!("video {id}: {url} (up to {height}p)");
    let mut child = Command::new(std::env::var("BT_YTDLP").unwrap_or_else(|_| "yt-dlp".into()))
        .args(["--no-playlist", "--newline", "--progress", "--quiet", "--no-warnings", "--no-mtime"])
        .args(["--js-runtimes", "node"])
        .arg("--cookies-from-browser")
        .arg(format!("chrome:{}", app.cfg.profile().display()))
        // Direct files only (no HLS), best codec first (AV1, VP9, then H.264), stereo AAC audio.
        .args(["-f", "bv*[protocol=https]+ba[protocol=https][audio_channels<=2]/bv*[protocol=https]+ba[protocol=https]/b[protocol=https]/b"])
        .args(["-S", &format!("res:{height},fps,vcodec,ch:2,acodec:aac")])
        .args(["--merge-output-format", "mp4"])
        .args(["--max-filesize", &room.to_string()])
        .arg("-P")
        .arg(&dir)
        .arg("-P")
        .arg(format!("temp:{}", tmp.display()))
        .args(["-o", "%(title).120B [%(id)s].%(ext)s", "--windows-filenames"])
        .args(["--progress-template", "download:BT %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"])
        .args(["--print", "before_dl:BTNAME %(title).120B"])
        .args(["--print", "after_move:BTFILE %(filepath)s"])
        .arg("--")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("yt-dlp is not installed")?;

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let err_task = tokio::spawn(async move {
        let mut last = String::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if l.starts_with("ERROR") || last.is_empty() {
                last = l;
            }
        }
        last
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut title = String::new();
    let mut file: Option<String> = None;
    // yt-dlp downloads video then audio; add finished parts so progress only moves forward.
    let (mut base, mut part_total, mut part_done) = (0i64, 0i64, 0i64);
    let mut last = Instant::now();
    loop {
        let line = tokio::select! {
            l = lines.next_line() => l?,
            _ = token.cancelled() => { let _ = child.kill().await; bail!("cancelled") }
        };
        let Some(line) = line else { break };
        if let Some(t) = line.strip_prefix("BTNAME ") {
            title = t.to_string();
            app.db.fetch_update(id, &title, None, 0);
        } else if let Some(f) = line.strip_prefix("BTFILE ") {
            file = Some(f.to_string());
        } else if let Some(p) = line.strip_prefix("BT ") {
            let v: Vec<i64> = p.split_whitespace().map(|x| x.parse::<f64>().map(|f| f as i64).unwrap_or(0)).collect();
            let (done, total) = (v.first().copied().unwrap_or(0), v.get(1).copied().filter(|t| *t > 0).or(v.get(2).copied()).unwrap_or(0));
            if done < part_done {
                base += part_total.max(part_done); // next stream started
            }
            part_done = done;
            part_total = total;
            if last.elapsed() > Duration::from_millis(500) {
                last = Instant::now();
                let size = if total > 0 { Some(base + total) } else { None };
                app.db.fetch_update(id, &title, size, base + done);
            }
        }
    }
    let status = child.wait().await?;
    let err = err_task.await.unwrap_or_default();
    if !status.success() {
        let msg = err.trim_start_matches("ERROR: ").trim();
        let msg = if msg.contains("Unsupported URL") {
            "No video was found on this page.".to_string()
        } else if msg.contains("larger than max-filesize") {
            "The video is larger than the remaining download quota.".to_string()
        } else if msg.is_empty() {
            "The video could not be fetched.".to_string()
        } else {
            msg.chars().take(200).collect()
        };
        bail!(msg);
    }
    let path = file.context("yt-dlp did not report a file")?;
    let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let size = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);
    app.db.fetch_update(id, &name, Some(size), size);
    info!("video {id}: saved {name} ({size} bytes)");
    Ok(())
}
