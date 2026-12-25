#!/usr/bin/env bash
# Cockpit Tailscale userspace sidecar runner.
# Mounts ONLY $XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock (zero host networking).
set -euo pipefail

CONTAINER_NAME="cockpit-plugin-tailscale"
IMAGE="${COCKPIT_TAILSCALE_IMAGE:-tailscale/tailscale:stable}"
HOSTNAME_TS="${COCKPIT_TAILSCALE_HOSTNAME:-cockpit}"

RUNTIME_DIR="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR must be set}/cockpit"
INGRESS_DIR="${RUNTIME_DIR}/ingress"
SOCK_PATH="${INGRESS_DIR}/remote-ingress.sock"
STATUS_DIR="${RUNTIME_DIR}/plugins"
STATUS_FILE="${STATUS_DIR}/tailscale.status.json"
STATE_DIR="${XDG_STATE_HOME:-${HOME}/.local/state}/cockpit/plugins/tailscale"
PLUGIN_ENV="${XDG_CONFIG_HOME:-${HOME}/.config}/cockpit/plugins/tailscale.env"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SERVE_CFG="${SCRIPT_DIR}/serve.json"

mkdir -p "${STATUS_DIR}" "${STATE_DIR}"
chmod 0700 "${STATUS_DIR}" "${STATE_DIR}"

write_status() {
  local tmp="${STATUS_FILE}.tmp.$$"
  umask 077
  printf '%s\n' "$1" > "${tmp}"
  mv -f "${tmp}" "${STATUS_FILE}"
}

CLEAN_STOP=0
LOGS_PID=""
# shellcheck disable=SC2317,SC2329 # Invoked indirectly via trap
on_signal() {
  CLEAN_STOP=1
}
# shellcheck disable=SC2317,SC2329 # Invoked indirectly via trap
cleanup() {
  if [ -n "${LOGS_PID}" ]; then
    kill "${LOGS_PID}" >/dev/null 2>&1 || true
  fi
  docker stop -t 5 "${CONTAINER_NAME}" >/dev/null 2>&1 || true
  if [ "${CLEAN_STOP}" -eq 1 ]; then
    write_status '{"state":"stopped","summary":"Stopped"}'
  fi
}
trap on_signal INT TERM
trap cleanup EXIT

if [ ! -S "${SOCK_PATH}" ]; then
  write_status '{"state":"error","summary":"cockpitd remote-ingress.sock not found"}'
  exit 1
fi

write_status '{"state":"starting","summary":"Starting Tailscale userspace container..."}'
docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true

ENV_FILE_ARGS=()
if [ -f "${PLUGIN_ENV}" ] && [ -s "${PLUGIN_ENV}" ]; then
  env_mode="$(stat -c '%a' "${PLUGIN_ENV}" 2>/dev/null || echo "")"
  if [ "${env_mode}" != "600" ] && [ "${env_mode}" != "400" ]; then
    write_status '{"state":"error","summary":"tailscale.env must have 0600 or 0400 permissions"}'
    exit 1
  fi
  ENV_FILE_ARGS=(--env-file "${PLUGIN_ENV}")
fi

docker run -d --rm \
  --name "${CONTAINER_NAME}" \
  --label "cockpit.role=plugin-tailscale" \
  --user "$(id -u):$(id -g)" \
  --cap-drop=ALL \
  --security-opt=no-new-privileges \
  --read-only \
  --tmpfs /tmp:rw,noexec,nosuid,size=64m \
  --tmpfs /var/run/tailscale:rw,noexec,nosuid,size=8m \
  --pids-limit 128 \
  --memory 256m \
  "${ENV_FILE_ARGS[@]}" \
  -e HOME=/tmp \
  -e TS_USERSPACE=true \
  -e TS_SOCKET=/tmp/tailscaled.sock \
  -e TS_HOSTNAME="${HOSTNAME_TS}" \
  -e TS_STATE_DIR=/var/lib/tailscale \
  -e TS_SERVE_CONFIG=/config/serve.json \
  -v "${INGRESS_DIR}:/run/cockpit:ro" \
  -v "${STATE_DIR}:/var/lib/tailscale" \
  -v "${SERVE_CFG}:/config/serve.json:ro" \
  "${IMAGE}" >/dev/null

# Stream container logs to stdout so `journalctl --user -u cockpit-plugin-tailscale.service`
# (and Cockpit's plugin log viewer) captures Tailscale startup, AuthURL, and Serve errors.
docker logs -f "${CONTAINER_NAME}" 2>&1 &
LOGS_PID=$!

# Poll Tailscale state inside the container and publish sanitized JSON status.
while docker ps --format '{{.Names}}' | grep -qx "${CONTAINER_NAME}"; do
  RAW_JSON="$(docker exec "${CONTAINER_NAME}" tailscale --socket=/tmp/tailscaled.sock status --json 2>/dev/null || true)"
  if [ -n "${RAW_JSON}" ]; then
    STATUS_OUT="$(python3 -c '
import json, sys
try:
    d = json.loads(sys.stdin.read())
except Exception:
    print(json.dumps({"state": "starting", "summary": "Initializing Tailscale..."}))
    sys.exit(0)
bs = d.get("BackendState", "")
auth_url = (d.get("AuthURL") or "").strip()
dns = ((d.get("Self") or {}).get("DNSName") or "").rstrip(".")
def is_clean(val):
    return bool(val) and not any(c.isspace() or ord(c) < 32 or ord(c) == 127 for c in val)
if bs == "Running" and is_clean(dns):
    print(json.dumps({
        "state": "active",
        "summary": f"Connected via {dns}",
        "url": f"https://{dns}",
        "url_label": "Open"
    }))
elif bs == "NeedsLogin" and auth_url.startswith("https://") and is_clean(auth_url):
    print(json.dumps({
        "state": "needs_action",
        "summary": "Sign in to authorize Cockpit on your tailnet",
        "url": auth_url,
        "url_label": "Sign in"
    }))
elif bs in ("Starting", "NoState", "NeedsLogin"):
    print(json.dumps({"state": "starting", "summary": "Connecting to Tailscale..."}))
else:
    label = bs or "unknown"
    print(json.dumps({"state": "error", "summary": f"Tailscale state: {label}"}))
' <<< "${RAW_JSON}")"
    write_status "${STATUS_OUT}"
  fi
  sleep 2
done

write_status '{"state":"error","summary":"Tailscale container exited unexpectedly"}'
exit 1
