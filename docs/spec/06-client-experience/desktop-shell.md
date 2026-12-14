# Desktop Shell Specification

> **SUPERSEDING ARCHITECTURAL CONTRACT (NORTH_STAR.md):**
> * The Electron shell SHALL be a razor-thin (~300–500 LOC) host loading the **exact same responsive Web UI** served by `cockpitd` inside `session.fromPartition("persist:cockpit-ui")` (**NEVER** `session.defaultSession`).
> * Each `BrowsingContext` tab SHALL render inside a native Chromium **`WebContentsView`** bound to `session.fromPartition("persist:ctx-<browsingContextId>")` stored under `$XDG_DATA_HOME/cockpit/desktop`, completely isolated from host personal browser cookies.
> * On `persist:ctx-*` sessions, the shell MUST strip `Electron/*` from `User-Agent`/`Sec-CH-UA` (Google SSO compatibility) and route OAuth popups via `setWindowOpenHandler` into the exact same partition.
> * The shell MUST implement the **Occlusion Freeze Protocol** (capturing `capturePage()` into the DOM placeholder and hiding the native `WebContentsView` whenever HTML modals, dropdowns, or command palettes open).

*   **System Component:** `client-experience / desktop-shell`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document specifies the Electron presentation shell for Cockpit vNext.
The desktop shell wraps the web application in a high-performance native container.
It provides native windowing controls, deep input interception, and isolated session storage.
The specification guarantees keyboard shortcut preservation and native OS integration.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Desktop Shell:** The native Electron wrapper hosting the Cockpit client interface.
*   **Shortcut Swallowing:** Intercepting keystrokes before Chromium or OS accelerators process them.
*   **Session Partition:** An isolated storage realm configured via Electron `session.fromPartition`.
*   **Window State:** The serialized geometry, placement, and display flags of an application window.

---

## 3. Native Window Architecture

The desktop shell SHALL manage native windows through Electron's main process.

### 3.1 Window Configuration and Appearance
*   The shell SHALL instantiate the primary application window with `BrowserWindow`.
*   On macOS, the window SHALL use `titleBarStyle: 'hiddenInset'`.
*   On macOS, the traffic light buttons SHALL reside at position `{ x: 16, y: 14 }`.
*   On Linux and Windows, the window SHALL use a custom frameless titlebar.
*   The shell SHALL declare window drag regions using `-webkit-app-region: drag`.
*   Interactive controls (buttons, tabs, inputs) MUST declare `-webkit-app-region: no-drag`.
*   The window background color SHALL match the theme dark surface (`#0d1117`).

### 3.2 Window State Persistence
*   The main process SHALL track window position (`x`, `y`) and dimensions (`width`, `height`).
*   The main process SHALL track display flags (`isMaximized`, `isFullScreen`).
*   The main process SHALL debounce state write operations by 300 milliseconds.
*   The shell SHALL save the window state to a local JSON file in the user data directory.
*   On startup, the shell SHALL restore the window to its previous coordinates.
*   The shell SHALL verify that coordinates fall within the boundaries of active monitors.

---

## 4. Input Capture Engine (`before-input-event`)

Chromium accelerators normally intercept key combinations like `Ctrl+W` or `Ctrl+R`.
This default behavior closes tabs or reloads pages unexpectedly.
The desktop shell SHALL swallow critical shortcuts before Chromium or OS accelerators fire.

### 4.1 Shortcut Interception Mechanism
*   The main process SHALL register a listener on `webContents.on('before-input-event')`.
*   The listener SHALL inspect every key event before application dispatch.
*   The listener MUST call `event.preventDefault()` synchronously for intercepted combinations.
*   The main process SHALL forward intercepted actions to the renderer via IPC (`shell:shortcut-action`).

### 4.2 Intercepted Shortcuts Catalog
*   **`Ctrl+W` / `Cmd+W` (Close Action):**
    *   **Default Chromium Behavior:** Closes the current browser window or tab.
    *   **Shell Action:** Calls `event.preventDefault()`. Forwards close request to active tab manager.
    *   **Terminal Context:** Sends raw `0x17` byte (`ETB`) to the PTY session.
*   **`Ctrl+R` / `Cmd+R` (Reload Action):**
    *   **Default Chromium Behavior:** Reloads the entire web page.
    *   **Shell Action:** Calls `event.preventDefault()`. Prevents UI state destruction.
*   **`Ctrl+Shift+R` / `Cmd+Shift+R` (Hard Reload):**
    *   **Shell Action:** Calls `event.preventDefault()`. Blocked in production builds.
*   **`Ctrl+N` / `Cmd+N` (New Window Action):**
    *   **Default Chromium Behavior:** Opens a blank browser window.
    *   **Shell Action:** Calls `event.preventDefault()`. Triggers new buffer creation in active plane.
*   **`Ctrl+Tab` / `Ctrl+Shift+Tab` (Tab Traversal):**
    *   **Default Chromium Behavior:** Cycles browser tab focus.
    *   **Shell Action:** Calls `event.preventDefault()`. Cycles Cockpit navigation tabs.
*   **`Ctrl+T` / `Cmd+T` (New Tab):**
    *   **Default Chromium Behavior:** Opens browser tab.
    *   **Shell Action:** Calls `event.preventDefault()`. Opens tab creation palette.

---

## 5. Session Partition and Cookie Isolation

The desktop shell SHALL isolate application storage from other web contexts.

### 5.1 Partition Architecture
*   The main process SHALL configure a persistent partition: `persist:cockpit_shell`.
*   The partition isolates cookies, local storage, indexedDB, and HTTP cache.
*   The shell MUST NOT use the default Electron session.

### 5.2 Security Configuration
*   **Context Isolation:** The window MUST set `contextIsolation: true`.
*   **Node Integration:** The window MUST set `nodeIntegration: false`.
*   **Sandbox:** The window MUST set `sandbox: true`.
*   **Preload Script:** The window MUST expose only safe APIs via `contextBridge`.
*   **Webview Tag:** The window MUST disable `<webview>` tag execution (`webviewTag: false`).

### 5.3 Automated Cookie Injection
*   On startup, the shell connects to the host daemon via loopback.
*   The shell acquires the local daemon session token over secure local IPC.
*   The shell writes the session cookie directly into `session.defaultSession.cookies`.
*   This grants immediate authenticated access without user login prompts.

---

## 6. Supported Tab Kinds & Navigation Mapping

The desktop shell coordinates the top-level window switching matrix.
The shell views map deterministically to the core `NavigationContext` tab kinds:

*   **`files` View:** Displays the workspace file tree drawer.
*   **`code` View (Maps to `editor` Tab):** Displays Monaco editor buffers, syntax highlighting, and LSP diagnostics.
*   **`terminal` View (Maps to `terminal` Tab):** Displays interactive terminal multiplexer grids and PTY sessions.
*   **`web` View (Maps to `preview` Tab):** Displays live web application previews and transformed documents.
*   **`drawing` View (Maps to `drawing` Tab):** Reserved for freehand sketching and diagramming scratchpads.
    *   **Planning Requirement:** The team MUST brainstorm and specify the exact drawing engine once implementation reaches this phase.
    *   **Scope Gate:** No drawing canvas code shall be merged until completing the dedicated architectural brainstorm.

---

## 7. Data Schemas and Type Definitions

### 7.1 Window State Schema
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "WindowState",
  "type": "object",
  "required": ["x", "y", "width", "height", "is_maximized", "is_fullscreen"],
  "properties": {
    "x": { "type": "integer" },
    "y": { "type": "integer" },
    "width": { "type": "integer", "minimum": 640 },
    "height": { "type": "integer", "minimum": 480 },
    "is_maximized": { "type": "boolean" },
    "is_fullscreen": { "type": "boolean" }
  },
  "additionalProperties": false
}
```

### 7.2 Shortcut Action IPC Schema
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ShortcutActionPayload",
  "type": "object",
  "required": ["action", "key", "modifiers", "timestamp"],
  "properties": {
    "action": {
      "type": "string",
      "enum": ["close_tab", "new_tab", "next_tab", "previous_tab", "terminal_escape", "palette"]
    },
    "key": { "type": "string" },
    "modifiers": {
      "type": "array",
      "items": { "type": "string", "enum": ["control", "shift", "alt", "meta"] }
    },
    "timestamp": { "type": "integer" }
  },
  "additionalProperties": false
}
```

### 7.3 TypeScript Interfaces
```typescript
export type ShellViewKind = 'files' | 'code' | 'terminal' | 'web' | 'drawing';

export type NavigationTabKind = 'editor' | 'terminal' | 'preview' | 'drawing' | 'files';

export type ShortcutAction = 
  | 'close_tab' 
  | 'new_tab' 
  | 'next_tab' 
  | 'previous_tab' 
  | 'terminal_escape' 
  | 'palette';

export interface ShortcutEvent {
  readonly action: ShortcutAction;
  readonly key: string;
  readonly modifiers: readonly ('control' | 'shift' | 'alt' | 'meta')[];
  readonly timestamp: number;
}

export interface WindowBounds {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly is_maximized: boolean;
  readonly is_fullscreen: boolean;
}

export interface ShellBridgeAPI {
  onShortcut: (callback: (event: ShortcutEvent) => void) => () => void;
  setTrafficLightPosition: (x: number, y: number) => Promise<void>;
  getWindowBounds: () => Promise<WindowBounds>;
}
```

---

## 8. Graceful Teardown and Dirty Buffer Protection

*   When the user triggers window close, the main process intercepts the `close` event.
*   The main process transmits a query IPC to the renderer (`shell:query-dirty-state`).
*   The renderer checks for active background tasks and unsaved editor buffers.
*   If unsaved buffers exist, the renderer displays a native dialog confirmation.
*   If the user cancels, the main process aborts window destruction.
*   If the user confirms, the main process tears down PTY sockets and closes the window.
