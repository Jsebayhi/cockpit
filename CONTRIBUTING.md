# Contributing to Cockpit

Cockpit is built with a **Pure Docker Dev Factory** so contributors do not need to install or match a local Rust toolchain.

## Prerequisites

- Linux with `docker`, `just`, `python3` (for `scripts/check-frontend-hygiene.py` in `just lint`), and `tmux >= 3.2`
- Playwright venv (only needed if running the browser UI E2E suite locally):
  ```bash
  python3 -m venv .venv
  .venv/bin/pip install pytest playwright
  .venv/bin/playwright install chromium
  ```

## Workspace Layout

- `crates/cockpit-core`: Pure zero-I/O domain model (`CockpitState`, `Workspace`, `NavigationContext`, `BrowsingContext`, `ViewportLease`)
- `crates/cockpit-ingress`: Network boundary & bind-mode policy (`LoopbackOnly`, `HomeLanTls`, `PrivateLanIp`, `MacAddress`)
- `crates/cockpit-session`: `tmux` runtime adapter & atomic state persistence
- `crates/cockpitd`: HTTP/WebSocket daemon, CLI (`src/cli.rs`), CDP browser bridge, and embedded frontend (`static/`)
- `crates/cockpit-testing`: Cross-crate/daemon integration tests, `architecture_boundary_test`, and `docker_hygiene_test`

## Development Workflow

```bash
# 1. Build the dev container (Rust 1.90, Clippy, rustfmt, mold, nextest, deny, llvm-cov, mutants, shellcheck)
just dev-build

# 2. Run fast compile, Clippy (-D warnings), fmt, shellcheck, frontend SRI check, cargo-deny, and Rust tests
just verify

# 3. Run dual coverage gates (>= 95% on cockpit-core & cockpit-ingress, >= 80% workspace)
just coverage

# 4. Run diff-only mutation check on cockpit-core & cockpit-ingress (or `just mutants` for full sweep)
just mutants-diff

# 5. Build the release binary and run the full Playwright UI E2E suite
just test-ui
```

## Continuous Integration & Releases

- **CI (`.github/workflows/ci.yml` -> `_verify.yml`):** Every push/PR to `main` runs `shellcheck`, `check-frontend-hygiene.py`, `cargo check/clippy/fmt/deny`, `cargo-llvm-cov` (95%/80% gates), diff-only `cargo-mutants`, and Playwright `ui-e2e`.
- **Releases (`just ship [patch|minor|major]` -> `release.yml`):** Pushes a temporary `vX.Y.Z-release` trigger tag (and auto-refreshes `docs/assets/` screenshots when `crates/cockpitd/static/` changed). CI runs full verification (including the full mutant sweep) and builds a static `x86_64-unknown-linux-musl` binary stamped with `vX.Y.Z`. Only on full success does CI create the stable `vX.Y.Z` tag, generate `git-cliff` notes, attest provenance, and publish the GitHub Release; `vX.Y.Z-release` is always deleted afterward.
- **Local dogfooding:** Run `just deploy` to atomically upgrade `~/.local/bin/cockpitd` via `cockpitd service install` without interrupting running `tmux` sessions.

## Engineering Standards

- **Zero `unsafe` code:** `#![forbid(unsafe_code)]` across all crates.
- **Strict Clippy (`-D warnings`):** No `unwrap()`, `expect()`, `panic!()`, or unchecked indexing (`[i]`).
- **Clean Architecture:** `crates/cockpit-core` is 100% pure zero-I/O domain logic (enforced by `architecture_boundary_test`).
- **Behavioral Tests:** Every bug fix or feature should include a unit, integration, or Playwright E2E regression test.
- **XDG Compliance:** Never hardcode `$HOME/.cockpit` or proprietary env vars; all state/config/runtime paths honor `$XDG_*`.
