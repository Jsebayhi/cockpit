# Session Management and Terminal Stage Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-003`
*   **System Component:** `session-management-and-terminal-stage`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant (Sentences $\le 20$ words)
*   **Target Architecture:** Cockpit vNext (`cockpitd`, `apps/desktop`, `packages/web`)

---

## 1. Purpose and Scope

This specification defines session management and terminal stage capabilities for Cockpit vNext.
The document formalizes the bottom session tab bar and inline session renaming.
It specifies the working versus idle detection engine and agent chat resumption.
It details the seamless reconnect engine and toast notifications.

This document grounds its requirements in five foundational feature specifications:
*   `FR-COCKPIT-001`: Chat Session ID Detection and Seamless Resumption.
*   `FR-COCKPIT-003`: Inline Session Renaming.
*   `FR-COCKPIT-004`: Seamless Server Redeploy and Exponential Backoff Reconnection.
*   `FR-COCKPIT-010`: Session Working versus Idle State Detection.
*   `FR-COCKPIT-011`: Streamlined Bottom Session Bar and Empty-State Dynamic Collapse.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Execution Session:** A headless PTY process running under the supervision of `cockpitd`.
*   **Session Identifier (`SessionId`):** An immutable unique slug or UUID identifying a PTY process.
*   **Session Label:** A mutable, human-readable display alias for an Execution Session.
*   **Bottom Session Bar:** A horizontal strip at the bottom of the workspace stage.
*   **Stage Header:** The top horizontal bar above the active terminal or editor viewport.
*   **ANSI OSC Escape Sequence:** Operating System Command escape sequences emitted by terminal programs.
*   **Working State:** A state where an agent or command executes computation or tools.
*   **Idle State:** A state where a command waits for user input at a prompt.
*   **Toast Notification:** A non-blocking, accessible floating notification container.

---

## 3. Right Live Terminal Stage Architecture

The interactive live terminal serves as the active execution and command canvas, docking along the right edge of the desktop studio viewport (`index.html` line 144: `Monaco Editor (Middle) + Live Terminal (Right)`).

### 3.1 Spatial Right Stage Docking
*   The terminal stage SHALL dock along the right edge of the desktop studio viewport (`Panel 4`).
*   The terminal stage sits to the right of the Center Monaco Editor stage (`Panel 3`).
*   When the center editor panel is collapsed, the right terminal stage MUST expand to fill 100 percent of remaining stage width.
*   When the center editor is open, the center editor and right terminal share the stage side-by-side.
*   A resizable vertical splitter (`#resizer-editor`) SHALL allow adjusting the width ratio between the center editor and right terminal.

### 3.2 Terminal Stage Header
*   A dedicated stage header bar SHALL dock immediately above the `xterm.js` canvas.
*   The stage header SHALL display the active session status dot (idle green vs working pulsing blue).
*   The stage header SHALL display the editable session label (`FR-COCKPIT-003`).
*   The stage header SHALL display the terminal geometry badge (e.g. `120x34`).
*   The stage header SHALL provide quick action buttons for Detach, Popout, and Clear Buffer.

---

## 4. Bottom Session Navigation Bar

The bottom session bar provides quick access to all sessions in the active workspace.

### 3.1 Empty-State Dynamic Collapse
*   The client application SHALL observe the number of active sessions for the workspace.
*   When a workspace contains zero active sessions, the bottom bar MUST collapse completely.
*   The client SHALL apply the CSS class `hidden` with `display: none !important`.
*   Collapsing the bar SHALL yield its vertical height to active stage panels.
*   When the user launches or attaches a session, the bar MUST unhide immediately.
*   The client application SHALL NOT display empty dark horizontal strips.

### 3.2 Uncapped Horizontal Scrolling
*   The bottom session bar SHALL arrange session pills in a single flex row.
*   The session tab container MUST configure `overflow-x: auto` and `overflow-y: hidden`.
*   The client application SHALL hide standard browser scrollbars.
*   Session tabs MUST NOT wrap to a second line under any viewport width.
*   The user SHALL pan the session strip horizontally using a mouse wheel or swipe gesture.
*   The container MUST maintain fluid 60 frames per second kinetic scrolling.

### 3.3 Streamlined Layout and Visual Affordances
*   The client application SHALL NOT display redundant static prefix labels.
*   The client MUST remove all static labels such as `⚡ Sessions:`.
*   The left boundary of the tab strip MUST align with the quick launch button.
*   Each session pill SHALL render the status dot, display label, and close button.
*   The active session pill MUST receive distinct accent highlight styling.
*   The right side of the bar SHALL display attached session dimensions.

---

## 4. Inline Session Renaming

Operators manage multiple parallel agent sessions and test runners.
Cockpit vNext SHALL allow instant in-place renaming of any session.

### 4.1 Interaction Model
*   The user SHALL initiate renaming by clicking the title in the stage header.
*   The user SHALL initiate renaming by double-clicking a tab in the bottom bar.
*   The user SHALL initiate renaming by clicking the pencil edit icon.
*   Activating rename mode MUST swap the text label with an interactive input field.
*   The client application SHALL select all text inside the input field automatically.

### 4.2 Keyboard Affordances and Input Validation
*   Pressing `Enter` MUST commit the new session label.
*   Pressing `Escape` MUST cancel the edit and restore the previous label.
*   A blur event on the input field MUST commit the change if the value changed.
*   Session labels MUST range between 1 and 64 characters in length.
*   The client and daemon MUST strip control characters from input strings.
*   The client and daemon MUST sanitize HTML tags to prevent cross-site scripting.
*   Empty labels or whitespace-only strings MUST be rejected with HTTP status 400.

### 4.3 Connection Stability Invariant
*   Renaming a session MUST update only the mutable display label.
*   The system SHALL NOT modify the immutable internal `SessionId` or tmux slug.
*   Renaming a session MUST NOT interrupt active WebSocket terminal streams.
*   The PTY process on the host MUST continue running without pause or signal dispatch.

### 4.4 Metadata Persistence
*   The client application SHALL issue `PATCH /api/sessions/{session_id}` on commit.
*   The daemon MUST persist updated labels to standard XDG data storage.
*   The daemon SHALL record labels in `$XDG_DATA_HOME/cockpit/sessions_meta.json`.
*   Reloading the browser page MUST restore custom labels across all UI elements.

---

## 5. Session Working and Idle Status Engine

Autonomous CLI agents emit dynamic status titles during multi-turn reasoning and tool execution.
Cockpit vNext SHALL reflect active versus idle states across all interface surfaces.

### 5.1 ANSI OSC Title Escape Sequence Parsing
*   Terminal processes emit Operating System Command titles using `OSC 0` and `OSC 2`.
*   The escape sequence format is `\x1b]0;<title>\x07` or `\x1b]2;<title>\x07`.
*   The web terminal component (`xterm.js`) MUST intercept title change sequences.
*   The client SHALL register the `terminal.onTitleChange` event listener.
*   The client parser MUST extract operational keywords from emitted title strings.
*   Keywords `thinking`, `busy`, `working`, `generating`, and `running` indicate the Working State.
*   Keywords `idle`, `ready`, and `waiting` indicate the Idle State.

### 5.2 Visual Indicators for Working versus Idle States
*   **Working State (`.status-dot.working`):**
    *   The client MUST render a pulsing blue and amber status dot.
    *   The animation MUST pulse continuously between opacity 0.6 and 1.0.
    *   The client SHALL display an hourglass or spinner glyph beside the title.
*   **Idle State (`.status-dot.idle`):**
    *   The client MUST render a steady crisp emerald green status dot.
    *   The dot MUST remain solid with zero pulse animation.
*   **Stopped State (`.status-dot.stopped`):**
    *   The client MUST render a dimmed gray status dot.
    *   This state indicates process exit or disconnect.

### 5.3 Browser Tab Title Synchronization
*   The client application SHALL synchronize `document.title` with the active session state.
*   When the active session enters Working State, `document.title` MUST begin with `(⏳ Thinking)`.
*   When the active session enters Idle State, `document.title` MUST begin with `(✅ Ready)`.
*   The browser tab title MUST update even when the user views other desktop windows.
*   This mechanism informs developers when background agent reasoning finishes.

### 5.4 Background Session State Inspection
*   Sessions running in unattached background tabs MUST maintain accurate activity status.
*   The compute daemon MUST inspect tmux pane titles and active process names periodically.
*   The daemon SHALL inspect background panes every 3000 milliseconds.
*   The daemon SHALL broadcast updated execution states over the status channel.
*   Background tab pills in the bottom bar MUST update their status dots accordingly.

---

## 6. Chat Session ID Detection and Resumption

When running AI CLI tools (`gemini` or `agy`), conversations exist as durable files.
Cockpit vNext SHALL link terminal sessions to underlying chat conversation histories.

### 6.1 Gemini CLI Session Binding
*   When launching a Gemini session, the daemon SHALL generate a unique UUID v4.
*   The daemon MUST pass `--session-id <uuid>` to the `gemini` command line.
*   The daemon MUST record `{ session_id, provider: "gemini", chat_uuid }` in XDG state.
*   The daemon SHALL inspect `~/.gemini/tmp/*/chats/` for conversation files.
*   The daemon SHALL parse `.jsonl` chat headers to extract titles and timestamps.
*   Resuming a conversation MUST execute `gemini --resume <id>` in a new session.

### 6.2 Antigravity CLI (`agy`) Conversation Registry
*   The daemon SHALL discover existing conversations for the active workspace.
*   The daemon MUST query local Antigravity records or run `agy conversations list`.
*   The daemon SHALL extract conversation UUIDs, modification timestamps, and titles.
*   Resuming an Antigravity conversation MUST execute `agy -r <conversation_id>`.

### 6.3 Resumption User Interface Ergonomics
*   The stage header SHALL display a `[ 🔄 Resume Chat ]` button beside New Session.
*   Clicking the button MUST open the Conversation Resumption modal.
*   The modal MUST list conversations sorted by descending modification time.
*   Each entry SHALL display conversation title, relative timestamp, and size.
*   Each entry MUST provide a one-click `[ Resume ]` button.
*   Session tabs bound to active chats SHALL display provider badges (`♊` or `🚀`).

---

## 7. Seamless Reconnect Engine

Server restarts and transient network blips MUST NOT strand developers or corrupt buffers.

### 7.1 Reconnection Protocol with Exponential Backoff
*   When a WebSocket stream drops, the client MUST transition to `RECONNECTING` state.
*   The client MUST NOT display blocking native browser `alert()` dialogs.
*   The client SHALL start reconnection attempts with an initial delay of 500 milliseconds.
*   The backoff multiplier MUST be 1.5.
*   The client MUST add random jitter of $\pm 20\%$ to each delay calculation.
*   The maximum backoff ceiling MUST NOT exceed 8000 milliseconds.
*   The client SHALL attempt reconnection up to 20 consecutive times.
*   During reconnection, the client SHALL poll `GET /api/health` as a readiness probe.

### 7.2 Terminal Buffer and Scrollback Preservation
*   Upon connection loss, the client MUST preserve all existing `xterm.js` cell buffers.
*   The client MUST NOT clear the terminal canvas.
*   The client MUST lock terminal input to read-only mode during disconnect.
*   Upon reconnection, the client MUST re-attach the active WebSocket stream.
*   The client MUST NOT duplicate prompt text or re-emit prior scrollback.
*   The client SHALL execute `fitAddon.fit()` and notify the daemon of terminal dimensions.

### 7.3 Non-Blocking Stacking Toast Notifications
*   The client application SHALL eliminate all native browser `alert()` calls.
*   The client MUST render all messages via a Toast Notification Manager.
*   Toasts MUST render in a floating container at the bottom-right viewport corner.
*   Toasts SHALL stack vertically in chronological order.
*   Toasts MUST support types `info`, `success`, `warning`, and `error`.
*   Success and info toasts MUST dismiss automatically after 4000 milliseconds.
*   Error toasts SHALL remain visible until the user dismisses them.
*   Toasts MUST NOT block mouse clicks or keyboard input on underlying panels.

### 7.4 Reconnection Status Indicator
*   When disconnected, the stage header status dot MUST pulse with an orange color.
*   The stage header MUST display a floating pill: `🔄 Reconnecting... (Attempt N)`.
*   Upon reconnection, the pill MUST disappear immediately.
*   The client SHALL emit a green toast: `✅ Reconnected to Cockpit`.

---

## 8. Data Schemas and Wire Protocol Contracts

### 8.1 TypeScript Interfaces
```typescript
export type ExecutionStatus = "working" | "idle" | "stopped";

export type ConnectionState = "connected" | "connecting" | "reconnecting" | "offline";

export interface SessionMetadata {
  readonly id: string;
  readonly label: string;
  readonly workingDir: string;
  readonly status: ExecutionStatus;
  readonly paneTitle: string | null;
  readonly activeCommand: string | null;
  readonly chatBinding?: ChatSessionBinding;
}

export interface ChatSessionBinding {
  readonly provider: "gemini" | "agy";
  readonly conversationId: string;
  readonly title: string;
}

export interface ConversationSummary {
  readonly id: string;
  readonly provider: "gemini" | "agy";
  readonly title: string;
  readonly modifiedAt: string;
  readonly sizeBytes: number;
  readonly resumeArg: string;
}

export interface SessionRenameRequest {
  readonly label: string;
}

export interface ChatResumeRequest {
  readonly provider: "gemini" | "agy";
  readonly conversationId: string;
  readonly workspace: string;
}
```

### 8.2 JSON Schema Definitions (Draft 2020-12)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "SessionMetadata",
  "type": "object",
  "required": ["id", "label", "workingDir", "status"],
  "properties": {
    "id": { "type": "string" },
    "label": { "type": "string", "minLength": 1, "maxLength": 64 },
    "workingDir": { "type": "string" },
    "status": { "type": "string", "enum": ["working", "idle", "stopped"] },
    "paneTitle": { "type": ["string", "null"] },
    "activeCommand": { "type": ["string", "null"] },
    "chatBinding": {
      "type": "object",
      "required": ["provider", "conversationId", "title"],
      "properties": {
        "provider": { "type": "string", "enum": ["gemini", "agy"] },
        "conversationId": { "type": "string" },
        "title": { "type": "string" }
      }
    }
  }
}
```

### 8.3 Rust Domain Models
```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionStatus {
    Working,
    Idle,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: String,
    pub label: String,
    pub working_dir: String,
    pub status: ExecutionStatus,
    pub pane_title: Option<String>,
    pub active_command: Option<String>,
    pub chat_binding: Option<ChatSessionBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSessionBinding {
    pub provider: String,
    pub conversation_id: String,
    pub title: String,
}
```

### 8.4 REST API Contracts

#### `GET /api/health`
*   **Purpose:** Fast readiness probe for the client retry loop.
*   **Response Status:** `200 OK`
*   **Response Body:**
```json
{
  "status": "ok",
  "version": "0.4.0",
  "uptime_seconds": 1420
}
```

#### `PATCH /api/sessions/{session_id}`
*   **Purpose:** Update mutable session display label.
*   **Request Body:**
```json
{
  "label": "Auth Bugfix Investigation"
}
```
*   **Response Status:** `200 OK`
*   **Error Responses:**
    *   `400 Bad Request`: Label is blank or exceeds 64 characters.
    *   `404 Not Found`: Session identifier does not exist.

#### `GET /api/chats`
*   **Purpose:** Discover past conversation files for a workspace.
*   **Query Parameters:**
    *   `workspace` (string, required): Absolute directory path.
    *   `provider` (string, optional): Filter by `gemini` or `agy`.
*   **Response Status:** `200 OK`
*   **Response Body:**
```json
{
  "workspace": "/mnt/projects/c4-brain",
  "conversations": [
    {
      "id": "2026-12-01T10-15-30-a1b2c3d4",
      "provider": "gemini",
      "title": "Refactor Session Reconnect Engine",
      "modified_at": "2026-12-01T10:45:00Z",
      "size_bytes": 1048576,
      "resume_arg": "--resume 1"
    }
  ]
}
```

#### `POST /api/sessions/resume`
*   **Purpose:** Launch a new session attached to a saved conversation.
*   **Request Body:**
```json
{
  "provider": "gemini",
  "conversation_id": "2026-12-01T10-15-30-a1b2c3d4",
  "workspace": "/mnt/projects/c4-brain"
}
```
*   **Response Status:** `201 Created`

---

## 9. UI and Visual Layout Mocks

### 9.1 Streamlined Bottom Session Bar with Active Working State
```text
+------------------------------------------------------------------------+
| Active Terminal Stage Viewport                                         |
|                                                                        |
| $ gemini "Analyze test coverage for auth module"                       |
| Thinking...                                                            |
|                                                                        |
+------------------------------------------------------------------------+
| [🔵 gemini-auth ⏳ ✖] [🟢 test-runner ✖] [🟢 bash-dev ✖] [+]   Attached 80x24|
+------------------------------------------------------------------------+
```

### 9.2 Empty-State Dynamic Collapse (Zero Sessions)
```text
+------------------------------------------------------------------------+
| Full-Height Monaco Editor or Welcome Overlay                           |
|                                                                        |
| (Stage canvas expands to occupy 100% vertical viewport height)         |
|                                                                        |
+------------------------------------------------------------------------+
(Bottom session bar dynamically hidden)
```

### 9.3 Inline Session Renaming in Stage Header
```text
+------------------------------------------------------------------------+
| 🔵 [gemini] [ Auth Bugfix Refactor___________ ] (Enter: save, Esc: cancel) |
+------------------------------------------------------------------------+
```

### 9.4 Reconnection Pill and Non-Blocking Toast
```text
+------------------------------------------------------------------------+
| 🟠 [gemini] Auth Bugfix Refactor     [🔄 Reconnecting... 1.5s]  [Detach]|
+------------------------------------------------------------------------+
|                                                                        |
| [Terminal scrollback retained - read only until reconnected]           |
|                                                                        |
|                                     +--------------------------------+ |
|                                     | ⚠️ Connection lost. Retrying... | |
|                                     +--------------------------------+ |
+------------------------------------------------------------------------+
```

---

## 10. Traceable Acceptance Criteria

*   **AC-1 (Dynamic Collapse):** The bottom session bar MUST hide completely when a workspace has zero active sessions.
*   **AC-2 (Immediate Expansion):** Launching or attaching a session MUST unhide the bottom session bar immediately.
*   **AC-3 (Prefix Label Removal):** The bottom session bar MUST NOT display static text such as `⚡ Sessions:`.
*   **AC-4 (Uncapped Scroll):** Opening twenty session pills MUST maintain a single horizontal row with horizontal scrolling.
*   **AC-5 (Inline Renaming):** Double-clicking a tab or clicking the title MUST activate in-place text editing.
*   **AC-6 (Stream Invariance):** Committing a new label MUST NOT interrupt active WebSocket terminal streams.
*   **AC-7 (OSC Title Capture):** The terminal component MUST parse `OSC 0` and `OSC 2` titles and update session state.
*   **AC-8 (Visual Status Dots):** Working sessions MUST display pulsing blue dots; idle sessions MUST display steady green dots.
*   **AC-9 (Browser Tab Sync):** `document.title` MUST update dynamically to reflect working or ready states.
*   **AC-10 (Chat Resumption):** The client MUST list past chat IDs and resume conversations with one click.
*   **AC-11 (Exponential Backoff):** Reconnection MUST retry starting at 500 milliseconds with jitter up to 8000 milliseconds.
*   **AC-12 (Buffer Preservation):** Reconnecting MUST preserve existing terminal scrollback without blanking or prompt repetition.
*   **AC-13 (Zero Native Alerts):** The application MUST NOT call native `alert()` and MUST use toast notifications.
