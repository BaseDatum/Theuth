#!/usr/bin/env bash
# Annotated git tag v<ver> for a release, pushed to ${THEUTH_RELEASE_REMOTE:-bd} (39 §5.1).
# Last step of `just release`, after release-s3.sh has published latest.json.
#
# Refuses when the tag exists, the tree is dirty, or the target remote does not
# exist: the tag must name the commit the artifacts were built from.
#
# Env:
#   THEUTH_RELEASE_REMOTE      git remote to push to (default: bd)
#   THEUTH_RELEASE_NO_PUSH=1   create the tag locally, skip `git push`
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=load-signing-env.sh
source "$ROOT/scripts/load-signing-env.sh"
cd "$ROOT"

command -v cargo >/dev/null 2>&1 || { echo "error: cargo not on PATH (export PATH=\"\$(just toolchain):\$PATH\")" >&2; exit 1; }
command -v jq >/dev/null 2>&1 || { echo "error: jq required" >&2; exit 1; }

VERSION="$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[] | select(.name=="theuth") | .version')"
TAG="v${VERSION}"
REMOTE="${THEUTH_RELEASE_REMOTE:-bd}"

if [[ -n "$(git status --porcelain)" ]]; then
  echo "error: working tree is dirty; commit or stash before tagging $TAG" >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
  echo "error: tag $TAG already exists (bump [workspace.package] version)" >&2
  exit 1
fi
if [[ "${THEUTH_RELEASE_NO_PUSH:-0}" != "1" ]] && ! git remote get-url "$REMOTE" >/dev/null 2>&1; then
  remotes="$(git remote | tr '\n' ' ')"
  remotes="${remotes% }"
  echo "error: git remote '$REMOTE' does not exist (set THEUTH_RELEASE_REMOTE; available remotes: ${remotes:-none})" >&2
  exit 1
fi

echo "==> git tag -a $TAG"
git tag -a "$TAG" -m "theuth $VERSION"

if [[ "${THEUTH_RELEASE_NO_PUSH:-0}" == "1" ]]; then
  echo "    THEUTH_RELEASE_NO_PUSH=1: not pushed"
else
  echo "==> git push $REMOTE $TAG"
  git push "$REMOTE" "refs/tags/$TAG"
fi

echo "done: $TAG"
