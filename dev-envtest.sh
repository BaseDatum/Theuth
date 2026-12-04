#!/usr/bin/env bash
# Run the feat/workspaces-environments build beside the production theuth, fully isolated:
# - own data dir (default ~/.theuth-envtest), own engine on a free port, vault key in a file (no keychain)
# - own Tauri identifier (separate window state + webview storage, so real Spaces layouts are untouched)
# - THEUTH_NO_COMPANION=1: never launches or quits the production companion app
# - never pair it with your mesh: it would replicate the test vault/sessions to your real engines
set -euo pipefail
ROOT="$(cd "$(dirname "$0")" && pwd)"
PORT="${THEUTH_DEV_PORT:-1431}"
export THEUTH_DATA_DIR="${THEUTH_DATA_DIR:-$HOME/.theuth-envtest}"
mkdir -p "$THEUTH_DATA_DIR"
if [ ! -f "$THEUTH_DATA_DIR/config.yaml" ]; then
  printf 'secrets:\n  key_store: file\n' > "$THEUTH_DATA_DIR/config.yaml"
fi
unset THEUTH_RPC__LISTEN
CONFIG_JSON=$(cat <<EOF
{
  "productName": "theuth-envtest",
  "identifier": "io.theuth.mac.envtest",
  "build": {
    "devUrl": "http://localhost:${PORT}",
    "beforeDevCommand": "bun run dev -- --port ${PORT} --strictPort"
  },
  "app": { "trayIcon": { "tooltip": "theuth (envtest)" } }
}
EOF
)
cd "${ROOT}/crates/desktop"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/env232-target/joint}"
export TAURI_FRONTEND_PATH="ui"
export THEUTH_BIN="${THEUTH_BIN:-${CARGO_TARGET_DIR}/debug/t}"
export THEUTH_NO_COMPANION=1
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"
exec cargo tauri dev --config "${CONFIG_JSON}" "$@"
