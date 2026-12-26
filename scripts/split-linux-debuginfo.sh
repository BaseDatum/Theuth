#!/usr/bin/env bash
# Split standalone debuginfo out of an unstripped Linux ELF binary and produce a stripped copy
# linked back to it via `.gnu_debuglink` (T-854).
#
# Usage:
#   scripts/split-linux-debuginfo.sh <unstripped-bin> <stripped-out> <debug-out>
#
# Why this script exists:
#   - Rust's `strip = "symbols"` on Linux ELF passes `-Wl,--strip-all` at link time, discarding
#     `.symtab` and `.debug_*` before any post-link tool can extract them.
#   - `split-debuginfo = "packed"` on Linux produces a `.dwp` file that depends on skeleton DWARF
#     units staying in the binary, which `--strip-all` removes.
#   - Leaving `<unstripped-bin>` untouched avoids mutating Cargo's hardlinked target artifact, so
#     subsequent `cargo build --release -p theuth` calls (e.g. stage-linux.sh after package-linux.sh)
#     stay fresh and both desktop bundles and the CLI tarball ship the exact same stripped `t`.
#
# Env:
#   OBJCOPY   override objcopy binary (default: objcopy)
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <unstripped-bin> <stripped-out> <debug-out>" >&2
  exit 2
fi

UNSTRIPPED="$1"
STRIPPED_OUT="$2"
DEBUG_OUT="$3"
OBJCOPY="${OBJCOPY:-objcopy}"

[[ -f "$UNSTRIPPED" ]] || { echo "error: unstripped binary not found: $UNSTRIPPED" >&2; exit 1; }
command -v "$OBJCOPY" >/dev/null 2>&1 || { echo "error: $OBJCOPY not found on PATH" >&2; exit 1; }

mkdir -p "$(dirname "$STRIPPED_OUT")" "$(dirname "$DEBUG_OUT")"

# 1. Extract `.symtab` + `.debug_*` (and `.note.gnu.build-id`) BEFORE stripping.
"$OBJCOPY" --only-keep-debug "$UNSTRIPPED" "$DEBUG_OUT"
chmod 0644 "$DEBUG_OUT"

# 2. Strip into a separate file (never mutate `<unstripped-bin>`, and avoid copying the full
# unstripped binary first) and attach `.gnu_debuglink` (basename + CRC32).
TMP_OUT="${STRIPPED_OUT}.tmp.$$"
trap 'rm -f "$TMP_OUT"' EXIT
"$OBJCOPY" --strip-all "$UNSTRIPPED" "$TMP_OUT"
"$OBJCOPY" --add-gnu-debuglink="$DEBUG_OUT" "$TMP_OUT"
chmod 0755 "$TMP_OUT"
mv -f "$TMP_OUT" "$STRIPPED_OUT"
trap - EXIT

size_of() { stat -c%s "$1" 2>/dev/null || stat -f%z "$1"; }
BEFORE="$(size_of "$UNSTRIPPED")"
AFTER="$(size_of "$STRIPPED_OUT")"
DBG="$(size_of "$DEBUG_OUT")"
echo "split-linux-debuginfo: unstripped=${BEFORE}B stripped=${AFTER}B debug=${DBG}B -> $STRIPPED_OUT + $DEBUG_OUT"
