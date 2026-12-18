#!/usr/bin/env bash
# Fail when a non-binary crate takes the workspace (product) version (design 253, row 0.1).
#
# `[workspace.package].version` is the product version: `scripts/bump-version.sh` moves it on
# every release. A crate with `version.workspace = true` gets a new CARGO_PKG_VERSION on every
# bump, so it and everything above it miss every compilation cache. Only the binaries that
# ship carry it; libraries keep a literal frozen version and read the product version at run
# time through `platform::version::get()` (each binary calls `platform::version::set` in main).
#
#   just check-frozen-versions
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# The crates (directory names under crates/) that ship as the product and carry its version.
BINARIES=(
  theuth             # `t`
  desktop            # the Tauri app (macOS bundle, iOS CFBundleShortVersionString)
  relay              # theuth-relay
  netcapd            # theuth-netcapd (its hello reports the product version)
  tauri-plugin-call  # Tauri plugins are versioned with the app that bundles them
  tauri-plugin-ink
  tauri-plugin-push
)

is_binary() {
  local d="$1" b
  for b in "${BINARIES[@]}"; do
    [[ "$d" == "$b" ]] && return 0
  done
  return 1
}

bad=()
for manifest in crates/*/Cargo.toml; do
  dir="${manifest#crates/}"
  dir="${dir%/Cargo.toml}"
  if grep -Eq '^[[:space:]]*version\.workspace[[:space:]]*=[[:space:]]*true' "$manifest" \
    || grep -Eq '^[[:space:]]*version[[:space:]]*=[[:space:]]*\{[[:space:]]*workspace[[:space:]]*=[[:space:]]*true' "$manifest"; then
    is_binary "$dir" || bad+=("$manifest")
  fi
done

if ((${#bad[@]})); then
  echo "error: these library crates take the workspace (product) version, so every release bump" >&2
  echo "rebuilds them and everything that depends on them (design 253, row 0.1):" >&2
  printf '  %s\n' "${bad[@]}" >&2
  echo "fix: replace \`version.workspace = true\` with" >&2
  echo "  version = \"2.49.2\"  # frozen: only the binaries carry the product version (platform::version)" >&2
  echo "and read the product version at run time with platform::version::get()." >&2
  exit 1
fi
echo "frozen versions: ok (${#BINARIES[@]} binary crates carry the product version)"
