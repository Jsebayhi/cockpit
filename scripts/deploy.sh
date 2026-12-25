#!/usr/bin/env bash
# Atomic hot-redeploy for `cockpitd` with automatic rollback on healthz failure.
# Uses `cockpitd service install` (KillMode=process) so running tmux sessions survive restarts untouched.

set -euo pipefail

PORT="${COCKPIT_PORT:-7000}"
BIN_DIR="${HOME}/.local/bin"
BIN_PATH="${BIN_DIR}/cockpitd"
PREV_PATH="${BIN_DIR}/cockpitd.prev"
NEW_PATH="${BIN_DIR}/cockpitd.new"

echo "==> Running full verification gate (just verify)..."
just verify

echo "==> Building release binary (just release)..."
just release

mkdir -p "${BIN_DIR}"
install -m 0755 dist/cockpitd "${NEW_PATH}"

if [ -f "${BIN_PATH}" ]; then
    cp -f "${BIN_PATH}" "${PREV_PATH}"
fi

echo "==> Atomically swapping cockpitd binary and running 'cockpitd service install'..."
mv -f "${NEW_PATH}" "${BIN_PATH}"

if "${BIN_PATH}" service install --port "${PORT}"; then
    echo "==> Deploy SUCCESS: cockpitd is healthy on http://127.0.0.1:${PORT}"
    "${BIN_PATH}" status --port "${PORT}" || true
    exit 0
fi

echo "!! Health check failed — rolling back to previous cockpitd binary..." >&2
if [ -f "${PREV_PATH}" ]; then
    mv -f "${PREV_PATH}" "${BIN_PATH}"
    systemctl --user restart cockpitd.service || true
    echo "!! Rollback complete: previous cockpitd restored." >&2
fi
exit 1
