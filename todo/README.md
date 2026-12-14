# Mission Master Task List: Phase 0 (Lean Agent-Native Walking Skeleton)

## High-Level Strategy & Goal
Set up **Cockpit vNext** (`repos/cockpit`) to win with AI agents per [docs/NORTH_STAR.md](../docs/NORTH_STAR.md) and Lauren @poteto's Inverse Pyramid of Trust. Keep Phase 0 razor-lean (< 1 day): weaponized Clippy & `#![forbid(unsafe_code)]`, sub-second compile/test loops (`mold` + `cargo nextest`), compile-time `cockpit-core` zero-I/O boundary assertion, and in-memory `MockSessionRuntime` / `ViewportLease` tests — deferring heavy containerized E2E/Asciinema pipelines until the `:8766` canary is serving real sessions.

## Task Status Summary
* **Current Active Task:** Phase 0 Complete — Ready for Phase 1 (Vertical Slice 1 on `:8766`)
* **Total Progress:** [4/4] Tasks Completed

## Task Roadmap
* [x] [Task 01: Cargo Workspace Scaffold & Weaponized Clippy Guardrails](01-agent-native-workspace-and-clippy-guardrails.md)
* [x] [Task 02: High-Speed Linkers, Justfile Verbs & Cargo Nextest](02-sub-second-fast-loop-and-cargo-nextest.md)
* [x] [Task 03: Pure Core Architecture Boundary Assertion Test](03-pure-core-architecture-boundary-assertion.md)
* [x] [Task 04: MockSessionRuntime & ViewportLease Verification Harness](04-headless-xterm-verification-harness.md)

## Notes & Architecture Decisions
* **Head Chef Model:** The human sets direction, taste, and product feedback; agents prove correctness mechanically via automated tests and compiler invariants.
* **Corrections as Code:** Every mistake becomes a strict Rust type, lint rule, or automated regression test.
* **Linter Calibration:** `#![forbid(unsafe_code)]` + Clippy hard-denies `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`, `unimplemented`, `dbg_macro`.
* **Coexistence Invariant:** Canary runs on port `8766` with isolated cookie (`cockpit_canary_session`) alongside legacy Cockpit on `8765`.
