# Cockpit

**A lightweight, single-binary Rust workspace for supervising CLI AI coding agents in `tmux` — from your desk, your home LAN, or your phone.**

![Cockpit Desktop Studio](docs/assets/desktop-studio.png)

---

## Why Cockpit Exists (and Why It Is *Not* Another VS Code)

When you delegate coding to CLI agents (`claude`, `codex`, `gemini`, `aider`, custom scripts) running in `tmux`, a full IDE gets in the way—while raw `tmux` alone makes reading specs, inspecting images/PDFs, editing notes, or sketching an architecture diagram painful.

**Cockpit is a focused companion for terminal-first AI workflows, not an IDE replacement:**

- **What Cockpit deliberately does *not* try to be:** No LSP/IntelliSense, no built-in debugger, no extension marketplace, and no heavy Git staging/commit GUI. When you are hand-refactoring 50 files, VS Code or Neovim is still the right tool.
- **What Cockpit gives you instead:**
  - **Per-Session File Context:** Each `tmux` session remembers its own open files and tabs. Switch between 4 parallel agent sessions and your editor tabs switch with you—or switch to **Global** scope in the header to browse freely without changing any session's tabs.
  - **Safe Concurrent Editing Alongside Agents:** Every save uses `blake3` ETags and atomic file swaps, paired with live SSE cross-device sync. If an agent modifies a file on disk while you're viewing it, your editor refreshes in place—or shows a non-destructive Reload/Keep banner if you have unsaved edits.
  - **Communicate Visually with Your Agents:** When a quick sketch or diagram explains an idea faster than paragraphs of text, open the built-in zero-dependency **Sketchpad** (boxes, tubes/cylinders, ovals, arrows, text, and graphics-tablet pen-pressure freehand drawing) to save both an editable `.sketch.json` and a crisp `.png` sidecar—then press `Alt+Shift+T` (or `⋯ → Send Path to Term`) to drop the image or any `file:L1-L2` reference straight into your active `tmux` prompt.
  - **Nested `.git` Repo & `.gitignore` Awareness:** Marks nested `.git` repositories with a blue repo icon and branch/dirty pill, and dims `.gitignore`d files without cluttering the sidebar.
  - **Multi-Device Access (Not Screen Mirroring):** Open Cockpit on your desk computer, another machine on your home Wi-Fi, and your phone at the same time—each browser keeps its own independent active session and open files.

---

## Architecture at a Glance

```text
  Desktop Browser / Mobile PWA (xterm.js + Monaco + Media/Sketchpad)
         │
         ├── http://127.0.0.1:7000         (Loopback default; Host + Origin checks)
         ├── https://<lan-ip>:7443         (Opt-in Home LAN; gateway-MAC pinned + pairing cookie)
         └── $XDG_RUNTIME_DIR/.../remote-ingress.sock  (Opt-in Tailscale plugin; Tailscale-User-Login)
         │
         ▼
  ┌──────────────────────────────────────────────────────────────────┐
  │                     cockpitd (Single Rust Binary)                │
  │  ┌──────────────┐  ┌───────────────────┐  ┌───────────────────┐ │
  │  │ cockpit-core │  │  cockpit-ingress  │  │  cockpit-session  │ │
  │  │ (Zero-I/O)   │  │ (Default-Deny)    │  │ (Private tmux)    │ │
  │  └──────────────┘  └───────────────────┘  └─────────┬─────────┘ │
  └─────────────────────────────────────────────────────┼───────────┘
                                                        ▼
                                       Private-socket tmux sessions
                                       (survives cockpitd restarts;
                                        never touches ~/.tmux.conf)
```

*(Cockpit runs its own private `tmux` socket so it never collides with or alters your personal `tmux` sessions or `~/.tmux.conf`.)*

---

## Visual Tour

### Built-In Sketchpad & Image Annotator
When words aren't the fastest way to explain an idea to an agent, sketch boxes, tubes (databases/queues), ovals, arrows, or freehand notes with a graphics tablet, save as `.png` + `.sketch.json`, and drop the path straight into your session. Also works as an **`✏️ Annotate`** overlay on any `.png`/`.jpg` screenshot.

![Cockpit Sketchpad](docs/assets/sketchpad.png)

### Content-First Mobile PWA (`<= 768px`)
Installable as a PWA on your phone with a 4-tab bottom dock, raw tmux key bar (`Esc`, `Tab`, `^C`, arrows, sticky `Ctrl`), optional prompt composer, 60fps scrollback reader, and resilient wake-up reconnect.

<p align="center">
  <img src="docs/assets/mobile-pwa.png" alt="Cockpit Mobile PWA" width="320" />
</p>

---

## Feature Summary

- **Terminal & Sessions:** Persistent private-socket `tmux` sessions that survive daemon restarts, WebGL-accelerated `xterm.js`, customizable session profiles, `Ctrl+Click` URLs and workspace `file:line` links.
- **Editor & Viewers:** Monaco Editor with Split View (`Ctrl+\`), synchronized Raw ↔ Preview Markdown scrolling, inline Image Viewer (zoom/fit/checkerboard + SVG Source toggle), inline PDF Viewer, and customizable keyboard shortcuts with a 1-click **`Keys: ON/OFF`** browser-override toggle (`Alt+Shift+K`).
- **File Management:** Multi-root workspaces, workspace-wide Quick Open (`Ctrl+P`) and filter, Reveal Active File (`◎`), inline rename (`F2`), drag-and-drop move, collision-safe OS file drop upload, and right-click context menu.
- **Default-Deny Networking:** Loopback-only (`127.0.0.1:7000`) by default. Opt-in Home LAN HTTPS pinned to your router's gateway MAC address, plus an optional isolated `systemd --user` Tailscale plugin (`plugins/tailscale/`) with zero host tailnet requirement.

---

## Quick Start (Linux)

### Prerequisites
- **Linux** with `tmux` and `curl` installed
- **Rust (`cargo`)** for the fastest build — *or* **Docker + `just`** for the reproducible contributor dev container

### 1. Build & Run Locally (Fastest Path)
```bash
git clone https://github.com/Jsebayhi/cockpit.git
cd cockpit
cargo build --release --package cockpitd
./target/release/cockpitd
```
Open **`http://127.0.0.1:7000`** in your browser, add a workspace folder, and click **`+ New Session`**.

*(Prefer zero host Rust setup? Run `just dev-build && just release && ./dist/cockpitd` — note that `just dev-build` builds the full CI/mutation-testing container image on first run.)*

### 2. Optional: Install as a `systemd --user` Service
```bash
just dev-build   # one-time standardized Docker build image (if not built yet)
just deploy
```
This runs `just verify` and `just release` in the Docker dev container, installs `~/.local/bin/cockpitd`, and starts `cockpitd.service` with `KillMode=process` so your `tmux` sessions keep running across daemon upgrades (preserving your current `$PATH` so your CLI agents resolve cleanly). *(Or download a prebuilt Linux `x86_64` glibc binary from [GitHub Releases](https://github.com/Jsebayhi/cockpit/releases).)*

### 3. Optional: Phone / Remote Access via Tailscale Plugin
See [plugins/tailscale/README.md](plugins/tailscale/README.md) to install the isolated userspace Tailscale plugin (`cockpit-plugin-tailscale.service`) and configure your allowed `Tailscale-User-Login` directly from the UI.

---

## Honest Limitations & Trade-Offs

- **Linux-first today:** Relies on `tmux` and (for background service & plugins) `systemd --user`. Dynamic Linux `x86_64` glibc binaries are published on GitHub Releases; static musl, ARM64, and macOS/Windows builds are not shipped yet.
- **CDN frontend libraries:** Monaco Editor, `xterm.js`, and `marked` are currently loaded from `cdn.jsdelivr.net` rather than bundled offline, keeping the `cockpitd` binary small (~5 MB) at the cost of a third-party CDN trust boundary (documented transparently in [SECURITY.md](SECURITY.md)) and requiring internet access on first load.
- **Single-file web client:** The frontend currently lives in a single embedded `crates/cockpitd/static/index.html` with zero build step (easy to ship inside a single Rust binary, though it will benefit from modular splitting as features grow).
- **Single-user only:** Designed strictly for one developer on their own workstation (not a multi-tenant or team server).

---

## Engineering & Verification Standards

Cockpit is structured as a modular Rust workspace with strict verification gates enforced in CI and on every release (`just ship`):

- **`crates/cockpit-core`:** Pure, zero-I/O domain model (`Workspace`, `SessionMetadata`, `NavigationContext`, `ViewportLease`, `PluginId`). Enforced via `architecture_boundary_test` (**>= 95% line coverage, 0 surviving mutants**).
- **`crates/cockpit-ingress`:** Default-deny ingress types (`PrivateLanIp`, `MacAddress`, `UnprivilegedPort`, `IngressMode`) (**>= 95% line coverage, 0 surviving mutants**).
- **`crates/cockpit-session`:** Private-socket `tmux` runtime, PTY bridge, and atomic JSON state persistence.
- **`crates/cockpitd`:** Single-binary Axum HTTP/WS/SSE daemon embedding the responsive web/PWA client.
- **`crates/cockpit-testing`:** Integration, router, WebSocket/PTY, Unix-socket ingress, and Docker hygiene tests (**>= 80% full-workspace line coverage**).
- **`tests/ui/`:** Blocking Playwright end-to-end tests covering desktop, multi-client sync, mobile PWA, XSS sandboxing, sketchpad, and file management.
- **Compiler & Supply-Chain Policy:** `#![forbid(unsafe_code)]`, Clippy `-D warnings` (zero `unwrap`/`expect`/`panic`/unchecked indexing), and `cargo-deny` license/advisory checks.

See [SECURITY.md](SECURITY.md), [CONTRIBUTING.md](CONTRIBUTING.md), [docs/plugins/plugin-contract.md](docs/plugins/plugin-contract.md), and [docs/standards/agent_native_engineering_standard.md](docs/standards/agent_native_engineering_standard.md) for security boundaries, plugin authoring, and contributor workflows.

---

## License

MIT — see [LICENSE](LICENSE).
