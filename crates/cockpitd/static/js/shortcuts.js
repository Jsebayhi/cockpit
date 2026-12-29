import { BROWSER_RESERVED_CHORDS, SHORTCUTS_STORAGE_KEY, store } from "./state.js";
import { getCurrentNav } from "./api.js";
import { toggleDesktopPane } from "./app.js";
import { closeTabsBulk } from "./editor.js";
import { openQuickOpenModal } from "./files.js";
import { openArchiveModal, openSessionWizard } from "./modals.js";
import { escapeHtml } from "./utils.js";
import { toggleMarkdownPreview } from "./sketchpad.js";
import { saveCurrentFile, savePane2File, toggleEditorSplit, togglePane2MarkdownPreview, toggleScrollSyncLock } from "./split-markdown.js";
import { sendActiveFilePathToTerminal, switchAdjacentSession } from "./terminal.js";
import { toggleWhiteboard } from "./whiteboard.js";


export function toggleEditorWordWrap() {
  store.editorWordWrap = !store.editorWordWrap;
  localStorage.setItem("cockpit_word_wrap", store.editorWordWrap ? "1" : "0");
  const mode = store.editorWordWrap ? "on" : "off";
  if (store.monacoEditor) store.monacoEditor.updateOptions({ wordWrap: mode });
  if (store.monacoEditor2) store.monacoEditor2.updateOptions({ wordWrap: mode });
}

export async function closeActiveTabViaShortcut() {
  const nav = getCurrentNav();
  if (!nav || !nav.active_tab) return;
  await closeTabsBulk([nav.active_tab]);
}

export async function closeRightTabsViaShortcut() {
  const nav = getCurrentNav();
  if (!nav || !nav.tabs || !nav.active_tab) return;
  const idx = nav.tabs.findIndex((t) => t.id === nav.active_tab);
  if (idx < 0 || idx >= nav.tabs.length - 1) return;
  await closeTabsBulk(nav.tabs.slice(idx + 1).map((t) => t.id));
}

export async function copyTerminalSelection() {
  const sel = store.term && store.term.getSelection ? store.term.getSelection() : "";
  if (!sel) return;
  try {
    await navigator.clipboard.writeText(sel);
  } catch (_) {}
}

export async function pasteIntoTerminal() {
  if (!store.term || !navigator.clipboard || !navigator.clipboard.readText) return;
  try {
    const txt = await navigator.clipboard.readText();
    if (txt) store.term.paste(txt);
  } catch (_) {}
}

export const KEYBINDING_DEFS = [
  { id: "shortcuts.toggle", label: "Toggle Cockpit Shortcuts (ON/OFF)", scope: "always", defaultChord: "Alt+Shift+K", run: () => toggleShortcutsEnabled() },
  { id: "shortcuts.open", label: "Open Keyboard Shortcuts", scope: "global", defaultChord: "Ctrl+Alt+K", run: () => openShortcutsModal() },
  { id: "editor.quickOpen", label: "Quick Open File (Fuzzy)", scope: "global", defaultChord: "Ctrl+P", run: () => openQuickOpenModal() },
  { id: "editor.save", label: "Save Active File", scope: "global", defaultChord: "Ctrl+S", run: () => { if (store.activeEditorSubpane === 2 && store.isEditorSplit && store.pane2FileState) { if (!store.pane2FileState.previewMode) savePane2File(); } else if (store.activeSketchCtx) { store.activeSketchCtx.saveSketch(false); } else { saveCurrentFile(); } } },
  { id: "editor.sendPathToTerminal", label: "Paste Active File Path to Terminal", scope: "global", defaultChord: "Alt+Shift+T", run: () => sendActiveFilePathToTerminal() },
  { id: "editor.split", label: "Toggle Split Editor", scope: "global", defaultChord: "Ctrl+\\", run: () => toggleEditorSplit() },
  { id: "editor.togglePreview", label: "Toggle Markdown Preview", scope: "global", defaultChord: "Ctrl+Shift+M", run: () => { if (store.activeEditorSubpane === 2 && store.isEditorSplit) togglePane2MarkdownPreview(); else toggleMarkdownPreview(); } },
  { id: "editor.toggleScrollSync", label: "Toggle Markdown Scroll Sync", scope: "global", defaultChord: "Alt+Shift+S", run: () => toggleScrollSyncLock() },
  { id: "editor.toggleWordWrap", label: "Toggle Editor Word Wrap", scope: "global", defaultChord: "Alt+Z", run: () => toggleEditorWordWrap() },
  { id: "editor.closeTab", label: "Close Active Tab", scope: "global", defaultChord: "Alt+W", run: () => closeActiveTabViaShortcut() },
  { id: "editor.closeRightTabs", label: "Close Tabs to the Right", scope: "global", defaultChord: "Alt+Shift+W", run: () => closeRightTabsViaShortcut() },
  { id: "session.new", label: "New Session", scope: "global", defaultChord: "Alt+N", run: () => openSessionWizard() },
  { id: "session.archive", label: "Open Session & Archive Palette", scope: "global", defaultChord: "Alt+Shift+A", run: () => openArchiveModal() },
  { id: "session.prev", label: "Previous Session", scope: "everywhere", defaultChord: "Ctrl+PageUp", run: () => switchAdjacentSession(-1) },
  { id: "session.next", label: "Next Session", scope: "everywhere", defaultChord: "Ctrl+PageDown", run: () => switchAdjacentSession(1) },
  { id: "whiteboard.toggle", label: "Toggle Session Whiteboard", scope: "global", defaultChord: "Alt+Shift+B", run: () => toggleWhiteboard() },
  { id: "panel.files", label: "Toggle Files Panel", scope: "global", defaultChord: "Ctrl+B", run: () => toggleDesktopPane("files") },
  { id: "panel.terminal", label: "Toggle Terminal Panel", scope: "global", defaultChord: "Ctrl+J", run: () => toggleDesktopPane("terminal") },
  { id: "term.copy", label: "Copy Terminal Selection", scope: "terminal", defaultChord: "Ctrl+Shift+C", run: () => copyTerminalSelection() },
  { id: "term.paste", label: "Paste into Terminal", scope: "terminal", defaultChord: "Ctrl+Shift+V", run: () => pasteIntoTerminal() },
];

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


export function saveShortcutsConfig() {
  try {
    localStorage.setItem(SHORTCUTS_STORAGE_KEY, JSON.stringify(store.shortcutsConfig));
  } catch (_) {}
}

export function getChordForCommand(id) {
  if (Object.prototype.hasOwnProperty.call(store.shortcutsConfig.overrides, id)) {
    return store.shortcutsConfig.overrides[id];
  }
  const def = KEYBINDING_DEFS.find((d) => d.id === id);
  return def ? def.defaultChord : "";
}

export function normalizeKeyEventToChord(ev) {
  const k = ev.key;
  if (!k || k === "Control" || k === "Shift" || k === "Alt" || k === "Meta" || k === "AltGraph" || k === "Dead" || k === "Process" || k === "Unidentified") return null;
  const parts = [];
  if (ev.ctrlKey) parts.push("Ctrl");
  if (ev.altKey) parts.push("Alt");
  if (ev.shiftKey) parts.push("Shift");
  if (ev.metaKey) parts.push("Meta");
  let keyName = k;
  if (ev.altKey && ev.code) {
    if (/^Key[A-Z]$/.test(ev.code)) keyName = ev.code.slice(3);
    else if (/^Digit[0-9]$/.test(ev.code)) keyName = ev.code.slice(5);
  }
  if (keyName === " ") keyName = "Space";
  else if (keyName.length === 1) keyName = keyName.toUpperCase();
  else if (keyName.startsWith("Arrow")) keyName = keyName.slice(5);
  parts.push(keyName);
  return parts.join("+");
}

export function updateShortcutsPillUi() {
  const btn = document.getElementById("btn-shortcuts-toggle");
  const dot = document.getElementById("keys-dot");
  const lbl = document.getElementById("keys-label");
  const chk = document.getElementById("chk-shortcuts-enabled");
  const hint = document.getElementById("shortcuts-toggle-hint");
  const toggleChord = getChordForCommand("shortcuts.toggle") || "Unbound";
  if (btn) {
    btn.classList.toggle("enabled", store.shortcutsConfig.enabled);
    btn.classList.toggle("disabled", !store.shortcutsConfig.enabled);
    btn.title = `Cockpit keyboard shortcuts: ${store.shortcutsConfig.enabled ? "ON" : "OFF"} (${toggleChord})`;
  }
  if (dot) {
    dot.classList.toggle("ok", store.shortcutsConfig.enabled);
    dot.classList.toggle("err", !store.shortcutsConfig.enabled);
  }
  if (lbl) lbl.textContent = store.shortcutsConfig.enabled ? "Keys: ON" : "Keys: OFF";
  if (chk) chk.checked = store.shortcutsConfig.enabled;
  if (hint) hint.textContent = toggleChord;
}

export function setShortcutsEnabled(enabled) {
  store.shortcutsConfig.enabled = Boolean(enabled);
  saveShortcutsConfig();
  updateShortcutsPillUi();
}

export function toggleShortcutsEnabled() {
  setShortcutsEnabled(!store.shortcutsConfig.enabled);
}

export function openShortcutsModal() {
  store.recordingShortcutId = null;
  const modal = document.getElementById("shortcuts-modal");
  if (!modal) return;
  updateShortcutsPillUi();
  renderShortcutsModal();
  modal.classList.add("open");
}

export function resetShortcut(id) {
  delete store.shortcutsConfig.overrides[id];
  store.recordingShortcutId = null;
  saveShortcutsConfig();
  updateShortcutsPillUi();
  renderShortcutsModal();
}

export function resetAllShortcuts() {
  store.shortcutsConfig.overrides = {};
  store.recordingShortcutId = null;
  saveShortcutsConfig();
  updateShortcutsPillUi();
  renderShortcutsModal();
}

export function renderShortcutsModal() {
  const list = document.getElementById("shortcuts-list");
  const warn = document.getElementById("shortcuts-conflict-warn");
  const filterInput = document.getElementById("shortcuts-filter");
  if (!list) return;
  const q = (filterInput ? filterInput.value : "").trim().toLowerCase();

  // Detect duplicate chord assignments
  const chordCounts = new Map();
  for (const def of KEYBINDING_DEFS) {
    const ch = getChordForCommand(def.id);
    if (ch) chordCounts.set(ch, (chordCounts.get(ch) || 0) + 1);
  }
  const conflicts = [...chordCounts.entries()].filter(([, c]) => c > 1).map(([ch]) => ch);
  if (warn) {
    if (conflicts.length) {
      warn.textContent = `⚠️ Duplicate shortcut conflict: ${conflicts.join(", ")}`;
      warn.classList.add("open");
    } else {
      warn.classList.remove("open");
    }
  }

  list.innerHTML = "";
  for (const def of KEYBINDING_DEFS) {
    const chord = getChordForCommand(def.id);
    if (q && !def.label.toLowerCase().includes(q) && !chord.toLowerCase().includes(q) && !def.id.toLowerCase().includes(q)) {
      continue;
    }
    const isRecording = store.recordingShortcutId === def.id;
    const isCustom = Object.prototype.hasOwnProperty.call(store.shortcutsConfig.overrides, def.id);
    const isConflict = Boolean(chord && (chordCounts.get(chord) || 0) > 1);
    const isBrowserReserved = Boolean(chord && BROWSER_RESERVED_CHORDS.has(chord));

    const row = document.createElement("div");
    row.className = "shortcut-row" + (isConflict ? " conflict" : "");
    row.dataset.cmdId = def.id;

    const info = document.createElement("div");
    info.className = "shortcut-info";
    const scopeLabel = def.scope === "everywhere" ? "Global + Terminal" : def.scope;
    info.innerHTML = `<div class="shortcut-label"><span>${escapeHtml(def.label)}</span><span class="shortcut-scope">${escapeHtml(scopeLabel)}</span></div>` +
      (isBrowserReserved ? `<div class="shortcut-hint">Browser-reserved in normal tabs (works best in installed PWA)</div>` : "");

    const ctrls = document.createElement("div");
    ctrls.className = "shortcut-controls";

    const kbdBtn = document.createElement("button");
    kbdBtn.type = "button";
    kbdBtn.className = "kbd-btn" + (isRecording ? " recording" : "") + (!chord && !isRecording ? " unbound" : "");
    kbdBtn.dataset.recordId = def.id;
    kbdBtn.textContent = isRecording ? "Press keys…" : (chord || "Unbound");
    kbdBtn.onclick = (ev) => {
      ev.stopPropagation();
      store.recordingShortcutId = isRecording ? null : def.id;
      renderShortcutsModal();
    };
    ctrls.appendChild(kbdBtn);

    if (isCustom) {
      const resetBtn = document.createElement("button");
      resetBtn.type = "button";
      resetBtn.className = "icon-btn";
      resetBtn.title = `Reset to default (${def.defaultChord})`;
      resetBtn.textContent = "↺";
      resetBtn.onclick = (ev) => {
        ev.stopPropagation();
        resetShortcut(def.id);
      };
      ctrls.appendChild(resetBtn);
    }

    row.appendChild(info);
    row.appendChild(ctrls);
    list.appendChild(row);
  }
}

export function isFocusInsideTerminal() {
  const el = document.activeElement;
  if (!el || !el.closest) return false;
  if (el.closest("#acp-wrap")) return false;
  return Boolean(el.closest("#pane-terminal"));
}

export function isFocusInsideTextInput() {
  const el = document.activeElement;
  if (!el) return false;
  if (el.closest && (el.closest("#pane-terminal") || el.closest("#pane-editor"))) return false;
  const tag = (el.tagName || "").toUpperCase();
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el.isContentEditable;
}

window.addEventListener("keydown", (ev) => {
  // 1. Recording mode inside Shortcuts Modal
  if (store.recordingShortcutId) {
    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      store.recordingShortcutId = null;
      renderShortcutsModal();
      return;
    }
    if (ev.key === "Backspace" && !ev.ctrlKey && !ev.altKey && !ev.shiftKey && !ev.metaKey) {
      ev.preventDefault();
      ev.stopPropagation();
      store.shortcutsConfig.overrides[store.recordingShortcutId] = "";
      store.recordingShortcutId = null;
      saveShortcutsConfig();
      updateShortcutsPillUi();
      renderShortcutsModal();
      return;
    }
    const chord = normalizeKeyEventToChord(ev);
    if (!chord) return;
    // Require at least one modifier (Ctrl, Alt, or Meta) so bare keys never hijack typing
    if (!ev.ctrlKey && !ev.altKey && !ev.metaKey) return;
    ev.preventDefault();
    ev.stopPropagation();
    store.shortcutsConfig.overrides[store.recordingShortcutId] = chord;
    store.recordingShortcutId = null;
    saveShortcutsConfig();
    updateShortcutsPillUi();
    renderShortcutsModal();
    return;
  }

  const chord = normalizeKeyEventToChord(ev);
  if (!chord) return;

  // 2. Always allow the toggle chord so user can re-enable shortcuts from keyboard
  const toggleChord = getChordForCommand("shortcuts.toggle");
  if (toggleChord && chord === toggleChord) {
    ev.preventDefault();
    ev.stopPropagation();
    toggleShortcutsEnabled();
    return;
  }

  // 3. When shortcuts are OFF, leave 100% of shortcuts to the browser
  if (!store.shortcutsConfig.enabled) return;

  // 4. Never fire background shortcuts while any modal is open, a text input has focus, or a live Web Tab has focus
  if (document.querySelector(".modal-bg.open") || isFocusInsideTextInput() || document.activeElement?.closest?.("#web-tab-viewer")) return;

  // Delete selected sketch shape ONLY when Sketchpad is active, Pane 1 is focused, and no text input/Monaco has focus
  if (store.activeSketchCtx && !isFocusInsideTerminal() && store.activeEditorSubpane === 1 && (ev.key === "Delete" || ev.key === "Backspace") && !ev.ctrlKey && !ev.altKey && !ev.metaKey) {
    const ae = document.activeElement;
    const aeTag = ae ? (ae.tagName || "").toUpperCase() : "";
    const inInputOrPane2 = Boolean(ae && (aeTag === "INPUT" || aeTag === "TEXTAREA" || aeTag === "SELECT" || ae.isContentEditable || (ae.closest && ae.closest("#editor-pane-2"))));
    if (!inInputOrPane2 && store.activeSketchCtx.state.selectedIdx >= 0) {
      ev.preventDefault();
      ev.stopPropagation();
      store.activeSketchCtx.deleteSelected();
      return;
    }
  }

  const inTerm = isFocusInsideTerminal();
  for (const def of KEYBINDING_DEFS) {
    if (def.id === "shortcuts.toggle") continue;
    const bound = getChordForCommand(def.id);
    if (!bound || bound !== chord) continue;
    // When terminal has focus, allow terminal-scoped and everywhere-scoped bindings
    if (inTerm && def.scope !== "terminal" && def.scope !== "everywhere") continue;
    if (!inTerm && def.scope === "terminal") continue;
    // On non-HTTPS LAN where Clipboard API is unavailable, let native browser paste handle Ctrl+Shift+V
    if (def.id === "term.paste" && (!navigator.clipboard || !navigator.clipboard.readText)) return;
    ev.preventDefault();
    ev.stopPropagation();
    def.run();
    return;
  }
}, true);

// Expose helpers for deterministic UI testing
