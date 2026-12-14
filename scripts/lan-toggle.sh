#!/usr/bin/env bash
# Independently enable, disable, or inspect Home LAN HTTPS access for `cockpitd`.
# Does NOT touch VPN/Tailscale configuration or loopback 127.0.0.1:7000.
set -euo pipefail
umask 077

ACTION="${1:-info}"
LAN_PORT="${2:-7443}"
CONF_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/cockpit"
STATE_DIR="${XDG_STATE_HOME:-${HOME}/.local/state}/cockpit"
LAN_ENV="${CONF_DIR}/lan.env"
TOKEN_FILE="${STATE_DIR}/lan-token"

read_env_key() {
  local file="$1" key="$2"
  awk -F= -v k="$key" '$1==k {sub(/^[^=]*=/, ""); print; exit}' "$file"
}

detect_lan_and_gateway() {
  local route_line gw_ip iface lan_ip gw_mac
  route_line="$(ip -4 route show default | head -n 1)"
  gw_ip="$(awk '{for(i=1;i<=NF;i++) if($i=="via") print $(i+1)}' <<< "$route_line")"
  iface="$(awk '{for(i=1;i<=NF;i++) if($i=="dev") print $(i+1)}' <<< "$route_line")"
  if [ -z "$gw_ip" ] || [ -z "$iface" ]; then
    echo "error: could not detect default IPv4 gateway/interface" >&2
    exit 1
  fi
  lan_ip="$(ip -4 -o addr show dev "$iface" scope global | awk '{split($4,a,"/"); print a[1]}' | head -n 1)"
  gw_mac="$(awk -v ip="$gw_ip" -v dev="$iface" '$1==ip && $6==dev && $3!="0x0" {print $4; exit}' /proc/net/arp)"
  if [ -z "$gw_mac" ] || [ "$gw_mac" = "00:00:00:00:00:00" ]; then
    ping -c 1 -W 1 "$gw_ip" >/dev/null 2>&1 || true
    gw_mac="$(awk -v ip="$gw_ip" -v dev="$iface" '$1==ip && $6==dev && $3!="0x0" {print $4; exit}' /proc/net/arp)"
  fi
  if [ -z "$lan_ip" ] || [ -z "$gw_mac" ]; then
    echo "error: could not resolve private LAN IP ('$lan_ip') or gateway MAC ('$gw_mac')" >&2
    exit 1
  fi
  echo "${lan_ip}|${gw_mac}"
}

case "$ACTION" in
  enable)
    if ! [[ "$LAN_PORT" =~ ^[0-9]+$ ]] || [ "$LAN_PORT" -lt 1024 ] || [ "$LAN_PORT" -gt 65534 ]; then
      echo "error: LAN port must be an unprivileged integer between 1024 and 65534" >&2
      exit 2
    fi
    mkdir -p "$CONF_DIR"
    IFS='|' read -r LAN_IP GW_MAC <<< "$(detect_lan_and_gateway)"
    cat > "$LAN_ENV" <<EOF
COCKPIT_LAN_ENABLED=1
COCKPIT_LAN_IP=${LAN_IP}
COCKPIT_LAN_PORT=${LAN_PORT}
COCKPIT_GATEWAY_MAC=${GW_MAC}
EOF
    systemctl --user restart cockpitd.service
    ok=0
    for _ in $(seq 1 10); do
      if curl -kfsS "https://${LAN_IP}:${LAN_PORT}/healthz" >/dev/null 2>&1; then
        ok=1
        break
      fi
      sleep 0.4
    done
    if [ "$ok" -ne 1 ]; then
      echo "error: Home LAN HTTPS failed to become healthy on https://${LAN_IP}:${LAN_PORT}" >&2
      exit 1
    fi
    echo "==> Home LAN HTTPS ENABLED (pinned to router MAC ${GW_MAC})"
    echo "    URL: https://${LAN_IP}:${LAN_PORT}"
    if [ -f "$TOKEN_FILE" ]; then
      TOKEN="$(tr -d '\n' < "$TOKEN_FILE")"
      echo "    One-click kitchen pairing link: https://${LAN_IP}:${LAN_PORT}/#pair=${TOKEN}"
    fi
    ;;
  disable)
    rm -f "$LAN_ENV"
    systemctl --user restart cockpitd.service
    echo "==> Home LAN HTTPS DISABLED (loopback & VPN untouched)"
    ;;
  info)
    if [ ! -f "$LAN_ENV" ]; then
      echo "Home LAN HTTPS: DISABLED (run 'just lan-enable' to enable)"
      exit 0
    fi
    LAN_IP="$(read_env_key "$LAN_ENV" COCKPIT_LAN_IP)"
    LAN_PORT="$(read_env_key "$LAN_ENV" COCKPIT_LAN_PORT)"
    GW_MAC="$(read_env_key "$LAN_ENV" COCKPIT_GATEWAY_MAC)"
    echo "Home LAN HTTPS: ENABLED"
    echo "  URL: https://${LAN_IP}:${LAN_PORT}"
    echo "  Pinned Gateway MAC: ${GW_MAC}"
    if [ -f "$TOKEN_FILE" ]; then
      TOKEN="$(tr -d '\n' < "$TOKEN_FILE")"
      echo "  Pairing link: https://${LAN_IP}:${LAN_PORT}/#pair=${TOKEN}"
    fi
    ;;
  *)
    echo "usage: lan-toggle.sh [enable|disable|info] [port]" >&2
    exit 2
    ;;
esac
