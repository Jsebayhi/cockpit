#!/usr/bin/env bash
# Atomic hot-redeploy for `cockpitd` with automatic rollback on healthz failure.
# Uses systemd `KillMode=process` so private `tmux` / `agy` sessions survive restarts untouched.

set -euo pipefail

PORT="${COCKPIT_PORT:-7000}"
BIN_DIR="${HOME}/.local/bin"
BIN_PATH="${BIN_DIR}/cockpitd"
PREV_PATH="${BIN_DIR}/cockpitd.prev"
NEW_PATH="${BIN_DIR}/cockpitd.new"
UNIT_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"
CONF_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/cockpit"
UNIT_PATH="${UNIT_DIR}/cockpitd.service"

echo "==> Running full verification gate (just verify)..."
just verify

echo "==> Building stripped release binary (just release)..."
just release

mkdir -p "${BIN_DIR}" "${UNIT_DIR}"
install -m 0755 dist/cockpitd "${NEW_PATH}"

cat > "${UNIT_PATH}" <<EOF
[Unit]
Description=Cockpit Host Compute Daemon
After=network.target

[Service]
Type=simple
ExecStart=${BIN_PATH} --port ${PORT}
Restart=on-failure
RestartSec=1
KillMode=process
Environment=RUST_LOG=info
Environment=TERM=xterm-256color
Environment=PATH=%h/.gemini/antigravity-cli/bin:%h/.local/bin:%h/.npm-global/bin:/usr/local/bin:/usr/bin:/bin
EnvironmentFile=-${CONF_DIR}/lan.env
EnvironmentFile=-${CONF_DIR}/vpn.env

[Install]
WantedBy=default.target
EOF

if [ -f "${BIN_PATH}" ]; then
    cp -f "${BIN_PATH}" "${PREV_PATH}"
fi

echo "==> Atomically swapping cockpitd binary and restarting service..."
mv -f "${NEW_PATH}" "${BIN_PATH}"
systemctl --user daemon-reload
systemctl --user enable cockpitd.service >/dev/null 2>&1 || true
systemctl --user restart cockpitd.service

echo "==> Probing http://127.0.0.1:${PORT}/healthz..."
for i in $(seq 1 10); do
    if curl -fsS "http://127.0.0.1:${PORT}/healthz" >/dev/null 2>&1; then
        echo "==> Deploy SUCCESS: cockpitd is healthy on http://127.0.0.1:${PORT}"
        exit 0
    fi
    sleep 0.5
done

echo "!! Health check failed — rolling back to previous cockpitd binary..." >&2
if [ -f "${PREV_PATH}" ]; then
    mv -f "${PREV_PATH}" "${BIN_PATH}"
    systemctl --user restart cockpitd.service
    echo "!! Rollback complete: previous cockpitd restored." >&2
fi
exit 1
