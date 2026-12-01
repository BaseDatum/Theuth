#!/usr/bin/env bash
# Package theuth for Android (Google Play AAB by default, or debug/release APK).
#
# Pipeline:
#   1. toolchain (Android SDK, NDK, Java, rust android target, google-services.json check)
#   2. cargo tauri android build --config tauri.android.conf.json --aab
#      → crates/desktop/gen/android/app/build/outputs/bundle/…/*.aab
#
# The Android Gradle project (crates/desktop/gen/android) is committed.
# Do not run `cargo tauri android init` over it.
# Never commit `crates/desktop/gen/android/app/google-services.json` or any keystore.
#
# Env:
#   ANDROID_HOME                   Android SDK root (default: $ANDROID_SDK_ROOT or ~/Library/Android/sdk)
#   NDK_HOME                       Android NDK root (default: newest under $ANDROID_HOME/ndk/)
#   JAVA_HOME                      JDK for Gradle (default: Android Studio JBR if present, else PATH)
#   ANDROID_KEYSTORE               Path to Play upload keystore (.jks / .keystore)
#   ANDROID_KEYSTORE_PASSWORD      Keystore password
#   ANDROID_KEY_ALIAS              Upload key alias
#   ANDROID_KEY_PASSWORD           Upload key password
#   THEUTH_ANDROID_TARGET          aarch64 (default), x86_64, armv7, i686, or all
#   THEUTH_ANDROID_FORMAT          aab (default) or apk
#   THEUTH_ANDROID_DEBUG=1         build debug variant instead of release
#   THEUTH_ANDROID_ALLOW_NO_FCM=1  allow building when app/google-services.json is absent
#   THEUTH_SKIP_BUN_INSTALL=1      skip `bun install`
#   THEUTH_SKIP_TS_BINDINGS=1      skip `just ts-desktop` (use prebuilt bindings in CI)
# Optional local defaults: repo-root `.env.signing`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=load-signing-env.sh
source "$ROOT/scripts/load-signing-env.sh"
cd "$ROOT"

DESKTOP="$ROOT/crates/desktop"
ANDROID_DIR="$DESKTOP/gen/android"
VERSION="$(awk '/^\[workspace.package\]/{p=1} p&&/^version =/{gsub(/"/,""); print $3; exit}' Cargo.toml)"
TARGET="${THEUTH_ANDROID_TARGET:-aarch64}"
FORMAT="${THEUTH_ANDROID_FORMAT:-aab}"
DEBUG="${THEUTH_ANDROID_DEBUG:-0}"
ALLOW_NO_FCM="${THEUTH_ANDROID_ALLOW_NO_FCM:-0}"

fail() { echo "package-android: $*" >&2; exit 1; }

echo "==> [1/3] toolchain"
if [[ -z "${ANDROID_HOME:-}" ]]; then
  if [[ -n "${ANDROID_SDK_ROOT:-}" && -d "${ANDROID_SDK_ROOT}" ]]; then
    ANDROID_HOME="$ANDROID_SDK_ROOT"
  elif [[ -d "$HOME/Library/Android/sdk" ]]; then
    ANDROID_HOME="$HOME/Library/Android/sdk"
  elif [[ -d "$HOME/Android/Sdk" ]]; then
    ANDROID_HOME="$HOME/Android/Sdk"
  fi
fi
[[ -n "${ANDROID_HOME:-}" && -d "$ANDROID_HOME" ]] || \
  fail "Android SDK not found. Set ANDROID_HOME (e.g. $HOME/Library/Android/sdk)."
export ANDROID_HOME
export ANDROID_SDK_ROOT="$ANDROID_HOME"
echo "    ok: ANDROID_HOME=$ANDROID_HOME"

if [[ -z "${NDK_HOME:-}" && -d "$ANDROID_HOME/ndk" ]]; then
  NDK_HOME="$(find "$ANDROID_HOME/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1 || true)"
fi
[[ -n "${NDK_HOME:-}" && -d "$NDK_HOME" ]] || \
  fail "Android NDK not found under $ANDROID_HOME/ndk. Install NDK via sdkmanager or set NDK_HOME."
export NDK_HOME
echo "    ok: NDK_HOME=$NDK_HOME"

if [[ -z "${JAVA_HOME:-}" && -x "/Applications/Android Studio.app/Contents/jbr/Contents/Home/bin/java" ]]; then
  export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
fi
if [[ -n "${JAVA_HOME:-}" ]]; then
  echo "    ok: JAVA_HOME=$JAVA_HOME"
elif command -v java >/dev/null 2>&1; then
  echo "    ok: java at $(command -v java)"
else
  fail "Java not found. Install a JDK or Android Studio, or set JAVA_HOME."
fi

ensure_rust_target() {
  local triple="$1"
  if ! rustup target list --installed 2>/dev/null | grep -qx "$triple"; then
    echo "    rustup target add $triple"
    rustup target add "$triple"
  fi
  echo "    ok: rust target $triple"
}

case "$TARGET" in
  aarch64) ensure_rust_target aarch64-linux-android ;;
  armv7)   ensure_rust_target armv7-linux-androideabi ;;
  i686)    ensure_rust_target i686-linux-android ;;
  x86_64)  ensure_rust_target x86_64-linux-android ;;
  all)
    ensure_rust_target aarch64-linux-android
    ensure_rust_target armv7-linux-androideabi
    ensure_rust_target i686-linux-android
    ensure_rust_target x86_64-linux-android
    ;;
  *) fail "unsupported THEUTH_ANDROID_TARGET='$TARGET' (expected aarch64|armv7|i686|x86_64|all)" ;;
esac

case "$FORMAT" in
  aab|apk) ;;
  *) fail "unsupported THEUTH_ANDROID_FORMAT='$FORMAT' (expected aab or apk)" ;;
esac

GS_JSON="$ANDROID_DIR/app/google-services.json"
if [[ -f "$GS_JSON" ]]; then
  echo "    ok: google-services.json present (FCM enabled)"
elif [[ "$ALLOW_NO_FCM" == "1" ]]; then
  echo "    warn: google-services.json absent (THEUTH_ANDROID_ALLOW_NO_FCM=1; FCM disabled)"
else
  fail "missing $GS_JSON (never committed; download from Firebase Console for io.theuth.android).
        To build without FCM push support, re-run with THEUTH_ANDROID_ALLOW_NO_FCM=1"
fi

if [[ -n "${ANDROID_KEYSTORE:-}" ]]; then
  [[ -f "$ANDROID_KEYSTORE" ]] || fail "ANDROID_KEYSTORE file does not exist: $ANDROID_KEYSTORE"
  [[ -n "${ANDROID_KEYSTORE_PASSWORD:-}" && -n "${ANDROID_KEY_ALIAS:-}" && -n "${ANDROID_KEY_PASSWORD:-}" ]] || \
    fail "ANDROID_KEYSTORE is set, so ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD are all required"
  export ANDROID_KEYSTORE ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_ALIAS ANDROID_KEY_PASSWORD
  echo "    ok: release upload keystore ($ANDROID_KEYSTORE, alias $ANDROID_KEY_ALIAS)"
elif [[ "$DEBUG" != "1" ]]; then
  echo "    warn: ANDROID_KEYSTORE not set — release output will be unsigned (set ANDROID_KEYSTORE* in .env.signing for Play)"
fi

echo "==> [2/3] Android project (gen/android)"
[[ -f "$ANDROID_DIR/app/build.gradle.kts" ]] || fail "missing committed $ANDROID_DIR/app/build.gradle.kts
    (the Android project is in git; do not tauri android init over it)"
if [[ "${THEUTH_SKIP_BUN_INSTALL:-0}" != "1" ]]; then
  (cd "$DESKTOP/ui" && bun install)
fi
if [[ "${THEUTH_SKIP_TS_BINDINGS:-0}" != "1" ]]; then
  just ts-desktop
fi
echo "    ok: $ANDROID_DIR"

echo "==> [3/3] tauri android build (format=$FORMAT, target=$TARGET, debug=$DEBUG, version=$VERSION)"
TAURI_ARGS=(
  --config tauri.android.conf.json
  "--$FORMAT"
)
if [[ "$DEBUG" == "1" ]]; then
  TAURI_ARGS+=(--debug)
fi
if [[ "$TARGET" != "all" ]]; then
  TAURI_ARGS+=(--target "$TARGET")
fi
if [[ "${CI:-}" == "true" || "${CI:-}" == "1" ]]; then
  TAURI_ARGS+=(--ci)
fi
(cd "$DESKTOP" && TAURI_FRONTEND_PATH=ui cargo tauri android build "${TAURI_ARGS[@]}")

ARTIFACT="$(find "$ANDROID_DIR/app/build/outputs" -name "*.$FORMAT" -type f | sort | head -1 || true)"
[[ -n "$ARTIFACT" && -f "$ARTIFACT" ]] || fail "no .$FORMAT produced under $ANDROID_DIR/app/build/outputs"

echo
echo "done:"
echo "  artifact: $ARTIFACT"
echo "  version:  $VERSION"
echo "  target:   $TARGET"
echo "  format:   $FORMAT"
if [[ -f "$GS_JSON" ]]; then
  echo "  fcm:      enabled (google-services.json present)"
else
  echo "  fcm:      disabled (built with THEUTH_ANDROID_ALLOW_NO_FCM=1)"
fi
