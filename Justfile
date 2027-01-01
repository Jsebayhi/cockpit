# Cockpit Task Runner
# Containerized dev & verification (`dev` / `verify`) + host/release ops (`ops`).

image := "cockpit-dev:latest"
ws_hash := `pwd | sha256sum | cut -c1-8`
container := "cockpit-dev-" + ws_hash

default:
    @just --list

# --- Dev Container Lifecycle ---

# Build the standardized Docker dev image and prune replaced untagged cockpit images
dev-build:
    docker build -t {{image}} -f docker/Dockerfile.dev .
    docker image prune -f --filter "label=cockpit.role=dev-factory" >/dev/null 2>&1 || true

# Start the warm, worktree-scoped, resource-capped Docker dev container
dev-up:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker ps --format '{{"{{"}}.Names{{"}}"}}' | grep -qx "{{container}}"; then
        mkdir -p "$(pwd)/.docker-cache/cargo" "$(pwd)/target"
        docker rm -f "{{container}}" >/dev/null 2>&1 || true
        docker run -d \
            --name "{{container}}" \
            --user "$(id -u):$(id -g)" \
            --memory=4096m --memory-swap=4096m \
            --cpus=4.0 \
            --pids-limit=2048 \
            -e HOME=/tmp \
            -e CARGO_HOME=/cargo \
            -e CARGO_TARGET_DIR=/target \
            -e CARGO_BUILD_JOBS=4 \
            -e XDG_CONFIG_HOME=/tmp/xdg/config \
            -e XDG_DATA_HOME=/tmp/xdg/data \
            -e XDG_STATE_HOME=/tmp/xdg/state \
            -e XDG_CACHE_HOME=/tmp/xdg/cache \
            -e XDG_RUNTIME_DIR=/tmp/xdg/run \
            -v "$(pwd):/workspace" \
            -v "$(pwd)/.docker-cache/cargo:/cargo" \
            -v "$(pwd)/target:/target" \
            -w /workspace \
            "{{image}}" >/dev/null
    fi

# Stop and remove this worktree's warm Docker dev container
dev-down:
    docker rm -f "{{container}}" >/dev/null 2>&1 || true

# Open an interactive shell inside this worktree's warm Docker dev container
dev-shell: dev-up
    docker exec -it "{{container}}" bash

# Stop container, prune dangling cockpit images, and remove local target/ and dist/ artifacts
dev-clean: dev-down
    docker image prune -f --filter "label=cockpit.role=dev-factory" >/dev/null 2>&1 || true
    rm -rf target dist

# --- Verification & Quality Gates ---

# Fast compilation check across all crates
check: dev-up
    docker exec "{{container}}" cargo check --workspace --locked

# Run unit & integration tests via cargo nextest
test *args: dev-up
    docker exec "{{container}}" cargo nextest run --workspace {{args}}

# Strict Clippy (-D warnings), rustfmt, shellcheck across all scripts, and frontend SRI/hygiene
lint: dev-up
    docker exec "{{container}}" cargo clippy --workspace --all-targets -- -D warnings
    docker exec "{{container}}" cargo fmt --check
    docker exec "{{container}}" shellcheck -s sh install.sh
    docker exec "{{container}}" bash -c 'shellcheck scripts/*.sh plugins/*/*.sh'
    python3 scripts/check-frontend-hygiene.py

# Supply-chain, license, and duplicate-crate verification via cargo-deny
deny: dev-up
    docker exec "{{container}}" cargo deny check

# Autonomous self-healing (clippy --fix and rustfmt)
fix: dev-up
    docker exec "{{container}}" cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged
    docker exec "{{container}}" cargo fmt

# Fast-gate verification pipeline (check, lint, cargo-deny, nextest)
verify: check lint deny test

# Line coverage gates: >= 95% on cockpit-core/cockpit-ingress, >= 80% per crate and across all production crates
coverage: dev-up
    docker exec "{{container}}" cargo llvm-cov nextest --workspace --no-report
    docker exec "{{container}}" cargo llvm-cov report --ignore-filename-regex 'crates/(cockpit-testing|cockpitd|cockpit-session|cockpit-acp)/' --fail-under-lines 95
    docker exec "{{container}}" cargo llvm-cov report --ignore-filename-regex 'crates/(cockpit-testing|cockpit-core|cockpit-ingress|cockpit-acp|cockpit-session)/|crates/cockpitd/src/main\.rs' --fail-under-lines 80
    docker exec "{{container}}" cargo llvm-cov report --ignore-filename-regex 'crates/(cockpit-testing|cockpit-core|cockpit-ingress|cockpit-session|cockpitd)/' --fail-under-lines 80
    docker exec "{{container}}" cargo llvm-cov report --ignore-filename-regex 'crates/(cockpit-testing|cockpit-core|cockpit-ingress|cockpit-acp|cockpitd)/' --fail-under-lines 80
    docker exec "{{container}}" cargo llvm-cov report --ignore-filename-regex 'crates/cockpit-testing/|crates/cockpitd/src/main\.rs' --fail-under-lines 80

# Full mutation sweep on cockpit-core & cockpit-ingress (isolated per-worker target dirs)
mutants: dev-up
    docker exec -e CARGO_BUILD_JOBS=1 "{{container}}" env -u CARGO_TARGET_DIR cargo mutants -j 4 --package cockpit-core --package cockpit-ingress --test-tool=nextest --no-shuffle

# Fast diff-only mutation check for changes in cockpit-core & cockpit-ingress
mutants-diff base="origin/main": dev-up
    #!/usr/bin/env bash
    set -euo pipefail
    BASE_SHA="$(git merge-base {{base}} HEAD 2>/dev/null || git rev-parse HEAD~1 2>/dev/null || echo "")"
    if [ -z "$BASE_SHA" ]; then
      just mutants
      exit 0
    fi
    DIFF_FILE=".docker-cache/mutants.diff"
    mkdir -p .docker-cache
    git diff "$BASE_SHA" -- crates/cockpit-core crates/cockpit-ingress > "$DIFF_FILE"
    if [ ! -s "$DIFF_FILE" ]; then
      echo "==> No changes in cockpit-core or cockpit-ingress since ${BASE_SHA:0:7} — skipping mutants."
      exit 0
    fi
    echo "==> Running diff-only cargo-mutants against ${BASE_SHA:0:7}..."
    docker exec -e CARGO_BUILD_JOBS=1 "{{container}}" env -u CARGO_TARGET_DIR cargo mutants -j 4 --in-diff "/workspace/${DIFF_FILE}" --package cockpit-core --package cockpit-ingress --test-tool=nextest --no-shuffle

# Hermetic Playwright E2E UI test suite against compiled cockpitd + private tmux
test-ui python="": release
    just _run-throttled "{{python}}" -m pytest -v tests/ui/

# --- Build, Deploy & Release Ops ---

# Build release executable (cockpitd) into ./dist/
release: dev-up
    docker exec "{{container}}" cargo build --release --locked --package cockpitd
    mkdir -p dist
    cp target/release/cockpitd dist/cockpitd

# Read-only pre-deploy risk assessment (live vs HEAD diff, high-risk paths, healthz, sessions, disk)
preflight:
    ./scripts/preflight.sh

# Atomic hot-redeploy via `cockpitd service install` with automatic rollback on healthz failure
deploy:
    ./scripts/deploy.sh

# Trigger transactional GitHub Actions Release pipeline via temporary `vX.Y.Z-release` tag
ship bump="patch":
    ./scripts/ship.sh {{bump}}

# Regenerate up-to-date README screenshots in docs/assets/ using a hermetic demo daemon
screenshots python="": release
    just _run-throttled "{{python}}" scripts/capture-screenshots.py

# Install or uninstall a first-party Cockpit plugin from ./plugins/<name>/
plugin-install name:
    ./plugins/{{name}}/install.sh

plugin-uninstall name:
    ./plugins/{{name}}/uninstall.sh

[private]
_run-throttled python *args:
    #!/usr/bin/env bash
    set -euo pipefail
    PY="{{python}}"
    if [ -z "$PY" ]; then
      if [ -x ".venv/bin/python" ]; then
        PY=".venv/bin/python"
      else
        PY="python3"
      fi
    fi
    if command -v systemd-run >/dev/null 2>&1 && systemd-run --user --scope --quiet -- true 2>/dev/null; then
      systemd-run --user --scope --quiet \
        -p CPUQuota=150% \
        -p MemoryHigh=2G \
        -p MemoryMax=3G \
        -p TasksMax=1024 \
        -- nice -n 10 ionice -c 2 -n 7 "$PY" {{args}}
    else
      nice -n 10 ionice -c 2 -n 7 "$PY" {{args}}
    fi
