#!/usr/bin/env python3
"""AGY PreToolUse hook: offload verbose run_command output (>30 lines) to a log file.

- Leaves `IsDaemon: true` commands untouched.
- If output is <= 30 lines, prints it verbatim with zero extra noise.
- If output is > 30 lines, saves the full output to `/tmp/agy-cmd-logs/<ts>-<pid>.log`,
  prints the log path + last 30 lines, and preserves the exact exit code.
"""

import json
import sys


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

    wrapped = (
        'mkdir -p /tmp/agy-cmd-logs; '
        'AGY_CMD_LOG="/tmp/agy-cmd-logs/$(date +%Y%m%d-%H%M%S)-$$.log"; '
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
