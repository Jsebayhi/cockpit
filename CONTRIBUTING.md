# Contributing to Cockpit

Cockpit is built with a **Pure Docker Dev Factory** so contributors do not need to install or match a local Rust toolchain.

## Prerequisites

- Linux with `docker`, `just`, and `tmux`
- Python 3 + Playwright (only needed if running the browser UI E2E suite locally)

## Development Workflow

```bash
# 1. Build the standardized dev container (Rust, Clippy, rustfmt, mold, cargo-nextest, cargo-deny)
just dev-build

# 2. Run fast compile, strict lint, supply-chain audit, and Rust tests
just verify

# 3. Run coverage gates (>= 95% on cockpit-core & cockpit-ingress, >= 80% workspace)
just coverage

# 4. Build the release binary and run the full Playwright UI E2E suite
just test-ui
```

## Pull Requests & CI

Every pull request runs GitHub Actions (`.github/workflows/ci.yml`), which blocks merge on:
- `just verify` (compile, Clippy `-D warnings`, `rustfmt --check`, `cargo-deny`, Rust unit & integration tests)
- `just coverage` (`>= 95%` on `cockpit-core` & `cockpit-ingress`, `>= 80%` across all production crates)
- `just test-ui` (Playwright browser E2E suite against the compiled release binary)

## Engineering Standards

- **Zero `unsafe` code:** `#![forbid(unsafe_code)]` across all crates.
- **Strict Clippy (`-D warnings`):** No `unwrap()`, `expect()`, `panic!()`, or unchecked indexing (`[i]`).
- **Clean Architecture:** `crates/cockpit-core` is 100% pure zero-I/O domain logic (enforced by `architecture_boundary_test`).
- **Behavioral Tests:** Every bug fix or feature should include a unit, integration, or Playwright E2E regression test.
- **XDG Compliance:** Never hardcode `$HOME/.cockpit` or proprietary env vars; all state/config/runtime paths honor `$XDG_*`.
