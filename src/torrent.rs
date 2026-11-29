//! Torrent downloads (video files only) with aria2. Finished videos land in the downloads folder,
//! converted to MP4 when that is a quick copy, so the watch page can play them.
use crate::auth::Authed;
use crate::video::Meta;
use crate::{files, App};
use anyhow::{anyhow, bail, Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const VIDEO_EXT: &[&str] = &["mp4", "mkv", "webm", "m4v", "mov", "avi"];

#[derive(Deserialize)]
pub struct TorrentReq {
    /// A magnet link or the address of a .torrent file.
    link: Option<String>,
    /// A .torrent file, base64.
    file: Option<String>,
}

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg}))).into_response()
}

pub async fn start(_: Authed, State(app): State<Arc<App>>, Json(req): Json<TorrentReq>) -> Response {
    let link = req.link.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    let file = match req.file.as_deref().map(|f| base64::engine::general_purpose::STANDARD.decode(f.split(',').next_back().unwrap_or(f))) {
        Some(Ok(b)) if b.len() < 8 << 20 && b.first() == Some(&b'd') => Some(b),
        Some(_) => return bad("That file is not a .torrent file."),
        None => None,
    };
    if link.is_none() && file.is_none() {
        return bad("Paste a magnet link or a .torrent address, or choose a .torrent file.");
    }
    if let Some(l) = &link {
        if !l.starts_with("magnet:?") {
            match reqwest::Url::parse(l) {
                Ok(u) if crate::net::url_allowed(&u) => {}
                _ => return bad("Paste a magnet link (magnet:?…) or a public http(s) address of a .torrent file."),
            }
        }
    }
    let dir = app.cfg.downloads();
    if files::free_bytes(&dir) < app.cfg.min_free_bytes {
        return bad("The server is low on disk space. Delete some videos first.");
    }
    let label = link.clone().unwrap_or_else(|| "Uploaded .torrent".into());
    let id = match app.db.fetch_add(&label.chars().take(500).collect::<String>()) {
        Ok(id) => id,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let token = CancellationToken::new();
    app.fetches.insert(id, token.clone());
    let app2 = app.clone();
    tokio::spawn(async move {
        let tmp = app2.cfg.downloads().join(".torrents").join(id.to_string());
        match run(&app2, id, link, file, &tmp, token).await {
            Ok(n) => app2.db.fetch_finish(id, "done", Some(&format!("{n} video file(s) saved"))),
            Err(e) => {
                warn!("torrent {id}: {e:#}");
                app2.db.fetch_finish(id, "failed", Some(&e.to_string()));
            }
        }
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        app2.fetches.remove(id);
    });
    Json(serde_json::json!({"id": id})).into_response()
}

struct Entry {
    index: u32,
    path: String,
    size: u64,
}

/// Parse `aria2c -S` output: "  1|./dir/file.mkv" followed by "   |1.4GiB (1,503,238,553)".
fn parse_listing(out: &str) -> Vec<Entry> {
    let mut v = Vec::new();
    let mut pending: Option<(u32, String)> = None;
    for line in out.lines() {
        let Some((a, b)) = line.split_once('|') else { continue };
        let a = a.trim();
        if let Ok(i) = a.parse::<u32>() {
            pending = Some((i, b.trim().trim_start_matches("./").to_string()));
        } else if a.is_empty() {
            if let Some((i, p)) = pending.take() {
                let size = b.rsplit_once('(').map(|(_, n)| n.trim_end_matches(')').replace(',', "")).and_then(|n| n.parse().ok()).unwrap_or(0);
                v.push(Entry { index: i, path: p, size });
            }
        }
    }
    v
}

fn ext_of(p: &str) -> String {
    Path::new(p).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

async fn run(app: &App, id: i64, link: Option<String>, file: Option<Vec<u8>>, tmp: &Path, token: CancellationToken) -> Result<usize> {
    tokio::fs::create_dir_all(tmp).await?;
    app.db.fetch_update(id, "Reading the torrent…", None, 0);

    // 1. Get the .torrent file.
    let torrent = tmp.join("meta.torrent");
    match (link.as_deref(), file) {
        (_, Some(b)) => tokio::fs::write(&torrent, b).await?,
        (Some(l), None) if l.starts_with("magnet:?") => {
            app.db.fetch_update(id, "Finding peers for this magnet link…", None, 0);
            let mut c = Command::new("aria2c");
            c.args(["--bt-metadata-only=true", "--bt-save-metadata=true", "--enable-color=false", "--console-log-level=error", "--summary-interval=0", "--quiet=true"])
                .arg(format!("--dir={}", tmp.display()))
                .arg(l)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let mut child = c.spawn().context("aria2 is not installed")?;
            tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(180), child.wait()) => {
                    if r.is_err() { bail!("No peers answered for this magnet link within 3 minutes."); }
                }
                _ = token.cancelled() => bail!("cancelled"),
            }
            let mut found = None;
            let mut rd = tokio::fs::read_dir(tmp).await?;
            while let Some(e) = rd.next_entry().await? {
                if e.path().extension().and_then(|x| x.to_str()) == Some("torrent") {
                    found = Some(e.path());
                }
            }
            let f = found.ok_or_else(|| anyhow!("The magnet link's details could not be found."))?;
            tokio::fs::rename(f, &torrent).await?;
        }
        (Some(l), None) => {
            let r = app.http.get(l).timeout(Duration::from_secs(30)).send().await?.error_for_status()?;
            let b = r.bytes().await?;
            if b.len() > 8 << 20 || b.first() != Some(&b'd') {
                bail!("That address is not a .torrent file.");
            }
            tokio::fs::write(&torrent, &b).await?;
        }
        (None, None) => bail!("nothing to download"),
    }

    // 2. Keep only the video files (skip samples when there is a real video).
    let out = Command::new("aria2c").arg("-S").arg(&torrent).output().await?;
    let listing = String::from_utf8_lossy(&out.stdout);
    let entries = parse_listing(&listing);
    let mut videos: Vec<&Entry> = entries.iter().filter(|e| VIDEO_EXT.contains(&ext_of(&e.path).as_str()) && e.size > 0).collect();
    if videos.iter().any(|e| !e.path.to_lowercase().contains("sample")) {
        videos.retain(|e| !e.path.to_lowercase().contains("sample"));
    }
    if videos.is_empty() {
        bail!("This torrent has no video files.");
    }
    let total: u64 = videos.iter().map(|e| e.size).sum();
    let name = listing
        .lines()
        .find_map(|l| l.strip_prefix("Name: "))
        .map(String::from)
        .unwrap_or_else(|| videos[0].path.split('/').next().unwrap_or("Torrent").to_string());
    let dir = app.cfg.downloads();
    let room = app.cfg.quota_bytes.saturating_sub(files::used_bytes(&dir));
    if total > room {
        bail!("The videos are {:.1} GB, more than the {:.1} GB left in the download quota.", total as f64 / 1e9, room as f64 / 1e9);
    }
    if total + app.cfg.min_free_bytes / 2 > files::free_bytes(&dir) {
        bail!("Not enough free disk space on the server for {:.1} GB.", total as f64 / 1e9);
    }
    app.db.fetch_update(id, &name, Some(total as i64), 0);
    info!("torrent {id}: {name}, {} video file(s), {total} bytes", videos.len());

    // 3. Download, pieces in order, no seeding afterwards.
    let data = tmp.join("data");
    let select = videos.iter().map(|e| e.index.to_string()).collect::<Vec<_>>().join(",");
    let mut child = Command::new("aria2c")
        .arg(format!("--dir={}", data.display()))
        .arg(format!("--select-file={select}"))
        .args([
            "--seed-time=0",
            "--bt-remove-unselected-file=true",
            "--file-allocation=none",
            "--stream-piece-selector=inorder",
            "--max-overall-upload-limit=256K",
            "--bt-max-peers=80",
            "--enable-color=false",
            "--summary-interval=1",
            "--console-log-level=error",
            "--show-console-readout=true",
        ])
        .arg(&torrent)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut buf = vec![0u8; 8192];
    let mut text = String::new();
    let mut last = Instant::now();
    loop {
        let n = tokio::select! {
            r = stdout.read(&mut buf) => r?,
            _ = token.cancelled() => { let _ = child.kill().await; bail!("cancelled") }
        };
        if n == 0 {
            break;
        }
        text.push_str(&String::from_utf8_lossy(&buf[..n]));
        // Readout: "[#2089b0 400MiB/1.4GiB(27%) CN:44 SD:12 DL:12MiB ETA:1m20s]"
        if let Some(start) = text.rfind("[#") {
            let seg = &text[start..];
            if let Some(end) = seg.find(']') {
                let r = &seg[..end];
                if let Some(pct) = r.split('(').nth(1).and_then(|x| x.split('%').next()).and_then(|x| x.parse::<f64>().ok()) {
                    let done = (total as f64 * pct / 100.0) as i64;
                    let speed = r.split("DL:").nth(1).map(|x| x.split_whitespace().next().unwrap_or("")).unwrap_or("");
                    let peers = r.split("CN:").nth(1).map(|x| x.split_whitespace().next().unwrap_or("")).unwrap_or("0");
                    if last.elapsed() > Duration::from_millis(800) {
                        last = Instant::now();
                        app.db.fetch_update(id, &format!("{name} · {speed}/s · {peers} peers"), Some(total as i64), done);
                    }
                }
                text = text[start + end..].to_string();
            }
        }
        if text.len() > 64 * 1024 {
            text.clear();
        }
    }
    let st = child.wait().await?;
    if !st.success() {
        bail!("The torrent download failed (aria2 code {}).", st.code().unwrap_or(-1));
    }

    // 4. Move the videos into the library, as MP4 when that is a quick copy.
    app.db.fetch_update(id, &format!("{name} · preparing for playback"), Some(total as i64), total as i64);
    let mut saved = 0;
    for e in &videos {
        let src = data.join(&e.path);
        if !src.exists() {
            continue;
        }
        let base = Path::new(&e.path).file_stem().and_then(|s| s.to_str()).unwrap_or("video").to_string();
        let out_name = unique(&dir, &files::sanitize(&format!("{base}.mp4")));
        let out_path = dir.join(&out_name);
        let final_name = if ext_of(&e.path) == "mp4" || ext_of(&e.path) == "webm" {
            let keep = unique(&dir, &files::sanitize(Path::new(&e.path).file_name().and_then(|s| s.to_str()).unwrap_or("video.mp4")));
            tokio::fs::rename(&src, dir.join(&keep)).await.or_else(|_| std::fs::copy(&src, dir.join(&keep)).map(|_| ()))?;
            keep
        } else if remux(&src, &out_path).await.is_ok() {
            out_name
        } else {
            // Not convertible without re-encoding: keep the original file for download.
            let keep = unique(&dir, &files::sanitize(Path::new(&e.path).file_name().and_then(|s| s.to_str()).unwrap_or("video")));
            tokio::fs::rename(&src, dir.join(&keep)).await.or_else(|_| std::fs::copy(&src, dir.join(&keep)).map(|_| ()))?;
            keep
        };
        write_meta(app, &final_name, &base).await;
        saved += 1;
    }
    info!("torrent {id}: saved {saved} video file(s)");
    Ok(saved)
}

fn unique(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    (1..1000).map(|n| format!("{stem} ({n}).{ext}")).find(|n| !dir.join(n).exists()).unwrap_or_else(|| name.to_string())
}

async fn probe(path: &Path, args: &[&str]) -> String {
    Command::new("ffprobe")
        .args(["-v", "error"])
        .args(args)
        .arg(path)
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// MKV/AVI/MOV to MP4 without touching the picture. Audio is converted to AAC only when the
/// browser can't play it (AC-3, DTS…). Fails when the video itself would need re-encoding.
async fn remux(src: &Path, dst: &Path) -> Result<()> {
    let v = probe(src, &["-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).await;
    if !["h264", "hevc", "av1", "vp9"].contains(&v.as_str()) {
        bail!("video codec {v} needs re-encoding");
    }
    let a = probe(src, &["-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).await;
    let acopy = ["aac", "mp3", "opus", "flac"].contains(&a.as_str());
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"]).arg(src);
    c.args(["-map", "0:v:0", "-map", "0:a:0?", "-c:v", "copy"]);
    if v == "hevc" {
        c.args(["-tag:v", "hvc1"]);
    }
    if acopy {
        c.args(["-c:a", "copy"]);
    } else {
        c.args(["-c:a", "aac", "-b:a", "192k", "-ac", "2"]);
    }
    let tmp = dst.with_extension("part.mp4");
    let st = c.args(["-movflags", "+faststart", "-y"]).arg(&tmp).stdout(Stdio::null()).stderr(Stdio::null()).status().await?;
    if !st.success() {
        let _ = tokio::fs::remove_file(&tmp).await;
        bail!("ffmpeg failed");
    }
    tokio::fs::rename(&tmp, dst).await?;
    let _ = tokio::fs::remove_file(src).await;
    Ok(())
}

/// Title, duration, size and a thumbnail taken from the video, for the watch page.
async fn write_meta(app: &App, name: &str, base: &str) {
    let path = app.cfg.downloads().join(name);
    let duration = probe(&path, &["-show_entries", "format=duration", "-of", "csv=p=0"]).await.parse::<f64>().ok();
    let wh = probe(&path, &["-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"]).await;
    let mut it = wh.split(',').map(|x| x.parse::<u64>().ok());
    let (width, height) = (it.next().flatten(), it.next().flatten());
    let mdir = crate::video::meta_dir(app);
    let _ = tokio::fs::create_dir_all(&mdir).await;
    let tname = format!("{name}.jpg");
    let at = duration.map(|d| d * 0.12).unwrap_or(30.0);
    let thumb_ok = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-ss", &format!("{at:.1}"), "-i"])
        .arg(&path)
        .args(["-frames:v", "1", "-vf", "scale=480:-2", "-y"])
        .arg(mdir.join(&tname))
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    let title = base.replace(['.', '_'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let meta = Meta {
        title,
        site: Some("Torrent".into()),
        duration,
        width,
        height,
        thumb: thumb_ok.then_some(tname),
        fetched_at: crate::db::now(),
        ..Default::default()
    };
    if let Ok(b) = serde_json::to_vec(&meta) {
        let _ = tokio::fs::write(mdir.join(format!("{name}.json")), b).await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn listing() {
        let out = "idx|path/length\n===+======\n  1|./Big.Movie/Big.Movie.2019.mkv\n   |1.4GiB (1,503,238,553)\n---+------\n  2|./Big.Movie/Sample/sample.mkv\n   |20MiB (20,971,520)\n  3|./Big.Movie/info.nfo\n   |1KiB (1,024)\n";
        let v = super::parse_listing(out);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].index, 1);
        assert_eq!(v[0].path, "Big.Movie/Big.Movie.2019.mkv");
        assert_eq!(v[0].size, 1_503_238_553);
        assert_eq!(v[2].size, 1024);
    }
}
