# AGENTS.md: Operational Contract for Cockpit

Welcome to **Cockpit**. This repository is an **Agent-Native Codebase** governed by the Inverse Pyramid of Trust ([docs/standards/agent_native_engineering_standard.md](docs/standards/agent_native_engineering_standard.md)) and the plugin contract ([docs/plugins/plugin-contract.md](docs/plugins/plugin-contract.md)).

---

## 0. Operating Discipline (Non-Negotiable)

* **Corrections as Code (Zero Chat-Only Promises):** NEVER respond to a user correction or operational rule with a conversational promise alone. ALWAYS encode it into a mechanical check (test, Clippy/deny gate, script assertion) and/or `AGENTS.md`.
* **No Code Comments (Poteto Rule):** NEVER write explanatory inline comments, TODO excuses, or lint-suppression comments (`#[allow(...)]`, `eslint-disable`). Refactor unclear code into self-documenting names/types or encode invariants in tests; allow a comment ONLY for an unavoidable external/OS/RFC quirk that cannot be expressed in code or tests.
* **Mandatory UI E2E Verification:** NEVER declare a UI change done without running the automated Playwright UI E2E suite (`just test-ui`). Every UI bug fix or UX feature MUST add a regression test under `tests/ui/`.
* **Mandatory Pre-Ship Adversarial Review:** Before running `just ship` on any non-trivial feature or multi-file change, dispatch a two-agent adversarial review team (Security/Systems + Frontend/UX Reliability) against the diff and loop fixes until **zero CRITICAL and zero HIGH** findings remain.
* **Transactional Releases (`just ship`):** When explicitly releasing, use `just ship [patch|minor|major]` (defaults to `patch`), which auto-refreshes `docs/assets/` screenshots if `static/` changed and pushes a temporary `vX.Y.Z-release` trigger tag to GitHub Actions (`.github/workflows/release.yml`). CI runs full verification + static `x86_64-unknown-linux-musl` build, creates `vX.Y.Z` and the GitHub Release only on full success, and always cleans up the trigger tag.

---

## 1. Core Operating Commands

All containerized dev/verification tasks execute via `just` (configured in `Justfile`):
* `just check` — Fast compile check across all crates (`--locked`).
* `just test` — Fast process-isolated unit & integration test runner via `cargo nextest`.
* `just lint` — Strict Clippy (`-D warnings`), `cargo fmt --check`, `shellcheck` across all scripts, and `scripts/check-frontend-hygiene.py`.
* `just fix` — Autonomous self-healing (`cargo clippy --fix` + `cargo fmt`).
* `just deny` — Supply-chain license, advisory, and duplicate-crate check (`cargo-deny`).
* `just coverage` — Dual line coverage gates (`cargo-llvm-cov`): enforces `>= 95%` on pure `cockpit-core` & `cockpit-ingress` AND `>= 80%` across ALL production crates (`cockpit-core`, `cockpit-ingress`, `cockpit-session`, `cockpitd`).
* `just mutants` / `just mutants-diff` — Mutation test quality gate (`cargo-mutants`, enforces zero surviving mutants on `cockpit-core` & `cockpit-ingress`).
* `just test-ui` — Hermetic Playwright E2E UI test suite against compiled `cockpitd` + private `tmux` (also enforced as a blocking `ui-e2e` job in `.github/workflows/ci.yml`).
* `just verify` — Fast-gate verification pipeline: `check`, `lint`, `deny`, `test` (including `cockpit-core` boundary, in-process Axum router integration tests, & Docker hygiene assertions).
* `just deploy` — Local atomic hot-redeploy (`just verify` -> `just release` -> `cockpitd service install`) with healthz rollback.
* `just screenshots` — Regenerate `docs/assets/` README screenshots via a hermetic demo daemon.
* `just ship [patch|minor|major]` — Transactional remote release trigger (`vX.Y.Z-release` -> `release.yml`).

---

## 2. Architectural Invariants (Non-Negotiable)

* **Zero-I/O Domain Core:** `crates/cockpit-core` must remain 100% pure algebraic state. Never import network (`tokio`, `hyper`, `axum`), filesystem watchers, or OS PTY/process crates into `cockpit-core` (enforced by `architecture_boundary_test`).
* **Make Illegal States Unrepresentable:** Primitive obsession is forbidden. Use strongly-typed Newtypes (`SessionId`, `NavigationContextId`, `WorkspaceId`, `PluginId`, `PrivateLanIp`, `MacAddress`, `UnprivilegedPort`).
* **Orthogonal Runtime Planes:**
  * `SessionId`: Restart-proof compute lifecycle hosted in Cockpit's private `tmux` server (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`) with a single-writer `ViewportLease`. Zero UI awareness.
  * `NavigationContextId`: Session-bound or global workspace UI layout (open file tabs, active tab, expanded directories).
* **Stateless Filesystem-Authoritative Files:** Never hold mutable file buffers in daemon RAM. Use `blake3` `ETag` + `If-Match` (`428`/`409`) + same-directory atomic temp-file `rename(2)` + SSE change notifications.
* **Security Floors (Zero Exceptions):**
  * **Default-Deny Networking & Zero In-App VPN:** Loopback (`127.0.0.1:7000`) by default; opt-in Home LAN via self-signed HTTPS pinned to the router's gateway MAC + `__Host-cockpit_lan` cookie; opt-in remote access via `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock` and external `systemd --user` plugins (e.g., `plugins/tailscale/`) with strict `Tailscale-User-Login` verification.
  * **Sandboxed Previews & Raw Media:** Markdown previews run in `<iframe sandbox="allow-same-origin">` (zero `allow-scripts`) with strict CSP locking `img-src` to the active workspace's `/file/raw` endpoint + `data:`. Raw media endpoints enforce an explicit MIME allowlist, `X-Content-Type-Options: nosniff`, `Cross-Origin-Resource-Policy: same-origin`, and single-fd size caps.

---

## 3. Strict Compiler & Linter Deny-Rules (Fail-Fast)

* `#![forbid(unsafe_code)]` across workspace crates.
* `clippy::unwrap_used` & `clippy::expect_used` are hard compile errors. Bubble errors via `Result<T, E>`.
* `clippy::indexing_slicing` is a hard compile error. Use `.get()` or pattern matching.
* `clippy::panic`, `clippy::todo`, `clippy::unimplemented`, `clippy::dbg_macro`, and `clippy::print_stdout` are forbidden in production paths.
* `clippy::arithmetic_side_effects` is enabled as a warning; prefer checked arithmetic on indices and buffer sizes.

---

## 4. Behavioral Verification, Docker Hygiene & Host Safety (Mandatory)

* **Zero Host Shell Execution in Unit Tests:** Never spawn unconstrained `/bin/bash`, `/bin/sh`, or live `tmux` processes in unit tests. Inject `MockSessionRuntime`.
* **Zero Docker Disk Leaks (Mechanically Enforced):**
  * Every ephemeral `docker run` MUST include `--rm` so containers self-destruct on exit (verified by `docker_hygiene_test`).
  * Daily commands (`check`, `lint`, `deny`, `test`, `verify`, `release`) MUST reuse the single warm `cockpit-dev-<hash>` container via `docker exec` (0 new images/containers per run).
  * Every Cockpit image MUST carry `LABEL cockpit.role="..."` and prune its own replaced dangling images on rebuild. Never create Docker named volumes in `/var/lib/docker`; use workspace-local gitignored bind mounts.
* **Pure XDG Compliance:** Zero proprietary directory variables (`COCKPIT_*_DIR` is strictly forbidden). All state and test isolation overrides standard `$XDG_*` variables (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`).
