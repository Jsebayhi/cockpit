import { isMobileViewport, store } from "./state.js";
import { ACP_LIFECYCLE_TIMEOUT_MS, api, countSessionsForContext, getActiveNavContext, getActiveSession, getActiveWorkspace, getCurrentNav, getWorkspaceNavContexts, refreshState, saveNavCtxId, selectNavContext, setClientSession } from "./api.js";
import { openWhiteboard, toggleSessionImagePaste } from "./whiteboard.js";
import { setMobilePane } from "./app.js";
import { clearEditor, openFileInSession, openWebTabModal } from "./editor.js";
import { closeTabsMatchingPath, collapseAllDirs, fileIcon, openInlineCreate, reloadTree, renameFsEntry, selectWorkspace } from "./files.js";
import { focusTabInCurrentContext } from "./media-viewer.js";
import { openArchiveModal, openProfilesModal, openSessionSettingsModal, openSessionSettingsModalFor, openSessionWizard, openWorkspaceModal } from "./modals.js";
import { DEFAULT_NOTIFY_ON, escapeHtml } from "./utils.js";
import { toggleMarkdownPreview } from "./sketchpad.js";
import { flushUnsavedEditorChanges, saveCurrentFile } from "./split-markdown.js";
import { archiveSessionById, fitAndResize, isIdleNotificationsEnabled, openRecoveryModal, renameActiveSession, restartSessionById, resumeSuspendedSession, sessionAttentionBadgeHtml, setMobileDockExpanded, suspendSessionById, syncMobileKeyboardCursorOffset } from "./terminal.js";
import { openAcpTranscriptModal } from "./acp.js";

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
        const activeSess = getActiveSession();
        if (activeSess && activeSess.kind === "acp") {
          if (kbOpen) {
            setTimeout(() => {
              const tl = document.getElementById("acp-timeline");
              if (tl) tl.scrollTop = tl.scrollHeight;
            }, 40);
          }
        } else if (kbOpen) {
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

let mobSessionsTab = "active";

function openMobileRowLifecycleSheet(s) {
  openMobileSheet(s.name, "", (body) => {
    const addBtn = (icon, label, sub, onClick) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "mob-sheet-row";
      b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-main"><span class="mob-sheet-row-title">${escapeHtml(label)}</span>${sub ? `<span class="mob-sheet-row-sub">${escapeHtml(sub)}</span>` : ""}</span>`;
      b.onclick = () => { closeMobileSheet(); onClick(); };
      body.appendChild(b);
    };
    addBtn("🔁", s.can_suspend ? "Restart Session" : "Restart (needs Resume Argv)", s.can_suspend ? "Suspend & resume with current env" : "Set Resume Argv in Settings ›", async () => {
      if (s.can_suspend) await restartSessionById(s.id);
      else {
        setClientSession(s.id);
        await refreshState();
        openSessionSettingsModal(true);
      }
    });
    addBtn("🌙", s.can_suspend ? "Suspend (free RAM)" : "Suspend (needs Resume Argv)", s.can_suspend ? "Stops tmux · resume anytime" : "Set Resume Argv in Settings ›", async () => {
      if (s.can_suspend) await suspendSessionById(s.id);
      else {
        setClientSession(s.id);
        await refreshState();
        openSessionSettingsModal(true);
      }
    });
    addBtn("📦", "Archive Session", "Stops process · searchable in Archive", () => archiveSessionById(s.id, s.name, false, s.attention));
    addBtn("⚙️", "Session Settings", "Alerts, Resume Argv, Env & Paste", () => {
      openSessionSettingsModalFor(s.id, "live", "runtime", s);
    });
  });
}

export function openMobileSessionsSheet(tabOverride = null) {
  if (tabOverride) mobSessionsTab = tabOverride;
  const notifyEnabled = isIdleNotificationsEnabled();
  const bellIcon = notifyEnabled ? "🔔" : "🔕";
  const bellCls = notifyEnabled ? "xs-btn active" : "xs-btn";
  openMobileSheet(
    "Sessions & Workspaces",
    `<div style="display:flex;align-items:center;gap:6px"><button type="button" id="mob-btn-notify-toggle" class="${bellCls}" data-action="toggle-idle-notifications" title="Toggle global notifications">${bellIcon} All</button><button type="button" class="xs-btn primary" data-action="mob-sheet-new-session">+ New Session</button></div>`,
    (body) => {
      const sessions = store.appState.sessions || [];
      const suspSessions = store.appState.suspended_sessions || [];
      const recSessions = store.appState.recoverable_sessions || [];
      const arcCount = store.appState.archive_count || 0;

      const tabs = document.createElement("div");
      tabs.className = "mob-seg-tabs";
      for (const [id, label] of [
        ["active", `Active (${sessions.length})`],
        ["suspended", `Suspended (${suspSessions.length})`],
        ["archive", `📦 Archive${arcCount > 0 ? ` (${arcCount})` : ""}`],
      ]) {
        const t = document.createElement("button");
        t.type = "button";
        t.className = "mob-seg-tab" + (mobSessionsTab === id ? " active" : "");
        t.textContent = label;
        t.onclick = () => openMobileSessionsSheet(id);
        tabs.appendChild(t);
      }
      body.appendChild(tabs);

      if (recSessions.length > 0 && mobSessionsTab === "active") {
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

      if (mobSessionsTab === "active") {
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
            const cmdBin = s.kind === "acp" ? ((s.acp?.command || "").split("/").pop() || "acp") : (((s.command || "shell").trim().split(/\s+/)[0] || "shell").split("/").pop());
            const kindPrefix = s.kind === "acp" ? "✦ " : "";
            const childBadge = s.parent_session_id ? `<span class="ws-sess-child-badge" title="Sub-agent session">↳</span>` : "";
            const wrap = document.createElement("div");
            wrap.className = "mob-sess-row-wrap";
            const row = document.createElement("button");
            row.type = "button";
            row.className = "mob-sheet-row" + (isAct ? " active" : "");
            row.innerHTML = `
              <span class="dot ${s.alive ? "ok" : "err"}"></span>
              <span class="mob-sheet-row-main">
                <span class="mob-sheet-row-title"><span class="mob-row-name">${childBadge}${kindPrefix}${escapeHtml(s.name)}</span>${sessionAttentionBadgeHtml(s)}${s.label ? `<span>· ${escapeHtml(s.label)}</span>` : ""}</span>
                <span class="mob-sheet-row-sub">📁 ${escapeHtml(sessWs ? sessWs.name : "Workspace")} · ${escapeHtml(cmdBin)}</span>
              </span>`;
            row.onclick = async () => {
              await flushUnsavedEditorChanges();
              setClientSession(s.id);
              saveNavCtxId(s.workspace_id, s.navigation_context_id);
              closeMobileSheet();
              setMobilePane("terminal");
              await refreshState();
            };

            const actions = document.createElement("div");
            actions.className = "mob-row-actions";

            const isArmed = (s.notify_on || []).length > 0;
            const muteBtn = document.createElement("button");
            muteBtn.type = "button";
            muteBtn.className = "mob-quick-btn" + (isArmed ? "" : " muted");
            muteBtn.textContent = isArmed ? "🔔" : "🔕";
            muteBtn.title = isArmed ? "Mute alerts for this session" : "Unmute alerts for this session";
            muteBtn.onclick = async () => {
              const nextNotify = isArmed ? [] : [...DEFAULT_NOTIFY_ON];
              await api(`/api/v1/sessions/${s.id}/settings`, {
                method: "PATCH",
                body: JSON.stringify({ notify_on: nextNotify }),
              });
              await refreshState();
              openMobileSessionsSheet("active");
            };

            const suspBtn = document.createElement("button");
            suspBtn.type = "button";
            suspBtn.className = "mob-quick-btn" + (s.can_suspend ? "" : " unconfigured");
            suspBtn.textContent = "🌙";
            suspBtn.title = s.can_suspend ? "Suspend session" : "Set Resume Argv to enable Suspend";
            suspBtn.onclick = async () => {
              if (!s.can_suspend) {
                setClientSession(s.id);
                closeMobileSheet();
                await refreshState();
                openSessionSettingsModal(true);
                return;
              }
              if (s.attention === "working") {
                openMobileConfirmSheet(`Suspend "${s.name}" while working?`, `Suspend "${s.name}"`, async () => {
                  await suspendSessionById(s.id);
                  openMobileSessionsSheet("active");
                });
              } else {
                await suspendSessionById(s.id);
                openMobileSessionsSheet("active");
              }
            };

            const more = document.createElement("button");
            more.type = "button";
            more.className = "mob-quick-btn";
            more.textContent = "⋯";
            more.title = "Session lifecycle actions";
            more.onclick = () => openMobileRowLifecycleSheet(s);

            actions.appendChild(muteBtn);
            actions.appendChild(suspBtn);
            actions.appendChild(more);
            wrap.appendChild(row);
            wrap.appendChild(actions);
            body.appendChild(wrap);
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
      } else if (mobSessionsTab === "suspended") {
        if (suspSessions.length === 0) {
          const empty = document.createElement("div");
          empty.style.cssText = "padding:14px 8px;color:var(--muted);font-size:13px;text-align:center";
          empty.textContent = "No suspended sessions.";
          body.appendChild(empty);
        } else {
          for (const s of suspSessions) {
            const sessWs = (store.appState.workspaces || []).find((w) => w.id === s.workspace_id);
            const kindPrefix = s.kind === "acp" ? "✦ " : "";
            const subLabel = s.kind === "acp" ? ((s.acp?.command || "").split("/").pop() || "acp") : (s.command || "shell");
            const wrap = document.createElement("div");
            wrap.className = "mob-sess-row-wrap";
            const row = document.createElement("button");
            row.type = "button";
            row.className = "mob-sheet-row";
            row.innerHTML = `<span class="dot"></span><span class="mob-sheet-row-main"><span class="mob-sheet-row-title">${kindPrefix}${escapeHtml(s.name)}</span><span class="mob-sheet-row-sub">📁 ${escapeHtml(sessWs ? sessWs.name : "Workspace")} · ${escapeHtml(subLabel)}</span></span>`;
            row.onclick = () => {
              openMobileSheet(s.name, "", (inner) => {
                const addOpt = (icon, label, fn) => {
                  const b = document.createElement("button");
                  b.type = "button";
                  b.className = "mob-sheet-row";
                  b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-title">${escapeHtml(label)}</span>`;
                  b.onclick = () => { closeMobileSheet(); fn(); };
                  inner.appendChild(b);
                };
                if (s.kind === "acp") {
                  addOpt("📖", "View Transcript", () => openAcpTranscriptModal(s.id, s.name, { onResume: () => resumeSuspendedSession(s.id) }));
                }
                addOpt("▶", "Resume Session", () => resumeSuspendedSession(s.id));
                addOpt("⚙️", "Settings & Env", () => openSessionSettingsModalFor(s.id, "suspended", "launch", s));
                addOpt("📦", "Move to Archive", () => archiveSessionById(s.id, s.name, true));
              });
            };
            const actions = document.createElement("div");
            actions.className = "mob-row-actions";
            const resBtn = document.createElement("button");
            resBtn.type = "button";
            resBtn.className = "mob-resume-pill";
            resBtn.textContent = "▶ Resume";
            resBtn.onclick = () => { closeMobileSheet(); resumeSuspendedSession(s.id); };
            const more = document.createElement("button");
            more.type = "button";
            more.className = "mob-quick-btn";
            more.textContent = "⋯";
            more.title = "Suspended session actions";
            more.onclick = () => {
              openMobileSheet(s.name, "", (inner) => {
                const addOpt = (icon, label, fn) => {
                  const b = document.createElement("button");
                  b.type = "button";
                  b.className = "mob-sheet-row";
                  b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-title">${escapeHtml(label)}</span>`;
                  b.onclick = () => { closeMobileSheet(); fn(); };
                  inner.appendChild(b);
                };
                if (s.kind === "acp") {
                  addOpt("📖", "View Transcript", () => openAcpTranscriptModal(s.id, s.name, { onResume: () => resumeSuspendedSession(s.id) }));
                }
                addOpt("⚙️", "Settings & Env", () => openSessionSettingsModalFor(s.id, "suspended", "launch", s));
                addOpt("📦", "Move to Archive", () => archiveSessionById(s.id, s.name, true));
              });
            };
            actions.appendChild(resBtn);
            actions.appendChild(more);
            wrap.appendChild(row);
            wrap.appendChild(actions);
            body.appendChild(wrap);
          }
        }
      } else {
        const searchInput = document.createElement("input");
        searchInput.placeholder = "🔍 Search archived sessions...";
        searchInput.style.cssText = "width:100%;padding:8px 10px;border-radius:8px;border:1px solid var(--border);background:var(--bg);color:var(--text);font-size:13px;margin-bottom:8px";
        const resultsBox = document.createElement("div");
        resultsBox.style.cssText = "display:flex;flex-direction:column;gap:6px";
        let mobArcSeq = 0;
        let mobArcTimer = null;
        const loadMobArchives = async () => {
          const seq = ++mobArcSeq;
          const q = searchInput.value.trim();
          const qs = new URLSearchParams({ limit: "40" });
          if (q) qs.set("q", q);
          try {
            const data = await api(`/api/v1/archives?${qs.toString()}`);
            if (seq !== mobArcSeq) return;
            resultsBox.innerHTML = "";
            if (!data.archives || data.archives.length === 0) {
              resultsBox.innerHTML = '<div style="padding:14px 8px;color:var(--muted);font-size:13px;text-align:center">No archived sessions found.</div>';
              return;
            }
            for (const a of data.archives) {
              const kindPrefix = a.kind === "acp" ? "✦ " : "";
              const subLabel = a.kind === "acp" ? ((a.acp?.command || "").split("/").pop() || "acp") : (a.command || "shell");
              const r = document.createElement("button");
              r.type = "button";
              r.className = "mob-sheet-row";
              r.innerHTML = `<span>📦</span><span class="mob-sheet-row-main"><span class="mob-sheet-row-title">${kindPrefix}${escapeHtml(a.name)}</span><span class="mob-sheet-row-sub">📁 ${escapeHtml(a.workspace_name)} · ${escapeHtml(subLabel)}</span></span>`;
              const resumeArchived = async () => {
                const res = await api(`/api/v1/archives/${a.id}/resume`, {
                  method: "POST",
                  timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
                });
                if (res && res.session_id) setClientSession(res.session_id);
                setMobilePane("terminal");
                await refreshState();
              };
              r.onclick = () => {
                openMobileSheet(a.name, "", (inner) => {
                  const addOpt = (icon, label, fn, danger = false) => {
                    const b = document.createElement("button");
                    b.type = "button";
                    b.className = "mob-sheet-row" + (danger ? " danger" : "");
                    b.innerHTML = `<span>${icon}</span><span class="mob-sheet-row-title">${escapeHtml(label)}</span>`;
                    b.onclick = () => { closeMobileSheet(); fn(); };
                    inner.appendChild(b);
                  };
                  if (a.kind === "acp") {
                    addOpt("📖", "View Transcript", () => openAcpTranscriptModal(a.id, a.name, { onResume: resumeArchived }));
                  }
                  addOpt("▶", "Resume Session", resumeArchived);
                  addOpt("⚙️", "Settings & Env", () => openSessionSettingsModalFor(a.id, "archived", "launch", a));
                  addOpt("🗑️", "Delete Permanently", () => {
                    openMobileConfirmSheet(`Delete "${a.name}" permanently?`, "Confirm Delete", async () => {
                      await api(`/api/v1/archives/${a.id}`, { method: "DELETE" });
                      await refreshState();
                    });
                  }, true);
                });
              };
              resultsBox.appendChild(r);
            }
          } catch (_) {}
        };
        searchInput.oninput = () => {
          if (mobArcTimer) clearTimeout(mobArcTimer);
          mobArcTimer = setTimeout(() => { mobArcTimer = null; loadMobArchives(); }, 150);
        };
        body.appendChild(searchInput);
        body.appendChild(resultsBox);
        loadMobArchives();
      }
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
      if (activeSess.kind !== "acp") {
        if (activeSess.supports_image_paste) {
          addBtn("🎨", "Whiteboard (Draw & Paste)", () => openWhiteboard());
        }
        addBtn(
          activeSess.supports_image_paste ? "🚫" : "🖼️",
          activeSess.supports_image_paste ? "Disable Whiteboard for Session" : "Enable Whiteboard for Session",
          () => toggleSessionImagePaste(activeSess.id, !activeSess.supports_image_paste)
        );
        addBtn("📖", "60fps Scrollback Reader (1000 lines)", () => openMobileScrollbackReader());
      } else {
        addBtn("📖", "View Full Transcript", () => openAcpTranscriptModal(activeSess.id, activeSess.name));
      }
      addBtn("⚙️", "Session Settings (Alerts & Agent)", () => openSessionSettingsModal());
      if (activeSess.kind !== "acp") {
        addBtn("⤢", "Fit Terminal to Phone", () => fitAndResize(true));
      }
      addBtn("✏️", `Rename "${activeSess.name}"`, () => renameActiveSession());

      const lcSec = document.createElement("div");
      lcSec.className = "mob-sheet-section";
      lcSec.textContent = "Session Lifecycle";
      body.appendChild(lcSec);

      const suspRow = document.createElement("button");
      suspRow.type = "button";
      suspRow.className = "mob-sheet-row";
      if (!activeSess.can_suspend) suspRow.style.opacity = "0.7";
      const suspSub = activeSess.can_suspend
        ? "Stops tmux · frees RAM"
        : (activeSess.resume_readiness === "missing_resume_id"
          ? "Waiting for session ID..."
          : "Set Resume Argv to enable ›");
      suspRow.innerHTML = `<span>🌙</span><span class="mob-sheet-row-main"><span class="mob-sheet-row-title">Suspend "${escapeHtml(activeSess.name)}"</span><span class="mob-sheet-row-sub">${escapeHtml(suspSub)}</span></span>`;
      suspRow.onclick = () => {
        closeMobileSheet();
        if (activeSess.can_suspend) suspendSessionById(activeSess.id);
        else openSessionSettingsModal(true);
      };
      body.appendChild(suspRow);

      addBtn("📦", `Archive "${activeSess.name}"`, () => archiveSessionById(activeSess.id, activeSess.name, false, activeSess.attention));
    }
    if (store.currentMobilePane === "files") {
      addBtn("📄", "New File", () => openInlineCreate("file", ""));
      addBtn("📁", "New Folder", () => openInlineCreate("dir", ""));
      addBtn("↻", "Refresh File Tree", () => reloadTree());
      addBtn("⊟", "Collapse All Folders", () => collapseAllDirs());
    }
    addBtn("⚡", "New Session", () => openSessionWizard());
    addBtn("📦", "Search Archive", () => openArchiveModal("archived"));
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

