import { el } from "./acp-render.js";

const queuesBySession = new Map();
let nextItemId = 1;

function ensureQueue(sessionId) {
  let q = queuesBySession.get(sessionId);
  if (!q) {
    q = { items: [], paused: false, interruptPending: null };
    queuesBySession.set(sessionId, q);
  }
  return q;
}

export function getSessionQueue(sessionId) {
  if (!sessionId) return { items: [], paused: false, interruptPending: null };
  return ensureQueue(sessionId);
}

export function hasAnyQueuedPrompts() {
  for (const q of queuesBySession.values()) {
    if (q.items.length > 0 || q.interruptPending !== null) return true;
  }
  return false;
}

export function enqueuePrompt(sessionId, text, attachments = []) {
  if (!sessionId) return null;
  const q = ensureQueue(sessionId);
  const item = {
    id: `q-${nextItemId++}`,
    text: String(text || ""),
    attachments: Array.isArray(attachments) ? attachments.slice() : [],
  };
  q.items.push(item);
  return item;
}

export function removeQueuedPrompt(sessionId, itemId) {
  if (!sessionId) return;
  const q = ensureQueue(sessionId);
  q.items = q.items.filter((i) => i.id !== itemId);
}

export function moveQueuedPrompt(sessionId, itemId, delta) {
  if (!sessionId) return;
  const q = ensureQueue(sessionId);
  const idx = q.items.findIndex((i) => i.id === itemId);
  if (idx < 0) return;
  const target = idx + delta;
  if (target < 0 || target >= q.items.length) return;
  const [item] = q.items.splice(idx, 1);
  q.items.splice(target, 0, item);
}

export function unshiftQueuedPrompt(sessionId, text, attachments = []) {
  if (!sessionId) return null;
  const q = ensureQueue(sessionId);
  const item = {
    id: `q-${nextItemId++}`,
    text: String(text || ""),
    attachments: Array.isArray(attachments) ? attachments.slice() : [],
  };
  q.items.unshift(item);
  return item;
}

export function toggleQueuePause(sessionId) {
  if (!sessionId) return false;
  const q = ensureQueue(sessionId);
  q.paused = !q.paused;
  return q.paused;
}

export function pauseQueue(sessionId) {
  if (!sessionId) return;
  ensureQueue(sessionId).paused = true;
}

export function setInterruptPending(sessionId, payload) {
  if (!sessionId) return;
  ensureQueue(sessionId).interruptPending = payload || null;
}

export function consumeInterruptPending(sessionId) {
  if (!sessionId) return null;
  const q = ensureQueue(sessionId);
  const pending = q.interruptPending;
  q.interruptPending = null;
  return pending;
}

export function dequeueNextPrompt(sessionId) {
  if (!sessionId) return null;
  const q = ensureQueue(sessionId);
  if (q.paused || q.items.length === 0) return null;
  return q.items.shift();
}

export function clearSessionQueue(sessionId) {
  if (!sessionId) return;
  const q = ensureQueue(sessionId);
  q.items = [];
  q.interruptPending = null;
  q.paused = false;
}

export function renderQueueTray(container, sessionId, handlers = {}) {
  if (!container) return;
  while (container.firstChild) container.removeChild(container.firstChild);
  const q = getSessionQueue(sessionId);
  if (!sessionId || (q.items.length === 0 && !q.interruptPending)) {
    container.hidden = true;
    return;
  }
  container.hidden = false;

  const hdr = el("div", "acp-queue-hdr");
  const countText = q.items.length > 0
    ? `Queue (${q.items.length})${q.paused ? " · Paused" : ""}`
    : "Interrupt pending…";
  hdr.appendChild(el("span", "acp-queue-title", countText));

  const hdrActions = el("div", "acp-queue-hdr-actions");
  if (q.interruptPending) {
    const cancelInt = el("button", "xs-btn", "Cancel Interrupt");
    cancelInt.type = "button";
    cancelInt.addEventListener("click", () => {
      const pending = consumeInterruptPending(sessionId);
      if (pending) {
        unshiftQueuedPrompt(sessionId, pending.text, pending.attachments);
      }
      if (handlers.onChange) handlers.onChange();
    });
    hdrActions.appendChild(cancelInt);
  }
  if (q.items.length > 0) {
    const pauseBtn = el("button", "xs-btn", q.paused ? "▶ Resume" : "⏸ Pause");
    pauseBtn.type = "button";
    pauseBtn.addEventListener("click", () => {
      const paused = toggleQueuePause(sessionId);
      if (handlers.onChange) handlers.onChange();
      if (!paused && handlers.onResume) handlers.onResume();
    });
    hdrActions.appendChild(pauseBtn);
    const clearBtn = el("button", "xs-btn", "Clear");
    clearBtn.type = "button";
    clearBtn.addEventListener("click", () => {
      clearSessionQueue(sessionId);
      if (handlers.onChange) handlers.onChange();
    });
    hdrActions.appendChild(clearBtn);
  }
  hdr.appendChild(hdrActions);
  container.appendChild(hdr);

  if (q.interruptPending) {
    const intRow = el("div", "acp-queue-item interrupting");
    const preview = q.interruptPending.text
      ? q.interruptPending.text.replace(/\s+/g, " ").slice(0, 100)
      : `${(q.interruptPending.attachments || []).length} attachment(s)`;
    intRow.appendChild(el("span", "acp-queue-badge", "Next"));
    intRow.appendChild(el("span", "acp-queue-text", preview));
    container.appendChild(intRow);
  }

  q.items.forEach((item, idx) => {
    const row = el("div", "acp-queue-item");
    const textPreview = item.text
      ? item.text.replace(/\s+/g, " ").slice(0, 120)
      : `${item.attachments.length} attachment(s)`;
    row.appendChild(el("span", "acp-queue-idx", `#${idx + 1}`));
    const span = el("span", "acp-queue-text", textPreview);
    span.title = item.text || textPreview;
    row.appendChild(span);

    const btns = el("div", "acp-queue-item-actions");
    const up = el("button", "xs-btn", "↑");
    up.type = "button";
    up.title = "Move up";
    up.setAttribute("aria-label", "Move queued prompt up");
    up.disabled = idx === 0;
    up.addEventListener("click", () => {
      moveQueuedPrompt(sessionId, item.id, -1);
      if (handlers.onChange) handlers.onChange();
    });
    const down = el("button", "xs-btn", "↓");
    down.type = "button";
    down.title = "Move down";
    down.setAttribute("aria-label", "Move queued prompt down");
    down.disabled = idx === q.items.length - 1;
    down.addEventListener("click", () => {
      moveQueuedPrompt(sessionId, item.id, 1);
      if (handlers.onChange) handlers.onChange();
    });
    const edit = el("button", "xs-btn", "Edit");
    edit.type = "button";
    edit.setAttribute("aria-label", "Edit queued prompt");
    edit.addEventListener("click", () => {
      if (handlers.onEdit) handlers.onEdit(item);
    });
    const del = el("button", "xs-btn", "✕");
    del.type = "button";
    del.title = "Remove from queue";
    del.setAttribute("aria-label", "Remove queued prompt");
    del.addEventListener("click", () => {
      removeQueuedPrompt(sessionId, item.id);
      if (handlers.onChange) handlers.onChange();
    });
    btns.appendChild(up);
    btns.appendChild(down);
    btns.appendChild(edit);
    btns.appendChild(del);
    row.appendChild(btns);
    container.appendChild(row);
  });
}
