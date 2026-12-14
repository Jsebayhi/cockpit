# Workspace File Explorer Functional Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-002`
*   **System Component:** `packages/web / client-experience / file-explorer`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document specifies the Workspace File Explorer for Cockpit vNext.
The explorer provides an interactive directory tree for inspecting and organizing workspace files.
The component remembers folder expansion states across sessions for each workspace.
The component displays extension icons and real-time git status indicators.
The component supports keyboard shortcuts, context menus, quick fuzzy file switching, and drag-and-drop actions.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Directory Tree:** The hierarchical visual representation of files and folders within a workspace.
*   **Expansion Memory:** The persistent set of directory paths marked expanded for a specific workspace.
*   **Git Status Indicator:** Visual badges and colors reflecting clean, modified, or untracked file states.
*   **Quick Switcher:** A fuzzy search modal invoked via keyboard shortcut to locate and open files rapidly.
*   **Drop Target:** An editor pane region configured to accept dragged file objects.

---

## 3. Directory Tree Architecture and State Memory

The file explorer SHALL render a tree structure representing the active workspace root (`FR-COCKPIT-002`).

### 3.1 Tree Traversal and Ignored Folders
*   The client SHALL query the daemon via `GET /api/fs/tree?path=<dir>&depth=2`.
*   The daemon MUST exclude standard build and dependency directories by default:
    *   `.git`
    *   `node_modules`
    *   `.venv` and `venv`
    *   `target`
    *   `__pycache__`
    *   `.gemini` and `.tmp`
*   The explorer header SHALL display a toggle button for hidden files (`show_hidden: boolean`).
*   Clicking a folder node SHALL toggle its expanded state.
*   Expanding an empty or unindexed folder SHALL trigger an on-demand child fetch (`depth=1`).

### 3.2 Persistent Folder Expansion Memory
*   The client application SHALL track expanded folder paths in an active memory set (`currentExpandedDirs`).
*   The client SHALL persist this set in local workspace storage upon every toggle event.
*   The storage key SHALL follow the schema: `cockpit:workspace:<workspace_id>:expanded_folders`.
*   When reloading a workspace, the client MUST restore directory expansion states automatically.

---

## 4. File Icons and Git Status Indicators

Each node in the directory tree SHALL render descriptive visual indicators.

### 4.1 Extension-Based File Icons
The client application SHALL map file extensions to calibrated glyphs:

*   **Python (`.py`, `.pyi`):** Python glyph (`🐍`).
*   **Rust (`.rs`):** Rust glyph (`🦀`).
*   **Go (`.go`):** Go glyph (`🔷`).
*   **Java (`.java`):** Java glyph (`☕`).
*   **Scala / SBT (`.scala`, `.sbt`):** Scala glyph (`🔴`).
*   **TypeScript / JavaScript (`.ts`, `.tsx`, `.js`, `.jsx`):** Script glyph (`🟨`).
*   **Configuration (`.json`, `.yaml`, `.yml`, `.toml`, `.ini`):** Gear glyph (`⚙️`).
*   **Documentation (`.md`, `.txt`, `.rst`):** Document glyph (`📝`).
*   **Shell Scripts (`.sh`, `.bash`, `.zsh`):** Shell glyph (`🐚`).
*   **Web Assets (`.html`, `.css`, `.svg`):** Globe glyph (`🌐`).
*   **Database (`.sql`):** Storage glyph (`🗄️`).
*   **Default File:** Generic file glyph (`📄`).
*   **Directory:** Folder glyph (`📁` when closed, `📂` when open).

### 4.2 Git Status Visual Indicators
The client SHALL poll `GET /api/git/status?workspace=<workspace_id>` or receive status via WebSocket events.
The client SHALL decorate file nodes according to git state:

*   **Modified Files (`M`):**
    *   The file name SHALL render with the warning color token (`--accent-warning`, `#d29922`).
    *   The node right margin SHALL display an `M` badge.
*   **Untracked / Added Files (`?` / `A`):**
    *   The file name SHALL render with the success color token (`--accent-success`, `#238636`).
    *   The node right margin SHALL display a `U` badge.
*   **Clean Files:**
    *   The file name SHALL render with the standard text token (`--text-primary`, `#f0f6fc`).
    *   The node SHALL display zero badges.
*   **Parent Directory Badges:**
    *   If a directory contains modified or untracked children, the directory node SHALL display a compact count badge.

---

## 5. File Operations and Context Menu

The file explorer SHALL provide full filesystem mutation capabilities.

### 5.1 Explorer Toolbar Actions
The file explorer header SHALL display four quick action icon buttons:
*   `[New File]`: Prompts for a file name within the selected directory.
*   `[New Folder]`: Prompts for a folder name within the selected directory.
*   `[Refresh]`: Re-scans the active workspace tree from disk.
*   `[Collapse All]`: Collapses all open folders and clears expansion memory.

### 5.2 Context Menu and Keyboard Shortcuts
Right-clicking any tree node SHALL open a custom context menu.
The menu SHALL support the following operations and shortcuts:

*   **New File (`Alt+N`):** Creates a file inside the clicked folder.
*   **New Folder (`Alt+Shift+N`):** Creates a directory inside the clicked folder.
*   **Inline Rename (`F2`):** Replaces the node label with an inline text input.
    *   Pressing `Enter` commits the rename request via `POST /api/fs/rename`.
    *   Pressing `Escape` cancels inline renaming without modifications.
*   **Delete (`Delete` or `Cmd+Backspace`):** Prompts for confirmation before calling `DELETE /api/fs/delete`.
*   **Duplicate (`Ctrl+D`):** Duplicates the selected file with a `.copy` suffix.
*   **Copy Path (`Ctrl+Shift+C`):** Copies the absolute filesystem path to clipboard.
*   **Copy Relative Path (`Ctrl+Alt+C`):** Copies the workspace-relative path to clipboard.

---

## 6. Quick Switcher / Fuzzy File Finder (`Ctrl+P`)

The client application SHALL include a global fuzzy file finder modal.

### 6.1 Invocation and Keyboard Capture
*   Pressing `Ctrl+P` or `Cmd+P` MUST open the Quick Switcher dialog.
*   The browser default print dialog MUST be suppressed via `event.preventDefault()`.
*   The modal SHALL focus a text input field immediately upon mounting.

### 6.2 Fuzzy Search Scoring
*   The finder SHALL search across all files in the active workspace.
*   The search engine SHALL match contiguous and non-contiguous character sequences.
*   Matching file names SHALL rank higher than matching directory paths.
*   Exact prefix matches SHALL receive top priority scoring.
*   Matching substrings MUST render with bold accent highlights (`--accent-primary`).

### 6.3 Keyboard Navigation
*   Pressing `ArrowDown` SHALL advance selection to the next search result.
*   Pressing `ArrowUp` SHALL move selection to the previous search result.
*   Pressing `Enter` SHALL open the selected file in the active editor pane and close the modal.
*   Pressing `Alt+Enter` SHALL open the selected file in a secondary split pane.
*   Pressing `Escape` SHALL dismiss the Quick Switcher modal without opening files.

---

## 7. Drag-and-Drop File Opening

The client application SHALL support native HTML5 drag-and-drop interactions from the file tree into editor panes.

### 7.1 Drag Initiation
*   Every file node element in the directory tree SHALL declare `draggable=\"true\"`.
*   Initiating a drag gesture SHALL dispatch a `dragstart` event.
*   The handler SHALL attach a structured MIME payload: `application/x-cockpit-file`.
*   The payload SHALL contain `{ \"path\": \"<absolute_path>\", \"name\": \"<file_name>\" }`.
*   The dragged element opacity SHALL reduce to 0.4 with a `grabbing` cursor.

### 7.2 Drop Target Zones and Visual Highlights
*   Each Monaco editor split pane SHALL register as a valid drop target.
*   Dragging over an editor pane SHALL invoke `event.preventDefault()`.
*   The target pane SHALL display an accent border highlight (`2px dashed var(--accent-primary)`).
*   Dropping the file payload SHALL invoke `event.preventDefault()`.
*   The target pane SHALL clear visual highlights and immediately load the dropped file buffer.
*   Dragging toward the right border of an unsplit pane SHALL reveal a `Drop to Split Right` ribbon.
*   Dropping onto the ribbon SHALL split the editor stage and open the file in the new split pane.

---

## 8. TypeScript Contracts and REST API Specifications

```typescript
export type GitStatusCode = 'clean' | 'modified' | 'untracked' | 'added' | 'deleted';

export interface FileTreeNode {
  path: string;
  name: string;
  is_dir: boolean;
  extension?: string;
  size_bytes?: number;
  mtime: number;
  git_status: GitStatusCode;
  is_expanded?: boolean;
  children?: FileTreeNode[];
}

export interface QuickSwitcherItem {
  path: string;
  relativePath: string;
  fileName: string;
  score: number;
  matches: [number, number][];
}

export interface FileOperationRequest {
  action: 'create_file' | 'create_dir' | 'rename' | 'delete' | 'duplicate';
  targetPath: string;
  newPath?: string;
}
```

### Backend REST Endpoints
*   `GET /api/fs/tree?path=<dir>&depth=1|2&show_hidden=true|false`
*   `GET /api/fs/file?path=<path>` (payload limit 2MB, binary detection)
*   `PUT /api/fs/file` (atomic replace via `.tmp` write, fsync, and rename)
*   `POST /api/fs/operation` (unified endpoint for rename, duplicate, create)
*   `DELETE /api/fs/file?path=<path>` (deletes file or directory recursively)
*   `GET /api/git/status?workspace=<id>` (returns git status map for workspace files)
