# Task 01: Cargo Workspace Scaffold & Weaponized Clippy Guardrails

## Governing Specification
* `docs/NORTH_STAR.md`
* `docs/standards/agent_native_engineering_standard.md` (Section 2: Static Analysis, Types & Weaponized Linters)
* `docs/spec/01-domain-planes/` (Domain plane identifiers and algebraic data models)

## Goal
Scaffold the multi-crate Cargo workspace in `repos/cockpit/Cargo.toml` and configure global workspace linting with the weaponized Clippy deny-list and `#![forbid(unsafe_code)]` to make unhandled panics and indexing crashes structurally impossible.

## Technical Details & Steps
* [ ] Step 1: Initialize root `Cargo.toml` with workspace members:
  * `crates/cockpit-core` (Pure algebraic domain models, newtype IDs, `ViewportLease`, `NavigationContext`, errors)
  * `crates/cockpit-session` (Private-socket `tmux` server bridge & thin PTY attach)
  * `crates/cockpit-ingress` (Default-deny loopback, `tailscale serve`, Gateway-MAC pinned Local-CA Home LAN HTTPS, preview origin separation)
  * `crates/cockpitd` (Unified Axum daemon binary, stateless `blake3` ETag file API, `notify` watcher)
  * `crates/cockpit-testing` (Architecture boundary assertions, `MockSessionRuntime`, `proptest` suites)
* [ ] Step 2: Configure `[workspace.lints.rust]` (`unsafe_code = "forbid"`) and `[workspace.lints.clippy]` in `Cargo.toml`:
  * Hard deny: `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`, `unimplemented`, `dbg_macro`, `print_stdout`.
  * Warn: `arithmetic_side_effects`.
* [ ] Step 3: Configure `deny.toml` for `cargo-deny`:
  * Permitted licenses: MIT, Apache-2.0, BSD-3-Clause, ISC, Unicode-3.0.
  * Reject duplicate versions of foundational crates.

## Validation & BDD Scenarios
* **Scenario:** Given code containing an intentional `.unwrap()` or slice indexing `buf[0]`, when `just lint` is executed, then the compiler fails with a hard error and rejects compilation.
* **Automated Test Command:** `just lint`
