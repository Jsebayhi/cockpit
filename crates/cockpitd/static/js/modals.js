import { pluginLogsCache, store } from "./state.js";
import { ACP_LIFECYCLE_TIMEOUT_MS, api, countSessionsForContext, getActiveSession, getActiveWorkspace, refreshState, saveNavCtxId, setClientSession } from "./api.js";
import { setMobilePane } from "./app.js";
import { archiveSessionById, closeSuspendedPopover, isIdleNotificationsEnabled, restartSessionById, resumeSuspendedSession, suspendSessionById, toggleIdleNotifications } from "./terminal.js";
import { DEFAULT_NOTIFY_ON, escapeHtml, joinLines, joinTokens, splitLines, splitTokens } from "./utils.js";
import { closeAcpTranscriptModal, getAcpStateSnapshot, openAcpTranscriptModal } from "./acp.js";

// --- Modals: Workspace, Session Wizard, Folder Browser, Profiles CRUD ---
export function folderBasename(rawPath) {
  const cleaned = (rawPath || "").trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : cleaned;
}

const NOTIFY_TRIGGER_DEFS = [
  { id: "needs_input", label: "Needs input" },
  { id: "idle", label: "Idle" },
  { id: "working", label: "Working" },
];

export function renderNotifyTriggerChips(containerId, selectedStates) {
  const host = document.getElementById(containerId);
  if (!host) return;
  const activeSet = new Set(Array.isArray(selectedStates) ? selectedStates : DEFAULT_NOTIFY_ON);
  host.innerHTML = "";
  const wrap = document.createElement("div");
  wrap.className = "notify-chip-wrap";

  if (!isIdleNotificationsEnabled()) {
    const warn = document.createElement("div");
    warn.className = "notify-muted-banner";
    warn.innerHTML = '<span>🔕 Global alerts are muted</span>';
    const unmute = document.createElement("button");
    unmute.type = "button";
    unmute.className = "xs-btn";
    unmute.textContent = "Unmute";
    unmute.onclick = async () => {
      await toggleIdleNotifications();
      renderNotifyTriggerChips(containerId, readNotifyTriggerChips(containerId));
    };
    warn.appendChild(unmute);
    wrap.appendChild(warn);
  }

  const hdr = document.createElement("div");
  hdr.className = "notify-chip-hdr";
  hdr.innerHTML = '<label style="margin:0;font-size:12px">Notify me when this session is:</label>';
  const presets = document.createElement("div");
  presets.className = "notify-presets";
  const defBtn = document.createElement("button");
  defBtn.type = "button";
  defBtn.className = "notify-preset-link";
  defBtn.textContent = "Default";
  defBtn.onclick = () => renderNotifyTriggerChips(containerId, DEFAULT_NOTIFY_ON);
  const muteBtn = document.createElement("button");
  muteBtn.type = "button";
  muteBtn.className = "notify-preset-link";
  muteBtn.textContent = "Mute";
  muteBtn.onclick = () => renderNotifyTriggerChips(containerId, []);
  presets.appendChild(defBtn);
  presets.appendChild(muteBtn);
  hdr.appendChild(presets);
  wrap.appendChild(hdr);

  const bar = document.createElement("div");
  bar.className = "notify-chip-bar";
  for (const def of NOTIFY_TRIGGER_DEFS) {
    const btn = document.createElement("button");
    btn.type = "button";
    const isOn = activeSet.has(def.id);
    btn.className = "notify-chip" + (isOn ? " active" : "");
    btn.dataset.state = def.id;
    btn.setAttribute("role", "switch");
    btn.setAttribute("aria-checked", isOn ? "true" : "false");
    btn.textContent = `${isOn ? "✓ " : ""}${def.label}`;
    btn.onclick = () => {
      const nextOn = !btn.classList.contains("active");
      btn.classList.toggle("active", nextOn);
      btn.setAttribute("aria-checked", nextOn ? "true" : "false");
      btn.textContent = `${nextOn ? "✓ " : ""}${def.label}`;
    };
    bar.appendChild(btn);
  }
  wrap.appendChild(bar);
  host.appendChild(wrap);
}

export function readNotifyTriggerChips(containerId) {
  const host = document.getElementById(containerId);
  if (!host) return [...DEFAULT_NOTIFY_ON];
  const selected = [];
  host.querySelectorAll(".notify-chip.active").forEach((btn) => {
    if (btn.dataset.state) selected.push(btn.dataset.state);
  });
  return selected;
}

function normalizeExitAction(value, fallback) {
  if (value === "suspend") return "suspend";
  if (value === "archive" || value === "close") return "archive";
  return fallback;
}

function formatExitOverrides(overrides) {
  const entries = Object.entries(overrides || {});
  entries.sort((a, b) => Number(a[0]) - Number(b[0]));
  return entries.map(([code, action]) => `${code}=${action === "close" ? "archive" : action}`).join(", ");
}

function parseExitOverrides(raw) {
  const out = {};
  for (const part of String(raw || "").split(/[,\r\n]+/)) {
    const trimmed = part.trim();
    if (!trimmed) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const code = Number.parseInt(trimmed.slice(0, eq).trim(), 10);
    const action = trimmed.slice(eq + 1).trim();
    if (Number.isInteger(code) && (action === "close" || action === "suspend" || action === "archive")) {
      out[String(code)] = action === "close" ? "archive" : action;
    }
  }
  return out;
}

function writeAgentBehaviorFields(prefix, agent, includeStartExtra = true) {
  const a = agent || {};
  const ep = a.exit_policy || {};
  if (includeStartExtra) {
    document.getElementById(`${prefix}-start-extra`).value = joinTokens(a.start_extra_argv);
  }
  document.getElementById(`${prefix}-resume`).value = joinTokens(a.resume_argv);
  document.getElementById(`${prefix}-fd-globs`).value = joinLines(a.detect_fd_globs);
  document.getElementById(`${prefix}-needs-input-cues`).value = joinLines(a.needs_input_title_cues);
  document.getElementById(`${prefix}-working-cues`).value = joinLines(a.working_title_cues);
  document.getElementById(`${prefix}-ready-cues`).value = joinLines(a.ready_title_cues);
  document.getElementById(`${prefix}-bell-action`).value = a.bell_action === undefined ? "needs_input" : (a.bell_action || "");
  document.getElementById(`${prefix}-exit-zero`).value = normalizeExitAction(ep.on_zero, "archive");
  document.getElementById(`${prefix}-exit-nonzero`).value = normalizeExitAction(ep.on_nonzero, "suspend");
  document.getElementById(`${prefix}-exit-overrides`).value = formatExitOverrides(ep.overrides);
  document.getElementById(`${prefix}-detect-pane-activity`).checked = a.detect_pane_activity !== false;
  document.getElementById(`${prefix}-detect-idle-silence`).checked = a.detect_idle_silence !== false;
}

function readAgentBehaviorFields(prefix, includeStartExtra = true) {
  const bellVal = document.getElementById(`${prefix}-bell-action`).value;
  const out = {
    resume_argv: splitTokens(document.getElementById(`${prefix}-resume`).value),
    detect_fd_globs: splitLines(document.getElementById(`${prefix}-fd-globs`).value),
    needs_input_title_cues: splitLines(document.getElementById(`${prefix}-needs-input-cues`).value),
    working_title_cues: splitLines(document.getElementById(`${prefix}-working-cues`).value),
    ready_title_cues: splitLines(document.getElementById(`${prefix}-ready-cues`).value),
    bell_action: bellVal ? bellVal : null,
    exit_policy: {
      on_zero: normalizeExitAction(document.getElementById(`${prefix}-exit-zero`).value, "archive"),
      on_nonzero: normalizeExitAction(document.getElementById(`${prefix}-exit-nonzero`).value, "suspend"),
      overrides: parseExitOverrides(document.getElementById(`${prefix}-exit-overrides`).value),
    },
    detect_pane_activity: document.getElementById(`${prefix}-detect-pane-activity`).checked,
    detect_idle_silence: document.getElementById(`${prefix}-detect-idle-silence`).checked,
  };
  if (includeStartExtra) {
    out.start_extra_argv = splitTokens(document.getElementById(`${prefix}-start-extra`).value);
  }
  return out;
}

export function syncWsNameFromPath() {
  if (store.wsNameManuallyEdited || store.wsModalTargetId) return;
  const primary = store.pendingWsRoots.length > 0 ? store.pendingWsRoots[0] : document.getElementById("ws-path").value;
  const base = folderBasename(primary);
  document.getElementById("ws-name").value = base;
}

export function renderPendingWsRoots() {
  const box = document.getElementById("ws-roots-list");
  box.innerHTML = "";
  if (store.pendingWsRoots.length === 0) {
    box.style.display = "none";
    return;
  }
  box.style.display = "flex";
  for (const r of store.pendingWsRoots) {
    const chip = document.createElement("div");
    chip.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:6px;padding:4px 8px;background:var(--surface-2);border:1px solid var(--border);border-radius:6px;font-size:11.5px";
    chip.innerHTML = `<span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">📁 ${escapeHtml(r)}</span>`;
    const rm = document.createElement("button");
    rm.type = "button";
    rm.className = "tree-act-btn danger";
    rm.textContent = "✕";
    rm.onclick = () => {
      store.pendingWsRoots = store.pendingWsRoots.filter((x) => x !== r);
      renderPendingWsRoots();
      syncWsNameFromPath();
    };
    chip.appendChild(rm);
    box.appendChild(chip);
  }
}

export function queueWorkspaceRoot() {
  const p = document.getElementById("ws-path").value.trim().replace(/\/+$/, "") || "/";
  if (!p || store.pendingWsRoots.includes(p)) return;
  store.pendingWsRoots.push(p);
  renderPendingWsRoots();
  syncWsNameFromPath();
}

export function renderWsDefaultBctxOptions() {
  const sel = document.getElementById("ws-default-bctx");
  if (!sel) return;
  sel.innerHTML = "";
  const noneOpt = document.createElement("option");
  noneOpt.value = "";
  noneOpt.textContent = "Auto (Personal / first profile)";
  sel.appendChild(noneOpt);
  for (const bc of (store.appState.browsing_contexts || [])) {
    const opt = document.createElement("option");
    opt.value = bc.id;
    opt.textContent = `${bc.name} (${bc.id})`;
    sel.appendChild(opt);
  }
}

export function openWorkspaceModal() {
  store.wsModalTargetId = null;
  store.pendingWsRoots = [];
  store.wsNameManuallyEdited = false;
  store.wsPathManuallyEdited = false;
  document.getElementById("ws-modal-title").textContent = "Add Workspace";
  document.getElementById("btn-submit-ws").textContent = "Add Workspace";
  document.getElementById("btn-ws-add-root").style.display = "inline-block";
  document.getElementById("ws-name-field").style.display = "flex";
  const bctxField = document.getElementById("ws-default-bctx-field");
  if (bctxField) bctxField.style.display = "flex";
  renderWsDefaultBctxOptions();
  document.getElementById("ws-name").value = "";
  document.getElementById("ws-path").value = "";
  renderPendingWsRoots();
  const box = document.getElementById("ws-dir-browser");
  box.classList.add("open");
  document.getElementById("btn-toggle-ws-browser").textContent = "📁 Hide Browser";
  document.getElementById("ws-modal").classList.add("open");
  const startPath = getActiveWorkspace()?.root_path || "";
  loadWsBrowseDir(startPath, true);
}

export function openAddRootModal(wsId, wsName) {
  store.wsModalTargetId = wsId;
  store.pendingWsRoots = [];
  store.wsNameManuallyEdited = true;
  store.wsPathManuallyEdited = false;
  document.getElementById("ws-modal-title").textContent = `Add Root Folder to ${wsName}`;
  document.getElementById("btn-submit-ws").textContent = "Add Folder";
  document.getElementById("btn-ws-add-root").style.display = "none";
  document.getElementById("ws-name-field").style.display = "none";
  const bctxField = document.getElementById("ws-default-bctx-field");
  if (bctxField) bctxField.style.display = "none";
  document.getElementById("ws-path").value = "";
  renderPendingWsRoots();
  const box = document.getElementById("ws-dir-browser");
  box.classList.add("open");
  document.getElementById("btn-toggle-ws-browser").textContent = "📁 Hide Browser";
  document.getElementById("ws-modal").classList.add("open");
  const wsObj = store.appState.workspaces.find((w) => w.id === wsId);
  loadWsBrowseDir(wsObj?.root_path || "", true);
}

export async function toggleWsDirBrowser() {
  const box = document.getElementById("ws-dir-browser");
  const btn = document.getElementById("btn-toggle-ws-browser");
  if (box.classList.contains("open")) {
    box.classList.remove("open");
    btn.textContent = "📁 Browse Folders";
    return;
  }
  box.classList.add("open");
  btn.textContent = "📁 Hide Browser";
  await loadWsBrowseDir(document.getElementById("ws-path").value.trim(), false);
}

export async function loadWsBrowseDir(path, isInitial = false) {
  try {
    const data = await api(`/api/v1/fs/browse?path=${encodeURIComponent(path || "")}`);
    const pathInput = document.getElementById("ws-path");
    const canAutoFill = !isInitial || (!store.wsPathManuallyEdited && pathInput.value.trim() === "" && document.activeElement !== pathInput);
    if (canAutoFill) {
      pathInput.value = data.current;
      syncWsNameFromPath();
    }
    const sc = document.getElementById("ws-dir-shortcuts");
    sc.innerHTML = "";
    for (const s of data.shortcuts || []) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "xs-btn";
      btn.textContent = s.name;
      btn.onclick = () => loadWsBrowseDir(s.path, false);
      sc.appendChild(btn);
    }
    const list = document.getElementById("ws-dir-list");
    list.innerHTML = "";
    if (data.parent) {
      const up = document.createElement("div");
      up.className = "dir-item";
      up.innerHTML = `<span>⬆️ ..</span><span style="color:var(--muted)">${escapeHtml(data.parent)}</span>`;
      up.onclick = () => loadWsBrowseDir(data.parent, false);
      list.appendChild(up);
    }
    for (const d of data.directories || []) {
      const row = document.createElement("div");
      row.className = "dir-item";
      row.dataset.dirPath = d.path;
      row.innerHTML = `<span>📁 ${escapeHtml(d.name)}</span>${d.is_git_repo ? '<span class="ctx-badge">git</span>' : ""}`;
      row.onclick = () => loadWsBrowseDir(d.path, false);
      list.appendChild(row);
    }
  } catch (_) {}
}

export function openSessionWizard(preferredWsId = null, preferredCtxId = null) {
  if (store.appState.workspaces.length === 0) {
    openWorkspaceModal();
    return;
  }
  store.pendingWizardCtxId = preferredCtxId || null;
  const sel = document.getElementById("sess-ws");
  sel.innerHTML = "";
  const targetWsId = preferredWsId || getActiveWorkspace()?.id;
  for (const w of store.appState.workspaces) {
    const opt = document.createElement("option");
    opt.value = w.id;
    opt.textContent = `${w.name} (${w.root_path})`;
    if (targetWsId && w.id === targetWsId) opt.selected = true;
    sel.appendChild(opt);
  }
  syncWizardNavContexts();
  store.pendingWizardCtxId = null;

  document.getElementById("sess-args").value = "";
  document.getElementById("sess-label").value = "";
  document.getElementById("env-rows").innerHTML = "";
  document.getElementById("dotenv-paste-wrap").style.display = "none";
  document.getElementById("dir-browser").classList.remove("open");
  document.getElementById("chk-sess-mouse").checked = true;
  document.getElementById("chk-sess-image-paste").checked = false;
  document.getElementById("sess-image-paste-mode").value = "auto";
  document.getElementById("chk-save-profile").checked = false;
  document.getElementById("save-profile-wrap").style.display = "none";
  syncWizardWorkdirFromWorkspace();
  const firstProfile = (store.appState.profiles || [])[0] || null;
  renderPresetPills(firstProfile ? firstProfile.id : null);
  if (firstProfile) {
    applyPreset(firstProfile);
  } else {
    document.getElementById("sess-cmd").value = "";
    document.getElementById("sess-name").value = "shell";
    writeAgentBehaviorFields("sess-agent", null);
    renderNotifyTriggerChips("sess-notify-chips", DEFAULT_NOTIFY_ON);
    renderSpawnProfilesChecklist("sess-spawn-profiles-list", []);
    renderPermissionRolesChecklist("sess-permission-roles-list", [], () => syncSessionWizardEffectivePreview());
    renderAutoApproveToolsChecklist("sess-auto-approve-tools-list", [], {
      getRoleIds: () => collectPermissionRolesChecklist("sess-permission-roles-list"),
      onRulesChange: () => syncSessionWizardEffectivePreview(),
    });
    syncSessionWizardEffectivePreview();
    const profIdEl = document.getElementById("sess-profile-id");
    if (profIdEl) profIdEl.value = "";
    const acpModel = document.getElementById("sess-acp-model");
    const acpMode = document.getElementById("sess-acp-mode");
    const acpThought = document.getElementById("sess-acp-thought");
    if (acpModel) acpModel.value = "";
    if (acpMode) acpMode.value = "";
    if (acpThought) acpThought.value = "";
    setSessionWizardKind("tmux");
  }
  document.getElementById("sess-modal").classList.add("open");
}

export function setSessionWizardKind(kind, opts = {}) {
  const isAcp = kind === "acp";
  const nextKind = isAcp ? "acp" : "tmux";
  const prevKind = document.querySelector("#sess-kind-toggle .seg-btn.active")?.dataset.arg || "tmux";
  document.querySelectorAll("#sess-kind-toggle .seg-btn").forEach((btn) => {
    btn.classList.toggle("active", (btn.dataset.arg || "tmux") === nextKind);
  });
  const acpFields = document.getElementById("sess-acp-fields");
  if (acpFields) acpFields.style.display = isAcp ? "flex" : "none";
  const cmdLabel = document.querySelector("#sess-cmd-field label");
  if (cmdLabel) cmdLabel.textContent = isAcp ? "ACP Command" : "Command (blank = shell)";
  const cmdInput = document.getElementById("sess-cmd");
  const argsInput = document.getElementById("sess-args");
  if (!opts.keepFields && prevKind !== nextKind) {
    if (cmdInput) cmdInput.value = "";
    if (argsInput) argsInput.value = "";
  }
  if (cmdInput) cmdInput.placeholder = isAcp ? "e.g. agy / gemini / claude-code-acp" : "bash / agy / gemini";
  if (argsInput) argsInput.placeholder = isAcp ? "e.g. acp or --acp" : "e.g. --model pro";
  const toggleDisplay = (el, hide) => {
    if (el) el.style.display = hide ? "none" : "";
  };
  toggleDisplay(document.getElementById("chk-sess-mouse")?.closest("label"), isAcp);
  toggleDisplay(document.getElementById("chk-sess-image-paste")?.closest("label"), isAcp);
  toggleDisplay(document.getElementById("sess-image-paste-mode")?.closest(".field"), isAcp);
  toggleDisplay(document.getElementById("sess-agent-details"), isAcp);
}

export function syncWizardWorkdirFromWorkspace() {
  const wsId = document.getElementById("sess-ws").value;
  const w = store.appState.workspaces.find((x) => x.id === wsId);
  if (w) document.getElementById("sess-workdir").value = w.root_path;
}

export function syncWizardCloneRow() {
  const navSel = document.getElementById("sess-nav-ctx");
  const cloneRow = document.getElementById("sess-clone-nav-row");
  if (cloneRow && navSel) {
    cloneRow.style.display = navSel.value === "" ? "flex" : "none";
  }
}

export function syncWizardNavContexts() {
  const wsId = document.getElementById("sess-ws").value;
  const navSel = document.getElementById("sess-nav-ctx");
  const cloneSel = document.getElementById("sess-clone-nav-ctx");
  navSel.innerHTML = "";
  const freshOpt = document.createElement("option");
  freshOpt.value = "";
  freshOpt.textContent = "✨ + Create new context (named after session)";
  navSel.appendChild(freshOpt);

  if (cloneSel) {
    cloneSel.innerHTML = "";
    const emptyOpt = document.createElement("option");
    emptyOpt.value = "";
    emptyOpt.textContent = "Start empty";
    cloneSel.appendChild(emptyOpt);
  }

  const wsContexts = (store.appState.navigation_contexts || []).filter((c) => !wsId || c.workspace_id === wsId);
  for (const ctx of wsContexts) {
    const opt = document.createElement("option");
    opt.value = ctx.id;
    const linkedCount = countSessionsForContext(ctx.id);
    const statusTag = linkedCount > 0 ? `${linkedCount} active` : "standalone";
    opt.textContent = `🗂 ${ctx.name} (${(ctx.tabs || []).length} tabs, ${statusTag})`;
    if (store.pendingWizardCtxId && ctx.id === store.pendingWizardCtxId) opt.selected = true;
    navSel.appendChild(opt);

    if (cloneSel) {
      const cOpt = document.createElement("option");
      cOpt.value = ctx.id;
      cOpt.textContent = `Clone from: ${ctx.name} (${(ctx.tabs || []).length} tabs)`;
      cloneSel.appendChild(cOpt);
    }
  }
  syncWizardCloneRow();
}

export async function toggleDirBrowser() {
  const box = document.getElementById("dir-browser");
  if (box.classList.contains("open")) {
    box.classList.remove("open");
    return;
  }
  box.classList.add("open");
  const current = document.getElementById("sess-workdir").value.trim();
  await loadBrowseDir(current);
}

export async function loadBrowseDir(path) {
  try {
    const data = await api(`/api/v1/fs/browse?path=${encodeURIComponent(path || "")}`);
    document.getElementById("sess-workdir").value = data.current;
    const sc = document.getElementById("dir-shortcuts");
    sc.innerHTML = "";
    for (const s of data.shortcuts || []) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "xs-btn";
      btn.textContent = s.name;
      btn.onclick = () => loadBrowseDir(s.path);
      sc.appendChild(btn);
    }
    const list = document.getElementById("dir-list");
    list.innerHTML = "";
    if (data.parent) {
      const up = document.createElement("div");
      up.className = "dir-item";
      up.innerHTML = `<span>⬆️ ..</span><span style="color:var(--muted)">${escapeHtml(data.parent)}</span>`;
      up.onclick = () => loadBrowseDir(data.parent);
      list.appendChild(up);
    }
    for (const d of data.directories || []) {
      const row = document.createElement("div");
      row.className = "dir-item";
      row.innerHTML = `<span>📁 ${escapeHtml(d.name)}</span>${d.is_git_repo ? '<span class="ctx-badge">git</span>' : ""}`;
      row.onclick = () => loadBrowseDir(d.path);
      list.appendChild(row);
    }
  } catch (_) {}
}

export function toggleDotenvPaste() {
  const wrap = document.getElementById("dotenv-paste-wrap");
  wrap.style.display = wrap.style.display === "flex" ? "none" : "flex";
}

export function applyDotenvPaste() {
  const text = document.getElementById("dotenv-textarea").value;
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const idx = line.indexOf("=");
    if (idx <= 0) continue;
    const k = line.slice(0, idx).trim();
    const v = line.slice(idx + 1).trim().replace(/^["']|["']$/g, "");
    if (k) addEnvRow("env-rows", k, v);
  }
  document.getElementById("dotenv-textarea").value = "";
  document.getElementById("dotenv-paste-wrap").style.display = "none";
}

export function renderPresetPills(activeId) {
  const wrap = document.getElementById("preset-pills");
  wrap.innerHTML = "";
  const all = store.appState.profiles || [];
  if (all.length === 0) {
    wrap.innerHTML = '<span style="font-size:12px;color:var(--muted)">No saved profiles. Create one in ⚙️ Profiles.</span>';
    return;
  }
  for (const p of all) {
    const pill = document.createElement("span");
    pill.className = "preset-pill" + (p.id === activeId ? " active" : "");
    pill.dataset.profileId = p.id;
    pill.innerHTML = `<span>${escapeHtml(p.icon || "⚡")} ${escapeHtml(p.name)}</span>`;
    pill.onclick = () => {
      renderPresetPills(p.id);
      applyPreset(p);
    };
    wrap.appendChild(pill);
  }
}

export function applyPreset(preset) {
  document.getElementById("sess-cmd").value = preset.command || "";
  document.getElementById("sess-args").value = (preset.args || []).join(" ");
  document.getElementById("sess-name").value = preset.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  document.getElementById("chk-sess-mouse").checked = preset.mouse_mode !== false;
  document.getElementById("chk-sess-image-paste").checked = Boolean(preset.supports_image_paste);
  document.getElementById("sess-image-paste-mode").value = preset.image_paste_mode || "auto";
  writeAgentBehaviorFields("sess-agent", preset.agent);
  renderNotifyTriggerChips("sess-notify-chips", preset.notify_on || DEFAULT_NOTIFY_ON);
  renderSpawnProfilesChecklist("sess-spawn-profiles-list", preset.allowed_spawn_profiles || []);
  renderPermissionRolesChecklist("sess-permission-roles-list", preset.permission_role_ids || [], () => syncSessionWizardEffectivePreview());
  renderAutoApproveToolsChecklist("sess-auto-approve-tools-list", preset.auto_approve_tools || [], {
    getRoleIds: () => collectPermissionRolesChecklist("sess-permission-roles-list"),
    onRulesChange: () => syncSessionWizardEffectivePreview(),
  });
  syncSessionWizardEffectivePreview();
  const profIdEl = document.getElementById("sess-profile-id");
  if (profIdEl) profIdEl.value = preset.id || "";
  if (preset.default_dir) {
    document.getElementById("sess-workdir").value = preset.default_dir;
  } else {
    syncWizardWorkdirFromWorkspace();
  }
  const envWrap = document.getElementById("env-rows");
  envWrap.innerHTML = "";
  for (const [k, v] of Object.entries(preset.env || {})) addEnvRow("env-rows", k, v);
  if (preset.kind === "acp" || preset.acp) {
    setSessionWizardKind("acp", { keepFields: true });
    const cmdInput = document.getElementById("sess-cmd");
    const argsInput = document.getElementById("sess-args");
    const model = document.getElementById("sess-acp-model");
    const mode = document.getElementById("sess-acp-mode");
    const thought = document.getElementById("sess-acp-thought");
    if (cmdInput) cmdInput.value = preset.acp?.command || preset.command || "";
    if (argsInput) argsInput.value = (preset.acp?.args || []).join(" ");
    if (model) model.value = preset.acp?.default_model || "";
    if (mode) mode.value = preset.acp?.default_mode || "";
    if (thought) thought.value = preset.acp?.default_thought_level || "";
  } else {
    setSessionWizardKind("tmux", { keepFields: true });
    const model = document.getElementById("sess-acp-model");
    const mode = document.getElementById("sess-acp-mode");
    const thought = document.getElementById("sess-acp-thought");
    if (model) model.value = "";
    if (mode) mode.value = "";
    if (thought) thought.value = "";
  }
}

export function addEnvRow(containerId, k = "", v = "") {
  const row = document.createElement("div");
  row.className = "env-row";
  row.innerHTML = `<input class="env-k" placeholder="KEY" value="${escapeHtml(k)}" /><input class="env-v" placeholder="VALUE" value="${escapeHtml(v)}" /><button type="button" class="icon-btn" data-action="remove-env-row">✕</button>`;
  document.getElementById(containerId).appendChild(row);
}

export function collectEnvRows(containerId) {
  const env = {};
  document.querySelectorAll(`#${containerId} .env-row`).forEach((r) => {
    const k = r.querySelector(".env-k").value.trim();
    const v = r.querySelector(".env-v").value;
    if (k) env[k] = v;
  });
  return env;
}

// --- Home LAN Popover + Generic Plugin Slot Pills ---

export function closeAllPluginPopovers() {
  store.openPluginPopoverId = null;
  if (store.pluginPollTimer) { clearInterval(store.pluginPollTimer); store.pluginPollTimer = null; }
  document.querySelectorAll(".plugin-popover").forEach((el) => el.classList.remove("open"));
}

export async function toggleIngressPopover(kind) {
  if (kind !== "lan") return;
  closeAllPluginPopovers();
  const pop = document.getElementById("lan-popover");
  if (pop.classList.contains("open")) {
    pop.classList.remove("open");
    return;
  }
  document.getElementById("lan-pop-error").style.display = "none";
  pop.classList.add("open");
  try {
    store.lastIngressStatus = await api("/api/v1/ingress");
    renderLanPopover(store.lastIngressStatus);
  } catch (e) {
    const el = document.getElementById("lan-pop-error");
    el.textContent = e.message;
    el.style.display = "block";
  }
}

export function renderLanPopover(st) {
  document.getElementById("lan-dot").className = "dot " + (st.lan_enabled ? "ok" : "off");
  const lanStatus = document.getElementById("net-lan-status");
  const lanBtn = document.getElementById("btn-toggle-lan");
  const lanDetails = document.getElementById("net-lan-details");
  lanStatus.textContent = st.lan_enabled ? "Active" : "Disabled";
  lanStatus.style.color = st.lan_enabled ? "var(--green)" : "var(--muted)";
  lanBtn.textContent = st.lan_enabled ? "Disable LAN" : "Enable LAN";
  lanBtn.className = st.lan_enabled ? "danger" : "primary";
  lanBtn.disabled = !st.can_manage;

  const setupWrap = document.getElementById("net-lan-setup-wrap");
  if (setupWrap) {
    setupWrap.style.display = (!st.lan_enabled && !st.lan_password_set && st.can_manage) ? "flex" : "none";
  }

  if (st.lan_enabled) {
    lanDetails.style.display = "flex";
    document.getElementById("net-lan-url").textContent = st.lan_url || "";
    document.getElementById("net-lan-mac").textContent = st.gateway_mac || "";
    const badge = document.getElementById("net-lan-pw-badge");
    if (badge) badge.textContent = st.lan_password_set ? "Password: Set" : "Password: Not set";
  } else {
    lanDetails.style.display = "none";
    const changeWrap = document.getElementById("net-lan-change-wrap");
    if (changeWrap) changeWrap.style.display = "none";
  }
  document.getElementById("lan-readonly-note").style.display = st.can_manage ? "none" : "block";
}

export async function toggleLanFromUi() {
  if (!store.lastIngressStatus) return;
  document.getElementById("lan-pop-error").style.display = "none";
  const next = !store.lastIngressStatus.lan_enabled;
  const setupInp = document.getElementById("net-lan-setup-password");
  const payload = { enabled: next };
  if (next && setupInp && setupInp.value.trim()) {
    payload.password = setupInp.value.trim();
  }
  try {
    store.lastIngressStatus = await api("/api/v1/ingress/lan", {
      method: "POST",
      body: JSON.stringify(payload),
    });
    if (setupInp) setupInp.value = "";
    renderLanPopover(store.lastIngressStatus);
    await refreshState();
  } catch (e) {
    const el = document.getElementById("lan-pop-error");
    el.textContent = e.message;
    el.style.display = "block";
  }
}

export function toggleLanPasswordChange() {
  const wrap = document.getElementById("net-lan-change-wrap");
  if (!wrap) return;
  const open = wrap.style.display === "flex";
  wrap.style.display = open ? "none" : "flex";
  if (!open) {
    const inp = document.getElementById("net-lan-new-password");
    if (inp) { inp.value = ""; inp.focus(); }
  }
}

export async function saveLanPassword() {
  const errEl = document.getElementById("lan-pop-error");
  errEl.style.display = "none";
  const inp = document.getElementById("net-lan-new-password");
  const val = (inp ? inp.value : "").trim();
  try {
    store.lastIngressStatus = await api("/api/v1/ingress/lan/password", {
      method: "POST",
      body: JSON.stringify({ password: val }),
    });
    if (inp) inp.value = "";
    const wrap = document.getElementById("net-lan-change-wrap");
    if (wrap) wrap.style.display = "none";
    renderLanPopover(store.lastIngressStatus);
    const btn = document.getElementById("btn-toggle-lan-pw-change");
    if (btn) {
      btn.textContent = "✅ Saved";
      setTimeout(() => { btn.textContent = "Change password"; }, 1500);
    }
  } catch (e) {
    errEl.textContent = e.message;
    errEl.style.display = "block";
  }
}

export function pluginDotClass(state) {
  if (state === "active") return "ok";
  if (state === "starting" || state === "needs_action") return "warn";
  if (state === "error") return "err";
  return "off";
}

export function pluginStateLabel(state) {
  const map = { active: "Active", starting: "Starting…", needs_action: "Action Required", error: "Error", stopped: "Stopped" };
  return map[state] || "Stopped";
}


export async function fetchPluginLogs(pluginId) {
  try {
    const res = await api(`/api/v1/plugins/${encodeURIComponent(pluginId)}/logs`);
    pluginLogsCache[pluginId] = res.logs || "(no logs yet)";
  } catch (e) {
    pluginLogsCache[pluginId] = `Error loading logs: ${e.message}`;
  }
  renderPluginPills();
}

export async function refreshPlugins() {
  store.discoveredPlugins = await api("/api/v1/plugins");
  const container = document.getElementById("plugin-pills");
  if (container && container.contains(document.activeElement) && document.activeElement.tagName === "INPUT") {
    return;
  }
  renderPluginPills();
}

export function renderPluginPills() {
  const container = document.getElementById("plugin-pills");
  if (!container) return;
  container.innerHTML = "";
  for (const p of store.discoveredPlugins) {
    if (p.slot !== "ingress") continue;
    const wrap = document.createElement("div");
    wrap.className = "net-wrap";
    const isOpen = store.openPluginPopoverId === p.id;
    const isRunning = p.state === "active" || p.state === "starting" || p.state === "needs_action";

    const btn = document.createElement("button");
    btn.className = "net-btn";
    btn.dataset.pluginBtn = p.id;
    btn.innerHTML = `<span class="dot ${pluginDotClass(p.state)}"></span><span>${escapeHtml(p.label)}</span>`;
    btn.onclick = async () => {
      document.getElementById("lan-popover").classList.remove("open");
      if (store.openPluginPopoverId === p.id) {
        closeAllPluginPopovers();
        return;
      }
      store.openPluginPopoverId = p.id;
      await refreshPlugins();
      if (store.openPluginPopoverId !== p.id) return;
      if (store.pluginPollTimer) clearInterval(store.pluginPollTimer);
      store.pluginPollTimer = setInterval(() => {
        if (!store.openPluginPopoverId) {
          clearInterval(store.pluginPollTimer);
          store.pluginPollTimer = null;
          return;
        }
        const cur = store.discoveredPlugins.find((x) => x.id === store.openPluginPopoverId);
        if (cur && (cur.state === "starting" || cur.state === "needs_action")) {
          refreshPlugins().catch(() => {});
        }
      }, 2000);
    };
    wrap.appendChild(btn);

    const pop = document.createElement("div");
    pop.className = "net-popover plugin-popover" + (isOpen ? " open" : "");
    pop.dataset.pluginPopover = p.id;

    let safeUrl = null;
    if (p.url) {
      try {
        const parsed = new URL(p.url);
        if (parsed.protocol === "https:" || parsed.protocol === "http:") {
          safeUrl = parsed.href;
        }
      } catch (_) {}
    }
    const urlSection = safeUrl
      ? `<div style="display:flex;gap:6px;align-items:center;padding-top:6px;border-top:1px solid var(--border)">
           <a href="${escapeHtml(safeUrl)}" target="_blank" rel="noopener noreferrer" style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--accent);font-size:12px">${escapeHtml(p.url_label || safeUrl)} ↗</a>
           <button type="button" class="xs-btn" data-copy-url="${escapeHtml(safeUrl)}">📋 Copy</button>
         </div>`
      : "";
    const currentRemoteUser = (store.appState && store.appState.remote_allowed_user) ? store.appState.remote_allowed_user : "";
    const remoteUserSection = p.can_manage
      ? `<div style="display:flex;flex-direction:column;gap:4px;padding-top:6px;border-top:1px solid var(--border)">
           <div style="display:flex;justify-content:space-between;align-items:center;font-size:11px;color:var(--muted)">
             <span>Allowed remote user</span>
             ${currentRemoteUser ? `<span style="color:var(--green)">✓ Active</span>` : `<span style="color:var(--amber, #f59e0b)">Required</span>`}
           </div>
           <div style="display:flex;gap:6px;align-items:center">
             <input type="text" data-remote-user-input value="${escapeHtml(currentRemoteUser)}" placeholder="you@example.com" style="flex:1;min-width:0;font-size:12px;padding:4px 6px" />
             <button type="button" class="xs-btn" data-save-remote-user>Save</button>
           </div>
         </div>`
      : "";
    const showLogs = p.can_manage && store.openPluginLogsId === p.id;
    const logsSection = showLogs
      ? `<div style="display:flex;flex-direction:column;gap:4px;padding-top:6px;border-top:1px solid var(--border)">
           <div style="display:flex;justify-content:space-between;align-items:center;font-size:11px;color:var(--muted)">
             <span>Recent logs</span>
             <button type="button" class="xs-btn" data-plugin-logs-refresh>↻ Refresh</button>
           </div>
           <pre data-plugin-logs style="margin:0;padding:6px;max-height:180px;overflow:auto;background:var(--bg);border:1px solid var(--border);border-radius:4px;font-size:10.5px;line-height:1.35;white-space:pre-wrap;word-break:break-all;color:var(--fg)">${escapeHtml(pluginLogsCache[p.id] || "Loading logs…")}</pre>
         </div>`
      : "";
    const roNote = p.can_manage
      ? ""
      : `<div style="font-size:11px;color:var(--muted)">ℹ️ Controlled from the host UI (<code>127.0.0.1:7000</code>).</div>`;

    pop.innerHTML = `
      <div style="display:flex;justify-content:space-between;align-items:center">
        <strong style="font-size:13px">${escapeHtml(p.label)}</strong>
        <span class="ctx-badge">${escapeHtml(pluginStateLabel(p.state))}</span>
      </div>
      ${p.summary ? `<div style="font-size:11.5px;color:var(--muted)">${escapeHtml(p.summary)}</div>` : ""}
      ${urlSection}
      ${remoteUserSection}
      ${logsSection}
      <div class="plugin-err" style="color:var(--red);font-size:11.5px;display:none"></div>
      ${roNote}
      <div style="display:flex;gap:6px;align-items:center">
        <button type="button" style="flex:1" class="${isRunning ? "danger" : "primary"}" data-plugin-action="${isRunning ? "stop" : "start"}" ${p.can_manage ? "" : "disabled"}>
          ${isRunning ? `Stop ${escapeHtml(p.label)}` : `Start ${escapeHtml(p.label)}`}
        </button>
        ${p.can_manage ? `<button type="button" class="xs-btn" data-plugin-logs-toggle>${showLogs ? "Hide logs" : "📋 Logs"}</button>` : ""}
      </div>`;

    const logsToggleBtn = pop.querySelector("[data-plugin-logs-toggle]");
    if (logsToggleBtn) {
      logsToggleBtn.onclick = async () => {
        if (store.openPluginLogsId === p.id) {
          store.openPluginLogsId = null;
          renderPluginPills();
        } else {
          store.openPluginLogsId = p.id;
          renderPluginPills();
          await fetchPluginLogs(p.id);
        }
      };
    }
    const logsRefreshBtn = pop.querySelector("[data-plugin-logs-refresh]");
    if (logsRefreshBtn) {
      logsRefreshBtn.onclick = async () => {
        await fetchPluginLogs(p.id);
      };
    }
    const logsPre = pop.querySelector("[data-plugin-logs]");
    if (logsPre) {
      logsPre.scrollTop = logsPre.scrollHeight;
    }

    const saveRemoteBtn = pop.querySelector("[data-save-remote-user]");
    const remoteInput = pop.querySelector("[data-remote-user-input]");
    if (saveRemoteBtn && remoteInput) {
      saveRemoteBtn.onclick = async () => {
        const errEl = pop.querySelector(".plugin-err");
        errEl.style.display = "none";
        saveRemoteBtn.disabled = true;
        try {
          const res = await api("/api/v1/ingress/remote-user", {
            method: "PUT",
            body: JSON.stringify({ allowed_user: remoteInput.value.trim() || null }),
          });
          if (store.appState) store.appState.remote_allowed_user = res.remote_allowed_user;
          saveRemoteBtn.textContent = "✅ Saved";
          setTimeout(() => { renderPluginPills(); }, 600);
        } catch (e) {
          errEl.textContent = e.message;
          errEl.style.display = "block";
          saveRemoteBtn.disabled = false;
        }
      };
    }

    const copyBtn = pop.querySelector("[data-copy-url]");
    if (copyBtn) {
      copyBtn.onclick = async () => {
        await navigator.clipboard.writeText(copyBtn.dataset.copyUrl).catch(() => {});
        copyBtn.textContent = "✅ Copied";
        setTimeout(() => { copyBtn.textContent = "📋 Copy"; }, 1500);
      };
    }
    const actBtn = pop.querySelector("[data-plugin-action]");
    actBtn.onclick = async () => {
      const action = actBtn.dataset.pluginAction;
      const errEl = pop.querySelector(".plugin-err");
      errEl.style.display = "none";
      actBtn.disabled = true;
      try {
        await api(`/api/v1/plugins/${encodeURIComponent(p.id)}/${action}`, { method: "POST" });
        await refreshPlugins();
      } catch (e) {
        errEl.textContent = e.message;
        errEl.style.display = "block";
        actBtn.disabled = false;
      }
    };
    wrap.appendChild(pop);
    container.appendChild(wrap);
  }
}

let roleViewsCache = [];
let roleViewsLoaded = false;
let roleSaving = false;
const roleDeletingIds = new Set();

function setRoleInlineError(elId, message) {
  const errEl = document.getElementById(elId);
  if (!errEl) return;
  if (message) {
    errEl.textContent = message;
    errEl.style.display = "";
  } else {
    errEl.textContent = "";
    errEl.style.display = "none";
  }
}

function syncRoleDependentViews() {
  const profSelected = collectPermissionRolesChecklist("prof-permission-roles-list");
  if (document.getElementById("prof-permission-roles-list")) {
    renderPermissionRolesChecklist("prof-permission-roles-list", profSelected, syncProfileEffectivePreview);
    syncProfileEffectivePreview();
  }
  const sessSelected = collectPermissionRolesChecklist("sess-permission-roles-list");
  if (document.getElementById("sess-permission-roles-list")) {
    renderPermissionRolesChecklist("sess-permission-roles-list", sessSelected, syncSessionWizardEffectivePreview);
    syncSessionWizardEffectivePreview();
  }
  const liveSelected = collectPermissionRolesChecklist("live-sess-permission-roles-list");
  if (document.getElementById("live-sess-permission-roles-list")) {
    renderPermissionRolesChecklist("live-sess-permission-roles-list", liveSelected, syncLiveSessionEffectivePreview);
    syncLiveSessionEffectivePreview();
  }
  window.dispatchEvent(new CustomEvent("cockpit:roles-changed"));
}

export function setProfilesModalTab(tab) {
  const active = tab === "roles" ? "roles" : "profiles";
  const tabs = document.querySelectorAll("#profiles-modal-tabs .settings-tab");
  tabs.forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.arg === active);
  });
  const profPane = document.getElementById("profiles-tab-pane");
  const rolesPane = document.getElementById("roles-tab-pane");
  if (profPane) profPane.classList.toggle("active", active === "profiles");
  if (rolesPane) rolesPane.classList.toggle("active", active === "roles");
  const newProfBtn = document.getElementById("btn-new-profile");
  const newRoleBtn = document.getElementById("btn-new-role");
  if (newProfBtn) newProfBtn.style.display = active === "profiles" ? "" : "none";
  if (newRoleBtn) newRoleBtn.style.display = active === "roles" ? "" : "none";
  const titleEl = document.getElementById("profiles-modal-title");
  if (titleEl) titleEl.textContent = active === "roles" ? "Permission Roles" : "Manage Profiles";
  clearRoleBlastConfirm();
  setRoleInlineError("roles-pane-error", "");
  if (active === "roles") {
    closeRoleForm();
    refreshRolesList();
  }
}

function clearRoleBlastConfirm() {
  const bar = document.getElementById("role-blast-confirm");
  if (!bar) return;
  bar.style.display = "none";
  bar.textContent = "";
}

function showRoleBlastConfirm(message, confirmLabel, onConfirm) {
  const bar = document.getElementById("role-blast-confirm");
  if (!bar) {
    onConfirm();
    return;
  }
  bar.textContent = "";
  const msg = document.createElement("span");
  msg.textContent = message;
  const actions = document.createElement("div");
  actions.className = "role-blast-actions";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "xs-btn";
  cancelBtn.textContent = "Cancel";
  cancelBtn.addEventListener("click", clearRoleBlastConfirm);
  const okBtn = document.createElement("button");
  okBtn.type = "button";
  okBtn.className = "xs-btn danger";
  okBtn.textContent = confirmLabel;
  okBtn.addEventListener("click", async () => {
    clearRoleBlastConfirm();
    await onConfirm();
  });
  actions.appendChild(cancelBtn);
  actions.appendChild(okBtn);
  bar.appendChild(msg);
  bar.appendChild(actions);
  bar.style.display = "flex";
}

function roleUsageCountsFor(roleId) {
  const view = roleViewsCache.find((r) => r.id === roleId);
  if (view && view.usage) return view.usage;
  const profiles = (store.appState?.profiles || []).filter((p) => (p.permission_role_ids || []).includes(roleId)).length;
  const liveSessions = (store.appState?.sessions || []).filter((s) => (s.permission_role_ids || []).includes(roleId)).length;
  return { profiles, live_sessions: liveSessions, suspended_sessions: 0 };
}

async function refreshRolesList() {
  try {
    const list = await api("/api/v1/permission-roles");
    roleViewsCache = Array.isArray(list) ? list : [];
    roleViewsLoaded = true;
  } catch {
    roleViewsCache = (store.appState?.permission_roles || []).map((r) => ({
      ...r,
      usage: roleUsageCountsFor(r.id),
    }));
    roleViewsLoaded = true;
  }
  renderRolesGrid();
}

function renderRolesGrid() {
  const grid = document.getElementById("roles-grid");
  if (!grid) return;
  grid.textContent = "";
  const roles = roleViewsLoaded ? roleViewsCache : (store.appState?.permission_roles || []);
  if (roles.length === 0) {
    const empty = document.createElement("div");
    empty.style.cssText = "padding:12px;color:var(--muted);font-size:12.5px";
    empty.textContent = 'No permission roles yet. Click "+ New Role" to create a reusable bundle.';
    grid.appendChild(empty);
    return;
  }
  for (const role of roles) {
    const usage = role.usage || roleUsageCountsFor(role.id);
    const card = document.createElement("div");
    card.className = "profile-card";
    card.dataset.roleId = role.id;

    const info = document.createElement("div");
    info.className = "profile-card-info";
    const title = document.createElement("div");
    title.className = "profile-card-title";
    const nameEl = document.createElement("span");
    nameEl.textContent = role.name;
    const badge = document.createElement("span");
    badge.className = "role-usage-badge";
    badge.textContent = `${usage.profiles || 0} profiles · ${usage.live_sessions || 0} live`;
    title.appendChild(nameEl);
    title.appendChild(badge);
    const sub = document.createElement("div");
    sub.className = "profile-card-cmd";
    const ruleCount = Array.isArray(role.rules) ? role.rules.length : 0;
    sub.textContent = `${ruleCount} rule${ruleCount === 1 ? "" : "s"}${role.description ? " • " + role.description : ""}`;
    info.appendChild(title);
    info.appendChild(sub);

    const actions = document.createElement("div");
    actions.style.cssText = "display:flex;gap:6px;flex-shrink:0";
    const editBtn = document.createElement("button");
    editBtn.type = "button";
    editBtn.className = "xs-btn";
    editBtn.textContent = "Edit";
    editBtn.addEventListener("click", () => openRoleForm(role));
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "xs-btn danger";
    delBtn.textContent = "Delete";
    delBtn.addEventListener("click", () => {
      if (roleDeletingIds.has(role.id)) return;
      setRoleInlineError("roles-pane-error", "");
      const execDelete = async () => {
        if (roleDeletingIds.has(role.id)) return;
        roleDeletingIds.add(role.id);
        delBtn.disabled = true;
        try {
          await api(`/api/v1/permission-roles/${role.id}`, { method: "DELETE" });
          store.appState = await api("/api/v1/state");
          await refreshRolesList();
          syncRoleDependentViews();
        } catch (err) {
          setRoleInlineError("roles-pane-error", err?.message || "Failed to delete permission role.");
          delBtn.disabled = false;
        } finally {
          roleDeletingIds.delete(role.id);
        }
      };
      if ((usage.live_sessions || 0) > 0 || (usage.profiles || 0) > 0) {
        showRoleBlastConfirm(
          `Deleting "${role.name}" detaches it from ${usage.live_sessions || 0} live session(s) and ${usage.profiles || 0} profile(s).`,
          "Delete Role",
          execDelete
        );
      } else {
        execDelete();
      }
    });
    actions.appendChild(editBtn);
    actions.appendChild(delBtn);

    card.appendChild(info);
    card.appendChild(actions);
    grid.appendChild(card);
  }
}

export function openRoleForm(role) {
  clearRoleBlastConfirm();
  setRoleInlineError("role-form-error", "");
  setRoleInlineError("roles-pane-error", "");
  const form = document.getElementById("role-form-card");
  if (!form) return;
  form.classList.add("open");
  const editIdEl = document.getElementById("role-edit-id");
  const titleEl = document.getElementById("role-form-title");
  const nameEl = document.getElementById("role-name");
  const descEl = document.getElementById("role-desc");
  if (role) {
    if (titleEl) titleEl.textContent = `Edit Role: ${role.name}`;
    if (editIdEl) editIdEl.value = role.id;
    if (nameEl) nameEl.value = role.name || "";
    if (descEl) descEl.value = role.description || "";
    renderAutoApproveToolsChecklist("role-rules-list", role.rules || []);
  } else {
    if (titleEl) titleEl.textContent = "Create Permission Role";
    if (editIdEl) editIdEl.value = "";
    if (nameEl) nameEl.value = "";
    if (descEl) descEl.value = "";
    renderAutoApproveToolsChecklist("role-rules-list", []);
  }
}

export function closeRoleForm() {
  clearRoleBlastConfirm();
  setRoleInlineError("role-form-error", "");
  const form = document.getElementById("role-form-card");
  if (form) form.classList.remove("open");
}

export async function saveRoleForm() {
  if (roleSaving) return;
  setRoleInlineError("role-form-error", "");
  setRoleInlineError("roles-pane-error", "");
  const editId = document.getElementById("role-edit-id")?.value.trim() || "";
  const nameEl = document.getElementById("role-name");
  const name = nameEl?.value.trim() || "";
  const description = document.getElementById("role-desc")?.value.trim() || null;
  const rules = collectAutoApproveToolsChecklist("role-rules-list");
  if (!name) {
    setRoleInlineError("role-form-error", "Role name is required.");
    if (nameEl && typeof nameEl.focus === "function") nameEl.focus();
    return;
  }
  const saveBtn = document.getElementById("btn-save-role");
  const execSave = async () => {
    if (roleSaving) return;
    roleSaving = true;
    if (saveBtn) saveBtn.disabled = true;
    try {
      const payload = { name, description, rules };
      if (editId) {
        await api(`/api/v1/permission-roles/${editId}`, { method: "PATCH", body: JSON.stringify(payload) });
      } else {
        await api("/api/v1/permission-roles", { method: "POST", body: JSON.stringify(payload) });
      }
      store.appState = await api("/api/v1/state");
      closeRoleForm();
      await refreshRolesList();
      syncRoleDependentViews();
    } catch (err) {
      setRoleInlineError("role-form-error", err?.message || "Failed to save permission role.");
    } finally {
      roleSaving = false;
      if (saveBtn) saveBtn.disabled = false;
    }
  };
  if (editId) {
    const usage = roleUsageCountsFor(editId);
    if ((usage.live_sessions || 0) > 0 || (usage.profiles || 0) > 0) {
      showRoleBlastConfirm(
        `Saving "${name}" updates ${usage.live_sessions || 0} live session(s) and ${usage.profiles || 0} profile(s) immediately.`,
        "Save & Propagate",
        execSave
      );
      return;
    }
  }
  await execSave();
}

function renderPermissionRolesChecklist(containerId, selectedIds, onChange) {
  const list = document.getElementById(containerId);
  if (!list) return;
  list.textContent = "";
  const selected = new Set(Array.isArray(selectedIds) ? selectedIds : []);
  const roles = store.appState?.permission_roles || [];
  if (roles.length === 0) {
    const empty = document.createElement("div");
    empty.style.cssText = "font-size:11.5px;color:var(--muted)";
    empty.textContent = "No permission roles yet. Create one in Profiles → Permission Roles.";
    list.appendChild(empty);
    return;
  }
  for (const r of roles) {
    const row = document.createElement("label");
    row.style.cssText = "display:flex;align-items:center;gap:8px;font-size:12.5px;cursor:pointer;min-height:36px;padding:4px 0";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.value = r.id;
    cb.checked = selected.has(r.id);
    if (typeof onChange === "function") cb.addEventListener("change", onChange);
    const span = document.createElement("span");
    const count = Array.isArray(r.rules) ? r.rules.length : 0;
    span.textContent = `${r.name} (${count} rule${count === 1 ? "" : "s"})`;
    row.appendChild(cb);
    row.appendChild(span);
    list.appendChild(row);
  }
}

function collectPermissionRolesChecklist(containerId) {
  const list = document.getElementById(containerId);
  if (!list) return [];
  return Array.from(list.querySelectorAll('input[type="checkbox"]:checked')).map((cb) => cb.value);
}

function ruleShadowReason(entry, allEntries) {
  const r = entry.rule;
  if (isShellRuleString(r)) {
    const mode = shellRuleDecision(r);
    const key = shellRulePrefixKey(r);
    if (mode !== "deny" && allEntries.some((e) => e.rule !== r && isShellRuleString(e.rule) && shellRuleDecision(e.rule) === "deny" && shellRulePrefixKey(e.rule) === key)) {
      return "Shadowed by deny";
    }
    if (mode === "allow" && allEntries.some((e) => e.rule !== r && isShellRuleString(e.rule) && shellRuleDecision(e.rule) === "ask" && shellRulePrefixKey(e.rule) === key)) {
      return "Shadowed by ask";
    }
    if (mode === "allow" && allEntries.some((e) => e.rule === "shell")) {
      return "Covered by shell";
    }
  }
  return "";
}

function renderEffectivePermissionsPreview(containerId, roleIds, directRules) {
  const body = document.getElementById(containerId);
  if (!body) return;
  body.textContent = "";
  const rolesById = new Map((store.appState?.permission_roles || []).map((r) => [r.id, r]));
  const entries = [];
  for (const rid of roleIds) {
    const role = rolesById.get(rid);
    if (!role) continue;
    for (const rule of role.rules || []) {
      entries.push({ rule, source: `Role: ${role.name}`, direct: false });
    }
  }
  for (const rule of directRules) {
    entries.push({ rule, source: "Direct", direct: true });
  }
  if (entries.length === 0) {
    const empty = document.createElement("div");
    empty.style.cssText = "font-size:11.5px;color:var(--muted)";
    empty.textContent = "No effective rules. Every tool request will prompt.";
    body.appendChild(empty);
    return;
  }
  const seen = new Map();
  for (const entry of entries) {
    const prev = seen.get(entry.rule);
    if (prev) {
      if (!prev.sources.includes(entry.source)) prev.sources.push(entry.source);
      if (entry.direct) prev.direct = true;
    } else {
      seen.set(entry.rule, { rule: entry.rule, sources: [entry.source], direct: entry.direct });
    }
  }
  const unique = Array.from(seen.values());
  unique.sort((a, b) => {
    const as = isShellRuleString(a.rule);
    const bs = isShellRuleString(b.rule);
    if (as !== bs) return as ? 1 : -1;
    if (as && bs) return sortShellRulesByPrecedence([a.rule, b.rule])[0] === a.rule ? -1 : 1;
    return a.rule.localeCompare(b.rule);
  });
  for (const item of unique) {
    const shadow = ruleShadowReason(item, unique);
    const row = document.createElement("div");
    row.className = `perm-effective-row${shadow ? " shadowed" : ""}`;
    const ruleEl = document.createElement("span");
    ruleEl.className = "perm-effective-rule";
    ruleEl.textContent = item.rule;
    ruleEl.title = shadow ? `${item.rule} (${shadow})` : item.rule;
    const pill = document.createElement("span");
    pill.className = `perm-source-pill${item.direct ? " direct" : ""}`;
    pill.textContent = shadow ? `${item.sources.join(", ")} · ${shadow}` : item.sources.join(", ");
    row.appendChild(ruleEl);
    row.appendChild(pill);
    body.appendChild(row);
  }
}

function syncProfileEffectivePreview() {
  renderEffectivePermissionsPreview(
    "prof-effective-preview-body",
    collectPermissionRolesChecklist("prof-permission-roles-list"),
    collectAutoApproveToolsChecklist("prof-auto-approve-tools-list")
  );
}

function syncSessionWizardEffectivePreview() {
  renderEffectivePermissionsPreview(
    "sess-effective-preview-body",
    collectPermissionRolesChecklist("sess-permission-roles-list"),
    collectAutoApproveToolsChecklist("sess-auto-approve-tools-list")
  );
}

function syncLiveSessionEffectivePreview() {
  renderEffectivePermissionsPreview(
    "live-sess-effective-preview-body",
    collectPermissionRolesChecklist("live-sess-permission-roles-list"),
    collectAutoApproveToolsChecklist("live-sess-auto-approve-tools-list")
  );
}

// --- Manage Profiles Modal (Full CRUD) ---
export function openProfilesModal() {
  closeProfileForm();
  closeRoleForm();
  setProfilesModalTab("profiles");
  renderProfilesGrid();
  document.getElementById("profiles-modal").classList.add("open");
}

export function renderProfilesGrid() {
  const grid = document.getElementById("profiles-grid");
  grid.innerHTML = "";
  const custom = store.appState.profiles || [];
  if (custom.length === 0) {
    grid.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12.5px">No profiles yet. Click "+ New Profile" to create one.</div>';
    return;
  }
  for (const p of custom) {
    const card = document.createElement("div");
    card.className = "profile-card";
    card.dataset.profileId = p.id;
    const isAcp = p.kind === "acp";
    const acpBin = ((p.acp?.command || p.command || "").split("/").pop() || "acp");
    const acpBadge = isAcp ? ` <span class="acp-badge">ACP: ${escapeHtml(acpBin)}</span>` : "";
    const cmdText = isAcp
      ? [p.acp?.command || p.command || "acp", ...(p.acp?.args || [])].join(" ")
      : [p.command || "(shell)", ...(p.args || [])].join(" ");
    const envCount = Object.keys(p.env || {}).length;
    card.innerHTML = `
      <div class="profile-card-info">
        <div class="profile-card-title"><span>${escapeHtml(p.icon || "⚡")}</span><span>${escapeHtml(p.name)}</span>${acpBadge}${p.supports_image_paste ? ' <span title="Supports image paste (Whiteboard)">🖼️</span>' : ""}</div>
        <div class="profile-card-cmd">${escapeHtml(cmdText)}${p.default_dir ? " • " + escapeHtml(p.default_dir) : ""}${envCount ? ` • ${envCount} env` : ""} • mouse:${p.mouse_mode !== false ? "on" : "off"}</div>
      </div>
      <div style="display:flex;gap:6px;flex-shrink:0">
        <button class="xs-btn" data-edit="1">Edit</button>
        <button class="xs-btn danger" data-del="1">Delete</button>
      </div>`;
    card.querySelector('[data-edit="1"]').onclick = () => openProfileForm(p);
    card.querySelector('[data-del="1"]').onclick = async () => {
      await api(`/api/v1/profiles/${p.id}`, { method: "DELETE" });
      store.appState = await api("/api/v1/state");
      renderProfilesGrid();
    };
    grid.appendChild(card);
  }
}

export function setProfileFormKind(kind) {
  const isAcp = kind === "acp";
  const kindSel = document.getElementById("prof-kind");
  if (kindSel && kindSel.value !== (isAcp ? "acp" : "tmux")) {
    kindSel.value = isAcp ? "acp" : "tmux";
  }
  const acpFields = document.getElementById("prof-acp-fields");
  if (acpFields) acpFields.style.display = isAcp ? "flex" : "none";
  const cmdLabel = document.querySelector("#prof-cmd-field label");
  if (cmdLabel) cmdLabel.textContent = isAcp ? "ACP Command" : "Command";
  const cmdInput = document.getElementById("prof-cmd");
  if (cmdInput) cmdInput.placeholder = isAcp ? "e.g. agy / gemini / claude-code-acp" : "e.g. bash, agy, gemini";
  const argsInput = document.getElementById("prof-args");
  if (argsInput) argsInput.placeholder = isAcp ? "e.g. acp or --acp" : "e.g. --model pro";
  const toggleDisplay = (el, hide) => {
    if (el) el.style.display = hide ? "none" : "";
  };
  toggleDisplay(document.getElementById("prof-mouse")?.closest("label"), isAcp);
  toggleDisplay(document.getElementById("prof-image-paste")?.closest("label"), isAcp);
  toggleDisplay(document.getElementById("prof-image-paste-mode")?.closest(".field"), isAcp);
  toggleDisplay(document.getElementById("prof-agent-details"), isAcp);
}

const AUTO_APPROVE_TOOL_KINDS = ["read", "edit", "search", "shell", "subagent", "other"];
const ruleEditorState = new Map();

function isShellRuleString(rule) {
  const s = String(rule || "").trim().toLowerCase();
  return s.startsWith("shell:") || s.startsWith("?shell:") || s.startsWith("!shell:");
}

function shellRuleDecision(rule) {
  const s = String(rule || "").trim().toLowerCase();
  if (s.startsWith("!shell:")) return "deny";
  if (s.startsWith("?shell:")) return "ask";
  return "allow";
}

function shellRulePrefixKey(rule) {
  const s = String(rule || "").trim();
  const lower = s.toLowerCase();
  const body = lower.startsWith("!shell:")
    ? s.slice(7)
    : lower.startsWith("?shell:")
      ? s.slice(7)
      : lower.startsWith("shell:")
        ? s.slice(6)
        : "";
  return body.trim().replace(/\s+/g, " ");
}

function sortShellRulesByPrecedence(rules) {
  const order = { deny: 0, ask: 1, allow: 2 };
  return rules.slice().sort((a, b) => {
    const da = order[shellRuleDecision(a)] ?? 2;
    const db = order[shellRuleDecision(b)] ?? 2;
    if (da !== db) return da - db;
    return a.localeCompare(b);
  });
}

function renderAutoApproveToolsChecklist(containerId, selectedKinds, opts) {
  const list = document.getElementById(containerId);
  if (!list) return;
  const incoming = Array.isArray(selectedKinds) ? selectedKinds : [];
  const getRoleIds = opts && typeof opts.getRoleIds === "function" ? opts.getRoleIds : () => [];
  const onRulesChange = opts && typeof opts.onRulesChange === "function" ? opts.onRulesChange : null;
  const state = {
    coarse: new Set(incoming.filter((r) => AUTO_APPROVE_TOOL_KINDS.includes(r))),
    shellRules: sortShellRulesByPrecedence(incoming.filter(isShellRuleString)),
    draftMode: "shell:",
    draftAdd: "",
    draftTest: "",
    draftTestResult: "",
    testSeq: 0,
    testBusy: false,
  };
  ruleEditorState.set(containerId, state);

  const rerender = () => {
    list.innerHTML = "";
    const wrap = document.createElement("div");
    wrap.className = "perm-rule-editor";

    const coarseGrid = document.createElement("div");
    coarseGrid.className = "perm-coarse-grid";
    for (const kind of AUTO_APPROVE_TOOL_KINDS) {
      const row = document.createElement("label");
      row.className = "perm-coarse-item";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.value = kind;
      cb.checked = state.coarse.has(kind);
      cb.addEventListener("change", () => {
        if (cb.checked) state.coarse.add(kind);
        else state.coarse.delete(kind);
        rerender();
        if (onRulesChange) onRulesChange();
      });
      const span = document.createElement("span");
      span.textContent = kind;
      row.appendChild(cb);
      row.appendChild(span);
      coarseGrid.appendChild(row);
    }
    wrap.appendChild(coarseGrid);

    if (state.coarse.has("shell") && state.shellRules.length > 0) {
      const warn = document.createElement("div");
      warn.className = "acp-perm-warn";
      warn.textContent = "Coarse 'shell' is enabled — it overrides granular shell: allow rules (but !shell: and ?shell: still win).";
      wrap.appendChild(warn);
    }

    const chips = document.createElement("div");
    chips.className = "perm-rule-chips";
    for (const rule of sortShellRulesByPrecedence(state.shellRules)) {
      const dec = shellRuleDecision(rule);
      const chip = document.createElement("span");
      chip.className = `perm-rule-chip ${dec}`;
      const label = document.createElement("span");
      label.textContent = rule;
      const rm = document.createElement("button");
      rm.type = "button";
      rm.className = "perm-rule-chip-rm";
      rm.textContent = "×";
      rm.title = `Remove ${rule}`;
      rm.addEventListener("click", () => {
        state.shellRules = state.shellRules.filter((r) => r !== rule);
        rerender();
        if (onRulesChange) onRulesChange();
      });
      chip.appendChild(label);
      chip.appendChild(rm);
      chips.appendChild(chip);
    }
    wrap.appendChild(chips);

    const addRow = document.createElement("div");
    addRow.className = "perm-rule-add-row";
    const modeSel = document.createElement("select");
    modeSel.className = "acp-perm-select";
    [
      { val: "shell:", lbl: "✓ Allow" },
      { val: "?shell:", lbl: "? Ask" },
      { val: "!shell:", lbl: "⊘ Deny" },
    ].forEach((m) => {
      const o = document.createElement("option");
      o.value = m.val;
      o.textContent = m.lbl;
      if (m.val === state.draftMode) o.selected = true;
      modeSel.appendChild(o);
    });
    modeSel.addEventListener("change", () => {
      state.draftMode = modeSel.value;
    });
    const addInp = document.createElement("input");
    addInp.type = "text";
    addInp.placeholder = "git status";
    addInp.value = state.draftAdd;
    addInp.addEventListener("input", () => {
      state.draftAdd = addInp.value;
    });
    const addBtn = document.createElement("button");
    addBtn.type = "button";
    addBtn.className = "xs-btn";
    addBtn.textContent = "+ Add";
    const doAdd = () => {
      const prefix = addInp.value.trim().replace(/\s+/g, " ");
      if (!prefix) return;
      const rule = `${modeSel.value}${prefix}`;
      const key = shellRulePrefixKey(rule);
      state.shellRules = state.shellRules.filter((r) => shellRulePrefixKey(r) !== key);
      state.shellRules.push(rule);
      state.shellRules = sortShellRulesByPrecedence(state.shellRules);
      state.draftAdd = "";
      rerender();
      if (onRulesChange) onRulesChange();
    };
    addBtn.addEventListener("click", doAdd);
    addInp.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        doAdd();
      }
    });
    addRow.appendChild(modeSel);
    addRow.appendChild(addInp);
    addRow.appendChild(addBtn);
    wrap.appendChild(addRow);

    const testRow = document.createElement("div");
    testRow.className = "perm-rule-test-row";
    const testInp = document.createElement("input");
    testInp.type = "text";
    testInp.placeholder = "Test command… (e.g. git push --force)";
    testInp.value = state.draftTest;
    testInp.addEventListener("input", () => {
      state.draftTest = testInp.value;
    });
    const testBtn = document.createElement("button");
    testBtn.type = "button";
    testBtn.className = "xs-btn";
    testBtn.textContent = state.testBusy ? "Testing…" : "Test";
    testBtn.disabled = state.testBusy;
    const testOut = document.createElement("div");
    testOut.className = "perm-rule-test-result";
    if (state.draftTestResult) {
      testOut.style.display = "";
      testOut.textContent = state.draftTestResult;
    } else {
      testOut.style.display = "none";
    }
    state.testBtnEl = testBtn;
    state.testOutEl = testOut;
    const doTest = async () => {
      const cmd = testInp.value.trim();
      if (!cmd) return;
      const seq = ++state.testSeq;
      state.testBusy = true;
      if (state.testBtnEl?.isConnected) {
        state.testBtnEl.disabled = true;
        state.testBtnEl.textContent = "Testing…";
      }
      try {
        const res = await api("/api/v1/acp/policy/evaluate", {
          method: "POST",
          body: JSON.stringify({
            command: cmd,
            rules: collectAutoApproveToolsChecklist(containerId),
            role_ids: getRoleIds(),
          }),
        });
        if (seq !== state.testSeq) return;
        const kind = res?.decision?.kind || "prompt";
        const matched = res?.matched_rule ? ` (${res.matched_rule})` : "";
        const source = res?.matched_source ? ` · ${res.matched_source}` : "";
        state.draftTestResult = `${kind === "auto_approve" ? "✓ Auto-Allow" : kind === "auto_reject" ? "⊘ Auto-Reject" : "? Prompt"}${matched}${source}`;
        if (state.testOutEl?.isConnected) {
          state.testOutEl.style.display = "";
          state.testOutEl.textContent = state.draftTestResult;
        }
      } catch (err) {
        if (seq !== state.testSeq) return;
        state.draftTestResult = `Error: ${err.message || err}`;
        if (state.testOutEl?.isConnected) {
          state.testOutEl.style.display = "";
          state.testOutEl.textContent = state.draftTestResult;
        }
      } finally {
        if (seq === state.testSeq) {
          state.testBusy = false;
          if (state.testBtnEl?.isConnected) {
            state.testBtnEl.disabled = false;
            state.testBtnEl.textContent = "Test";
          }
        }
      }
    };
    testBtn.addEventListener("click", doTest);
    testInp.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        doTest();
      }
    });
    testRow.appendChild(testInp);
    testRow.appendChild(testBtn);
    wrap.appendChild(testRow);
    wrap.appendChild(testOut);

    list.appendChild(wrap);
  };
  rerender();
}

function collectAutoApproveToolsChecklist(containerId) {
  const state = ruleEditorState.get(containerId);
  if (!state) {
    const list = document.getElementById(containerId);
    if (!list) return [];
    return Array.from(list.querySelectorAll('input[type="checkbox"]:checked')).map((cb) => cb.value);
  }
  return [...Array.from(state.coarse), ...state.shellRules];
}

function renderSpawnProfilesChecklist(containerId, selectedIds) {
  const list = document.getElementById(containerId);
  if (!list) return;
  list.innerHTML = "";
  const selected = new Set(Array.isArray(selectedIds) ? selectedIds : []);
  const acpProfiles = (store.appState?.profiles || []).filter((p) => p.kind === "acp");
  if (acpProfiles.length === 0) {
    list.innerHTML = '<div style="font-size:11.5px;color:var(--muted)">No ACP profiles available yet.</div>';
    return;
  }
  for (const p of acpProfiles) {
    const row = document.createElement("label");
    row.style.cssText = "display:flex;align-items:center;gap:8px;font-size:12.5px;cursor:pointer;min-height:36px;padding:4px 0";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.value = p.id;
    cb.checked = selected.has(p.id);
    const span = document.createElement("span");
    span.textContent = `${p.icon || "✦"} ${p.name}`;
    row.appendChild(cb);
    row.appendChild(span);
    list.appendChild(row);
  }
}

function collectSpawnProfilesChecklist(containerId) {
  const list = document.getElementById(containerId);
  if (!list) return [];
  return Array.from(list.querySelectorAll('input[type="checkbox"]:checked')).map((cb) => cb.value);
}

export function openProfileForm(profile) {
  const form = document.getElementById("profile-form-card");
  form.classList.add("open");
  document.getElementById("prof-env-rows").innerHTML = "";
  const editIdEl = document.getElementById("prof-edit-id");
  if (profile) {
    const kind = profile.kind || "tmux";
    const isAcpProf = kind === "acp";
    editIdEl.dataset.acp = profile.acp ? JSON.stringify(profile.acp) : "";
    document.getElementById("profile-form-title").textContent = `Edit Profile: ${profile.name}`;
    editIdEl.value = profile.id;
    document.getElementById("prof-icon").value = profile.icon || "⚡";
    document.getElementById("prof-name").value = profile.name;
    document.getElementById("prof-cmd").value = isAcpProf
      ? (profile.acp?.command || profile.command || "")
      : (profile.command || "");
    document.getElementById("prof-args").value = isAcpProf
      ? (profile.acp?.args || []).join(" ")
      : (profile.args || []).join(" ");
    const acpModel = document.getElementById("prof-acp-model");
    const acpMode = document.getElementById("prof-acp-mode");
    const acpThought = document.getElementById("prof-acp-thought");
    if (acpModel) acpModel.value = profile.acp?.default_model || "";
    if (acpMode) acpMode.value = profile.acp?.default_mode || "";
    if (acpThought) acpThought.value = profile.acp?.default_thought_level || "";
    document.getElementById("prof-dir").value = profile.default_dir || "";
    document.getElementById("prof-mouse").checked = profile.mouse_mode !== false;
    document.getElementById("prof-image-paste").checked = Boolean(profile.supports_image_paste);
    document.getElementById("prof-image-paste-mode").value = profile.image_paste_mode || "auto";
    writeAgentBehaviorFields("prof-agent", profile.agent);
    renderNotifyTriggerChips("prof-notify-chips", profile.notify_on || DEFAULT_NOTIFY_ON);
    for (const [k, v] of Object.entries(profile.env || {})) addEnvRow("prof-env-rows", k, v);
    renderSpawnProfilesChecklist("prof-spawn-profiles-list", profile.allowed_spawn_profiles || []);
    renderPermissionRolesChecklist("prof-permission-roles-list", profile.permission_role_ids || [], () => syncProfileEffectivePreview());
    renderAutoApproveToolsChecklist("prof-auto-approve-tools-list", profile.auto_approve_tools || [], {
      getRoleIds: () => collectPermissionRolesChecklist("prof-permission-roles-list"),
      onRulesChange: () => syncProfileEffectivePreview(),
    });
    syncProfileEffectivePreview();
    setProfileFormKind(kind);
  } else {
    editIdEl.dataset.acp = "";
    document.getElementById("profile-form-title").textContent = "Create New Profile";
    editIdEl.value = "";
    document.getElementById("prof-icon").value = "⚡";
    document.getElementById("prof-name").value = "";
    document.getElementById("prof-cmd").value = "";
    document.getElementById("prof-args").value = "";
    const acpModel = document.getElementById("prof-acp-model");
    const acpMode = document.getElementById("prof-acp-mode");
    const acpThought = document.getElementById("prof-acp-thought");
    if (acpModel) acpModel.value = "";
    if (acpMode) acpMode.value = "";
    if (acpThought) acpThought.value = "";
    document.getElementById("prof-dir").value = "";
    document.getElementById("prof-mouse").checked = true;
    document.getElementById("prof-image-paste").checked = false;
    document.getElementById("prof-image-paste-mode").value = "auto";
    writeAgentBehaviorFields("prof-agent", null);
    renderNotifyTriggerChips("prof-notify-chips", DEFAULT_NOTIFY_ON);
    renderSpawnProfilesChecklist("prof-spawn-profiles-list", []);
    renderPermissionRolesChecklist("prof-permission-roles-list", [], () => syncProfileEffectivePreview());
    renderAutoApproveToolsChecklist("prof-auto-approve-tools-list", [], {
      getRoleIds: () => collectPermissionRolesChecklist("prof-permission-roles-list"),
      onRulesChange: () => syncProfileEffectivePreview(),
    });
    syncProfileEffectivePreview();
    setProfileFormKind("tmux");
  }
}

export function closeProfileForm() {
  document.getElementById("profile-form-card").classList.remove("open");
}

export async function saveProfileForm() {
  const editIdEl = document.getElementById("prof-edit-id");
  const editId = editIdEl.value.trim();
  const kind = document.getElementById("prof-kind")?.value || "tmux";
  const rawCmd = document.getElementById("prof-cmd").value.trim();
  const rawArgs = document.getElementById("prof-args").value.trim().split(/\s+/).filter(Boolean);
  let acp = null;
  if (kind === "acp") {
    if (!rawCmd) { alert("ACP command is required."); return; }
    const defaultModel = document.getElementById("prof-acp-model")?.value.trim() || null;
    const defaultMode = document.getElementById("prof-acp-mode")?.value.trim() || null;
    const defaultThought = document.getElementById("prof-acp-thought")?.value.trim() || null;
    acp = {
      command: rawCmd,
      args: rawArgs,
      default_model: defaultModel,
      default_mode: defaultMode,
      default_thought_level: defaultThought,
    };
  }
  const payload = {
    name: document.getElementById("prof-name").value.trim(),
    icon: document.getElementById("prof-icon").value.trim() || "⚡",
    kind,
    acp,
    command: kind === "acp" ? "" : rawCmd,
    args: kind === "acp" ? [] : rawArgs,
    default_dir: document.getElementById("prof-dir").value.trim() || null,
    env: collectEnvRows("prof-env-rows"),
    mouse_mode: document.getElementById("prof-mouse").checked,
    supports_image_paste: document.getElementById("prof-image-paste").checked,
    image_paste_mode: document.getElementById("prof-image-paste-mode").value || "auto",
    agent: readAgentBehaviorFields("prof-agent"),
    notify_on: readNotifyTriggerChips("prof-notify-chips"),
    allowed_spawn_profiles: collectSpawnProfilesChecklist("prof-spawn-profiles-list"),
    auto_approve_tools: collectAutoApproveToolsChecklist("prof-auto-approve-tools-list"),
    permission_role_ids: collectPermissionRolesChecklist("prof-permission-roles-list"),
  };
  if (!payload.name) { alert("Profile name is required."); return; }
  try {
    if (editId) {
      await api(`/api/v1/profiles/${editId}`, { method: "PUT", body: JSON.stringify(payload) });
    } else {
      await api("/api/v1/profiles", { method: "POST", body: JSON.stringify(payload) });
    }
    store.appState = await api("/api/v1/state");
    closeProfileForm();
    renderProfilesGrid();
  } catch (err) {
    alert(err?.message || String(err));
  }
}

export function closeModals() {
  store.recordingShortcutId = null;
  closeAcpTranscriptModal();
  document.querySelectorAll(".modal-bg").forEach((m) => m.classList.remove("open"));
}

export async function submitWorkspace() {
  const typedPath = document.getElementById("ws-path").value.trim();
  if (store.wsModalTargetId) {
    if (!typedPath) return;
    await api(`/api/v1/workspaces/${store.wsModalTargetId}/roots`, {
      method: "POST",
      body: JSON.stringify({ path: typedPath }),
    });
    store.dirCache.clear();
    store.expandedDirs.clear();
    closeModals();
    await refreshState();
    return;
  }
  const allRoots = [...store.pendingWsRoots];
  if (typedPath && !allRoots.includes(typedPath)) allRoots.push(typedPath);
  if (allRoots.length === 0) return;
  const root_path = allRoots[0];
  const extra_roots = allRoots.slice(1);
  const name = document.getElementById("ws-name").value.trim() || folderBasename(root_path);
  const default_browsing_context_id = document.getElementById("ws-default-bctx")?.value || null;
  await api("/api/v1/workspaces", {
    method: "POST",
    body: JSON.stringify({ name, root_path, extra_roots, default_browsing_context_id }),
  });
  closeModals();
  await refreshState();
}

let sessionSubmitInFlight = false;

export async function submitSession() {
  if (sessionSubmitInFlight) return;
  const workspace_id = document.getElementById("sess-ws").value;
  const activeKindBtn = document.querySelector("#sess-kind-toggle .seg-btn.active");
  const kind = activeKindBtn?.dataset?.arg === "acp" ? "acp" : "tmux";
  const name = document.getElementById("sess-name").value.trim() || (kind === "acp" ? "agent" : "shell");
  const command = document.getElementById("sess-cmd").value.trim();
  const args = document.getElementById("sess-args").value.trim().split(/\s+/).filter(Boolean);
  const label = document.getElementById("sess-label").value.trim() || null;
  const working_dir = document.getElementById("sess-workdir").value.trim() || null;
  const env = collectEnvRows("env-rows");
  const mouse_mode = document.getElementById("chk-sess-mouse").checked;
  const supports_image_paste = document.getElementById("chk-sess-image-paste").checked;
  const image_paste_mode = document.getElementById("sess-image-paste-mode").value || "auto";
  const agent = readAgentBehaviorFields("sess-agent");
  const notify_on = readNotifyTriggerChips("sess-notify-chips");
  const navigation_context_id = document.getElementById("sess-nav-ctx").value || null;
  const clone_from_context_id = !navigation_context_id
    ? (document.getElementById("sess-clone-nav-ctx")?.value || null)
    : null;
  if (kind === "acp" && !command) { alert("ACP command is required."); return; }
  const acp = kind === "acp"
    ? {
        command,
        args,
        default_model: document.getElementById("sess-acp-model")?.value.trim() || null,
        default_mode: document.getElementById("sess-acp-mode")?.value.trim() || null,
        default_thought_level: document.getElementById("sess-acp-thought")?.value.trim() || null,
      }
    : null;
  const topCommand = kind === "acp" ? "" : command;
  const topArgs = kind === "acp" ? [] : args;
  const allowed_spawn_profiles = collectSpawnProfilesChecklist("sess-spawn-profiles-list");
  const auto_approve_tools = collectAutoApproveToolsChecklist("sess-auto-approve-tools-list");
  const permission_role_ids = collectPermissionRolesChecklist("sess-permission-roles-list");
  const profile_id = document.getElementById("sess-profile-id")?.value.trim() || null;

  sessionSubmitInFlight = true;
  const btn = document.getElementById("btn-submit-session");
  const origText = btn ? btn.textContent : "Launch Session";
  if (btn) {
    btn.disabled = true;
    btn.textContent = kind === "acp" ? "⏳ Starting ACP…" : "⏳ Starting…";
  }
  try {
    if (document.getElementById("chk-save-profile").checked) {
      const pname = document.getElementById("save-profile-name").value.trim() || name;
      await api("/api/v1/profiles", {
        method: "POST",
        body: JSON.stringify({ name: pname, icon: kind === "acp" ? "✦" : "⚡", kind, acp, command: topCommand, args: topArgs, default_dir: working_dir, env, mouse_mode, supports_image_paste, image_paste_mode, agent, notify_on, allowed_spawn_profiles, auto_approve_tools, permission_role_ids }),
      });
    }
    const created = await api("/api/v1/sessions", {
      method: "POST",
      timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
      body: JSON.stringify({ workspace_id, kind, acp, name, command: topCommand, args: topArgs, label, working_dir, env, mouse_mode, supports_image_paste, image_paste_mode, agent, notify_on, navigation_context_id, clone_from_context_id, allowed_spawn_profiles, auto_approve_tools, permission_role_ids, profile_id }),
    });
    if (created && created.session_id) {
      setClientSession(created.session_id);
    }
    closeModals();
    await refreshState();
    setMobilePane("terminal");
  } catch (err) {
    alert(`Failed to launch session: ${err?.message || err}`);
  } finally {
    sessionSubmitInFlight = false;
    if (btn) {
      btn.disabled = false;
      btn.textContent = origText;
    }
  }
}

let sessionSettingsSeq = 0;
let sessionSettingsEnvLoaded = false;
let sessionSettingsTarget = null;

export function setSessionSettingsTab(tab = "runtime") {
  const activeTab = tab === "launch" ? "launch" : "runtime";
  document.querySelectorAll("#session-settings-tabs .settings-tab").forEach((b) => {
    b.classList.toggle("active", b.dataset.arg === activeTab);
  });
  document.getElementById("session-settings-pane-runtime")?.classList.toggle("active", activeTab === "runtime");
  document.getElementById("session-settings-pane-launch")?.classList.toggle("active", activeTab === "launch");
}

async function resolveSessionForSettings(sessionId, kind, itemOverride) {
  if (itemOverride) return itemOverride;
  if (kind === "live") {
    return (store.appState.sessions || []).find((s) => s.id === sessionId) || null;
  }
  if (kind === "suspended") {
    return (store.appState.suspended_sessions || []).find((s) => s.id === sessionId) || null;
  }
  try {
    const data = await api("/api/v1/archives?limit=200");
    return (data.archives || []).find((a) => a.id === sessionId) || null;
  } catch (_) {
    return null;
  }
}

export async function openSessionSettingsModalFor(sessionId, kind = "live", initialTab = "runtime", itemOverride = null) {
  if (!sessionId) return;
  closeSuspendedPopover();
  closeModals();
  const sess = await resolveSessionForSettings(sessionId, kind, itemOverride);
  if (!sess) return;

  document.getElementById("live-sess-id").value = sessionId;
  document.getElementById("live-sess-kind").value = kind;
  document.getElementById("session-settings-title").textContent = `⚙️ Session Settings: ${sess.name}`;
  const infoKind = document.getElementById("live-sess-info-kind");
  if (infoKind) infoKind.textContent = sess.kind || "tmux";
  const infoCwd = document.getElementById("live-sess-info-cwd");
  if (infoCwd) {
    infoCwd.textContent = sess.working_dir || "—";
    infoCwd.title = sess.working_dir || "";
  }
  const infoReadiness = document.getElementById("live-sess-info-readiness");
  if (infoReadiness) {
    infoReadiness.textContent =
      sess.resume_readiness || (sess.will_start_fresh ? "fresh_start" : sess.can_resume ? "ready" : "—");
  }
  const infoTmuxRow = document.getElementById("live-sess-info-tmux-row");
  const infoTmux = document.getElementById("live-sess-info-tmux");
  if (infoTmuxRow && infoTmux) {
    if (sess.kind !== "acp" && sess.tmux_target) {
      infoTmux.textContent = sess.tmux_target;
      infoTmuxRow.style.display = "flex";
    } else {
      infoTmux.textContent = "";
      infoTmuxRow.style.display = "none";
    }
  }
  const resumeIdInput = document.getElementById("live-sess-resume-id");
  if (resumeIdInput) {
    const initialResumeId = (sess.resume_id || "").trim();
    resumeIdInput.value = initialResumeId;
    resumeIdInput.dataset.initialValue = initialResumeId;
  }
  renderNotifyTriggerChips("live-sess-notify-chips", sess.notify_on || DEFAULT_NOTIFY_ON);
  const spawnSection = document.getElementById("live-sess-spawn-profiles-section");
  const isSubAgent = (sess.spawn_depth || 0) > 0 || Boolean(sess.parent_session_id);
  if (spawnSection) {
    spawnSection.style.display = isSubAgent ? "none" : "";
  }
  if (!isSubAgent) {
    renderSpawnProfilesChecklist("live-sess-spawn-profiles-list", sess.allowed_spawn_profiles || []);
  }
  const autoApproveSection = document.getElementById("live-sess-auto-approve-tools-section");
  const isAcpSessForTools = sess.kind === "acp";
  if (autoApproveSection) {
    autoApproveSection.style.display = isAcpSessForTools ? "" : "none";
  }
  if (isAcpSessForTools) {
    renderPermissionRolesChecklist("live-sess-permission-roles-list", sess.permission_role_ids || [], () => syncLiveSessionEffectivePreview());
    renderAutoApproveToolsChecklist("live-sess-auto-approve-tools-list", sess.auto_approve_tools || [], {
      getRoleIds: () => collectPermissionRolesChecklist("live-sess-permission-roles-list"),
      onRulesChange: () => syncLiveSessionEffectivePreview(),
    });
    syncLiveSessionEffectivePreview();
  }
  document.getElementById("live-sess-image-paste").checked = Boolean(sess.supports_image_paste);
  document.getElementById("live-sess-image-paste-mode").value = sess.image_paste_mode || "auto";
  writeAgentBehaviorFields("live-sess", sess.agent, false);

  const isAcpSess = sess.kind === "acp";
  const setHidden = (el, hide) => {
    if (el) el.style.display = hide ? "none" : "";
  };
  setHidden(document.getElementById("live-sess-image-paste")?.closest("label"), isAcpSess);
  setHidden(document.getElementById("live-sess-image-paste-mode")?.closest(".field"), isAcpSess);
  setHidden(document.getElementById("live-sess-advanced-details"), isAcpSess);
  setHidden(document.getElementById("live-sess-resume")?.closest(".field"), isAcpSess);

  const hintEl = document.getElementById("live-sess-env-hint");
  if (hintEl) hintEl.style.display = kind === "live" ? "block" : "none";

  const applyBtn = document.getElementById("btn-save-apply-session-settings");
  if (applyBtn) {
    if (kind === "live" && sess.can_suspend) {
      applyBtn.style.display = "";
      applyBtn.textContent = "Save & Restart";
    } else if (kind === "suspended" || kind === "archived") {
      applyBtn.style.display = "";
      applyBtn.textContent = "Save & Resume";
    } else {
      applyBtn.style.display = "none";
    }
  }

  sessionSettingsTarget = { id: sessionId, kind, canSuspend: Boolean(sess.can_suspend) };
  setSessionSettingsTab(initialTab);
  document.getElementById("session-settings-modal").classList.add("open");

  const seq = ++sessionSettingsSeq;
  sessionSettingsEnvLoaded = false;
  const rows = document.getElementById("live-sess-env-rows");
  const statusEl = document.getElementById("live-sess-env-status");
  if (rows) rows.innerHTML = "";
  if (statusEl) {
    statusEl.style.display = "block";
    statusEl.style.color = "var(--muted)";
    statusEl.textContent = "Loading environment variables…";
  }

  try {
    const data = await api(`/api/v1/sessions/${sessionId}/env`);
    if (seq !== sessionSettingsSeq) return;
    if (statusEl) statusEl.style.display = "none";
    const envMap = (data && data.env) || {};
    const keys = Object.keys(envMap).sort();
    if (keys.length === 0) {
      addEnvRow("live-sess-env-rows", "", "");
    } else {
      for (const k of keys) {
        addEnvRow("live-sess-env-rows", k, envMap[k]);
      }
    }
    sessionSettingsEnvLoaded = true;
  } catch (err) {
    if (seq !== sessionSettingsSeq) return;
    if (statusEl) {
      statusEl.style.display = "block";
      statusEl.style.color = "var(--red, #f85149)";
      statusEl.textContent = `Failed to load environment variables: ${String(err && err.message ? err.message : err)}`;
    }
    sessionSettingsEnvLoaded = false;
  }
}

export function openSessionSettingsModal(focusResume = false) {
  const sess = getActiveSession();
  if (!sess) return;
  openSessionSettingsModalFor(sess.id, "live", focusResume ? "launch" : "runtime", sess);
  if (focusResume) {
    setTimeout(() => document.getElementById("live-sess-resume")?.focus(), 40);
  }
}

let forkTargetSessionId = null;
let forkSubmitting = false;
let forkAttemptSeq = 0;

export function openForkSessionModal() {
  const sess = getActiveSession();
  const acpSnap = getAcpStateSnapshot();
  if (!sess || sess.kind !== "acp" || acpSnap.sessionId !== sess.id || !acpSnap.supportsForkSession || forkSubmitting) return;
  const modal = document.getElementById("modal-fork-session");
  if (!modal) return;
  forkTargetSessionId = sess.id;
  const nameInput = document.getElementById("fork-session-name");
  const cwdInput = document.getElementById("fork-session-cwd");
  const errEl = document.getElementById("fork-session-error");
  const btn = document.getElementById("btn-submit-fork-session");
  const checkpointRadio = modal.querySelector('input[name="fork-session-mode"][value="checkpoint"]');
  if (checkpointRadio) checkpointRadio.checked = true;
  if (nameInput) nameInput.value = `${sess.name} (fork)`;
  if (cwdInput) cwdInput.value = "";
  if (btn) {
    btn.disabled = false;
    btn.textContent = "⑂ Fork";
  }
  if (errEl) {
    errEl.textContent = "";
    errEl.style.display = "none";
  }
  modal.classList.add("open");
  setTimeout(() => nameInput?.focus(), 40);
}

export async function submitForkSession() {
  if (forkSubmitting || !forkTargetSessionId) return;
  const targetId = forkTargetSessionId;
  const attemptId = ++forkAttemptSeq;
  const modal = document.getElementById("modal-fork-session");
  const btn = document.getElementById("btn-submit-fork-session");
  const errEl = document.getElementById("fork-session-error");
  const modeRadio = modal ? modal.querySelector('input[name="fork-session-mode"]:checked') : null;
  const mode = modeRadio ? modeRadio.value : "checkpoint";
  const name = (document.getElementById("fork-session-name")?.value || "").trim();
  const workingDir = (document.getElementById("fork-session-cwd")?.value || "").trim();
  if (errEl) {
    errEl.textContent = "";
    errEl.style.display = "none";
  }
  forkSubmitting = true;
  if (btn) {
    btn.disabled = true;
    btn.textContent = "Forking…";
  }
  try {
    const body = { mode };
    if (name) body.name = name;
    if (workingDir) body.working_dir = workingDir;
    const res = await api(`/api/v1/sessions/${encodeURIComponent(targetId)}/fork`, {
      method: "POST",
      timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
      body: JSON.stringify(body),
    });
    const stillOpen = Boolean(modal && modal.classList.contains("open"));
    await refreshState();
    if (
      attemptId === forkAttemptSeq &&
      forkTargetSessionId === targetId &&
      stillOpen &&
      modal.classList.contains("open")
    ) {
      forkTargetSessionId = null;
      closeModals();
      if (res && res.session_id) {
        setClientSession(res.session_id);
        setMobilePane("terminal");
      }
    }
  } catch (err) {
    if (attemptId === forkAttemptSeq && forkTargetSessionId === targetId && errEl) {
      errEl.textContent = err && err.message ? err.message : "Fork failed";
      errEl.style.display = "block";
    }
  } finally {
    if (attemptId === forkAttemptSeq) {
      forkSubmitting = false;
      if (btn) {
        btn.disabled = false;
        btn.textContent = "⑂ Fork";
      }
    }
  }
}

export async function saveSessionSettings(applyAction = false) {
  const sessId = document.getElementById("live-sess-id").value;
  if (!sessId) return;
  const kind = document.getElementById("live-sess-kind")?.value || sessionSettingsTarget?.kind || "live";
  const canSuspend = sessionSettingsTarget?.id === sessId ? sessionSettingsTarget.canSuspend : false;
  const agent = readAgentBehaviorFields("live-sess", false);
  const notify_on = readNotifyTriggerChips("live-sess-notify-chips");
  const patchBody = {
    supports_image_paste: document.getElementById("live-sess-image-paste").checked,
    image_paste_mode: document.getElementById("live-sess-image-paste-mode").value || "auto",
    notify_on,
    ...agent,
  };
  const spawnSection = document.getElementById("live-sess-spawn-profiles-section");
  if (spawnSection && spawnSection.style.display !== "none") {
    patchBody.allowed_spawn_profiles = collectSpawnProfilesChecklist("live-sess-spawn-profiles-list");
  }
  const autoApproveSection = document.getElementById("live-sess-auto-approve-tools-section");
  if (autoApproveSection && autoApproveSection.style.display !== "none") {
    patchBody.auto_approve_tools = collectAutoApproveToolsChecklist("live-sess-auto-approve-tools-list");
    patchBody.permission_role_ids = collectPermissionRolesChecklist("live-sess-permission-roles-list");
  }
  const resumeIdInput = document.getElementById("live-sess-resume-id");
  if (resumeIdInput) {
    const nextResumeId = resumeIdInput.value.trim();
    const initialResumeId = resumeIdInput.dataset.initialValue ?? "";
    if (nextResumeId !== initialResumeId) {
      patchBody.resume_id = nextResumeId;
    }
  }
  await api(`/api/v1/sessions/${sessId}/settings`, {
    method: "PATCH",
    body: JSON.stringify(patchBody),
  });
  if (autoApproveSection && autoApproveSection.style.display !== "none") {
    const { invalidateAcpCache, syncPendingPermissionsFromSnapshot } = await import("./acp.js");
    invalidateAcpCache(sessId);
    syncPendingPermissionsFromSnapshot(sessId);
  }
  if (sessionSettingsEnvLoaded) {
    const env = collectEnvRows("live-sess-env-rows");
    await api(`/api/v1/sessions/${sessId}/env`, {
      method: "PUT",
      body: JSON.stringify({ env }),
    });
  }
  closeModals();
  if (applyAction) {
    if (kind === "live" && canSuspend) {
      await restartSessionById(sessId);
      return;
    }
    if (kind === "suspended") {
      await resumeSuspendedSession(sessId);
      return;
    }
    if (kind === "archived") {
      const res = await api(`/api/v1/archives/${sessId}/resume`, {
        method: "POST",
        timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
      });
      if (res && res.session_id) setClientSession(res.session_id);
      await refreshState();
      setMobilePane("terminal");
      return;
    }
  }
  await refreshState();
}

let archiveModalScope = "archived";

export function openArchiveModal(initialScope = "archived") {
  archiveModalScope = initialScope || "archived";
  const modal = document.getElementById("archive-modal");
  if (!modal) return;
  const wsSel = document.getElementById("archive-ws-filter");
  if (wsSel) {
    const prev = wsSel.value;
    wsSel.innerHTML = '<option value="">All Workspaces</option>';
    for (const w of store.appState.workspaces || []) {
      const opt = document.createElement("option");
      opt.value = w.id;
      opt.textContent = w.name;
      if (prev && prev === w.id) opt.selected = true;
      wsSel.appendChild(opt);
    }
  }
  document.querySelectorAll("#archive-scope-tabs .archive-scope-tab").forEach((b) => {
    b.classList.toggle("active", b.dataset.arg === archiveModalScope);
  });
  const input = document.getElementById("archive-search-input");
  if (input) input.value = "";
  modal.classList.add("open");
  setTimeout(() => input?.focus(), 40);
  renderArchiveResults();
}

export function setArchiveScope(scope) {
  archiveModalScope = scope || "archived";
  document.querySelectorAll("#archive-scope-tabs .archive-scope-tab").forEach((b) => {
    b.classList.toggle("active", b.dataset.arg === archiveModalScope);
  });
  renderArchiveResults();
}

function matchesLocalTokens(fields, q) {
  const tokens = (q || "").trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return true;
  const hay = fields.filter(Boolean).join(" ").toLowerCase();
  return tokens.every((t) => hay.includes(t));
}

let archiveSearchSeq = 0;
let archiveSearchTimer = null;

export function scheduleArchiveSearch() {
  if (archiveSearchTimer) clearTimeout(archiveSearchTimer);
  archiveSearchTimer = setTimeout(() => {
    archiveSearchTimer = null;
    renderArchiveResults();
  }, 150);
}

export async function renderArchiveResults() {
  const listEl = document.getElementById("archive-results");
  if (!listEl) return;
  const seq = ++archiveSearchSeq;
  const q = document.getElementById("archive-search-input")?.value.trim() || "";
  const wsId = document.getElementById("archive-ws-filter")?.value || "";
  listEl.innerHTML = '<div style="padding:14px;color:var(--muted);font-size:12.5px">Loading…</div>';

  const rows = [];
  if (archiveModalScope === "archived" || archiveModalScope === "all") {
    const qs = new URLSearchParams();
    if (q) qs.set("q", q);
    if (wsId) qs.set("workspace_id", wsId);
    qs.set("limit", "50");
    try {
      const data = await api(`/api/v1/archives?${qs.toString()}`);
      if (seq !== archiveSearchSeq) return;
      for (const item of data.archives || []) {
        rows.push({ kind: "archived", item });
      }
    } catch (_) {}
  }
  if (seq !== archiveSearchSeq) return;
  if (archiveModalScope === "suspended" || archiveModalScope === "all") {
    for (const s of store.appState.suspended_sessions || []) {
      if (wsId && s.workspace_id !== wsId) continue;
      const ws = (store.appState.workspaces || []).find((w) => w.id === s.workspace_id);
      if (matchesLocalTokens([s.name, s.label, s.command, s.working_dir, ws?.name], q)) {
        rows.push({ kind: "suspended", item: s, wsName: ws ? ws.name : "Workspace" });
      }
    }
  }
  if (archiveModalScope === "live" || archiveModalScope === "all") {
    for (const s of store.appState.sessions || []) {
      if (wsId && s.workspace_id !== wsId) continue;
      const ws = (store.appState.workspaces || []).find((w) => w.id === s.workspace_id);
      if (matchesLocalTokens([s.name, s.label, s.command, s.working_dir, ws?.name], q)) {
        rows.push({ kind: "live", item: s, wsName: ws ? ws.name : "Workspace" });
      }
    }
  }

  listEl.innerHTML = "";
  if (rows.length === 0) {
    listEl.innerHTML = '<div style="padding:18px;color:var(--muted);font-size:12.5px;text-align:center">No matching sessions found.</div>';
    return;
  }

  for (const r of rows) {
    const row = document.createElement("div");
    row.className = "archive-row";
    const main = document.createElement("div");
    main.className = "archive-row-main";
    const acts = document.createElement("div");
    acts.className = "archive-row-actions";

    if (r.kind === "archived") {
      const a = r.item;
      const dateStr = a.archived_at ? new Date(a.archived_at * 1000).toLocaleDateString() : "";
      const kindPrefix = a.kind === "acp" ? "✦ " : "";
      const subCmd = a.kind === "acp" ? ((a.acp?.command || "").split("/").pop() || "acp") : (a.command || "shell");
      main.innerHTML = `<div class="archive-row-top"><span class="ctx-badge">📦 Archived</span><strong>${kindPrefix}${escapeHtml(a.name)}</strong>${a.label ? `<span class="ctx-badge">${escapeHtml(a.label)}</span>` : ""}<span style="font-size:11px;color:var(--muted)">${escapeHtml(dateStr)}</span></div><div class="archive-row-sub">📁 ${escapeHtml(a.workspace_name)} · ${escapeHtml(subCmd)}</div>`;
      const resumeArchived = async () => {
        const res = await api(`/api/v1/archives/${a.id}/resume`, {
          method: "POST",
          timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
        });
        if (res && res.session_id) setClientSession(res.session_id);
        closeModals();
        await refreshState();
        setMobilePane("terminal");
      };
      if (a.kind === "acp") {
        const viewBtn = document.createElement("button");
        viewBtn.type = "button";
        viewBtn.className = "xs-btn";
        viewBtn.textContent = "📖 View";
        viewBtn.title = "View ACP transcript";
        viewBtn.onclick = () => openAcpTranscriptModal(a.id, a.name, { onResume: resumeArchived });
        acts.appendChild(viewBtn);
      }
      const resBtn = document.createElement("button");
      resBtn.type = "button";
      resBtn.className = "xs-btn primary";
      resBtn.textContent = "▶ Resume";
      resBtn.onclick = resumeArchived;
      const settingsBtn = document.createElement("button");
      settingsBtn.type = "button";
      settingsBtn.className = "xs-btn";
      settingsBtn.textContent = "⚙️";
      settingsBtn.title = "Session Settings & Env";
      settingsBtn.onclick = () => openSessionSettingsModalFor(a.id, "archived", "runtime", a);
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "xs-btn danger";
      delBtn.textContent = "🗑️";
      delBtn.title = "Delete permanently";
      delBtn.onclick = async () => {
        if (!confirm(`Delete archived session '${a.name}' permanently?`)) return;
        await api(`/api/v1/archives/${a.id}`, { method: "DELETE" });
        await refreshState();
        await renderArchiveResults();
      };
      acts.appendChild(resBtn);
      acts.appendChild(settingsBtn);
      acts.appendChild(delBtn);
    } else if (r.kind === "suspended") {
      const s = r.item;
      const kindPrefix = s.kind === "acp" ? "✦ " : "";
      const subCmd = s.kind === "acp" ? ((s.acp?.command || "").split("/").pop() || "acp") : (s.command || "shell");
      main.innerHTML = `<div class="archive-row-top"><span class="ctx-badge">⏸ Suspended</span><strong>${kindPrefix}${escapeHtml(s.name)}</strong>${s.label ? `<span class="ctx-badge">${escapeHtml(s.label)}</span>` : ""}</div><div class="archive-row-sub">📁 ${escapeHtml(r.wsName)} · ${escapeHtml(subCmd)}</div>`;
      if (s.kind === "acp") {
        const viewBtn = document.createElement("button");
        viewBtn.type = "button";
        viewBtn.className = "xs-btn";
        viewBtn.textContent = "📖 View";
        viewBtn.title = "View ACP transcript";
        viewBtn.onclick = () => openAcpTranscriptModal(s.id, s.name, { onResume: async () => { closeModals(); await resumeSuspendedSession(s.id); } });
        acts.appendChild(viewBtn);
      }
      const resBtn = document.createElement("button");
      resBtn.type = "button";
      resBtn.className = "xs-btn primary";
      resBtn.textContent = "▶ Resume";
      resBtn.onclick = async () => { closeModals(); await resumeSuspendedSession(s.id); };
      const settingsBtn = document.createElement("button");
      settingsBtn.type = "button";
      settingsBtn.className = "xs-btn";
      settingsBtn.textContent = "⚙️";
      settingsBtn.title = "Session Settings & Env";
      settingsBtn.onclick = () => openSessionSettingsModalFor(s.id, "suspended", "runtime", s);
      const arcBtn = document.createElement("button");
      arcBtn.type = "button";
      arcBtn.className = "xs-btn";
      arcBtn.textContent = "⏹ Archive";
      arcBtn.onclick = async () => { await archiveSessionById(s.id, s.name, false, s.attention); await renderArchiveResults(); };
      acts.appendChild(resBtn);
      acts.appendChild(settingsBtn);
      acts.appendChild(arcBtn);
    } else {
      const s = r.item;
      const kindPrefix = s.kind === "acp" ? "✦ " : "";
      const subCmd = s.kind === "acp" ? ((s.acp?.command || "").split("/").pop() || "acp") : (s.command || "shell");
      main.innerHTML = `<div class="archive-row-top"><span class="ctx-badge">🟢 Live</span><strong>${kindPrefix}${escapeHtml(s.name)}</strong>${s.label ? `<span class="ctx-badge">${escapeHtml(s.label)}</span>` : ""}</div><div class="archive-row-sub">📁 ${escapeHtml(r.wsName)} · ${escapeHtml(subCmd)}</div>`;
      const focusBtn = document.createElement("button");
      focusBtn.type = "button";
      focusBtn.className = "xs-btn primary";
      focusBtn.textContent = "→ Focus";
      focusBtn.onclick = async () => {
        setClientSession(s.id);
        saveNavCtxId(s.workspace_id, s.navigation_context_id);
        closeModals();
        await refreshState();
        setMobilePane("terminal");
      };
      const settingsBtn = document.createElement("button");
      settingsBtn.type = "button";
      settingsBtn.className = "xs-btn";
      settingsBtn.textContent = "⚙️";
      settingsBtn.title = "Session Settings & Env";
      settingsBtn.onclick = () => openSessionSettingsModalFor(s.id, "live", "runtime", s);
      if (s.can_suspend) {
        const suspBtn = document.createElement("button");
        suspBtn.type = "button";
        suspBtn.className = "xs-btn";
        suspBtn.textContent = "⏸";
        suspBtn.title = "Suspend";
        suspBtn.onclick = async () => { await suspendSessionById(s.id); await renderArchiveResults(); };
        acts.appendChild(suspBtn);
      }
      const arcBtn = document.createElement("button");
      arcBtn.type = "button";
      arcBtn.className = "xs-btn";
      arcBtn.textContent = "⏹";
      arcBtn.title = "Stop & Archive";
      arcBtn.onclick = async () => { await archiveSessionById(s.id, s.name, false, s.attention); await renderArchiveResults(); };
      acts.appendChild(focusBtn);
      acts.appendChild(settingsBtn);
      acts.appendChild(arcBtn);
    }
    row.appendChild(main);
    row.appendChild(acts);
    listEl.appendChild(row);
  }
}


