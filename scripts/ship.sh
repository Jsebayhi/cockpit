#!/usr/bin/env bash
# Cut and push a semver release tag (`vX.Y.Z`) to trigger the GitHub Actions Release pipeline.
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

BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [ "$BRANCH" != "main" ]; then
  echo "error: 'just ship' must be run from 'main' (current branch: ${BRANCH})" >&2
  exit 1
fi

git fetch origin main --tags --quiet

LOCAL_SHA="$(git rev-parse HEAD)"
REMOTE_SHA="$(git rev-parse origin/main)"
if [ "$LOCAL_SHA" != "$REMOTE_SHA" ]; then
  echo "error: local main (${LOCAL_SHA:0:7}) does not match origin/main (${REMOTE_SHA:0:7}); push or pull first" >&2
  exit 1
fi

LATEST_TAG="$(git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | head -n 1)"
if [ -n "$LATEST_TAG" ] && ! git diff --quiet "$LATEST_TAG"..HEAD -- crates/cockpitd/static/; then
  echo "note: frontend static assets changed since ${LATEST_TAG}; consider running 'just screenshots' if UI changed."
fi

BASE_VER="${LATEST_TAG#v}"
if [ -z "$BASE_VER" ]; then
  BASE_VER="0.0.0"
fi
IFS='.' read -r MAJOR MINOR PATCH <<< "$BASE_VER"
case "$BUMP" in
  major) MAJOR=$((MAJOR + 1)); MINOR=0; PATCH=0 ;;
  minor) MINOR=$((MINOR + 1)); PATCH=0 ;;
  patch) PATCH=$((PATCH + 1)) ;;
esac
NEXT_TAG="v${MAJOR}.${MINOR}.${PATCH}"

echo "==> Creating and pushing release tag ${NEXT_TAG} (from ${LATEST_TAG:-initial})..."
git tag -a "$NEXT_TAG" -m "Cockpit ${NEXT_TAG}"
git push origin "$NEXT_TAG"

echo "==> Tag ${NEXT_TAG} pushed! Watch the Release pipeline at:"
echo "    https://github.com/Jsebayhi/cockpit/actions/workflows/release.yml"
