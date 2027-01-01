import { getSavedMobileFontSize, isMobileViewport, store } from "./state.js";
import { ACP_LIFECYCLE_TIMEOUT_MS, api, getActiveSession, getActiveWorkspace, reconnectEventStream, refreshState, saveNavCtxId, setClientSession, setStatus, switchToSession } from "./api.js";
import { setMobilePane } from "./app.js";
import { openFileInSession } from "./editor.js";
import { isMediaPath } from "./files.js";
import { escapeHtml } from "./utils.js";
import { flushUnsavedEditorChanges } from "./split-markdown.js";
import { insertPathIntoAcpComposer, isAcpSessionActive, onAcpSessionChanged, openAcpTranscriptModal } from "./acp.js";

// --- xterm.js Initialization ---
function openSafeExternalLink(ev, uri) {
  if (!ev || (!ev.ctrlKey && !ev.metaKey)) return;
  try {
    const parsed = new URL(uri);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return;
    window.open(parsed.href, "_blank", "noopener,noreferrer");
  } catch (_) {}
}

store.term = new window.Terminal({
  cursorBlink: true,
  fontSize: isMobileViewport() ? getSavedMobileFontSize() : 13,
  lineHeight: isMobileViewport() ? 1.18 : 1.0,
  fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
  theme: { background: '#010409', foreground: '#e6edf3', cursor: '#58a6ff' },
  scrollback: 5000,
  linkHandler: {
    activate: openSafeExternalLink,
  },
});
store.fitAddon = new window.FitAddon.FitAddon();
store.term.loadAddon(store.fitAddon);
if (window.WebLinksAddon && window.WebLinksAddon.WebLinksAddon) {
  store.term.loadAddon(new window.WebLinksAddon.WebLinksAddon(openSafeExternalLink));
}
store.term.open(document.getElementById("xterm-container"));

// Terminal Ctrl+Click workspace file link provider (supports path, ./path, path:line, path:line:col)
export async function openTerminalFileLink(rawToken) {
  const wsObj = getActiveWorkspace();
  if (!wsObj || !rawToken) return false;
  const m = /^(.+?)(?::(\d+)(?::(\d+))?)?$/.exec(rawToken.trim());
  if (!m) return false;
  let rel = m[1].replace(/^\.\//, "");
  const lineNum = m[2] ? parseInt(m[2], 10) : 0;
  const colNum = m[3] ? parseInt(m[3], 10) : 1;
  if (wsObj.root_path && rel.startsWith(wsObj.root_path + "/")) {
    rel = rel.slice(wsObj.root_path.length + 1);
  }
  if (!rel || rel.startsWith("/") || rel.includes("..")) return false;
  const title = rel.split("/").pop() || rel;
  try {
    // Verify file exists inside workspace before creating a tab (prevents orphaned tabs on false positives like application/json)
    const probeUrl = isMediaPath(rel)
      ? `/api/v1/workspaces/${wsObj.id}/file/raw?path=${encodeURIComponent(rel)}`
      : `/api/v1/workspaces/${wsObj.id}/file?path=${encodeURIComponent(rel)}`;
    const probe = await fetch(probeUrl, { method: isMediaPath(rel) ? "HEAD" : "GET", cache: "no-store" });
    if (!probe.ok) return false;
    await openFileInSession(wsObj.id, rel, title);
    if (lineNum > 0 && store.monacoReady && store.monacoEditor) {
      store.monacoEditor.revealLineInCenter(lineNum);
      store.monacoEditor.setPosition({ lineNumber: lineNum, column: Math.max(1, colNum) });
      store.monacoEditor.focus();
    }
    return true;
  } catch (_) {
    return false;
  }
}

if (typeof store.term.registerLinkProvider === "function") {
  const FILE_LINK_RE = /(?<![A-Za-z0-9_:/.-])(?:\.\/)?(?:[A-Za-z0-9_.-]+\/)+[A-Za-z0-9_.-]+(?::\d+(?::\d+)?)?|(?<![A-Za-z0-9_:/.-])[A-Za-z0-9_.-]+\.(?:rs|ts|tsx|js|jsx|py|md|toml|json|ya?ml|html|css|sh|txt|go|sql|png|jpe?g|gif|webp|svg|bmp|ico|avif|pdf)(?::\d+(?::\d+)?)?/g;
  store.term.registerLinkProvider({
    provideLinks(bufferLineNumber, callback) {
      const line = store.term.buffer.active.getLine(bufferLineNumber - 1);
      if (!line) { callback(undefined); return; }
      const text = line.translateToString(true);
      const links = [];
      FILE_LINK_RE.lastIndex = 0;
      let match;
      while ((match = FILE_LINK_RE.exec(text)) !== null) {
        const token = match[0];
        if (token.startsWith("http://") || token.startsWith("https://")) continue;
        const startX = match.index + 1;
        const endX = startX + token.length - 1;
        links.push({
          range: { start: { x: startX, y: bufferLineNumber }, end: { x: endX, y: bufferLineNumber } },
          text: token,
          activate(ev, linkText) {
            if (!ev || (!ev.ctrlKey && !ev.metaKey)) return;
            openTerminalFileLink(linkText);
          },
        });
      }
      callback(links.length ? links : undefined);
    },
  });
}
// GPU-accelerated WebGL terminal renderer (same as ttyd) with safe fallback if unavailable.
if (window.WebglAddon && window.WebglAddon.WebglAddon) {
  try {
    const webglAddon = new window.WebglAddon.WebglAddon();
    webglAddon.onContextLoss(() => {
      try { webglAddon.dispose(); } catch (_) {}
    });
    store.term.loadAddon(webglAddon);
  } catch (_) {}
}
store.fitAddon.fit();

export function setMobileCtrlArmed(armed) {
  store.mobileCtrlArmed = armed;
  const btn = document.getElementById("btn-mob-ctrl");
  if (btn) btn.classList.toggle("ctrl-armed", armed);
}

export function setMobileAltArmed(armed) {
  store.mobileAltArmed = armed;
  const btn = document.getElementById("btn-mob-alt");
  if (btn) btn.classList.toggle("ctrl-armed", armed);
  const dock = document.getElementById("mob-kb-dock");
  const exp = document.getElementById("btn-mob-expand");
  if (exp) exp.classList.toggle("has-armed", Boolean(armed && dock && !dock.classList.contains("expanded")));
}

export function setMobileDockExpanded(expanded) {
  const dock = document.getElementById("mob-kb-dock");
  const exp = document.getElementById("btn-mob-expand");
  if (!dock || !exp) return;
  const next = Boolean(expanded);
  dock.classList.toggle("expanded", next);
  exp.textContent = next ? "▾" : "＋";
  exp.setAttribute("aria-expanded", next ? "true" : "false");
  exp.classList.toggle("has-armed", Boolean(store.mobileAltArmed && !next));
  requestAnimationFrame(() => {
    syncMobileKeyboardCursorOffset();
    if (next && document.documentElement.classList.contains("kb-open")) {
      store.term.scrollToBottom();
    }
  });
}

store.term.onData((data) => {
  if (!store.ws || store.ws.readyState !== WebSocket.OPEN) return;
  if ((store.mobileCtrlArmed || store.mobileAltArmed) && data.length === 1) {
    const useCtrl = store.mobileCtrlArmed;
    const useAlt = store.mobileAltArmed;
    if (useCtrl) setMobileCtrlArmed(false);
    if (useAlt) setMobileAltArmed(false);
    let out = data;
    if (useCtrl) {
      const code = data.toUpperCase().charCodeAt(0);
      if (code >= 64 && code <= 95) {
        out = String.fromCharCode(code - 64);
      }
    }
    if (useAlt) {
      out = `\x1b${out}`;
    }
    store.ws.send(out);
    return;
  }
  store.ws.send(data);
});


export function syncMobileKeyboardCursorOffset() {
  if (!document.documentElement.classList.contains("kb-open")) {
    document.documentElement.style.setProperty("--xterm-kb-offset", "0px");
    return;
  }
  const wrap = document.getElementById("xterm-wrap");
  const cont = document.getElementById("xterm-container");
  const wrapH = wrap ? wrap.clientHeight : 0;
  const contH = cont ? cont.clientHeight : 0;
  if (wrapH <= 0 || contH <= wrapH) {
    document.documentElement.style.setProperty("--xterm-kb-offset", "0px");
    return;
  }
  const rows = Math.max(1, store.term.rows || 24);
  const cursorY = store.term.buffer.active.cursorY || 0;
  const cellH = contH / rows;
  const cursorBottomPx = (cursorY + 1) * cellH;
  const offset = Math.max(0, Math.min(contH - wrapH, Math.ceil(cursorBottomPx + cellH - wrapH)));
  document.documentElement.style.setProperty("--xterm-kb-offset", `${-offset}px`);
}

export function updateTerminalLivePill() {
  const pill = document.getElementById("btn-term-live");
  if (!pill) return;
  const buf = store.term.buffer.active;
  const scrolledUp = store.inTmuxHistoryScroll || (buf.viewportY < buf.baseY - 1);
  pill.classList.toggle("visible", scrolledUp);
}
store.term.onScroll(updateTerminalLivePill);
store.term.onCursorMove(syncMobileKeyboardCursorOffset);
store.term.onWriteParsed(() => {
  updateTerminalLivePill();
  syncMobileKeyboardCursorOffset();
});

export function jumpTerminalToLive() {
  if (store.inTmuxHistoryScroll && store.ws && store.ws.readyState === WebSocket.OPEN) {
    // Exit tmux copy-mode safely via server-side cancel (never sends literal "q" to prompts).
    store.ws.send(JSON.stringify({ type: "exit_scroll" }));
  }
  store.inTmuxHistoryScroll = false;
  store.term.scrollToBottom();
  updateTerminalLivePill();
}

// Crisp, zero-lag mobile touch-scrolling for BOTH tmux mouse mode (SGR wheel) and normal scrollback.
// Note: Never run an inertia burst over tmux/network — bursting wheel events queues full-screen
// PTY redraws over Tailscale and causes laggy overshoot.
(function setupMobileTerminalTouchScroll() {
  const el = document.getElementById("xterm-container");
  if (!el) return;
  let lastY = null;
  let startY = null;
  let lastTs = 0;
  let velocity = 0; // EMA px/ms
  let lastTouch = null;
  let accumY = 0;
  let totalMoved = 0;
  let scrollRaf = null;
  let pinchStartDist = null;
  let pinchStartFont = 11;
  let zoomToastTimer = null;
  const TMUX_STEP_PX = 36;
  const NORMAL_STEP_PX = 13;

  function speedMultiplier(absVelPxPerMs) {
    // 1x for slow careful reading (<0.35 px/ms), ramping smoothly up to 5.5x on fast swipes.
    if (absVelPxPerMs <= 0.35) return 1;
    const extra = (absVelPxPerMs - 0.35) * 3.2;
    return Math.min(5.5, 1 + extra);
  }

  function touchDist(t1, t2) {
    return Math.hypot(t1.clientX - t2.clientX, t1.clientY - t2.clientY);
  }

  function showZoomToast(px) {
    const toast = document.getElementById("mob-zoom-toast");
    if (!toast) return;
    toast.textContent = `${px}px · ${store.term.cols} cols`;
    toast.classList.add("visible");
    if (zoomToastTimer) clearTimeout(zoomToastTimer);
    zoomToastTimer = setTimeout(() => toast.classList.remove("visible"), 900);
  }

  function isTmuxMouseMode() {
    return (
      store.term.buffer.active.type === "alternate" ||
      (store.term.modes && store.term.modes.mouseTrackingMode && store.term.modes.mouseTrackingMode !== "none")
    );
  }

  function touchToCell(touch) {
    const rect = el.getBoundingClientRect();
    const cols = Math.max(1, store.term.cols || 80);
    const rows = Math.max(1, store.term.rows || 24);
    const rx = Math.max(0, Math.min(rect.width - 1, touch.clientX - rect.left));
    const ry = Math.max(0, Math.min(rect.height - 1, touch.clientY - rect.top));
    const col = Math.max(1, Math.min(cols, Math.floor((rx / Math.max(1, rect.width)) * cols) + 1));
    const row = Math.max(1, Math.min(rows, Math.floor((ry / Math.max(1, rect.height)) * rows) + 1));
    return { col, row };
  }

  function flushTouchScroll() {
    scrollRaf = null;
    const useMouseWheel = isTmuxMouseMode();
    const stepPx = useMouseWheel ? TMUX_STEP_PX : NORMAL_STEP_PX;
    const steps = Math.trunc(accumY / stepPx);
    if (steps === 0) return;

    if (useMouseWheel && store.ws && store.ws.readyState === WebSocket.OPEN) {
      const count = Math.min(Math.abs(steps), 36);
      const applied = steps > 0 ? count : -count;
      accumY -= applied * stepPx;
      // Finger drags DOWN (steps > 0) -> scroll UP into history (negative lines).
      // Finger drags UP (steps < 0) -> scroll DOWN toward bottom (positive lines).
      const deltaLines = steps > 0 ? -(count * 3) : (count * 3);
      if (steps > 0) {
        store.inTmuxHistoryScroll = true;
        updateTerminalLivePill();
      }
      // Route scroll via explicit control frame so tmux copy-mode works even during interactive prompts.
      store.ws.send(JSON.stringify({ type: "scroll", lines: deltaLines }));
      if (Math.abs(accumY) >= stepPx) {
        scrollRaf = requestAnimationFrame(flushTouchScroll);
      }
    } else {
      accumY -= steps * stepPx;
      store.term.scrollLines(-steps);
    }
  }

  el.addEventListener("touchstart", (ev) => {
    if (ev.touches.length === 2) {
      lastY = null;
      pinchStartDist = touchDist(ev.touches[0], ev.touches[1]);
      pinchStartFont = store.term.options.fontSize || getSavedMobileFontSize();
      return;
    }
    pinchStartDist = null;
    if (ev.touches.length !== 1) { lastY = null; return; }
    lastTouch = ev.touches[0];
    startY = lastTouch.clientY;
    lastY = startY;
    lastTs = performance.now();
    velocity = 0;
    accumY = 0;
    totalMoved = 0;
  }, { passive: true });

  el.addEventListener("touchmove", (ev) => {
    if (ev.touches.length === 2 && pinchStartDist !== null) {
      ev.preventDefault();
      const ratio = touchDist(ev.touches[0], ev.touches[1]) / Math.max(1, pinchStartDist);
      const nextFont = Math.max(9, Math.min(16, Math.round(pinchStartFont * ratio)));
      if (nextFont !== store.term.options.fontSize) {
        store.term.options.fontSize = nextFont;
        store.fitAddon.fit();
        showZoomToast(nextFont);
      }
      return;
    }
    if (ev.touches.length !== 1 || lastY === null) return;
    const touch = ev.touches[0];
    lastTouch = touch;
    const now = performance.now();
    const dy = touch.clientY - lastY;
    const dt = Math.max(now - lastTs, 1);
    lastY = touch.clientY;
    lastTs = now;
    const instVel = Math.abs(dy) / dt;
    velocity = velocity * 0.55 + instVel * 0.45;
    accumY += dy * speedMultiplier(velocity);
    totalMoved += Math.abs(dy);
    if (totalMoved > 4) {
      // Claim gesture immediately so xterm never processes stray touch selection mid-drag
      ev.preventDefault();
    }
    if (scrollRaf === null && Math.abs(accumY) >= NORMAL_STEP_PX) {
      scrollRaf = requestAnimationFrame(flushTouchScroll);
    }
  }, { passive: false });

  el.addEventListener("touchend", (ev) => {
    if (pinchStartDist !== null && ev.touches.length < 2) {
      pinchStartDist = null;
      const saved = store.term.options.fontSize || 11;
      localStorage.setItem("cockpit.mobFontSize", String(saved));
      fitAndResize(true);
      showZoomToast(saved);
      return;
    }
    if (scrollRaf !== null) {
      cancelAnimationFrame(scrollRaf);
      flushTouchScroll();
    }
    if (totalMoved > 12) {
      ev.preventDefault();
    }
    lastY = null;
    startY = null;
    lastTouch = null;
    accumY = 0;
    totalMoved = 0;
  }, { passive: false });
})();

export function fitAndResize(claim = false) {
  try {
    if (!claim && document.documentElement.classList.contains("kb-open")) return;
    store.fitAddon.fit();
    document.getElementById("term-dims").textContent = `${store.term.cols} × ${store.term.rows}`;
    if (store.ws && store.ws.readyState === WebSocket.OPEN) {
      if (!claim && store.ws._lastCols === store.term.cols && store.ws._lastRows === store.term.rows) {
        return;
      }
      store.ws._lastCols = store.term.cols;
      store.ws._lastRows = store.term.rows;
      store.ws.send(JSON.stringify({ type: "resize", cols: store.term.cols, rows: store.term.rows, claim }));
    }
  } catch (_) {}
}

let termResizeDebounce = null;
new ResizeObserver(() => {
  clearTimeout(termResizeDebounce);
  termResizeDebounce = setTimeout(() => fitAndResize(), 120);
}).observe(document.getElementById("xterm-container"));

function handleTouchBarPointerDown(ev) {
  const expandBtn = ev.target.closest("button[data-expand]");
  if (expandBtn) {
    ev.preventDefault();
    const dock = document.getElementById("mob-kb-dock");
    setMobileDockExpanded(!(dock && dock.classList.contains("expanded")));
    store.term.focus();
    return;
  }
  const ctrlBtn = ev.target.closest("button[data-ctrl]");
  if (ctrlBtn) {
    ev.preventDefault();
    setMobileCtrlArmed(!store.mobileCtrlArmed);
    store.term.focus();
    return;
  }
  const altBtn = ev.target.closest("button[data-alt]");
  if (altBtn) {
    ev.preventDefault();
    setMobileAltArmed(!store.mobileAltArmed);
    store.term.focus();
    return;
  }
  const btn = ev.target.closest("button[data-seq]");
  if (!btn) return;
  ev.preventDefault();
  let seq = btn.dataset.seq
    .replace(/\\x1b/g, "\x1b").replace(/\\x03/g, "\x03")
    .replace(/\\x04/g, "\x04").replace(/\\t/g, "\t").replace(/\\r/g, "\r");
  if (store.mobileAltArmed) {
    setMobileAltArmed(false);
    if (seq === "\x1b[A") seq = "\x1b[1;3A";
    else if (seq === "\x1b[B") seq = "\x1b[1;3B";
    else if (seq === "\x1b[C") seq = "\x1b[1;3C";
    else if (seq === "\x1b[D") seq = "\x1b[1;3D";
    else if (!seq.startsWith("\x1b")) seq = `\x1b${seq}`;
  }
  if (store.ws && store.ws.readyState === WebSocket.OPEN) store.ws.send(seq);
  store.term.focus();
}

document.getElementById("touch-bar").addEventListener("pointerdown", handleTouchBarPointerDown);
const touchBarExtraEl = document.getElementById("touch-bar-extra");
if (touchBarExtraEl) touchBarExtraEl.addEventListener("pointerdown", handleTouchBarPointerDown);


// --- Universal Send File Path to Terminal ---
export function flashSendPathBtn(label) {
  const statusEl = document.getElementById("status-text");
  if (!statusEl) return;
  const prev = statusEl.dataset.prevLabel || statusEl.textContent || "Ready";
  if (!store.sendPathToastTimer) statusEl.dataset.prevLabel = prev;
  statusEl.textContent = label;
  if (store.sendPathToastTimer) clearTimeout(store.sendPathToastTimer);
  store.sendPathToastTimer = setTimeout(() => {
    statusEl.textContent = statusEl.dataset.prevLabel || "Ready";
    delete statusEl.dataset.prevLabel;
    store.sendPathToastTimer = null;
  }, 1500);
}

export function formatShellSafePath(token) {
  const clean = String(token || "").replace(/[\r\n\x00-\x1f\x7f]/g, "");
  if (!clean) return "";
  if (/[\s"'`$\\;|&<>(){}\[\]*?~#!]/.test(clean)) {
    return `'${clean.replace(/'/g, "'\\''")}'`;
  }
  return clean;
}

export function sendPathToTerminal(token) {
  const safe = formatShellSafePath(token);
  if (!safe) return false;
  if (isAcpSessionActive()) {
    insertPathIntoAcpComposer(token);
    flashSendPathBtn("✓ Sent");
    return true;
  }
  const text = `${safe} `;
  if (store.term && store.ws && store.ws.readyState === WebSocket.OPEN) {
    store.term.paste(text);
    store.term.focus();
    flashSendPathBtn("✓ Sent");
    return true;
  }
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(safe).catch(() => {});
    flashSendPathBtn("📋 Copied");
    return true;
  }
  return false;
}

export function getActiveFileTerminalRef() {
  const usePane2 = store.isEditorSplit && store.activeEditorSubpane === 2 && store.pane2FileState && store.pane2FileState.path;
  const fsObj = usePane2 ? store.pane2FileState : store.openFileState;
  const edObj = usePane2 ? store.monacoEditor2 : store.monacoEditor;
  if (!fsObj || !fsObj.path) return null;
  if (fsObj.isSketch && fsObj.previewMode) {
    return fsObj.path.replace(/\.sketch\.json$/i, ".png");
  }
  let ref = fsObj.path;
  if (!fsObj.isBinary && !fsObj.mediaKind && !fsObj.previewMode && store.monacoReady && edObj) {
    const sel = edObj.getSelection();
    if (sel && !sel.isEmpty()) {
      ref += sel.startLineNumber === sel.endLineNumber
        ? `:${sel.startLineNumber}`
        : `:${sel.startLineNumber}-${sel.endLineNumber}`;
    }
  }
  return ref;
}

export function sendActiveFilePathToTerminal() {
  const ref = getActiveFileTerminalRef();
  if (!ref) return false;
  return sendPathToTerminal(ref);
}


// --- Idle Notifications & Attention Badges ---
const NOTIFY_STORAGE_KEY = "cockpit.notifyIdle";

export function isIdleNotificationsEnabled() {
  try {
    return localStorage.getItem(NOTIFY_STORAGE_KEY) !== "0";
  } catch (_) {
    return true;
  }
}

export function updateNotifyToggleUi() {
  const enabled = isIdleNotificationsEnabled();
  const perm = typeof Notification === "undefined" ? "unsupported" : Notification.permission;
  const icon = enabled ? "🔔" : "🔕";
  let label = enabled ? "Idle notifications enabled (click to mute)" : "Idle notifications muted (click to enable)";
  if (perm === "unsupported") {
    label = "Browser notifications unavailable on this origin";
  } else if (perm === "denied") {
    label = "Browser notifications blocked in site settings";
  } else if (enabled && perm === "default") {
    label = "Click to grant browser notification permission (or mute)";
  }
  for (const id of ["btn-notify-toggle", "mob-btn-notify-toggle"]) {
    const btn = document.getElementById(id);
    if (!btn) continue;
    btn.textContent = id === "mob-btn-notify-toggle" ? `${icon} All` : icon;
    btn.title = label;
    btn.classList.toggle("active", enabled);
  }
  syncWebPushSubscription(enabled);
}

let lastSyncedPushState = null;

function urlBase64ToUint8Array(base64String) {
  const padding = "=".repeat((4 - (base64String.length % 4)) % 4);
  const base64 = (base64String + padding).replace(/-/g, "+").replace(/_/g, "/");
  const rawData = window.atob(base64);
  const outputArray = new Uint8Array(rawData.length);
  for (let i = 0; i < rawData.length; i += 1) {
    outputArray[i] = rawData.charCodeAt(i);
  }
  return outputArray;
}

function uint8ArraysEqual(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

export async function syncWebPushSubscription(enabled) {
  if (typeof navigator === "undefined" || !("serviceWorker" in navigator) || !("PushManager" in window)) return;
  if (typeof Notification === "undefined") return;
  if (enabled && Notification.permission !== "granted") return;
  try {
    const reg = await navigator.serviceWorker.ready;
    let existing = await reg.pushManager.getSubscription();
    if (!enabled) {
      if (lastSyncedPushState === "disabled" && !existing) return;
      if (existing) {
        const endpoint = existing.endpoint;
        await existing.unsubscribe().catch(() => {});
        await api("/api/v1/push/unsubscribe", { method: "POST", body: JSON.stringify({ endpoint }) }).catch(() => {});
      }
      lastSyncedPushState = "disabled";
      return;
    }
    const { public_key: publicKey } = await api("/api/v1/push/vapid-key");
    if (!publicKey) return;
    const syncKey = `enabled:${Notification.permission}:${publicKey}`;
    const expectedKeyBytes = urlBase64ToUint8Array(publicKey);
    const existingKeyBytes = existing && existing.options && existing.options.applicationServerKey
      ? new Uint8Array(existing.options.applicationServerKey)
      : null;
    if (lastSyncedPushState === syncKey && existing && uint8ArraysEqual(existingKeyBytes, expectedKeyBytes)) {
      return;
    }
    if (existing && existingKeyBytes && !uint8ArraysEqual(existingKeyBytes, expectedKeyBytes)) {
      const oldEndpoint = existing.endpoint;
      await existing.unsubscribe().catch(() => {});
      await api("/api/v1/push/unsubscribe", { method: "POST", body: JSON.stringify({ endpoint: oldEndpoint }) }).catch(() => {});
      existing = null;
    }
    const sub = existing || await reg.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: expectedKeyBytes,
    });
    const json = sub.toJSON();
    if (json && json.endpoint && json.keys && json.keys.p256dh && json.keys.auth) {
      await api("/api/v1/push/subscribe", {
        method: "POST",
        body: JSON.stringify({ endpoint: json.endpoint, keys: json.keys }),
      });
      lastSyncedPushState = syncKey;
    }
  } catch (_) {
    lastSyncedPushState = null;
  }
}

export async function toggleIdleNotifications() {
  const currentlyEnabled = isIdleNotificationsEnabled();
  if (currentlyEnabled && typeof Notification !== "undefined" && Notification.permission === "default") {
    try {
      const perm = await Notification.requestPermission();
      if (perm === "granted") {
        lastSyncedPushState = null;
        updateNotifyToggleUi();
        return;
      }
    } catch (_) {}
  }
  const next = !currentlyEnabled;
  try {
    localStorage.setItem(NOTIFY_STORAGE_KEY, next ? "1" : "0");
  } catch (_) {}
  if (next && typeof Notification !== "undefined" && Notification.permission === "default") {
    try {
      await Notification.requestPermission();
    } catch (_) {}
  }
  lastSyncedPushState = null;
  updateNotifyToggleUi();
}

export function sessionAttentionBadgeHtml(session) {
  if (!session) return "";
  let out = "";
  if (session.attention === "idle") {
    out += '<span class="sess-idle-badge" title="Session idle / waiting for input">💤</span>';
  } else if (session.attention === "needs_input") {
    out += '<span class="sess-attn-badge" title="Action required">✋</span>';
  }
  if (session.restore_warning) {
    out += `<span class="sess-warn-badge" title="${escapeHtml(session.restore_warning)}">⚠️</span>`;
  }
  return out;
}

export function updateDocumentTitleAttention() {
  const sessions = store.appState.sessions || [];
  const active = getActiveSession();
  const isVisible = document.visibilityState === "visible";
  const count = sessions.filter((s) => {
    const waiting = s.attention === "idle" || s.attention === "needs_input";
    if (!waiting) return false;
    if (isVisible && active && s.id === active.id) return false;
    return true;
  }).length;
  document.title = count > 0 ? `(${count}) Cockpit` : "Cockpit";
}

const activeSessionNotifications = new Map();

function untrackSessionNotification(sessionId, notif) {
  const bucket = activeSessionNotifications.get(sessionId);
  if (!bucket) return;
  bucket.delete(notif);
  if (bucket.size === 0) activeSessionNotifications.delete(sessionId);
}

function trackSessionNotification(sessionId, notif) {
  if (!sessionId || !notif) return;
  let bucket = activeSessionNotifications.get(sessionId);
  if (!bucket) {
    bucket = new Set();
    activeSessionNotifications.set(sessionId, bucket);
  }
  bucket.add(notif);
  notif.addEventListener?.("close", () => untrackSessionNotification(sessionId, notif), { once: true });
  notif.addEventListener?.("error", () => untrackSessionNotification(sessionId, notif), { once: true });
}

export function clearSessionNotifications(sessionId) {
  if (!sessionId) return;
  const bucket = activeSessionNotifications.get(sessionId);
  if (bucket) {
    activeSessionNotifications.delete(sessionId);
    for (const notif of bucket) {
      try { notif.close(); } catch (_) {}
    }
  }
  if (navigator.serviceWorker && typeof navigator.serviceWorker.getRegistration === "function") {
    const idleTag = `cockpit-idle-${sessionId}`;
    const permPrefix = `cockpit-perm-${sessionId}-`;
    navigator.serviceWorker
      .getRegistration()
      .then((reg) => (reg && reg.getNotifications ? reg.getNotifications() : []))
      .then((list) => {
        for (const notif of list) {
          const matchesTag = notif.tag === idleTag || (typeof notif.tag === "string" && notif.tag.startsWith(permPrefix));
          const matchesData = notif.data && notif.data.sessionId === sessionId;
          if (matchesTag || matchesData) {
            try { notif.close(); } catch (_) {}
          }
        }
      })
      .catch(() => {});
  }
}

export function notifySessionAttention(msg) {
  updateDocumentTitleAttention();
  if (!msg || !msg.should_notify) return;
  if (!isIdleNotificationsEnabled()) return;
  if (typeof Notification === "undefined" || Notification.permission !== "granted") return;

  const active = getActiveSession();
  if (document.visibilityState === "visible" && active && active.id === msg.session_id) return;

  let title = `💤 ${msg.name} is idle`;
  let body = "Waiting for new input.";
  if (msg.attention === "needs_input") {
    title = `✋ ${msg.name} needs input`;
    body = "Action required in terminal session.";
  } else if (msg.attention === "working") {
    title = `⚙️ ${msg.name} is working`;
    body = "Agent resumed activity.";
  }
  const opts = {
    body,
    tag: `cockpit-idle-${msg.session_id}`,
    data: { sessionId: msg.session_id },
  };
  const focusSession = () => {
    try { window.focus(); } catch (_) {}
    clearSessionNotifications(msg.session_id);
    setClientSession(msg.session_id);
    const targetSess = (store.appState.sessions || []).find((s) => s.id === msg.session_id);
    if (targetSess) saveNavCtxId(targetSess.workspace_id, targetSess.navigation_context_id);
    setMobilePane("terminal");
    refreshState().catch(() => {});
  };

  try {
    const notif = new Notification(title, opts);
    trackSessionNotification(msg.session_id, notif);
    notif.onclick = focusSession;
  } catch (_) {
    if (navigator.serviceWorker && navigator.serviceWorker.ready) {
      navigator.serviceWorker.ready
        .then((reg) => reg.showNotification(title, opts))
        .catch(() => {});
    }
  }
}

// --- Bottom Session Bar & WebSocket ---
export function renderSessionBar() {
  const bar = document.getElementById("session-bar-pills");
  bar.innerHTML = '<span style="color:var(--muted);font-size:12px;margin-right:4px">Sessions:</span>';
  if (store.appState.sessions.length === 0) {
    const empty = document.createElement("span");
    empty.style.color = "var(--muted)";
    empty.style.fontSize = "12px";
    empty.textContent = "None active";
    bar.appendChild(empty);
  } else {
    const activeLocal = getActiveSession();
    for (const s of store.appState.sessions) {
      const pill = document.createElement("div");
      pill.className = "session-pill" + (activeLocal && s.id === activeLocal.id ? " active" : "");
      pill.dataset.sessionId = s.id;
      const labelPart = s.label ? ` <span style="opacity:0.7">(${escapeHtml(s.label)})</span>` : "";
      const badgePart = sessionAttentionBadgeHtml(s);
      const kindPrefix = s.kind === "acp" ? "✦ " : "";
      const childBadge = s.parent_session_id ? `<span class="ws-sess-child-badge" title="Sub-agent session">↳</span>` : "";
      pill.innerHTML = `<span class="dot ${s.alive ? "ok" : "err"}"></span><span>${childBadge}${kindPrefix}${escapeHtml(s.name)}</span>${badgePart}${labelPart}`;
      pill.onclick = async () => {
        await flushUnsavedEditorChanges();
        setMobilePane("terminal");
        await switchToSession(s.id);
      };
      pill.ondblclick = () => renameSessionById(s.id, s.name);
      bar.appendChild(pill);
    }
  }
  updateDocumentTitleAttention();
  const recBtn = document.getElementById("btn-open-recovery");
  const recList = store.appState.recoverable_sessions || [];
  if (recBtn) {
    if (recList.length > 0) {
      recBtn.style.display = "inline-flex";
      recBtn.textContent = `↺ Restore ${recList.length} session${recList.length === 1 ? "" : "s"}`;
    } else {
      recBtn.style.display = "none";
    }
  }
  const suspBtn = document.getElementById("btn-open-suspended");
  const suspList = store.appState.suspended_sessions || [];
  if (suspBtn) {
    if (suspList.length > 0) {
      suspBtn.style.display = "inline-flex";
      suspBtn.textContent = `⏸ ${suspList.length}`;
    } else {
      suspBtn.style.display = "none";
      closeSuspendedPopover();
    }
  }
  const arcBtn = document.getElementById("btn-open-archive");
  if (arcBtn) {
    const arcCount = store.appState.archive_count || 0;
    arcBtn.textContent = arcCount > 0 ? `📦 Archive (${arcCount})` : "📦 Archive";
  }
  const suspPop = document.getElementById("suspended-popover");
  if (suspPop && suspPop.classList.contains("open")) {
    renderSuspendedPopover();
  }
}

export function openRecoveryModal() {
  const list = store.appState.recoverable_sessions || [];
  const box = document.getElementById("recovery-checklist");
  const errEl = document.getElementById("recovery-modal-err");
  if (errEl) errEl.style.display = "none";
  if (!box) return;
  box.innerHTML = "";
  if (list.length === 0) {
    box.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12.5px">No sessions waiting for recovery.</div>';
  } else {
    const byWs = new Map();
    for (const r of list) {
      if (!byWs.has(r.workspace_id)) byWs.set(r.workspace_id, []);
      byWs.get(r.workspace_id).push(r);
    }
    for (const [wsId, items] of byWs.entries()) {
      const wsObj = (store.appState.workspaces || []).find((w) => w.id === wsId);
      const hdr = document.createElement("div");
      hdr.className = "recovery-ws-hdr";
      hdr.textContent = `📁 ${wsObj ? wsObj.name : "Workspace"}`;
      box.appendChild(hdr);
      for (const r of items) {
        const row = document.createElement("div");
        row.className = "recovery-row";
        const badge = r.can_resume
          ? '<span class="recovery-badge-resume">Resume conversation</span>'
          : r.will_start_fresh
            ? '<span class="recovery-badge-fresh">Fresh start</span>'
            : '<span class="recovery-badge-resume">Reopen</span>';
        const defaultCmd = r.restore_command !== undefined ? r.restore_command : (r.command || "");
        const sub = `${r.working_dir || "Workspace root"}`;
        row.innerHTML = `
          <input type="checkbox" class="recovery-chk" value="${escapeHtml(r.id)}" checked />
          <div class="recovery-row-main">
            <strong style="font-size:12.5px">${escapeHtml(r.name)}${r.label ? ` · ${escapeHtml(r.label)}` : ""}</strong>
            <span class="recovery-row-sub">${escapeHtml(sub)}</span>
            <input type="text" class="recovery-cmd-input" data-session-id="${escapeHtml(r.id)}" value="${escapeHtml(defaultCmd)}" data-default-cmd="${escapeHtml(defaultCmd)}" placeholder="shell" aria-label="Restore command" title="Inspect or edit the restore command before relaunching" />
          </div>
          ${badge}`;
        box.appendChild(row);
      }
    }
  }
  document.getElementById("recovery-modal").classList.add("open");
}

export async function submitRecoverySessions() {
  const btn = document.getElementById("btn-submit-recovery");
  const errEl = document.getElementById("recovery-modal-err");
  const ids = Array.from(document.querySelectorAll("#recovery-checklist .recovery-chk:checked")).map((c) => c.value);
  if (ids.length === 0) {
    document.getElementById("recovery-modal").classList.remove("open");
    return;
  }
  const commandOverrides = {};
  for (const id of ids) {
    const inp = document.querySelector(`#recovery-checklist .recovery-cmd-input[data-session-id="${CSS.escape(id)}"]`);
    if (inp) {
      const val = inp.value.trim();
      const def = (inp.dataset.defaultCmd || "").trim();
      if (val !== def) {
        commandOverrides[id] = val;
      }
    }
  }
  if (btn) btn.disabled = true;
  if (errEl) errEl.style.display = "none";
  try {
    const res = await api("/api/v1/recovery/restore", {
      method: "POST",
      body: JSON.stringify({ session_ids: ids, command_overrides: commandOverrides }),
    });
    if (res && res.restored && res.restored.length > 0) {
      setClientSession(res.restored[0]);
    }
    if (res && res.failed && res.failed.length > 0) {
      if (errEl) {
        errEl.textContent = `Some sessions failed: ${res.failed.map((f) => f.error).join("; ")}`;
        errEl.style.display = "block";
      }
      await refreshState();
    } else {
      document.getElementById("recovery-modal").classList.remove("open");
      await refreshState();
      setMobilePane("terminal");
    }
  } catch (e) {
    if (errEl) {
      errEl.textContent = e.message || "Restore failed";
      errEl.style.display = "block";
    }
  } finally {
    if (btn) btn.disabled = false;
  }
}

export async function discardRecoverySessions() {
  const errEl = document.getElementById("recovery-modal-err");
  try {
    await api("/api/v1/recovery/discard", {
      method: "POST",
      body: JSON.stringify({ session_ids: null }),
    });
    document.getElementById("recovery-modal").classList.remove("open");
    await refreshState();
  } catch (e) {
    if (errEl) {
      errEl.textContent = e.message || "Discard failed";
      errEl.style.display = "block";
    }
  }
}

export async function dismissActiveRestoreWarning() {
  const active = getActiveSession();
  if (!active) return;
  try {
    await api(`/api/v1/sessions/${active.id}/dismiss-warning`, { method: "POST" });
    const warnBar = document.getElementById("term-restore-warning");
    if (warnBar) warnBar.style.display = "none";
    await refreshState();
  } catch (_) {}
}

export async function renameActiveSession() {
  const s = getActiveSession();
  if (s) await renameSessionById(s.id, s.name);
}

export async function renameSessionById(id, currentName) {
  const next = prompt("Rename session:", currentName);
  if (!next || !next.trim() || next.trim() === currentName) return;
  await api(`/api/v1/sessions/${id}`, { method: "PATCH", body: JSON.stringify({ name: next.trim() }) });
  await refreshState();
}

export function updateSessionHeaderControls() {
  const active = getActiveSession();
  const restartBtn = document.getElementById("btn-restart-session");
  const suspBtn = document.getElementById("btn-suspend-session");
  const arcBtn = document.getElementById("btn-archive-session");
  const arcMenuBtn = document.getElementById("btn-archive-menu");
  const settingsBtn = document.getElementById("btn-session-settings");
  if (settingsBtn) settingsBtn.disabled = !active;
  if (arcBtn) arcBtn.disabled = !active;
  if (arcMenuBtn) arcMenuBtn.disabled = !active;
  if (restartBtn) {
    if (!active) {
      restartBtn.disabled = true;
      restartBtn.title = "No active session";
    } else if (active.can_suspend) {
      restartBtn.disabled = false;
      restartBtn.title = "Restart session (suspend & resume with current env)";
    } else if (active.resume_readiness === "missing_resume_id") {
      restartBtn.disabled = true;
      restartBtn.title = "Waiting for agent session ID to be captured before restarting";
    } else {
      restartBtn.disabled = true;
      restartBtn.title = "Configure Resume Argv in ⚙️ Settings to enable Restart";
    }
  }
  if (!suspBtn) return;
  if (!active) {
    suspBtn.disabled = true;
    suspBtn.title = "No active session";
    return;
  }
  if (active.can_suspend) {
    suspBtn.disabled = false;
    suspBtn.title = "Suspend session (stops tmux, frees RAM, keeps context)";
  } else if (active.resume_readiness === "missing_resume_id") {
    suspBtn.disabled = true;
    suspBtn.title = "Waiting for agent session ID to be captured before suspending";
  } else {
    suspBtn.disabled = true;
    suspBtn.title = "Configure Resume Argv in ⚙️ Settings to enable Suspend";
  }
}

export function closeArchiveMenu() {
  const menu = document.getElementById("term-archive-menu");
  if (menu) menu.classList.remove("open");
}

export function toggleArchiveMenu(ev) {
  if (ev) ev.stopPropagation();
  const menu = document.getElementById("term-archive-menu");
  if (menu) menu.classList.toggle("open");
}

export function closeSuspendedPopover() {
  const pop = document.getElementById("suspended-popover");
  if (pop) pop.classList.remove("open");
}

export function toggleSuspendedPopover(ev) {
  if (ev) ev.stopPropagation();
  const pop = document.getElementById("suspended-popover");
  if (!pop) return;
  const opening = !pop.classList.contains("open");
  pop.classList.toggle("open", opening);
  if (opening) renderSuspendedPopover();
}

export function renderSuspendedPopover() {
  const listEl = document.getElementById("suspended-popover-list");
  if (!listEl) return;
  const list = store.appState.suspended_sessions || [];
  listEl.innerHTML = "";
  if (list.length === 0) {
    listEl.innerHTML = '<div style="padding:12px;color:var(--muted);font-size:12px">No suspended sessions.</div>';
    return;
  }
  for (const s of list) {
    const ws = (store.appState.workspaces || []).find((w) => w.id === s.workspace_id);
    const row = document.createElement("div");
    row.className = "suspended-row";
    const main = document.createElement("div");
    main.className = "suspended-row-main";
    const kindPrefix = s.kind === "acp" ? "✦ " : "";
    const subLabel = s.kind === "acp" ? ((s.acp?.command || "").split("/").pop() || "acp") : (s.command || "shell");
    main.innerHTML = `<span class="suspended-row-title">${kindPrefix}${escapeHtml(s.name)}${s.label ? ` · ${escapeHtml(s.label)}` : ""}</span><span class="suspended-row-sub">📁 ${escapeHtml(ws ? ws.name : "Workspace")} · ${escapeHtml(subLabel)}</span>`;
    const actions = document.createElement("div");
    actions.style.cssText = "display:flex;gap:4px;flex-shrink:0";
    if (s.kind === "acp") {
      const viewBtn = document.createElement("button");
      viewBtn.type = "button";
      viewBtn.className = "xs-btn";
      viewBtn.textContent = "📖 View";
      viewBtn.title = "View ACP transcript";
      viewBtn.onclick = () => openAcpTranscriptModal(s.id, s.name, { onResume: () => resumeSuspendedSession(s.id) });
      actions.appendChild(viewBtn);
    }
    const settingsBtn = document.createElement("button");
    settingsBtn.type = "button";
    settingsBtn.className = "xs-btn";
    settingsBtn.textContent = "⚙️";
    settingsBtn.title = "Settings & Env";
    settingsBtn.dataset.action = "open-session-settings-for";
    settingsBtn.dataset.arg = s.id;
    settingsBtn.dataset.arg2 = "suspended";
    settingsBtn.dataset.arg3 = "launch";
    const resBtn = document.createElement("button");
    resBtn.type = "button";
    resBtn.className = "xs-btn primary";
    resBtn.textContent = "▶ Resume";
    resBtn.onclick = () => resumeSuspendedSession(s.id);
    const arcBtn = document.createElement("button");
    arcBtn.type = "button";
    arcBtn.className = "xs-btn";
    arcBtn.textContent = "⏹";
    arcBtn.title = "Move to Archive";
    arcBtn.onclick = () => archiveSessionById(s.id, s.name, true);
    actions.appendChild(settingsBtn);
    actions.appendChild(resBtn);
    actions.appendChild(arcBtn);
    row.appendChild(main);
    row.appendChild(actions);
    listEl.appendChild(row);
  }
}

export async function suspendSessionById(id) {
  try {
    await api(`/api/v1/sessions/${id}/suspend`, { method: "POST" });
    await refreshState();
  } catch (err) {
    const msg = String(err && err.message ? err.message : err);
    if (msg.includes("resume_id_not_captured")) {
      alert("Cannot suspend yet: agent session ID has not been captured yet. Wait a few seconds or check Detect FD Globs in ⚙️ Settings.");
    } else {
      alert(`Suspend failed: ${msg}`);
    }
  }
}

export async function suspendActiveSession() {
  const active = getActiveSession();
  if (!active) return;
  await suspendSessionById(active.id);
}

export async function restartSessionById(id) {
  try {
    const res = await api(`/api/v1/sessions/${id}/restart`, {
      method: "POST",
      timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
    });
    if (res && res.session_id) {
      setClientSession(res.session_id);
    }
    await refreshState();
    setMobilePane("terminal");
  } catch (err) {
    const msg = String(err && err.message ? err.message : err);
    if (msg.includes("resume_id_not_captured")) {
      alert("Cannot restart yet: agent session ID has not been captured yet. Wait a few seconds or check Detect FD Globs in ⚙️ Settings.");
    } else {
      alert(`Restart failed: ${msg}`);
    }
  }
}

export async function restartActiveSession() {
  const active = getActiveSession();
  if (!active) return;
  await restartSessionById(active.id);
}

export async function resumeSuspendedSession(id) {
  closeSuspendedPopover();
  const res = await api(`/api/v1/sessions/${id}/resume`, {
    method: "POST",
    timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
  });
  if (res && res.session_id) {
    setClientSession(res.session_id);
  }
  await refreshState();
  setMobilePane("terminal");
}

export async function archiveSessionById(id, name, skipConfirm = false, activeAttention = null) {
  closeArchiveMenu();
  if (!skipConfirm && (activeAttention === "working" || activeAttention === "needs_input")) {
    if (!confirm(`Session '${name}' is currently ${activeAttention.replace("_", " ")}. Stop & move to Archive?`)) return;
  }
  await api(`/api/v1/sessions/${id}/archive`, { method: "POST" });
  await refreshState();
}

export async function archiveActiveSession() {
  const active = getActiveSession();
  if (!active) return;
  await archiveSessionById(active.id, active.name, false, active.attention);
}

export async function killActiveSession() {
  closeArchiveMenu();
  const active = getActiveSession();
  if (!active || !confirm(`Force Kill session '${active.name}' permanently without archiving?`)) return;
  await api(`/api/v1/sessions/${active.id}`, { method: "DELETE" });
  await refreshState();
}


export function connectWs(sessionId, force = false) {
  if (!force && store.ws && store.ws._sessionId === sessionId && store.ws.readyState === WebSocket.OPEN) return;
  if (!force && store.ws && store.ws._sessionId === sessionId && store.ws.readyState === WebSocket.CONNECTING) {
    const ageMs = Date.now() - (store.ws._createdAt || 0);
    if (ageMs < 4000) return;
  }
  if (store.reconnectTimer) { clearTimeout(store.reconnectTimer); store.reconnectTimer = null; }
  if (store.wsConnectTimer) { clearTimeout(store.wsConnectTimer); store.wsConnectTimer = null; }
  if (store.wsPingTimer) { clearTimeout(store.wsPingTimer); store.wsPingTimer = null; }
  if (store.ws) { store.ws.onclose = null; store.ws.onerror = null; try { store.ws.close(); } catch (_) {} store.ws = null; }

  store.term.reset();
  store.fitAddon.fit();
  const proto = location.protocol === "https:" ? "wss://" : "ws://";
  const claimParam = isMobileViewport() ? "&claim=true" : "";
  const url = `${proto}${location.host}/api/v1/sessions/${sessionId}/ws?cols=${store.term.cols}&rows=${store.term.rows}${claimParam}`;
  const sock = new WebSocket(url);
  sock.binaryType = "arraybuffer";
  sock._sessionId = sessionId;
  sock._createdAt = Date.now();
  store.ws = sock;

  // Never allow a mobile WebSocket to hang forever in CONNECTING after phone sleep.
  store.wsConnectTimer = setTimeout(() => {
    if (store.ws === sock && sock.readyState === WebSocket.CONNECTING) {
      try { sock.close(); } catch (_) {}
    }
  }, 5000);

  sock.onopen = () => {
    if (store.wsConnectTimer) { clearTimeout(store.wsConnectTimer); store.wsConnectTimer = null; }
    store.reconnectDelay = 500;
    setStatus("ok", "Connected");
    sock._lastCols = store.term.cols;
    sock._lastRows = store.term.rows;
    fitAndResize(false);
    if (!isMobileViewport()) store.term.focus();
  };
  sock.onmessage = (ev) => {
    if (typeof ev.data === "string" && ev.data === '{"type":"pong"}') {
      if (store.wsPingTimer) { clearTimeout(store.wsPingTimer); store.wsPingTimer = null; }
      return;
    }
    if (ev.data instanceof ArrayBuffer) store.term.write(new Uint8Array(ev.data));
    else if (typeof ev.data === "string") store.term.write(ev.data);
  };
  sock.onclose = (ev) => {
    if (store.wsConnectTimer) { clearTimeout(store.wsConnectTimer); store.wsConnectTimer = null; }
    if (store.wsPingTimer) { clearTimeout(store.wsPingTimer); store.wsPingTimer = null; }
    if (store.ws === sock) store.ws = null;
    if (ev.code === 4000 || ev.reason === "session_exited") {
      store.term.reset();
      setStatus("ok", "Session exited");
      refreshState();
      return;
    }
    setStatus("err", "Reconnecting...");
    store.reconnectTimer = setTimeout(() => {
      store.reconnectDelay = Math.min(store.reconnectDelay * 1.5, 5000);
      refreshState();
    }, store.reconnectDelay);
  };
}

// --- Bulletproof Mobile Wake-Up / Focus Auto-Restore (Health Probe + Ping/Pong Watchdog) ---
export async function waitForDaemonReachable(maxAttempts = 4) {
  for (let i = 0; i < maxAttempts; i++) {
    try {
      const ctrl = new AbortController();
      const t = setTimeout(() => ctrl.abort(), 2500);
      const res = await fetch("/healthz", { cache: "no-store", signal: ctrl.signal });
      clearTimeout(t);
      if (res.ok) return true;
    } catch (_) {}
    await new Promise((r) => setTimeout(r, 500));
  }
  return false;
}

export async function verifyOrReconnectOnResume(forceImmediately = false) {
  if (store.resumeInFlight) return;
  if (store.resumeRetryTimer) { clearTimeout(store.resumeRetryTimer); store.resumeRetryTimer = null; }
  store.resumeInFlight = true;
  try {
    const hadRetryPending = store.resumeRetryDelay > 2000;
    const hasActiveSess = Boolean(getActiveSession());
    if (forceImmediately || (hasActiveSess && (!store.ws || store.ws.readyState !== WebSocket.OPEN))) {
      setStatus("warn", "Reconnecting to Cockpit…");
    }
    const reachable = await waitForDaemonReachable(3);
    if (!reachable) {
      setStatus("err", "VPN / host unreachable — retrying automatically…");
      store.resumeRetryTimer = setTimeout(() => {
        store.resumeRetryTimer = null;
        if (document.visibilityState === "visible") verifyOrReconnectOnResume(true);
      }, store.resumeRetryDelay);
      store.resumeRetryDelay = Math.min(Math.round(store.resumeRetryDelay * 1.5), 5000);
      return;
    }
    store.resumeRetryDelay = 2000;
    reconnectEventStream(forceImmediately || hadRetryPending);
    await refreshState().catch(() => {});
    const active = getActiveSession();
    if (!active) {
      setStatus("ok", "Ready");
      return;
    }
    if (active.kind === "acp") {
      onAcpSessionChanged(active, true);
      setStatus("ok", "ACP Connected");
      return;
    }

    if (forceImmediately || !store.ws || store.ws.readyState !== WebSocket.OPEN || store.ws._sessionId !== active.id) {
      setStatus("warn", "Reconnecting terminal…");
      connectWs(active.id, true);
      return;
    }

    // Socket claims OPEN: prove it's not a half-open zombie TCP socket via 1.5s ping/pong probe.
    if (store.wsPingTimer) { clearTimeout(store.wsPingTimer); store.wsPingTimer = null; }
    const targetSock = store.ws;
    store.wsPingTimer = setTimeout(() => {
      store.wsPingTimer = null;
      if (store.ws === targetSock) {
        setStatus("err", "Reconnecting...");
        connectWs(active.id, true);
      }
    }, 1500);
    try {
      targetSock.send('{"type":"ping"}');
    } catch (_) {
      if (store.wsPingTimer) { clearTimeout(store.wsPingTimer); store.wsPingTimer = null; }
      connectWs(active.id, true);
    }
  } finally {
    store.resumeInFlight = false;
  }
}

export async function switchAdjacentSession(delta) {
  const sessions = store.appState.sessions || [];
  if (sessions.length <= 1) return;
  await flushUnsavedEditorChanges();
  const active = getActiveSession();
  const idx = active ? sessions.findIndex((s) => s.id === active.id) : 0;
  const baseIdx = idx >= 0 ? idx : 0;
  const nextIdx = (baseIdx + delta + sessions.length) % sessions.length;
  const target = sessions[nextIdx];
  await switchToSession(target.id);
}

document.addEventListener("visibilitychange", () => {
  updateDocumentTitleAttention();
  if (document.visibilityState === "visible") {
    const active = getActiveSession();
    if (active) clearSessionNotifications(active.id);
    verifyOrReconnectOnResume(false);
  }
});
window.addEventListener("focus", () => {
  if (document.visibilityState === "visible") {
    const active = getActiveSession();
    if (active) clearSessionNotifications(active.id);
  }
  verifyOrReconnectOnResume(false);
});
window.addEventListener("pageshow", (ev) => {
  if (ev.persisted) verifyOrReconnectOnResume(true);
});
window.addEventListener("online", () => {
  verifyOrReconnectOnResume(true);
});

