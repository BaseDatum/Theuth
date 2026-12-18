#!/usr/bin/env bash
# Build the lite `t` (headless nodes: desktop-only subsystems compiled out, symbols stripped) and pack its
# CLI tarball beside the full one:
#
#   cargo build --release --no-default-features --features lite -p theuth   (the full build's target dir)
#   strip                                                                    (post-link; see below)
#   → target/release/dist/theuth_<ver>_lite-<os>-<arch>.tar.gz   (entries `t` + the app parser helper,
#     the same layout as the full CLI tarball, so every updater unpacks it; unsigned — release-s3.sh signs)
#
# Design 253 row 1.2: lite is built with the plain `release` profile, right after the full release build
# and in the same target dir, so every unit whose features match the full build's is already compiled
# (sccache and Cargo's fingerprints both hit) and only the units lite's feature set changes are rebuilt.
# The old `release-lite` profile (thin LTO, strip in the profile) shared nothing with the full build and
# spent 59-70 minutes per platform in an LTO link no cache can store. Stripping after the link, instead of
# `strip = "symbols"` in a profile, keeps the compile units identical to the full build's. `strip -x`
# (macOS) and `strip --strip-all` (Linux) are what rustc's `strip = "symbols"` runs/asks the linker for.
#
# The lite build overwrites the top-level `t` in the target dir (both builds produce `t`), so it runs after
# the full `t` has been staged: package-macos.sh / stage-linux.sh copy it out first. The stripped lite `t`
# is kept at $TARGET_DIR/release/lite-bin/t.
#
# release-s3.sh publishes each lite tarball it finds under the manifest key `cli-lite-<os>-<arch>`,
# which only a lite `t` reads (crates/update `Flavor`); `THEUTH_FLAVOR=lite theuth-install.sh` installs it.
#
# Stages (THEUTH_LITE_STAGE; 253 row 1.6 — CI compiles in one job and signs in another):
#   all      (default) build, then package
#   build    cargo build + strip → $TARGET_DIR/release/lite-bin/t (no signing, no tarball)
#   package  codesign (macOS) + tarball from an existing $TARGET_DIR/release/lite-bin/t (no compile)
#
# Env:
#   THEUTH_LITE_STAGE      all | build | package (default all)
#   THEUTH_SIGN_IDENTITY   macOS: codesign identity for `t` (hardened runtime); default ad-hoc "-"
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=app-parser-env.sh
source "$ROOT/scripts/app-parser-env.sh"

STAGE="${THEUTH_LITE_STAGE:-all}"
case "$STAGE" in
  all | build | package) ;;
  *) echo "error: THEUTH_LITE_STAGE must be all, build or package (got '$STAGE')" >&2; exit 1 ;;
esac

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
VERSION="$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[] | select(.name=="theuth") | .version')"
KEY="$(uname -s | tr '[:upper:]' '[:lower:]' | sed s/darwin/macos/)-$(uname -m | sed s/arm64/aarch64/)"
DIST="target/release/dist"
LITE="$TARGET_DIR/release/lite-bin/t"
OUT="$TARGET_DIR/lite-out"
TGZ="$DIST/theuth_${VERSION}_lite-${KEY}.tar.gz"

check_lite() {
  [[ "$("$1" --version 2>&1)" == *"$VERSION"* ]] || { echo "error: $1 --version did not print $VERSION" >&2; exit 1; }
}

if [[ "$STAGE" != "package" ]]; then
  echo "==> [1/3] cargo build --release --no-default-features --features lite -p theuth ($KEY)"
  cargo build --locked --release --no-default-features --features lite -p theuth
  BUILT="$TARGET_DIR/release/t"
  check_lite "$BUILT"
  mkdir -p "$(dirname "$LITE")"
  install -m 755 "$BUILT" "$LITE"
  before="$(wc -c <"$LITE" | tr -d ' ')"
  if [[ "$KEY" == macos-* ]]; then
    strip -x "$LITE"
  else
    strip --strip-all "$LITE"
  fi
  check_lite "$LITE"
  echo "    stripped $LITE: $before → $(wc -c <"$LITE" | tr -d ' ') bytes"
  if [[ "$STAGE" == "build" ]]; then
    echo "done (THEUTH_LITE_STAGE=build): $LITE; THEUTH_LITE_STAGE=package signs and packs it"
    exit 0
  fi
else
  echo "==> [1/3] build skipped (THEUTH_LITE_STAGE=package): $LITE"
  [[ -x "$LITE" ]] || { echo "error: THEUTH_LITE_STAGE=package but $LITE does not exist" >&2; exit 1; }
  check_lite "$LITE"
fi

[[ -x "$HELPER_SRC" ]] || build_helper
check_helper "$HELPER_SRC"

rm -rf "$OUT" && mkdir -p "$OUT" "$DIST"
install -m 755 "$LITE" "$OUT/t"
install -m 755 "$HELPER_SRC" "$OUT/$HELPER"
if [[ "$KEY" == macos-* ]]; then
  # As package-macos.sh signs the full `t` (V8 needs its JIT entitlements under the hardened runtime).
  IDENTITY="${THEUTH_SIGN_IDENTITY:--}"
  TIMESTAMP_FLAG="--timestamp"; [[ "$IDENTITY" == "-" ]] && TIMESTAMP_FLAG="--timestamp=none"
  echo "==> [2/3] codesign (identity: $IDENTITY, hardened runtime)"
  codesign --force --options runtime $TIMESTAMP_FLAG --sign "$IDENTITY" -i io.theuth.mac.app-parser "$OUT/$HELPER"
  codesign --force --options runtime $TIMESTAMP_FLAG --sign "$IDENTITY" -i io.theuth.mac.t \
    --entitlements crates/desktop/entitlements.plist "$OUT/t"
else
  echo "==> [2/3] codesign skipped ($KEY)"
fi

echo "==> [3/3] $TGZ"
rm -f "$TGZ"
COPYFILE_DISABLE=1 tar --no-xattrs -czf "$TGZ" -C "$OUT" t "$HELPER"
FULL="$DIST/theuth_${VERSION}_${KEY}.tar.gz"
if [[ -f "$FULL" ]]; then
  echo "    lite $(wc -c <"$TGZ" | tr -d ' ') bytes vs full $(wc -c <"$FULL" | tr -d ' ') bytes"
fi
ls -lh "$TGZ"
