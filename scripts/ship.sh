#!/usr/bin/env bash
# Cut a versioned Cockpit release (default: minor bump), tag, push, and hot-redeploy.
set -euo pipefail

BUMP="${1:-minor}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [ -n "$(git status --porcelain)" ]; then
  echo "error: working tree is not clean; commit or stash changes before running 'just ship'" >&2
  exit 1
fi

CURRENT="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"/\1/p}' Cargo.toml | head -n 1)"
if [ -z "$CURRENT" ]; then
  echo "error: could not parse [workspace.package] version from Cargo.toml" >&2
  exit 1
fi

IFS='.' read -r MAJOR MINOR PATCH <<< "$CURRENT"
case "$BUMP" in
  major)
    MAJOR=$((MAJOR + 1))
    MINOR=0
    PATCH=0
    ;;
  minor)
    MINOR=$((MINOR + 1))
    PATCH=0
    ;;
  patch)
    PATCH=$((PATCH + 1))
    ;;
  *)
    echo "usage: just ship [minor|patch|major]" >&2
    exit 2
    ;;
esac

NEXT="${MAJOR}.${MINOR}.${PATCH}"
TAG="v${NEXT}"

echo "==> Bumping Cockpit version: ${CURRENT} -> ${NEXT} (${BUMP})"
sed -i "0,/^version = \"${CURRENT}\"/s//version = \"${NEXT}\"/" Cargo.toml

echo "==> Updating Cargo.lock and running full release gates (verify + coverage + UI E2E)..."
just verify
just coverage
just test-ui
just screenshots

git add Cargo.toml Cargo.lock docs/assets/
git commit -m "release: ${TAG}"
git tag -a "${TAG}" -m "Cockpit ${TAG}"

echo "==> Pushing main and tag ${TAG} to origin..."
git push origin main
git push origin "${TAG}"

echo "==> Hot-redeploying ${TAG}..."
just deploy
echo "==> Shipped Cockpit ${TAG}!"
