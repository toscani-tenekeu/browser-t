#!/bin/sh
# Stops the browser-t user (Chrome and the fetcher) from reaching this machine's own
# services or private networks. Runs as root before the service starts. Safe to re-run.
set -e
U="${BT_USER:-browser-t}"
RTP="${BT_RTP_PORTS:-50000-50100}"
RTP_RANGE=$(echo "$RTP" | tr '-' ':')

setup() {
  cmd=$1
  $cmd -N BROWSER_T 2>/dev/null || $cmd -F BROWSER_T
  $cmd -C OUTPUT -m owner --uid-owner "$U" -j BROWSER_T 2>/dev/null || $cmd -I OUTPUT -m owner --uid-owner "$U" -j BROWSER_T
  $cmd -A BROWSER_T -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN
  # WebRTC media leaves from the fixed port range.
  $cmd -A BROWSER_T -p udp --sport "$RTP_RANGE" -j RETURN
}

setup iptables
# local DNS resolver (systemd-resolved)
for ns in 127.0.0.53 127.0.0.54; do
  iptables -A BROWSER_T -d "$ns" -p udp --dport 53 -j RETURN
  iptables -A BROWSER_T -d "$ns" -p tcp --dport 53 -j RETURN
done
for net in 0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.168.0.0/16 198.18.0.0/15 224.0.0.0/4 240.0.0.0/4; do
  iptables -A BROWSER_T -d "$net" -j REJECT
done
for ip in $(ip -4 -o addr show | awk '{print $4}' | cut -d/ -f1); do
  # Websites hosted on this same server stay reachable through the public web ports
  # (nginx is public anyway); every other local port stays blocked.
  case "$ip" in 127.*|10.*|172.*|192.168.*) ;; *) iptables -A BROWSER_T -d "$ip" -p tcp -m multiport --dports 80,443 -j RETURN ;; esac
  iptables -A BROWSER_T -d "$ip" -j REJECT
done

if command -v ip6tables >/dev/null 2>&1 && [ -e /proc/net/if_inet6 ]; then
  setup ip6tables
  for net in ::1/128 ::/128 fc00::/7 fe80::/10 ff00::/8 ::ffff:0:0/96; do
    ip6tables -A BROWSER_T -d "$net" -j REJECT
  done
  for ip in $(ip -6 -o addr show scope global | awk '{print $4}' | cut -d/ -f1); do
    ip6tables -A BROWSER_T -d "$ip" -p tcp -m multiport --dports 80,443 -j RETURN
    ip6tables -A BROWSER_T -d "$ip" -j REJECT
  done
fi
