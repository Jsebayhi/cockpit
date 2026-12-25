import { store } from "./state.js";
import { api, getActiveNavContext } from "./api.js";
import { getBrowsingContextById, renderTabs, safeHexColor } from "./editor.js";
import { updateMobileChrome } from "./mobile.js";
import { escapeHtml } from "./modals.js";
import { destroyActiveSketch } from "./sketchpad.js";
import { closeEditorSplit } from "./split-markdown.js";
import { flashSendPathBtn } from "./terminal.js";


export function isLocalhostClient() {
  const h = window.location.hostname;
  return h === "127.0.0.1" || h === "localhost" || h === "::1" || h === "[::1]";
}

export function closeActiveWebTabStream() {
  if (store.activeWebTabResizeTimer) {
    clearTimeout(store.activeWebTabResizeTimer);
    store.activeWebTabResizeTimer = null;
  }
  if (store.activeWebTabResizeObs) {
    try { store.activeWebTabResizeObs.disconnect(); } catch (_) {}
    store.activeWebTabResizeObs = null;
  }
  if (store.activeWebTabCleanup) {
    try { store.activeWebTabCleanup(); } catch (_) {}
    store.activeWebTabCleanup = null;
  }
  if (store.activeWebTabWs) {
    try {
      store.activeWebTabWs.onmessage = null;
      store.activeWebTabWs.onclose = null;
      store.activeWebTabWs.close();
    } catch (_) {}
    store.activeWebTabWs = null;
  }
  store.activeWebTabId = null;
}

export async function launchLocalChromeForWebTab(bctxId, url, expectedTabId) {
  closeActiveWebTabStream();
  store.activeWebTabId = expectedTabId;
  const bctx = getBrowsingContextById(bctxId);
  const bctxName = bctx ? bctx.name : bctxId;
  const statusEl = document.getElementById("web-tab-status-msg");
  const overlay = document.getElementById("web-tab-overlay");
  if (overlay) overlay.style.display = "flex";
  if (statusEl) {
    statusEl.textContent = `Opening Native Chrome (${bctxName} profile) on host desktop...`;
    statusEl.style.color = "var(--muted)";
  }
  const safeUrl = /^https?:\/\//i.test(String(url || "")) ? url : undefined;
  try {
    await api(`/api/v1/browsing-contexts/${encodeURIComponent(bctxId)}/open-local`, {
      method: "POST",
      body: JSON.stringify({ url: safeUrl }),
    });
    if (store.activeWebTabId !== expectedTabId) return;
    if (statusEl) {
      statusEl.textContent = `Active in Native Chrome (${bctxName} profile) — full speed, SSO & editing enabled. Close that Chrome window when finished, then click Resume in Cockpit.`;
      statusEl.style.color = "var(--green)";
    }
  } catch (e) {
    if (store.activeWebTabId !== expectedTabId) return;
    if (statusEl) {
      statusEl.textContent = `⚠️ ${e.message || "Only available from host desktop"}`;
      statusEl.style.color = "var(--amber)";
    }
  }
}

export async function reopenWebTabInContext(tab, newBctxId) {
  const url = tab.payload?.url;
  if (!url || !newBctxId || newBctxId === tab.payload?.browsing_context_id) return;
  const nav = getActiveNavContext();
  if (!nav) return;
  const payload = { kind: "web", url, browsing_context_id: newBctxId };
  try {
    const createdTab = await api(`/api/v1/navigation-contexts/${nav.id}/tabs`, {
      method: "POST",
      body: JSON.stringify({ title: tab.title || "Web Tab", payload }),
    });
    store.appState = await api("/api/v1/state");
    const refreshedNav = getActiveNavContext();
    renderTabs(refreshedNav, refreshedNav?.workspace_id);
    renderWebTabViewer(createdTab);
  } catch (e) {
    flashSendPathBtn(`⚠️ ${e.message || "Failed to switch context"}`);
  }
}

export function writeTextToHostClipboard(text) {
  if (!text) return;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).catch(() => {});
    return;
  }
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0";
  document.body.appendChild(ta);
  ta.select();
  try { document.execCommand("copy"); } catch (_) {}
  ta.remove();
}

export function renderWebTabViewer(tab) {
  if (!tab || !tab.payload || tab.payload.kind !== "web") return;
  if (store.activeWebTabId === tab.id && store.activeWebTabWs && store.activeWebTabWs.readyState <= 1) {
    return;
  }
  closeActiveWebTabStream();
  store.fileLoadSeq++;
  store.openFileState = null;
  store.monacoLoadedFileKey = null;
  store.pendingExternalFile = null;
  const syncBanner = document.getElementById("file-sync-banner");
  if (syncBanner) syncBanner.classList.remove("open");
  if (store.isEditorSplit) closeEditorSplit();
  destroyActiveSketch();
  document.getElementById("editor-empty").style.display = "none";
  const stage = document.getElementById("editor-stage");
  if (stage) stage.style.display = "flex";
  const p1Title = document.getElementById("pane1-title");
  if (p1Title) p1Title.textContent = tab.title || "Web Tab";
  const p1MdBtn = document.getElementById("btn-pane1-md-preview");
  if (p1MdBtn) p1MdBtn.style.display = "none";
  document.getElementById("monaco-host").style.display = "none";
  const md = document.getElementById("md-preview");
  if (md) { md.style.display = "none"; md.srcdoc = ""; }
  const mv = document.getElementById("media-viewer");
  if (mv) { mv.style.display = "none"; mv.innerHTML = ""; }
  const sv = document.getElementById("sketch-viewer");
  if (sv) { sv.style.display = "none"; sv.innerHTML = ""; }
  document.getElementById("btn-md-preview").style.display = "none";
  document.getElementById("btn-save-file").style.display = "none";

  const wv = document.getElementById("web-tab-viewer");
  if (!wv) return;
  store.activeWebTabId = tab.id;
  const bctxId = tab.payload.browsing_context_id;
  const bctx = getBrowsingContextById(bctxId);
  const bctxName = bctx ? bctx.name : bctxId;
  const bctxColor = safeHexColor(bctx && bctx.color);
  let currentUrl = tab.payload.url || "";
  let forceDesktopViewport = false;
  const onLocalhost = isLocalhostClient();

  wv.innerHTML = "";
  const bar = document.createElement("div");
  bar.className = "web-tab-bar";
  const progressBar = document.createElement("div");
  progressBar.className = "web-tab-progress";

  let webTabWs = null;
  const sendWs = (obj) => {
    if (webTabWs && store.activeWebTabWs === webTabWs && webTabWs.readyState === WebSocket.OPEN) {
      webTabWs.send(JSON.stringify(obj));
    }
  };

  const inputSink = document.createElement("textarea");
  inputSink.id = "web-tab-input-sink";
  inputSink.className = "web-tab-input-sink";
  inputSink.autocomplete = "off";
  inputSink.autocapitalize = "off";
  inputSink.spellcheck = false;
  inputSink.setAttribute("aria-label", "Web tab keyboard input");

  const focusWebTab = () => {
    try { inputSink.focus({ preventScroll: true }); } catch (_) { inputSink.focus(); }
    sendWs({ type: "focus" });
  };

  const mkBtn = (txt, title, onClick, id, extraClass, skipRefocus) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "icon-btn" + (extraClass ? ` ${extraClass}` : "");
    b.textContent = txt;
    b.title = title;
    if (id) b.id = id;
    b.onclick = (ev) => {
      onClick(ev);
      if (!skipRefocus) {
        if (window.matchMedia && window.matchMedia("(pointer: fine)").matches) {
          focusWebTab();
        } else {
          sendWs({ type: "focus" });
        }
      }
    };
    return b;
  };

  const backBtn = mkBtn("←", "Back", () => sendWs({ type: "history", action: "back" }));
  backBtn.disabled = true;
  const fwdBtn = mkBtn("→", "Forward", () => sendWs({ type: "history", action: "forward" }), null, "web-tab-desktop-only");
  fwdBtn.disabled = true;
  const reloadBtn = mkBtn("↻", "Reload", () => sendWs({ type: "history", action: "reload" }));

  const urlInput = document.createElement("input");
  urlInput.id = "web-tab-url-bar";
  urlInput.className = "web-tab-url-input";
  urlInput.type = "url";
  urlInput.value = currentUrl;
  urlInput.onkeydown = (ev) => {
    if (ev.key === "Enter") {
      ev.preventDefault();
      let next = urlInput.value.trim();
      if (!next) return;
      if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(next)) {
        next = `https://${next}`;
        urlInput.value = next;
      }
      if (!/^https?:\/\//i.test(next)) {
        flashSendPathBtn("⚠️ Only http:// or https:// URLs are allowed");
        return;
      }
      sendWs({ type: "navigate", url: next });
      focusWebTab();
    }
  };

  // Clickable Browsing Context pill + popover menu
  const pillWrap = document.createElement("div");
  pillWrap.className = "bctx-popover-wrap";
  const pillBtn = document.createElement("button");
  pillBtn.type = "button";
  pillBtn.id = "btn-web-bctx-pill";
  pillBtn.className = "bctx-pill bctx-pill-btn";
  pillBtn.title = `Browsing Context: ${bctxName} — click for options`;
  pillBtn.innerHTML = `<span class="bctx-dot" style="background:${bctxColor}"></span><span>${escapeHtml(bctxName)}</span><span style="opacity:0.65">▾</span>`;

  const popover = document.createElement("div");
  popover.className = "bctx-popover";
  const closePopover = () => popover.classList.remove("open");
  const populatePopover = () => {
    popover.innerHTML = "";
    const actionsHdr = document.createElement("div");
    actionsHdr.className = "bctx-popover-hdr";
    actionsHdr.textContent = "This Web Tab";
    popover.appendChild(actionsHdr);

    if (onLocalhost) {
      const openNative = document.createElement("button");
      openNative.type = "button";
      openNative.id = "btn-web-open-chrome";
      openNative.className = "bctx-popover-item";
      openNative.textContent = `↗ Open in Native Chrome (${bctxName})`;
      openNative.onclick = () => {
        closePopover();
        launchLocalChromeForWebTab(bctxId, currentUrl, tab.id);
      };
      popover.appendChild(openNative);
    }

    const reconnectItem = document.createElement("button");
    reconnectItem.type = "button";
    reconnectItem.className = "bctx-popover-item";
    reconnectItem.textContent = "↻ Reconnect Stream";
    reconnectItem.onclick = () => {
      closePopover();
      if (/^https?:\/\//i.test(currentUrl)) tab.payload.url = currentUrl;
      store.activeWebTabId = null;
      renderWebTabViewer(tab);
    };
    popover.appendChild(reconnectItem);

    const contexts = store.appState.browsing_contexts || [];
    if (contexts.length > 1) {
      const sep = document.createElement("div");
      sep.className = "bctx-popover-sep";
      popover.appendChild(sep);
      const swHdr = document.createElement("div");
      swHdr.className = "bctx-popover-hdr";
      swHdr.textContent = "Reopen in Context";
      popover.appendChild(swHdr);
      for (const c of contexts) {
        if (c.id === bctxId) continue;
        const item = document.createElement("button");
        item.type = "button";
        item.className = "bctx-popover-item";
        item.innerHTML = `<span class="bctx-dot" style="background:${safeHexColor(c.color)}"></span><span>${escapeHtml(c.name)}</span>`;
        item.onclick = () => {
          closePopover();
          reopenWebTabInContext(tab, c.id);
        };
        popover.appendChild(item);
      }
    }
  };
  pillBtn.onclick = (ev) => {
    ev.stopPropagation();
    if (popover.classList.contains("open")) {
      closePopover();
    } else {
      populatePopover();
      popover.classList.add("open");
    }
  };
  pillWrap.append(pillBtn, popover);

  const vpToggleBtn = mkBtn("🖥️", "Toggle Desktop 1280px viewport mode (for Google Slides, etc.)", () => {
    forceDesktopViewport = !forceDesktopViewport;
    vpToggleBtn.textContent = forceDesktopViewport ? "📱" : "🖥️";
    vpToggleBtn.title = forceDesktopViewport ? "Switch back to Mobile viewport" : "Switch to Desktop 1280px viewport";
    sendResize();
  }, "btn-web-vp-mode", "web-tab-mobile-only");

  const kbBtn = mkBtn("⌨️", "Type with mobile keyboard", () => {
    inputSink.focus();
  }, "btn-web-mobile-kb", "web-tab-mobile-only", true);

  bar.append(backBtn, fwdBtn, reloadBtn, urlInput, pillWrap, vpToggleBtn, kbBtn, progressBar);

  const wrap = document.createElement("div");
  wrap.className = "web-tab-canvas-wrap";
  const canvas = document.createElement("canvas");
  canvas.id = "web-tab-canvas";
  canvas.className = "web-tab-canvas";
  canvas.tabIndex = 0;
  const ctx2d = canvas.getContext("2d");

  const popupBar = document.createElement("div");
  popupBar.id = "web-tab-popup-bar";
  popupBar.className = "web-tab-popup-bar";
  const popupLabel = document.createElement("span");
  popupLabel.style.cssText = "overflow:hidden;text-overflow:ellipsis;white-space:nowrap";
  const popupCloseBtn = document.createElement("button");
  popupCloseBtn.type = "button";
  popupCloseBtn.className = "xs-btn";
  popupCloseBtn.textContent = "✕ Close Popup";
  popupCloseBtn.onclick = () => sendWs({ type: "close_popup" });
  popupBar.append(popupLabel, popupCloseBtn);

  const ssoHintBar = document.createElement("div");
  ssoHintBar.id = "web-tab-sso-hint";
  ssoHintBar.style.cssText = "display:none;align-items:center;justify-content:space-between;gap:10px;padding:6px 12px;background:#1f2937;border-bottom:1px solid #30363d;font-size:12px;color:var(--text);flex-wrap:wrap;flex-shrink:0";
  const ssoHintTxt = document.createElement("span");
  ssoHintTxt.textContent = "Google blocks sign-in inside headless browsers. Sign in once using Native Chrome on your desktop, close it, then click Reload.";
  ssoHintBar.appendChild(ssoHintTxt);
  if (onLocalhost) {
    const ssoLocalBtn = document.createElement("button");
    ssoLocalBtn.type = "button";
    ssoLocalBtn.className = "xs-btn";
    ssoLocalBtn.textContent = `↗ Open in Native Chrome (${bctxName})`;
    ssoLocalBtn.onclick = () => launchLocalChromeForWebTab(bctxId, currentUrl, tab.id);
    ssoHintBar.appendChild(ssoLocalBtn);
  }
  const updateSsoHint = (urlStr) => {
    try {
      const host = new URL(urlStr).hostname.toLowerCase();
      const isGoogleAuth = host === "accounts.google.com" || host === "accounts.youtube.com";
      ssoHintBar.style.display = isGoogleAuth ? "flex" : "none";
    } catch (_) {
      ssoHintBar.style.display = "none";
    }
  };
  updateSsoHint(currentUrl);

  const overlay = document.createElement("div");
  overlay.id = "web-tab-overlay";
  overlay.className = "web-tab-overlay";
  const card = document.createElement("div");
  card.className = "web-tab-card";
  card.innerHTML = `<div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
      <strong style="font-size:14px">🌐 ${escapeHtml(tab.title)}</strong>
      <span class="bctx-pill"><span class="bctx-dot" style="background:${bctxColor}"></span>${escapeHtml(bctxName)}</span>
    </div>`;
  const statusMsg = document.createElement("div");
  statusMsg.id = "web-tab-status-msg";
  statusMsg.style.cssText = "font-size:12.5px;color:var(--muted);line-height:1.5";
  statusMsg.textContent = "Connecting to isolated host Chrome...";
  const cardActs = document.createElement("div");
  cardActs.style.cssText = "display:flex;gap:8px;flex-wrap:wrap";
  const retryBtn = document.createElement("button");
  retryBtn.type = "button";
  retryBtn.className = "primary";
  retryBtn.textContent = "↻ Resume in Cockpit";
  retryBtn.onclick = () => {
    if (/^https?:\/\//i.test(currentUrl)) tab.payload.url = currentUrl;
    store.activeWebTabId = null;
    renderWebTabViewer(tab);
  };
  cardActs.append(retryBtn);
  if (onLocalhost) {
    const localBtn = document.createElement("button");
    localBtn.type = "button";
    localBtn.textContent = `↗ Open in Native Chrome (${bctxName})`;
    localBtn.onclick = () => launchLocalChromeForWebTab(bctxId, currentUrl, tab.id);
    cardActs.append(localBtn);
  }
  card.append(statusMsg, cardActs);
  overlay.appendChild(card);

  wrap.append(canvas, inputSink, popupBar, overlay);
  wv.append(bar, ssoHintBar, wrap);
  wv.style.display = "flex";
  updateMobileChrome();

  let remoteW = 1280;
  let remoteH = 800;
  const mapCoords = (ev) => {
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return { x: 0, y: 0 };
    const imgAspect = (canvas.width > 0 && canvas.height > 0)
      ? (canvas.width / canvas.height)
      : (remoteW / Math.max(1, remoteH));
    const boxAspect = rect.width / rect.height;
    let drawW = rect.width;
    let drawH = rect.height;
    let offX = 0;
    let offY = 0;
    if (boxAspect > imgAspect) {
      drawW = rect.height * imgAspect;
      offX = (rect.width - drawW) / 2;
    } else {
      drawH = rect.width / imgAspect;
      offY = (rect.height - drawH) / 2;
    }
    const relX = (ev.clientX - rect.left - offX) / Math.max(1, drawW);
    const relY = (ev.clientY - rect.top - offY) / Math.max(1, drawH);
    return {
      x: Math.max(0, Math.min(remoteW, Math.round(relX * remoteW))),
      y: Math.max(0, Math.min(remoteH, Math.round(relY * remoteH))),
    };
  };

  const keyMods = (ev) => (ev.altKey ? 1 : 0) | (ev.ctrlKey ? 2 : 0) | (ev.metaKey ? 4 : 0) | (ev.shiftKey ? 8 : 0);
  const mapBtn = (b) => (b === 2 ? "right" : b === 1 ? "middle" : "left");
  const btnBit = (b) => (b === 2 ? 2 : b === 1 ? 4 : 1);

  let lastMoveTs = 0;
  let activePointerDown = null;
  let lastClickTs = 0;
  let lastClickX = 0;
  let lastClickY = 0;
  let lastClickBtn = -1;
  let multiClickCount = 1;
  canvas.onpointermove = (ev) => {
    if (ev.pointerType === "touch") return;
    const now = Date.now();
    if (now - lastMoveTs < 24 && !ev.buttons) return;
    lastMoveTs = now;
    const pt = mapCoords(ev);
    sendWs({
      type: "mouse",
      action: "move",
      x: pt.x,
      y: pt.y,
      button: "none",
      buttons: ev.buttons || 0,
      modifiers: keyMods(ev),
    });
  };
  canvas.onpointerdown = (ev) => {
    if (ev.pointerType === "touch") return;
    ev.preventDefault();
    ev.stopPropagation();
    closePopover();
    focusWebTab();
    try { canvas.setPointerCapture(ev.pointerId); } catch (_) {}
    activePointerDown = ev.pointerId;
    const pt = mapCoords(ev);
    const btn = mapBtn(ev.button);
    const mods = keyMods(ev);
    if (ev.button === lastClickBtn && (ev.timeStamp - lastClickTs) < 400 && Math.hypot(ev.clientX - lastClickX, ev.clientY - lastClickY) < 8) {
      multiClickCount = Math.min(3, multiClickCount + 1);
    } else {
      multiClickCount = 1;
    }
    lastClickTs = ev.timeStamp;
    lastClickX = ev.clientX;
    lastClickY = ev.clientY;
    lastClickBtn = ev.button;
    sendWs({ type: "mouse", action: "move", x: pt.x, y: pt.y, button: "none", buttons: 0, modifiers: mods });
    sendWs({
      type: "mouse",
      action: "down",
      x: pt.x,
      y: pt.y,
      button: btn,
      buttons: ev.buttons || btnBit(ev.button),
      click_count: multiClickCount,
      modifiers: mods,
    });
  };
  const finishPointerUp = (ev) => {
    if (ev.pointerType === "touch") return;
    if (activePointerDown === ev.pointerId) {
      try { canvas.releasePointerCapture(ev.pointerId); } catch (_) {}
      activePointerDown = null;
    }
    ev.preventDefault();
    const pt = mapCoords(ev);
    sendWs({
      type: "mouse",
      action: "up",
      x: pt.x,
      y: pt.y,
      button: mapBtn(ev.button),
      buttons: ev.buttons || 0,
      click_count: multiClickCount,
      modifiers: keyMods(ev),
    });
  };
  canvas.onpointerup = finishPointerUp;
  canvas.onpointercancel = finishPointerUp;
  canvas.oncontextmenu = (ev) => ev.preventDefault();
  canvas.onwheel = (ev) => {
    ev.preventDefault();
    const pt = mapCoords(ev);
    sendWs({ type: "wheel", x: pt.x, y: pt.y, delta_x: ev.deltaX, delta_y: ev.deltaY });
  };

  // Mobile touch-pan -> wheel scroll (cumulative >6px threshold), tap -> single click
  let touchStart = null;
  let touchLast = null;
  let touchMoved = false;
  canvas.addEventListener("touchstart", (ev) => {
    if (ev.touches.length !== 1) {
      touchStart = null;
      touchLast = null;
      touchMoved = true;
      return;
    }
    const t = ev.touches[0];
    touchStart = { x: t.clientX, y: t.clientY };
    touchLast = { x: t.clientX, y: t.clientY };
    touchMoved = false;
  }, { passive: true });
  canvas.addEventListener("touchmove", (ev) => {
    if (ev.touches.length !== 1 || !touchLast || !touchStart) return;
    const t = ev.touches[0];
    const totalDist = Math.hypot(t.clientX - touchStart.x, t.clientY - touchStart.y);
    if (totalDist > 6) touchMoved = true;
    const dx = touchLast.x - t.clientX;
    const dy = touchLast.y - t.clientY;
    touchLast = { x: t.clientX, y: t.clientY };
    if (!touchMoved) return;
    const pt = mapCoords(t);
    sendWs({ type: "wheel", x: pt.x, y: pt.y, delta_x: dx * 1.4, delta_y: dy * 1.4 });
  }, { passive: true });
  canvas.addEventListener("touchend", (ev) => {
    if (!touchMoved && touchStart) {
      ev.preventDefault();
      const pt = mapCoords({ clientX: touchStart.x, clientY: touchStart.y });
      sendWs({ type: "focus" });
      sendWs({ type: "mouse", action: "move", x: pt.x, y: pt.y, button: "none", buttons: 0 });
      sendWs({ type: "mouse", action: "down", x: pt.x, y: pt.y, button: "left", buttons: 1, click_count: 1 });
      sendWs({ type: "mouse", action: "up", x: pt.x, y: pt.y, button: "left", buttons: 0, click_count: 1 });
    }
    touchStart = null;
    touchLast = null;
    touchMoved = false;
  }, { passive: false });
  canvas.addEventListener("touchcancel", () => {
    touchStart = null;
    touchLast = null;
    touchMoved = false;
  }, { passive: true });

  // Hidden <textarea> input bridge (native AZERTY, AltGr, dead keys, IME, and HTTP-LAN paste)
  let isComposing = false;
  const pressedCodes = new Set();
  inputSink.onfocus = () => wrap.classList.add("focused");
  inputSink.onblur = () => {
    wrap.classList.remove("focused");
    pressedCodes.clear();
  };
  canvas.onfocus = () => focusWebTab();

  inputSink.addEventListener("compositionstart", () => { isComposing = true; });
  inputSink.addEventListener("compositionend", (ev) => {
    isComposing = false;
    const txt = ev.data || inputSink.value;
    inputSink.value = "";
    if (txt) sendWs({ type: "insert_text", text: txt });
  });
  inputSink.addEventListener("input", () => {
    if (isComposing) return;
    const txt = inputSink.value;
    inputSink.value = "";
    if (txt) sendWs({ type: "insert_text", text: txt });
  });
  inputSink.addEventListener("paste", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    const txt = ev.clipboardData ? ev.clipboardData.getData("text/plain") : "";
    if (txt) sendWs({ type: "insert_text", text: txt });
  });

  const isStandaloneModifier = (key) =>
    key === "Control" || key === "Meta" || key === "Shift" || key === "Alt" || key === "AltGraph";

  const isSpecialKey = (key) =>
    key === "Backspace" || key === "Delete" || key === "Enter" || key === "Tab" || key === "Escape"
    || key.startsWith("Arrow") || key === "Home" || key === "End" || key === "PageUp" || key === "PageDown"
    || key === "Insert" || /^F\d{1,2}$/.test(key);

  inputSink.onkeydown = (ev) => {
    if (isComposing || ev.key === "Process" || ev.key === "Dead" || isStandaloneModifier(ev.key)) return;
    const isAltGr = ev.getModifierState && ev.getModifierState("AltGraph");
    const isCtrlOrMeta = (ev.ctrlKey || ev.metaKey) && !ev.altKey && !isAltGr;
    if (isCtrlOrMeta) {
      const low = ev.key.toLowerCase();
      if (low === "v") return; // Let native paste event fire on inputSink (works on HTTP LAN too!)
      if (low === "c" || low === "x") {
        ev.preventDefault();
        ev.stopPropagation();
        sendWs({ type: "copy", cut: low === "x" });
        return;
      }
      ev.preventDefault();
      ev.stopPropagation();
      pressedCodes.add(ev.code || ev.key);
      sendWs({
        type: "key",
        action: "down",
        key: ev.key,
        code: ev.code,
        modifiers: keyMods(ev),
        key_code: ev.keyCode || 0,
        repeat: ev.repeat,
      });
      return;
    }
    if (isSpecialKey(ev.key)) {
      ev.preventDefault();
      ev.stopPropagation();
      pressedCodes.add(ev.code || ev.key);
      const text = ev.key === "Enter" ? "\r" : undefined;
      sendWs({
        type: "key",
        action: "down",
        key: ev.key,
        code: ev.code,
        text,
        modifiers: keyMods(ev),
        key_code: ev.keyCode || 0,
        repeat: ev.repeat,
      });
    }
  };
  inputSink.onkeyup = (ev) => {
    const k = ev.code || ev.key;
    if (!pressedCodes.delete(k)) return;
    ev.preventDefault();
    ev.stopPropagation();
    sendWs({
      type: "key",
      action: "up",
      key: ev.key,
      code: ev.code,
      modifiers: keyMods(ev),
      key_code: ev.keyCode || 0,
    });
  };

  const sendResize = () => {
    const rect = wrap.getBoundingClientRect();
    const isMobScreen = window.innerWidth <= 768;
    const useMobile = isMobScreen && !forceDesktopViewport;
    const w = forceDesktopViewport
      ? 1280
      : Math.max(320, Math.min(2560, Math.round(rect.width || 1280)));
    const h = forceDesktopViewport
      ? 800
      : Math.max(240, Math.min(2560, Math.round(rect.height || 800)));
    sendWs({
      type: "resize",
      width: w,
      height: h,
      dpr: Math.min(2, window.devicePixelRatio || 1),
      mobile: useMobile,
      ack_frames: true,
    });
  };

  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const wsUrl = `${proto}//${window.location.host}/api/v1/browsing-contexts/${encodeURIComponent(bctxId)}/tabs/${encodeURIComponent(tab.id)}/ws?url=${encodeURIComponent(currentUrl)}`;
  webTabWs = new WebSocket(wsUrl);
  store.activeWebTabWs = webTabWs;

  // Off-main-thread frame decoding with latest-frame coalescing & client frame_ack backpressure
  let decodingFrame = false;
  let pendingFrameMsg = null;
  const decodeNextFrame = async () => {
    if (decodingFrame || !pendingFrameMsg) return;
    decodingFrame = true;
    const msg = pendingFrameMsg;
    pendingFrameMsg = null;
    try {
      if (store.activeWebTabWs !== webTabWs || webTabWs.readyState !== WebSocket.OPEN) return;
      const bin = atob(msg.data);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const blob = new Blob([bytes], { type: "image/jpeg" });
      const bmp = await createImageBitmap(blob);
      try {
        if (store.activeWebTabWs !== webTabWs || webTabWs.readyState !== WebSocket.OPEN) return;
        remoteW = msg.width || remoteW;
        remoteH = msg.height || remoteH;
        if (canvas.width !== bmp.width || canvas.height !== bmp.height) {
          canvas.width = bmp.width || remoteW;
          canvas.height = bmp.height || remoteH;
        }
        ctx2d.drawImage(bmp, 0, 0, canvas.width, canvas.height);
      } finally {
        bmp.close();
      }
      overlay.style.display = "none";
      if (msg.session_id) {
        sendWs({ type: "frame_ack", session_id: msg.session_id });
      }
    } catch (_) {
      if (msg.session_id) sendWs({ type: "frame_ack", session_id: msg.session_id });
    } finally {
      decodingFrame = false;
      if (pendingFrameMsg) decodeNextFrame();
    }
  };

  store.activeWebTabCleanup = () => {
    pendingFrameMsg = null;
  };

  webTabWs.onopen = () => {
    if (store.activeWebTabWs === webTabWs) sendResize();
  };
  webTabWs.onmessage = (ev) => {
    if (store.activeWebTabWs !== webTabWs) return;
    let msg;
    try { msg = JSON.parse(ev.data); } catch { return; }
    if (msg.type === "frame" && msg.data && ctx2d) {
      if (pendingFrameMsg && pendingFrameMsg.session_id) {
        sendWs({ type: "frame_ack", session_id: pendingFrameMsg.session_id });
      }
      pendingFrameMsg = msg;
      decodeNextFrame();
    } else if (msg.type === "navigated" && msg.url) {
      if (/^https?:\/\//i.test(msg.url)) {
        currentUrl = msg.url;
        tab.payload.url = msg.url;
        if (document.activeElement !== urlInput) urlInput.value = msg.url;
        updateSsoHint(msg.url);
      }
    } else if (msg.type === "title" && msg.title) {
      tab.title = msg.title;
      if (p1Title) p1Title.textContent = msg.title;
      const safeTabSel = typeof CSS !== "undefined" && CSS.escape ? CSS.escape(String(tab.id)) : String(tab.id);
      const activeTabEl = document.querySelector(`.tab[data-tab-id="${safeTabSel}"] .tab-title`);
      if (activeTabEl) activeTabEl.textContent = msg.title;
    } else if (msg.type === "loading") {
      progressBar.classList.toggle("loading", !!msg.loading);
    } else if (msg.type === "history_state") {
      backBtn.disabled = !msg.can_go_back;
      fwdBtn.disabled = !msg.can_go_forward;
    } else if (msg.type === "cursor" && msg.cursor) {
      canvas.style.cursor = msg.cursor;
    } else if (msg.type === "clipboard") {
      if (msg.text) {
        writeTextToHostClipboard(msg.text);
        flashSendPathBtn("📋 Copied from Web Tab");
      }
    } else if (msg.type === "popup") {
      if (msg.active) {
        let label = msg.url || "Popup window";
        try { label = new URL(msg.url).host || label; } catch (_) {}
        popupLabel.textContent = `Popup: ${label}`;
        popupBar.classList.add("open");
      } else {
        popupBar.classList.remove("open");
      }
    } else if (msg.type === "status") {
      if (msg.state === "nav_error") {
        flashSendPathBtn(`⚠️ ${msg.message || "Blocked URL"}`);
        return;
      }
      statusMsg.textContent = msg.message || msg.state;
      statusMsg.style.color = msg.state === "error" ? "var(--red)" : "var(--muted)";
      if (msg.state === "error") overlay.style.display = "flex";
    }
  };
  webTabWs.onclose = () => {
    pendingFrameMsg = null;
    progressBar.classList.remove("loading");
    popupBar.classList.remove("open");
    if (store.activeWebTabWs !== webTabWs) return;
    overlay.style.display = "flex";
    if (statusMsg.style.color !== "var(--red)") {
      statusMsg.textContent = "Disconnected from host browser stream.";
      statusMsg.style.color = "var(--muted)";
    }
  };

  if (window.ResizeObserver) {
    store.activeWebTabResizeObs = new ResizeObserver(() => {
      if (store.activeWebTabResizeTimer) clearTimeout(store.activeWebTabResizeTimer);
      store.activeWebTabResizeTimer = setTimeout(() => {
        store.activeWebTabResizeTimer = null;
        if (store.activeWebTabWs === webTabWs && wrap.isConnected) sendResize();
      }, 250);
    });
    store.activeWebTabResizeObs.observe(wrap);
  }
}

