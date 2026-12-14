#!/usr/bin/env python3
"""Hermetic visual & behavioral Playwright exploration for Cockpit.

Launches an isolated ephemeral `cockpitd` (temp XDG_STATE_HOME + XDG_RUNTIME_DIR,
ephemeral port 18766) so it NEVER mutates the live `:8766` daemon, exercises the
full desktop + mobile Studio flows, asserts zero JS/console errors, and writes
screenshots to /tmp/cockpit-explore/ for mandatory agent visual inspection.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parent.parent
BIN_PATH = REPO_ROOT / "dist" / "cockpitd"
OUT_DIR = Path("/tmp/cockpit-explore")
PORT = 18766
URL = f"http://127.0.0.1:{PORT}"


def wait_for_healthz(timeout_s: float = 8.0) -> None:
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{URL}/healthz", timeout=1) as resp:
                if resp.status == 200:
                    return
        except Exception:
            time.sleep(0.15)
    raise RuntimeError(f"cockpitd did not become healthy on {URL}/healthz")


def main() -> int:
    if not BIN_PATH.is_file():
        print(f"ERROR: {BIN_PATH} not found. Run `just release` first.", file=sys.stderr)
        return 1

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    tmp_root = Path(tempfile.mkdtemp(prefix="cockpit-explore-"))
    xdg_state = tmp_root / "state"
    xdg_run = tmp_root / "run"
    xdg_state.mkdir(parents=True, exist_ok=True)
    xdg_run.mkdir(parents=True, exist_ok=True)

    env = os.environ.copy()
    env["XDG_STATE_HOME"] = str(xdg_state)
    env["XDG_RUNTIME_DIR"] = str(xdg_run)

    proc = subprocess.Popen(
        [str(BIN_PATH), "--port", str(PORT)],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    try:
        wait_for_healthz()
        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True)
            ctx = browser.new_context(viewport={"width": 1440, "height": 900})
            page = ctx.new_page()

            console_errors: list[str] = []
            page_errors: list[str] = []
            ws_frames: list[int] = []

            page.on("console", lambda m: console_errors.append(m.text) if m.type == "error" else None)
            page.on("pageerror", lambda e: page_errors.append(str(e)))
            page.on("websocket", lambda w: w.on("framereceived", lambda f: ws_frames.append(len(f))))

            page.goto(URL, wait_until="networkidle")
            page.wait_for_timeout(1200)

            # 1. Add workspace via workspace dropdown
            page.click("#ws-picker-btn")
            page.click("text=+ Add Workspace Folder...")
            page.fill("#ws-name", "cockpit")
            page.fill("#ws-path", str(REPO_ROOT))
            page.click("#ws-modal button:has-text('Add Workspace')")
            page.wait_for_timeout(600)

            # 2. Open Session Launch Wizard & capture screenshot
            page.click("header button:has-text('+ New Session')")
            page.wait_for_timeout(400)
            page.screenshot(path=str(OUT_DIR / "01_desktop_wizard.png"))

            # Launch Bash Shell session from wizard
            page.click("#sess-modal button:has-text('Launch Session')")
            page.wait_for_timeout(1500)

            # 3. Expand nested folder in file tree & open README.md inside session NavigationContext
            crates_row = page.locator("#file-tree .tree-node", has_text="crates")
            if crates_row.count() > 0:
                crates_row.first.click()
                page.wait_for_timeout(400)

            readme_row = page.locator("#file-tree .tree-node", has_text="README.md")
            readme_row.first.click()
            page.wait_for_timeout(1200)
            page.screenshot(path=str(OUT_DIR / "02_desktop_studio.png"))

            # 4. Toggle Markdown Preview & capture screenshot
            page.click("#btn-md-preview")
            page.wait_for_timeout(400)
            page.screenshot(path=str(OUT_DIR / "03_desktop_md_preview.png"))

            # 5. Mobile viewport check (390x844)
            mctx = browser.new_context(viewport={"width": 390, "height": 844})
            mpage = mctx.new_page()
            mpage.goto(URL, wait_until="networkidle")
            mpage.wait_for_timeout(1500)
            mpage.screenshot(path=str(OUT_DIR / "04_mobile_terminal.png"))

            browser.close()

        summary = {
            "status": "ok" if not console_errors and not page_errors and len(ws_frames) > 0 else "failed",
            "console_errors": console_errors,
            "page_errors": page_errors,
            "ws_frame_count": len(ws_frames),
            "screenshots": [
                str(OUT_DIR / "01_desktop_wizard.png"),
                str(OUT_DIR / "02_desktop_studio.png"),
                str(OUT_DIR / "03_desktop_md_preview.png"),
                str(OUT_DIR / "04_mobile_terminal.png"),
            ],
        }
        print(json.dumps(summary, indent=2))
        return 0 if summary["status"] == "ok" else 1
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
        tmux_sock = xdg_run / "cockpit" / "tmux.sock"
        if tmux_sock.exists():
            subprocess.run(["tmux", "-S", str(tmux_sock), "kill-server"], check=False, stderr=subprocess.DEVNULL)
        shutil.rmtree(tmp_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
