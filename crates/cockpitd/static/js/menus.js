// Unified Overlay, Floating Menu & Escape Dismissal Manager.
// Replaces 5 scattered click/pointerdown/keydown dismissal listeners with a single registry.

import { store } from "./state.js";

const closeCallbacks = {
  fsContextMenu: () => {
    const el = document.getElementById("fs-context-menu");
    if (el) el.classList.remove("open");
    store.fsCtxTarget = null;
    store.fsDeleteArmed = false;
  },
  tabContextMenu: () => {
    const el = document.getElementById("tab-context-menu");
    if (el) el.classList.remove("open");
    store.tabCtxTarget = null;
  },
  webTabModal: () => {
    const el = document.getElementById("web-tab-modal");
    if (el) el.classList.remove("open");
  },
  mobileSheet: () => {
    const bd = document.getElementById("mobile-sheet-backdrop");
    if (bd) bd.classList.remove("open");
  },
  modals: () => {
    const bd = document.getElementById("modal-backdrop");
    if (bd) bd.classList.remove("open");
    document.querySelectorAll("#modal-backdrop .modal").forEach((m) => {
      m.style.display = "none";
    });
  },
  quickOpen: () => {
    const bd = document.getElementById("quick-open-backdrop");
    if (bd) bd.classList.remove("open");
  },
  shortcutsModal: () => {
    const bd = document.getElementById("shortcuts-modal-backdrop");
    if (bd) bd.classList.remove("open");
    store.recordingShortcutId = null;
  },
  scrollbackModal: () => {
    const bd = document.getElementById("mob-scrollback-backdrop");
    if (bd) bd.classList.remove("open");
  },
};

export function registerMenuClosers(overrides) {
  Object.assign(closeCallbacks, overrides);
}

const FLOATING_OVERLAYS = [
  {
    selector: "#fs-context-menu, .tree-more-btn",
    close: () => closeCallbacks.fsContextMenu(),
  },
  {
    selector: "#tab-context-menu, #btn-tab-more",
    close: () => closeCallbacks.tabContextMenu(),
  },
  {
    selector: "#pane2-file-menu, #btn-pane2-picker",
    close: () => {
      const el = document.getElementById("pane2-file-menu");
      if (el) el.classList.remove("open");
    },
  },
  {
    selector: "#nav-ctx-dropdown, #nav-ctx-badge",
    close: () => {
      const el = document.getElementById("nav-ctx-dropdown");
      if (el) el.classList.remove("open");
    },
  },
  {
    selector: "#ws-dropdown, #ws-picker-btn",
    close: () => {
      const el = document.getElementById("ws-dropdown");
      if (el) el.classList.remove("open");
    },
  },
  {
    selector: "#lan-popover, #btn-lan-menu",
    close: () => {
      const el = document.getElementById("lan-popover");
      if (el) el.classList.remove("open");
    },
  },
  {
    selector: ".bctx-popover-wrap",
    close: () => {
      document.querySelectorAll(".bctx-popover.open").forEach((el) => el.classList.remove("open"));
    },
  },
  {
    selector: "#plugin-pills",
    close: () => {
      document.querySelectorAll(".plugin-popover.open").forEach((el) => el.classList.remove("open"));
      store.openPluginPopoverId = null;
    },
  },
];

export function closeAllFloatingMenus() {
  for (const overlay of FLOATING_OVERLAYS) {
    overlay.close();
  }
}

export function initOverlayDismissal() {
  document.addEventListener(
    "pointerdown",
    (ev) => {
      const t = ev.target;
      if (!t || !t.closest) {
        closeAllFloatingMenus();
        return;
      }
      for (const overlay of FLOATING_OVERLAYS) {
        if (!t.closest(overlay.selector)) {
          overlay.close();
        }
      }
    },
    true,
  );

  window.addEventListener("blur", closeAllFloatingMenus);

  document.addEventListener(
    "keydown",
    (ev) => {
      if (ev.key !== "Escape") return;
      closeAllFloatingMenus();
      const webModal = document.getElementById("web-tab-modal");
      if (webModal && webModal.classList.contains("open")) {
        closeCallbacks.webTabModal();
      }
      const mobSheet = document.getElementById("mobile-sheet-backdrop");
      if (mobSheet && mobSheet.classList.contains("open")) {
        closeCallbacks.mobileSheet();
      }
      const modalBd = document.getElementById("modal-backdrop");
      if (modalBd && modalBd.classList.contains("open")) {
        closeCallbacks.modals();
      }
      const qo = document.getElementById("quick-open-backdrop");
      if (qo && qo.classList.contains("open")) {
        closeCallbacks.quickOpen();
      }
      const sc = document.getElementById("shortcuts-modal-backdrop");
      if (sc && sc.classList.contains("open") && !store.recordingShortcutId) {
        closeCallbacks.shortcutsModal();
      }
      const sb = document.getElementById("mob-scrollback-backdrop");
      if (sb && sb.classList.contains("open")) {
        closeCallbacks.scrollbackModal();
      }
    },
    true,
  );
}
