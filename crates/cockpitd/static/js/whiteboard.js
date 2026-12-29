import { isMobileViewport, store } from "./state.js";
import { api, getActiveSession, getActiveWorkspace, refreshState } from "./api.js";
import { reloadTree } from "./files.js";
import { setMobilePane } from "./app.js";
import { openMobileSheet, closeMobileSheet } from "./mobile.js";
import { escapeHtml } from "./utils.js";
import { createSketchCanvas } from "./sketchpad.js";
import { setMobileDockExpanded } from "./terminal.js";
import { attachWhiteboardVersionToAcp } from "./acp.js";

function sessionSupportsWhiteboard(sess) {
  return Boolean(sess && (sess.kind === "acp" || sess.supports_image_paste));
}

const wbState = {
  open: false,
  sessionId: null,
  meta: null, // { latest_version, versions, supports_image_paste, effective_paste_mode }
  canvasCtrl: null,
  activeVersion: 0, // 0 = blank/draft, >0 = loaded from saved version vN
  inspectingVersion: null, // >0 when viewing historical version read-only
  draftSnapshotBeforeInspect: null,
  historyExpanded: false,
  editorWasHidden: false,
  popoverOpen: null, // "shapes" | "style" | null
  metaCache: new Map(), // sessionId -> latest_version
  seq: 0,
  isSaving: false,
};

function draftStorageKey(sessionId) {
  return `cockpit.wb.draft.${sessionId}`;
}

function loadLocalDraft(sessionId) {
  try {
    const raw = localStorage.getItem(draftStorageKey(sessionId));
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (parsed && Array.isArray(parsed.elements)) return parsed;
  } catch (_) {}
  return null;
}

function saveLocalDraft(sessionId, doc, baseVersion) {
  if (!sessionId) return;
  try {
    localStorage.setItem(
      draftStorageKey(sessionId),
      JSON.stringify({ ...doc, baseVersion: baseVersion || 0 })
    );
  } catch (_) {}
}

function clearLocalDraft(sessionId) {
  if (!sessionId) return;
  try {
    localStorage.removeItem(draftStorageKey(sessionId));
  } catch (_) {}
}

function blobToBase64(blob) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      const res = String(reader.result || "");
      const idx = res.indexOf(",");
      resolve(idx >= 0 ? res.slice(idx + 1) : res);
    };
    reader.onerror = () => reject(new Error("Failed to encode PNG"));
    reader.readAsDataURL(blob);
  });
}

function formatRelTime(epochSecs) {
  if (!epochSecs) return "";
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - epochSecs);
  if (diff < 60) return "just now";
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

function flashStatus(msg) {
  const st = document.getElementById("status-text");
  if (st) {
    const prev = st.textContent;
    st.textContent = msg;
    setTimeout(() => {
      if (st.textContent === msg) st.textContent = prev || "Ready";
    }, 2600);
  }
  if (isMobileViewport()) {
    const toast = document.getElementById("mob-zoom-toast");
    if (toast) {
      toast.textContent = msg;
      toast.classList.add("visible");
      clearTimeout(toast._wbTimer);
      toast._wbTimer = setTimeout(() => toast.classList.remove("visible"), 1800);
    }
  }
}

export function updateWhiteboardButton() {
  const sess = getActiveSession();
  const enabled = sessionSupportsWhiteboard(sess);
  const desktopBtn = document.getElementById("btn-whiteboard");
  const drawBtn = document.getElementById("btn-mob-draw");
  const slashPrimary = document.getElementById("btn-mob-slash-primary");
  const photoBtn = document.getElementById("btn-mob-photo");
  const extraSlash = document.getElementById("btn-mob-extra-slash");
  const extraPipe = document.getElementById("btn-mob-extra-pipe");
  const extraTilde = document.getElementById("btn-mob-extra-tilde");
  const badge = document.getElementById("wb-btn-badge");

  if (desktopBtn) desktopBtn.style.display = enabled ? "inline-flex" : "none";
  if (drawBtn) drawBtn.style.display = enabled ? "" : "none";
  if (slashPrimary) slashPrimary.style.display = enabled ? "none" : "";
  if (photoBtn) photoBtn.style.display = enabled ? "" : "none";
  if (extraSlash) extraSlash.style.display = enabled ? "" : "none";
  if (extraPipe) extraPipe.style.display = enabled ? "none" : "";
  if (extraTilde) extraTilde.style.display = enabled ? "none" : "";

  if (enabled && sess && badge) {
    const v = wbState.metaCache.get(sess.id);
    if (v && v > 0) {
      badge.textContent = `v${v}`;
      badge.style.display = "inline-block";
    } else {
      badge.style.display = "none";
    }
  }
}

export async function refreshWhiteboardMetaForActiveSession() {
  const sess = getActiveSession();
  if (!sessionSupportsWhiteboard(sess)) {
    updateWhiteboardButton();
    return;
  }
  try {
    const meta = await api(`/api/v1/sessions/${sess.id}/whiteboard`);
    wbState.metaCache.set(sess.id, meta.latest_version || 0);
  } catch (_) {}
  updateWhiteboardButton();
}

export async function toggleSessionImagePaste(sessionId, nextEnabled) {
  await api(`/api/v1/sessions/${sessionId}/image-paste`, {
    method: "PATCH",
    body: JSON.stringify({ supports_image_paste: Boolean(nextEnabled) }),
  });
  await refreshState();
  updateWhiteboardButton();
  flashStatus(nextEnabled ? "🎨 Whiteboard enabled for session" : "Whiteboard hidden for session");
}

function getOverlayRoot() {
  return document.getElementById("wb-overlay");
}

function updateHeaderState() {
  const pill = document.getElementById("wb-state-pill");
  const verBtn = document.getElementById("wb-ver-pill");
  const inspectBar = document.getElementById("wb-inspect-bar");
  const inspectLabel = document.getElementById("wb-inspect-label");
  const validateBtn = document.getElementById("wb-btn-validate");
  const clearBtn = document.getElementById("wb-btn-clear");
  const histToggle = document.getElementById("wb-hist-toggle");

  const latest = wbState.meta ? wbState.meta.latest_version : 0;
  const count = wbState.meta && wbState.meta.versions ? wbState.meta.versions.length : 0;

  if (verBtn) {
    verBtn.textContent = latest > 0 ? `v${latest} ▾` : "v0 ▾";
    verBtn.disabled = count === 0;
  }
  if (histToggle) {
    histToggle.textContent = `History (${count}) ${wbState.historyExpanded ? "▴" : "▾"}`;
  }

  if (wbState.inspectingVersion) {
    if (pill) pill.textContent = `Viewing v${wbState.inspectingVersion} (Read-only)`;
    if (inspectBar) inspectBar.style.display = "flex";
    if (inspectLabel) inspectLabel.textContent = `Inspecting v${wbState.inspectingVersion}`;
    if (validateBtn) validateBtn.style.display = "none";
    if (clearBtn) clearBtn.style.display = "none";
  } else {
    if (inspectBar) inspectBar.style.display = "none";
    if (validateBtn) validateBtn.style.display = "inline-flex";
    if (clearBtn) clearBtn.style.display = "inline-flex";
    const dirty = wbState.canvasCtrl ? wbState.canvasCtrl.isDirty() : false;
    const hasEls = wbState.canvasCtrl ? wbState.canvasCtrl.getDoc().elements.length > 0 : false;
    if (pill) {
      if (!hasEls && !dirty) {
        pill.textContent = "Blank";
      } else if (dirty) {
        pill.textContent = wbState.activeVersion > 0 ? `Draft (from v${wbState.activeVersion})` : "Draft";
      } else if (wbState.activeVersion > 0) {
        pill.textContent = `v${wbState.activeVersion} (Saved)`;
      } else {
        pill.textContent = "Draft";
      }
    }
  }
}

function renderDesktopHistoryRail() {
  const rail = document.getElementById("wb-history-rail");
  const list = document.getElementById("wb-history-list");
  if (!rail || !list) return;
  rail.classList.toggle("expanded", wbState.historyExpanded);
  list.innerHTML = "";
  const versions = (wbState.meta && wbState.meta.versions ? [...wbState.meta.versions] : []).reverse();
  if (!versions.length) {
    const empty = document.createElement("div");
    empty.className = "wb-history-empty";
    empty.textContent = "No validated snapshots yet. Draw and click ✓ Paste.";
    list.appendChild(empty);
    return;
  }
  for (const v of versions) {
    const card = document.createElement("button");
    card.type = "button";
    card.className = "wb-thumb-card" + (wbState.inspectingVersion === v.version ? " active" : "");
    card.dataset.wbVersion = String(v.version);
    const imgUrl = `/api/v1/sessions/${wbState.sessionId}/whiteboard/versions/${v.version}/image`;
    card.innerHTML = `
      <img src="${escapeHtml(imgUrl)}" alt="v${v.version}" loading="lazy" />
      <div class="wb-thumb-meta">
        <span>v${v.version}</span>
        <span>${escapeHtml(formatRelTime(v.created_at_secs))}</span>
      </div>
    `;
    card.addEventListener("click", () => inspectVersion(v.version));
    list.appendChild(card);
  }
}

async function inspectVersion(version) {
  if (!wbState.sessionId || !wbState.canvasCtrl) return;
  const targetSess = wbState.sessionId;
  const seq = ++wbState.seq;
  if (!wbState.inspectingVersion) {
    wbState.draftSnapshotBeforeInspect = {
      doc: wbState.canvasCtrl.getDoc(),
      dirty: wbState.canvasCtrl.isDirty(),
      activeVersion: wbState.activeVersion,
    };
  }
  try {
    const doc = await api(`/api/v1/sessions/${targetSess}/whiteboard/versions/${version}/doc`);
    if (seq !== wbState.seq || !wbState.open || wbState.sessionId !== targetSess || !wbState.canvasCtrl) return;
    wbState.inspectingVersion = version;
    wbState.canvasCtrl.loadDoc(doc, { markDirty: false });
    wbState.canvasCtrl.setReadOnly(true);
    updateHeaderState();
    renderDesktopHistoryRail();
  } catch (e) {
    alert(`Failed to load v${version}: ${e.message}`);
  }
}

export async function repasteVersion(version) {
  if (!wbState.sessionId || wbState.isSaving) return;
  const targetSess = wbState.sessionId;
  const v = version || wbState.inspectingVersion;
  if (!v) return;
  wbState.isSaving = true;
  try {
    const sess = (store.appState.sessions || []).find((s) => s.id === targetSess);
    if (sess && sess.kind === "acp") {
      attachWhiteboardVersionToAcp(targetSess, v);
      if (wbState.open && wbState.sessionId === targetSess) {
        closeWhiteboard();
      }
      const acpInput = document.getElementById("acp-composer-input");
      if (acpInput) acpInput.focus();
      flashStatus(`✓ Attached Board v${v}`);
      return;
    }
    await api(`/api/v1/sessions/${targetSess}/whiteboard/versions/${v}/paste`, {
      method: "POST",
    });
    if (wbState.open && wbState.sessionId === targetSess) {
      closeWhiteboard();
    }
    if (isMobileViewport()) {
      setMobilePane("terminal");
    } else if (store.term) {
      store.term.focus();
    }
    flashStatus(`✓ Pasted Board v${v}`);
  } catch (e) {
    alert(`Failed to paste v${v}: ${e.message}`);
  } finally {
    wbState.isSaving = false;
  }
}

export function editFromInspectedVersion() {
  if (!wbState.inspectingVersion || !wbState.canvasCtrl) return;
  const fromVer = wbState.inspectingVersion;
  const doc = wbState.canvasCtrl.getDoc();
  wbState.inspectingVersion = null;
  wbState.draftSnapshotBeforeInspect = null;
  wbState.activeVersion = fromVer;
  wbState.canvasCtrl.setReadOnly(false);
  wbState.canvasCtrl.loadDoc(doc, { markDirty: true });
  saveLocalDraft(wbState.sessionId, doc, fromVer);
  updateHeaderState();
  renderDesktopHistoryRail();
}

export function backToWhiteboardDraft() {
  if (!wbState.inspectingVersion || !wbState.canvasCtrl) return;
  const snap = wbState.draftSnapshotBeforeInspect;
  wbState.inspectingVersion = null;
  wbState.draftSnapshotBeforeInspect = null;
  wbState.canvasCtrl.setReadOnly(false);
  if (snap) {
    wbState.activeVersion = snap.activeVersion || 0;
    wbState.canvasCtrl.loadDoc(snap.doc, { markDirty: snap.dirty });
  }
  updateHeaderState();
  renderDesktopHistoryRail();
}

export function openMobileVersionSheet() {
  if (!wbState.meta || !wbState.meta.versions || !wbState.meta.versions.length) return;
  const versions = [...wbState.meta.versions].reverse();
  openMobileSheet("Whiteboard History", `${versions.length} version(s)`, (body) => {
    const grid = document.createElement("div");
    grid.className = "wb-mob-grid";
    for (const v of versions) {
      const card = document.createElement("button");
      card.type = "button";
      card.className = "wb-mob-card";
      const imgUrl = `/api/v1/sessions/${wbState.sessionId}/whiteboard/versions/${v.version}/image`;
      card.innerHTML = `
        <img src="${escapeHtml(imgUrl)}" alt="v${v.version}" loading="lazy" />
        <div class="wb-mob-card-ftr">
          <strong>v${v.version}</strong>
          <span>${escapeHtml(formatRelTime(v.created_at_secs))}</span>
        </div>
      `;
      card.onclick = () => {
        closeMobileSheet();
        inspectVersion(v.version);
      };
      grid.appendChild(card);
    }
    body.appendChild(grid);
  });
}

export function clearWhiteboardCanvas() {
  if (!wbState.canvasCtrl || wbState.inspectingVersion) return;
  wbState.canvasCtrl.clear();
  wbState.activeVersion = 0;
  saveLocalDraft(wbState.sessionId, wbState.canvasCtrl.getDoc(), 0);
  updateHeaderState();
}

export async function validateAndPasteWhiteboard() {
  if (!wbState.sessionId || !wbState.canvasCtrl || wbState.inspectingVersion || wbState.isSaving) return;
  const targetSess = wbState.sessionId;
  const btn = document.getElementById("wb-btn-validate");
  wbState.isSaving = true;
  if (btn) btn.disabled = true;
  try {
    const isDirty = wbState.canvasCtrl.isDirty();
    if (!isDirty && wbState.activeVersion > 0) {
      wbState.isSaving = false;
      await repasteVersion(wbState.activeVersion);
      return;
    }
    const blob = await wbState.canvasCtrl.exportPngBlob();
    if (!blob) throw new Error("Failed to encode PNG");
    const png_base64 = await blobToBase64(blob);
    const doc = wbState.canvasCtrl.getDoc();
    const expected_version = wbState.meta ? wbState.meta.latest_version : 0;
    const targetSessionObj = (store.appState.sessions || []).find((s) => s.id === targetSess);
    const isAcp = Boolean(targetSessionObj && targetSessionObj.kind === "acp");
    const res = await api(`/api/v1/sessions/${targetSess}/whiteboard/versions`, {
      method: "POST",
      body: JSON.stringify({
        doc,
        png_base64,
        expected_version,
        paste: !isAcp,
      }),
    });
    clearLocalDraft(targetSess);
    wbState.metaCache.set(targetSess, res.version.version);
    updateWhiteboardButton();
    if (wbState.open && wbState.sessionId === targetSess) {
      if (wbState.canvasCtrl) wbState.canvasCtrl.markSaved();
      wbState.activeVersion = res.version.version;
      closeWhiteboard();
    }
    if (isAcp) {
      attachWhiteboardVersionToAcp(targetSess, res.version.version);
      const acpInput = document.getElementById("acp-composer-input");
      if (acpInput) acpInput.focus();
      flashStatus(`✓ Attached Board v${res.version.version}`);
      return;
    }
    if (isMobileViewport()) {
      setMobilePane("terminal");
    } else if (store.term) {
      store.term.focus();
    }
    flashStatus(`✓ Pasted Board v${res.version.version}`);
  } catch (e) {
    alert(`Whiteboard paste failed: ${e.message}`);
  } finally {
    wbState.isSaving = false;
    if (btn) btn.disabled = false;
  }
}

export async function saveWhiteboardToWorkspace() {
  const ws = getActiveWorkspace();
  if (!ws || !wbState.canvasCtrl) {
    alert("Select an active workspace first.");
    return;
  }
  const d = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
  let base = `sketches/whiteboard-${stamp}`;
  if ((ws.extra_roots || []).length > 0) {
    const firstSlug = (ws.root_path || "").split("/").filter(Boolean).pop() || "root";
    base = `${firstSlug}/${base}`;
  }
  try {
    const pngBlob = await wbState.canvasCtrl.exportPngBlob();
    if (!pngBlob) throw new Error("Failed to encode PNG");
    const pngRes = await fetch(
      `/api/v1/workspaces/${ws.id}/file/raw?path=${encodeURIComponent(`${base}.png`)}`,
      { method: "PUT", headers: { "Content-Type": "image/png" }, body: pngBlob }
    );
    if (!pngRes.ok) throw new Error(`HTTP ${pngRes.status}`);
    await api(`/api/v1/workspaces/${ws.id}/fs/file`, {
      method: "POST",
      body: JSON.stringify({
        path: `${base}.sketch.json`,
        content: JSON.stringify(wbState.canvasCtrl.getDoc(), null, 2),
      }),
    });
    await reloadTree();
    flashStatus(`💾 Saved to ${base}.png`);
  } catch (e) {
    alert(`Save to workspace failed: ${e.message}`);
  }
}

function syncWhiteboardToolbarUi() {
  const overlay = getOverlayRoot();
  if (!overlay || !wbState.canvasCtrl) return;
  const st = wbState.canvasCtrl.state;
  overlay.querySelectorAll("[data-wb-tool]").forEach((b) => b.classList.toggle("active", b.dataset.wbTool === st.tool));
  overlay.querySelectorAll("[data-wb-color]").forEach((b) => b.classList.toggle("active", b.dataset.wbColor === st.color));
  overlay.querySelectorAll("[data-wb-width]").forEach((b) => b.classList.toggle("active", Number(b.dataset.wbWidth) === st.strokeWidth));
}

function buildWhiteboardToolbarBindings() {
  const overlay = getOverlayRoot();
  if (!overlay) return;
  const toolBtns = overlay.querySelectorAll("[data-wb-tool]");
  const setToolUi = (tool) => {
    toolBtns.forEach((b) => b.classList.toggle("active", b.dataset.wbTool === tool));
    if (wbState.canvasCtrl) wbState.canvasCtrl.setTool(tool);
    closePopovers();
  };
  toolBtns.forEach((btn) => {
    btn.onclick = () => setToolUi(btn.dataset.wbTool);
  });

  const colorBtns = overlay.querySelectorAll("[data-wb-color]");
  colorBtns.forEach((btn) => {
    btn.onclick = () => {
      colorBtns.forEach((b) => b.classList.toggle("active", b.dataset.wbColor === btn.dataset.wbColor));
      if (wbState.canvasCtrl) wbState.canvasCtrl.setColor(btn.dataset.wbColor);
      closePopovers();
    };
  });

  const widthBtns = overlay.querySelectorAll("[data-wb-width]");
  widthBtns.forEach((btn) => {
    btn.onclick = () => {
      widthBtns.forEach((b) => b.classList.toggle("active", b.dataset.wbWidth === btn.dataset.wbWidth));
      if (wbState.canvasCtrl) wbState.canvasCtrl.setStrokeWidth(Number(btn.dataset.wbWidth));
      closePopovers();
    };
  });
  syncWhiteboardToolbarUi();
}

function closePopovers() {
  wbState.popoverOpen = null;
  document.querySelectorAll(".wb-popover").forEach((p) => p.classList.remove("open"));
}

export function toggleWhiteboardPopover(name) {
  const target = document.getElementById(`wb-pop-${name}`);
  if (!target) return;
  const opening = !target.classList.contains("open");
  closePopovers();
  if (opening) {
    target.classList.add("open");
    wbState.popoverOpen = name;
  }
}

export function toggleWhiteboardHistoryRail() {
  wbState.historyExpanded = !wbState.historyExpanded;
  updateHeaderState();
  renderDesktopHistoryRail();
}

export function isWhiteboardOpen() {
  return wbState.open;
}

export function onActiveSessionChanged(sessionId) {
  if (wbState.open && wbState.sessionId !== sessionId) {
    closeWhiteboard();
  }
}

export async function openWhiteboard() {
  setMobileDockExpanded(false);
  const sess = getActiveSession();
  if (!sess) return;
  if (!sessionSupportsWhiteboard(sess)) {
    alert("Whiteboard is disabled for this session profile.");
    return;
  }
  const overlay = getOverlayRoot();
  const host = document.getElementById("wb-canvas-host");
  if (!overlay || !host) return;

  if (wbState.open && wbState.sessionId === sess.id) {
    return;
  }
  if (wbState.canvasCtrl) {
    wbState.canvasCtrl.destroy();
    wbState.canvasCtrl = null;
  }

  wbState.open = true;
  wbState.sessionId = sess.id;
  wbState.inspectingVersion = null;
  wbState.draftSnapshotBeforeInspect = null;
  wbState.historyExpanded = false;
  const targetSess = sess.id;
  const seq = ++wbState.seq;

  // Reparent #wb-overlay to document.body on mobile (since #pane-editor has display:none when Terminal is active)
  // and back into #pane-editor on desktop so it docks side-by-side with #pane-terminal.
  const mobile = isMobileViewport();
  const paneEditor = document.getElementById("pane-editor");
  const targetParent = mobile ? document.body : paneEditor;
  if (targetParent && overlay.parentElement !== targetParent) {
    targetParent.appendChild(overlay);
  }
  if (!mobile && paneEditor) {
    wbState.editorWasHidden = paneEditor.classList.contains("hidden");
    if (wbState.editorWasHidden) {
      paneEditor.classList.remove("hidden");
    }
  } else {
    wbState.editorWasHidden = false;
  }
  overlay.style.display = "flex";

  let meta = { latest_version: 0, versions: [], supports_image_paste: true };
  try {
    meta = await api(`/api/v1/sessions/${targetSess}/whiteboard`);
  } catch (_) {}
  if (seq !== wbState.seq || !wbState.open || wbState.sessionId !== targetSess) return;
  wbState.meta = meta;
  wbState.metaCache.set(targetSess, meta.latest_version || 0);
  updateWhiteboardButton();

  let initialDoc = { version: 1, paper: "dark", elements: [] };
  let startDirty = false;
  let baseVersion = 0;

  const localDraft = loadLocalDraft(targetSess);
  if (localDraft) {
    initialDoc = localDraft;
    baseVersion = localDraft.baseVersion || 0;
    startDirty = localDraft.elements.length > 0;
  } else if (meta.latest_version > 0) {
    try {
      initialDoc = await api(
        `/api/v1/sessions/${targetSess}/whiteboard/versions/${meta.latest_version}/doc`
      );
      baseVersion = meta.latest_version;
    } catch (_) {}
  }
  if (seq !== wbState.seq || !wbState.open || wbState.sessionId !== targetSess) return;

  wbState.activeVersion = baseVersion;
  wbState.canvasCtrl = createSketchCanvas(host, {
    initialDoc,
    onChange: () => {
      if (!wbState.inspectingVersion && wbState.canvasCtrl) {
        if (wbState.canvasCtrl.isDirty()) {
          saveLocalDraft(wbState.sessionId, wbState.canvasCtrl.getDoc(), wbState.activeVersion);
        }
        updateHeaderState();
      }
    },
  });
  if (startDirty) {
    wbState.canvasCtrl.state.dirty = true;
  }

  buildWhiteboardToolbarBindings();
  updateHeaderState();
  renderDesktopHistoryRail();
}

export function closeWhiteboard() {
  wbState.seq++;
  const overlay = getOverlayRoot();
  const paneEditor = document.getElementById("pane-editor");
  if (overlay) {
    overlay.style.display = "none";
    if (paneEditor && overlay.parentElement !== paneEditor) {
      paneEditor.appendChild(overlay);
    }
  }
  if (wbState.canvasCtrl) {
    wbState.canvasCtrl.destroy();
    wbState.canvasCtrl = null;
  }
  if (wbState.editorWasHidden && paneEditor) {
    paneEditor.classList.add("hidden");
  }
  closePopovers();
  wbState.open = false;
  wbState.inspectingVersion = null;
  wbState.draftSnapshotBeforeInspect = null;
}

export function toggleWhiteboard() {
  if (wbState.open) closeWhiteboard();
  else openWhiteboard();
}

export function whiteboardUndo() {
  if (wbState.canvasCtrl && !wbState.inspectingVersion) wbState.canvasCtrl.undo();
}

export function whiteboardRedo() {
  if (wbState.canvasCtrl && !wbState.inspectingVersion) wbState.canvasCtrl.redo();
}

export function whiteboardTogglePaper() {
  if (wbState.canvasCtrl && !wbState.inspectingVersion) {
    wbState.canvasCtrl.togglePaper();
    syncWhiteboardToolbarUi();
  }
}

function downscalePhotoToDataUrl(file, maxEdge = 1600) {
  return new Promise((resolve, reject) => {
    const objUrl = URL.createObjectURL(file);
    const img = new Image();
    img.onload = () => {
      try {
        const w = img.naturalWidth || 1;
        const h = img.naturalHeight || 1;
        const scale = Math.min(1, maxEdge / Math.max(w, h));
        const cw = Math.max(1, Math.round(w * scale));
        const ch = Math.max(1, Math.round(h * scale));
        const c = document.createElement("canvas");
        c.width = cw;
        c.height = ch;
        const g = c.getContext("2d");
        g.drawImage(img, 0, 0, cw, ch);
        resolve(c.toDataURL("image/jpeg", 0.88));
      } catch (err) {
        reject(err);
      } finally {
        URL.revokeObjectURL(objUrl);
      }
    };
    img.onerror = () => {
      URL.revokeObjectURL(objUrl);
      reject(new Error("Invalid image file"));
    };
    img.src = objUrl;
  });
}

export function triggerWhiteboardPhotoPick() {
  setMobileDockExpanded(false);
  const sess = getActiveSession();
  if (!sessionSupportsWhiteboard(sess)) {
    alert("Image pasting is disabled for this session profile.");
    return;
  }
  const inp = document.getElementById("wb-photo-input");
  if (inp) inp.click();
}

const wbPhotoInputEl = document.getElementById("wb-photo-input");
if (wbPhotoInputEl) {
  wbPhotoInputEl.addEventListener("change", async () => {
    const file = wbPhotoInputEl.files && wbPhotoInputEl.files[0];
    wbPhotoInputEl.value = "";
    if (!file) return;
    try {
      const dataUrl = await downscalePhotoToDataUrl(file);
      await openWhiteboard();
      if (!wbState.open || !wbState.canvasCtrl) return;
      wbState.inspectingVersion = null;
      wbState.canvasCtrl.setReadOnly(false);
      await wbState.canvasCtrl.setBackgroundImage(dataUrl);
      wbState.canvasCtrl.setTool("pen");
      wbState.canvasCtrl.setColor("#f85149");
      syncWhiteboardToolbarUi();
      updateHeaderState();
    } catch (e) {
      alert(`Failed to load photo: ${e.message}`);
    }
  });
}
