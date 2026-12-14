# Cockpit vNext Functional Product Specifications

Welcome to the **Cockpit vNext Functional Product Specifications**.
This directory defines the end-to-end user experience, screen anatomy, UI workflows, and developer interaction models for Cockpit vNext (`repos/cockpit-vnext`).

These specifications ground the product in real-world usage patterns, incorporating all 16 historical Feature Requests delivered and accepted in Cockpit v0 (`repos/cockpit/docs/feature_requests/`) alongside the vNext nomadic client architectures.

---

## 🧭 Functional Specifications Index

*   **`01_studio_shell_and_command_bar.md` (`COCKPIT-VNEXT-FUNC-001`)**
    *   Four-panel studio layout anatomy (Top Command Bar, Left File Tree, Center Monaco Editor/Content Stage, Right Live Terminal Stage, Bottom Session Bar).
    *   Consolidated 3-zone Header Command Bar (Workspace picker, segmented view toggles, `+ New Session`, ingress badge).
    *   Non-conflicting modal Leader Hotkey system (`Alt+Space` / `Ctrl+B` HUD).
    *   Calibrated GitHub Dark color palette.
*   **`02_workspace_file_explorer.md` (`COCKPIT-VNEXT-FUNC-002`)**
    *   Interactive directory tree with folder expand/collapse state persistence per workspace.
    *   Extension-based file glyphs and real-time git status indicators (`M`, `U`, clean).
    *   File CRUD operations, context menu, and keyboard shortcuts (`F2`, `Delete`, `Ctrl+D`).
    *   Global Quick Switcher / Fuzzy File Finder (`Ctrl+P`).
    *   Drag-and-drop file opening and split creation.
*   **`03_session_management_and_terminal_stage.md` (`COCKPIT-VNEXT-FUNC-003`)**
    *   Dynamic bottom session bar with automatic empty-state collapse.
    *   Inline session renaming via tab double-click or stage header.
    *   Session Working vs. Idle detection parsing ANSI OSC escape titles (`Thinking...` vs `Idle`).
    *   Chat session ID detection and one-click resumption for `gemini` and `agy`.
    *   Seamless reconnection engine with exponential backoff, jitter, and stacking toasts.
*   **`04_editor_working_sets_and_splits.md` (`COCKPIT-VNEXT-FUNC-004`)**
    *   Multi-tab Monaco editor with ViewState retention (cursor, scroll coordinates).
    *   Per-session working set binding and `__ambient__` workspace exploration context.
    *   Split stage orientations (Single, Vertical 50/50, Horizontal 50/50).
    *   HTML5 Drag-and-drop tab reordering and cross-pane transfer.
    *   Optimistic Concurrency Control (OCC) and inline HTTP 409 conflict resolution bar.
    *   Named session context snapshots, crash recovery, and template restoration.
*   **`05_integrated_viewers_and_web_preview.md` (`COCKPIT-VNEXT-FUNC-005`)**
    *   Live GitHub-Flavored Markdown preview with debounced updates and proportional scroll lock.
    *   Integrated raster and vector Image Viewer with canvas pan, zoom, and transparency grid.
    *   Embedded HTML Presentation Slide and Webpage Viewer with 16:9 / 4:3 aspect ratio toggles.
    *   Dev server reverse proxy with PTY port auto-detection and WebSocket HMR tunneling.
*   **`06_nomadic_mobile_satellite.md` (`COCKPIT-VNEXT-FUNC-006`)**
    *   Adaptive single-pane layout time-multiplexing across `Files`, `Code`, `Terminal`, `Web`, `Drawing`.
    *   Fixed 56px bottom navigation bar with modified files and running session badges.
    *   40px Touch Accessory Bar pinned above virtual keyboard with `pointerdown.preventDefault()` latched modifiers (`Ctrl`, `Alt`) and programming key cluster.
*   **`07_drawing_whiteboard_canvas.md` (`COCKPIT-VNEXT-FUNC-007`)**
    *   Integrated architecture sketchpad and whiteboard canvas.
    *   Architecture Brainstorming Gate governing stroke representation, vector persistence, and stylus latency.

---

## 📊 Feature Request Traceability Matrix (v0 -> vNext)

Every feature request from Cockpit v0 is preserved, modernized, and codified into these specifications:

*   **`FR-COCKPIT-001` (Chat Session ID Detection & Resumption):**
    *   Specified in `03_session_management_and_terminal_stage.md` (Section 5).
*   **`FR-COCKPIT-002` (4-Panel Workspace Studio & Monaco Editor):**
    *   Specified in `01_studio_shell_and_command_bar.md` (Section 3) and `02_workspace_file_explorer.md`.
*   **`FR-COCKPIT-003` (Inline Session Renaming):**
    *   Specified in `03_session_management_and_terminal_stage.md` (Section 4).
*   **`FR-COCKPIT-004` (Seamless Server Redeploy & Reconnect Loop):**
    *   Specified in `03_session_management_and_terminal_stage.md` (Section 6).
*   **`FR-COCKPIT-005` (Non-Conflicting Leader Key System):**
    *   Specified in `01_studio_shell_and_command_bar.md` (Section 5).
*   **`FR-COCKPIT-006` (Header Toolbar Ergonomic Consolidation):**
    *   Specified in `01_studio_shell_and_command_bar.md` (Section 4).
*   **`FR-COCKPIT-007` (Interface Color Palette Overhaul):**
    *   Specified in `01_studio_shell_and_command_bar.md` (Section 6).
*   **`FR-COCKPIT-008` (Integrated Markdown Preview & Scroll Sync):**
    *   Specified in `05_integrated_viewers_and_web_preview.md` (Section 3).
*   **`FR-COCKPIT-009` (Per-Session Working Set Binding):**
    *   Specified in `04_editor_working_sets_and_splits.md` (Section 4).
*   **`FR-COCKPIT-010` (Session Working vs. Idle Detection):**
    *   Specified in `03_session_management_and_terminal_stage.md` (Section 4.3).
*   **`FR-COCKPIT-011` (Bottom Session Bar Empty-State Collapse):**
    *   Specified in `03_session_management_and_terminal_stage.md` (Section 3.1).
*   **`FR-COCKPIT-012` (Multi-File Editor Tabs, ViewState & Conflict Bar):**
    *   Specified in `04_editor_working_sets_and_splits.md` (Section 3 & 6).
*   **`FR-COCKPIT-013` (Integrated Image Viewer & Media Canvas):**
    *   Specified in `05_integrated_viewers_and_web_preview.md` (Section 4).
*   **`FR-COCKPIT-014` (Embedded HTML Slide & Webpage Viewer):**
    *   Specified in `05_integrated_viewers_and_web_preview.md` (Section 5).
*   **`FR-COCKPIT-015` (Drag-and-Drop Tab Reordering & Transfers):**
    *   Specified in `04_editor_working_sets_and_splits.md` (Section 5).
*   **`FR-COCKPIT-016` (Session Context Snapshots & Crash Recovery):**
    *   Specified in `04_editor_working_sets_and_splits.md` (Section 7).

---

## 🛡️ Writing Standard: ASD-STE100 & Zero Tables

All functional specifications strictly enforce:
*   Sentences limited to $\le 20$ words where practical.
*   Active voice with clear, unambiguous subject-verb constructions.
*   Explicit RFC 2119 imperatives (`SHALL`, `MUST`, `SHALL NOT`, `MUST NOT`).
*   Zero Markdown tables (all structured information is formatted as clean bullet points, bold key-values, and indented lists).
