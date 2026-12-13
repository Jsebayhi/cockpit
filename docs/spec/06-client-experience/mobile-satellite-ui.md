# Mobile Satellite UI Specification

*   **System Component:** `client-experience / mobile-satellite-ui`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document specifies the Mobile Satellite UI architecture for Cockpit vNext.
The mobile interface optimizes the developer experience on narrow touchscreen devices.
It defines a responsive single-pane layout, bottom navigation, and a keyboard accessory bar.
The specification prevents virtual keyboard collapse storms during terminal and code input.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Mobile Satellite UI:** The client presentation mode active on viewports narrower than 768 pixels.
*   **Single-Pane Layout:** A view mode displaying exactly one primary workspace pane at a time.
*   **Touch Accessory Bar:** A 40-pixel toolbar docked directly above the mobile virtual keyboard.
*   **Keyboard Collapse Storm:** Repeated closing and reopening of the software keyboard from focus loss.
*   **Visual Viewport:** The dynamic screen area visible when the mobile virtual keyboard opens.

---

## 3. Responsive Single-Pane Layout Engine

The mobile interface SHALL adapt the workspace layout for narrow screens.

### 3.1 Breakpoint Activation
*   The client SHALL activate the single-pane layout when `window.innerWidth < 768px`.
*   The layout engine SHALL listen to window resize events and media query changes.
*   In single-pane mode, the client SHALL display exactly one active tab pane.

### 3.2 Supported Tab Kinds
*   **`files` Tab:**
    *   Presents a vertical file tree optimized for touch scrolling.
    *   Offers quick actions for creating, renaming, and deleting files.
*   **`code` Tab:**
    *   Presents a touch-adapted Monaco editor instance.
    *   Hides the minimap and code folding margins to conserve screen width.
    *   Enables word wrapping by default.
*   **`terminal` Tab:**
    *   Presents a fullscreen xterm.js terminal canvas.
    *   Renders touch gestures for terminal scrollback navigation.
*   **`web` Tab:**
    *   Presents a live preview iframe displaying running web applications.
    *   Provides a reload button and URL address bar.
*   **`drawing` Tab:**
    *   Reserved for freehand sketching and diagramming scratchpads.
    *   **Planning Requirement:** The team MUST brainstorm and specify the drawing engine once implementation reaches this phase.
    *   **Scope Gate:** No drawing canvas code shall be merged before completing this architectural brainstorm.

### 3.3 Pane State Preservation
*   Switching tabs MUST NOT destroy background DOM elements or execution contexts.
*   The client SHALL hide inactive panes using CSS `display: none` or off-screen transforms.
*   Terminal PTY streams and editor buffer states MUST remain active during tab switches.

---

## 4. Fixed Bottom Navigation Bar

The mobile UI SHALL provide persistent navigation at the bottom of the display.

### 4.1 Layout and Styling Rules
*   The navigation bar SHALL use fixed CSS positioning (`position: fixed; bottom: 0; left: 0; right: 0;`).
*   The bar height SHALL equal 56 pixels plus the safe area inset.
*   The layout MUST apply bottom padding via `env(safe-area-inset-bottom, 0px)`.
*   The navigation bar z-index SHALL equal `1000`.
*   Each tab item SHALL provide a touch target of at least 48 pixels by 48 pixels.
*   The navigation bar SHALL present exactly five (5) items in order:
    1.  `[Files]` (Folder icon): Displays file tree.
    2.  `[Code]` (Code brackets icon): Displays active editor buffer.
    3.  `[Terminal]` (Console prompt icon): Displays interactive PTY shell.
    4.  `[Web]` (Globe icon): Displays web preview.
    5.  `[Drawing]` (Stylus / canvas icon): Reserved for sketching, subject to the dedicated architecture gate.

### 4.2 Tab Status Indicators
*   The navigation bar SHALL display an active indicator on the selected tab icon.
*   The `files` tab icon SHALL display a badge showing modified file count.
*   The `terminal` tab icon SHALL display a badge indicating active background processes.
*   The navigation bar SHALL hide automatically when the soft keyboard appears.

---

## 5. Touch Accessory Bar (Keyboard Docked Toolbar)

Mobile touch keyboards lack essential programming keys such as Escape, Tab, and Control.
The mobile UI SHALL render a dedicated touch accessory bar docked above the virtual keyboard.

### 5.1 Geometry and Viewport Tracking
*   The touch accessory bar height SHALL be exactly 40 pixels.
*   The bar SHALL track the virtual keyboard position using the `window.visualViewport` API.
*   The bar SHALL calculate its bottom offset dynamically:
    ```javascript
    const offsetBottom = window.innerHeight - (visualViewport.offsetTop + visualViewport.height);
    barElement.style.bottom = `${Math.max(0, offsetBottom)}px`;
    ```
*   The layout engine SHALL recompute this offset on every `visualViewport.onresize` event.

### 5.2 Key Layout and Functions
The accessory bar SHALL provide horizontal touch buttons for developer keys:
*   `ESC`: Emits the Escape keycode (`0x1B`).
*   `TAB`: Emits the Tab keycode (`0x09`).
*   `CTRL`: Toggles sticky Control modifier state.
*   `ALT`: Toggles sticky Alt/Option modifier state.
*   `|`: Types the pipe symbol.
*   `-`: Types the minus symbol.
*   `/`: Types the slash symbol.
*   `~`: Types the tilde symbol.
*   `↑`, `↓`, `←`, `→`: Emits standard ANSI cursor movement escape sequences.

### 5.3 Focus Lock and Collapse Storm Prevention
Browser focus shifts cause virtual keyboards to collapse and expand repeatedly.
To eliminate keyboard collapse storms, the accessory bar MUST follow strict touch handling rules:
*   Every button in the accessory bar MUST listen to the `pointerdown` event.
*   The button handler MUST call `event.preventDefault()` synchronously.
*   Calling `event.preventDefault()` prevents the browser from changing input focus.
*   The terminal or Monaco textarea retains continuous keyboard focus.
*   The button handler dispatches the key action directly to the active session.
*   Buttons SHALL NOT listen to click events for key dispatch.

---

## 6. Gesture and Touch Interactions

*   **Terminal Scrolling:** Single finger drags over terminal scrollback when touch scroll is active.
*   **Editor Navigation:** Dragging the cursor handle repositions editor text selection.
*   **Viewport Scaling:** The mobile HTML header MUST set `<meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no">`.
*   **Context Menu:** Long-press context menus on the touch accessory bar MUST be disabled via `event.preventDefault()` on `contextmenu`.

---

## 7. Data Schemas and Type Definitions

### 7.1 Mobile Layout State Schema
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "MobileLayoutState",
  "type": "object",
  "required": ["active_tab", "keyboard_visible", "viewport_height"],
  "properties": {
    "active_tab": {
      "type": "string",
      "enum": ["files", "code", "terminal", "web", "drawing"]
    },
    "keyboard_visible": { "type": "boolean" },
    "viewport_height": { "type": "number" },
    "ctrl_active": { "type": "boolean" },
    "alt_active": { "type": "boolean" }
  },
  "additionalProperties": false
}
```

### 7.2 TypeScript Interfaces
```typescript
export type MobileTab = 'files' | 'code' | 'terminal' | 'web' | 'drawing';

export interface AccessoryKey {
  readonly id: string;
  readonly label: string;
  readonly sequence: string;
  readonly is_modifier: boolean;
}

export interface ViewportGeometry {
  readonly width: number;
  readonly height: number;
  readonly offset_top: number;
  readonly offset_left: number;
  readonly scale: number;
}

export interface MobileUIState {
  readonly active_tab: MobileTab;
  readonly is_keyboard_visible: boolean;
  readonly sticky_ctrl: boolean;
  readonly sticky_alt: boolean;
  readonly viewport: ViewportGeometry;
}
```

### 7.3 Accessory Key Handler Implementation
```typescript
export function bindAccessoryKey(
  button: HTMLElement, 
  key: AccessoryKey, 
  onDispatch: (seq: string) => void
): void {
  button.addEventListener('pointerdown', (event: PointerEvent) => {
    // Prevent focus loss to stop keyboard collapse storms
    event.preventDefault();
    onDispatch(key.sequence);
  });
}
```

---

## 8. Physical Keyboard Detection and Adaptability

*   When a user connects an external hardware keyboard (Bluetooth or USB), the soft keyboard remains hidden.
*   The client detects hardware keyboard presence when typing events occur while `visualViewport.height` matches `window.innerHeight`.
*   Upon detecting a hardware keyboard, the client MAY hide the 40px touch accessory bar to maximize screen estate.
*   Disconnecting the hardware keyboard restores default touch accessory bar visibility.
