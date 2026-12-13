# Task 02: High-Speed Linkers, Justfile Verbs & Cargo Nextest

## Governing Specification
*   `docs/standards/agent_native_engineering_standard.md` (Section 2.D: Sub-Second Feedback Loops)
*   `AGENTS.md` (Section 1: Core Operating Commands)

## Goal
Configure high-speed linkers (`mold` / `lld`), `.config/nextest.toml`, and the root `Justfile` so that agents can execute compilation checks in < 400ms and process-isolated unit tests in < 1.5s.

## Technical Details & Steps
- [ ] Step 1: Create `.cargo/config.toml` configuring the `mold` linker for Linux x86_64 and `lld` for Darwin/Windows.
- [ ] Step 2: Configure `.config/nextest.toml`:
  - Fail-fast execution on first test failure (`failure-output = "immediate"`).
  - Parallel process isolation.
- [ ] Step 3: Validate the unified `Justfile` exposing standard agent verbs:
  - `just check` (sub-second `cargo check --workspace`)
  - `just test` (fast nextest runner)
  - `just lint` (`cargo clippy --workspace --all-targets -- -D warnings` + `cargo fmt --check`)
  - `just fix` (`cargo clippy --fix --allow-dirty --allow-staged` + `cargo fmt`)
  - `just verify` (combined fast-gate)

## Validation & BDD Scenarios
- **Scenario:** Given a codebase with unit tests, when an agent runs `just test`, then all tests execute concurrently with process isolation and complete in under 1.5 seconds.
- **Validation Steps:**
  1. Run `just check`: assert execution terminates with exit code 0 in < 500ms.
  2. Run `just test`: assert all tests pass with nextest in < 1.5s.
- **Automated Test Command:** `just test`
