#!/bin/sh
# browser-t installer for Debian and Ubuntu (x86_64). Run as root from the repo folder:
#   sudo ./install.sh
set -e
[ "$(id -u)" = 0 ] || { echo "Run as root."; exit 1; }
cd "$(dirname "$0")"

echo "==> System packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq || true
apt-get install -y --no-install-recommends -qq curl ca-certificates gnupg xvfb xauth pulseaudio iptables iproute2 \
  build-essential pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
  gstreamer1.0-nice gstreamer1.0-x gstreamer1.0-pulseaudio ffmpeg mpv nodejs python3-venv aria2 fonts-noto-core fonts-noto-color-emoji fonts-liberation

if ! command -v google-chrome-stable >/dev/null 2>&1; then
  echo "==> Google Chrome"
  curl -fsSL https://dl.google.com/linux/linux_signing_key.pub | gpg --dearmor -o /usr/share/keyrings/google-chrome.gpg
  echo "deb [arch=amd64 signed-by=/usr/share/keyrings/google-chrome.gpg] https://dl.google.com/linux/chrome/deb/ stable main" > /etc/apt/sources.list.d/google-chrome.list
  apt-get update -qq || true
  apt-get install -y -qq google-chrome-stable
fi

echo "==> yt-dlp (for Watch in HD)"
curl -fsSL -o /usr/local/bin/yt-dlp https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux
chmod 0755 /usr/local/bin/yt-dlp

echo "==> Streamlink (Twitch live without ads)"
python3 -m venv /opt/streamlink && /opt/streamlink/bin/pip install -q --upgrade pip streamlink && ln -sf /opt/streamlink/bin/streamlink /usr/local/bin/streamlink || echo "Streamlink not installed; Twitch live still works, ads included"

echo "==> Build"
if ! command -v cargo >/dev/null 2>&1; then
  [ -x "$HOME/.cargo/bin/cargo" ] || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  . "$HOME/.cargo/env"
fi
cargo build --release
install -m 0755 target/release/browser-t /usr/local/bin/browser-t
install -d /usr/local/lib/browser-t
install -m 0755 deploy/firewall.sh /usr/local/lib/browser-t/firewall.sh
install -m 0755 deploy/update.sh /usr/local/lib/browser-t/update.sh
install -m 0644 deploy/browser-t-update.service /etc/systemd/system/browser-t-update.service
install -m 0644 deploy/browser-t-update.path /etc/systemd/system/browser-t-update.path

echo "==> Service user"
id browser-t >/dev/null 2>&1 || useradd --system --home-dir /var/lib/browser-t --shell /usr/sbin/nologin browser-t
install -d -o browser-t -g browser-t -m 0750 /var/lib/browser-t
install -m 0644 deploy/browser-t.service /etc/systemd/system/browser-t.service
systemctl daemon-reload

if command -v ufw >/dev/null 2>&1 && ufw status | grep -q "Status: active"; then
  echo "==> Firewall: allowing WebRTC UDP 50000-50100"
  ufw allow 50000:50100/udp >/dev/null
fi

if [ ! -s /var/lib/browser-t/browser-t.db ] || ! runuser -u browser-t -- env BT_DATA=/var/lib/browser-t sqlite3 /var/lib/browser-t/browser-t.db "select 1 from settings where key='password_hash'" 2>/dev/null | grep -q 1; then
  echo "==> Set the sign-in password"
  printf "Password (at least 10 characters): "
  stty -echo 2>/dev/null || true; read -r PW; stty echo 2>/dev/null || true; echo
  printf '%s\n' "$PW" | runuser -u browser-t -- env BT_DATA=/var/lib/browser-t /usr/local/bin/browser-t set-password
fi

systemctl enable --now browser-t-update.path
systemctl enable --now browser-t
systemctl restart browser-t
echo
echo "Done. browser-t is listening on 127.0.0.1:3270."
echo "Put it behind HTTPS with deploy/nginx.conf and certbot, then open the site."
