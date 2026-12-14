# Cockpit

**Cockpit** is an agent-native, nomadic developer studio built around a lean Rust daemon (`cockpitd`), a thin native desktop shell (`apps/desktop`), and a single responsive web/mobile interface (`packages/web`).

---

## Core Goals

See [docs/NORTH_STAR.md](docs/NORTH_STAR.md) for the canonical product and engineering north star:

* **Session-Bound Navigation Context:** Preserve open files, diffs, Markdown previews, web pages, drawings, and splits when switching between Sessions.
* **Workspace Management:** Manage a list of folders (workspaces) where Sessions launch with their own Navigation Context attached.
* **File Editing, Viewing & Markdown Preview:** Stateless filesystem-authoritative editing (`blake3` `ETag` + atomic `rename(2)` + `notify` watcher) so concurrent AI CLI agents never get silently clobbered.
* **In-Cockpit Web Pages & Isolated Browsing Contexts:** Native isolated login/cookie partitions (`WebContentsView` + `session.fromPartition`) in the Desktop App (e.g., Google Slides) with zero reuse of host personal browser cookies.
* **Tactile Drawing for Agent Brainstorming:** Touch/stylus-friendly MIT Excalidraw canvas with 1-tap multimodal sketch bundles exported directly into the workspace for AI agents.
* **Nomadic Access & Responsive Mobile UI:** Default-deny loopback binding, external `tailscale serve` for VPN/phone access, Gateway-MAC pinned Local-CA HTTPS for Home LAN, physically separated preview origins, and a triage-first responsive mobile interface.

---

## Pure Docker Dev Factory (Zero Host Toolchain Required)

All development, linting, supply-chain checks, testing, and release builds execute inside a standardized, resource-capped Docker container (`2GB RAM`, `2 CPUs`, `256 PIDs`) with worktree-scoped caches:

* `just dev-build` — Build the standardized `cockpit-dev:latest` image (Rust `1.90.0`, `clippy`, `rustfmt`, `mold`, `cargo-nextest`, `cargo-deny`, `tmux`).
* `just check` — Sub-second incremental `cargo check --workspace`.
* `just lint` — Strict Clippy (`-D warnings`, `#![forbid(unsafe_code)]`, zero `unwrap`/`expect`/`panic`/indexing) + `cargo fmt --check`.
* `just deny` — Supply-chain, advisory, license, and duplicate-crate audit via `cargo-deny`.
* `just test` — Fast process-isolated unit & architecture boundary tests via `cargo nextest`.
* `just verify` — Full fast-gate pipeline (`check` + `lint` + `deny` + `test`).
* `just fix` — Auto-fix Clippy suggestions and format code.
* `just release` — Build a stripped single-binary `cockpitd` executable into `./dist/cockpitd`.

---

## Repository Layout

* `crates/cockpit-core` — 100% pure zero-I/O algebraic domain model (`WorkspaceId`, `SessionId`, `NavigationContext`, `SessionRegistry`, `ViewportLease`).
* `crates/cockpit-session` — Private-socket `tmux` session runtime abstraction (`SessionRuntime`).
* `crates/cockpit-ingress` — Default-deny ingress modes, `PrivateLanIp`, `MacAddress`, `UnprivilegedPort`, and preview-origin separation.
* `crates/cockpitd` — Unified Rust daemon binary.
* `crates/cockpit-testing` — Compile-time `cockpit-core` boundary assertions, `MockSessionRuntime`, and behavioral tests.
* `docker/Dockerfile.dev` — Standardized Pure Docker Dev Factory image.
* `docs/` — [NORTH_STAR.md](docs/NORTH_STAR.md), [architecture/blueprint.md](docs/architecture/blueprint.md), [standards/agent_native_engineering_standard.md](docs/standards/agent_native_engineering_standard.md), and modular specifications.
