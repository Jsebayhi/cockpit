# Studio Shell and Command Bar Functional Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-001`
*   **System Component:** `packages/web / client-experience / studio-shell`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document specifies the primary desktop studio shell and command bar for Cockpit vNext.
The studio shell organizes developer panes into a cohesive 4-panel layout.
The top command bar provides centralized workspace navigation, view mode selection, and connectivity controls.
A non-conflicting leader hotkey system enables keyboard-driven navigation without browser shortcut collisions.
The interface strictly implements the calibrated GitHub Dark color palette.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Studio Shell:** The responsive top-level view container managing application layout and panel docking.
*   **Command Bar:** The consolidated 3-zone header bar anchored at the top of the viewport.
*   **Leader Mode:** A transient modal state capturing single keystrokes for rapid system navigation.
*   **HUD (Heads-Up Display):** A temporary visual overlay displaying active hotkey actions during Leader Mode.
*   **Session Bar:** The horizontal strip at the bottom of the stage displaying active compute sessions.

---

## 3. Four-Panel Studio Layout Anatomy

The studio shell SHALL structure the desktop application viewport into four primary functional regions, matching the production studio layout (`index.html` line 144: `Monaco Editor (Middle) + Live Terminal (Right)`):

*   **Panel 1: Top Command Bar**
    *   The command bar SHALL dock at the absolute top of the studio viewport.
    *   The command bar SHALL maintain a fixed vertical height of 48 pixels.
    *   The command bar MUST remain visible across all view modes.
*   **Panel 2: Left File Explorer Drawer (`panel-workspace`)**
    *   The drawer SHALL dock beneath the command bar along the left viewport edge.
    *   The drawer SHALL support width resizing between 200 pixels and 600 pixels.
    *   The default drawer width SHALL be 280 pixels.
    *   The client SHALL support complete collapse of the drawer via button toggle or shortcut (`Ctrl+B`).
*   **Panel 3: Center Monaco Editor & Content Stage (`panel-editor`)**
    *   The editor and content stage SHALL dock in the center/middle of the studio viewport.
    *   The stage SHALL host active Monaco editor buffers, Markdown previews, Image canvases, and Webviews.
    *   The stage SHALL support internal binary splits (Pane 1 and Pane 2) in side-by-side or stacked orientation.
    *   The editor panel SHALL collapse by default until the user opens a file, preview, or drawing board.
    *   When the editor panel is collapsed, the right terminal stage SHALL expand to occupy 100% of the stage width.
*   **Panel 4: Right Live Terminal Stage (`panel-terminal`)**
    *   The interactive live terminal stage SHALL dock along the right edge of the studio viewport.
    *   The terminal stage SHALL host active `xterm.js` PTY streams, session metadata, and status badges.
    *   A resizable vertical gutter (`#resizer-editor`) SHALL separate the center editor from the right terminal.
    *   The user SHALL toggle between Split Studio, Solo Terminal (Editor collapsed), or Solo Editor (Terminal collapsed).
*   **Bottom Anchor: Bottom Session Bar (`#bottom-session-bar`)**
    *   The session bar SHALL dock directly beneath the central workspace stage.
    *   The session bar SHALL display active Execution Session tabs, idle/working states, and geometry badges.
    *   The session bar SHALL maintain a fixed height of 36 pixels.
    *   When a workspace contains zero active sessions, the session bar SHALL collapse automatically (`display: none`).
    *   When a session launches, the session bar SHALL expand immediately.

---

## 4. Three-Zone Header Command Bar Architecture

The Top Command Bar SHALL enforce strict spatial separation across three semantic Flexbox zones:

### 4.1 Left Zone: Brand Identity and Workspace Selector
*   The left zone SHALL display the studio brand mark (`🎛️ Cockpit`).
*   The left zone SHALL display an integrated workspace dropdown picker button.
*   The picker button label SHALL show the active workspace directory name.
*   Clicking the workspace picker SHALL open a searchable dropdown list of saved workspaces.
*   The dropdown list SHALL show absolute paths, active session counts, and git branch names.
*   Selecting a workspace from the list SHALL switch the active studio workspace context.

### 4.2 Center Zone: Segmented View Switchers
*   The center zone SHALL contain a single segmented button group (`.segmented-control`).
*   The segmented group SHALL contain view mode toggle buttons reflecting spatial layout order:
    *   `[📁 Files]`: Toggles the left File Explorer drawer (`Panel 2`).
    *   `[📝 Editor]`: Toggles or focuses the center Monaco Code Editor Stage (`Panel 3`).
    *   `[🖥️ Terminal]`: Toggles or focuses the right Live Terminal Stage (`Panel 4`).
    *   `[🌐 Preview]`: Toggles or focuses the center sandboxed Web Preview.
    *   `[🎨 Drawing]`: Toggles or focuses the center architecture sketchpad canvas.
*   The shell SHALL highlight the active view button with the accent background token.
*   Each toggle button SHALL accept single mouse clicks or leader hotkey commands.

### 4.3 Right Zone: Session Creation, Status, and Device Pairing
*   The right zone SHALL display the primary action button: `[+ New Session]` (`FR-COCKPIT-006`).
*   The `[+ New Session]` button MUST use the primary accent button style (`--accent-primary`).
*   Clicking `[+ New Session]` SHALL open the session creation modal dialog.
*   The right zone SHALL host the connection status badge.
*   The connection badge SHALL indicate active ingress socket transport:
    *   `🟢 Local`: Loopback TCP socket (`127.0.0.1`).
    *   `🔵 Tailscale`: Tailscale overlay network socket (`100.x.y.z`).
    *   `🟡 LAN`: Local area network socket (`192.168.x.x`).
    *   `🟠 Reconnecting`: Ingress socket disconnected; exponential backoff active.
*   Clicking the connection status badge SHALL open the Network Ingress and Pairing modal.
*   The right zone SHALL include utility buttons for Desktop Popout, Profiles, and Hotkey Help.

---

## 5. Non-Conflicting Leader Hotkey System

The client application SHALL implement a non-conflicting modal Leader Hotkey system (`FR-COCKPIT-005`).
This system prevents collisions with native web browser shortcuts and terminal control bytes.

### 5.1 Leader Key Binding
*   The default leader activation shortcut SHALL be `Alt+Space`.
*   The secondary leader activation shortcut SHALL be `Ctrl+B`.
*   The client application SHALL capture the leader combination during the DOM capture phase.
*   The event handler MUST invoke `event.preventDefault()` and `event.stopPropagation()`.

### 5.2 Transient HUD Command Mode
*   Pressing the leader shortcut SHALL transition the UI into `STATE_LEADER_ACTIVE`.
*   The UI SHALL mount a bottom-center HUD banner overlay (`#leader-hud`).
*   The HUD banner SHALL display available single-key commands in plain text chips.
*   The UI SHALL initiate a 2.5-second auto-dismiss countdown timer.
*   While `STATE_LEADER_ACTIVE` is true, the system SHALL capture the next keystroke.

### 5.3 Leader Command Matrix
Upon receiving a single key event in Leader Mode, the system SHALL execute the corresponding action:

*   **`n` or `N`:** Opens the New Session creation modal dialog.
*   **`w` or `W`:** Focuses and opens the Workspace Selector dropdown menu.
*   **`e` or `f`:** Toggles visibility of the File Explorer drawer.
*   **`m` or `c`:** Toggles focus and display of the Monaco Code Editor.
*   **`t`:** Toggles focus and display of the Terminal multiplexer.
*   **`v` or `p`:** Toggles focus and display of the Web Preview pane.
*   **`d`:** Detaches the currently attached compute session.
*   **`r`:** Triggers inline renaming for the active session label.
*   **`o`:** Dispatches desktop popout command to host terminal emulator (`Kitty`/`Alacritty`).
*   **`1` through `9`:** Switches focus directly to session index 1 through 9.
*   **`?`:** Opens the complete keyboard shortcuts cheat sheet modal.
*   **`Escape`:** Dismisses Leader Mode immediately without executing actions.

### 5.4 Deactivation and Focus Restoration
*   Executing any valid leader action MUST immediately close the HUD banner.
*   Expiring the 2.5-second timer MUST immediately close the HUD banner.
*   Pressing `Escape` MUST immediately close the HUD banner.
*   Closing the HUD banner MUST restore keyboard focus to the previously active element.
*   If focus belonged to the terminal, the system SHALL call `terminal.focus()`.

---

## 6. Calibrated GitHub Dark Color Palette

The studio shell MUST use the calibrated GitHub Dark color palette (`FR-COCKPIT-007`).
The client SHALL declare and use these design tokens through standard CSS custom properties:

*   **Background Surfaces**
    *   `--bg-primary`: `#0d1117` (Canvas and stage root background).
    *   `--bg-secondary`: `#161b22` (Command bar, file drawer, and session bar background).
    *   `--bg-card`: `#21262d` (Card containers, popovers, and button surfaces).
    *   `--bg-card-hover`: `#30363d` (Hover state for list items and secondary buttons).
    *   `--bg-card-active`: `#282e33` (Active or pressed item selection background).
*   **Borders and Dividers**
    *   `--border-color`: `#30363d` (Subtle boundary and panel divider border).
    *   `--border-active`: `#58a6ff` (Focus rings, active tabs, and highlighted borders).
*   **Text Hierarchy**
    *   `--text-primary`: `#f0f6fc` (High-contrast body text and primary labels).
    *   `--text-secondary`: `#8b949e` (Secondary labels, breadcrumbs, and inactive tabs).
    *   `--text-muted`: `#6e7681` (Muted timestamps, hotkey badges, and subtle metadata).
*   **Accent and State Indicators**
    *   `--accent-primary`: `#1f6feb` (Primary action button and active tab indicator).
    *   `--accent-primary-hover`: `#388bfd` (Hover state for primary action buttons).
    *   `--accent-success`: `#238636` (Online connection badge and clean git state).
    *   `--accent-warning`: `#d29922` (Modified git state and reconnecting badge).
    *   `--accent-danger`: `#da3633` (Error alerts, untracked files, and delete actions).
    *   `--accent-cyan`: `#39c5cf` (Terminal cyan and preview network badges).

The client application SHALL NOT use purple or violet tokens (`#8b5cf6`) for interface elements or headings.
All text and background token pairs MUST satisfy WCAG AA contrast standards ($\\ge 4.5:1$).

---

## 7. Data Models and TypeScript Contracts

```typescript
export type IngressTransportType = 'local' | 'tailscale' | 'lan' | 'reconnecting';

export type StudioViewMode = 'files' | 'editor' | 'terminal' | 'preview' | 'drawing';

export interface StudioLayoutState {
  isExplorerOpen: boolean;
  explorerWidth: number;
  activeView: StudioViewMode;
  isSessionBarVisible: boolean;
  activeWorkspacePath: string;
  activeSessionId: string | null;
  connectionTransport: IngressTransportType;
}

export interface LeaderCommandMapping {
  key: string;
  label: string;
  action: () => void;
}
```
