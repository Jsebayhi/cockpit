# Cockpit vNext: System Architecture Overview

> **Canonical Reference:** All design decisions are subordinate to [NORTH_STAR.md](../NORTH_STAR.md).

## 1. System Topology & Core Architecture

Cockpit vNext is an agent-native developer studio built on a decoupled, client-agnostic architecture optimized for AI-agent verifiability and zero-attachment boring internals:

*   **Host Compute Daemon (`cockpitd`, Rust):** A lean, asynchronous Rust service (Tokio + Axum) enforcing compile-time safety (`#![forbid(unsafe_code)]`, strict Clippy deny-list). Manages workspace registries, private-socket `tmux` sessions with single-writer `ViewportLease`, stateless filesystem-authoritative `blake3` `ETag` file I/O + `notify` watching, physically separated preview origins, and default-deny multi-socket HTTPS ingress.
*   **Thin Native Desktop Shell (`apps/desktop`, Electron ~300–500 LOC):** Runs on the main Linux workstation with **zero duplicated UI**. Loads the exact same responsive Web UI served by `cockpitd` inside `persist:cockpit-ui` (never `defaultSession`), and overlays native Chromium `WebContentsView`s bound to `session.fromPartition("persist:ctx-<id>")` for isolated `BrowsingContext` tabs (Google Slides/Workspace SSO) using an Occlusion Freeze Protocol.
*   **Single Responsive Web & Mobile Client (`packages/web`, strict TypeScript):** Consumes Rust-generated types (`ts-rs`) to eliminate polyglot wire-contract drift. Provides Desktop 4-panel supervision (Session-bound `NavigationContext` with LRU warm pool, Monaco + Diff + Markdown, MIT Excalidraw + Tablet Stylus-Only Sketch Bundle + "Sketch Over This", Head-Chef Attention Rail) and Triage-First **Mobile Pulse** (`< 768px`) with a `visualViewport`-aware multiline/voice composer.

---

## 2. Workspace Monorepo Topology

### Rust Crates (`crates/`)
*   **`crates/cockpit-core`:** 100% pure algebraic domain model and state machines (`SessionId`, `NavigationContextId`, `BrowsingContextId`, `ViewportLease`, `NavigationContext`, `AttentionState`). Transitively imports zero network (`tokio`, `hyper`, `axum`) and zero OS PTY/process crates. Single source of truth for TypeScript wire-contract generation.
*   **`crates/cockpit-session`:** Private-socket `tmux` server manager (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`, `-f /dev/null`, `tmux >= 3.2`) + thin PTY attach stream. Sessions survive `cockpitd` crashes and upgrades untouched.
*   **`crates/cockpit-ingress`:** Default-deny network ingress (loopback/Unix socket default), external `tailscale serve` VPN posture, opt-in Home LAN Local-CA HTTPS with **Gateway-MAC Pinned Auto-Teardown** (mechanically refusing corporate Wi-Fi exposure), revocable `HttpOnly; Secure; SameSite=Strict` device cookies, and physically separated preview-origin routing.
*   **`crates/cockpitd`:** Unified daemon binary integrating the HTTP/WS API, stateless `blake3` `ETag` + atomic `rename(2)` file service, `notify` watcher, and preview-origin listener.
*   **`crates/cockpit-testing`:** Compile-time `cockpit-core` architecture boundary assertions, `MockSessionRuntime` in-memory duplex harnesses, and `proptest` state-machine suites.

### Applications & Packages
*   **`apps/desktop`:** Razor-thin Electron wrapper (`WebContentsView` + isolated `BrowsingContext` partitions + Google SSO header normalization + Occlusion Freeze Protocol).
*   **`packages/web`:** Single responsive Web UI (Desktop Supervision, Tablet Sketch Studio on MIT Excalidraw, Phone Triage Pulse).

---

## 3. The Three Orthogonal Planes

*   **Execution Sessions (`SessionId`):** Restart-proof compute sessions hosted in Cockpit's private `tmux` server. Zero UI awareness; governed by a single-writer `ViewportLease` to prevent desktop/mobile `SIGWINCH` wars.
*   **Navigation Contexts (`NavigationContextId`):** Session-bound workspace UI layouts (tabs of kind `file | diff | markdown | web | canvas`, split trees, viewport states). Persisted per session with an LRU warm pool on desktop for `<50ms` zero-reload switching.
*   **Global Browsing Contexts (`BrowsingContextId`):** Persistent, isolated web login/cookie partitions (`$XDG_DATA_HOME/cockpit/desktop/Partitions/ctx-<id>`) native to the Desktop App via Electron `WebContentsView`. Strictly isolated from host personal browser cookies; degrades cleanly to a **Remote Web Card** (+ optional `capturePage()` thumbnail) on remote Home LAN / phone browsers.

---

## 4. Canonical Specifications Reference

*   **North Star:** [docs/NORTH_STAR.md](../NORTH_STAR.md)
*   **Engineering Standard:** [docs/standards/agent_native_engineering_standard.md](../standards/agent_native_engineering_standard.md)
*   **Domain Planes:** `docs/spec/01-domain-planes/`
*   **Terminal & Sessions:** `docs/spec/02-terminal-engine/`
*   **Editor & Files:** `docs/spec/03-editor-and-buffers/`
*   **In-Studio Web Preview:** `docs/spec/04-web-preview/`
*   **Network Ingress:** `docs/spec/05-network-ingress/`
*   **Client Experience:** `docs/spec/06-client-experience/`
*   **Functional Specs:** `docs/functional/README.md`
