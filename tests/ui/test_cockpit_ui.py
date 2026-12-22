"""Hermetic Playwright E2E UI test suite for Cockpit Studio.

Runs against the real compiled `dist/cockpitd` binary on an ephemeral port
with an isolated temporary XDG_STATE_HOME / XDG_RUNTIME_DIR and real private-socket tmux.
"""

from __future__ import annotations

import os
import re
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
    env["XDG_CONFIG_HOME"] = str(tmp / "config")
    (tmp / "state").mkdir(parents=True)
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
    had_net_churn = any(
        "net::ERR_NETWORK_CHANGED" in e or "net::ERR_QUIC_PROTOCOL_ERROR" in e
        for e in errors
    )
    if had_net_churn:
        errors = [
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

    expect(pg.locator("header")).not_to_be_visible()
    expect(pg.locator(".term-hdr")).not_to_be_visible()
    # Terminal pane is edge-to-edge with zero top bar; raw tmux keybar is default
    expect(pg.locator("#mobile-top-bar")).not_to_be_visible()
    expect(pg.locator("#mob-term-float-read")).to_be_visible()
    expect(pg.locator("#mob-term-float-more")).to_be_visible()
    expect(pg.locator(".mobile-nav")).to_be_visible()
    expect(pg.locator("#touch-bar")).to_be_visible()

    # 1-Tap 60fps Scrollback Reader overlay opens and closes cleanly
    pg.locator("#mob-term-float-read").click()
    expect(pg.locator("#mob-reader-overlay")).to_be_visible()
    pg.locator("#mob-reader-overlay button", has_text="Live").click()
    expect(pg.locator("#mob-reader-overlay")).not_to_be_visible()

    # Optional toggle from Raw Accessory Bar to Composer and back
    pg.locator("#btn-mob-composer-mode").click()
    expect(pg.locator("#mob-composer-input")).to_be_visible()
    pg.locator("#btn-mob-raw-mode").click()
    expect(pg.locator("#touch-bar")).to_be_visible()

    # Sessions Bottom Sheet opens cleanly from bottom dock
    pg.locator("#mnav-sessions").click()
    expect(pg.locator("#mob-sheet-backdrop")).to_be_visible()
    pg.locator("#mob-sheet-backdrop").click(position={"x": 10, "y": 10})
    expect(pg.locator("#mob-sheet-backdrop")).not_to_be_visible()

    # Switching to Files/Editor reveals the slim contextual top bar
    pg.locator("#mnav-files").click()
    expect(pg.locator("#pane-files")).to_be_visible()
    expect(pg.locator("#mobile-top-bar")).to_be_visible()

    # Regression: opening a .md file in a new mobile session must render that .md file,
    # never stale Monaco content from a previous session.
    pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(pg.locator("#pane-editor")).to_be_visible()
    expect(pg.locator("#mob-ctx-label")).to_contain_text("file_a.txt")

    pg.locator("#mnav-sessions").click()
    pg.locator('#mob-sheet-hdr-action button', has_text="New Session").click()
    pg.fill("#sess-name", "mob-md-check")
    pg.fill("#sess-cmd", "bash --norc")
    pg.locator("#btn-submit-session").click()
    pg.locator("#mnav-files").click()
    expect(pg.locator("#mob-nav-ctx-pill")).to_be_visible()
    expect(pg.locator("#mob-nav-ctx-pill")).to_contain_text("mob-md-check")
    pg.locator('#file-tree .tree-node[data-path="notes.md"]').click()
    expect(pg.locator("#pane-editor")).to_be_visible()
    expect(pg.locator("#mob-nav-ctx-pill")).to_be_visible()
    expect(pg.locator("#mob-nav-ctx-pill")).to_contain_text("mob-md-check")
    expect(pg.locator("#md-preview")).to_be_visible()
    expect(pg.frame_locator("#md-preview").locator("h1")).to_have_text("Session Notes")
    expect(pg.frame_locator("#md-preview").locator("body")).not_to_contain_text("ALPHA_CONTENT_111")

    # Mobile Editor Tabs sheet opens cleanly & shows +Web action
    pg.locator("#mob-ctx-pill").click()
    expect(pg.locator("#mob-sheet-backdrop")).to_be_visible()
    expect(pg.locator("#mob-sheet-body")).to_contain_text("notes.md")
    expect(pg.locator("#mob-sheet-body button", has_text="+🌐 Web")).to_be_visible()
    pg.locator("#mob-sheet-backdrop").click(position={"x": 10, "y": 10})
    expect(pg.locator("#mob-sheet-backdrop")).not_to_be_visible()

    # Tap mobile NavigationContext pill -> lists Default & mob-md-check, switching updates pill on both Editor & Files
    pg.locator("#mob-nav-ctx-pill").click()
    expect(pg.locator("#mob-sheet-backdrop")).to_be_visible()
    expect(pg.locator("#mob-sheet-title")).to_have_text("Navigation Contexts")
    pg.locator("#mob-sheet-body .mob-sheet-row", has_text="Default").click()
    expect(pg.locator("#mob-sheet-backdrop")).not_to_be_visible()
    expect(pg.locator("#mob-nav-ctx-pill")).to_contain_text("Default")
    pg.locator("#mnav-files").click()
    expect(pg.locator("#mob-nav-ctx-pill")).to_contain_text("Default")

    # PWA manifest and icon endpoints serve cleanly
    assert pg.request.get(f"{live_daemon}/manifest.webmanifest").status == 200
    assert pg.request.get(f"{live_daemon}/icon.svg").status == 200
    ctx.close()
    assert not errors, f"Mobile console errors: {errors}"


def test_named_persistent_and_shared_navigation_contexts_and_ambient_mode(page: Page, live_daemon: str) -> None:
    """Verify unified NavigationContexts (no Ambient mode), bidirectional switching, cloning, delete guards, and workspace default BrowsingContext."""
    # 1. Start with clean sessions -> Default NavigationContext exists automatically per workspace
    state = page.request.get(f"{live_daemon}/api/v1/state").json()
    for s in state["sessions"]:
        page.request.delete(f"{live_daemon}/api/v1/sessions/{s['id']}")
    page.evaluate("() => { sessionStorage.removeItem('cockpit.navCtxByWs'); localStorage.removeItem('cockpit.navCtxByWs'); }")
    page.reload(wait_until="networkidle")
    expect(page.locator("#nav-ctx-badge")).to_contain_text("Default")

    # Open notes.md in Default NavigationContext and verify persistence across full page reload
    page.locator('#file-tree .tree-node[data-path="notes.md"]').click()
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_be_visible()
    page.reload(wait_until="networkidle")
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_be_visible()

    # 2. Launch Session A -> wizard defaults to creating a new context; test cloning from Default!
    page.locator("#btn-new-session").click()
    expect(page.locator("#sess-nav-ctx")).to_have_value("")
    default_opt = page.locator("#sess-clone-nav-ctx option", has_text="Default").get_attribute("value")
    assert default_opt, "Expected 'Default' in #sess-clone-nav-ctx"
    page.select_option("#sess-clone-nav-ctx", default_opt)
    page.fill("#sess-name", "ctx-alpha")
    page.fill("#sess-cmd", "bash --norc")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#active-session-label")).to_have_text("ctx-alpha")
    expect(page.locator("#nav-ctx-badge")).to_contain_text("ctx-alpha")
    # Cloned tab notes.md is present in ctx-alpha!
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_be_visible()

    # Open file_a.txt in Session A
    page.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()

    # 3. Switch to standalone "Default" context -> terminal shows 0-session empty state
    page.locator("#nav-ctx-badge").click()
    page.locator("#nav-ctx-dropdown .nav-ctx-item", has_text="Default").click()
    expect(page.locator("#nav-ctx-badge")).to_contain_text("Default")
    expect(page.locator('#tab-bar .tab[data-path="notes.md"]')).to_be_visible()
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_have_count(0)
    expect(page.locator("#term-empty")).to_be_visible()
    expect(page.locator("#empty-ws-name")).to_contain_text('No sessions attached to "Default"')

    # Bidirectional switch back to "ctx-alpha" -> auto-attaches to Session A!
    page.locator("#nav-ctx-badge").click()
    page.locator("#nav-ctx-dropdown .nav-ctx-item", has_text="ctx-alpha").click()
    expect(page.locator("#nav-ctx-badge")).to_contain_text("ctx-alpha")
    expect(page.locator("#active-session-label")).to_have_text("ctx-alpha")
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()

    # 4. Delete button is disabled on ctx-alpha while Session A is attached; rename works
    page.locator("#nav-ctx-badge").click()
    ctx_row = page.locator("#nav-ctx-dropdown .nav-ctx-item", has_text="ctx-alpha")
    expect(ctx_row.locator("[data-delete-ctx]")).to_be_disabled()
    page.once("dialog", lambda d: d.accept("Shared Research"))
    ctx_row.locator("[data-rename-ctx]").click()
    expect(page.locator("#nav-ctx-badge")).to_contain_text("Shared Research")

    # 5. Launch Session B linked to "Shared Research" from the Session Launch Wizard
    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "ctx-beta")
    page.fill("#sess-cmd", "bash --norc")
    shared_opt = page.locator("#sess-nav-ctx option", has_text="Shared Research").get_attribute("value")
    assert shared_opt, "Expected 'Shared Research' in #sess-nav-ctx options"
    page.select_option("#sess-nav-ctx", shared_opt)
    page.locator("#btn-submit-session").click()

    expect(page.locator("#active-session-label")).to_have_text("ctx-beta")
    expect(page.locator("#nav-ctx-badge")).to_contain_text("Shared Research (×2)")
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()

    # Open file_b.txt in Session B -> switch back to Session A -> file_b.txt is shared!
    page.locator('#file-tree .tree-node[data-path="file_b.txt"]').click()
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()
    page.locator('#session-bar-pills .session-pill', has_text="ctx-alpha").click()
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()

    # 6. Create a new standalone NavigationContext mid-flight, then delete it and verify terminal syncs back to Shared Research!
    page.once("dialog", lambda d: d.accept("Isolated Context"))
    page.locator("#nav-ctx-badge").click()
    page.locator("#btn-new-nav-ctx").click()
    expect(page.locator("#nav-ctx-badge")).to_contain_text("Isolated Context")
    expect(page.locator("#tab-bar .tab")).to_have_count(0)
    expect(page.locator("#term-empty")).to_be_visible()

    page.once("dialog", lambda d: d.accept())
    page.locator("#nav-ctx-badge").click()
    page.locator("#nav-ctx-dropdown .nav-ctx-item", has_text="Isolated Context").locator("[data-delete-ctx]").click()
    expect(page.locator("#term-empty")).not_to_be_visible()
    expect(page.locator("#active-session-label")).to_have_text(re.compile(r"ctx-(alpha|beta)"))

    # Also test #empty-launch-btn from 0-session empty state
    state = page.request.get(f"{live_daemon}/api/v1/state").json()
    for s in state["sessions"]:
        page.request.delete(f"{live_daemon}/api/v1/sessions/{s['id']}")
    page.reload(wait_until="networkidle")
    expect(page.locator("#empty-launch-btn")).to_be_visible()
    page.locator("#empty-launch-btn").click()
    expect(page.locator("#sess-modal")).to_be_visible()
    page.locator("#sess-modal .modal-hdr button").click()

    # 7. Kill both sessions -> verify "Shared Research" persists & can be restored in Session C
    state = page.request.get(f"{live_daemon}/api/v1/state").json()
    for s in state["sessions"]:
        page.request.delete(f"{live_daemon}/api/v1/sessions/{s['id']}")
    page.reload(wait_until="networkidle")

    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "ctx-gamma")
    page.fill("#sess-cmd", "bash --norc")
    restored_opt = page.locator("#sess-nav-ctx option", has_text="Shared Research").get_attribute("value")
    assert restored_opt, "Expected 'Shared Research' to survive session exit"
    page.select_option("#sess-nav-ctx", restored_opt)
    page.locator("#btn-submit-session").click()

    expect(page.locator("#active-session-label")).to_have_text("ctx-gamma")
    expect(page.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()
    expect(page.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()


def test_add_workspace_modal_folder_browser_and_default_name(page: Page) -> None:
    """Verify Add Workspace modal opens with an interactive folder browser and defaults workspace name to folder basename."""
    page.locator("#tab-btn-workspaces").click()
    page.locator("#btn-add-ws-sidebar").click()
    expect(page.locator("#ws-modal")).to_be_visible()
    expect(page.locator("#ws-dir-browser")).to_be_visible()

    # Clicking the 'subdir' subdirectory inside the fixture workspace should auto-fill path and name='subdir'
    subdir_item = page.locator("#ws-dir-list .dir-item", has_text="subdir")
    expect(subdir_item).to_be_visible()
    subdir_item.click()
    expect(page.locator("#ws-name")).to_have_value("subdir")
    expect(page.locator("#ws-path")).to_have_value(re.compile(r"/subdir$"))

    # Submitting creates the workspace named 'subdir' without needing to type anything
    page.locator("#btn-submit-ws").click()
    expect(page.locator("#all-workspaces-list")).to_contain_text("subdir")


def test_file_and_folder_crud_in_files_pane(page: Page) -> None:
    """Verify creating, renaming, and deleting files and folders directly in the Files pane."""
    page.locator("#tab-btn-files").click()

    # Create a new folder via inline bar
    page.locator("#btn-new-folder").click()
    expect(page.locator("#fs-inline-bar")).to_be_visible()
    page.fill("#fs-inline-input", "docs-new")
    page.locator("#btn-fs-inline-submit").click()
    expect(page.locator('#file-tree .tree-node[data-path="docs-new"]')).to_be_visible()

    # Create a new file inside docs-new -> auto-opens in editor
    page.locator("#btn-new-file").click()
    page.fill("#fs-inline-input", "docs-new/plan.md")
    page.locator("#btn-fs-inline-submit").click()
    expect(page.locator('#file-tree .tree-node[data-path="docs-new/plan.md"]')).to_be_visible()
    expect(page.locator('#tab-bar .tab[data-path="docs-new/plan.md"]')).to_be_visible()

    # Verify clicking the file's ⋯ button opens #fs-context-menu, clicking away (even into MD preview iframe) closes it,
    # and clicking the same ⋯ button again toggles it closed.
    file_row = page.locator('#file-tree .tree-node[data-path="docs-new/plan.md"]')
    more_btn = file_row.locator('.tree-more-btn')
    file_row.hover()
    more_btn.click()
    expect(page.locator('#fs-context-menu.open')).to_be_visible()
    page.locator('#md-preview').click(position={"x": 20, "y": 20})
    expect(page.locator('#fs-context-menu.open')).to_have_count(0)
    file_row.hover()
    more_btn.click()
    expect(page.locator('#fs-context-menu.open')).to_be_visible()
    more_btn.click()
    expect(page.locator('#fs-context-menu.open')).to_have_count(0)

    # Rename file docs-new/plan.md -> docs-new/roadmap.md via right-click context menu + inline input (zero prompt())
    file_row.click(button="right")
    page.locator('#fs-context-menu [data-fs-act="rename"]').click()
    rename_inp = page.locator('#file-tree input.tree-rename-input')
    expect(rename_inp).to_be_visible()
    rename_inp.fill("roadmap.md")
    rename_inp.press("Enter")
    expect(page.locator('#file-tree .tree-node[data-path="docs-new/roadmap.md"]')).to_be_visible()
    expect(page.locator('#file-tree .tree-node[data-path="docs-new/plan.md"]')).to_have_count(0)

    # Rename folder docs-new -> docs-renamed via right-click context menu + inline input
    dir_row = page.locator('#file-tree .tree-node[data-path="docs-new"]')
    dir_row.click(button="right")
    page.locator('#fs-context-menu [data-fs-act="rename"]').click()
    rename_inp2 = page.locator('#file-tree input.tree-rename-input')
    expect(rename_inp2).to_be_visible()
    rename_inp2.fill("docs-renamed")
    rename_inp2.press("Enter")
    expect(page.locator('#file-tree .tree-node[data-path="docs-renamed"]')).to_be_visible()
    expect(page.locator('#file-tree .tree-node[data-path="docs-new"]')).to_have_count(0)

    # Delete folder docs-renamed via 2-step inline confirm in context menu (zero confirm())
    renamed_dir = page.locator('#file-tree .tree-node[data-path="docs-renamed"]')
    renamed_dir.click(button="right")
    del_btn = page.locator('#fs-context-menu [data-fs-act="delete"]')
    del_btn.click()
    expect(del_btn).to_contain_text("Confirm")
    del_btn.click()
    expect(page.locator('#file-tree .tree-node[data-path="docs-renamed"]')).to_have_count(0)


def test_multi_root_workspace_creation_and_browsing(page: Page, sample_workspace: Path) -> None:
    """Verify creating a multi-root workspace defaults name to first folder and browses both roots."""
    second_root = Path(tempfile.mkdtemp(prefix="cockpit-ui-ws2-"))
    try:
        (second_root / "second.txt").write_text("SECOND_ROOT_DATA\n", encoding="utf-8")

        page.locator("#tab-btn-workspaces").click()
        page.locator("#btn-add-ws-sidebar").click()
        expect(page.locator("#ws-modal")).to_be_visible()

        # Queue first folder (subdir), then add second_root -> default name stays 'subdir' (first folder)
        page.fill("#ws-path", str(sample_workspace / "subdir"))
        page.locator("#btn-ws-add-root").click()
        expect(page.locator("#ws-name")).to_have_value("subdir")

        page.fill("#ws-path", str(second_root))
        page.locator("#btn-ws-add-root").click()
        expect(page.locator("#ws-name")).to_have_value("subdir")

        page.fill("#ws-name", "multi-root-ws")
        page.locator("#btn-submit-ws").click()
        expect(page.locator("#all-workspaces-list")).to_contain_text("multi-root-ws")

        # Open multi-root-ws in Files view -> sees both virtual roots
        page.locator("#all-workspaces-list .ws-card-title", has_text="multi-root-ws").click()
        expect(page.locator('#file-tree .tree-node[data-path="subdir"]')).to_be_visible()
        second_slug = second_root.name
        second_node = page.locator(f'#file-tree .tree-node[data-path="{second_slug}"]')
        expect(second_node).to_be_visible()

        # Expand second root and open second.txt, then close the tab before removing temp dir
        second_node.click()
        second_file = page.locator(f'#file-tree .tree-node[data-path="{second_slug}/second.txt"]')
        expect(second_file).to_be_visible()
        second_file.click()
        tab = page.locator(f'#tab-bar .tab[data-path="{second_slug}/second.txt"]')
        expect(tab).to_be_visible()
        tab.locator(".tab-close").click()
        expect(tab).to_have_count(0)
    finally:
        shutil.rmtree(second_root, ignore_errors=True)


def test_version_badge_and_sandboxed_markdown_xss_protection(browser: Browser, live_daemon: str) -> None:
    """Verify running Cockpit version is displayed and Markdown Preview sandboxes XSS payloads."""
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    console_msgs: list[str] = []
    pg.on("console", lambda msg: console_msgs.append(msg.text))
    pg.goto(live_daemon, wait_until="networkidle")

    expect(pg.locator("#cockpit-version")).to_have_text(re.compile(r"^v\d+\.\d+\.\d+"))

    # Create a markdown file containing an XSS payload and open Markdown Preview
    pg.locator("#tab-btn-files").click()
    pg.locator("#btn-new-file").click()
    pg.fill("#fs-inline-input", "xss-test.md")
    pg.locator("#btn-fs-inline-submit").click()
    expect(pg.locator('#tab-bar .tab[data-path="xss-test.md"]')).to_be_visible()

    import base64

    ws_id = pg.evaluate("window.__cockpitDebug.getOpenFileState().wsId")
    etag = pg.evaluate("window.__cockpitDebug.getOpenFileState().etag")
    ws_root = Path(pg.evaluate("window.__cockpitDebug.getAppState().workspaces[0].root_path"))
    png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    (ws_root / "md-pic.png").write_bytes(base64.b64decode(png_b64))
    pg.request.put(
        f"{live_daemon}/api/v1/workspaces/{ws_id}/file",
        data={
            "path": "xss-test.md",
            "etag": etag,
            "content": '# Safe Heading\n\n![Embedded Pic](md-pic.png)\n\n<script>window.top.__xss_pwned=2</script><img src=x onerror="window.top.__xss_pwned=3">',
        },
    )
    pg.locator('#file-tree .tree-node[data-path="xss-test.md"]').click()
    # Markdown opens in Preview mode by default
    expect(pg.locator("#btn-md-preview")).to_have_attribute("aria-label", "Source")

    iframe = pg.locator("#md-preview")
    expect(iframe).to_be_visible()
    expect(pg.frame_locator("#md-preview").locator("h1")).to_have_text("Safe Heading")
    pg.wait_for_function(
        "() => document.getElementById('md-preview')?.contentDocument?.querySelector('img[alt=\"Embedded Pic\"]')?.naturalWidth === 1",
        timeout=4000,
    )
    sandbox_attr = iframe.get_attribute("sandbox") or ""
    assert sandbox_attr == "allow-same-origin"
    assert "allow-scripts" not in sandbox_attr
    srcdoc = iframe.get_attribute("srcdoc") or ""
    assert "Content-Security-Policy" in srcdoc and "default-src 'none'" in srcdoc
    assert pg.evaluate("Boolean(window.__xss_pwned)") is False
    ctx.close()


def test_multi_client_independent_sessions_not_screen_mirroring(browser: Browser, live_daemon: str) -> None:
    """Verify two independent browsers (office + kitchen) can view different sessions & files simultaneously."""
    office_ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    kitchen_ctx = browser.new_context(viewport={"width": 1280, "height": 800})
    office_pg = office_ctx.new_page()
    kitchen_pg = kitchen_ctx.new_page()

    office_pg.goto(live_daemon, wait_until="networkidle")
    kitchen_pg.goto(live_daemon, wait_until="networkidle")

    # Launch two distinct sessions
    office_pg.locator("#btn-new-session").click()
    office_pg.fill("#sess-name", "office-sess")
    office_pg.fill("#sess-cmd", "bash --norc")
    office_pg.locator("#btn-submit-session").click()
    expect(office_pg.locator("#active-session-label")).to_have_text("office-sess")

    kitchen_pg.locator("#btn-new-session").click()
    kitchen_pg.fill("#sess-name", "kitchen-sess")
    kitchen_pg.fill("#sess-cmd", "bash --norc")
    kitchen_pg.locator("#btn-submit-session").click()
    expect(kitchen_pg.locator("#active-session-label")).to_have_text("kitchen-sess")

    # Open different files in each session
    office_pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(office_pg.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()

    kitchen_pg.locator('#file-tree .tree-node[data-path="file_b.txt"]').click()
    expect(kitchen_pg.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()

    # Reload both browsers: each retains its own independent session & open file (no screen mirroring!)
    office_pg.reload(wait_until="networkidle")
    kitchen_pg.reload(wait_until="networkidle")

    expect(office_pg.locator("#active-session-label")).to_have_text("office-sess")
    expect(office_pg.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()

    expect(kitchen_pg.locator("#active-session-label")).to_have_text("kitchen-sess")
    expect(kitchen_pg.locator('#tab-bar .tab[data-path="file_b.txt"]')).to_be_visible()

    office_ctx.close()
    kitchen_ctx.close()


def test_network_modal_independent_lan_and_plugin_controls(page: Page) -> None:
    """Verify dedicated LAN button + dynamically discovered ingress plugin pill and popovers."""
    expect(page.locator("#btn-lan-menu")).to_be_visible()
    expect(page.locator("#lan-dot")).to_have_class(re.compile(r"\boff\b"))

    demo_btn = page.locator('#plugin-pills [data-plugin-btn="demo"]')
    expect(demo_btn).to_be_visible()
    expect(demo_btn).to_contain_text("Demo VPN")

    # Clicking LAN button opens LAN popover
    page.locator("#btn-lan-menu").click()
    expect(page.locator("#lan-popover")).to_be_visible()
    demo_pop = page.locator('[data-plugin-popover="demo"]')
    expect(demo_pop).not_to_be_visible()
    expect(page.locator("#btn-toggle-lan")).to_be_visible()
    expect(page.locator("#net-lan-status")).to_have_text("Disabled")

    # Clicking dynamic plugin pill switches to generic plugin popover
    demo_btn.click()
    expect(demo_pop).to_be_visible()
    expect(page.locator("#lan-popover")).not_to_be_visible()
    expect(demo_pop).to_contain_text("Demo VPN")
    expect(demo_pop.locator("[data-plugin-action]")).to_be_visible()

    # Zero-restart live Allowed remote user configuration persists across page reload
    remote_input = demo_pop.locator("[data-remote-user-input]")
    expect(remote_input).to_be_visible()
    remote_input.fill("owner@example.com")
    demo_pop.locator("[data-save-remote-user]").click()
    expect(demo_pop).to_contain_text("Active")

    page.reload(wait_until="networkidle")
    page.locator('#plugin-pills [data-plugin-btn="demo"]').click()
    reopened_pop = page.locator('[data-plugin-popover="demo"]')
    expect(reopened_pop.locator("[data-remote-user-input]")).to_have_value("owner@example.com")

    # Plugin logs viewer toggles open and loads journal output
    reopened_pop.locator("[data-plugin-logs-toggle]").click()
    expect(reopened_pop.locator("[data-plugin-logs]")).to_be_visible()


def test_live_cross_device_file_sync(browser: Browser, live_daemon: str) -> None:
    """Verify editing a file from a phone immediately syncs to an open laptop tab (clean auto-reload + dirty conflict banner)."""
    laptop_ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    phone_ctx = browser.new_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True)
    laptop_pg = laptop_ctx.new_page()
    phone_pg = phone_ctx.new_page()

    laptop_pg.goto(live_daemon, wait_until="networkidle")
    phone_pg.goto(live_daemon, wait_until="networkidle")

    # Laptop opens notes.md in Monaco
    laptop_pg.locator('#file-tree .tree-node[data-path="notes.md"]').click()
    expect(laptop_pg.locator('#tab-bar .tab[data-path="notes.md"]')).to_be_visible()
    laptop_pg.wait_for_function("window.__cockpitDebug.getOpenFileState()?.path === 'notes.md'")
    ws_id = laptop_pg.evaluate("window.__cockpitDebug.getOpenFileState().wsId")
    etag1 = laptop_pg.evaluate("window.__cockpitDebug.getOpenFileState().etag")

    # Phone saves an updated version of notes.md -> Laptop auto-updates via SSE without reload
    save_resp = phone_pg.request.put(
        f"{live_daemon}/api/v1/workspaces/{ws_id}/file",
        data={
            "path": "notes.md",
            "etag": etag1,
            "content": "# Updated From Phone\n\nLive sync works!\n",
        },
    )
    assert save_resp.status == 200
    etag2 = save_resp.json()["etag"]

    laptop_pg.wait_for_function(
        "(expected) => window.__cockpitDebug.getOpenFileState()?.originalContent?.includes(expected)",
        arg="Updated From Phone",
        timeout=5000,
    )

    # Now dirty Laptop's Monaco buffer and have Phone save again -> Laptop shows conflict banner without clobbering
    laptop_pg.evaluate("monaco.editor.getModels()[0].setValue('# Local Unsaved Edit\\n')")
    save_resp2 = phone_pg.request.put(
        f"{live_daemon}/api/v1/workspaces/{ws_id}/file",
        data={
            "path": "notes.md",
            "etag": etag2,
            "content": "# Second Phone Edit\n",
        },
    )
    assert save_resp2.status == 200
    expect(laptop_pg.locator("#file-sync-banner")).to_be_visible(timeout=5000)

    # Clicking Reload adopts the disk version cleanly
    laptop_pg.locator("#btn-sync-reload").click()
    expect(laptop_pg.locator("#file-sync-banner")).not_to_be_visible()
    laptop_pg.wait_for_function(
        "() => window.__cockpitDebug.getOpenFileState()?.originalContent?.includes('Second Phone Edit')",
        timeout=5000,
    )

    laptop_ctx.close()
    phone_ctx.close()


def test_desktop_layout_resizers_split_markdown_sync_and_tab_actions(browser: Browser, live_daemon: str) -> None:
    """Verify relocated + New Session, persistent panel resizers, split Markdown scroll-sync, and Close Tabs to Right."""
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    # 1. + New Session is in footer.session-bar, not in top-right <header>
    expect(pg.locator("header #btn-new-session")).to_have_count(0)
    expect(pg.locator("footer.session-bar #btn-new-session")).to_be_visible()

    # 2. Panel resizers: drag Files <-> Editor and Editor <-> Terminal, verify persistence across reload
    files_box_before = pg.locator("#pane-files").bounding_box()
    resizer_files = pg.locator("#resizer-files-editor").bounding_box()
    assert files_box_before is not None and resizer_files is not None
    pg.mouse.move(resizer_files["x"] + resizer_files["width"] / 2, resizer_files["y"] + 100)
    pg.mouse.down()
    pg.mouse.move(resizer_files["x"] + 90, resizer_files["y"] + 100, steps=6)
    pg.mouse.up()
    files_box_after = pg.locator("#pane-files").bounding_box()
    assert files_box_after is not None
    assert files_box_after["width"] > files_box_before["width"] + 50

    ed_box_before = pg.locator("#pane-editor").bounding_box()
    resizer_term = pg.locator("#resizer-editor-terminal").bounding_box()
    assert ed_box_before is not None and resizer_term is not None
    pg.mouse.move(resizer_term["x"] + resizer_term["width"] / 2, resizer_term["y"] + 100)
    pg.mouse.down()
    pg.mouse.move(resizer_term["x"] + 120, resizer_term["y"] + 100, steps=6)
    pg.mouse.up()
    ed_box_after = pg.locator("#pane-editor").bounding_box()
    assert ed_box_after is not None
    assert ed_box_after["width"] > ed_box_before["width"] + 60

    pg.reload(wait_until="networkidle")
    files_box_reloaded = pg.locator("#pane-files").bounding_box()
    assert files_box_reloaded is not None
    assert abs(files_box_reloaded["width"] - files_box_after["width"]) < 5

    # Regression: hiding Terminal after dragging Editor/Terminal resizer MUST NOT collapse Editor (< 1 flex-grow)
    pg.locator("#tog-terminal").click()
    ed_box_solo = pg.locator("#pane-editor").bounding_box()
    assert ed_box_solo is not None
    assert ed_box_solo["width"] > 900
    pg.locator("#tog-terminal").click()

    # Double-click resets Files panel to default 270px
    pg.locator("#resizer-files-editor").dblclick()
    files_box_reset = pg.locator("#pane-files").bounding_box()
    assert files_box_reset is not None
    assert abs(files_box_reset["width"] - 270) < 5

    # 3. Split Editor + Synchronized Markdown Raw <-> Preview Lock
    pg.locator("#tab-btn-files").click()
    pg.locator("#btn-new-file").click()
    pg.fill("#fs-inline-input", "long-sync.md")
    pg.locator("#btn-fs-inline-submit").click()
    expect(pg.locator('#tab-bar .tab[data-path="long-sync.md"]')).to_be_visible()

    ws_id = pg.evaluate("window.__cockpitDebug.getOpenFileState().wsId")
    etag = pg.evaluate("window.__cockpitDebug.getOpenFileState().etag")
    long_md = "\n\n".join(f"## Section {i}\n\nLine content for section {i} with enough height to scroll." for i in range(1, 70))
    resp = pg.request.put(
        f"{live_daemon}/api/v1/workspaces/{ws_id}/file",
        data={"path": "long-sync.md", "etag": etag, "content": long_md},
    )
    assert resp.status == 200
    pg.wait_for_function(
        "() => window.__cockpitDebug.getOpenFileState()?.originalContent?.includes('Section 69')",
        timeout=5000,
    )

    pg.locator("#btn-split-editor").click()
    expect(pg.locator("#editor-pane-2")).to_be_visible()
    expect(pg.locator("#md-preview-2")).to_be_visible()
    expect(pg.frame_locator("#md-preview-2").locator("h2").first).to_have_text("Section 1")
    expect(pg.locator("#btn-scroll-sync")).to_be_visible()
    expect(pg.locator("#btn-scroll-sync")).to_contain_text("Synced")

    # Scroll Monaco Pane 1 halfway down -> Pane 2 Preview iframe scrolls in sync
    pg.evaluate("""() => {
      const ed = monaco.editor.getEditors()[0];
      const maxS = ed.getScrollHeight() - ed.getLayoutInfo().height;
      ed.setScrollTop(Math.round(maxS * 0.6));
    }""")
    pg.wait_for_function(
        "() => (document.getElementById('md-preview-2').contentDocument?.documentElement?.scrollTop || 0) > 100",
        timeout=4000,
    )

    # Regression (Pass 2 CRITICAL-1): Ctrl+S while Pane 2 is in Markdown Preview MUST NOT truncate the file
    pg.locator("#pane2-file-btn").click()
    pg.keyboard.press("Control+s")
    pg.wait_for_timeout(200)
    saved_check = pg.request.get(f"{live_daemon}/api/v1/workspaces/{ws_id}/file?path=long-sync.md")
    assert saved_check.status == 200
    assert "Section 69" in saved_check.json()["content"]

    # Toggle split orientation and close split
    orient_before = pg.evaluate("window.__cockpitDebug.getSplitState().splitOrientation")
    pg.locator("#btn-split-orient").click()
    orient_after = pg.evaluate("window.__cockpitDebug.getSplitState().splitOrientation")
    assert orient_before != orient_after
    pg.locator("#btn-close-split").click()
    expect(pg.locator("#editor-pane-2")).not_to_be_visible()

    # 4. Tab Context Menu: Close Tabs to the Right
    for fname in ("tab_a.txt", "tab_b.txt", "tab_c.txt"):
        pg.locator("#btn-new-file").click()
        pg.fill("#fs-inline-input", fname)
        pg.locator("#btn-fs-inline-submit").click()
        expect(pg.locator(f'#tab-bar .tab[data-path="{fname}"]')).to_be_visible()

    pg.locator('#tab-bar .tab[data-path="tab_a.txt"]').click(button="right")
    expect(pg.locator("#tab-context-menu")).to_be_visible()
    pg.locator('#tab-context-menu [data-tab-act="close-right"]').click()
    expect(pg.locator('#tab-bar .tab[data-path="tab_a.txt"]')).to_be_visible()
    expect(pg.locator('#tab-bar .tab[data-path="tab_b.txt"]')).to_have_count(0)
    expect(pg.locator('#tab-bar .tab[data-path="tab_c.txt"]')).to_have_count(0)

    ctx.close()


def test_keyboard_shortcuts_toggle_override_and_customization(browser: Browser, live_daemon: str) -> None:
    """Verify Cockpit shortcut ON/OFF toggle (button + chord), browser pass-through when OFF, and custom rebinding."""
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    # 1. Enabled by default -> Ctrl+B MUST NOT hijack terminal when terminal has focus (tmux prefix),
    #    and DOES toggle Files panel once focus is outside the terminal.
    expect(pg.locator("#btn-shortcuts-toggle")).to_contain_text("Keys: ON")
    expect(pg.locator("#pane-files")).to_be_visible()
    pg.locator("#xterm-container").click()
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).to_be_visible()

    pg.locator("#pane-editor").click()
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).not_to_be_visible()
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).to_be_visible()

    # 2. Alt+Shift+K disables Cockpit shortcuts -> Ctrl+B no longer hijacks browser
    pg.keyboard.press("Alt+Shift+K")
    expect(pg.locator("#btn-shortcuts-toggle")).to_contain_text("Keys: OFF")
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).to_be_visible()

    # 2b. Regression: text inputs & open modals MUST NOT fire background shortcuts
    pg.locator("#file-filter").click()
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).to_be_visible()
    pg.locator("body").click(position={"x": 5, "y": 5})

    # 3. Alt+Shift+K re-enables Cockpit shortcuts even while OFF
    pg.keyboard.press("Alt+Shift+K")
    expect(pg.locator("#btn-shortcuts-toggle")).to_contain_text("Keys: ON")

    # 4. Customize panel.files shortcut via Shortcuts Modal -> bare key 'a' rejected, Alt+Shift+F accepted
    pg.locator("#btn-shortcuts-modal").click()
    expect(pg.locator("#shortcuts-modal")).to_be_visible()
    rec_btn = pg.locator('#shortcuts-list button[data-record-id="panel.files"]')
    rec_btn.click()
    expect(rec_btn).to_have_text("Press keys…")
    pg.keyboard.press("a")
    expect(rec_btn).to_have_text("Press keys…")
    pg.keyboard.press("Alt+Shift+F")
    expect(rec_btn).to_have_text("Alt+Shift+F")
    pg.locator("#shortcuts-modal .modal-ftr button.primary").click()
    expect(pg.locator("#shortcuts-modal")).not_to_be_visible()

    # Old Ctrl+B does nothing; new Alt+Shift+F toggles Files panel
    pg.keyboard.press("Control+b")
    expect(pg.locator("#pane-files")).to_be_visible()
    pg.keyboard.press("Alt+Shift+F")
    expect(pg.locator("#pane-files")).not_to_be_visible()
    pg.keyboard.press("Alt+Shift+F")
    expect(pg.locator("#pane-files")).to_be_visible()

    # Custom shortcut persists across reload, and Reset All Defaults restores Ctrl+B
    pg.reload(wait_until="networkidle")
    pg.locator("#pane-editor").click()
    pg.keyboard.press("Alt+Shift+F")
    expect(pg.locator("#pane-files")).not_to_be_visible()
    pg.keyboard.press("Alt+Shift+F")
    expect(pg.locator("#pane-files")).to_be_visible()

    pg.locator("#btn-shortcuts-modal").click()
    pg.locator("#btn-reset-all-shortcuts").click()
    expect(pg.locator('#shortcuts-list button[data-record-id="panel.files"]')).to_have_text("Ctrl+B")
    ctx.close()


def test_file_tree_nested_git_repos_gitignore_and_terminal_file_links(browser: Browser, live_daemon: str) -> None:
    """Verify nested .git repo icon/branch pill, .gitignore dimming, and terminal file:line navigation."""
    import subprocess

    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    state = pg.evaluate("window.__cockpitDebug.getAppState()")
    ws_root = Path(state["workspaces"][0]["root_path"])

    # Initialize outer git repo with .gitignore + nested dedicated git repo
    subprocess.run(["git", "-C", str(ws_root), "init", "-b", "main"], check=True, capture_output=True)
    (ws_root / ".gitignore").write_text("*.ignored\n")
    (ws_root / "tracked.txt").write_text("line 1\nline 2\nline 3 target\nline 4\n")
    (ws_root / "notes.ignored").write_text("local only\n")

    sub_repo = ws_root / "sub-repo"
    sub_repo.mkdir(exist_ok=True)
    subprocess.run(["git", "-C", str(sub_repo), "init", "-b", "sub-main"], check=True, capture_output=True)
    (sub_repo / "hello.rs").write_text("fn main() {}\n")

    pg.locator("#tab-btn-files").click()
    pg.locator('#pane-files button[title="Refresh"]').click()

    # Nested .git repo shows blue git-repo icon + branch pill with dirty dot
    sub_row = pg.locator('#file-tree .tree-node[data-path="sub-repo"]')
    expect(sub_row).to_be_visible()
    assert sub_row.get_attribute("data-git-repo") == "1"
    expect(sub_row.locator(".git-repo-icon")).to_be_visible()
    expect(sub_row.locator(".git-branch-pill")).to_contain_text("sub-main")
    expect(sub_row.locator(".git-dirty-dot")).to_be_visible()

    # Git-ignored file is dimmed; tracked file is NOT dimmed
    ignored_row = pg.locator('#file-tree .tree-node[data-path="notes.ignored"]')
    tracked_row = pg.locator('#file-tree .tree-node[data-path="tracked.txt"]')
    expect(ignored_row).to_be_visible()
    expect(tracked_row).to_be_visible()
    assert ignored_row.get_attribute("data-git-ignored") == "1"
    assert tracked_row.get_attribute("data-git-ignored") is None

    # False-positive terminal token (e.g. application/json) MUST NOT create an orphaned tab
    tabs_before = pg.locator("#tab-bar .tab").count()
    bogus = pg.evaluate("window.__cockpitDebug.openTerminalFileLink('application/json')")
    assert bogus is False
    assert pg.locator("#tab-bar .tab").count() == tabs_before

    # Terminal workspace file:line link opens tracked.txt in Monaco and jumps to line 3
    opened = pg.evaluate("window.__cockpitDebug.openTerminalFileLink('tracked.txt:3')")
    assert opened is True
    expect(pg.locator('#tab-bar .tab[data-path="tracked.txt"]')).to_be_visible()
    pg.wait_for_function(
        "() => monaco.editor.getEditors()[0]?.getPosition()?.lineNumber === 3",
        timeout=4000,
    )
    ctx.close()


def test_image_svg_and_pdf_viewer_with_zoom_and_split(browser: Browser, live_daemon: str) -> None:
    """Verify PNG image display (dimensions, zoom, fit, bg), safe SVG preview/source toggle, PDF viewer, and split pane."""
    import base64

    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    state = pg.evaluate("window.__cockpitDebug.getAppState()")
    ws_root = Path(state["workspaces"][0]["root_path"])

    # Write a valid 1x1 red PNG, an SVG containing a script tag, and a minimal valid PDF
    png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    (ws_root / "preview.png").write_bytes(base64.b64decode(png_b64))
    (ws_root / "diagram.svg").write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">'
        '<script>window.top.__svg_xss=1</script>'
        '<rect width="40" height="20" fill="#58a6ff"/></svg>'
    )
    minimal_pdf = (
        b"%PDF-1.4\n"
        b"1 0 obj<< /Type /Catalog /Pages 2 0 R >>endobj\n"
        b"2 0 obj<< /Type /Pages /Kids [3 0 R] /Count 1 >>endobj\n"
        b"3 0 obj<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>endobj\n"
        b"xref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n"
        b"trailer<< /Size 4 /Root 1 0 R >>\nstartxref\n190\n%%EOF\n"
    )
    (ws_root / "report.pdf").write_bytes(minimal_pdf)

    pg.locator("#tab-btn-files").click()
    pg.locator('#pane-files button[title="Refresh"]').click()

    # 1. PNG opens in Image Viewer, loads natural dimensions, and zoom/bg controls work
    pg.locator('#file-tree .tree-node[data-path="preview.png"]').click()
    expect(pg.locator("#media-viewer")).to_be_visible()
    expect(pg.locator("#media-viewer img")).to_be_visible()
    pg.wait_for_function("() => document.querySelector('#media-viewer img')?.naturalWidth === 1", timeout=4000)
    expect(pg.locator("#media-viewer .media-dims")).to_contain_text("1 × 1")
    pg.locator('#media-viewer button[title="Zoom in"]').click()
    expect(pg.locator('#media-viewer button[title="Reset to 100%"]')).to_have_text("125%")
    pg.locator('#media-viewer button[title="Cycle background (checker / dark / light)"]').click()
    expect(pg.locator("#media-viewer .media-stage")).to_have_class(re.compile(r"bg-dark"))

    # 2. SVG renders safely via <img> (zero script execution) and can toggle to Source in Monaco
    pg.locator('#file-tree .tree-node[data-path="diagram.svg"]').click()
    expect(pg.locator("#media-viewer img")).to_be_visible()
    pg.wait_for_function("() => document.querySelector('#media-viewer img')?.naturalWidth === 40", timeout=4000)
    assert pg.evaluate("Boolean(window.__svg_xss)") is False
    expect(pg.locator("#btn-md-preview")).to_have_attribute("aria-label", "Source")
    pg.locator("#btn-md-preview").click()
    expect(pg.locator("#monaco-host")).to_be_visible()
    expect(pg.locator("#media-viewer")).not_to_be_visible()

    # 3. PDF opens in PDF Viewer iframe with Open in Tab & Download controls
    pg.locator('#file-tree .tree-node[data-path="report.pdf"]').click()
    expect(pg.locator("#media-viewer")).to_be_visible()
    pdf_frame = pg.locator("#media-viewer iframe.pdf-frame")
    expect(pdf_frame).to_be_visible()
    pdf_src = pdf_frame.get_attribute("src") or ""
    assert "/file/raw?path=report.pdf" in pdf_src
    expect(pg.locator('#media-viewer a:has-text("Open in Tab")')).to_be_visible()
    expect(pg.locator('#media-viewer a:has-text("Download")')).to_be_visible()

    # 4. Split Editor can display an image in Pane 2 alongside PDF in Pane 1
    pg.locator('#tab-bar .tab[data-path="preview.png"]').click(button="right")
    pg.locator('#tab-context-menu [data-tab-act="split"]').click()
    expect(pg.locator("#editor-pane-2")).to_be_visible()
    expect(pg.locator("#media-viewer-2 img")).to_be_visible()
    ctx.close()


def test_architect_sketchpad_and_send_path_to_terminal(browser: Browser, live_daemon: str) -> None:
    """Verify universal Send Path to Terminal button, Architect Sketchpad (Box/Tube/Oval/Pen + PNG/JSON save), and Image Annotator."""
    import base64
    import json

    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    state = pg.evaluate("window.__cockpitDebug.getAppState()")
    ws_root = Path(state["workspaces"][0]["root_path"])

    # 1. Universal Send Path to Terminal action inside unified ⋯ overflow menu
    pg.locator("#tab-btn-files").click()
    pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(pg.locator('#tab-bar .tab.active[data-path="file_a.txt"]')).to_be_visible()
    pg.wait_for_function("() => window.__cockpitDebug.getActiveFileTerminalRef() === 'file_a.txt'", timeout=4000)
    pg.locator("#btn-tab-more").click()
    expect(pg.locator('#tab-context-menu [data-tab-act="send-term"]')).to_be_visible()
    pg.locator('#tab-context-menu [data-tab-act="send-term"]').click()

    # 2. Create a new Architecture Sketch via +🎨 button
    pg.locator("#btn-new-sketch").click()
    expect(pg.locator("#sketch-viewer")).to_be_visible()
    sketch_rel = pg.evaluate("window.__cockpitDebug.getOpenFileState().path")
    assert sketch_rel.endswith(".sketch.json")
    expected_png_rel = sketch_rel.replace(".sketch.json", ".png")
    assert pg.evaluate("window.__cockpitDebug.getActiveFileTerminalRef()") == expected_png_rel

    canvas_box = pg.locator("#sketch-viewer canvas.sketch-canvas").bounding_box()
    assert canvas_box is not None
    cx, cy = canvas_box["x"] + 80, canvas_box["y"] + 80

    # Draw Box, Tube, Oval, and Free Draw stroke
    for idx, tool in enumerate(("box", "tube", "oval", "pen")):
        pg.locator(f'#sketch-viewer button[data-sketch-tool="{tool}"]').click()
        ox = cx + idx * 95
        pg.mouse.move(ox, cy)
        pg.mouse.down()
        pg.mouse.move(ox + 60, cy + 50, steps=4)
        pg.mouse.up()

    assert pg.evaluate("window.__cockpitDebug.getSketchElementsCount()") == 4

    # Regression (H1 & H2): Text tool stays focused on click, accepts Backspace without deleting shapes
    pg.locator('#sketch-viewer button[data-sketch-tool="text"]').click()
    pg.mouse.click(cx + 20, cy + 120)
    txt_inp = pg.locator("#sketch-viewer input.sketch-text-input")
    expect(txt_inp).to_be_visible()
    pg.keyboard.type("APIx")
    pg.keyboard.press("Backspace")
    pg.keyboard.press("Enter")
    assert pg.evaluate("window.__cockpitDebug.getSketchElementsCount()") == 5

    # 3. Save writes both .sketch.json (5 elements) and valid PNG sidecar on disk
    pg.locator('#sketch-viewer button[data-sketch-save="1"]').click()
    pg.wait_for_function(
        "() => document.querySelector('#sketch-viewer button[data-sketch-save=\"1\"]')?.textContent?.includes('Saved')",
        timeout=4000,
    )
    saved_json = json.loads((ws_root / sketch_rel).read_text())
    assert len(saved_json["elements"]) == 5
    saved_png = (ws_root / expected_png_rel).read_bytes()
    assert saved_png.startswith(b"\x89PNG\r\n\x1a\n")

    # 4. Image Annotator: open a PNG, click ✏️ Annotate, draw, and save -annotated.png
    png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    (ws_root / "ui-shot.png").write_bytes(base64.b64decode(png_b64))
    pg.locator('#pane-files button[title="Refresh"]').click()
    pg.locator('#file-tree .tree-node[data-path="ui-shot.png"]').click()
    expect(pg.locator('#media-viewer button:has-text("Annotate")')).to_be_visible()
    pg.locator('#media-viewer button:has-text("Annotate")').click()
    expect(pg.locator("#sketch-viewer")).to_be_visible()
    pg.mouse.move(cx, cy)
    pg.mouse.down()
    pg.mouse.move(cx + 40, cy + 40, steps=3)
    pg.mouse.up()
    pg.locator('#sketch-viewer button[data-sketch-save="1"]').click()
    pg.wait_for_function(
        "() => document.querySelector('#sketch-viewer button[data-sketch-save=\"1\"]')?.textContent?.includes('Saved')",
        timeout=4000,
    )
    annotated_png = (ws_root / "ui-shot-annotated.png").read_bytes()
    assert annotated_png.startswith(b"\x89PNG\r\n\x1a\n")
    ctx.close()


def test_file_management_quick_open_filter_duplicate_reveal_and_dnd(browser: Browser, live_daemon: str) -> None:
    """Verify Ctrl+P Quick Open, workspace-wide filter, Reveal Active File, Duplicate, and Drag-and-Drop move."""
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    state = pg.evaluate("window.__cockpitDebug.getAppState()")
    ws_root = Path(state["workspaces"][0]["root_path"])
    deep_dir = ws_root / "deep-folder" / "inner"
    deep_dir.mkdir(parents=True, exist_ok=True)
    (deep_dir / "hidden_gem.md").write_text("# Hidden Gem\n")
    (ws_root / "move_me.txt").write_text("move me\n")

    pg.locator("#tab-btn-files").click()
    pg.locator('#pane-files button[title="Collapse all"]').click()
    pg.locator('#pane-files button[title="Refresh"]').click()

    # 1. Ctrl+P Quick Open finds and opens file inside collapsed directory
    pg.locator("#pane-editor").click()
    pg.keyboard.press("Control+p")
    expect(pg.locator("#quick-open-modal")).to_be_visible()
    pg.fill("#quick-open-input", "hidden_gem")
    expect(pg.locator('#quick-open-list .quick-open-item[data-path="deep-folder/inner/hidden_gem.md"]')).to_be_visible()
    pg.keyboard.press("Enter")
    expect(pg.locator("#quick-open-modal")).not_to_be_visible()
    expect(pg.locator('#tab-bar .tab[data-path="deep-folder/inner/hidden_gem.md"]')).to_be_visible()

    # 2. Reveal Active File (◎) expands parent folders and shows the file in tree
    pg.locator("#btn-reveal-active-file").click()
    expect(pg.locator('#file-tree .tree-node[data-path="deep-folder/inner/hidden_gem.md"]')).to_be_visible()

    # 3. Duplicate via right-click context menu
    pg.locator('#file-tree .tree-node[data-path="deep-folder/inner/hidden_gem.md"]').click(button="right")
    pg.locator('#fs-context-menu [data-fs-act="duplicate"]').click()
    expect(pg.locator('#tab-bar .tab[data-path="deep-folder/inner/hidden_gem copy.md"]')).to_be_visible()

    # 4. Workspace-wide #file-filter finds files even when folders are collapsed
    pg.locator('#pane-files button[title="Collapse all"]').click()
    pg.fill("#file-filter", "hidden_gem")
    expect(pg.locator('#file-tree .tree-node[data-path="deep-folder/inner/hidden_gem.md"]')).to_be_visible()
    pg.fill("#file-filter", "")

    # 5. Drag-and-Drop move: drag move_me.txt into deep-folder
    src_node = pg.locator('#file-tree .tree-node[data-path="move_me.txt"]')
    dst_folder = pg.locator('#file-tree .tree-node[data-path="deep-folder"]')
    expect(src_node).to_be_visible()
    src_node.drag_to(dst_folder)
    expect(pg.locator('#file-tree .tree-node[data-path="move_me.txt"]')).to_have_count(0)
    assert (ws_root / "deep-folder" / "move_me.txt").is_file()
    ctx.close()


def test_browsing_contexts_and_web_tabs_lifecycle(browser: Browser, live_daemon: str) -> None:
    """Verify BrowsingContext creation/persistence and TabKind::Web tabs in the editor stage."""
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    # 1. Open +🌐 Web Tab modal -> default "Personal" context is pre-seeded
    pg.locator("#btn-new-web-tab").click()
    expect(pg.locator("#web-tab-modal")).to_be_visible()
    expect(pg.locator("#web-tab-bctx-select")).to_contain_text("Personal")

    # 2. Create a new "Work" Browsing Context (purple badge)
    pg.fill("#web-bctx-new-name", "Work")
    pg.select_option("#web-bctx-new-color", "#a371f7")
    pg.locator("#btn-create-bctx").click()
    expect(pg.locator("#web-tab-bctx-select")).to_have_value("work")

    # 3. Reject non-http(s) URLs (e.g. file://)
    pg.fill("#web-tab-url", "file:///etc/passwd")
    pg.locator("#btn-submit-web-tab").click()
    expect(pg.locator("#web-tab-modal-err")).to_be_visible()

    # 4. Open a valid Web Tab bound to the "Work" Browsing Context (served from a local ephemeral page)
    import http.server
    import threading

    import urllib.parse

    echoed_values: list[str] = []

    class _DemoHandler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path == "/clicked":
                body = (
                    b"<!doctype html><html><head><title>Clicked OK</title></head>"
                    b"<body style='margin:0;background:#238636;color:#fff'>"
                    b"<input id='box' value='abXcd' style='width:100vw;height:100vh;font-size:32px;border:0;padding:24px;box-sizing:border-box' "
                    b"oninput='document.title=\"VAL:\"+this.value;fetch(\"/echo?v=\"+encodeURIComponent(this.value))'/>"
                    b"</body></html>"
                )
            elif self.path.startswith("/echo"):
                qs = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
                if "v" in qs:
                    echoed_values.append(qs["v"][0])
                body = b"ok"
            else:
                body = (
                    b"<!doctype html><html><head><title>Demo Home</title></head>"
                    b"<body style='margin:0;background:#1f6feb;color:#fff'>"
                    b"<a id='go' href='/clicked' style='display:block;width:100vw;height:100vh;color:#fff;font:32px sans-serif'>Cockpit CDP Live</a>"
                    b"</body></html>"
                )
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: object) -> None:
            return

    demo_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _DemoHandler)
    demo_port = demo_srv.server_address[1]
    demo_thread = threading.Thread(target=demo_srv.serve_forever, daemon=True)
    demo_thread.start()
    try:
        demo_url = f"http://127.0.0.1:{demo_port}/slides"
        pg.fill("#web-tab-url", demo_url)
        pg.fill("#web-tab-title", "Q4 Slides")
        pg.locator("#btn-submit-web-tab").click()
        expect(pg.locator("#web-tab-modal")).not_to_be_visible()

        web_tab = pg.locator('#tab-bar .tab.active[data-bctx="work"]')
        expect(web_tab).to_be_visible()
        expect(web_tab).to_contain_text("Q4 Slides")
        expect(pg.locator("#web-tab-viewer")).to_be_visible()
        expect(pg.locator("#web-tab-canvas")).to_be_visible()
        expect(pg.locator("#web-tab-url-bar")).to_have_value(demo_url)
        expect(pg.locator("#btn-web-bctx-pill")).to_contain_text("Work")

        # Clickable Browsing Context pill reveals Native Chrome action on localhost
        pg.locator("#btn-web-bctx-pill").click()
        expect(pg.locator("#btn-web-open-chrome")).to_be_visible()
        pg.locator("#btn-web-bctx-pill").click()

        # When host Chrome/Chromium is installed, verify live CDP frames, real click navigation,
        # and keyboard typing + Backspace/Delete editing via hidden textarea input bridge.
        if any(Path(p).is_file() for p in ("/usr/bin/google-chrome-stable", "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser")):
            expect(pg.locator("#web-tab-overlay")).to_be_hidden(timeout=12000)
            canvas = pg.locator("#web-tab-canvas")
            box = canvas.bounding_box()
            assert box is not None and box["width"] > 100 and box["height"] > 100
            # Real click on the full-viewport <a id="go" href="/clicked"> link
            pg.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
            clicked_url = f"http://127.0.0.1:{demo_port}/clicked"
            expect(pg.locator("#web-tab-url-bar")).to_have_value(clicked_url, timeout=8000)
            expect(pg.locator("#pane1-title")).to_have_text("Clicked OK", timeout=8000)

            # Click into <input id="box" value="abXcd">, select-all, type "hi@éX", Backspace -> "hi@é",
            # Home -> Delete -> "i@é", then Enter to trigger navigation/title sync check via oninput!
            pg.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
            pg.wait_for_timeout(200)
            pg.keyboard.press("Control+a")
            pg.keyboard.insert_text("hi@éX")
            pg.keyboard.press("Backspace")
            pg.keyboard.press("Home")
            pg.keyboard.press("Delete")
            # Wait up to 3s for remote Chrome to echo the exact edited string "i@é"
            for _ in range(30):
                if "i@é" in echoed_values:
                    break
                pg.wait_for_timeout(100)
            assert "i@é" in echoed_values, f"Expected edited value 'i@é' in {echoed_values}"
            expect(pg.locator('#web-tab-viewer button[title="Back"]')).to_be_enabled(timeout=5000)

        # 5. Reload page -> Web Tab and BrowsingContext persist cleanly
        pg.reload(wait_until="networkidle")
        expect(pg.locator('#tab-bar .tab.active[data-bctx="work"]')).to_be_visible()
        expect(pg.locator("#web-tab-viewer")).to_be_visible()

        # 6. Switch to a File tab and back to Web Tab, then close Web Tab and verify Escape closes modal
        pg.locator("#tab-btn-files").click()
        pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
        expect(pg.locator("#web-tab-viewer")).not_to_be_visible()
        expect(pg.locator("#monaco-host")).to_be_visible()
        pg.locator('#tab-bar .tab[data-bctx="work"]').click()
        expect(pg.locator("#web-tab-viewer")).to_be_visible()
        pg.locator('#tab-bar .tab[data-bctx="work"] .tab-close').click()
        expect(pg.locator('#tab-bar .tab[data-bctx="work"]')).to_have_count(0)
        pg.locator("#btn-new-web-tab").click()
        expect(pg.locator("#web-tab-modal")).to_be_visible()
        pg.keyboard.press("Escape")
        expect(pg.locator("#web-tab-modal")).not_to_be_visible()
    finally:
        demo_srv.shutdown()
        demo_srv.server_close()
    ctx.close()


def test_ambient_navigation_context_isolated_per_workspace(browser: Browser, live_daemon: str, tmp_path: Path) -> None:
    """Verify each workspace auto-seeds an isolated Default NavigationContext and supports a default BrowsingContext."""
    ws2_dir = tmp_path / "ws_isolated_2"
    ws2_dir.mkdir(exist_ok=True)
    (ws2_dir / "ws2_only.txt").write_text("workspace 2 file\n")

    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    pg = ctx.new_page()
    pg.goto(live_daemon, wait_until="networkidle")

    # Register a second workspace via API
    state = pg.evaluate("window.__cockpitDebug.getAppState()")
    ws1_name = state["workspaces"][0]["name"]
    pg.evaluate(
        """async (p) => {
            const r = await fetch('/api/v1/workspaces', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ name: 'IsolatedWS2', root_path: p })
            });
            return r.json();
        }""",
        str(ws2_dir),
    )
    pg.reload(wait_until="networkidle")

    # Open file_a.txt in Workspace 1's Default NavigationContext
    pg.locator("#tab-btn-files").click()
    pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(pg.locator('#tab-bar .tab', has_text="file_a.txt")).to_be_visible()

    # Switch to Workspace 2 -> its Default NavigationContext must NOT show file_a.txt
    pg.locator("#ws-picker-btn").click()
    pg.locator('#ws-dropdown .ws-opt', has_text="IsolatedWS2").click()
    expect(pg.locator('#tab-bar .tab', has_text="file_a.txt")).to_have_count(0)

    # Open ws2_only.txt in Workspace 2 -> switch back to WS1 -> WS1 still has file_a.txt only
    pg.locator('#file-tree .tree-node[data-path="ws2_only.txt"]').click()
    expect(pg.locator('#tab-bar .tab', has_text="ws2_only.txt")).to_be_visible()
    pg.locator("#ws-picker-btn").click()
    pg.locator('#ws-dropdown .ws-opt', has_text=ws1_name).click()
    expect(pg.locator('#tab-bar .tab', has_text="file_a.txt")).to_be_visible()
    expect(pg.locator('#tab-bar .tab', has_text="ws2_only.txt")).to_have_count(0)

    # Verify Workspace Default BrowsingContext checkbox in #web-tab-modal
    pg.locator("#btn-new-web-tab").click()
    pg.fill("#web-bctx-new-name", "WorkDefault")
    pg.locator("#btn-create-bctx").click()
    expect(pg.locator("#web-tab-bctx-select")).to_have_value("workdefault")
    pg.locator("#chk-web-tab-ws-default").check()
    pg.fill("#web-tab-url", "https://example.com")
    pg.locator("#btn-submit-web-tab").click()
    expect(pg.locator("#web-tab-modal")).not_to_be_visible()
    pg.locator("#btn-new-web-tab").click()
    expect(pg.locator("#web-tab-bctx-select")).to_have_value("workdefault")
    expect(pg.locator("#chk-web-tab-ws-default")).to_be_checked()
    expect(pg.locator("#chk-web-tab-ws-default")).to_be_disabled()
    pg.keyboard.press("Escape")

    # Verify changing default BrowsingContext via Workspaces sidebar card
    pg.locator("#tab-btn-workspaces").click()
    ws_bctx_sel = pg.locator("#all-workspaces-list .ws-card.active .ws-default-bctx-select")
    expect(ws_bctx_sel).to_have_value("workdefault")
    ws_bctx_sel.select_option("personal")
    expect(ws_bctx_sel).to_have_value("personal")

    ctx.close()
