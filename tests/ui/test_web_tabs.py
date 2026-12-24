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


def test_browsing_contexts_and_web_tabs_lifecycle(ensure_demo_workspace: str, make_context) -> None:
    """Verify BrowsingContext creation/persistence and TabKind::Web tabs in the editor stage."""
    ctx, pg = make_context(viewport={"width": 1440, "height": 900}, allow_console_errors=True)

    # 1. Open +🌐 Web Tab modal -> default "Personal" context is pre-seeded
    pg.locator("#btn-new-web-tab").click()
    expect(pg.locator("#web-tab-modal")).to_be_visible()
    expect(pg.locator("#web-tab-bctx-select")).to_contain_text("Personal")

    # 2. Create a new unique "Work*" Browsing Context (purple badge)
    bctx_name = f"Work{int(time.time() * 1000) % 100000}"
    bctx_id = bctx_name.lower()
    pg.fill("#web-bctx-new-name", bctx_name)
    pg.select_option("#web-bctx-new-color", "#a371f7")
    pg.locator("#btn-create-bctx").click()
    expect(pg.locator("#web-tab-bctx-select")).to_have_value(bctx_id)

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

        web_tab = pg.locator(f'#tab-bar .tab.active[data-bctx="{bctx_id}"]')
        expect(web_tab).to_be_visible()
        expect(web_tab).to_contain_text("Q4 Slides")
        expect(pg.locator("#web-tab-viewer")).to_be_visible()
        expect(pg.locator("#web-tab-canvas")).to_be_visible()
        expect(pg.locator("#web-tab-url-bar")).to_have_value(demo_url)
        expect(pg.locator("#btn-web-bctx-pill")).to_contain_text(bctx_name)

        # Clickable Browsing Context pill reveals Native Chrome action on localhost
        pg.locator("#btn-web-bctx-pill").click()
        expect(pg.locator("#btn-web-open-chrome")).to_be_visible()
        pg.locator("#btn-web-bctx-pill").click()

        # When host Chrome/Chromium is installed, verify live CDP frames, real click navigation,
        # and keyboard typing + Backspace/Delete editing via hidden textarea input bridge.
        if any(Path(p).is_file() for p in ("/usr/bin/google-chrome-stable", "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser")):
            try:
                expect(pg.locator("#web-tab-overlay")).to_be_hidden(timeout=25000)
            except AssertionError as exc:
                overlay_txt = pg.locator("#web-tab-overlay").inner_text()
                raise AssertionError(f"web-tab-overlay still visible: {overlay_txt!r}") from exc
            pg.wait_for_timeout(300)
            canvas = pg.locator("#web-tab-canvas")
            box = canvas.bounding_box()
            assert box is not None and box["width"] > 100 and box["height"] > 100
            # Real click on the full-viewport <a id="go" href="/clicked"> link
            pg.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
            clicked_url = f"http://127.0.0.1:{demo_port}/clicked"
            expect(pg.locator("#web-tab-url-bar")).to_have_value(clicked_url, timeout=12000)
            expect(pg.locator("#pane1-title")).to_have_text("Clicked OK", timeout=12000)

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
        expect(pg.locator(f'#tab-bar .tab.active[data-bctx="{bctx_id}"]')).to_be_visible()
        expect(pg.locator("#web-tab-viewer")).to_be_visible()

        # 6. Switch to a File tab and back to Web Tab, then close Web Tab and verify Escape closes modal
        pg.locator("#tab-btn-files").click()
        pg.locator('#file-tree .tree-node[data-path="file_a.txt"]').click()
        expect(pg.locator("#web-tab-viewer")).not_to_be_visible()
        expect(pg.locator("#monaco-host")).to_be_visible()
        pg.locator(f'#tab-bar .tab[data-bctx="{bctx_id}"]').click()
        expect(pg.locator("#web-tab-viewer")).to_be_visible()
        pg.locator(f'#tab-bar .tab[data-bctx="{bctx_id}"] .tab-close').click()
        expect(pg.locator(f'#tab-bar .tab[data-bctx="{bctx_id}"]')).to_have_count(0)
        pg.locator("#btn-new-web-tab").click()
        expect(pg.locator("#web-tab-modal")).to_be_visible()
        pg.keyboard.press("Escape")
        expect(pg.locator("#web-tab-modal")).not_to_be_visible()
    finally:
        demo_srv.shutdown()
        demo_srv.server_close()