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
    const bd = document.getElementById("mob-sheet-backdrop");
    if (bd) bd.classList.remove("open");
  },
  modals: () => {
    document.querySelectorAll(".modal-bg.open").forEach((m) => m.classList.remove("open"));
    store.recordingShortcutId = null;
  },
  scrollbackModal: () => {
    const ov = document.getElementById("mob-reader-overlay");
    if (ov) ov.classList.remove("open");
  },
  permRuleSheet: () => {
    const sheet = document.getElementById("perm-rule-sheet");
    if (sheet) sheet.classList.remove("open");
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
    selector: "#pane2-file-menu, #pane2-file-btn",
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
  {
    selector: "#term-archive-menu, #btn-term-archive-more",
    close: () => {
      if (closeCallbacks.archiveMenu) closeCallbacks.archiveMenu();
    },
  },
  {
    selector: "#suspended-popover, #btn-suspended-popover",
    close: () => {
      if (closeCallbacks.suspendedPopover) closeCallbacks.suspendedPopover();
    },
  },
  {
    selector: "#acp-permissions-popover, #btn-acp-permissions-inbox",
    close: () => {
      if (closeCallbacks.acpPermissionsPopover) closeCallbacks.acpPermissionsPopover();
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
      const mobSheet = document.getElementById("mob-sheet-backdrop");
      if (mobSheet && mobSheet.classList.contains("open")) {
        closeCallbacks.mobileSheet();
      }
      const permSheet = document.getElementById("perm-rule-sheet");
      if (permSheet && permSheet.classList.contains("open")) {
        closeCallbacks.permRuleSheet();
      }
      const mobReader = document.getElementById("mob-reader-overlay");
      if (mobReader && mobReader.classList.contains("open")) {
        closeCallbacks.scrollbackModal();
      }
      if (document.querySelector(".modal-bg.open") && !store.recordingShortcutId) {
        closeCallbacks.modals();
      }
    },
    true,
  );
}
