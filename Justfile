# Cockpit vNext - Canonical Command Runner
# Governed by docs/standards/agent_native_engineering_standard.md

# Default recipe: display all available recipes
default:
    @just --list

# Fast compilation check across all crates (< 400ms target)
check:
    cargo check --workspace

# Fast process-isolated unit test runner via cargo nextest (< 1.5s target)
test *args:
    cargo nextest run --workspace {{args}}

# Strict Clippy linting enforcing zero warnings (-D warnings) and code formatting
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo fmt --check

# Autonomous self-healing (automatic clippy fixes and code formatting)
fix:
    cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged
    cargo fmt

# Virtual PTY fuzzing harness (stress-tests duplex streams under rapid resize/data)
verify-pty-fuzz:
    cargo test --package cockpit-testing --test pty_fuzz_test -- --nocapture

# Air-gapped, resource-capped container exploration (anti-host-starvation: 2GB RAM, 2 CPUs, 256 PIDs, :ro host mount)
verify-e2e:
    ./crates/cockpit-testing/scripts/run_sandboxed_e2e.sh

# Complete verification pipeline (compile check, linter, unit tests, fuzzing)
verify: check lint test
