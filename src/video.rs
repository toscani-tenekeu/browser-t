//! "Watch in HD": fetch the original video of a page with yt-dlp at server speed and let the viewer
//! play it in their own browser's player.
//!
//! To start fast, the video and audio streams download in parallel (yt-dlp, full speed) while
//! ffmpeg follows the growing files and writes a fragmented MP4 that the browser plays right away
//! (`/api/video/{id}/live`). When the download ends, a normal MP4 with full seeking replaces it.
use crate::auth::Authed;
use crate::input::InEv;
use crate::{files, net, App};
use anyhow::{anyhow, bail, Context, Result};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// What the watch page shows about a video. Saved next to the file as `.meta/<file>.json`.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Meta {
    pub title: String,
    pub uploader: Option<String>,
    pub channel_url: Option<String>,
    pub site: Option<String>,
    pub webpage_url: Option<String>,
    pub duration: Option<f64>,
    pub view_count: Option<u64>,
    pub like_count: Option<u64>,
    pub upload_date: Option<String>,
    pub description: Option<String>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub fps: Option<f64>,
    pub vcodec: Option<String>,
    /// File name of the saved thumbnail inside `.meta/`.
    pub thumb: Option<String>,
    pub fetched_at: i64,
    /// Sound tracks re-encoded to AAC (inside `.meta/`) when the file's own audio
    /// can't be played by browsers (AC-3, E-AC-3, DTS…).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AudioTrack>,
    /// Picture heights the source offers (e.g. 2160, 1080, 720…), for the quality menu.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heights: Vec<u64>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct AudioTrack {
    pub lang: String,
    pub label: String,
    pub file: String,
}

/// Audio formats every browser plays.
const BROWSER_AUDIO: &[&str] = &["aac", "mp3", "opus", "vorbis", "flac"];

/// When the file's audio can't play in a browser, re-encode each audio track (up to 4)
/// to stereo AAC next to its metadata. Returns the tracks, or none when not needed.
pub async fn prepare_audio(app: &App, name: &str) -> Vec<AudioTrack> {
    let path = app.cfg.downloads().join(name);
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index,codec_name:stream_tags=language,title", "-of", "json"])
        .arg(&path)
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    if streams.is_empty() || streams.iter().all(|s| BROWSER_AUDIO.contains(&s["codec_name"].as_str().unwrap_or(""))) {
        return Vec::new();
    }
    let dir = meta_dir(app);
    let _ = tokio::fs::create_dir_all(&dir).await;
    let mut tracks = Vec::new();
    for (i, st) in streams.iter().take(4).enumerate() {
        let lang = st["tags"]["language"].as_str().unwrap_or("und").to_string();
        let file = format!("{name}.a{i}.m4a");
        let tmp = dir.join(format!("{file}.part"));
        let ok = Command::new("nice")
            .args(["-n", "15", "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&path)
            .args(["-map", &format!("0:a:{i}"), "-vn", "-sn", "-c:a", "aac", "-b:a", "160k", "-ac", "2", "-movflags", "+faststart", "-f", "mp4", "-y"])
            .arg(&tmp)
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if ok && tokio::fs::rename(&tmp, dir.join(&file)).await.is_ok() {
            let label = match lang.as_str() {
                "fre" | "fra" | "fr" => "Français".to_string(),
                "eng" | "en" => "English".to_string(),
                "spa" | "es" => "Español".to_string(),
                "ger" | "deu" | "de" => "Deutsch".to_string(),
                "ita" | "it" => "Italiano".to_string(),
                "por" | "pt" => "Português".to_string(),
                "und" => format!("Track {}", i + 1),
                other => other.to_uppercase(),
            };
            tracks.push(AudioTrack { lang, label, file });
        } else {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
    }
    tracks
}

/// Re-encode a saved video's sound for the browser (for files saved before this existed).
pub async fn audio_prepare(_: Authed, State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if name.contains('/') || name.starts_with('.') || !app.cfg.downloads().join(&name).is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut meta = read_meta(&app, &name).unwrap_or_else(|| Meta { title: name.clone(), fetched_at: crate::db::now(), ..Default::default() });
    if !meta.audio.is_empty() {
        return Json(&meta.audio).into_response();
    }
    let tracks = prepare_audio(&app, &name).await;
    meta.audio = tracks.clone();
    let _ = tokio::fs::write(meta_dir(&app).join(format!("{name}.json")), serde_json::to_vec(&meta).unwrap_or_default()).await;
    Json(tracks).into_response()
}

/// Serve a sound track made by `prepare_audio` (with Range, for seeking).
pub async fn audio_file(_: Authed, State(app): State<Arc<App>>, Path(file): Path<String>, req: axum::extract::Request) -> Response {
    if file.contains('/') || file.starts_with('.') || !file.ends_with(".m4a") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = meta_dir(&app).join(&file);
    if !path.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    use tower::ServiceExt;
    match tower_http::services::ServeFile::new_with_mime(&path, &"audio/mp4".parse().unwrap()).oneshot(req).await {
        Ok(r) => r.map(Body::new).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Clone, Serialize, Default)]
pub struct JobState {
    /// info | downloading | finishing | done | failed
    pub status: String,
    pub error: Option<String>,
    pub meta: Option<Meta>,
    pub done: u64,
    pub size: u64,
    /// The live (fragmented) stream can be played.
    pub live: bool,
    /// Final file name in the downloads folder.
    pub file: Option<String>,
    /// A live broadcast (Twitch, YouTube Live): played straight from the source, not saved.
    pub is_live: bool,
    /// MSE codec string for the live stream, e.g. `avc1.4D401F,mp4a.40.2`.
    pub codecs: Option<String>,
}

#[derive(Clone)]
struct LiveSrc {
    /// Stream (HLS) address chosen by yt-dlp, and the HTTP headers it needs.
    url: String,
    headers: Vec<(String, String)>,
    /// Channel page, for Streamlink.
    page: String,
    twitch: bool,
    height: u32,
    /// Picture rate of the chosen format (Twitch names qualities like "720p30").
    fps: u32,
}

#[derive(Default)]
pub struct Jobs(Mutex<HashMap<i64, Arc<Job>>>);

pub struct Job {
    state: Mutex<JobState>,
    live_path: PathBuf,
    /// ffmpeg has finished writing the live stream.
    live_done: std::sync::atomic::AtomicBool,
    /// For live broadcasts: where and how to read the stream.
    live_src: Mutex<Option<LiveSrc>>,
}

impl Job {
    fn set(&self, f: impl FnOnce(&mut JobState)) {
        f(&mut self.state.lock().unwrap());
    }
    fn get(&self) -> JobState {
        self.state.lock().unwrap().clone()
    }
}

impl Jobs {
    fn get(&self, id: i64) -> Option<Arc<Job>> {
        self.0.lock().unwrap().get(&id).cloned()
    }
}

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg}))).into_response()
}

pub fn meta_dir(app: &App) -> PathBuf {
    app.cfg.downloads().join(".meta")
}

/// Remove a video's saved metadata and thumbnail.
pub fn remove_meta(app: &App, file: &str) {
    let dir = meta_dir(app);
    if let Some(m) = read_meta(app, file) {
        if let Some(t) = m.thumb {
            let _ = std::fs::remove_file(dir.join(t));
        }
        for a in m.audio {
            let _ = std::fs::remove_file(dir.join(a.file));
        }
    }
    let _ = std::fs::remove_file(dir.join(format!("{file}.json")));
}

fn read_meta(app: &App, file: &str) -> Option<Meta> {
    let b = std::fs::read(meta_dir(app).join(format!("{file}.json"))).ok()?;
    serde_json::from_slice(&b).ok()
}

#[derive(Deserialize)]
pub struct VideoReq {
    /// "tab" (address of the open tab), "clipboard" (last link copied in the remote browser) or "url".
    source: Option<String>,
    url: Option<String>,
    /// Highest picture height: 480, 720, 1080 or 1440.
    height: Option<u32>,
    /// "Auto" quality: the most the viewer's connection can carry, in kbit/s (video + audio).
    max_kbps: Option<u32>,
}

pub async fn start(_: Authed, State(app): State<Arc<App>>, Json(req): Json<VideoReq>) -> Response {
    let source = req.source.as_deref().unwrap_or(if req.url.is_some() { "url" } else { "tab" });
    let url = match source {
        "url" => req.url.unwrap_or_default().trim().to_string(),
        "clipboard" => match app.clip.remote_text() {
            Some(t) => t.trim().to_string(),
            None => return bad("Nothing was copied in the browser yet. Right-click a video or post and choose \"Copy link\"."),
        },
        _ => {
            // Copy the address bar of the remote Chrome and read it from the clipboard.
            let seq = app.clip.remote_seq();
            app.input.send(InEv::CopyUrl);
            match app.clip.wait_remote(seq, Duration::from_millis(2500)).await {
                Some(t) => t.trim().to_string(),
                None => return bad("Could not read the address of the open tab. Click on the page and try again."),
            }
        }
    };
    let Ok(parsed) = reqwest::Url::parse(&url) else {
        return bad(if source == "clipboard" { "The copied text is not a link." } else { "The open tab is not a web page with a video." });
    };
    if !net::url_allowed(&parsed) {
        return bad("Only public http and https pages can be used.");
    }
    let dir = app.cfg.downloads();
    if files::free_bytes(&dir) < app.cfg.min_free_bytes {
        return bad("The server is low on disk space. Delete some videos first.");
    }
    let room = app.cfg.quota_bytes.saturating_sub(files::used_bytes(&dir));
    if room < 50 << 20 {
        return bad("The download quota is full. Delete some videos first.");
    }
    let max_kbps = req.max_kbps.filter(|k| *k >= 200);
    // Any height from 144p to 4K; yt-dlp picks the closest the source offers.
    let height = req.height.unwrap_or(if max_kbps.is_some() { 1440 } else { 1080 }).clamp(144, 2160);
    let id = match app.db.fetch_add(parsed.as_str(), "video") {
        Ok(id) => id,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    app.db.fetch_set(id, "opts", &serde_json::json!({"height": height, "max_kbps": max_kbps}).to_string());
    spawn(app, id, parsed.to_string(), height, max_kbps);
    Json(serde_json::json!({"id": id, "url": url})).into_response()
}

/// Resume a paused or failed video: yt-dlp continues its partial files.
pub fn resume(app: Arc<App>, id: i64, row: &crate::db::FetchRow) {
    let o: Value = row.opts.as_deref().and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
    let height = o["height"].as_u64().map(|h| h as u32).unwrap_or(1080);
    let max_kbps = o["max_kbps"].as_u64().map(|k| k as u32);
    spawn(app, id, row.url.clone(), height, max_kbps);
}

fn spawn(app: Arc<App>, id: i64, url: String, height: u32, max_kbps: Option<u32>) {
    let dir = app.cfg.downloads();
    let room = app.cfg.quota_bytes.saturating_sub(files::used_bytes(&dir));
    let tmp = dir.join(".yt-tmp").join(id.to_string());
    let job = Arc::new(Job {
        state: Mutex::new(JobState { status: "info".into(), ..Default::default() }),
        live_path: tmp.join("live.mp4"),
        live_done: Default::default(),
        live_src: Mutex::new(None),
    });
    app.videos.0.lock().unwrap().insert(id, job.clone());
    let token = CancellationToken::new();
    app.fetches.insert(id, token.clone());
    tokio::spawn(async move {
        let r = run(&app, &job, id, &url, height, max_kbps, room, &tmp, token).await;
        if let Err(e) = &r {
            let msg = e.to_string();
            job.set(|s| {
                s.status = "failed".into();
                s.error = Some(msg.clone());
            });
        }
        let ok = r.is_ok();
        files::job_ended(&app, id, r.map(|_| None)).await;
        let is_live = job.get().is_live;
        if !is_live {
            job.live_done.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        // Keep the job for a while so an open player can finish switching (hours for a broadcast).
        // A failed or paused job keeps its partial files to resume.
        let app3 = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(if is_live { 6 * 3600 } else { 600 })).await;
            app3.videos.0.lock().unwrap().remove(&id);
            if ok {
                let _ = tokio::fs::remove_dir_all(&tmp).await;
            }
        });
    });
}

/// Codecs every browser plays (AV1, VP9, H.264); H.265/HEVC only as a last resort.
const FORMAT: &str = "bv*[vcodec~='^(av01|vp0?9|avc1|h264)']+ba/b[vcodec~='^(av01|vp0?9|avc1|h264)']/bv*+ba/b";

fn ytdlp() -> Command {
    let mut c = Command::new(std::env::var("BT_YTDLP").unwrap_or_else(|_| "yt-dlp".into()));
    c.args(["--no-playlist", "--no-warnings", "--js-runtimes", "node"]);
    c
}

fn friendly(err: &str) -> String {
    let msg = err.trim_start_matches("ERROR: ").trim();
    let low = msg.to_lowercase();
    if low.contains("unsupported url") {
        "No video was found at this address. On a feed, right-click the post, choose \"Copy link\", then use \"Link copied in the browser\".".into()
    } else if low.contains("login") || low.contains("sign in") || low.contains("cookies") || low.contains("private") {
        format!("This site wants you to be signed in. Sign in once inside the remote browser, then try again. ({})", msg.chars().take(120).collect::<String>())
    } else if low.contains("larger than max-filesize") {
        "The video is larger than the remaining download quota.".into()
    } else if low.contains("offline") || low.contains("not currently live") || low.contains("will begin") || low.contains("premieres") {
        "This channel is not live right now.".into()
    } else if msg.is_empty() {
        "The video could not be fetched.".into()
    } else {
        msg.chars().take(220).collect()
    }
}

/// Number from a JSON value that may be an int or a float.
fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

#[allow(clippy::too_many_arguments)]
async fn run(app: &App, job: &Job, id: i64, url: &str, height: u32, max_kbps: Option<u32>, room: u64, tmp: &FsPath, token: CancellationToken) -> Result<()> {
    tokio::fs::create_dir_all(tmp).await?;
    let cookies = format!("chrome:{}", app.cfg.profile().display());
    let sort = format!("res:{height},fps,proto,vcodec,ch:2,acodec:aac");
    app.db.fetch_update(id, "Getting video information…", None, 0);
    info!("video {id}: {url} (up to {height}p{})", max_kbps.map(|k| format!(", {k} kbps")).unwrap_or_default());
    // With a bandwidth budget, keep only formats that fit it (video gets what audio leaves),
    // falling back to the normal choice when a site doesn't tell bitrates.
    let format = match max_kbps {
        Some(k) => {
            let v = k.saturating_sub(160).max(150);
            format!(
                "bv*[vcodec~='^(av01|vp0?9|avc1|h264)'][tbr<={v}]+ba/b[vcodec~='^(av01|vp0?9|avc1|h264)'][tbr<={k}]/bv*[tbr<={v}]+ba/b[tbr<={k}]/{FORMAT}"
            )
        }
        None => FORMAT.to_string(),
    };

    // 1. Extract information and pick the formats.
    let out = tokio::select! {
        o = ytdlp()
            .args(["-J", "--cookies-from-browser", &cookies, "-f", &format, "-S", &sort, "--", url])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output() => o.context("yt-dlp is not installed")?,
        _ = token.cancelled() => bail!("cancelled"),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.starts_with("ERROR")).unwrap_or(err.lines().last().unwrap_or(""));
        bail!(friendly(line));
    }
    let info: Value = serde_json::from_slice(&out.stdout).map_err(|_| anyhow!(friendly("")))?;
    if info.get("_type").and_then(|t| t.as_str()) == Some("playlist") {
        bail!("This address is a list of videos. Open one video and try again.");
    }
    let title = info["title"].as_str().unwrap_or("Video").chars().take(150).collect::<String>();
    let vid = info["id"].as_str().unwrap_or("video").to_string();
    let formats: Vec<Value> = match info["requested_formats"].as_array() {
        Some(a) if !a.is_empty() => a.clone(),
        _ => vec![info.clone()],
    };
    let mut meta = Meta {
        title: title.clone(),
        uploader: info["uploader"].as_str().or(info["channel"].as_str()).map(String::from),
        channel_url: info["channel_url"].as_str().or(info["uploader_url"].as_str()).map(String::from),
        site: info["extractor_key"].as_str().map(String::from),
        webpage_url: info["webpage_url"].as_str().map(String::from),
        duration: num(&info["duration"]),
        view_count: info["view_count"].as_u64(),
        like_count: info["like_count"].as_u64(),
        upload_date: info["upload_date"].as_str().map(String::from),
        description: info["description"].as_str().map(|d| d.chars().take(5000).collect()),
        width: info["width"].as_u64(),
        height: info["height"].as_u64(),
        fps: num(&info["fps"]),
        vcodec: info["vcodec"].as_str().map(String::from),
        thumb: None,
        fetched_at: crate::db::now(),
        audio: Vec::new(),
        heights: {
            let mut h: Vec<u64> = info["formats"].as_array().map(|a| a.iter()
                .filter(|f| f["vcodec"].as_str().map(|v| v != "none").unwrap_or(false))
                .filter_map(|f| f["height"].as_u64())
                .filter(|h| *h >= 140 && *h <= 2160)
                .collect()).unwrap_or_default();
            h.sort_unstable_by(|a, b| b.cmp(a));
            h.dedup();
            h
        },
    };
    // A live broadcast: play the original stream through the server, without saving it.
    if info["is_live"].as_bool() == Some(true) {
        let codecs = mse_codecs(&formats);
        job.set(|s| s.codecs = codecs);
        let f = &formats[0];
        let src = f["manifest_url"].as_str().filter(|_| formats.len() == 1 && f["protocol"].as_str().map(|p| p.starts_with("m3u8")).unwrap_or(false))
            .or(f["url"].as_str())
            .ok_or_else(|| anyhow!("This live stream can't be played."))?;
        let src = if formats.len() == 1 { f["url"].as_str().unwrap_or(src) } else { src };
        let headers: Vec<(String, String)> = f["http_headers"].as_object()
            .or(info["http_headers"].as_object())
            .map(|h| h.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        let site = info["extractor_key"].as_str().unwrap_or("").to_lowercase();
        *job.live_src.lock().unwrap() = Some(LiveSrc {
            url: src.to_string(),
            headers,
            page: info["webpage_url"].as_str().unwrap_or(url).to_string(),
            twitch: site.starts_with("twitch"),
            height: f["height"].as_u64().map(|h| h as u32).unwrap_or(height),
            fps: num(&f["fps"]).map(|f| f.round() as u32).unwrap_or(30),
        });
        meta.duration = None;
        job.set(|s| {
            s.status = "live".into();
            s.is_live = true;
            s.live = true;
            s.meta = Some(meta.clone());
        });
        app.db.fetch_update(id, &format!("{title} (live)"), None, 0);
        info!("video {id}: live broadcast, playing through the server");
        return Ok(());
    }
    let codecs = mse_codecs(&formats);
    job.set(|s| s.codecs = codecs.clone());
    {
        let site = info["extractor_key"].as_str().unwrap_or("Video");
        let site = match site.to_lowercase().as_str() {
            "youtube" => "YouTube", "tiktok" => "TikTok", s if s.starts_with("twitch") => "Twitch", _ => site,
        };
        let q = info["height"].as_u64().map(|h| format!(" · {h}p{}", num(&info["fps"]).filter(|f| *f > 30.5).map(|f| format!("{}", f.round() as u32)).unwrap_or_default())).unwrap_or_default();
        app.db.fetch_info(id, &format!("{site}{q}"));
    }
    let estimate: u64 = formats.iter().map(|f| f["filesize"].as_u64().or(f["filesize_approx"].as_u64()).unwrap_or(0)).sum();
    if estimate > room {
        bail!("The video is larger than the remaining download quota.");
    }
    job.set(|s| {
        s.status = "downloading".into();
        s.meta = Some(meta.clone());
        s.size = estimate;
    });
    app.db.fetch_update(id, &title, (estimate > 0).then_some(estimate as i64), 0);
    let info_path = tmp.join("info.json");
    tokio::fs::write(&info_path, &out.stdout).await?;

    // Thumbnail, in the background.
    let thumb_url = info["thumbnail"].as_str().map(String::from);
    let thumb_task = {
        let http = app.http.clone();
        let tmp = tmp.to_path_buf();
        tokio::spawn(async move {
            let u = thumb_url?;
            let r = http.get(&u).timeout(Duration::from_secs(15)).send().await.ok()?.error_for_status().ok()?;
            let ext = match r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
                Some(t) if t.contains("webp") => "webp",
                Some(t) if t.contains("png") => "png",
                _ => "jpg",
            };
            let b = r.bytes().await.ok()?;
            if b.len() > 3 << 20 {
                return None;
            }
            let p = tmp.join(format!("thumb.{ext}"));
            tokio::fs::write(&p, &b).await.ok()?;
            Some(p)
        })
    };

    // AAC inside HLS/MPEG-TS is ADTS and must be converted for MP4.
    let adts = formats.iter().any(|f| {
        f["protocol"].as_str().map(|p| p.starts_with("m3u8")).unwrap_or(false)
            && f["acodec"].as_str().map(|a| a.starts_with("mp4a") || a == "aac").unwrap_or(false)
    });
    let bsf: &[&str] = if adts { &["-bsf:a", "aac_adtstoasc"] } else { &[] };

    // 2. Download every format in parallel, each to its own file.
    let mut parts: Vec<(PathBuf, bool)> = Vec::new(); // (path, has_video)
    let mut children = Vec::new();
    let progress: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(vec![(0, 0); formats.len()]));
    let mut can_live = true;
    for (i, f) in formats.iter().enumerate() {
        let fid = f["format_id"].as_str().unwrap_or("best");
        let ext = f["ext"].as_str().unwrap_or("mp4");
        let path = tmp.join(format!("p{i}.{ext}"));
        let has_video = f["vcodec"].as_str().map(|v| v != "none").unwrap_or(true);
        let proto = f["protocol"].as_str().unwrap_or("");
        let container = f["container"].as_str().unwrap_or("");
        // Growing files are only readable from the start for DASH and HLS formats.
        if !(container.ends_with("_dash") || proto.starts_with("m3u8") || proto.contains("dash")) {
            can_live = false;
        }
        let mut child = ytdlp()
            .arg("--load-info-json")
            .arg(&info_path)
            .args(["--cookies-from-browser", &cookies, "-f", fid, "--newline", "--progress", "--quiet"])
            .args(["--max-filesize", &room.to_string()])
            .args(["--progress-template", "download:BT %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"])
            .arg("-o")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let prog = progress.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if let Some(p) = l.strip_prefix("BT ") {
                    let v: Vec<u64> = p.split_whitespace().map(|x| x.parse::<f64>().map(|f| f as u64).unwrap_or(0)).collect();
                    let done = v.first().copied().unwrap_or(0);
                    let total = v.get(1).copied().filter(|t| *t > 0).or(v.get(2).copied()).unwrap_or(0);
                    prog.lock().unwrap()[i] = (done, total.max(done));
                }
            }
        });
        parts.push((path, has_video));
        children.push(child);
    }

    // 3. Live stream: ffmpeg follows the growing files and writes fragmented MP4 for the player.
    let mut live_child = None;
    if can_live {
        // Wait until each stream has started. Audio-only streams are small: wait until they are
        // complete (a few seconds at most) and read them as normal files. Only the video is read
        // while it grows; a finished input read in "follow" mode would stop the audio early.
        let audio_done = |i: usize| {
            let p = progress.lock().unwrap()[i];
            p.1 > 0 && p.0 >= p.1
        };
        // yt-dlp writes "<file>.part" and renames it when finished (same inode, so ffmpeg keeps reading).
        let current = |p: &PathBuf| -> PathBuf {
            let part = PathBuf::from(format!("{}.part", p.display()));
            if part.exists() { part } else { p.clone() }
        };
        for _ in 0..300 {
            let ready = parts.iter().enumerate().all(|(i, (p, has_video))| {
                if *has_video { std::fs::metadata(current(p)).map(|m| m.len() > 64 * 1024).unwrap_or(false) } else { audio_done(i) || p.exists() }
            });
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if parts.iter().all(|(p, _)| current(p).exists()) {
            let mut c = Command::new("ffmpeg");
            c.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
            for (i, (p, has_video)) in parts.iter().enumerate() {
                let finished = p.exists() && !PathBuf::from(format!("{}.part", p.display())).exists();
                if !finished && (*has_video || !audio_done(i)) {
                    c.args(["-follow", "1", "-rw_timeout", "6000000"]);
                }
                c.arg("-i").arg(format!("file:{}", current(p).display()));
            }
            for i in 0..parts.len() {
                c.args(["-map", &i.to_string()]);
            }
            c.args(["-c", "copy"]).args(bsf).args(["-movflags", "+frag_keyframe+empty_moov+default_base_moof+delay_moov", "-frag_duration", "1000000", "-f", "mp4", "-y"])
                .arg(&job.live_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            match c.spawn() {
                Ok(ch) => {
                    live_child = Some(ch);
                    job.set(|s| s.live = true);
                }
                Err(e) => warn!("video {id}: live remux not started: {e}"),
            }
        }
    }

    // Progress until all downloads end.
    let wait_all = async {
        let mut errs = Vec::new();
        for mut c in children {
            let mut stderr = c.stderr.take().unwrap();
            let mut e = String::new();
            let _ = stderr.read_to_string(&mut e).await;
            let st = c.wait().await?;
            if !st.success() {
                errs.push(e.lines().rev().find(|l| l.starts_with("ERROR")).unwrap_or(e.lines().last().unwrap_or("")).to_string());
            }
        }
        anyhow::Ok(errs)
    };
    tokio::pin!(wait_all);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let errs = loop {
        tokio::select! {
            r = &mut wait_all => break r?,
            _ = tick.tick() => {
                let (done, size) = progress.lock().unwrap().iter().fold((0, 0), |a, p| (a.0 + p.0, a.1 + p.1));
                let size = size.max(estimate);
                job.set(|s| { s.done = done; s.size = size; });
                app.db.fetch_update(id, &title, (size > 0).then_some(size as i64), done as i64);
            }
            _ = token.cancelled() => {
                if let Some(mut l) = live_child { let _ = l.kill().await; }
                bail!("cancelled");
            }
        }
    };
    if let Some(e) = errs.first() {
        if let Some(mut l) = live_child {
            let _ = l.kill().await;
        }
        bail!(friendly(e));
    }

    // 4. Final file with an index at the front, so the player can seek anywhere.
    job.set(|s| s.status = "finishing".into());
    let dir = app.cfg.downloads();
    let base = crate::files::sanitize(&format!("{} [{}]", title.chars().take(120).collect::<String>(), vid));
    let name = unique(&dir, &format!("{base}.mp4"));
    let out_path = dir.join(&name);
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    for (p, _) in &parts {
        c.arg("-i").arg(p);
    }
    for i in 0..parts.len() {
        c.args(["-map", &i.to_string()]);
    }
    let st = c
        .args(["-c", "copy"])
        .args(bsf)
        .args(["-movflags", "+faststart", "-y"])
        .arg(tmp.join("final.mp4"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await?;
    if !st.status.success() {
        bail!("The video could not be saved: {}", String::from_utf8_lossy(&st.stderr).lines().last().unwrap_or(""));
    }
    tokio::fs::rename(tmp.join("final.mp4"), &out_path).await?;
    let size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    for (p, _) in &parts {
        let _ = tokio::fs::remove_file(p).await;
    }

    // Save metadata and thumbnail next to the file.
    let mdir = meta_dir(app);
    let _ = tokio::fs::create_dir_all(&mdir).await;
    if let Ok(Some(t)) = thumb_task.await {
        let ext = t.extension().and_then(|e| e.to_str()).unwrap_or("jpg").to_string();
        let tname = format!("{name}.{ext}");
        if tokio::fs::rename(&t, mdir.join(&tname)).await.is_ok() {
            meta.thumb = Some(tname);
        }
    }
    let _ = tokio::fs::write(mdir.join(format!("{name}.json")), serde_json::to_vec(&meta)?).await;

    app.db.fetch_update(id, &name, Some(size as i64), size as i64);
    job.set(|s| {
        s.status = "done".into();
        s.file = Some(name.clone());
        s.meta = Some(meta.clone());
        s.done = size;
        s.size = size;
    });
    info!("video {id}: saved {name} ({size} bytes)");
    // The live writer stops by itself a few seconds after the inputs stop growing.
    if let Some(mut l) = live_child {
        let _ = tokio::time::timeout(Duration::from_secs(15), l.wait()).await;
        let _ = l.kill().await;
    }
    Ok(())
}

/// Codec string for Media Source Extensions from yt-dlp's format fields.
fn mse_codecs(formats: &[Value]) -> Option<String> {
    let mut out = Vec::new();
    for f in formats {
        for key in ["vcodec", "acodec"] {
            let Some(c) = f[key].as_str() else { continue };
            if c == "none" || c.is_empty() {
                continue;
            }
            let c = match c {
                "vp9" => "vp09.00.40.08",
                "h264" | "avc1" => "avc1.640028",
                "aac" => "mp4a.40.2",
                other => other,
            };
            if !out.iter().any(|x: &String| x == c) {
                out.push(c.to_string());
            }
        }
    }
    (!out.is_empty()).then(|| out.join(","))
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

fn unique(dir: &FsPath, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    (1..1000).map(|n| format!("{stem} ({n}).{ext}")).find(|n| !dir.join(n).exists()).unwrap_or_else(|| name.to_string())
}

pub async fn status(_: Authed, State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    match app.videos.get(id) {
        Some(j) => Json(j.get()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The live fragmented MP4 while it is being written: streams what exists, then waits for more.
/// For a broadcast, ffmpeg repackages the source stream (no re-encoding) straight into the response.
pub async fn live(_: Authed, State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    let Some(job) = app.videos.get(id) else { return StatusCode::NOT_FOUND.into_response() };
    let src = job.live_src.lock().unwrap().clone();
    if let Some(src) = src {
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
        // Twitch: Streamlink (when installed) removes the ads Twitch stitches into the stream,
        // which would otherwise change the picture format mid-stream.
        let mut feeder = None;
        if src.twitch && which("streamlink") {
            // The quality yt-dlp picked for the budget, then lower ones as fallbacks.
            let ladder = [(1080, 60), (1080, 30), (720, 60), (720, 30), (480, 30), (360, 30), (160, 30)];
            let mut names: Vec<String> = vec![format!("{}p{}", src.height, src.fps), format!("{}p", src.height)];
            for (h, f) in ladder.iter().filter(|(h, _)| *h < src.height || (*h == src.height)) {
                names.push(format!("{h}p{f}"));
            }
            names.push("worst".into());
            let q = names.join(",");
            let sl = Command::new("streamlink")
                .args(["--twitch-disable-ads", "--twitch-low-latency", "--stdout", "--loglevel", "error"])
                .arg(&src.page)
                .arg(&q)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn();
            if let Ok(mut sl) = sl {
                if let Some(out) = sl.stdout.take().and_then(|o| o.into_owned_fd().ok()).map(Stdio::from) {
                    c.args(["-i", "pipe:0"]).stdin(out);
                    feeder = Some(sl);
                }
            }
        }
        if feeder.is_none() {
            let hdr: String = src.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            c.args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
            if !hdr.is_empty() {
                c.arg("-headers").arg(hdr);
            }
            c.arg("-i").arg(&src.url).stdin(Stdio::null());
        }
        c.args(["-map", "0:v:0?", "-map", "0:a:0?", "-c", "copy", "-bsf:a", "aac_adtstoasc", "-movflags", "+frag_keyframe+empty_moov+default_base_moof+delay_moov", "-frag_duration", "1000000", "-f", "mp4", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(mut child) = c.spawn() else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
        let out = child.stdout.take().unwrap();
        info!("video {id}: live viewer connected");
        // The child lives inside the stream; when the player disconnects, ffmpeg is killed.
        let stream = futures_util::stream::unfold((tokio_util::io::ReaderStream::with_capacity(out, 64 * 1024), child, feeder), |(mut rs, child, feeder)| async move {
            use futures_util::StreamExt;
            rs.next().await.map(|chunk| (chunk, (rs, child, feeder)))
        });
        return Response::builder()
            .header(header::CONTENT_TYPE, "video/mp4")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    let mut waited = 0;
    while !job.live_path.exists() {
        if job.live_done.load(std::sync::atomic::Ordering::SeqCst) || waited > 300 {
            return StatusCode::NOT_FOUND.into_response();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        waited += 1;
    }
    let Ok(file) = tokio::fs::File::open(&job.live_path).await else { return StatusCode::NOT_FOUND.into_response() };
    let stream = futures_util::stream::unfold((file, job, 0u64, Instant::now()), |(mut f, job, mut pos, mut idle)| async move {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match f.read(&mut buf).await {
                Ok(0) => {
                    let finished = job.live_done.load(std::sync::atomic::Ordering::SeqCst)
                        || (job.get().status == "done" && idle.elapsed() > Duration::from_secs(8));
                    if finished || idle.elapsed() > Duration::from_secs(60) {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let _ = f.seek(std::io::SeekFrom::Start(pos)).await;
                }
                Ok(n) => {
                    pos += n as u64;
                    idle = Instant::now();
                    buf.truncate(n);
                    return Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), (f, job, pos, idle)));
                }
                Err(e) => return Some((Err(e), (f, job, pos, idle))),
            }
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// Videos in the downloads folder with their saved details, newest first.
pub async fn library(_: Authed, State(app): State<Arc<App>>) -> Response {
    let dir = app.cfg.downloads();
    let mut items = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !is_media(&name) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            let meta = read_meta(&app, &name);
            items.push(serde_json::json!({"name": name, "size": m.len(), "mtime": mtime, "meta": meta}));
        }
    }
    items.sort_by(|a, b| {
        let t = |x: &Value| x["meta"]["fetched_at"].as_i64().unwrap_or(x["mtime"].as_i64().unwrap_or(0));
        t(b).cmp(&t(a))
    });
    Json(items).into_response()
}

pub fn is_media(name: &str) -> bool {
    let l = name.to_lowercase();
    [".mp4", ".webm", ".mkv", ".mov", ".m4v", ".mp3", ".m4a", ".ogg", ".opus", ".wav", ".flac"].iter().any(|e| l.ends_with(e))
}

pub async fn thumb(_: Authed, State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    let Some(m) = read_meta(&app, &name) else { return StatusCode::NOT_FOUND.into_response() };
    let Some(t) = m.thumb else { return StatusCode::NOT_FOUND.into_response() };
    if t.contains('/') || t.starts_with('.') {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(meta_dir(&app).join(&t)).await {
        Ok(b) => {
            let mime = mime_guess::from_path(&t).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.to_string()), (header::CACHE_CONTROL, "private, max-age=86400".into())], b).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
pub struct SearchReq {
    q: String,
}

/// Search YouTube (title, channel, duration, views). Thumbnails come through `/api/rthumb`.
pub async fn search(_: Authed, State(_app): State<Arc<App>>, axum::extract::Query(req): axum::extract::Query<SearchReq>) -> Response {
    let q = req.q.trim().chars().take(200).collect::<String>();
    if q.is_empty() {
        return Json(serde_json::json!([])).into_response();
    }
    let out = tokio::time::timeout(
        Duration::from_secs(25),
        ytdlp().args(["--flat-playlist", "-J", "--"]).arg(format!("ytsearch16:{q}")).stdin(Stdio::null()).kill_on_drop(true).output(),
    )
    .await;
    let Ok(Ok(out)) = out else { return bad("YouTube search took too long. Try again.") };
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else { return bad("YouTube search failed. Try again.") };
    let items: Vec<Value> = v["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|e| e["live_status"].as_str() != Some("is_upcoming"))
                .map(|e| {
                    let thumb = e["thumbnails"].as_array().and_then(|t| {
                        t.iter().filter(|x| x["width"].as_u64().unwrap_or(0) <= 720).last().or(t.last()).and_then(|x| x["url"].as_str())
                    });
                    serde_json::json!({
                        "url": e["url"].as_str().map(String::from).or_else(|| e["id"].as_str().map(|id| format!("https://www.youtube.com/watch?v={id}"))),
                        "title": e["title"],
                        "channel": e["channel"].as_str().or(e["uploader"].as_str()),
                        "duration": e["duration"],
                        "views": e["view_count"],
                        "live": e["live_status"].as_str() == Some("is_live"),
                        "thumb": thumb,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Json(items).into_response()
}

#[derive(Deserialize)]
pub struct RthumbReq {
    u: String,
}

/// Thumbnails of search results, fetched by the server (the page only loads images from itself).
/// Only YouTube's image hosts are allowed, so this can't be used as an open proxy.
pub async fn rthumb(_: Authed, State(app): State<Arc<App>>, axum::extract::Query(req): axum::extract::Query<RthumbReq>) -> Response {
    let Ok(u) = reqwest::Url::parse(&req.u) else { return StatusCode::BAD_REQUEST.into_response() };
    let host = u.host_str().unwrap_or("");
    if u.scheme() != "https" || !(host == "i.ytimg.com" || host.ends_with(".ytimg.com")) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(r) = app.http.get(u).timeout(Duration::from_secs(10)).send().await else { return StatusCode::BAD_GATEWAY.into_response() };
    let ct = r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("image/jpeg").to_string();
    if !ct.starts_with("image/") {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    match r.bytes().await {
        Ok(b) if b.len() < 2 << 20 => ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "private, max-age=86400".into())], b).into_response(),
        _ => StatusCode::BAD_GATEWAY.into_response(),
    }
}

/// "Play in the stream": play a saved video with mpv on the remote screen, so it reaches the
/// viewer through the adaptive browser stream (no big file to download, no buffering).
pub async fn stream_play(_: Authed, State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    let path = app.cfg.downloads().join(&name);
    if name.contains('/') || name.starts_with('.') || !path.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut player = app.player.lock().await;
    if let Some(mut old) = player.take() {
        let _ = old.kill().await;
    }
    let (w, h) = app.db.screen();
    let hdr = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_transfer", "-of", "csv=p=0"])
        .arg(&path)
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("smpte2084"))
        .unwrap_or(false);
    let mut c = Command::new("mpv");
    c.args([
        "--no-terminal", "--force-window=yes", "--no-border", "--ontop", "--keep-open=no",
        "--hwdec=no", "--vo=x11", "--framedrop=decoder+vo", "--vd-lavc-threads=4", "--vd-lavc-fast=yes",
        "--vd-lavc-skiploopfilter=all", "--cache=yes", "--demuxer-max-bytes=150MiB", "--osd-level=1",
        "--alang=fre,fra,fr,eng,en", "--title=browser-t player",
    ])
    .arg(format!("--geometry={w}x{h}+0+0"));
    if hdr {
        // HDR10 to normal colours, at the screen's size (cheaper than at 4K).
        c.arg(format!(
            "--vf=lavfi=[scale=-2:{h}:flags=fast_bilinear,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p]"
        ));
    }
    c.arg("--").arg(&path)
        .env("DISPLAY", app.cfg.display_name())
        .env("XAUTHORITY", app.cfg.xauth())
        .env("PULSE_SERVER", format!("unix:{}", app.cfg.pulse_socket().display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match c.spawn() {
        Ok(child) => {
            info!("player: {name} in the stream");
            *player = Some(child);
            drop(player);
            player_state(&app, Some(&name));
            // Tell the page when mpv ends by itself (Q pressed, end of the film).
            let app2 = app.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let mut p = app2.player.lock().await;
                    match p.as_mut() {
                        Some(c) => {
                            if let Ok(Some(_)) = c.try_wait() {
                                *p = None;
                                drop(p);
                                player_state(&app2, None);
                                break;
                            }
                        }
                        None => break,
                    }
                }
            });
            StatusCode::NO_CONTENT.into_response()
        }
        Err(_) => bad("The player (mpv) is not installed on the server."),
    }
}

pub async fn stream_stop(_: Authed, State(app): State<Arc<App>>) -> StatusCode {
    if let Some(mut p) = app.player.lock().await.take() {
        let _ = p.kill().await;
    }
    player_state(&app, None);
    StatusCode::NO_CONTENT
}

/// Is a video playing in the stream right now?
pub async fn stream_status(_: Authed, State(app): State<Arc<App>>) -> Response {
    let on = app.player.lock().await.is_some();
    Json(serde_json::json!({"on": on})).into_response()
}

fn player_state(app: &App, name: Option<&str>) {
    let msg = serde_json::json!({"t": "player", "on": name.is_some(), "name": name}).to_string();
    let _ = app.events.send(crate::Push::Msg(msg.into()));
}
