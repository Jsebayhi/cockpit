import { getSavedMobileFontSize, isMobileViewport, store } from "./state.js";
import { api, getActiveNavContext, getActiveWorkspace, getCurrentNav, refreshState, renderNavCtxControls } from "./api.js";
import { applySavedDesktopSizes, setMobilePane } from "./app.js";
import { renderAllWorkspacesView, renderTree } from "./files.js";
import { focusTabInCurrentContext, syncEditorToCurrentNav } from "./media-viewer.js";
import { updateMobileChrome } from "./mobile.js";
import { escapeHtml } from "./modals.js";
import { applyOpenFileToEditor, destroyActiveSketch, loadFileIntoEditor } from "./sketchpad.js";
import { applyPane2ToEditor, cancelAutoSave, closeEditorSplit, flushUnsavedEditorChanges, isSameSplitFile, loadFileIntoPane2, openEditorSplit, saveCurrentFile, scheduleAutoSave, scheduleLiveMarkdownSyncFromPane, setActiveEditorSubpane, syncSplitScrollFrom, updateDirtyIndicator } from "./split-markdown.js";
import { fitAndResize, flashSendPathBtn, sendActiveFilePathToTerminal, sendPathToTerminal } from "./terminal.js";
import { toggleEditorWordWrap } from "./shortcuts.js";
import { closeActiveWebTabStream, renderWebTabViewer } from "./web-tabs.js";

export function applyResponsiveEditorAndTermOptions() {
  const mob = isMobileViewport();
  if (store.monacoEditor) {
    store.monacoEditor.updateOptions({
      minimap: { enabled: !mob },
      wordWrap: (mob || store.editorWordWrap) ? "on" : "off",
      glyphMargin: !mob,
      folding: !mob,
      lineNumbersMinChars: mob ? 3 : 5,
    });
  }
  if (store.monacoEditor2) {
    store.monacoEditor2.updateOptions({
      wordWrap: (mob || store.editorWordWrap) ? "on" : "off",
    });
  }
  if (mob && store.isEditorSplit) {
    closeEditorSplit();
  } else if (!mob && true) {
    applySavedDesktopSizes();
  }
  if (store.term) {
    store.term.options.fontSize = mob ? getSavedMobileFontSize() : 13;
    store.term.options.lineHeight = mob ? 1.18 : 1.0;
    setTimeout(() => fitAndResize(), 40);
  }
}

// --- Monaco Initialization ---
if (window.require) {
  window.require.config({ paths: { vs: "https://cdn.jsdelivr.net/npm/monaco-editor@0.45.0/min/vs" } });
  window.require(["vs/editor/editor.main"], () => {
    const mob = isMobileViewport();
    store.monacoEditor = window.monaco.editor.create(document.getElementById("monaco-host"), {
      value: "",
      language: "plaintext",
      theme: "vs-dark",
      automaticLayout: true,
      minimap: { enabled: !mob },
      wordWrap: (mob || store.editorWordWrap) ? "on" : "off",
      glyphMargin: !mob,
      folding: !mob,
      lineNumbersMinChars: mob ? 3 : 5,
      fontSize: 13,
      lineNumbers: "on",
      scrollBeyondLastLine: false,
    });
    store.monacoEditor.onDidChangeModelContent(() => {
      updateDirtyIndicator();
      scheduleLiveMarkdownSyncFromPane(1);
      scheduleAutoSave(1);
    });
    store.monacoEditor.onDidScrollChange(() => {
      if (store.scrollSyncLocked && store.openFileState && !store.openFileState.previewMode) {
        syncSplitScrollFrom(1);
      }
    });
    store.monacoEditor.onDidFocusEditorText(() => setActiveEditorSubpane(1));
    store.monacoEditor.addCommand(window.monaco.KeyMod.CtrlCmd | window.monaco.KeyCode.KeyS, () => saveCurrentFile());
    store.monacoReady = true;
    if (store.openFileState) applyOpenFileToEditor();
  });
}


// --- Center Monaco Editor + NavigationContext Tabs ---
export function langFromPath(p) {
  const ext = p.split(".").pop()?.toLowerCase() || "";
  const map = { rs: "rust", md: "markdown", toml: "ini", json: "json", yml: "yaml", yaml: "yaml", sh: "shell", html: "html", css: "css", js: "javascript", ts: "typescript", py: "python", svg: "xml" };
  return map[ext] || "plaintext";
}

export function clearEditor() {
  cancelAutoSave(0);
  store.openFileState = null;
  store.monacoLoadedFileKey = null;
  store.pendingExternalFile = null;
  if (store.isEditorSplit) closeEditorSplit();
  const banner = document.getElementById("file-sync-banner");
  if (banner) banner.classList.remove("open");
  if (store.monacoReady && store.monacoEditor) {
    store.monacoEditor.setValue("");
  }
  document.getElementById("editor-empty").style.display = "flex";
  const stage = document.getElementById("editor-stage");
  if (stage) stage.style.display = "none";
  document.getElementById("monaco-host").style.display = "none";
  const md = document.getElementById("md-preview");
  md.style.display = "none";
  md.srcdoc = "";
  const mv = document.getElementById("media-viewer");
  if (mv) { mv.style.display = "none"; mv.innerHTML = ""; }
  const sv = document.getElementById("sketch-viewer");
  if (sv) { sv.style.display = "none"; sv.innerHTML = ""; }
  const wv = document.getElementById("web-tab-viewer");
  if (wv) { wv.style.display = "none"; wv.innerHTML = ""; }
  closeActiveWebTabStream();
  destroyActiveSketch();
  document.getElementById("btn-md-preview").style.display = "none";
  document.getElementById("btn-save-file").style.display = "none";
  const sendBtn = document.getElementById("btn-send-path-term");
  if (sendBtn) sendBtn.style.display = "none";
  updateMobileChrome();
}

export async function openFileInSession(wsId, filePath, title) {
  await flushUnsavedEditorChanges();
  const currentNav = getActiveNavContext();
  if (!currentNav) return;
  const tabs = currentNav.tabs || [];
  const existing = tabs.find((t) => t.payload && t.payload.path === filePath);
  if (existing) {
    await focusTabInCurrentContext(existing.id, wsId, filePath);
  } else {
    await api(`/api/v1/navigation-contexts/${currentNav.id}/tabs`, {
      method: "POST",
      body: JSON.stringify({ title, payload: { kind: filePath.endsWith(".md") ? "markdown" : "file", path: filePath } }),
    });
    store.appState = await api("/api/v1/state");
    renderNavCtxControls();
    renderTabs(getActiveNavContext(), wsId);
    renderAllWorkspacesView();
    await loadFileIntoEditor(wsId, filePath);
  }
  renderTree();
  setMobilePane("editor");
}

export function safeHexColor(c) {
  return (typeof c === "string" && /^#[0-9a-fA-F]{6}$/.test(c.trim())) ? c.trim() : "#388bfd";
}

export function getBrowsingContextById(bctxId) {
  return (store.appState.browsing_contexts || []).find((c) => c.id === bctxId) || null;
}

export function slugifyBrowsingContextId(name) {
  const slug = String(name || "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
  return slug;
}

export function getWorkspacePreferredBrowsingContextId(wsObj) {
  const list = store.appState.browsing_contexts || [];
  if (wsObj && wsObj.default_browsing_context_id && list.some((c) => c.id === wsObj.default_browsing_context_id)) {
    return wsObj.default_browsing_context_id;
  }
  const personal = list.find((c) => c.id === "personal");
  return (personal || list[0])?.id || "";
}

export function syncWebTabDefaultCheckbox() {
  const row = document.getElementById("web-tab-ws-default-row");
  const chk = document.getElementById("chk-web-tab-ws-default");
  const lbl = document.getElementById("lbl-web-tab-ws-default");
  const sel = document.getElementById("web-tab-bctx-select");
  const wsObj = getActiveWorkspace();
  if (!row || !chk || !lbl || !sel) return;
  if (!wsObj || !sel.value) {
    row.style.display = "none";
    return;
  }
  row.style.display = "flex";
  const isAlreadyDefault = wsObj.default_browsing_context_id === sel.value;
  chk.checked = isAlreadyDefault;
  chk.disabled = isAlreadyDefault;
  lbl.textContent = isAlreadyDefault
    ? `✓ Default for ${wsObj.name}`
    : `Set as default for ${wsObj.name}`;
}

export function renderBrowsingContextOptions(selectedId) {
  const sel = document.getElementById("web-tab-bctx-select");
  if (!sel) return;
  const list = store.appState.browsing_contexts || [];
  const wsObj = getActiveWorkspace();
  const targetId = selectedId || getWorkspacePreferredBrowsingContextId(wsObj);
  sel.innerHTML = "";
  for (const c of list) {
    const opt = document.createElement("option");
    opt.value = c.id;
    opt.textContent = `${c.name} (${c.id})`;
    if (targetId && c.id === targetId) opt.selected = true;
    sel.appendChild(opt);
  }
  const delBtn = document.getElementById("btn-del-bctx");
  if (delBtn) {
    delBtn.disabled = list.length <= 1;
    delBtn.title = list.length <= 1
      ? "Cannot delete the last remaining Browsing Context"
      : "Delete selected Browsing Context";
  }
  syncWebTabDefaultCheckbox();
}

export function openWebTabModal() {
  const modal = document.getElementById("web-tab-modal");
  const err = document.getElementById("web-tab-modal-err");
  if (err) { err.style.display = "none"; err.textContent = ""; }
  renderBrowsingContextOptions();
  const urlInp = document.getElementById("web-tab-url");
  const titleInp = document.getElementById("web-tab-title");
  if (urlInp) urlInp.value = "";
  if (titleInp) titleInp.value = "";
  if (modal) modal.classList.add("open");
  if (urlInp) urlInp.focus();
}

export function closeWebTabModal() {
  const modal = document.getElementById("web-tab-modal");
  if (modal) modal.classList.remove("open");
}

export async function createBrowsingContextFromModal() {
  const nameInp = document.getElementById("web-bctx-new-name");
  const colorSel = document.getElementById("web-bctx-new-color");
  const err = document.getElementById("web-tab-modal-err");
  const name = (nameInp?.value || "").trim();
  const id = slugifyBrowsingContextId(name);
  if (!name || !id) {
    if (err) { err.textContent = "Enter a valid context name (letters/numbers)."; err.style.display = "block"; }
    return;
  }
  try {
    if (err) err.style.display = "none";
    const created = await api("/api/v1/browsing-contexts", {
      method: "POST",
      body: JSON.stringify({ id, name, color: colorSel?.value || "#388bfd" }),
    });
    store.appState = await api("/api/v1/state");
    if (nameInp) nameInp.value = "";
    renderBrowsingContextOptions(created.id);
  } catch (e) {
    if (err) { err.textContent = e.message || "Failed to create context"; err.style.display = "block"; }
  }
}

export async function deleteSelectedBrowsingContext() {
  const sel = document.getElementById("web-tab-bctx-select");
  const err = document.getElementById("web-tab-modal-err");
  if (!sel || !sel.value) return;
  const list = store.appState.browsing_contexts || [];
  if (list.length <= 1) return;
  const bctx = getBrowsingContextById(sel.value);
  const label = bctx ? bctx.name : sel.value;
  const refCount = (store.appState.workspaces || []).filter((w) => w.default_browsing_context_id === sel.value).length;
  const refNote = refCount > 0 ? `\n${refCount} workspace(s) using it as default will fall back to the default browsing context.` : "";
  if (!window.confirm(`Delete browsing context "${label}" and its saved Chrome profile?${refNote}`)) return;
  try {
    if (err) err.style.display = "none";
    await api(`/api/v1/browsing-contexts/${encodeURIComponent(sel.value)}`, { method: "DELETE" });
    store.appState = await api("/api/v1/state");
    renderBrowsingContextOptions();
    renderAllWorkspacesView();
    const nav = getActiveNavContext();
    const wsId = nav?.workspace_id || getActiveWorkspace()?.id;
    await syncEditorToCurrentNav(wsId, nav);
  } catch (e) {
    if (err) { err.textContent = e.message || "Failed to delete context"; err.style.display = "block"; }
  }
}

export async function submitWebTabModal() {
  const urlInp = document.getElementById("web-tab-url");
  const titleInp = document.getElementById("web-tab-title");
  const sel = document.getElementById("web-tab-bctx-select");
  const chkDefault = document.getElementById("chk-web-tab-ws-default");
  const err = document.getElementById("web-tab-modal-err");
  let rawUrl = (urlInp?.value || "").trim();
  const bctxId = sel?.value || "";
  if (!rawUrl || !bctxId) {
    if (err) { err.textContent = "Enter an http(s) URL and choose a Browsing Context."; err.style.display = "block"; }
    return;
  }
  if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(rawUrl)) {
    rawUrl = `https://${rawUrl}`;
    if (urlInp) urlInp.value = rawUrl;
  }
  let title = (titleInp?.value || "").trim();
  if (!title) {
    try { title = new URL(rawUrl).hostname || rawUrl; } catch { title = rawUrl.slice(0, 32); }
  }
  const wsObj = getActiveWorkspace();
  const nav = getActiveNavContext();
  const payload = { kind: "web", url: rawUrl, browsing_context_id: bctxId };
  try {
    if (err) err.style.display = "none";
    if (!nav) throw new Error("Add a workspace first.");
    if (wsObj && chkDefault && !chkDefault.disabled && chkDefault.checked && wsObj.default_browsing_context_id !== bctxId) {
      await api(`/api/v1/workspaces/${wsObj.id}`, {
        method: "PATCH",
        body: JSON.stringify({ default_browsing_context_id: bctxId }),
      });
      wsObj.default_browsing_context_id = bctxId;
      syncWebTabDefaultCheckbox();
      renderAllWorkspacesView();
    }
    const createdTab = await api(`/api/v1/navigation-contexts/${nav.id}/tabs`, {
      method: "POST",
      body: JSON.stringify({ title, payload }),
    });
    closeWebTabModal();
    store.appState = await api("/api/v1/state");
    renderNavCtxControls();
    renderAllWorkspacesView();
    const refreshedNav = getActiveNavContext();
    renderTabs(refreshedNav, refreshedNav?.workspace_id || wsObj?.id);
    renderWebTabViewer(createdTab);
    renderTree();
    setMobilePane("editor");
  } catch (e) {
    if (err) { err.textContent = e.message || "Invalid web tab URL"; err.style.display = "block"; }
  }
}


// --- Real-Time Cross-Device & Agent File Sync (SSE + If-None-Match 304) ---

export function applyExternalFileInPlace(data) {
  if (!store.openFileState) return;
  const pos = (store.monacoReady && store.monacoEditor) ? store.monacoEditor.getPosition() : null;
  const scrollTop = (store.monacoReady && store.monacoEditor) ? store.monacoEditor.getScrollTop() : null;
  store.openFileState.etag = data.etag;
  store.openFileState.originalContent = data.content;
  store.openFileState.isBinary = data.is_binary;
  store.pendingExternalFile = null;
  const banner = document.getElementById("file-sync-banner");
  if (banner) banner.classList.remove("open");
  applyOpenFileToEditor();
  if (store.isEditorSplit && store.pane2FileState && store.pane2FileState.wsId === store.openFileState.wsId && store.pane2FileState.path === store.openFileState.path) {
    store.pane2FileState.etag = data.etag;
    store.pane2FileState.originalContent = data.content;
    store.pane2FileState.isBinary = data.is_binary;
    applyPane2ToEditor();
  }
  if (store.monacoReady && store.monacoEditor) {
    if (pos) store.monacoEditor.setPosition(pos);
    if (scrollTop !== null) store.monacoEditor.setScrollTop(scrollTop);
  }
  const saveBtn = document.getElementById("btn-save-file");
  if (saveBtn) {
    saveBtn.textContent = "↻ Synced";
    saveBtn.style.display = "inline-block";
    if (store.fileSyncToastTimer) clearTimeout(store.fileSyncToastTimer);
    store.fileSyncToastTimer = setTimeout(() => updateDirtyIndicator(), 1500);
  }
}

export function applyExternalReload() {
  if (store.pendingExternalFile) {
    applyExternalFileInPlace(store.pendingExternalFile);
  } else {
    checkOpenFileSync(true);
  }
}

export function dismissExternalReload() {
  if (store.pendingExternalFile && store.openFileState) {
    store.openFileState.etag = store.pendingExternalFile.etag;
  }
  store.pendingExternalFile = null;
  const banner = document.getElementById("file-sync-banner");
  if (banner) banner.classList.remove("open");
}

export async function checkOpenFileSync(forceOverwrite = false) {
  if (!store.openFileState || store.fileSyncInFlight) return;
  const snapWsId = store.openFileState.wsId;
  const snapPath = store.openFileState.path;
  const snapEtag = store.openFileState.etag;
  store.fileSyncInFlight = true;
  try {
    if (store.openFileState.mediaKind && !store.openFileState.isSvg) {
      if (store.activeSketchCtx && store.activeSketchCtx.state && store.activeSketchCtx.state.dirty) return;
      const res = await fetch(
        `/api/v1/workspaces/${snapWsId}/file/raw?path=${encodeURIComponent(snapPath)}`,
        { method: "HEAD", headers: { "If-None-Match": snapEtag }, cache: "no-store" }
      );
      if (res.status === 404) {
        if (store.openFileState && store.openFileState.wsId === snapWsId && store.openFileState.path === snapPath) clearEditor();
        return;
      }
      if (res.status === 304 || !res.ok) return;
      const nextEtag = (res.headers.get("etag") || "").replace(/^"|"$/g, "");
      if (!store.openFileState || store.openFileState.wsId !== snapWsId || store.openFileState.path !== snapPath) return;
      if (!nextEtag || nextEtag === store.openFileState.etag) return;
      store.openFileState.etag = nextEtag;
      store.openFileState.sizeBytes = parseInt(res.headers.get("content-length") || "0", 10) || store.openFileState.sizeBytes;
      applyOpenFileToEditor();
      if (isSameSplitFile() && store.pane2FileState) {
        store.pane2FileState.etag = nextEtag;
        store.pane2FileState.sizeBytes = store.openFileState.sizeBytes;
        applyPane2ToEditor();
      }
      return;
    }
    const res = await fetch(
      `/api/v1/workspaces/${snapWsId}/file?path=${encodeURIComponent(snapPath)}`,
      { headers: { "If-None-Match": snapEtag }, cache: "no-store" }
    );
    if (res.status === 304 || !res.ok) return;
    const data = await res.json();
    if (!store.openFileState || store.openFileState.wsId !== snapWsId || store.openFileState.path !== snapPath) return;
    if (data.etag === store.openFileState.etag) return;

    const isDirty = !forceOverwrite
      && (
        (store.activeSketchCtx && store.activeSketchCtx.state && store.activeSketchCtx.state.dirty)
        || (store.monacoReady && store.monacoEditor && !store.openFileState.isBinary && store.monacoEditor.getValue() !== store.openFileState.originalContent)
      );

    if (isDirty) {
      cancelAutoSave(1);
      store.pendingExternalFile = data;
      const banner = document.getElementById("file-sync-banner");
      if (banner) banner.classList.add("open");
    } else {
      applyExternalFileInPlace(data);
    }
  } catch (_) {
  } finally {
    store.fileSyncInFlight = false;
  }
}

// --- Tab Context Menu & Bulk Close ---

export function closeTabContextMenu() {
  const menu = document.getElementById("tab-context-menu");
  if (menu) menu.classList.remove("open");
  store.tabCtxTarget = null;
}

export function openTabContextMenu(x, y, tab, idx, tabs, wsId) {
  const menu = document.getElementById("tab-context-menu");
  if (!menu) return;
  store.tabCtxTarget = { tab, idx, tabs, wsId };
  const hasPath = Boolean(tab && tab.payload && tab.payload.path);
  const hasRight = idx < tabs.length - 1;
  const hasOthers = tabs.length > 1;
  const sendBtn = menu.querySelector('[data-tab-act="send-term"]');
  const copyBtn = menu.querySelector('[data-tab-act="copy-path"]');
  if (sendBtn) sendBtn.disabled = !hasPath;
  if (copyBtn) copyBtn.disabled = !hasPath;
  menu.querySelector('[data-tab-act="close-others"]').disabled = !hasOthers;
  menu.querySelector('[data-tab-act="close-right"]').disabled = !hasRight;
  menu.querySelector('[data-tab-act="split"]').disabled = !hasPath || !store.openFileState;
  const wrapLabel = document.getElementById("tab-ctx-word-wrap-label");
  if (wrapLabel) wrapLabel.textContent = store.editorWordWrap ? "↩ Word Wrap: On ✓" : "↩ Word Wrap: Off";
  menu.classList.add("open");
  const mw = Math.max(menu.offsetWidth || 225, 225);
  const mh = Math.max(menu.offsetHeight || 220, 220);
  const maxX = Math.max(8, window.innerWidth - mw - 8);
  const maxY = Math.max(8, window.innerHeight - mh - 8);
  menu.style.left = `${Math.max(8, Math.min(x, maxX))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, maxY))}px`;
}

export function openTabActionsMenuFromButton(ev, triggerEl) {
  ev.stopPropagation();
  const menu = document.getElementById("tab-context-menu");
  if (menu && menu.classList.contains("open")) {
    closeTabContextMenu();
    return;
  }
  const nav = getCurrentNav();
  const tabs = (nav && nav.tabs) || [];
  if (!tabs.length) return;
  const idx = Math.max(0, tabs.findIndex((t) => t.id === nav.active_tab));
  const rect = (triggerEl || ev.currentTarget).getBoundingClientRect();
  const wsId = nav.workspace_id || getActiveWorkspace()?.id;
  openTabContextMenu(rect.right - 220, rect.bottom + 4, tabs[idx], idx, tabs, wsId);
}

export async function closeTabsBulk(tabIds) {
  if (!tabIds || !tabIds.length) return;
  await flushUnsavedEditorChanges();
  const nav = getActiveNavContext();
  if (!nav) return;
  try {
    for (const id of tabIds) {
      await api(`/api/v1/navigation-contexts/${nav.id}/tabs/${id}`, { method: "DELETE" }).catch(() => {});
    }
  } finally {
    await refreshState();
  }
}

document.getElementById("tab-context-menu").addEventListener("click", async (ev) => {
  const btn = ev.target.closest("[data-tab-act]");
  if (!btn || btn.disabled || !store.tabCtxTarget) return;
  ev.stopPropagation();
  const { tab, idx, tabs, wsId } = store.tabCtxTarget;
  const act = btn.dataset.tabAct;
  closeTabContextMenu();
  if (act === "send-term" && tab.payload && tab.payload.path) {
    if (store.openFileState && store.openFileState.path === tab.payload.path && store.activeEditorSubpane === 1) {
      sendActiveFilePathToTerminal();
    } else if (store.isEditorSplit && store.pane2FileState && store.pane2FileState.path === tab.payload.path && store.activeEditorSubpane === 2) {
      sendActiveFilePathToTerminal();
    } else {
      sendPathToTerminal(tab.payload.path);
    }
  } else if (act === "copy-path" && tab.payload && tab.payload.path) {
    let copied = false;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      try {
        await navigator.clipboard.writeText(tab.payload.path);
        copied = true;
      } catch (_) {
        copied = false;
      }
    }
    flashSendPathBtn(copied ? "📋 Copied path" : "⚠️ Clipboard unavailable");
  } else if (act === "split" && tab.payload && tab.payload.path && wsId) {
    await openEditorSplit(wsId, tab.payload.path);
  } else if (act === "word-wrap") {
    toggleEditorWordWrap();
  } else if (act === "close") {
    await closeTabsBulk([tab.id]);
  } else if (act === "close-others") {
    await closeTabsBulk(tabs.filter((t) => t.id !== tab.id).map((t) => t.id));
  } else if (act === "close-right") {
    await closeTabsBulk(tabs.slice(idx + 1).map((t) => t.id));
  } else if (act === "close-all") {
    await closeTabsBulk(tabs.map((t) => t.id));
  }
});


export function renderTabs(nav, wsId) {
  const bar = document.getElementById("tab-bar");
  const moreBtn = document.getElementById("btn-tab-more");
  bar.innerHTML = "";
  if (!nav || !nav.tabs) {
    if (moreBtn) moreBtn.style.display = "none";
    return;
  }
  if (moreBtn) moreBtn.style.display = nav.tabs.length > 0 ? "inline-flex" : "none";
  const resolvedWsId = nav.workspace_id || wsId || getActiveWorkspace()?.id;
  nav.tabs.forEach((t, idx) => {
    const el = document.createElement("div");
    el.className = "tab" + (t.id === nav.active_tab ? " active" : "");
    el.dataset.tabId = t.id;
    el.dataset.path = (t.payload && t.payload.path) || "";
    if (t.payload && t.payload.kind === "web") {
      const bctx = getBrowsingContextById(t.payload.browsing_context_id);
      const dotColor = safeHexColor(bctx && bctx.color);
      el.dataset.webUrl = t.payload.url || "";
      el.dataset.bctx = t.payload.browsing_context_id || "";
      el.innerHTML = `<span class="bctx-dot" style="background:${dotColor}" title="Browsing Context: ${escapeHtml(bctx ? bctx.name : t.payload.browsing_context_id)}"></span><span class="tab-title">${escapeHtml(t.title)}</span><span class="tab-close" data-close="1">×</span>`;
    } else {
      el.innerHTML = `<span class="tab-title">${escapeHtml(t.title)}</span><span class="tab-close" data-close="1">×</span>`;
    }
    el.oncontextmenu = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      openTabContextMenu(ev.clientX, ev.clientY, t, idx, nav.tabs, resolvedWsId);
    };
    el.onclick = async (ev) => {
      if (ev.target.dataset.close) {
        await closeTabsBulk([t.id]);
        return;
      }
      await focusTabInCurrentContext(t.id, resolvedWsId, t);
    };
    bar.appendChild(el);
  });
}

