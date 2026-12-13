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
*   **[PTY Allocation & Lifecycle](02-terminal-engine/pty-allocation-and-lifecycle.md):** POSIX master and slave PTY allocation. RAII file descriptor cleanup, child process supervision, and signal dispatching.
*   **[Streaming Protocol](02-terminal-engine/streaming-protocol.md):** Binary WebSocket framing (`[channel_id, seq, payload]`). Zero-copy byte slicing, backpressure flow control, and 1MB sliding fast-forward ring buffer scrollback.
*   **[Geometry & Multiplexing](02-terminal-engine/geometry-and-multiplexing.md):** Multi-device terminal geometry decoupling. Virtual window multiplexing and complete isolation between desktop (for example: 160x48) and mobile (for example: 42x28) viewport resize events.

### Editor & Buffer Specifications (`03-editor-and-buffers/`)
*   **[Monaco Integration](03-editor-and-buffers/monaco-integration.md):** Monaco editor container hierarchy and lifecycle. Tab management (`editor`, `preview`, `terminal`, `drawing`), binary split-pane layouts, and multi-cursor tracking.
*   **[Server-Authoritative Buffer](03-editor-and-buffers/server-authoritative-buffer.md):** High-performance piece-table buffer engine. Monotonic revisions, Optimistic Concurrency Control (OCC), client in-flight edit coalescing queues, and deterministic non-destructive merge.

### In-Studio Web Preview Specifications (`04-web-preview/`)
*   **[URL Routing & Transforms](04-web-preview/url-routing-and-transforms.md):** Target classification separating filesystem paths from web URLs. Automated transforms for Google Workspace assets (`/preview`, `/embed`) and local dev server reverse-proxy tunneling.
*   **[Sandbox & Security Boundaries](04-web-preview/sandbox-and-security.md):** Strict iframe sandboxing permissions (`allow-scripts`, `allow-popups`, `allow-storage-access-by-user-activation`). Raw file serving with opaque origin CSP (`Content-Security-Policy: sandbox allow-scripts ...`) protecting Cockpit administrative APIs and WebSockets.

### Network Ingress Specifications (`05-network-ingress/`)
*   **[Multi-Socket Listeners](05-network-ingress/multi-socket-listeners.md):** Zero-VPN-dependency multi-socket TCP binding (Loopback `127.0.0.1`, Tailscale CGNAT `100.64.0.0/10`, Home LAN `0.0.0.0`). Live runtime UI toggling with zero daemon restarts.
*   **[Authentication & Pairing](05-network-ingress/authentication-and-pairing.md):** Bimodal authentication model. 1-Year persistent `HttpOnly; Secure` cookies for Secure Contexts/HTTPS vs. ephemeral 6-digit server-side verified PIN with 5-attempt lockout for domestic plain-HTTP LAN. Short Authentication String (SAS) terminal confirmation.

### Client Experience Specifications (`06-client-experience/`)
*   **[Desktop Shell](06-client-experience/desktop-shell.md):** Electron presentation shell with native window management. Capture-phase `before-input-event` shortcut interception swallowing `Ctrl+W` / `Cmd+W` before OS accelerators fire.
*   **[Mobile Satellite UI](06-client-experience/mobile-satellite-ui.md):** Viewport-adaptive single-pane layout (`[Files] [Code] [Terminal] [Web] [Drawing]`). Fixed bottom navigation bar and 40px touch accessory bar docked above soft keyboard with `pointerdown.preventDefault()`.

---

## 3. Special Feature Gate: The Drawing Tab

*   **Status:** Reserved / Architecture Brainstorming Gate Required.
*   **Definition:** Cockpit natively supports a `drawing` tab kind alongside `editor`, `preview`, and `terminal` tabs within Navigation Contexts and split layouts.
*   **Implementation Mandate:** Prior to implementing the drawing canvas (for example: evaluating Excalidraw, tldraw, or an offline SVG/canvas engine), a dedicated architectural brainstorming session SHALL be conducted to determine state persistence, vector data schemas, and touch/stylus latency optimizations.
