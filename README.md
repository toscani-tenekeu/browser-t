# browser-t

A real Google Chrome that runs on your Linux server and streams to any browser tab.

Pages load at your server's speed, not your home connection's. Downloads land on the server first, at full server speed, and you save them to your device whenever you like. You only receive a compressed video of the screen. On a slow or expensive connection, heavy websites feel much faster.

- **Real Chrome:** every site works, including logins, YouTube, web apps and extensions. Your profile, tabs and cookies stay on the server.
- **Low delay:** the screen is sent as H.264 video over WebRTC, the same method cloud gaming uses. Sound comes with it as Opus. The delay is your ping plus about 30-50 ms.
- **Native feel:** the mouse cursor is drawn by your own browser, so it never lags. Copy and paste work both ways, and the keyboard handles AZERTY, AltGr and dead keys.
- **Server-side downloads:** anything Chrome downloads, or any link you paste in the Downloads panel, is saved on the server. You get resumable downloads to your device, a play button for video and audio, a quota and automatic cleanup.
- **Watch page like YouTube:** instant start while the server downloads, title, channel, views, description, "Your videos" with thumbnails, resume where you stopped, and YouTube shortcuts (K, J, L, F, M, 0-9, < >). Live broadcasts on Twitch and YouTube are relayed in their original quality without being saved. Tested with YouTube (videos, Shorts, Live), Twitch (live, VODs, clips), TikTok and Dailymotion. Sites that need an account use the remote Chrome's sign-in.
- **Watch in HD:** on a video page, the server fetches the original file with yt-dlp in seconds, at its own speed. The video then plays in your own browser's player, buffered, in full quality (AV1 or VP9 when possible, around 2 Mbit/s for 1080p60). Live re-encoding can't match that on a slow or distant connection.
- **Search:** search YouTube and your saved videos from the watch page, then play a result in one click.
- **Torrents:** paste a magnet link or a .torrent address, or upload a .torrent file. Only the video files download (with aria2, pieces in order, no seeding afterwards). They're converted to MP4 when that only needs a copy, and land in your video library.
- **Speed meter:** a small draggable box shows live server and viewer speeds. The toolbar shows the server's data use this month.
- **One password:** argon2 hashing, rate-limited sign-in, and HttpOnly SameSite=Strict cookies.
- **Safe by default:** a firewall chain stops the browser and the downloader from reaching the server's own services or private networks.

Written in Rust (axum, GStreamer, x11rb), with SQLite for settings and sessions. Linux only.

## How it works

```
your tab  <video> + input ──WebRTC (UDP)──►  GStreamer: ximagesrc → x264 → webrtcbin
          signaling / clipboard ──WSS──►     browser-t (Rust, :3270) ── XTEST input ──► Xvfb :99 ◄── Chrome
                                             SQLite: password, sessions, fetch jobs        PulseAudio → Opus
```

## Requirements

- Debian 12+ or Ubuntu 22.04+ on x86_64. Other distros work if you install the same packages.
- 2+ CPU cores and 2 GB RAM free. Each viewer encodes video on the CPU, and 4 cores handle 1080p30 easily.
- A domain name pointing at the server, plus nginx and certbot for HTTPS.
- **UDP ports 50000-50100 open** for the video stream.

## Install

```sh
git clone https://github.com/toscani-tenekeu/browser-t
cd browser-t
sudo ./install.sh          # packages, Chrome, build, service user, systemd unit, password
```

Then put it behind HTTPS:

```sh
sudo cp deploy/nginx.conf /etc/nginx/sites-available/browser
sudo sed -i 's/browser.example.com/your.domain/' /etc/nginx/sites-available/browser
sudo ln -s /etc/nginx/sites-available/browser /etc/nginx/sites-enabled/
sudo nginx -t && sudo systemctl reload nginx
sudo certbot --nginx -d your.domain
```

To change the password at any time:

```sh
sudo runuser -u browser-t -- env BT_DATA=/var/lib/browser-t browser-t set-password
```

## Settings

Put these in `/etc/browser-t.env`, then run `systemctl restart browser-t`.

| Variable | Default | Meaning |
|---|---|---|
| `BT_BIND` | `127.0.0.1:3270` | HTTP listen address (keep it local, behind nginx) |
| `BT_RTP_PORTS` | `50000-50100` | UDP port range for WebRTC media |
| `BT_STUN` | `stun:stun.l.google.com:19302` | STUN server for the viewer; empty to disable |
| `BT_QUOTA_GB` | `3` | Maximum size of the downloads folder |
| `BT_KEEP_DAYS` | `7` | Downloads older than this are deleted |
| `BT_MIN_FREE_GB` | `2` | Refuse new fetches below this much free disk |
| `BT_CHROME` | `google-chrome-stable` | Chrome binary |
| `BT_DISPLAY` | `99` | X display number |

Screen size, frame rate and bitrate are changed from the toolbar. Click the small bar at the top centre to open it.

## Tips

- **Shortcuts like Ctrl+T and Ctrl+W:** your local browser keeps these. In Chrome or Edge, click **Full screen** in the toolbar and they go to the remote Chrome. Firefox does not allow this, so use the remote Chrome's own buttons.
- **"Sign in to confirm you're not a bot" on YouTube:** server IPs get this. Sign in to your Google account inside the remote Chrome.
- **For videos, use Watch in HD:** the live stream is built for browsing, and its moving pictures are limited by your connection's speed and ping. Watch in HD plays the original file at full quality instead. yt-dlp updates itself with `sudo yt-dlp -U`; run it when a site stops working.
- **Only one viewer at a time:** opening it on another device takes over the session.

## Development

```sh
cargo test --release
cargo build --release && sudo install -m755 target/release/browser-t /usr/local/bin/ && sudo systemctl restart browser-t
```

## License

MIT
