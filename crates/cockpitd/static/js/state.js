// Explicit centralized mutable state & constants (eliminates 65 scattered globals & TDZ guards).

export const NAV_CTX_STORAGE_KEY = "cockpit.navCtxByWs";
export const IMAGE_EXTS = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif", "svg"]);
export const DEFAULT_FILES_WIDTH = 270;
export const DEFAULT_EDITOR_RATIO = 0.465;
export const SHORTCUTS_STORAGE_KEY = "cockpit_shortcuts_v1";
export const BROWSER_RESERVED_CHORDS = new Set([
  "Ctrl+W", "Ctrl+T", "Ctrl+N", "Ctrl+Tab", "Ctrl+Shift+T", "Ctrl+Shift+N", "Ctrl+Shift+Tab",
]);

export const mobileMq = window.matchMedia("(max-width: 768px)");

export function isMobileViewport() {
  return mobileMq.matches;
}

export function getSavedMobileFontSize() {
  const n = parseInt(localStorage.getItem("cockpit.mobFontSize") || "11", 10);
  return Number.isFinite(n) ? Math.max(9, Math.min(16, n)) : 11;
}

export function loadShortcutsConfig() {
  try {
    const raw = localStorage.getItem(SHORTCUTS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      return {
        enabled: parsed.enabled !== false,
        overrides: (parsed.overrides && typeof parsed.overrides === "object") ? parsed.overrides : {},
      };
    }
  } catch (_) {}
  return { enabled: true, overrides: {} };
}

export const workspaceFileIndexCache = new Map();
export const pluginLogsCache = {};

export const store = {
  appState: {
    workspaces: [],
    sessions: [],
    active_session: null,
    profiles: [],
    navigation_contexts: [],
    browsing_contexts: [],
  },
  clientSessionId: sessionStorage.getItem("cockpit.sessionId") || null,
  explicitNoSession: sessionStorage.getItem("cockpit.explicitNoSession") === "1",
  selectedWorkspaceId: sessionStorage.getItem("cockpit.workspaceId") || null,
  sidebarView: "files",
  pendingWizardCtxId: null,
  wsNameManuallyEdited: false,
  wsPathManuallyEdited: false,
  wsModalTargetId: null,
  pendingWsRoots: [],
  expandedDirs: new Set(),
  dirCache: new Map(),
  autoSaveTimer1: null,
  autoSaveTimer2: null,
  openFileState: null,
  lastRenderedSessionId: undefined,
  lastRenderedNavKey: undefined,
  fileLoadSeq: 0,
  monacoEditor: null,
  monacoReady: false,
  monacoLoadedFileKey: null,
  ws: null,
  reconnectTimer: null,
  reconnectDelay: 500,
  currentMobilePane: "terminal",
  mobileCtrlArmed: false,
  mobileAltArmed: false,
  inTmuxHistoryScroll: false,
  pendingFsCreate: null,
  fsCtxTarget: null,
  fsDeleteArmed: false,
  quickOpenResults: [],
  quickOpenSelectedIdx: 0,
  treeFocusedPath: null,
  activeWebTabWs: null,
  activeWebTabResizeObs: null,
  activeWebTabResizeTimer: null,
  activeWebTabId: null,
  activeWebTabCleanup: null,
  sendPathToastTimer: null,
  activeSketchCtx: null,
  isEditorSplit: false,
  splitOrientation: "horizontal",
  autoReflowedSplit: false,
  activeEditorSubpane: 1,
  monacoEditor2: null,
  pane2FileState: null,
  monaco2LoadedFileKey: null,
  scrollSyncLocked: false,
  ignoreScrollPane: 0,
  scrollSyncUnlockTimer: null,
  liveMdRenderTimer: null,
  pane2LoadSeq: 0,
  pendingExternalFile: null,
  fileSyncInFlight: false,
  fileSyncToastTimer: null,
  tabCtxTarget: null,
  wsConnectTimer: null,
  wsPingTimer: null,
  resumeInFlight: false,
  resumeRetryTimer: null,
  resumeRetryDelay: 2000,
  lastIngressStatus: null,
  discoveredPlugins: [],
  openPluginPopoverId: null,
  pluginPollTimer: null,
  openPluginLogsId: null,
  editorWordWrap: localStorage.getItem("cockpit_word_wrap") === "1",
  recordingShortcutId: null,
  shortcutsConfig: loadShortcutsConfig(),
  term: null,
  fitAddon: null,
  mobComposerEl: null,
};
