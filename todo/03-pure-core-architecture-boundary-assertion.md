# Task 03: Pure Core Architecture Boundary Assertion Test

## Goal
Implement an automated compile-time test using `cargo_metadata` that mathematically proves `crates/cockpit-core` transitively imports zero I/O, network, or OS PTY dependencies, enforcing the zero-I/O domain model boundary.

## Technical Details & Steps
- [ ] Step 1: Add a development dependency on `cargo_metadata` in the workspace tests.
- [ ] Step 2: Implement `tests/architecture_boundary_test.rs`:
  - Inspect the resolved dependency tree for `cockpit-core`.
  - Assert forbidden crates list: `tokio`, `hyper`, `axum`, `nix`, `portable-pty`, `socket2`, `reqwest`.
  - Fail the build if any transitive dependency matches the forbidden list.
- [ ] Step 3: Verify the assertion passes for the pure `cockpit-core` scaffold.

## Validation & BDD Scenarios
- **Scenario:** Given an engineer or AI agent attempting to import `tokio` inside `cockpit-core`, when running `make test`, then the architecture boundary test fails and names the violating dependency.
- **Validation Steps:**
  1. Add `tokio = "1"` to `crates/cockpit-core/Cargo.toml`.
  2. Run `cargo test -p cockpit-core-tests architecture_boundary`.
  3. Verify the test fails with a clear explanation of the architectural boundary violation.
  4. Remove `tokio` and verify the test passes.
- **Automated Test Command:** `cargo test --test architecture_boundary_test`
