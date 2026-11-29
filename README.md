<p align="center">
  <img src="web/mark.svg" width="64" height="64" alt="">
</p>

<h1 align="center">browser-t</h1>

<p align="center">A real Chrome on your Linux server, streamed to any browser tab.<br>Browse, download and watch at your server's speed.</p>

<p align="center">
  <a href="https://github.com/toscani-tenekeu/browser-t/releases"><img alt="Release" src="https://img.shields.io/github/v/release/toscani-tenekeu/browser-t?label=release"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <img alt="Linux" src="https://img.shields.io/badge/platform-Linux-informational">
  <img alt="Rust" src="https://img.shields.io/badge/made%20with-Rust-orange">
</p>

---

## Why

On a slow or distant connection, heavy websites, downloads and videos crawl. browser-t runs Chrome on your server instead. The server does the fetching and you receive a compressed picture of the screen.

## Features

- **Real Chrome:** every site works, and your logins, tabs and extensions stay on the server.
- **Low latency:** H.264 + Opus over WebRTC, with bitrate adapted to your connection and pixel-perfect sharpness.
- **Downloads at server speed:** files, video pages and torrents (video files only), with pause and resume.
- **Watch page:** plays the original video in your own player. Supports YouTube, Twitch (live too) and TikTok, with search, a library and YouTube shortcuts.
- **Live speed meter** and monthly server bandwidth.
- **Built-in updates** from GitHub releases.
- **Secure by default:** one password (argon2), rate-limited sign-in, and a firewall that keeps the browser away from your server's own services.

## Install

On Debian 12+ or Ubuntu 22.04+ (x86_64), as root:

```sh
git clone https://github.com/toscani-tenekeu/browser-t && cd browser-t
./install.sh
```

Then put it behind HTTPS ([`deploy/nginx.conf`](deploy/nginx.conf) and certbot), and open UDP ports `50000-50100` for the video stream.

Change the password at any time:

```sh
sudo runuser -u browser-t -- env BT_DATA=/var/lib/browser-t browser-t set-password
```

## Update

To update, open **Settings → Update** in the app, or run `sudo systemctl start browser-t-update`. Both install the latest release and restart the app.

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
             ──HTTPS───► browser-t (Rust, axum, SQLite) ── yt-dlp · aria2 · ffmpeg
```

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE) © Toscani Tenekeu
