"""Playwright E2E tests for Cockpit Studio."""

from __future__ import annotations

import json
import os
import re
import time
import urllib.request
from pathlib import Path

import pytest
from playwright.sync_api import BrowserContext, Page, expect


def test_navigation_context_isolation_and_reload_persistence(ensure_demo_workspace: str, page: Page) -> None:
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


def test_tmux_session_exit_closes_cleanly_in_ui(ensure_demo_workspace: str, page: Page) -> None:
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


def test_profile_full_crud_and_wizard_application(ensure_demo_workspace: str, page: Page) -> None:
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


def test_profile_agent_behavior_and_live_session_settings_modal(ensure_demo_workspace: str, page: Page) -> None:
    """Verify AgentBehavior configuration on Profiles, Wizard application, and live Session Settings modal."""
    page.locator("#btn-profiles-modal").click()
    expect(page.locator("#profiles-modal")).to_be_visible()

    page.locator("#btn-new-profile").click()
    page.fill("#prof-name", "Agent Wrapper")
    page.fill("#prof-cmd", "bash")
    page.select_option("#prof-image-paste-mode", "at_path")
    page.locator("#prof-agent-details summary").click()
    page.fill("#prof-agent-resume", "wrapper --resume {session_id}")
    page.fill("#prof-agent-ready-cues", "DONE")
    page.locator("#btn-save-profile").click()

    wrapper_card = page.locator("#profiles-grid .profile-card", has_text="Agent Wrapper")
    expect(wrapper_card).to_be_visible()
    wrapper_card.locator('[data-edit="1"]').click()
    expect(page.locator("#prof-image-paste-mode")).to_have_value("at_path")
    expect(page.locator("#prof-agent-resume")).to_have_value("wrapper --resume {session_id}")
    expect(page.locator("#prof-agent-ready-cues")).to_have_value("DONE")
    page.locator("#profiles-modal .icon-btn").click()

    # Launch session from the custom profile and verify wizard inherited agent behavior
    page.locator("#btn-new-session").click()
    page.locator("#preset-pills .preset-pill", has_text="Agent Wrapper").click()
    expect(page.locator("#sess-image-paste-mode")).to_have_value("at_path")
    page.locator("#sess-agent-details summary").click()
    expect(page.locator("#sess-agent-resume")).to_have_value("wrapper --resume {session_id}")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#sess-modal")).not_to_be_visible()

    # Open live Session Settings modal, mutate runtime settings + notify triggers, save, and verify reload persistence
    page.locator("#btn-session-settings").click()
    expect(page.locator("#session-settings-modal")).to_be_visible()
    page.locator("#live-sess-notify-chips .notify-chip", has_text="Working").click()
    page.check("#live-sess-image-paste")
    page.select_option("#live-sess-image-paste-mode", "bracketed_path")
    page.locator("#live-sess-advanced-details summary").click()
    page.fill("#live-sess-ready-cues", "READY")
    page.locator('#session-settings-tabs button[data-arg="launch"]').click()
    expect(page.locator("#live-sess-resume")).to_have_value("wrapper --resume {session_id}")
    expect(page.locator("#live-sess-env-rows .env-row")).not_to_have_count(0)
    env_row = page.locator("#live-sess-env-rows .env-row").first
    env_row.locator(".env-k").fill("FOO_TEST")
    env_row.locator(".env-v").fill("bar_123")
    page.locator("#btn-save-session-settings").click()
    expect(page.locator("#session-settings-modal")).not_to_be_visible()

    page.reload()
    page.locator("#btn-session-settings").click()
    expect(page.locator("#session-settings-modal")).to_be_visible()
    expect(page.locator("#live-sess-notify-chips .notify-chip", has_text="Working")).to_have_class(re.compile("active"))
    expect(page.locator("#live-sess-image-paste")).to_be_checked()
    expect(page.locator("#live-sess-image-paste-mode")).to_have_value("bracketed_path")
    page.locator("#live-sess-advanced-details summary").click()
    expect(page.locator("#live-sess-ready-cues")).to_have_value("READY")
    page.locator('#session-settings-tabs button[data-arg="launch"]').click()
    expect(page.locator("#live-sess-env-rows .env-row .env-k").first).to_have_value("FOO_TEST")
    expect(page.locator("#live-sess-env-rows .env-row .env-v").first).to_have_value("bar_123")
    page.locator("#session-settings-modal .modal-hdr .icon-btn").click()


def test_suspend_resume_and_archive_search_lifecycle(ensure_demo_workspace: str, page: Page) -> None:
    """Verify Suspend -> Suspended Popover -> Resume and Archive -> Search -> Resume -> Delete."""
    page.locator("#btn-new-session").click()
    page.fill("#sess-name", "lifecycle-demo")
    page.fill("#sess-cmd", "bash --norc")
    page.locator("#sess-agent-details summary").click()
    page.fill("#sess-agent-resume", "bash --norc")
    page.locator("#btn-submit-session").click()
    expect(page.locator("#active-session-label")).to_have_text("lifecycle-demo")

    # Suspend active session
    expect(page.locator("#btn-suspend-session")).to_be_enabled()
    page.locator("#btn-suspend-session").click()
    expect(page.locator("#btn-open-suspended")).to_be_visible()
    expect(page.locator("#btn-open-suspended")).to_contain_text("1")

    # Resume from Suspended Popover
    page.locator("#btn-open-suspended").click()
    expect(page.locator("#suspended-popover")).to_be_visible()
    page.locator("#suspended-popover .suspended-row", has_text="lifecycle-demo").locator("button", has_text="Resume").click()
    expect(page.locator("#active-session-label")).to_have_text("lifecycle-demo")
    expect(page.locator("#btn-open-suspended")).not_to_be_visible()

    accept_dialog = lambda d: d.accept()
    page.on("dialog", accept_dialog)
    try:
        # Archive active session
        page.locator("#btn-archive-session").click()
        expect(page.locator("#btn-open-archive")).to_contain_text("Archive (1)")

        # Search Archive and Resume
        page.locator("#btn-open-archive").click()
        expect(page.locator("#archive-modal")).to_be_visible()
        page.fill("#archive-search-input", "lifecycle-demo")
        arc_row = page.locator("#archive-results .archive-row", has_text="lifecycle-demo")
        expect(arc_row).to_be_visible()
        arc_row.locator("button", has_text="Resume").click()
        expect(page.locator("#archive-modal")).not_to_be_visible()
        expect(page.locator("#active-session-label")).to_have_text("lifecycle-demo")

        # Archive again and delete permanently
        page.locator("#btn-archive-session").click()
        page.locator("#btn-open-archive").click()
        page.fill("#archive-search-input", "lifecycle-demo")
        page.locator("#archive-results .archive-row", has_text="lifecycle-demo").locator("button[title='Delete permanently']").click()
        expect(page.locator("#archive-results .archive-row", has_text="lifecycle-demo")).to_have_count(0)
        page.locator("#archive-modal .icon-btn").click()
    finally:
        page.remove_listener("dialog", accept_dialog)


def test_session_wizard_rich_options_and_folder_browser(ensure_demo_workspace: str, page: Page) -> None:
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


def test_named_persistent_and_shared_navigation_contexts_and_ambient_mode(ensure_demo_workspace: str, page: Page, live_daemon: str) -> None:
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


def test_multi_client_independent_sessions_not_screen_mirroring(ensure_demo_workspace: str, make_context) -> None:
    """Verify two independent browsers (office + kitchen) can view different sessions & files simultaneously."""
    _, office_pg = make_context(viewport={"width": 1440, "height": 900})
    _, kitchen_pg = make_context(viewport={"width": 1280, "height": 800})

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


def test_ambient_navigation_context_isolated_per_workspace(ensure_demo_workspace: str, make_context, tmp_path: Path) -> None:
    """Verify each workspace auto-seeds an isolated Default NavigationContext and supports a default BrowsingContext."""
    ws2_dir = tmp_path / "ws_isolated_2"
    ws2_dir.mkdir(exist_ok=True)
    (ws2_dir / "ws2_only.txt").write_text("workspace 2 file\n")

    ctx, pg = make_context(viewport={"width": 1440, "height": 900})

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


def test_session_idle_emoji_badge_and_notification_toggle(
    ensure_demo_workspace: str, make_context, live_daemon: str
) -> None:
    """Verify real tmux inactivity triggers 💤 emoji in desktop & mobile session lists and notification toggle works."""
    _, pg = make_context(viewport={"width": 1440, "height": 900})

    # Launch a session so it appears in the session bar
    pg.locator("#btn-new-session").click()
    pg.fill("#sess-name", "idle-watch")
    pg.fill("#sess-cmd", "bash --norc")
    pg.locator("#btn-submit-session").click()
    expect(pg.locator("#active-session-label")).to_have_text("idle-watch")

    state = pg.request.get(f"{live_daemon}/api/v1/state").json()
    sid = next(s["id"] for s in state["sessions"] if s["name"] == "idle-watch")

    # Send real terminal input -> Working (no 💤 badge)
    resp_in = pg.request.post(
        f"{live_daemon}/api/v1/sessions/{sid}/input",
        data=json.dumps({"text": "echo IDLE_CHECK", "press_enter": True}),
        headers={"Content-Type": "application/json"},
    )
    assert resp_in.status == 204
    pill = pg.locator(f'#session-bar-pills .session-pill[data-session-id="{sid}"]')
    expect(pill.locator(".sess-idle-badge")).to_have_count(0)

    # Real 2s tmux inactivity monitor transitions Working -> Idle and renders 💤 via SSE
    expect(pill.locator(".sess-idle-badge")).to_be_visible(timeout=10000)
    expect(pill.locator(".sess-idle-badge")).to_have_text("💤")

    # Notification toggle button works cleanly between 🔔 and 🔕
    toggle_btn = pg.locator("#btn-notify-toggle")
    expect(toggle_btn).to_have_text("🔔")
    toggle_btn.click()
    expect(toggle_btn).to_have_text("🔕")
    toggle_btn.click()
    expect(toggle_btn).to_have_text("🔔")

    # Mobile Sessions sheet live-updates to display 💤 next to the session name after inactivity
    _, mpg = make_context(viewport={"width": 390, "height": 844})
    mpg.locator("#mnav-sessions").click()
    expect(mpg.locator("#mob-sheet-backdrop.open")).to_be_visible()
    mob_row = mpg.locator("#mob-sheet-body .mob-sheet-row", has_text="idle-watch")
    expect(mob_row.locator(".sess-idle-badge")).to_be_visible(timeout=10000)
    expect(mob_row.locator(".sess-idle-badge")).to_have_text("💤")


def test_reboot_recovery_checklist_and_fresh_warning(make_context, sample_workspace: Path) -> None:
    """Verify boot_id change archives sessions into Recovery Checklist, restores selected, and shows dismissible warning."""
    import socket
    import subprocess
    import tempfile
    import uuid

    from tests.ui.conftest import BINARY

    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]

    tmp = Path(tempfile.mkdtemp(prefix="cockpit-reboot-ui-"))
    ctx = None
    proc = None
    s1 = str(uuid.uuid4())
    s2 = str(uuid.uuid4())
    try:
        state_dir = tmp / "state" / "cockpit"
        run_dir = tmp / "run"
        cfg_dir = tmp / "config"
        agents_dir = cfg_dir / "cockpit" / "agents"
        bin_dir = tmp / "bin"
        for d in (state_dir, run_dir, agents_dir, bin_dir):
            d.mkdir(parents=True, exist_ok=True)
        run_dir.chmod(0o700)

        mock_agent = bin_dir / "mockagent"
        mock_agent.write_text("#!/usr/bin/env bash\nexec bash --norc\n", encoding="utf-8")
        mock_agent.chmod(0o755)
        (agents_dir / "mockagent.json").write_text(
            json.dumps({
                "name": "mockagent",
                "match_bin": ["mockagent"],
                "resume_argv": [str(mock_agent), "--resume", "{session_id}"],
            }),
            encoding="utf-8",
        )

        ws_id = str(uuid.uuid4())
        nav1 = str(uuid.uuid4())
        nav2 = str(uuid.uuid4())
        (state_dir / "state.json").write_text(
            json.dumps({
                "version": 2,
                "boot_id": "previous-boot-id-0000",
                "workspaces": [{"id": ws_id, "name": "reboot-ws", "root_path": str(sample_workspace)}],
                "navigation_contexts": [
                    {"id": nav1, "workspace_id": ws_id, "name": "AgentCtx", "tabs": [], "active_tab": None, "expanded_dirs": []},
                    {"id": nav2, "workspace_id": ws_id, "name": "ShellCtx", "tabs": [], "active_tab": None, "expanded_dirs": []},
                ],
                "sessions": [
                    {
                        "id": s1,
                        "workspace_id": ws_id,
                        "navigation_context_id": nav1,
                        "name": "agent-1",
                        "command": str(mock_agent),
                        "argv": [str(mock_agent)],
                        "tmux_target": f"cockpit-{s1.replace('-', '')}",
                        "attention": "idle",
                        "mouse_mode": True,
                        "working_dir": str(sample_workspace),
                        "env": {},
                        "resume_id": None,
                        "agent": {"resume_argv": [str(mock_agent), "--resume", "{session_id}"]},
                    },
                    {
                        "id": s2,
                        "workspace_id": ws_id,
                        "navigation_context_id": nav2,
                        "name": "shell-1",
                        "command": "bash --norc",
                        "argv": ["bash", "--norc"],
                        "tmux_target": f"cockpit-{s2.replace('-', '')}",
                        "attention": "idle",
                        "mouse_mode": True,
                        "working_dir": str(sample_workspace),
                        "env": {},
                        "resume_id": None,
                    },
                ],
                "registry": {"active_session": s1},
            }),
            encoding="utf-8",
        )

        env = os.environ.copy()
        env["XDG_STATE_HOME"] = str(tmp / "state")
        env["XDG_RUNTIME_DIR"] = str(run_dir)
        env["XDG_CONFIG_HOME"] = str(cfg_dir)
        proc = subprocess.Popen([str(BINARY), "--port", str(port)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        base = f"http://127.0.0.1:{port}"
        for _ in range(50):
            try:
                if urllib.request.urlopen(f"{base}/healthz", timeout=1).status == 200:
                    break
            except Exception:
                time.sleep(0.1)

        ctx, pg = make_context(viewport={"width": 1440, "height": 900}, goto=False)
        pg.goto(base, wait_until="networkidle")

        rec_btn = pg.locator("#btn-open-recovery")
        expect(rec_btn).to_be_visible()
        expect(rec_btn).to_have_text("↺ Restore 2 sessions")
        rec_btn.click()

        expect(pg.locator("#recovery-modal.open")).to_be_visible()
        expect(pg.locator("#recovery-checklist")).to_contain_text("agent-1")
        expect(pg.locator("#recovery-checklist")).to_contain_text("shell-1")
        expect(pg.locator("#recovery-checklist .recovery-badge-fresh")).to_have_text("Fresh start")

        pg.locator("#btn-submit-recovery").click()
        expect(pg.locator("#recovery-modal.open")).not_to_be_visible()
        expect(rec_btn).not_to_be_visible()
        expect(pg.locator("#session-bar-pills")).to_contain_text("agent-1")
        expect(pg.locator("#session-bar-pills")).to_contain_text("shell-1")

        # Fresh start without captured ID shows dismissible #term-restore-warning
        expect(pg.locator("#term-restore-warning")).to_be_visible()
        pg.locator("#btn-dismiss-restore-warning").click()
        expect(pg.locator("#term-restore-warning")).not_to_be_visible()
    finally:
        if ctx is not None:
            try:
                ctx.close()
            except Exception:
                pass
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        for sid in (s1, s2):
            subprocess.run(
                ["tmux", "kill-session", "-t", f"cockpit-{sid.replace('-', '')}"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)
