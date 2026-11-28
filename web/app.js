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
  if (!$("q").value) $("q").value = "4000";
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
  ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`);
  ws.onopen = () => ws.send(JSON.stringify({ t: "hello", fps: settings.fps, kbps: settings.kbps }));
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
  pc = null; dc = null;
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
      W = m.w; H = m.h; setResSelect(W, H);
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
  const ks = pressed.get(e.code);
  if (ks !== undefined) { pressed.delete(e.code); send({ t: "k", ks, d: false }); e.preventDefault(); }
  flushClip();
});
sink.addEventListener("paste", (e) => {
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
$("q").onchange = () => { const kbps = +$("q").value; settings.kbps = kbps; saveSettings({ kbps }); ws &&ws.readyState === 1 && ws.send(JSON.stringify({ t: "bitrate", kbps })); };
$("fps").onchange = async () => { await saveSettings({ fps: +$("fps").value }); ws && ws.close(); };
$("res").onchange = async () => {
  let v = $("res").value, w, h;
  if (v === "fit") {
    w = Math.floor(window.innerWidth / 8) * 8; h = Math.floor(window.innerHeight / 8) * 8;
  } else { [w, h] = v.split("x").map(Number); }
  if (w === W && h === H) return setResSelect(W, H);
  show("Changing screen size…");
  await saveSettings({ width: w, height: h });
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

// round trip time
setInterval(async () => {
  if (!pc) return;
  const stats = await pc.getStats().catch(() => null);
  if (!stats) return;
  let rtt = null;
  stats.forEach((s) => { if (s.type === "candidate-pair" && s.nominated && s.state === "succeeded" && s.currentRoundTripTime != null) rtt = s.currentRoundTripTime * 1000; });
  const dot = $("stat").querySelector(".dot");
  if (rtt == null) { $("rtt").textContent = "–"; dot.className = "dot"; return; }
  $("rtt").textContent = `${Math.round(rtt)} ms`;
  dot.className = "dot " + (rtt < 80 ? "ok" : rtt < 180 ? "warn" : "bad");
}, 2000);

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
      if (MEDIA.test(x.name)) row.append(el("a", { href: href + "?inline=1", target: "_blank", rel: "noopener" }, "Play"));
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
