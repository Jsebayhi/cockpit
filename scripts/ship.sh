#!/usr/bin/env bash
# Trigger the remote GitHub Actions Release workflow (version bump, tag, build, and GitHub Release).
set -euo pipefail

BUMP="${1:-patch}"
case "$BUMP" in
  patch|minor|major) ;;
  *)
    echo "usage: just ship [patch|minor|major]" >&2
    exit 2
    ;;
esac

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [ -n "$(git status --porcelain)" ]; then
  echo "error: working tree is not clean; commit or stash changes before running 'just ship'" >&2
  exit 1
fi

git fetch origin main --quiet || true
if [ -n "$(git rev-list origin/main..HEAD 2>/dev/null || true)" ]; then
  echo "error: you have unpushed commits on main; run 'git push origin main' before 'just ship'" >&2
  exit 1
fi

TOKEN="${GITHUB_TOKEN:-}"
if [ -z "$TOKEN" ]; then
  for env_file in "$REPO_ROOT/../../.env" "${XDG_CONFIG_HOME:-$HOME/.config}/cockpit/github.env"; do
    if [ -f "$env_file" ]; then
      TOKEN="$(grep -E '^GITHUB_TOKEN=' "$env_file" | head -n 1 | cut -d= -f2- | tr -d "\"'\r" || true)"
      [ -n "$TOKEN" ] && break
    fi
  done
fi

if [ -z "$TOKEN" ]; then
  echo "error: GITHUB_TOKEN not found; set GITHUB_TOKEN or trigger Release manually at:" >&2
  echo "  https://github.com/Jsebayhi/cockpit/actions/workflows/release.yml" >&2
  exit 1
fi

echo "==> Triggering GitHub Actions Release workflow (bump=${BUMP})..."
curl -fsS -X POST \
  -H "Accept: application/vnd.github+json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -H "X-GitHub-Api-Version: 2022-11-28" \
  "https://api.github.com/repos/Jsebayhi/cockpit/actions/workflows/release.yml/dispatches" \
  -d "{\"ref\":\"main\",\"inputs\":{\"bump\":\"${BUMP}\"}}"

echo "==> Release workflow dispatched! Watch progress at:"
echo "    https://github.com/Jsebayhi/cockpit/actions/workflows/release.yml"
