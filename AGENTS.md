# AGENTS.md: Operational Contract for Cockpit vNext

Welcome to **Cockpit vNext**. This repository is an **Agent-Native Codebase** governed by the Inverse Pyramid of Trust.
Refer to `docs/standards/agent_native_engineering_standard.md` for complete architectural doctrine.

---

## 1. Core Operating Commands (Sub-Second Feedback)

All development tasks must be executed via standard `just` verbs (configured in `Justfile`):
* `just check` — Fast compile check across all crates (< 400ms target).
* `just test` — Fast process-isolated unit test runner via `cargo nextest` (< 1.5s target).
* `just lint` — Strict Clippy verification enforcing zero warnings (`-D warnings`).
* `just fix` — Autonomous self-healing (`cargo clippy --fix` + `cargo fmt`).
* `just verify` — Complete verification pipeline: unit tests, architecture boundaries, and PTY fuzzing.

---

## 2. Architectural Invariants (Non-Negotiable)

* **Zero-I/O Domain Core:** `crates/cockpit-core` must remain 100% pure algebraic state. Never import network (`tokio`, `hyper`, `axum`) or OS PTY crates into `cockpit-core`.
* **Make Illegal States Unrepresentable:** Primitive obsession is forbidden. Use strongly-typed Newtypes (`SessionId`, `NavigationContextId`, `BrowsingContextId`).
* **Orthogonal Separation:**
  - `SessionId`: Compute/PTY process lifecycle on host. Zero UI awareness.
  - `NavigationContextId`: Workspace UI layout state (tabs, splits, cursor). Independent lifecycle.
  - `BrowsingContextId`: Global web identities and cookie partitions. Workspace-independent.
* **Network Ingress Agnosticism (ADR 001):** Zero VPN code compiled in-app. Uses POSIX multi-socket IP binding (Loopback, Tailscale CGNAT, Home LAN) with live runtime toggles.

---

## 3. Strict Linter Deny-Rules (Fail-Fast)

* `clippy::unwrap_used` & `clippy::expect_used` are hard compile errors. Bubble errors via `Result<T, E>`.
* `clippy::indexing_slicing` is a hard compile error. Use `.get()` or pattern matching.
* `clippy::panic`, `clippy::todo`, and `clippy::unimplemented` are forbidden in production paths.
* Arithmetic operations on buffer indices must use checked arithmetic (`checked_add`, `checked_sub`). Bare `saturating_*` is forbidden unless accompanied by invariant assertions.

---

## 4. Verification Proof Receipts

Before completing a task, the agent must generate verification receipts in `.cockpit/proofs/<task-name>/`:
* `01_VERIFICATION_REPORT.md` (Assertions and benchmark metrics)
* `02_terminal_session.cast` (Asciinema v2 playback stream)
* `03_websocket_trace.jsonl` (Protocol message audit)

---

## 5. Host Safety & Sandbox Resource Caps (Mandatory)

* **Zero Host Shell Execution:** Never spawn unconstrained `/bin/bash` or `/bin/sh` on the host. Local tests use `VirtualPtyHarness` (in-memory duplex streams) or `--pty-backend=mock`.
* **Air-Gapped Container Exploration (`just verify-e2e`):** Full browser and PTY exploration runs inside a container with the host repository mounted `:ro`.
* **Anti-Starvation Resource Quotas:** The exploration sandbox MUST enforce strict cgroups limits:
  * `--memory=2048m --memory-swap=2048m` (Prevents host RAM exhaustion and OOM thrashing).
  * `--cpus=2.0` (Capped at 2 cores or max 50% CPU allocation so the host remains completely smooth).
  * `--pids-limit=256` (Eliminates fork bombs and dangling subshells).
* **Pure XDG Compliance:** Zero proprietary directory variables (`COCKPIT_*_DIR` is strictly forbidden). Sandbox isolation strictly overrides standard `$XDG_*` variables (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`).
