# Cockpit Engineering Standards

> **Core Philosophy:** The bottleneck in agent-assisted software engineering is verifiable trust and fast feedback loops, not code generation speed. Every architectural invariant should be enforced mechanically by the compiler, linters, or automated tests rather than prose alone.

---

## 1. The Inverse Pyramid of Trust

```text
                    [ Layer 5: Human Product Taste & Review ]
                                       |
                   [ Layer 4: High-Signal Operational Rules ]
                                 (AGENTS.md)
                                       |
                  [ Layer 3: Hermetic Behavioral Verification ]
                   (Playwright E2E + In-Process Axum Router)
                                       |
                  [ Layer 2: Coverage, Mutation & Supply Chain ]
                    (cargo-llvm-cov, cargo-mutants, cargo-deny)
                                       |
                 [ Layer 1: Compiler & Architectural Invariants ]
                  (forbid(unsafe_code), Clippy deny, Zero-I/O Core)
```

### Corrections as Code
Whenever a bug or design mistake is caught during review or daily usage:
* Do not rely on a conversational note or a bloated prompt paragraph alone.
* Encode the fix into a mechanical constraint: a Rust newtype, a Clippy/deny rule, a Rust integration test, or a Playwright E2E regression test in `tests/ui/test_cockpit_ui.py`.

---

## 2. Layer 1: Compiler & Domain Invariants

* **Zero `unsafe`:** `#![forbid(unsafe_code)]` across workspace crates.
* **Strict Clippy Deny-List (`-D warnings`):**
  * `clippy::unwrap_used` & `clippy::expect_used` (exhaustive `Result` / `Option` handling)
  * `clippy::panic`, `clippy::todo`, `clippy::unimplemented`
  * `clippy::indexing_slicing` (safe `.get()` or pattern matching)
  * `clippy::dbg_macro` & `clippy::print_stdout` (structured logging via `tracing`)
  * `clippy::arithmetic_side_effects` (warn; checked arithmetic for buffer/index math)
* **Strongly-Typed Domain Boundaries:** Newtypes (`SessionId`, `NavigationContextId`, `WorkspaceId`, `PluginId`, `PrivateLanIp`, `MacAddress`, `UnprivilegedPort`) validate invariants at construction and deserialization time.
* **Pure Zero-I/O Core:** `crates/cockpit-testing/tests/architecture_boundary_test.rs` mechanically asserts via `cargo_metadata` that `cockpit-core` imports zero network (`tokio`, `hyper`, `axum`), filesystem-watcher, or PTY crates.

---

## 3. Layer 2: Coverage, Mutation Testing & Supply Chain

All quality gates run locally via `just` inside the standardized Docker dev container (`docker/Dockerfile.dev` with `mold` + `cargo-nextest`) and in GitHub Actions (`.github/workflows/ci.yml`):

* **Line Coverage (`just coverage` via `cargo-llvm-cov`):**
  * `>= 95%` line coverage on `cockpit-core` and `cockpit-ingress`.
  * `>= 80%` line coverage across all production workspace crates (`cockpit-core`, `cockpit-ingress`, `cockpit-session`, `cockpitd`).
* **Mutation Testing (`just mutants` via `cargo-mutants`):**
  * Zero surviving mutants on `cockpit-core` and `cockpit-ingress`.
* **Supply Chain (`just deny` via `cargo-deny`):**
  * Enforces allowed licenses, vulnerability advisories, and banned crate rules (`deny.toml`).
* **Docker Hygiene (`docker_hygiene_test`):**
  * Asserts every ephemeral `docker run` uses `--rm` and every `Dockerfile` carries a `cockpit.role` label.

---

## 4. Layer 3: Hermetic Behavioral Verification

* **In-Process Axum Router & Mock Runtime Tests (`crates/cockpit-testing`):**
  * Unit and router tests inject `MockSessionRuntime` instead of spawning unconstrained host shells, exercising channel auth (`Loopback`, `HomeLan`, `RemoteProxy`), path containment, `blake3` ETag optimistic locking, raw media headers, and SSE broadcasts.
* **Playwright End-to-End UI Suite (`just test-ui` / `tests/ui/test_cockpit_ui.py`):**
  * Launches the compiled `cockpitd` release binary on an ephemeral port with isolated `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, and `$XDG_RUNTIME_DIR` directories and a private `tmux` socket.
  * Verifies desktop studio layout, multi-client session independence, live cross-device file sync, mobile PWA responsiveness, Markdown XSS sandboxing, image/PDF viewers, Sketchpad, and file management flows in real headless Chromium.
* **Strict XDG Isolation:**
  * Cockpit uses standard `$XDG_*` directories exclusively (`$XDG_CONFIG_HOME/cockpit`, `$XDG_STATE_HOME/cockpit`, `$XDG_RUNTIME_DIR/cockpit`) with zero proprietary `COCKPIT_*_DIR` overrides.
