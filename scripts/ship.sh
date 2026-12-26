#!/usr/bin/env bash
# Push a temporary `vX.Y.Z-release` trigger tag to run the transactional GitHub Actions Release pipeline.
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

LATEST_TAG="$(git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | head -n 1 || true)"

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
TRIGGER_TAG="${NEXT_TAG}-release"

if [ "${COCKPIT_SKIP_SCREENSHOTS:-0}" != "1" ] && [ -n "$LATEST_TAG" ] && ! git diff --quiet "$LATEST_TAG"..HEAD -- crates/cockpitd/static/; then
  LAST_UI_TS="$(git log -1 --format=%ct -- crates/cockpitd/static/ || echo 0)"
  LAST_SHOT_TS="$(git log -1 --format=%ct -- docs/assets/ || echo 0)"
  if [ "${LAST_UI_TS:-0}" -gt "${LAST_SHOT_TS:-0}" ]; then
    echo "==> Frontend assets changed since last screenshot refresh; running 'just screenshots'..."
    just screenshots
    if [ -n "$(git status --porcelain docs/assets/)" ]; then
      git add docs/assets/
      git commit -m "docs(screenshots): refresh README screenshots for ${NEXT_TAG}"
      git push origin main
    fi
  fi
fi

echo "==> Pushing transactional release trigger ${TRIGGER_TAG} (target stable tag: ${NEXT_TAG}, from ${LATEST_TAG:-initial})..."
git tag -d "$TRIGGER_TAG" >/dev/null 2>&1 || true
git tag -a "$TRIGGER_TAG" -m "Trigger release ${NEXT_TAG}"
git push origin "$TRIGGER_TAG"
git tag -d "$TRIGGER_TAG" >/dev/null

echo "==> Trigger ${TRIGGER_TAG} pushed! On full verification + build success, CI will create ${NEXT_TAG} and auto-clean ${TRIGGER_TAG}."
echo "    Watch progress at: https://github.com/Jsebayhi/cockpit/actions/workflows/release.yml"
