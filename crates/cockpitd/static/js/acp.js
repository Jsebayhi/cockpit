import { store, isMobileViewport } from "./state.js";
import { api } from "./api.js";
import {
  extractChunkText,
  formatTokenMeter,
  mergeToolPayload,
  renderMessageBubble,
  renderPlanCard,
  renderSystemNote,
  renderThoughtCard,
  renderToolCard,
  transcriptEntriesToMarkdown,
} from "./acp-render.js";

const MAX_TIMELINE_ITEMS = 512;

const acpState = {
  sessionId: null,
  eventSource: null,
  reconnectTimer: null,
  reconnectDelay: 500,
  lastSeq: 0,
  snapshot: null,
  items: [],
  toolNodes: new Map(),
  cardOpenState: new Map(),
  renderRafId: null,
  permSubmitting: false,
  pendingPermissions: [],
  slashCommands: [],
  slashSelectedIdx: 0,
  promptInFlight: false,
  transcriptModalSessionId: null,
  transcriptEntries: [],
  transcriptNextBeforeSeq: null,
};

function getEl(id) {
  return document.getElementById(id);
}

function activeAcpSession() {
  const sess = (store.appState.sessions || []).find((s) => s.id === store.appState.active_session);
  return sess && sess.kind === "acp" ? sess : null;
}

function clearEl(node) {
  if (!node) return;
  while (node.firstChild) node.removeChild(node.firstChild);
}

function optionIdOf(item) {
  if (typeof item === "string") return item;
  return String((item && (item.modelId || item.id || item.modeId || item.value)) || "");
}

function optionLabelOf(item) {
  if (typeof item === "string") return item;
  return String((item && (item.name || item.label || item.modelId || item.id || item.modeId)) || optionIdOf(item));
}

function getThoughtConfigOption() {
  const opts = (acpState.snapshot && acpState.snapshot.config_options) || [];
  return opts.find((o) => o && o.id === "thought_level") || null;
}

function populateSelect(selectEl, items, currentValue, fallbackLabel) {
  if (!selectEl) return;
  clearEl(selectEl);
  const list = Array.isArray(items) ? items : [];
  if (list.length === 0 && !currentValue) {
    selectEl.style.display = "none";
    return;
  }
  selectEl.style.display = "";
  let matched = false;
  for (const item of list) {
    const val = optionIdOf(item);
    if (!val) continue;
    const opt = document.createElement("option");
    opt.value = val;
    opt.textContent = optionLabelOf(item);
    if (val === currentValue) {
      opt.selected = true;
      matched = true;
    }
    selectEl.appendChild(opt);
  }
  if (!matched && currentValue) {
    const opt = document.createElement("option");
    opt.value = currentValue;
    opt.textContent = currentValue;
    opt.selected = true;
    selectEl.insertBefore(opt, selectEl.firstChild);
  }
  if (!selectEl.options.length && fallbackLabel) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = fallbackLabel;
    selectEl.appendChild(opt);
  }
}

export function isAcpSessionActive() {
  return Boolean(activeAcpSession());
}

export function syncAcpHeaderControls() {
  const snap = acpState.snapshot;
  const modelSel = getEl("acp-model-select");
  const modeSel = getEl("acp-mode-select");
  const thoughtSel = getEl("acp-thought-select");
  const tokenPill = getEl("acp-token-pill");
  const mobCfgBtn = getEl("acp-mob-config-btn");
  const mobTokPill = getEl("acp-mob-token-pill");
  const stopBtn = getEl("acp-stop-btn");

  if (!snap) {
    if (modelSel) modelSel.style.display = "none";
    if (modeSel) modeSel.style.display = "none";
    if (thoughtSel) thoughtSel.style.display = "none";
    if (tokenPill) tokenPill.style.display = "none";
    if (mobTokPill) mobTokPill.style.display = "none";
    if (mobCfgBtn) mobCfgBtn.textContent = "Model · Mode ▾";
    if (stopBtn) stopBtn.classList.remove("visible");
    return;
  }

  populateSelect(modelSel, snap.available_models, snap.current_model, "Model");
  populateSelect(modeSel, snap.available_modes, snap.current_mode, "Mode");

  const thoughtOpt = getThoughtConfigOption();
  if (thoughtOpt && Array.isArray(thoughtOpt.options) && thoughtOpt.options.length > 0) {
    populateSelect(thoughtSel, thoughtOpt.options, snap.current_thought_level || thoughtOpt.currentValue, "Thought");
  } else if (thoughtSel) {
    thoughtSel.style.display = "none";
  }

  const meter = formatTokenMeter(snap.token_usage);
  for (const pill of [tokenPill, mobTokPill]) {
    if (!pill) continue;
    if (!meter) {
      pill.style.display = "none";
      continue;
    }
    pill.style.display = "inline-flex";
    pill.textContent = meter.label;
    pill.classList.remove("warn", "crit");
    if (meter.level) pill.classList.add(meter.level);
  }

  if (mobCfgBtn) {
    const modelLabel = snap.current_model || "Model";
    const modeLabel = snap.current_mode || "Mode";
    mobCfgBtn.textContent = `${modelLabel} · ${modeLabel} ▾`;
  }

  const working = acpState.promptInFlight || snap.status === "working" || snap.status === "needs_input";
  if (stopBtn) stopBtn.classList.toggle("visible", working);
}

function handleOpenToolFile(filePath) {
  if (!filePath) return;
  const ws = (store.appState.workspaces || []).find((w) => w.id === store.selectedWorkspaceId);
  if (!ws) return;
  let rel = filePath;
  const root = (ws.root_path || "").replace(/\/+$/, "");
  if (root && (rel === root || rel.startsWith(`${root}/`))) {
    rel = rel.slice(root.length).replace(/^\/+/, "");
  }
  window.dispatchEvent(new CustomEvent("cockpit:open-file", { detail: { path: rel } }));
}

function scrollTimelineToBottom() {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  tl.scrollTop = tl.scrollHeight;
}

function renderEmptyTimeline(sess) {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  clearEl(tl);
  const box = document.createElement("div");
  box.className = "acp-empty-state";
  const title = document.createElement("strong");
  title.textContent = `✦ ${sess ? sess.name : "ACP Session"}`;
  const sub = document.createElement("div");
  sub.textContent = "Send a prompt below or type / for available slash commands.";
  box.appendChild(title);
  box.appendChild(sub);
  tl.appendChild(box);
}

function scheduleAcpTimelineRender() {
  if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
    if (acpState.renderRafId !== null) return;
    acpState.renderRafId = window.requestAnimationFrame(() => {
      acpState.renderRafId = null;
      renderTimelineItems();
    });
    return;
  }
  renderTimelineItems();
}

function renderTimelineItems() {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  const wasNearBottom = tl.scrollHeight - tl.scrollTop - tl.clientHeight < 120;
  acpState.toolNodes.clear();
  if (acpState.items.length === 0) {
    renderEmptyTimeline(activeAcpSession());
    return;
  }
  for (const d of tl.querySelectorAll("details[data-card-key]")) {
    acpState.cardOpenState.set(d.dataset.cardKey, d.open);
  }
  clearEl(tl);
  acpState.items.forEach((item, idx) => {
    let node = null;
    let cardKey = null;
    if (item.kind === "user" || item.kind === "agent") {
      node = renderMessageBubble(item.kind, item.text);
    } else if (item.kind === "thought") {
      cardKey = `thought:${item.seq ?? idx}`;
      node = renderThoughtCard(item.text);
    } else if (item.kind === "tool") {
      cardKey = `tool:${item.toolCallId || item.seq || idx}`;
      node = renderToolCard(item.payload, handleOpenToolFile);
      if (item.toolCallId) acpState.toolNodes.set(item.toolCallId, node);
    } else if (item.kind === "plan") {
      cardKey = "plan";
      node = renderPlanCard(item.payload);
    } else if (item.kind === "note") {
      node = renderSystemNote(item.text, item.isError);
    }
    if (node && cardKey) {
      node.dataset.cardKey = cardKey;
      if (acpState.cardOpenState.has(cardKey)) {
        node.open = acpState.cardOpenState.get(cardKey);
      }
      node.addEventListener("toggle", () => {
        acpState.cardOpenState.set(cardKey, node.open);
      });
    }
    if (node) tl.appendChild(node);
  });
  if (wasNearBottom) scrollTimelineToBottom();
}

function ingestEvent(ev, renderImmediately) {
  if (!ev || typeof ev !== "object") return;
  if (typeof ev.seq === "number" && ev.seq > acpState.lastSeq) {
    acpState.lastSeq = ev.seq;
  }
  const kind = ev.kind || "";
  const payload = ev.payload || {};

  if (kind === "user_message") {
    const text = extractChunkText(payload);
    if (!text) return;
    acpState.items.push({ kind: "user", text, seq: ev.seq, fromChunk: false });
    if (renderImmediately) acpState.promptInFlight = true;
  } else if (kind === "user_message_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = acpState.items[acpState.items.length - 1];
    if (prev && prev.kind === "user" && prev.fromChunk) {
      prev.text += text;
    } else {
      acpState.items.push({ kind: "user", text, seq: ev.seq, fromChunk: true });
    }
    if (renderImmediately) acpState.promptInFlight = true;
  } else if (kind === "agent_message_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = acpState.items[acpState.items.length - 1];
    if (prev && prev.kind === "agent") {
      prev.text += text;
    } else {
      acpState.items.push({ kind: "agent", text, seq: ev.seq });
    }
  } else if (kind === "agent_thought_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = acpState.items[acpState.items.length - 1];
    if (prev && prev.kind === "thought") {
      prev.text += text;
    } else {
      acpState.items.push({ kind: "thought", text, seq: ev.seq });
    }
  } else if (kind === "tool_call" || kind === "tool_call_update") {
    const toolCallId = payload.toolCallId || payload.id || null;
    const existingIdx = toolCallId
      ? acpState.items.findIndex((i) => i.kind === "tool" && i.toolCallId === toolCallId)
      : -1;
    if (existingIdx >= 0) {
      acpState.items[existingIdx].payload = mergeToolPayload(acpState.items[existingIdx].payload, payload);
    } else {
      acpState.items.push({ kind: "tool", toolCallId, payload, seq: ev.seq });
    }
  } else if (kind === "plan") {
    const existingIdx = acpState.items.findIndex((i) => i.kind === "plan");
    if (existingIdx >= 0) {
      acpState.items[existingIdx].payload = payload;
    } else {
      acpState.items.push({ kind: "plan", payload });
    }
  } else if (kind === "available_commands_update") {
    if (Array.isArray(payload.availableCommands)) {
      acpState.slashCommands = payload.availableCommands;
    }
  } else if (kind === "current_mode_update") {
    if (acpState.snapshot && payload.currentModeId) {
      acpState.snapshot.current_mode = payload.currentModeId;
      syncAcpHeaderControls();
    }
  } else if (kind === "config_option_update") {
    if (acpState.snapshot && Array.isArray(payload.configOptions)) {
      acpState.snapshot.config_options = payload.configOptions;
      const th = payload.configOptions.find((o) => o && o.id === "thought_level");
      if (th && th.currentValue) acpState.snapshot.current_thought_level = th.currentValue;
      syncAcpHeaderControls();
    }
  } else if (kind === "usage_update") {
    if (acpState.snapshot) {
      const u = acpState.snapshot.token_usage || {};
      if (payload.inputTokens !== undefined) u.input_tokens = payload.inputTokens;
      if (payload.outputTokens !== undefined) u.output_tokens = payload.outputTokens;
      if (payload.totalTokens !== undefined) u.total_tokens = payload.totalTokens;
      else if (payload.used !== undefined) u.total_tokens = payload.used;
      if (payload.size !== undefined) u.context_limit = payload.size;
      else if (payload.contextLimit !== undefined) u.context_limit = payload.contextLimit;
      acpState.snapshot.token_usage = u;
      syncAcpHeaderControls();
    }
  } else if (kind === "permission_requested") {
    if (payload.id && !acpState.pendingPermissions.some((p) => p.id === payload.id)) {
      acpState.pendingPermissions.push(payload);
    }
    renderPermissionDock();
    syncAcpHeaderControls();
  } else if (kind === "permission_resolved") {
    acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== payload.id);
    renderPermissionDock();
    syncAcpHeaderControls();
  } else if (kind === "turn_end" || kind === "turn_completed") {
    acpState.promptInFlight = false;
    if (acpState.snapshot) acpState.snapshot.status = "idle";
    const reason = payload.stopReason ? String(payload.stopReason).replace(/_/g, " ") : "done";
    acpState.items.push({ kind: "note", text: `Turn completed (${reason})`, isError: false });
    syncAcpHeaderControls();
  } else if (kind === "session_exited" || kind === "closed") {
    acpState.promptInFlight = false;
    const isClean = payload.clean === true;
    if (acpState.snapshot) acpState.snapshot.status = isClean ? "exited" : "errored";
    const reason = payload.reason || (payload.exitCode !== undefined ? `exit ${payload.exitCode}` : isClean ? "clean exit" : "exited");
    acpState.items.push({ kind: "note", text: `Session ended (${reason})`, isError: !isClean });
    closeEventStream();
    syncAcpHeaderControls();
  } else if (kind === "error") {
    acpState.promptInFlight = false;
    if (acpState.snapshot) acpState.snapshot.status = "errored";
    acpState.items.push({ kind: "note", text: payload.message || "ACP error", isError: true });
    syncAcpHeaderControls();
  } else if (kind === "config_updated") {
    if (acpState.snapshot && payload.field && payload.value) {
      if (payload.field === "model") acpState.snapshot.current_model = payload.value;
      if (payload.field === "mode") acpState.snapshot.current_mode = payload.value;
      if (payload.field === "thought_level") acpState.snapshot.current_thought_level = payload.value;
      syncAcpHeaderControls();
    }
  }

  if (acpState.items.length > MAX_TIMELINE_ITEMS) {
    acpState.items.splice(0, acpState.items.length - MAX_TIMELINE_ITEMS);
  }

  if (renderImmediately) {
    scheduleAcpTimelineRender();
  }
}

export function renderPermissionDock() {
  const dock = getEl("acp-perm-dock");
  if (!dock) return;
  clearEl(dock);
  const perms = acpState.pendingPermissions;
  if (!perms || perms.length === 0) {
    dock.classList.remove("open");
    return;
  }
  dock.classList.add("open");
  const current = perms[0];
  const title = document.createElement("div");
  title.className = "acp-perm-title";
  title.textContent = `✋ Permission required: ${current.title || "Tool execution"}`;
  dock.appendChild(title);

  const tc = current.tool_call;
  if (tc && typeof tc === "object") {
    const detailLines = [];
    if (tc.kind) detailLines.push(`Kind: ${tc.kind}`);
    if (Array.isArray(tc.locations) && tc.locations.length > 0) {
      const locs = tc.locations.map((l) => (l && l.path) || "").filter(Boolean).join(", ");
      if (locs) detailLines.push(`Path: ${locs}`);
    }
    if (tc.rawInput !== undefined && tc.rawInput !== null) {
      const raw = typeof tc.rawInput === "string" ? tc.rawInput : JSON.stringify(tc.rawInput);
      if (raw && raw !== "{}") detailLines.push(raw.slice(0, 400));
    }
    if (detailLines.length > 0) {
      const pre = document.createElement("pre");
      pre.className = "acp-code-pre";
      pre.textContent = detailLines.join("\n");
      dock.appendChild(pre);
    }
  }

  const actions = document.createElement("div");
  actions.className = "acp-perm-actions";
  for (const opt of current.options || []) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.disabled = acpState.permSubmitting;
    const isDeny = opt.kind === "reject_once" || opt.kind === "reject_always";
    const isAllow = opt.kind === "allow_once" || opt.kind === "allow_always";
    btn.className = `acp-perm-btn ${isAllow ? "allow" : isDeny ? "deny" : ""}`.trim();
    btn.textContent = opt.name || opt.option_id;
    btn.addEventListener("click", () => replyAcpPermission(current.id, { outcome: "selected", option_id: opt.option_id }));
    actions.appendChild(btn);
  }
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.disabled = acpState.permSubmitting;
  cancelBtn.className = "acp-perm-btn deny";
  cancelBtn.textContent = "Cancel";
  cancelBtn.addEventListener("click", () => replyAcpPermission(current.id, { outcome: "cancelled" }));
  actions.appendChild(cancelBtn);
  dock.appendChild(actions);
}

async function replyAcpPermission(permissionId, reply) {
  const sid = acpState.sessionId;
  if (!sid || acpState.permSubmitting) return;
  acpState.permSubmitting = true;
  renderPermissionDock();
  try {
    await api(`/api/v1/sessions/${sid}/acp/permissions/${permissionId}`, {
      method: "POST",
      body: JSON.stringify(reply),
    });
    acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== permissionId);
  } catch (err) {
    acpState.items.push({ kind: "note", text: `Permission reply failed: ${err.message}`, isError: true });
    renderTimelineItems();
  } finally {
    acpState.permSubmitting = false;
    renderPermissionDock();
    syncAcpHeaderControls();
  }
}

function closeEventStream() {
  if (acpState.reconnectTimer) {
    clearTimeout(acpState.reconnectTimer);
    acpState.reconnectTimer = null;
  }
  if (acpState.eventSource) {
    acpState.eventSource.close();
    acpState.eventSource = null;
  }
}

function connectEventStream(sessionId) {
  closeEventStream();
  const after = acpState.lastSeq > 0 ? `?after_seq=${acpState.lastSeq}` : "";
  const es = new EventSource(`/api/v1/sessions/${sessionId}/acp/events${after}`);
  acpState.eventSource = es;

  es.onopen = () => {
    acpState.reconnectDelay = 500;
  };
  es.onmessage = (msg) => {
    if (acpState.sessionId !== sessionId) return;
    let ev;
    try {
      ev = JSON.parse(msg.data);
    } catch (_) {
      return;
    }
    if (ev && ev.kind === "resync_required") {
      closeEventStream();
      loadAcpSnapshot(sessionId).then(() => {
        if (acpState.sessionId === sessionId) connectEventStream(sessionId);
      });
      return;
    }
    if (ev && typeof ev.seq === "number" && ev.seq <= acpState.lastSeq) return;
    ingestEvent(ev, true);
  };
  es.onerror = () => {
    if (acpState.sessionId !== sessionId) return;
    closeEventStream();
    const stillExists = (store.appState.sessions || []).some((s) => s.id === sessionId);
    if (!stillExists) return;
    acpState.reconnectTimer = setTimeout(() => {
      if (acpState.sessionId === sessionId) connectEventStream(sessionId);
    }, acpState.reconnectDelay);
    acpState.reconnectDelay = Math.min(acpState.reconnectDelay * 2, 10000);
  };
}

export async function loadAcpSnapshot(sessionId) {
  if (!sessionId) return;
  try {
    const snap = await api(`/api/v1/sessions/${sessionId}/acp/snapshot`);
    if (acpState.sessionId !== sessionId) return;
    acpState.snapshot = snap;
    acpState.items = [];
    acpState.lastSeq = 0;
    acpState.pendingPermissions = Array.isArray(snap.pending_permissions) ? snap.pending_permissions.slice() : [];
    acpState.slashCommands = Array.isArray(snap.available_commands) ? snap.available_commands.slice() : [];
    acpState.promptInFlight = snap.status === "working" || snap.status === "needs_input";
    for (const ev of snap.recent_events || []) {
      ingestEvent(ev, false);
    }
    if (typeof snap.last_seq === "number" && snap.last_seq > acpState.lastSeq) {
      acpState.lastSeq = snap.last_seq;
    }
    renderTimelineItems();
    renderPermissionDock();
    syncAcpHeaderControls();
  } catch (err) {
    acpState.items = [{ kind: "note", text: `Unable to load ACP session: ${err.message}`, isError: true }];
    renderTimelineItems();
  }
}

export function onAcpSessionChanged(sess, force = false) {
  const pane = getEl("pane-terminal");
  if (!sess || sess.kind !== "acp") {
    if (pane) pane.classList.remove("pane-mode-acp");
    deactivateAcpSession();
    return;
  }
  if (pane) pane.classList.add("pane-mode-acp");
  if (!force && acpState.sessionId === sess.id && acpState.eventSource) {
    syncAcpHeaderControls();
    return;
  }
  closeEventStream();
  if (acpState.sessionId !== sess.id) {
    acpState.cardOpenState.clear();
  }
  acpState.sessionId = sess.id;
  acpState.items = [];
  acpState.pendingPermissions = [];
  acpState.slashCommands = [];
  acpState.lastSeq = 0;
  acpState.snapshot = null;
  renderEmptyTimeline(sess);
  renderPermissionDock();
  syncAcpHeaderControls();
  loadAcpSnapshot(sess.id).then(() => {
    if (acpState.sessionId === sess.id) connectEventStream(sess.id);
  });
}

export function deactivateAcpSession() {
  closeEventStream();
  acpState.sessionId = null;
  acpState.snapshot = null;
  acpState.pendingPermissions = [];
  syncAcpHeaderControls();
  renderPermissionDock();
}

export function handleGlobalAcpPermissionEvent(ev) {
  if (!ev || !ev.session_id) return;
  if (acpState.sessionId === ev.session_id) {
    loadAcpSnapshot(ev.session_id);
  }
}

export async function sendAcpPrompt() {
  const sid = acpState.sessionId;
  const input = getEl("acp-composer-input");
  if (!sid || !input) return;
  const text = input.value.trim();
  if (!text) return;
  hideSlashPopup();
  input.value = "";
  autoSizeComposer(input);
  acpState.promptInFlight = true;
  syncAcpHeaderControls();
  try {
    await api(`/api/v1/sessions/${sid}/acp/prompt`, {
      method: "POST",
      body: JSON.stringify({ text }),
    });
  } catch (err) {
    acpState.promptInFlight = false;
    acpState.items.push({ kind: "note", text: `Prompt failed: ${err.message}`, isError: true });
    renderTimelineItems();
    syncAcpHeaderControls();
  }
}

export async function cancelAcpPrompt() {
  const sid = acpState.sessionId;
  if (!sid) return;
  try {
    await api(`/api/v1/sessions/${sid}/acp/cancel`, { method: "POST" });
  } catch (_) {}
}

export async function applyAcpConfig(patch) {
  const sid = acpState.sessionId;
  if (!sid) return;
  try {
    const snap = await api(`/api/v1/sessions/${sid}/acp/config`, {
      method: "POST",
      body: JSON.stringify(patch),
    });
    if (acpState.sessionId === sid && snap) {
      acpState.snapshot = snap;
      syncAcpHeaderControls();
    }
  } catch (err) {
    acpState.items.push({ kind: "note", text: `Config update failed: ${err.message}`, isError: true });
    renderTimelineItems();
    syncAcpHeaderControls();
  }
}

export function onAcpConfigSelectChange(field, value) {
  if (!value) return;
  if (field === "model") applyAcpConfig({ model_id: value });
  else if (field === "mode") applyAcpConfig({ mode_id: value });
  else if (field === "thought_level") applyAcpConfig({ config_id: "thought_level", value });
}

export function openAcpMobileConfigSheet() {
  const snap = acpState.snapshot;
  if (!snap || !isMobileViewport()) return;
  const backdrop = getEl("mob-sheet-backdrop");
  const titleEl = getEl("mob-sheet-title");
  const bodyEl = getEl("mob-sheet-body");
  const actionEl = getEl("mob-sheet-hdr-action");
  if (!backdrop || !titleEl || !bodyEl) return;
  titleEl.textContent = "Agent Configuration";
  if (actionEl) clearEl(actionEl);
  clearEl(bodyEl);

  const addSection = (label, items, current, onPick) => {
    if (!Array.isArray(items) || items.length === 0) return;
    const h = document.createElement("div");
    h.className = "mob-sheet-section";
    h.textContent = label;
    bodyEl.appendChild(h);
    for (const item of items) {
      const val = optionIdOf(item);
      if (!val) continue;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `mob-sheet-row${val === current ? " active" : ""}`;
      btn.textContent = optionLabelOf(item);
      btn.addEventListener("click", () => {
        onPick(val);
        backdrop.classList.remove("open");
      });
      bodyEl.appendChild(btn);
    }
  };

  addSection("Model", snap.available_models, snap.current_model, (v) => applyAcpConfig({ model_id: v }));
  addSection("Mode", snap.available_modes, snap.current_mode, (v) => applyAcpConfig({ mode_id: v }));
  const th = getThoughtConfigOption();
  if (th) {
    addSection("Thought Level", th.options, snap.current_thought_level || th.currentValue, (v) =>
      applyAcpConfig({ config_id: "thought_level", value: v })
    );
  }
  backdrop.classList.add("open");
}

function autoSizeComposer(input) {
  if (!input) return;
  input.style.height = "auto";
  input.style.height = `${Math.min(150, Math.max(38, input.scrollHeight))}px`;
}

function filteredSlashCommands(query) {
  const q = query.toLowerCase();
  return (acpState.slashCommands || []).filter((cmd) => {
    const name = String((cmd && cmd.name) || "").toLowerCase();
    return name && name.startsWith(q);
  });
}

function hideSlashPopup() {
  const popup = getEl("acp-slash-popup");
  if (popup) popup.classList.remove("open");
}

function updateSlashPopup() {
  const input = getEl("acp-composer-input");
  const popup = getEl("acp-slash-popup");
  if (!input || !popup) return;
  const val = input.value;
  if (!val.startsWith("/") || val.includes(" ") || val.includes("\n")) {
    hideSlashPopup();
    return;
  }
  const matches = filteredSlashCommands(val.slice(1));
  if (matches.length === 0) {
    hideSlashPopup();
    return;
  }
  if (acpState.slashSelectedIdx >= matches.length) acpState.slashSelectedIdx = 0;
  clearEl(popup);
  matches.forEach((cmd, idx) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `acp-slash-item${idx === acpState.slashSelectedIdx ? " active" : ""}`;
    const name = document.createElement("span");
    name.className = "acp-slash-name";
    name.textContent = `/${cmd.name}`;
    const desc = document.createElement("span");
    desc.className = "acp-slash-desc";
    desc.textContent = cmd.description || "";
    btn.appendChild(name);
    btn.appendChild(desc);
    btn.addEventListener("click", () => {
      input.value = `/${cmd.name} `;
      hideSlashPopup();
      input.focus();
      autoSizeComposer(input);
    });
    popup.appendChild(btn);
  });
  popup.classList.add("open");
}

export function insertPathIntoAcpComposer(relPath) {
  const input = getEl("acp-composer-input");
  if (!input || !relPath) return false;
  const token = `@${relPath} `;
  const start = input.selectionStart ?? input.value.length;
  const end = input.selectionEnd ?? input.value.length;
  input.value = input.value.slice(0, start) + token + input.value.slice(end);
  input.focus();
  input.setSelectionRange(start + token.length, start + token.length);
  autoSizeComposer(input);
  return true;
}

export function initAcpComposerBindings() {
  const input = getEl("acp-composer-input");
  if (!input || input.dataset.acpBound === "1") return;
  input.dataset.acpBound = "1";
  input.addEventListener("input", () => {
    autoSizeComposer(input);
    updateSlashPopup();
  });
  input.addEventListener("keydown", (ev) => {
    const popup = getEl("acp-slash-popup");
    const popupOpen = popup && popup.classList.contains("open");
    if (popupOpen) {
      const matches = filteredSlashCommands(input.value.slice(1));
      if (ev.key === "ArrowDown") {
        ev.preventDefault();
        acpState.slashSelectedIdx = (acpState.slashSelectedIdx + 1) % Math.max(1, matches.length);
        updateSlashPopup();
        return;
      }
      if (ev.key === "ArrowUp") {
        ev.preventDefault();
        acpState.slashSelectedIdx = (acpState.slashSelectedIdx - 1 + Math.max(1, matches.length)) % Math.max(1, matches.length);
        updateSlashPopup();
        return;
      }
      if (ev.key === "Escape") {
        ev.preventDefault();
        hideSlashPopup();
        return;
      }
      if ((ev.key === "Tab" || ev.key === "Enter") && matches[acpState.slashSelectedIdx]) {
        ev.preventDefault();
        input.value = `/${matches[acpState.slashSelectedIdx].name} `;
        hideSlashPopup();
        autoSizeComposer(input);
        return;
      }
    }
    if (ev.key === "Enter" && !ev.shiftKey) {
      ev.preventDefault();
      sendAcpPrompt();
    }
  });
}

export async function openAcpTranscriptModal(sessionId, title, opts) {
  const modal = getEl("acp-transcript-modal");
  const titleEl = getEl("acp-transcript-title");
  const loadMoreBtn = getEl("acp-transcript-load-more");
  const resumeBtn = getEl("acp-transcript-resume");
  if (!modal) return;
  acpState.transcriptModalSessionId = sessionId;
  acpState.transcriptEntries = [];
  acpState.transcriptNextBeforeSeq = null;
  if (titleEl) titleEl.textContent = `📖 ${title || "ACP Transcript"}`;
  if (resumeBtn) {
    resumeBtn.style.display = opts && opts.onResume ? "" : "none";
    resumeBtn.onclick = opts && opts.onResume ? () => {
      modal.classList.remove("open");
      opts.onResume();
    } : null;
  }
  if (loadMoreBtn) loadMoreBtn.style.display = "none";
  modal.classList.add("open");
  await fetchTranscriptPage(sessionId, null);
}

export async function loadEarlierAcpTranscript() {
  if (!acpState.transcriptModalSessionId || !acpState.transcriptNextBeforeSeq) return;
  await fetchTranscriptPage(acpState.transcriptModalSessionId, acpState.transcriptNextBeforeSeq);
}

async function fetchTranscriptPage(sessionId, beforeSeq) {
  const body = getEl("acp-transcript-body");
  const loadMoreBtn = getEl("acp-transcript-load-more");
  if (!body) return;
  if (beforeSeq === null) {
    clearEl(body);
    body.appendChild(renderSystemNote("Loading transcript…", false));
  }
  try {
    const qs = beforeSeq !== null ? `?before_seq=${beforeSeq}&limit=100` : "?limit=100";
    const page = await api(`/api/v1/sessions/${sessionId}/acp/transcript${qs}`);
    if (acpState.transcriptModalSessionId !== sessionId) return;
    const incoming = Array.isArray(page.entries) ? page.entries : [];
    acpState.transcriptEntries = beforeSeq === null
      ? incoming
      : incoming.concat(acpState.transcriptEntries);
    acpState.transcriptNextBeforeSeq = page.has_more ? page.next_before_seq : null;
    if (loadMoreBtn) loadMoreBtn.style.display = page.has_more ? "" : "none";
    renderTranscriptBody();
  } catch (err) {
    clearEl(body);
    body.appendChild(renderSystemNote(`Failed to load transcript: ${err.message}`, true));
  }
}

function renderTranscriptBody() {
  const body = getEl("acp-transcript-body");
  if (!body) return;
  clearEl(body);
  if (acpState.transcriptEntries.length === 0) {
    body.appendChild(renderSystemNote("No transcript entries recorded for this session.", false));
    return;
  }
  const merged = [];
  const toolIdxById = new Map();
  for (const entry of acpState.transcriptEntries) {
    const kind = entry.kind || "";
    const p = entry.payload || {};
    if (kind === "tool_call" || kind === "tool_call_update") {
      const toolId = p.toolCallId || p.id || null;
      if (toolId && toolIdxById.has(toolId)) {
        const idx = toolIdxById.get(toolId);
        merged[idx].payload = mergeToolPayload(merged[idx].payload, p);
      } else {
        if (toolId) toolIdxById.set(toolId, merged.length);
        merged.push({ kind: "tool_call", payload: p });
      }
      continue;
    }
    merged.push({ kind, payload: p });
  }
  for (const entry of merged) {
    const kind = entry.kind || "";
    const p = entry.payload || {};
    if (kind === "user_message" || kind === "user_message_chunk") {
      body.appendChild(renderMessageBubble("user", extractChunkText(p)));
    } else if (kind === "agent_message_chunk") {
      body.appendChild(renderMessageBubble("agent", extractChunkText(p)));
    } else if (kind === "agent_thought_chunk") {
      body.appendChild(renderThoughtCard(extractChunkText(p)));
    } else if (kind === "tool_call") {
      body.appendChild(renderToolCard(p, handleOpenToolFile));
    } else if (kind === "plan") {
      body.appendChild(renderPlanCard(p));
    } else if (kind === "turn_end" || kind === "turn_completed") {
      body.appendChild(renderSystemNote(`Turn completed (${p.stopReason || "done"})`, false));
    } else if (kind === "session_exited" || kind === "closed") {
      const isClean = p.clean === true;
      const reason = p.reason || (p.exitCode !== undefined ? `exit ${p.exitCode}` : isClean ? "clean exit" : "exited");
      body.appendChild(renderSystemNote(`Session ended (${reason})`, !isClean));
    } else if (kind === "error") {
      body.appendChild(renderSystemNote(p.message || "Error", true));
    }
  }
}

export function exportAcpTranscriptMarkdown() {
  const titleEl = getEl("acp-transcript-title");
  const title = titleEl ? titleEl.textContent.replace(/^📖\s*/, "") : "ACP Session Transcript";
  const md = transcriptEntriesToMarkdown(title, acpState.transcriptEntries);
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(md).catch(() => {});
  }
  const btn = getEl("acp-transcript-export");
  if (btn) {
    const orig = btn.textContent;
    btn.textContent = "✓ Copied";
    setTimeout(() => { btn.textContent = orig; }, 1400);
  }
}

export function closeAcpTranscriptModal() {
  const modal = getEl("acp-transcript-modal");
  if (modal) modal.classList.remove("open");
  acpState.transcriptModalSessionId = null;
}
