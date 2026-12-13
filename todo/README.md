# Mission Master Task List: Phase 0 (Agent-Native Toolchain & Verification Harness)

## High-Level Strategy & Goal
Setup the new standalone **Cockpit vNext** repository to be 100% **Agent-Native** per the Inverse Pyramid of Trust. Configure weaponized static analysis, sub-second compile/test loops (< 1.5s), compile-time architectural boundary tests, and an autonomous verification harness so that AI agents can build and verify features with mathematical reliability and zero human hand-holding.

## Task Status Summary
- **Current Active Task:** `todo/01-agent-native-workspace-and-clippy-guardrails.md`
- **Total Progress:** [0/4] Tasks Completed

## Task Roadmap
- [ ] [Task 01: Cargo Workspace Scaffold & Weaponized Clippy Guardrails](todo/01-agent-native-workspace-and-clippy-guardrails.md)
- [ ] [Task 02: High-Speed Linkers, Justfile Verbs & Cargo Nextest](todo/02-sub-second-fast-loop-and-cargo-nextest.md)
- [ ] [Task 03: Pure Core Architecture Boundary Assertion Test](todo/03-pure-core-architecture-boundary-assertion.md)
- [ ] [Task 04: Headless Xterm Memory & Virtual PTY Exploration Harness](todo/04-headless-xterm-verification-harness.md)

## Notes & Architecture Decisions
- **Head Chef Model:** The human engineer acts as the Head Chef (direction, taste, product feedback). The AI agent must prove correctness through automated proofs without burdening the human with manual testing.
- **Corrections as Code:** Every mistake or review feedback must be translated into a compiler rule, custom lint, or test assertion.
- **Linter Calibration:** Clippy denies `unwrap_used`, `expect_used`, `panic`, and `indexing_slicing`. Arithmetic math uses checked arithmetic (`checked_add`, `checked_sub`) bubbling errors (`BufferError::Overflow`).
- **Coexistence Invariant:** Canary runs on port 8766 with isolated cookies (`cockpit_canary_session`) to prevent RFC 6265 port collisions with legacy Cockpit on 8765.
