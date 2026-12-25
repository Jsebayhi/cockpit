"""Playwright E2E tests for Cockpit Studio."""

from __future__ import annotations

import json
import os
import re
import shutil
import tempfile
import time
import urllib.request
from pathlib import Path

import pytest
from playwright.sync_api import BrowserContext, Page, expect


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


def test_add_workspace_modal_folder_browser_and_default_name(ensure_demo_workspace: str, page: Page) -> None:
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


def test_file_and_folder_crud_in_files_pane(ensure_demo_workspace: str, page: Page) -> None:
    """Verify creating, renaming, and deleting files and folders directly in the Files pane."""
    suffix = int(time.time() * 1000) % 100000
    docs_dir = f"docs-new-{suffix}"
    docs_renamed = f"docs-renamed-{suffix}"
    page.locator("#tab-btn-files").click()

    # Create a new folder via inline bar
    page.locator("#btn-new-folder").click()
    expect(page.locator("#fs-inline-bar")).to_be_visible()
    page.fill("#fs-inline-input", docs_dir)
    page.locator("#btn-fs-inline-submit").click()
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_dir}"]')).to_be_visible()

    # Create a new file inside docs_dir -> auto-opens in editor
    page.locator("#btn-new-file").click()
    page.fill("#fs-inline-input", f"{docs_dir}/plan.md")
    page.locator("#btn-fs-inline-submit").click()
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_dir}/plan.md"]')).to_be_visible()
    expect(page.locator(f'#tab-bar .tab[data-path="{docs_dir}/plan.md"]')).to_be_visible()

    # Verify clicking the file's ⋯ button opens #fs-context-menu, clicking away (even into MD preview iframe) closes it,
    # and clicking the same ⋯ button again toggles it closed.
    file_row = page.locator(f'#file-tree .tree-node[data-path="{docs_dir}/plan.md"]')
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

    # Rename file docs_dir/plan.md -> docs_dir/roadmap.md via right-click context menu + inline input (zero prompt())
    file_row.click(button="right")
    page.locator('#fs-context-menu [data-fs-act="rename"]').click()
    rename_inp = page.locator('#file-tree input.tree-rename-input')
    expect(rename_inp).to_be_visible()
    rename_inp.fill("roadmap.md")
    rename_inp.press("Enter")
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_dir}/roadmap.md"]')).to_be_visible()
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_dir}/plan.md"]')).to_have_count(0, timeout=10000)

    # Rename folder docs_dir -> docs_renamed via right-click context menu + inline input
    dir_row = page.locator(f'#file-tree .tree-node[data-path="{docs_dir}"]')
    dir_row.click(button="right")
    page.locator('#fs-context-menu [data-fs-act="rename"]').click()
    rename_inp2 = page.locator('#file-tree input.tree-rename-input')
    expect(rename_inp2).to_be_visible()
    rename_inp2.fill(docs_renamed)
    rename_inp2.press("Enter")
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_renamed}"]')).to_be_visible()
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_dir}"]')).to_have_count(0, timeout=10000)

    # Delete folder docs_renamed via 2-step inline confirm in context menu (zero confirm())
    renamed_dir = page.locator(f'#file-tree .tree-node[data-path="{docs_renamed}"]')
    renamed_dir.click(button="right")
    del_btn = page.locator('#fs-context-menu [data-fs-act="delete"]')
    del_btn.click()
    expect(del_btn).to_contain_text("Confirm")
    del_btn.click()
    expect(page.locator(f'#file-tree .tree-node[data-path="{docs_renamed}"]')).to_have_count(0, timeout=10000)


def test_multi_root_workspace_creation_and_browsing(ensure_demo_workspace: str, page: Page, sample_workspace: Path) -> None:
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


def test_file_tree_nested_git_repos_gitignore_and_terminal_file_links(ensure_demo_workspace: str, make_context) -> None:
    """Verify nested .git repo icon/branch pill, .gitignore dimming, and terminal file:line navigation."""
    import subprocess

    ctx, pg = make_context(viewport={"width": 1440, "height": 900}, allow_console_errors=True)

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

def test_file_management_quick_open_filter_duplicate_reveal_and_dnd(ensure_demo_workspace: str, make_context) -> None:
    """Verify Ctrl+P Quick Open, workspace-wide filter, Reveal Active File, Duplicate, and Drag-and-Drop move."""
    ctx, pg = make_context(viewport={"width": 1440, "height": 900}, allow_console_errors=True)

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
    expect(dst_folder).to_be_visible()
    pg.wait_for_timeout(150)
    src_node.drag_to(dst_folder)
    expect(pg.locator('#file-tree .tree-node[data-path="move_me.txt"]')).to_have_count(0, timeout=10000)
    assert (ws_root / "deep-folder" / "move_me.txt").is_file()

def test_network_modal_independent_lan_and_plugin_controls(ensure_demo_workspace: str, page: Page) -> None:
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
