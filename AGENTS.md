# AGENTS.md: Operational Contract for Cockpit

Welcome to **Cockpit**. This repository is an **Agent-Native Codebase** governed by the Inverse Pyramid of Trust ([docs/standards/agent_native_engineering_standard.md](docs/standards/agent_native_engineering_standard.md)) and the plugin contract ([docs/plugins/plugin-contract.md](docs/plugins/plugin-contract.md)).

---

## 0. Operating Discipline (Non-Negotiable)

* **Corrections as Code (Zero Chat-Only Promises):** NEVER respond to a user correction or operational rule with a conversational promise alone. ALWAYS immediately encode it into a mechanical check (test, Clippy/deny gate, script assertion) and/or `AGENTS.md` before replying.
* **Agent-Owned Versioned Releases & Hot-Redeploy:** The human often directs work from a phone. Never ask the user to manually run build, launch, or deploy commands on the host. Once a stable slice passes `just verify` and `just test-ui`, the agent MUST ship a versioned release via `just ship` (defaults to **minor** version bump `0.X.0`, updates `Cargo.toml`/`Cargo.lock`, tags `vX.Y.Z`, pushes `main` + tag, and runs `just deploy` atomic swap with `/healthz` rollback) and report the live version & URL. Use `just ship patch` only for tiny hotfixes.
* **Mandatory UI Test Suite & Visual Exploration Before Deploy:** NEVER deploy or declare a UI change done without first running BOTH the automated Playwright UI E2E suite (`just test-ui`) AND hermetic Playwright visual exploration (`just explore`) and **visually inspecting desktop and mobile screenshots** yourself. Every UI bug fix or UX feature MUST add a regression test in `tests/ui/test_cockpit_ui.py`.

---

## 1. Core Operating Commands (Sub-Second Feedback)

All development tasks must be executed via standard `just` verbs (configured in `Justfile`):
* `just check` — Fast compile check across all crates (< 400ms incremental target).
* `just test` — Fast process-isolated unit test runner via `cargo nextest` (< 1.5s target).
* `just lint` — Strict Clippy verification enforcing zero warnings (`-D warnings`) + `cargo fmt --check`.
* `just fix` — Autonomous self-healing (`cargo clippy --fix` + `cargo fmt`).
* `just coverage` — Dual line coverage gates (`cargo-llvm-cov`): enforces `>= 95%` on pure `cockpit-core` & `cockpit-ingress` AND `>= 80%` across ALL production crates (`cockpit-core`, `cockpit-ingress`, `cockpit-session`, `cockpitd`; zero excluded production crates).
* `just mutants` — Mutation test quality gate (`cargo-mutants`, proves zero surviving mutants on `cockpit-core` & `cockpit-ingress`).
* `just test-ui` — Hermetic Playwright E2E UI test suite against compiled `cockpitd` + private `tmux` (auto-detects local venv, also enforced as a blocking `ui-e2e` job in `.github/workflows/ci.yml`).
* `just verify` — Complete fast-gate verification pipeline: `check`, `lint`, `deny`, `test` (including `cockpit-core` boundary, in-process Axum router integration tests, & Docker hygiene assertions).
* `just ship [minor|patch|major]` — Bump version (default: `minor`), run `just verify` + `just coverage` + `just test-ui`, commit `release: vX.Y.Z`, tag & push `main` + tag, and hot-redeploy via `just deploy`.

---

## 2. Architectural Invariants (Non-Negotiable)

* **Zero-I/O Domain Core:** `crates/cockpit-core` must remain 100% pure algebraic state. Never import network (`tokio`, `hyper`, `axum`), filesystem watchers, or OS PTY/process crates into `cockpit-core`.
* **Make Illegal States Unrepresentable:** Primitive obsession is forbidden. Use strongly-typed Newtypes (`SessionId`, `NavigationContextId`, `BrowsingContextId`, `WorkspaceId`).
* **Three Orthogonal Planes:**
  * `SessionId`: Restart-proof compute lifecycle hosted in Cockpit's private `tmux` server (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`) with a single-writer `ViewportLease`. Zero UI awareness.
  * `NavigationContextId`: Session-bound workspace UI layout (`file | diff | markdown | web | canvas` tabs, splits, viewport state).
  * `BrowsingContextId`: Isolated persistent web login partitions native to the Electron Desktop App (`WebContentsView` + `session.fromPartition("persist:ctx-<id>")`), never reusing host browser cookies.
* **Stateless Filesystem-Authoritative Files:** Never hold mutable file buffers in daemon RAM. Use `blake3` `ETag` + `If-Match` (`428`/`409`) + same-directory atomic temp-file `rename(2)` + `notify` watching.
* **Security Floors (Zero Exceptions):**
  * **Zero VPN Code In-App (ADR 001):** Default loopback/Unix socket; Phone/VPN via external `tailscale serve`; Home LAN via Local-CA HTTPS with Gateway-MAC pinned auto-teardown. Never transmit session cookies over plain HTTP.
  * **Physical Preview Origin Separation:** Untrusted HTML/Markdown/dev-server previews must run on a physically separate origin (distinct port/listener) with zero Cockpit API routes and zero shared cookies.
  * **Rust→TS Contract Sync:** `cockpit-core` is the single source of truth for wire schemas; generated TypeScript types must never drift from Rust definitions.

---

## 3. Strict Compiler & Linter Deny-Rules (Fail-Fast)

* `#![forbid(unsafe_code)]` across workspace crates.
* `clippy::unwrap_used` & `clippy::expect_used` are hard compile errors. Bubble errors via `Result<T, E>`.
* `clippy::indexing_slicing` is a hard compile error. Use `.get()` or pattern matching.
* `clippy::panic`, `clippy::todo`, `clippy::unimplemented`, `clippy::dbg_macro`, and `clippy::print_stdout` are forbidden in production paths.
* Arithmetic on indices/sizes must use checked arithmetic (`checked_add`, `checked_sub`). Bare `saturating_*` is forbidden without explicit invariant justification.

---

## 4. Behavioral Verification, Docker Hygiene & Host Safety (Mandatory)

* **Zero Host Shell Execution in Unit Tests:** Never spawn unconstrained `/bin/bash`, `/bin/sh`, or live `tmux` processes in unit tests. Inject `MockSessionRuntime` (in-memory duplex streams).
* **Zero Docker Disk Leaks (Mechanically Enforced):**
  * Every ephemeral `docker run` MUST include `--rm` so containers self-destruct on exit (verified by `docker_hygiene_test`).
  * Daily commands (`check`, `lint`, `deny`, `test`, `verify`, `release`) MUST reuse the single warm `cockpit-dev-<hash>` container via `docker exec` (0 new images/containers per run).
  * Every Cockpit image MUST carry `LABEL cockpit.role="..."` and prune its own replaced dangling images on rebuild. Never create Docker named volumes in `/var/lib/docker`; use workspace-local gitignored bind mounts.
* **Pure XDG Compliance:** Zero proprietary directory variables (`COCKPIT_*_DIR` is strictly forbidden). All state and test isolation overrides standard `$XDG_*` variables (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`).
* **Real Behavioral Proofs Over Artifact Theater:** Every feature/fix must land with an automated regression test proving the real contract (**Corrections as Code**). Heavy containerized E2E runs (`just verify-e2e`) enforce anti-starvation cgroup caps (`--memory=2048m --memory-swap=2048m --cpus=2.0 --pids-limit=256`, host repo mounted `:ro`).
* **Mandatory Pre-Ship Adversarial Review:** Before running `just ship` on any non-trivial feature or multi-file change, dispatch a two-agent adversarial review team (Security/Systems + Frontend/UX Reliability) against the diff and loop fixes until **zero CRITICAL and zero HIGH** findings remain.
