//! One WebRTC stream of the virtual display: H.264 video + Opus audio + an input data channel.
use crate::config::Config;
use anyhow::{anyhow, Context, Result};
use gst::glib;
use gst::prelude::*;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{error, warn};

pub type OnInput = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Stream {
    pub pipeline: gst::Pipeline,
    /// Frames that came out of the encoder (for diagnostics).
    pub encoded: Arc<std::sync::atomic::AtomicU64>,
    webrtc: gst::Element,
    venc: gst::Element,
    _dc: Option<gst_webrtc::WebRTCDataChannel>,
}

impl Stream {
    /// `kbps` is the bitrate ceiling. The encoder targets constant visual quality (CRF), so still
    /// pages use little bandwidth and stay sharp; motion is capped at `kbps`.
    /// `profile` is the best H.264 profile the viewer decodes ("high" or "main"); anything else means Baseline.
    pub fn start(cfg: &Config, fps: u32, kbps: u32, profile: &str, out: UnboundedSender<String>, on_input: OnInput) -> Result<Self> {
        let fps = fps.clamp(10, 60);
        let kbps = kbps.clamp(300, 40_000);
        let profile = match profile { "high" => "high", "main" => "main", _ => "constrained-baseline" };
        let pulse = cfg.pulse_socket();
        let audio = if pulse.exists() {
            format!(
                "pulsesrc server=unix:{} device=browser.monitor do-timestamp=true provide-clock=false buffer-time=40000 latency-time=10000 \
                 ! valve name=avalve drop=false ! queue max-size-time=100000000 leaky=downstream ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 \
                 ! opusenc bitrate=128000 frame-size=10 ! rtpopuspay pt=111 \
                 ! application/x-rtp,media=audio,encoding-name=OPUS,payload=111,clock-rate=48000 ! webrtc.",
                pulse.display()
            )
        } else {
            String::new()
        };
        let desc = format!(
            "webrtcbin name=webrtc bundle-policy=max-bundle \
             ximagesrc display-name={display} show-pointer=false use-damage=false remote=false \
             ! video/x-raw,framerate={fps}/1 ! queue max-size-buffers=1 leaky=downstream \
             ! valve name=vvalve drop=false ! videoconvert n-threads=3 ! video/x-raw,format=I420 \
             ! x264enc name=venc tune=zerolatency speed-preset=superfast pass=qual quantizer={crf} bitrate={kbps} \
                 vbv-buf-capacity=300 key-int-max={gop} intra-refresh=true \
             ! video/x-h264,profile={profile} \
             ! rtph264pay config-interval=-1 aggregate-mode=zero-latency pt=102 \
             ! application/x-rtp,media=video,encoding-name=H264,payload=102,clock-rate=90000 ! webrtc. {audio}",
            display = cfg.display_name(),
            // Intra refresh repaints the picture over 5 s instead of sending big keyframes: a still
            // page then costs almost nothing, and lost packets are resent (NACK) anyway.
            gop = fps * 5,
            crf = 19,
        );
        let pipeline = gst::parse::launch(&desc)
            .context("build pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        let webrtc = pipeline.by_name("webrtc").ok_or_else(|| anyhow!("no webrtcbin"))?;
        let venc = pipeline.by_name("venc").ok_or_else(|| anyhow!("no encoder"))?;

        let encoded = Arc::new(std::sync::atomic::AtomicU64::new(0));
        if let Some(pad) = venc.static_pad("src") {
            let c = encoded.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
        }

        // Keep media on a fixed UDP port range so the firewall can allow it.
        let ice = webrtc.property::<glib::Object>("ice-agent");
        ice.set_property("min-rtp-port", cfg.rtp_min);
        ice.set_property("max-rtp-port", cfg.rtp_max);
        if let Some(stun) = &cfg.stun {
            webrtc.set_property("stun-server", stun.replace("stun:", "stun://"));
        }
        // Resend lost packets (NACK) instead of freezing until the next refresh.
        for i in 0..1i32 { // video only; NACK on the audio m-line breaks Chrome
            if let Some(t) = webrtc.emit_by_name::<Option<gst_webrtc::WebRTCRTPTransceiver>>("get-transceiver", &[&i]) {
                if t.find_property("do-nack").is_some() {
                    t.set_property("do-nack", true);
                }
            }
        }

        let weak = webrtc.downgrade();
        let o = out.clone();
        webrtc.connect("on-negotiation-needed", false, move |_| {
            let Some(w) = weak.upgrade() else { return None };
            let weak2 = w.downgrade();
            let o2 = o.clone();
            let promise = gst::Promise::with_change_func(move |reply| {
                let Some(w) = weak2.upgrade() else { return };
                let offer = match reply {
                    Ok(Some(r)) => match r.get::<gst_webrtc::WebRTCSessionDescription>("offer") {
                        Ok(o) => o,
                        Err(e) => return error!("no offer: {e}"),
                    },
                    other => return error!("create-offer failed: {other:?}"),
                };
                w.emit_by_name::<()>("set-local-description", &[&offer, &None::<gst::Promise>]);
                if let Ok(sdp) = offer.sdp().as_text() {
                    let _ = o2.send(serde_json::json!({"t": "offer", "sdp": sdp}).to_string());
                }
            });
            w.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &promise]);
            None
        });

        let o = out.clone();
        webrtc.connect("on-ice-candidate", false, move |v| {
            let mline = v[1].get::<u32>().unwrap_or(0);
            let cand = v[2].get::<String>().unwrap_or_default();
            let _ = o.send(serde_json::json!({"t": "ice", "mline": mline, "cand": cand}).to_string());
            None
        });

        pipeline.set_state(gst::State::Playing).context("start pipeline")?;

        let dc = webrtc.emit_by_name::<Option<gst_webrtc::WebRTCDataChannel>>(
            "create-data-channel",
            &[&"input", &None::<gst::Structure>],
        );
        match &dc {
            Some(dc) => {
                dc.connect_on_message_string(move |_, s| {
                    if let Some(s) = s {
                        on_input(s);
                    }
                });
            }
            None => warn!("no data channel; input goes over the WebSocket"),
        }

        Ok(Stream { pipeline, encoded, webrtc, venc, _dc: dc })
    }

    pub fn set_answer(&self, sdp: &str) -> Result<()> {
        let msg = gst_sdp::SDPMessage::parse_buffer(sdp.as_bytes()).map_err(|_| anyhow!("bad SDP"))?;
        let answer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Answer, msg);
        self.webrtc.emit_by_name::<()>("set-remote-description", &[&answer, &None::<gst::Promise>]);
        Ok(())
    }

    pub fn add_ice(&self, mline: u32, cand: &str) {
        if !cand.is_empty() {
            self.webrtc.emit_by_name::<()>("add-ice-candidate", &[&mline, &cand]);
        }
    }

    /// Stop sending the screen (and sound) entirely, e.g. while the viewer watches a video in the
    /// HD player, so the whole connection is free for it. Intra refresh repairs the picture on resume.
    pub fn set_paused(&self, paused: bool) {
        for name in ["vvalve", "avalve"] {
            if let Some(v) = self.pipeline.by_name(name) {
                v.set_property("drop", paused);
            }
        }
    }

    pub fn set_bitrate(&self, kbps: u32) {
        self.venc.set_property("bitrate", kbps.clamp(300, 40_000));
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
