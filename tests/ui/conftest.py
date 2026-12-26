"""Shared hermetic Playwright fixtures and helpers for Cockpit UI E2E tests."""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request
from collections.abc import Callable, Generator
from pathlib import Path
from typing import Any

import pytest
from playwright.sync_api import Browser, BrowserContext, Page, sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[2]
BINARY = REPO_ROOT / "dist" / "cockpitd"


def _pick_ephemeral_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_for_health(url: str, timeout: float = 10.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{url}/healthz", timeout=1) as r:
                if r.status == 200:
                    return
        except Exception:
            time.sleep(0.15)
    raise RuntimeError(f"cockpitd at {url} did not become healthy within {timeout}s")


def filter_browser_errors(errors: list[str]) -> list[str]:
    had_net_churn = any(
        "net::ERR_NETWORK_CHANGED" in e or "net::ERR_QUIC_PROTOCOL_ERROR" in e
        for e in errors
    )
    if not had_net_churn:
        return errors
    return [
        e
        for e in errors
        if not (
            "net::ERR_NETWORK_CHANGED" in e
            or "net::ERR_QUIC_PROTOCOL_ERROR" in e
            or "cdn.jsdelivr.net" in e
            or "vs/editor/editor.main" in e
            or "vs/css!" in e
            or "Here are the modules that depend on it" in e
            or "[===anonymous" in e
            or e == "pageerror: [object Event]"
        )
    ]


@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call: pytest.CallInfo[Any]) -> Generator[None, None, None]:
    outcome = yield
    rep = outcome.get_result()
    if rep.when == "call" and rep.failed:
        log_path = getattr(item.config, "_cockpitd_log_path", None)
        if isinstance(log_path, Path) and log_path.is_file():
            tail = log_path.read_text(encoding="utf-8", errors="replace").splitlines()[-80:]
            rep.sections.append(("cockpitd stderr tail", "\n".join(tail)))


@pytest.fixture(scope="module")
def sample_workspace() -> Generator[Path, None, None]:
    ws_dir = Path(tempfile.mkdtemp(prefix="cockpit-ui-ws-"))
    (ws_dir / "file_a.txt").write_text("ALPHA_CONTENT_111\n", encoding="utf-8")
    (ws_dir / "file_b.txt").write_text("BETA_CONTENT_222\n", encoding="utf-8")
    (ws_dir / "notes.md").write_text("# Session Notes\n\nHello **Cockpit**.\n", encoding="utf-8")
    sub = ws_dir / "subdir"
    sub.mkdir()
    (sub / "nested.rs").write_text("pub fn nested() -> u32 { 42 }\n", encoding="utf-8")
    yield ws_dir
    shutil.rmtree(ws_dir, ignore_errors=True)


@pytest.fixture(scope="module")
def live_daemon(request: pytest.FixtureRequest) -> Generator[str, None, None]:
    assert BINARY.is_file(), f"Missing release binary at {BINARY}; run `just release` first."
    port = _pick_ephemeral_port()
    base_url = f"http://127.0.0.1:{port}"
    tmp = Path(tempfile.mkdtemp(prefix="cockpit-ui-xdg-"))
    log_path = tmp / "cockpitd.log"
    request.config._cockpitd_log_path = log_path  # type: ignore[attr-defined]

    env = os.environ.copy()
    env["XDG_STATE_HOME"] = str(tmp / "state")
    env["XDG_CACHE_HOME"] = str(tmp / "cache")
    env["XDG_RUNTIME_DIR"] = str(tmp / "run")
    env["XDG_CONFIG_HOME"] = str(tmp / "config")
    env["COCKPIT_IDLE_SECS"] = "2"
    (tmp / "state").mkdir(parents=True)
    (tmp / "cache").mkdir(parents=True)
    (tmp / "run").mkdir(parents=True)
    systemd_dir = tmp / "config" / "systemd" / "user"
    systemd_dir.mkdir(parents=True)
    (systemd_dir / "cockpit-plugin-demo.service").write_text(
        "[Unit]\n"
        "Description=Demo remote ingress plugin\n"
        "X-Cockpit-Label=Demo VPN\n"
        "X-Cockpit-Slot=ingress\n\n"
        "[Service]\n"
        "ExecStart=/bin/true\n",
        encoding="utf-8",
    )

    with log_path.open("w", encoding="utf-8") as log_f:
        proc = subprocess.Popen(
            [str(BINARY), "--port", str(port)],
            env=env,
            stdout=log_f,
            stderr=subprocess.STDOUT,
        )
        try:
            wait_for_health(base_url)
            yield base_url
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
            sock = tmp / "run" / "cockpit" / "tmux.sock"
            if sock.exists():
                subprocess.run(["tmux", "-S", str(sock), "kill-server"], check=False)
            shutil.rmtree(tmp, ignore_errors=True)


@pytest.fixture(scope="module")
def browser() -> Generator[Browser, None, None]:
    with sync_playwright() as p:
        b = p.chromium.launch(
            headless=True,
            args=["--disable-gpu", "--disable-dev-shm-usage", "--renderer-process-limit=2"],
        )
        yield b
        b.close()


@pytest.fixture
def ensure_demo_workspace(live_daemon: str, sample_workspace: Path) -> str:
    """Guarantees `demo-ws` exists so any test can run in complete isolation via `pytest -k`."""
    with urllib.request.urlopen(f"{live_daemon}/api/v1/state", timeout=5) as resp:
        state = json.loads(resp.read().decode("utf-8"))
    for ws in state.get("workspaces", []):
        if ws.get("name") == "demo-ws":
            return str(ws["id"])
    payload = json.dumps({
        "name": "demo-ws",
        "root_path": str(sample_workspace),
    }).encode("utf-8")
    req = urllib.request.Request(
        f"{live_daemon}/api/v1/workspaces",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        created = json.loads(resp.read().decode("utf-8"))
    return str(created["id"])


@pytest.fixture
def make_context(
    browser: Browser, live_daemon: str
) -> Generator[Callable[..., tuple[BrowserContext, Page]], None, None]:
    """Factory creating isolated BrowserContexts with guaranteed cleanup and error assertions."""
    tracked: list[tuple[BrowserContext, list[str]]] = []

    def _factory(
        *,
        viewport: dict[str, int] | None = None,
        has_touch: bool = False,
        is_mobile: bool = False,
        goto: bool = True,
        allow_console_errors: bool = False,
    ) -> tuple[BrowserContext, Page]:
        ctx_kwargs: dict[str, Any] = {
            "viewport": viewport or {"width": 1440, "height": 900},
        }
        if has_touch:
            ctx_kwargs["has_touch"] = True
        if is_mobile:
            ctx_kwargs["is_mobile"] = True
        ctx = browser.new_context(**ctx_kwargs)
        pg = ctx.new_page()
        errors: list[str] = []
        pg.on("pageerror", lambda err: errors.append(f"pageerror: {err}"))
        if not allow_console_errors:
            pg.on(
                "console",
                lambda msg: errors.append(f"console.error: {msg.text}") if msg.type == "error" else None,
            )
        tracked.append((ctx, errors))
        if goto:
            pg.goto(live_daemon, wait_until="networkidle")
        return ctx, pg

    yield _factory

    all_errors: list[str] = []
    for ctx, errors in tracked:
        try:
            ctx.close()
        finally:
            all_errors.extend(filter_browser_errors(errors))
    assert not all_errors, f"Unexpected browser errors: {all_errors}"


@pytest.fixture
def page(make_context: Callable[..., tuple[BrowserContext, Page]]) -> Page:
    _, pg = make_context(viewport={"width": 1440, "height": 900})
    return pg
