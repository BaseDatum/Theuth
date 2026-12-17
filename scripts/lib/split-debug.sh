# shellcheck shell=bash
# Linux split debug info for the release binaries (docs/update-setup.md §10). Release binaries ship stripped
# (Cargo.toml [profile.release]); on Linux rustc's strip would take the DWARF with the symbols, so the Linux
# packaging scripts source this before their first `cargo build --release` (the same env for every release
# build of the tree, so a later build stays fresh) and split each shipped binary themselves:
#   objcopy --only-keep-debug           → $LINUX_DEBUG_DIR/<name>.debug (line tables + symbol table)
#   objcopy --strip-all, --add-gnu-debuglink → the shipped binary, naming <name>.debug (and its CRC), so
#     Rust's std backtrace, gdb and lldb load the file when it sits beside the binary.
# Needs `size_of` (lib/common.sh) and binutils.
export CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off
# .cargo/config.toml gives aarch64 Linux `-C split-debuginfo=unpacked` (for the debug test links), which beats
# the profile and would leave the DWARF in .dwo files under target/: keep its other flag, drop that one.
[[ "$(uname -m)" != aarch64 ]] || export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-feature=+fp16"
LINUX_DEBUG_DIR="target/release/debug-linux"

build_id() { readelf -n "$1" 2>/dev/null | awk '/Build ID/ {print $3}'; }

# split_debug <src> <dst>: <dst> = <src> stripped and debuglinked to $LINUX_DEBUG_DIR/<basename src>.debug,
# which is (re)written from <src> unless it already holds <src>'s build id (stage-linux.sh re-splits the
# `t` package-linux.sh split, relinked to the same bytes). <dst> may be <src>.
split_debug() {
  local src="$1" dst="$2" dbg tmp before id
  dbg="$LINUX_DEBUG_DIR/$(basename "$src").debug"
  grep -q '\.debug_line' < <(readelf -S --wide "$src") \
    || { echo "error: $src carries no .debug_line (stripped already, or built without scripts/lib/split-debug.sh's env)" >&2; exit 1; }
  before="$(size_of "$src")"
  id="$(build_id "$src")"
  mkdir -p "$LINUX_DEBUG_DIR"
  [[ -n "$id" && -f "$dbg" && "$(build_id "$dbg")" == "$id" ]] || objcopy --only-keep-debug "$src" "$dbg"
  tmp="$(mktemp "$dst.XXXXXX")"
  objcopy --strip-all "$src" "$tmp"
  objcopy --add-gnu-debuglink="$dbg" "$tmp"
  chmod 755 "$tmp"
  mv -f "$tmp" "$dst"
  echo "    $(basename "$src"): $before → $(size_of "$dst") bytes stripped (build id $id); $(size_of "$dbg") bytes in $dbg"
}

# pack_debug <version> <arch>: every .debug file split so far → target/release/dist-debug/theuth_<ver>_linux-<arch>-debug.tar.xz,
# unless the archive is newer than all of them. xz -6: with line tables for every crate the 3.4 GB of
# aarch64 .debug files packed to 366 MB, with gzip to 575 MB.
pack_debug() {
  local txz="target/release/dist-debug/theuth_${1}_linux-${2}-debug.tar.xz"
  if [[ -f "$txz" && -z "$(find "$LINUX_DEBUG_DIR" -name '*.debug' -newer "$txz")" ]]; then
    echo "    debug info: $txz up to date"
    return
  fi
  mkdir -p "$(dirname "$txz")"
  tar -cf - -C "$LINUX_DEBUG_DIR" . | xz -T0 -6 > "$txz"
  echo "    debug info: $txz ($(size_of "$txz") bytes: $(cd "$LINUX_DEBUG_DIR" && echo *.debug))"
}
