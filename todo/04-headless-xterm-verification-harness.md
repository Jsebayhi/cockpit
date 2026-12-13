# Task 04: Headless Xterm Memory & Virtual PTY Exploration Harness

## Governing Specification
*   `docs/standards/agent_native_engineering_standard.md` (Section 3: Autonomous Verification & E2E Exploration Harness)
*   `docs/spec/02-terminal-engine/streaming-protocol.md` (Section 4: Binary Framing & Section 5: Scrollback Buffer)
*   `docs/spec/02-terminal-engine/geometry-and-multiplexing.md` (Section 4: Geometry Decoupling)
*   `AGENTS.md` (Section 5: Host Safety & Sandbox Resource Caps)

## Goal
Implement the autonomous verification harness: an in-memory virtual PTY fuzzer (`proptest`) for terminal streaming stress, a headless terminal buffer inspector querying cell memory directly, and an air-gapped, resource-capped container sandbox (`just verify-e2e`) that guarantees agents prove behavioral correctness without risking or starving the host workstation.

## Technical Details & Steps
- [ ] Step 1: Implement `crates/cockpit-testing` providing:
  - `VirtualPtyHarness`: An in-memory bidirectional Tokio duplex stream simulating high-frequency stdout and resize storms (zero real PTY allocation on host).
  - `proptest` strategies for arbitrary UTF-8 byte chunking and interleaving.
- [ ] Step 2: Implement the Proof Receipt Generator:
  - Output directory: `.cockpit/proofs/<task-name>/`.
  - Generates `01_VERIFICATION_REPORT.md` (quantitative throughput & assertions).
  - Generates `02_terminal_session.cast` (Asciinema v2 format).
  - Generates `03_websocket_trace.jsonl` (frame sequences).
- [ ] Step 3: Implement `just verify-pty-fuzz` and wire into `just verify`.
- [ ] Step 4: Implement the Containerized Exploration Runner (`just verify-e2e`):
  - Hard resource caps: `--memory=2048m --memory-swap=2048m --cpus=2.0 --pids-limit=256`.
  - Strict host protection: Host repository mounted `:ro`, temporary workspace mounted on `tmpfs` (`:rw,size=512m`).
  - Pure XDG compliance: Standard `$XDG_*` variable redirection (`$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_STATE_HOME`, `$XDG_RUNTIME_DIR`).
  - Headless Chromium runner with direct Xterm.js cell buffer inspection.

## Validation & BDD Scenarios
- **Scenario:** Given an in-memory PTY streaming session bombarded with 2,000 rapid resize frames and fragmented multi-byte UTF-8 chunks, when running the fuzzer, then zero frames are dropped, no memory leaks occur, and a valid `.cast` proof receipt is emitted.
- **Validation Steps:**
  1. Run `just verify-pty-fuzz`.
  2. Verify that 5,000 fuzz iterations complete with zero panics.
  3. Verify `.cockpit/proofs/pty_fuzz/01_VERIFICATION_REPORT.md` is populated with assertion metrics.
  4. Assert container sandbox execution enforces the 2GB memory ceiling and 2.0 CPU cap.
- **Automated Test Command:** `just verify-pty-fuzz`
