# Cockpit vNext — Product & Engineering North Star

This document is the canonical reference for **what** Cockpit vNext exists to achieve and **how** it is built. Implementation details are disposable and subordinate to these goals.

---

## 1. Engineering Philosophy: Built to Win with Agents

* **Zero Emotional Attachment to Technical Details:** Specific internal mechanisms, libraries, or custom engines are interchangeable. If a simpler, more verifiable primitive achieves the goal, use it.
* **Agent-Native Execution (Lauren @poteto Methodology):** Structure the repository, tooling, and verification loops so AI agents can build, refactor, and prove correctness autonomously with minimal human babysitting.
  * Governed by the **Inverse Pyramid of Trust** ([agent_native_engineering_standard.md](standards/agent_native_engineering_standard.md)): strict types, weaponized linters, sub-second compile/test loops, pure domain boundaries, and automated verification proofs.
  * **Head Chef Model:** The human provides direction, product taste, and real-world feedback; agents own disciplined execution and verification.

---

## 2. Core Product Goals

1. **Session-Bound Navigation Context:**
   * Preserve the full Navigation Context (open files, previews, web pages, drawings, splits) when switching between Sessions to make human context switching effortless.
2. **Workspace Management:**
   * Manage a list of folders (workspaces) where Sessions can be launched with their own Navigation Context attached.
3. **File Editing, Viewing & Markdown Preview:**
   * Edit files, view files (code, diffs, images, HTML), and preview Markdown cleanly inside the studio.
4. **In-Cockpit Web Pages with Isolated Browsing Contexts:**
   * Open web pages directly inside a session's Navigation Context (for example, opening a Google Slide that an agent is actively working on to avoid switching out to a separate browser).
   * Provide a dedicated **Browsing Context** concept so web logins persist across sessions without requiring repeated sign-ins.
   * **Strict Isolation:** Do **not** reuse cookies or state from the user's personal host browser. Browsing Contexts must maintain their own isolated, persistent storage partitions.
5. **Dedicated Desktop Application (Main Computer):**
   * Run as a dedicated desktop app on the main computer where Cockpit is launched.
   * Because it is a standalone desktop app (not relying on host browser state), it owns native isolated Browsing Contexts (implemented via native app web views with isolated session partitions, such as Electron `WebContentsView` + `session.fromPartition(...)`).
6. **Tactile Drawing for Agent Brainstorming:**
   * Support drawing diagrams using a tactile tablet (touch/stylus) to visually describe ideas and architectures to AI agents instead of being limited to text.
7. **Nomadic Network Access (Home LAN & VPN):**
   * Access Cockpit from another computer on the home network (LAN) or from a phone via VPN (e.g., Tailscale), without exposing unauthenticated access on untrusted networks.
8. **Responsive Mobile Interface:**
   * When accessed from a phone, adapt into a responsive interface so Cockpit remains genuinely usable on small screens.

---

## 3. Architectural Alignment Rules

* **Three Orthogonal Planes Confirmed:**
  * `ExecutionSession`: Compute/terminal lifecycle.
  * `NavigationContext`: Workspace UI state bound to sessions.
  * `BrowsingContext`: Persistent, isolated web login/cookie partitions (native to the desktop app; graceful fallback on remote web browsers).
* **Boring, Verifiable Internals Over Custom Engines:**
  * Favor proven, agent-verifiable primitives (e.g., filesystem-authoritative `ETag` + file watcher over custom Piece-Tree OCC; distinct-origin preview isolation over same-origin proxying; HTTPS/TLS over plain-HTTP cookie auth) so agents spend time delivering product value rather than debugging fragile bespoke infrastructure.
