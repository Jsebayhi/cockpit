#!/usr/bin/env python3
"""AGY PreToolUse hook: offload verbose run_command output (>30 lines) to an untracked workspace log.

- Leaves `IsDaemon: true` commands untouched.
- If output is <= 30 lines, prints it verbatim with zero extra noise.
- If output is > 30 lines, saves the full output to `<workspace>/.agy-cmd-logs/<ts>-<pid>.log`,
  prints the log path + last 30 lines, and preserves the exact exit code.
"""

import json
import shlex
import sys
from pathlib import Path


def resolve_log_dir(payload: dict) -> Path:
    ws_paths = payload.get("workspacePaths")
    if isinstance(ws_paths, list) and ws_paths and isinstance(ws_paths[0], str):
        return Path(ws_paths[0]) / ".agy-cmd-logs"
    return Path(__file__).resolve().parent.parent.parent / ".agy-cmd-logs"


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except Exception:
        print("{}")
        return 0

    tool_call = payload.get("toolCall") or {}
    args = tool_call.get("args") or {}
    cmd = args.get("CommandLine")

    if not isinstance(cmd, str) or not cmd.strip():
        print("{}")
        return 0

    if args.get("IsDaemon") is True or "AGY_CMD_LOG=" in cmd:
        print("{}")
        return 0

    log_dir = shlex.quote(str(resolve_log_dir(payload)))
    wrapped = (
        f'mkdir -p {log_dir}; '
        f'AGY_CMD_LOG={log_dir}/"$(date +%Y%m%d-%H%M%S)-$$.log"; '
        '(\n'
        f'{cmd}\n'
        ') >"$AGY_CMD_LOG" 2>&1; '
        '_agy_rc=$?; '
        '_agy_lines=$(wc -l < "$AGY_CMD_LOG"); '
        'if [ "$_agy_lines" -gt 30 ]; then '
        'echo "[output offloaded: ${_agy_lines} lines -> $AGY_CMD_LOG (last 30 lines)]"; '
        'tail -n 30 "$AGY_CMD_LOG"; '
        'else cat "$AGY_CMD_LOG"; fi; '
        'exit $_agy_rc'
    )

    print(json.dumps({"decision": "allow", "overwrite": {"CommandLine": wrapped}}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
