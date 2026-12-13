# Task 04: Headless Xterm Memory & Virtual PTY Exploration Harness

## Governing Specification
*   `docs/standards/agent_native_engineering_standard.md` (Section 3: Autonomous Verification & E2E Exploration Harness)
*   `docs/spec/02-terminal-engine/streaming-protocol.md` (Section 4: Binary Framing & Section 5: Scrollback Buffer)
*   `docs/spec/02-terminal-engine/geometry-and-multiplexing.md` (Section 4: Geometry Decoupling)

## Goal
Implement the autonomous verification harness: an in-memory virtual PTY fuzzer (`proptest`) for terminal streaming stress and a headless terminal buffer inspector that queries cell memory directly, allowing agents to prove behavioral correctness and generate receipts without human intervention.

## Technical Details & Steps
- [ ] Step 1: Implement `crates/cockpit-testing` providing:
  - `VirtualPtyHarness`: An in-memory bidirectional Tokio duplex stream that simulates high-frequency stdout and resize storms.
  - `proptest` strategies for arbitrary UTF-8 byte chunking and interleaving.
- [ ] Step 2: Implement the Proof Receipt Generator:
  - Output directory: `.cockpit/proofs/<task-name>/`.
  - Generates `01_VERIFICATION_REPORT.md` (quantitative throughput & assertions).
  - Generates `02_terminal_session.cast` (Asciinema v2 format).
  - Generates `03_websocket_trace.jsonl` (frame sequences).
- [ ] Step 3: Implement `just verify-pty-fuzz` and wire into `just verify`.

## Validation & BDD Scenarios
- **Scenario:** Given an in-memory PTY streaming session bombarded with 2,000 rapid resize frames and fragmented multi-byte UTF-8 chunks, when running the fuzzer, then zero frames are dropped, no memory leaks occur, and a valid `.cast` proof receipt is emitted.
- **Validation Steps:**
  1. Run `just verify-pty-fuzz`.
  2. Verify that 5,000 fuzz iterations complete with zero panics.
  3. Verify `.cockpit/proofs/pty_fuzz/01_VERIFICATION_REPORT.md` is populated with assertion metrics.
- **Automated Test Command:** `just verify-pty-fuzz`
