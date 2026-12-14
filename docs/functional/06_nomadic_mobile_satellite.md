# Nomadic Mobile Satellite Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-006`
*   **System Component:** `nomadic-mobile-satellite`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant (Sentences $\le 20$ words)
*   **Target Architecture:** Cockpit vNext (`cockpitd`, `apps/desktop`, `packages/web`)

---

## 1. Purpose and Scope

This specification defines the Nomadic Mobile Satellite UI architecture for Cockpit vNext.
It formalizes responsive viewport adaptation for handheld mobile touch devices.
It specifies a time-multiplexed single-pane layout across developer contexts.
It details the fixed bottom navigation bar and badging indicators.
It establishes the docked touch accessory bar eliminating soft keyboard collapse blur storms.

This document grounds its requirements in foundational architecture and client specifications:
*   `04-work/cockpit-architecture-vnext/round_2/responsive_nomadic_ui.md`.
*   `repos/cockpit-vnext/docs/spec/06-client-experience/mobile-satellite-ui.md`.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL follow RFC 2119.

*   **Mobile Satellite Mode:** The client presentation mode activated when viewport width is below 768 pixels.
*   **Time-Multiplexed Layout:** A single-pane layout rendering one primary workspace context at any given moment.
*   **Bottom Navigation Bar:** A 56-pixel fixed toolbar providing persistent primary view switches on touch screens.
*   **Touch Accessory Bar:** A 40-pixel toolbar docked directly above the native virtual keyboard.
*   **Keyboard Collapse Storm:** An erratic UI state where soft keyboards open and close repeatedly during touch interactions.
*   **Latched Modifier:** A virtual key modifier retaining active state for exactly one subsequent keystroke.
*   **Nomadic Concurrency:** Simultaneous independent client sessions connected to the same host workspace daemon.

---

## 3. Viewport-Adaptive Single-Pane Layout

The mobile interface transforms desktop multi-column splits into a time-multiplexed single-pane layout.

### 3.1 Breakpoint Activation and Transitions
*   The client SHALL activate mobile satellite mode when `window.innerWidth < 768px`.
*   The layout engine MUST listen to window resize events and orientation changes.
*   In mobile satellite mode, the stage SHALL display exactly one active tab context.
*   Selecting a file in the `Files` view MUST transition active context to `Code` automatically.

### 3.2 Context Modes and Multiplexing
*   The single-pane layout MUST time-multiplex between five (5) discrete context views:
    1.  **`Files`:** A touch-optimized vertical file tree with 44x44 pixel minimum tap targets.
    2.  **`Code`:** A touch-adapted Monaco editor instance with word wrap enabled and minimap hidden.
    3.  **`Terminal`:** A fullscreen xterm.js terminal canvas handling touch-drag buffer scrolling.
    4.  **`Web`:** An embedded live preview webview with navigation controls.
    5.  **`Drawing`:** An integrated architecture sketching canvas governed by the brainstorming gate.

### 3.3 DOM Preservation and Stream Suspension
*   Switching mobile tabs MUST NOT unmount underlying Monaco or xterm.js DOM elements.
*   The client SHALL hide inactive tab contexts using CSS `display: none`.
*   Inactive xterm.js instances MUST suspend rendering loops to avoid mobile GPU memory exhaustion.
*   Reactivating an xterm.js tab MUST fetch fast-forward snapshot buffers from the daemon instantly.
*   Background terminal PTY processes and agent tasks MUST continue running without interruption.

---

## 4. Fixed Bottom Navigation Bar

The mobile UI provides persistent context navigation across the lower edge of the viewport.

### 4.1 Layout, Geometry, and Safe Areas
*   The bottom navigation bar SHALL use fixed positioning (`position: fixed; bottom: 0; left: 0; right: 0;`).
*   The bar height SHALL equal exactly 56 pixels plus the device safe area inset.
*   The layout MUST apply bottom padding via `env(safe-area-inset-bottom, 0px)`.
*   The navigation bar z-index SHALL equal `1000`.
*   Each tab trigger SHALL provide a touch target of at least 48 pixels by 48 pixels.
*   The navigation bar SHALL present five items in fixed order: `Files`, `Code`, `Terminal`, `Web`, `Drawing`.

### 4.2 Dynamic Badging and Soft Keyboard Hiding
*   The `Files` tab icon MUST display a badge count showing unsaved or modified files.
*   The `Terminal` tab icon MUST display a badge count showing active background processes.
*   The active context icon MUST show a prominent visual highlight indicator.
*   When the native soft keyboard appears, the bottom navigation bar MUST hide automatically.
*   Hiding the bottom bar yields vertical screen height to the active editor or terminal view.

---

## 5. Touch Accessory Bar and Keyboard Integration

Virtual mobile keyboards lack critical programming modifiers and terminal control keys.

### 5.1 Visual Viewport Docking Geometry
*   The touch accessory bar height SHALL be exactly 40 pixels.
*   The accessory bar SHALL dock directly above the virtual soft keyboard.
*   The bar MUST track keyboard movement using the `window.visualViewport` API.
*   The layout engine SHALL recompute the bar offset on every `visualViewport.onresize` event:
    *   `offsetBottom = window.innerHeight - (visualViewport.offsetTop + visualViewport.height)`.
    *   `barElement.style.bottom = `${Math.max(0, offsetBottom)}px``.

### 5.2 Key Cluster and Latched Modifiers
*   The accessory bar MUST render horizontal touch keys for developer operations:
    *   `Esc`: Emits Escape keycode (`0x1B`).
    *   `Tab`: Emits Tab keycode (`0x09`).
    *   `Ctrl`: Toggles sticky latched Control modifier state.
    *   `Alt`: Toggles sticky latched Alt modifier state.
    *   `|`: Injects the pipe symbol.
    *   `/`: Injects the forward slash symbol.
    *   `-`: Injects the minus symbol.
    *   `~`: Injects the tilde symbol.
    *   `↑`, `↓`, `←`, `→`: Emits standard ANSI cursor navigation sequences.
*   Tapping `Ctrl` or `Alt` MUST visually latch the modifier key.
*   A latched modifier MUST apply to the next native keystroke and release immediately afterward.

### 5.3 Focus Lock and Collapse Storm Prevention
*   Every button in the touch accessory bar MUST listen to the `pointerdown` event.
*   The `pointerdown` event handler MUST call `event.preventDefault()` synchronously.
*   Calling `event.preventDefault()` prevents the browser from shifting focus away from Monaco or xterm.js.
*   The active textarea retains input focus without losing software keyboard presentation.
*   Key characters and escape sequences MUST dispatch directly to the active session.
*   Accessory bar buttons MUST NOT use `click` events for key dispatch.
*   Long-press context menus on the accessory bar MUST be suppressed via `contextmenu.preventDefault()`.

---

## 6. Nomadic Concurrency and Multi-Device Routing

*   The client MUST generate a unique `client_id` authenticated via JWT token.
*   Host daemons MUST separate shared workspace state from client-local presentation state.
*   Active files, cursor locations, and open views MUST remain isolated to each `client_id`.
*   Opening the mobile satellite UI MUST NOT disrupt desktop monitor layout or window focus.
*   Concurrent edits on mobile and desktop MUST synchronize via host-orchestrated CRDT engines.
