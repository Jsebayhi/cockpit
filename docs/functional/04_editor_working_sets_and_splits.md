# Editor Working Sets, Split Stages, and Conflict Engine Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-004`
*   **System Component:** `editor-working-sets-and-splits`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant (Sentences $\le 20$ words)
*   **Target Architecture:** Cockpit vNext (`cockpitd`, `apps/desktop`, `packages/web`)

---

## 1. Purpose and Scope

This specification defines editor working sets, split stages, and file conflict handling for Cockpit vNext.
The document formalizes multi-tab Monaco editing, ViewState retention, and per-session working sets.
It specifies split stage orientations, drag-and-drop tab manipulation, and optimistic concurrency control.
It details named context snapshots and crash resilience.

This document grounds its requirements in four foundational feature specifications:
*   `FR-COCKPIT-009`: Per-Session Working Set Binding and Context Restoration.
*   `FR-COCKPIT-012`: Multi-File Tabbed Editor, ViewState Memory, Auto-Save, and Conflict Engine.
*   `FR-COCKPIT-015`: Drag-and-Drop Tab Reordering and Cross-Panel Transfer.
*   `FR-COCKPIT-016`: Session Context Snapshots, Crash Resilience, and Template Restoration.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Working Set:** The collection of open files, active file, and visual view states for a session.
*   **Ambient Working Set:** The default working set used when zero terminal sessions are active.
*   **Monaco ViewState:** The visual editor state containing scroll coordinates, cursor line, and selections.
*   **Split Stage:** The layout container dividing the visual editor canvas into distinct panes.
*   **Pane:** A visual editor container holding a dedicated tab bar and Monaco instance.
*   **Conflict Bar:** An inline banner indicating that a file changed externally on disk.
*   **Modification Time (`mtime`):** The filesystem timestamp of the latest file modification.
*   **Context Snapshot:** A durable record of an execution session and its editor working set.

---

## 3. Multi-Tab Monaco Editor

Cockpit vNext provides a tabbed code editor integrated with the workspace filesystem.

### 3.1 Horizontal Tab Strip Architecture
*   The client application SHALL mount an uncapped horizontal tab strip above each editor pane.
*   The tab strip MUST arrange tab chips in a single flex container.
*   The container MUST configure `overflow-x: auto` and `overflow-y: hidden`.
*   Tabs MUST NOT wrap to a second row under any viewport width.
*   The user SHALL pan overflowing tabs horizontally with a mouse wheel or swipe gesture.
*   Standard browser scrollbars MUST remain hidden across all operating systems.

### 3.2 Tab Affordances and Dirty Indicators
*   Each tab chip MUST display the file base name and appropriate file icon.
*   Hovering over a tab chip MUST display the full relative workspace path as a tooltip.
*   Each tab chip MUST include a dedicated close button (`✖`).
*   Tabs containing unsaved local modifications MUST display a distinct dirty indicator asterisk (`*`).
*   The tab strip MUST provide a single `✖ All` button to close all clean tabs at once.

### 3.3 ViewState Retention and Restoration
*   The client application MUST capture Monaco `ICodeEditorViewState` on every tab change.
*   The ViewState MUST record vertical scroll offset (`scrollTop`) and horizontal offset (`scrollLeft`).
*   The ViewState MUST record primary cursor coordinates and secondary selection ranges.
*   When switching back to an open tab, Monaco MUST restore the exact saved ViewState.
*   The editor MUST NOT reset cursor position to Line 1 Column 1 when switching tabs.

### 3.4 Disk as Single Source of Truth
*   The client application SHALL NOT cache file content in memory across tab transitions.
*   Persistent state MUST store only navigation metadata: file paths, active tab, and ViewStates.
*   When activating a tab, the client MUST fetch current content fresh from disk via `GET /api/fs/file`.
*   This invariant guarantees that external file modifications reflect immediately.

### 3.5 Atomic Debounced Auto-Save
*   User keystrokes in Monaco MUST trigger a 500-millisecond debounced auto-save timer.
*   When the timer expires, the client MUST issue an atomic write to the compute daemon.
*   Switching tabs or blurring the browser window MUST flush pending auto-saves immediately.
*   The daemon MUST write content to a temporary file and replace the target atomically.

---

## 4. Per-Session Working Set Binding

Execution sessions represent complete developer contexts rather than bare terminal streams.
Cockpit vNext binds an independent editor working set to each execution session.

### 4.1 Working Set Isolation
*   Each execution session MUST own an independent `SessionWorkingSet` object.
*   Opening, closing, or rearranging tabs in Session A SHALL NOT affect Session B.
*   Each working set tracks its own list of open files and active file.
*   Each working set tracks independent Monaco ViewStates for every open file.

### 4.2 Simultaneous Context Swapping
*   Selecting a session in the sidebar or bottom bar MUST swap compute and editor contexts together.
*   The client MUST detach the current terminal PTY and attach the target session PTY.
*   The client MUST simultaneously replace the editor tab strip with the target working set.
*   The client MUST load the target active file and restore its exact Monaco ViewState.

### 4.3 Ambient Working Set Mode
*   When zero terminal sessions exist, the editor MUST operate in Ambient Working Set mode.
*   The Ambient Working Set identifier MUST be the fixed string `__ambient__`.
*   Browsing or modifying files in Ambient mode MUST NOT alter existing session working sets.
*   Deselecting active sessions MUST restore the Ambient Working Set automatically.

### 4.4 Fork-on-Create Context Inheritance
*   When the user launches a new session, the system MUST clone the active working set.
*   The new session inherits open tabs, active file, and cursor coordinates.
*   This allows developers to investigate issues without searching for files again.
*   The user MAY click `✖ All` to clear inherited tabs immediately if desired.

---

## 5. Split Stage Orientations and Layout Tree

The stage layout engine organizes visual components between the center editor and the right terminal (`index.html` line 144: `Monaco Editor (Middle) + Live Terminal (Right)`).

### 5.1 Spatial Stage Docking
*   The Center Editor Stage SHALL dock in the center/middle of the desktop studio viewport (`Panel 3`).
*   The Right Live Terminal Stage SHALL dock along the right edge of the studio viewport (`Panel 4`).
*   A resizable vertical splitter (`#resizer-editor`) separates the center editor and right terminal.
*   The client SHALL support three primary studio viewing modes:
    *   **Solo Terminal Mode:** The editor panel collapses; the right terminal expands to 100% width.
    *   **Split Studio Mode:** The center editor and right terminal share the stage side-by-side.
    *   **Solo Editor Mode:** The terminal panel collapses; the center editor expands to 100% width.

### 5.2 Supported Internal Editor Split Orientations
Within the Center Editor Stage, developers can configure internal binary splits:
*   **Single:** One editor pane fills 100% of the editor stage width and height.
*   **Vertical Split (50/50):** Two editor panes (Pane 1 and Pane 2) sit side by side.
*   **Horizontal Split (50/50):** Two editor panes stack vertically along a horizontal divider.

### 5.3 Divider Constraints and Proportions
*   The default split ratio for new splits MUST be exactly 0.5.
*   The user SHALL drag the splitter divider to adjust pane proportions.
*   The split ratio MUST remain constrained between 0.1 and 0.9.
*   Editor panes MUST enforce a minimum width of 200 screen pixels.
*   Editor panes MUST enforce a minimum height of 150 screen pixels.
*   Dragging beyond minimum bounds MUST constrain divider movement smoothly.

### 5.4 Dynamic Tree Collapse
*   Closing the last tab in any split pane MUST destroy that pane immediately.
*   The parent split node MUST collapse automatically.
*   The surviving sibling pane MUST expand to occupy the released screen area.
*   When all tabs across all panes close, the center editor stage SHALL collapse automatically.
*   Upon editor collapse, the right terminal SHALL smoothly expand to occupy the full stage width.

---

## 6. Drag-and-Drop Tab Reordering and Cross-Panel Transfer

Developers organize files spatially across panes using direct mouse manipulation.

### 6.1 HTML5 Drag-and-Drop Primitives
*   All editor tab chips MUST declare the attribute `draggable="true"`.
*   The tab chip cursor MUST display `grab` on hover and `grabbing` during active drag.
*   Initiating a drag MUST set the drag payload format `application/x-cockpit-tab`.
*   The payload MUST include the canonical file path and source pane identifier.
*   The dragging tab chip MUST reduce opacity to 0.4 during the drag operation.

### 6.2 Intra-Pane Tab Reordering
*   Dragging a tab across its parent tab strip MUST calculate the target insertion index.
*   The client MUST render a vertical insertion indicator line between adjacent tabs.
*   The indicator MUST use accent styling: width 2 pixels and glowing drop shadow.
*   Dropping the tab MUST splice the file path into the new array position.
*   The client MUST re-render the tab strip and persist the updated order to disk.

### 6.3 Cross-Panel Transfer
*   The user SHALL drag any tab from Pane 1 and drop it onto Pane 2.
*   Hovering over Pane 2 MUST display a pulsing dashed accent border highlight.
*   Dropping the tab MUST open the file in Pane 2 and set focus to Pane 2.
*   The user SHALL drag tabs from Pane 2 back onto Pane 1 to consolidate views.

### 6.4 Auto-Split Drop Ribbon
*   When dragging a tab while Pane 2 is collapsed, the right edge MUST display a drop ribbon.
*   The drop ribbon label MUST display `[ ◫ Drop to Split Right ]`.
*   Dropping a tab onto the ribbon MUST open Pane 2 in vertical split mode.
*   The dropped file MUST activate inside the newly opened Pane 2 immediately.

---

## 7. Optimistic Concurrency Control and Conflict Engine

Autonomous agents and git commands modify files concurrently on disk.
Cockpit vNext prevents silent data loss through optimistic concurrency control.

### 7.1 Filesystem Modification Time Tracking
*   Every `GET /api/fs/file` response MUST return file content and float timestamp `mtime`.
*   Every `PUT /api/fs/file` request MUST supply `expected_mtime` matching the read timestamp.
*   Before writing bytes, the compute daemon MUST compare disk `mtime` against `expected_mtime`.
*   If disk `mtime` is greater than `expected_mtime`, the daemon MUST reject the write.
*   The daemon MUST respond with HTTP status `409 Conflict`.
*   The daemon SHALL bypass this check only when the request sets `force: true`.

### 7.2 Auto-Save Suspension and Conflict Bar
*   Upon receiving HTTP 409 Conflict, the client MUST pause the debounced auto-save loop.
*   The client MUST NOT overwrite external modifications automatically.
*   The client MUST render an inline conflict bar directly above the Monaco viewport.
*   The conflict bar MUST display: `⚠️ File was modified on disk by an external process.`

### 7.3 Conflict Resolution Actions
*   The conflict bar MUST provide two explicit action buttons:
*   **Action 1: `[ Keep My Changes (Overwrite) ]`:**
    *   Clicking this button MUST issue `PUT /api/fs/file` with `force: true`.
    *   The daemon writes the local buffer to disk and returns the new `mtime`.
    *   The client hides the conflict bar and resumes auto-save.
*   **Action 2: `[ Discard My Changes & Reload ]`:**
    *   Clicking this button MUST discard unsaved local buffer changes.
    *   The client fetches fresh disk content via `GET /api/fs/file`.
    *   Monaco updates its model value and hides the conflict bar.

---

## 8. Named Context Snapshots and Crash Resilience

Session contexts MUST NOT suffer destructive deletion on process completion or crash.

### 8.1 Automatic Non-Destructive Archiving
*   Terminating or deleting a session MUST NOT destroy its working set.
*   The compute daemon MUST archive the session context to `session_contexts.json`.
*   The archive record MUST capture open files, active file, and all Monaco ViewStates.
*   The archive record MUST capture session command, profile, and working directory.

### 8.2 Default Naming and Date Collision Handling
*   Archived contexts MUST take the session display label as their default template name.
*   If a context with that name already exists, the daemon MUST resolve the collision.
*   The daemon MUST append the date string: `<name> (YYYY-MM-DD)`.
*   If multiple collisions occur on the same date, the daemon MUST append `<name> (YYYY-MM-DD HH:MM)`.
*   This rule guarantees that auto-saving never overwrites prior context snapshots.

### 8.3 Post-Hoc Renaming and Reusable Templates
*   The user SHALL rename any archived context directly from the interface.
*   Clicking the pencil icon beside a context MUST activate in-place editing.
*   The client application SHALL issue `PATCH /api/workspaces/{id}/session-contexts/{context_id}`.
*   Users MAY mark any snapshot as a permanent template (`is_named_template: true`).

### 8.4 Continuous Auto-Snapshotting for Crash Resilience
*   The client application SHALL run a periodic snapshot timer every 30 seconds.
*   The timer MUST snapshot active session working sets to `$XDG_DATA_HOME`.
*   If the browser tab, compute daemon, or host crashes, zero working sets are lost.
*   Upon restarting Cockpit, all active session configurations remain intact.

### 8.5 Context Restoration and Resurrect Banner
*   The New Session launch modal MUST include a `Context / Working Set` dropdown selector.
*   The selector MUST list blank ambient mode, recent closed sessions, and named templates.
*   Selecting a context MUST restore all open tabs and cursor coordinates upon launch.
*   When zero sessions run, the empty stage MUST display a quick resurrect button.
*   The button label MUST state: `[ ↺ Restore Last Closed Session Context ]`.
*   Clicking this button MUST restore the most recently closed session in one click.

### 8.6 Storage Retention Hygiene
*   Automatic closed session snapshots MUST rotate using a First-In First-Out policy.
*   The daemon MUST cap automatic closed snapshots at 20 entries per workspace.
*   Named templates and explicitly renamed contexts MUST NOT rotate out.
*   The daemon MUST retain named templates indefinitely until manual deletion.

---

## 9. Data Schemas and Wire Protocol Contracts

### 9.1 TypeScript Interfaces
```typescript
export interface MonacoCursorPosition {
  readonly lineNumber: number;
  readonly column: number;
}

export interface MonacoSelectionRange {
  readonly startLineNumber: number;
  readonly startColumn: number;
  readonly endLineNumber: number;
  readonly endColumn: number;
}

export interface StoredViewState {
  readonly scrollTop: number;
  readonly scrollLeft: number;
  readonly primaryPosition: MonacoCursorPosition;
  readonly selections: MonacoSelectionRange[];
}

export interface SessionWorkingSetData {
  readonly sessionId: string;
  readonly openFiles: string[];
  readonly activeFile: string | null;
  readonly viewStates: Record<string, StoredViewState>;
}

export interface SessionContextSnapshotData {
  readonly id: string;
  readonly workspaceId: string;
  readonly sessionName: string;
  readonly sessionLabel: string | null;
  readonly command: string;
  readonly profile: string | null;
  readonly workingDir: string;
  readonly createdAt: string;
  readonly closedAt: string | null;
  readonly isNamedTemplate: boolean;
  readonly templateName: string | null;
  readonly workingSet: SessionWorkingSetData;
}

export interface FileReadResponse {
  readonly content: string;
  readonly mtime: number;
}

export interface FileWriteRequest {
  readonly path: string;
  readonly content: string;
  readonly expectedMtime?: number;
  readonly force?: boolean;
}
```

### 9.2 JSON Schema Definitions (Draft 2020-12)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "SessionWorkingSetData",
  "type": "object",
  "required": ["sessionId", "openFiles", "viewStates"],
  "properties": {
    "sessionId": { "type": "string" },
    "openFiles": {
      "type": "array",
      "items": { "type": "string" }
    },
    "activeFile": { "type": ["string", "null"] },
    "viewStates": {
      "type": "object",
      "additionalProperties": {
        "type": "object",
        "required": ["scrollTop", "scrollLeft", "primaryPosition"],
        "properties": {
          "scrollTop": { "type": "number" },
          "scrollLeft": { "type": "number" },
          "primaryPosition": {
            "type": "object",
            "required": ["lineNumber", "column"],
            "properties": {
              "lineNumber": { "type": "integer", "minimum": 1 },
              "column": { "type": "integer", "minimum": 1 }
            }
          }
        }
      }
    }
  }
}
```

### 9.3 Rust Domain Models
```rust
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredViewState {
    pub scroll_top: f64,
    pub scroll_left: f64,
    pub line_number: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionWorkingSet {
    pub session_id: String,
    pub open_files: Vec<String>,
    pub active_file: Option<String>,
    pub view_states: HashMap<String, StoredViewState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionContextSnapshot {
    pub id: String,
    pub workspace_id: String,
    pub session_name: String,
    pub session_label: Option<String>,
    pub command: String,
    pub profile: Option<String>,
    pub working_dir: String,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub is_named_template: bool,
    pub template_name: Option<String>,
    pub working_set: SessionWorkingSet,
}
```

### 9.4 REST API Contracts

#### `GET /api/workspaces/{workspace_id}/editor-state`
*   **Purpose:** Retrieve the active editor state for the workspace.
*   **Response Status:** `200 OK`

#### `PUT /api/workspaces/{workspace_id}/editor-state`
*   **Purpose:** Persist open tabs, active tab, and split layout.
*   **Request Body:** `SessionWorkingSetData`
*   **Response Status:** `200 OK`

#### `PUT /api/fs/file`
*   **Purpose:** Write file content with optimistic concurrency control.
*   **Request Body:**
```json
{
  "path": "src/main.rs",
  "content": "fn main() {\n    println!(\"Hello\");\n}\n",
  "expected_mtime": 1733075200.123,
  "force": false
}
```
*   **Response Status:** `200 OK`
*   **Error Response (HTTP 409 Conflict):**
```json
{
  "detail": "File modified on disk by an external process",
  "disk_mtime": 1733075245.987
}
```

#### `GET /api/workspaces/{workspace_id}/session-contexts`
*   **Purpose:** List closed session snapshots and named templates.
*   **Response Status:** `200 OK`

#### `PATCH /api/workspaces/{workspace_id}/session-contexts/{context_id}`
*   **Purpose:** Rename an archived context post-hoc.
*   **Request Body:**
```json
{
  "template_name": "Full-Stack Review Environment"
}
```
*   **Response Status:** `200 OK`

---

## 10. UI and Visual Layout Mocks

### 10.1 Multi-Tab Bar with Dirty Indicators
```text
+------------------------------------------------------------------------+
| [📝 app.py * ✖] [📝 test_api.py ✖] [📝 style.css ✖]            [✖ All] |
+------------------------------------------------------------------------+
| from fastapi import FastAPI, Depends...                                |
|                                                                        |
| def create_app() -> FastAPI:                                          |
|     ...                                                                |
+------------------------------------------------------------------------+
```

### 10.2 Inline Concurrency Conflict Resolution Bar
```text
+------------------------------------------------------------------------+
| [📝 app.py * ✖] [📝 test_api.py ✖]                             [✖ All] |
+------------------------------------------------------------------------+
| ⚠️ Conflict: File modified on disk. [Keep My Changes] [Discard & Reload]|
+------------------------------------------------------------------------+
| def create_app() -> FastAPI:                                          |
+------------------------------------------------------------------------+
```

### 10.3 Dual Split View (Vertical 50/50 with Drop Highlight)
```text
+------------------------------------+-----------------------------------+
| [📝 app.py ✖]  [📝 test.py (Drag)] | ◫ Drop Here to Open in Side Pane  |
+------------------------------------+ - - - - - - - - - - - - - - - - - +
|                                    |                                   |
| Monaco Pane 1 (Primary)            | Monaco Pane 2 (Target Drop Zone)  |
|                                    | (Pulsing Accent Border Highlight) |
|                                    |                                   |
+------------------------------------+-----------------------------------+
```

### 10.4 Launch Modal with Saved Context Selector
```text
+------------------------------------------------------------------------+
| Launch New Terminal Session                                            |
+------------------------------------------------------------------------+
| Name:       [ feature-auth-debug                   ]                   |
| Directory:  [ /mnt/projects/c4-brain               ] [Browse]          |
| Command:    [ gemini                               ]                   |
| Profile:    [ Gemini CLI                           ▾]                  |
|                                                                        |
| Context:    [ ⭐ Saved Context / Closed Session    ▾]                  |
|             +--------------------------------------------------------+ |
|             | • feature-auth-debug (6 files, 10m ago)           [ ✏️ ]| |
|             | • feature-auth-debug (2026-12-08) (4 files)       [ ✏️ ]| |
|             | • pipeline-refactor (5 files, 2h ago)             [ ✏️ ]| |
|             | • 🍃 Blank Context (No files open)                     | |
|             +--------------------------------------------------------+ |
|                                                                        |
| [ Cancel ]                                         [ + Launch Session ]|
+------------------------------------------------------------------------+
```

### 10.5 Empty-State One-Click Resurrect Banner
```text
+------------------------------------------------------------------------+
| No active session in this workspace                                    |
|                                                                        |
| [ + New Session ]   [ ↺ Restore Last Closed: 'c4-brain' (4 files) ]    |
+------------------------------------------------------------------------+
```

---

## 11. Traceable Acceptance Criteria

*   **AC-1 (Horizontal Tab Strip):** Open files MUST render as horizontal tab chips with close buttons and path tooltips.
*   **AC-2 (Dirty Indicator):** Modified files MUST display a dirty indicator asterisk until saved to disk.
*   **AC-3 (ViewState Retention):** Switching tabs MUST preserve `scrollTop`, `scrollLeft`, and cursor coordinates without line 1 resets.
*   **AC-4 (Disk Truth Invariant):** Activating a tab MUST read content fresh from disk without stale memory caching.
*   **AC-5 (Per-Session Isolation):** Switching sessions MUST swap both the terminal stream and the editor tab set simultaneously.
*   **AC-6 (Ambient Mode):** Files viewed when zero sessions run MUST bind to `__ambient__` without polluting session working sets.
*   **AC-7 (Fork on Create):** Creating a new session MUST clone the active working set for immediate context inheritance.
*   **AC-8 (Split Orientations):** The stage MUST support Single, Vertical 50/50, and Horizontal 50/50 split configurations.
*   **AC-9 (Tab Drag Reorder):** Dragging tabs horizontally MUST display an insertion indicator line and reorder the array.
*   **AC-10 (Cross-Pane Transfer):** Dragging a tab onto Pane 2 MUST open that file in Pane 2 and transfer focus.
*   **AC-11 (Auto-Split Drop):** Dragging a tab to the right edge when Pane 2 is closed MUST open vertical split mode.
*   **AC-12 (Concurrency Conflict):** Attempting to save a file modified externally MUST trigger HTTP 409 and show the conflict bar.
*   **AC-13 (Non-Destructive Archive):** Terminating a session MUST archive its working set into `session_contexts.json`.
*   **AC-14 (Date Collision Handling):** Context auto-saving MUST append the date string if a context with that name exists.
