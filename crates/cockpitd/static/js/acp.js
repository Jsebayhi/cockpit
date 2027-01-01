import { store, isMobileViewport } from "./state.js";
import {
  ACP_LIFECYCLE_TIMEOUT_MS,
  api,
  getActiveSession,
  setClientSession,
  switchToSession,
} from "./api.js";
import { flushUnsavedEditorChanges } from "./split-markdown.js";
import { openForkSessionModal, openSessionWizard } from "./modals.js";
import {
  initAcpMobileKeybar,
  recordPromptHistory,
  resetPromptHistoryCursor,
} from "./acp-keybar.js";
import {
  clearSessionQueue,
  consumeInterruptPending,
  dequeueNextPrompt,
  enqueuePrompt,
  pauseQueue,
  removeQueuedPrompt,
  renderQueueTray,
  setInterruptPending,
  unshiftQueuedPrompt,
} from "./acp-queue.js";
import {
  mergeSlashCommands,
  openSlashSheet,
  openUniversalResumeSheet,
  renderMentionPopup,
  renderSlashPopup,
} from "./acp-commands.js";
import { ensureWorkspaceFileIndex, fuzzyScoreFile } from "./files.js";
import {
  createToolBurstStrip,
  createTurnBlock,
  el,
  extractChunkText,
  extractToolPath,
  formatTokenMeter,
  mergeToolPayload,
  renderEphemeralPlanStrip,
  renderMessageBubble,
  renderPlanCard,
  renderSystemNote,
  renderThoughtCard,
  renderToolCard,
  transcriptEntriesToMarkdown,
} from "./acp-render.js";

const MAX_TIMELINE_ITEMS = 512;
const MAX_CACHED_ACP_SESSIONS = 12;
const MAX_PROMPT_IMAGES = 4;
const MAX_MENTION_RESULTS = 25;
const ALLOWED_IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/webp"]);

const acpSessionCache = new Map();

const acpState = {
  sessionId: null,
  eventSource: null,
  snapshotAbortCtrl: null,
  snapshotSeq: 0,
  loadingSnapshot: false,
  reconnectTimer: null,
  reconnectDelay: 500,
  lastSeq: 0,
  snapshot: null,
  items: [],
  attachments: [],
  cardOpenState: new Map(),
  renderRafId: null,
  permSubmitting: false,
  pendingPermissions: [],
  slashCommands: [],
  slashSelectedIdx: 0,
  popupMode: null,
  mentionMatches: [],
  mentionRange: null,
  mentionRequestSeq: 0,
  promptInFlight: false,
  latestPlan: null,
  ringStartSeq: null,
  earlierLoading: false,
  hasMoreEarlier: false,
  transcriptModalSessionId: null,
  transcriptEntries: [],
  transcriptNextBeforeSeq: null,
};

function getEl(id) {
  return document.getElementById(id);
}

function activeAcpSession() {
  const sess = getActiveSession();
  return sess && sess.kind === "acp" ? sess : null;
}

function abortPendingSnapshot() {
  if (acpState.snapshotAbortCtrl) {
    acpState.snapshotAbortCtrl.abort();
    acpState.snapshotAbortCtrl = null;
  }
  acpState.loadingSnapshot = false;
}

function cancelPendingTimelineRender() {
  if (
    acpState.renderRafId !== null
    && typeof window !== "undefined"
    && typeof window.cancelAnimationFrame === "function"
  ) {
    window.cancelAnimationFrame(acpState.renderRafId);
    acpState.renderRafId = null;
  }
}

function saveCurrentAcpCache() {
  if (!acpState.sessionId || acpState.snapshot === null) return;
  const entry = {
    snapshot: acpState.snapshot,
    items: acpState.items.slice(),
    lastSeq: acpState.lastSeq,
    latestPlan: acpState.latestPlan,
    ringStartSeq: acpState.ringStartSeq,
    hasMoreEarlier: acpState.hasMoreEarlier,
    pendingPermissions: acpState.pendingPermissions.slice(),
    slashCommands: acpState.slashCommands.slice(),
    promptInFlight: acpState.promptInFlight,
    cardOpenState: new Map(acpState.cardOpenState),
  };
  acpSessionCache.delete(acpState.sessionId);
  acpSessionCache.set(acpState.sessionId, entry);
  while (acpSessionCache.size > MAX_CACHED_ACP_SESSIONS) {
    const oldestKey = acpSessionCache.keys().next().value;
    if (oldestKey === undefined) break;
    acpSessionCache.delete(oldestKey);
  }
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

function isAcpTurnActive() {
  return Boolean(
    acpState.promptInFlight ||
    (acpState.snapshot && (acpState.snapshot.status === "working" || acpState.snapshot.status === "needs_input"))
  );
}

function collectTouchedFiles() {
  const seen = new Set();
  const files = [];
  for (const item of acpState.items) {
    if (item.kind !== "tool") continue;
    const p = extractToolPath(item.payload);
    if (p && !seen.has(p)) {
      seen.add(p);
      files.push(p);
    }
  }
  return files;
}

function syncQueueTray() {
  const tray = getEl("acp-queue-tray");
  if (!tray) return;
  renderQueueTray(tray, acpState.sessionId, {
    onChange: () => syncQueueTray(),
    onResume: () => {
      const sid = acpState.sessionId;
      if (!sid || isAcpTurnActive() || acpState.pendingPermissions.length > 0) return;
      const next = dequeueNextPrompt(sid);
      if (!next) return;
      syncQueueTray();
      Promise.resolve().then(async () => {
        if (acpState.sessionId !== sid) return;
        const ok = await dispatchPromptPayload(sid, next.text, next.attachments);
        if (!ok) {
          unshiftQueuedPrompt(sid, next.text, next.attachments);
          syncQueueTray();
        }
      });
    },
    onEdit: (item) => {
      const input = getEl("acp-composer-input");
      const sid = acpState.sessionId;
      if (!input || !sid) return;
      removeQueuedPrompt(sid, item.id);
      const draft = input.value;
      const draftAtts = acpState.attachments.slice();
      if (draft.trim() || draftAtts.length > 0) {
        enqueuePrompt(sid, draft, draftAtts);
      }
      input.value = item.text || "";
      autoSizeComposer(input);
      input.focus();
      acpState.attachments = Array.isArray(item.attachments) ? item.attachments.slice() : [];
      renderAttachTray();
      syncQueueTray();
    },
  });
}

function openMobileInfoSheet(title, buildBody) {
  const backdrop = getEl("mob-sheet-backdrop");
  const titleEl = getEl("mob-sheet-title");
  const bodyEl = getEl("mob-sheet-body");
  const actionEl = getEl("mob-sheet-hdr-action");
  if (!backdrop || !titleEl || !bodyEl) return;
  titleEl.textContent = title;
  if (actionEl) clearEl(actionEl);
  clearEl(bodyEl);
  buildBody(bodyEl, () => backdrop.classList.remove("open"));
  backdrop.classList.add("open");
}

function syncMobileHud() {
  const hud = getEl("acp-mob-hud");
  if (!hud) return;
  clearEl(hud);
  const snap = acpState.snapshot;
  if (!snap) return;

  const statusText = snap.status || "idle";
  const statusPill = el("button", `acp-hud-pill status-${statusText}`, statusText.replace(/_/g, " "));
  statusPill.type = "button";
  statusPill.addEventListener("click", () => openAcpMobileConfigSheet());
  hud.appendChild(statusPill);

  const files = collectTouchedFiles();
  const filesPill = el("button", "acp-hud-pill", `${files.length} file${files.length === 1 ? "" : "s"}`);
  filesPill.type = "button";
  filesPill.addEventListener("click", () => {
    openMobileInfoSheet("Touched Files", (body, close) => {
      if (files.length === 0) {
        body.appendChild(el("div", "mob-sheet-section", "No files touched yet."));
        return;
      }
      for (const f of files) {
        const row = el("button", "mob-sheet-row", f);
        row.type = "button";
        row.addEventListener("click", () => {
          close();
          handleOpenToolFile(f);
        });
        body.appendChild(row);
      }
    });
  });
  hud.appendChild(filesPill);

  const meter = formatTokenMeter(snap.token_usage);
  if (meter) {
    const tokPill = el("button", `acp-hud-pill${meter.level ? ` ${meter.level}` : ""}`, meter.label);
    tokPill.type = "button";
    tokPill.addEventListener("click", () => openAcpMobileConfigSheet());
    hud.appendChild(tokPill);
  }

  const planEntries = acpState.latestPlan && Array.isArray(acpState.latestPlan.entries)
    ? acpState.latestPlan.entries
    : [];
  if (planEntries.length > 0) {
    const doneCount = planEntries.filter((e) => e && e.status === "completed").length;
    const planPill = el("button", "acp-hud-pill plan", `Plan ${doneCount}/${planEntries.length}`);
    planPill.type = "button";
    planPill.addEventListener("click", () => {
      openMobileInfoSheet("Agent Plan", (body) => {
        body.appendChild(renderPlanCard(acpState.latestPlan));
      });
    });
    hud.appendChild(planPill);
  }
}

export function getAcpStateSnapshot() {
  const snap = acpState.snapshot;
  return {
    sessionId: acpState.sessionId,
    supportsForkSession: Boolean(snap && snap.supports_fork_session),
    snapshot: snap,
  };
}

function renderSubagentsBar() {
  const bar = getEl("acp-subagents-bar");
  if (!bar) return;
  clearEl(bar);
  const sid = acpState.sessionId;
  if (!sid) {
    bar.hidden = true;
    return;
  }
  const sessions = Array.isArray(store.appState && store.appState.sessions) ? store.appState.sessions : [];
  const active = sessions.find((s) => s.id === sid) || null;
  const parent = active && active.parent_session_id
    ? sessions.find((s) => s.id === active.parent_session_id) || null
    : null;
  const children = sessions.filter((s) => s.parent_session_id === sid);
  if (!parent && children.length === 0) {
    bar.hidden = true;
    return;
  }
  bar.hidden = false;
  if (parent) {
    const btn = el("button", "acp-subagent-pill parent", `← Parent: ${parent.name}`);
    btn.type = "button";
    btn.addEventListener("click", async () => {
      const fromSid = acpState.sessionId;
      await flushUnsavedEditorChanges();
      if (acpState.sessionId !== fromSid) return;
      await switchToSession(parent.id);
    });
    bar.appendChild(btn);
  }
  for (const child of children) {
    const status = child.agent_status || (child.alive ? "running" : "stopped");
    const btn = el("button", `acp-subagent-pill status-${status}`, `🤖 ${child.name} · ${String(status).replace(/_/g, " ")}`);
    btn.type = "button";
    btn.addEventListener("click", async () => {
      const fromSid = acpState.sessionId;
      await flushUnsavedEditorChanges();
      if (acpState.sessionId !== fromSid) return;
      await switchToSession(child.id);
    });
    bar.appendChild(btn);
  }
}

export function syncAcpHeaderControls() {
  const snap = acpState.snapshot;
  const modelSel = getEl("acp-model-select");
  const modeSel = getEl("acp-mode-select");
  const thoughtSel = getEl("acp-thought-select");
  const tokenPill = getEl("acp-token-pill");
  const autoApprovePill = getEl("acp-auto-approve-pill");
  const forkBtn = getEl("btn-fork-session");
  const mobCfgBtn = getEl("acp-mob-config-btn");
  const mobTokPill = getEl("acp-mob-token-pill");
  const stopBtn = getEl("acp-stop-btn");
  const interruptBtn = getEl("acp-interrupt-btn");
  const sendBtn = getEl("acp-send-btn");

  if (!snap) {
    if (modelSel) modelSel.style.display = "none";
    if (modeSel) modeSel.style.display = "none";
    if (thoughtSel) thoughtSel.style.display = "none";
    if (tokenPill) tokenPill.style.display = "none";
    if (autoApprovePill) autoApprovePill.style.display = "none";
    if (forkBtn) forkBtn.style.display = "none";
    if (mobTokPill) mobTokPill.style.display = "none";
    if (mobCfgBtn) mobCfgBtn.textContent = "Model · Mode ▾";
    if (stopBtn) stopBtn.classList.remove("visible");
    if (interruptBtn) interruptBtn.classList.remove("visible");
    if (sendBtn) {
      sendBtn.textContent = "Send";
      sendBtn.title = "Send prompt";
    }
    syncQueueTray();
    syncMobileHud();
    renderSubagentsBar();
    return;
  }

  populateSelect(modelSel, snap.available_models, snap.current_model, "Model");
  populateSelect(modeSel, snap.available_modes, snap.current_mode, "Mode");
  if (forkBtn) {
    forkBtn.style.display = snap.supports_fork_session ? "" : "none";
  }
  if (autoApprovePill) {
    const tools = Array.isArray(snap.auto_approve_tools) ? snap.auto_approve_tools : [];
    if (tools.length > 0) {
      autoApprovePill.style.display = "inline-flex";
      autoApprovePill.textContent = `✓ Auto: ${tools.join(", ")}`;
    } else {
      autoApprovePill.style.display = "none";
    }
  }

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

  const working = isAcpTurnActive();
  if (stopBtn) stopBtn.classList.toggle("visible", working);
  if (interruptBtn) interruptBtn.classList.toggle("visible", working);
  if (sendBtn) {
    sendBtn.textContent = working ? "Queue" : "Send";
    sendBtn.title = working ? "Queue prompt for after this turn" : "Send prompt";
  }
  syncQueueTray();
  syncMobileHud();
  renderSubagentsBar();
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

function renderLoadingTimeline(sess) {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  clearEl(tl);
  const box = document.createElement("div");
  box.className = "acp-empty-state acp-loading-state";
  const spinner = document.createElement("div");
  spinner.className = "acp-loading-spinner";
  const title = document.createElement("strong");
  title.textContent = `✦ ${sess ? sess.name : "ACP Session"}`;
  const sub = document.createElement("div");
  sub.textContent = "Loading conversation history…";
  box.appendChild(spinner);
  box.appendChild(title);
  box.appendChild(sub);
  tl.appendChild(box);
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

function syncPlanStrip() {
  const strip = getEl("acp-plan-strip");
  if (!strip) return;
  clearEl(strip);
  const node = acpState.latestPlan ? renderEphemeralPlanStrip(acpState.latestPlan) : null;
  if (!node) {
    strip.hidden = true;
    return;
  }
  strip.hidden = false;
  strip.appendChild(node);
}

function syncEarlierBanner() {
  const banner = getEl("acp-earlier-banner");
  if (!banner) return;
  const show = Boolean(
    acpState.sessionId && (acpState.hasMoreEarlier || (acpState.ringStartSeq !== null && acpState.ringStartSeq > 1))
  );
  banner.hidden = !show;
  banner.disabled = acpState.earlierLoading;
  banner.textContent = acpState.earlierLoading ? "Loading earlier turns…" : "↑ Load earlier turns";
}

function updateJumpLiveVisibility() {
  const tl = getEl("acp-timeline");
  const btn = getEl("acp-jump-live-btn");
  if (!tl || !btn) return;
  const dist = tl.scrollHeight - tl.scrollTop - tl.clientHeight;
  btn.hidden = dist < 140;
}

export function jumpAcpToLive() {
  scrollTimelineToBottom();
  updateJumpLiveVisibility();
}

export function jumpAcpTurn(delta) {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  const turns = Array.from(tl.querySelectorAll(".acp-turn-block"));
  if (turns.length === 0) return;
  const scrollTop = tl.scrollTop;
  let currentIdx = 0;
  for (let i = 0; i < turns.length; i += 1) {
    if (turns[i].offsetTop <= scrollTop + 24) currentIdx = i;
  }
  const targetIdx = Math.max(0, Math.min(turns.length - 1, currentIdx + delta));
  turns[targetIdx].scrollIntoView({ behavior: "smooth", block: "start" });
}

function groupItemsIntoTurns(items) {
  const turns = [];
  let current = null;
  let nextTurnNum = 1;
  for (const item of items) {
    if (item.kind === "user") {
      current = { index: nextTurnNum, label: `#${nextTurnNum}`, status: "", items: [item] };
      nextTurnNum += 1;
      turns.push(current);
      continue;
    }
    if (!current) {
      current = { index: 0, label: "#0 · Session Activity", status: "", items: [] };
      turns.push(current);
    }
    current.items.push(item);
    if (item.kind === "note" && item.turnStatus) {
      current.status = item.turnStatus;
    }
  }
  return turns;
}

function renderTimelineItems() {
  const tl = getEl("acp-timeline");
  if (!tl) return;
  const wasNearBottom = tl.scrollHeight - tl.scrollTop - tl.clientHeight < 120;
  if (acpState.items.length === 0) {
    renderEmptyTimeline(activeAcpSession());
    updateJumpLiveVisibility();
    syncEarlierBanner();
    return;
  }
  for (const d of tl.querySelectorAll("details[data-card-key]")) {
    acpState.cardOpenState.set(d.dataset.cardKey, d.open);
  }
  clearEl(tl);
  const turns = groupItemsIntoTurns(acpState.items);
  const activeWorking = acpState.promptInFlight || (acpState.snapshot && acpState.snapshot.status === "working");
  turns.forEach((turn, tIdx) => {
    const isLastTurn = tIdx === turns.length - 1;
    const isActive = Boolean(isLastTurn && activeWorking && turn.index > 0);
    const statusText = isActive ? "working…" : turn.status;
    const { section, body } = createTurnBlock(turn.index, turn.label, statusText, isActive);
    let burst = [];
    let burstIdx = 0;
    const flushBurst = () => {
      if (burst.length === 0) return;
      const burstKey = `burst:${turn.index}:${burstIdx}`;
      burstIdx += 1;
      const saved = acpState.cardOpenState.has(burstKey) ? acpState.cardOpenState.get(burstKey) : undefined;
      const strip = createToolBurstStrip(
        burst,
        burstKey,
        saved,
        (key) => (acpState.cardOpenState.has(key) ? acpState.cardOpenState.get(key) : undefined),
        (key, open) => acpState.cardOpenState.set(key, open),
        handleOpenToolFile
      );
      body.appendChild(strip);
      burst = [];
    };
    for (const item of turn.items) {
      if (item.kind === "thought" || item.kind === "tool") {
        burst.push(item);
        continue;
      }
      flushBurst();
      let node = null;
      if (item.kind === "user" || item.kind === "agent") {
        node = renderMessageBubble(item.kind, item.text, item.images);
      } else if (item.kind === "plan") {
        continue;
      } else if (item.kind === "note") {
        node = renderSystemNote(item.text, item.isError, item.isDivider);
      }
      if (node) body.appendChild(node);
    }
    flushBurst();
    tl.appendChild(section);
  });
  if (wasNearBottom) scrollTimelineToBottom();
  updateJumpLiveVisibility();
  syncEarlierBanner();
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
    const images = Array.isArray(payload.images) ? payload.images : [];
    if (!text && images.length === 0) return;
    acpState.items.push({ kind: "user", text, images, seq: ev.seq, fromChunk: false });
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
    const entries = Array.isArray(payload.entries) ? payload.entries : [];
    acpState.latestPlan = entries.length > 0 ? payload : null;
    syncPlanStrip();
  } else if (kind === "session_loaded") {
    if (renderImmediately) {
      acpState.items = [];
      acpState.cardOpenState.clear();
      acpState.pendingPermissions = [];
      acpState.latestPlan = null;
      acpState.ringStartSeq = null;
      acpState.hasMoreEarlier = false;
      acpState.promptInFlight = false;
      if (acpState.snapshot) {
        acpState.snapshot.status = "idle";
        if (payload.acp_session_id) acpState.snapshot.acp_session_id = payload.acp_session_id;
      }
    }
    acpState.items.push({
      kind: "note",
      text: `Loaded session ${payload.acp_session_id || ""}`.trim(),
      isError: false,
    });
    if (renderImmediately) {
      syncPlanStrip();
      syncEarlierBanner();
      renderPermissionDock();
      syncAcpHeaderControls();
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
    if (renderImmediately) {
      if (payload.id && !acpState.pendingPermissions.some((p) => p.id === payload.id)) {
        acpState.pendingPermissions.push(payload);
      }
      pauseQueue(acpState.sessionId);
      renderPermissionDock();
      syncAcpHeaderControls();
    }
  } else if (kind === "permission_resolved") {
    if (renderImmediately) {
      acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== payload.id);
      renderPermissionDock();
      syncAcpHeaderControls();
    }
  } else if (kind === "permission_auto_approved") {
    const toolKind = payload.tool_kind || "tool";
    const title = payload.title ? `: ${payload.title}` : "";
    acpState.items.push({ kind: "note", text: `✓ Auto-approved ${toolKind}${title}`, isError: false });
  } else if (kind === "turn_end" || kind === "turn_completed") {
    const reason = payload.stopReason ? String(payload.stopReason).replace(/_/g, " ") : "done";
    acpState.items.push({ kind: "note", text: `Turn completed (${reason})`, isError: false, turnStatus: reason });
    if (renderImmediately) {
      if (payload.autoContinuing === true) {
        acpState.promptInFlight = true;
        if (acpState.snapshot) acpState.snapshot.status = "working";
      } else {
        acpState.promptInFlight = false;
        if (acpState.snapshot) acpState.snapshot.status = "idle";
        if (acpState.sessionId) {
          const sid = acpState.sessionId;
          const shouldPauseQueue =
            acpState.pendingPermissions.length > 0 ||
            payload.stopReason === "cancelled" ||
            payload.stopReason === "max_turn_requests" ||
            payload.stopReason === "max_tokens";
          if (shouldPauseQueue) {
            const interruptNext = acpState.pendingPermissions.length === 0 ? consumeInterruptPending(sid) : null;
            if (interruptNext) {
              Promise.resolve().then(async () => {
                if (acpState.sessionId !== sid) return;
                const ok = await dispatchPromptPayload(sid, interruptNext.text, interruptNext.attachments);
                if (!ok) {
                  unshiftQueuedPrompt(sid, interruptNext.text, interruptNext.attachments);
                  syncQueueTray();
                }
              });
            } else {
              pauseQueue(sid);
            }
          } else {
            const interruptNext = consumeInterruptPending(sid);
            const next = interruptNext || dequeueNextPrompt(sid);
            if (next) {
              Promise.resolve().then(async () => {
                if (acpState.sessionId !== sid) return;
                const ok = await dispatchPromptPayload(sid, next.text, next.attachments);
                if (!ok) {
                  unshiftQueuedPrompt(sid, next.text, next.attachments);
                  syncQueueTray();
                }
              });
            }
          }
        }
      }
      syncAcpHeaderControls();
    }
  } else if (kind === "session_exited" || kind === "closed") {
    const isClean = payload.clean === true;
    const reason = payload.reason || (payload.exitCode !== undefined ? `exit ${payload.exitCode}` : isClean ? "clean exit" : "exited");
    acpState.items.push({ kind: "note", text: `Session ended (${reason})`, isError: !isClean });
    if (renderImmediately) {
      acpState.promptInFlight = false;
      if (acpState.snapshot) acpState.snapshot.status = isClean ? "exited" : "errored";
      if (acpState.sessionId) {
        const stale = consumeInterruptPending(acpState.sessionId);
        if (stale) unshiftQueuedPrompt(acpState.sessionId, stale.text, stale.attachments);
        pauseQueue(acpState.sessionId);
      }
      closeEventStream();
      syncAcpHeaderControls();
    }
  } else if (kind === "error") {
    acpState.items.push({ kind: "note", text: payload.message || "ACP error", isError: true });
    if (renderImmediately) {
      acpState.promptInFlight = false;
      if (acpState.snapshot) acpState.snapshot.status = "errored";
      if (acpState.sessionId) {
        const stale = consumeInterruptPending(acpState.sessionId);
        if (stale) unshiftQueuedPrompt(acpState.sessionId, stale.text, stale.attachments);
        pauseQueue(acpState.sessionId);
      }
      syncAcpHeaderControls();
    }
  } else if (kind === "system_note") {
    acpState.items.push({ kind: "note", text: payload.text || "", isError: false, isDivider: true });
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

const permRuleDrafts = new Map();
let permQueueIdx = 0;
let activeRuleSheetPermId = null;
let permRuleSheetOpener = null;
let permViewportListenerBound = false;

function isMobilePermViewport() {
  return typeof window !== "undefined" && window.matchMedia && window.matchMedia("(max-width: 768px)").matches;
}

function bindPermViewportListener() {
  if (permViewportListenerBound || typeof window === "undefined" || !window.matchMedia) return;
  permViewportListenerBound = true;
  const mq = window.matchMedia("(max-width: 768px)");
  const onChange = () => {
    if (!mq.matches && activeRuleSheetPermId) {
      closePermRuleSheet();
    }
    if (acpState.pendingPermissions && acpState.pendingPermissions.length > 0) {
      renderPermissionDock();
    }
  };
  if (mq.addEventListener) mq.addEventListener("change", onChange);
  else if (mq.addListener) mq.addListener(onChange);
  window.addEventListener("cockpit:roles-changed", () => {
    if (acpState.pendingPermissions && acpState.pendingPermissions.length > 0) {
      renderPermissionDock();
    }
  });
}

function getValidatedProfileId(rawId, profiles) {
  if (!rawId) return "";
  return profiles.some((p) => p.id === rawId) ? rawId : "";
}

function getValidatedRoleId(roleId, roles) {
  if (!roleId) return "";
  return roles.some((r) => r.id === roleId) ? roleId : "";
}

function getRoleUsageSummary(roleId) {
  const profiles = (store.appState?.profiles || []).filter((p) => (p.permission_role_ids || []).includes(roleId)).length;
  const liveSessions = (store.appState?.sessions || []).filter((s) => (s.permission_role_ids || []).includes(roleId)).length;
  return { profiles, liveSessions };
}

function getPermDraft(perm, activeSess) {
  const profiles = Array.isArray(store.appState?.profiles) ? store.appState.profiles : [];
  const roles = Array.isArray(store.appState?.permission_roles) ? store.appState.permission_roles : [];
  const existing = permRuleDrafts.get(perm.id);
  if (existing) {
    existing.profileId = getValidatedProfileId(existing.profileId, profiles);
    existing.roleId = getValidatedRoleId(existing.roleId, roles);
    return existing;
  }
  const tokens = Array.isArray(perm.shell_tokens) ? perm.shell_tokens : [];
  const defaultLen = Number(perm.default_prefix_len) > 0
    ? Math.min(Number(perm.default_prefix_len), tokens.length)
    : Math.min(tokens.length, 1);
  const launchProfId = activeSess && activeSess.profile_id
    ? getValidatedProfileId(activeSess.profile_id, profiles)
    : "";
  const attachedRoleIds = activeSess && Array.isArray(activeSess.permission_role_ids) ? activeSess.permission_role_ids : [];
  const defaultRoleId = attachedRoleIds.find((rid) => roles.some((r) => r.id === rid)) || (roles[0]?.id || "");
  const draft = {
    mode: "allow",
    prefixLen: defaultLen,
    editingPrefix: perm.tool_kind === "shell" && tokens.length === 0,
    customPrefix: tokens.slice(0, defaultLen).join(" "),
    scope: "session",
    profileId: launchProfId,
    roleId: defaultRoleId,
    broadConfirmed: false,
    error: "",
  };
  permRuleDrafts.set(perm.id, draft);
  return draft;
}

function buildGrantRuleFromDraft(perm, draft) {
  if (perm.tool_kind !== "shell") return null;
  const tokens = Array.isArray(perm.shell_tokens) ? perm.shell_tokens : [];
  const rawPrefix = draft.editingPrefix
    ? String(draft.customPrefix || "").trim()
    : tokens.slice(0, draft.prefixLen).join(" ").trim();
  if (!rawPrefix) return null;
  const tag = draft.mode === "deny" ? "!shell:" : draft.mode === "ask" ? "?shell:" : "shell:";
  return `${tag}${rawPrefix}`;
}

function isSingleTokenBroadAllow(perm, draft) {
  if (perm.tool_kind !== "shell" || draft.mode !== "allow") return false;
  const rule = buildGrantRuleFromDraft(perm, draft);
  if (!rule) return false;
  const body = rule.slice("shell:".length).trim();
  return body.length > 0 && !/\s/.test(body);
}

function findAllowOption(options) {
  return options.find((opt) => opt.kind === "allow_once")
    || options.find((opt) => opt.kind === "allow_always")
    || null;
}

function findDenyOption(options) {
  return options.find((opt) => opt.kind === "reject_once")
    || options.find((opt) => opt.kind === "reject_always")
    || null;
}

function computeSaveButtonMeta(perm, draft, allowOpt) {
  const isShell = perm.tool_kind === "shell";
  const missingProfile = draft.scope === "profile" && !draft.profileId;
  const missingRole = draft.scope === "role" && !draft.roleId;
  const missingTarget = missingProfile || missingRole;
  if (!isShell) {
    return {
      cls: "allow",
      label: allowOpt ? `Allow ${perm.tool_kind} (${draft.scope})` : `No allow option`,
      disabled: acpState.permSubmitting || !allowOpt || missingTarget,
    };
  }
  if (draft.mode === "deny") {
    return {
      cls: "deny",
      label: "Save Deny Rule",
      disabled: acpState.permSubmitting || missingTarget,
    };
  }
  if (draft.mode === "ask") {
    return {
      cls: "ask",
      label: allowOpt ? "Allow once & save Ask" : "Cancel & save Ask",
      disabled: acpState.permSubmitting || missingTarget,
    };
  }
  const broadConfirm = isSingleTokenBroadAllow(perm, draft) && draft.broadConfirmed;
  return {
    cls: "allow",
    label: broadConfirm ? "Confirm Broad Allow" : "Save Allow Rule",
    disabled: acpState.permSubmitting || !allowOpt || missingTarget,
  };
}

export function closePermRuleSheet() {
  const sheet = getEl("perm-rule-sheet");
  if (sheet) sheet.classList.remove("open");
  activeRuleSheetPermId = null;
  if (permRuleSheetOpener && typeof permRuleSheetOpener.focus === "function" && permRuleSheetOpener.isConnected) {
    permRuleSheetOpener.focus();
  } else {
    const fallback = document.querySelector("#acp-perm-dock .acp-perm-btn.ask");
    if (fallback && typeof fallback.focus === "function") fallback.focus();
  }
  permRuleSheetOpener = null;
}

function buildRuleControls(perm, draft, activeSess, onChange, compactLabels, saveBtnRef) {
  const wrap = el("div", "acp-perm-rule-controls");
  wrap.style.cssText = "display:flex;flex-direction:column;gap:8px";

  const isShell = perm.tool_kind === "shell";
  const tokens = Array.isArray(perm.shell_tokens) ? perm.shell_tokens : [];
  const options = perm.options || [];
  const allowOpt = findAllowOption(options);

  const warnEl = el("div", "acp-perm-warn");
  const errEl = el("div", "acp-perm-warn");
  errEl.style.color = "var(--err, #ef4444)";

  const syncInlineFeedback = () => {
    if (isSingleTokenBroadAllow(perm, draft)) {
      warnEl.style.display = "";
      warnEl.textContent = "Broad 1-token allow rule matches every subcommand. Tap Save again to confirm.";
    } else {
      warnEl.style.display = "none";
      warnEl.textContent = "";
    }
    if (draft.error) {
      errEl.style.display = "";
      errEl.textContent = draft.error;
    } else {
      errEl.style.display = "none";
      errEl.textContent = "";
    }
    if (saveBtnRef && saveBtnRef.btn) {
      const meta = computeSaveButtonMeta(perm, draft, allowOpt);
      saveBtnRef.btn.className = `acp-perm-btn ${meta.cls}`;
      saveBtnRef.btn.textContent = meta.label;
      saveBtnRef.btn.disabled = meta.disabled;
    }
  };

  if (isShell && (tokens.length > 0 || draft.editingPrefix)) {
    const tokRow = el("div", "acp-perm-tokens");
    if (!draft.editingPrefix) {
      tokens.forEach((tok, idx) => {
        const chip = el("button", `acp-perm-tok${idx < draft.prefixLen ? " selected" : ""}`, tok);
        chip.type = "button";
        chip.addEventListener("click", () => {
          draft.prefixLen = idx + 1;
          draft.customPrefix = tokens.slice(0, draft.prefixLen).join(" ");
          draft.broadConfirmed = false;
          draft.error = "";
          onChange();
        });
        tokRow.appendChild(chip);
      });
      const editBtn = el("button", "acp-perm-tok", "✎ Edit");
      editBtn.type = "button";
      editBtn.addEventListener("click", () => {
        draft.editingPrefix = true;
        draft.customPrefix = tokens.slice(0, draft.prefixLen).join(" ");
        draft.error = "";
        onChange();
      });
      tokRow.appendChild(editBtn);
    } else {
      const inp = document.createElement("input");
      inp.type = "text";
      inp.className = "acp-perm-prefix-input";
      inp.value = draft.customPrefix || "";
      inp.placeholder = "e.g. git status";
      inp.addEventListener("input", () => {
        draft.customPrefix = inp.value;
        draft.broadConfirmed = false;
        draft.error = "";
        syncInlineFeedback();
      });
      tokRow.appendChild(inp);
      if (tokens.length > 0) {
        const backBtn = el("button", "acp-perm-tok", "Tokens");
        backBtn.type = "button";
        backBtn.addEventListener("click", () => {
          draft.editingPrefix = false;
          draft.broadConfirmed = false;
          draft.error = "";
          onChange();
        });
        tokRow.appendChild(backBtn);
      }
    }
    wrap.appendChild(tokRow);
  }

  const bar = el("div", "acp-perm-rule-bar");
  if (isShell) {
    const modeSeg = el("div", "acp-perm-seg");
    const modes = [
      { id: "allow", label: compactLabels ? "✓ Allow" : "Allow" },
      { id: "ask", label: compactLabels ? "? Ask" : "Ask" },
      { id: "deny", label: compactLabels ? "⊘ Deny" : "Deny" },
    ];
    for (const m of modes) {
      const b = el("button", `acp-perm-seg-btn ${m.id}${draft.mode === m.id ? " active" : ""}`, m.label);
      b.type = "button";
      b.addEventListener("click", () => {
        draft.mode = m.id;
        draft.broadConfirmed = false;
        draft.error = "";
        onChange();
      });
      modeSeg.appendChild(b);
    }
    bar.appendChild(modeSeg);
  }

  const profiles = Array.isArray(store.appState?.profiles) ? store.appState.profiles : [];
  const roles = Array.isArray(store.appState?.permission_roles) ? store.appState.permission_roles : [];
  const isSubagent = Boolean(activeSess && activeSess.parent_session_id);
  const scopeSeg = el("div", "acp-perm-seg");
  const scopes = [{ id: "session", label: "Session" }];
  if (!isSubagent && roles.length > 0) scopes.push({ id: "role", label: "Role" });
  if (!isSubagent && profiles.length > 0) scopes.push({ id: "profile", label: "Profile" });
  if (!scopes.some((s) => s.id === draft.scope)) draft.scope = "session";
  for (const s of scopes) {
    const b = el("button", `acp-perm-seg-btn${draft.scope === s.id ? " active" : ""}`, s.label);
    b.type = "button";
    b.addEventListener("click", () => {
      draft.scope = s.id;
      draft.error = "";
      onChange();
    });
    scopeSeg.appendChild(b);
  }
  bar.appendChild(scopeSeg);

  const attachedSet = new Set(Array.isArray(activeSess?.permission_role_ids) ? activeSess.permission_role_ids : []);
  const roleNoticeEl = el("div", "acp-perm-role-notice");
  roleNoticeEl.style.display = "none";
  const syncRoleNotice = () => {
    if (draft.scope === "role" && draft.roleId && !isSubagent) {
      const { profiles: pCount, liveSessions: sCount } = getRoleUsageSummary(draft.roleId);
      const extra = attachedSet.has(draft.roleId) ? "" : " · also saved directly to this session";
      roleNoticeEl.textContent = `Updates ${sCount} live session${sCount === 1 ? "" : "s"} & ${pCount} profile${pCount === 1 ? "" : "s"}${extra}`;
      roleNoticeEl.style.display = "";
    } else {
      roleNoticeEl.textContent = "";
      roleNoticeEl.style.display = "none";
    }
  };

  if (draft.scope === "role" && roles.length > 0 && !isSubagent) {
    const sel = document.createElement("select");
    sel.className = "acp-perm-select";
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.textContent = "Select role…";
    if (!draft.roleId) placeholder.selected = true;
    sel.appendChild(placeholder);
    const sortedRoles = roles.slice().sort((a, b) => {
      const aa = attachedSet.has(a.id) ? 0 : 1;
      const ba = attachedSet.has(b.id) ? 0 : 1;
      if (aa !== ba) return aa - ba;
      return String(a.name || "").localeCompare(String(b.name || ""));
    });
    for (const r of sortedRoles) {
      const o = document.createElement("option");
      o.value = r.id;
      o.textContent = r.name + (attachedSet.has(r.id) ? " (attached)" : "");
      if (r.id === draft.roleId) o.selected = true;
      sel.appendChild(o);
    }
    sel.addEventListener("change", () => {
      draft.roleId = sel.value;
      draft.error = "";
      syncRoleNotice();
      syncInlineFeedback();
    });
    bar.appendChild(sel);
  }

  if (draft.scope === "profile" && profiles.length > 0 && !isSubagent) {
    const sel = document.createElement("select");
    sel.className = "acp-perm-select";
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.textContent = "Select profile…";
    if (!draft.profileId) placeholder.selected = true;
    sel.appendChild(placeholder);
    for (const p of profiles) {
      const o = document.createElement("option");
      o.value = p.id;
      o.textContent = p.name + (activeSess && activeSess.profile_id === p.id ? " (launch)" : "");
      if (p.id === draft.profileId) o.selected = true;
      sel.appendChild(o);
    }
    sel.addEventListener("change", () => {
      draft.profileId = sel.value;
      draft.error = "";
      syncInlineFeedback();
    });
    bar.appendChild(sel);
  }

  wrap.appendChild(bar);
  wrap.appendChild(roleNoticeEl);
  wrap.appendChild(warnEl);
  wrap.appendChild(errEl);
  syncRoleNotice();
  syncInlineFeedback();
  return wrap;
}

function submitRuleFromDraft(perm, draft, onReRender) {
  const options = perm.options || [];
  const allowOpt = findAllowOption(options);
  const denyOpt = findDenyOption(options);
  const isShell = perm.tool_kind === "shell";
  const profiles = Array.isArray(store.appState?.profiles) ? store.appState.profiles : [];
  const roles = Array.isArray(store.appState?.permission_roles) ? store.appState.permission_roles : [];
  if (draft.scope === "profile") {
    draft.profileId = getValidatedProfileId(draft.profileId, profiles);
    if (!draft.profileId) {
      draft.error = "Select a target profile before saving a profile-level rule.";
      onReRender();
      return;
    }
  }
  if (draft.scope === "role") {
    draft.roleId = getValidatedRoleId(draft.roleId, roles);
    if (!draft.roleId) {
      draft.error = "Select a target role before saving a role-level rule.";
      onReRender();
      return;
    }
  }
  if (isShell && isSingleTokenBroadAllow(perm, draft) && !draft.broadConfirmed) {
    draft.broadConfirmed = true;
    onReRender();
    return;
  }
  const grantRule = isShell ? buildGrantRuleFromDraft(perm, draft) : null;
  if (isShell && !grantRule) {
    draft.error = "Enter a non-empty shell command prefix before saving a rule.";
    onReRender();
    return;
  }
  if (!isShell && !allowOpt) {
    draft.error = "No allow option is available for this permission request.";
    onReRender();
    return;
  }
  draft.error = "";
  const payload = {
    grant_scope: draft.scope,
  };
  if (draft.scope === "profile" && draft.profileId) {
    payload.grant_profile_id = draft.profileId;
  }
  if (draft.scope === "role" && draft.roleId) {
    payload.grant_role_id = draft.roleId;
  }
  if (grantRule) {
    payload.grant_rule = grantRule;
  }
  if (isShell && draft.mode === "deny") {
    if (denyOpt) {
      payload.outcome = "selected";
      payload.option_id = denyOpt.option_id;
    } else {
      payload.outcome = "cancelled";
    }
  } else if (allowOpt) {
    payload.outcome = "selected";
    payload.option_id = allowOpt.option_id;
  } else {
    payload.outcome = "cancelled";
  }
  closePermRuleSheet();
  replyAcpPermission(perm.id, payload);
}

function openPermRuleSheet(perm, openerEl) {
  const sheet = getEl("perm-rule-sheet");
  const body = getEl("perm-rule-sheet-body");
  const footer = getEl("perm-rule-sheet-footer");
  const titleEl = getEl("perm-rule-sheet-title");
  const closeBtn = getEl("perm-rule-sheet-close");
  if (!sheet || !body || !footer) return;
  if (closeBtn && !closeBtn.dataset.bound) {
    closeBtn.dataset.bound = "1";
    closeBtn.addEventListener("click", closePermRuleSheet);
    sheet.addEventListener("click", (e) => {
      if (e.target === sheet) closePermRuleSheet();
    });
  }
  const wasClosed = !sheet.classList.contains("open");
  if (openerEl && wasClosed) permRuleSheetOpener = openerEl;
  activeRuleSheetPermId = perm.id;
  const activeSess = activeAcpSession();
  const draft = getPermDraft(perm, activeSess);
  const rerender = () => openPermRuleSheet(perm);
  if (titleEl) titleEl.textContent = perm.tool_kind === "shell" ? "Save shell rule" : `Save ${perm.tool_kind || "tool"} rule`;
  clearEl(body);
  clearEl(footer);

  const allowOpt = findAllowOption(perm.options || []);
  const saveMeta = computeSaveButtonMeta(perm, draft, allowOpt);
  const saveBtn = document.createElement("button");
  saveBtn.type = "button";
  saveBtn.className = `acp-perm-btn ${saveMeta.cls}`;
  saveBtn.textContent = saveMeta.label;
  saveBtn.disabled = saveMeta.disabled;
  saveBtn.addEventListener("click", () => submitRuleFromDraft(perm, draft, rerender));
  const saveBtnRef = { btn: saveBtn };

  const cmdText = perm.shell_command || perm.title || "Tool execution";
  body.appendChild(el("div", "acp-perm-cmd-box", cmdText));
  body.appendChild(buildRuleControls(perm, draft, activeSess, rerender, true, saveBtnRef));
  footer.appendChild(saveBtn);

  sheet.classList.add("open");
  if (wasClosed) {
    const focusTarget =
      body.querySelector("input, button:not(:disabled), select") ||
      getEl("perm-rule-sheet-close");
    if (focusTarget && typeof focusTarget.focus === "function") focusTarget.focus();
  }
}

export function renderPermissionDock() {
  bindPermViewportListener();
  const dock = getEl("acp-perm-dock");
  if (!dock) return;
  clearEl(dock);
  const perms = acpState.pendingPermissions;
  if (!perms || perms.length === 0) {
    dock.classList.remove("open", "mobile-compact");
    closePermRuleSheet();
    permRuleDrafts.clear();
    permQueueIdx = 0;
    return;
  }
  const activeIds = new Set(perms.map((p) => p.id));
  for (const key of permRuleDrafts.keys()) {
    if (!activeIds.has(key)) permRuleDrafts.delete(key);
  }
  if (activeRuleSheetPermId && !activeIds.has(activeRuleSheetPermId)) {
    closePermRuleSheet();
  }
  if (permQueueIdx >= perms.length) permQueueIdx = perms.length - 1;
  if (permQueueIdx < 0) permQueueIdx = 0;

  dock.classList.add("open");
  const current = perms[permQueueIdx];
  const activeSess = activeAcpSession();
  const options = current.options || [];
  const allowOpt = findAllowOption(options);
  const denyOpt = findDenyOption(options);
  const isShell = current.tool_kind === "shell";
  const displayCmd = current.shell_command || current.title || "Tool execution";
  const isMobile = isMobilePermViewport();

  dock.classList.toggle("mobile-compact", isMobile);

  const hdr = el("div", "acp-perm-hdr");
  const hdrLeft = el("div", "acp-perm-hdr-left");
  hdrLeft.appendChild(el("span", "acp-perm-kind-badge", current.tool_kind || "tool"));
  hdrLeft.appendChild(el("span", "acp-perm-title", isShell && current.shell_cwd_hint ? `in ${current.shell_cwd_hint}` : (current.title || "Tool execution")));
  hdr.appendChild(hdrLeft);

  if (perms.length > 1) {
    const qNav = el("div", "acp-perm-queue-nav");
    const prev = el("button", "acp-perm-queue-btn", "◀");
    prev.type = "button";
    prev.disabled = permQueueIdx === 0;
    prev.addEventListener("click", () => { permQueueIdx -= 1; renderPermissionDock(); });
    const next = el("button", "acp-perm-queue-btn", "▶");
    next.type = "button";
    next.disabled = permQueueIdx >= perms.length - 1;
    next.addEventListener("click", () => { permQueueIdx += 1; renderPermissionDock(); });
    qNav.appendChild(prev);
    qNav.appendChild(el("span", "acp-perm-count", `${permQueueIdx + 1}/${perms.length}`));
    qNav.appendChild(next);
    hdr.appendChild(qNav);
  }
  dock.appendChild(hdr);

  if (isShell && current.shell_command) {
    dock.appendChild(el("div", "acp-perm-cmd-box", displayCmd));
  } else {
    const tc = current.tool_call;
    if (tc && typeof tc === "object") {
      const detailLines = [];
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
  }

  if (isMobile) {
    const mobActions = el("div", "acp-perm-mob-actions");
    const denyBtn = el("button", "acp-perm-btn deny", "Deny");
    denyBtn.type = "button";
    denyBtn.disabled = acpState.permSubmitting;
    denyBtn.addEventListener("click", () => replyAcpPermission(current.id, denyOpt ? { outcome: "selected", option_id: denyOpt.option_id } : { outcome: "cancelled" }));
    mobActions.appendChild(denyBtn);

    const ruleBtn = el("button", "acp-perm-btn ask", "Save rule ▴");
    ruleBtn.type = "button";
    ruleBtn.disabled = acpState.permSubmitting;
    ruleBtn.addEventListener("click", () => openPermRuleSheet(current, ruleBtn));
    mobActions.appendChild(ruleBtn);

    const allowBtn = el("button", "acp-perm-btn allow", allowOpt ? "Allow once" : "OK");
    allowBtn.type = "button";
    allowBtn.disabled = acpState.permSubmitting || !allowOpt;
    allowBtn.addEventListener("click", () => {
      if (allowOpt) replyAcpPermission(current.id, { outcome: "selected", option_id: allowOpt.option_id });
    });
    mobActions.appendChild(allowBtn);
    dock.appendChild(mobActions);
    return;
  }

  const draft = getPermDraft(current, activeSess);
  const actions = el("div", "acp-perm-actions");
  for (const opt of options) {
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
  const cancelBtn = el("button", "acp-perm-btn deny", "Cancel");
  cancelBtn.type = "button";
  cancelBtn.disabled = acpState.permSubmitting;
  cancelBtn.addEventListener("click", () => replyAcpPermission(current.id, { outcome: "cancelled" }));
  actions.appendChild(cancelBtn);
  if (perms.length > 1) {
    const denyAllBtn = el("button", "acp-perm-btn deny", `Deny All (${perms.length})`);
    denyAllBtn.type = "button";
    denyAllBtn.disabled = acpState.permSubmitting;
    denyAllBtn.addEventListener("click", () => denyAllAcpPermissions());
    actions.appendChild(denyAllBtn);
  }
  dock.appendChild(actions);

  if (current.tool_kind) {
    const saveMeta = computeSaveButtonMeta(current, draft, allowOpt);
    const saveBtn = document.createElement("button");
    saveBtn.type = "button";
    saveBtn.className = `acp-perm-btn ${saveMeta.cls}`;
    saveBtn.textContent = saveMeta.label;
    saveBtn.disabled = saveMeta.disabled;
    saveBtn.addEventListener("click", () => submitRuleFromDraft(current, draft, renderPermissionDock));
    const saveBtnRef = { btn: saveBtn };

    dock.appendChild(buildRuleControls(current, draft, activeSess, renderPermissionDock, false, saveBtnRef));
    const saveRow = el("div", "acp-perm-actions");
    saveRow.appendChild(saveBtn);
    dock.appendChild(saveRow);
  }
}

function isStalePermissionError(err) {
  if (!err) return false;
  const msg = String(err.message || err);
  if (err.status === 409) {
    return /permission.*not found|already resolved/i.test(msg);
  }
  if (err.status === 404) {
    return /permission.*not found|session not found/i.test(msg);
  }
  return false;
}

export async function syncPendingPermissionsFromSnapshot(sessionId) {
  if (!sessionId || acpState.sessionId !== sessionId) return;
  try {
    const snap = await api(`/api/v1/sessions/${sessionId}/acp/snapshot`);
    if (acpState.sessionId !== sessionId) return;
    acpState.pendingPermissions = Array.isArray(snap.pending_permissions) ? snap.pending_permissions.slice() : [];
    if (acpState.snapshot) {
      acpState.snapshot.auto_approve_tools = Array.isArray(snap.auto_approve_tools) ? snap.auto_approve_tools.slice() : [];
    }
    renderPermissionDock();
    syncAcpHeaderControls();
  } catch (_) {}
}

async function denyAllAcpPermissions() {
  const sid = acpState.sessionId;
  if (!sid || acpState.permSubmitting) return;
  const ids = acpState.pendingPermissions.map((p) => p.id).filter(Boolean);
  if (ids.length === 0) return;
  acpState.permSubmitting = true;
  renderPermissionDock();
  const failures = [];
  let sawStale = false;
  try {
    for (const id of ids) {
      try {
        await api(`/api/v1/sessions/${sid}/acp/permissions/${id}`, {
          method: "POST",
          body: JSON.stringify({ outcome: "cancelled" }),
        });
        if (acpState.sessionId !== sid) return;
        acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== id);
      } catch (err) {
        if (acpState.sessionId !== sid) return;
        if (isStalePermissionError(err)) {
          acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== id);
          sawStale = true;
        } else {
          failures.push(err.message);
        }
      }
    }
    if (sawStale && acpState.sessionId === sid) {
      acpState.items.push({ kind: "note", text: "Cleared already-resolved permission request(s).", isError: false });
      renderTimelineItems();
      syncPendingPermissionsFromSnapshot(sid);
    }
    if (failures.length > 0 && acpState.sessionId === sid) {
      acpState.items.push({ kind: "note", text: `Some permissions could not be denied: ${failures[0]}`, isError: true });
      renderTimelineItems();
    }
  } finally {
    if (acpState.sessionId !== sid) return;
    acpState.permSubmitting = false;
    renderPermissionDock();
    syncAcpHeaderControls();
    refreshGlobalPermissions();
  }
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
    if (acpState.sessionId !== sid) return;
    acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== permissionId);
    if (reply && reply.grant_scope) {
      syncPendingPermissionsFromSnapshot(sid);
    }
  } catch (err) {
    if (acpState.sessionId !== sid) return;
    if (isStalePermissionError(err)) {
      acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== permissionId);
      acpState.items.push({ kind: "note", text: "Permission request was already resolved and has been cleared.", isError: false });
      renderTimelineItems();
      syncPendingPermissionsFromSnapshot(sid);
    } else {
      acpState.items.push({ kind: "note", text: `Permission reply failed: ${err.message}`, isError: true });
      renderTimelineItems();
    }
  } finally {
    if (acpState.sessionId !== sid) return;
    acpState.permSubmitting = false;
    renderPermissionDock();
    syncAcpHeaderControls();
    refreshGlobalPermissions();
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

function connectEventStream(sessionId, isReconnect = false) {
  closeEventStream();
  const after = acpState.lastSeq > 0 ? `?after_seq=${acpState.lastSeq}` : "";
  const es = new EventSource(`/api/v1/sessions/${sessionId}/acp/events${after}`);
  acpState.eventSource = es;
  let openedOnce = false;

  es.onopen = () => {
    acpState.reconnectDelay = 500;
    const shouldSyncPerms = isReconnect || openedOnce;
    openedOnce = true;
    if (shouldSyncPerms && acpState.lastSeq > 0) {
      syncPendingPermissionsFromSnapshot(sessionId);
    }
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
      loadAcpSnapshot(sessionId).then((outcome) => {
        if (acpState.sessionId !== sessionId || outcome === "aborted") return;
        connectEventStream(sessionId, outcome === "error");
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
      if (acpState.sessionId === sessionId) connectEventStream(sessionId, true);
    }, acpState.reconnectDelay);
    acpState.reconnectDelay = Math.min(acpState.reconnectDelay * 2, 10000);
  };
}

export async function loadAcpSnapshot(sessionId, opts = {}) {
  if (!sessionId) return "aborted";
  abortPendingSnapshot();
  const reqSeq = ++acpState.snapshotSeq;
  const ctrl = new AbortController();
  acpState.snapshotAbortCtrl = ctrl;
  acpState.loadingSnapshot = !opts.background;
  const timeoutMs = opts.background ? 4000 : 15000;
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    ctrl.abort();
  }, timeoutMs);
  try {
    const snap = await api(`/api/v1/sessions/${sessionId}/acp/snapshot`, {
      signal: ctrl.signal,
      timeoutMs: 0,
    });
    if (acpState.sessionId !== sessionId || acpState.snapshotSeq !== reqSeq) return "aborted";
    acpState.snapshot = snap;
    acpState.items = [];
    acpState.lastSeq = 0;
    acpState.latestPlan = snap.latest_plan && Array.isArray(snap.latest_plan.entries) && snap.latest_plan.entries.length > 0
      ? snap.latest_plan
      : null;
    const recent = Array.isArray(snap.recent_events) ? snap.recent_events : [];
    const snapLastSeq = typeof snap.last_seq === "number" ? snap.last_seq : 0;
    acpState.ringStartSeq = recent.length > 0 && typeof recent[0].seq === "number"
      ? recent[0].seq
      : snapLastSeq > 0
        ? snapLastSeq + 1
        : null;
    acpState.hasMoreEarlier = Boolean(acpState.ringStartSeq !== null && acpState.ringStartSeq > 1);
    acpState.pendingPermissions = Array.isArray(snap.pending_permissions) ? snap.pending_permissions.slice() : [];
    acpState.slashCommands = Array.isArray(snap.available_commands) ? snap.available_commands.slice() : [];
    acpState.promptInFlight = snap.status === "working" || snap.status === "needs_input";
    for (const ev of recent) {
      ingestEvent(ev, false);
    }
    if (typeof snap.last_seq === "number" && snap.last_seq > acpState.lastSeq) {
      acpState.lastSeq = snap.last_seq;
    }
    saveCurrentAcpCache();
    syncPlanStrip();
    syncEarlierBanner();
    renderTimelineItems();
    renderPermissionDock();
    syncAcpHeaderControls();
    return "ok";
  } catch (err) {
    if ((ctrl.signal.aborted && !timedOut) || acpState.sessionId !== sessionId || acpState.snapshotSeq !== reqSeq) {
      return "aborted";
    }
    if (opts.background && acpState.items.length > 0) return "error";
    const secs = Math.round(timeoutMs / 1000);
    const msg = timedOut ? `Request timed out after ${secs}s` : err.message;
    acpState.items = [{ kind: "note", text: `Unable to load ACP session: ${msg}`, isError: true }];
    renderTimelineItems();
    return "error";
  } finally {
    clearTimeout(timer);
    if (acpState.snapshotAbortCtrl === ctrl) {
      acpState.snapshotAbortCtrl = null;
      acpState.loadingSnapshot = false;
    }
  }
}

function ingestTimelineEntry(targetItems, ev) {
  if (!ev || typeof ev !== "object") return;
  const kind = ev.kind || "";
  const payload = ev.payload || {};
  if (kind === "user_message") {
    const text = extractChunkText(payload);
    const images = Array.isArray(payload.images) ? payload.images : [];
    if (!text && images.length === 0) return;
    targetItems.push({ kind: "user", text, images, seq: ev.seq, fromChunk: false });
  } else if (kind === "user_message_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = targetItems[targetItems.length - 1];
    if (prev && prev.kind === "user" && prev.fromChunk) prev.text += text;
    else targetItems.push({ kind: "user", text, seq: ev.seq, fromChunk: true });
  } else if (kind === "agent_message_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = targetItems[targetItems.length - 1];
    if (prev && prev.kind === "agent") prev.text += text;
    else targetItems.push({ kind: "agent", text, seq: ev.seq });
  } else if (kind === "agent_thought_chunk") {
    const text = extractChunkText(payload);
    if (!text) return;
    const prev = targetItems[targetItems.length - 1];
    if (prev && prev.kind === "thought") prev.text += text;
    else targetItems.push({ kind: "thought", text, seq: ev.seq });
  } else if (kind === "tool_call" || kind === "tool_call_update") {
    const toolCallId = payload.toolCallId || payload.id || null;
    const existingIdx = toolCallId
      ? targetItems.findIndex((i) => i.kind === "tool" && i.toolCallId === toolCallId)
      : -1;
    if (existingIdx >= 0) {
      targetItems[existingIdx].payload = mergeToolPayload(targetItems[existingIdx].payload, payload);
    } else {
      targetItems.push({ kind: "tool", toolCallId, payload, seq: ev.seq });
    }
  } else if (kind === "turn_end" || kind === "turn_completed") {
    const reason = payload.stopReason ? String(payload.stopReason).replace(/_/g, " ") : "done";
    targetItems.push({ kind: "note", text: `Turn completed (${reason})`, isError: false, turnStatus: reason });
  } else if (kind === "session_exited" || kind === "closed") {
    const isClean = payload.clean === true;
    const reason = payload.reason || (payload.exitCode !== undefined ? `exit ${payload.exitCode}` : isClean ? "clean exit" : "exited");
    targetItems.push({ kind: "note", text: `Session ended (${reason})`, isError: !isClean });
  } else if (kind === "error") {
    targetItems.push({ kind: "note", text: payload.message || "ACP error", isError: true });
  } else if (kind === "permission_auto_approved") {
    const toolKind = payload.tool_kind || "tool";
    const title = payload.title ? `: ${payload.title}` : "";
    targetItems.push({ kind: "note", text: `✓ Auto-approved ${toolKind}${title}`, isError: false });
  } else if (kind === "system_note") {
    targetItems.push({ kind: "note", text: payload.text || "", isError: false, isDivider: true });
  }
}

export async function loadEarlierTimelineTurns() {
  const sid = acpState.sessionId;
  if (!sid || acpState.earlierLoading || acpState.ringStartSeq === null || acpState.ringStartSeq <= 1) return;
  acpState.earlierLoading = true;
  syncEarlierBanner();
  const tl = getEl("acp-timeline");
  const prevHeight = tl ? tl.scrollHeight : 0;
  try {
    const page = await api(`/api/v1/sessions/${sid}/acp/transcript?before_seq=${acpState.ringStartSeq}&limit=100`);
    if (acpState.sessionId !== sid) return;
    const incoming = Array.isArray(page.entries) ? page.entries : [];
    const earlierItems = [];
    for (const entry of incoming) {
      ingestTimelineEntry(earlierItems, entry);
    }
    acpState.items = earlierItems.concat(acpState.items);
    acpState.ringStartSeq = page.has_more && page.next_before_seq ? page.next_before_seq : 1;
    acpState.hasMoreEarlier = Boolean(page.has_more);
    renderTimelineItems();
    if (tl) {
      tl.scrollTop += Math.max(0, tl.scrollHeight - prevHeight);
    }
  } catch (err) {
    if (acpState.sessionId !== sid) return;
    acpState.items.unshift({ kind: "note", text: `Failed to load earlier turns: ${err.message}`, isError: true });
    renderTimelineItems();
  } finally {
    if (acpState.sessionId !== sid) return;
    acpState.earlierLoading = false;
    syncEarlierBanner();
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
  if (!force && acpState.sessionId === sess.id && (acpState.eventSource || acpState.snapshotAbortCtrl)) {
    syncAcpHeaderControls();
    return;
  }
  saveCurrentAcpCache();
  closeEventStream();
  abortPendingSnapshot();
  cancelPendingTimelineRender();
  hideSlashPopup();
  if (acpState.sessionId !== sess.id) {
    resetPromptHistoryCursor();
  }
  acpState.attachments = [];
  acpState.permSubmitting = false;
  acpState.earlierLoading = false;

  const cached = !force ? acpSessionCache.get(sess.id) : null;
  if (cached) {
    acpState.sessionId = sess.id;
    acpState.snapshot = cached.snapshot;
    acpState.items = cached.items.slice();
    acpState.lastSeq = cached.lastSeq;
    acpState.latestPlan = cached.latestPlan;
    acpState.ringStartSeq = cached.ringStartSeq;
    acpState.hasMoreEarlier = cached.hasMoreEarlier;
    acpState.pendingPermissions = cached.pendingPermissions.slice();
    acpState.slashCommands = cached.slashCommands.slice();
    acpState.promptInFlight = cached.promptInFlight;
    acpState.cardOpenState = new Map(cached.cardOpenState);
    syncPlanStrip();
    syncEarlierBanner();
    renderAttachTray();
    renderTimelineItems();
    renderPermissionDock();
    syncAcpHeaderControls();
    loadAcpSnapshot(sess.id, { background: true }).then((outcome) => {
      if (acpState.sessionId !== sess.id || outcome === "aborted") return;
      connectEventStream(sess.id, outcome === "error");
    });
    return;
  }

  acpState.sessionId = sess.id;
  acpState.items = [];
  acpState.pendingPermissions = [];
  acpState.slashCommands = [];
  acpState.lastSeq = 0;
  acpState.snapshot = null;
  acpState.latestPlan = null;
  acpState.ringStartSeq = null;
  acpState.hasMoreEarlier = false;
  acpState.promptInFlight = false;
  acpState.cardOpenState.clear();
  syncPlanStrip();
  syncEarlierBanner();
  renderAttachTray();
  renderLoadingTimeline(sess);
  renderPermissionDock();
  syncAcpHeaderControls();
  loadAcpSnapshot(sess.id).then((outcome) => {
    if (acpState.sessionId !== sess.id || outcome === "aborted") return;
    connectEventStream(sess.id, outcome === "error");
  });
}

export function deactivateAcpSession() {
  saveCurrentAcpCache();
  closeEventStream();
  abortPendingSnapshot();
  cancelPendingTimelineRender();
  hideSlashPopup();
  resetPromptHistoryCursor();
  acpState.sessionId = null;
  acpState.snapshot = null;
  acpState.attachments = [];
  acpState.pendingPermissions = [];
  acpState.latestPlan = null;
  acpState.ringStartSeq = null;
  acpState.hasMoreEarlier = false;
  acpState.promptInFlight = false;
  acpState.permSubmitting = false;
  acpState.earlierLoading = false;
  syncPlanStrip();
  syncEarlierBanner();
  renderAttachTray();
  syncAcpHeaderControls();
  renderPermissionDock();
}

export function invalidateAcpCache(sessionId) {
  if (sessionId) acpSessionCache.delete(sessionId);
}

let globalPendingPermissions = [];
let globalPermsInFlight = false;
let globalPermsDirty = false;
const globalPermSubmitting = new Set();
const globalPermErrors = new Map();

function renderGlobalPermissionsUi() {
  const pill = getEl("btn-acp-permissions-inbox");
  const count = globalPendingPermissions.length;
  if (pill) {
    pill.style.display = count > 0 ? "" : "none";
    pill.textContent = `✋ ${count}`;
  }
  const hdrCount = getEl("acp-permissions-popover-count");
  if (hdrCount) hdrCount.textContent = String(count);
  const pop = getEl("acp-permissions-popover");
  if (!pop || !pop.classList.contains("open")) return;
  const listEl = getEl("acp-permissions-popover-list");
  if (!listEl) return;
  clearEl(listEl);
  if (count === 0) {
    const empty = el("div", "muted", "No pending permission requests.");
    empty.style.padding = "12px";
    empty.style.fontSize = "12px";
    listEl.appendChild(empty);
    return;
  }
  for (const item of globalPendingPermissions) {
    const perm = item.permission;
    const key = `${item.session_id}:${perm.id}`;
    const isActiveSubmitting = acpState.sessionId === item.session_id && acpState.permSubmitting;
    const row = el("div", "acp-perms-row");

    const hdr = el("div", "acp-perms-row-hdr");
    hdr.appendChild(el("span", "acp-perms-row-session", item.session_name || "ACP Session"));
    const jumpBtn = el("button", "xs-btn", "Go to session");
    jumpBtn.type = "button";
    jumpBtn.addEventListener("click", () => {
      closeAcpPermissionsPopover();
      switchToSession(item.session_id);
    });
    hdr.appendChild(jumpBtn);
    row.appendChild(hdr);

    const titleText = perm.title || (perm.tool_kind ? `Tool: ${perm.tool_kind}` : "Permission required");
    row.appendChild(el("div", "acp-perms-row-title", titleText));

    const tc = perm.tool_call;
    if (tc && typeof tc === "object" && tc.rawInput !== undefined && tc.rawInput !== null) {
      const raw = typeof tc.rawInput === "string" ? tc.rawInput : JSON.stringify(tc.rawInput);
      if (raw && raw !== "{}") {
        row.appendChild(el("div", "acp-perms-row-detail", raw.slice(0, 220)));
      }
    }

    const actions = el("div", "acp-perms-actions");
    if (perm.shell_command) {
      row.appendChild(el("div", "acp-perms-cmd", perm.shell_command));
    }
    const options = Array.isArray(perm.options) ? perm.options : [];
    const allowOnce = options.find((o) => o.kind === "allow_once");
    const allowAlways = options.find((o) => o.kind === "allow_always");
    const rejectOnce = options.find((o) => o.kind === "reject_once");
    const chosen = [
      allowOnce ? { opt: allowOnce, label: "Allow", cls: "acp-perm-btn allow" } : null,
      allowAlways ? { opt: allowAlways, label: "Allow Always", cls: "acp-perm-btn allow" } : null,
      rejectOnce ? { opt: rejectOnce, label: "Deny", cls: "acp-perm-btn deny" } : null,
    ].filter(Boolean);
    const rendered = chosen.length > 0
      ? chosen
      : options.map((opt) => ({
        opt,
        label: opt.name || opt.option_id,
        cls: opt.kind === "reject_always" ? "acp-perm-btn deny" : "acp-perm-btn",
      }));

    for (const entry of rendered) {
      const btn = el("button", `${entry.cls} xs-btn`, entry.label);
      btn.type = "button";
      btn.disabled = globalPermSubmitting.has(key) || isActiveSubmitting;
      btn.addEventListener("click", async () => {
        if (globalPermSubmitting.has(key)) return;
        const targetsActive = acpState.sessionId === item.session_id;
        if (targetsActive && acpState.permSubmitting) return;
        globalPermSubmitting.add(key);
        globalPermErrors.delete(key);
        if (targetsActive) {
          acpState.permSubmitting = true;
          renderPermissionDock();
        }
        renderGlobalPermissionsUi();
        try {
          await api(`/api/v1/sessions/${encodeURIComponent(item.session_id)}/acp/permissions/${encodeURIComponent(perm.id)}`, {
            method: "POST",
            body: JSON.stringify({ outcome: "selected", option_id: entry.opt.option_id }),
          });
          if (acpState.sessionId === item.session_id) {
            acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== perm.id);
            renderPermissionDock();
            syncAcpHeaderControls();
          } else {
            acpSessionCache.delete(item.session_id);
          }
        } catch (err) {
          if (err && (err.status === 404 || err.status === 409)) {
            globalPermErrors.delete(key);
            if (acpState.sessionId === item.session_id) {
              acpState.pendingPermissions = acpState.pendingPermissions.filter((p) => p.id !== perm.id);
              renderPermissionDock();
              syncAcpHeaderControls();
            }
          } else {
            globalPermErrors.set(key, err && err.message ? err.message : "Failed to reply");
          }
        } finally {
          globalPermSubmitting.delete(key);
          if (targetsActive && acpState.sessionId === item.session_id) {
            acpState.permSubmitting = false;
            renderPermissionDock();
            syncAcpHeaderControls();
          }
          await refreshGlobalPermissions();
        }
      });
      actions.appendChild(btn);
    }

    row.appendChild(actions);
    const errMsg = globalPermErrors.get(key);
    if (errMsg) {
      row.appendChild(el("div", "acp-perms-err", errMsg));
    }
    listEl.appendChild(row);
  }
}

export async function refreshGlobalPermissions() {
  if (globalPermsInFlight) {
    globalPermsDirty = true;
    return;
  }
  globalPermsInFlight = true;
  try {
    const res = await api("/api/v1/acp/permissions");
    globalPendingPermissions = Array.isArray(res && res.permissions) ? res.permissions : [];
    const activeKeys = new Set(globalPendingPermissions.map((item) => `${item.session_id}:${item.permission.id}`));
    for (const k of globalPermErrors.keys()) {
      if (!activeKeys.has(k)) globalPermErrors.delete(k);
    }
    renderGlobalPermissionsUi();
  } catch {
  } finally {
    globalPermsInFlight = false;
    if (globalPermsDirty) {
      globalPermsDirty = false;
      refreshGlobalPermissions();
    }
  }
}

export function closeAcpPermissionsPopover() {
  const pop = getEl("acp-permissions-popover");
  if (pop) pop.classList.remove("open");
}

export function toggleAcpPermissionsPopover(ev) {
  if (ev) ev.stopPropagation();
  const pop = getEl("acp-permissions-popover");
  if (!pop) return;
  const opening = !pop.classList.contains("open");
  pop.classList.toggle("open", opening);
  if (opening) {
    renderGlobalPermissionsUi();
    refreshGlobalPermissions();
  }
}

export function handleGlobalAcpPermissionEvent(ev) {
  if (!ev || !ev.session_id) return;
  refreshGlobalPermissions();
  if (acpState.sessionId === ev.session_id) {
    const sid = ev.session_id;
    loadAcpSnapshot(sid).then((outcome) => {
      if (acpState.sessionId !== sid || outcome === "aborted") return;
      if (!acpState.eventSource) {
        connectEventStream(sid, outcome === "error");
      }
    });
  } else {
    acpSessionCache.delete(ev.session_id);
  }
}

function renderAttachTray() {
  const tray = getEl("acp-attach-tray");
  if (!tray) return;
  clearEl(tray);
  if (acpState.attachments.length === 0) {
    tray.classList.remove("has-items");
    return;
  }
  tray.classList.add("has-items");
  acpState.attachments.forEach((att, idx) => {
    const chip = document.createElement("span");
    chip.className = "acp-attach-chip";
    const lbl = document.createElement("span");
    lbl.className = "acp-attach-chip-label";
    lbl.textContent = att.kind === "whiteboard" ? `🎨 ${att.label}` : `🖼 ${att.label}`;
    const rm = document.createElement("button");
    rm.type = "button";
    rm.className = "acp-attach-chip-rm";
    rm.textContent = "✕";
    rm.title = "Remove attachment";
    rm.addEventListener("click", () => {
      acpState.attachments.splice(idx, 1);
      renderAttachTray();
    });
    chip.appendChild(lbl);
    chip.appendChild(rm);
    tray.appendChild(chip);
  });
}

export function attachWhiteboardVersionToAcp(sessionId, version) {
  if (!sessionId || !version) return false;
  if (acpState.sessionId !== sessionId) return false;
  if (acpState.attachments.some((a) => a.kind === "whiteboard" && a.version === version)) {
    return true;
  }
  if (acpState.attachments.length >= MAX_PROMPT_IMAGES) {
    acpState.items.push({ kind: "note", text: `At most ${MAX_PROMPT_IMAGES} images can be attached per prompt.`, isError: true });
    renderTimelineItems();
    return false;
  }
  acpState.attachments.push({ kind: "whiteboard", version, label: `Board v${version}` });
  renderAttachTray();
  return true;
}

export function triggerAcpImagePick() {
  const inp = getEl("acp-image-input");
  if (inp) inp.click();
}

function fileToResizedInlineImage(file, maxEdge = 1600) {
  return new Promise((resolve, reject) => {
    const mimeType = ALLOWED_IMAGE_TYPES.has(file.type) ? file.type : "image/png";
    const objUrl = URL.createObjectURL(file);
    const img = new Image();
    img.onload = () => {
      try {
        const w = img.naturalWidth || 1;
        const h = img.naturalHeight || 1;
        const scale = Math.min(1, maxEdge / Math.max(w, h));
        const cw = Math.max(1, Math.round(w * scale));
        const ch = Math.max(1, Math.round(h * scale));
        const outMime = scale < 1 && mimeType === "image/png" ? "image/png" : mimeType;
        const canvas = document.createElement("canvas");
        canvas.width = cw;
        canvas.height = ch;
        const ctx = canvas.getContext("2d");
        ctx.drawImage(img, 0, 0, cw, ch);
        const dataUrl = outMime === "image/jpeg"
          ? canvas.toDataURL("image/jpeg", 0.88)
          : outMime === "image/webp"
            ? canvas.toDataURL("image/webp", 0.88)
            : canvas.toDataURL("image/png");
        const comma = dataUrl.indexOf(",");
        resolve({
          kind: "inline",
          mime_type: outMime,
          data_base64: comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl,
          label: (file.name || "image.png").slice(0, 80),
        });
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

async function addImageFilesToAcp(fileList) {
  const sid = acpState.sessionId;
  const files = Array.from(fileList || []).filter((f) => ALLOWED_IMAGE_TYPES.has(f.type));
  if (!sid || files.length === 0) return;
  for (const file of files) {
    if (acpState.sessionId !== sid) return;
    if (acpState.attachments.length >= MAX_PROMPT_IMAGES) {
      acpState.items.push({ kind: "note", text: `At most ${MAX_PROMPT_IMAGES} images can be attached per prompt.`, isError: true });
      renderTimelineItems();
      break;
    }
    try {
      const att = await fileToResizedInlineImage(file);
      if (acpState.sessionId !== sid) return;
      acpState.attachments.push(att);
      renderAttachTray();
    } catch (err) {
      if (acpState.sessionId !== sid) return;
      acpState.items.push({ kind: "note", text: `Image attach failed: ${err.message}`, isError: true });
      renderTimelineItems();
    }
  }
}

async function dispatchPromptPayload(sid, text, pendingAtts) {
  if (!sid) return false;
  const list = Array.isArray(pendingAtts) ? pendingAtts : [];
  const whiteboard_versions = list
    .filter((a) => a.kind === "whiteboard")
    .map((a) => a.version);
  const images = list
    .filter((a) => a.kind === "inline")
    .map((a) => ({
      mime_type: a.mime_type,
      data_base64: a.data_base64,
      label: a.label,
    }));
  acpState.promptInFlight = true;
  syncAcpHeaderControls();
  try {
    await api(`/api/v1/sessions/${sid}/acp/prompt`, {
      method: "POST",
      body: JSON.stringify({ text, whiteboard_versions, images }),
    });
    return true;
  } catch (err) {
    pauseQueue(sid);
    if (acpState.sessionId !== sid) return false;
    acpState.promptInFlight = false;
    acpState.items.push({ kind: "note", text: `Prompt failed: ${err.message}`, isError: true });
    renderTimelineItems();
    syncAcpHeaderControls();
    return false;
  }
}

export async function sendAcpPrompt() {
  const sid = acpState.sessionId;
  const input = getEl("acp-composer-input");
  if (!sid || !input) return;
  const text = input.value.trim();
  const pendingAtts = acpState.attachments.slice();
  if (!text && pendingAtts.length === 0) return;
  recordPromptHistory(sid, text);
  hideSlashPopup();
  input.value = "";
  acpState.attachments = [];
  renderAttachTray();
  autoSizeComposer(input);
  if (isAcpTurnActive()) {
    enqueuePrompt(sid, text, pendingAtts);
    syncQueueTray();
    return;
  }
  const ok = await dispatchPromptPayload(sid, text, pendingAtts);
  if (!ok && acpState.sessionId === sid && !input.value) {
    input.value = text;
    acpState.attachments = pendingAtts;
    renderAttachTray();
    autoSizeComposer(input);
  }
}

export async function interruptAndSendAcpPrompt() {
  const sid = acpState.sessionId;
  const input = getEl("acp-composer-input");
  if (!sid || !input) return;
  if (!isAcpTurnActive()) {
    await sendAcpPrompt();
    return;
  }
  const text = input.value.trim();
  const pendingAtts = acpState.attachments.slice();
  if (!text && pendingAtts.length === 0) return;
  recordPromptHistory(sid, text);
  hideSlashPopup();
  const prevPending = consumeInterruptPending(sid);
  if (prevPending) {
    unshiftQueuedPrompt(sid, prevPending.text, prevPending.attachments);
  }
  setInterruptPending(sid, { text, attachments: pendingAtts });
  input.value = "";
  acpState.attachments = [];
  renderAttachTray();
  autoSizeComposer(input);
  syncQueueTray();
  const cancelled = await cancelAcpPrompt();
  if (!cancelled) {
    const failed = consumeInterruptPending(sid);
    if (failed) {
      if (acpState.sessionId === sid && !input.value) {
        input.value = failed.text || "";
        acpState.attachments = Array.isArray(failed.attachments) ? failed.attachments.slice() : [];
        renderAttachTray();
        autoSizeComposer(input);
      } else {
        unshiftQueuedPrompt(sid, failed.text, failed.attachments);
      }
    }
    if (acpState.sessionId === sid) {
      acpState.items.push({ kind: "note", text: "Interrupt cancel failed; prompt was not queued to interrupt.", isError: true });
      renderTimelineItems();
      syncQueueTray();
    }
  }
}

export async function cancelAcpPrompt() {
  const sid = acpState.sessionId;
  if (!sid) return false;
  try {
    await api(`/api/v1/sessions/${sid}/acp/cancel`, { method: "POST" });
    return true;
  } catch (_) {
    return false;
  }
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
    if (acpState.sessionId !== sid) return;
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
  if (snap.supports_fork_session) {
    const h = document.createElement("div");
    h.className = "mob-sheet-section";
    h.textContent = "Session";
    bodyEl.appendChild(h);
    const forkBtn = document.createElement("button");
    forkBtn.type = "button";
    forkBtn.className = "mob-sheet-row";
    forkBtn.textContent = "⑂ Fork Session";
    forkBtn.addEventListener("click", () => {
      backdrop.classList.remove("open");
      openForkSessionModal();
    });
    bodyEl.appendChild(forkBtn);
  }
  backdrop.classList.add("open");
}

function autoSizeComposer(input) {
  if (!input) return;
  input.style.height = "auto";
  input.style.height = `${Math.min(150, Math.max(38, input.scrollHeight))}px`;
}

async function loadAgentSessionById(targetId) {
  const sid = acpState.sessionId;
  if (!sid || !targetId) return;
  try {
    await api(`/api/v1/sessions/${sid}/acp/load`, {
      method: "POST",
      timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
      body: JSON.stringify({ acp_session_id: targetId }),
    });
    if (acpState.sessionId !== sid) return;
    clearSessionQueue(sid);
    closeEventStream();
    await loadAcpSnapshot(sid);
    if (acpState.sessionId === sid) connectEventStream(sid);
  } catch (err) {
    if (acpState.sessionId !== sid) return;
    acpState.items.push({ kind: "note", text: `Load session failed: ${err.message}`, isError: true });
    renderTimelineItems();
  }
}

function hideSlashPopup() {
  const popup = getEl("acp-slash-popup");
  if (popup) popup.classList.remove("open");
  acpState.popupMode = null;
  acpState.mentionMatches = [];
  acpState.mentionRange = null;
  acpState.slashSelectedIdx = 0;
  acpState.mentionRequestSeq += 1;
}

function executeSlashCommand(cmd) {
  if (!cmd) return;
  const input = getEl("acp-composer-input");
  hideSlashPopup();
  if (cmd.source === "agent") {
    if (input) {
      input.value = `/${cmd.name} `;
      input.focus();
      autoSizeComposer(input);
    }
    return;
  }
  if (input && input.value.startsWith("/")) {
    input.value = "";
    autoSizeComposer(input);
  }
  const snap = acpState.snapshot;
  if (cmd.name === "resume") {
    openUniversalResumeSheet({
      sessionId: acpState.sessionId,
      sessions: store.appState.sessions || [],
      supportsLoadSession: Boolean(snap && snap.supports_load_session),
      supportsListSessions: Boolean(snap && snap.supports_list_sessions),
      onSwitchSession: (id) => setClientSession(id),
      onLoadAgentSession: (aid) => loadAgentSessionById(aid),
      onError: (msg) => {
        acpState.items.push({ kind: "note", text: msg, isError: true });
        renderTimelineItems();
      },
    });
  } else if (cmd.name === "new") {
    openSessionWizard();
  } else if (cmd.name === "fork") {
    if (!acpState.snapshot || !acpState.snapshot.supports_fork_session) {
      acpState.items.push({ kind: "note", text: "This ACP session does not support forking.", isError: false });
      renderTimelineItems();
      return;
    }
    openForkSessionModal();
  } else if (cmd.name === "diff") {
    const files = collectTouchedFiles();
    if (files.length > 0) {
      handleOpenToolFile(files[files.length - 1]);
    } else {
      acpState.items.push({ kind: "note", text: "No touched files in this session yet.", isError: false });
      renderTimelineItems();
    }
  } else if (cmd.name === "export") {
    const sess = activeAcpSession();
    openAcpTranscriptModal(acpState.sessionId, sess ? sess.name : "ACP Transcript");
  } else if (cmd.name === "cancel") {
    cancelAcpPrompt();
  } else if (cmd.name === "model") {
    if (isMobileViewport()) openAcpMobileConfigSheet();
    else {
      const sel = getEl("acp-model-select");
      if (sel) sel.focus();
    }
  } else if (cmd.name === "mode") {
    if (isMobileViewport()) openAcpMobileConfigSheet();
    else {
      const sel = getEl("acp-mode-select");
      if (sel) sel.focus();
    }
  } else if (cmd.name === "clear") {
    acpState.items = [];
    acpState.cardOpenState.clear();
    renderTimelineItems();
  }
}

export function openAcpSlashSheet() {
  const matches = mergeSlashCommands(acpState.slashCommands, "", {
    supportsFork: Boolean(acpState.snapshot && acpState.snapshot.supports_fork_session),
  });
  openSlashSheet(matches, executeSlashCommand);
}

function extractMentionToken(value, selectionStart, selectionEnd) {
  if (typeof value !== "string" || selectionStart == null || selectionStart !== selectionEnd) {
    return null;
  }
  let wordStart = selectionStart;
  while (wordStart > 0 && !/\s/.test(value[wordStart - 1])) {
    wordStart -= 1;
  }
  if (value[wordStart] !== "@") return null;
  return {
    start: wordStart,
    end: selectionStart,
    query: value.slice(wordStart + 1, selectionStart),
  };
}

function getSlashMatches(query) {
  return mergeSlashCommands(acpState.slashCommands, query, {
    supportsFork: Boolean(acpState.snapshot && acpState.snapshot.supports_fork_session),
  });
}

function applyMentionSelection(filePath) {
  const input = getEl("acp-composer-input");
  const range = acpState.mentionRange;
  if (!input || !filePath || !range) {
    hideSlashPopup();
    return;
  }
  const start = Math.max(0, Math.min(range.start, input.value.length));
  const end = Math.max(start, Math.min(range.end, input.value.length));
  const token = `@${filePath} `;
  input.value = input.value.slice(0, start) + token + input.value.slice(end);
  hideSlashPopup();
  input.focus();
  input.setSelectionRange(start + token.length, start + token.length);
  autoSizeComposer(input);
}

function renderActivePopupSelection() {
  const input = getEl("acp-composer-input");
  const popup = getEl("acp-slash-popup");
  if (!input || !popup) return;
  if (acpState.popupMode === "mention") {
    const matches = acpState.mentionMatches;
    if (matches.length === 0) {
      hideSlashPopup();
      return;
    }
    if (acpState.slashSelectedIdx >= matches.length) acpState.slashSelectedIdx = 0;
    renderMentionPopup(popup, matches, acpState.slashSelectedIdx, applyMentionSelection);
    return;
  }
  if (acpState.popupMode === "slash") {
    const matches = getSlashMatches(input.value.slice(1));
    if (matches.length === 0) {
      hideSlashPopup();
      return;
    }
    if (acpState.slashSelectedIdx >= matches.length) acpState.slashSelectedIdx = 0;
    renderSlashPopup(popup, matches, acpState.slashSelectedIdx, executeSlashCommand);
  }
}

function getActivePopupCount() {
  if (acpState.popupMode === "mention") return acpState.mentionMatches.length;
  const input = getEl("acp-composer-input");
  if (acpState.popupMode === "slash" && input) return getSlashMatches(input.value.slice(1)).length;
  return 0;
}

function stepActivePopup(delta) {
  const len = Math.max(1, getActivePopupCount());
  acpState.slashSelectedIdx = (acpState.slashSelectedIdx + delta + len) % len;
  renderActivePopupSelection();
}

function acceptActivePopupSelection() {
  const input = getEl("acp-composer-input");
  if (acpState.popupMode === "mention") {
    const filePath = acpState.mentionMatches[acpState.slashSelectedIdx];
    const range = acpState.mentionRange;
    const liveToken = input ? extractMentionToken(input.value, input.selectionStart, input.selectionEnd) : null;
    if (!filePath || !range || !liveToken || liveToken.start !== range.start || liveToken.end !== range.end) {
      hideSlashPopup();
      return;
    }
    applyMentionSelection(filePath);
    return;
  }
  if (acpState.popupMode === "slash" && input) {
    const matches = getSlashMatches(input.value.slice(1));
    if (matches[acpState.slashSelectedIdx]) {
      executeSlashCommand(matches[acpState.slashSelectedIdx]);
    }
  }
}

async function updateMentionPopup(input, token) {
  const wsId = activeAcpSession()?.workspace_id || store.selectedWorkspaceId || null;
  if (!wsId) {
    hideSlashPopup();
    return;
  }
  hideSlashPopup();
  const reqSeq = acpState.mentionRequestSeq;
  const sid = acpState.sessionId;
  const files = await ensureWorkspaceFileIndex(wsId);
  const activeWsId = activeAcpSession()?.workspace_id || store.selectedWorkspaceId || null;
  if (reqSeq !== acpState.mentionRequestSeq || sid !== acpState.sessionId || activeWsId !== wsId) return;
  const liveToken = extractMentionToken(input.value, input.selectionStart, input.selectionEnd);
  if (!liveToken || liveToken.start !== token.start || liveToken.query !== token.query) return;
  const list = Array.isArray(files) ? files : [];
  let matches;
  if (liveToken.query === "") {
    matches = list.slice(0, MAX_MENTION_RESULTS);
  } else {
    matches = list
      .map((path) => ({ path, score: fuzzyScoreFile(liveToken.query, path) }))
      .filter((entry) => entry.score >= 0)
      .sort((a, b) => b.score - a.score || a.path.length - b.path.length || a.path.localeCompare(b.path))
      .slice(0, MAX_MENTION_RESULTS)
      .map((entry) => entry.path);
  }
  if (matches.length === 0) {
    hideSlashPopup();
    return;
  }
  acpState.popupMode = "mention";
  acpState.mentionMatches = matches;
  acpState.mentionRange = { start: liveToken.start, end: liveToken.end };
  renderActivePopupSelection();
}

function updateSlashPopup() {
  const input = getEl("acp-composer-input");
  const popup = getEl("acp-slash-popup");
  if (!input || !popup) return;
  const val = input.value;
  if (val.startsWith("/") && !val.includes(" ") && !val.includes("\n")) {
    acpState.mentionRequestSeq += 1;
    acpState.popupMode = "slash";
    acpState.mentionMatches = [];
    acpState.mentionRange = null;
    const matches = getSlashMatches(val.slice(1));
    if (matches.length === 0) {
      hideSlashPopup();
      return;
    }
    renderActivePopupSelection();
    return;
  }
  const mentionToken = extractMentionToken(val, input.selectionStart, input.selectionEnd);
  if (mentionToken) {
    updateMentionPopup(input, mentionToken);
    return;
  }
  hideSlashPopup();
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
    acpState.slashSelectedIdx = 0;
    updateSlashPopup();
  });
  input.addEventListener("click", () => {
    updateSlashPopup();
  });
  input.addEventListener("keyup", (ev) => {
    if (ev.key === "ArrowLeft" || ev.key === "ArrowRight" || ev.key === "Home" || ev.key === "End") {
      updateSlashPopup();
    }
  });
  input.addEventListener("keydown", (ev) => {
    const popup = getEl("acp-slash-popup");
    const popupOpen = popup && popup.classList.contains("open");
    if (popupOpen) {
      if (ev.key === "ArrowDown") {
        ev.preventDefault();
        stepActivePopup(1);
        return;
      }
      if (ev.key === "ArrowUp") {
        ev.preventDefault();
        stepActivePopup(-1);
        return;
      }
      if (ev.key === "Escape") {
        ev.preventDefault();
        hideSlashPopup();
        return;
      }
      if ((ev.key === "Tab" || ev.key === "Enter") && getActivePopupCount() > 0) {
        ev.preventDefault();
        acceptActivePopupSelection();
        return;
      }
    }
    if (ev.key === "Enter" && (ev.ctrlKey || ev.metaKey)) {
      ev.preventDefault();
      sendAcpPrompt();
    }
  });
  initAcpMobileKeybar({
    getSessionId: () => acpState.sessionId,
    isSlashPopupOpen: () => {
      const popup = getEl("acp-slash-popup");
      return Boolean(popup && popup.classList.contains("open"));
    },
    stepSlashPopup: (delta) => {
      stepActivePopup(delta);
    },
    hideSlashPopup,
    acceptSlashPopup: () => {
      acceptActivePopupSelection();
    },
    isTurnActive: isAcpTurnActive,
    cancelTurn: cancelAcpPrompt,
    autoSize: autoSizeComposer,
    syncSlashPopup: () => {
      acpState.slashSelectedIdx = 0;
      updateSlashPopup();
    },
  });
  input.addEventListener("paste", (ev) => {
    const items = ev.clipboardData && ev.clipboardData.items ? Array.from(ev.clipboardData.items) : [];
    const imgFiles = items
      .filter((it) => it.kind === "file" && ALLOWED_IMAGE_TYPES.has(it.type))
      .map((it) => it.getAsFile())
      .filter(Boolean);
    if (imgFiles.length > 0) {
      addImageFilesToAcp(imgFiles);
    }
  });
  const fileInput = getEl("acp-image-input");
  if (fileInput && fileInput.dataset.acpBound !== "1") {
    fileInput.dataset.acpBound = "1";
    fileInput.addEventListener("change", () => {
      if (fileInput.files && fileInput.files.length > 0) {
        addImageFilesToAcp(fileInput.files);
      }
      fileInput.value = "";
    });
  }
  const tl = getEl("acp-timeline");
  if (tl && tl.dataset.acpScrollBound !== "1") {
    tl.dataset.acpScrollBound = "1";
    tl.addEventListener("scroll", () => updateJumpLiveVisibility(), { passive: true });
  }
  if (document.body && document.body.dataset.acpKeyBound !== "1") {
    document.body.dataset.acpKeyBound = "1";
    document.addEventListener("keydown", (ev) => {
      if (!isAcpSessionActive()) return;
      const target = ev.target;
      const tag = target && target.tagName ? target.tagName.toUpperCase() : "";
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || (target && target.isContentEditable)) {
        return;
      }
      if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
      if (document.querySelector(".modal-bg.open, #mob-sheet-backdrop.open")) return;
      if (acpState.pendingPermissions.length > 0 && !acpState.permSubmitting) {
        const current = acpState.pendingPermissions[0];
        const opts = Array.isArray(current.options) ? current.options : [];
        if (ev.key === "a" || ev.key === "A") {
          const allowOpt = opts.find((o) => o.kind === "allow_once" || o.kind === "allow_always");
          if (allowOpt) {
            ev.preventDefault();
            replyAcpPermission(current.id, { outcome: "selected", option_id: allowOpt.option_id });
            return;
          }
        } else if (ev.key === "d" || ev.key === "D") {
          ev.preventDefault();
          const denyOpt = opts.find((o) => o.kind === "reject_once" || o.kind === "reject_always");
          if (denyOpt) {
            replyAcpPermission(current.id, { outcome: "selected", option_id: denyOpt.option_id });
          } else {
            replyAcpPermission(current.id, { outcome: "cancelled" });
          }
          return;
        } else if (ev.key === "Escape") {
          ev.preventDefault();
          replyAcpPermission(current.id, { outcome: "cancelled" });
          return;
        }
      }
      if (ev.key === "[") {
        ev.preventDefault();
        jumpAcpTurn(-1);
      } else if (ev.key === "]") {
        ev.preventDefault();
        jumpAcpTurn(1);
      }
    });
  }
  const wrap = input.closest(".acp-composer-wrap");
  if (wrap && wrap.dataset.acpDropBound !== "1") {
    wrap.dataset.acpDropBound = "1";
    wrap.addEventListener("dragover", (ev) => {
      ev.preventDefault();
      wrap.classList.add("drag-over");
    });
    wrap.addEventListener("dragleave", () => {
      wrap.classList.remove("drag-over");
    });
    wrap.addEventListener("drop", (ev) => {
      ev.preventDefault();
      wrap.classList.remove("drag-over");
      if (ev.dataTransfer && ev.dataTransfer.files && ev.dataTransfer.files.length > 0) {
        addImageFilesToAcp(ev.dataTransfer.files);
      }
    });
  }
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
      body.appendChild(renderMessageBubble("user", extractChunkText(p), Array.isArray(p.images) ? p.images : []));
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
