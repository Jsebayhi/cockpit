#!/usr/bin/env python3
"""Regenerate README screenshots in docs/assets/ against a hermetic demo cockpitd."""

from __future__ import annotations

import base64
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Any

from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[1]
BINARY = REPO_ROOT / "dist" / "cockpitd"
ASSETS_DIR = REPO_ROOT / "docs" / "assets"


def pick_ephemeral_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_for_health(url: str, timeout: float = 12.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{url}/healthz", timeout=1) as resp:
                if resp.status == 200:
                    return
        except Exception:
            time.sleep(0.15)
    raise RuntimeError(f"cockpitd at {url} did not become healthy within {timeout}s")


def api_post(base_url: str, path: str, payload: dict[str, Any]) -> dict[str, Any]:
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        f"{base_url}{path}",
        data=data,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10) as resp:
        body = resp.read().decode("utf-8")
        return json.loads(body) if body.strip() else {}


def build_demo_workspace(ws_dir: Path) -> None:
    (ws_dir / "src").mkdir(parents=True, exist_ok=True)
    (ws_dir / "docs").mkdir(parents=True, exist_ok=True)

    (ws_dir / "README.md").write_text(
        "# Demo Service\n\n"
        "Lightweight Rust service supervised from Cockpit.\n\n"
        "```bash\ncargo test --workspace\n```\n",
        encoding="utf-8",
    )
    (ws_dir / "src" / "main.rs").write_text(
        "use std::net::SocketAddr;\n\n"
        "#[derive(Debug, Clone)]\n"
        "pub struct ServerConfig {\n"
        "    pub bind_addr: SocketAddr,\n"
        "    pub max_sessions: usize,\n"
        "}\n\n"
        "pub fn validate_session_budget(active: usize, cfg: &ServerConfig) -> bool {\n"
        "    active < cfg.max_sessions\n"
        "}\n\n"
        "fn main() {\n"
        "    println!(\"cockpit-demo ready\");\n"
        "}\n",
        encoding="utf-8",
    )
    sketch = {
        "version": 1,
        "paper": "dark",
        "elements": [
            {"type": "text", "x": 30, "y": 24, "text": "Cockpit Core Domain Architecture", "color": "#e6edf3"},
            {"type": "box", "x": 30, "y": 70, "w": 175, "h": 80, "color": "#58a6ff", "width": 2.5, "label": "Workspace"},
            {"type": "box", "x": 270, "y": 70, "w": 195, "h": 80, "color": "#3fb950", "width": 2.5, "label": "NavigationContext"},
            {"type": "tube", "x": 30, "y": 235, "w": 175, "h": 90, "color": "#bc8cff", "width": 2.5, "label": "BrowsingContext"},
            {"type": "box", "x": 270, "y": 240, "w": 195, "h": 80, "color": "#e3b341", "width": 2.5, "label": "Session (tmux)"},
            {"type": "arrow", "x1": 205, "y1": 110, "x2": 270, "y2": 110, "color": "#8b949e", "width": 2.5},
            {"type": "arrow", "x1": 117, "y1": 150, "x2": 117, "y2": 235, "color": "#bc8cff", "width": 2.5},
            {"type": "arrow", "x1": 367, "y1": 240, "x2": 367, "y2": 150, "color": "#e3b341", "width": 2.5},
        ],
    }
    (ws_dir / "docs" / "architecture.sketch.json").write_text(
        json.dumps(sketch, indent=2), encoding="utf-8"
    )


def main() -> None:
    if not BINARY.is_file():
        raise FileNotFoundError(f"Missing {BINARY}; run `just release` first.")

    ASSETS_DIR.mkdir(parents=True, exist_ok=True)
    port = pick_ephemeral_port()
    base_url = f"http://127.0.0.1:{port}"

    xdg_base = Path(tempfile.mkdtemp(prefix="cockpit-shots-xdg-"))
    ws_dir = Path(tempfile.mkdtemp(prefix="cockpit-shots-ws-"))
    build_demo_workspace(ws_dir)

    env = os.environ.copy()
    env["HOME"] = str(xdg_base / "home")
    env["XDG_CONFIG_HOME"] = str(xdg_base / "config")
    env["XDG_DATA_HOME"] = str(xdg_base / "data")
    env["XDG_STATE_HOME"] = str(xdg_base / "state")
    env["XDG_CACHE_HOME"] = str(xdg_base / "cache")
    env["XDG_RUNTIME_DIR"] = str(xdg_base / "run")
    (xdg_base / "home").mkdir(parents=True, exist_ok=True)
    (xdg_base / "cache").mkdir(parents=True, exist_ok=True)
    (xdg_base / "run").mkdir(parents=True, exist_ok=True)

    proc = subprocess.Popen(
        [str(BINARY), "--port", str(port)],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    try:
        wait_for_health(base_url)
        ws_resp = api_post(
            base_url,
            "/api/v1/workspaces",
            {"name": "cockpit-demo", "root_path": str(ws_dir)},
        )
        ws_id = ws_resp["id"]

        agent_loop = (
            "import sys, tty, termios\n"
            "fd = sys.stdin.fileno()\n"
            "old = termios.tcgetattr(fd)\n"
            "tty.setraw(fd)\n"
            "sys.stdout.write('\\x1b[?2004h\\x1b[1;32m➜\\x1b[0m ')\n"
            "sys.stdout.flush()\n"
            "buf = ''\n"
            "shown = False\n"
            "try:\n"
            "    while True:\n"
            "        ch = sys.stdin.read(1)\n"
            "        if not ch:\n"
            "            break\n"
            "        buf += ch\n"
            "        if '\\x1b[201~' in buf:\n"
            "            if '.png' in buf:\n"
            "                ver = 'v2' if 'v0002.png' in buf else 'v1'\n"
            "                if shown:\n"
            "                    sys.stdout.write('\\x1b[1A\\r\\x1b[J')\n"
            "                sys.stdout.write('\\r\\x1b[K\\x1b[36m📎 [Image #1 · whiteboard ' + ver + ']\\x1b[0m\\r\\n\\x1b[1;32m➜\\x1b[0m ')\n"
            "                if ver == 'v2':\n"
            "                    sys.stdout.write('Refactor the auth flow to match this diagram')\n"
            "                sys.stdout.flush()\n"
            "                shown = True\n"
            "            buf = ''\n"
            "        elif ch in ('\\r', '\\n'):\n"
            "            sys.stdout.write('\\r\\n\\x1b[1;32m➜\\x1b[0m ')\n"
            "            sys.stdout.flush()\n"
            "            buf = ''\n"
            "        elif len(buf) > 512:\n"
            "            buf = ''\n"
            "finally:\n"
            "    termios.tcsetattr(fd, termios.TCSADRAIN, old)\n"
        )
        agent_b64 = base64.b64encode(agent_loop.encode("utf-8")).decode("ascii")
        demo_script = (
            "printf '"
            "\\033[1;36m◆ Antigravity CLI\\033[0m · \\033[2mcockpit-demo\\033[0m\\n"
            "\\033[2m──────────────────────────────────────────\\033[0m\\n"
            "\\033[1;34m>\\033[0m Add budget guard to ServerConfig and verify tests\\n\\n"
            "\\033[33m● Reading\\033[0m src/main.rs (lines 1-42)\\n"
            "\\033[33m● Editing\\033[0m src/main.rs (+14/-2)\\n"
            "  \\033[32m+ pub fn validate_session_budget(active: usize, cfg: &ServerConfig) -> bool {\\033[0m\\n"
            "  \\033[32m+     active < cfg.max_sessions\\033[0m\\n"
            "  \\033[32m+ }\\033[0m\\n\\n"
            "\\033[36m$ cargo nextest run --workspace\\033[0m\\n"
            "  \\033[32mPASS\\033[0m [0.012s] cockpit_core::budget_check\\n"
            "  \\033[32mPASS\\033[0m [0.018s] cockpit_ingress::default_deny\\n"
            "  \\033[32mPASS\\033[0m [0.041s] cockpitd::monitor::working_cues\\n"
            "\\033[1;32m✓ Summary: 46 tests run: 46 passed, 0 skipped\\033[0m\\n\\n"
            "\\033[1;35m◇ Ready\\033[0m — waiting for next instruction.\\n'; "
            f"exec python3 -u -c \"exec(__import__('base64').b64decode('{agent_b64}').decode())\""
        )
        api_post(
            base_url,
            "/api/v1/sessions",
            {
                "workspace_id": ws_id,
                "name": "agent-refactor",
                "command": "bash",
                "args": ["--norc", "-c", demo_script],
                "mouse_mode": True,
                "supports_image_paste": True,
            },
        )
        api_post(
            base_url,
            "/api/v1/sessions",
            {
                "workspace_id": ws_id,
                "name": "tests-watch",
                "command": "bash",
                "args": ["--norc", "-c", "printf 'Watching workspace...\\n'; exec bash --norc"],
                "mouse_mode": True,
            },
        )

        with sync_playwright() as pw:
            browser = pw.chromium.launch(
                headless=True,
                args=["--use-gl=angle", "--use-angle=swiftshader"],
            )
            try:
                # 1. Desktop Studio screenshot
                ctx = browser.new_context(viewport={"width": 1440, "height": 900}, device_scale_factor=1)
                pg = ctx.new_page()
                pg.goto(base_url, wait_until="networkidle")
                pg.locator("#session-bar-pills .session-pill", has_text="agent-refactor").click()
                pg.wait_for_timeout(400)
                pg.locator('#file-tree .tree-node[data-path="src"]').click()
                pg.locator('#file-tree .tree-node[data-path="src/main.rs"]').wait_for(state="visible", timeout=10000)
                pg.wait_for_timeout(200)
                pg.locator('#file-tree .tree-node[data-path="src/main.rs"]').click()
                pg.wait_for_timeout(1500)
                pg.screenshot(path=str(ASSETS_DIR / "desktop-studio.png"))
                ctx.close()

                # 2. Mobile PWA screenshot (captured before Whiteboard pastes paths into bash prompt)
                mctx = browser.new_context(
                    viewport={"width": 390, "height": 844},
                    is_mobile=True,
                    has_touch=True,
                    device_scale_factor=1,
                )
                mpg = mctx.new_page()
                mpg.goto(base_url, wait_until="networkidle")
                mpg.wait_for_timeout(500)
                mpg.locator("#mnav-sessions").click()
                mpg.locator("#mob-sheet-body .mob-sheet-row", has_text="agent-refactor").click()
                mpg.wait_for_timeout(1200)
                mpg.locator("#xterm-container").click()
                mpg.keyboard.press("Enter")
                mpg.wait_for_timeout(600)
                mpg.screenshot(path=str(ASSETS_DIR / "mobile-pwa.png"))
                mctx.close()

                # 3. Session Whiteboard screenshot (docked over editor with v1/v2 history + clean agent image chip)
                ctx2 = browser.new_context(viewport={"width": 1440, "height": 900}, device_scale_factor=1)
                pg = ctx2.new_page()
                pg.goto(base_url, wait_until="networkidle")
                pg.locator("#session-bar-pills .session-pill", has_text="agent-refactor").click()
                pg.locator("#btn-whiteboard").click()
                pg.locator("#wb-overlay").wait_for(state="visible", timeout=5000)
                cbox = pg.locator("#wb-canvas-host canvas").bounding_box()
                assert cbox is not None

                # v1: Blue "Client" box
                pg.locator('.wb-toolbar [data-wb-color="#58a6ff"]').click()
                pg.locator('.wb-toolbar [data-wb-tool="box"]').click()
                pg.mouse.move(cbox["x"] + 80, cbox["y"] + 80)
                pg.mouse.down()
                pg.mouse.move(cbox["x"] + 210, cbox["y"] + 160, steps=4)
                pg.mouse.up()
                pg.mouse.dblclick(cbox["x"] + 145, cbox["y"] + 120)
                pg.locator(".sketch-text-input").fill("Client")
                pg.locator(".sketch-text-input").press("Enter")
                pg.locator("#wb-btn-validate").click()
                pg.locator("#wb-overlay").wait_for(state="hidden", timeout=5000)

                # v2: Arrow + Green "Gateway" box
                pg.locator("#btn-whiteboard").click()
                pg.locator("#wb-overlay").wait_for(state="visible", timeout=5000)
                pg.locator('.wb-toolbar [data-wb-color="#e6edf3"]').click()
                pg.locator('.wb-toolbar [data-wb-tool="arrow"]').click()
                pg.mouse.move(cbox["x"] + 210, cbox["y"] + 120)
                pg.mouse.down()
                pg.mouse.move(cbox["x"] + 330, cbox["y"] + 120, steps=4)
                pg.mouse.up()
                pg.locator('.wb-toolbar [data-wb-color="#3fb950"]').click()
                pg.locator('.wb-toolbar [data-wb-tool="box"]').click()
                pg.mouse.move(cbox["x"] + 340, cbox["y"] + 80)
                pg.mouse.down()
                pg.mouse.move(cbox["x"] + 480, cbox["y"] + 160, steps=4)
                pg.mouse.up()
                pg.mouse.dblclick(cbox["x"] + 410, cbox["y"] + 120)
                pg.locator(".sketch-text-input").fill("Gateway")
                pg.locator(".sketch-text-input").press("Enter")
                pg.locator("#wb-btn-validate").click()
                pg.locator("#wb-overlay").wait_for(state="hidden", timeout=5000)

                pg.locator("#btn-whiteboard").click()
                pg.locator("#wb-overlay").wait_for(state="visible", timeout=5000)
                pg.locator("#wb-hist-toggle").click()
                pg.wait_for_timeout(800)
                pg.screenshot(path=str(ASSETS_DIR / "whiteboard.png"))
                ctx2.close()
            finally:
                browser.close()
        print("Generated screenshots in", ASSETS_DIR)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        tmux_sock = xdg_base / "run" / "cockpit" / "tmux.sock"
        if tmux_sock.exists():
            subprocess.run(["tmux", "-S", str(tmux_sock), "kill-server"], check=False)
        shutil.rmtree(xdg_base, ignore_errors=True)
        shutil.rmtree(ws_dir, ignore_errors=True)


if __name__ == "__main__":
    main()
