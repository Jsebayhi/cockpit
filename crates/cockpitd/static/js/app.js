import { closeAcpPermissionsPopover, closePermRuleSheet, toggleAcpPermissionsPopover } from "./acp.js";
import { isMobileViewport, store } from "./state.js";
import { initOverlayDismissal, registerMenuClosers } from "./menus.js";
import { createNamedNavContext, dismissUpdateBanner, refreshState, reloadForUpdate, saveNavCtxId, setClientSession, submitLanPair, toggleNavCtxDropdown } from "./api.js";
import {
  backToWhiteboardDraft,
  clearWhiteboardCanvas,
  closeWhiteboard,
  editFromInspectedVersion,
  isWhiteboardOpen,
  openMobileVersionSheet,
  openWhiteboard,
  repasteVersion,
  saveWhiteboardToWorkspace,
  toggleWhiteboard,
  toggleWhiteboardHistoryRail,
  toggleWhiteboardPopover,
  triggerWhiteboardPhotoPick,
  validateAndPasteWhiteboard,
  whiteboardRedo,
  whiteboardTogglePaper,
  whiteboardUndo,
} from "./whiteboard.js";
import {
  addEnvRow,
  applyDotenvPaste,
  closeModals,
  closeProfileForm,
  closeRoleForm,
  saveLanPassword,
  toggleLanPasswordChange,
  openArchiveModal,
  openForkSessionModal,
  openProfileForm,
  openProfilesModal,
  openRoleForm,
  openSessionSettingsModal,
  openSessionSettingsModalFor,
  openSessionWizard,
  openWorkspaceModal,
  queueWorkspaceRoot,
  renderArchiveResults,
  saveProfileForm,
  saveRoleForm,
  saveSessionSettings,
  scheduleArchiveSearch,
  setArchiveScope,
  setProfileFormKind,
  setProfilesModalTab,
  setSessionSettingsTab,
  setSessionWizardKind,
  submitForkSession,
  submitSession,
  submitWorkspace,
  syncWizardCloneRow,
  syncWizardNavContexts,
  syncWizardWorkdirFromWorkspace,
  syncWsNameFromPath,
  toggleDirBrowser,
  toggleDotenvPaste,
  toggleIngressPopover,
  toggleLanFromUi,
  toggleWsDirBrowser,
} from "./modals.js";
import {
  applyExternalReload,
  closeWebTabModal,
  createBrowsingContextFromModal,
  deleteSelectedBrowsingContext,
  dismissExternalReload,
  openTabActionsMenuFromButton,
  openWebTabModal,
  submitWebTabModal,
  syncWebTabDefaultCheckbox,
} from "./editor.js";
import {
  closeFsContextMenu,
  closeInlineCreate,
  collapseAllDirs,
  onFileFilterInput,
  openInlineCreate,
  openQuickOpenModal,
  reloadTree,
  removeActiveWorkspace,
  revealActiveFileInTree,
  setSidebarView,
  submitInlineCreate,
  toggleWsDropdown,
} from "./files.js";
import {
  closeMobileScrollbackReader,
  closeMobileSheet,
  copyMobileScrollbackReader,
  openMobileContextSheet,
  openMobileNavCtxSheet,
  openMobileOverflowSheet,
  openMobileScrollbackReader,
  openMobileSessionsSheet,
  refreshMobileScrollbackReader,
  runMobileContextAction,
  toggleSessAdvanced,
  updateMobileChrome,
} from "./mobile.js";
import {
  openShortcutsModal,
  renderShortcutsModal,
  resetAllShortcuts,
  setShortcutsEnabled,
  toggleShortcutsEnabled,
  updateShortcutsPillUi,
} from "./shortcuts.js";
import { createNewSketch, toggleMarkdownPreview } from "./sketchpad.js";
import {
  closeEditorSplit,
  flushUnsavedEditorChanges,
  saveCurrentFile,
  savePane2File,
  setActiveEditorSubpane,
  syncSplitOrientationForTerminal,
  toggleEditorSplit,
  togglePane2FileMenu,
  togglePane2MarkdownPreview,
  toggleScrollSyncLock,
  toggleSplitOrientation,
} from "./split-markdown.js";
import {
  archiveActiveSession,
  clearSessionNotifications,
  closeArchiveMenu,
  closeSuspendedPopover,
  discardRecoverySessions,
  dismissActiveRestoreWarning,
  fitAndResize,
  getActiveFileTerminalRef,
  jumpTerminalToLive,
  killActiveSession,
  openRecoveryModal,
  openTerminalFileLink,
  renameActiveSession,
  restartActiveSession,
  sendActiveFilePathToTerminal,
  submitRecoverySessions,
  suspendActiveSession,
  toggleArchiveMenu,
  toggleIdleNotifications,
  toggleSuspendedPopover,
  updateNotifyToggleUi,
  verifyOrReconnectOnResume,
} from "./terminal.js";
import {
  cancelAcpPrompt,
  closeAcpTranscriptModal,
  exportAcpTranscriptMarkdown,
  initAcpComposerBindings,
  interruptAndSendAcpPrompt,
  jumpAcpToLive,
  jumpAcpTurn,
  loadEarlierAcpTranscript,
  loadEarlierTimelineTurns,
  onAcpConfigSelectChange,
  openAcpMobileConfigSheet,
  openAcpSlashSheet,
  sendAcpPrompt,
  triggerAcpImagePick,
} from "./acp.js";

// --- Panel Toggles & Desktop Resizers ---

export function syncPanelResizers() {
  const filesHidden = document.getElementById("pane-files").classList.contains("hidden");
  const editorHidden = document.getElementById("pane-editor").classList.contains("hidden");
  const termHidden = document.getElementById("pane-terminal").classList.contains("hidden");
  const r1 = document.getElementById("resizer-files-editor");
  const r2 = document.getElementById("resizer-editor-terminal");
  if (r1) r1.classList.toggle("hidden", filesHidden || (editorHidden && termHidden));
  if (r2) r2.classList.toggle("hidden", editorHidden || termHidden);
}

export function applySavedDesktopSizes() {
  if (isMobileViewport()) return;
  const paneFiles = document.getElementById("pane-files");
  const paneEditor = document.getElementById("pane-editor");
  const paneTerm = document.getElementById("pane-terminal");
  const savedW = parseInt(localStorage.getItem("cockpit_files_width") || "", 10);
  if (!Number.isNaN(savedW) && savedW >= 160 && savedW <= 560) {
    paneFiles.style.width = `${savedW}px`;
  }
  const savedRatio = parseFloat(localStorage.getItem("cockpit_editor_ratio") || "");
  if (!Number.isNaN(savedRatio) && savedRatio >= 0.2 && savedRatio <= 0.8) {
    paneEditor.style.flex = `${(savedRatio * 100).toFixed(2)} 1 0`;
    paneTerm.style.flex = `${((1 - savedRatio) * 100).toFixed(2)} 1 0`;
  }
  syncPanelResizers();
}

export function initDesktopPanelResizers() {
  const rFiles = document.getElementById("resizer-files-editor");
  const rTerm = document.getElementById("resizer-editor-terminal");
  const rSplit = document.getElementById("resizer-editor-split");
  const paneFiles = document.getElementById("pane-files");
  const paneEditor = document.getElementById("pane-editor");
  const paneTerm = document.getElementById("pane-terminal");
  const scheduleReflow = () => {
    if (store.monacoEditor) store.monacoEditor.layout();
    if (store.monacoEditor2) store.monacoEditor2.layout();
  };

  if (rFiles) {
    rFiles.addEventListener("dblclick", () => {
      paneFiles.style.width = "";
      localStorage.removeItem("cockpit_files_width");
      scheduleReflow();
    });
    rFiles.addEventListener("mousedown", (ev) => {
      ev.preventDefault();
      const startX = ev.clientX;
      const startW = paneFiles.getBoundingClientRect().width;
      rFiles.classList.add("dragging");
      document.body.classList.add("resizing-col");
      const onMove = (e) => {
        const nextW = Math.max(160, Math.min(560, Math.round(startW + (e.clientX - startX))));
        paneFiles.style.width = `${nextW}px`;
        localStorage.setItem("cockpit_files_width", String(nextW));
        scheduleReflow();
      };
      const onUp = () => {
        rFiles.classList.remove("dragging");
        document.body.classList.remove("resizing-col");
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        fitAndResize(false);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });
  }

  if (rTerm) {
    rTerm.addEventListener("dblclick", () => {
      paneEditor.style.flex = "";
      paneTerm.style.flex = "";
      localStorage.removeItem("cockpit_editor_ratio");
      scheduleReflow();
    });
    rTerm.addEventListener("mousedown", (ev) => {
      ev.preventDefault();
      const edRect = paneEditor.getBoundingClientRect();
      const tmRect = paneTerm.getBoundingClientRect();
      const totalW = edRect.width + tmRect.width;
      if (totalW <= 0) return;
      const startX = ev.clientX;
      const startEdW = edRect.width;
      rTerm.classList.add("dragging");
      document.body.classList.add("resizing-col");
      const onMove = (e) => {
        const ratio = Math.max(0.2, Math.min(0.8, (startEdW + (e.clientX - startX)) / totalW));
        paneEditor.style.flex = `${(ratio * 100).toFixed(2)} 1 0`;
        paneTerm.style.flex = `${((1 - ratio) * 100).toFixed(2)} 1 0`;
        localStorage.setItem("cockpit_editor_ratio", ratio.toFixed(4));
        scheduleReflow();
      };
      const onUp = () => {
        rTerm.classList.remove("dragging");
        document.body.classList.remove("resizing-col");
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        fitAndResize(false);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });
  }

  if (rSplit) {
    rSplit.addEventListener("dblclick", () => {
      document.getElementById("editor-pane-1").style.flex = "";
      document.getElementById("editor-pane-2").style.flex = "";
      if (store.monacoEditor) store.monacoEditor.layout();
      if (store.monacoEditor2) store.monacoEditor2.layout();
    });
    rSplit.addEventListener("mousedown", (ev) => {
      ev.preventDefault();
      const stage = document.getElementById("editor-stage");
      const p1 = document.getElementById("editor-pane-1");
      const p2 = document.getElementById("editor-pane-2");
      const horiz = stage.classList.contains("split-horizontal");
      const stageRect = stage.getBoundingClientRect();
      const total = horiz ? stageRect.height : stageRect.width;
      if (total <= 0) return;
      const startPos = horiz ? ev.clientY : ev.clientX;
      const startSize = horiz ? p1.getBoundingClientRect().height : p1.getBoundingClientRect().width;
      rSplit.classList.add("dragging");
      document.body.classList.add(horiz ? "resizing-row" : "resizing-col");
      const onMove = (e) => {
        const delta = (horiz ? e.clientY : e.clientX) - startPos;
        const ratio = Math.max(0.2, Math.min(0.8, (startSize + delta) / total));
        p1.style.flex = `${(ratio * 100).toFixed(2)} 1 0`;
        p2.style.flex = `${((1 - ratio) * 100).toFixed(2)} 1 0`;
        if (store.monacoEditor) store.monacoEditor.layout();
        if (store.monacoEditor2) store.monacoEditor2.layout();
      };
      const onUp = () => {
        rSplit.classList.remove("dragging");
        document.body.classList.remove("resizing-row", "resizing-col");
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });
  }

  applySavedDesktopSizes();
}

export function toggleDesktopPane(name) {
  const pane = document.getElementById("pane-" + name);
  const btn = document.getElementById("tog-" + name);
  pane.classList.toggle("hidden");
  btn.classList.toggle("active", !pane.classList.contains("hidden"));
  syncPanelResizers();
  if (name === "terminal") syncSplitOrientationForTerminal();
  setTimeout(() => {
    if (store.monacoEditor) store.monacoEditor.layout();
    if (store.monacoEditor2) store.monacoEditor2.layout();
    fitAndResize();
  }, 30);
}

export function setMobilePane(name) {
  store.currentMobilePane = name;
  document.body.classList.toggle("mob-pane-terminal", name === "terminal");
  ["terminal", "files", "editor"].forEach((p) => {
    document.getElementById("pane-" + p).classList.toggle("mobile-active", p === name);
    const nav = document.getElementById("mnav-" + p);
    if (nav) nav.classList.toggle("active", p === name);
  });
  updateMobileChrome();
  if (name === "terminal") setTimeout(() => { fitAndResize(); if (!isMobileViewport()) store.term.focus(); }, 50);
}


window.__cockpitDebug = {
  getOpenFileState: () => store.openFileState,
  getPane2FileState: () => store.pane2FileState,
  getSplitState: () => ({
    isEditorSplit: store.isEditorSplit,
    splitOrientation: store.splitOrientation,
    scrollSyncLocked: store.scrollSyncLocked,
  }),
  getShortcutsState: () => ({
    enabled: store.shortcutsConfig.enabled,
    overrides: { ...store.shortcutsConfig.overrides },
    wordWrap: store.editorWordWrap,
  }),
  openTerminalFileLink,
  getActiveFileTerminalRef,
  getSketchElementsCount: () => store.activeSketchCtx ? store.activeSketchCtx.state.elements.length : 0,
  getAppState: () => store.appState,
};

export function updateMonacoMinimapForWidth() {
  if (!store.monacoReady || !store.monacoEditor) return;
  const paneEd = document.getElementById("pane-editor");
  const w = paneEd ? paneEd.getBoundingClientRect().width : 0;
  store.monacoEditor.updateOptions({ minimap: { enabled: !isMobileViewport() && w >= 680 } });
}
if (typeof ResizeObserver !== "undefined") {
  const paneEdObs = document.getElementById("pane-editor");
  if (paneEdObs) new ResizeObserver(() => updateMonacoMinimapForWidth()).observe(paneEdObs);
}

initDesktopPanelResizers();
updateShortcutsPillUi();

// Smooth vertical-wheel horizontal scrolling on the tab bar (VS Code style)
document.getElementById("tab-bar").addEventListener("wheel", (ev) => {
  if (Math.abs(ev.deltaY) > 0) {
    ev.preventDefault();
    ev.currentTarget.scrollLeft += ev.deltaY;
  }
}, { passive: false });

registerMenuClosers({
  fsContextMenu: closeFsContextMenu,
  webTabModal: closeWebTabModal,
  mobileSheet: closeMobileSheet,
  modals: closeModals,
  scrollbackModal: closeMobileScrollbackReader,
  archiveMenu: closeArchiveMenu,
  suspendedPopover: closeSuspendedPopover,
  acpPermissionsPopover: closeAcpPermissionsPopover,
  permRuleSheet: closePermRuleSheet,
});
initOverlayDismissal();

const CLICK_ACTIONS = {
  "acp-cancel": () => cancelAcpPrompt(),
  "acp-interrupt-send": () => interruptAndSendAcpPrompt(),
  "acp-jump-live": () => jumpAcpToLive(),
  "acp-load-earlier": () => loadEarlierTimelineTurns(),
  "acp-mob-config": () => openAcpMobileConfigSheet(),
  "acp-pick-image": () => triggerAcpImagePick(),
  "acp-send": () => sendAcpPrompt(),
  "acp-slash-open": () => openAcpSlashSheet(),
  "acp-turn-next": () => jumpAcpTurn(1),
  "acp-turn-prev": () => jumpAcpTurn(-1),
  "acp-transcript-close": () => closeAcpTranscriptModal(),
  "acp-transcript-export": () => exportAcpTranscriptMarkdown(),
  "acp-transcript-load-more": () => loadEarlierAcpTranscript(),
  "add-env-row": (el) => addEnvRow(el.dataset.arg),
  "apply-dotenv-paste": () => applyDotenvPaste(),
  "apply-external-reload": () => applyExternalReload(),
  "archive-active-session": () => archiveActiveSession(),
  "archive-scope": (el) => setArchiveScope(el.dataset.arg),
  "backdrop-close-mobile-sheet": (el, ev) => { if (ev.target === el) closeMobileSheet(); },
  "backdrop-close-modals": (el, ev) => { if (ev.target === el) closeModals(); },
  "backdrop-close-web-tab-modal": (el, ev) => { if (ev.target === el) closeWebTabModal(); },
  "close-editor-split": () => closeEditorSplit(),
  "close-inline-create": () => closeInlineCreate(),
  "close-mobile-scrollback-reader": () => closeMobileScrollbackReader(),
  "close-modals": () => closeModals(),
  "close-profile-form": () => closeProfileForm(),
  "close-role-form": () => closeRoleForm(),
  "close-web-tab-modal": () => closeWebTabModal(),
  "collapse-all-dirs": () => collapseAllDirs(),
  "save-lan-password": () => saveLanPassword(),
  "toggle-lan-pw-change": () => toggleLanPasswordChange(),
  "copy-mobile-scrollback-reader": () => copyMobileScrollbackReader(),
  "create-bctx-from-modal": () => createBrowsingContextFromModal(),
  "create-new-sketch": () => createNewSketch(),
  "delete-selected-bctx": () => deleteSelectedBrowsingContext(),
  "discard-recovery-sessions": () => discardRecoverySessions(),
  "dismiss-external-reload": () => dismissExternalReload(),
  "dismiss-restore-warning": () => dismissActiveRestoreWarning(),
  "dismiss-update-banner": () => dismissUpdateBanner(),
  "fit-and-resize": () => fitAndResize(true),
  "jump-terminal-to-live": () => jumpTerminalToLive(),
  "kill-active-session": () => killActiveSession(),
  "mob-sheet-browse-files": () => { closeMobileSheet(); setMobilePane("files"); },
  "mob-sheet-new-nav-ctx": () => { closeMobileSheet(); createNamedNavContext(); },
  "mob-sheet-new-session": () => { closeMobileSheet(); openSessionWizard(); },
  "open-archive-modal": () => openArchiveModal("archived"),
  "open-inline-create": (el) => openInlineCreate(el.dataset.arg || "file", el.dataset.arg2 || ""),
  "open-mobile-context-sheet": () => openMobileContextSheet(),
  "open-mobile-nav-ctx-sheet": () => openMobileNavCtxSheet(),
  "open-mobile-overflow-sheet": () => openMobileOverflowSheet(),
  "open-mobile-scrollback-reader": () => openMobileScrollbackReader(),
  "open-mobile-sessions-sheet": () => openMobileSessionsSheet(),
  "open-profile-form": () => openProfileForm(null),
  "open-profiles-modal": () => openProfilesModal(),
  "open-role-form": () => openRoleForm(null),
  "profiles-modal-tab": (el) => setProfilesModalTab(el.dataset.arg || "profiles"),
  "open-recovery-modal": () => openRecoveryModal(),
  "open-session-settings": () => openSessionSettingsModal(),
  "open-session-settings-for": (el) => openSessionSettingsModalFor(el.dataset.arg, el.dataset.arg2 || "live", el.dataset.arg3 || "runtime"),
  "open-session-wizard": () => openSessionWizard(),
  "reload-for-update": () => reloadForUpdate(),
  "session-settings-tab": (el) => setSessionSettingsTab(el.dataset.arg || "runtime"),
  "save-session-settings": () => saveSessionSettings(false),
  "save-and-apply-session-settings": () => saveSessionSettings(true),
  "open-shortcuts-modal": () => openShortcutsModal(),
  "open-whiteboard": () => openWhiteboard(),
  "toggle-whiteboard": () => toggleWhiteboard(),
  "close-whiteboard": () => closeWhiteboard(),
  "wb-clear": () => clearWhiteboardCanvas(),
  "wb-validate": () => validateAndPasteWhiteboard(),
  "wb-undo": () => whiteboardUndo(),
  "wb-redo": () => whiteboardRedo(),
  "wb-paper": () => whiteboardTogglePaper(),
  "wb-save-workspace": () => saveWhiteboardToWorkspace(),
  "wb-toggle-history": () => toggleWhiteboardHistoryRail(),
  "wb-open-mobile-history": () => openMobileVersionSheet(),
  "wb-repaste": () => repasteVersion(),
  "wb-edit-from-inspected": () => editFromInspectedVersion(),
  "wb-back-to-draft": () => backToWhiteboardDraft(),
  "wb-toggle-popover": (el) => toggleWhiteboardPopover(el.dataset.arg),
  "wb-pick-photo": () => triggerWhiteboardPhotoPick(),
  "open-fork-session": () => openForkSessionModal(),
  "open-tab-actions-menu": (el, ev) => openTabActionsMenuFromButton(ev, el),
  "open-web-tab-modal": () => openWebTabModal(),
  "open-workspace-modal": () => openWorkspaceModal(),
  "queue-workspace-root": () => queueWorkspaceRoot(),
  "refresh-mobile-scrollback-reader": () => refreshMobileScrollbackReader(),
  "reload-tree": () => reloadTree(),
  "retry-connection": () => verifyOrReconnectOnResume(true),
  "remove-active-workspace": () => removeActiveWorkspace(),
  "remove-env-row": (el) => el.parentElement && el.parentElement.remove(),
  "reset-all-shortcuts": () => resetAllShortcuts(),
  "restart-active-session": () => restartActiveSession(),
  "reveal-active-file": () => revealActiveFileInTree(),
  "run-mobile-context-action": () => runMobileContextAction(),
  "save-current-file": () => saveCurrentFile(),
  "save-pane2-file": () => savePane2File(),
  "save-profile-form": () => saveProfileForm(),
  "save-role-form": () => saveRoleForm(),
  "set-mobile-pane": (el) => setMobilePane(el.dataset.arg),
  "set-sess-kind": (el) => setSessionWizardKind(el.dataset.arg || "tmux"),
  "set-sidebar-view": (el) => setSidebarView(el.dataset.arg),
  "submit-inline-create": () => submitInlineCreate(),
  "submit-lan-pair": () => submitLanPair(),
  "submit-recovery-sessions": () => submitRecoverySessions(),
  "submit-session": () => submitSession(),
  "submit-web-tab-modal": () => submitWebTabModal(),
  "submit-workspace": () => submitWorkspace(),
  "suspend-active-session": () => suspendActiveSession(),
  "toggle-archive-menu": (_el, ev) => toggleArchiveMenu(ev),
  "toggle-desktop-pane": (el) => toggleDesktopPane(el.dataset.arg),
  "toggle-dir-browser": () => toggleDirBrowser(),
  "toggle-dotenv-paste": () => toggleDotenvPaste(),
  "toggle-editor-split": () => toggleEditorSplit(),
  "toggle-idle-notifications": () => toggleIdleNotifications(),
  "toggle-ingress-popover": (el) => toggleIngressPopover(el.dataset.arg),
  "toggle-lan-from-ui": () => toggleLanFromUi(),
  "toggle-markdown-preview": () => toggleMarkdownPreview(),
  "toggle-nav-ctx-dropdown": () => toggleNavCtxDropdown(),
  "toggle-pane2-file-menu": (_el, ev) => togglePane2FileMenu(ev),
  "toggle-pane2-md-preview": () => togglePane2MarkdownPreview(),
  "toggle-scroll-sync-lock": () => toggleScrollSyncLock(),
  "toggle-sess-advanced": () => toggleSessAdvanced(),
  "toggle-shortcuts-enabled": () => toggleShortcutsEnabled(),
  "toggle-split-orientation": () => toggleSplitOrientation(),
  "toggle-acp-permissions-popover": (_el, ev) => toggleAcpPermissionsPopover(ev),
  "toggle-suspended-popover": (_el, ev) => toggleSuspendedPopover(ev),
  "toggle-ws-dir-browser": () => toggleWsDirBrowser(),
  "toggle-ws-dropdown": () => toggleWsDropdown(),
};

document.addEventListener("click", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-action]") : null;
  if (!el) return;
  const fn = CLICK_ACTIONS[el.dataset.action];
  if (fn) fn(el, ev);
});

document.addEventListener("keydown", (ev) => {
  if (!isWhiteboardOpen()) return;
  if (document.querySelector(".modal-bg.open, #mob-sheet-bg.open")) return;
  if (ev.target && ev.target.closest && ev.target.closest("#pane-terminal")) return;
  if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") {
    ev.preventDefault();
    validateAndPasteWhiteboard();
  } else if (ev.key === "Escape") {
    ev.preventDefault();
    closeWhiteboard();
  }
});

document.addEventListener("change", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-change-action]") : null;
  if (!el) return;
  switch (el.dataset.changeAction) {
    case "acp-config-model":
      onAcpConfigSelectChange("model", el.value);
      break;
    case "acp-config-mode":
      onAcpConfigSelectChange("mode", el.value);
      break;
    case "acp-config-thought":
      onAcpConfigSelectChange("thought_level", el.value);
      break;
    case "prof-kind-change":
      setProfileFormKind(el.value);
      break;
    case "save-profile-toggle": {
      const wrap = document.getElementById("save-profile-wrap");
      if (wrap) wrap.style.display = el.checked ? "flex" : "none";
      break;
    }
    case "set-shortcuts-enabled":
      setShortcutsEnabled(el.checked);
      break;
    case "sync-web-tab-default":
      syncWebTabDefaultCheckbox();
      break;
    case "sync-wizard-clone":
      syncWizardCloneRow();
      break;
    case "sync-wizard-ws":
      syncWizardWorkdirFromWorkspace();
      syncWizardNavContexts();
      break;
    case "archive-search":
      renderArchiveResults();
      break;
  }
});

document.addEventListener("input", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-input-action]") : null;
  if (!el) return;
  switch (el.dataset.inputAction) {
    case "archive-search":
      scheduleArchiveSearch();
      break;
    case "file-filter":
      onFileFilterInput();
      break;
    case "shortcuts-filter":
      renderShortcutsModal();
      break;
    case "ws-name":
      store.wsNameManuallyEdited = el.value.trim().length > 0;
      break;
    case "ws-path":
      store.wsPathManuallyEdited = true;
      syncWsNameFromPath();
      break;
  }
});

document.addEventListener("dblclick", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-dblclick-action]") : null;
  if (!el) return;
  if (el.dataset.dblclickAction === "rename-active-session") renameActiveSession();
});

document.addEventListener("mousedown", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-mousedown-action]") : null;
  if (!el) return;
  if (el.dataset.mousedownAction === "set-active-subpane") {
    setActiveEditorSubpane(parseInt(el.dataset.arg || "1", 10));
  }
});

document.addEventListener("keydown", (ev) => {
  const el = ev.target && ev.target.closest ? ev.target.closest("[data-keydown-action]") : null;
  if (!el) return;
  switch (el.dataset.keydownAction) {
    case "inline-create-key":
      if (ev.key === "Enter") submitInlineCreate();
      if (ev.key === "Escape") closeInlineCreate();
      break;
    case "enter-submit-lan-pair":
      if (ev.key === "Enter") submitLanPair();
      break;
    case "enter-save-lan-password":
      if (ev.key === "Enter") saveLanPassword();
      break;
    case "enter-create-bctx":
      if (ev.key === "Enter") {
        ev.preventDefault();
        createBrowsingContextFromModal();
      }
      break;
    case "enter-submit-web-tab":
      if (ev.key === "Enter") {
        ev.preventDefault();
        submitWebTabModal();
      }
      break;
  }
});

updateNotifyToggleUi();
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => {});
  navigator.serviceWorker.addEventListener("message", (ev) => {
    const data = ev.data;
    if (!data || data.type !== "focus_session" || !data.sessionId) return;
    setClientSession(data.sessionId);
    clearSessionNotifications(data.sessionId);
    const targetSess = (store.appState.sessions || []).find((s) => s.id === data.sessionId);
    if (targetSess) {
      saveNavCtxId(targetSess.workspace_id, targetSess.navigation_context_id);
      updateMobileChrome();
    }
    setMobilePane("terminal");
    verifyOrReconnectOnResume(true);
  });
}
(async () => {
  const params = new URLSearchParams(window.location.search);
  const urlSessionId = params.get("session");
  if (urlSessionId) {
    setClientSession(urlSessionId);
    clearSessionNotifications(urlSessionId);
    params.delete("session");
    const qs = params.toString();
    const cleanUrl = window.location.pathname + (qs ? `?${qs}` : "") + window.location.hash;
    window.history.replaceState({}, "", cleanUrl);
  }
  initAcpComposerBindings();
  document.getElementById("form-fork-session")?.addEventListener("submit", (ev) => {
    ev.preventDefault();
    submitForkSession();
  });
  window.addEventListener("cockpit:open-file", (ev) => {
    if (ev.detail && ev.detail.path) openTerminalFileLink(ev.detail.path);
  });
  window.addEventListener("cockpit:refresh-state", () => {
    refreshState();
  });
  await refreshState();
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) flushUnsavedEditorChanges();
  });
  window.addEventListener("pagehide", () => {
    flushUnsavedEditorChanges({ keepalive: true });
  });
})();
