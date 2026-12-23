#!/usr/bin/env bash
# Print live cockpitd health, version, and session attention states.

set -euo pipefail

PORT="${1:-${COCKPIT_PORT:-7000}}"
BASE="http://127.0.0.1:${PORT}"

HEALTH_JSON="$(curl -fsS "${BASE}/healthz")"
STATE_JSON="$(curl -fsS "${BASE}/api/v1/state")"

python3 - "${HEALTH_JSON}" "${STATE_JSON}" <<'PY'
import json
import sys

health = json.loads(sys.argv[1])
state = json.loads(sys.argv[2])

print(
    f"status: {health.get('status', '?')} | "
    f"version: {health.get('version', '?')} | "
    f"git_sha: {health.get('git_sha', '?')}"
)

sessions = state.get("sessions", [])
recoverable = state.get("recoverable_sessions", [])
print(f"sessions: {len(sessions)} | recoverable: {len(recoverable)}")
for s in sessions:
    name = s.get("name", "?")
    cmd = s.get("command", "?")
    att = s.get("attention", "?")
    print(f"  - {name} ({cmd}): {att}")
PY
