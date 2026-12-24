# Cockpit - Pure Docker Dev Factory Command Runner
# Governed by docs/standards/agent_native_engineering_standard.md

image := "cockpit-dev:latest"
ws_hash := `pwd | sha256sum | cut -c1-8`
container := "cockpit-dev-" + ws_hash

# Default recipe: display all available recipes
default:
    @just --list

# Build the standardized Docker dev/CI/release image and prune replaced untagged cockpit images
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

# Fast compilation check across all crates (< 400ms incremental target)
check: dev-up
    docker exec "{{container}}" cargo check --workspace

# Fast process-isolated unit test runner via cargo nextest (< 1.5s target)
test *args: dev-up
    docker exec "{{container}}" cargo nextest run --workspace {{args}}

# Strict Clippy linting enforcing zero warnings (-D warnings), formatting, and shellcheck
lint: dev-up
    docker exec "{{container}}" cargo clippy --workspace --all-targets -- -D warnings
    docker exec "{{container}}" cargo fmt --check
    docker exec "{{container}}" shellcheck -s sh install.sh
    docker exec "{{container}}" bash -c 'shellcheck scripts/*.sh plugins/*/*.sh'

# Supply-chain, license, and duplicate-crate verification via cargo-deny
deny: dev-up
    docker exec "{{container}}" cargo deny check

# Autonomous self-healing (automatic clippy fixes and code formatting)
fix: dev-up
    docker exec "{{container}}" cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged
    docker exec "{{container}}" cargo fmt

# Pure core architecture boundary verification
verify-boundary: dev-up
    docker exec "{{container}}" cargo nextest run --package cockpit-testing --test architecture_boundary_test

# Complete fast-gate verification pipeline (compile check, linter, cargo-deny, unit & boundary tests)
verify: check lint deny test

# Line coverage gates via cargo-llvm-cov:
# 1. >= 95% on pure domain & ingress crates (cockpit-core, cockpit-ingress)
# 2. >= 80% across ALL production crates (zero excluded production crates; only test helpers & main.rs excluded)
coverage: dev-up
    docker exec "{{container}}" cargo llvm-cov nextest --workspace --ignore-filename-regex 'crates/(cockpit-testing|cockpitd|cockpit-session)/' --fail-under-lines 95
    docker exec "{{container}}" cargo llvm-cov nextest --workspace --ignore-filename-regex 'crates/cockpit-testing/|crates/cockpitd/src/main\.rs' --fail-under-lines 80

# Mutation test quality gate via cargo-mutants (proves zero surviving mutants in pure domain & ingress crates)
mutants: dev-up
    docker exec -e CARGO_TARGET_DIR=/tmp/mutants-target "{{container}}" cargo mutants -j 4 --workspace --package cockpit-core --package cockpit-ingress --test-tool=nextest --no-shuffle -- --package cockpit-testing --test core_and_ingress_exhaustive_test --test viewport_lease_test

# Fast diff-only mutation check for unpushed/working changes in cockpit-core & cockpit-ingress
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
    docker exec -e CARGO_TARGET_DIR=/tmp/mutants-target "{{container}}" cargo mutants -j 4 --in-diff "/workspace/${DIFF_FILE}" --workspace --package cockpit-core --package cockpit-ingress --test-tool=nextest --no-shuffle -- --package cockpit-testing --test core_and_ingress_exhaustive_test --test viewport_lease_test

# Build a stripped single-binary release executable (cockpitd) into ./dist/
release: dev-up
    docker exec "{{container}}" cargo build --release --package cockpitd
    mkdir -p dist
    cp target/release/cockpitd dist/cockpitd

# Stop container, prune dangling cockpit images, and remove local target/ build artifacts
dev-clean: dev-down
    docker image prune -f --filter "label=cockpit.role=dev-factory" >/dev/null 2>&1 || true
    rm -rf target dist

# Atomic hot-redeploy via systemd --user with KillMode=process and automatic healthz rollback
deploy:
    ./scripts/deploy.sh

# Check live cockpitd health, version, and session attention states
status port="7000":
    ./scripts/status.sh {{port}}

# Full shutdown: stop cockpitd (and headless Chrome) plus all cockpit-* tmux sessions
stop-all:
    systemctl --user stop cockpitd.service || true
    for s in $(tmux list-sessions -F '#{session_name}' 2>/dev/null | grep '^cockpit-' || true); do tmux kill-session -t "$s" 2>/dev/null || true; done
    @if [ -S "${XDG_RUNTIME_DIR:-/tmp}/cockpit/tmux.sock" ]; then tmux -S "${XDG_RUNTIME_DIR:-/tmp}/cockpit/tmux.sock" kill-server 2>/dev/null || true; fi

# Trigger a remote GitHub Actions release (bump, tag, full verify, and binary upload)
ship bump="patch":
    ./scripts/ship.sh {{bump}}

# Independently enable/disable/inspect Home LAN HTTPS access (Gateway-MAC pinned + pairing cookie)
lan-enable port="7443":
    ./scripts/lan-toggle.sh enable {{port}}

lan-disable:
    ./scripts/lan-toggle.sh disable

lan-info:
    ./scripts/lan-toggle.sh info

# Install or uninstall a first-party Cockpit plugin from ./plugins/<name>/
plugin-install name:
    ./plugins/{{name}}/install.sh

plugin-uninstall name:
    ./plugins/{{name}}/uninstall.sh

# Install or uninstall a dedicated Linux desktop app launcher (cockpit.desktop)
desktop-install:
    ./scripts/install-desktop-app.sh install

desktop-uninstall:
    ./scripts/install-desktop-app.sh uninstall

# Hermetic Playwright E2E UI test suite against compiled cockpitd + private tmux
test-ui python="": release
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
        -- nice -n 10 ionice -c 2 -n 7 "$PY" -m pytest -v tests/ui/
    else
      nice -n 10 ionice -c 2 -n 7 "$PY" -m pytest -v tests/ui/
    fi

# Regenerate up-to-date README screenshots in docs/assets/ using a hermetic demo daemon
screenshots python="": release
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
        -- nice -n 10 ionice -c 2 -n 7 "$PY" scripts/capture-screenshots.py
    else
      nice -n 10 ionice -c 2 -n 7 "$PY" scripts/capture-screenshots.py
    fi
