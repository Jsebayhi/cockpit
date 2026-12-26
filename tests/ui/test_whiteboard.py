"""Playwright E2E tests for the Per-Session Versioned Whiteboard."""

from __future__ import annotations

import json
import re
import urllib.request

from playwright.sync_api import Browser, Page, expect


def _api_req(base_url: str, path: str, method: str = "GET", payload: dict | None = None) -> tuple[int, dict]:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(
        f"{base_url}{path}",
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=10) as resp:
        raw = resp.read().decode("utf-8")
        return resp.status, (json.loads(raw) if raw else {})


def _draw_stroke(page: Page, dx: int = 80, dy: int = 40) -> None:
    canvas = page.locator("#wb-canvas-host canvas")
    expect(canvas).to_be_visible()
    box = canvas.bounding_box()
    assert box is not None
    x0 = box["x"] + box["width"] * 0.3
    y0 = box["y"] + box["height"] * 0.3
    page.mouse.move(x0, y0)
    page.mouse.down()
    page.mouse.move(x0 + dx, y0 + dy, steps=4)
    page.mouse.up()


def test_whiteboard_versioning_repaste_branch_and_profile_toggle(
    ensure_demo_workspace: str, live_daemon: str, page: Page
) -> None:
    """Verify per-session Whiteboard v1 -> Clear -> v2 -> Re-paste v1 -> Edit from v1 -> v3 -> toggle off."""
    # Launch a session with supports_image_paste=true (using cat as a harmless interactive process)
    status, created = _api_req(
        live_daemon,
        "/api/v1/sessions",
        method="POST",
        payload={
            "workspace_id": ensure_demo_workspace,
            "name": "wb-e2e-sess",
            "command": "cat",
            "supports_image_paste": True,
        },
    )
    assert status == 201
    sess_id = created["session_id"]

    page.reload()
    expect(page.locator("#btn-whiteboard")).to_be_visible()

    # 1. Open Whiteboard, verify it docks inside #pane-editor (not covering #pane-terminal), draw, Validate & Paste -> v1
    page.locator("#btn-whiteboard").click()
    expect(page.locator("#wb-overlay")).to_be_visible()
    wb_box = page.locator("#wb-overlay").bounding_box()
    term_box = page.locator("#pane-terminal").bounding_box()
    assert wb_box is not None and term_box is not None
    assert wb_box["x"] + wb_box["width"] <= term_box["x"] + 2
    _draw_stroke(page, 90, 50)
    page.locator("#wb-btn-validate").click()
    expect(page.locator("#wb-overlay")).to_be_hidden()
    expect(page.locator("#wb-btn-badge")).to_have_text("v1")

    # 2. Re-open, Clear, draw, Validate & Paste -> v2
    page.locator("#btn-whiteboard").click()
    expect(page.locator("#wb-overlay")).to_be_visible()
    page.locator("#wb-btn-clear").click()
    _draw_stroke(page, 120, 30)
    page.locator("#wb-btn-validate").click()
    expect(page.locator("#wb-overlay")).to_be_hidden()
    expect(page.locator("#wb-btn-badge")).to_have_text("v2")

    # 3. Inspect v1 and Re-paste v1 (must NOT mint v3)
    page.locator("#btn-whiteboard").click()
    page.locator("#wb-hist-toggle").click()
    expect(page.locator('#wb-history-list [data-wb-version="1"]')).to_be_visible()
    page.locator('#wb-history-list [data-wb-version="1"]').click()
    expect(page.locator("#wb-inspect-bar")).to_be_visible()
    page.locator('[data-action="wb-repaste"]').click()
    expect(page.locator("#wb-overlay")).to_be_hidden()
    expect(page.locator("#wb-btn-badge")).to_have_text("v2")

    # 4. Edit from v1 -> draw -> Validate -> v3
    page.locator("#btn-whiteboard").click()
    page.locator("#wb-hist-toggle").click()
    page.locator('#wb-history-list [data-wb-version="1"]').click()
    page.locator('[data-action="wb-edit-from-inspected"]').click()
    expect(page.locator("#wb-inspect-bar")).to_be_hidden()
    _draw_stroke(page, 50, 80)
    page.locator("#wb-btn-validate").click()
    expect(page.locator("#wb-overlay")).to_be_hidden()
    expect(page.locator("#wb-btn-badge")).to_have_text("v3")

    # 5. Disable supports_image_paste -> Board button hidden
    st_patch, _ = _api_req(
        live_daemon,
        f"/api/v1/sessions/{sess_id}/image-paste",
        method="PATCH",
        payload={"supports_image_paste": False},
    )
    assert st_patch == 204
    page.reload()
    expect(page.locator("#btn-whiteboard")).to_be_hidden()


def test_whiteboard_mobile_opens_from_terminal_and_returns_on_paste(
    ensure_demo_workspace: str, live_daemon: str, browser: Browser
) -> None:
    """Verify on 390x844 phone that tapping 🎨 on Terminal opens Whiteboard immediately and ✓ Paste returns to Terminal."""
    status, _ = _api_req(
        live_daemon,
        "/api/v1/sessions",
        method="POST",
        payload={
            "workspace_id": ensure_demo_workspace,
            "name": "wb-mob-sess",
            "command": "cat",
            "supports_image_paste": True,
        },
    )
    assert status == 201

    context = browser.new_context(viewport={"width": 390, "height": 844}, has_touch=True)
    try:
        mob_page = context.new_page()
        mob_page.goto(live_daemon, wait_until="domcontentloaded")
        expect(mob_page.locator("#pane-terminal")).to_have_class(re.compile(r"mobile-active"))
        expect(mob_page.locator("#btn-mob-draw")).to_be_visible()

        # Tap 🎨 Draw in Tier 1 -> Whiteboard must open immediately without switching to Editor
        mob_page.locator("#btn-mob-draw").click()
        expect(mob_page.locator("#wb-overlay")).to_be_visible()
        canvas_box = mob_page.locator("#wb-canvas-host canvas").bounding_box()
        assert canvas_box is not None
        assert canvas_box["width"] > 200 and canvas_box["height"] > 200

        _draw_stroke(mob_page, 60, 40)
        mob_page.locator("#wb-btn-validate").click()
        expect(mob_page.locator("#wb-overlay")).to_be_hidden()
        expect(mob_page.locator("#pane-terminal")).to_be_visible()
        expect(mob_page.locator("#pane-terminal")).to_have_class(re.compile(r"mobile-active"))

        # Expand Tier 2 -> upload a 1x1 PNG photo via #wb-photo-input -> Whiteboard opens with photo & validates v2
        import base64

        tiny_png = base64.b64decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
        )
        mob_page.locator("#btn-mob-expand").dispatch_event("pointerdown")
        expect(mob_page.locator("#touch-bar-extra")).to_be_visible()
        expect(mob_page.locator("#btn-mob-photo")).to_be_visible()
        mob_page.locator("#wb-photo-input").set_input_files(
            {"name": "snap.png", "mimeType": "image/png", "buffer": tiny_png}
        )
        expect(mob_page.locator("#wb-overlay")).to_be_visible()
        mob_page.wait_for_timeout(300)
        mob_page.locator("#wb-btn-validate").click()
        expect(mob_page.locator("#wb-overlay")).to_be_hidden()
        expect(mob_page.locator("#pane-terminal")).to_have_class(re.compile(r"mobile-active"))
    finally:
        context.close()
