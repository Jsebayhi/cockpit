import { store } from "./state.js";
import { api, getActiveNavContext } from "./api.js";
import { clearEditor, renderTabs } from "./editor.js";
import { formatBytes, mediaRawUrl, renderTree } from "./files.js";
import { escapeHtml } from "./modals.js";
import { loadFileIntoEditor, openImageInSketchpad } from "./sketchpad.js";
import { closeEditorSplit, flushUnsavedEditorChanges } from "./split-markdown.js";
import { renderWebTabViewer } from "./web-tabs.js";

export async function focusTabInCurrentContext(tabId, wsId, filePathOrTab) {
  await flushUnsavedEditorChanges();
  const tabObj = (filePathOrTab && typeof filePathOrTab === "object") ? filePathOrTab : null;
  const filePath = tabObj ? tabObj.payload?.path : filePathOrTab;
  const nav = getActiveNavContext();
  if (nav) {
    nav.active_tab = tabId;
    renderTabs(nav, wsId || nav.workspace_id);
    await api(`/api/v1/navigation-contexts/${nav.id}/tabs/${tabId}/focus`, { method: "POST" });
  }
  if (tabObj && tabObj.payload && tabObj.payload.kind === "web") {
    renderWebTabViewer(tabObj);
  } else if (filePath && wsId) {
    await loadFileIntoEditor(wsId, filePath);
  }
  renderTree();
}

export async function syncEditorToCurrentNav(wsId, nav) {
  renderTabs(nav, wsId);
  const tabs = (nav && nav.tabs) || [];
  if (store.isEditorSplit && store.pane2FileState) {
    const stillPresent = store.pane2FileState.wsId === wsId && tabs.some((t) => t.payload && t.payload.path === store.pane2FileState.path);
    if (!stillPresent) closeEditorSplit();
  }
  const activeTab = tabs.find((t) => t.id === nav?.active_tab) || null;
  if (activeTab && activeTab.payload && activeTab.payload.kind === "web") {
    renderWebTabViewer(activeTab);
  } else if (activeTab && activeTab.payload && activeTab.payload.path && wsId) {
    if (!store.openFileState || store.openFileState.wsId !== wsId || store.openFileState.path !== activeTab.payload.path) {
      await loadFileIntoEditor(wsId, activeTab.payload.path).catch(() => clearEditor());
    }
  } else {
    clearEditor();
  }
  renderTree();
}

export async function fetchMediaMetadata(wsId, filePath) {
  const res = await fetch(`/api/v1/workspaces/${wsId}/file/raw?path=${encodeURIComponent(filePath)}`, {
    method: "HEAD",
    cache: "no-store",
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return {
    etag: (res.headers.get("etag") || "").replace(/^"|"$/g, ""),
    size_bytes: parseInt(res.headers.get("content-length") || "0", 10) || 0,
  };
}

export function renderMediaViewer(containerId, fileState) {
  const el = document.getElementById(containerId);
  if (!el || !fileState) return;
  const url = mediaRawUrl(fileState.wsId, fileState.path, fileState.etag);
  const fileName = fileState.path.split("/").pop() || fileState.path;
  const sizeStr = fileState.sizeBytes ? formatBytes(fileState.sizeBytes) : "";

  if (fileState.mediaKind === "pdf") {
    el.innerHTML = "";
    const tb = document.createElement("div");
    tb.className = "media-toolbar";
    tb.innerHTML = `
      <div class="media-toolbar-group">
        <span>📕 PDF</span>
        ${sizeStr ? `<span>· ${escapeHtml(sizeStr)}</span>` : ""}
      </div>
      <div class="media-toolbar-group">
        <a class="xs-btn" style="text-decoration:none;color:var(--text)" href="${escapeHtml(url)}" target="_blank" rel="noopener noreferrer">↗ Open in Tab</a>
        <a class="xs-btn" style="text-decoration:none;color:var(--text)" href="${escapeHtml(url)}" download="${escapeHtml(fileName)}">⬇ Download</a>
      </div>
    `;
    const frame = document.createElement("iframe");
    frame.className = "pdf-frame";
    frame.title = `PDF: ${fileName}`;
    frame.src = url;
    el.appendChild(tb);
    el.appendChild(frame);
    el.style.display = "flex";
    return;
  }

  // Image viewer with Zoom / Fit / Checkerboard-Light-Dark background
  if (!fileState.imgZoom) fileState.imgZoom = 100;
  if (typeof fileState.imgFit !== "boolean") fileState.imgFit = true;
  if (!fileState.imgBg) fileState.imgBg = "checker";

  el.innerHTML = "";
  const tb = document.createElement("div");
  tb.className = "media-toolbar";
  const dimSpan = document.createElement("span");
  dimSpan.className = "media-dims";
  dimSpan.textContent = sizeStr || "Loading…";

  const leftGroup = document.createElement("div");
  leftGroup.className = "media-toolbar-group";
  leftGroup.innerHTML = `<span>🖼️</span>`;
  leftGroup.appendChild(dimSpan);

  const rightGroup = document.createElement("div");
  rightGroup.className = "media-toolbar-group";

  const btnOut = document.createElement("button");
  btnOut.type = "button"; btnOut.className = "xs-btn"; btnOut.textContent = "−"; btnOut.title = "Zoom out";
  const btnPct = document.createElement("button");
  btnPct.type = "button"; btnPct.className = "xs-btn"; btnPct.title = "Reset to 100%";
  const btnIn = document.createElement("button");
  btnIn.type = "button"; btnIn.className = "xs-btn"; btnIn.textContent = "+"; btnIn.title = "Zoom in";
  const btnFit = document.createElement("button");
  btnFit.type = "button"; btnFit.className = "xs-btn"; btnFit.textContent = "Fit"; btnFit.title = "Toggle Fit to Pane";
  const btnBg = document.createElement("button");
  btnBg.type = "button"; btnBg.className = "xs-btn"; btnBg.textContent = "▦ Bg"; btnBg.title = "Cycle background (checker / dark / light)";
  const openLink = document.createElement("a");
  openLink.className = "xs-btn"; openLink.style.textDecoration = "none"; openLink.style.color = "var(--text)";
  openLink.href = url; openLink.target = "_blank"; openLink.rel = "noopener noreferrer"; openLink.textContent = "↗ Open";

  if (containerId === "media-viewer" && !fileState.isSvg) {
    const btnAnnotate = document.createElement("button");
    btnAnnotate.type = "button"; btnAnnotate.className = "xs-btn"; btnAnnotate.textContent = "✏️ Annotate";
    btnAnnotate.title = "Draw arrows, boxes, or freehand notes on this image";
    btnAnnotate.onclick = () => openImageInSketchpad(fileState);
    rightGroup.append(btnOut, btnPct, btnIn, btnFit, btnBg, btnAnnotate, openLink);
  } else {
    rightGroup.append(btnOut, btnPct, btnIn, btnFit, btnBg, openLink);
  }
  tb.append(leftGroup, rightGroup);

  const stage = document.createElement("div");
  stage.className = `media-stage bg-${fileState.imgBg}` + (fileState.imgFit ? " fit-mode" : "");
  const img = document.createElement("img");
  img.alt = fileName;
  img.src = url;

  const applyImgScale = () => {
    stage.className = `media-stage bg-${fileState.imgBg}` + (fileState.imgFit ? " fit-mode" : "");
    btnFit.classList.toggle("active", fileState.imgFit);
    btnPct.textContent = `${fileState.imgZoom}%`;
    if (fileState.imgFit) {
      img.style.width = "";
      img.style.height = "";
    } else if (img.naturalWidth > 0) {
      img.style.width = `${Math.round((img.naturalWidth * fileState.imgZoom) / 100)}px`;
      img.style.height = "auto";
    }
  };

  img.onload = () => {
    const dims = `${img.naturalWidth} × ${img.naturalHeight}`;
    dimSpan.textContent = sizeStr ? `${dims} · ${sizeStr}` : dims;
    applyImgScale();
  };
  img.onerror = () => {
    dimSpan.textContent = "Failed to load image";
  };

  btnOut.onclick = () => { fileState.imgFit = false; fileState.imgZoom = Math.max(25, fileState.imgZoom - 25); applyImgScale(); };
  btnIn.onclick = () => { fileState.imgFit = false; fileState.imgZoom = Math.min(400, fileState.imgZoom + 25); applyImgScale(); };
  btnPct.onclick = () => { fileState.imgFit = false; fileState.imgZoom = 100; applyImgScale(); };
  btnFit.onclick = () => { fileState.imgFit = !fileState.imgFit; applyImgScale(); };
  btnBg.onclick = () => {
    const order = ["checker", "dark", "light"];
    fileState.imgBg = order[(order.indexOf(fileState.imgBg) + 1) % order.length];
    applyImgScale();
  };
  stage.addEventListener("wheel", (ev) => {
    if (!ev.ctrlKey) return;
    ev.preventDefault();
    fileState.imgFit = false;
    fileState.imgZoom = Math.max(25, Math.min(400, fileState.imgZoom + (ev.deltaY < 0 ? 25 : -25)));
    applyImgScale();
  }, { passive: false });

  applyImgScale();
  stage.appendChild(img);
  el.append(tb, stage);
  el.style.display = "flex";
}

