import { isMobileViewport, store } from "./state.js";
import { api, countSessionsForContext, getActiveNavContext, getActiveSession, getActiveWorkspace, getCurrentNav, getWorkspaceNavContexts, refreshState, saveNavCtxId, selectNavContext, setClientSession } from "./api.js";
import { openWhiteboard, toggleSessionImagePaste } from "./whiteboard.js";
import { setMobilePane } from "./app.js";
import { clearEditor, openFileInSession, openWebTabModal } from "./editor.js";
import { closeTabsMatchingPath, collapseAllDirs, fileIcon, openInlineCreate, reloadTree, renameFsEntry, selectWorkspace } from "./files.js";
import { focusTabInCurrentContext } from "./media-viewer.js";
import { escapeHtml, openProfilesModal, openSessionSettingsModal, openSessionWizard, openWorkspaceModal } from "./modals.js";
import { toggleMarkdownPreview } from "./sketchpad.js";
import { flushUnsavedEditorChanges, saveCurrentFile } from "./split-markdown.js";
import { fitAndResize, isIdleNotificationsEnabled, openRecoveryModal, renameActiveSession, sessionAttentionBadgeHtml, setMobileDockExpanded, syncMobileKeyboardCursorOffset } from "./terminal.js";

// --- Mobile visualViewport Soft-Keyboard Lock ---
if (window.visualViewport) {
  let vvRaf = null;
  const syncVisualViewport = () => {
    if (vvRaf) return;
    vvRaf = requestAnimationFrame(() => {
      vvRaf = null;
      if (!isMobileViewport()) {
        document.documentElement.classList.remove("kb-open");
        document.documentElement.style.removeProperty("--vvh");
        document.documentElement.style.removeProperty("--vv-top");
        document.documentElement.style.removeProperty("--xterm-kb-lock-h");
        document.documentElement.style.removeProperty("--xterm-kb-offset");
        return;
      }
      const vv = window.visualViewport;
      const kbOpen = (window.innerHeight - vv.height) > 120;
      const wasKbOpen = document.documentElement.classList.contains("kb-open");
      if (!wasKbOpen && kbOpen) {
        setMobileDockExpanded(false);
        const wrap = document.getElementById("xterm-wrap");
        if (wrap && wrap.clientHeight > 0) {
          document.documentElement.style.setProperty("--xterm-kb-lock-h", `${wrap.clientHeight}px`);
        }
      } else if (wasKbOpen && !kbOpen) {
        document.documentElement.style.removeProperty("--xterm-kb-lock-h");
        document.documentElement.style.removeProperty("--xterm-kb-offset");
      }
      document.documentElement.style.setProperty("--vvh", `${Math.round(vv.height)}px`);
      document.documentElement.style.setProperty("--vv-top", `${Math.round(vv.offsetTop)}px`);
      document.documentElement.classList.toggle("kb-open", kbOpen);
      if (store.currentMobilePane === "terminal") {
        if (kbOpen) {
          setTimeout(() => {
            syncMobileKeyboardCursorOffset();
            store.term.scrollToBottom();
          }, 40);
        } else if (wasKbOpen) {
          setTimeout(() => fitAndResize(false), 60);
        } else {
          setTimeout(() => fitAndResize(false), 40);
        }
      }
    });
  };
  window.visualViewport.addEventListener("resize", syncVisualViewport);
  window.visualViewport.addEventListener("scroll", syncVisualViewport);
  syncVisualViewport();
}


// --- Mobile Unified Top Bar & Slide-Up Bottom Sheets ---
export function updateMobileChrome() {
  const labelEl = document.getElementById("mob-ctx-label");
  const actBtn = document.getElementById("mob-ctx-action");
  const countBadge = document.getElementById("mob-sess-count");
  if (!labelEl || !actBtn) return;

  const sessions = store.appState.sessions || [];
  if (countBadge) {
    countBadge.textContent = String(sessions.length);
    countBadge.classList.toggle("empty", sessions.length === 0);
  }

  const activeSess = getActiveSession();
  const wsObj = getActiveWorkspace();
  const currentNav = getCurrentNav();

  const navPill = document.getElementById("mob-nav-ctx-pill");
  const navLabel = document.getElementById("mob-nav-ctx-label");
  if (navPill && navLabel) {
    if (currentNav) {
      const linkedCount = countSessionsForContext(currentNav.id);
      const sharedTag = linkedCount > 1 ? ` (×${linkedCount})` : "";
      navLabel.textContent = `🗂 ${currentNav.name}${sharedTag}`;
      navPill.style.display = "inline-flex";
    } else {
      navPill.style.display = "none";
    }
  }

  actBtn.className = "mob-icon-btn";
  if (store.currentMobilePane === "terminal") {
    labelEl.textContent = activeSess ? activeSess.name : (wsObj ? wsObj.name : "No session");
    actBtn.style.display = "inline-flex";
    actBtn.textContent = "⤢";
    actBtn.title = "Fit terminal to phone";
  } else if (store.currentMobilePane === "files") {
    labelEl.textContent = wsObj ? `📁 ${wsObj.name}` : "Select Workspace";
    actBtn.style.display = "inline-flex";
    actBtn.textContent = "🔍";
    actBtn.title = "Filter files";
  } else {
    const tabCount = (currentNav && currentNav.tabs) ? currentNav.tabs.length : 0;
    const activeTab = (currentNav && currentNav.tabs) ? currentNav.tabs.find((t) => t.id === currentNav.active_tab) : null;
    if (activeTab && activeTab.payload && activeTab.payload.kind === "web") {
      labelEl.textContent = `🌐 ${activeTab.title}${tabCount > 1 ? ` (${tabCount})` : ""}`;
      actBtn.style.display = "none";
      return;
    }
    const fname = store.openFileState ? store.openFileState.path.split("/").pop() : "No file open";
    const dirty = store.openFileState && store.monacoEditor && !store.openFileState.isBinary && store.monacoEditor.getValue() !== store.openFileState.originalContent;
    labelEl.textContent = `${fname}${dirty ? " ●" : ""}${tabCount > 1 ? ` (${tabCount})` : ""}`;
    if (dirty) {
      actBtn.style.display = "inline-flex";
      actBtn.className = "mob-icon-btn primary";
      actBtn.textContent = "Save";
    } else if (store.openFileState && (store.openFileState.isMarkdown || store.openFileState.isSvg)) {
      actBtn.style.display = "inline-flex";
      actBtn.textContent = store.openFileState.previewMode ? "Edit" : "Preview";
    } else {
      actBtn.style.display = "none";
    }
  }
}

export function runMobileContextAction() {
  if (store.currentMobilePane === "terminal") {
    fitAndResize(true);
  } else if (store.currentMobilePane === "files") {
    const fw = document.querySelector("#pane-files .filter-wrap");
    if (!fw) return;
    fw.classList.toggle("mob-open");
    if (fw.classList.contains("mob-open")) {
      document.getElementById("file-filter")?.focus();
    }
  } else if (store.currentMobilePane === "editor") {
    const dirty = store.openFileState && store.monacoEditor && !store.openFileState.isBinary && store.monacoEditor.getValue() !== store.openFileState.originalContent;
    if (dirty) saveCurrentFile();
    else if (store.openFileState && (store.openFileState.isMarkdown || store.openFileState.isSvg)) {
      toggleMarkdownPreview();
      updateMobileChrome();
    }
  }
}

export function openMobileSheet(title, hdrActionHtml, buildBodyFn) {
  document.getElementById("mob-sheet-title").textContent = title;
  document.getElementById("mob-sheet-hdr-action").innerHTML = hdrActionHtml || "";
  const body = document.getElementById("mob-sheet-body");
  body.innerHTML = "";
  buildBodyFn(body);
  document.getElementById("mob-sheet-backdrop").classList.add("open");
}

export function closeMobileSheet() {
  document.getElementById("mob-sheet-backdrop").classList.remove("open");
}

export function openMobileContextSheet() {
  if (store.currentMobilePane === "editor") openMobileTabsSheet();
  else openMobileSessionsSheet();
}

export function openMobileSessionsSheet() {
  const notifyEnabled = isIdleNotificationsEnabled();
  const bellIcon = notifyEnabled ? "🔔" : "🔕";
  const bellCls = notifyEnabled ? "xs-btn active" : "xs-btn";
  openMobileSheet(
    "Sessions & Workspaces",
    `<div style="display:flex;align-items:center;gap:6px"><button type="button" id="mob-btn-notify-toggle" class="${bellCls}" data-action="toggle-idle-notifications" title="Toggle idle session notifications">${bellIcon}</button><button type="button" class="xs-btn primary" data-action="mob-sheet-new-session">+ New Session</button></div>`,
    (body) => {
      const sessions = store.appState.sessions || [];
      const recSessions = store.appState.recoverable_sessions || [];
      if (recSessions.length > 0) {
        const recBanner = document.createElement("button");
        recBanner.type = "button";
        recBanner.className = "mob-sheet-row";
        recBanner.style.cssText = "border-color:#d2992266;background:#d299221a;color:#e3b341";
        recBanner.innerHTML = `<span>↺</span><span class="mob-sheet-row-main"><span class="mob-sheet-row-title">Restore ${recSessions.length} session${recSessions.length === 1 ? "" : "s"} from last reboot</span><span class="mob-sheet-row-sub">Tap to choose which sessions to reopen</span></span>`;
        recBanner.onclick = () => {
          closeMobileSheet();
          openRecoveryModal();
        };
        body.appendChild(recBanner);
      }
      const activeSess = getActiveSession();
      if (sessions.length === 0) {
        const empty = document.createElement("div");
        empty.style.cssText = "padding:14px 8px;color:var(--muted);font-size:13px;text-align:center";
        empty.textContent = "No active sessions yet. Tap + New Session to launch one.";
        body.appendChild(empty);
      } else {
        for (const s of sessions) {
          const sessWs = (store.appState.workspaces || []).find((w) => w.id === s.workspace_id);
          const isAct = activeSess && activeSess.id === s.id;
          const row = document.createElement("button");
          row.type = "button";
          row.className = "mob-sheet-row" + (isAct ? " active" : "");
          row.innerHTML = `
            <span class="dot ${s.alive ? "ok" : "err"}"></span>
            <span class="mob-sheet-row-main">
              <span class="mob-sheet-row-title">${escapeHtml(s.name)}${sessionAttentionBadgeHtml(s)}${s.label ? ` · ${escapeHtml(s.label)}` : ""}</span>
              <span class="mob-sheet-row-sub">📁 ${escapeHtml(sessWs ? sessWs.name : "Workspace")}</span>
            </span>`;
          row.onclick = async () => {
            await flushUnsavedEditorChanges();
            setClientSession(s.id);
            saveNavCtxId(s.workspace_id, s.navigation_context_id);
            closeMobileSheet();
            setMobilePane("terminal");
            await refreshState();
          };
          body.appendChild(row);
        }
      }

      const sec = document.createElement("div");
      sec.className = "mob-sheet-section";
      sec.textContent = "Workspaces";
      body.appendChild(sec);

      const chips = document.createElement("div");
      chips.className = "mob-chip-row";
      for (const w of (store.appState.workspaces || [])) {
        const chip = document.createElement("button");
        chip.type = "button";
        chip.className = "mob-chip" + (w.id === store.selectedWorkspaceId ? " active" : "");
        chip.textContent = `📁 ${w.name}`;
        chip.onclick = async () => {
          closeMobileSheet();
          await selectWorkspace(w.id);
        };
        chips.appendChild(chip);
      }
      const addWs = document.createElement("button");
      addWs.type = "button";
      addWs.className = "mob-chip";
      addWs.textContent = "+ Workspace";
      addWs.onclick = () => { closeMobileSheet(); openWorkspaceModal(); };
      chips.appendChild(addWs);
      body.appendChild(chips);
    }
  );
}

export function openMobileNavCtxSheet() {
  const wsObj = getActiveWorkspace();
  const activeNav = getActiveNavContext();
  const contexts = wsObj ? getWorkspaceNavContexts(wsObj.id) : [];
  openMobileSheet(
    "Navigation Contexts",
    `<button type="button" class="xs-btn primary" data-action="mob-sheet-new-nav-ctx">+ New</button>`,
    (body) => {
      if (contexts.length === 0) {
        const empty = document.createElement("div");
        empty.style.cssText = "padding:14px 8px;color:var(--muted);font-size:13px;text-align:center";
        empty.textContent = wsObj ? "No navigation contexts yet." : "Add a workspace first.";
        body.appendChild(empty);
        return;
      }
      for (const ctx of contexts) {
        const isAct = activeNav && activeNav.id === ctx.id;
        const linkedCount = countSessionsForContext(ctx.id);
        const tabCount = (ctx.tabs || []).length;
        const sub = `${tabCount} tab${tabCount === 1 ? "" : "s"} • ${linkedCount > 0 ? `${linkedCount} session${linkedCount > 1 ? "s" : ""}` : "standalone"}`;
        const row = document.createElement("button");
        row.type = "button";
        row.className = "mob-sheet-row" + (isAct ? " active" : "");
        row.dataset.mobNavCtxId = ctx.id;
        row.innerHTML = `
          <span>🗂</span>
          <span class="mob-sheet-row-main">
            <span class="mob-sheet-row-title">${escapeHtml(ctx.name)}</span>
            <span class="mob-sheet-row-sub">${escapeHtml(sub)}</span>
          </span>`;
        row.onclick = async () => {
          closeMobileSheet();
          await selectNavContext(ctx.id);
        };
        body.appendChild(row);
      }
    }
  );
}

export function openMobileTabsSheet() {
  const nav = getActiveNavContext();
  const tabs = (nav && nav.tabs) || [];
  const wsObj = getActiveWorkspace();
  const wsCtxs = wsObj ? getWorkspaceNavContexts(wsObj.id) : [];
  openMobileSheet(
    `Open Tabs (${tabs.length})`,
    `<button type="button" class="xs-btn" data-action="mob-sheet-browse-files">+ Browse</button>`,
    (body) => {
      const modeRow = document.createElement("div");
      modeRow.className = "mob-chip-row";
      for (const ctx of wsCtxs) {
        const chip = document.createElement("button");
        chip.type = "button";
        chip.className = "mob-chip" + (nav && nav.id === ctx.id ? " active" : "");
        chip.textContent = `🗂 ${ctx.name}`;
        chip.onclick = async () => {
          await selectNavContext(ctx.id);
          openMobileTabsSheet();
        };
        modeRow.appendChild(chip);
      }
      const newWebChip = document.createElement("button");
      newWebChip.type = "button";
      newWebChip.className = "xs-btn";
      newWebChip.textContent = "+🌐 Web";
      newWebChip.onclick = () => { closeMobileSheet(); openWebTabModal(); };
      modeRow.appendChild(newWebChip);
      body.appendChild(modeRow);

      if (tabs.length === 0) {
        const empty = document.createElement("div");
        empty.style.cssText = "padding:14px 8px;color:var(--muted);font-size:13px;text-align:center";
        empty.textContent = "No open tabs in this context.";
        body.appendChild(empty);
        return;
      }
      for (const t of tabs) {
        const isAct = nav && t.id === nav.active_tab;
        const isWeb = Boolean(t.payload && t.payload.kind === "web");
        const sub = isWeb ? (t.payload.url || "") : ((t.payload && t.payload.path) || t.title);
        const row = document.createElement("div");
        row.className = "mob-sheet-row" + (isAct ? " active" : "");
        row.innerHTML = `
          <span>${isWeb ? "🌐" : fileIcon(t.title)}</span>
          <span class="mob-sheet-row-main">
            <span class="mob-sheet-row-title">${escapeHtml(t.title)}</span>
            <span class="mob-sheet-row-sub">${escapeHtml(sub)}</span>
          </span>
          <button type="button" class="icon-btn" data-close-tab="1" title="Close">✕</button>`;
        row.onclick = async (ev) => {
          if (ev.target.closest("[data-close-tab]")) {
            if (nav) await api(`/api/v1/navigation-contexts/${nav.id}/tabs/${t.id}`, { method: "DELETE" });
            await refreshState();
            openMobileTabsSheet();
            return;
          }
          closeMobileSheet();
          await focusTabInCurrentContext(t.id, wsObj?.id, t);
          await refreshState();
        };
        body.appendChild(row);
      }
    }
  );
}

export function openMobileCopyOutputSheet() {
  const buf = store.term.buffer.active;
  const total = buf.length;
  const start = Math.max(0, total - 150);
  const lines = [];
  for (let i = start; i < total; i++) {
    const ln = buf.getLine(i);
    if (ln) lines.push(ln.translateToString(true));
  }
  const text = lines.join("\n").trimEnd();
  openMobileSheet("Copy Terminal Output", "", (body) => {
    const pre = document.createElement("pre");
    pre.style.cssText = "margin:0;padding:10px;background:var(--bg);border:1px solid var(--border);border-radius:8px;font-size:11.5px;line-height:1.4;white-space:pre-wrap;word-break:break-word;user-select:text;-webkit-user-select:text";
    pre.textContent = text || "(empty)";
    body.appendChild(pre);
  });
}

export function toggleSessAdvanced() {
  const box = document.getElementById("sess-adv-fields");
  const caret = document.getElementById("sess-adv-caret");
  if (!box) return;
  const open = box.classList.toggle("open");
  if (caret) caret.textContent = open ? "▴" : "▾";
}

export async function refreshMobileScrollbackReader() {
  const pre = document.getElementById("mob-reader-pre");
  const active = getActiveSession();
  if (!pre) return;
  if (!active) {
    pre.textContent = "(no active session)";
    return;
  }
  pre.textContent = "Loading scrollback…";
  try {
    const res = await api(`/api/v1/sessions/${active.id}/scrollback?lines=1000`);
    pre.textContent = (res.content || "").trimEnd() || "(empty)";
    requestAnimationFrame(() => { pre.scrollTop = pre.scrollHeight; });
  } catch (e) {
    pre.textContent = `Failed to load scrollback: ${e.message}`;
  }
}

export async function openMobileScrollbackReader() {
  setMobileDockExpanded(false);
  const ov = document.getElementById("mob-reader-overlay");
  if (!ov) return;
  ov.classList.add("open");
  await refreshMobileScrollbackReader();
}

export function closeMobileScrollbackReader() {
  const ov = document.getElementById("mob-reader-overlay");
  if (ov) ov.classList.remove("open");
}

export async function copyMobileScrollbackReader() {
  const pre = document.getElementById("mob-reader-pre");
  const btn = document.getElementById("btn-reader-copy");
  if (!pre) return;
  await navigator.clipboard.writeText(pre.textContent || "").catch(() => {});
  if (btn) {
    btn.textContent = "✅ Copied";
    setTimeout(() => { btn.textContent = "📋 Copy"; }, 1500);
  }
}

export function openMobileConfirmSheet(title, confirmLabel, onConfirm) {
  openMobileSheet(title, "", (body) => {
    const confirmBtn = document.createElement("button");
    confirmBtn.type = "button";
    confirmBtn.className = "mob-sheet-row danger";
    confirmBtn.innerHTML = `<span>🗑️</span><span class="mob-sheet-row-title">${escapeHtml(confirmLabel)}</span>`;
    confirmBtn.onclick = async () => { closeMobileSheet(); await onConfirm(); };
    body.appendChild(confirmBtn);
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "mob-sheet-row";
    cancelBtn.innerHTML = `<span>✕</span><span class="mob-sheet-row-title">Cancel</span>`;
    cancelBtn.onclick = () => closeMobileSheet();
    body.appendChild(cancelBtn);
  });
}

export function openMobileOverflowSheet() {
  const activeSess = getActiveSession();
  openMobileSheet("Actions", "", (body) => {
    const addBtn = (icon, label, onClick, danger = false) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "mob-sheet-row" + (danger ? " danger" : "");
      b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-title">${escapeHtml(label)}</span>`;
      b.onclick = () => { closeMobileSheet(); onClick(); };
      body.appendChild(b);
    };
    if (store.currentMobilePane === "terminal" && activeSess) {
      if (activeSess.supports_image_paste) {
        addBtn("🎨", "Whiteboard (Draw & Paste)", () => openWhiteboard());
      }
      addBtn(
        activeSess.supports_image_paste ? "🚫" : "🖼️",
        activeSess.supports_image_paste ? "Disable Whiteboard for Session" : "Enable Whiteboard for Session",
        () => toggleSessionImagePaste(activeSess.id, !activeSess.supports_image_paste)
      );
      addBtn("📖", "60fps Scrollback Reader (1000 lines)", () => openMobileScrollbackReader());
      addBtn("⚙️", "Session Settings (Agent & Paste)", () => openSessionSettingsModal());
      addBtn("⤢", "Fit Terminal to Phone", () => fitAndResize(true));
      addBtn("✏️", `Rename "${activeSess.name}"`, () => renameActiveSession());
      addBtn("🗑️", `Kill "${activeSess.name}"`, () => {
        openMobileConfirmSheet(`Kill session "${activeSess.name}"?`, `Confirm Kill "${activeSess.name}"`, async () => {
          await api(`/api/v1/sessions/${activeSess.id}`, { method: "DELETE" });
          await refreshState();
        });
      }, true);
    }
    if (store.currentMobilePane === "files") {
      addBtn("📄", "New File", () => openInlineCreate("file", ""));
      addBtn("📁", "New Folder", () => openInlineCreate("dir", ""));
      addBtn("↻", "Refresh File Tree", () => reloadTree());
      addBtn("⊟", "Collapse All Folders", () => collapseAllDirs());
    }
    addBtn("⚡", "New Session", () => openSessionWizard());
    addBtn("⚙️", "Manage Profiles", () => openProfilesModal());
    const ver = document.createElement("div");
    ver.style.cssText = "padding:8px 4px 2px 4px;font-size:11px;color:var(--muted);text-align:center";
    ver.textContent = store.appState.version ? `Cockpit v${store.appState.version}` : "Cockpit";
    body.appendChild(ver);
  });
}

export function openMobileFileActionsSheet(wsId, entry, isVirtualRoot) {
  openMobileSheet(entry.name, "", (body) => {
    const addBtn = (icon, label, onClick, danger = false) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "mob-sheet-row" + (danger ? " danger" : "");
      b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-title">${escapeHtml(label)}</span>`;
      b.onclick = () => { closeMobileSheet(); onClick(); };
      body.appendChild(b);
    };
    if (entry.is_dir) {
      addBtn("📄", `New File in ${entry.name}`, () => openInlineCreate("file", entry.path));
      addBtn("📁", `New Folder in ${entry.name}`, () => openInlineCreate("dir", entry.path));
    } else {
      addBtn("📝", "Open File", () => openFileInSession(wsId, entry.path, entry.name));
    }
    if (!isVirtualRoot) {
      addBtn("✏️", "Rename", () => renameFsEntry(wsId, entry));
      addBtn("🗑️", "Delete", () => {
        openMobileConfirmSheet(`Delete "${entry.name}"?`, `Confirm Delete "${entry.name}"`, async () => {
          await api(`/api/v1/workspaces/${wsId}/fs?path=${encodeURIComponent(entry.path)}`, { method: "DELETE" });
          await closeTabsMatchingPath(entry.path);
          if (store.openFileState && store.openFileState.wsId === wsId && (store.openFileState.path === entry.path || store.openFileState.path.startsWith(entry.path + "/"))) {
            clearEditor();
          }
          await refreshState();
          await reloadTree();
        });
      }, true);
    }
  });
}

