import { IMAGE_EXTS, store, workspaceFileIndexCache } from "./state.js";
import { api, getActiveNavContext, getActiveSession, getActiveWorkspace, getSavedNavCtxId, getWorkspaceNavContexts, refreshState, saveNavCtxId, selectNavContext, setClientSession, setSelectedWorkspace } from "./api.js";
import { setMobilePane } from "./app.js";
import { clearEditor, closeTabContextMenu, openFileInSession } from "./editor.js";
import { openMobileFileActionsSheet } from "./mobile.js";
import { closeModals, openAddRootModal, openSessionWizard, openWorkspaceModal } from "./modals.js";
import { escapeHtml } from "./utils.js";
import { openEditorSplit } from "./split-markdown.js";
import { sendPathToTerminal } from "./terminal.js";

// --- Sidebar View Switcher (Files | Workspaces) ---
export function setSidebarView(view) {
  store.sidebarView = view;
  document.getElementById("tab-btn-files").classList.toggle("active", view === "files");
  document.getElementById("tab-btn-workspaces").classList.toggle("active", view === "workspaces");
  document.getElementById("view-files").classList.toggle("hidden", view !== "files");
  document.getElementById("view-workspaces").classList.toggle("hidden", view !== "workspaces");
}

export function renderAllWorkspacesView() {
  const list = document.getElementById("all-workspaces-list");
  list.innerHTML = "";
  if (store.appState.workspaces.length === 0) {
    list.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12px">No workspaces registered yet.</div>';
    return;
  }
  const activeWs = getActiveWorkspace();
  for (const w of store.appState.workspaces) {
    const card = document.createElement("div");
    card.className = "ws-card" + (activeWs && w.id === activeWs.id ? " active" : "");
    const wsSessions = store.appState.sessions.filter((s) => s.workspace_id === w.id);

    const top = document.createElement("div");
    top.className = "ws-card-top";
    const title = document.createElement("div");
    title.className = "ws-card-title";
    title.innerHTML = `<span class="folder-icon">📁</span><span>${escapeHtml(w.name)}</span>`;
    title.onclick = async () => {
      await selectWorkspace(w.id);
      setSidebarView("files");
    };

    const actions = document.createElement("div");
    actions.style.display = "flex";
    actions.style.gap = "4px";
    const addRootBtn = document.createElement("button");
    addRootBtn.className = "icon-btn";
    addRootBtn.textContent = "+📁";
    addRootBtn.title = `Add another root folder to ${w.name}`;
    addRootBtn.dataset.addRootWs = w.id;
    addRootBtn.onclick = () => openAddRootModal(w.id, w.name);

    const launchBtn = document.createElement("button");
    launchBtn.className = "icon-btn";
    launchBtn.textContent = "+";
    launchBtn.title = `Launch session in ${w.name}`;
    launchBtn.onclick = async () => {
      openSessionWizard(w.id);
    };
    const delBtn = document.createElement("button");
    delBtn.className = "icon-btn danger";
    delBtn.textContent = "✕";
    delBtn.title = `Remove workspace ${w.name}`;
    delBtn.onclick = () => removeWorkspaceById(w.id, w.name);
    actions.appendChild(addRootBtn);
    actions.appendChild(launchBtn);
    actions.appendChild(delBtn);

    top.appendChild(title);
    top.appendChild(actions);
    card.appendChild(top);

    const allRoots = [w.root_path, ...(w.extra_roots || [])];
    for (const r of allRoots) {
      const pathRow = document.createElement("div");
      pathRow.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:4px";
      const pathEl = document.createElement("div");
      pathEl.className = "ws-card-path";
      pathEl.textContent = allRoots.length > 1 ? `📁 ${r}` : r;
      pathRow.appendChild(pathEl);
      if (allRoots.length > 1) {
        const rmRoot = document.createElement("button");
        rmRoot.className = "tree-act-btn danger";
        rmRoot.textContent = "✕";
        rmRoot.title = `Remove folder ${r} from ${w.name}`;
        rmRoot.onclick = async () => {
          await api(`/api/v1/workspaces/${w.id}/roots?path=${encodeURIComponent(r)}`, { method: "DELETE" });
          store.dirCache.clear();
          store.expandedDirs.clear();
          await refreshState();
        };
        pathRow.appendChild(rmRoot);
      }
      card.appendChild(pathRow);
    }

    // Workspace default Browsing Context selector
    const bctxRow = document.createElement("div");
    bctxRow.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:6px;margin-top:4px;font-size:11px;color:var(--muted)";
    const bctxLbl = document.createElement("span");
    bctxLbl.textContent = "🌐 Default Browser:";
    const bctxSel = document.createElement("select");
    bctxSel.className = "ws-default-bctx-select";
    bctxSel.style.cssText = "font-size:11px;padding:2px 6px;border-radius:6px;background:var(--bg);color:var(--text);border:1px solid var(--border)";
    const noneOpt = document.createElement("option");
    noneOpt.value = "";
    noneOpt.textContent = "Auto (first profile)";
    bctxSel.appendChild(noneOpt);
    for (const bc of (store.appState.browsing_contexts || [])) {
      const opt = document.createElement("option");
      opt.value = bc.id;
      opt.textContent = bc.name;
      if (w.default_browsing_context_id === bc.id) opt.selected = true;
      bctxSel.appendChild(opt);
    }
    bctxSel.onchange = async () => {
      await api(`/api/v1/workspaces/${w.id}`, {
        method: "PATCH",
        body: JSON.stringify({ default_browsing_context_id: bctxSel.value || null }),
      });
      await refreshState();
    };
    bctxRow.append(bctxLbl, bctxSel);
    card.appendChild(bctxRow);

    if (wsSessions.length > 0) {
      const sessWrap = document.createElement("div");
      sessWrap.className = "ws-card-sessions";
      for (const s of wsSessions) {
        const row = document.createElement("div");
        const activeLocal = getActiveSession();
        row.className = "ws-sess-row" + (activeLocal && s.id === activeLocal.id ? " active" : "");
        const tabCount = s.navigation?.tabs?.length || 0;
        const childBadge = s.parent_session_id ? `<span class="ws-sess-child-badge" title="Sub-agent session">↳</span>` : "";
        row.innerHTML = `<span style="display:flex;align-items:center;gap:6px"><span class="dot ${s.alive ? "ok" : "err"}"></span>${childBadge}<span>${escapeHtml(s.name)}</span></span><span style="font-size:11px;color:var(--muted)">${tabCount} tabs</span>`;
        row.onclick = async () => {
          setClientSession(s.id);
          saveNavCtxId(s.workspace_id, s.navigation_context_id);
          await refreshState();
          setMobilePane("terminal");
        };
        sessWrap.appendChild(row);
      }
      card.appendChild(sessWrap);
    }
    list.appendChild(card);
  }
}

export async function selectWorkspace(wsId) {
  const { flushUnsavedEditorChanges } = await import("./split-markdown.js");
  await flushUnsavedEditorChanges();
  if (store.selectedWorkspaceId !== wsId) {
    store.dirCache.clear();
    store.expandedDirs.clear();
  }
  setSelectedWorkspace(wsId);
  const wsObj = store.appState.workspaces.find((w) => w.id === wsId);
  if (!wsObj) return;
  const wsCtxs = getWorkspaceNavContexts(wsId);
  const savedId = getSavedNavCtxId(wsId);
  const targetCtx = (savedId && wsCtxs.find((c) => c.id === savedId)) || wsCtxs[0] || null;
  if (targetCtx) {
    await selectNavContext(targetCtx.id);
  } else {
    setClientSession(null, true);
    await refreshState();
  }
}

export async function removeActiveWorkspace() {
  const wsObj = getActiveWorkspace();
  if (wsObj) await removeWorkspaceById(wsObj.id, wsObj.name);
}

export async function removeWorkspaceById(id, name) {
  if (!confirm(`Remove workspace '${name}' and close its sessions?`)) return;
  await api(`/api/v1/workspaces/${id}`, { method: "DELETE" });
  if (store.selectedWorkspaceId === id) setSelectedWorkspace(null);
  store.dirCache.clear();
  store.expandedDirs.clear();
  await refreshState();
}

// --- Workspace Picker Dropdown ---
export function toggleWsDropdown() {
  document.getElementById("ws-dropdown").classList.toggle("open");
}

export function renderWorkspacePicker() {
  const wsObj = getActiveWorkspace();
  document.getElementById("active-ws-label").textContent = wsObj ? wsObj.name : "Select Workspace";
  const dd = document.getElementById("ws-dropdown");
  dd.innerHTML = "";
  for (const w of store.appState.workspaces) {
    const div = document.createElement("div");
    div.className = "ws-opt" + (wsObj && w.id === wsObj.id ? " active" : "");
    div.innerHTML = `<span>📁 ${escapeHtml(w.name)}</span><span style="font-size:11px;color:var(--muted)">${escapeHtml(w.root_path.split('/').slice(-1)[0])}</span>`;
    div.onclick = async () => {
      dd.classList.remove("open");
      await selectWorkspace(w.id);
    };
    dd.appendChild(div);
  }
  const sep = document.createElement("div");
  sep.className = "ws-divider";
  dd.appendChild(sep);
  const add = document.createElement("div");
  add.className = "ws-opt";
  add.innerHTML = `<span>+ Add Workspace Folder...</span>`;
  add.onclick = () => { dd.classList.remove("open"); openWorkspaceModal(); };
  dd.appendChild(add);
}

// --- Expandable Nested File Tree ---
export async function loadDirEntries(wsId, relPath) {
  const entries = await api(`/api/v1/workspaces/${wsId}/tree?path=${encodeURIComponent(relPath)}`);
  store.dirCache.set(relPath, entries);
}

export async function reloadTree() {
  const wsObj = getActiveWorkspace();
  if (!wsObj) return;
  if (typeof workspaceFileIndexCache !== "undefined") {
    workspaceFileIndexCache.delete(wsObj.id);
  }
  store.dirCache.clear();
  await loadDirEntries(wsObj.id, "");
  for (const d of store.expandedDirs) {
    await loadDirEntries(wsObj.id, d).catch(() => {});
  }
  renderTree();
}

export function persistExpandedDirs() {
  const dirs = Array.from(store.expandedDirs);
  const nav = getActiveNavContext();
  if (!nav) return;
  nav.expanded_dirs = dirs;
  api(`/api/v1/navigation-contexts/${nav.id}`, {
    method: "PATCH",
    body: JSON.stringify({ expanded_dirs: dirs }),
  }).catch(() => {});
}

export function collapseAllDirs() {
  store.expandedDirs.clear();
  persistExpandedDirs();
  renderTree();
}

// --- File & Folder CRUD in Files Pane ---

export function openInlineCreate(kind, parentDir = "") {
  const wsObj = getActiveWorkspace();
  if (!wsObj) { alert("Add a workspace first."); return; }
  let effectiveParent = parentDir;
  if (!effectiveParent && (wsObj.extra_roots || []).length > 0) {
    const rootEntries = store.dirCache.get("") || [];
    if (rootEntries.length > 0) effectiveParent = rootEntries[0].path;
  }
  store.pendingFsCreate = { kind, parentDir: effectiveParent };
  const bar = document.getElementById("fs-inline-bar");
  const lbl = document.getElementById("fs-inline-label");
  const inp = document.getElementById("fs-inline-input");
  const prefix = effectiveParent ? `${effectiveParent}/` : "";
  lbl.textContent = kind === "dir"
    ? `New Folder${effectiveParent ? ` in ${effectiveParent}` : ""}`
    : `New File${effectiveParent ? ` in ${effectiveParent}` : ""}`;
  inp.placeholder = kind === "dir" ? `${prefix}new-folder` : `${prefix}new-file.txt`;
  inp.value = prefix;
  bar.classList.add("open");
  inp.focus();
  inp.setSelectionRange(inp.value.length, inp.value.length);
}

export function closeInlineCreate() {
  store.pendingFsCreate = null;
  document.getElementById("fs-inline-bar").classList.remove("open");
  document.getElementById("fs-inline-input").value = "";
}

export async function submitInlineCreate() {
  if (!store.pendingFsCreate) return;
  const wsObj = getActiveWorkspace();
  if (!wsObj) return;
  const raw = document.getElementById("fs-inline-input").value.trim().replace(/^\/+|\/+$/g, "");
  if (!raw) return;
  const { kind } = store.pendingFsCreate;
  try {
    if (kind === "dir") {
      await api(`/api/v1/workspaces/${wsObj.id}/fs/dir`, {
        method: "POST",
        body: JSON.stringify({ path: raw }),
      });
      const parts = raw.split("/");
      let acc = "";
      for (const p of parts) {
        acc = acc ? `${acc}/${p}` : p;
        store.expandedDirs.add(acc);
      }
      persistExpandedDirs();
      closeInlineCreate();
      await reloadTree();
    } else {
      const created = await api(`/api/v1/workspaces/${wsObj.id}/fs/file`, {
        method: "POST",
        body: JSON.stringify({ path: raw, content: "" }),
      });
      const parts = created.path.split("/");
      let acc = "";
      for (let i = 0; i < parts.length - 1; i++) {
        acc = acc ? `${acc}/${parts[i]}` : parts[i];
        store.expandedDirs.add(acc);
      }
      persistExpandedDirs();
      closeInlineCreate();
      await reloadTree();
      const title = parts[parts.length - 1];
      await openFileInSession(wsObj.id, created.path, title);
    }
  } catch (err) {
    alert(`Create failed: ${err.message}`);
  }
}

export async function closeTabsMatchingPath(targetPath) {
  const nav = getActiveNavContext();
  if (!nav || !nav.tabs) return;
  const matching = nav.tabs.filter(
    (t) => t.payload && t.payload.path && (t.payload.path === targetPath || t.payload.path.startsWith(targetPath + "/"))
  );
  if (matching.length === 0) return;
  for (const t of matching) {
    await api(`/api/v1/navigation-contexts/${nav.id}/tabs/${t.id}`, { method: "DELETE" }).catch(() => {});
  }
}

export async function performFsRename(wsId, entry, nextPath) {
  const cleaned = String(nextPath || "").trim().replace(/^\/+|\/+$/g, "");
  if (!cleaned || cleaned === entry.path) return false;
  try {
    const updated = await api(`/api/v1/workspaces/${wsId}/fs/rename`, {
      method: "POST",
      body: JSON.stringify({ from: entry.path, to: cleaned }),
    });
    const wasOpen = store.openFileState && store.openFileState.wsId === wsId && store.openFileState.path === entry.path;
    await closeTabsMatchingPath(entry.path);
    const nextExpanded = new Set();
    let expandedChanged = false;
    for (const d of store.expandedDirs) {
      if (d === entry.path) {
        nextExpanded.add(updated.path);
        expandedChanged = true;
      } else if (d.startsWith(entry.path + "/")) {
        nextExpanded.add(updated.path + d.slice(entry.path.length));
        expandedChanged = true;
      } else {
        nextExpanded.add(d);
      }
    }
    if (expandedChanged) {
      store.expandedDirs = nextExpanded;
      persistExpandedDirs();
    }
    workspaceFileIndexCache.delete(wsId);
    await refreshState();
    await reloadTree();
    if (wasOpen && !updated.is_dir) {
      await openFileInSession(wsId, updated.path, updated.name);
    }
    return true;
  } catch (err) {
    alert(`Rename failed: ${err.message}`);
    return false;
  }
}

export function startInlineRename(wsId, entry, rowEl) {
  const targetRow = rowEl || document.querySelector(`#file-tree .tree-node[data-path="${CSS.escape(entry.path)}"]`);
  if (!targetRow) return;
  const labelEl = targetRow.querySelector(".tree-node-label");
  if (!labelEl) return;
  const wasDraggable = targetRow.draggable;
  targetRow.draggable = false;
  const inp = document.createElement("input");
  inp.className = "tree-rename-input";
  inp.value = entry.name;
  inp.onclick = (e) => e.stopPropagation();
  inp.ondragstart = (e) => { e.preventDefault(); e.stopPropagation(); };
  labelEl.replaceWith(inp);
  inp.focus();
  const dotIdx = !entry.is_dir ? entry.name.lastIndexOf(".") : -1;
  inp.setSelectionRange(0, dotIdx > 0 ? dotIdx : entry.name.length);

  let done = false;
  const finish = async (commit) => {
    if (done) return;
    done = true;
    targetRow.draggable = wasDraggable;
    const val = inp.value.trim();
    if (!commit || !val || val === entry.name) {
      inp.replaceWith(labelEl);
      return;
    }
    const parentDir = entry.path.includes("/") ? entry.path.slice(0, entry.path.lastIndexOf("/")) : "";
    const nextPath = val.includes("/") ? val : (parentDir ? `${parentDir}/${val}` : val);
    const ok = await performFsRename(wsId, entry, nextPath);
    if (!ok) inp.replaceWith(labelEl);
  };
  inp.onkeydown = (e) => {
    e.stopPropagation();
    if (e.key === "Enter") { e.preventDefault(); finish(true); }
    else if (e.key === "Escape") { e.preventDefault(); finish(false); }
  };
  inp.onblur = () => finish(true);
}

export async function renameFsEntry(wsId, entry) {
  startInlineRename(wsId, entry, null);
}

export async function performFsDelete(wsId, entry) {
  try {
    await api(`/api/v1/workspaces/${wsId}/fs?path=${encodeURIComponent(entry.path)}`, {
      method: "DELETE",
    });
    await closeTabsMatchingPath(entry.path);
    for (const d of Array.from(store.expandedDirs)) {
      if (d === entry.path || d.startsWith(entry.path + "/")) {
        store.expandedDirs.delete(d);
      }
    }
    persistExpandedDirs();
    if (store.openFileState && store.openFileState.wsId === wsId && (store.openFileState.path === entry.path || store.openFileState.path.startsWith(entry.path + "/"))) {
      clearEditor();
    }
    workspaceFileIndexCache.delete(wsId);
    await refreshState();
    await reloadTree();
  } catch (err) {
    alert(`Delete failed: ${err.message}`);
  }
}

export async function deleteFsEntry(wsId, entry) {
  await performFsDelete(wsId, entry);
}

export async function duplicateFsEntry(wsId, entry) {
  if (!entry || entry.is_dir) return;
  try {
    const created = await api(`/api/v1/workspaces/${wsId}/fs/duplicate`, {
      method: "POST",
      body: JSON.stringify({ path: entry.path }),
    });
    workspaceFileIndexCache.delete(wsId);
    await reloadTree();
    await openFileInSession(wsId, created.path, created.name);
  } catch (err) {
    alert(`Duplicate failed: ${err.message}`);
  }
}

export async function moveFsEntryToDir(wsId, srcPath, targetDir) {
  if (!srcPath) return;
  const baseName = srcPath.split("/").pop();
  if (!baseName) return;
  const destPath = targetDir ? `${targetDir}/${baseName}` : baseName;
  if (destPath === srcPath) return;
  if (targetDir && (targetDir === srcPath || targetDir.startsWith(srcPath + "/"))) return;
  await performFsRename(wsId, { path: srcPath, name: baseName, is_dir: false }, destPath);
}

export async function uploadOsFilesToDir(wsId, fileList, targetDir) {
  if (!wsId || !fileList || !fileList.length) return;
  let uploadedLast = null;
  for (const file of Array.from(fileList)) {
    const safeName = file.name.replace(/[/\\]/g, "_").trim();
    if (!safeName) continue;
    const destPath = targetDir ? `${targetDir}/${safeName}` : safeName;
    try {
      const res = await fetch(
        `/api/v1/workspaces/${wsId}/fs/upload?path=${encodeURIComponent(destPath)}`,
        { method: "POST", body: file }
      );
      if (res.status === 401) {
        const modal = document.getElementById("lan-unlock-modal");
        if (modal) modal.classList.add("open");
        return;
      }
      if (!res.ok) {
        let msg = `HTTP ${res.status}`;
        try {
          const j = await res.json();
          if (j && j.error) msg = j.error;
        } catch (_) {}
        throw new Error(msg);
      }
      uploadedLast = await res.json();
    } catch (err) {
      alert(`Upload failed for '${safeName}': ${err.message}`);
    }
  }
  if (uploadedLast) {
    if (targetDir) {
      store.expandedDirs.add(targetDir);
      persistExpandedDirs();
    }
    workspaceFileIndexCache.delete(wsId);
    await reloadTree();
    await openFileInSession(wsId, uploadedLast.path, uploadedLast.name);
  }
}

// --- File Tree Context Menu (#fs-context-menu) ---

export function closeFsContextMenu() {
  const menu = document.getElementById("fs-context-menu");
  if (menu) menu.classList.remove("open");
  store.fsCtxTarget = null;
  store.fsDeleteArmed = false;
  const delBtn = menu && menu.querySelector('[data-fs-act="delete"]');
  if (delBtn) {
    delBtn.classList.remove("danger-confirm");
    delBtn.textContent = "✕ Delete";
  }
}

export function openFsContextMenu(x, y, wsId, entry, isVirtualRoot, rowEl) {
  closeTabContextMenu();
  const menu = document.getElementById("fs-context-menu");
  if (!menu) return;
  store.fsCtxTarget = { wsId, entry, isVirtualRoot, rowEl };
  store.fsDeleteArmed = false;
  const show = (sel, vis) => {
    const el = menu.querySelector(sel);
    if (el) el.style.display = vis ? "flex" : "none";
  };
  show('[data-fs-act="new-file"]', entry.is_dir);
  show('[data-fs-act="new-dir"]', entry.is_dir);
  show('[data-fs-act="open-split"]', !entry.is_dir);
  show('[data-fs-act="duplicate"]', !entry.is_dir);
  show('[data-fs-act="rename"]', !isVirtualRoot);
  show('[data-fs-act="delete"]', !isVirtualRoot);
  show('[data-fs-sep="2"]', !isVirtualRoot || !entry.is_dir);
  const delBtn = menu.querySelector('[data-fs-act="delete"]');
  if (delBtn) {
    delBtn.classList.remove("danger-confirm");
    delBtn.textContent = "✕ Delete";
  }
  menu.classList.add("open");
  const maxX = Math.max(8, window.innerWidth - 210);
  const maxY = Math.max(8, window.innerHeight - 280);
  menu.style.left = `${Math.max(8, Math.min(x, maxX))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, maxY))}px`;
}

document.getElementById("fs-context-menu").addEventListener("click", async (ev) => {
  const btn = ev.target.closest("[data-fs-act]");
  if (!btn || !store.fsCtxTarget) return;
  ev.stopPropagation();
  const { wsId, entry, rowEl } = store.fsCtxTarget;
  const act = btn.dataset.fsAct;
  if (act === "delete") {
    if (!store.fsDeleteArmed) {
      store.fsDeleteArmed = true;
      btn.classList.add("danger-confirm");
      btn.textContent = "⚠️ Confirm Delete?";
      return;
    }
    closeFsContextMenu();
    await performFsDelete(wsId, entry);
    return;
  }
  closeFsContextMenu();
  if (act === "new-file") openInlineCreate("file", entry.path);
  else if (act === "new-dir") openInlineCreate("dir", entry.path);
  else if (act === "open-split") {
    if (!store.openFileState) await openFileInSession(wsId, entry.path, entry.name);
    else await openEditorSplit(wsId, entry.path);
  } else if (act === "send-term") sendPathToTerminal(entry.path);
  else if (act === "copy-path") {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(entry.path).catch(() => {});
    }
  } else if (act === "rename") startInlineRename(wsId, entry, rowEl);
  else if (act === "duplicate") await duplicateFsEntry(wsId, entry);
});

// --- Workspace-Wide File Index, Quick Open (Ctrl+P), and Reveal Active File ---

export async function ensureWorkspaceFileIndex(wsId, force = false) {
  if (!wsId) return [];
  if (!force && workspaceFileIndexCache.has(wsId)) {
    return workspaceFileIndexCache.get(wsId);
  }
  try {
    const list = await api(`/api/v1/workspaces/${wsId}/files/index`);
    workspaceFileIndexCache.set(wsId, Array.isArray(list) ? list : []);
    return workspaceFileIndexCache.get(wsId);
  } catch (_) {
    return [];
  }
}

export function fuzzyScoreFile(query, filePath) {
  const q = query.toLowerCase();
  const p = filePath.toLowerCase();
  const base = p.split("/").pop() || p;
  if (base === q) return 1000;
  if (base.startsWith(q)) return 800 - base.length;
  if (base.includes(q)) return 600 - base.indexOf(q);
  if (p.includes(q)) return 400 - p.indexOf(q);
  // Subsequence fuzzy match
  let qi = 0;
  for (let pi = 0; pi < p.length && qi < q.length; pi++) {
    if (p[pi] === q[qi]) qi++;
  }
  return qi === q.length ? 200 - p.length : -1;
}

export async function onFileFilterInput() {
  const wsObj = getActiveWorkspace();
  const q = document.getElementById("file-filter").value.trim();
  if (wsObj && q && !workspaceFileIndexCache.has(wsObj.id)) {
    await ensureWorkspaceFileIndex(wsObj.id);
  }
  renderTree();
}

export async function revealActiveFileInTree() {
  if (!store.openFileState || !store.openFileState.path) return;
  const wsObj = getActiveWorkspace();
  if (!wsObj || wsObj.id !== store.openFileState.wsId) return;
  setSidebarView("files");
  const wsId = store.openFileState.wsId;
  const parts = store.openFileState.path.split("/");
  let acc = "";
  try {
    for (let i = 0; i < parts.length - 1; i++) {
      acc = acc ? `${acc}/${parts[i]}` : parts[i];
      store.expandedDirs.add(acc);
      if (!store.dirCache.has(acc)) await loadDirEntries(wsId, acc);
    }
  } catch (_) {}
  persistExpandedDirs();
  document.getElementById("file-filter").value = "";
  store.treeFocusedPath = store.openFileState.path;
  renderTree();
  const row = document.querySelector(`#file-tree .tree-node[data-path="${CSS.escape(store.openFileState.path)}"]`);
  if (row) {
    row.scrollIntoView({ block: "center", behavior: "smooth" });
  }
}

export async function openQuickOpenModal() {
  const wsObj = getActiveWorkspace();
  if (!wsObj) return;
  const modal = document.getElementById("quick-open-modal");
  const inp = document.getElementById("quick-open-input");
  if (!modal || !inp) return;
  modal.classList.add("open");
  inp.value = "";
  store.quickOpenSelectedIdx = 0;
  renderQuickOpenList();
  inp.focus();
  await ensureWorkspaceFileIndex(wsObj.id, true);
  renderQuickOpenList();
}

export function renderQuickOpenList() {
  const wsObj = getActiveWorkspace();
  const listEl = document.getElementById("quick-open-list");
  const inp = document.getElementById("quick-open-input");
  if (!listEl || !wsObj) return;
  const all = workspaceFileIndexCache.get(wsObj.id) || [];
  const q = (inp ? inp.value : "").trim();
  if (!q) {
    store.quickOpenResults = all.slice(0, 50);
  } else {
    store.quickOpenResults = all
      .map((p) => ({ p, s: fuzzyScoreFile(q, p) }))
      .filter((x) => x.s >= 0)
      .sort((a, b) => b.s - a.s || a.p.localeCompare(b.p))
      .slice(0, 50)
      .map((x) => x.p);
  }
  if (store.quickOpenSelectedIdx >= store.quickOpenResults.length) store.quickOpenSelectedIdx = 0;
  listEl.innerHTML = "";
  if (!store.quickOpenResults.length) {
    listEl.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12px">No matching files.</div>';
    return;
  }
  store.quickOpenResults.forEach((p, idx) => {
    const name = p.split("/").pop() || p;
    const dir = p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
    const item = document.createElement("div");
    item.className = "quick-open-item" + (idx === store.quickOpenSelectedIdx ? " selected" : "");
    item.dataset.path = p;
    item.innerHTML = `<span style="display:flex;align-items:center;gap:6px;min-width:0;overflow:hidden"><span>${fileIcon(name)}</span><span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(name)}</span></span>` +
      (dir ? `<span class="quick-open-path">${escapeHtml(dir)}</span>` : "");
    item.onclick = async () => {
      closeModals();
      await openFileInSession(wsObj.id, p, name);
    };
    listEl.appendChild(item);
  });
  const selEl = listEl.querySelector(".quick-open-item.selected");
  if (selEl) selEl.scrollIntoView({ block: "nearest" });
}

document.getElementById("quick-open-input").addEventListener("input", () => {
  store.quickOpenSelectedIdx = 0;
  renderQuickOpenList();
});
document.getElementById("quick-open-input").addEventListener("keydown", async (ev) => {
  if (ev.key === "Escape") { ev.preventDefault(); closeModals(); return; }
  if (ev.key === "ArrowDown") {
    ev.preventDefault();
    if (store.quickOpenResults.length) store.quickOpenSelectedIdx = (store.quickOpenSelectedIdx + 1) % store.quickOpenResults.length;
    renderQuickOpenList();
  } else if (ev.key === "ArrowUp") {
    ev.preventDefault();
    if (store.quickOpenResults.length) store.quickOpenSelectedIdx = (store.quickOpenSelectedIdx - 1 + store.quickOpenResults.length) % store.quickOpenResults.length;
    renderQuickOpenList();
  } else if (ev.key === "Enter") {
    ev.preventDefault();
    const chosen = store.quickOpenResults[store.quickOpenSelectedIdx];
    const wsObj = getActiveWorkspace();
    if (chosen && wsObj) {
      closeModals();
      await openFileInSession(wsObj.id, chosen, chosen.split("/").pop() || chosen);
    }
  }
});

export function getFileExt(p) {
  const idx = String(p || "").lastIndexOf(".");
  return idx >= 0 ? String(p).slice(idx + 1).toLowerCase() : "";
}
export function isImagePath(p) { return IMAGE_EXTS.has(getFileExt(p)); }
export function isSvgPath(p) { return getFileExt(p) === "svg"; }
export function isPdfPath(p) { return getFileExt(p) === "pdf"; }
export function isSketchPath(p) { return String(p || "").toLowerCase().endsWith(".sketch.json"); }
export function isMediaPath(p) { return isImagePath(p) || isPdfPath(p); }
export function formatBytes(n) {
  const num = Number(n) || 0;
  if (num < 1024) return `${num} B`;
  if (num < 1024 * 1024) return `${(num / 1024).toFixed(1)} KB`;
  return `${(num / (1024 * 1024)).toFixed(2)} MB`;
}
export function mediaRawUrl(wsId, filePath, etag) {
  return `/api/v1/workspaces/${wsId}/file/raw?path=${encodeURIComponent(filePath)}&v=${encodeURIComponent(etag || "")}`;
}

export function fileIcon(name) {
  if (isSketchPath(name)) return "🎨";
  const ext = getFileExt(name);
  if (IMAGE_EXTS.has(ext)) return "🖼️";
  if (ext === "pdf") return "📕";
  if (ext === "rs") return "🦀";
  if (ext === "md") return "📝";
  if (ext === "toml" || ext === "json" || ext === "yml" || ext === "yaml") return "⚙️";
  if (ext === "sh") return "📜";
  if (ext === "html" || ext === "ts" || ext === "js") return "🌐";
  return "📄";
}


export function renderTree() {
  const container = document.getElementById("file-tree");
  container.innerHTML = "";
  const wsObj = getActiveWorkspace();
  if (!wsObj) {
    container.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12px">No workspace selected.</div>';
    return;
  }
  const filter = document.getElementById("file-filter").value.trim().toLowerCase();
  if (filter && workspaceFileIndexCache.has(wsObj.id)) {
    const all = workspaceFileIndexCache.get(wsObj.id) || [];
    const matches = all
      .map((p) => ({ p, s: fuzzyScoreFile(filter, p) }))
      .filter((x) => x.s >= 0)
      .sort((a, b) => b.s - a.s || a.p.localeCompare(b.p))
      .slice(0, 120);
    if (!matches.length) {
      container.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12px">No matching files in workspace.</div>';
      return;
    }
    for (const { p } of matches) {
      const name = p.split("/").pop() || p;
      const parent = p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
      const entryObj = { path: p, name, is_dir: false };
      const row = document.createElement("div");
      row.className = "tree-node"
        + (store.openFileState && store.openFileState.wsId === wsObj.id && store.openFileState.path === p ? " active" : "")
        + (store.treeFocusedPath === p ? " kbd-focus" : "");
      row.dataset.path = p;
      row.dataset.isDir = "0";
      row.dataset.name = name;
      row.style.paddingLeft = "10px";
      row.innerHTML = `<span>${fileIcon(name)}</span><span class="tree-node-label">${escapeHtml(name)}</span>` +
        (parent ? `<span class="tree-node-subpath" title="${escapeHtml(p)}">${escapeHtml(parent)}</span>` : "");
      row.onclick = () => { store.treeFocusedPath = p; openFileInSession(wsObj.id, p, name); };
      const moreBtn = document.createElement("button");
      moreBtn.type = "button";
      moreBtn.className = "tree-more-btn";
      moreBtn.dataset.act = "more";
      moreBtn.textContent = "⋯";
      moreBtn.title = "File actions";
      moreBtn.onclick = (ev) => {
        ev.stopPropagation();
        const menu = document.getElementById("fs-context-menu");
        if (menu && menu.classList.contains("open") && store.fsCtxTarget && store.fsCtxTarget.wsId === wsObj.id && store.fsCtxTarget.entry.path === entryObj.path) {
          closeFsContextMenu();
          return;
        }
        const r = moreBtn.getBoundingClientRect();
        openFsContextMenu(r.right, r.bottom + 4, wsObj.id, entryObj, false, row);
      };
      row.appendChild(moreBtn);
      const mobMore = document.createElement("button");
      mobMore.type = "button";
      mobMore.className = "tree-mob-more";
      mobMore.textContent = "⋯";
      mobMore.onclick = (ev) => { ev.stopPropagation(); openMobileFileActionsSheet(wsObj.id, entryObj, false); };
      row.appendChild(mobMore);
      row.oncontextmenu = (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        openFsContextMenu(ev.clientX, ev.clientY, wsObj.id, entryObj, false, row);
      };
      container.appendChild(row);
    }
    return;
  }
  renderTreeLevel(container, wsObj.id, "", 0, filter);
}

export function renderTreeLevel(container, wsId, relPath, depth, filter) {
  const entries = store.dirCache.get(relPath) || [];
  for (const e of entries) {
    const matches = !filter || e.name.toLowerCase().includes(filter) || e.path.toLowerCase().includes(filter);
    const isExpanded = store.expandedDirs.has(e.path);
    if (matches || (e.is_dir && isExpanded)) {
      const activeWsObj = store.appState.workspaces.find((w) => w.id === wsId);
      const isVirtualRoot = e.is_dir && depth === 0 && activeWsObj && (activeWsObj.extra_roots || []).length > 0;
      const row = document.createElement("div");
      row.className = "tree-node"
        + (store.openFileState && store.openFileState.wsId === wsId && store.openFileState.path === e.path ? " active" : "")
        + (store.treeFocusedPath === e.path ? " kbd-focus" : "")
        + (e.is_git_ignored && !e.is_git_repo ? " git-ignored" : "");
      row.dataset.path = e.path;
      row.dataset.isDir = e.is_dir ? "1" : "0";
      row.dataset.name = e.name;
      if (isVirtualRoot) row.dataset.virtualRoot = "1";
      if (e.is_git_repo) row.dataset.gitRepo = "1";
      if (e.is_git_ignored && !e.is_git_repo) {
        row.dataset.gitIgnored = "1";
        row.title = "Git-ignored";
      }
      row.style.paddingLeft = `${8 + depth * 14}px`;

      // Drag-and-drop move (source)
      if (!isVirtualRoot) {
        row.draggable = true;
        row.ondragstart = (ev) => {
          ev.dataTransfer.setData("application/x-cockpit-path", e.path);
          ev.dataTransfer.effectAllowed = "move";
        };
      }

      if (e.is_dir) {
        const iconHtml = e.is_git_repo
          ? '<span class="git-repo-icon" title="Dedicated Git repository">⑂</span>'
          : '<span class="folder-icon">📁</span>';
        const branchPillHtml = e.is_git_repo
          ? `<span class="git-branch-pill" title="Git repo (${escapeHtml(e.git_branch || "git")}${e.git_ahead ? `, ${e.git_ahead} ahead` : ""}${e.git_dirty ? ", uncommitted changes" : ""})">${e.git_dirty ? '<span class="git-dirty-dot"></span>' : ""}<span>${escapeHtml(e.git_branch || "git")}${e.git_ahead ? ` ↑${e.git_ahead}` : ""}</span></span>`
          : "";
        row.innerHTML = `<span class="caret">${isExpanded ? "▾" : "▸"}</span>${iconHtml}<span class="tree-node-label">${escapeHtml(e.name)}</span>${branchPillHtml}`;

        // Drag-and-drop target on folders (internal move OR OS file upload)
        row.ondragover = (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          container.classList.remove("drag-over-root");
          row.classList.add("drop-target");
        };
        row.ondragleave = () => row.classList.remove("drop-target");
        row.ondrop = async (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          container.classList.remove("drag-over-root");
          row.classList.remove("drop-target");
          if (ev.dataTransfer.files && ev.dataTransfer.files.length > 0) {
            await uploadOsFilesToDir(wsId, ev.dataTransfer.files, e.path);
            return;
          }
          const draggedPath = ev.dataTransfer.getData("application/x-cockpit-path");
          if (draggedPath) await moveFsEntryToDir(wsId, draggedPath, e.path);
        };

        row.onclick = async () => {
          store.treeFocusedPath = e.path;
          if (store.expandedDirs.has(e.path)) {
            store.expandedDirs.delete(e.path);
          } else {
            store.expandedDirs.add(e.path);
            if (!store.dirCache.has(e.path)) await loadDirEntries(wsId, e.path);
          }
          persistExpandedDirs();
          renderTree();
        };
      } else {
        row.innerHTML = `<span class="caret"></span><span>${fileIcon(e.name)}</span><span class="tree-node-label">${escapeHtml(e.name)}</span>`;
        row.onclick = () => { store.treeFocusedPath = e.path; openFileInSession(wsId, e.path, e.name); };
      }

      const moreBtn = document.createElement("button");
      moreBtn.type = "button";
      moreBtn.className = "tree-more-btn";
      moreBtn.dataset.act = "more";
      moreBtn.textContent = "⋯";
      moreBtn.title = "File actions";
      moreBtn.onclick = (ev) => {
        ev.stopPropagation();
        const menu = document.getElementById("fs-context-menu");
        if (menu && menu.classList.contains("open") && store.fsCtxTarget && store.fsCtxTarget.wsId === wsId && store.fsCtxTarget.entry.path === e.path) {
          closeFsContextMenu();
          return;
        }
        const r = moreBtn.getBoundingClientRect();
        openFsContextMenu(r.right, r.bottom + 4, wsId, e, isVirtualRoot, row);
      };
      row.appendChild(moreBtn);

      const mobMore = document.createElement("button");
      mobMore.type = "button";
      mobMore.className = "tree-mob-more";
      mobMore.textContent = "⋯";
      mobMore.onclick = (ev) => { ev.stopPropagation(); openMobileFileActionsSheet(wsId, e, isVirtualRoot); };
      row.appendChild(mobMore);

      row.oncontextmenu = (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        openFsContextMenu(ev.clientX, ev.clientY, wsId, e, isVirtualRoot, row);
      };

      container.appendChild(row);
    }
    if (e.is_dir && isExpanded) {
      renderTreeLevel(container, wsId, e.path, depth + 1, filter);
    }
  }
}

// Root-level drag-and-drop & keyboard navigation on #file-tree
(function initFileTreeInteractions() {
  const tree = document.getElementById("file-tree");
  if (!tree) return;
  tree.addEventListener("dragover", (ev) => {
    if (ev.target.closest(".tree-node[data-is-dir='1']")) return;
    ev.preventDefault();
    tree.classList.add("drag-over-root");
  });
  tree.addEventListener("dragleave", (ev) => {
    if (!ev.relatedTarget || !tree.contains(ev.relatedTarget)) {
      tree.classList.remove("drag-over-root");
    }
  });
  tree.addEventListener("drop", async (ev) => {
    tree.classList.remove("drag-over-root");
    if (ev.target.closest(".tree-node[data-is-dir='1']")) return;
    ev.preventDefault();
    const wsObj = getActiveWorkspace();
    if (!wsObj) return;
    const isMultiRoot = (wsObj.extra_roots || []).length > 0;
    const fileRow = ev.target.closest(".tree-node[data-is-dir='0']");
    let targetDir = "";
    if (fileRow && fileRow.dataset.path) {
      const p = fileRow.dataset.path;
      targetDir = p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
    } else if (isMultiRoot) {
      targetDir = ((store.dirCache.get("") || [])[0]?.path) || "";
    }
    if (ev.dataTransfer.files && ev.dataTransfer.files.length > 0) {
      await uploadOsFilesToDir(wsObj.id, ev.dataTransfer.files, targetDir);
      return;
    }
    const draggedPath = ev.dataTransfer.getData("application/x-cockpit-path");
    if (draggedPath) {
      // In multi-root workspaces, dropping onto empty tree space must not silently move across repos
      if (!fileRow && isMultiRoot) {
        const srcSlug = draggedPath.split("/")[0];
        if (srcSlug && targetDir && srcSlug !== targetDir) return;
      }
      await moveFsEntryToDir(wsObj.id, draggedPath, targetDir);
    }
  });

  tree.addEventListener("keydown", async (ev) => {
    if (ev.target.tagName === "INPUT") return;
    if (ev.key === "Escape") { closeFsContextMenu(); return; }
    const rows = Array.from(tree.querySelectorAll(".tree-node"));
    if (!rows.length) return;
    const wsObj = getActiveWorkspace();
    if (!wsObj) return;
    let curIdx = store.treeFocusedPath ? rows.findIndex((r) => r.dataset.path === store.treeFocusedPath) : -1;
    const setFocusRow = (idx) => {
      rows.forEach((r) => r.classList.remove("kbd-focus"));
      const clamped = Math.max(0, Math.min(rows.length - 1, idx));
      store.treeFocusedPath = rows[clamped].dataset.path || null;
      rows[clamped].classList.add("kbd-focus");
      rows[clamped].scrollIntoView({ block: "nearest" });
    };
    if (ev.key === "ArrowDown") { ev.preventDefault(); setFocusRow(curIdx + 1); }
    else if (ev.key === "ArrowUp") { ev.preventDefault(); setFocusRow(curIdx <= 0 ? 0 : curIdx - 1); }
    else if (curIdx >= 0 && curIdx < rows.length) {
      const row = rows[curIdx];
      const path = row.dataset.path;
      const name = row.dataset.name || path.split("/").pop();
      const isDir = row.dataset.isDir === "1";
      const isVirtualRoot = row.dataset.virtualRoot === "1";
      if (ev.key === "Enter") { ev.preventDefault(); row.click(); }
      else if (ev.key === "ArrowRight" && isDir && !store.expandedDirs.has(path)) { ev.preventDefault(); row.click(); }
      else if (ev.key === "ArrowLeft" && isDir && store.expandedDirs.has(path)) { ev.preventDefault(); row.click(); }
      else if (ev.key === "F2" && !isVirtualRoot) {
        ev.preventDefault();
        startInlineRename(wsObj.id, { path, name, is_dir: isDir }, row);
      } else if (ev.key === "Delete" && !isVirtualRoot) {
        ev.preventDefault();
        const r = row.getBoundingClientRect();
        openFsContextMenu(Math.max(8, r.right - 160), r.bottom + 2, wsObj.id, { path, name, is_dir: isDir }, false, row);
      }
    }
  });
})();

