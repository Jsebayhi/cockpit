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


def test_file_tab_refocus_bug_regression(ensure_demo_workspace: str, page: Page) -> None:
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


def test_version_badge_and_sandboxed_markdown_xss_protection(ensure_demo_workspace: str, make_context, live_daemon: str) -> None:
    """Verify running Cockpit version is displayed and Markdown Preview sandboxes XSS payloads."""
    _, pg = make_context(viewport={"width": 1440, "height": 900}, allow_console_errors=True)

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
            "content": '# Safe Heading\n\n[Open Local File](file_a.txt)\n\n![Embedded Pic](md-pic.png)\n\n<script>window.top.__xss_pwned=2</script><img src=x onerror="window.top.__xss_pwned=3">',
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

    # Clicking a local relative link inside Markdown preview opens the file in a new editor tab
    pg.frame_locator("#md-preview").locator('a[href="file_a.txt"]').click()
    expect(pg.locator('#tab-bar .tab[data-path="file_a.txt"]')).to_be_visible()
    expect(pg.locator('#tab-bar .tab[data-path="xss-test.md"]')).to_be_visible()
    pg.wait_for_function("() => window.__cockpitDebug.getOpenFileState()?.path === 'file_a.txt'")

def test_live_cross_device_file_sync(ensure_demo_workspace: str, make_context, live_daemon: str) -> None:
    """Verify editing a file from a phone immediately syncs to an open laptop tab (clean auto-reload + dirty conflict banner)."""
    _, laptop_pg = make_context(viewport={"width": 1440, "height": 900}, allow_console_errors=True)
    _, phone_pg = make_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True, allow_console_errors=True)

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


def test_desktop_layout_resizers_split_markdown_sync_and_tab_actions(ensure_demo_workspace: str, make_context, live_daemon: str) -> None:
    """Verify relocated + New Session, persistent panel resizers, split Markdown scroll-sync, and Close Tabs to Right."""
    ctx, pg = make_context(viewport={"width": 1440, "height": 900})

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

def test_keyboard_shortcuts_toggle_override_and_customization(ensure_demo_workspace: str, make_context) -> None:
    """Verify Cockpit shortcut ON/OFF toggle (button + chord), browser pass-through when OFF, and custom rebinding."""
    ctx, pg = make_context(viewport={"width": 1440, "height": 900})

    # Ensure a live session is active so #xterm-container is visible (not covered by #term-empty)
    pg.locator("#btn-new-session").click()
    pg.fill("#sess-name", "kbd-sess")
    pg.fill("#sess-cmd", "bash --norc")
    pg.locator("#btn-submit-session").click()
    expect(pg.locator("#term-empty")).to_be_hidden()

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

def test_image_svg_and_pdf_viewer_with_zoom_and_split(ensure_demo_workspace: str, make_context) -> None:
    """Verify PNG image display (dimensions, zoom, fit, bg), safe SVG preview/source toggle, PDF viewer, and split pane."""
    import base64

    ctx, pg = make_context(viewport={"width": 1440, "height": 900})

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

def test_architect_sketchpad_and_send_path_to_terminal(ensure_demo_workspace: str, make_context, live_daemon: str) -> None:
    """Verify universal Send Path to Terminal button, Architect Sketchpad (Box/Tube/Oval/Pen + PNG/JSON save), and Image Annotator."""
    import base64
    import json

    ctx, pg = make_context(viewport={"width": 1440, "height": 900})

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


def test_word_wrap_menu_ctrl_page_session_switch_and_lan_password(
    ensure_demo_workspace: str, page: Page
) -> None:
    """Verify Word Wrap overflow toggle, Ctrl+PageUp/Down session switching, and 3-word LAN password UI."""
    # 1. Word Wrap menu toggle persists localStorage and updates label
    page.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
    expect(page.locator("#btn-tab-more")).to_be_visible()
    page.locator("#btn-tab-more").click()
    expect(page.locator("#tab-ctx-word-wrap-label")).to_have_text("↩ Word Wrap: Off")
    page.locator('#tab-context-menu [data-tab-act="word-wrap"]').click()
    assert page.evaluate("() => localStorage.getItem('cockpit_word_wrap')") == "1"
    page.locator("#btn-tab-more").click()
    expect(page.locator("#tab-ctx-word-wrap-label")).to_have_text("↩ Word Wrap: On ✓")
    page.keyboard.press("Escape")

    # 2. Ctrl+PageDown / Ctrl+PageUp switch sessions even when terminal pane is focused
    page.evaluate(
        """async (wsId) => {
            const st = await (await fetch('/api/v1/state')).json();
            const nav = (st.navigation_contexts || []).find(n => n.workspace_id === wsId);
            for (const name of ['qs-1', 'qs-2']) {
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
                if (!resp.ok) throw new Error('create session failed: ' + resp.status);
            }
            const { refreshState } = await import('/static/js/api.js');
            await refreshState();
        }""",
        ensure_demo_workspace,
    )
    page.wait_for_function(
        "() => document.querySelectorAll('#session-bar-pills .session-pill').length >= 2",
        timeout=8000,
    )
    page.locator('#session-bar-pills .session-pill:has-text("qs-1")').click()
    expect(page.locator("#active-session-label")).to_have_text("qs-1")
    page.locator("#pane-terminal").click()
    page.keyboard.press("Control+PageDown")
    expect(page.locator("#active-session-label")).to_have_text("qs-2")
    page.keyboard.press("Control+PageUp")
    expect(page.locator("#active-session-label")).to_have_text("qs-1")

    # 3. LAN password setup & write-only steady-state popover (no plaintext exposed)
    page.evaluate(
        """async () => {
            const { renderLanPopover } = await import('/static/js/modals.js');
            renderLanPopover({
                lan_enabled: false,
                lan_url: null,
                gateway_mac: null,
                lan_password_set: false,
                can_manage: true,
            });
        }"""
    )
    expect(page.locator("#net-lan-setup-wrap")).to_be_attached()
    assert page.evaluate("() => document.getElementById('net-lan-setup-wrap').style.display") == "flex"

    page.evaluate(
        """async () => {
            const { renderLanPopover } = await import('/static/js/modals.js');
            renderLanPopover({
                lan_enabled: true,
                lan_url: 'https://192.168.1.21:7443',
                gateway_mac: 'aa:bb:cc:dd:ee:ff',
                lan_password_set: true,
                can_manage: true,
            });
        }"""
    )
    expect(page.locator("#net-lan-pw-badge")).to_have_text("Password: Set")
    assert page.evaluate("() => document.getElementById('net-lan-setup-wrap').style.display") == "none"
