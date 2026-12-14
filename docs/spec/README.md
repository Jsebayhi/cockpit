# Cockpit vNext: System Specification Index

## 1. Specification Doctrine & Governance

This directory contains the canonical functional and behavioral specifications for **Cockpit vNext**.

*   **Writing Standard:** All specifications strictly adhere to **ASD-STE100** (Simplified Technical English):
    *   Short sentences ($\le 20$ words per sentence where practical).
    *   Active voice and direct imperatives.
    *   Clear RFC 2119 keywords (**SHALL**, **MUST**, **SHOULD**, **MAY**).
    *   Unambiguous, single-meaning terminology.
*   **Zero Historical Baggage:** All specifications define behavior from first principles. No historical narratives, legacy code references, or prototype workarounds are permitted.
*   **Formatting Mandate:** Specifications format structured data using clean bullet points, bold key-value pairs, and indented sections. Markdown tables are strictly forbidden.

---

## 2. Specification Directory Structure

### Domain Plane Specifications (`01-domain-planes/`)
*   **[Execution Sessions](01-domain-planes/execution-sessions.md):** Headless PTY and Tmux compute lifecycles. State machine transitions, process supervision, crash isolation, and persistence across client disconnects.
*   **[Navigation Contexts](01-domain-planes/navigation-contexts.md):** Workspace UI state. Open tabs, split layout hierarchies, active files, 1:1 auto-binding to compute sessions, named layout snapshots, and tab kinds (including `drawing`).
*   **[Browsing Contexts](01-domain-planes/browsing-contexts.md):** Global application-level web identities. Directory-isolated cookie jars (`~/.config/cockpit/browsing_contexts/{id}/`), SSO persistence, and complete workspace decoupling.

### Terminal Engine Specifications (`02-terminal-engine/`)
*   **[PTY Allocation & Lifecycle](02-terminal-engine/pty-allocation-and-lifecycle.md):** Private-socket `tmux` server (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`, `-f /dev/null`, `tmux >= 3.2`) for restart-proof sessions, thin PTY attach, and environment secret scrubbing.
*   **[Streaming Protocol](02-terminal-engine/streaming-protocol.md):** Binary WebSocket framing (`[channel_id, seq, payload]`) with `tmux`-backed clean VT repaint on reconnect.
*   **[Geometry & Multiplexing](02-terminal-engine/geometry-and-multiplexing.md):** Single-writer `ViewportLease` decoupling desktop and mobile resize events so passive mobile viewers never shrink active desktop terminals.

### Editor & Buffer Specifications (`03-editor-and-buffers/`)
*   **[Monaco Integration](03-editor-and-buffers/monaco-integration.md):** Monaco editor, built-in `DiffEditor` with hunk stage/revert, Active Changes filter, and unified tabs (`file`, `diff`, `markdown`, `web`, `canvas`).
*   **[Filesystem-Authoritative Files](03-editor-and-buffers/server-authoritative-buffer.md):** Stateless host filesystem authority with `blake3` `ETag` + `If-Match` (`428`/`409`), same-directory atomic temp-file `rename(2)`, and `notify` disk reconciliation (superseding custom Piece-Tree OCC).

### In-Studio Web Preview Specifications (`04-web-preview/`)
*   **[URL Routing & Transforms](04-web-preview/url-routing-and-transforms.md):** Physically separate preview origin for local HTML/Markdown/dev-server previews with explicit port allowlist, plus native desktop `WebContentsView` for external web apps (Google Slides).
*   **[Sandbox & Security Boundaries](04-web-preview/sandbox-and-security.md):** Physical origin separation (distinct port/listener, zero Cockpit API routes, zero shared cookies, stripped auth headers) eliminating same-origin RCE.

### Network Ingress Specifications (`05-network-ingress/`)
*   **[Multi-Socket Listeners](05-network-ingress/multi-socket-listeners.md):** Zero-VPN default-deny binding (loopback/Unix socket default), external `tailscale serve` for phone/VPN, and Gateway-MAC pinned Home LAN HTTPS (mechanically refusing corporate Wi-Fi).
*   **[Authentication & Pairing](05-network-ingress/authentication-and-pairing.md):** HTTPS-only remote auth (Tailscale Let's Encrypt + Local-CA Home LAN TLS), revocable `HttpOnly; Secure; SameSite=Strict` cookies via QR/OTP pairing, and `Origin`/`Sec-Fetch-Site` enforcement.

### Client Experience Specifications (`06-client-experience/`)
*   **[Desktop Shell](06-client-experience/desktop-shell.md):** Thin Electron shell (`persist:cockpit-ui`, never `defaultSession`) hosting the single `cockpitd` Web UI, native `WebContentsView` (`persist:ctx-<id>`) for isolated `BrowsingContext` tabs, Google SSO UA normalization, and Occlusion Freeze Protocol.
*   **[Mobile Satellite UI](06-client-experience/mobile-satellite-ui.md):** Triage-First **Mobile Pulse** (`< 768px`) with Attention Queue, diffs, Markdown, drawings, `visualViewport`-aware native multiline/voice composer, quick-action chips, and raw terminal drill-down.

### Plugin & Extension Specifications (`07-plugins/`)
*   **[Plugin Contract](07-plugins/plugin-contract.md):** `systemd --user` service-slot discovery (`cockpit-plugin-<id>.service`), atomic `.status.json` schema, dedicated `remote-ingress.sock` trust boundary, and hard security invariants.
*   **[Authoring Guide](07-plugins/authoring-guide.md):** Step-by-step guide to creating, testing, installing, and securing a Cockpit plugin (including remote-ingress tunnels and `needs_action` first-run OAuth flows).
*   **[Repository Organization](07-plugins/repo-organization.md):** Top-level `plugins/<name>/` monorepo layout for lockstep-versioned first-party plugins (`plugins/tailscale/`) with strict ADR 001 isolation from `crates/`.

---

## 3. Drawing & Visual Brainstorming Canvas

*   **Status:** Approved Architecture (MIT Excalidraw).
*   **Definition:** Cockpit natively supports a `canvas` (`drawing`) tab kind inside `NavigationContext` using **MIT Excalidraw** with Tablet Stylus-Only Draw mode (`touch-action: none`, palm safety), 1-tap **"Send to Agent"** Multimodal Sketch Bundle (`.excalidraw` + auto-cropped `.png` + deterministic `.summary.md`), and **"Sketch Over This"** capture of `web`/`markdown`/`diff` tabs.
