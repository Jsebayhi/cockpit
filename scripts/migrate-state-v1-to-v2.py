#!/usr/bin/env python3
"""One-shot migration script: Cockpit state.json schema v1 -> v2.

Usage:
  python3 scripts/migrate-state-v1-to-v2.py [PATH] [--dry-run]

Default PATH: $XDG_STATE_HOME/cockpit/state.json (or ~/.local/state/cockpit/state.json).
"""

from __future__ import annotations

import argparse
import copy
import datetime as dt
import json
import os
import shutil
import sys
import tempfile
import uuid
from pathlib import Path


def default_state_path() -> Path:
    xdg = os.environ.get("XDG_STATE_HOME", "").strip()
    base = Path(xdg) if xdg else Path.home() / ".local" / "state"
    return base / "cockpit" / "state.json"


def make_backup_path(src: Path) -> Path:
    candidate = src.with_name(f"{src.name}.v1.bak")
    if not candidate.exists():
        return candidate
    ts = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d%H%M%S")
    return src.with_name(f"{src.name}.v1.{ts}.bak")


def migrate_v1_to_v2(data: dict) -> dict:
    if not isinstance(data, dict):
        raise ValueError("State JSON root must be an object")
    version = data.get("version")
    if version == 2:
        return data
    if version != 1:
        raise ValueError(f"Unsupported state schema version: {version!r} (expected 1 or 2)")

    workspaces = []
    ws_ids: set[str] = set()
    for raw_ws in (data.get("workspaces") or []):
        if not isinstance(raw_ws, dict) or not raw_ws.get("id"):
            continue
        ws = copy.deepcopy(raw_ws)
        ws["extra_roots"] = ws.get("extra_roots") or []
        ws["default_browsing_context_id"] = ws.get("default_browsing_context_id")
        workspaces.append(ws)
        ws_ids.add(ws["id"])

    nav_contexts: list[dict] = []
    seen_ctx_ids: set[str] = set()

    def add_ctx(ctx: dict, force_name: str | None = None) -> str | None:
        if not isinstance(ctx, dict):
            return None
        ws_id = ctx.get("workspace_id")
        cid = ctx.get("id")
        if not ws_id or ws_id not in ws_ids or not cid:
            return None
        if cid in seen_ctx_ids:
            return cid
        cloned = copy.deepcopy(ctx)
        if force_name:
            cloned["name"] = force_name
        cloned["tabs"] = cloned.get("tabs") or []
        cloned.setdefault("active_tab", None)
        cloned["expanded_dirs"] = cloned.get("expanded_dirs") or []
        nav_contexts.append(cloned)
        seen_ctx_ids.add(cid)
        return cid

    # 1. Migrate saved_contexts (or already-present navigation_contexts)
    for ctx in (data.get("saved_contexts") or []):
        add_ctx(ctx)
    for ctx in (data.get("navigation_contexts") or []):
        add_ctx(ctx)

    # 2. Fold non-empty ambient_contexts / legacy ambient_context into workspace NavigationContexts
    amb_entries: list[dict] = []
    raw_amb_map = data.get("ambient_contexts")
    if isinstance(raw_amb_map, dict):
        amb_entries.extend(raw_amb_map.values())
    raw_amb_single = data.get("ambient_context")
    if isinstance(raw_amb_single, dict):
        amb_entries.append(raw_amb_single)

    for amb in amb_entries:
        if not isinstance(amb, dict):
            continue
        ws_id = amb.get("workspace_id")
        if not ws_id or ws_id not in ws_ids:
            continue
        has_content = bool(amb.get("tabs")) or bool(amb.get("expanded_dirs"))
        ws_has_ctx = any(c["workspace_id"] == ws_id for c in nav_contexts)
        if has_content or not ws_has_ctx:
            has_default = any(
                c["workspace_id"] == ws_id and (c.get("name") or "").lower() == "default"
                for c in nav_contexts
            )
            target_name = "Default" if not has_default else "Ambient"
            add_ctx(amb, force_name=target_name)

    # 3. Salvage any non-empty unlinked legacy SessionRegistry.contexts
    old_reg = data.get("registry") if isinstance(data.get("registry"), dict) else {}
    old_reg_contexts = old_reg.get("contexts") if isinstance(old_reg.get("contexts"), dict) else {}
    raw_links = data.get("session_context_links")
    session_links: dict[str, str] = dict(raw_links) if isinstance(raw_links, dict) else {}
    raw_sessions = data.get("sessions") or []
    sessions_by_id = {
        s["id"]: s for s in raw_sessions if isinstance(s, dict) and s.get("id")
    }

    salvaged_session_ctx: dict[str, str] = {}
    for sid, inline_ctx in old_reg_contexts.items():
        if not isinstance(inline_ctx, dict):
            continue
        if sid in session_links and session_links[sid] in seen_ctx_ids:
            continue
        if not inline_ctx.get("tabs") and not inline_ctx.get("expanded_dirs"):
            continue
        sess = sessions_by_id.get(sid)
        fallback_name = sess["name"] if sess and sess.get("name") else "Restored"
        added_id = add_ctx(inline_ctx, force_name=inline_ctx.get("name") or fallback_name)
        if added_id:
            salvaged_session_ctx[sid] = added_id

    # 4. Ensure every workspace has at least one NavigationContext ("Default")
    for ws in workspaces:
        ws_id = ws["id"]
        if not any(c["workspace_id"] == ws_id for c in nav_contexts):
            cid = str(uuid.uuid4())
            nav_contexts.append(
                {
                    "id": cid,
                    "name": "Default",
                    "workspace_id": ws_id,
                    "tabs": [],
                    "active_tab": None,
                    "expanded_dirs": [],
                }
            )
            seen_ctx_ids.add(cid)

    # 5. Bind every session to a mandatory navigation_context_id in the same workspace
    ctx_ws_map = {c["id"]: c["workspace_id"] for c in nav_contexts}
    migrated_sessions: list[dict] = []
    valid_session_ids: set[str] = set()
    for raw_sess in raw_sessions:
        if not isinstance(raw_sess, dict) or not raw_sess.get("id"):
            continue
        sess = copy.deepcopy(raw_sess)
        ws_id = sess.get("workspace_id")
        if ws_id not in ws_ids:
            continue
        sid = sess["id"]
        candidate_cid = (
            sess.get("navigation_context_id")
            or session_links.get(sid)
            or salvaged_session_ctx.get(sid)
        )
        if not candidate_cid or ctx_ws_map.get(candidate_cid) != ws_id:
            candidate_cid = next(c["id"] for c in nav_contexts if c["workspace_id"] == ws_id)
        sess["navigation_context_id"] = candidate_cid
        migrated_sessions.append(sess)
        valid_session_ids.add(sid)

    active_sess = old_reg.get("active_session")
    if active_sess not in valid_session_ids:
        active_sess = migrated_sessions[0]["id"] if migrated_sessions else None

    return {
        "version": 2,
        "workspaces": workspaces,
        "sessions": migrated_sessions,
        "registry": {"active_session": active_sess},
        "profiles": copy.deepcopy(data.get("profiles") or []),
        "profiles_seeded": bool(data.get("profiles_seeded", False)),
        "navigation_contexts": nav_contexts,
        "browsing_contexts": copy.deepcopy(data.get("browsing_contexts") or []),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Migrate Cockpit state.json from v1 to v2.")
    parser.add_argument("path", nargs="?", help="Path to state.json")
    parser.add_argument("--dry-run", action="store_true", help="Print summary without modifying disk")
    args = parser.parse_args()

    target = Path(args.path).expanduser() if args.path else default_state_path()
    if not target.is_file():
        print(f"Error: state file not found: {target}", file=sys.stderr)
        return 1

    with target.open("r", encoding="utf-8") as fh:
        raw = json.load(fh)

    if raw.get("version") == 2:
        print(f"Already at schema version 2: {target}")
        return 0

    migrated = migrate_v1_to_v2(raw)
    summary = (
        f"workspaces={len(migrated['workspaces'])}, "
        f"sessions={len(migrated['sessions'])}, "
        f"navigation_contexts={len(migrated['navigation_contexts'])}, "
        f"browsing_contexts={len(migrated['browsing_contexts'])}"
    )

    if args.dry_run:
        print(f"[dry-run] Would migrate {target} -> v2 ({summary})")
        return 0

    backup = make_backup_path(target)
    shutil.copy2(target, backup)

    tmp_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            dir=target.parent,
            prefix=f".{target.name}.",
            suffix=".tmp",
            delete=False,
        ) as fh:
            tmp_path = Path(fh.name)
            json.dump(migrated, fh, indent=2)
            fh.write("\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_path, target)
        dir_fd = os.open(target.parent, os.O_RDONLY)
        try:
            os.fsync(dir_fd)
        finally:
            os.close(dir_fd)
    except Exception:
        if tmp_path and tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
        raise

    print(f"Backup written: {backup}")
    print(f"Migrated {target} to v2 ({summary})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
