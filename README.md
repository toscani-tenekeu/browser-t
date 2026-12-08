<p align="center">
  <img src="web/mark.svg" width="64" height="64" alt="">
</p>

<h1 align="center">browser-t</h1>

<p align="center"><b>Fast internet, even on a slow connection.</b><br>Your browser runs on your server and its data-center connection does the heavy lifting.<br>You just see the screen, using a fraction of the data.</p>

<p align="center">
  <a href="https://github.com/toscani-tenekeu/browser-t/releases"><img alt="Release" src="https://img.shields.io/github/v/release/toscani-tenekeu/browser-t?label=release"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <img alt="Linux" src="https://img.shields.io/badge/platform-Linux-informational">
  <img alt="Rust" src="https://img.shields.io/badge/made%20with-Rust-orange">
</p>

<p align="center"><img src="docs/screenshot.png" alt="browser-t: a remote Chrome running inside a local browser tab, with the live speed meter" width="900"></p>

---

## Why this exists

For many people, the internet is slow, expensive or far away.

- A home or mobile connection often gives **2–10 Mbit/s**, with **200 ms or more** of latency to the servers that host most websites (Europe, the US).
- Data is often **paid by the gigabyte**. A news site can weigh 10 MB, an app download 1 GB, and a film 10 GB.
- Every page, update and video has to cross that slow, distant link, and you pay for every byte.

A rented server in a data center lives on the other side of that problem:

| | Your connection | A data-center server |
|---|---|---|
| Download speed | 2–10 Mbit/s | 1,000+ Mbit/s |
| Latency to big websites | 150–300 ms | 1–20 ms |
| Cost of data | per GB | included |

**browser-t lets you use the server's connection from your own browser.** Chrome runs on the server and does all the heavy work: it loads pages, scripts, images and downloads at data-center speed. You only receive a compressed video of the screen, about **1–3 Mbit/s**, adjusted to your connection.

## What it changes

- **Heavy websites feel fast.** The server loads the 10 MB page in milliseconds; you receive only what is on screen.
- **Downloads happen at server speed.** A 1 GB file reaches the server in seconds, not hours. You save it to your device later, or never if you only need it online.
- **Videos stop eating your data.** Play them at a quality that fits your connection, from 144p to 4K, or watch them inside the stream.
- **Your sessions live on the server.** Your logins, tabs and downloads stay there, so you can pick them up from any device.

Measured with a viewer on a 3 Mbit/s connection with about 250 ms of latency to the server:

- A 100 MB file reached the server in **4.6 s**; it would take about 4.5 minutes on the viewer's connection.
- A 276 MB torrent finished in **26 s**.
- Browsing used about **1.2 Mbit/s** at 60 fps and 1600×776.

## Features

- **Real Chrome:** every site works, and your logins, tabs and extensions stay on the server.
- **Low latency:** H.264 + Opus over WebRTC, with the bitrate adapted to your connection and the picture pixel-perfect.
- **Downloads at server speed:** files, video pages and torrents (video files only), with pause and resume.
- **Watch page:** YouTube, Twitch (live too) and TikTok, with quality choice, search, a library and YouTube shortcuts.
- **Live speed meter** for you and the server, plus the server's monthly bandwidth.
- **Built-in updates:** releases are published automatically, and you install them with one click.
- **Secure by default:** one password (argon2), rate-limited sign-in, and a firewall that keeps the browser away from your server's own services.

## Install

On Debian 12+ or Ubuntu 22.04+ (x86_64), as root:

```sh
git clone https://github.com/toscani-tenekeu/browser-t && cd browser-t
./install.sh
```

Then:

1. Put the app behind HTTPS with [`deploy/nginx.conf`](deploy/nginx.conf) and certbot.
2. Open UDP ports `50000-50100` for the video stream.

Change the password at any time:

```sh
sudo runuser -u browser-t -- env BT_DATA=/var/lib/browser-t browser-t set-password
```

**Tip:** pick a server close to the websites you use most, with a good network. Latency between you and the server sets how responsive the stream feels.

## Update

To update, open **Settings → Update** in the app, or run `sudo systemctl start browser-t-update`.

## Configuration

Set these in `/etc/browser-t.env`, then run `systemctl restart browser-t`.

| Variable | Default | |
|---|---|---|
| `BT_QUOTA_GB` | `3` | Maximum size of the downloads |
| `BT_KEEP_DAYS` | `7` | Downloads older than this are deleted |
| `BT_RTP_PORTS` | `50000-50100` | UDP ports for WebRTC |
| `BT_BIND` | `127.0.0.1:3270` | HTTP address (keep it behind nginx) |

## How it works

```
your browser ──WebRTC──► GStreamer (x264, Opus) ◄── Xvfb + Chrome + PulseAudio
             ──HTTPS───► browser-t (Rust, axum, SQLite) ── yt-dlp · aria2 · ffmpeg · mpv
```

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

browser-t is free software under the [MIT License](LICENSE).

© Toscani Tenekeu
