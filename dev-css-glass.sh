#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
PORT="${THEUTH_DEV_PORT:-1429}"

# Side-by-side safety with the running production /Applications/theuth.app:
# - Distinct Tauri identifier (`io.theuth.mac.cssglassdev`) isolates Tauri app config / window-state.
# - Distinct Vite port (1429 by default; override with THEUTH_DEV_PORT) avoids colliding with 1420 / 1428.
# - THEUTH_NO_COMPANION=1 prevents probing/launching/terminating the production app's Theuth Companion.app on quit.
# - VITE_GLASS_DEFAULT=on turns CSS Liquid Glass on by default for this dev build when localStorage has no saved
#   preference (shipped builds without VITE_GLASS_DEFAULT stay off by default).
# - Engine reuse: with default THEUTH_DATA_DIR (~/.theuth), launch.rs probes ~/.theuth/engine.json and attaches
#   as a second client (owned=false) so real sessions appear without spawning a second engine or shutting it down
#   on quit. To run against an isolated scratch engine instead, invoke with:
#     THEUTH_DATA_DIR=/tmp/theuth-cssglass-data ./dev-css-glass.sh

CONFIG_JSON=$(cat <<EOF
{
  "productName": "theuth-cssglass-dev",
  "identifier": "io.theuth.mac.cssglassdev",
  "build": {
    "devUrl": "http://localhost:${PORT}",
    "beforeDevCommand": "bun run dev -- --port ${PORT} --strictPort"
  },
  "app": {
    "trayIcon": {
      "tooltip": "theuth (CSS Glass Dev)"
    }
  }
}
EOF
)

cd "${ROOT}/crates/desktop"
export TAURI_FRONTEND_PATH="ui"
export THEUTH_BIN="${THEUTH_BIN:-${ROOT}/target/debug/t}"
export THEUTH_NO_COMPANION="${THEUTH_NO_COMPANION:-1}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"
export VITE_GLASS_DEFAULT="${VITE_GLASS_DEFAULT:-on}"

exec cargo tauri dev --config "${CONFIG_JSON}" "$@"
