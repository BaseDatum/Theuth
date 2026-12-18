#!/usr/bin/env bash
# 248 "Brief me" live proof: a branch-built `t` on an isolated data dir, a scripted fake model,
# three real attention items (2 approvals + 1 ask), one briefing walked over RPC.
#
#   scripts/briefme-proof/briefme-live-proof.sh                  # T_BIN must exist; builds nothing
#   KEEP=1 scripts/briefme-proof/briefme-live-proof.sh           # keep /tmp/briefme-dev afterwards
#
# Env: T_BIN (default ${CARGO_TARGET_DIR:-/tmp/briefme-proof-target}/debug/t),
#      BRIEFME_DATA_DIR (/tmp/briefme-dev), BRIEFME_RPC_LISTEN (127.0.0.1:17248),
#      BRIEFME_FAKE_PORT (18248), BRIEFME_OUT (/tmp/briefme-live), KEEP (0), RUST_LOG.
#
# Evidence: /tmp/briefme-live-proof.md (report), -steps.jsonl (every RPC step), -attention-before.json,
# -attention-after.json, -session-c.json, -engine.log, -theuth.log, -fake-model.jsonl.
# Prints PASS/FAIL lines; exit 0 only when every check passed.
#
# Never touches ~/.theuth or the owner's engine: every inherited THEUTH_* variable is unset, the
# engine gets its own data dir, RPC port, file-keyed vault and loopback-only mesh.
set -u -o pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
KEEP=${KEEP:-0}
DATA_DIR=${BRIEFME_DATA_DIR:-/tmp/briefme-dev}
RPC_LISTEN=${BRIEFME_RPC_LISTEN:-127.0.0.1:17248}
RPC_PORT=${RPC_LISTEN##*:}
FAKE_PORT=${BRIEFME_FAKE_PORT:-18248}
OUT=${BRIEFME_OUT:-/tmp/briefme-live}
T_BIN=${T_BIN:-${CARGO_TARGET_DIR:-/tmp/briefme-proof-target}/debug/t}
MODEL=briefme/fake-1
BUILD_CMD='CARGO_TARGET_DIR=/tmp/briefme-proof-target CARGO_BUILD_JOBS=4 cargo build -p theuth --bin t'
ENGINE_PID=""
FAKE_PID=""
CREATED_DIR=0

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
die() { log "ABORT: $*"; exit 2; }

# ---- isolation from the owner's engine ------------------------------------------------------
# Shells started from the theuth app inherit THEUTH_RPC__LISTEN (the real engine's port) and
# friends; any of them would point this engine at the owner's setup.
for v in $(compgen -e); do
  case $v in THEUTH_*) unset "$v" ;; esac
done

phys() { # physical path of $1, or of its parent + basename when $1 does not exist yet
  local parent
  if [ -d "$1" ]; then (cd -P "$1" && pwd); return; fi
  if ! parent=$(cd -P "$(dirname "$1")" 2>/dev/null && pwd); then parent=$(dirname "$1"); fi
  printf '%s/%s\n' "$parent" "$(basename "$1")"
}
OWNER_HOME=$(phys "$HOME/.theuth")
case "$(phys "$DATA_DIR")/" in
  "$OWNER_HOME/"*) die "data dir $DATA_DIR is (under) the owner's ~/.theuth" ;;
esac
case "$DATA_DIR/" in
  "$HOME/.theuth/"*) die "data dir $DATA_DIR is (under) the owner's ~/.theuth" ;;
esac

port_busy() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

# ---- prerequisites --------------------------------------------------------------------------
if [ ! -x "$T_BIN" ]; then
  log "no engine binary at $T_BIN"
  log "build it first (from the worktree root):"
  printf '  %s\n' "$BUILD_CMD" >&2
  exit 2
fi
for b in python3 curl; do command -v "$b" >/dev/null || die "missing $b"; done
pgrep -f -- "--data-dir $DATA_DIR" >/dev/null && die "an engine already runs on $DATA_DIR; stop it first"
port_busy "$RPC_PORT" && die "something already listens on 127.0.0.1:$RPC_PORT (BRIEFME_RPC_LISTEN); not starting next to it"
port_busy "$FAKE_PORT" && die "something already listens on 127.0.0.1:$FAKE_PORT (BRIEFME_FAKE_PORT)"

if [ -e "$DATA_DIR" ]; then
  if [ "$DATA_DIR" = /tmp/briefme-dev ]; then
    rm -rf /tmp/briefme-dev
  elif [ -n "$(ls -A "$DATA_DIR" 2>/dev/null)" ]; then
    die "$DATA_DIR exists and is not empty; only /tmp/briefme-dev is wiped automatically"
  fi
fi
mkdir -p "$DATA_DIR/work" || die "cannot create $DATA_DIR"
CREATED_DIR=1

# ---- cleanup: only what this script started -------------------------------------------------
# shellcheck disable=SC2329 # invoked by the EXIT trap
cleanup() {
  local rc=$?
  [ -f "$DATA_DIR/engine.log" ] && cp "$DATA_DIR/engine.log" "$OUT-engine.log"
  [ -f "$DATA_DIR/fake-model.jsonl" ] && cp "$DATA_DIR/fake-model.jsonl" "$OUT-fake-model.jsonl"
  if compgen -G "$DATA_DIR/logs/theuth.log*" >/dev/null; then cat "$DATA_DIR"/logs/theuth.log* >"$OUT-theuth.log"; fi
  if [ -n "$ENGINE_PID" ] && kill -0 "$ENGINE_PID" 2>/dev/null; then
    kill -TERM "$ENGINE_PID" 2>/dev/null
    for _ in $(seq 1 75); do kill -0 "$ENGINE_PID" 2>/dev/null || break; sleep 0.2; done
    if kill -0 "$ENGINE_PID" 2>/dev/null; then
      log "engine $ENGINE_PID ignored SIGTERM for 15 s; SIGKILL"
      kill -KILL "$ENGINE_PID" 2>/dev/null
    fi
  fi
  [ -n "$FAKE_PID" ] && kill "$FAKE_PID" 2>/dev/null
  if [ "$CREATED_DIR" = 1 ] && [ "$KEEP" != 1 ]; then
    if [ "$DATA_DIR" = /tmp/briefme-dev ]; then rm -rf /tmp/briefme-dev; else log "left $DATA_DIR in place (only /tmp/briefme-dev is removed)"; fi
  elif [ "$KEEP" = 1 ]; then
    log "KEEP=1: data dir kept at $DATA_DIR"
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# ---- fake model -------------------------------------------------------------------------------
python3 "$HERE/briefme-fake-model.py" --port "$FAKE_PORT" --log "$DATA_DIR/fake-model.jsonl" \
  --work "$DATA_DIR/work" --model "${MODEL#*/}" >"$DATA_DIR/fake-model.out" 2>&1 &
FAKE_PID=$!
for _ in $(seq 1 50); do curl -sf "http://127.0.0.1:$FAKE_PORT/v1/models" >/dev/null && break; sleep 0.1; done
curl -sf "http://127.0.0.1:$FAKE_PORT/v1/models" >/dev/null || die "fake model did not come up; see $DATA_DIR/fake-model.out"
log "fake model on 127.0.0.1:$FAKE_PORT (pid $FAKE_PID)"

# ---- engine config ----------------------------------------------------------------------------
# Keys (all from crates/theuth/src/main.rs DEFAULT_CONFIG unless noted):
#   agent.model / status_tool / auto_title / suggestions / knowledge.harvest_every  main.rs:1166-1205
#                                 (fields: crates/agent/src/lib.rs:5533-5539)
#   agent.runtime_only            crates/agent/src/lib.rs:5547 (false: every tool is a direct tool,
#                                 so `shell` is offered to the model, not only `python`)
#   tools.policy                  main.rs:1608-1612 (`shell` is Risk::Destructive, shell.rs:272 → ask)
#   tools.approval_ux             main.rs:1614-1619, crates/tools/src/lib.rs:884-892,855 (no explainer calls, no grouping)
#   tools.login_path              crates/tools/src/lib.rs:969 (no login-shell PATH probe)
#   secrets.key_store: file       main.rs:1630 (no Keychain item)
#   rpc.listen                    main.rs:1634-1635
#   briefing.*                    main.rs:1448-1457, crates/briefing/src/lib.rs:47-90 (BriefingConfig);
#                                 walk_when_you_can: never → the walk ends after the stopped lane
#   knowledge.enabled / dreaming.enabled  main.rs:1208-1209, 1555 (no background model calls)
#   decision.enabled: false       main.rs:1486-1489 (keyword classifier, deterministic; no oracle on asks)
#   mesh.relay/discovery/name/bind  main.rs:1340-1344 (loopback only, never dials out)
cat >"$DATA_DIR/config.yaml" <<EOF
# 248 Brief me live proof (scripts/briefme-proof/briefme-live-proof.sh) — isolated dev engine.
agent:
  model: $MODEL
  runtime_only: false
  auto_title: false
  suggestions: false
  status_tool: false
  knowledge:
    harvest_every: 0

tools:
  policy:
    read_only: allow
    mutating: ask
    destructive: ask
  login_path: false
  approval_ux:
    group_similar: false
    explain_mode: "off"

secrets:
  key_store: file

rpc:
  listen: $RPC_LISTEN

briefing:
  enabled: true
  polish: false
  undo_ms: 5000
  skip_overview: false
  walk_when_you_can: never

knowledge:
  enabled: false

decision:
  enabled: false

dreaming:
  enabled: false

mesh:
  relay: none
  discovery: false
  name: briefme-proof
  bind: 127.0.0.1:0

slack:
  enabled: false
signal:
  enabled: false
EOF

# Keyless local custom provider (crates/agent/src/providers.rs:78-97 `Entry`, :173 `load`: a
# loopback base_url needs no vault key). models.json is the user catalog file the provider listing
# writes (providers.rs:355-450, models::Provider/Model); pre-written so `briefme/fake-1` resolves
# even before `refresh_provider_models` runs. Verified on the integration run: the engine boots on
# `agent.model: briefme/fake-1`, `refresh_provider_models ["briefme"]` lists it and `set_model` takes it.
# The context window is 1M because the fake model reads nothing: with `runtime_only: false` every tool
# is direct and the preflight estimates ~194k prompt tokens, over a 128k window ("prompt is too long").
cat >"$DATA_DIR/providers.yaml" <<EOF
briefme:
  base_url: http://127.0.0.1:$FAKE_PORT/v1/
  owns_key: false
EOF
cat >"$DATA_DIR/models.json" <<EOF
{
  "briefme": {
    "id": "briefme",
    "name": "briefme",
    "env": [],
    "local": true,
    "models": {
      "${MODEL#*/}": {
        "id": "${MODEL#*/}",
        "name": "${MODEL#*/}",
        "limit": { "context": 1000000, "output": 8192, "source": "user" },
        "tool_call": true
      }
    }
  }
}
EOF

# ---- engine -----------------------------------------------------------------------------------
# `--headless` = no TUI, implies `--serve` (crates/theuth/src/main.rs:49-53); `--data-dir` main.rs:42-44.
RUST_LOG=${RUST_LOG:-info,briefing=debug} "$T_BIN" --headless --data-dir "$DATA_DIR" >"$DATA_DIR/engine.log" 2>&1 &
ENGINE_PID=$!
log "engine pid $ENGINE_PID on $RPC_LISTEN, data dir $DATA_DIR ($("$T_BIN" --version 2>/dev/null || echo "t ?"))"
up=0
for _ in $(seq 1 180); do
  kill -0 "$ENGINE_PID" 2>/dev/null || { log "engine exited during startup:"; tail -40 "$DATA_DIR/engine.log" >&2; exit 1; }
  if python3 "$HERE/briefme-live-drive.py" ping --port "$RPC_PORT" --data-dir "$DATA_DIR"; then up=1; break; fi
  sleep 0.5
done
[ "$up" = 1 ] || { log "engine RPC not answering on $RPC_LISTEN after 90 s:"; tail -40 "$DATA_DIR/engine.log" >&2; exit 1; }
log "engine RPC up"

# ---- drive ------------------------------------------------------------------------------------
python3 "$HERE/briefme-live-drive.py" run --port "$RPC_PORT" --data-dir "$DATA_DIR" --out "$OUT" --model "$MODEL"
rc=$?
log "report: $OUT-proof.md (exit $rc)"
exit "$rc"
