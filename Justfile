# Cockpit vNext - Canonical Command Runner
# Governed by docs/NORTH_STAR.md and docs/standards/agent_native_engineering_standard.md

# Default recipe: display all available recipes
default:
    @just --list

# Fast compilation check across all crates (< 400ms incremental target)
check:
    cargo check --workspace

# Fast process-isolated unit test runner via cargo nextest (< 1.5s target)
test *args:
    cargo nextest run --workspace {{args}}

# Fallback standard cargo test runner (if cargo-nextest is not yet installed)
test-std *args:
    cargo test --workspace {{args}}

# Strict Clippy linting enforcing zero warnings (-D warnings) and code formatting
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo fmt --check

# Autonomous self-healing (automatic clippy fixes and code formatting)
fix:
    cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged
    cargo fmt

# Pure core architecture boundary verification
verify-boundary:
    cargo test --package cockpit-testing --test architecture_boundary_test

# Complete fast-gate verification pipeline (compile check, linter, unit & boundary tests)
verify: check lint test
