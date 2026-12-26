# Cockpit

[![CI](https://github.com/Jsebayhi/cockpit/actions/workflows/ci.yml/badge.svg)](https://github.com/Jsebayhi/cockpit/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Jsebayhi/cockpit)](https://github.com/Jsebayhi/cockpit/releases/latest)

**Agent session switching, made easy.**
*Switch between your CLI agents and their workspace — from your desk, LAN, or phone (VPN).*

![Cockpit Desktop Studio](docs/assets/desktop-studio.png)

Running three AI coding agents in parallel is easy. Keeping track of which files, specs, browser tabs, and prompts belong to which agent is the real bottleneck.

**In Cockpit, switching sessions switches your entire context.** Jump from one agent to another and your open files, split panes, whiteboards, and web tabs follow you—without a heavy IDE getting in the way (no LSP, no debugger, no extension marketplace, no Git GUI).

## Quick Start (Linux)

Requires Linux (`x86_64`) with `tmux >= 3.2` and `curl`.

**Option A — One-line install (recommended):**

```bash
curl -fsSL https://github.com/Jsebayhi/cockpit/releases/latest/download/install.sh | sh
cockpitd service install   # installs systemd --user service + app launcher
cockpitd open              # opens Cockpit in your browser
```

*(Ensure `~/.local/bin` is in your `PATH` if `cockpitd` is not found immediately.)*

- **Dedicated desktop window (Steam-like UX):** In Chrome, Brave, or Edge, click **"Install Cockpit"** in the address bar once. Closing the window leaves `cockpitd` and all running agents alive in the background.
- **Installing with an AI coding agent:** Point your agent to [llms.txt](llms.txt) for the 3-command setup and verification contract (`cockpitd doctor --json`, `cockpitd service install`, `cockpitd status --json`).

**Option B — Build from source (requires Rust 1.90+):**

```bash
git clone https://github.com/Jsebayhi/cockpit.git
cd cockpit
cargo build --release --package cockpitd
./target/release/cockpitd service install
./target/release/cockpitd open
```

*(Or run `./target/release/cockpitd serve` directly in the foreground if `systemd --user` is unavailable.)*

Add a workspace folder and click **`+ New Session`**.

- **Upgrading:** Re-run the `install.sh` one-liner (or `just deploy` from a source checkout) — upgrades restart `cockpitd` in place without interrupting running agent sessions (see [CONTRIBUTING.md](CONTRIBUTING.md) for `just` commands).
- **Phone / remote access:** See [plugins/tailscale/README.md](plugins/tailscale/README.md) for the optional isolated Tailscale plugin.

## What You Get

- **Context-Aware Sessions (`NavigationContext`):** Each session binds to its own files, splits, folder tree, and web tabs—switch agents and your workspace follows, or share named contexts.
- **Session Whiteboard & Visual Prompting:** Sketch diagrams, UI tweaks, or freehand notes per session—from desktop, graphics tablet, or phone—and paste directly into your active CLI agent prompt with versioned history and zero repo clutter.
- **Attention Alerts & Notifications:** Know at a glance when an agent is `Working`, `Idle`, or `NeedsInput`, with desktop and mobile notifications so you only look up when needed.
- **Reboot Recovery & Resume:** Restore sessions onto their original contexts after a reboot or restart, preserving custom launch flags with inspectable, editable restore commands.
- **Safe Co-Editing Alongside Agents:** Open files refresh automatically when an agent edits them on disk—or show a non-destructive Reload/Keep banner if you have unsaved changes.
- **Editor & Viewers:** Monaco with split view, synced Markdown preview, inline image/SVG/PDF viewers, Quick Open, and click-to-open `file:line` links.
- **Authenticated Web Tabs (`BrowsingContext`):** Open docs, slides, or dashboards inside Cockpit using isolated browser profiles—sign in once, use from any device.
- **Independent Multi-Device Views:** Open Cockpit simultaneously on desktop, LAN, and phone—each browser keeps its own active session and layout.
- **Default-Deny Networking:** Localhost-only by default, with opt-in password-protected Home LAN HTTPS (pinned to your router) and an isolated userspace Tailscale plugin.

## Core Domain Model

Cockpit is built around four decoupled primitives:

```text
  ┌──────────────────┐   default / scoped    ┌────────────────────────┐
  │    Workspace     │ ────────────────────▶ │    BrowsingContext     │
  │ (root + extras)  │                       │  (isolated browser     │
  └────────┬─────────┘                       │   profile / cookies)   │
           │ 1                               └───────────┬────────────┘
           │ owns 1..N                                   │ 1
           ▼                                             │ used by 0..N
  ┌──────────────────┐     1           0..N  ┌───────────▼────────────┐
  │ NavigationContext│ ◀──────────────────── │        Web Tab         │
  │ (tabs, splits,   │                       │ (host-mirrored stream) │
  │  tree state)     │                       └────────────────────────┘
  └────────▲─────────┘
           │ 1 (attached)
           │
           │ 0..N
  ┌────────┴─────────┐
  │     Session      │ ──▶ Persistent agent / shell process
  │ (live terminal + │     + Attention state (Working / Idle / NeedsInput)
  │  resume metadata)│     + Reboot recovery & flag-preserving resume
  └──────────────────┘
```

## Visual Tour

### Session Whiteboard & Diagramming
When a quick sketch beats three paragraphs of prompt text, open a session's whiteboard from desktop, tablet, or phone, draw, and paste straight into your active agent terminal—no throwaway files in `git status`. Browse versioned snapshots (`v1`, `v2`, …) to rewind and iterate, export to your repo only when worth keeping, or open any workspace screenshot in the same canvas to annotate it (`.png` + `.sketch.json`).

![Cockpit Session Whiteboard](docs/assets/whiteboard.png)

### Mobile PWA
Installable phone interface with a bottom dock, terminal key bar (`Esc`, `Tab`, `^C`, arrows, sticky `Ctrl`), optional prompt composer, smooth scrollback, and clean reconnects.

<p align="center">
  <img src="docs/assets/mobile-pwa.png" alt="Cockpit Mobile PWA" width="320" />
</p>

## Limitations & Trade-Offs

- **Linux-first:** Requires Linux (`tmux >= 3.2`, `systemd --user` for background service/plugins); GitHub Releases ship static `x86_64-unknown-linux-musl` binaries.
- **CDN frontend assets:** Monaco, `xterm.js`, and `marked` load from `cdn.jsdelivr.net` to keep the binary ~5 MB (requires internet on first load; see [SECURITY.md](SECURITY.md) for the threat model).
- **Single-user only:** Built for one developer on their own workstation, not multi-tenant teams.

## Security, Contributing & License

- **Security model & threat boundaries:** [SECURITY.md](SECURITY.md)
- **Dev container, architecture, tests & release workflow:** [CONTRIBUTING.md](CONTRIBUTING.md)
- **Plugin authoring:** [docs/plugins/plugin-contract.md](docs/plugins/plugin-contract.md)
- **License:** MIT — see [LICENSE](LICENSE)
