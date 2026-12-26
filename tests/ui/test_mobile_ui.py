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


def test_mobile_responsive_layout(ensure_demo_workspace: str, make_context, live_daemon: str) -> None:
    """Verify mobile viewport (390x844) shows bottom nav, touch bar, and zero console errors."""
    _, pg = make_context(viewport={"width": 390, "height": 844})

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
    expect(pg.locator("#sess-modal")).not_to_be_visible()
    expect(pg.locator("#pane-terminal")).to_be_visible()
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


def test_mobile_composer_keybar_and_scrollback_sheet(ensure_demo_workspace: str, make_context) -> None:
    """Verify mobile composer send, raw keybar toggle, and 60fps scrollback reader on a live tmux session."""
    _, pg = make_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True)

    # Create a live session via mobile Sessions sheet
    pg.locator("#mnav-sessions").click()
    pg.locator('#mob-sheet-hdr-action button', has_text="New Session").click()
    pg.fill("#sess-name", "mob-term-ops")
    pg.fill("#sess-cmd", "bash --norc")
    pg.locator("#btn-submit-session").click()
    expect(pg.locator("#pane-terminal")).to_be_visible()
    expect(pg.locator("#mob-status-dot")).to_have_class(re.compile(r"\bok\b"), timeout=5000)
    pg.wait_for_timeout(400)

    # Switch to Composer mode, send a command, and verify it runs in tmux
    pg.locator("#btn-mob-composer-mode").click()
    expect(pg.locator("#mob-composer-input")).to_be_visible()
    pg.fill("#mob-composer-input", "echo MOB_COMPOSER_OK")
    pg.locator("#btn-mob-send").click()

    # Toggle back to Raw keybar and tap Esc + sticky Alt
    pg.locator("#btn-mob-raw-mode").click()
    expect(pg.locator("#touch-bar")).to_be_visible()
    alt_btn = pg.locator("#btn-mob-alt")
    expect(alt_btn).to_be_visible()
    alt_btn.dispatch_event("pointerdown")
    expect(alt_btn).to_have_class("ctrl-armed")
    alt_btn.dispatch_event("pointerdown")
    expect(alt_btn).not_to_have_class("ctrl-armed")
    pg.locator('#touch-bar button', has_text="Esc").click()

    # Open 60fps Scrollback Reader and verify output arrived
    pg.locator("#mob-term-float-read").click()
    expect(pg.locator("#mob-reader-overlay")).to_be_visible()
    expect(pg.locator("#mob-reader-pre")).to_contain_text("MOB_COMPOSER_OK", timeout=5000)
    pg.locator("#mob-reader-overlay button", has_text="Live").click()
    expect(pg.locator("#mob-reader-overlay")).not_to_be_visible()


def test_mobile_reconnect_banner_and_notification_session_query(
    ensure_demo_workspace: str, live_daemon: str, make_context
) -> None:
    """Verify #conn-banner visibility on mobile and ?session=<id> notification deep-linking."""
    _, pg = make_context(viewport={"width": 390, "height": 844}, has_touch=True, is_mobile=True)

    # 1. Reconnect banner shows on warn/err and hides on ok
    pg.evaluate(
        """async () => {
            const { setStatus } = await import('/static/js/api.js');
            setStatus('err', 'VPN / host unreachable — retrying automatically…');
        }"""
    )
    expect(pg.locator("#conn-banner")).to_be_visible()
    expect(pg.locator("#conn-banner-text")).to_have_text("VPN / host unreachable — retrying automatically…")
    expect(pg.locator("#btn-conn-retry")).to_be_visible()

    pg.evaluate(
        """async () => {
            const { setStatus } = await import('/static/js/api.js');
            setStatus('ok', 'Connected');
        }"""
    )
    expect(pg.locator("#conn-banner")).not_to_be_visible()

    # 2. ?session=<id> selects the notification's target session on boot and strips query param
    sess_b_id = pg.evaluate(
        """async (wsId) => {
            const st = await (await fetch('/api/v1/state')).json();
            const nav = (st.navigation_contexts || []).find(n => n.workspace_id === wsId);
            for (const name of ['notif-a', 'notif-b']) {
                const resp = await fetch('/api/v1/sessions', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                        workspace_id: wsId,
                        navigation_context_id: nav.id,
                        name,
                        command: 'bash',
                        args: ['--norc']
                    })
                });
                const created = await resp.json();
                if (name === 'notif-b') return created.session_id || created.id;
            }
            return null;
        }""",
        ensure_demo_workspace,
    )
    assert sess_b_id

    _, pg2 = make_context(
        viewport={"width": 390, "height": 844},
        has_touch=True,
        is_mobile=True,
        goto=False,
    )
    pg2.goto(f"{live_daemon}/?session={sess_b_id}", wait_until="networkidle")
    expect(pg2.locator("#mob-ctx-label")).to_have_text("notif-b", timeout=5000)
    assert "session=" not in pg2.url


def test_mobile_editor_autosaves_on_session_switch(
    ensure_demo_workspace: str, live_daemon: str, make_context
) -> None:
    """Verify dirty phone edits autosave/flush when switching sessions and persist when switching back."""
    _, pg = make_context(viewport={"width": 390, "height": 844}, has_touch=True, is_mobile=True)

    # Create two sessions on mobile
    for sname in ("mob-save-a", "mob-save-b"):
        pg.locator("#mnav-sessions").click()
        pg.locator("#mob-sheet-hdr-action button", has_text="New Session").click()
        pg.fill("#sess-name", sname)
        pg.fill("#sess-cmd", "bash --norc")
        pg.locator("#btn-submit-session").click()
        expect(pg.locator("#sess-modal")).not_to_be_visible()

    # Switch to mob-save-a, open file_a.txt in Editor, and dirty it without tapping Save
    pg.locator("#mnav-sessions").click()
    pg.locator("#mob-sheet-body .mob-sheet-row", has_text="mob-save-a").click()
    pg.locator("#mnav-files").click()
    pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(pg.locator("#pane-editor")).to_be_visible()
    pg.wait_for_function("() => Boolean(window.__cockpitDebug.getOpenFileState()?.path === 'file_a.txt')")

    edited_text = "Autosaved mobile edit across session switch\n"
    pg.evaluate(
        "(txt) => monaco.editor.getModels()[0].setValue(txt)",
        edited_text,
    )

    # Immediately switch to mob-save-b without clicking Save
    pg.locator("#mnav-sessions").click()
    pg.locator("#mob-sheet-body .mob-sheet-row", has_text="mob-save-b").click()

    # Verify disk file persisted immediately on session switch
    pg.wait_for_function(
        """async ({ wsId, expected }) => {
            const res = await fetch(`/api/v1/workspaces/${wsId}/file?path=file_a.txt`, { cache: 'no-store' });
            const data = await res.json();
            return data.content === expected;
        }""",
        arg={"wsId": ensure_demo_workspace, "expected": edited_text},
        timeout=5000,
    )

    # Switch back to mob-save-a and open Editor -> edited content is intact
    pg.locator("#mnav-sessions").click()
    pg.locator("#mob-sheet-body .mob-sheet-row", has_text="mob-save-a").click()
    pg.locator("#mnav-editor").click()
    expect(pg.locator("#pane-editor")).to_be_visible()
    pg.wait_for_function(
        "(expected) => monaco.editor.getModels()[0]?.getValue() === expected",
        arg=edited_text,
        timeout=5000,
    )
