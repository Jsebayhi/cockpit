#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
PORT="${COCKPIT_PORT:-7000}"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/cockpit"
RUNTIME_DIR="${COCKPIT_RUNTIME_DIR:-${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/cockpit}"
BIN_PATH="${COCKPIT_BIN:-${HOME}/.local/bin/cockpitd}"

if [ ! -x "${BIN_PATH}" ]; then
    BIN_PATH="$(command -v cockpitd 2>/dev/null || true)"
fi

cd "${REPO_ROOT}"

HEAD_SHA="$(git rev-parse --short HEAD 2>/dev/null || echo "unknown")"
BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo "unknown")"
DIRTY="$(git status --short 2>/dev/null || true)"

if [ -n "${BIN_PATH}" ] && [ -x "${BIN_PATH}" ]; then
    LIVE_VER="$("${BIN_PATH}" --version 2>/dev/null || echo "unknown")"
else
    LIVE_VER="not installed"
fi

echo "==> Version & Git Tree"
echo "branch: ${BRANCH}"
echo "head: ${HEAD_SHA}"
echo "live: ${LIVE_VER}"
if [ -n "${DIRTY}" ]; then
    echo "dirty:"
    printf '%s\n' "${DIRTY}"
else
    echo "dirty: clean"
fi

echo ""
echo "==> Diff & High-Risk Blast Radius"
LIVE_SHA="$(printf '%s\n' "${LIVE_VER}" | sed -n 's/.*(\([0-9a-f]\{7,\}\)).*/\1/p')"
if [ -n "${LIVE_SHA}" ] && git cat-file -e "${LIVE_SHA}^{commit}" 2>/dev/null; then
    git diff --stat "${LIVE_SHA}..HEAD"
    HIGH_RISK="$(git diff --name-only "${LIVE_SHA}..HEAD" | grep -E '^(crates/cockpit-core/|crates/cockpit-ingress/|crates/cockpit-session/|crates/cockpit-acp/src/shim\.rs|crates/cockpitd/src/(auth|state))' || true)"
    if [ -n "${HIGH_RISK}" ]; then
        echo "High-risk paths changed:"
        printf '%s\n' "${HIGH_RISK}"
    else
        echo "High-risk paths changed: none"
    fi
else
    echo "Diff skipped (live commit '${LIVE_SHA:-none}' unavailable locally)."
fi

echo ""
echo "==> Live Service & Sessions"
if command -v systemctl >/dev/null 2>&1; then
    SVC_STATE="$(systemctl --user is-active cockpitd.service 2>/dev/null || true)"
    echo "systemd: ${SVC_STATE:-inactive}"
else
    echo "systemd: n/a"
fi

if command -v curl >/dev/null 2>&1; then
    HEALTH_CODE="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/healthz" 2>/dev/null || echo "unreachable")"
    echo "healthz: ${HEALTH_CODE}"
else
    echo "healthz: n/a"
fi

if [ -S "${RUNTIME_DIR}/tmux.sock" ]; then
    echo "tmux_sock: present"
else
    echo "tmux_sock: absent"
fi

if [ -d "${RUNTIME_DIR}/acp" ]; then
    ACP_SHIMS="$(find "${RUNTIME_DIR}/acp" -maxdepth 1 -type s 2>/dev/null | wc -l | tr -d ' ')"
else
    ACP_SHIMS="0"
fi
echo "acp_shims: ${ACP_SHIMS}"

if [ -n "${BIN_PATH}" ] && [ -x "${BIN_PATH}" ]; then
    "${BIN_PATH}" status --port "${PORT}" || true
fi

echo ""
echo "==> Disk Space"
DATA_CHECK="${HOME}"
if [ -d "${DATA_DIR}" ]; then
    DATA_CHECK="${DATA_DIR}"
fi
df -hP "${REPO_ROOT}" "${DATA_CHECK}"
