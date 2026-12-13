# Task 01: Cargo Workspace Scaffold & Weaponized Clippy Guardrails

## Governing Specification
*   `docs/standards/agent_native_engineering_standard.md` (Section 2: Static Analysis, Types & Weaponized Linters)
*   `docs/spec/01-domain-planes/` (Domain plane identifiers and algebraic data models)

## Goal
Scaffold the multi-crate Cargo workspace in `repos/cockpit-vnext/Cargo.toml` and configure global workspace linting with the weaponized Clippy deny-list to make unhandled panics and indexing crashes structurally impossible.

## Technical Details & Steps
- [ ] Step 1: Initialize root `Cargo.toml` with workspace members:
  - `crates/cockpit-core` (Domain models, types, errors, pure state)
  - `crates/cockpit-pty` (POSIX PTY allocation, geometry, ring buffer)
  - `crates/cockpit-ingress` (Multi-socket IP binding, auth gate)
  - `crates/cockpitd` (Axum server binary and CLI)
  - `crates/cockpit-testing` (Test harnesses and proptest strategies)
- [ ] Step 2: Configure `[workspace.lints.clippy]` in `Cargo.toml`:
  - Hard deny: `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`, `unimplemented`, `dbg_macro`.
  - Warn: `arithmetic_side_effects` (calibrated to avoid silent saturating math workarounds).
- [ ] Step 3: Configure `deny.toml` for `cargo-deny`:
  - Permitted licenses: MIT, Apache-2.0, BSD-3-Clause, ISC.
  - Reject duplicate versions of foundational crates.

## Validation & BDD Scenarios
- **Scenario:** Given code containing an intentional `.unwrap()` or slice indexing `buf[0]`, when `just lint` is executed, then the compiler fails with a hard error and rejects compilation.
- **Validation Steps:**
  1. Add a temporary test function calling `let _ = Some(1).unwrap();`.
  2. Run `just lint`.
  3. Verify the build fails with `clippy::unwrap_used` error.
  4. Remove the test function and verify a clean pass.
- **Automated Test Command:** `just lint`
