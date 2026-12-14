#!/usr/bin/env bash
set -euo pipefail

LIBEXEC_DIR="${HOME}/.local/libexec/cockpit/plugins/tailscale"
UNIT_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

systemctl --user disable --now cockpit-plugin-tailscale.service >/dev/null 2>&1 || true
docker rm -f cockpit-plugin-tailscale >/dev/null 2>&1 || true
rm -f "${UNIT_DIR}/cockpit-plugin-tailscale.service"
if [ -n "${XDG_RUNTIME_DIR:-}" ]; then
  rm -f "${XDG_RUNTIME_DIR}/cockpit/plugins/tailscale.status.json"
fi
rm -rf "${LIBEXEC_DIR}"
systemctl --user daemon-reload
echo "==> Uninstalled Cockpit plugin 'tailscale'"
