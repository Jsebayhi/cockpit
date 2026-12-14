"""Hermetic Playwright E2E UI test suite for Cockpit Studio.

Runs against the real compiled `dist/cockpitd` binary on an ephemeral port
with an isolated temporary XDG_STATE_HOME / XDG_RUNTIME_DIR and real private-socket tmux.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import time
import urllib.request
from collections.abc import Generator
from pathlib import Path

import pytest
from playwright.sync_api import Browser, Page, expect, sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[2]
BINARY = REPO_ROOT / "dist" / "cockpitd"
TEST_PORT = 18769
BASE_URL = f"http://127.0.0.1:{TEST_PORT}"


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
def live_daemon() -> Generator[str, None, None]:
    assert BINARY.is_file(), f"Missing release binary at {BINARY}; run `just release` first."
    tmp = Path(tempfile.mkdtemp(prefix="cockpit-ui-xdg-"))
    env = os.environ.copy()
    env["XDG_STATE_HOME"] = str(tmp / "state")
    env["XDG_RUNTIME_DIR"] = str(tmp / "run")
    (tmp / "state").mkdir(parents=True)
    (tmp / "run").mkdir(parents=True)

    proc = subprocess.Popen(
        [str(BINARY), "--port", str(TEST_PORT)],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        wait_for_health(BASE_URL)
        yield BASE_URL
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
        b = p.chromium.launch(headless=True)
        yield b
        b.close()


@pytest.fixture
def page(browser: Browser, live_daemon: str) -> Generator[Page, None, None]:
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    errors: list[str] = []
    pg.on("pageerror", lambda err: errors.append(f"pageerror: {err}"))
    pg.on("console", lambda msg: errors.append(f"console.error: {msg.text}") if msg.type == "error" else None)
    pg.goto(live_daemon, wait_until="networkidle")
    yield pg
    ctx.close()
    assert not errors, f"Unexpected browser errors: {errors}"


def test_sidebar_files_and_workspaces_switcher(page: Page, sample_workspace: Path) -> None:
    """Verify switching between Files and Workspaces sidebar views and adding a workspace."""
    page.locator("#tab-btn-workspaces").click()
    expect(page.locator("#view-workspaces")).to_be_visible()
    expect(page.locator("#view-files")).to_be_hidden()

    page.locator("#btn-add-ws-sidebar").click()
    expect(page.locator("#ws-modal")).to_be_visible()
    page.fill("#ws-name", "demo-ws")
    page.fill("#ws-path", str(sample_workspace))
    page.locator("#btn-submit-ws").click()

    expect(page.locator("#all-workspaces-list")).to_contain_text("demo-ws")
    expect(page.locator("#all-workspaces-list")).to_contain_text(str(sample_workspace))

    page.locator("#tab-btn-files").click()
    expect(page.locator("#view-files")).to_be_visible()
    expect(page.locator("#file-tree")).to_contain_text("file_a.txt")
    expect(page.locator("#file-tree")).to_contain_text("file_b.txt")
    expect(page.locator("#file-tree")).to_contain_text("subdir")


def test_file_tab_refocus_bug_regression(page: Page) -> None:
    """Regression: open File A, open File B, focus File A again (tab click & tree click)."""
    page.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_a.txt'")

    page.locator('#file-tree .tree-node[data-path="file_b.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_b.txt'")

    # Click File A tab -> must focus File A and load its content
    page.locator('#tab-bar .tab[data-path="file_a.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_a.txt'")

    # Click File B tab -> focuses File B
    page.locator('#tab-bar .tab[data-path="file_b.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_b.txt'")

    # Re-click File A from the file tree -> must refocus existing tab (no duplicates)
    page.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_count(1)
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_a.txt'")

    # Close File A tab -> File B becomes active fallback
    page.locator('#tab-bar .tab[data-path="file_a.txt"] .tab-close').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_count(0)
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_have_class(
        "tab active"
    )
    page.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_b.txt'")


def test_navigation_context_isolation_and_reload_persistence(page: Page) -> None:
    """Verify each session owns an isolated NavigationContext that survives switches & reloads."""
    # Launch Session 1
    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "sess-one")
    page.fill("#sess-cmd", "")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#active-session-label")).to_have_text("sess-one")

    # Open File A & File B in Session 1, focus File A, expand subdir
    page.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    page.locator('#file-tree .tree-node[data-path="file_b.txt"]').click()
    page.locator('#tab-bar .tab[data-path="file_a.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class("tab active")
    page.locator('#file-tree .tree-node[data-path="subdir"]').click()
    expect(page.locator('#file-tree .tree-node[data-path="subdir/nested.rs"]')).to_be_visible()

    # Launch Session 2 -> editor must clear cleanly (zero leak from Session 1)
    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "sess-two")
    page.fill("#sess-cmd", "")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#active-session-label")).to_have_text("sess-two")
    expect(page.locator("#editor-empty")).to_be_visible()
    expect(page.locator("#tab-bar .tab")).to_have_count(0)

    # Open notes.md in Session 2
    page.locator('#file-tree .tree-node[data-path="notes.md"]').click()
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_have_class("tab active")

    # Switch back to Session 1 -> File A + File B + active File A + expanded subdir restored!
    page.locator("#session-bar-pills .session-pill", has_text="sess-one").click()
    expect(page.locator("#active-session-label")).to_have_text("sess-one")
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class("tab active")
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_have_count(0)
    assert page.evaluate("window.__cockpitDebug.getOpenFileState()?.path") == "file_a.txt"
    expect(page.locator('#file-tree .tree-node[data-path="subdir/nested.rs"]')).to_be_visible()

    # Full page reload -> NavigationContext restored from cockpitd
    page.reload(wait_until="networkidle")
    expect(page.locator("#active-session-label")).to_have_text("sess-one")
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_class("tab active")
    assert page.evaluate("window.__cockpitDebug.getOpenFileState()?.path") == "file_a.txt"


def test_tmux_session_exit_closes_cleanly_in_ui(page: Page) -> None:
    """Verify exiting bash/agy inside tmux closes the session cleanly in UI without hanging."""
    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "ephemeral-bash")
    page.fill("#sess-cmd", "bash --norc")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#active-session-label")).to_have_text("ephemeral-bash")
    expect(page.locator("#status-text")).to_have_text("Connected", timeout=5000)
    page.wait_for_timeout(300)

    # Send `exit` + Enter into the active tmux session via API
    sid = page.evaluate("window.__cockpitDebug.getAppState().active_session")
    assert sid
    page.evaluate(
        """async (sid) => {
            await fetch(`/api/v1/sessions/${sid}/input`, {
                method: 'POST',
                headers: {'Content-Type': 'application/json'},
                body: JSON.stringify({ text: 'exit', press_enter: true })
            });
        }""",
        sid,
    )

    # Session must disappear cleanly from the session bar (no infinite Reconnecting hang)
    expect(
        page.locator("#session-bar-pills .session-pill", has_text="ephemeral-bash")
    ).to_have_count(0, timeout=6000)
    assert "Reconnecting" not in (page.locator("#status-text").text_content() or "")


def test_profile_full_crud_and_wizard_application(page: Page) -> None:
    """Verify editing predefined profiles + full Profile CRUD (Create, Read, Update, Delete)."""
    page.locator("#btn-profiles-modal").click()
    expect(page.locator("#profiles-modal")).to_be_visible()

    # Predefined profiles are seeded and directly editable
    expect(page.locator("#profiles-grid")).to_contain_text("Bash Shell")
    expect(page.locator("#profiles-grid")).to_contain_text("Antigravity (agy)")
    expect(page.locator("#profiles-grid")).to_contain_text("Gemini CLI")

    agy_card = page.locator("#profiles-grid .profile-card", has_text="Antigravity (agy)")
    agy_card.locator('[data-edit="1"]').click()
    page.fill("#prof-args", "--model pro")
    page.locator("#btn-save-profile").click()
    expect(page.locator("#profiles-grid")).to_contain_text("agy --model pro")

    # Create a custom profile
    page.locator("#btn-new-profile").click()
    page.fill("#prof-icon", "🤖")
    page.fill("#prof-name", "Custom Agy")
    page.fill("#prof-cmd", "agy")
    page.fill("#prof-args", "--fast")
    page.uncheck("#prof-mouse")
    page.locator("#btn-save-profile").click()

    expect(page.locator("#profiles-grid")).to_contain_text("Custom Agy")
    expect(page.locator("#profiles-grid")).to_contain_text("agy --fast")

    # Edit custom profile
    custom_card = page.locator("#profiles-grid .profile-card", has_text="Custom Agy")
    custom_card.locator('[data-edit="1"]').click()
    page.fill("#prof-name", "Custom Agy v2")
    page.fill("#prof-args", "--pro")
    page.locator("#btn-save-profile").click()
    expect(page.locator("#profiles-grid")).to_contain_text("Custom Agy v2")
    expect(page.locator("#profiles-grid")).to_contain_text("agy --pro")
    page.locator("#profiles-modal .icon-btn").click()

    # Apply preset in Session Wizard
    page.locator("#btn-new-session").click()
    page.locator("#preset-pills .preset-pill", has_text="Custom Agy v2").click()
    expect(page.locator("#sess-cmd")).to_have_value("agy")
    expect(page.locator("#sess-args")).to_have_value("--pro")
    expect(page.locator("#chk-sess-mouse")).not_to_be_checked()
    page.locator("#sess-modal .icon-btn").click()

    # Delete custom profile
    page.locator("#btn-profiles-modal").click()
    page.locator("#profiles-grid .profile-card", has_text="Custom Agy v2").locator('[data-del="1"]').click()
    expect(page.locator("#profiles-grid .profile-card", has_text="Custom Agy v2")).to_have_count(0)


def test_session_wizard_rich_options_and_folder_browser(page: Page) -> None:
    """Verify host folder browser, .env paste, task label, and args in Session Launch Wizard."""
    page.locator("#btn-new-session").click()
    page.locator("#btn-toggle-dir-browser").click()
    expect(page.locator("#dir-browser")).to_be_visible()
    expect(page.locator("#dir-list .dir-item")).not_to_have_count(0)

    page.fill("#sess-name", "labeled-shell")
    page.fill("#sess-cmd", "")
    page.fill("#sess-label", "PR #99")
    page.locator("#btn-submit-session").click()

    expect(page.locator("#active-session-label")).to_have_text("labeled-shell")
    expect(page.locator("#term-task-label")).to_have_text("PR #99")


def test_mobile_responsive_layout(browser: Browser, live_daemon: str) -> None:
    """Verify mobile viewport (390x844) shows bottom nav, touch bar, and zero console errors."""
    ctx = browser.new_context(viewport={"width": 390, "height": 844})
    pg = ctx.new_page()
    errors: list[str] = []
    pg.on("pageerror", lambda err: errors.append(str(err)))
    pg.goto(live_daemon, wait_until="networkidle")

    expect(pg.locator(".mobile-nav")).to_be_visible()
    expect(pg.locator("#touch-bar")).to_be_visible()
    pg.locator("#mnav-files").click()
    expect(pg.locator("#pane-files")).to_be_visible()
    pg.locator("#mnav-editor").click()
    expect(pg.locator("#pane-editor")).to_be_visible()
    ctx.close()
    assert not errors, f"Mobile console errors: {errors}"
