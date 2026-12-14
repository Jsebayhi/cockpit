# Task 04: MockSessionRuntime & ViewportLease Verification Harness

## Governing Specification
* `docs/NORTH_STAR.md`
* `docs/standards/agent_native_engineering_standard.md` (Section 3: Autonomous Verification)
* `AGENTS.md` (Section 4: Behavioral Verification & Host Safety)

## Goal
Implement the lean Phase 0 autonomous verification harness in `crates/cockpit-testing`: an in-memory `MockSessionRuntime` (zero host shells) and unit/property tests proving `ViewportLease` single-writer exclusivity and pure `NavigationContext` state transitions. Defer heavy containerized Playwright/Asciinema pipelines until the `:8766` canary serves real sessions.

## Technical Details & Steps
* [ ] Step 1: Implement `MockSessionRuntime` in `crates/cockpit-testing` (in-memory session registry & resize/output recording — zero host `/bin/sh` or `tmux` spawning).
* [ ] Step 2: Implement deterministic & randomized tests proving:
  * At most one client holds the `ViewportLease` at any time.
  * Non-holder resize requests are rejected cleanly without mutating active geometry.
  * Disconnecting the lease holder releases the lease cleanly.
  * Switching `SessionId` restores its bound `NavigationContextId` without losing open tabs.
* [ ] Step 3: Verify `just verify` runs check + lint + boundary + harness tests cleanly.

## Validation & BDD Scenarios
* **Scenario:** Given a desktop client holding the `ViewportLease` and a mobile client connecting passively, when the mobile client sends a resize without claiming the lease, then the resize is rejected and desktop geometry remains untouched.
* **Automated Test Command:** `just verify`
