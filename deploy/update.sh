#!/bin/sh
# Installs the latest browser-t release from GitHub. Runs as root (browser-t-update.service).
# Writes its progress to /var/lib/browser-t/update.json for the app.
set -eu
REPO="${BT_REPO:-toscani-tenekeu/browser-t}"
STATE=/var/lib/browser-t/update.json
status() { printf '{"state":"%s","version":"%s","message":"%s","at":%s}\n' "$1" "${2:-}" "${3:-}" "$(date +%s)" > "$STATE"; chown browser-t: "$STATE" 2>/dev/null || true; }
trap 'status failed "${TAG:-}" "The update failed. Check: journalctl -u browser-t-update"' EXIT

status checking
TAG=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1)
[ -n "$TAG" ] || { status failed "" "No release found"; trap - EXIT; exit 1; }
CUR="v$(/usr/local/bin/browser-t --version | awk '{print $2}')"
if [ "$CUR" = "$TAG" ]; then status current "$TAG" "Already up to date"; trap - EXIT; exit 0; fi

status downloading "$TAG"
V=${TAG#v}; NAME="browser-t-$V-linux-x86_64"
TMP=$(mktemp -d); cd "$TMP"
URL="https://github.com/$REPO/releases/download/$TAG"
curl -fsSL -o "$NAME.tar.gz" "$URL/$NAME.tar.gz"
curl -fsSL -o "$NAME.tar.gz.sha256" "$URL/$NAME.tar.gz.sha256"
sha256sum -c "$NAME.tar.gz.sha256" >/dev/null
tar xzf "$NAME.tar.gz"

status installing "$TAG"
install -m 0755 "$NAME/browser-t" /usr/local/bin/browser-t
install -d /usr/local/lib/browser-t
install -m 0755 "$NAME/deploy/firewall.sh" /usr/local/lib/browser-t/firewall.sh
install -m 0755 "$NAME/deploy/update.sh" /usr/local/lib/browser-t/update.sh
install -m 0644 "$NAME/deploy/browser-t.service" /etc/systemd/system/browser-t.service
install -m 0644 "$NAME/deploy/browser-t-update.service" /etc/systemd/system/browser-t-update.service
install -m 0644 "$NAME/deploy/browser-t-update.path" /etc/systemd/system/browser-t-update.path
systemctl daemon-reload
cd / && rm -rf "$TMP"
status done "$TAG" "Updated to $TAG"
trap - EXIT
systemctl restart browser-t
