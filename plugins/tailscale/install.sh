#!/usr/bin/env bash
set -euo pipefail

SRC_DIR="$(cd "$(dirname "$0")" && pwd)"
LIBEXEC_DIR="${HOME}/.local/libexec/cockpit/plugins/tailscale"
UNIT_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

mkdir -p "${LIBEXEC_DIR}" "${UNIT_DIR}"
install -m 0755 "${SRC_DIR}/run.sh" "${LIBEXEC_DIR}/run.sh"
install -m 0644 "${SRC_DIR}/serve.json" "${LIBEXEC_DIR}/serve.json"
install -m 0644 "${SRC_DIR}/cockpit-plugin-tailscale.service" "${UNIT_DIR}/cockpit-plugin-tailscale.service"

systemctl --user daemon-reload
echo "==> Installed Cockpit plugin 'tailscale' (cockpit-plugin-tailscale.service)"
echo "    Ensure COCKPIT_REMOTE_ALLOWED_USER=<your-email> is set in ~/.config/cockpit/vpn.env"
echo "    Then refresh Cockpit Studio and click [VPN] -> Start."
