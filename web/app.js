"use strict";
const $ = (id) => document.getElementById(id);
const video = $("screen"), sink = $("sink"), overlay = $("overlay"), ovtext = $("ovtext"), ovbtn = $("ovbtn");
const bar = $("bar");

let ws = null, pc = null, dc = null;
let W = 1600, H = 900;
let settings = { fps: 30, kbps: 4000, width: 1600, height: 900 };
let retry = 0, stopped = false, remoteQueue = Promise.resolve();
const pressed = new Map(); // KeyboardEvent.code -> keysym
let pendingClip = null;
let watching = false; // the HD player is open
let lastRemoteCopy = "";
let cap = 10000, target = 10000, sentKbps = 0; // adaptive bitrate (kbps)
const fitOff = () => { try { return localStorage.getItem("bt-fit") === "off"; } catch { return false; } };

// Best H.264 profile this browser decodes: High, then Main (both compress better than Baseline).
const PROFILE = (() => {
  try {
    const c = RTCRtpReceiver.getCapabilities && RTCRtpReceiver.getCapabilities("video");
    const has = (id) => !!c && c.codecs.some((x) => /h264/i.test(x.mimeType) && new RegExp("profile-level-id=" + id, "i").test(x.sdpFmtpLine || ""));
    return has("6400") ? "high" : has("4d00") ? "main" : "";
  } catch { return ""; }
})();

// The remote screen size that matches this window in real device pixels (capped for the server's CPU).
function wanted() {
  const dpr = window.devicePixelRatio || 1;
  let k = 1;
  const pw = window.innerWidth * dpr, ph = window.innerHeight * dpr;
  const MAX = 2560 * 1440;
  if (pw * ph > MAX) k = Math.sqrt(MAX / (pw * ph));
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const w = Math.floor(clamp(pw * k, 640, 3840) / 8) * 8;
  const h = Math.floor(clamp(ph * k, 400, 2160) / 8) * 8;
  return { width: w, height: h, scale: Math.round(dpr * k * 100) / 100 };
}

// Show the stream 1:1 in device pixels when it matches the window; otherwise fit it.
function layout() {
  const dpr = window.devicePixelRatio || 1;
  const cssW = W / dpr, cssH = H / dpr;
  const exact = Math.abs(cssW - window.innerWidth) <= 8 && Math.abs(cssH - window.innerHeight) <= 8;
  video.classList.toggle("exact", exact);
  video.style.width = exact ? cssW + "px" : "";
  video.style.height = exact ? cssH + "px" : "";
}
window.addEventListener("resize", layout);

// ---------- connection ----------
// Loading screen: a spinner and a short label; with `button`, a title, an explanation and an action.
function show(text, button, sub = "") {
  ovtext.textContent = text;
  $("ovsub").textContent = sub;
  $("ovspin").hidden = !!button;
  $("ovicon").hidden = !button;
  ovbtn.hidden = !button;
  // Plain loading: just the spinner and a word, no card. The card is only for messages that need a click.
  overlay.querySelector(".ovbox").classList.toggle("plain", !button);
  if (button) ovbtn.textContent = typeof button === "string" ? button : "Reconnect";
  overlay.hidden = false;
}

async function loadState() {
  const r = await fetch("/api/state");
  if (r.status === 401) { location.href = "/login"; throw new Error("signed out"); }
  settings = await r.json();
  $("q").value = String(settings.kbps);
  if (!$("q").value) $("q").value = "10000";
  cap = +$("q").value; target = Math.min(target, cap) || cap;
  $("fps").value = String(settings.fps);
  setResSelect(settings.width, settings.height);
  syncSettings();
}

function setResSelect(w, h) {
  const sel = $("res"), v = `${w}x${h}`;
  let opt = [...sel.options].find((o) => o.value === v);
  if (!opt) { opt = new Option(`${w} × ${h}`, v); sel.add(opt, 1); }
  sel.value = v;
}

function send(o) {
  const s = JSON.stringify(o);
  if (dc && dc.readyState === "open") dc.send(s);
  else if (ws && ws.readyState === 1) ws.send(s);
}

async function connect() {
  stopped = false;
  show("Connecting");
  try { await loadState(); } catch { return later(); }
  // First connection from this window: make the remote screen match it exactly.
  if (!fitOff()) {
    const want = wanted();
    if (want.width !== settings.width || want.height !== settings.height || Math.abs(want.scale - (settings.scale || 1)) > 0.01) {
      show("Matching your screen");
      await fetch("/api/settings", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(want) }).catch(() => {});
      await new Promise((r) => setTimeout(r, 1500));
    }
  }
  ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`);
  ws.onopen = () => { sentKbps = target; ws.send(JSON.stringify({ t: "hello", fps: settings.fps, kbps: target, profile: PROFILE })); };
  ws.onmessage = (e) => onMessage(JSON.parse(e.data));
  ws.onclose = () => { teardown(); if (!stopped) later(); };
}

function later() {
  const d = Math.min(10000, 800 * 2 ** retry++);
  show("Reconnecting");
  setTimeout(connect, d);
}

function teardown() {
  if (pc) { try { pc.close(); } catch {} }
  pc = null; dc = null; prev = null;
}

function newPeer(stun) {
  pc = new RTCPeerConnection({ iceServers: stun ? [{ urls: stun }] : [], bundlePolicy: "max-bundle" });
  const ms = new MediaStream();
  pc.ontrack = (e) => {
    try { if ("jitterBufferTarget" in e.receiver) e.receiver.jitterBufferTarget = 0; } catch {}
    try { e.receiver.playoutDelayHint = 0; } catch {}
    ms.addTrack(e.track);
    video.srcObject = ms;
    video.play().catch(() => {});
  };
  pc.ondatachannel = (e) => { dc = e.channel; };
  pc.onicecandidate = (e) => {
    if (e.candidate && ws && ws.readyState === 1)
      ws.send(JSON.stringify({ t: "ice", mline: e.candidate.sdpMLineIndex || 0, cand: e.candidate.candidate }));
  };
  pc.onconnectionstatechange = () => {
    const s = pc && pc.connectionState;
    if (s === "connected") { overlay.hidden = true; retry = 0; if (video.muted) $("unmute").hidden = false; }
    if (s === "failed") { show("Can't reach the video stream", "Try again", "Your network may be blocking it. Check your connection and try again."); ws && ws.close(); }
  };
}

function onMessage(m) {
  switch (m.t) {
    case "starting": show("Starting the browser"); break;
    case "screen":
      W = m.w; H = m.h; setResSelect(W, H); layout();
      fetch("/api/player").then((r) => r.json()).then((p) => { $("pstop").hidden = !p.on; }).catch(() => {});
      newPeer(m.stun);
      break;
    case "offer":
      remoteQueue = remoteQueue.then(async () => {
        await pc.setRemoteDescription({ type: "offer", sdp: m.sdp });
        const ans = await pc.createAnswer();
        await pc.setLocalDescription(ans);
        ws.send(JSON.stringify({ t: "answer", sdp: pc.localDescription.sdp }));
      }).catch((e) => console.error(e));
      break;
    case "ice":
      remoteQueue = remoteQueue.then(() => pc.addIceCandidate({ candidate: m.cand, sdpMLineIndex: m.mline })).catch(() => {});
      break;
    case "cursor": setCursor(m); break;
    case "net": showNet(m); break;
    case "player": $("pstop").hidden = !m.on; break;
    case "clip": gotClip(m.text); lastRemoteCopy = m.text; break;
    case "restart": show("Restarting"); break;
    case "kicked":
      stopped = true;
      show("Opened somewhere else", "Use it here", "This browser is now open in another tab or on another device.");
      break;
    case "error": show("Something went wrong", "Try again", m.msg || ""); stopped = true; break;
  }
}
ovbtn.onclick = () => { retry = 0; if (ws) { stopped = true; ws.close(); } setTimeout(connect, 100); };

// ---------- cursor ----------
const cursorCanvas = document.createElement("canvas");
function setCursor(m) {
  const bytes = Uint8ClampedArray.from(atob(m.rgba), (c) => c.charCodeAt(0));
  cursorCanvas.width = m.w; cursorCanvas.height = m.h;
  cursorCanvas.getContext("2d").putImageData(new ImageData(bytes, m.w, m.h), 0, 0);
  video.style.cursor = `url(${cursorCanvas.toDataURL()}) ${m.hx} ${m.hy}, default`;
}

// ---------- clipboard ----------
function gotClip(text) {
  pendingClip = text;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(() => { pendingClip = null; }, () => {});
  }
}
function flushClip() {
  if (pendingClip != null && navigator.clipboard) {
    const t = pendingClip;
    navigator.clipboard.writeText(t).then(() => { if (pendingClip === t) pendingClip = null; }, () => {});
  }
}

// ---------- mouse ----------
function toRemote(e) {
  const r = video.getBoundingClientRect();
  const s = Math.min(r.width / W, r.height / H);
  const ox = r.left + (r.width - W * s) / 2, oy = r.top + (r.height - H * s) / 2;
  return [Math.round((e.clientX - ox) / s), Math.round((e.clientY - oy) / s)];
}
let moveRaf = 0, lastMove = null;
function queueMove(p) {
  lastMove = p;
  if (!moveRaf) moveRaf = requestAnimationFrame(() => { moveRaf = 0; send({ t: "m", x: lastMove[0], y: lastMove[1] }); });
}
const BTN = [1, 2, 3, 8, 9];
let touch = null;

video.addEventListener("pointermove", (e) => {
  if (e.pointerType === "touch" && touch) {
    const dy = touch.y - e.clientY, dx = touch.x - e.clientX;
    touch.moved += Math.abs(dx) + Math.abs(dy);
    touch.x = e.clientX; touch.y = e.clientY;
    if (touch.moved > 10) send({ t: "w", dx: dx * 2, dy: dy * 2 });
    return;
  }
  queueMove(toRemote(e));
});
video.addEventListener("pointerdown", (e) => {
  e.preventDefault();
  sink.focus({ preventScroll: true });
  unmute();
  const p = toRemote(e);
  send({ t: "m", x: p[0], y: p[1] });
  if (e.pointerType === "touch") { touch = { x: e.clientX, y: e.clientY, moved: 0, p }; return; }
  video.setPointerCapture(e.pointerId);
  send({ t: "b", b: BTN[e.button] || 1, d: true });
});
video.addEventListener("pointerup", (e) => {
  if (e.pointerType === "touch") {
    if (touch && touch.moved <= 10) { send({ t: "b", b: 1, d: true }); send({ t: "b", b: 1, d: false }); }
    touch = null;
  } else {
    send({ t: "b", b: BTN[e.button] || 1, d: false });
  }
  flushClip();
});
video.addEventListener("wheel", (e) => {
  e.preventDefault();
  const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1;
  queueMove(toRemote(e));
  send({ t: "w", dx: e.deltaX * k, dy: e.deltaY * k });
}, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());

function unmute() {
  if (video.muted) { video.muted = false; video.play().catch(() => {}); }
  $("unmute").hidden = true;
}
$("unmute").onclick = unmute;

// ---------- keyboard ----------
const CODES = { ShiftLeft: 0xffe1, ShiftRight: 0xffe2, ControlLeft: 0xffe3, ControlRight: 0xffe4, AltLeft: 0xffe9, AltRight: 0xffea,
  MetaLeft: 0xffeb, MetaRight: 0xffec, OSLeft: 0xffeb, OSRight: 0xffec };
const NAMED = { Enter: 0xff0d, Backspace: 0xff08, Tab: 0xff09, Escape: 0xff1b, Delete: 0xffff, Home: 0xff50, End: 0xff57,
  PageUp: 0xff55, PageDown: 0xff56, ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  Insert: 0xff63, ContextMenu: 0xff67, PrintScreen: 0xff61, Pause: 0xff13 };
function keysym(e) {
  if (CODES[e.code] && e.key !== "AltGraph") return CODES[e.code];
  if (e.key in NAMED) return NAMED[e.key];
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.key)) return 0xffbe + parseInt(e.key.slice(1), 10) - 1;
  const cps = [...e.key];
  if (cps.length === 1) {
    const cp = cps[0].codePointAt(0);
    return (cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0xff) ? cp : 0x1000000 | cp;
  }
  return null;
}
function isPaste(e) {
  return ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === "v" || e.key === "V")) || (e.shiftKey && e.key === "Insert");
}
sink.addEventListener("keydown", (e) => {
  if (watching) return;
  if (e.isComposing || e.keyCode === 229) return;
  if (e.key === "AltGraph") {
    // Windows sends a fake Ctrl with AltGr; drop it so the character arrives clean.
    if (pressed.has("ControlLeft")) { send({ t: "k", ks: pressed.get("ControlLeft"), d: false }); pressed.delete("ControlLeft"); }
    e.preventDefault();
    return;
  }
  if (isPaste(e)) return; // let the browser fire "paste" with the local clipboard
  const ks = keysym(e);
  if (ks == null) return;
  e.preventDefault();
  pressed.set(e.code, ks);
  send({ t: "k", ks, d: true });
});
sink.addEventListener("keyup", (e) => {
  if (watching) return;
  const ks = pressed.get(e.code);
  if (ks !== undefined) { pressed.delete(e.code); send({ t: "k", ks, d: false }); e.preventDefault(); }
  flushClip();
});
sink.addEventListener("paste", (e) => {
  if (watching) return;
  e.preventDefault();
  const text = e.clipboardData && e.clipboardData.getData("text/plain");
  if (text) send({ t: "paste", text });
});
sink.addEventListener("compositionend", (e) => { if (e.data) send({ t: "type", text: e.data }); sink.value = ""; });
sink.addEventListener("input", (e) => {
  if (e.isComposing) return;
  if (sink.value) { send({ t: "type", text: sink.value }); sink.value = ""; }
});
function releaseAll() { pressed.clear(); send({ t: "release" }); }
window.addEventListener("blur", releaseAll);
document.addEventListener("visibilitychange", () => { if (document.hidden) releaseAll(); });

// ---------- toolbar ----------
let barTimer = 0;
function showBar() { bar.classList.add("show"); clearTimeout(barTimer); }
function hideBarSoon() { clearTimeout(barTimer); barTimer = setTimeout(() => { if (!bar.matches(":hover") && $("menu").hidden) bar.classList.remove("show"); }, 1800); }
$("handle").onclick = () => (bar.classList.contains("show") ? bar.classList.remove("show") : showBar());
bar.addEventListener("mouseenter", showBar);
bar.addEventListener("mouseleave", hideBarSoon);

async function saveSettings(body) {
  await fetch("/api/settings", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
}
$("q").onchange = () => { cap = target = +$("q").value; saveSettings({ kbps: cap }); setBitrate(cap); };
function setBitrate(kbps) {
  kbps = Math.round(kbps);
  if (ws && ws.readyState === 1 && Math.abs(kbps - sentKbps) / Math.max(sentKbps, 1) > 0.06) {
    ws.send(JSON.stringify({ t: "bitrate", kbps }));
    sentKbps = kbps;
  }
}
$("fps").onchange = async () => { await saveSettings({ fps: +$("fps").value }); ws && ws.close(); };
$("res").onchange = async () => {
  let v = $("res").value, w, h;
  let scale = 1;
  if (v === "fit") {
    try { localStorage.removeItem("bt-fit"); } catch {}
    ({ width: w, height: h, scale } = wanted());
  } else {
    // A fixed size: stop matching the window automatically.
    try { localStorage.setItem("bt-fit", "off"); } catch {}
    [w, h] = v.split("x").map(Number);
  }
  if (w === W && h === H && Math.abs(scale - (settings.scale || 1)) < 0.01) return setResSelect(W, H);
  show("Changing screen size", false, "Chrome restarts; your tabs come back.");
  await saveSettings({ width: w, height: h, scale });
};
$("fs").onclick = async () => {
  if (document.fullscreenElement) { await document.exitFullscreen(); return; }
  await document.documentElement.requestFullscreen().catch(() => {});
  // Lets Ctrl+W, Ctrl+T and similar reach the remote browser (Chrome and Edge only).
  if (navigator.keyboard && navigator.keyboard.lock) navigator.keyboard.lock().catch(() => {});
  sink.focus();
};
$("more").onclick = () => { $("menu").hidden = !$("menu").hidden; };
$("restart").onclick = async () => { $("menu").hidden = true; await fetch("/api/browser/restart", { method: "POST" }); };
$("logout").onclick = async () => { await fetch("/api/logout", { method: "POST" }); location.href = "/login"; };

// ---------- live stats + adaptive bitrate ----------
let prev = null, calm = 0, statTick = 0, jbPrev = 0;
setInterval(async () => {
  if (!pc) return;
  const stats = await pc.getStats().catch(() => null);
  if (!stats) return;
  let rtt = null, v = null, pair = null;
  stats.forEach((s) => {
    if (s.type === "candidate-pair" && s.nominated && s.state === "succeeded") { pair = s; if (s.currentRoundTripTime != null) rtt = s.currentRoundTripTime * 1000; }
    if (s.type === "inbound-rtp" && s.kind === "video") v = s;
  });
  const dot = $("stat").querySelector(".dot");
  if (rtt == null) { $("rtt").textContent = "–"; dot.className = "dot"; }
  else { $("rtt").textContent = `${Math.round(rtt)} ms`; dot.className = "dot " + (rtt < 80 ? "ok" : rtt < 180 ? "warn" : "bad"); }
  if (!v) return;
  const now = { pin: pair ? pair.bytesReceived || 0 : 0, pout: pair ? pair.bytesSent || 0 : 0, t: v.timestamp, bytes: v.bytesReceived || 0, lost: v.packetsLost || 0, recv: v.packetsReceived || 0,
    jbd: v.jitterBufferDelay || 0, jbn: v.jitterBufferEmittedCount || 0, frames: v.framesDecoded || 0, freezes: v.freezeCount || 0 };
  if (prev && now.t > prev.t) {
    const dt = (now.t - prev.t) / 1000;
    const mbps = ((now.bytes - prev.bytes) * 8) / dt / 1e6;
    const fps = (now.frames - prev.frames) / dt;
    const dl = now.lost - prev.lost, dr = now.recv - prev.recv;
    const loss = dl + dr > 0 ? dl / (dl + dr) : 0;
    const jb = now.jbn > prev.jbn ? ((now.jbd - prev.jbd) / (now.jbn - prev.jbn)) * 1000 : 0;
    const froze = now.freezes > prev.freezes;
    $("sfps").textContent = Math.round(fps);
    $("smbps").textContent = rate(mbps * 1e6);
    // Everything this device exchanges with the server for the stream (video, sound, input).
    $("yrx").textContent = rate(((now.pin - prev.pin) * 8) / dt);
    $("ytx").textContent = rate(((now.pout - prev.pout) * 8) / dt);
    // Back off quickly when the connection struggles, climb back slowly when it is calm.
    if (watching) { /* stream paused for the HD player */ }
    else if (loss > 0.02 || froze || (jb > 250 && jb > jbPrev + 40)) { target = Math.max(1200, target * 0.75); calm = 0; }
    else if (loss < 0.005) { if (++calm >= 3) target = Math.min(cap, target * 1.15 + 300); }
    else calm = 0;
    jbPrev = jb;
    if (!watching) setBitrate(target);
    // Every 5 s, report what this device really gets, for diagnosis in the server log.
    if (++statTick % 5 === 0 && ws && ws.readyState === 1) {
      const dec = v.framesDecoded ? (v.totalDecodeTime || 0) / v.framesDecoded * 1000 : 0;
      ws.send(JSON.stringify({ t: "stats", fps: Math.round(fps), mbps: +mbps.toFixed(2), loss: +(loss * 100).toFixed(2),
        jb: Math.round(jb), rtt: rtt == null ? null : Math.round(rtt), target: Math.round(target), cap,
        size: `${v.frameWidth}x${v.frameHeight}`, dropped: v.framesDropped || 0, freezes: v.freezeCount || 0,
        decode_ms: +dec.toFixed(1), decoder: v.decoderImplementation || "", window: `${innerWidth}x${innerHeight}@${devicePixelRatio}` }));
    }
  }
  prev = now;
}, 1000);

// ---------- speed meter ----------
function rate(bps) {
  if (bps >= 1e9) return (bps / 1e9).toFixed(2) + " Gb/s";
  if (bps >= 1e6) return (bps / 1e6).toFixed(bps >= 1e8 ? 0 : 1) + " Mb/s";
  return Math.round(bps / 1e3) + " kb/s";
}
function size(b) {
  if (b >= 1e12) return (b / 1e12).toFixed(2) + " TB";
  if (b >= 1e9) return (b / 1e9).toFixed(b >= 1e11 ? 0 : 1) + " GB";
  return Math.round(b / 1e6) + " MB";
}
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
function showNet(m) {
  $("srx").textContent = rate(m.rx);
  $("stx").textContent = rate(m.tx);
  $("mtot").textContent = size(m.mrx + m.mtx);
  $("mrx").textContent = size(m.mrx);
  $("mtx").textContent = size(m.mtx);
  const d = new Date(m.since * 1000);
  const label = d.getUTCDate() === 1 ? MONTHS[d.getUTCMonth()] : `${MONTHS[d.getUTCMonth()]} ${d.getUTCDate()}+`;
  $("mlabel").textContent = label;
  $("month").title = `Server data used since ${d.toUTCString().slice(5, 16)} UTC: ${size(m.mrx)} down, ${size(m.mtx)} up, ${size(m.mrx + m.mtx)} in total`;
}
(() => {
  const meter = $("meter"), btn = $("meterbtn");
  const store = (k, v) => { try { localStorage.setItem(k, v); } catch {} };
  const load = (k) => { try { return localStorage.getItem(k); } catch { return null; } };
  const place = (x, y) => {
    const r = meter.getBoundingClientRect();
    x = Math.max(0, Math.min(window.innerWidth - r.width, x));
    y = Math.max(0, Math.min(window.innerHeight - r.height, y));
    Object.assign(meter.style, { left: x + "px", top: y + "px", right: "auto", bottom: "auto" });
    return [x, y];
  };
  const setShown = (on) => { meter.hidden = !on; btn.setAttribute("aria-pressed", String(on)); store("bt-meter", on ? "on" : "off"); };
  setShown(load("bt-meter") !== "off");
  const saved = JSON.parse(load("bt-meter-pos") || "null");
  if (saved) requestAnimationFrame(() => place(saved[0] * window.innerWidth, saved[1] * window.innerHeight));
  btn.onclick = () => setShown(meter.hidden);
  let drag = null;
  meter.addEventListener("pointerdown", (e) => {
    e.preventDefault(); e.stopPropagation();
    const r = meter.getBoundingClientRect();
    drag = { dx: e.clientX - r.left, dy: e.clientY - r.top };
    meter.setPointerCapture(e.pointerId);
    meter.classList.add("dragging");
  });
  meter.addEventListener("pointermove", (e) => { if (drag) place(e.clientX - drag.dx, e.clientY - drag.dy); });
  const end = () => {
    if (!drag) return;
    drag = null;
    meter.classList.remove("dragging");
    const r = meter.getBoundingClientRect();
    store("bt-meter-pos", JSON.stringify([r.left / window.innerWidth, r.top / window.innerHeight]));
    sink.focus({ preventScroll: true });
  };
  meter.addEventListener("pointerup", end);
  meter.addEventListener("pointercancel", end);
  window.addEventListener("resize", () => { if (meter.style.left) { const r = meter.getBoundingClientRect(); place(r.left, r.top); } });
})();

// ---------- downloads panel ----------
const fmt = (n) => { if (n == null) return "?"; const u = ["B", "KB", "MB", "GB", "TB"]; let i = 0; while (n >= 1024 && i < 4) { n /= 1024; i++; } return `${n.toFixed(i >= 2 ? 1 : 0)} ${u[i]}`; };
const MEDIA = /\.(mp4|webm|mkv|mov|m4v|mp3|m4a|ogg|opus|wav|flac)$/i;
let panelTimer = 0, dtab = "active", lastFiles = null, lastJobs = [];
const speeds = new Map(); // job key -> { done, t, bps }
function el(tag, attrs, ...kids) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) if (k === "class") n.className = v; else if (k.startsWith("on")) n[k] = v; else n.setAttribute(k, v);
  for (const c of kids) if (c != null) n.append(c);
  return n;
}
const svg = (d, w = 18) => { const t = document.createElement("template"); t.innerHTML = `<svg viewBox="0 0 16 16" width="${w}" height="${w}" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">${d}</svg>`; return t.content.firstChild; };
const ICON = {
  video: '<rect x="1.5" y="3.5" width="13" height="9" rx="2"/><path d="M6.8 6.2v3.6L10 8z" fill="currentColor" stroke="none"/>',
  torrent: '<path d="M4 2.5v6a4 4 0 0 0 8 0v-6M4 5.5h2.5M9.5 5.5H12"/>',
  file: '<path d="M4 1.8h5l3 3v9.4H4z"/><path d="M9 1.8v3h3"/>',
  chrome: '<circle cx="8" cy="8" r="6"/><path d="M2 8h12M8 2c1.8 1.8 1.8 10.2 0 12M8 2c-1.8 1.8-1.8 10.2 0 12"/>',
  play: '<path d="M5 3.5v9l7-4.5z" fill="currentColor" stroke="none"/>',
  save: '<path d="M8 2.5v7.5M4.8 7 8 10.2 11.2 7M3 13h10"/>',
  del: '<path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5"/>',
  x: '<path d="M4.5 4.5l7 7M11.5 4.5l-7 7"/>',
  retry: '<path d="M12.5 7.5A4.5 4.5 0 1 1 11 4.2M12.5 2.5v3h-3"/>',
  pause: '<path d="M5.5 3.5v9M10.5 3.5v9"/>',
  resume: '<path d="M5 3.5v9l7-4.5z" fill="currentColor" stroke="none"/>',
};
const iconBox = (kind, thumbName) => {
  const box = el("div", { class: "dico " + kind }, svg(ICON[kind] || ICON.file, 20));
  if (thumbName) {
    const img = el("img", { alt: "", src: `/api/thumb/${encodeURIComponent(thumbName)}` });
    img.style.display = "none";
    img.onload = () => { box.replaceChildren(img); img.style.display = ""; };
    img.onerror = () => img.remove();
    box.append(img);
  }
  return box;
};
const act = (icon, title, onclick, cls = "") => el("button", { title, "aria-label": title, class: cls, onclick }, svg(ICON[icon], 16));
const fmtEta = (s) => { if (!isFinite(s) || s <= 0) return ""; s = Math.round(s); if (s < 60) return `${s} s left`; if (s < 3600) return `${Math.floor(s / 60)} min ${String(s % 60).padStart(2, "0")} s left`; return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min left`; };
function speedOf(key, done) {
  const now = performance.now(), p = speeds.get(key);
  if (!p) { speeds.set(key, { done, t: now, bps: 0 }); return 0; }
  const dt = (now - p.t) / 1000;
  if (dt >= 0.8) {
    const inst = Math.max(0, (done - p.done) / dt);
    p.bps = p.bps ? p.bps * 0.6 + inst * 0.4 : inst;
    p.done = done; p.t = now;
  }
  return p.bps;
}

// What the pasted text is: a torrent, a video page, or a plain file.
const VIDEO_SITES = /(^|\.)(youtube\.com|youtu\.be|twitch\.tv|tiktok\.com|dailymotion\.com|vimeo\.com|x\.com|twitter\.com|instagram\.com|facebook\.com|fb\.watch|reddit\.com|soundcloud\.com|bilibili\.com|rumble\.com|kick\.com)$/i;
function classify(t) {
  t = t.trim();
  if (/^magnet:\?/i.test(t)) return "torrent";
  let u; try { u = new URL(t); } catch { return null; }
  if (!/^https?:$/.test(u.protocol)) return null;
  if (/\.torrent$/i.test(u.pathname)) return "torrent";
  if (VIDEO_SITES.test(u.hostname)) return "video";
  return "file";
}
const KIND_TEXT = {
  torrent: ["Download torrent", "Torrent: only the video files are downloaded, then added to your videos."],
  video: ["Save video", "Video page: the server saves the video in the best quality, ready to watch."],
  file: ["Download file", "Direct file: the server downloads it at its full speed."],
};
$("dinput").addEventListener("input", () => {
  const k = classify($("dinput").value);
  $("derr").textContent = "";
  $("dgo").disabled = !k;
  $("dgo").textContent = k ? KIND_TEXT[k][0] : "Download";
  $("dkind").textContent = k ? KIND_TEXT[k][1] : ($("dinput").value.trim() ? "That doesn't look like a link." : "Everything downloads to the server at its full speed.");
});
async function postJson(url, body) {
  const r = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }).catch(() => null);
  if (!r) return { error: "The server could not be reached." };
  const j = await r.json().catch(() => ({}));
  return r.ok ? j : { error: j.error || "It could not be started." };
}
async function startDownload(kind, link) {
  $("derr").textContent = "";
  $("dgo").disabled = true;
  const res = kind === "torrent" ? await postJson("/api/torrent", { link })
    : kind === "video" ? await postJson("/api/video", { source: "url", url: link, height: hdQuality || 1080 })
    : await postJson("/api/fetch", { url: link });
  if (res.error) { $("derr").textContent = res.error; $("dgo").disabled = false; return; }
  $("dinput").value = "";
  $("dinput").dispatchEvent(new Event("input"));
  setTab("active");
  refreshPanel();
}
$("dadd").onsubmit = (e) => { e.preventDefault(); const k = classify($("dinput").value); if (k) startDownload(k, $("dinput").value.trim()); };
$("tfile").onchange = () => {
  const f = $("tfile").files[0];
  if (!f) return;
  if (f.size > 8 << 20) { $("derr").textContent = "That file is too large to be a .torrent file."; return; }
  const rd = new FileReader();
  rd.onload = async () => {
    $("tfile").value = "";
    const res = await postJson("/api/torrent", { file: String(rd.result) });
    if (res.error) { $("derr").textContent = res.error; return; }
    setTab("active"); refreshPanel();
  };
  rd.readAsDataURL(f);
};

function setTab(t) {
  dtab = t;
  if (t !== "files" && selectMode) { selectMode = false; selected.clear(); $("dsel").hidden = true; }
  document.querySelectorAll(".dtabs [data-tab]").forEach((b) => b.classList.toggle("on", b.dataset.tab === t));
  $("jobs").hidden = t !== "active";
  $("files").hidden = t !== "files";
  $("dfilter").hidden = $("dsort").hidden = t !== "files";
  render();
}
document.querySelectorAll(".dtabs [data-tab]").forEach((b) => { b.onclick = () => setTab(b.dataset.tab); });
$("dfilter").oninput = render;
$("dsort").onchange = render;

async function refreshPanel() {
  const [f, j] = await Promise.all([fetch("/api/files").then((r) => r.json()), fetch("/api/fetches").then((r) => r.json())]).catch(() => [null, null]);
  if (!f) return;
  lastFiles = f; lastJobs = j || [];
  const pct = f.quota ? Math.min(100, (f.used / f.quota) * 100) : 0;
  $("dused").textContent = `${fmt(f.used)} of ${fmt(f.quota)} used`;
  $("dfree").textContent = `${fmt(f.free)} free on the server · kept ${f.keep_days} days`;
  const bar = $("dbarfill");
  bar.style.width = pct + "%";
  bar.className = pct > 90 ? "bad" : pct > 75 ? "warn" : "";
  render();
}

const api = (method, url) => fetch(url, { method }).then(async (r) => { if (!r.ok) { const j = await r.json().catch(() => ({})); $("derr").textContent = j.error || "That didn't work."; } refreshPanel(); });
function jobRow(x) {
  const kind = x.kind || "file";
  const running = x.status === "running", failed = x.status === "failed", paused = x.status === "paused", done = x.status === "done";
  const name = x.name && !/^Getting video information|^Reading the torrent|^Finding peers/.test(x.name) ? x.name : (kind === "torrent" ? "Torrent" : x.url);
  const stage = !running ? "" : /^Getting video information/.test(x.name) ? "Getting the video's details…" : /^Reading the torrent/.test(x.name) ? "Reading the torrent…" : /^Finding peers/.test(x.name) ? "Finding peers for this magnet link…" : "";
  const kids = [el("div", { class: "dname", title: name }, name)];
  const acts = el("div", { class: "dacts" });
  const pct = x.size ? Math.min(100, (x.done / x.size) * 100) : 0;
  const progress = () => { const p = el("div", { class: "dprog" + (x.size || !running ? "" : " indet") + (running ? "" : " still") }, el("i")); p.firstChild.style.width = pct + "%"; return p; };
  const sizes = x.size ? `${Math.floor(pct)}% · ${fmt(x.done)} of ${fmt(x.size)}` : x.done ? fmt(x.done) : "";
  const removeList = act("x", "Remove from the list (keeps the data on the server)", () => api("DELETE", `/api/fetches/${x.id}`));
  const deleteDisk = (what) => act("del", what, () => { if (confirm(`${what}?`)) api("DELETE", `/api/fetches/${x.id}?files=1`); }, "danger");
  if (running) {
    const bps = x.size ? speedOf("j" + x.id, x.done) : 0;
    const live = [stage || sizes, bps > 0 ? `${fmt(bps)}/s` : "", bps > 0 && x.size ? fmtEta((x.size - x.done) / bps) : ""].filter(Boolean).join(" · ");
    kids.push(progress(), el("div", { class: "dsub" }, live), x.info ? el("div", { class: "dsub" }, x.info) : null);
    if (!(x.info || "").includes("live")) acts.append(act("pause", "Pause (resume later)", () => api("POST", `/api/fetches/${x.id}/pause`)));
    acts.append(act("x", "Cancel and delete what was downloaded", () => { if (confirm("Cancel this download and delete what was downloaded?")) api("DELETE", `/api/fetches/${x.id}?files=1`); }, "danger"));
  } else if (paused || failed) {
    if (x.size || x.done) kids.push(progress());
    const why = paused ? "Paused" : (x.error === "cancelled" ? "Stopped" : x.error === "interrupted" ? "Interrupted (server restarted)" : (x.error || "Failed"));
    kids.push(el("div", { class: "dsub" + (failed ? " bad" : "") }, [why, sizes].filter(Boolean).join(" · ")));
    acts.append(act("resume", "Resume from where it stopped", () => api("POST", `/api/fetches/${x.id}/resume`)), removeList, deleteDisk("Delete the downloaded part from the server"));
  } else if (done) {
    const fileExists = lastFiles && lastFiles.files.some((f) => f.name === x.name);
    kids.push(el("div", { class: "dsub ok" }, ["Done", x.size ? fmt(x.size) : "", kind === "torrent" ? x.error : x.info].filter(Boolean).join(" · ")));
    if (fileExists && MEDIA.test(x.name)) acts.append(act("play", "Play", () => { $("panel").hidden = true; openWatch(); playFile(x.name); }));
    acts.append(removeList, deleteDisk(kind === "torrent" ? "Delete the downloaded videos from the server" : "Delete the file from the server"));
  }
  const thumb = done && MEDIA.test(x.name || "") ? x.name : null;
  return el("li", { class: "ditem" }, iconBox(kind, thumb), el("div", { class: "dmain" }, ...kids), acts);
}

function visibleFiles() {
  if (!lastFiles) return [];
  const q = $("dfilter").value.trim().toLowerCase();
  const sort = $("dsort").value;
  return lastFiles.files.filter((f) => !f.partial && (!q || f.name.toLowerCase().includes(q)))
    .sort((a, b) => sort === "size" ? b.size - a.size : sort === "name" ? a.name.localeCompare(b.name) : b.mtime - a.mtime);
}

function render() {
  if (!lastFiles) return;
  const recent = Date.now() / 1000 - 3600 * 6;
  const jobs = lastJobs.filter((x) => x.status === "running" || x.created > recent);
  // Downloads started inside Chrome are files still named *.crdownload.
  const chromeParts = lastFiles.files.filter((f) => f.partial);
  const files = lastFiles.files.filter((f) => !f.partial);
  $("dbulk").hidden = selectMode || (dtab === "files" ? !files.length : !lastJobs.some((x) => x.status === "done"));
  $("dselect").hidden = dtab !== "files";
  $("dclear").hidden = dtab !== "active" || !lastJobs.some((x) => x.status === "done");
  const running = jobs.filter((x) => x.status === "running").length + chromeParts.length;
  $("nact").textContent = running ? String(running) : "";
  $("nfiles").textContent = files.length ? String(files.length) : "";
  if (dtab === "active") {
    const ul = $("jobs");
    ul.replaceChildren();
    for (const f of chromeParts) {
      const bps = speedOf("c" + f.name, f.size);
      ul.append(el("li", { class: "ditem" }, iconBox("chrome"), el("div", { class: "dmain" },
        el("div", { class: "dname", title: f.name }, f.name.replace(/\.crdownload$/, "").replace(/^Unconfirmed \d+$/, "Download from the browser")),
        (() => { const p = el("div", { class: "dprog indet" }, el("i")); return p; })(),
        el("div", { class: "dsub" }, ["Downloading in the browser", fmt(f.size), bps > 0 ? `${fmt(bps)}/s` : ""].filter(Boolean).join(" · "))), el("div", { class: "dacts" })));
    }
    for (const x of jobs) ul.append(jobRow(x));
    if (!ul.children.length) ul.append(el("li", { class: "dempty" }, "Nothing in progress.", el("br"), "Paste a link above, or download something in the browser: it lands here."));
  } else {
    const list = visibleFiles();
    const ul = $("files");
    ul.replaceChildren();
    for (const f of list) {
      const href = `/files/${encodeURIComponent(f.name)}`;
      const media = MEDIA.test(f.name);
      const acts = el("div", { class: "dacts" });
      if (media) acts.append(act("play", "Play", () => { $("panel").hidden = true; openWatch(); playFile(f.name); }));
      const save = el("a", { href, download: f.name, title: "Save to this device", "aria-label": "Save to this device" }, svg(ICON.save, 16));
      acts.append(save, act("del", "Delete from the server", async () => {
        if (!confirm(`Delete "${f.name}" from the server?`)) return;
        await fetch(`/api/files/${encodeURIComponent(f.name)}`, { method: "DELETE" });
        refreshPanel();
      }, "danger"));
      const when = new Date(f.mtime * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
      const info = el("div", { class: "dmain" }, el("div", { class: "dname", title: f.name }, f.name), el("div", { class: "dsub" }, `${fmt(f.size)} · ${when}`));
      if (selectMode) {
        const box = el("input", { type: "checkbox", "aria-label": `Select ${f.name}` });
        box.checked = selected.has(f.name);
        const li = el("li", { class: "ditem sel" + (box.checked ? " on" : "") }, box, iconBox(media ? "video" : "file", media ? f.name : null), info);
        li.onclick = (e) => {
          if (e.target !== box) box.checked = !box.checked;
          if (box.checked) selected.add(f.name); else selected.delete(f.name);
          li.classList.toggle("on", box.checked);
          $("dselall").checked = selected.size === list.length;
          updateSel();
        };
        ul.append(li);
        continue;
      }
      ul.append(el("li", { class: "ditem" }, iconBox(media ? "video" : "file", media ? f.name : null), info, acts));
    }
    if (!list.length) ul.append(el("li", { class: "dempty" }, q ? "No file matches this filter." : "No files yet."));
  }
}

$("dl").onclick = () => {
  const p = $("panel");
  p.hidden = !p.hidden;
  clearInterval(panelTimer);
  if (!p.hidden) { refreshPanel(); panelTimer = setInterval(refreshPanel, 1000); setTimeout(() => $("dinput").focus(), 50); }
};
$("close").onclick = () => { $("panel").hidden = true; clearInterval(panelTimer); sink.focus(); };
$("panel").addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); $("close").click(); } });
// ---------- Watch in HD ----------
// The server fetches the original video (yt-dlp) at its own speed. Playback starts from a live
// stream while it downloads, then switches to the saved file, which can be seeked anywhere.
const pvideo = $("pvideo");
const enc = encodeURIComponent;
let hdQuality = +(localStorage.getItem("bt-hd-q") ?? 0); // 0 = Auto
let job = null, jobTimer = 0, current = null, wasMuted = true, library = [];

function markQuality() { document.querySelectorAll(".hdq [data-h]").forEach((b) => b.classList.toggle("on", +b.dataset.h === hdQuality)); }
markQuality();
document.querySelectorAll(".hdq [data-h]").forEach((b) => {
  b.onclick = (e) => { e.stopPropagation(); hdQuality = +b.dataset.h; localStorage.setItem("bt-hd-q", hdQuality); markQuality(); };
});
$("hd").onclick = () => {
  const m = $("hdmenu");
  m.style.left = $("hd").offsetLeft + "px";
  const link = /^https?:\/\//i.test(lastRemoteCopy.trim()) ? lastRemoteCopy.trim() : "";
  $("hdcliptext").textContent = link || 'Right-click a post, then "Copy link"';
  m.hidden = !m.hidden;
};
$("hdtab").onclick = () => { $("hdmenu").hidden = true; startJob("tab"); };
$("hdclip").onclick = () => { $("hdmenu").hidden = true; startJob("clipboard"); };
$("hdlib").onclick = async () => {
  $("hdmenu").hidden = true;
  openWatch();
  await loadLibrary();
  if (!current && !job) showResults("");
  $("wsearch").focus();
};

const fmtTime = (t) => { if (!isFinite(t)) return ""; t = Math.round(t); const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s = t % 60; return (h ? h + ":" + String(m).padStart(2, "0") : m) + ":" + String(s).padStart(2, "0"); };
const fmtCount = (n) => n >= 1e9 ? (n / 1e9).toFixed(1) + "B" : n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e3 ? (n / 1e3).toFixed(n >= 1e4 ? 0 : 1) + "K" : String(n);
function fmtDate(d) { if (!d || d.length !== 8) return ""; const dt = new Date(+d.slice(0, 4), +d.slice(4, 6) - 1, +d.slice(6, 8)); return dt.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" }); }
function ago(ts) { const s = Date.now() / 1000 - ts; if (s < 3600) return Math.max(1, Math.round(s / 60)) + " min ago"; if (s < 86400) return Math.round(s / 3600) + " h ago"; return Math.round(s / 86400) + " d ago"; }

const SITES = { youtube: "YouTube", youtubetab: "YouTube", tiktok: "TikTok", twitchvod: "Twitch", twitchclips: "Twitch", twitchstream: "Twitch", dailymotion: "Dailymotion", vimeo: "Vimeo", twitter: "X", instagram: "Instagram", facebook: "Facebook", reddit: "Reddit" };
const siteName = (k) => (k ? SITES[k.toLowerCase()] || k : "");

function showWait(text, sub = "", pct = null, spinning = true) {
  $("pwait").hidden = false;
  $("pmsg").textContent = text;
  $("psub").textContent = sub;
  $("pspin").hidden = !spinning;
  $("pbar").parentElement.style.visibility = pct == null ? "hidden" : "visible";
  $("pbar").style.width = (pct || 0) + "%";
}

function openWatch() {
  if (!watching) {
    watching = true;
    releaseAll();
    wasMuted = video.muted;
    video.muted = true;
    // Stop the browser stream completely so the whole connection goes to the video.
    if (ws && ws.readyState === 1) ws.send(JSON.stringify({ t: "pause", on: true }));
  }
  $("player").hidden = false;
  $("bar").classList.remove("show");
  loadLibrary();
}
function closeWatch() {
  stopMse();
  detachAudio();
  $("wq").hidden = true; $("wqmenu").hidden = true; $("wstream").hidden = true;
  savePos();
  clearTimeout(jobTimer);
  job = null;
  pvideo.pause();
  pvideo.removeAttribute("src");
  pvideo.load();
  $("player").hidden = true;
  watching = false;
  gate.want = false;
  video.muted = wasMuted;
  if (ws && ws.readyState === 1) ws.send(JSON.stringify({ t: "pause", on: false }));
  sentKbps = 0;
  setBitrate(target);
  sink.focus({ preventScroll: true });
}
$("pclose").onclick = closeWatch;

function showMeta(meta, name) {
  meta = meta || {};
  const title = meta.title || (name || "").replace(/\.[a-z0-9]+$/i, "") || "Video";
  $("wtitle").textContent = title;
  document.title = title + " · browser-t";
  const up = meta.uploader || "";
  $("wavatar").textContent = up ? up.trim()[0].toUpperCase() : "";
  $("wchan").textContent = up;
  if (meta.channel_url) $("wchan").href = meta.channel_url; else $("wchan").removeAttribute("href");
  const q = meta.height ? `${meta.height}p${meta.fps && meta.fps > 30 ? Math.round(meta.fps) : ""}` : "";
  $("wsite").textContent = [siteName(meta.site), q].filter(Boolean).join(" · ");
  const stats = [meta.view_count != null ? fmtCount(meta.view_count) + " views" : "", fmtDate(meta.upload_date), meta.like_count ? fmtCount(meta.like_count) + " likes" : ""].filter(Boolean).join(" · ");
  $("wstats").textContent = stats;
  $("wdesc").textContent = meta.description || "";
  $("wdescbox").hidden = !stats && !meta.description;
  $("wdescbox").classList.remove("open");
  $("wmore").hidden = !meta.description || meta.description.length < 160;
  $("wmore").textContent = "Show more";
  $("wopen").hidden = !meta.webpage_url;
  if (meta.webpage_url) $("wopen").href = meta.webpage_url;
}
$("wmore").onclick = () => { const b = $("wdescbox"); b.classList.toggle("open"); $("wmore").textContent = b.classList.contains("open") ? "Show less" : "Show more"; };

function resetStage() {
  stopMse();
  detachAudio();
  pvideo.playbackRate = 1;
  pvideo.pause();
  pvideo.removeAttribute("src");
  pvideo.load();
  $("wposter").hidden = true;
  $("psave").hidden = true;
  $("wdel").hidden = true;
  $("wserver").textContent = "";
}

// Measure this device's real download speed from the server (about 2 seconds).
async function measureKbps() {
  try {
    const ctl = new AbortController();
    const r = await fetch(`/api/speedtest?bytes=${16 << 20}&_=${Date.now()}`, { signal: ctl.signal, cache: "no-store" });
    const rd = r.body.getReader();
    const t0 = performance.now();
    let bytes = 0, t1 = 0, b1 = 0;
    for (;;) {
      const { done, value } = await rd.read();
      if (done) break;
      bytes += value.length;
      const el = performance.now() - t0;
      if (!t1 && el > 400) { t1 = performance.now(); b1 = bytes; } // skip the TCP ramp-up
      if (el > 2600) { ctl.abort(); break; }
    }
    const secs = t1 ? (performance.now() - t1) / 1000 : (performance.now() - t0) / 1000;
    return Math.round((((bytes - b1) * 8) / Math.max(secs, 0.2)) / 1000);
  } catch { return 0; }
}

async function startJob(source, opts = {}) {
  openWatch();
  savePos();
  resetStage();
  current = null;
  stalls = [];
  if (!opts.keepTitle) showMeta({ title: source === "tab" ? "Reading the address of the open tab…" : source === "clipboard" ? "Reading the copied link…" : "Getting the video…" });
  const body = { source, height: hdQuality || undefined };
  if (opts.url) body.url = opts.url;
  let budget = opts.budget || 0;
  if (!hdQuality && !budget) {
    showWait("Checking your connection…");
    const k = await measureKbps();
    if (k > 0) budget = Math.max(300, Math.round(k * 0.7));
    $("wserver").textContent = k ? `Your connection ≈ ${rate(k * 1000)}` : "";
  }
  if (budget) body.max_kbps = budget;
  showWait("Getting the video…");
  let j = {};
  try {
    const r = await fetch("/api/video", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    j = await r.json().catch(() => ({}));
    if (!r.ok) { showMeta({ title: "This video could not be opened" }); return showWait(j.error || "The video could not be fetched.", "", null, false); }
  } catch { return showWait("The server could not be reached.", "", null, false); }
  job = { id: j.id, live: false, url: j.url, budget, broadcast: false };
  showWait("Getting the video…", j.url);
  pollJob();
}

async function pollJob() {
  if (!job) return;
  const id = job.id;
  const r = await fetch(`/api/video/${id}`).catch(() => null);
  if (!job || job.id !== id) return;
  if (!r || !r.ok) { jobTimer = setTimeout(pollJob, 1000); return; }
  const st = await r.json();
  if (st.meta) showMeta(st.meta);
  const pct = st.size ? Math.min(100, (st.done / st.size) * 100) : 0;
  if (st.status === "failed") { job = null; $("wserver").textContent = ""; return showWait(st.error || "The video could not be fetched.", "", null, false); }
  if (st.status === "live") {
    $("wserver").textContent = "● LIVE · played through the server, not saved";
    if (!job.live) {
      job.live = true;
      job.broadcast = true;
      playLive(`/api/video/${id}/live`, st.codecs, "broadcast", "Joining the live stream…");
    }
    return; // nothing more to poll for a broadcast
  }
  if (st.status === "done") {
    $("wserver").textContent = "Saved on the server";
    const name = st.file;
    job = null;
    loadLibrary();
    return playFile(name, st.meta, true);
  }
  $("wserver").textContent = st.size ? `Server copy ${Math.round(pct)}% · ${fmt(st.done)} of ${fmt(st.size)}` : "Server copy starting…";
  if (st.live && !job.live) {
    job.live = true;
    playLive(`/api/video/${id}/live`, st.codecs, "follow", "Starting…");
  } else if (!st.live && pvideo.paused) {
    showWait(st.status === "info" ? "Getting the video…" : "The server is fetching the video…", st.size ? `${fmt(st.done)} of ${fmt(st.size)}` : "", st.size ? pct : null);
  }
  jobTimer = setTimeout(pollJob, 700);
}
// ----- Buffering like YouTube: start or resume only with a few seconds in hand -----
// gate.need: seconds of video that must be loaded ahead before playing (0 = no gate).
const gate = { need: 0, want: false, holding: false };
let stalls = [];
function ahead() {
  const b = pvideo.buffered, t = pvideo.currentTime;
  for (let i = 0; i < b.length; i++) if (b.start(i) <= t + 0.25 && b.end(i) > t) return b.end(i) - t;
  return 0;
}
// Live streams go through Media Source Extensions: the page keeps downloading even while the
// video waits, so we control the buffer, and can speed up slightly to stay close to live.
let mse = null;
// ----- Sound from a separate track (files whose own audio browsers can't play: AC-3, DTS…) -----
const paudio = new Audio();
paudio.preload = "auto";
let extAudio = false;
const snd = () => (extAudio ? paudio : pvideo);
function syncSound() {
  const t = snd();
  $("wvol").value = t.muted ? 0 : t.volume;
  $("wmute").classList.toggle("muted", t.muted || t.volume === 0);
  localStorage.setItem("bt-vol", t.volume);
  localStorage.setItem("bt-muted", t.muted ? "1" : "0");
}
function detachAudio() {
  extAudio = false;
  paudio.pause();
  paudio.removeAttribute("src");
  paudio.load();
  $("wsound").hidden = true;
  $("wfixaudio").hidden = true;
}
function attachTrack(file) {
  extAudio = true;
  paudio.src = `/api/audio/${enc(file)}`;
  paudio.volume = +(localStorage.getItem("bt-vol") || 1);
  paudio.muted = localStorage.getItem("bt-muted") === "1";
  paudio.playbackRate = pvideo.playbackRate;
  const go = () => { paudio.currentTime = pvideo.currentTime || 0; if (!pvideo.paused) paudio.play().catch(() => {}); };
  if (paudio.readyState >= 1) go(); else paudio.addEventListener("loadedmetadata", go, { once: true });
  $("wsound").hidden = false;
  syncSound();
}
function setupSound(name, meta) {
  detachAudio();
  const tracks = (meta && meta.audio) || [];
  if (tracks.length) {
    const sel = $("wlang");
    sel.replaceChildren(...tracks.map((t) => new Option(t.label, t.file)));
    const pref = localStorage.getItem("bt-lang");
    const pick = tracks.find((t) => t.lang === pref) || tracks[0];
    sel.value = pick.file;
    sel.hidden = tracks.length < 2;
    sel.onchange = () => { const t = tracks.find((x) => x.file === sel.value); if (t) localStorage.setItem("bt-lang", t.lang); attachTrack(sel.value); };
    attachTrack(pick.file);
  } else if (/\.(mkv|avi|mov)$/i.test(name)) {
    // The browser may not play this file's sound; offer to convert it.
    $("wfixaudio").hidden = false;
    $("wfixaudio").onclick = async () => {
      const b = $("wfixaudio");
      b.disabled = true; b.textContent = "Preparing sound… (1–2 min)";
      const r = await fetch(`/api/library/${enc(name)}/audio`, { method: "POST" }).catch(() => null);
      const got = r && r.ok ? await r.json() : null;
      b.disabled = false; b.textContent = "Enable sound";
      if (!got || !got.length) { b.hidden = true; note("This file's sound already plays in the browser."); return; }
      await loadLibrary();
      if (current === name) setupSound(name, { ...(meta || {}), audio: got });
    };
  }
}
$("wmute").onclick = () => { paudio.muted = !paudio.muted; if (!paudio.muted && paudio.volume === 0) paudio.volume = 0.5; syncSound(); };
$("wvol").oninput = () => { paudio.volume = +$("wvol").value; paudio.muted = paudio.volume === 0; syncSound(); };
// Keep the separate track in step with the picture.
pvideo.addEventListener("play", () => { if (extAudio) { paudio.currentTime = pvideo.currentTime; paudio.play().catch(() => {}); } });
pvideo.addEventListener("playing", () => { if (extAudio) { paudio.currentTime = pvideo.currentTime; paudio.play().catch(() => {}); } });
pvideo.addEventListener("pause", () => { if (extAudio) paudio.pause(); });
pvideo.addEventListener("waiting", () => { if (extAudio) paudio.pause(); });
pvideo.addEventListener("seeked", () => { if (extAudio) paudio.currentTime = pvideo.currentTime; });
pvideo.addEventListener("ratechange", () => { paudio.playbackRate = pvideo.playbackRate; });
pvideo.addEventListener("timeupdate", () => {
  if (extAudio && !pvideo.paused && Math.abs(paudio.currentTime - pvideo.currentTime) > 0.3) paudio.currentTime = pvideo.currentTime;
});

function stopMse() { if (mse) { mse.ctl.abort(); mse = null; } }
async function playLive(url, codecs, kind, msg) {
  stopMse();
  const type = `video/mp4; codecs="${codecs}"`;
  if (!codecs || !window.MediaSource || !MediaSource.isTypeSupported(type)) return startGated(url, kind === "broadcast" ? 3 : 2, msg);
  const me = { ctl: new AbortController(), kind };
  mse = me;
  const ms = new MediaSource();
  gate.need = kind === "broadcast" ? 3 : 2; gate.want = true; gate.holding = true;
  pvideo.autoplay = false;
  pvideo.src = URL.createObjectURL(ms);
  showWait(msg, "", null, true);
  await new Promise((r) => ms.addEventListener("sourceopen", r, { once: true }));
  let sb;
  try { sb = ms.addSourceBuffer(type); } catch { mse = null; return startGated(url, gate.need, msg); }
  const queue = [];
  const pump = () => {
    if (mse !== me || sb.updating || !queue.length) return;
    try {
      // Keep memory small: drop what was played more than 30 s ago.
      const t = pvideo.currentTime;
      if (sb.buffered.length && t - sb.buffered.start(0) > 40) { sb.remove(0, t - 30); return; }
      sb.appendBuffer(queue.shift());
    } catch (e) { if (e.name === "QuotaExceededError") setTimeout(pump, 500); }
  };
  sb.addEventListener("updateend", pump);
  try {
    const r = await fetch(url, { signal: me.ctl.signal, cache: "no-store" });
    const rd = r.body.getReader();
    for (;;) {
      const { done, value } = await rd.read();
      if (done || mse !== me) break;
      queue.push(value);
      pump();
    }
    if (mse === me) { const end = () => { if (!sb.updating && !queue.length) { try { ms.endOfStream(); } catch {} } else setTimeout(end, 200); }; end(); }
  } catch {}
}
// Stay near the live edge: when more than 6 s is buffered, play 8% faster until 3 s remain.
setInterval(() => {
  if (!mse || mse.kind !== "broadcast" || pvideo.paused) return;
  const a = ahead();
  if (a > 6 && pvideo.playbackRate === 1) pvideo.playbackRate = 1.08;
  else if (a < 3 && pvideo.playbackRate !== 1) pvideo.playbackRate = 1;
}, 500);

function startGated(src, need, msg) {
  gate.need = need; gate.want = true; gate.holding = true;
  pvideo.autoplay = false;
  pvideo.src = src;
  showWait(msg, "", null, true);
}
function note(text) { const n = $("wnote"); n.textContent = text; n.hidden = false; clearTimeout(note.t); note.t = setTimeout(() => { n.hidden = true; }, 5000); }
setInterval(() => {
  if (!watching || !gate.holding) return;
  // Safety: never stay stuck waiting; after 8 s, play with what is there.
  gate.since = gate.since || Date.now();
  if (Date.now() - gate.since > 8000) { gate.need = 0.5; }
  const a = ahead();
  const need = gate.need;
  if (a >= need || (isFinite(pvideo.duration) && pvideo.currentTime + a >= pvideo.duration - 0.5)) {
    gate.holding = false;
    $("pwait").hidden = true;
    if (gate.want) pvideo.play().catch(() => {});
  } else if (!$("pwait").hidden || pvideo.paused) {
    $("psub").textContent = `${a.toFixed(1)} s of ${need} s loaded`;
  }
}, 250);
pvideo.addEventListener("playing", () => { $("pwait").hidden = true; gate.holding = false; gate.since = 0; });
pvideo.addEventListener("canplay", () => { if (!mse && gate.want && pvideo.paused) pvideo.play().catch(() => {}); });
pvideo.addEventListener("waiting", () => {
  if (!watching || !gate.want || pvideo.seeking) return;
  // The video player shows its own buffering spinner: add nothing over it, and never pause
  // (the page keeps downloading MSE streams anyway; Chrome stops downloading a paused file).
  if (!mse) return;
  if (job && job.broadcast) {
    const now = Date.now();
    stalls = stalls.filter((t) => now - t < 60000);
    stalls.push(now);
    if (stalls.length >= 2) stepDown();
  }
  return;
  // Ran out of video: hold until a comfortable buffer is back instead of stuttering.
  const now = Date.now();
  stalls = stalls.filter((t) => now - t < 60000);
  stalls.push(now);
  gate.need = Math.min(10, 4 + 2 * (stalls.length - 1));
  gate.holding = true;
  pvideo.pause();
  showWait("Buffering…", "", null, true);
  // A live broadcast that keeps stalling: drop one quality step, like YouTube's Auto.
  if (job && job.broadcast && stalls.length >= 2) stepDown();
});
pvideo.addEventListener("play", () => { gate.want = true; });
pvideo.addEventListener("pause", () => { if (!gate.holding) gate.want = false; });
async function stepDown() {
  const j = job;
  if (!j || j.stepping) return;
  j.stepping = true;
  const cur = j.budget || (hdQuality >= 1080 ? 6000 : hdQuality >= 720 ? 2500 : 1400);
  const next = Math.max(300, Math.round(cur * 0.55));
  note(`Your connection can't keep up: switching to a lower quality (≤ ${rate(next * 1000)})`);
  clearTimeout(jobTimer);
  await startJob("url", { url: j.url, budget: next, keepTitle: true });
}

// Play a saved file. When `fromLive` is set, keep the position reached in the live stream.
function playFile(name, meta, fromLive = false, startAt = null) {
  const t = startAt != null ? startAt : fromLive ? pvideo.currentTime : savedPos(name);
  const wasPlaying = startAt != null || fromLive ? !pvideo.paused || startAt != null : true;
  savePos();
  current = name;
  const item = library.find((x) => x.name === name);
  meta = meta || (item && item.meta);
  showMeta(meta, name);
  const src = `/files/${enc(name)}`;
  $("psave").href = src;
  $("psave").setAttribute("download", name);
  $("psave").hidden = false;
  $("wdel").hidden = false;
  if (!fromLive) { $("wserver").textContent = "Saved on the server"; showWait("Loading…", "", null, true); }
  if (meta && meta.thumb) { $("wposter").src = `/api/thumb/${enc(name)}`; $("wposter").hidden = false; }
  setupSound(name, meta);
  setupQuality(name, meta);
  $("wstream").hidden = false;
  $("wstream").onclick = async () => {
    const at = Math.floor(pvideo.currentTime || 0);
    const r = await fetch(`/api/library/${enc(name)}/stream`, { method: "POST" }).catch(() => null);
    if (!r || !r.ok) { note("The server player could not start."); return; }
    closeWatch();
    streamTip(at);
  };
  gate.need = 0; gate.want = wasPlaying; gate.holding = false;
  stopMse();
  pvideo.autoplay = wasPlaying;
  pvideo.playbackRate = +(localStorage.getItem("bt-rate") || 1);
  pvideo.src = src + "?inline=1";
  pvideo.addEventListener("loadedmetadata", () => {
    if (t > 5 && t < pvideo.duration - 5) pvideo.currentTime = t;
  }, { once: true });
  markCurrent();
  pvideo.focus({ preventScroll: true });
}

// Resume where you stopped; remember volume and speed.
const savedPos = (name) => +(localStorage.getItem("bt-pos:" + name) || 0);
function savePos() {
  if (!current || !isFinite(pvideo.duration)) return;
  const t = pvideo.currentTime;
  if (t > 5 && t < pvideo.duration - 10) localStorage.setItem("bt-pos:" + current, String(Math.floor(t)));
  else localStorage.removeItem("bt-pos:" + current);
}
let posTimer = 0;
pvideo.addEventListener("timeupdate", () => { if (Date.now() - posTimer > 5000) { posTimer = Date.now(); savePos(); } });
pvideo.addEventListener("ended", () => { if (current) localStorage.removeItem("bt-pos:" + current); });
pvideo.volume = +(localStorage.getItem("bt-vol") || 1);
pvideo.muted = localStorage.getItem("bt-muted") === "1";
pvideo.addEventListener("volumechange", () => { localStorage.setItem("bt-vol", pvideo.volume); localStorage.setItem("bt-muted", pvideo.muted ? "1" : "0"); });
pvideo.addEventListener("ratechange", () => { if (!mse) localStorage.setItem("bt-rate", pvideo.playbackRate); });
pvideo.addEventListener("loadedmetadata", () => { pvideo.playbackRate = +(localStorage.getItem("bt-rate") || 1); });

$("wdel").onclick = async () => {
  if (!current) return;
  const name = current;
  if (!confirm("Delete this video from the server?")) return;
  await fetch(`/api/files/${enc(name)}`, { method: "DELETE" });
  localStorage.removeItem("bt-pos:" + name);
  resetStage();
  current = null;
  await loadLibrary();
  if (library[0]) playFile(library[0].name); else { showMeta({ title: "" }); showWait("No videos left.", "", null, false); }
};

// Library ("Your videos")
async function loadLibrary() {
  const r = await fetch("/api/library").catch(() => null);
  library = r && r.ok ? await r.json() : [];
  const ul = $("wlist");
  ul.replaceChildren();
  if (!library.length) { ul.append(el("li", { class: "wempty" }, "Videos you watch in HD are listed here.")); return; }
  for (const x of library) {
    const m = x.meta || {};
    const th = el("div", { class: "wthumb" });
    if (m.thumb) { const img = el("img", { alt: "", loading: "lazy", src: `/api/thumb/${enc(x.name)}` }); img.onerror = () => img.remove(); th.append(img); }
    else th.append(el("span", { class: "wnone" }, "No preview"));
    if (m.duration) th.append(el("span", { class: "wdur" }, fmtTime(m.duration)));
    const info = el("div", {}, el("div", { class: "wlt" }, m.title || x.name), el("div", { class: "wls" }, [m.uploader, siteName(m.site), ago(m.fetched_at || x.mtime)].filter(Boolean).join(" · ")));
    const del = el("button", { class: "wlx", title: "Delete from the server", "aria-label": "Delete" }, "×");
    del.onclick = async (e) => {
      e.stopPropagation();
      if (!confirm(`Delete "${m.title || x.name}" from the server?`)) return;
      await fetch(`/api/files/${enc(x.name)}`, { method: "DELETE" });
      if (current === x.name) { resetStage(); current = null; }
      loadLibrary();
    };
    const li = el("li", { title: m.title || x.name }, th, info, del);
    li.dataset.name = x.name;
    li.onclick = () => { clearTimeout(jobTimer); job = null; playFile(x.name); };
    ul.append(li);
  }
  markCurrent();
  const cur = library.find((x) => x.name === current);
  if (cur && cur.meta && $("wq").textContent.startsWith("Quality")) setupQuality(current, cur.meta);
}
function markCurrent() { document.querySelectorAll("#wlist li").forEach((li) => li.classList.toggle("on", li.dataset.name === current)); }

// YouTube keyboard shortcuts
let osdTimer = 0;
function osd(text) { const o = $("wosd"); o.textContent = text; o.hidden = false; clearTimeout(osdTimer); osdTimer = setTimeout(() => { o.hidden = true; }, 700); }
function seekBy(d) { if (!isFinite(pvideo.duration) && !pvideo.seekable.length) return; pvideo.currentTime = Math.max(0, pvideo.currentTime + d); osd((d > 0 ? "+" : "") + d + " s"); }
document.addEventListener("keydown", (e) => {
  if (!watching || e.ctrlKey || e.metaKey || e.altKey) return;
  if (e.target && /^(INPUT|SELECT)$/.test(e.target.tagName)) return;
  const k = e.key;
  let handled = true;
  if (k === "Escape") { if (!document.fullscreenElement) closeWatch(); else handled = false; }
  else if (k === " " || k === "k" || k === "K") { if (pvideo.paused) { pvideo.play(); osd("Play"); } else { pvideo.pause(); osd("Pause"); } }
  else if (k === "j" || k === "J") seekBy(-10);
  else if (k === "l" || k === "L") seekBy(10);
  else if (k === "ArrowLeft") seekBy(-5);
  else if (k === "ArrowRight") seekBy(5);
  else if (k === "ArrowUp") { const t = snd(); t.volume = Math.min(1, t.volume + 0.05); t.muted = false; osd(Math.round(t.volume * 100) + "%"); syncSound(); }
  else if (k === "ArrowDown") { const t = snd(); t.volume = Math.max(0, t.volume - 0.05); osd(Math.round(t.volume * 100) + "%"); syncSound(); }
  else if (k === "m" || k === "M") { const t = snd(); t.muted = !t.muted; osd(t.muted ? "Muted" : "Sound on"); syncSound(); }
  else if (k === "f" || k === "F") { if (document.fullscreenElement) document.exitFullscreen(); else pvideo.requestFullscreen().catch(() => {}); }
  else if (/^[0-9]$/.test(k) && isFinite(pvideo.duration)) { pvideo.currentTime = pvideo.duration * (+k / 10); osd(k + "0%"); }
  else if (k === ">" || k === "<") {
    const rates = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2];
    let i = rates.indexOf(pvideo.playbackRate); if (i < 0) i = 3;
    i = Math.max(0, Math.min(rates.length - 1, i + (k === ">" ? 1 : -1)));
    pvideo.playbackRate = rates[i]; osd(rates[i] + "×");
  } else handled = false;
  if (handled) e.preventDefault();
}, true);
pvideo.addEventListener("dblclick", () => { if (document.fullscreenElement) document.exitFullscreen(); else pvideo.requestFullscreen().catch(() => {}); });

// ---------- menus: close when clicking elsewhere ----------
document.addEventListener("pointerdown", (e) => {
  for (const [menu, btn] of [["menu", "more"], ["hdmenu", "hd"]]) {
    const m = $(menu);
    if (!m.hidden && !m.contains(e.target) && !$(btn).contains(e.target)) m.hidden = true;
  }
}, true);

// ---------- search: your videos + YouTube ----------
function card(thumbSrc, dur, title, sub, live, onclick) {
  const th = el("div", { class: "wthumb" });
  if (thumbSrc) { const img = el("img", { alt: "", loading: "lazy", src: thumbSrc }); img.onerror = () => img.remove(); th.append(img); }
  else th.append(el("span", { class: "wnone" }, "No preview"));
  if (live) th.append(el("span", { class: "wlive" }, "LIVE"));
  else if (dur) th.append(el("span", { class: "wdur" }, fmtTime(dur)));
  const c = el("div", { class: "wcard", title }, th, el("div", { class: "wct" }, title), el("div", { class: "wcs" }, sub));
  c.onclick = onclick;
  return c;
}
function hideResults() { $("wresults").hidden = true; $("wmain").hidden = false; }
async function showResults(q) {
  $("wmain").hidden = true;
  $("wresults").hidden = false;
  const loc = $("wrlocal"), yt = $("wryt");
  loc.replaceChildren(); yt.replaceChildren();
  const ql = q.toLowerCase();
  const mine = library.filter((x) => !q || ((x.meta && x.meta.title) || x.name).toLowerCase().includes(ql) || ((x.meta && x.meta.uploader) || "").toLowerCase().includes(ql));
  if (mine.length || !q) {
    loc.append(el("h2", {}, q ? "On your server" : "Your videos"));
    const g = el("div", { class: "wgrid" });
    if (!mine.length) g.append(el("p", { class: "wmsg" }, "Nothing yet. Search YouTube above, or download a torrent from the Downloads panel."));
    for (const x of mine) {
      const m = x.meta || {};
      g.append(card(m.thumb ? `/api/thumb/${enc(x.name)}` : "", m.duration, m.title || x.name, [m.uploader, siteName(m.site), ago(m.fetched_at || x.mtime)].filter(Boolean).join(" · "), false,
        () => { hideResults(); clearTimeout(jobTimer); job = null; playFile(x.name); }));
    }
    loc.append(g);
  }
  if (!q) return;
  yt.append(el("h2", {}, "YouTube"), el("p", { class: "wmsg" }, "Searching…"));
  const r = await fetch(`/api/search?q=${enc(q)}`).catch(() => null);
  const items = r && r.ok ? await r.json() : null;
  yt.replaceChildren(el("h2", {}, "YouTube"));
  if (!items) { yt.append(el("p", { class: "wmsg" }, "YouTube search failed. Try again.")); return; }
  const g = el("div", { class: "wgrid" });
  for (const it of items) {
    if (!it.url) continue;
    g.append(card(it.thumb ? `/api/rthumb?u=${enc(it.thumb)}` : "", it.duration, it.title || "Video",
      [it.channel, it.views != null ? fmtCount(it.views) + " views" : ""].filter(Boolean).join(" · "), it.live,
      () => { hideResults(); startJob("url", { url: it.url }); }));
  }
  if (!items.length) g.append(el("p", { class: "wmsg" }, "No results."));
  yt.append(g);
}
$("wsform").onsubmit = (e) => { e.preventDefault(); showResults($("wsearch").value.trim()); };
$("wsearch").addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); $("wsearch").value = ""; hideResults(); } });


// ---------- settings popover ----------
function syncSettings() {
  const q = $("q").value, f = $("fps").value;
  document.querySelectorAll("#qseg [data-v]").forEach((b) => { b.classList.toggle("on", b.dataset.v === q); b.setAttribute("aria-checked", String(b.dataset.v === q)); });
  document.querySelectorAll("#fseg [data-v]").forEach((b) => { b.classList.toggle("on", b.dataset.v === f); b.setAttribute("aria-checked", String(b.dataset.v === f)); });
  $("qhint").textContent = `Up to ${+q / 1000} Mbps for the browser. It lowers itself when your connection struggles.`;
  $("meterswitch").setAttribute("aria-checked", $("meterbtn").getAttribute("aria-pressed") || "true");
}
document.querySelectorAll("#qseg [data-v], #fseg [data-v]").forEach((b) => {
  b.onclick = () => {
    const sel = b.parentElement.id === "qseg" ? $("q") : $("fps");
    if (sel.value === b.dataset.v) return;
    sel.value = b.dataset.v;
    sel.dispatchEvent(new Event("change"));
    syncSettings();
  };
});
$("meterswitch").onclick = () => { $("meterbtn").click(); syncSettings(); };
$("more").addEventListener("click", syncSettings);

// ---------- downloads: select several files ----------
let selectMode = false;
const selected = new Set();
function updateSel() {
  $("dselcount").textContent = selected.size ? `${selected.size} selected` : "Select files";
  $("dseldel").disabled = !selected.size;
  $("dseldel").textContent = selected.size ? `Delete ${selected.size}` : "Delete";
}
function setSelectMode(on) {
  selectMode = on;
  selected.clear();
  $("dsel").hidden = !on;
  $("dselall").checked = false;
  updateSel();
  render();
}
$("dselect").onclick = () => setSelectMode(true);
$("dselcancel").onclick = () => setSelectMode(false);
$("dselall").onchange = () => {
  const names = visibleFiles().map((f) => f.name);
  if ($("dselall").checked) names.forEach((n) => selected.add(n)); else selected.clear();
  updateSel(); render();
};
$("dseldel").onclick = async () => {
  const names = [...selected];
  if (!names.length || !confirm(`Delete ${names.length} file${names.length > 1 ? "s" : ""} from the server?`)) return;
  $("dseldel").disabled = true;
  for (const n of names) await fetch(`/api/files/${encodeURIComponent(n)}`, { method: "DELETE" }).catch(() => {});
  setSelectMode(false);
  refreshPanel();
};
$("dclear").onclick = async () => {
  const done = lastJobs.filter((x) => x.status === "done");
  for (const x of done) await fetch(`/api/fetches/${x.id}`, { method: "DELETE" }).catch(() => {});
  refreshPanel();
};

// ---------- updates ----------
let upPoll = 0;
async function checkUpdate() {
  const r = await fetch("/api/update").catch(() => null);
  if (!r || !r.ok) { $("uphint").textContent = "Couldn't check for updates."; return; }
  const u = await r.json();
  $("upver").textContent = "v" + u.current;
  const st = (u.state && u.state.state) || "";
  const btn = $("upbtn");
  btn.hidden = true;
  if (["requested", "checking", "downloading", "installing"].includes(st)) {
    $("uphint").textContent = st === "installing" ? "Installing… the app restarts in a moment." : "Updating…";
    btn.hidden = false; btn.disabled = true; btn.textContent = "Updating…";
    clearTimeout(upPoll); upPoll = setTimeout(checkUpdate, 2000);
    return;
  }
  if (st === "failed") $("uphint").textContent = (u.state.message || "The last update failed.");
  if (u.available) {
    $("uphint").replaceChildren(document.createTextNode(`Version ${u.latest} is available. `), el("a", { href: u.notes, target: "_blank", rel: "noopener" }, "What's new"));
    btn.hidden = false; btn.disabled = false; btn.textContent = "Update";
  } else if (st !== "failed") {
    $("uphint").textContent = u.latest ? "You're up to date." : "No release published yet.";
  }
}
$("upbtn").onclick = async () => {
  if (!confirm("Install the latest version now? The app restarts for a few seconds.")) return;
  const r = await fetch("/api/update", { method: "POST" }).catch(() => null);
  if (!r || !r.ok) { $("uphint").textContent = "The updater is not installed on this server."; return; }
  checkUpdate();
};
$("more").addEventListener("click", () => { if (!$("menu").hidden) checkUpdate(); });

// ---------- quality menu (like YouTube) ----------
const LADDER = [2160, 1440, 1080, 720, 480, 360, 240, 144];
const qName = (h) => (h >= 2160 ? "2160p" : h >= 1440 ? "1440p" : `${h}p`);
let qSwitch = null;
function setupQuality(name, meta) {
  const btn = $("wq"), menu = $("wqmenu");
  menu.hidden = true;
  // Effective resolution: wide films (e.g. 3840x1600) count by width, so 4K is 4K and 480p is 480p.
  const h = meta ? Math.max(meta.height || 0, Math.round(((meta.width || 0) * 9) / 16)) : 0;
  btn.hidden = false;
  btn.replaceChildren(document.createTextNode(h ? qName(h) : "Quality"), ...(h >= 2160 ? [el("span", { class: "wqbadge" }, "4K")] : []), document.createTextNode(" ▾"));
  menu.replaceChildren(el("div", { class: "wqhead" }, "Quality"));
  const online = meta && meta.webpage_url && meta.site !== "Torrent";
  if (!online) {
    menu.append(el("button", { class: "on", disabled: "" }, el("span", {}, "Original"), el("span", { class: "wqres" }, h ? qName(h) : "")),
      el("div", { class: "wqnote" }, "Only the original quality is available for this file."));
  } else {
    const offered = (meta.heights && meta.heights.length ? meta.heights : LADDER).filter((x) => LADDER.includes(x) || x <= 2160);
    const list = LADDER.filter((x) => offered.some((o) => Math.abs(o - x) <= x * 0.1) || !meta.heights || !meta.heights.length);
    for (const x of list) {
      const b = el("button", { class: Math.abs(x - h) <= x * 0.1 ? "on" : "" }, el("span", {}, qName(x), ...(x >= 2160 ? [el("span", { class: "wqbadge" }, "4K")] : x >= 1440 ? [el("span", { class: "wqbadge" }, "HD")] : [])));
      b.onclick = () => { menu.hidden = true; if (!b.classList.contains("on")) switchQuality(name, meta, x); };
      menu.append(b);
    }
  }
  btn.onclick = (e) => { e.stopPropagation(); menu.hidden = !menu.hidden; };
}
document.addEventListener("pointerdown", (e) => { if (!$("wqmenu").hidden && !$("wqmenu").contains(e.target) && e.target !== $("wq")) $("wqmenu").hidden = true; }, true);
// Fetch the other resolution while the current one keeps playing, then switch at the same moment.
async function switchQuality(name, meta, h) {
  const token = {};
  qSwitch = token;
  $("wq").textContent = `${qName(h)} · loading…`;
  note(`Getting ${qName(h)}… the video keeps playing meanwhile.`);
  const r = await postJson("/api/video", { source: "url", url: meta.webpage_url, height: h });
  if (r.error) { note(r.error); setupQuality(name, meta); return; }
  for (;;) {
    await new Promise((ok) => setTimeout(ok, 1000));
    if (qSwitch !== token || current !== name) return;
    const st = await fetch(`/api/video/${r.id}`).then((x) => x.json()).catch(() => null);
    if (!st) continue;
    if (st.size) $("wq").textContent = `${qName(h)} · ${Math.round((st.done / st.size) * 100)}%`;
    if (st.status === "failed") { note(st.error || "That quality couldn't be loaded."); setupQuality(name, meta); return; }
    if (st.status === "done" && st.file) {
      const at = pvideo.currentTime;
      localStorage.removeItem("bt-pos:" + name);
      playFile(st.file, st.meta, false, at);
      if (st.file !== name) fetch(`/api/files/${encodeURIComponent(name)}`, { method: "DELETE" }).then(loadLibrary);
      note(`Now playing in ${qName(h)}`);
      return;
    }
  }
}

// ---------- "Play in the stream" helper + speed while watching ----------
function streamTip(at) {
  const t = el("div", { class: "pill", style: "bottom:60px;padding:10px 16px;font-size:13px" },
    "Playing in the browser stream · Space: pause · ←/→: seek · F: full screen · Q: stop");
  document.body.append(t);
  setTimeout(() => t.remove(), 9000);
  sink.focus({ preventScroll: true });
}
// While the watch page is open, "You ↓" shows how fast the video itself reaches you.
let wPrev = null;
setInterval(() => {
  if (!watching) { wPrev = null; return; }
  const b = pvideo.buffered;
  let end = 0;
  for (let i = 0; i < b.length; i++) end = Math.max(end, b.end(i));
  const now = performance.now();
  const meta = (library.find((x) => x.name === current) || {}).meta || {};
  const size = (library.find((x) => x.name === current) || {}).size || 0;
  const dur = pvideo.duration && isFinite(pvideo.duration) ? pvideo.duration : meta.duration;
  const bps = size && dur ? (size * 8) / dur : 0;
  if (wPrev && bps && end >= wPrev.end) {
    const got = ((end - wPrev.end) * bps) / ((now - wPrev.t) / 1000);
    $("yrx").textContent = rate(got);
    $("ytx").textContent = "–";
  }
  wPrev = { end, t: now };
}, 1000);

$("pstop").onclick = async () => {
  $("pstop").hidden = true;
  await fetch("/api/player", { method: "DELETE" }).catch(() => {});
  sink.focus({ preventScroll: true });
};

// ---------- start ----------
showBar(); hideBarSoon();
sink.focus();
connect();
