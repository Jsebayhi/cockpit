# Task 02: High-Speed Linkers, Makefile Verbs & Cargo Nextest

## Goal
Configure high-speed linkers (`mold` / `lld`), `.config/nextest.toml`, and the root `Makefile` so that agents can execute compilation checks in < 400ms and process-isolated unit tests in < 1.5s.

## Technical Details & Steps
- [ ] Step 1: Create `.cargo/config.toml` configuring the `mold` linker for Linux x86_64 and `lld` for Darwin/Windows.
- [ ] Step 2: Configure `.config/nextest.toml`:
  - Fail-fast execution on first test failure (`failure-output = "immediate"`).
  - Parallel process isolation.
- [ ] Step 3: Implement the unified `Makefile` exposing standard agent verbs:
  - `make check` (sub-second `cargo check --workspace`)
  - `make test` (fast nextest runner)
  - `make lint` (`cargo clippy --workspace --all-targets -- -D warnings`)
  - `make fix` (`cargo clippy --fix --allow-dirty && cargo fmt`)
  - `make verify` (combined fast-gate)

## Validation & BDD Scenarios
- **Scenario:** Given a codebase with unit tests, when an agent runs `make test`, then all tests execute concurrently with process isolation and complete in under 1.5 seconds.
- **Validation Steps:**
  1. Run `make check`: assert execution terminates with exit code 0 in < 500ms.
  2. Run `make test`: assert all tests pass with nextest in < 1.5s.
- **Automated Test Command:** `make test`
