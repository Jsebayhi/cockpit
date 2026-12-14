#!/usr/bin/env bash
# Independently enable or disable Tailscale VPN access for `cockpitd`.
# Does NOT touch Home LAN HTTPS configuration or loopback 127.0.0.1:7000.
set -euo pipefail
umask 077

ACTION="${1:-info}"
TS_USER="${2:-}"
PORT="${COCKPIT_PORT:-7000}"
CONF_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/cockpit"
VPN_ENV="${CONF_DIR}/vpn.env"

read_env_key() {
  local file="$1" key="$2"
  awk -F= -v k="$key" '$1==k {sub(/^[^=]*=/, ""); print; exit}' "$file"
}

case "$ACTION" in
  enable)
    if ! command -v tailscale >/dev/null 2>&1; then
      echo "error: tailscale is not installed. Install Tailscale first, then re-run 'just vpn-enable <tailscale-login>'." >&2
      exit 1
    fi
    if [ -z "$TS_USER" ] || ! [[ "$TS_USER" =~ ^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+$ ]]; then
      echo "usage: just vpn-enable <your-tailscale-email>" >&2
      exit 2
    fi
    mkdir -p "$CONF_DIR"
    printf 'COCKPIT_TAILSCALE_USER=%s\n' "$TS_USER" > "$VPN_ENV"
    tailscale serve --bg "http://127.0.0.1:${PORT}"
    systemctl --user restart cockpitd.service
    echo "==> Tailscale VPN access ENABLED for ${TS_USER}"
    tailscale serve status || true
    ;;
  disable)
    if command -v tailscale >/dev/null 2>&1; then
      tailscale serve reset >/dev/null 2>&1 || true
    fi
    rm -f "$VPN_ENV"
    systemctl --user restart cockpitd.service
    echo "==> Tailscale VPN access DISABLED (loopback & Home LAN untouched)"
    ;;
  info)
    if [ ! -f "$VPN_ENV" ]; then
      echo "Tailscale VPN: DISABLED (run 'just vpn-enable <tailscale-login>' to enable)"
      exit 0
    fi
    USER_VAL="$(read_env_key "$VPN_ENV" COCKPIT_TAILSCALE_USER)"
    echo "Tailscale VPN: ENABLED (allowed user: ${USER_VAL:-unset})"
    if command -v tailscale >/dev/null 2>&1; then
      tailscale serve status || true
    fi
    ;;
  *)
    echo "usage: vpn-toggle.sh [enable|disable|info] [tailscale-login]" >&2
    exit 2
    ;;
esac
