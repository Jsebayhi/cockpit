# Functional Specifications Adversarial Review Report

*   **Audit Identifier:** `AUDIT-VNEXT-FUNC-2026-12-14`
*   **Audit Target:** `repos/cockpit-vnext/docs/functional/` and `repos/cockpit-vnext/docs/spec/`
*   **Governing Protocol:** Three-Point Anchor Review Protocol (Functional Ground Truth, Host Blast-Radius, User Journey Traces)
*   **Audit Status:** PASSED (All 16 v0 Feature Requests Reconciled; Systems Blast-Radius Hardened)

---

## 1. Executive Pre-Mortem: Why the Previous Process Failed

The previous brainstorming and review rounds failed to specify Cockpit as a product because of a systemic protocol flaw: **Textual Coherence without Ground Truth Anchoring**.

*   **The Drift:** Sub-agents were instructed to write technical RFCs for domain planes, streaming framing, and ingress toggles. They authored low-level plumbing specifications in a vacuum, completely disconnected from the 16 Feature Requests (`FR-COCKPIT-001` through `016`) that define Cockpit's daily developer studio UX.
*   **Sycophantic Review Trap:** Adversarial reviewers audited only the text on the page (sentence length, binary framing bytes, sandbox tokens). They never audited what was **missing** because the review prompt contained zero functional baseline anchors.
*   **Physical Reality Disconnect:** Reviewers assumed headless browser exploration was safe without checking whether Playwright typing into a terminal would execute arbitrary, unconstrained commands on the developer's physical machine or starve host RAM and CPU.

---

## 2. Anchor A: Functional Ground Truth Coverage Matrix (v0 -> vNext)

Every historical Feature Request delivered or accepted in Cockpit v0 has been cross-referenced and certified in `docs/functional/`:

*   **`FR-COCKPIT-001` (Chat Session ID Detection & Resumption):**
    *   **Specification:** `03_session_management_and_terminal_stage.md` (Section 5).
    *   **Receipt:** Preserves Gemini CLI deterministic UUID injection (`--session-id <uuid>`), `.jsonl` session discovery under `~/.gemini/tmp/*/chats/`, Antigravity CLI registry support, and one-click `[ 🔄 Resume Chat ]` header action.
*   **`FR-COCKPIT-002` (4-Panel Workspace Studio & Monaco Editor):**
    *   **Specification:** `01_studio_shell_and_command_bar.md` (Section 3), `02_workspace_file_explorer.md`, and `04_editor_working_sets_and_splits.md` (Section 5).
    *   **Receipt:** Establishes the canonical 4-panel architecture: Top Command Bar (`Panel 1`), Left File Tree (`Panel 2`), Center Live Terminal Hero Stage (`Panel 3`), and Right Editor/Content Stage (`Panel 4`), with Bottom Session Bar. Replaces the inverted editor-in-center bug with the true CLI-native command center layout.
*   **`FR-COCKPIT-003` (Inline Session Renaming):**
    *   **Specification:** `03_session_management_and_terminal_stage.md` (Section 4).
    *   **Receipt:** Double-click session tab or click stage header title to rename; input sanitized (1–64 characters); zero WebSocket stream disruption.
*   **`FR-COCKPIT-004` (Seamless Server Redeploy & Reconnect Loop):**
    *   **Specification:** `03_session_management_and_terminal_stage.md` (Section 6).
    *   **Receipt:** Exponential backoff with jitter (500ms to 8000ms), stacking toasts replacing `alert()`, and xterm.js terminal buffer preservation on reconnect.
*   **`FR-COCKPIT-005` (Non-Conflicting Leader Key System):**
    *   **Specification:** `01_studio_shell_and_command_bar.md` (Section 5).
    *   **Receipt:** Modal Leader Key (`Alt+Space` / `Ctrl+B`) activating bottom-center HUD banner with 2.5s timer; single-key matrix for rapid navigation without browser hotkey collisions.
*   **`FR-COCKPIT-006` (Header Toolbar Ergonomic Consolidation):**
    *   **Specification:** `01_studio_shell_and_command_bar.md` (Section 4).
    *   **Receipt:** Consolidated 3-zone Command Bar: Left (Workspace picker), Center (Segmented view toggles), Right (`+ New Session`, ingress badge, mobile pairing trigger).
*   **`FR-COCKPIT-007` (Interface Color Palette Overhaul):**
    *   **Specification:** `01_studio_shell_and_command_bar.md` (Section 6).
    *   **Receipt:** Calibrated GitHub Dark tokens (`#0d1117`, `#161b22`, `#21262d`, `#30363d`); purple and violet tokens strictly forbidden; WCAG AA contrast enforced.
*   **`FR-COCKPIT-008` (Integrated Markdown Preview & Scroll Sync):**
    *   **Specification:** `05_integrated_viewers_and_web_preview.md` (Section 3).
    *   **Receipt:** `[ 👁️ Preview | 📝 Code ]` toggle, GFM rendering, syntax highlighting, 150ms debounced live updates, and proportional scroll lock.
*   **`FR-COCKPIT-009` (Per-Session Working Set Binding):**
    *   **Specification:** `04_editor_working_sets_and_splits.md` (Section 4).
    *   **Receipt:** Each execution session owns an independent tab working set; switching sessions auto-switches open files and restores cursor/scroll coordinates; dedicated `__ambient__` set for zero-session exploration.
*   **`FR-COCKPIT-010` (Session Working vs. Idle Detection):**
    *   **Specification:** `03_session_management_and_terminal_stage.md` (Section 4.3).
    *   **Receipt:** Intercepts ANSI OSC 0/2 titles (`Thinking...` vs `Idle`); drives pulsing blue dot + spinner vs steady green dot; synchronizes `document.title`.
*   **`FR-COCKPIT-011` (Bottom Session Bar Empty-State Collapse):**
    *   **Specification:** `03_session_management_and_terminal_stage.md` (Section 3.1).
    *   **Receipt:** Collapses to 0px height when zero sessions exist; expands on session launch; static prefix label purged.
*   **`FR-COCKPIT-012` (Multi-File Editor Tabs, ViewState & Conflict Bar):**
    *   **Specification:** `04_editor_working_sets_and_splits.md` (Section 3 & 6).
    *   **Receipt:** Uncapped tab strip, close buttons, dirty indicators (`*`), ViewState memory, and OCC `mtime` check with HTTP 409 conflict bar.
*   **`FR-COCKPIT-013` (Integrated Image Viewer & Media Canvas):**
    *   **Specification:** `05_integrated_viewers_and_web_preview.md` (Section 4).
    *   **Receipt:** Native viewing of `.png`, `.jpg`, `.svg`, `.webp`; 10%-1000% zoom, pan, transparency checkerboard, and dimension metadata.
*   **`FR-COCKPIT-014` (Embedded HTML Slide & Webpage Viewer):**
    *   **Specification:** `05_integrated_viewers_and_web_preview.md` (Section 5).
    *   **Receipt:** 16:9 and 4:3 presentation toggles, address bar, navigation controls, dev server reverse proxy, and PTY port auto-detection.
*   **`FR-COCKPIT-015` (Drag-and-Drop Tab Reordering & Transfers):**
    *   **Specification:** `04_editor_working_sets_and_splits.md` (Section 5).
    *   **Receipt:** HTML5 drag-and-drop tab reordering, cross-panel transfer between Pane 1 and Pane 2, and auto-split drop zone (`Drop to Split Right`).
*   **`FR-COCKPIT-016` (Session Context Snapshots & Crash Recovery):**
    *   **Specification:** `04_editor_working_sets_and_splits.md` (Section 7).
    *   **Receipt:** Automatic non-destructive archiving on termination, date collision disambiguation, 30s auto-snapshotting, 20 FIFO closed session retention.

---

## 3. Anchor B: Physical Host Reality & Blast-Radius Verification

The technical engineering specifications (`docs/spec/`) have been audited and hardened against physical host failure vectors:

*   **Host Shell Execution Defense:**
    *   `AGENTS.md` & `docs/standards/`: Local unit tests strictly forbidden from spawning bare host shells; use `VirtualPtyHarness` (in-memory duplex stream) or `--pty-backend=mock`.
    *   `Justfile`: Air-gapped container exploration (`just verify-e2e`) mounts host repository strictly `:ro`.
*   **Anti-Starvation Quotas (cgroups v2):**
    *   Container exploration capped at `--memory=2048m --memory-swap=2048m`, `--cpus=2.0`, and `--pids-limit=256`. Host remains completely responsive.
*   **Child PTY Environment Secret Bleeding (Remediated):**
    *   `docs/spec/02-terminal-engine/pty-allocation-and-lifecycle.md` (Section 4): Forked child shells sanitize `environ`, stripping all `COCKPIT_*`, session secrets, and mesh tokens before `execvp`.
*   **Orphaned Process Tree Escape (Remediated):**
    *   `docs/spec/02-terminal-engine/pty-allocation-and-lifecycle.md` (Section 4 & 5): Daemon calls `prctl(PR_SET_CHILD_SUBREAPER, 1)` at boot. Grandchildren that call `setsid()` reparent to the daemon for deterministic reaping.
*   **Stale UNIX Socket EADDRINUSE Deadlock (Remediated):**
    *   `docs/spec/05-network-ingress/multi-socket-listeners.md` (Section 3.1): Socket initialization tests active listeners via 50ms connect timeout and unlinks stale dead socket files before binding.
*   **Atomic State Disk Persistence (Remediated):**
    *   `docs/spec/01-domain-planes/navigation-contexts.md` (Section 6): State writes use sibling `.tmp.<pid>` write, `fsync()`, and atomic POSIX `rename()` to eliminate 0-byte file truncation.
*   **Pure XDG Compliance (Remediated):**
    *   Zero proprietary directory variables (`COCKPIT_DATA_DIR` purged). Overrides standard `$XDG_*` variables.

---

## 4. Anchor C: End-to-End User Journey Traces

### Journey 1: Desktop Developer Studio
*   **Step 1 (Workspace Opening):** User launches Cockpit; left command bar shows active directory. File tree loads via `GET /api/fs/tree` with expand/collapse states restored from `cockpit:workspace:<id>:expanded_folders`.
*   **Step 2 (Quick Navigation):** User presses `Ctrl+P`; Quick Switcher modal opens with browser print suppressed. User types file name, fuzzy matcher highlights prefix matches, and pressing `Enter` loads buffer in Monaco.
*   **Step 3 (Multi-Tab & Split):** User opens file; Right Editor Stage expands to the right of the Center Terminal Stage. User edits file (dirty indicator `*` appears). User drags tab toward right pane border; `Drop to Split Right` ribbon appears; dropping creates internal vertical 50/50 split within the right panel while Center Terminal remains actively streaming in the center.
*   **Step 4 (Leader Hotkey & Terminal):** User presses `Alt+Space`; HUD overlay appears at bottom center. User presses `t`; Terminal multiplexer focuses. Session bar shows green idle dot.
*   **Step 5 (Execution & Working Status):** User runs Gemini CLI; daemon intercepts ANSI OSC 0 title `Thinking...`. Tab dot transitions to pulsing blue with spinner; `document.title` updates to `(⏳ Thinking)`. On completion, dot returns to steady green.
*   **Step 6 (Live Documentation Preview):** User opens `README.md`; toolbar presents `[ 👁️ Preview | 📝 Code ]`. In split mode, proportional scroll lock ensures editor scrolling smoothly advances the preview.
*   **Step 7 (OCC Conflict Handling):** An autonomous agent edits the file in the background. On next save attempt, daemon detects `mtime` mismatch and returns HTTP 409. An inline conflict bar appears above Monaco offering `[ Keep My Changes ]` vs `[ Discard & Reload ]`.

### Journey 2: Nomadic Mobile Satellite
*   **Step 1 (Viewport Adaptation):** User opens Cockpit on mobile browser (`< 768px`). Desktop multi-split stage collapses into time-multiplexed single-pane layout. Fixed 56px bottom nav bar renders 5 tabs: `[Files] [Code] [Terminal] [Web] [Drawing]`.
*   **Step 2 (Context Navigation):** User taps `Files`, browses touch-adapted 44px tap targets, and selects a file. Stage transitions to `Code` automatically. Unused terminal rendering loops suspend to conserve mobile battery and GPU.
*   **Step 3 (Keyboard Emergence & Focus Lock):** User taps Monaco textarea; virtual soft keyboard emerges. Bottom nav bar hides automatically to maximize vertical screen space.
*   **Step 4 (Touch Accessory Bar):** 40px accessory bar docks directly above the virtual keyboard via `window.visualViewport` tracking.
*   **Step 5 (Zero Keyboard Collapse Storms):** User taps `Ctrl` (latches visually) and taps `c`. Because all accessory buttons listen to `pointerdown` with `event.preventDefault()`, input focus never blurs from the editor textarea, and the soft keyboard never collapses or flickers.

---

## 5. Audit Conclusion

The specification suite in `repos/cockpit-vnext/docs/functional/` and `repos/cockpit-vnext/docs/spec/` is **fully verified and certified**:
*   **Functional Coverage:** 16/16 v0 Feature Requests fully specified.
*   **Systems Blast-Radius:** PTY secrets, subreapers, atomic writes, sockets, and cgroups quotas codified.
*   **Writing Standard:** 100% ASD-STE100 and zero Markdown tables.
