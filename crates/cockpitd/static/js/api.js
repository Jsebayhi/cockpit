import { NAV_CTX_STORAGE_KEY, store } from "./state.js";
import { applyExternalFileInPlace, checkOpenFileSync, clearEditor } from "./editor.js";
import { loadDirEntries, reloadTree, renderAllWorkspacesView, renderTree, renderWorkspacePicker } from "./files.js";
import { syncEditorToCurrentNav } from "./media-viewer.js";
import { openMobileSessionsSheet, updateMobileChrome } from "./mobile.js";
import { openSessionWizard, refreshPlugins } from "./modals.js";
import { escapeHtml } from "./utils.js";
import { applyPane2ToEditor, closeEditorSplit, flushUnsavedEditorChanges, isSameSplitFile, loadFileIntoPane2 } from "./split-markdown.js";
import { clearSessionNotifications, connectWs, notifySessionAttention, renderSessionBar, updateSessionHeaderControls } from "./terminal.js";
import { isWhiteboardOpen, onActiveSessionChanged, refreshWhiteboardMetaForActiveSession, updateWhiteboardButton } from "./whiteboard.js";
import { hasAnyQueuedPrompts } from "./acp-queue.js";
import { handleGlobalAcpPermissionEvent, onAcpSessionChanged, refreshGlobalPermissions } from "./acp.js";

// --- API & State ---
export const ACP_LIFECYCLE_TIMEOUT_MS = 100_000;

export async function api(path, opts = {}) {
  const { timeoutMs = 8000, ...fetchOpts } = opts;
  const ctrl = !fetchOpts.signal && timeoutMs > 0 ? new AbortController() : null;
  const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs) : null;
  let res;
  try {
    res = await fetch(path, {
      headers: { "Content-Type": "application/json" },
      ...fetchOpts,
      ...(ctrl ? { signal: ctrl.signal } : {}),
    });
  } catch (err) {
    if (ctrl && ctrl.signal.aborted) {
      throw new Error(`Request timed out after ${Math.round(timeoutMs / 1000)}s`);
    }
    throw err;
  } finally {
    if (timer) clearTimeout(timer);
  }
  if (res.status === 401 && path !== "/api/v1/auth/pair") {
    document.getElementById("lan-unlock-modal").classList.add("open");
    throw new Error("LAN pairing required");
  }
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }));
    const err = new Error(body.error || res.statusText);
    err.status = res.status;
    throw err;
  }
  if (res.status === 204 || res.status === 202) return null;
  const text = await res.text();
  return text ? JSON.parse(text) : null;
}

export async function submitLanPair(explicitToken = null) {
  const errEl = document.getElementById("lan-pair-error");
  errEl.style.display = "none";
  const token = (explicitToken ?? document.getElementById("lan-pair-token").value).trim();
  if (!token) return;
  try {
    await api("/api/v1/auth/pair", { method: "POST", body: JSON.stringify({ token }) });
    document.getElementById("lan-pair-token").value = "";
    document.getElementById("lan-unlock-modal").classList.remove("open");
    await refreshState();
  } catch (e) {
    errEl.textContent = e.message;
    errEl.style.display = "block";
    document.getElementById("lan-unlock-modal").classList.add("open");
  }
}

export function setStatus(cls, text) {
  document.getElementById("status-dot").className = "dot " + cls;
  document.getElementById("term-dot").className = "dot " + cls;
  const mobDot = document.getElementById("mob-status-dot");
  if (mobDot) mobDot.className = "dot " + cls;
  document.getElementById("status-text").textContent = text;
  const banner = document.getElementById("conn-banner");
  const bannerDot = document.getElementById("conn-banner-dot");
  const bannerText = document.getElementById("conn-banner-text");
  if (banner && bannerDot && bannerText) {
    if (cls === "err" || cls === "warn") {
      banner.classList.remove("warn", "err");
      banner.classList.add("open", cls);
      bannerDot.className = "dot " + cls;
      bannerText.textContent = text;
    } else {
      banner.classList.remove("open", "warn", "err");
    }
  }
}

export function setClientSession(id, isExplicitNone = false) {
  store.clientSessionId = id || null;
  if (store.clientSessionId) {
    store.explicitNoSession = false;
    sessionStorage.setItem("cockpit.sessionId", store.clientSessionId);
    sessionStorage.removeItem("cockpit.explicitNoSession");
  } else {
    store.explicitNoSession = Boolean(isExplicitNone);
    sessionStorage.removeItem("cockpit.sessionId");
    if (store.explicitNoSession) sessionStorage.setItem("cockpit.explicitNoSession", "1");
    else sessionStorage.removeItem("cockpit.explicitNoSession");
  }
}

export function setSelectedWorkspace(wsId) {
  store.selectedWorkspaceId = wsId || null;
  if (store.selectedWorkspaceId) sessionStorage.setItem("cockpit.workspaceId", store.selectedWorkspaceId);
  else sessionStorage.removeItem("cockpit.workspaceId");
}

export function getActiveSession() {
  if (store.explicitNoSession) return null;
  if (store.clientSessionId) {
    const local = store.appState.sessions.find((s) => s.id === store.clientSessionId);
    if (local) return local;
  }
  const fallback = store.appState.sessions.find((s) => s.id === store.appState.active_session) || store.appState.sessions[0] || null;
  if (fallback) {
    setClientSession(fallback.id);
  } else {
    setClientSession(null);
  }
  return fallback;
}

export function getActiveWorkspace() {
  const activeSess = getActiveSession();
  const id = store.selectedWorkspaceId || activeSess?.workspace_id || store.appState.workspaces[0]?.id;
  return store.appState.workspaces.find((w) => w.id === id) || null;
}


export function loadNavCtxMap(storage) {
  try {
    const raw = storage.getItem(NAV_CTX_STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return (parsed && typeof parsed === "object") ? parsed : {};
  } catch (_) {
    return {};
  }
}

export function getSavedNavCtxId(wsId) {
  if (!wsId) return null;
  const sessMap = loadNavCtxMap(sessionStorage);
  if (sessMap[wsId]) return sessMap[wsId];
  const localMap = loadNavCtxMap(localStorage);
  return localMap[wsId] || null;
}

export function saveNavCtxId(wsId, ctxId) {
  if (!wsId) return;
  for (const store of [sessionStorage, localStorage]) {
    const map = loadNavCtxMap(store);
    if (ctxId) map[wsId] = ctxId;
    else delete map[wsId];
    try { store.setItem(NAV_CTX_STORAGE_KEY, JSON.stringify(map)); } catch (_) {}
  }
}

export function getWorkspaceNavContexts(wsId) {
  return (store.appState.navigation_contexts || []).filter((c) => c.workspace_id === wsId);
}

export function getActiveNavContext() {
  const activeSess = getActiveSession();
  const wsId = getActiveWorkspace()?.id || activeSess?.workspace_id || null;
  if (!wsId) return null;
  const wsCtxs = getWorkspaceNavContexts(wsId);
  const savedId = getSavedNavCtxId(wsId);
  if (savedId) {
    const found = wsCtxs.find((c) => c.id === savedId);
    if (found) return found;
  }
  if (activeSess && activeSess.workspace_id === wsId) {
    const sessCtx = wsCtxs.find((c) => c.id === activeSess.navigation_context_id);
    if (sessCtx) return sessCtx;
  }
  return wsCtxs[0] || null;
}

export function getCurrentNav() {
  return getActiveNavContext();
}

export async function selectNavContext(ctxId, opts = {}) {
  const ctx = (store.appState.navigation_contexts || []).find((c) => c.id === ctxId);
  if (!ctx) return;
  await flushUnsavedEditorChanges();
  if (store.selectedWorkspaceId !== ctx.workspace_id) {
    store.dirCache.clear();
    store.expandedDirs.clear();
  }
  setSelectedWorkspace(ctx.workspace_id);
  saveNavCtxId(ctx.workspace_id, ctx.id);

  if (!opts.skipSessionSync) {
    const attached = (store.appState.sessions || []).filter((s) => s.navigation_context_id === ctx.id);
    const curSess = getActiveSession();
    if (attached.length > 0) {
      if (!curSess || curSess.navigation_context_id !== ctx.id) {
        setClientSession(attached[0].id);
      }
    } else {
      // 0 sessions attached to this NavigationContext -> detach terminal to show context-aware empty state
      setClientSession(null, true);
    }
  }
  await refreshState();
}

export function toggleNavCtxDropdown() {
  renderNavCtxDropdown();
  document.getElementById("nav-ctx-dropdown").classList.toggle("open");
}

export function countSessionsForContext(ctxId) {
  return (store.appState.sessions || []).filter((s) => s.navigation_context_id === ctxId).length;
}

export function renderNavCtxControls() {
  const nav = getActiveNavContext();
  const badge = document.getElementById("nav-ctx-badge");
  if (!badge) return;
  badge.classList.remove("ambient-active");
  if (!nav) {
    badge.textContent = "🗂 Default ▾";
    badge.title = "Navigation Context";
    return;
  }
  const linkedCount = countSessionsForContext(nav.id);
  const sharedTag = linkedCount > 1 ? ` (×${linkedCount})` : "";
  badge.textContent = `🗂 ${nav.name}${sharedTag} ▾`;
  badge.title = linkedCount > 0
    ? `Navigation Context: ${nav.name} (${linkedCount} session${linkedCount > 1 ? "s" : ""} attached)`
    : `Navigation Context: ${nav.name} (standalone)`;
}

export function renderNavCtxDropdown() {
  const dd = document.getElementById("nav-ctx-dropdown");
  dd.innerHTML = "";
  const activeNav = getActiveNavContext();

  const hdr = document.createElement("div");
  hdr.className = "nav-ctx-hdr";
  hdr.innerHTML = `<span>Navigation Contexts</span>`;
  const newBtn = document.createElement("button");
  newBtn.id = "btn-new-nav-ctx";
  newBtn.className = "xs-btn primary";
  newBtn.textContent = "+ New";
  newBtn.onclick = async (ev) => {
    ev.stopPropagation();
    await createNamedNavContext();
  };
  hdr.appendChild(newBtn);
  dd.appendChild(hdr);

  const activeWsId = getActiveWorkspace()?.id || getActiveSession()?.workspace_id;
  const contexts = (store.appState.navigation_contexts || []).filter((c) => !activeWsId || c.workspace_id === activeWsId);
  if (contexts.length === 0) {
    const empty = document.createElement("div");
    empty.style.cssText = "padding:6px 8px;font-size:11.5px;color:var(--muted)";
    empty.textContent = "Add a workspace first.";
    dd.appendChild(empty);
    return;
  }

  for (const ctx of contexts) {
    const isCurrent = activeNav && activeNav.id === ctx.id;
    const linkedCount = countSessionsForContext(ctx.id);
    const canDelete = linkedCount === 0 && contexts.length > 1;
    const row = document.createElement("div");
    row.className = "nav-ctx-item" + (isCurrent ? " active" : "");
    row.dataset.ctxId = ctx.id;

    const left = document.createElement("div");
    left.style.cssText = "display:flex;flex-direction:column;min-width:0;flex:1";
    left.innerHTML = `<span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">🗂 ${escapeHtml(ctx.name)}</span>
      <span class="nav-ctx-meta">${(ctx.tabs || []).length} tabs • ${linkedCount > 0 ? `${linkedCount} session${linkedCount > 1 ? "s" : ""}` : "standalone"}</span>`;
    row.appendChild(left);

    const acts = document.createElement("div");
    acts.className = "nav-ctx-actions";
    const renBtn = document.createElement("button");
    renBtn.className = "icon-btn";
    renBtn.textContent = "✏️";
    renBtn.title = `Rename ${ctx.name}`;
    renBtn.dataset.renameCtx = ctx.id;
    renBtn.onclick = async (ev) => {
      ev.stopPropagation();
      const next = prompt("Rename Navigation Context:", ctx.name);
      if (!next || !next.trim() || next.trim() === ctx.name) return;
      await api(`/api/v1/navigation-contexts/${ctx.id}`, {
        method: "PATCH",
        body: JSON.stringify({ name: next.trim() }),
      });
      dd.classList.remove("open");
      await refreshState();
    };
    const delBtn = document.createElement("button");
    delBtn.className = "icon-btn danger";
    delBtn.textContent = "✕";
    delBtn.disabled = !canDelete;
    delBtn.title = linkedCount > 0
      ? `Cannot delete while ${linkedCount} session(s) are attached`
      : (contexts.length <= 1 ? "Cannot delete the last context in this workspace" : `Delete ${ctx.name}`);
    delBtn.dataset.deleteCtx = ctx.id;
    delBtn.onclick = async (ev) => {
      ev.stopPropagation();
      if (!canDelete) return;
      if (!confirm(`Delete navigation context '${ctx.name}'?`)) return;
      const deletingActive = activeNav && activeNav.id === ctx.id;
      await api(`/api/v1/navigation-contexts/${ctx.id}`, { method: "DELETE" });
      dd.classList.remove("open");
      if (deletingActive) {
        saveNavCtxId(ctx.workspace_id, null);
        store.appState = await api("/api/v1/state");
        const remaining = getWorkspaceNavContexts(ctx.workspace_id);
        if (remaining.length > 0) {
          const preferred = remaining.find((c) => countSessionsForContext(c.id) > 0) || remaining[0];
          await selectNavContext(preferred.id);
          return;
        }
      }
      await refreshState();
    };
    acts.appendChild(renBtn);
    acts.appendChild(delBtn);
    row.appendChild(acts);

    row.onclick = async () => {
      dd.classList.remove("open");
      await selectNavContext(ctx.id);
    };
    dd.appendChild(row);
  }
}

export async function createNamedNavContext() {
  const wsObj = getActiveWorkspace();
  if (!wsObj) { alert("Add a workspace first."); return; }
  const name = prompt("New Navigation Context name:", "Review Context");
  if (!name || !name.trim()) return;
  const created = await api("/api/v1/navigation-contexts", {
    method: "POST",
    body: JSON.stringify({ name: name.trim(), workspace_id: wsObj.id }),
  });
  document.getElementById("nav-ctx-dropdown").classList.remove("open");
  if (created && created.id) {
    saveNavCtxId(wsObj.id, created.id);
    setClientSession(null, true);
  }
  await refreshState();
}

function syncActiveSessionPane(activeSess, wsObj) {
  const warnBar = document.getElementById("term-restore-warning");
  if (activeSess) {
    if (document.visibilityState === "visible") {
      clearSessionNotifications(activeSess.id);
    }
    document.getElementById("term-empty").classList.add("hidden");
    document.getElementById("active-session-label").textContent = activeSess.name;
    const lbl = document.getElementById("term-task-label");
    if (activeSess.label) {
      lbl.textContent = activeSess.label;
      lbl.style.display = "inline-block";
    } else {
      lbl.style.display = "none";
    }
    document.getElementById("term-ws-path").textContent = activeSess.working_dir || (wsObj ? wsObj.root_path : "");
    if (warnBar) {
      if (activeSess.restore_warning) {
        document.getElementById("term-restore-warning-text").textContent = `⚠️ ${activeSess.restore_warning}`;
        warnBar.style.display = "flex";
      } else {
        warnBar.style.display = "none";
      }
    }
    if (activeSess.kind === "acp") {
      if (store.reconnectTimer) { clearTimeout(store.reconnectTimer); store.reconnectTimer = null; }
      if (store.ws) { store.ws.onclose = null; store.ws.close(); store.ws = null; }
      onAcpSessionChanged(activeSess);
      setStatus("ok", "ACP Connected");
    } else {
      onAcpSessionChanged(null);
      connectWs(activeSess.id);
    }
    onActiveSessionChanged(activeSess.id);
    refreshWhiteboardMetaForActiveSession();
    updateSessionHeaderControls();
  } else {
    onAcpSessionChanged(null);
    onActiveSessionChanged(null);
    updateWhiteboardButton();
    updateSessionHeaderControls();
    if (warnBar) warnBar.style.display = "none";
    document.getElementById("term-empty").classList.remove("hidden");
    document.getElementById("active-session-label").textContent = "No session selected";
    document.getElementById("term-task-label").style.display = "none";
    document.getElementById("term-ws-path").textContent = wsObj ? wsObj.root_path : "";
    if (store.reconnectTimer) { clearTimeout(store.reconnectTimer); store.reconnectTimer = null; }
    if (store.ws) { store.ws.onclose = null; store.ws.close(); store.ws = null; }
    setStatus("ok", "Ready");
  }
}

export async function switchToSession(sessionId) {
  setClientSession(sessionId);
  clearSessionNotifications(sessionId);
  const targetSess = (store.appState.sessions || []).find((s) => s.id === sessionId) || null;
  if (targetSess) {
    saveNavCtxId(targetSess.workspace_id, targetSess.navigation_context_id);
    const targetWs = (store.appState.workspaces || []).find((w) => w.id === targetSess.workspace_id) || getActiveWorkspace();
    renderSessionBar();
    updateMobileChrome();
    syncActiveSessionPane(targetSess, targetWs);
  }
  await refreshState();
}

const RELOADED_BUILD_STORAGE_KEY = "cockpit_reloaded_builds";
const MAX_RELOADED_BUILD_HISTORY = 16;

function readReloadedBuilds() {
  try {
    const raw = sessionStorage.getItem(RELOADED_BUILD_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x) => typeof x === "string") : [];
  } catch (_) {
    return null;
  }
}

function recordReloadedBuild(buildId) {
  if (!buildId) return false;
  const list = readReloadedBuilds();
  if (list === null) return false;
  const next = list.filter((id) => id !== buildId);
  next.push(buildId);
  const trimmed = next.slice(-MAX_RELOADED_BUILD_HISTORY);
  try {
    sessionStorage.setItem(RELOADED_BUILD_STORAGE_KEY, JSON.stringify(trimmed));
    return true;
  } catch (_) {
    return false;
  }
}

function hasDirtyEditorState() {
  if (store.activeSketchCtx?.state?.dirty) return true;
  if (
    store.monacoEditor &&
    store.openFileState &&
    !store.openFileState.isBinary &&
    !store.openFileState.previewMode &&
    store.monacoEditor.getValue() !== store.openFileState.originalContent
  ) {
    return true;
  }
  if (
    store.monacoEditor2 &&
    store.pane2FileState &&
    !store.pane2FileState.isBinary &&
    !store.pane2FileState.previewMode &&
    store.monacoEditor2.getValue() !== store.pane2FileState.originalContent
  ) {
    return true;
  }
  return false;
}

function isSafeToAutoReload() {
  if (hasDirtyEditorState()) return false;
  if (isWhiteboardOpen()) return false;
  if (hasAnyQueuedPrompts()) return false;
  const acpInput = document.getElementById("acp-composer-input");
  if (acpInput && acpInput.value.trim().length > 0) return false;
  if (document.querySelector(".modal-bg.open, #mob-sheet-backdrop.open")) return false;
  return true;
}

function showUpdateAvailableBanner(version, gitSha, nextBuildId) {
  store.pendingUpdateBuildId = nextBuildId;
  const banner = document.getElementById("update-available-banner");
  const textEl = document.getElementById("update-banner-text");
  if (textEl) {
    const label = gitSha ? `v${version} (${gitSha})` : `v${version}`;
    textEl.textContent = `Cockpit updated to ${label}. Reload to apply.`;
  }
  if (banner) banner.classList.add("open");
}

function hideUpdateAvailableBanner() {
  const banner = document.getElementById("update-available-banner");
  if (banner) banner.classList.remove("open");
}

export function reloadForUpdate() {
  if (store.pendingUpdateBuildId) {
    recordReloadedBuild(store.pendingUpdateBuildId);
  }
  window.location.reload();
}

export function dismissUpdateBanner() {
  store.dismissedUpdateBuildId = store.pendingUpdateBuildId;
  hideUpdateAvailableBanner();
}

function checkBackendBuildUpdate(version, gitSha) {
  if (!version) return;
  const nextBuildId = `${version}:${gitSha || ""}`;
  if (!store.bootBuildId) {
    store.bootBuildId = nextBuildId;
    return;
  }
  if (nextBuildId === store.bootBuildId) {
    store.pendingUpdateBuildId = null;
    hideUpdateAvailableBanner();
    return;
  }
  if (store.dismissedUpdateBuildId === nextBuildId) return;
  const reloadedBuilds = readReloadedBuilds();
  if (reloadedBuilds !== null && !reloadedBuilds.includes(nextBuildId) && isSafeToAutoReload()) {
    if (recordReloadedBuild(nextBuildId)) {
      window.location.reload();
      return;
    }
  }
  showUpdateAvailableBanner(version, gitSha, nextBuildId);
}

export async function refreshState() {
  try {
    store.appState = await api("/api/v1/state");
    if (store.appState.version) {
      const vEl = document.getElementById("cockpit-version");
      vEl.textContent = `v${store.appState.version}`;
      vEl.title = store.appState.git_sha ? `Cockpit v${store.appState.version} (${store.appState.git_sha})` : `Cockpit v${store.appState.version}`;
      checkBackendBuildUpdate(store.appState.version, store.appState.git_sha);
    }
    const lanDot = document.getElementById("lan-dot");
    if (lanDot) lanDot.className = "dot " + (store.appState.lan_enabled ? "ok" : "off");
    refreshPlugins().catch(() => {});
    refreshGlobalPermissions().catch(() => {});
    const activeSess = getActiveSession();
    const sessionChanged = store.lastRenderedSessionId !== (activeSess ? activeSess.id : null);
    store.lastRenderedSessionId = activeSess ? activeSess.id : null;

    const prevWsId = store.selectedWorkspaceId;
    if (activeSess && (sessionChanged || !store.selectedWorkspaceId || !store.appState.workspaces.some((w) => w.id === store.selectedWorkspaceId))) {
      setSelectedWorkspace(activeSess.workspace_id);
    } else if (!store.selectedWorkspaceId || !store.appState.workspaces.some((w) => w.id === store.selectedWorkspaceId)) {
      setSelectedWorkspace(store.appState.workspaces[0]?.id || null);
    }
    if (activeSess && sessionChanged) {
      saveNavCtxId(activeSess.workspace_id, activeSess.navigation_context_id);
    }
    if (prevWsId !== store.selectedWorkspaceId) {
      store.dirCache.clear();
      store.expandedDirs.clear();
    }

    const currentNav = getActiveNavContext();
    const navKey = `ctx:${currentNav ? currentNav.id : "none"}`;
    if (sessionChanged || store.lastRenderedNavKey !== navKey) {
      store.lastRenderedNavKey = navKey;
      store.expandedDirs = new Set((currentNav && currentNav.expanded_dirs) || []);
    }

    renderWorkspacePicker();
    renderAllWorkspacesView();
    renderSessionBar();
    renderNavCtxControls();
    updateMobileChrome();

    const wsObj = getActiveWorkspace();
    syncActiveSessionPane(activeSess, wsObj);

    document.getElementById("sidebar-ws-name").textContent = wsObj ? `📁 ${wsObj.name}` : "📁 No workspace";
    document.getElementById("btn-remove-active-ws").style.display = wsObj ? "inline-block" : "none";
    const launchEmptyBtn = document.getElementById("empty-launch-btn");
    if (!activeSess && currentNav && wsObj) {
      document.getElementById("empty-ws-name").textContent = `No sessions attached to "${currentNav.name}"`;
      document.getElementById("empty-ws-path").textContent = `${wsObj.name} • ${wsObj.root_path}`;
      if (launchEmptyBtn) {
        launchEmptyBtn.textContent = `+ New Session in "${currentNav.name}"`;
        launchEmptyBtn.onclick = () => openSessionWizard(wsObj.id, currentNav.id);
      }
    } else {
      document.getElementById("empty-ws-name").textContent = wsObj ? wsObj.name : "Cockpit";
      document.getElementById("empty-ws-path").textContent = wsObj ? wsObj.root_path : "Add a workspace folder to start working.";
      if (launchEmptyBtn) {
        launchEmptyBtn.textContent = "+ Launch Session";
        launchEmptyBtn.onclick = () => openSessionWizard();
      }
    }

    if (wsObj) {
      const dirsToLoad = [];
      if (!store.dirCache.has("")) dirsToLoad.push("");
      for (const d of store.expandedDirs) {
        if (!store.dirCache.has(d)) dirsToLoad.push(d);
      }
      if (dirsToLoad.length > 0) {
        await Promise.all(dirsToLoad.map((d) => loadDirEntries(wsObj.id, d).catch(() => {})));
      }
    }
    renderTree();

    const navWsId = currentNav ? currentNav.workspace_id : (wsObj ? wsObj.id : null);
    await syncEditorToCurrentNav(navWsId, currentNav);
  } catch (e) {
    setStatus("err", "Offline: " + e.message);
  }
}

let activeEventSource = null;
let sseTreeTimer = null;
let sseStateTimer = null;

function handleSseMessage(ev) {
  try {
    const msg = JSON.parse(ev.data);
    if (msg.type === "state_changed") {
      if (sseStateTimer) clearTimeout(sseStateTimer);
      sseStateTimer = setTimeout(() => {
        sseStateTimer = null;
        refreshState().catch(() => {});
      }, 150);
      return;
    }
    if (msg.type === "session_attention") {
      const targetSess = (store.appState.sessions || []).find((s) => s.id === msg.session_id);
      if (targetSess) targetSess.attention = msg.attention;
      renderSessionBar();
      updateMobileChrome();
      const mobBackdrop = document.getElementById("mob-sheet-backdrop");
      const mobTitle = document.getElementById("mob-sheet-title");
      if (mobBackdrop && mobBackdrop.classList.contains("open") && mobTitle && mobTitle.textContent === "Sessions & Workspaces") {
        openMobileSessionsSheet();
      }
      notifySessionAttention(msg);
      return;
    }
    if (msg.type === "acp_permission_requested") {
      handleGlobalAcpPermissionEvent(msg);
      return;
    }
    if (msg.type !== "file_changed") return;
    if (msg.kind !== "saved" && msg.workspace_id === store.selectedWorkspaceId) {
      if (sseTreeTimer) clearTimeout(sseTreeTimer);
      sseTreeTimer = setTimeout(() => {
        sseTreeTimer = null;
        reloadTree().catch(() => {});
      }, 200);
    }
    if (
      msg.kind === "deleted"
      && store.isEditorSplit
      && store.pane2FileState
      && msg.workspace_id === store.pane2FileState.wsId
      && (msg.path === store.pane2FileState.path || store.pane2FileState.path.startsWith(msg.path + "/"))
    ) {
      closeEditorSplit();
    }
    if (
      msg.kind === "deleted"
      && store.openFileState
      && msg.workspace_id === store.openFileState.wsId
      && (msg.path === store.openFileState.path || store.openFileState.path.startsWith(msg.path + "/"))
    ) {
      clearEditor();
      return;
    }
    if (
      msg.kind === "saved"
      && store.isEditorSplit
      && store.pane2FileState
      && msg.workspace_id === store.pane2FileState.wsId
      && msg.path === store.pane2FileState.path
      && msg.etag !== store.pane2FileState.etag
      && !isSameSplitFile()
    ) {
      const p2Dirty = store.monacoEditor2 && !store.pane2FileState.previewMode && store.monacoEditor2.getValue() !== store.pane2FileState.originalContent;
      if (!p2Dirty) {
        loadFileIntoPane2(store.pane2FileState.wsId, store.pane2FileState.path, store.pane2FileState.previewMode);
      }
    }
    if (
      msg.kind === "saved"
      && store.openFileState
      && msg.workspace_id === store.openFileState.wsId
      && msg.path === store.openFileState.path
      && msg.etag !== store.openFileState.etag
    ) {
      checkOpenFileSync(false);
    }
  } catch (_) {}
}

export function reconnectEventStream(force = true) {
  if (!window.EventSource) return;
  if (!force && activeEventSource && activeEventSource.readyState === EventSource.OPEN) return;
  if (activeEventSource) {
    try { activeEventSource.close(); } catch (_) {}
    activeEventSource = null;
  }
  try {
    activeEventSource = new EventSource("/api/v1/events");
    activeEventSource.onmessage = handleSseMessage;
  } catch (_) {}
}

(function startFileSyncEngine() {
  reconnectEventStream();
  async function checkPane2MediaSync() {
    if (!store.isEditorSplit || !store.pane2FileState || !store.pane2FileState.mediaKind || store.pane2FileState.isSvg || isSameSplitFile()) return;
    const p2Ws = store.pane2FileState.wsId;
    const p2Path = store.pane2FileState.path;
    const p2Etag = store.pane2FileState.etag;
    try {
      const res = await fetch(
        `/api/v1/workspaces/${p2Ws}/file/raw?path=${encodeURIComponent(p2Path)}`,
        { method: "HEAD", headers: { "If-None-Match": p2Etag }, cache: "no-store" }
      );
      if (res.status === 404) {
        if (store.isEditorSplit && store.pane2FileState && store.pane2FileState.wsId === p2Ws && store.pane2FileState.path === p2Path) closeEditorSplit();
        return;
      }
      if (res.status === 304 || !res.ok) return;
      const nextEtag = (res.headers.get("etag") || "").replace(/^"|"$/g, "");
      if (!store.isEditorSplit || !store.pane2FileState || store.pane2FileState.wsId !== p2Ws || store.pane2FileState.path !== p2Path) return;
      if (!nextEtag || nextEtag === store.pane2FileState.etag) return;
      store.pane2FileState.etag = nextEtag;
      store.pane2FileState.sizeBytes = parseInt(res.headers.get("content-length") || "0", 10) || store.pane2FileState.sizeBytes;
      applyPane2ToEditor();
    } catch (_) {}
  }

  setInterval(() => {
    if (document.visibilityState === "visible") {
      if (store.openFileState) checkOpenFileSync(false);
      checkPane2MediaSync();
    }
  }, 2500);
})();
