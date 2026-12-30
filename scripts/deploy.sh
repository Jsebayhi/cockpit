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
UI_ONLY=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --ui-only)
            UI_ONLY=1
            shift
            ;;
        *)
            echo "usage: $0 [--ui-only]" >&2
            exit 2
            ;;
    esac
done

deploy_ui() {
    local src_dir="${REPO_ROOT}/crates/cockpitd/static"
    local releases_dir="${DATA_DIR}/static-releases"
    local active_link="${DATA_DIR}/static"
    local tmp_link="${DATA_DIR}/static.tmp"
    local sha stamp release_dir old
    local -a old_releases=()

    if [ ! -d "${src_dir}" ]; then
        echo "error: static source directory not found: ${src_dir}" >&2
        exit 1
    fi

    sha="$(cd "${REPO_ROOT}" && git rev-parse --short HEAD 2>/dev/null || echo "nogit")"
    stamp="$(date +%Y%m%d-%H%M%S)"
    mkdir -p "${releases_dir}"
    release_dir="$(mktemp -d "${releases_dir}/${stamp}-${sha}.XXXXXX")"
    cp -a "${src_dir}/." "${release_dir}/"
    if [ -e "${active_link}" ] && [ ! -L "${active_link}" ]; then
        mv "${active_link}" "${active_link}.bak-${stamp}"
    fi
    ln -sfn "${release_dir}" "${tmp_link}"
    mv -Tf "${tmp_link}" "${active_link}"

    mapfile -t old_releases < <(find "${releases_dir}" -mindepth 1 -maxdepth 1 -type d | sort -r | tail -n +4)
    for old in "${old_releases[@]}"; do
        if [ -n "${old}" ] && [ -d "${old}" ]; then
            rm -rf "${old}"
        fi
    done

    echo "==> UI deploy SUCCESS: ${active_link} -> ${release_dir} (no cockpitd restart needed)"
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

if [ "${UI_ONLY}" -eq 1 ]; then
    deploy_ui
    exit 0
fi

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

if "${BIN_PATH}" service install --port "${PORT}"; then
    if [ -e "${DATA_DIR}/static" ] || [ -L "${DATA_DIR}/static" ]; then
        deploy_ui
    fi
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
