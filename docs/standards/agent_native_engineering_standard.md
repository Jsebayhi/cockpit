# The Agent-Native Engineering Standard (Cockpit Architecture)

> **Core Philosophy:** *The primary bottleneck in agentic software engineering is not code generation throughput, but verifiable trust and feedback loops.* (Lauren Tan / @poteto, Andy Grove).  
> **Operational Posture:** The human engineer acts as the **Head Chef** (direction, taste, high-level intent, and production usage feedback). The AI agent acts as the disciplined prep cook executing within a mathematically bounded, self-verifying environment.

---

## 1. The Inverse Pyramid of Trust

```
                      [ Layer 6: Human Taste & Feedback ]
                               (Head Chef Model)
                                       |
                   [ Layer 5: Natural Language Instructions ]
                          (Minimal, High-Signal AGENTS.md)
                                       |
                   [ Layer 4: Multi-Modal Proof Artifacts ]
                     (Asciinema casts, DOM diffs, traces)
                                       |
                 [ Layer 3: Autonomous Verification Harness ]
                    (Headless Xterm.js buffer & CDP checks)
                                       |
                [ Layer 2: Weaponized Static Analysis & Types ]
                   (Clippy deny gates, proptest, Kani proofs)
                                       |
               [ Layer 1: Deterministic Architectural Invariants ]
                  (Algebraic ADTs, Newtypes, Zero-I/O Core)
```

### Rule 1: Corrections as Code
Whenever a human corrects an agent during code review or daily use:
* **NEVER** merely add a conversational apology or a bloated paragraph to prompts or `AGENTS.md`.
* **ALWAYS** translate the correction into a mechanical constraint: a strict Rust type, an exhaustive enum, a custom lint rule, or an automated test assertion that makes repeating the mistake mechanically impossible.

---

## 2. Layer 1 & 2: Static Analysis, Types & Weaponized Linters

### A. Make Illegal States Unrepresentable (Newtypes)
Raw primitive strings and UUIDs are forbidden for domain identifiers:
```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NavigationContextId(pub Uuid);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BrowsingContextId(pub String);
```

### B. The Clippy Weaponized Deny-List
The following lints are configured as hard compile errors (`-D warnings`):
* `clippy::unwrap_used` & `clippy::expect_used` (Forces exhaustive `Result<T, E>` / `Option<T>` bubbling)
* `clippy::panic` & `clippy::todo` & `clippy::unimplemented` (Forbids incomplete stubs in production paths)
* `clippy::indexing_slicing` (Mandates safe `.get()` or pattern matching to eliminate out-of-bounds panics)
* `clippy::dbg_macro` & `clippy::print_stdout` (Mandates structured tracing via `tracing::info!`)

*Note on Arithmetic:* `clippy::arithmetic_side_effects` is kept as a `warn` (not hard deny) to prevent agents from resorting to silent data-clamping (`saturating_*`) workarounds. Buffer math uses explicit checked arithmetic (`checked_add`, `checked_sub`) with domain error bubbling (`BufferError::Overflow`).

### C. Architecture Boundary Assertion Test
An automated compile-time test asserts that `crates/cockpit-core` transitively imports **zero** network (`tokio`, `hyper`, `axum`) and **zero** POSIX PTY crates. The domain core is 100% pure algebraic state.

### D. Sub-Second Feedback Loops (< 1.5 Seconds)
* Development builds use the `mold` (Linux) or `lld` (macOS) high-speed linkers.
* Tests run via `cargo nextest` with process-level isolation and fail-fast execution.
* Target: `just check` executes in under 400ms; `just test` executes in under 1.5s.

---

## 3. Layer 3: Autonomous Verification & E2E Exploration Harness

Agents must prove behavioral correctness with concrete receipts without risking, corrupting, or starving the host workstation.

### A. Strict Host Protection & Sandboxing Invariants
* **Zero Host Shell Execution:** Exploratory tests MUST NOT spawn unconstrained `/bin/bash` or `/bin/sh` processes on the host. Fast local unit tests use `VirtualPtyHarness` (in-memory duplex streams) or `--pty-backend=mock`.
* **Containerized E2E Verification (`just verify-e2e`):** Full browser and PTY exploration executes inside an air-gapped, containerized sandbox.
* **Hard Resource Quotas (Anti-Starvation Mandate):**
  * **Memory Cap:** Hard ceiling of 2048 MB (`--memory=2048m --memory-swap=2048m`). Prevents OOM memory pressure on the host.
  * **CPU Allocation Quota:** Capped at 2.0 cores (`--cpus=2.0` or max 50% host CPU allocation). Guarantees the host remains smooth and responsive for human work.
  * **Process Limit:** Capped at 256 PIDs (`--pids-limit=256`). Eliminates runaway fork bombs and dangling subshells.
* **Filesystem Isolation:** The host repository is mounted strictly Read-Only (`:ro`). The container uses an ephemeral `tmpfs` for temporary workspaces (`:rw,size=512m`).
* **Strict XDG Base Directory Compliance:** Zero proprietary directory variables (`COCKPIT_*_DIR` is strictly forbidden). Sandbox isolation strictly overrides standard XDG variables:
  * `XDG_CONFIG_HOME="/tmp/cockpit-sandbox/config"`
  * `XDG_DATA_HOME="/tmp/cockpit-sandbox/share"`
  * `XDG_STATE_HOME="/tmp/cockpit-sandbox/state"`
  * `XDG_CACHE_HOME="/tmp/cockpit-sandbox/cache"`
  * `XDG_RUNTIME_DIR="/tmp/cockpit-sandbox/run"`

### B. Headless Exploration (Playwright & Chrome DevTools Protocol)
* **Xterm.js Buffer Interrogation:** Rather than relying on accessibility trees (which cannot read `<canvas>` terminal text), the harness interacts with `@xterm/addon-serialize` and directly inspects cell memory (`buffer.active.getLine(y).getCell(x)`) to assert ANSI escape styling, colors, and prompt output.
* **Semantic UI Distillation:** DOM buttons, tabs, and layout splits are interacted with via synthetic CDP input dispatch (`Input.dispatchKeyEvent`, `Input.dispatchMouseEvent`).

### C. In-Memory Virtual PTY Fuzzing (`proptest`)
* State machines (PTY streams, OCC buffer edits, Ingress toggles) are tested using `proptest` across 5,000+ random inputs per run.
* A dedicated fuzzer blasts alternating `Resize` and `Data` chunks through an in-memory `tokio::io::duplex` stream to mathematically prove zero lock contention or UTF-8 slicing corruption.

---

## 4. Layer 4: Multi-Modal Proof Artifacts

Every completed task must produce verifiable receipts stored in `.cockpit/proofs/<task-name>/`:
1. `01_VERIFICATION_REPORT.md`: Quantitative execution metrics and assertion logs.
2. `02_terminal_session.cast`: Replayable Asciinema v2 terminal recording.
3. `03_websocket_trace.jsonl`: Frame-by-frame protocol inspection log.
4. `04_dom_snapshot.json`: UI state layout snapshot.

---

## 5. Deployment Lifecycle: Sandbox -> Canary -> Explore

To safely build and replace the legacy prototype without disruption:

```
[ Stage 1: Sandbox ]
  -> Agent builds Rust crates in isolated subrepo/branch.
  -> Runs nextest, clippy, proptest, and headless verification on ephemeral ports (8767+).

[ Stage 2: Local Canary Sidecar ]
  -> Cockpit vNext runs on port 8766 alongside legacy Cockpit on port 8765.
  -> Distinct Cookie Isolation: Uses `cockpit_canary_session` (never `cockpit_session`), preventing RFC 6265 port collisions.
  -> Shadow telemetry verifies real-world resource footprint (< 20MB RAM, < 0.1% CPU).

[ Stage 3: Autonomous Explore ]
  -> Headless agents dogfood nomadic reconnect and mobile viewport workflows.

[ Stage 4: Production Handover ]
  -> Once all proofs pass, atomic promotion terminates legacy PID and binds Cockpit vNext to port 8765.
```

---

## 6. Nomenclature & Identity

* **Canonical Name:** **Cockpit**
* **Binary Naming:** CLI binary remains `cockpit`; compute daemon binary is `cockpitd`.
* **Cookie Isolation:** Production uses `cockpit_session`; canary development uses `cockpit_canary_session`.
