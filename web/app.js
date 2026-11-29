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
function show(text, button) {
  ovtext.textContent = text;
  ovbtn.hidden = !button;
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
  show("Connecting…");
  try { await loadState(); } catch { return later(); }
  // First connection from this window: make the remote screen match it exactly.
  if (!fitOff()) {
    const want = wanted();
    if (want.width !== settings.width || want.height !== settings.height || Math.abs(want.scale - (settings.scale || 1)) > 0.01) {
      show("Matching your screen…");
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
  show("Reconnecting…");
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
    if (s === "failed") { show("Video connection failed. Is UDP blocked on this network?", true); ws && ws.close(); }
  };
}

function onMessage(m) {
  switch (m.t) {
    case "starting": show("Starting the browser…"); break;
    case "screen":
      W = m.w; H = m.h; setResSelect(W, H); layout();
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
    case "clip": gotClip(m.text); break;
    case "restart": show("Restarting…"); break;
    case "kicked":
      stopped = true;
      show("This browser was opened in another tab or device.", true);
      break;
    case "error": show(m.msg || "Error", true); stopped = true; break;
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
  show("Changing screen size…");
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
let prev = null, calm = 0, statTick = 0;
setInterval(async () => {
  if (!pc) return;
  const stats = await pc.getStats().catch(() => null);
  if (!stats) return;
  let rtt = null, v = null;
  stats.forEach((s) => {
    if (s.type === "candidate-pair" && s.nominated && s.state === "succeeded" && s.currentRoundTripTime != null) rtt = s.currentRoundTripTime * 1000;
    if (s.type === "inbound-rtp" && s.kind === "video") v = s;
  });
  const dot = $("stat").querySelector(".dot");
  if (rtt == null) { $("rtt").textContent = "–"; dot.className = "dot"; $("yping").textContent = "–"; }
  else { $("rtt").textContent = `${Math.round(rtt)} ms`; dot.className = "dot " + (rtt < 80 ? "ok" : rtt < 180 ? "warn" : "bad"); $("yping").textContent = `${Math.round(rtt)} ms`; }
  if (!v) return;
  const now = { t: v.timestamp, bytes: v.bytesReceived || 0, lost: v.packetsLost || 0, recv: v.packetsReceived || 0,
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
    $("yrx").textContent = rate(mbps * 1e6);
    // Back off quickly when the connection struggles, climb back slowly when it is calm.
    if (loss > 0.02 || jb > 120 || froze) { target = Math.max(800, target * 0.7); calm = 0; }
    else if (loss < 0.005 && jb < 60) { if (++calm >= 3) target = Math.min(cap, target * 1.12 + 250); }
    else calm = 0;
    setBitrate(watching ? 400 : target);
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
  $("mlabel").textContent = `Server · ${label}`;
  $("month").title = `Server data used since ${d.toUTCString().slice(5, 16)} UTC (download / upload)`;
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
const fmt = (n) => { if (n == null) return "?"; const u = ["B", "KB", "MB", "GB"]; let i = 0; while (n >= 1024 && i < 3) { n /= 1024; i++; } return `${n.toFixed(i ? 1 : 0)} ${u[i]}`; };
const MEDIA = /\.(mp4|webm|mkv|mov|m4v|mp3|m4a|ogg|opus|wav|flac)$/i;
let panelTimer = 0;
function el(tag, attrs, ...kids) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) if (k === "class") n.className = v; else if (k.startsWith("on")) n[k] = v; else n.setAttribute(k, v);
  for (const c of kids) n.append(c);
  return n;
}
async function refreshPanel() {
  const [f, j] = await Promise.all([fetch("/api/files").then((r) => r.json()), fetch("/api/fetches").then((r) => r.json())]).catch(() => [null, null]);
  if (!f) return;
  $("disk").textContent = `Using ${fmt(f.used)} of ${fmt(f.quota)}. Server free space: ${fmt(f.free)}. Files are removed after ${f.keep_days} days.`;
  const jobs = $("jobs"); jobs.replaceChildren();
  for (const x of j.filter((x) => x.status !== "done").slice(0, 8)) {
    const pct = x.size ? Math.min(100, (x.done / x.size) * 100) : 0;
    const row = el("div", { class: "row" }, `${x.status === "running" ? "Fetching" : "Failed"} · ${fmt(x.done)}${x.size ? " of " + fmt(x.size) : ""}${x.error ? " · " + x.error : ""}`);
    if (x.status === "running") row.append(el("button", { onclick: () => fetch(`/api/fetches/${x.id}`, { method: "DELETE" }) }, "Cancel"));
    const li = el("li", {}, el("span", { class: "name" }, x.name || x.url), row);
    if (x.status === "running") { const bar = el("div", { class: "prog" }, el("i")); bar.firstChild.style.width = pct + "%"; li.append(bar); }
    jobs.append(li);
  }
  const files = $("files"); files.replaceChildren();
  if (!f.files.length) files.append(el("li", { class: "empty" }, "No files yet. Anything Chrome downloads lands here."));
  for (const x of f.files) {
    const href = `/files/${encodeURIComponent(x.name)}`;
    const row = el("div", { class: "row" }, x.partial ? `Downloading… ${fmt(x.size)}` : fmt(x.size));
    if (!x.partial) {
      row.append(el("a", { href, download: x.name }, "Save to this device"));
      if (MEDIA.test(x.name)) row.append(el("button", { onclick: () => { openPlayer(); playFile(x.name); } }, "Play"));
      row.append(el("button", { onclick: async () => { await fetch(`/api/files/${encodeURIComponent(x.name)}`, { method: "DELETE" }); refreshPanel(); } }, "Delete"));
    }
    files.append(el("li", {}, el("span", { class: "name" }, x.name), row));
  }
}
$("dl").onclick = () => {
  const p = $("panel");
  p.hidden = !p.hidden;
  clearInterval(panelTimer);
  if (!p.hidden) { refreshPanel(); panelTimer = setInterval(refreshPanel, 1500); }
};
$("close").onclick = () => { $("panel").hidden = true; clearInterval(panelTimer); sink.focus(); };
$("fetch").onsubmit = async (e) => {
  e.preventDefault();
  $("ferr").textContent = "";
  const r = await fetch("/api/fetch", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ url: $("url").value }) });
  if (!r.ok) { const j = await r.json().catch(() => ({})); $("ferr").textContent = j.error || "Could not start the fetch."; return; }
  $("url").value = "";
  refreshPanel();
};

showBar(); hideBarSoon();
sink.focus();
connect();

// ---------- Watch in HD ----------
// The server fetches the original video (yt-dlp) at its own speed; it then plays here, buffered, in full quality.
let hdJob = null, hdTimer = 0, wasMuted = true;
const pvideo = $("pvideo");
$("hd").onclick = () => {
  const m = $("hdmenu");
  m.style.left = $("hd").offsetLeft + "px";
  m.hidden = !m.hidden;
};
document.querySelectorAll("#hdmenu [data-h]").forEach((b) => {
  b.onclick = () => { $("hdmenu").hidden = true; watchHD(+b.dataset.h); };
});
function pmsg(text, sub = "", pct = null) {
  $("pwait").hidden = false;
  $("pmsg").textContent = text;
  $("psub").textContent = sub;
  $("pbar").parentElement.style.visibility = pct == null ? "hidden" : "visible";
  $("pbar").style.width = (pct || 0) + "%";
}
function openPlayer() {
  watching = true;
  releaseAll();
  wasMuted = video.muted;
  video.muted = true;
  setBitrate(400); // keep the live stream light while the video plays
  $("player").hidden = false;
  $("psave").hidden = true;
  $("ptitle").textContent = "Watch in HD";
  $("bar").classList.remove("show");
}
function closePlayer() {
  clearTimeout(hdTimer);
  hdJob = null;
  pvideo.pause();
  pvideo.removeAttribute("src");
  pvideo.load();
  $("player").hidden = true;
  watching = false;
  video.muted = wasMuted;
  setBitrate(target);
  sink.focus({ preventScroll: true });
}
$("pclose").onclick = closePlayer;
document.addEventListener("keydown", (e) => { if (watching && e.key === "Escape" && !document.fullscreenElement) closePlayer(); });
async function watchHD(height) {
  openPlayer();
  pmsg("Reading the address of the open tab…");
  let j = {};
  try {
    const r = await fetch("/api/video", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ height }) });
    j = await r.json().catch(() => ({}));
    if (!r.ok) return pmsg(j.error || "The video could not be fetched.", "Close this window and try again.");
  } catch { return pmsg("The server could not be reached."); }
  hdJob = j.id;
  pmsg("Getting the video…", j.url, 0);
  pollHD();
}
async function pollHD() {
  if (hdJob == null) return;
  const list = await fetch("/api/fetches").then((r) => r.json()).catch(() => null);
  const x = list && list.find((f) => f.id === hdJob);
  if (!x) { hdTimer = setTimeout(pollHD, 800); return; }
  if (x.status === "running") {
    const pct = x.size ? Math.min(99, (x.done / x.size) * 100) : 0;
    pmsg(x.name || "Getting the video…", x.size ? `The server is fetching it: ${fmt(x.done)} of ${fmt(x.size)}` : "The server is preparing the video…", pct);
    hdTimer = setTimeout(pollHD, 600);
  } else if (x.status === "done") {
    playFile(x.name);
  } else {
    pmsg(x.error || "The video could not be fetched.", "Close this window and try again, or try a lower quality.");
  }
}
function playFile(name) {
  const src = `/files/${encodeURIComponent(name)}`;
  $("ptitle").textContent = name.replace(/\.[a-z0-9]+$/i, "");
  $("psave").href = src;
  $("psave").setAttribute("download", name);
  $("psave").hidden = false;
  $("pwait").hidden = true;
  pvideo.src = src + "?inline=1";
  pvideo.play().catch(() => {});
  pvideo.focus();
}
