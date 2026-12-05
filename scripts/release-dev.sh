#!/usr/bin/env bash
# Build, sign, and publish a one-platform "dev" channel update to S3 (39 §7, §11).
#
# Builds happen in a dedicated, persistent, reused git worktree
# (${THEUTH_DEV_BUILD_DIR:-<parent-of-repo>/theuth-devbuild}, e.g.
# ~/Develop/skymoore/theuth-devbuild) checked out at HEAD so the caller's checkout
# is never modified and concurrent builds/commits there are undisturbed.
#
# Usage:
#   ./scripts/release-dev.sh [cli|app|auto] [--dry-run] [--include-dirty] [--no-notarize] [--plan]
#   just release-dev [what] [args...]
#
# Targets:
#   cli    t CLI tarball for this host's os/arch (default on Linux; not notarized)
#   app    macOS only: desktop .app.tar.gz + CLI tarball (Developer ID signed and
#          notarized by default when THEUTH_SIGN_IDENTITY is set; ad-hoc / skipped
#          with warning if unset; pass --no-notarize to skip notarization)
#   auto   app on macOS, cli elsewhere (default)
#
# Options:
#   --dry-run        Build/sign/render manifest in the dev worktree, skip S3 writes
#                    (or THEUTH_DEV_DRY_RUN=1)
#   --include-dirty  Apply uncommitted tracked changes from this checkout onto HEAD
#                    in the dev worktree (or THEUTH_DEV_INCLUDE_DIRTY=1)
#   --no-notarize    Skip macOS notarization + spctl Gatekeeper gate for `app` builds
#                    (or THEUTH_DEV_NOTARIZE=0)
#   --plan           Print resolved worktree, commit, target dir, version, and build
#                    plan, then exit before any git mutation or build
#
# Env (repo-root .env.signing is loaded via scripts/load-signing-env.sh, never copied):
#   THEUTH_DEV_BUILD_DIR        persistent build worktree (default: $(dirname "$ROOT")/theuth-devbuild)
#   THEUTH_DEV_INCLUDE_DIRTY=1  same as --include-dirty
#   THEUTH_DEV_NOTARIZE=0       same as --no-notarize (default: 1 for `app`)
#   THEUTH_DEV_VERSION          reuse an existing dev version (merges this host's
#                               platform keys into live latest-dev.json if versions match);
#                               otherwise <maj>.<min>.<patch+1>-dev.<YYYYMMDDHHMM> (UTC)
#   THEUTH_DEV_DRY_RUN=1        same as --dry-run
#   CARGO_TARGET_DIR            override build target dir (default: $THEUTH_DEV_BUILD_DIR/target)
#   THEUTH_SIGN_IDENTITY        macOS codesign identity (default: ad-hoc "-"; required for notarization)
#   THEUTH_NOTARY_*             notarytool credentials (see scripts/notarize-macos.sh and .env.signing.example)
#   THEUTH_UPDATE_KEY           minisign private key: path (~/.tauri/theuth.key) or base64
#   THEUTH_UPDATE_KEY_PASSWORD  its password (empty for --ci keys)
#   PQSIG_RELEASE_SEED          optional: base64url-nopad 32-byte ML-DSA-65 seed (cargo run -p pqsig --example release_keygen);
#                               when set, writes signature_pq alongside signature in latest-dev.json (241 §3.4)
#   AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY
#   THEUTH_S3_ENDPOINT          API endpoint (default: https://s3.rwx.dev)
#   THEUTH_S3_BUCKET            bucket (default: theuth)
#   THEUTH_S3_PREFIX            key prefix (default: releases)
#   THEUTH_S3_PUBLIC_BASE_URL   public base (default: ${ENDPOINT}/${BUCKET}/${PREFIX})
#
# Never writes latest.json or latest-prerelease.json; never touches the Homebrew tap,
# GitHub Releases, or Wasabi. Never modifies the source checkout ($ROOT).
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
CALLER_PWD="$PWD"

usage() {
  cat <<'EOF'
Usage: release-dev.sh [cli|app|auto] [--dry-run] [--include-dirty] [--no-notarize] [--plan]

Builds in a persistent detached worktree (default: ../theuth-devbuild beside the
repo) from HEAD so the source checkout is never modified. First build is cold
(~15 min); later builds reuse the worktree's target/ incrementally.

Targets:
  cli    Build and publish the CLI tarball for this host's OS/arch (default on Linux)
  app    Build and publish macOS .app.tar.gz + CLI tarball (macOS only; notarized by default, ~5-10 min)
  auto   app on macOS, cli elsewhere (default)

Options:
  --dry-run        Run everything except S3 writes; print uploads and manifest (or THEUTH_DEV_DRY_RUN=1)
  --include-dirty  Apply uncommitted tracked changes from this checkout in the dev worktree (or THEUTH_DEV_INCLUDE_DIRTY=1)
  --no-notarize    Skip macOS notarization and Gatekeeper check for `app` builds (or THEUTH_DEV_NOTARIZE=0)
  --plan           Print resolved worktree, commit, target dir, version, and payloads, then exit without mutating git or building
  -h, --help       Show this help

Env:
  THEUTH_DEV_BUILD_DIR        Override persistent worktree path (default: <parent>/theuth-devbuild)
  THEUTH_DEV_INCLUDE_DIRTY=1  Same as --include-dirty
  THEUTH_DEV_NOTARIZE=0       Same as --no-notarize (default: 1 for `app`)
  THEUTH_DEV_VERSION          Reuse an existing dev version and merge into live latest-dev.json
  CARGO_TARGET_DIR            Override Cargo target dir (default: <dev-build-dir>/target)
EOF
}

WHAT=""
DRY_RUN="${THEUTH_DEV_DRY_RUN:-0}"
INCLUDE_DIRTY="${THEUTH_DEV_INCLUDE_DIRTY:-0}"
NO_NOTARIZE_FLAG=0
PLAN=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    cli | app | auto)
      [[ -z "$WHAT" ]] || { echo "error: unexpected extra target '$1' (already '$WHAT')" >&2; exit 1; }
      WHAT="$1"
      ;;
    --dry-run)
      DRY_RUN=1
      ;;
    --include-dirty)
      INCLUDE_DIRTY=1
      ;;
    --no-notarize)
      NO_NOTARIZE_FLAG=1
      ;;
    --plan)
      PLAN=1
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument '$1'" >&2
      usage >&2
      exit 1
      ;;
  esac
  shift
done
WHAT="${WHAT:-auto}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Load secrets from $ROOT/.env.signing into env (exported); never copy .env.signing to $DEV_DIR.
# shellcheck source=load-signing-env.sh
source "$ROOT/scripts/load-signing-env.sh"
# shellcheck source=lib/common.sh
source "$ROOT/scripts/lib/common.sh"
# shellcheck source=lib/s3-env.sh
source "$ROOT/scripts/lib/s3-env.sh"

RAW_OS="$(uname -s)"
case "$RAW_OS" in
  Darwin) OS_NAME="macos" ;;
  Linux)  OS_NAME="linux" ;;
  *) echo "error: unsupported OS '$RAW_OS' (expected Darwin or Linux)" >&2; exit 1 ;;
esac

ARCH="$(uname -m | sed 's/^arm64$/aarch64/')"
case "$ARCH" in
  aarch64 | x86_64) ;;
  *) echo "error: unsupported arch '$ARCH' (expected aarch64 or x86_64)" >&2; exit 1 ;;
esac

KEY="${OS_NAME}-${ARCH}"

if [[ "$WHAT" == "auto" ]]; then
  if [[ "$OS_NAME" == "macos" ]]; then WHAT="app"; else WHAT="cli"; fi
fi
if [[ "$WHAT" == "app" && "$OS_NAME" != "macos" ]]; then
  echo "error: 'app' target is macOS only (this host is $KEY; use 'cli')" >&2
  exit 1
fi

if [[ "$NO_NOTARIZE_FLAG" == "1" ]]; then
  NOTARIZE=0
else
  NOTARIZE="${THEUTH_DEV_NOTARIZE:-1}"
fi
case "$NOTARIZE" in
  0 | 1) ;;
  *) echo "error: THEUTH_DEV_NOTARIZE must be 0 or 1 (got '$NOTARIZE')" >&2; exit 1 ;;
esac

DO_NOTARIZE=0
NOTARIZE_SKIP_KIND=""
NOTARIZE_REASON=""
NOTARIZE_PLAN=""
if [[ "$WHAT" != "app" ]]; then
  NOTARIZE_SKIP_KIND="cli"
  NOTARIZE_REASON="cli target; not notarized"
  NOTARIZE_PLAN="no ($NOTARIZE_REASON)"
elif [[ "$NOTARIZE" == "0" ]]; then
  NOTARIZE_SKIP_KIND="disabled"
  if [[ "$NO_NOTARIZE_FLAG" == "1" ]]; then
    NOTARIZE_REASON="--no-notarize"
  else
    NOTARIZE_REASON="THEUTH_DEV_NOTARIZE=0"
  fi
  NOTARIZE_PLAN="no ($NOTARIZE_REASON)"
elif [[ -z "${THEUTH_SIGN_IDENTITY:-}" || "${THEUTH_SIGN_IDENTITY}" == "-" ]]; then
  NOTARIZE_SKIP_KIND="adhoc"
  if [[ "${THEUTH_SIGN_IDENTITY:-}" == "-" ]]; then
    NOTARIZE_REASON="THEUTH_SIGN_IDENTITY=-; ad-hoc build"
  else
    NOTARIZE_REASON="THEUTH_SIGN_IDENTITY unset; ad-hoc build"
  fi
  NOTARIZE_PLAN="no ($NOTARIZE_REASON)"
else
  DO_NOTARIZE=1
  if [[ -n "${THEUTH_NOTARY_KEYCHAIN_PROFILE:-}" ]]; then
    NOTARIZE_REASON="Developer ID; keychain profile $THEUTH_NOTARY_KEYCHAIN_PROFILE"
  elif [[ -n "${THEUTH_NOTARY_KEY_PATH:-}" ]]; then
    NOTARIZE_REASON="Developer ID; App Store Connect API key"
  elif [[ -n "${THEUTH_NOTARY_APPLE_ID:-}" ]]; then
    NOTARIZE_REASON="Developer ID; Apple ID"
  else
    NOTARIZE_REASON="Developer ID; WARNING: no THEUTH_NOTARY_* credentials set"
  fi
  NOTARIZE_PLAN="yes ($NOTARIZE_REASON)"
fi

need git

# ── resolve persistent dev build worktree + commit ───────────────────────────
DEV_DIR="${THEUTH_DEV_BUILD_DIR:-$(dirname "$ROOT")/theuth-devbuild}"
DEV_DIR="${DEV_DIR/#\~/$HOME}"
case "$DEV_DIR" in
  /*) ;;
  *)  DEV_DIR="$CALLER_PWD/$DEV_DIR" ;;
esac
DEV_DIR="${DEV_DIR%/}"

case "$DEV_DIR" in
  "$ROOT" | "$ROOT"/*)
    echo "error: THEUTH_DEV_BUILD_DIR ($DEV_DIR) must be outside source checkout ($ROOT)" >&2
    exit 1
    ;;
esac

SHA="$(git -C "$ROOT" rev-parse HEAD)"
SHA_SHORT="$(git -C "$ROOT" rev-parse --short HEAD)"

TRACKED_DIRTY=0
if ! git -C "$ROOT" diff HEAD --quiet; then
  TRACKED_DIRTY=1
fi

if [[ "$INCLUDE_DIRTY" == "1" ]]; then
  [[ -f "$ROOT/Cargo.toml" ]] || { echo "error: Cargo.toml not found in $ROOT" >&2; exit 1; }
  BASE_VERSION="$(awk '/^\[workspace\.package\]/{p=1} p&&/^version =/{gsub(/"/,""); v=$3; p=0} END{if (v!="") print v}' "$ROOT/Cargo.toml")"
else
  BASE_VERSION="$(git -C "$ROOT" show "${SHA}:Cargo.toml" | awk '/^\[workspace\.package\]/{p=1} p&&/^version =/{gsub(/"/,""); v=$3; p=0} END{if (v!="") print v}')"
fi
if [[ ! "$BASE_VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+) ]]; then
  echo "error: could not parse [workspace.package].version from Cargo.toml (got '$BASE_VERSION')" >&2
  exit 1
fi
MAJ="${BASH_REMATCH[1]}"
MIN="${BASH_REMATCH[2]}"
PAT="${BASH_REMATCH[3]}"

REUSE_VERSION=0
if [[ -n "${THEUTH_DEV_VERSION:-}" ]]; then
  VERSION="$THEUTH_DEV_VERSION"
  REUSE_VERSION=1
  if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+-dev\.[0-9A-Za-z.-]+$ ]]; then
    echo "error: THEUTH_DEV_VERSION must match <major>.<minor>.<patch>-dev.<id> (got '$VERSION')" >&2
    exit 1
  fi
else
  VERSION="${MAJ}.${MIN}.$((PAT + 1))-dev.$(date -u +%Y%m%d%H%M)"
fi

if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  TARGET_DIR="${CARGO_TARGET_DIR/#\~/$HOME}"
  case "$TARGET_DIR" in
    /*) ;;
    *)  TARGET_DIR="$CALLER_PWD/$TARGET_DIR" ;;
  esac
  TARGET_DIR="${TARGET_DIR%/}"
else
  TARGET_DIR="$DEV_DIR/target"
fi

DIST="$TARGET_DIR/release/dist"
BUCKET="${THEUTH_S3_BUCKET:-theuth}"
PREFIX="${THEUTH_S3_PREFIX:-releases}"; PREFIX="${PREFIX#/}"; PREFIX="${PREFIX%/}"
PUBLIC_BASE="${THEUTH_S3_PUBLIC_BASE_URL:-${ENDPOINT}/${BUCKET}/${PREFIX}}"; PUBLIC_BASE="${PUBLIC_BASE%/}"

MANIFEST_NAME="latest-dev.json"
S3_DEV_VER="s3://${BUCKET}/${PREFIX}/dev/${VERSION}"
PUB_DEV_VER="${PUBLIC_BASE}/dev/${VERSION}"
S3_MANIFEST="s3://${BUCKET}/${PREFIX}/${MANIFEST_NAME}"
PUB_MANIFEST="${PUBLIC_BASE}/${MANIFEST_NAME}"
APP_TGZ="theuth_${VERSION}_${KEY}.app.tar.gz"
CLI_TGZ="theuth_${VERSION}_${KEY}.tar.gz"

if [[ "$WHAT" == "app" ]]; then
  PLAN_PAYLOADS="$APP_TGZ (darwin-${ARCH}), $CLI_TGZ (cli-${KEY})"
else
  PLAN_PAYLOADS="$CLI_TGZ (cli-${KEY})"
fi

if [[ -d "$DEV_DIR" ]]; then
  DEV_DIR_STATE="exists (incremental)"
else
  DEV_DIR_STATE="will be created (cold)"
fi

if [[ "$TRACKED_DIRTY" == "1" ]]; then
  if [[ "$INCLUDE_DIRTY" == "1" ]]; then
    DIRTY_NOTE="yes (applying uncommitted tracked diff via --include-dirty)"
  else
    DIRTY_NOTE="yes (EXCLUDED — building HEAD $SHA_SHORT; pass --include-dirty to include)"
    echo "========================================================================" >&2
    echo "WARNING: $ROOT has uncommitted changes to tracked files!" >&2
    echo "WARNING: This dev build is of HEAD ($SHA_SHORT) and EXCLUDES those changes:" >&2
    git -C "$ROOT" status --short --untracked-files=no | sed 's/^/WARNING:   /' >&2
    echo "WARNING: Pass --include-dirty (or THEUTH_DEV_INCLUDE_DIRTY=1) to include them." >&2
    echo "========================================================================" >&2
    echo >&2
  fi
else
  DIRTY_NOTE="no"
fi

echo "==> dev release theuth $VERSION"
echo "    source root: $ROOT"
echo "    dev dir:     $DEV_DIR ($DEV_DIR_STATE)"
echo "    commit:      $SHA_SHORT ($SHA)"
echo "    dirty tree:  $DIRTY_NOTE"
echo "    target:      $WHAT ($KEY)"
echo "    payloads:    $PLAN_PAYLOADS"
echo "    notarize:    $NOTARIZE_PLAN"
echo "    target dir:  $TARGET_DIR"
echo "    dist dir:    $DIST"
echo "    base ver:    $BASE_VERSION"
echo "    reuse ver:   $REUSE_VERSION"
echo "    endpoint:    $ENDPOINT"
echo "    dest:        $S3_DEV_VER/"
echo "    manifest:    $PUB_MANIFEST"
echo "    dry run:     $DRY_RUN"
echo

if [[ "$PLAN" == "1" ]]; then
  echo "==> plan only (--plan): exiting before any git mutation, build, or upload"
  exit 0
fi

# ── tool & credential checks ─────────────────────────────────────────────────
need jq
need curl
need cargo 'export PATH="$(just toolchain):$PATH"'
if [[ "$WHAT" == "app" ]]; then
  need bun 'brew install oven-sh/bun/bun'
fi
if [[ "$DO_NOTARIZE" == "1" ]]; then
  need xcrun
  need spctl
  if [[ -n "${THEUTH_NOTARY_KEYCHAIN_PROFILE:-}" ]]; then
    :
  elif [[ -n "${THEUTH_NOTARY_KEY_PATH:-}" ]]; then
    THEUTH_NOTARY_KEY_PATH="${THEUTH_NOTARY_KEY_PATH/#\~/$HOME}"
    export THEUTH_NOTARY_KEY_PATH
    [[ -f "$THEUTH_NOTARY_KEY_PATH" ]] \
      || { echo "error: THEUTH_NOTARY_KEY_PATH does not exist: $THEUTH_NOTARY_KEY_PATH" >&2; exit 1; }
    [[ -n "${THEUTH_NOTARY_KEY_ID:-}" && -n "${THEUTH_NOTARY_ISSUER:-}" ]] \
      || { echo "error: THEUTH_NOTARY_KEY_PATH set without THEUTH_NOTARY_KEY_ID / THEUTH_NOTARY_ISSUER (or pass --no-notarize)" >&2; exit 1; }
  elif [[ -n "${THEUTH_NOTARY_APPLE_ID:-}" ]]; then
    [[ -n "${THEUTH_NOTARY_TEAM_ID:-}" && -n "${THEUTH_NOTARY_PASSWORD:-}" ]] \
      || { echo "error: THEUTH_NOTARY_APPLE_ID set without THEUTH_NOTARY_TEAM_ID / THEUTH_NOTARY_PASSWORD (or pass --no-notarize)" >&2; exit 1; }
  else
    echo "error: notarization enabled for app build, but no THEUTH_NOTARY_* credentials set in env or $ROOT/.env.signing (pass --no-notarize to skip)" >&2
    exit 1
  fi
fi
cargo tauri --version >/dev/null 2>&1 || { echo "error: cargo tauri required (cargo install tauri-cli)" >&2; exit 1; }

if [[ "$DRY_RUN" != "1" ]]; then
  need aws "brew install awscli"
  s3_have_creds \
    || { echo "error: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY unset (see .env.signing.example)" >&2; exit 1; }
fi

[[ -n "${THEUTH_UPDATE_KEY:-}" ]] \
  || { echo "error: THEUTH_UPDATE_KEY unset (cargo tauri signer generate -w ~/.tauri/theuth.key; see .env.signing.example)" >&2; exit 1; }
THEUTH_UPDATE_KEY="${THEUTH_UPDATE_KEY/#\~/$HOME}"
if [[ -f "$THEUTH_UPDATE_KEY" ]]; then
  export TAURI_SIGNING_PRIVATE_KEY_PATH="$THEUTH_UPDATE_KEY"; unset TAURI_SIGNING_PRIVATE_KEY
else
  export TAURI_SIGNING_PRIVATE_KEY="$THEUTH_UPDATE_KEY"; unset TAURI_SIGNING_PRIVATE_KEY_PATH
fi
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${THEUTH_UPDATE_KEY_PASSWORD-}"

s3_export_aws_env
AWS=(aws --endpoint-url "$ENDPOINT")

# ── guard $ROOT, temp dir, build lock, and version backup/restore ────────────
ROOT_STATUS_BEFORE="$(git -C "$ROOT" status --porcelain)"
ROOT_GUARD_ACTIVE=1

WORK="$(mktemp -d)"
BACKUP_DIR="$WORK/version-backup"
BUILD_LOCK="/tmp/theuth-build.lock"
HOLD_BUILD_LOCK=0
VERSION_MODIFIED=0
TARGET_SYMLINK_CREATED=0

CONF="crates/desktop/tauri.conf.json"
PUBKEY_FILE="crates/update/pubkey.txt"

acquire_build_lock() {
  if [[ "$HOLD_BUILD_LOCK" == "1" ]]; then
    return 0
  fi
  echo "==> acquiring machine build lock ($BUILD_LOCK)"
  until mkdir "$BUILD_LOCK" 2>/dev/null; do
    echo "    waiting for $BUILD_LOCK..."
    sleep 10
  done
  HOLD_BUILD_LOCK=1
}

release_build_lock() {
  if [[ "$HOLD_BUILD_LOCK" == "1" ]]; then
    rmdir "$BUILD_LOCK" 2>/dev/null || true
    HOLD_BUILD_LOCK=0
    echo "==> released machine build lock ($BUILD_LOCK)"
  fi
}

restore_version_files() {
  if [[ "$VERSION_MODIFIED" != "1" ]]; then
    return 0
  fi
  rm -f "$DEV_DIR/Cargo.toml.tmp" "$DEV_DIR/${CONF}.tmp"
  cp -p "$BACKUP_DIR/Cargo.toml" "$DEV_DIR/Cargo.toml"
  cp -p "$BACKUP_DIR/Cargo.lock" "$DEV_DIR/Cargo.lock"
  cp -p "$BACKUP_DIR/tauri.conf.json" "$DEV_DIR/$CONF"
  VERSION_MODIFIED=0
  echo "==> RESTORED $DEV_DIR/{Cargo.toml,Cargo.lock,$CONF} (back to $BASE_VERSION)"
}

verify_root_untouched() {
  if [[ "$ROOT_GUARD_ACTIVE" != "1" ]]; then
    return 0
  fi
  ROOT_GUARD_ACTIVE=0
  local after
  after="$(git -C "$ROOT" status --porcelain)"
  if [[ "$after" != "$ROOT_STATUS_BEFORE" ]]; then
    echo "ERROR: source checkout ($ROOT) git status changed during release-dev.sh!" >&2
    echo "--- before ($ROOT) ---" >&2
    printf '%s\n' "$ROOT_STATUS_BEFORE" >&2
    echo "--- after ($ROOT) ---" >&2
    printf '%s\n' "$after" >&2
    return 1
  fi
}

cleanup() {
  local rc=$?
  restore_version_files
  if [[ "$TARGET_SYMLINK_CREATED" == "1" ]]; then
    rm -f "$DEV_DIR/target"
    TARGET_SYMLINK_CREATED=0
  fi
  release_build_lock
  rm -rf "$WORK"
  if ! verify_root_untouched; then
    rc=1
  fi
  return "$rc"
}

trap 'exit 130' INT
trap 'exit 143' TERM
trap cleanup EXIT

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

dir_newest_mtime() {
  local dir="$1"
  if stat -c %Y "$dir" >/dev/null 2>&1; then
    find "$dir" -type f -exec stat -c %Y {} + 2>/dev/null | awk 'BEGIN{m=0} $1+0>m{m=$1+0} END{if (m>0) print m}'
  else
    find "$dir" -type f -exec stat -f %m {} + 2>/dev/null | awk 'BEGIN{m=0} $1+0>m{m=$1+0} END{if (m>0) print m}'
  fi
}

sync_ignored_dir() {
  local rel="$1"
  local src="$ROOT/$rel"
  local dst="$DEV_DIR/$rel"
  [[ -d "$src" ]] || return 0

  local src_mtime dst_mtime
  src_mtime="$(dir_newest_mtime "$src")"
  [[ -n "$src_mtime" ]] || return 0

  local need_copy=0
  if [[ ! -d "$dst" ]]; then
    need_copy=1
  else
    dst_mtime="$(dir_newest_mtime "$dst")"
    if [[ -z "$dst_mtime" || "$src_mtime" -gt "$dst_mtime" ]]; then
      need_copy=1
    fi
  fi

  if [[ "$need_copy" != "1" ]]; then
    echo "    $rel: up to date in $DEV_DIR"
    return 0
  fi

  echo "==> syncing $rel from $ROOT → $DEV_DIR"
  rm -rf "$dst"
  mkdir -p "$(dirname "$dst")"
  if ! cp -cR "$src" "$dst" 2>/dev/null; then
    rm -rf "$dst"
    cp -R "$src" "$dst"
  fi
}

ensure_bun_deps() {
  local rel="$1"
  local pkg="$DEV_DIR/$rel"
  local lock="$pkg/bun.lock"
  local nm="$pkg/node_modules"
  local stamp="$nm/.theuth-bun-lock.sha256"

  [[ -d "$pkg" ]] || return 0
  [[ -f "$lock" ]] || { echo "error: $lock missing in $DEV_DIR" >&2; exit 1; }

  local want have=""
  want="$(sha256_file "$lock")"
  if [[ -d "$nm" && -f "$stamp" ]]; then
    have="$(cat "$stamp" 2>/dev/null || true)"
  fi
  if [[ -d "$nm" && "$have" == "$want" ]]; then
    echo "    $rel: node_modules up to date"
    return 0
  fi

  echo "==> bun install --frozen-lockfile ($rel)"
  (cd "$pkg" && bun install --frozen-lockfile)
  printf '%s\n' "$want" > "$stamp"
}

prepare_dev_worktree() {
  if [[ ! -e "$DEV_DIR" ]]; then
    echo "==> creating dev build worktree $DEV_DIR at $SHA_SHORT"
    git -C "$ROOT" worktree add --detach "$DEV_DIR" "$SHA"
  else
    [[ -d "$DEV_DIR" && -e "$DEV_DIR/.git" ]] \
      || { echo "error: $DEV_DIR exists but is not a git worktree" >&2; exit 1; }
    local root_common dev_common
    root_common="$(cd "$ROOT" && cd "$(git rev-parse --git-common-dir)" && pwd)"
    dev_common="$(cd "$DEV_DIR" && cd "$(git rev-parse --git-common-dir)" && pwd)"
    [[ "$root_common" == "$dev_common" ]] \
      || { echo "error: $DEV_DIR belongs to a different git repo ($dev_common != $root_common)" >&2; exit 1; }
    echo "==> updating dev build worktree $DEV_DIR to $SHA_SHORT (detached, --force)"
    git -C "$DEV_DIR" checkout --detach --force "$SHA"
  fi

  if [[ "$INCLUDE_DIRTY" == "1" ]]; then
    git -C "$ROOT" diff HEAD --binary > "$WORK/dirty.patch"
    if [[ -s "$WORK/dirty.patch" ]]; then
      echo "==> applying uncommitted tracked changes from $ROOT onto $DEV_DIR"
      git -C "$DEV_DIR" apply "$WORK/dirty.patch"
    else
      echo "    --include-dirty set, but $ROOT has no uncommitted tracked changes"
    fi
  fi
}

setup_app_target_link() {
  if [[ "$WHAT" != "app" || "$TARGET_DIR" == "$DEV_DIR/target" ]]; then
    return 0
  fi
  mkdir -p "$TARGET_DIR"
  if [[ -L "$DEV_DIR/target" ]]; then
    local cur
    cur="$(readlink "$DEV_DIR/target")"
    if [[ "$cur" == "$TARGET_DIR" ]]; then
      return 0
    fi
    rm -f "$DEV_DIR/target"
    ln -s "$TARGET_DIR" "$DEV_DIR/target"
    TARGET_SYMLINK_CREATED=1
  elif [[ -e "$DEV_DIR/target" ]]; then
    echo "error: CARGO_TARGET_DIR ($TARGET_DIR) differs from existing directory $DEV_DIR/target;" >&2
    echo "       scripts/package-macos.sh reads relative target/ inside $DEV_DIR — unset CARGO_TARGET_DIR or remove $DEV_DIR/target" >&2
    exit 1
  else
    ln -s "$TARGET_DIR" "$DEV_DIR/target"
    TARGET_SYMLINK_CREATED=1
  fi
}

s3_cp() { # src dest [cache_control]
  local src="$1" dest="$2" cc="${3:-}" ct
  case "$dest" in
    *.json)   ct=application/json ;;
    *.tar.gz) ct=application/gzip ;;
    *.sig)    ct=application/octet-stream ;;
    *)        ct=application/octet-stream ;;
  esac
  local extra=()
  [[ -z "$cc" ]] || extra=(--cache-control "$cc")
  if [[ "$DRY_RUN" == "1" ]]; then
    echo "    DRY_RUN: aws --endpoint-url $ENDPOINT s3 cp $src $dest --content-type $ct${cc:+ --cache-control $cc}"
    return 0
  fi
  local n=1
  until "${AWS[@]}" s3 cp "$src" "$dest" --content-type "$ct" ${extra[@]+"${extra[@]}"} \
      --cli-read-timeout 300 --cli-connect-timeout 30 >/dev/null; do
    n=$(( n + 1 ))
    [[ $n -le 3 ]] || { echo "error: $dest: upload failed after 3 attempts" >&2; return 1; }
    echo "    retry $n: $dest" >&2
    sleep $(( n * 5 ))
  done
  echo "    $dest"
}

# ── build inside $DEV_DIR (wrapped in machine lock) ──────────────────────────
acquire_build_lock

prepare_dev_worktree
cd "$DEV_DIR"
export CARGO_TARGET_DIR="$TARGET_DIR"
setup_app_target_link

# Source app-parser-env.sh from $DEV_DIR after CARGO_TARGET_DIR is exported so
# HELPER_HASH and HELPER_SRC match the worktree and persistent target dir.
# shellcheck source=app-parser-env.sh
source "$DEV_DIR/scripts/app-parser-env.sh"

for f in Cargo.toml Cargo.lock "$CONF" "$PUBKEY_FILE"; do
  [[ -f "$DEV_DIR/$f" ]] || { echo "error: $f not found in $DEV_DIR" >&2; exit 1; }
done

PUBKEY="$(head -n1 "$DEV_DIR/$PUBKEY_FILE")"
[[ "$PUBKEY" == dW50cnVzdGVk* ]] \
  || { echo "error: $DEV_DIR/$PUBKEY_FILE is not a Tauri minisign public key" >&2; exit 1; }
CONF_PUBKEY="$(jq -r '.plugins.updater.pubkey // empty' "$DEV_DIR/$CONF")"
[[ "$CONF_PUBKEY" == "$PUBKEY" ]] \
  || { echo "error: $PUBKEY_FILE and $CONF plugins.updater.pubkey diverged in $DEV_DIR" >&2; exit 1; }

( check_apps_bundle ) || { echo "error: crates/js-runtime/js (app bundles) is stale (run just apps-bundle)" >&2; exit 1; }

# Sync git-ignored inputs needed by the build in $DEV_DIR.
sync_ignored_dir "bindings"
sync_ignored_dir "crates/desktop/ui/src/rpc/bindings"
if [[ "$WHAT" == "app" ]]; then
  ensure_bun_deps "crates/desktop/ui"
  ensure_bun_deps "packages/apps"
  ensure_bun_deps "packages/documents"
fi

# ── temporarily set dev version in $DEV_DIR only ─────────────────────────────
echo "==> backing up $DEV_DIR/{Cargo.toml,Cargo.lock,$CONF} → setting dev version $VERSION"
mkdir -p "$BACKUP_DIR"
cp -p "$DEV_DIR/Cargo.toml" "$BACKUP_DIR/Cargo.toml"
cp -p "$DEV_DIR/Cargo.lock" "$BACKUP_DIR/Cargo.lock"
cp -p "$DEV_DIR/$CONF" "$BACKUP_DIR/tauri.conf.json"

VERSION_MODIFIED=1
awk -v new="$VERSION" '/^\[workspace\.package\]/{p=1} p&&/^version =/{$0="version = \"" new "\""; p=0} {print}' \
  "$DEV_DIR/Cargo.toml" > "$DEV_DIR/Cargo.toml.tmp" && mv "$DEV_DIR/Cargo.toml.tmp" "$DEV_DIR/Cargo.toml"
sed -E "s/^(  \"version\": \")[^\"]+(\",)$/\1${VERSION}\2/" "$DEV_DIR/$CONF" > "$DEV_DIR/${CONF}.tmp" && mv "$DEV_DIR/${CONF}.tmp" "$DEV_DIR/$CONF"

ACTUAL_CARGO_VER="$(awk '/^\[workspace\.package\]/{p=1} p&&/^version =/{gsub(/"/,""); print $3; exit}' "$DEV_DIR/Cargo.toml")"
[[ "$ACTUAL_CARGO_VER" == "$VERSION" ]] || { echo "error: $DEV_DIR/Cargo.toml version not rewritten (got '$ACTUAL_CARGO_VER')" >&2; exit 1; }
[[ "$(jq -r .version "$DEV_DIR/$CONF")" == "$VERSION" ]] || { echo "error: $DEV_DIR/$CONF version not rewritten" >&2; exit 1; }

build_app() {
  echo "==> updating Cargo.lock in $DEV_DIR for $VERSION"
  cargo update --workspace --quiet
  echo "==> running $DEV_DIR/scripts/package-macos.sh (identity: ${THEUTH_SIGN_IDENTITY:--})"
  # Run the worktree's own script with cwd=$DEV_DIR so its internal ROOT and
  # relative target/ paths stay inside $DEV_DIR; signing env is inherited from $ROOT.
  THEUTH_SKIP_BUN_INSTALL="${THEUTH_SKIP_BUN_INSTALL:-1}" "$DEV_DIR/scripts/package-macos.sh"
}

build_cli() {
  echo "==> updating Cargo.lock in $DEV_DIR for $VERSION"
  cargo update --workspace --quiet
  echo "==> building theuth CLI ($KEY, release)"
  cargo build --release -p theuth
  echo "==> building $HELPER"
  build_helper
}

set +e
if [[ "$WHAT" == "app" ]]; then
  ( set -euo pipefail; build_app )
  build_rc=$?
else
  ( set -euo pipefail; build_cli )
  build_rc=$?
fi
set -e
if [[ "$build_rc" -ne 0 ]]; then
  restore_version_files
  release_build_lock
  exit "$build_rc"
fi

# Release the machine build lock before notarization/packaging: notarytool is
# network wait (~5-10 min), not CPU, and packaging does not compile Rust.
release_build_lock

# ── notarize (app) + package payloads ────────────────────────────────────────
SIGNED=()
MANIFEST_KEYS=()
MANIFEST_FILES=()

if [[ "$WHAT" == "app" ]]; then
  APP_BUNDLE="$DEV_DIR/target/release/bundle/macos/theuth.app"
  APP_DMG="$DEV_DIR/target/release/bundle/macos/theuth_${VERSION}_$(uname -m).dmg"
  if [[ "$DO_NOTARIZE" == "1" ]]; then
    [[ -d "$APP_BUNDLE" ]] || { echo "error: $APP_BUNDLE missing after package-macos.sh" >&2; exit 1; }
    [[ -f "$APP_DMG" ]] || { echo "error: $APP_DMG missing after package-macos.sh" >&2; exit 1; }
    echo "==> notarizing + stapling macOS bundle ($DEV_DIR/scripts/notarize-macos.sh; ~5-10 min)"
    # Run the worktree's own script with cwd=$DEV_DIR targeting $DEV_DIR's DMG/app;
    # THEUTH_NOTARY_* signing env loaded from $ROOT/.env.signing is inherited.
    (cd "$DEV_DIR" && "$DEV_DIR/scripts/notarize-macos.sh" "$APP_DMG")
    echo "==> verifying Gatekeeper assessment (spctl -a -vv $APP_BUNDLE)"
    spctl_out="$(spctl -a -vv "$APP_BUNDLE" 2>&1)" || {
      echo "$spctl_out" >&2
      echo "error: Gatekeeper rejected $APP_BUNDLE after notarization (spctl -a -vv failed)" >&2
      exit 1
    }
    echo "$spctl_out"
    if [[ "$spctl_out" != *": accepted"* ]]; then
      echo "error: Gatekeeper did not accept $APP_BUNDLE (spctl -a -vv output lacked 'accepted')" >&2
      exit 1
    fi
  elif [[ "$NOTARIZE_SKIP_KIND" == "adhoc" ]]; then
    echo "========================================================================" >&2
    echo "WARNING: THEUTH_SIGN_IDENTITY is unset/ad-hoc — notarization is impossible and SKIPPED!" >&2
    echo "WARNING: The resulting theuth.app is ad-hoc signed and unnotarized;" >&2
    echo "WARNING: macOS Gatekeeper will reject it if it ever acquires a quarantine flag." >&2
    echo "WARNING: Set THEUTH_SIGN_IDENTITY in $ROOT/.env.signing for a notarized Developer ID build." >&2
    echo "========================================================================" >&2
  else
    echo "========================================================================" >&2
    echo "WARNING: Notarization SKIPPED ($NOTARIZE_REASON)!" >&2
    echo "WARNING: theuth.app will be REJECTED by macOS Gatekeeper if it ever acquires" >&2
    echo "WARNING: a quarantine flag. Only use unnotarized builds for machines that" >&2
    echo "WARNING: install via the updater." >&2
    echo "========================================================================" >&2
  fi

  echo "==> packaging macOS update tarballs ($DEV_DIR/scripts/package-update-macos.sh)"
  "$DEV_DIR/scripts/package-update-macos.sh"
  for f in "$APP_TGZ" "$CLI_TGZ"; do
    [[ -f "$DIST/$f" ]] || { echo "error: $DIST/$f missing after package-update-macos.sh" >&2; exit 1; }
  done
  listed="$(tar -tzf "$DIST/$CLI_TGZ" | sed 's|^\./||' | sort | tr '\n' ' ')"
  [[ "$listed" == "t $HELPER " ]] || { echo "error: $CLI_TGZ lists '$listed', expected 't $HELPER'" >&2; exit 1; }
  SIGNED=("$APP_TGZ" "$CLI_TGZ")
  MANIFEST_KEYS=("darwin-${ARCH}" "cli-${KEY}")
  MANIFEST_FILES=("$APP_TGZ" "$CLI_TGZ")
else
  STAGE="$WORK/cli-stage"
  mkdir -p "$STAGE" "$DIST"
  BIN_SRC="$TARGET_DIR/release/t"
  [[ -x "$BIN_SRC" ]] || { echo "error: $BIN_SRC not produced" >&2; exit 1; }
  install -m 755 "$BIN_SRC" "$STAGE/t"
  install -m 755 "$HELPER_SRC" "$STAGE/$HELPER"

  if [[ "$OS_NAME" == "macos" ]]; then
    IDENTITY="${THEUTH_SIGN_IDENTITY:--}"
    if [[ "$IDENTITY" != "-" ]]; then
      echo "==> codesigning CLI binaries (identity: $IDENTITY, hardened runtime)"
      codesign --force --options runtime --timestamp --sign "$IDENTITY" \
        -i "io.theuth.mac.app-parser" "$STAGE/$HELPER"
      codesign --force --options runtime --timestamp --sign "$IDENTITY" \
        -i "io.theuth.mac.t" --entitlements "$DEV_DIR/crates/desktop/entitlements.plist" "$STAGE/t"
    fi
    otool_libs="$(otool -L "$STAGE/t")"
    if [[ "$otool_libs" == *libswift* ]]; then
      otool_rpaths="$(otool -l "$STAGE/t" | grep -A2 LC_RPATH || true)"
      [[ "$otool_rpaths" == *"/usr/lib/swift"* ]] \
        || { echo "error: $STAGE/t links Swift runtime without LC_RPATH /usr/lib/swift" >&2; exit 1; }
    fi
  fi

  check_helper "$STAGE/$HELPER"
  T_VER="$("$STAGE/t" --version 2>&1)"
  [[ "$T_VER" == *"$VERSION"* ]] || { echo "error: t --version printed '$T_VER', expected $VERSION" >&2; exit 1; }
  T_HASH="$("$STAGE/t" --app-parser-hash 2>&1)"
  [[ "$T_HASH" == "$HELPER_HASH" ]] || { echo "error: t --app-parser-hash printed '$T_HASH', expected $HELPER_HASH" >&2; exit 1; }

  echo "==> packing $DIST/$CLI_TGZ"
  rm -f "$DIST/$CLI_TGZ"
  COPYFILE_DISABLE=1 tar --no-xattrs -czf "$DIST/$CLI_TGZ" -C "$STAGE" t "$HELPER"
  listed="$(tar -tzf "$DIST/$CLI_TGZ" | sed 's|^\./||' | sort | tr '\n' ' ')"
  [[ "$listed" == "t $HELPER " ]] || { echo "error: $CLI_TGZ lists '$listed', expected 't $HELPER'" >&2; exit 1; }

  SIGNED=("$CLI_TGZ")
  MANIFEST_KEYS=("cli-${KEY}")
  MANIFEST_FILES=("$CLI_TGZ")
fi

# Restore version files in $DEV_DIR for tidiness (build lock was already released).
restore_version_files

# ── sign payloads ────────────────────────────────────────────────────────────
echo "==> signing ${#SIGNED[@]} payload(s) (cargo tauri signer sign)"
for f in "${SIGNED[@]}"; do
  rm -f "$DIST/$f.sig"
  cargo tauri signer sign "$DIST/$f" >/dev/null
  [[ -s "$DIST/$f.sig" ]] || { echo "error: $DIST/$f.sig not produced" >&2; exit 1; }
  echo "    $DIST/$f.sig"
done

# ── upload payloads + signatures ─────────────────────────────────────────────
echo "==> upload → $S3_DEV_VER/"
for f in "${SIGNED[@]}"; do
  s3_cp "$DIST/$f" "$S3_DEV_VER/$f"
  s3_cp "$DIST/$f.sig" "$S3_DEV_VER/$f.sig"
done

# ── verify via public URL ────────────────────────────────────────────────────
TMP_DL="$WORK/dl"
mkdir -p "$TMP_DL"
echo "==> verify via $PUB_DEV_VER/"
if [[ "$DRY_RUN" == "1" ]]; then
  if command -v minisign >/dev/null 2>&1; then
    RAW_PUB="$(base64 -d < "$DEV_DIR/$PUBKEY_FILE" | sed -n 2p)"
    for f in "${SIGNED[@]}"; do
      base64 -d < "$DIST/$f.sig" > "$TMP_DL/$f.minisig"
      minisign -Vq -P "$RAW_PUB" -m "$DIST/$f" -x "$TMP_DL/$f.minisig" \
        || { echo "error: $f: local signature does not verify against $DEV_DIR/$PUBKEY_FILE" >&2; exit 1; }
      echo "    $f ok (local minisign)"
    done
  fi
  echo "    DRY_RUN: nothing uploaded, public-URL download verification skipped"
else
  RAW_PUB=""
  if command -v minisign >/dev/null 2>&1; then
    RAW_PUB="$(base64 -d < "$DEV_DIR/$PUBKEY_FILE" | sed -n 2p)"
  else
    echo "    minisign not installed (brew install minisign): comparing sha256 and .sig bytes with dist/ instead"
  fi
  for f in "${SIGNED[@]}"; do
    curl -fsSL --retry 3 -o "$TMP_DL/$f" "$PUB_DEV_VER/$f"
    curl -fsSL --retry 3 -o "$TMP_DL/$f.sig" "$PUB_DEV_VER/$f.sig"
    if [[ -n "$RAW_PUB" ]]; then
      base64 -d < "$TMP_DL/$f.sig" > "$TMP_DL/$f.minisig"
      minisign -Vq -P "$RAW_PUB" -m "$TMP_DL/$f" -x "$TMP_DL/$f.minisig" \
        || { echo "error: $f: public signature does not verify against $DEV_DIR/$PUBKEY_FILE" >&2; exit 1; }
    else
      [[ "$(sha256_file "$TMP_DL/$f")" == "$(sha256_file "$DIST/$f")" ]] \
        || { echo "error: $f: sha256 differs after upload" >&2; exit 1; }
      cmp -s "$TMP_DL/$f.sig" "$DIST/$f.sig" \
        || { echo "error: $f.sig differs after upload" >&2; exit 1; }
    fi
    echo "    $f ok"
  done
fi

# ── manifest (releases/latest-dev.json) ──────────────────────────────────────
echo "==> $MANIFEST_NAME"
MANIFEST=""
if [[ "$REUSE_VERSION" == "1" ]]; then
  LIVE_MANIFEST="$(curl -fsSL --max-time 15 "$PUB_MANIFEST" 2>/dev/null || true)"
  if [[ -n "$LIVE_MANIFEST" ]] \
      && jq -e --arg v "$VERSION" '.version == $v and (.platforms | type == "object")' <<<"$LIVE_MANIFEST" >/dev/null 2>&1; then
    echo "    merging into live $MANIFEST_NAME (version $VERSION)"
    MANIFEST="$LIVE_MANIFEST"
  else
    LIVE_VER="$(jq -r '.version // empty' <<<"${LIVE_MANIFEST:-}" 2>/dev/null || true)"
    echo "    live $MANIFEST_NAME is '${LIVE_VER:-absent}', not $VERSION — writing fresh manifest"
  fi
fi
if [[ -z "$MANIFEST" ]]; then
  MANIFEST="$(jq -n --arg v "$VERSION" '{version: $v, platforms: {}}')"
fi

PUBKEY_PQ_FILE="$DEV_DIR/crates/update/pubkey_pq.txt"
PUBKEY_PQ_ACTIVE=0
if [[ -f "$PUBKEY_PQ_FILE" ]] && grep -Eq '^[[:space:]]*[^#[:space:]]' "$PUBKEY_PQ_FILE"; then
  PUBKEY_PQ_ACTIVE=1
  if [[ -z "${PQSIG_RELEASE_SEED:-}" ]]; then
    echo "error: $PUBKEY_PQ_FILE is configured but PQSIG_RELEASE_SEED is not set" >&2
    exit 1
  fi
fi

for i in "${!MANIFEST_KEYS[@]}"; do
  k="${MANIFEST_KEYS[$i]}"
  f="${MANIFEST_FILES[$i]}"
  if [[ -n "${PQSIG_RELEASE_SEED:-}" ]]; then
    sig_pq="$(cargo run --locked --quiet -p pqsig --example release_sign -- "$VERSION" "$DIST/$f")"
    [[ -n "$sig_pq" ]] || { echo "error: PQ signature not produced for $f" >&2; exit 1; }
    if [[ "$PUBKEY_PQ_ACTIVE" == "1" ]]; then
      cargo run --locked --quiet -p pqsig --example release_verify -- "$PUBKEY_PQ_FILE" "$VERSION" "$DIST/$f" "$sig_pq" \
        || { echo "error: $f: signature_pq does not verify against $PUBKEY_PQ_FILE" >&2; exit 1; }
    fi
    echo "    $k: signature_pq (${#sig_pq} chars)"
    MANIFEST="$(jq --arg k "$k" --arg u "$PUB_DEV_VER/$f" --arg s "$(cat "$DIST/$f.sig")" --arg spq "$sig_pq" \
      '.platforms[$k] = {url: $u, signature: $s, signature_pq: $spq}' <<<"$MANIFEST")"
  else
    MANIFEST="$(jq --arg k "$k" --arg u "$PUB_DEV_VER/$f" --arg s "$(cat "$DIST/$f.sig")" \
      '.platforms[$k] = {url: $u, signature: $s}' <<<"$MANIFEST")"
  fi
done

printf '%s\n' "$MANIFEST" > "$DIST/$MANIFEST_NAME"
jq . "$DIST/$MANIFEST_NAME"
s3_cp "$DIST/$MANIFEST_NAME" "$S3_MANIFEST" "no-cache"

verify_root_untouched

echo
if [[ "$DRY_RUN" == "1" ]]; then
  echo "==> dev release dry run complete (no S3 writes)"
else
  echo "==> dev release complete"
fi
echo "    version:       $VERSION"
echo "    commit:        $SHA_SHORT ($SHA)"
echo "    dev worktree:  $DEV_DIR"
echo "    uploaded keys: ${MANIFEST_KEYS[*]}"
echo "    manifest:      $PUB_MANIFEST"
echo "    artifacts:"
for f in "${SIGNED[@]}"; do
  echo "      $DIST/$f"
  echo "      $DIST/$f.sig"
done
echo "      $DIST/$MANIFEST_NAME"
echo "    switch to dev: set 'update.channel: dev' in ~/.theuth/config.yaml"
echo "                   (or Settings › General › App › Update channel)"
echo "                   or one-off: t --update --channel dev"
