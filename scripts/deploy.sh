#!/usr/bin/env bash
# Atomic hot-redeploy for `cockpitd` with automatic rollback on healthz failure.
# Uses `cockpitd service install` (KillMode=process) so running tmux sessions survive restarts untouched.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
PORT="${COCKPIT_PORT:-7000}"
BIN_DIR="${HOME}/.local/bin"
BIN_PATH="${BIN_DIR}/cockpitd"
PREV_PATH="${BIN_DIR}/cockpitd.prev"
NEW_PATH="${BIN_DIR}/cockpitd.new"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/cockpit"

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

verify_live_static_assets() {
    local static_root="${REPO_ROOT}/crates/cockpitd/static"
    local code path file

    code="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/" || echo "000")"
    if [ "${code}" != "200" ]; then
        echo "!! Live smoke check failed: / returned HTTP ${code}" >&2
        return 1
    fi

    for file in "${static_root}"/css/*.css "${static_root}"/js/*.js; do
        [ -f "${file}" ] || continue
        path="static/${file#"${static_root}/"}"
        code="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/${path}" || echo "000")"
        if [ "${code}" != "200" ]; then
            echo "!! Live smoke check failed: /${path} returned HTTP ${code}" >&2
            return 1
        fi
    done
}

check_disk_space() {
    local target="$1"
    local min_kb="${COCKPIT_MIN_FREE_KB:-1048576}"
    local avail_kb
    avail_kb="$(df -Pk "${target}" | awk 'NR==2 {print $4}')"
    if [ -z "${avail_kb}" ] || [ "${avail_kb}" -lt "${min_kb}" ]; then
        echo "error: insufficient free disk space on ${target} (${avail_kb:-0} KB available, need at least ${min_kb} KB)" >&2
        exit 1
    fi
}

DATA_CHECK="${HOME}"
if [ -d "${DATA_DIR}" ]; then
    DATA_CHECK="${DATA_DIR}"
fi
check_disk_space "${DATA_CHECK}"
check_disk_space "${REPO_ROOT}"

if [ -x "${SCRIPT_DIR}/preflight.sh" ]; then
    echo "==> Running preflight check..."
    "${SCRIPT_DIR}/preflight.sh"
fi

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

if "${BIN_PATH}" service install --port "${PORT}" && verify_live_static_assets; then
    rm -f "${DATA_DIR}/static"
    rm -rf "${DATA_DIR}/static-releases"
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
