import { store } from "./state.js";
import { api, getActiveWorkspace, getCurrentNav } from "./api.js";
import { langFromPath, openFileInSession } from "./editor.js";
import { isImagePath, isMediaPath, isPdfPath, isSvgPath } from "./files.js";
import { fetchMediaMetadata, renderMediaViewer } from "./media-viewer.js";
import { updateMobileChrome } from "./mobile.js";
import { escapeHtml } from "./modals.js";
import { applyOpenFileToEditor, buildSandboxedMarkdownDoc, resolveRelativeWorkspacePath } from "./sketchpad.js";

// --- Split Editor View + Synchronized Markdown Raw <-> Preview Lock ---

export function isSameSplitFile() {
  return Boolean(
    store.isEditorSplit &&
    store.openFileState &&
    store.pane2FileState &&
    store.openFileState.wsId === store.pane2FileState.wsId &&
    store.openFileState.path === store.pane2FileState.path
  );
}

export function isSameSplitMarkdownFile() {
  return Boolean(isSameSplitFile() && store.openFileState.isMarkdown);
}

export function canSyncSplitScroll() {
  return Boolean(
    isSameSplitMarkdownFile() &&
    Boolean(store.openFileState.previewMode) !== Boolean(store.pane2FileState.previewMode)
  );
}

export function setActiveEditorSubpane(paneNum) {
  store.activeEditorSubpane = paneNum;
  const p1 = document.getElementById("editor-pane-1");
  const p2 = document.getElementById("editor-pane-2");
  if (p1) p1.classList.toggle("active-subpane", paneNum === 1);
  if (p2) p2.classList.toggle("active-subpane", paneNum === 2);
}

export function ensureMonacoEditor2() {
  if (store.monacoEditor2 || !window.monaco) return store.monacoEditor2;
  const host = document.getElementById("monaco-host-2");
  if (!host) return null;
  store.monacoEditor2 = window.monaco.editor.create(host, {
    value: "",
    language: "plaintext",
    theme: "vs-dark",
    automaticLayout: true,
    minimap: { enabled: false },
    wordWrap: store.editorWordWrap ? "on" : "off",
    fontSize: 13,
    lineNumbers: "on",
    scrollBeyondLastLine: false,
  });
  store.monacoEditor2.onDidChangeModelContent(() => {
    updatePane2DirtyIndicator();
    scheduleLiveMarkdownSyncFromPane(2);
    scheduleAutoSave(2);
  });
  store.monacoEditor2.onDidScrollChange(() => {
    if (store.scrollSyncLocked && store.pane2FileState && !store.pane2FileState.previewMode) {
      syncSplitScrollFrom(2);
    }
  });
  store.monacoEditor2.onDidFocusEditorText(() => setActiveEditorSubpane(2));
  store.monacoEditor2.addCommand(window.monaco.KeyMod.CtrlCmd | window.monaco.KeyCode.KeyS, () => savePane2File());
  return store.monacoEditor2;
}

export function renderMarkdownIntoIframe(iframeEl, srcText, paneNum) {
  if (!iframeEl) return;
  const rendered = window.marked ? window.marked.parse(srcText) : escapeHtml(srcText);
  let prevRatio = 0;
  try {
    const doc = iframeEl.contentDocument && iframeEl.contentDocument.documentElement;
    if (doc) {
      const maxS = doc.scrollHeight - doc.clientHeight;
      if (maxS > 0) prevRatio = doc.scrollTop / maxS;
    }
  } catch (_) {}
  iframeEl.onload = () => {
    try {
      const win = iframeEl.contentWindow;
      const doc = iframeEl.contentDocument && iframeEl.contentDocument.documentElement;
      if (!win || !doc) return;
      if (store.scrollSyncLocked && canSyncSplitScroll()) {
        const otherPane = paneNum === 1 ? 2 : 1;
        syncSplitScrollFrom(otherPane);
      } else if (prevRatio > 0) {
        const maxS = doc.scrollHeight - doc.clientHeight;
        if (maxS > 0) doc.scrollTop = Math.round(maxS * prevRatio);
      }
      win.addEventListener("scroll", () => {
        const isPreview = paneNum === 1 ? Boolean(store.openFileState?.previewMode) : Boolean(store.pane2FileState?.previewMode);
        if (store.scrollSyncLocked && isPreview) {
          syncSplitScrollFrom(paneNum);
        }
      }, { passive: true });
      iframeEl.contentDocument.addEventListener("click", async (ev) => {
        const link = ev.target && ev.target.closest ? ev.target.closest("a[href]") : null;
        if (!link) return;
        const href = (link.getAttribute("href") || "").trim();
        if (href.startsWith("#")) return;
        ev.preventDefault();
        try {
          const parsed = new URL(href);
          if (parsed.protocol === "http:" || parsed.protocol === "https:") {
            window.open(parsed.href, "_blank", "noopener,noreferrer");
          }
          return;
        } catch (_) {}

        const curState = paneNum === 1 ? store.openFileState : store.pane2FileState;
        const relPath = resolveRelativeWorkspacePath(curState?.path, href);
        if (!relPath || !curState?.wsId) return;
        try {
          const useRaw = isMediaPath(relPath);
          const url = useRaw
            ? `/api/v1/workspaces/${encodeURIComponent(curState.wsId)}/file/raw?path=${encodeURIComponent(relPath)}`
            : `/api/v1/workspaces/${encodeURIComponent(curState.wsId)}/file?path=${encodeURIComponent(relPath)}`;
          const res = await fetch(url, { method: useRaw ? "HEAD" : "GET", cache: "no-store" });
          if (res.ok) {
            await openFileInSession(curState.wsId, relPath, relPath.split("/").pop() || relPath);
          } else {
            console.warn(`Linked file not found: ${relPath}`);
          }
        } catch (_) {
          console.warn(`Failed to open linked file: ${relPath}`);
        }
      });
    } catch (_) {}
  };
  const fileState = paneNum === 1 ? store.openFileState : store.pane2FileState;
  iframeEl.srcdoc = buildSandboxedMarkdownDoc(rendered, fileState?.wsId, fileState?.path);
}

export function scheduleLiveMarkdownSyncFromPane(sourcePane) {
  if (!isSameSplitMarkdownFile()) return;
  if (store.liveMdRenderTimer) clearTimeout(store.liveMdRenderTimer);
  store.liveMdRenderTimer = setTimeout(() => {
    if (!isSameSplitMarkdownFile()) return;
    if (sourcePane === 1 && store.pane2FileState.previewMode && store.monacoReady && store.monacoEditor) {
      renderMarkdownIntoIframe(document.getElementById("md-preview-2"), store.monacoEditor.getValue(), 2);
    } else if (sourcePane === 2 && store.openFileState.previewMode && store.monacoEditor2) {
      renderMarkdownIntoIframe(document.getElementById("md-preview"), store.monacoEditor2.getValue(), 1);
    }
  }, 150);
}

export function updateScrollSyncButton() {
  const btn = document.getElementById("btn-scroll-sync");
  if (!btn) return;
  const canSync = canSyncSplitScroll();
  btn.style.display = canSync ? "inline-block" : "none";
  if (!canSync && store.scrollSyncLocked) {
    store.scrollSyncLocked = false;
  }
  btn.textContent = store.scrollSyncLocked ? "🔒 Synced" : "🔓 Sync";
  btn.classList.toggle("active", store.scrollSyncLocked);
}

export function toggleScrollSyncLock() {
  if (!canSyncSplitScroll()) return;
  store.scrollSyncLocked = !store.scrollSyncLocked;
  updateScrollSyncButton();
  if (store.scrollSyncLocked) {
    const sourcePane = store.openFileState && !store.openFileState.previewMode ? 1 : 2;
    syncSplitScrollFrom(sourcePane);
  }
}

export function syncSplitScrollFrom(sourcePane) {
  if (!store.scrollSyncLocked || store.ignoreScrollPane === sourcePane || !canSyncSplitScroll()) return;
  const sourceIsPreview = sourcePane === 1 ? Boolean(store.openFileState?.previewMode) : Boolean(store.pane2FileState?.previewMode);
  const srcEditor = sourcePane === 1 ? store.monacoEditor : store.monacoEditor2;
  const dstEditor = sourcePane === 1 ? store.monacoEditor2 : store.monacoEditor;
  const srcIframe = document.getElementById(sourcePane === 1 ? "md-preview" : "md-preview-2");
  const dstIframe = document.getElementById(sourcePane === 1 ? "md-preview-2" : "md-preview");

  store.ignoreScrollPane = sourcePane === 1 ? 2 : 1;
  try {
    if (!sourceIsPreview && srcEditor && dstIframe) {
      const maxEditor = Math.max(0, srcEditor.getScrollHeight() - srcEditor.getLayoutInfo().height);
      const ratio = maxEditor > 0 ? srcEditor.getScrollTop() / maxEditor : 0;
      const doc = dstIframe.contentDocument && dstIframe.contentDocument.documentElement;
      if (doc) {
        const maxPreview = Math.max(0, doc.scrollHeight - doc.clientHeight);
        doc.scrollTop = Math.round(maxPreview * ratio);
      }
    } else if (sourceIsPreview && srcIframe && dstEditor) {
      const doc = srcIframe.contentDocument && srcIframe.contentDocument.documentElement;
      if (doc) {
        const maxPreview = Math.max(0, doc.scrollHeight - doc.clientHeight);
        const ratio = maxPreview > 0 ? doc.scrollTop / maxPreview : 0;
        const maxEditor = Math.max(0, dstEditor.getScrollHeight() - dstEditor.getLayoutInfo().height);
        dstEditor.setScrollTop(Math.round(maxEditor * ratio));
      }
    }
  } catch (_) {}
  if (store.scrollSyncUnlockTimer) clearTimeout(store.scrollSyncUnlockTimer);
  store.scrollSyncUnlockTimer = setTimeout(() => {
    store.ignoreScrollPane = 0;
    store.scrollSyncUnlockTimer = null;
  }, 60);
}

export function applySplitOrientation() {
  const stage = document.getElementById("editor-stage");
  const p1 = document.getElementById("editor-pane-1");
  const p2 = document.getElementById("editor-pane-2");
  const btn = document.getElementById("btn-split-orient");
  if (stage) {
    stage.classList.toggle("split-horizontal", store.splitOrientation === "horizontal");
  }
  if (p1) { p1.style.flex = ""; }
  if (p2) { p2.style.flex = ""; }
  if (btn) {
    btn.textContent = store.splitOrientation === "vertical" ? "⬍" : "⬌";
    btn.title = store.splitOrientation === "vertical" ? "Switch to stacked horizontal split" : "Switch to side-by-side vertical split";
  }
  if (store.monacoEditor) store.monacoEditor.layout();
  if (store.monacoEditor2) store.monacoEditor2.layout();
}

export function toggleSplitOrientation() {
  if (!store.isEditorSplit) return;
  store.splitOrientation = store.splitOrientation === "vertical" ? "horizontal" : "vertical";
  store.autoReflowedSplit = false;
  applySplitOrientation();
}

export function syncSplitOrientationForTerminal() {
  if (!store.isEditorSplit) return;
  const termVisible = !document.getElementById("pane-terminal").classList.contains("hidden");
  if (termVisible && store.splitOrientation === "vertical") {
    store.splitOrientation = "horizontal";
    store.autoReflowedSplit = true;
    applySplitOrientation();
  } else if (!termVisible && store.autoReflowedSplit) {
    store.splitOrientation = "vertical";
    store.autoReflowedSplit = false;
    applySplitOrientation();
  }
}

export async function loadFileIntoPane2(wsId, filePath, forcePreview = null) {
  if (store.pane2FileState && (store.pane2FileState.wsId !== wsId || store.pane2FileState.path !== filePath)) {
    await flushUnsavedEditorChanges();
  }
  const seq = ++store.pane2LoadSeq;
  const isMd = filePath.toLowerCase().endsWith(".md");
  const isImg = isImagePath(filePath);
  const isSvg = isSvgPath(filePath);
  const isPdf = isPdfPath(filePath);

  if ((isImg && !isSvg) || isPdf) {
    let meta;
    try {
      meta = await fetchMediaMetadata(wsId, filePath);
    } catch (e) {
      if (seq === store.pane2LoadSeq && store.isEditorSplit) alert("Failed to open media in split pane: " + e.message);
      return;
    }
    if (seq !== store.pane2LoadSeq || !store.isEditorSplit) return;
    store.pane2FileState = {
      wsId,
      path: filePath,
      etag: meta.etag,
      sizeBytes: meta.size_bytes,
      originalContent: "",
      isBinary: true,
      isMarkdown: false,
      isSvg: false,
      mediaKind: isPdf ? "pdf" : "image",
      previewMode: true,
    };
    applyPane2ToEditor();
    return;
  }

  let data;
  try {
    if (store.openFileState && store.openFileState.wsId === wsId && store.openFileState.path === filePath) {
      data = {
        etag: store.openFileState.etag,
        size_bytes: store.openFileState.sizeBytes,
        content: store.openFileState.originalContent,
        is_binary: store.openFileState.isBinary,
      };
    } else {
      data = await api(`/api/v1/workspaces/${wsId}/file?path=${encodeURIComponent(filePath)}`);
    }
  } catch (e) {
    if (seq === store.pane2LoadSeq && store.isEditorSplit) alert("Failed to open file in split pane: " + e.message);
    return;
  }
  if (seq !== store.pane2LoadSeq || !store.isEditorSplit) return;
  store.pane2FileState = {
    wsId,
    path: filePath,
    etag: data.etag,
    sizeBytes: data.size_bytes,
    originalContent: data.content,
    isBinary: data.is_binary,
    isMarkdown: isMd,
    isSvg,
    mediaKind: isSvg ? "image" : null,
    previewMode: forcePreview !== null ? ((isMd || isSvg) && forcePreview) : isSvg,
  };
  applyPane2ToEditor();
}

export function updatePane2DirtyIndicator() {
  const btn = document.getElementById("btn-pane2-save");
  if (!btn) return;
  if (!store.pane2FileState || store.pane2FileState.isBinary || store.pane2FileState.previewMode || !store.monacoEditor2) {
    btn.style.display = "none";
    return;
  }
  btn.style.display = "inline-block";
  const dirty = store.monacoEditor2.getValue() !== store.pane2FileState.originalContent;
  btn.textContent = dirty ? "Save ●" : "Saved";
}

export function applyPane2ToEditor() {
  if (!store.pane2FileState) return;
  const btnFile = document.getElementById("pane2-file-btn");
  if (btnFile) btnFile.textContent = `${store.pane2FileState.path.split("/").pop() || store.pane2FileState.path} ▾`;
  const host2 = document.getElementById("monaco-host-2");
  const md2 = document.getElementById("md-preview-2");
  const mv2 = document.getElementById("media-viewer-2");
  const btnMd = document.getElementById("btn-pane2-md-preview");
  const canToggleP2 = Boolean(store.pane2FileState.isMarkdown || store.pane2FileState.isSvg);
  if (btnMd) {
    btnMd.style.display = canToggleP2 ? "inline-block" : "none";
    btnMd.textContent = store.pane2FileState.previewMode ? "Source" : "Preview";
  }
  const fileKey = `${store.pane2FileState.wsId}:${store.pane2FileState.path}:${store.pane2FileState.etag}`;

  if (store.pane2FileState.mediaKind && (!store.pane2FileState.isSvg || store.pane2FileState.previewMode)) {
    host2.style.display = "none";
    md2.style.display = "none";
    renderMediaViewer("media-viewer-2", store.pane2FileState);
    updatePane2DirtyIndicator();
    updateScrollSyncButton();
    return;
  }
  if (mv2) { mv2.style.display = "none"; mv2.innerHTML = ""; }

  if (store.pane2FileState.previewMode && store.pane2FileState.isMarkdown) {
    host2.style.display = "none";
    md2.style.display = "block";
    const src = (isSameSplitMarkdownFile() && store.monacoReady && store.monacoEditor)
      ? store.monacoEditor.getValue()
      : (store.monacoEditor2 && store.monaco2LoadedFileKey === fileKey ? store.monacoEditor2.getValue() : store.pane2FileState.originalContent);
    renderMarkdownIntoIframe(md2, src, 2);
    updatePane2DirtyIndicator();
    updateScrollSyncButton();
    return;
  }

  md2.style.display = "none";
  host2.style.display = "block";
  const ed2 = ensureMonacoEditor2();
  if (ed2 && store.monaco2LoadedFileKey !== fileKey) {
    const model = ed2.getModel();
    window.monaco.editor.setModelLanguage(model, langFromPath(store.pane2FileState.path));
    ed2.setValue(store.pane2FileState.isBinary ? `[Binary file: ${store.pane2FileState.path}]` : store.pane2FileState.originalContent);
    ed2.updateOptions({ readOnly: store.pane2FileState.isBinary });
    store.monaco2LoadedFileKey = fileKey;
  }
  if (ed2) ed2.layout();
  updatePane2DirtyIndicator();
  updateScrollSyncButton();
}

export function togglePane2MarkdownPreview() {
  if (!store.pane2FileState || (!store.pane2FileState.isMarkdown && !store.pane2FileState.isSvg)) return;
  store.pane2FileState.previewMode = !store.pane2FileState.previewMode;
  applyPane2ToEditor();
}

let save1InFlight = null;
let save2InFlight = null;

export async function savePane2File(opts = {}) {
  cancelAutoSave(2);
  if (save2InFlight) {
    await save2InFlight;
    if (!store.pane2FileState || !store.monacoEditor2 || store.monacoEditor2.getValue() === store.pane2FileState.originalContent) {
      return;
    }
  }
  if (!store.pane2FileState || !store.monacoEditor2 || store.pane2FileState.isBinary) return;
  const snapWsId = store.pane2FileState.wsId;
  const snapPath = store.pane2FileState.path;
  const snapEtag = store.pane2FileState.etag;
  const expectedKey = `${snapWsId}:${snapPath}:${snapEtag}`;
  if (store.monaco2LoadedFileKey !== expectedKey) return;
  const content = store.monacoEditor2.getValue();
  const bodyStr = JSON.stringify({ path: snapPath, etag: snapEtag, content });
  const runSave = (async () => {
    try {
      const updated = await api(`/api/v1/workspaces/${snapWsId}/file`, {
        method: "PUT",
        body: bodyStr,
        keepalive: Boolean(opts.keepalive && bodyStr.length < 60000),
      });
      if (
        !store.pane2FileState ||
        store.pane2FileState.wsId !== snapWsId ||
        store.pane2FileState.path !== snapPath ||
        store.pane2FileState.etag !== snapEtag
      ) {
        return;
      }
      store.pane2FileState.etag = updated.etag;
      store.pane2FileState.originalContent = updated.content;
      store.monaco2LoadedFileKey = `${snapWsId}:${snapPath}:${updated.etag}`;
      updatePane2DirtyIndicator();
      if (isSameSplitFile() && store.openFileState) {
        const pos = (store.monacoReady && store.monacoEditor) ? store.monacoEditor.getPosition() : null;
        const top = (store.monacoReady && store.monacoEditor) ? store.monacoEditor.getScrollTop() : null;
        store.openFileState.etag = updated.etag;
        store.openFileState.originalContent = updated.content;
        if (store.monacoReady && store.monacoEditor) {
          store.monacoEditor.setValue(updated.content);
          store.monacoLoadedFileKey = store.monaco2LoadedFileKey;
          if (pos) store.monacoEditor.setPosition(pos);
          if (top !== null) store.monacoEditor.setScrollTop(top);
        }
        applyOpenFileToEditor();
      }
    } catch (e) {
      if (!opts.keepalive) alert("Split pane save failed (possible concurrent edit): " + e.message);
    } finally {
      save2InFlight = null;
    }
  })();
  save2InFlight = runSave;
  await runSave;
}

export async function openEditorSplit(targetWsId = null, targetPath = null) {
  if (!store.openFileState && !targetPath) return;
  const wasAlreadySplit = store.isEditorSplit;
  const wsId = targetWsId || store.openFileState.wsId;
  let filePath = targetPath;
  let autoMdSync = false;

  if (!filePath) {
    if (store.openFileState.isMarkdown) {
      filePath = store.openFileState.path;
      autoMdSync = true;
    } else {
      const nav = getCurrentNav();
      const other = nav && nav.tabs ? nav.tabs.find((t) => t.payload && t.payload.path && t.payload.path !== store.openFileState.path) : null;
      filePath = (other && other.payload.path) || store.openFileState.path;
    }
  }

  store.isEditorSplit = true;
  const stage = document.getElementById("editor-stage");
  const p2 = document.getElementById("editor-pane-2");
  const btnSplit = document.getElementById("btn-split-editor");
  if (stage) stage.classList.add("is-split");
  if (p2) p2.classList.remove("hidden");
  if (btnSplit) btnSplit.classList.add("active");

  if (!wasAlreadySplit) {
    const termVisible = !document.getElementById("pane-terminal").classList.contains("hidden");
    store.splitOrientation = termVisible ? "horizontal" : "vertical";
    store.autoReflowedSplit = termVisible;
    applySplitOrientation();
  }

  if (autoMdSync && store.openFileState) {
    store.openFileState.previewMode = false;
    applyOpenFileToEditor();
  } else if (store.openFileState) {
    document.getElementById("btn-md-preview").style.display = "none";
  }

  await loadFileIntoPane2(wsId, filePath, autoMdSync ? true : null);
  if (!store.isEditorSplit) return;
  if (autoMdSync) {
    store.scrollSyncLocked = true;
    updateScrollSyncButton();
  }
  setActiveEditorSubpane(autoMdSync ? 1 : 2);
  if (store.monacoEditor) store.monacoEditor.layout();
  if (store.monacoEditor2) store.monacoEditor2.layout();
}

export function closeEditorSplit() {
  cancelAutoSave(2);
  if (
    store.isEditorSplit &&
    store.pane2FileState &&
    store.monacoEditor2 &&
    !store.pane2FileState.isBinary &&
    store.monaco2LoadedFileKey === `${store.pane2FileState.wsId}:${store.pane2FileState.path}:${store.pane2FileState.etag}` &&
    store.monacoEditor2.getValue() !== store.pane2FileState.originalContent
  ) {
    savePane2File({ keepalive: true });
  }
  store.pane2LoadSeq++;
  store.isEditorSplit = false;
  store.pane2FileState = null;
  store.monaco2LoadedFileKey = null;
  store.scrollSyncLocked = false;
  store.autoReflowedSplit = false;
  const stage = document.getElementById("editor-stage");
  const p1 = document.getElementById("editor-pane-1");
  const p2 = document.getElementById("editor-pane-2");
  const btnSplit = document.getElementById("btn-split-editor");
  const menu = document.getElementById("pane2-file-menu");
  if (stage) {
    stage.classList.remove("is-split", "split-horizontal");
  }
  if (p1) p1.style.flex = "";
  if (p2) { p2.classList.add("hidden"); p2.style.flex = ""; }
  if (btnSplit) btnSplit.classList.remove("active");
  if (menu) menu.classList.remove("open");
  const md2 = document.getElementById("md-preview-2");
  if (md2) { md2.style.display = "none"; md2.srcdoc = ""; }
  const mv2 = document.getElementById("media-viewer-2");
  if (mv2) { mv2.style.display = "none"; mv2.innerHTML = ""; }
  if (store.monacoEditor2) store.monacoEditor2.setValue("");
  setActiveEditorSubpane(1);
  updatePane2DirtyIndicator();
  updateScrollSyncButton();
  if (store.openFileState) {
    const canTogglePreview = Boolean(store.openFileState.isMarkdown || store.openFileState.isSvg || store.openFileState.isSketch);
    document.getElementById("btn-md-preview").style.display = canTogglePreview ? "inline-flex" : "none";
  }
  if (store.monacoEditor) store.monacoEditor.layout();
}

export function toggleEditorSplit() {
  if (store.isEditorSplit) closeEditorSplit();
  else openEditorSplit();
}

export function togglePane2FileMenu(ev) {
  if (ev) ev.stopPropagation();
  const menu = document.getElementById("pane2-file-menu");
  if (!menu) return;
  if (menu.classList.contains("open")) {
    menu.classList.remove("open");
    return;
  }
  menu.innerHTML = "";
  const nav = getCurrentNav();
  const wsId = store.openFileState?.wsId || getActiveWorkspace()?.id;
  const tabs = (nav && nav.tabs) || [];
  if (!tabs.length) {
    menu.innerHTML = '<div class="subpane-file-item" style="color:var(--muted)">No open tabs</div>';
  } else {
    for (const t of tabs) {
      const p = t.payload && t.payload.path;
      if (!p) continue;
      const item = document.createElement("div");
      item.className = "subpane-file-item" + (store.pane2FileState && store.pane2FileState.path === p ? " active" : "");
      item.textContent = t.title;
      item.onclick = async (e) => {
        e.stopPropagation();
        menu.classList.remove("open");
        await loadFileIntoPane2(wsId, p);
      };
      menu.appendChild(item);
    }
  }
  menu.classList.add("open");
}

export function updateDirtyIndicator() {
  const btn = document.getElementById("btn-save-file");
  if (!btn) return;
  if (!store.openFileState || !store.monacoEditor || store.openFileState.isBinary || (store.openFileState.mediaKind && !store.openFileState.isSvg) || (store.openFileState.isSketch && store.openFileState.previewMode)) {
    btn.style.display = "none";
    return;
  }
  const dirty = store.monacoEditor.getValue() !== store.openFileState.originalContent;
  btn.textContent = "Save ●";
  btn.style.display = dirty ? "inline-block" : "none";
  updateMobileChrome();
}

export function cancelAutoSave(paneNum = 0) {
  if ((paneNum === 0 || paneNum === 1) && store.autoSaveTimer1) {
    clearTimeout(store.autoSaveTimer1);
    store.autoSaveTimer1 = null;
  }
  if ((paneNum === 0 || paneNum === 2) && store.autoSaveTimer2) {
    clearTimeout(store.autoSaveTimer2);
    store.autoSaveTimer2 = null;
  }
}

export function scheduleAutoSave(paneNum = 1) {
  cancelAutoSave(paneNum);
  const timer = setTimeout(() => {
    if (paneNum === 1) {
      store.autoSaveTimer1 = null;
      if (
        store.openFileState &&
        store.monacoEditor &&
        !store.openFileState.isBinary &&
        !store.pendingExternalFile &&
        store.monacoEditor.getValue() !== store.openFileState.originalContent
      ) {
        saveCurrentFile();
      }
    } else if (paneNum === 2) {
      store.autoSaveTimer2 = null;
      if (
        store.isEditorSplit &&
        store.pane2FileState &&
        store.monacoEditor2 &&
        !store.pane2FileState.isBinary &&
        store.monaco2LoadedFileKey === `${store.pane2FileState.wsId}:${store.pane2FileState.path}:${store.pane2FileState.etag}` &&
        store.monacoEditor2.getValue() !== store.pane2FileState.originalContent
      ) {
        savePane2File();
      }
    }
  }, 1500);
  if (paneNum === 1) store.autoSaveTimer1 = timer;
  else if (paneNum === 2) store.autoSaveTimer2 = timer;
}

export async function flushUnsavedEditorChanges(opts = {}) {
  cancelAutoSave(0);
  if (save1InFlight) await save1InFlight;
  if (
    store.openFileState &&
    store.monacoEditor &&
    !store.openFileState.isBinary &&
    !store.pendingExternalFile &&
    store.monacoLoadedFileKey === `${store.openFileState.wsId}:${store.openFileState.path}:${store.openFileState.etag}` &&
    store.monacoEditor.getValue() !== store.openFileState.originalContent
  ) {
    await saveCurrentFile(opts);
  }
  if (save2InFlight) await save2InFlight;
  if (
    store.isEditorSplit &&
    store.pane2FileState &&
    store.monacoEditor2 &&
    !store.pane2FileState.isBinary &&
    store.monaco2LoadedFileKey === `${store.pane2FileState.wsId}:${store.pane2FileState.path}:${store.pane2FileState.etag}` &&
    store.monacoEditor2.getValue() !== store.pane2FileState.originalContent
  ) {
    await savePane2File(opts);
  }
}

export async function saveCurrentFile(opts = {}) {
  cancelAutoSave(1);
  if (save1InFlight) {
    await save1InFlight;
    if (!store.openFileState || !store.monacoEditor || store.monacoEditor.getValue() === store.openFileState.originalContent) {
      return;
    }
  }
  if (!store.openFileState || !store.monacoEditor || store.openFileState.isBinary) return;
  const snapWsId = store.openFileState.wsId;
  const snapPath = store.openFileState.path;
  const snapEtag = store.openFileState.etag;
  const expectedKey = `${snapWsId}:${snapPath}:${snapEtag}`;
  if (store.monacoLoadedFileKey !== expectedKey) return;
  const content = store.monacoEditor.getValue();
  const bodyStr = JSON.stringify({ path: snapPath, etag: snapEtag, content });
  const runSave = (async () => {
    try {
      const updated = await api(`/api/v1/workspaces/${snapWsId}/file`, {
        method: "PUT",
        body: bodyStr,
        keepalive: Boolean(opts.keepalive && bodyStr.length < 60000),
      });
      if (
        !store.openFileState ||
        store.openFileState.wsId !== snapWsId ||
        store.openFileState.path !== snapPath ||
        store.openFileState.etag !== snapEtag
      ) {
        return;
      }
      store.openFileState.etag = updated.etag;
      store.openFileState.sizeBytes = updated.size_bytes;
      store.openFileState.originalContent = updated.content;
      store.monacoLoadedFileKey = `${snapWsId}:${snapPath}:${updated.etag}`;
      store.pendingExternalFile = null;
      const banner = document.getElementById("file-sync-banner");
      if (banner) banner.classList.remove("open");
      if (store.openFileState.isSvg && store.openFileState.previewMode) {
        applyOpenFileToEditor();
      }
      if (isSameSplitFile() && store.pane2FileState) {
        store.pane2FileState.etag = updated.etag;
        store.pane2FileState.sizeBytes = updated.size_bytes;
        store.pane2FileState.originalContent = updated.content;
        applyPane2ToEditor();
      }
      updateDirtyIndicator();
    } catch (e) {
      if (!opts.keepalive) alert("Save failed (possible concurrent agent edit): " + e.message);
    } finally {
      save1InFlight = null;
    }
  })();
  save1InFlight = runSave;
  await runSave;
}

