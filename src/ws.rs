//! The viewer WebSocket: WebRTC signaling, input, clipboard and cursor messages.
use crate::input::InEv;
use crate::stream::Stream;
use crate::{App, Push};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use gst::prelude::*;
use serde::Deserialize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Deserialize)]
#[serde(tag = "t")]
enum In {
    #[serde(rename = "hello")]
    Hello { fps: u32, kbps: u32, #[serde(default)] profile: String },
    #[serde(rename = "answer")]
    Answer { sdp: String },
    #[serde(rename = "ice")]
    Ice { mline: u32, cand: String },
    #[serde(rename = "bitrate")]
    Bitrate { kbps: u32 },
    #[serde(rename = "pause")]
    Pause { on: bool },
    #[serde(rename = "m")]
    Move { x: i32, y: i32 },
    #[serde(rename = "b")]
    Button { b: u8, d: bool },
    #[serde(rename = "w")]
    Wheel { dx: f64, dy: f64 },
    #[serde(rename = "k")]
    Key { ks: u32, d: bool },
    #[serde(rename = "type")]
    Type { text: String },
    #[serde(rename = "paste")]
    Paste { text: String },
    #[serde(rename = "release")]
    Release,
    #[serde(other)]
    Other,
}

/// Apply one input message. Shared by the WebSocket and the WebRTC data channel.
fn handle_input(app: &App, msg: In) {
    match msg {
        In::Move { x, y } => app.input.send(InEv::Move(x, y)),
        In::Button { b, d } if (1..=9).contains(&b) => app.input.send(InEv::Button(b, d)),
        In::Wheel { dx, dy } => app.input.send(InEv::Wheel(dx, dy)),
        In::Key { ks, d } => app.input.send(InEv::Key(ks, d)),
        In::Type { text } if text.len() <= 20_000 => app.input.send(InEv::Type(text)),
        In::Paste { text } if text.len() <= 1 << 20 => {
            if app.clip.set(text) {
                app.input.send(InEv::PasteKey);
            }
        }
        In::Release => app.input.send(InEv::ReleaseAll),
        _ => {}
    }
}

pub async fn handler(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !crate::auth::is_authed(&app, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Refuse cross-site WebSocket connections.
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let o = origin.split("://").nth(1).unwrap_or("");
        if o != host {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    ws.max_message_size(2 << 20).on_upgrade(move |s| session(app, s))
}

async fn session(app: Arc<App>, socket: WebSocket) {
    let id = app.next_viewer.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = app.events.send(Push::Kick(id));
    let mut events = app.events.subscribe();
    let (mut tx, mut rx) = socket.split();

    // 1. hello with the wanted quality
    let hello = tokio::time::timeout(Duration::from_secs(10), rx.next()).await;
    let (fps, kbps, profile) = match hello {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<In>(&t) {
            Ok(In::Hello { fps, kbps, profile }) => (fps, kbps, profile),
            _ => return,
        },
        _ => return,
    };

    // 2. wait for the desktop
    let (w, h) = match app.desktop.current() {
        Some(s) => s,
        None => {
            let _ = tx.send(Message::Text(r#"{"t":"starting"}"#.into())).await;
            match tokio::time::timeout(Duration::from_secs(30), app.desktop.wait_ready()).await {
                Ok(s) => s,
                Err(_) => return,
            }
        }
    };
    let screen = serde_json::json!({"t": "screen", "w": w, "h": h, "stun": app.cfg.stun}).to_string();
    if tx.send(Message::Text(screen.into())).await.is_err() {
        return;
    }
    let cursor = app.clip.last_cursor.lock().unwrap().clone();
    if let Some(c) = cursor {
        let _ = tx.send(Message::Text(c.to_string().into())).await;
    }

    // 3. start the stream
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let app2 = app.clone();
    let on_input: crate::stream::OnInput = Arc::new(move |s: &str| {
        if let Ok(m) = serde_json::from_str::<In>(s) {
            handle_input(&app2, m);
        }
    });
    let stream = match Stream::start(&app.cfg, fps, kbps, &profile, out_tx, on_input) {
        Ok(s) => s,
        Err(e) => {
            warn!("stream: {e:#}");
            let _ = tx.send(Message::Text(r#"{"t":"error","msg":"stream failed to start"}"#.into())).await;
            return;
        }
    };
    info!("viewer {id} connected ({w}x{h}, {fps} fps, up to {kbps} kbps, {})", if profile.is_empty() { "baseline" } else { profile.as_str() });
    let mut bus = stream.pipeline.bus().expect("bus").stream();
    let mut diag = tokio::time::interval(Duration::from_secs(5));
    let mut last_enc = 0u64;

    loop {
        tokio::select! {
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) if t.starts_with(r#"{"t":"stats""#) => {
                    if t.len() < 600 { info!("viewer {id} client {}", &t[13..t.len() - 1]); }
                }
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<In>(&t) {
                    Ok(In::Answer { sdp }) => { if let Err(e) = stream.set_answer(&sdp) { warn!("answer: {e}"); } }
                    Ok(In::Ice { mline, cand }) => stream.add_ice(mline, &cand),
                    Ok(In::Bitrate { kbps }) => stream.set_bitrate(kbps),
                    Ok(In::Pause { on }) => stream.set_paused(on),
                    Ok(other) => handle_input(&app, other),
                    Err(_) => {}
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
            o = out_rx.recv() => match o {
                Some(s) => if tx.send(Message::Text(s.into())).await.is_err() { break },
                None => break,
            },
            e = events.recv() => match e {
                Ok(Push::Msg(s)) => if tx.send(Message::Text(s.to_string().into())).await.is_err() { break },
                Ok(Push::Restart) => { let _ = tx.send(Message::Text(r#"{"t":"restart"}"#.into())).await; break }
                Ok(Push::Kick(k)) if k != id => { let _ = tx.send(Message::Text(r#"{"t":"kicked"}"#.into())).await; break }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            },
            _ = diag.tick() => {
                let n = stream.encoded.load(Ordering::Relaxed);
                info!("viewer {id} server encoded {:.1} fps", (n - last_enc) as f64 / 5.0);
                last_enc = n;
            }
            b = bus.next() => {
                if let Some(msg) = b {
                    if let gst::MessageView::Error(err) = msg.view() {
                        warn!("pipeline error: {} ({:?})", err.error(), err.debug());
                        let _ = tx.send(Message::Text(r#"{"t":"restart"}"#.into())).await;
                        break;
                    }
                }
            }
        }
    }
    app.input.send(InEv::ReleaseAll);
    drop(stream);
    info!("viewer {id} disconnected");
}
