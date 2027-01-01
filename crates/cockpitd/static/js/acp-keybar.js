const MAX_PROMPT_HISTORY = 50;
const REPEAT_DELAY_MS = 350;
const REPEAT_INTERVAL_MS = 60;

const historyBySession = new Map();
let historyIdx = -1;
let historyDraft = "";
let shiftArmed = false;
let repeatDelayTimer = null;
let repeatIntervalTimer = null;

export function recordPromptHistory(sessionId, text) {
  const clean = typeof text === "string" ? text.trim() : "";
  if (!sessionId || !clean) return;
  let list = historyBySession.get(sessionId);
  if (!list) {
    list = [];
    historyBySession.set(sessionId, list);
  }
  if (list[list.length - 1] !== clean) {
    list.push(clean);
    if (list.length > MAX_PROMPT_HISTORY) {
      list.shift();
    }
  }
  resetPromptHistoryCursor();
}

export function resetPromptHistoryCursor() {
  historyIdx = -1;
  historyDraft = "";
}

function stopRepeat() {
  if (repeatDelayTimer !== null) {
    clearTimeout(repeatDelayTimer);
    repeatDelayTimer = null;
  }
  if (repeatIntervalTimer !== null) {
    clearInterval(repeatIntervalTimer);
    repeatIntervalTimer = null;
  }
}

function syncShiftButton() {
  const btn = document.getElementById("acp-mob-shift");
  if (btn) btn.classList.toggle("ctrl-armed", shiftArmed);
}

function getCursorEndpoints(input) {
  const start = input.selectionStart ?? input.value.length;
  const end = input.selectionEnd ?? input.value.length;
  const dir = input.selectionDirection || "forward";
  if (dir === "backward") {
    return { anchor: end, head: start };
  }
  return { anchor: start, head: end };
}

function moveCursor(input, targetPos) {
  const clamped = Math.max(0, Math.min(input.value.length, targetPos));
  input.focus();
  if (shiftArmed) {
    const { anchor } = getCursorEndpoints(input);
    if (clamped < anchor) {
      input.setSelectionRange(clamped, anchor, "backward");
    } else {
      input.setSelectionRange(anchor, clamped, "forward");
    }
    return;
  }
  input.setSelectionRange(clamped, clamped);
}

function insertTextAtCursor(input, text, callbacks) {
  const start = input.selectionStart ?? input.value.length;
  const end = input.selectionEnd ?? input.value.length;
  input.value = input.value.slice(0, start) + text + input.value.slice(end);
  input.focus();
  const nextPos = start + text.length;
  input.setSelectionRange(nextPos, nextPos);
  if (shiftArmed) {
    shiftArmed = false;
    syncShiftButton();
  }
  callbacks.autoSize(input);
  callbacks.syncSlashPopup();
}

function findLineBounds(value, pos) {
  const lineStart = value.lastIndexOf("\n", Math.max(0, pos - 1)) + 1;
  const nextNl = value.indexOf("\n", pos);
  const lineEnd = nextNl === -1 ? value.length : nextNl;
  return { lineStart, lineEnd };
}

function stepVerticalOrHistory(input, delta, callbacks) {
  if (callbacks.isSlashPopupOpen()) {
    callbacks.stepSlashPopup(delta);
    return;
  }
  const value = input.value;
  const { head } = getCursorEndpoints(input);
  const { lineStart, lineEnd } = findLineBounds(value, head);
  const col = head - lineStart;

  if (delta < 0 && lineStart > 0) {
    const prevEnd = lineStart - 1;
    const prevStart = value.lastIndexOf("\n", Math.max(0, prevEnd - 1)) + 1;
    const prevLen = prevEnd - prevStart;
    moveCursor(input, prevStart + Math.min(col, prevLen));
    return;
  }

  if (delta > 0 && lineEnd < value.length) {
    const nextStart = lineEnd + 1;
    const nextNl = value.indexOf("\n", nextStart);
    const nextEnd = nextNl === -1 ? value.length : nextNl;
    const nextLen = nextEnd - nextStart;
    moveCursor(input, nextStart + Math.min(col, nextLen));
    return;
  }

  const sid = callbacks.getSessionId();
  const list = sid ? historyBySession.get(sid) : null;
  if (!list || list.length === 0) return;

  if (delta < 0) {
    if (historyIdx === -1) {
      historyDraft = value;
      historyIdx = list.length - 1;
    } else if (historyIdx > 0) {
      historyIdx -= 1;
    } else {
      return;
    }
    input.value = list[historyIdx];
    input.focus();
    const pos = input.value.length;
    input.setSelectionRange(pos, pos);
    callbacks.autoSize(input);
    callbacks.syncSlashPopup();
    return;
  }

  if (historyIdx === -1) return;
  if (historyIdx < list.length - 1) {
    historyIdx += 1;
    input.value = list[historyIdx];
  } else {
    historyIdx = -1;
    input.value = historyDraft;
  }
  input.focus();
  const pos = input.value.length;
  input.setSelectionRange(pos, pos);
  callbacks.autoSize(input);
  callbacks.syncSlashPopup();
}

function handleActionKey(key, input, callbacks) {
  if (key === "shift") {
    shiftArmed = !shiftArmed;
    syncShiftButton();
    input.focus();
    return;
  }
  if (key === "esc") {
    if (callbacks.isSlashPopupOpen()) {
      callbacks.hideSlashPopup();
    } else if (callbacks.isTurnActive()) {
      callbacks.cancelTurn();
    } else if (shiftArmed) {
      shiftArmed = false;
      syncShiftButton();
    }
    input.focus();
    return;
  }
  if (key === "tab") {
    if (callbacks.isSlashPopupOpen()) {
      callbacks.acceptSlashPopup();
    } else {
      insertTextAtCursor(input, "  ", callbacks);
    }
    return;
  }
  if (key === "up") {
    stepVerticalOrHistory(input, -1, callbacks);
    return;
  }
  if (key === "down") {
    stepVerticalOrHistory(input, 1, callbacks);
    return;
  }
  if (key === "left") {
    const { head } = getCursorEndpoints(input);
    moveCursor(input, head - 1);
    if (typeof callbacks.syncSlashPopup === "function") callbacks.syncSlashPopup();
    return;
  }
  if (key === "right") {
    const { head } = getCursorEndpoints(input);
    moveCursor(input, head + 1);
    if (typeof callbacks.syncSlashPopup === "function") callbacks.syncSlashPopup();
    return;
  }
  if (key === "home") {
    const { head } = getCursorEndpoints(input);
    const { lineStart } = findLineBounds(input.value, head);
    moveCursor(input, lineStart);
    if (typeof callbacks.syncSlashPopup === "function") callbacks.syncSlashPopup();
    return;
  }
  if (key === "end") {
    const { head } = getCursorEndpoints(input);
    const { lineEnd } = findLineBounds(input.value, head);
    moveCursor(input, lineEnd);
    if (typeof callbacks.syncSlashPopup === "function") callbacks.syncSlashPopup();
    return;
  }
  if (key === "undo") {
    input.focus();
    document.execCommand("undo");
    callbacks.autoSize(input);
    callbacks.syncSlashPopup();
  }
}

export function initAcpMobileKeybar(callbacks) {
  const dock = document.getElementById("acp-mob-kb-dock");
  const primary = document.getElementById("acp-touch-bar");
  const extra = document.getElementById("acp-touch-bar-extra");
  if (!dock || !primary || primary.dataset.acpKeybarBound === "1") return;
  primary.dataset.acpKeybarBound = "1";

  const onPointerDown = (ev) => {
    const btn = ev.target && ev.target.closest ? ev.target.closest("button") : null;
    if (!btn) return;
    const expandAttr = btn.getAttribute("data-acp-expand");
    const insertAttr = btn.getAttribute("data-acp-insert");
    const keyAttr = btn.getAttribute("data-acp-key");
    if (!expandAttr && insertAttr === null && !keyAttr) return;

    ev.preventDefault();
    const input = document.getElementById("acp-composer-input");
    if (!input) return;

    if (expandAttr) {
      const expanded = dock.classList.toggle("expanded");
      btn.setAttribute("aria-expanded", expanded ? "true" : "false");
      btn.textContent = expanded ? "－" : "＋";
      input.focus();
      return;
    }

    if (insertAttr !== null) {
      insertTextAtCursor(input, insertAttr, callbacks);
      return;
    }

    handleActionKey(keyAttr, input, callbacks);
    if (keyAttr === "left" || keyAttr === "right") {
      stopRepeat();
      repeatDelayTimer = setTimeout(() => {
        repeatIntervalTimer = setInterval(() => {
          handleActionKey(keyAttr, input, callbacks);
        }, REPEAT_INTERVAL_MS);
      }, REPEAT_DELAY_MS);
    }
  };

  primary.addEventListener("pointerdown", onPointerDown);
  if (extra) {
    extra.addEventListener("pointerdown", onPointerDown);
  }
  const clearEvents = ["pointerup", "pointercancel", "pointerleave"];
  for (const evName of clearEvents) {
    primary.addEventListener(evName, stopRepeat);
    if (extra) extra.addEventListener(evName, stopRepeat);
  }
  window.addEventListener("blur", stopRepeat);
}
