# Cockpit vNext: System Architecture Overview

## 1. System Topology & Core Architecture

Cockpit vNext is an agent-native developer studio built on a decoupled, client-agnostic architecture:
*   **Host Compute Daemon (`cockpitd`):** A high-performance, asynchronous Rust service (built on Tokio and Axum) that manages headless PTY processes, buffer concurrency, workspace files, and multi-socket network ingress.
*   **Native Desktop Shell (`apps/desktop`):** An Electron-based desktop application providing native window management, frame-level menu integrations, and OS shortcut capture (`before-input-event`).
*   **Web & Mobile Client (`packages/web`):** A responsive, web-standards UI providing Monaco code editing, Xterm.js terminal streaming, in-studio sandboxed web preview, and a mobile satellite layout with docked touch accessories.

---

## 2. Workspace Monorepo Topology

The repository is structured into focused, modular crates and applications:

### Rust Crates (`crates/`)
*   **`crates/cockpit-core`:** Pure algebraic domain model and state machines (`SessionId`, `NavigationContextId`, `BrowsingContextId`). Strictly imports zero network (`tokio`, `hyper`, `axum`) and zero POSIX PTY crates.
*   **`crates/cockpit-pty`:** POSIX pseudo-terminal allocation (`posix_openpt`), child process supervision, binary WebSocket streaming framing, and 1MB UTF-8 boundary safe ring buffer scrollback.
*   **`crates/cockpit-ingress`:** Network interface discovery, zero-VPN-dependency multi-socket TCP listeners (Loopback, Tailscale, LAN), live socket toggling, and bimodal authentication (Session cookie / Ephemeral PIN with SAS visual verification).
*   **`crates/cockpitd`:** The unified daemon binary integrating the HTTP API, WebSocket multiplexer, piece-table buffer engine, and file services.
*   **`crates/cockpit-testing`:** Property-based testing, virtual PTY fuzzing harnesses, and headless browser exploration runners.

### Applications & Packages
*   **`apps/desktop`:** Electron presentation wrapper with capture-phase keyboard shortcut routing.
*   **`packages/web`:** Monaco editor, Xterm.js terminal, in-studio web preview, and responsive single-pane mobile layout.

---

## 3. The Three Orthogonal Planes

Cockpit vNext decouples developer state across three independent planes:

*   **Execution Sessions (`SessionId`):** Headless PTY and shell lifecycles running on the host. Persistent across client disconnects, zero UI state awareness. (See `docs/spec/01-domain-planes/execution-sessions.md`).
*   **Navigation Contexts (`NavigationContextId`):** Workspace UI layouts (Monaco tabs, split trees, active files, cursor positions). Auto-saved 1:1 with compute sessions by default, with named snapshot support. (See `docs/spec/01-domain-planes/navigation-contexts.md`).
*   **Global Browsing Contexts (`BrowsingContextId`):** Application-wide web identities, isolated cookie jars, and local storage partitions (`~/.config/cockpit/browsing_contexts/{id}/`). Completely uncoupled from workspaces. (See `docs/spec/01-domain-planes/browsing-contexts.md`).

---

## 4. Canonical Specifications Reference

For exhaustive functional contracts, wire protocols, HTTP security headers, and data schemas, engineers and AI agents SHALL consult the modular specifications under **`docs/spec/`**:

*   **Domain Models:** `docs/spec/01-domain-planes/`
*   **Terminal & PTY:** `docs/spec/02-terminal-engine/`
*   **Editor & Buffers:** `docs/spec/03-editor-and-buffers/`
*   **In-Studio Preview:** `docs/spec/04-web-preview/`
*   **Network Ingress:** `docs/spec/05-network-ingress/`
*   **Client Experience:** `docs/spec/06-client-experience/`
*   **Specification Index:** `docs/spec/README.md`
