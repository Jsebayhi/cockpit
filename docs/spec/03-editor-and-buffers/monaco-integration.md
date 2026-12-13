# Monaco Editor Integration Specification

*   **System Component:** `editor-and-buffers / monaco-integration`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document defines the Monaco Editor integration for Cockpit vNext. It details the editor layout system, tab management lifecycle, pane split orientations, and cursor state tracking.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Editor Pane:** A visual container that renders one active editor instance.
*   **Buffer Model:** An in-memory Monaco `ITextModel` synchronized with the host server.
*   **Tab Descriptor:** A metadata object that tracks an open document or view.
*   **Split Node:** A node in a binary tree that divides visual screen area.
*   **Primary Cursor:** The active insertion point that receives keyboard input.

---

## 3. Editor Layout Architecture

The editor interface SHALL occupy the primary content zone of Cockpit vNext. The layout engine manages one or more editor panes within a responsive container.

### 3.1 Container Hierarchy
*   **Root Layout Container:** The top-level DOM element that hosts editor panes.
*   **Split Tree:** A binary tree structure that calculates pane coordinates.
*   **Pane View:** A DOM wrapper that holds a tab bar and an editor viewport.
*   **Monaco Mount Target:** The dedicated HTML `div` element that hosts Monaco.

### 3.2 Viewport Resize Rules
*   The client application SHALL attach a `ResizeObserver` to each Monaco mount target.
*   The client SHALL invoke `editor.layout()` within 16 milliseconds of container resize events.
*   The client SHALL use requestAnimationFrame to throttle resize calculations.
*   The layout engine MUST maintain stable cursor visibility during window resize actions.

---

## 4. Tab Management Lifecycle

The tab manager controls document lifecycle, tab ordering, and tab focus.

### 4.1 Tab Kinds
The tab manager SHALL support four distinct tab kinds:

*   **Code Editor Tab (`editor`):**
    *   Hosts a Monaco code editor instance.
    *   Binds to a server-authoritative text buffer.
    *   Displays syntax highlighting, diagnostics, and language server annotations.
*   **Web Preview Tab (`preview`):**
    *   Hosts a sandboxed iframe.
    *   Renders local web assets, markdown previews, or transformed web URLs.
*   **Terminal Tab (`terminal`):**
    *   Hosts an XTerm.js terminal emulator instance.
    *   Attaches to a persistent host PTY execution session.
*   **Drawing Tab (`drawing`):**
    *   Represents a visual sketching canvas and whiteboard design space.
    *   The engineering team SHALL brainstorm this tab type once development reaches this milestone.
    *   The brainstorming session SHALL define canvas persistence, stroke vector formats, and touch interactions.
    *   The system SHALL reserve the `drawing` tab discriminator string in all schemas.

### 4.2 Tab Lifecycle States
Each tab transitions through defined states:

*   **Created:** The tab descriptor exists in memory. The editor model is not yet loaded.
*   **Loading:** The client fetches file contents or initializes the underlying component.
*   **Active:** The tab is visible in its parent pane and holds user focus.
*   **Background:** The tab remains open but hidden beneath another active tab.
*   **Dirty:** The tab contains unsaved local edits not yet committed to disk.
*   **Disposed:** The user closes the tab. The client releases associated Monaco models.

### 4.3 Tab Operations
*   **Open Tab:** The client checks if a tab for the target URI already exists. If it exists, the client activates it. If it does not exist, the client creates a new tab descriptor.
*   **Close Tab:** If the tab state is clean, the client destroys the tab immediately. If the tab state is dirty, the client prompts the user for confirmation.
*   **Reorder Tab:** The user drags a tab horizontally. The client updates the tab index array.
*   **Pin Tab:** Pinned tabs dock to the left of the tab bar. Pinned tabs ignore bulk close commands.

---

## 5. Split Orientations and Geometry

The layout system SHALL organize editor panes using a binary split tree.

### 5.1 Split Types
*   **Single:** One pane fills the entire editor container.
*   **Vertical Split:** Two child panes sit side by side along a vertical divider.
*   **Horizontal Split:** Two child panes stack vertically along a horizontal divider.

### 5.2 Split Tree Rules
*   Every non-leaf node SHALL contain exactly two child nodes: `first` and `second`.
*   Every leaf node SHALL contain exactly one editor pane with its own tab collection.
*   The split ratio SHALL represent a floating-point value between `0.1` and `0.9`.
*   The default split ratio SHALL be `0.5`.
*   The minimum width of any pane SHALL be 200 screen pixels.
*   The minimum height of any pane SHALL be 150 screen pixels.
*   When a user drags a divider beyond the minimum size, the layout engine SHALL constrain the drag delta.
*   When the user closes the last tab in a pane, the parent split node SHALL collapse. The sibling pane SHALL expand to occupy the released space.

---

## 6. Cursor State Tracking and Restoration

The client SHALL track cursor positions and selection ranges continuously.

### 6.1 State Precision
*   Line numbers SHALL use 1-based indexing.
*   Column numbers SHALL use 1-based indexing.
*   Selection anchors and active heads SHALL record exact character offsets.

### 6.2 Multi-Cursor Support
*   The primary cursor SHALL dictate viewport scrolling and status bar coordinates.
*   Secondary cursors SHALL track individual selection ranges in a secondary cursor list.
*   The client SHALL record all cursors on `onDidChangeCursorPosition` events.

### 6.3 State Persistence
*   The client SHALL persist cursor state in workspace session storage.
*   The storage key SHALL be the canonical file URI.
*   When reopening a file, the editor SHALL restore the previous primary cursor and scroll offset.

---

## 7. Data Schemas and Type Definitions

### 7.1 Tab and Layout Types
```typescript
export type TabKind = "editor" | "preview" | "terminal" | "drawing";

export interface TabDescriptor {
  readonly id: string;
  readonly kind: TabKind;
  readonly title: string;
  readonly uri: string;
  readonly isDirty: boolean;
  readonly isPinned: boolean;
  readonly icon?: string;
}

export type SplitOrientation = "single" | "vertical" | "horizontal";

export interface PaneLeafNode {
  readonly type: "leaf";
  readonly id: string;
  readonly tabs: TabDescriptor[];
  readonly activeTabId: string | null;
}

export interface PaneSplitNode {
  readonly type: "split";
  readonly orientation: "vertical" | "horizontal";
  readonly ratio: number;
  readonly first: LayoutNode;
  readonly second: LayoutNode;
}

export type LayoutNode = PaneLeafNode | PaneSplitNode;

export interface EditorLayoutState {
  readonly root: LayoutNode;
  readonly activePaneId: string;
}
```

### 7.2 Cursor and Selection Types
```typescript
export interface CursorPosition {
  readonly line: number;
  readonly column: number;
}

export interface TextSelection {
  readonly startLine: number;
  readonly startColumn: number;
  readonly endLine: number;
  readonly endColumn: number;
  readonly isReversed: boolean;
}

export interface CursorState {
  readonly uri: string;
  readonly primaryCursor: CursorPosition;
  readonly primarySelection: TextSelection;
  readonly secondarySelections: TextSelection[];
  readonly scrollPosition: {
    readonly scrollTop: number;
    readonly scrollLeft: number;
  };
}
```

### 7.3 Layout Serialization Schema (JSON Schema)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "EditorLayoutState",
  "type": "object",
  "required": ["root", "activePaneId"],
  "properties": {
    "activePaneId": { "type": "string" },
    "root": {
      "$ref": "#/$defs/layoutNode"
    }
  },
  "$defs": {
    "tabDescriptor": {
      "type": "object",
      "required": ["id", "kind", "title", "uri", "isDirty", "isPinned"],
      "properties": {
        "id": { "type": "string" },
        "kind": { "type": "string", "enum": ["editor", "preview", "terminal", "drawing"] },
        "title": { "type": "string" },
        "uri": { "type": "string" },
        "isDirty": { "type": "boolean" },
        "isPinned": { "type": "boolean" },
        "icon": { "type": "string" }
      }
    },
    "layoutNode": {
      "type": "object",
      "required": ["type"],
      "properties": {
        "type": { "type": "string", "enum": ["leaf", "split"] },
        "id": { "type": "string" },
        "tabs": {
          "type": "array",
          "items": { "$ref": "#/$defs/tabDescriptor" }
        },
        "activeTabId": { "type": ["string", "null"] },
        "orientation": { "type": "string", "enum": ["vertical", "horizontal"] },
        "ratio": { "type": "number", "minimum": 0.1, "maximum": 0.9 },
        "first": { "$ref": "#/$defs/layoutNode" },
        "second": { "$ref": "#/$defs/layoutNode" }
      }
    }
  }
}
```

---

## 8. Client Events and Dispatch Contract

The client publishes layout and editor events over the internal event bus.

### 8.1 Tab Select Event
*   **Topic:** `editor.tab.selected`
*   **Payload Schema:**
```json
{
  "paneId": "pane-left-1",
  "tabId": "tab-doc-42",
  "uri": "file:///workspace/src/lib.rs",
  "timestamp": 1740000000000
}
```

### 8.2 Split Pane Request
*   **Topic:** `editor.layout.split`
*   **Payload Schema:**
```json
{
  "sourcePaneId": "pane-left-1",
  "orientation": "vertical",
  "moveActiveTab": false
}
```

### 8.3 Cursor Position Changed Event
*   **Topic:** `editor.cursor.changed`
*   **Payload Schema:**
```json
{
  "uri": "file:///workspace/src/lib.rs",
  "primaryCursor": {
    "line": 142,
    "column": 28
  },
  "primarySelection": {
    "startLine": 142,
    "startColumn": 28,
    "endLine": 142,
    "endColumn": 28,
    "isReversed": false
  },
  "secondarySelections": [],
  "scrollPosition": {
    "scrollTop": 3200,
    "scrollLeft": 0
  }
}
```
