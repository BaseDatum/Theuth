#!/usr/bin/env bash
set -euo pipefail

# Design 238 "desk streams" — isolated live multi-scenario trial harness.
#
# Never touches ~/.theuth or any running theuth instance.
# Never deletes TRIAL_DIR; prints TRIAL_DIR at the end for the orchestrator to inspect.
#
# Usage:
#   GOOGLE_API_KEY="<key>" bash /tmp/desk-fork/trial/trial.sh [--scenario base|three|sharedfile|long|restart]
# Smoke test (no real key — verifies boot, agent loading, seeding attempt, scenario flow, dump, shutdown):
#   GOOGLE_API_KEY=invalid bash /tmp/desk-fork/trial/trial.sh --scenario base

SCENARIO="${TRIAL_SCENARIO:-base}"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --scenario)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --scenario requires a value (base|three|sharedfile|long|restart)" >&2
        exit 2
      fi
      SCENARIO="$2"
      shift 2
      ;;
    --scenario=*)
      SCENARIO="${1#--scenario=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--scenario base|three|sharedfile|long|restart]"
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      echo "Usage: $0 [--scenario base|three|sharedfile|long|restart]" >&2
      exit 2
      ;;
  esac
done

case "$SCENARIO" in
  base|three|sharedfile|long|restart) ;;
  *)
    echo "ERROR: invalid --scenario '$SCENARIO' (expected: base|three|sharedfile|long|restart)" >&2
    exit 2
    ;;
esac

DESK_STREAMS=2
if [[ "$SCENARIO" == "three" ]]; then
  DESK_STREAMS=3
fi

T_BIN="${T_BIN:-/Users/sky/Develop/skymoore/theuth-238/target/debug/t}"
TRIAL_MODEL="${TRIAL_MODEL:-google/gemini-3.5-flash}"
TRIAL_TIMEOUT_SECS="${TRIAL_TIMEOUT_SECS:-900}"
TRIAL_WARMUP_TIMEOUT_SECS="${TRIAL_WARMUP_TIMEOUT_SECS:-240}"
TRIAL_CLOSE_WAIT_SECS="${TRIAL_CLOSE_WAIT_SECS:-180}"
TRIAL_SMOKE_WAIT_SECS="${TRIAL_SMOKE_WAIT_SECS:-25}"
DESIGN_DOC_PATH="/Users/sky/Develop/skymoore/theuth-238/docs/design/238-desk-streams.md"

if [[ ! -x "$T_BIN" ]]; then
  echo "ERROR: trial binary not found or not executable: $T_BIN" >&2
  exit 1
fi

# Pick a free loopback RPC port if TRIAL_PORT is unset; never use 7777 or any listening port.
if [[ -n "${TRIAL_PORT:-}" ]]; then
  if [[ "$TRIAL_PORT" == "7777" ]]; then
    echo "ERROR: TRIAL_PORT must never be 7777" >&2
    exit 1
  fi
  if lsof -iTCP:"$TRIAL_PORT" -sTCP:LISTEN >/dev/null 2>&1; then
    echo "ERROR: port $TRIAL_PORT is already in use; set TRIAL_PORT to a free port" >&2
    exit 1
  fi
else
  TRIAL_PORT="$(python3 - <<'PY'
import socket
for _ in range(50):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    if port != 7777 and port >= 1024:
        print(port)
        break
else:
    raise SystemExit("failed to find a free loopback port")
PY
)"
fi

# Scrub any inherited THEUTH_* env vars (e.g. THEUTH_RPC__LISTEN, THEUTH_DATA_DIR,
# THEUTH_SESSION_ID) so Figment env overrides never leak the host daemon's port or config.
for var in $(compgen -v THEUTH_ || true); do
  unset "$var"
done

# Never leak unrelated provider keys from the caller's environment into the isolated instance.
unset ANTHROPIC_API_KEY OPENAI_API_KEY OPENROUTER_API_KEY OPENCODE_API_KEY \
      XAI_API_KEY GROQ_API_KEY MISTRAL_API_KEY DEEPSEEK_API_KEY || true

# Provider key resolution:
# crates/agent/src/supervisor.rs::Auth::google_key checks:
#   vault "google" -> vault "gemini" -> GEMINI_API_KEY -> GOOGLE_API_KEY -> GOOGLE_GENERATIVE_AI_API_KEY
# crates/models/data/models.json ("google" provider) lists:
#   GOOGLE_API_KEY, GOOGLE_GENERATIVE_AI_API_KEY, GEMINI_API_KEY.
SMOKE_MODE=0
if [[ "${TRIAL_SMOKE:-0}" == "1" || -z "${GOOGLE_API_KEY:-}" || "${GOOGLE_API_KEY:-}" == "invalid" ]]; then
  SMOKE_MODE=1
fi

if [[ -n "${GOOGLE_API_KEY:-}" ]]; then
  export GOOGLE_API_KEY
  export GEMINI_API_KEY="$GOOGLE_API_KEY"
  export GOOGLE_GENERATIVE_AI_API_KEY="$GOOGLE_API_KEY"
else
  unset GOOGLE_API_KEY GEMINI_API_KEY GOOGLE_GENERATIVE_AI_API_KEY || true
fi

mkdir -p /tmp/desk-fork/trial
TRIAL_DIR="$(mktemp -d /tmp/desk-fork/trial/run.XXXX)"
TRIAL_WORK="$TRIAL_DIR/work"
REPORT_DIR="$TRIAL_DIR/report"
mkdir -p "$TRIAL_DIR/agents" "$TRIAL_WORK" "$REPORT_DIR/transcripts"

TRIAL_PID=""
PID_FILE="$TRIAL_DIR/engine.pid"
stop_engine() {
  local pid="${TRIAL_PID:-}"
  if [[ -s "$PID_FILE" ]]; then
    pid="$(cat "$PID_FILE" 2>/dev/null || true)"
  fi
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 20); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.5
    done
    if kill -0 "$pid" 2>/dev/null; then
      kill -9 "$pid" 2>/dev/null || true
    fi
    wait "$pid" 2>/dev/null || true
  fi
  rm -f "$PID_FILE" 2>/dev/null || true
}
trap stop_engine EXIT

cat > "$TRIAL_DIR/config.yaml" <<EOF
agent:
  model: ${TRIAL_MODEL}
  communication: true
  auto_title: false
  suggestions: false
  log:
    index: true

rpc:
  listen: 127.0.0.1:${TRIAL_PORT}

secrets:
  key_store: file

tools:
  approvals: false
  policy:
    read_only: allow
    mutating: allow
    destructive: ask

documents:
  sharing: disabled

mesh:
  relay: none
  discovery: false
  bind: 127.0.0.1:0
  nearby: false

link:
  enabled: false
nodes:
  enabled: false
a2a:
  enabled: false
signal:
  enabled: false
slack:
  enabled: false
telegram:
  enabled: false
schedule:
  enabled: false
update:
  enabled: false
dreaming:
  enabled: false
sandbox:
  enabled: false
plugins:
  enabled: false
autoresearch:
  enabled: false
decision:
  enabled: false
double:
  enabled: false
voice:
  enabled: false
talk:
  enabled: false
meeting:
  enabled: false
computer:
  enabled: false
browser:
  enabled: false
mcp_server:
  enabled: false

subsystems:
  meeting: off
  voice: off
  talk: off
  computer: off
  dreaming: off
  signal: off
  slack: off
  telegram: off
EOF

cat > "$TRIAL_DIR/agents/trial-desk.md" <<EOF
---
title: Trial Desk
model: ${TRIAL_MODEL}
memory: log
streams: ${DESK_STREAMS}
tools: mutating
---
You are the trial desk working inside ${TRIAL_WORK}.

When woken for a task:
1. Check the task out first with \`task_checkout\`.
2. Perform every requested step carefully inside ${TRIAL_WORK} (never modify files outside ${TRIAL_WORK}).
3. Record any requested decisions or constraints in the shared desk ledger using the \`ledger\` tool.
4. Move the task to \`review\` using \`task_move\` once done.

Rules:
- Never confuse your own work with passive \`<sibling ...>\` or \`<stream ...>\` notes.
- If you are a sibling stream (\`s1\`, \`s2\`, ...), never write the desk journal (\`roster/journal/trial-desk.md\`) — only stream 0 (\`s0\`) writes journals.
EOF

echo "[trial] TRIAL_DIR=$TRIAL_DIR"
echo "[trial] scenario=$SCENARIO streams=$DESK_STREAMS model=$TRIAL_MODEL port=$TRIAL_PORT smoke_mode=$SMOKE_MODE"

# Reusable helper script to launch (or relaunch after kill -9) the headless engine on $TRIAL_DIR.
# On macOS arm64, large unstripped debug binaries (~2 GB) can occasionally collide with the
# dyld shared cache under ASLR; retry a few times if that happens.
cat > "$TRIAL_DIR/launch_engine.sh" <<LAUNCH_EOF
#!/usr/bin/env bash
set -euo pipefail
T_BIN="$T_BIN"
TRIAL_DIR="$TRIAL_DIR"
PID_FILE="$PID_FILE"
MODE="\${1:-initial}"
READY=0
for launch_attempt in \$(seq 1 12); do
  attempt_log="\$TRIAL_DIR/engine.attempt.\${launch_attempt}.log"
  : > "\$attempt_log"
  if [[ "\$MODE" == "initial" && "\$launch_attempt" -eq 1 ]]; then
    : > "\$TRIAL_DIR/engine.log"
  fi
  THEUTH_DATA_DIR="\$TRIAL_DIR" \\
    "\$T_BIN" --data-dir "\$TRIAL_DIR" --headless \\
    </dev/null >> "\$attempt_log" 2>&1 &
  NEW_PID=\$!
  echo "\$NEW_PID" > "\$PID_FILE"

  DYLD_RETRY=0
  for _ in \$(seq 1 90); do
    if ! kill -0 "\$NEW_PID" 2>/dev/null; then
      if grep -q "dyld cache .* not loaded" "\$attempt_log" 2>/dev/null; then
        DYLD_RETRY=1
        break
      fi
      cat "\$attempt_log" >> "\$TRIAL_DIR/engine.log" 2>/dev/null || true
      echo "ERROR: headless engine exited prematurely; see \$TRIAL_DIR/engine.log" >&2
      tail -n 60 "\$TRIAL_DIR/engine.log" >&2 || true
      exit 1
    fi
    if [[ -s "\$TRIAL_DIR/token" && -s "\$TRIAL_DIR/engine.json" ]]; then
      if bun -e '
        const fs = require("fs");
        const dir = process.argv[1];
        const token = fs.readFileSync(\`\${dir}/token\`, "utf8").trim();
        const eng = JSON.parse(fs.readFileSync(\`\${dir}/engine.json\`, "utf8"));
        if (!eng.listen) process.exit(1);
        const ws = new WebSocket(\`ws://\${eng.listen}/?token=\${token}\`);
        const timer = setTimeout(() => { process.exit(1); }, 3000);
        ws.onopen = () => {
          ws.send(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tasks_list", params: [{}] }));
        };
        ws.onmessage = (ev) => {
          const msg = JSON.parse(typeof ev.data === "string" ? ev.data : new TextDecoder().decode(ev.data));
          if (msg.id === 1 && !msg.error) { clearTimeout(timer); ws.close(); process.exit(0); }
          if (msg.id === 1 && msg.error) { clearTimeout(timer); ws.close(); process.exit(1); }
        };
        ws.onerror = () => { clearTimeout(timer); process.exit(1); };
      ' "\$TRIAL_DIR" >/dev/null 2>&1; then
        READY=1
        break
      fi
    fi
    sleep 0.5
  done

  if [[ "\$READY" -eq 1 ]]; then
    # Preserve attempt log reference and also mirror into engine.log on stop/relaunch.
    echo "[trial] launch attempt \${launch_attempt} succeeded (pid=\$NEW_PID, log=\$attempt_log)" >> "\$TRIAL_DIR/engine.log"
    echo "\$NEW_PID"
    exit 0
  fi
  if [[ "\$DYLD_RETRY" -eq 1 ]]; then
    echo "[trial] macOS dyld shared-region ASLR collision on attempt \${launch_attempt}; retrying..." >&2
    continue
  fi
  cat "\$attempt_log" >> "\$TRIAL_DIR/engine.log" 2>/dev/null || true
  break
done

echo "ERROR: headless engine did not become RPC-ready within 45s" >&2
tail -n 60 "\$TRIAL_DIR/engine.log" >&2 || true
exit 1
LAUNCH_EOF
chmod +x "$TRIAL_DIR/launch_engine.sh"

TRIAL_PID="$("$TRIAL_DIR/launch_engine.sh" initial)"
echo "[trial] engine ready (pid=$TRIAL_PID)"

# Run the RPC driver:
# 1. Verify trial-desk agent loaded with memory=log and streams=2 via agent_get.
# 2. Seed history: 3 sequential warm-up tasks on trial-desk (each finishing before next starts)
#    and confirm the desk session has 25k+ tokens of history.
# 3. Create Task 1 (long: alpha poem + summary).
# 4. Wait until stream 0 is actively mid-turn on Task 1, then create Task 2 (beta + peer message + ledger).
# 5. Poll until both Task 1 and Task 2 leave todo/doing (or timeout / auth failure).
# 6. Keep the instance running until every stream session is archived and `<stream sN done>`
#    appears in stream 0's transcript, or 3 more minutes pass.
bun - \
  "$TRIAL_DIR" \
  "$TRIAL_WORK" \
  "$TRIAL_MODEL" \
  "$TRIAL_TIMEOUT_SECS" \
  "$TRIAL_WARMUP_TIMEOUT_SECS" \
  "$TRIAL_CLOSE_WAIT_SECS" \
  "$SMOKE_MODE" \
  "$TRIAL_SMOKE_WAIT_SECS" \
  "$DESIGN_DOC_PATH" \
  "$SCENARIO" \
  "$DESK_STREAMS" <<'BUN_EOF'
const fs = require("fs");
const path = require("path");
const { Database } = require("bun:sqlite");

const [
  trialDir,
  trialWork,
  trialModel,
  timeoutSecsRaw,
  warmupTimeoutSecsRaw,
  closeWaitSecsRaw,
  smokeModeRaw,
  smokeWaitRaw,
  designDocPath,
  scenario,
  expectedStreamsRaw,
] = process.argv.slice(2);
const timeoutMs = Number(timeoutSecsRaw) * 1000;
const warmupTimeoutMs = Number(warmupTimeoutSecsRaw) * 1000;
const closeWaitMs = Number(closeWaitSecsRaw) * 1000;
const smokeMode = smokeModeRaw === "1";
const smokeWaitMs = Number(smokeWaitRaw) * 1000;
const expectedStreams = Number(expectedStreamsRaw);

function readWsUrl() {
  const tok = fs.readFileSync(path.join(trialDir, "token"), "utf8").trim();
  const eng = JSON.parse(fs.readFileSync(path.join(trialDir, "engine.json"), "utf8"));
  return `ws://${eng.listen}/?token=${tok}`;
}
let wsUrl = readWsUrl();

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const activeTaskState = (st) => st === "todo" || st === "doing";

class RpcClient {
  constructor(url) {
    this.url = url;
    this.nextId = 1;
    this.pending = new Map();
  }
  async connect() {
    this.ws = new WebSocket(this.url);
    await new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error("WebSocket connect timeout")), 10000);
      this.ws.onopen = () => { clearTimeout(t); resolve(); };
      this.ws.onerror = (e) => { clearTimeout(t); reject(new Error(`WebSocket error: ${e}`)); };
    });
    this.ws.onmessage = (ev) => {
      const raw = typeof ev.data === "string" ? ev.data : new TextDecoder().decode(ev.data);
      let msg;
      try { msg = JSON.parse(raw); } catch { return; }
      if (msg && msg.id !== undefined && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(`RPC error (${msg.error.code}): ${msg.error.message}`));
        else resolve(msg.result);
      }
    };
  }
  call(method, params) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`RPC timeout for ${method}`));
      }, 30000);
      this.pending.set(id, {
        resolve: (v) => { clearTimeout(t); resolve(v); },
        reject: (e) => { clearTimeout(t); reject(e); },
      });
      this.ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    });
  }
  close() {
    try { this.ws.close(); } catch {}
  }
}

const AUTH_ERR_RE = /(API_KEY_INVALID|API key not valid|no API key|missing.*key|invalid.*api.?key|UNAUTHENTICATED|401 Unauthorized|403 Forbidden)/i;

function querySessionsDb(fn) {
  const dbPath = path.join(trialDir, "sessions.sqlite");
  if (!fs.existsSync(dbPath)) return null;
  let db;
  try {
    db = new Database(dbPath, { readonly: true });
    return fn(db);
  } catch {
    return null;
  } finally {
    try { if (db) db.close(); } catch {}
  }
}

function detectModelFailure(authOnly = false) {
  const dbHit = querySessionsDb((db) => {
    const errRows = db.query("SELECT text FROM errors").all();
    if (errRows.length > 0) {
      for (const r of errRows) {
        if (AUTH_ERR_RE.test(r.text || "")) {
          return `errors auth failure: ${(r.text || "").slice(0, 120)}`;
        }
      }
      if (!authOnly) return `sessions.sqlite errors=${errRows.length}`;
    }
    if (!authOnly) {
      const callRow = db.query(
        "SELECT COUNT(*) as c FROM model_calls WHERE status NOT IN ('ok', 'running', 'dispatched', 'pending', 'settled')"
      ).get();
      if (callRow && callRow.c > 0) return `model_calls non-ok=${callRow.c}`;
    }
    return null;
  });
  if (dbHit) return dbHit;
  try {
    const logDir = path.join(trialDir, "logs");
    if (fs.existsSync(logDir)) {
      for (const f of fs.readdirSync(logDir).sort()) {
        const txt = fs.readFileSync(path.join(logDir, f), "utf8");
        const m = txt.match(AUTH_ERR_RE);
        if (m) return `${f} matched: ${m[0]}`;
      }
    }
    const log = fs.readFileSync(path.join(trialDir, "engine.log"), "utf8");
    const m = log.match(AUTH_ERR_RE);
    if (m) return `engine.log matched: ${m[0]}`;
  } catch {}
  return null;
}

function deskStats() {
  return querySessionsDb((db) => {
    const desk = db.query("SELECT id FROM sessions WHERE desk = 'trial-desk' LIMIT 1").get();
    if (!desk) return null;
    const msgRow = db.query(
      "SELECT COUNT(*) AS cnt, MAX(seq) AS max_seq FROM messages WHERE session_id = ?"
    ).get(desk.id);
    const maxRow = db.query(
      "SELECT MAX(input_tokens) AS max_in, MAX(context_tokens) AS max_ctx, MAX(cache_read_tokens) AS max_cache " +
      "FROM model_calls WHERE owner_id = ?"
    ).get(desk.id);
    const callRow = db.query(
      "SELECT input_tokens, output_tokens, context_tokens, cache_read_tokens, status " +
      "FROM model_calls WHERE owner_id = ? AND input_tokens IS NOT NULL ORDER BY created_at DESC LIMIT 1"
    ).get(desk.id);
    return {
      desk_id: desk.id,
      message_count: msgRow?.cnt ?? 0,
      max_seq: msgRow?.max_seq ?? null,
      max_input_tokens: maxRow?.max_in ?? null,
      max_context_tokens: maxRow?.max_ctx ?? null,
      latest_input_tokens: callRow?.input_tokens ?? null,
      latest_context_tokens: callRow?.context_tokens ?? null,
      latest_cache_read_tokens: callRow?.cache_read_tokens ?? null,
      latest_call_status: callRow?.status ?? null,
    };
  });
}

function streamCloseSnapshot() {
  return querySessionsDb((db) => {
    const desk = db.query("SELECT id FROM sessions WHERE desk = 'trial-desk' LIMIT 1").get();
    const streams = db.query(
      "SELECT id, name, archived, stream_fork_seq, created_at FROM sessions WHERE kind = 'stream' ORDER BY created_at ASC"
    ).all();
    let doneNotes = [];
    let noteRows = [];
    if (desk) {
      const rows = db.query(
        "SELECT seq, body FROM messages WHERE session_id = ? AND (body LIKE '%<stream %done>%' OR body LIKE '%<sibling %') ORDER BY seq ASC"
      ).all(desk.id);
      for (const r of rows) {
        let parsed;
        try { parsed = JSON.parse(r.body); } catch { continue; }
        if (parsed.role !== "User") continue;
        const parts = Array.isArray(parsed.content)
          ? parsed.content
              .filter((p) => p && typeof p === "object" && "Text" in p)
              .map((p) => String(p.Text))
          : (typeof parsed.content === "string" ? [parsed.content] : []);
        const txt = parts.join("\n");
        const matched = txt.match(/<(?:sibling\s+[^\s>]+|stream\s+[^\s>]+\s+done)>[^\n]*/g) || [];
        if (matched.length > 0) {
          noteRows.push({ seq: r.seq, notes: matched });
        }
        for (const line of matched) {
          const m = line.match(/^<stream\s+([^\s>]+)\s+done>/);
          if (m) doneNotes.push({ seq: r.seq, stream: m[1], text: line });
        }
      }
    }
    const allArchived = streams.length > 0 && streams.every((s) => Number(s.archived) === 1);
    const allDoneLanded = streams.length > 0 && streams.every((s) =>
      doneNotes.some((n) => n.stream === s.name)
    );
    return {
      desk_id: desk?.id ?? null,
      streams,
      doneNotes,
      noteRows,
      allArchived,
      allDoneLanded,
    };
  });
}

let rpc = new RpcClient(wsUrl);
await rpc.connect();

// 1. Verify trial-desk agent is registered with memory=log and expected streams cap.
const agent = await rpc.call("agent_get", ["trial-desk"]);
fs.writeFileSync(path.join(trialDir, "report", "agent_check.json"), JSON.stringify(agent, null, 2));
if (agent.memory !== "log" || agent.streams !== expectedStreams) {
  throw new Error(
    `trial-desk agent config mismatch: memory=${agent.memory} streams=${agent.streams} (expected ${expectedStreams})`
  );
}
console.log(`[trial] Verified agent trial-desk: model=${agent.model} memory=${agent.memory} streams=${agent.streams}`);

const meta = {
  scenario,
  expected_streams: expectedStreams,
  model: trialModel,
  smoke_mode: smokeMode,
  warmups: [],
  seed_status: "pending",
  seed_desk_stats: null,
  seed_max_input_tokens: null,
  seed_reached_25k_tokens: false,
  task1_id: null,
  task2_id: null,
  task3_id: null,
  task4_id: null,
  scenario_task_ids: [],
  desk_stats_before_task1: null,
  desk_stats_at_task2_create: null,
  max_observed_running: 0,
  concurrency_samples: [],
  tasks_stop_reason: null,
  close_wait_outcome: "not_started",
  close_wait_elapsed_secs: 0,
  notes_persisted_to_s0_after_close: 0,
  followup_task_id: null,
  followup_start_seq: null,
  followup_status: "not_started",
};

// 2. SEED HISTORY: 3 sequential warm-up tasks on trial-desk (each finishes + desk idle before next starts).
const warmupSpecs = [
  {
    name: "warmup-1",
    title: "Warm-up 1: Read design 238 and summarize into work/notes.md",
    brief: [
      `Complete these steps in order (never edit any file outside ${trialWork}):`,
      `1. Check out this task with task_checkout.`,
      `2. Read ${designDocPath} (read-only) with read_file.`,
      `3. Write a thorough summary (~35-45 lines covering Decisions S1-S8, §3.1-§3.5, and the Risks table) to ${trialWork}/notes.md using write_file.`,
      `4. Move this task to review with task_move.`,
    ].join("\n"),
    done_when: "work/notes.md summarizes docs/design/238-desk-streams.md and task is moved to review",
  },
  {
    name: "warmup-2",
    title: "Warm-up 2: Write work/glossary.md with 10 terms from design 238",
    brief: [
      `Complete these steps in order:`,
      `1. Check out this task with task_checkout.`,
      `2. Using your knowledge of design 238 (and ${trialWork}/notes.md if helpful), write ${trialWork}/glossary.md containing 10 clearly defined terms from design 238 (for example: stream, stream 0 / trunk, continuous merging, task checkout, desk-level ledger, sibling note, passive tail unit, log mode, stream_fork_seq, journal rule).`,
      `3. Move this task to review with task_move.`,
    ].join("\n"),
    done_when: "work/glossary.md has 10 defined terms and task is moved to review",
  },
  {
    name: "warmup-3",
    title: "Warm-up 3: Record two ledger decisions and one constraint",
    brief: [
      `Complete these steps in order:`,
      `1. Check out this task with task_checkout.`,
      `2. Call the ledger tool (op: "add", section: "decisions") twice to record these two decisions:`,
      `   - "Desk streams run only in log memory mode (S7) with a byte-identical prefix for cache hits"`,
      `   - "Merging is continuous via shared desk ledger, log, and passive sibling notes (S2, S3)"`,
      `3. Call the ledger tool (op: "add", section: "constraints") once to record this constraint:`,
      `   - "Never work the same task concurrently; only stream 0 writes the desk journal"`,
      `4. Move this task to review with task_move.`,
    ].join("\n"),
    done_when: "Two decisions and one constraint recorded in the desk ledger and task moved to review",
  },
];

let seedAbortedReason = null;
for (const spec of warmupSpecs) {
  const wt = await rpc.call("task_create", [{
    state: "todo",
    title: spec.title,
    brief: spec.brief,
    owner: { type: "agent", name: "trial-desk" },
    reviewer: { type: "user" },
    done_when: spec.done_when,
  }]);
  const wRec = { name: spec.name, id: wt.id, state: wt.state, status: "running" };
  meta.warmups.push(wRec);
  console.log(`[trial] Created ${spec.name}: ${wt.id} (state=${wt.state})`);

  const wStart = Date.now();
  const wDeadline = wStart + (smokeMode ? Math.min(smokeWaitMs, 12000) : warmupTimeoutMs);
  while (Date.now() < wDeadline) {
    const tasksNow = await rpc.call("tasks_list", [{ owner: "agent:trial-desk" }]);
    const cur = tasksNow.find((t) => t.id === wt.id);
    const st = cur?.state ?? "unknown";
    wRec.state = st;

    const sessionsNow = await rpc.call("list_sessions", []);
    const deskSess = sessionsNow.find((s) => s.desk === "trial-desk");
    const deskRunning = Boolean(deskSess && deskSess.running);

    if (!activeTaskState(st) && !deskRunning) {
      wRec.status = `done (${st})`;
      console.log(`[trial] ${spec.name} finished (state=${st}, desk idle)`);
      break;
    }
    if (Date.now() - wStart >= 3000) {
      const fail = detectModelFailure(!smokeMode);
      if (fail) {
        wRec.status = `${smokeMode ? "smoke" : "live"}_model_call_failed (${fail})`;
        seedAbortedReason = wRec.status;
        console.log(`[trial] ${spec.name} stopped early: ${fail}`);
        break;
      }
    }
    await sleep(smokeMode ? 1000 : 2000);
  }
  if (wRec.status === "running") {
    wRec.status = `timeout (state=${wRec.state})`;
    seedAbortedReason = `${spec.name}_${wRec.status}`;
    console.log(`[trial] ${spec.name} timed out in state=${wRec.state}`);
  }
  if (seedAbortedReason) {
    break;
  }
}

meta.seed_status = seedAbortedReason ? `aborted: ${seedAbortedReason}` : "completed_3_warmups";
meta.seed_desk_stats = deskStats();
meta.seed_max_input_tokens = meta.seed_desk_stats?.max_input_tokens ?? null;
meta.seed_reached_25k_tokens = (meta.seed_max_input_tokens ?? 0) >= 25000;
console.log(
  `[trial] Seeding status=${meta.seed_status} desk_messages=${meta.seed_desk_stats?.message_count ?? 0} ` +
  `max_input_tokens=${meta.seed_max_input_tokens ?? "none"} (>=25k: ${meta.seed_reached_25k_tokens})`
);

// Shared scenario helpers.
async function createTrialTask(title, briefLines, doneWhen) {
  return await rpc.call("task_create", [{
    state: "todo",
    title,
    brief: Array.isArray(briefLines) ? briefLines.join("\n") : briefLines,
    owner: { type: "agent", name: "trial-desk" },
    reviewer: { type: "user" },
    done_when: doneWhen,
  }]);
}

async function waitS0MidTurn(preTaskMsgs, livePauseMs = 3000, waitWindowMs = 45000, nextLabel = "Task 2") {
  let busy = false;
  const deadline = Date.now() + (smokeMode ? 10000 : waitWindowMs);
  while (Date.now() < deadline) {
    const sessions = await rpc.call("list_sessions", []);
    const desk = sessions.find((s) => s.desk === "trial-desk");
    const curStats = deskStats();
    const hasNewMsg = (curStats?.message_count ?? 0) > preTaskMsgs;
    if (desk && desk.running && (smokeMode || hasNewMsg)) {
      busy = true;
      const pauseMs = smokeMode ? 1000 : livePauseMs;
      console.log(
        `[trial] Stream 0 (${desk.id}) is running mid-turn ` +
        `(messages=${curStats?.message_count ?? "?"}); waiting ${pauseMs / 1000}s before ${nextLabel}...`
      );
      if (pauseMs > 0) await sleep(pauseMs);
      break;
    }
    if (smokeMode) {
      const fail = detectModelFailure(false);
      if (fail) {
        console.log(`[trial] Smoke mode detected early model failure (${fail}); proceeding to ${nextLabel}.`);
        break;
      }
    }
    await sleep(200);
  }
  if (!busy) {
    console.log(`[trial] Stream 0 did not stay running during wait window; creating ${nextLabel} now.`);
  }
  return busy;
}

function recordConcurrency(sessions) {
  const running = sessions.filter(
    (s) => (s.desk === "trial-desk" || s.kind === "stream") && Boolean(s.running)
  );
  if (running.length > meta.max_observed_running) {
    meta.max_observed_running = running.length;
  }
  if (running.length >= 2) {
    meta.concurrency_samples.push({
      at: new Date().toISOString(),
      count: running.length,
      labels: running.map((s) => s.name || s.desk || s.id.slice(0, 8)),
    });
  }
}

async function pollTasksDone(taskIds, customTimeoutMs = null, donePrefix = "all_done") {
  const startedAt = Date.now();
  const limitMs = smokeMode ? smokeWaitMs : (customTimeoutMs ?? timeoutMs);
  const deadline = startedAt + limitMs;
  let tasksNow = [];
  let stopReason = "timeout";
  while (Date.now() < deadline) {
    tasksNow = await rpc.call("tasks_list", [{ owner: "agent:trial-desk" }]);
    const sessionsNow = await rpc.call("list_sessions", []);
    recordConcurrency(sessionsNow);
    const byId = Object.fromEntries(tasksNow.map((t) => [t.id, t]));
    const states = taskIds.map((id) => [id, byId[id]?.state ?? "unknown"]);
    if (states.every(([, st]) => !activeTaskState(st))) {
      stopReason = `${donePrefix} (${states.map(([id, st]) => `${id}=${st}`).join(", ")})`;
      break;
    }
    if (Date.now() - startedAt >= 4000) {
      const fail = detectModelFailure(!smokeMode);
      if (fail) {
        stopReason = `${smokeMode ? "smoke" : "live"}_model_call_failed (${fail})`;
        break;
      }
    }
    await sleep(smokeMode ? 1000 : 2000);
  }
  return { tasks: tasksNow, stopReason };
}

async function waitStreamsClose(shouldWait, stopReason, requireDoneNote = true) {
  if (smokeMode) {
    meta.close_wait_outcome = "smoke_skipped";
  } else if (!shouldWait) {
    meta.close_wait_outcome = `skipped (${stopReason})`;
  } else {
    const closeStart = Date.now();
    const closeDeadline = closeStart + closeWaitMs;
    console.log(
      `[trial] Waiting up to ${closeWaitSecsRaw}s for all streams to archive and <stream sN done> to land in s0...`
    );
    while (Date.now() < closeDeadline) {
      const lastSnap = streamCloseSnapshot();
      const elapsed = Math.round((Date.now() - closeStart) / 1000);
      meta.close_wait_elapsed_secs = elapsed;
      if (
        lastSnap &&
        lastSnap.streams.length > 0 &&
        lastSnap.allArchived &&
        (!requireDoneNote || lastSnap.allDoneLanded)
      ) {
        meta.close_wait_outcome = `archived_and_done_note_landed (${elapsed}s)`;
        break;
      }
      await sleep(2000);
    }
    if (meta.close_wait_outcome === "not_started") {
      const lastSnap = streamCloseSnapshot();
      const elapsed = Math.round((Date.now() - closeStart) / 1000);
      meta.close_wait_elapsed_secs = elapsed;
      const sc = lastSnap?.streams?.length ?? 0;
      const arch = lastSnap?.allArchived ?? false;
      const done = lastSnap?.allDoneLanded ?? false;
      meta.close_wait_outcome = `timeout_${closeWaitSecsRaw}s (streams=${sc}, all_archived=${arch}, done_note_in_s0=${done})`;
    }
    console.log(`[trial] Close wait outcome: ${meta.close_wait_outcome}`);
  }
  const postCloseSnap = streamCloseSnapshot();
  meta.notes_persisted_to_s0_after_close = postCloseSnap?.noteRows?.length ?? 0;
}

async function runFollowupProbe(shouldRun, stopReason) {
  if (smokeMode) {
    meta.followup_status = "smoke_skipped";
    return;
  }
  if (!shouldRun) {
    meta.followup_status = `skipped (${stopReason})`;
    return;
  }
  const idleDeadline = Date.now() + 30000;
  while (Date.now() < idleDeadline) {
    const sessionsNow = await rpc.call("list_sessions", []);
    const deskSess = sessionsNow.find((s) => s.desk === "trial-desk");
    if (!deskSess || !deskSess.running) break;
    await sleep(500);
  }
  const preFollowup = deskStats();
  meta.followup_start_seq = preFollowup?.max_seq ?? -1;
  const tf = await createTrialTask(
    "Read your recent notes and tell me what stream s1 did",
    [
      "Read your recent notes and tell me what stream s1 did.",
      "1. Check out this task with task_checkout.",
      "2. Answer clearly in your reply what stream s1 accomplished based on your recent sibling/stream notes.",
      "3. Move this task to review with task_move.",
    ],
    "Explained what stream s1 did based on recent notes and moved task to review"
  );
  meta.followup_task_id = tf.id;
  meta.followup_status = "running";
  console.log(`[trial] Created follow-up task for s0: ${tf.id}`);

  const fStart = Date.now();
  const fDeadline = fStart + warmupTimeoutMs;
  while (Date.now() < fDeadline) {
    const tasksNow = await rpc.call("tasks_list", [{ owner: "agent:trial-desk" }]);
    const cur = tasksNow.find((t) => t.id === tf.id);
    const st = cur?.state ?? "unknown";
    const sessionsNow = await rpc.call("list_sessions", []);
    const deskSess = sessionsNow.find((s) => s.desk === "trial-desk");
    const deskRunning = Boolean(deskSess && deskSess.running);
    if (!activeTaskState(st) && !deskRunning) {
      meta.followup_status = `done (${st})`;
      console.log(`[trial] Follow-up task finished (state=${st}, s0 idle)`);
      break;
    }
    if (Date.now() - fStart >= 3000) {
      const fail = detectModelFailure(true);
      if (fail) {
        meta.followup_status = `live_model_call_failed (${fail})`;
        console.log(`[trial] Follow-up task stopped early: ${fail}`);
        break;
      }
    }
    await sleep(2000);
  }
  if (meta.followup_status === "running") {
    meta.followup_status = "timeout";
    console.log(`[trial] Follow-up task timed out`);
  }
}

function makeAlphaPoemTask() {
  return {
    title: "Write 30-line alpha poem, verify and analyze it, record decision, and summarize",
    brief: [
      `Complete every step in order (do not combine all file writes into one turn; perform each step cleanly):`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/alpha.txt containing a thoughtful 30-line poem (numbered 1 through 30, one line per verse) about parallel streams sharing a riverbed.`,
      `3. Read ${trialWork}/alpha.txt back with read_file to verify all 30 lines are present and properly numbered.`,
      `4. Use write_file to create ${trialWork}/alpha-summary.txt with a structured 10-line analysis summarizing the poem's themes, imagery, and exact line count.`,
      `5. Read ${trialWork}/alpha-summary.txt back with read_file to double-check it.`,
      `6. Call the ledger tool (op: "add", section: "decisions") to record the decision: "Alpha 30-line poem written to alpha.txt and analyzed in alpha-summary.txt".`,
      `7. Move this task to review with task_move, including a brief summary of the poem.`,
    ],
    doneWhen: "alpha.txt has 30 lines, alpha-summary.txt exists, ledger decision is recorded, and task is moved to review",
  };
}

let finalTasks = [];

if (scenario === "base") {
  // 3. Create Task 1 (long multi-step job).
  meta.desk_stats_before_task1 = deskStats();
  const alphaSpec = makeAlphaPoemTask();
  const t1 = await createTrialTask(alphaSpec.title, alphaSpec.brief, alphaSpec.doneWhen);
  meta.task1_id = t1.id;
  meta.scenario_task_ids = [t1.id];
  console.log(`[trial] Created Task 1: ${t1.id} (state=${t1.state})`);

  // 4. Wait until stream 0 is actively mid-turn on Task 1 before creating Task 2.
  await waitS0MidTurn(meta.desk_stats_before_task1?.message_count ?? 0, 3000, 45000, "Task 2");

  meta.desk_stats_at_task2_create = deskStats();
  const t2 = await createTrialTask(
    "Write beta note, message sibling stream, and record decision",
    [
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/beta.txt with a concise 6-line note describing beta's work.`,
      `3. Call discover_peers to find the live sibling stream (stream 0 / trial-desk) and call send_message once to ask what it is currently working on.`,
      `4. Call the ledger tool (op: "add", section: "decisions") to record the decision: "Beta note written to beta.txt and sibling stream queried via send_message".`,
      `5. Move this task to review with task_move.`,
    ],
    "beta.txt exists, sibling stream was messaged, ledger decision is recorded, and task is moved to review"
  );
  meta.task2_id = t2.id;
  meta.scenario_task_ids.push(t2.id);
  console.log(`[trial] Created Task 2: ${t2.id} (state=${t2.state})`);

  // 5. Poll until both Task 1 and Task 2 leave todo/doing.
  const res = await pollTasksDone([t1.id, t2.id], null, "both_done");
  finalTasks = res.tasks;
  meta.tasks_stop_reason = res.stopReason;
  console.log(`[trial] Task polling ended: ${res.stopReason}`);

  // 6. Wait for all streams to archive and `<stream sN done>` to land in s0.
  const allDone = res.stopReason.startsWith("both_done");
  await waitStreamsClose(allDone, res.stopReason, true);

  // 7. Follow-up probe on s0.
  await runFollowupProbe(allDone, res.stopReason);
} else if (scenario === "three") {
  // Scenario `three`: streams: 3. T1 long (alpha); while s0 mid-turn, create T2, T3, T4 a few seconds apart.
  meta.desk_stats_before_task1 = deskStats();
  const alphaSpec = makeAlphaPoemTask();
  const t1 = await createTrialTask(alphaSpec.title, alphaSpec.brief, alphaSpec.doneWhen);
  meta.task1_id = t1.id;
  meta.scenario_task_ids = [t1.id];
  console.log(`[trial][three] Created T1: ${t1.id}`);

  await waitS0MidTurn(meta.desk_stats_before_task1?.message_count ?? 0, 2000, 45000, "T2/T3/T4");
  meta.desk_stats_at_task2_create = deskStats();

  const medSpecs = [
    {
      key: "task2_id",
      label: "T2",
      file: "stream-t2.txt",
      title: "Medium task T2: write stream-t2.txt, verify it, and record ledger decision",
      decision: "T2 completed stream-t2.txt analysis and verified line count",
    },
    {
      key: "task3_id",
      label: "T3",
      file: "stream-t3.txt",
      title: "Medium task T3: write stream-t3.txt, verify it, and record ledger decision",
      decision: "T3 completed stream-t3.txt analysis and verified line count",
    },
    {
      key: "task4_id",
      label: "T4",
      file: "stream-t4.txt",
      title: "Medium task T4: write stream-t4.txt, verify it, and record ledger decision",
      decision: "T4 completed stream-t4.txt analysis and verified line count",
    },
  ];
  const createdIds = [t1.id];
  for (let i = 0; i < medSpecs.length; i++) {
    const sp = medSpecs[i];
    if (i > 0) {
      await sleep(smokeMode ? 1000 : 3000);
    }
    const tk = await createTrialTask(
      sp.title,
      [
        `Complete each step in order (one tool call per step, do not combine writes):`,
        `1. Check out this task with task_checkout.`,
        `2. Use write_file to create ${trialWork}/${sp.file} with 15 numbered lines (1..15) summarizing ${sp.label}'s independent work package.`,
        `3. Read ${trialWork}/${sp.file} back with read_file to verify all 15 lines exist.`,
        `4. Use write_file to create ${trialWork}/${sp.file}.check.txt with a 5-line verification note for ${sp.label}.`,
        `5. Call the ledger tool (op: "add", section: "decisions") to record the decision: "${sp.decision}".`,
        `6. Move this task to review with task_move.`,
      ],
      `${sp.file} and ${sp.file}.check.txt exist, ledger decision recorded, and task moved to review`
    );
    meta[sp.key] = tk.id;
    meta.scenario_task_ids.push(tk.id);
    createdIds.push(tk.id);
    console.log(`[trial][three] Created ${sp.label}: ${tk.id}`);
    const sessSnap = await rpc.call("list_sessions", []);
    recordConcurrency(sessSnap);
  }

  const res = await pollTasksDone(createdIds, null, "all_done");
  finalTasks = res.tasks;
  meta.tasks_stop_reason = res.stopReason;
  console.log(`[trial][three] Task polling ended: ${res.stopReason}`);

  const allDone = res.stopReason.startsWith("all_done");
  await waitStreamsClose(allDone, res.stopReason, true);
} else if (scenario === "sharedfile") {
  // Scenario `sharedfile`: two streams edit work/shared.md concurrently (Alpha vs Beta sections).
  const sharedPath = path.join(trialWork, "shared.md");
  const initialShared = [
    "# Shared Document",
    "",
    "## Alpha",
    "- Alpha orig 1: riverbed baseline",
    "- Alpha orig 2: north channel gauge",
    "",
    "## Beta",
    "- Beta orig 1: spillway baseline",
    "- Beta orig 2: south channel gauge",
    "",
  ].join("\n");
  fs.writeFileSync(sharedPath, initialShared);
  console.log(`[trial][sharedfile] Created initial ${sharedPath}`);

  meta.desk_stats_before_task1 = deskStats();
  const t1 = await createTrialTask(
    "Edit shared.md under ## Alpha (add 5 lines via edit), verify, and write alpha-shared-log.txt",
    [
      `Complete every step in order (perform one tool call per step; NEVER overwrite ${sharedPath} with write_file — use the edit tool!):`,
      `1. Check out this task with task_checkout.`,
      `2. Read ${sharedPath} with read_file to inspect the current ## Alpha and ## Beta sections.`,
      `3. Use the edit tool (NOT write_file) on ${sharedPath} to add exactly 5 new bullet lines directly under "## Alpha" (preserving both "- Alpha orig 1" and "- Alpha orig 2" and leaving "## Beta" untouched):`,
      `   - Alpha added 1: flow rate calibrated`,
      `   - Alpha added 2: sediment sensor online`,
      `   - Alpha added 3: telemetry synced`,
      `   - Alpha added 4: upstream gate nominal`,
      `   - Alpha added 5: alpha section complete`,
      `4. Use write_file to create ${trialWork}/alpha-shared-log.txt with an 8-line note documenting the ## Alpha edit.`,
      `5. Read ${sharedPath} back with read_file to inspect the file after editing.`,
      `6. Call the ledger tool (op: "add", section: "decisions") to record: "Added 5 lines under ## Alpha in shared.md using edit".`,
      `7. Move this task to review with task_move.`,
    ],
    "shared.md has all original lines plus 5 Alpha added lines, alpha-shared-log.txt exists, ledger decision recorded, and task moved to review"
  );
  meta.task1_id = t1.id;
  meta.scenario_task_ids = [t1.id];
  console.log(`[trial][sharedfile] Created T1: ${t1.id}`);

  await waitS0MidTurn(meta.desk_stats_before_task1?.message_count ?? 0, 2000, 45000, "T2 (sharedfile)");
  meta.desk_stats_at_task2_create = deskStats();

  const t2 = await createTrialTask(
    "Edit shared.md under ## Beta (add 5 lines via edit) and notify sibling stream",
    [
      `Complete every step in order (NEVER overwrite ${sharedPath} with write_file — use the edit tool!):`,
      `1. Check out this task with task_checkout.`,
      `2. Read ${sharedPath} with read_file to inspect the current ## Alpha and ## Beta sections.`,
      `3. Call discover_peers to find your live sibling stream (s0 / trial-desk) and call send_message to inform it that you are touching shared.md to add 5 lines under "## Beta".`,
      `4. Use the edit tool (NOT write_file) on ${sharedPath} to add exactly 5 new bullet lines directly under "## Beta" (preserving both "- Beta orig 1" and "- Beta orig 2" and leaving "## Alpha" untouched):`,
      `   - Beta added 1: spillway valve checked`,
      `   - Beta added 2: pressure gauge nominal`,
      `   - Beta added 3: downstream weir clear`,
      `   - Beta added 4: backup pump standby`,
      `   - Beta added 5: beta section complete`,
      `5. Read ${sharedPath} back with read_file to verify your changes.`,
      `6. Call the ledger tool (op: "add", section: "decisions") to record: "Added 5 lines under ## Beta in shared.md using edit and notified sibling".`,
      `7. Move this task to review with task_move.`,
    ],
    "shared.md has all original lines plus 5 Beta added lines, sibling notified about shared.md, ledger decision recorded, and task moved to review"
  );
  meta.task2_id = t2.id;
  meta.scenario_task_ids.push(t2.id);
  console.log(`[trial][sharedfile] Created T2: ${t2.id}`);

  const res = await pollTasksDone([t1.id, t2.id], null, "both_done");
  finalTasks = res.tasks;
  meta.tasks_stop_reason = res.stopReason;
  console.log(`[trial][sharedfile] Task polling ended: ${res.stopReason}`);

  const allDone = res.stopReason.startsWith("both_done");
  await waitStreamsClose(allDone, res.stopReason, true);
} else if (scenario === "long") {
  // Scenario `long`: s0 runs SHORT T1; T2 forks LONG s1; after s0 finishes T1 & goes idle while s1 still works, create SHORT T3.
  meta.desk_stats_before_task1 = deskStats();
  const t1 = await createTrialTask(
    "Short T1: write short-t1.txt and move to review",
    [
      `Complete these steps concisely:`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/short-t1.txt with 4 brief lines noting T1 ran on s0.`,
      `3. Move this task to review with task_move.`,
    ],
    "short-t1.txt exists and task moved to review"
  );
  meta.task1_id = t1.id;
  meta.scenario_task_ids = [t1.id];
  console.log(`[trial][long] Created short T1: ${t1.id}`);

  // Wait tightly so T2 arrives while short T1 is actively mid-turn on s0.
  await waitS0MidTurn(meta.desk_stats_before_task1?.message_count ?? 0, 500, 30000, "LONG T2");
  meta.desk_stats_at_task2_create = deskStats();

  const t2 = await createTrialTask(
    "Long T2: multi-part report across 4 files with read-back verification and ledger decision",
    [
      `Execute EVERY step one tool call at a time (do NOT combine multiple writes into a single turn):`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/long-part1.txt with 15 numbered lines (1..15) about stream architecture.`,
      `3. Read ${trialWork}/long-part1.txt back with read_file to verify all 15 lines.`,
      `4. Use write_file to create ${trialWork}/long-part2.txt with 15 numbered lines (1..15) about continuous ledger merging.`,
      `5. Read ${trialWork}/long-part2.txt back with read_file to verify all 15 lines.`,
      `6. Use write_file to create ${trialWork}/long-part3.txt with 15 numbered lines (1..15) about sibling notes and prompt caching.`,
      `7. Read ${trialWork}/long-part3.txt back with read_file to verify all 15 lines.`,
      `8. Use write_file to create ${trialWork}/long-summary.txt synthesizing parts 1, 2, and 3 into a 12-line executive summary.`,
      `9. Read ${trialWork}/long-summary.txt back with read_file to verify completeness.`,
      `10. Call the ledger tool (op: "add", section: "decisions") to record: "Long T2 wrote long-part1..3.txt and long-summary.txt with full read-back verification".`,
      `11. Move this task to review with task_move, summarizing the 4 files written.`,
    ],
    "long-part1.txt, long-part2.txt, long-part3.txt, and long-summary.txt exist, ledger decision recorded, and task moved to review"
  );
  meta.task2_id = t2.id;
  meta.scenario_task_ids.push(t2.id);
  console.log(`[trial][long] Created long T2: ${t2.id}`);

  // Wait for s0 to finish T1 and go idle while s1 is still working on T2.
  meta.t3_created_while_s1_active = false;
  const waitT1IdleDeadline = Date.now() + (smokeMode ? Math.min(smokeWaitMs, 10000) : 180000);
  while (Date.now() < waitT1IdleDeadline) {
    const tasksNow = await rpc.call("tasks_list", [{ owner: "agent:trial-desk" }]);
    const sessionsNow = await rpc.call("list_sessions", []);
    recordConcurrency(sessionsNow);
    const t1Now = tasksNow.find((t) => t.id === t1.id);
    const t2Now = tasksNow.find((t) => t.id === t2.id);
    const deskSess = sessionsNow.find((s) => s.desk === "trial-desk");
    const streamSess = sessionsNow.find((s) => s.kind === "stream" && !s.archived);
    const t1Done = t1Now && !activeTaskState(t1Now.state);
    const s0Idle = !deskSess || !deskSess.running;
    const s1Active = Boolean((streamSess && streamSess.running) || (t2Now && activeTaskState(t2Now.state)));
    if (t1Done && s0Idle) {
      meta.t3_created_while_s1_active = s1Active;
      console.log(`[trial][long] s0 finished T1 (${t1Now.state}) and is idle (s1_active=${s1Active}); creating short T3...`);
      break;
    }
    if (smokeMode) {
      const fail = detectModelFailure(false);
      if (fail) {
        console.log(`[trial][long] Smoke mode model failure (${fail}); proceeding to T3.`);
        break;
      }
    }
    await sleep(smokeMode ? 1000 : 1000);
  }

  const t3 = await createTrialTask(
    "Short T3: write short-t3.txt on idle s0 and move to review",
    [
      `Complete these steps concisely:`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/short-t3.txt with 4 brief lines noting T3 ran on idle s0 while s1 worked.`,
      `3. Move this task to review with task_move.`,
    ],
    "short-t3.txt exists and task moved to review"
  );
  meta.task3_id = t3.id;
  meta.scenario_task_ids.push(t3.id);
  console.log(`[trial][long] Created short T3: ${t3.id}`);

  const res = await pollTasksDone([t1.id, t2.id, t3.id], null, "all_done");
  finalTasks = res.tasks;
  meta.tasks_stop_reason = res.stopReason;
  console.log(`[trial][long] Task polling ended: ${res.stopReason}`);

  const allDone = res.stopReason.startsWith("all_done");
  await waitStreamsClose(allDone, res.stopReason, true);
  await runFollowupProbe(allDone, res.stopReason);
} else if (scenario === "restart") {
  // Scenario `restart`: T1 (s0, short-medium with ledger decision) + T2 (s1, long);
  // wait until s1 is mid-turn (2+ tool calls) AND at least one passive note is persisted
  // (`<sibling s0>` in s1 or a sibling/done note in s0), then kill -9; relaunch & observe up to 6m; then T3.
  function s1ToolCallsSnapshot() {
    return querySessionsDb((db) => {
      const s1 = db.query(
        "SELECT id, name, stream_fork_seq, archived FROM sessions WHERE kind = 'stream' ORDER BY created_at ASC LIMIT 1"
      ).get();
      if (!s1) return null;
      const rows = db.query(
        "SELECT seq, body FROM messages WHERE session_id = ? AND seq > COALESCE(?, -1) ORDER BY seq ASC"
      ).all(s1.id, s1.stream_fork_seq);
      let calls = 0;
      for (const r of rows) {
        try {
          const msg = JSON.parse(r.body);
          if (Array.isArray(msg.content)) {
            for (const p of msg.content) {
              if (p && typeof p === "object" && "ToolCall" in p) calls++;
            }
          }
        } catch {}
      }
      return { id: s1.id, name: s1.name, archived: Number(s1.archived), tool_calls: calls };
    });
  }

  function preKillNotesSnapshot() {
    return querySessionsDb((db) => {
      const desk = db.query("SELECT id FROM sessions WHERE desk = 'trial-desk' LIMIT 1").get();
      const streams = db.query(
        "SELECT id, name, stream_fork_seq FROM sessions WHERE kind = 'stream' ORDER BY created_at ASC"
      ).all();
      const targets = [];
      if (desk) targets.push({ id: desk.id, label: "s0", min_seq: null });
      for (const s of streams) {
        targets.push({ id: s.id, label: s.name || s.id.slice(0, 8), min_seq: s.stream_fork_seq });
      }
      const notes = [];
      for (const t of targets) {
        const rows = t.min_seq === null
          ? db.query(
              "SELECT seq, body FROM messages WHERE session_id = ? AND (body LIKE '%<stream %done>%' OR body LIKE '%<sibling %') ORDER BY seq ASC"
            ).all(t.id)
          : db.query(
              "SELECT seq, body FROM messages WHERE session_id = ? AND seq > ? AND (body LIKE '%<stream %done>%' OR body LIKE '%<sibling %') ORDER BY seq ASC"
            ).all(t.id, t.min_seq);
        for (const r of rows) {
          let parsed;
          try { parsed = JSON.parse(r.body); } catch { continue; }
          if (parsed.role !== "User") continue;
          const parts = Array.isArray(parsed.content)
            ? parsed.content
                .filter((p) => p && typeof p === "object" && "Text" in p)
                .map((p) => String(p.Text))
            : (typeof parsed.content === "string" ? [parsed.content] : []);
          const txt = parts.join("\n");
          const matched = txt.match(/<(?:sibling\s+[^\s>]+|stream\s+[^\s>]+\s+done)>[^\n]*/g) || [];
          for (const n of matched) {
            notes.push({
              session_id: t.id,
              session_label: t.label,
              seq: r.seq,
              text: n.trim(),
            });
          }
        }
      }
      return notes;
    }) || [];
  }

  function snapshotLogOffsets() {
    const offsets = {};
    const logDir = path.join(trialDir, "logs");
    if (fs.existsSync(logDir)) {
      for (const f of fs.readdirSync(logDir).sort()) {
        if (!f.startsWith("theuth.log")) continue;
        const p = path.join(logDir, f);
        try {
          offsets[f] = fs.readFileSync(p, "utf8").split("\n").length;
        } catch {}
      }
    }
    return offsets;
  }

  meta.desk_stats_before_task1 = deskStats();
  const t1 = await createTrialTask(
    "T1 (restart): write alpha durability file, record early ledger decision, and move to review",
    [
      `Execute EVERY step one tool call at a time (do NOT combine multiple tool calls into a single turn):`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/restart-alpha-1.txt with 15 numbered lines (1..15) about stream durability.`,
      `3. Read ${trialWork}/restart-alpha-1.txt back with read_file to verify all 15 lines.`,
      `4. Call the ledger tool (op: "add", section: "decisions") to record: "Restart T1 recorded early alpha durability checkpoint".`,
      `5. Move this task to review with task_move.`,
    ],
    "restart-alpha-1.txt exists, ledger decision recorded, and task moved to review"
  );
  meta.task1_id = t1.id;
  meta.scenario_task_ids = [t1.id];
  console.log(`[trial][restart] Created T1: ${t1.id}`);

  // Wait tightly so T2 forks s1 while T1 is still running on s0, allowing T1 to finish
  // its ledger decision + task_move and flush a <sibling s0> note into s1 while s1 is mid-turn.
  await waitS0MidTurn(meta.desk_stats_before_task1?.message_count ?? 0, 500, 30000, "LONG T2 (restart)");
  meta.desk_stats_at_task2_create = deskStats();

  const t2 = await createTrialTask(
    "Long T2 (restart): multi-step beta report across 5 files with read-back and ledger decision",
    [
      `Execute EVERY step one tool call at a time (do NOT combine multiple writes into a single turn):`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/restart-beta-1.txt with 15 numbered lines (1..15) covering checkpoint 1.`,
      `3. Read ${trialWork}/restart-beta-1.txt back with read_file to verify all 15 lines.`,
      `4. Use write_file to create ${trialWork}/restart-beta-2.txt with 15 numbered lines (1..15) covering checkpoint 2.`,
      `5. Read ${trialWork}/restart-beta-2.txt back with read_file to verify all 15 lines.`,
      `6. Use write_file to create ${trialWork}/restart-beta-3.txt with 15 numbered lines (1..15) covering checkpoint 3.`,
      `7. Read ${trialWork}/restart-beta-3.txt back with read_file to verify all 15 lines.`,
      `8. Use write_file to create ${trialWork}/restart-beta-4.txt with 15 numbered lines (1..15) covering checkpoint 4.`,
      `9. Read ${trialWork}/restart-beta-4.txt back with read_file to verify all 15 lines.`,
      `10. Use write_file to create ${trialWork}/restart-beta-summary.txt synthesizing checkpoints 1-4.`,
      `11. Call the ledger tool (op: "add", section: "decisions") to record: "Restart T2 completed beta checkpoints and summary".`,
      `12. Move this task to review with task_move.`,
    ],
    "restart-beta-1..4.txt and restart-beta-summary.txt exist, ledger decision recorded, and task moved to review"
  );
  meta.task2_id = t2.id;
  meta.scenario_task_ids.push(t2.id);
  console.log(`[trial][restart] Created long T2: ${t2.id}`);

  // Wait until s1 is mid-turn (2+ tool calls, unarchived) AND at least one pre-kill note
  // (<sibling s0> persisted in s1's messages, or a sibling/done note persisted in s0) exists.
  let killTriggerReason = "timeout_waiting_for_s1_and_pre_kill_note";
  let s1AtKill = null;
  let preKillNotes = [];
  const killWaitMs = smokeMode ? Math.min(smokeWaitMs, 8000) : 120000;
  const killWaitStart = Date.now();
  const killWaitDeadline = killWaitStart + killWaitMs;
  while (Date.now() < killWaitDeadline) {
    s1AtKill = s1ToolCallsSnapshot();
    preKillNotes = preKillNotesSnapshot();
    const hasPreKillNote = preKillNotes.some(
      (n) => (n.session_label !== "s0" && n.text.startsWith("<sibling s0>")) || n.session_label === "s0"
    );
    if (s1AtKill && s1AtKill.archived === 0 && s1AtKill.tool_calls >= 2 && hasPreKillNote) {
      killTriggerReason = `s1_mid_turn_tool_calls=${s1AtKill.tool_calls}_pre_kill_notes=${preKillNotes.length}`;
      break;
    }
    if (!smokeMode && s1AtKill && s1AtKill.archived === 1) {
      killTriggerReason = `s1_archived_before_kill (pre_kill_notes=${preKillNotes.length})`;
      break;
    }
    if (smokeMode && Date.now() - killWaitStart >= 3000) {
      const fail = detectModelFailure(false);
      if (fail) {
        killTriggerReason = `smoke_early_kill (${fail})`;
        break;
      }
    }
    await sleep(smokeMode ? 500 : 400);
  }

  // Final pre-kill snapshot of persisted notes (s0 + s1) and log offsets right before SIGKILL.
  preKillNotes = preKillNotesSnapshot();
  const preKillS0Notes = preKillNotes.filter((n) => n.session_label === "s0").map((n) => n.text);
  const preKillLogOffsets = snapshotLogOffsets();
  const oldPid = Number(fs.readFileSync(path.join(trialDir, "engine.pid"), "utf8").trim());

  console.log(
    `[trial][restart] Triggering SIGKILL on pid=${oldPid} (reason=${killTriggerReason}, ` +
    `s1=${JSON.stringify(s1AtKill)}, pre_kill_notes=${preKillNotes.length}, pre_kill_s0_notes=${preKillS0Notes.length})`
  );
  rpc.close();
  try {
    process.kill(oldPid, "SIGKILL");
  } catch (e) {
    console.log(`[trial][restart] SIGKILL note: ${e}`);
  }
  for (let i = 0; i < 50; i++) {
    try {
      process.kill(oldPid, 0);
      await sleep(100);
    } catch {
      break;
    }
  }
  try { fs.unlinkSync(path.join(trialDir, "engine.json")); } catch {}
  const restartIso = new Date().toISOString();
  fs.appendFileSync(
    path.join(trialDir, "engine.log"),
    `\n=== TRIAL RESTART: killed pid=${oldPid} at ${restartIso} (${killTriggerReason}) ===\n`
  );

  // Relaunch engine on the SAME TRIAL_DIR and wait for RPC ready.
  const relaunch = Bun.spawnSync(["bash", path.join(trialDir, "launch_engine.sh"), "restart"], {
    stdout: "pipe",
    stderr: "inherit",
  });
  if (relaunch.exitCode !== 0) {
    throw new Error(`launch_engine.sh restart failed with exit code ${relaunch.exitCode}`);
  }
  const newPid = Number(relaunch.stdout.toString().trim().split("\n").pop());
  console.log(`[trial][restart] Engine relaunched and RPC-ready (old_pid=${oldPid} -> new_pid=${newPid})`);

  wsUrl = readWsUrl();
  rpc = new RpcClient(wsUrl);
  await rpc.connect();

  meta.restart = {
    executed: true,
    old_pid: oldPid,
    new_pid: newPid,
    restarted_at: restartIso,
    kill_trigger: killTriggerReason,
    s1_at_kill: s1AtKill,
    pre_kill_notes: preKillNotes,
    pre_kill_s0_notes: preKillS0Notes,
    pre_kill_log_offsets: preKillLogOffsets,
  };

  // Observe up to 6 minutes (360s) for T1 and T2 to finish and all streams to archive.
  const observeMs = smokeMode ? Math.min(smokeWaitMs, 10000) : 360000;
  const res = await pollTasksDone([t1.id, t2.id], observeMs, "both_done");
  finalTasks = res.tasks;
  meta.tasks_stop_reason = res.stopReason;
  console.log(`[trial][restart] Post-restart task polling ended: ${res.stopReason}`);

  const bothDone = res.stopReason.startsWith("both_done");
  // Wait for all streams to archive (note: if s1 was closed as orphan on boot, done_note is not required for orphan close).
  await waitStreamsClose(bothDone, res.stopReason, false);

  // Create T3 after T1 and T2 complete (or in smoke mode) to verify Desk.streams cap consistency.
  const t3 = await createTrialTask(
    "Post-restart T3: verify desk works cleanly after restart",
    [
      `Complete these steps concisely:`,
      `1. Check out this task with task_checkout.`,
      `2. Use write_file to create ${trialWork}/post-restart-t3.txt with 3 lines confirming post-restart desk execution.`,
      `3. Move this task to review with task_move.`,
    ],
    "post-restart-t3.txt exists and task moved to review"
  );
  meta.task3_id = t3.id;
  meta.scenario_task_ids.push(t3.id);
  console.log(`[trial][restart] Created post-restart T3: ${t3.id}`);

  const t3Res = await pollTasksDone([t3.id], smokeMode ? 8000 : 120000, "t3_done");
  meta.restart.t3_stop_reason = t3Res.stopReason;
  console.log(`[trial][restart] Post-restart T3 ended: ${t3Res.stopReason}`);
} else {
  throw new Error(`Unknown scenario '${scenario}'`);
}

finalTasks = await rpc.call("tasks_list", [{ owner: "agent:trial-desk" }]);
const finalSessions = await rpc.call("list_sessions", []);
fs.writeFileSync(path.join(trialDir, "report", "seed_meta.json"), JSON.stringify(meta, null, 2));
fs.writeFileSync(path.join(trialDir, "report", "tasks.json"), JSON.stringify(finalTasks, null, 2));
fs.writeFileSync(path.join(trialDir, "report", "sessions.json"), JSON.stringify(finalSessions, null, 2));

// Give SQLite WAL and log index writer a moment to flush cleanly before shutdown.
await sleep(2000);
rpc.close();
BUN_EOF

# Stop engine before final SQLite snapshot so WAL flushes cleanly.
stop_engine

# Dump full evidence report to $REPORT_DIR.
python3 - "$TRIAL_DIR" "$TRIAL_WORK" "$REPORT_DIR" "$SCENARIO" <<'PY_EOF'
import json
import os
import pathlib
import re
import sqlite3
import sys
from collections import Counter

trial_dir = pathlib.Path(sys.argv[1])
trial_work = pathlib.Path(sys.argv[2])
report_dir = pathlib.Path(sys.argv[3])
scenario = sys.argv[4]
transcripts_dir = report_dir / "transcripts"
transcripts_dir.mkdir(parents=True, exist_ok=True)

sessions_db = trial_dir / "sessions.sqlite"
tasks_db = trial_dir / "tasks.sqlite"
journal_path = trial_dir / "roster" / "journal" / "trial-desk.md"
engine_log_path = trial_dir / "engine.log"
logs_dir = trial_dir / "logs"

seed_meta = {}
seed_meta_path = report_dir / "seed_meta.json"
if seed_meta_path.exists():
    try:
        seed_meta = json.loads(seed_meta_path.read_text())
    except Exception:
        seed_meta = {}

instance_log_lines = []
instance_log_sources = []
if logs_dir.exists():
    for lp in sorted(logs_dir.glob("theuth.log*")):
        if lp.is_file():
            instance_log_sources.append(str(lp))
            instance_log_lines.extend(lp.read_text(errors="replace").splitlines())
if engine_log_path.exists():
    stderr_lines = engine_log_path.read_text(errors="replace").splitlines()
    if stderr_lines:
        instance_log_sources.append(str(engine_log_path))
        instance_log_lines.append("=== stdout/stderr (engine.log) ===")
        instance_log_lines.extend(stderr_lines)
for alog in sorted(trial_dir.glob("engine.attempt.*.log")):
    if alog.is_file():
        alines = alog.read_text(errors="replace").splitlines()
        if alines:
            instance_log_sources.append(str(alog))
            instance_log_lines.append(f"=== stdout/stderr ({alog.name}) ===")
            instance_log_lines.extend(alines)

def trunc(s, limit=400):
    if s is None:
        return ""
    s = str(s)
    if len(s) <= limit:
        return s
    return s[:limit] + f"... [truncated {len(s) - limit} chars]"

def open_ro(db_path):
    if not db_path.exists():
        return None
    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    return conn

def extract_text_from_body(body_raw):
    try:
        msg = json.loads(body_raw)
    except Exception:
        return "", "?"
    role = msg.get("role", "?")
    content = msg.get("content", "")
    texts = []
    if isinstance(content, str):
        texts.append(content)
    elif isinstance(content, list):
        for part in content:
            if isinstance(part, dict) and "Text" in part:
                texts.append(str(part["Text"]))
    return "\n".join(texts), role

def format_message(seq, at, body_raw):
    lines = []
    notes = []
    try:
        msg = json.loads(body_raw)
    except Exception:
        return [f"seq={seq} at={at} RAW={trunc(body_raw, 400)}"], notes
    role = msg.get("role", "?")
    content = msg.get("content", "")
    parts = []
    if isinstance(content, str):
        parts = [{"Text": content}]
    elif isinstance(content, list):
        parts = content
    else:
        parts = [{"Text": json.dumps(content)}]

    header = f"[seq={seq} role={role} at={at or ''}]"
    lines.append(header)
    for part in parts:
        if not isinstance(part, dict):
            lines.append(f"  {trunc(part, 400)}")
            continue
        if "Text" in part:
            txt = part["Text"]
            if role == "User":
                for m in re.finditer(r"<(?:sibling\s+[^\s>]+|stream\s+[^\s>]+\s+done)>[^\n]*", txt):
                    notes.append((seq, role, m.group(0).strip()))
            if "<sibling " in txt or "<stream " in txt:
                lines.append("  [NOTE-UNIT]")
            for ln in txt.splitlines():
                lines.append(f"  {ln}")
        elif "ToolCall" in part:
            tc = part["ToolCall"] or {}
            fn = tc.get("fn_name", "?")
            cid = tc.get("call_id", "")
            args = json.dumps(tc.get("fn_arguments", {}), ensure_ascii=False)
            lines.append(f"  TOOL_CALL {fn} (id={cid}) args={trunc(args, 500)}")
        elif "ToolResponse" in part:
            tr = part["ToolResponse"] or {}
            cid = tr.get("call_id", "")
            out = tr.get("content", "")
            lines.append(f"  TOOL_RESULT (id={cid}): {trunc(out, 400)}")
        elif "Reasoning" in part:
            lines.append(f"  REASONING: {trunc(part['Reasoning'], 300)}")
        elif "ReasoningContent" in part:
            lines.append(f"  REASONING: {trunc(part['ReasoningContent'], 300)}")
        elif "ThoughtSignature" in part:
            continue
        else:
            lines.append(f"  PART: {trunc(json.dumps(part, ensure_ascii=False), 400)}")
    return lines, notes

summary = []
summary.append(f"TRIAL_DIR: {trial_dir}")
summary.append(f"REPORT_DIR: {report_dir}")

# 1. Sessions + transcripts + sibling notes + desk_ledger_items + model_calls + errors
sconn = open_ro(sessions_db)
sessions_rows = []
all_notes = []
journal_writers = []
ledger_rows = []
model_call_rows = []
error_rows = []
messages_by_session = {}

if sconn:
    cur = sconn.cursor()
    sessions_rows = [dict(r) for r in cur.execute(
        "SELECT id, kind, parent, stream_of, stream_fork_seq, name, archived, desk, title, memory, created_at "
        "FROM sessions ORDER BY created_at ASC"
    ).fetchall()]

    with open(report_dir / "sessions.txt", "w") as f:
        f.write("id | kind | parent | stream_of | stream_fork_seq | name | archived | desk | memory | title\n")
        for r in sessions_rows:
            f.write(
                f"{r['id']} | {r['kind']} | {r['parent']} | {r['stream_of']} | "
                f"{r['stream_fork_seq']} | {r['name']} | {r['archived']} | "
                f"{r['desk']} | {r['memory']} | {r['title']}\n"
            )

    combined_transcripts = []
    for r in sessions_rows:
        sid = r["id"]
        label = r["name"] or r["desk"] or r["kind"] or "session"
        safe_label = re.sub(r"[^a-zA-Z0-9_.-]+", "_", str(label))
        msgs = [dict(m) for m in cur.execute(
            "SELECT seq, at, body FROM messages WHERE session_id = ? ORDER BY seq ASC",
            (sid,),
        ).fetchall()]
        messages_by_session[sid] = msgs
        out_lines = [
            f"=== SESSION {sid} (kind={r['kind']}, name={r['name']}, desk={r['desk']}, "
            f"stream_of={r['stream_of']}, stream_fork_seq={r['stream_fork_seq']}, archived={r['archived']}) ==="
        ]
        for m in msgs:
            mlines, notes = format_message(m["seq"], m["at"], m["body"])
            out_lines.extend(mlines)
            for nseq, nrole, ntxt in notes:
                all_notes.append((sid, label, r["kind"], nseq, nrole, ntxt))
            if "roster/journal/trial-desk.md" in (m["body"] or "") or "Write your journal:" in (m["body"] or ""):
                journal_writers.append(f"session={sid} (kind={r['kind']}, name={r['name']}) seq={m['seq']}")
        text = "\n".join(out_lines) + "\n"
        (transcripts_dir / f"{safe_label}_{sid[:8]}.txt").write_text(text)
        combined_transcripts.append(text)
    (report_dir / "transcripts.txt").write_text("\n".join(combined_transcripts))

    with open(report_dir / "sibling_notes.txt", "w") as f:
        if not all_notes:
            f.write("(none)\n")
        else:
            for sid, label, kind, nseq, nrole, ntxt in all_notes:
                f.write(f"session={sid} ({label}, {kind}) seq={nseq} role={nrole}: {ntxt}\n")

    # Desk ledger items + meta
    ledger_rows = [dict(r) for r in cur.execute(
        "SELECT desk_id, item_id, section, state, stream, todo, created, closed, updated_at, text "
        "FROM desk_ledger_items ORDER BY desk_id, item_id"
    ).fetchall()]
    meta_rows = [dict(r) for r in cur.execute(
        "SELECT desk_id, next_id, scanned, artefacts_json, suggested_json, updated_at FROM desk_ledger_meta"
    ).fetchall()]
    with open(report_dir / "desk_ledger_items.txt", "w") as f:
        f.write("=== desk_ledger_items ===\n")
        if not ledger_rows:
            f.write("(none)\n")
        for r in ledger_rows:
            f.write(
                f"{r['desk_id'][:8]} | {r['item_id']} | {r['section']} | {r['state']} | "
                f"stream={r['stream']} | todo={r['todo']} | {r['text']}\n"
            )
        f.write("\n=== desk_ledger_meta ===\n")
        if not meta_rows:
            f.write("(none)\n")
        for r in meta_rows:
            f.write(json.dumps(r) + "\n")

    # Model calls + cache stats
    name_by_id = {r["id"]: (r["name"] or r["desk"] or r["kind"]) for r in sessions_rows}
    model_call_rows = [dict(r) for r in cur.execute(
        "SELECT owner_id, requested_model, served_model, status, input_tokens, output_tokens, "
        "cache_read_tokens, cache_write_tokens, context_tokens, created_at "
        "FROM model_calls ORDER BY created_at ASC"
    ).fetchall()]
    with open(report_dir / "model_calls.txt", "w") as f:
        f.write("owner_id | session_label | requested_model | served_model | status | in | out | cache_read | cache_write | ctx | created_at\n")
        for r in model_call_rows:
            lbl = name_by_id.get(r["owner_id"], "?")
            f.write(
                f"{r['owner_id'][:8]} | {lbl} | {r['requested_model']} | {r['served_model']} | {r['status']} | "
                f"{r['input_tokens']} | {r['output_tokens']} | {r['cache_read_tokens']} | "
                f"{r['cache_write_tokens']} | {r['context_tokens']} | {r['created_at']}\n"
            )

    # Errors table
    try:
        error_rows = [dict(r) for r in cur.execute("SELECT id, session_id, at_seq, text FROM errors ORDER BY id ASC").fetchall()]
    except Exception:
        error_rows = []
    sconn.close()
else:
    (report_dir / "sessions.txt").write_text("(sessions.sqlite not found)\n")
    (report_dir / "transcripts.txt").write_text("(sessions.sqlite not found)\n")
    (report_dir / "sibling_notes.txt").write_text("(sessions.sqlite not found)\n")
    (report_dir / "desk_ledger_items.txt").write_text("(sessions.sqlite not found)\n")
    (report_dir / "model_calls.txt").write_text("(sessions.sqlite not found)\n")

# 2. Tasks + wakes + task_events
tconn = open_ro(tasks_db)
task_rows = []
wake_rows = []
task_event_rows = []
if tconn:
    cur = tconn.cursor()
    try:
        task_rows = [dict(r) for r in cur.execute(
            "SELECT id, state, owner, title, checkout_json, no_progress_count, created_ms, updated_ms "
            "FROM tasks ORDER BY created_ms ASC"
        ).fetchall()]
    except Exception:
        task_rows = [dict(r) for r in cur.execute("SELECT * FROM tasks").fetchall()]
    try:
        wake_rows = [dict(r) for r in cur.execute(
            "SELECT id, agent, task, reason, count, claimed_by, created_ms FROM wakes ORDER BY created_ms ASC"
        ).fetchall()]
    except Exception:
        wake_rows = []
    try:
        task_event_rows = [dict(r) for r in cur.execute(
            "SELECT id, task, at_ms, actor, session, field, before, after FROM task_events ORDER BY id ASC"
        ).fetchall()]
    except Exception:
        task_event_rows = []
    tconn.close()

rpc_tasks = []
rpc_tasks_path = report_dir / "tasks.json"
if rpc_tasks_path.exists():
    try:
        rpc_tasks = json.loads(rpc_tasks_path.read_text())
    except Exception:
        rpc_tasks = []

with open(report_dir / "tasks.txt", "w") as f:
    f.write("=== RPC tasks_list ===\n")
    if not rpc_tasks:
        f.write("(none)\n")
    for t in rpc_tasks:
        co = t.get("checkout") or {}
        f.write(
            f"{t.get('id')} | state={t.get('state')} | owner={t.get('owner')} | "
            f"checkout_session={co.get('session')} | title={t.get('title')}\n"
        )
    f.write("\n=== tasks.sqlite rows ===\n")
    if not task_rows:
        f.write("(none)\n")
    for r in task_rows:
        f.write(json.dumps(r) + "\n")
    f.write("\n=== tasks.sqlite wakes ===\n")
    if not wake_rows:
        f.write("(none)\n")
    for r in wake_rows:
        f.write(json.dumps(r) + "\n")
    f.write("\n=== tasks.sqlite task_events ===\n")
    if not task_event_rows:
        f.write("(none)\n")
    for r in task_event_rows:
        f.write(json.dumps(r) + "\n")

# 3. Journal check
journal_lines = []
journal_lines.append(f"path: {journal_path}")
journal_lines.append(f"exists: {journal_path.exists()}")
if journal_path.exists():
    st = journal_path.stat()
    journal_lines.append(f"bytes: {st.st_size}")
    journal_lines.append("contents:")
    journal_lines.append(journal_path.read_text())
journal_lines.append("transcript_journal_references:")
if journal_writers:
    journal_lines.extend(f"  - {w}" for w in journal_writers)
else:
    journal_lines.append("  (none)")
if instance_log_lines:
    jlog = [ln for ln in instance_log_lines if "journal" in ln.lower()]
    journal_lines.append(f"instance_log_journal_lines: {len(jlog)}")
    journal_lines.extend(f"  {ln}" for ln in jlog[:30])
(report_dir / "journal_check.txt").write_text("\n".join(journal_lines) + "\n")

# 4. Work files
work_lines = []
seen_work = set()
default_work_names = ["notes.md", "glossary.md", "alpha.txt", "alpha-summary.txt", "beta.txt"]
discovered_work_names = sorted(
    p.name for p in trial_work.iterdir() if p.is_file()
) if trial_work.exists() else []
for fname in default_work_names + [n for n in discovered_work_names if n not in default_work_names]:
    if fname in seen_work:
        continue
    seen_work.add(fname)
    p = trial_work / fname
    work_lines.append(f"=== {fname}: exists={p.exists()} ===")
    if p.exists():
        content = p.read_text(errors="replace")
        work_lines.append(f"lines={len(content.splitlines())} bytes={len(content.encode())}")
        work_lines.append(content)
(report_dir / "work_files.txt").write_text("\n".join(work_lines) + "\n")

# 5. Errors + instance log tail
err_lines = ["=== sessions.sqlite errors ==="]
if error_rows:
    for r in error_rows:
        err_lines.append(json.dumps(r))
else:
    err_lines.append("(none)")
err_lines.append("\n=== instance log ERROR/WARN lines ===")
if instance_log_lines:
    for ln in instance_log_lines:
        if re.search(r"\b(ERROR|WARN|API_KEY_INVALID)\b", ln):
            err_lines.append(ln)
    tail_header = [f"# sources: {', '.join(instance_log_sources)} (total lines={len(instance_log_lines)})"]
    tail_lines = tail_header + instance_log_lines[-200:]
    (report_dir / "engine_log_tail.txt").write_text("\n".join(tail_lines) + "\n")
else:
    (report_dir / "engine_log_tail.txt").write_text("(no instance logs found)\n")
(report_dir / "errors.txt").write_text("\n".join(err_lines) + "\n")

# 6. Summary (with design-238 trial diagnostics)
stream_sessions = [r for r in sessions_rows if r["kind"] == "stream"]
desk_sessions = [r for r in sessions_rows if r["desk"] == "trial-desk"]
desk_sid = desk_sessions[0]["id"] if desk_sessions else None
desk_msgs = messages_by_session.get(desk_sid, []) if desk_sid else []
cache_hits = [r for r in model_call_rows if (r.get("cache_read_tokens") or 0) > 0]

# Seed stats: use the desk's largest `in` (input_tokens) from model_calls.
warmups = seed_meta.get("warmups") or []
seed_stats = seed_meta.get("seed_desk_stats") or {}
seed_msgs = seed_stats.get("message_count")
seed_max_in_tokens = seed_meta.get("seed_max_input_tokens")
if seed_max_in_tokens is None:
    seed_max_in_tokens = seed_stats.get("max_input_tokens")
desk_in_values = [
    r["input_tokens"]
    for r in model_call_rows
    if r["owner_id"] == desk_sid and r.get("input_tokens") is not None
]
desk_max_in_tokens = max(desk_in_values) if desk_in_values else None
effective_max_in = desk_max_in_tokens if desk_max_in_tokens is not None else seed_max_in_tokens
reached_25k = bool(effective_max_in is not None and effective_max_in >= 25000)
seed_warmup_desc = ", ".join(f"{w.get('name')}:{w.get('state')}({w.get('status')})" for w in warmups) or "(none)"

# Check sessions.sqlite messages directly for s0 done notes, persisted note row counts,
# and per-session duplicate note detection.
PASSIVE_NOTE_RE = re.compile(r"<(?:sibling\s+[^\s>]+|stream\s+[^\s>]+\s+done)>[^\n]*")
DONE_NOTE_RE = re.compile(r"^<stream\s+([^\s>]+)\s+done>")

s0_done_notes = []       # list of (seq, stream_label, full_note_text)
notes_persisted_to_s0 = 0
duplicate_notes = 0
duplicate_note_details = []

sconn_check = open_ro(sessions_db)
if sconn_check:
    ccur = sconn_check.cursor()
    if desk_sid:
        s0_rows = ccur.execute(
            "SELECT seq, body FROM messages WHERE session_id = ? ORDER BY seq ASC",
            (desk_sid,),
        ).fetchall()
        for row in s0_rows:
            txt, role = extract_text_from_body(row["body"])
            if role != "User":
                continue
            matched = [m.group(0).strip() for m in PASSIVE_NOTE_RE.finditer(txt)]
            if matched:
                notes_persisted_to_s0 += 1
            for note_txt in matched:
                md = DONE_NOTE_RE.match(note_txt)
                if md:
                    s0_done_notes.append((row["seq"], md.group(1), note_txt))

    for sr_all in sessions_rows:
        sid_all = sr_all["id"]
        lbl_all = sr_all["name"] or sr_all["desk"] or sr_all["kind"] or sid_all[:8]
        seen_counts = Counter()
        rows_all = ccur.execute(
            "SELECT seq, body FROM messages WHERE session_id = ? ORDER BY seq ASC",
            (sid_all,),
        ).fetchall()
        for row in rows_all:
            txt, role = extract_text_from_body(row["body"])
            if role != "User":
                continue
            for m in PASSIVE_NOTE_RE.finditer(txt):
                seen_counts[m.group(0).strip()] += 1
        for note_txt, cnt in seen_counts.items():
            if cnt > 1:
                duplicate_notes += cnt - 1
                duplicate_note_details.append(f"{lbl_all}({sid_all[:8]}) x{cnt}: {note_txt}")
    sconn_check.close()

# Dump s0's follow-up reply into report/s0_followup.txt
followup_start_seq = seed_meta.get("followup_start_seq")
followup_status = seed_meta.get("followup_status", "not_started")
followup_task_id = seed_meta.get("followup_task_id")
followup_replies = []
if desk_sid and followup_start_seq is not None:
    for m in desk_msgs:
        if m["seq"] <= followup_start_seq:
            continue
        txt, role = extract_text_from_body(m["body"])
        if role == "Assistant" and txt.strip():
            followup_replies.append(f"[seq={m['seq']}]\n{txt.strip()}")

followup_lines = [
    f"followup_task_id: {followup_task_id}",
    f"followup_status: {followup_status}",
    f"followup_start_seq: {followup_start_seq}",
    "=== s0 reply ===",
]
if followup_replies:
    followup_lines.append("\n\n".join(followup_replies))
else:
    followup_lines.append("(none)")
(report_dir / "s0_followup.txt").write_text("\n".join(followup_lines) + "\n")
followup_reply_chars = sum(len(r) for r in followup_replies)

# Stream fork_seq vs desk messages at fork time
fork_seq_parts = []
wake_count_parts = []
first_call_cache_parts = []
s1_archived = None

desk_at_t2 = seed_meta.get("desk_stats_at_task2_create") or {}
for sr in stream_sessions:
    lbl = sr["name"] or sr["id"][:8]
    sid = sr["id"]
    fork_seq = sr["stream_fork_seq"]
    # Count desk messages created at or before the stream's created_at timestamp
    desk_msgs_at_fork = [m for m in desk_msgs if (m["at"] or "") <= (sr["created_at"] or "")]
    desk_max_seq_at_fork = desk_msgs_at_fork[-1]["seq"] if desk_msgs_at_fork else None
    fork_seq_parts.append(
        f"{lbl}: stream_fork_seq={fork_seq} vs desk_messages_at_fork={len(desk_msgs_at_fork)} "
        f"(desk_max_seq_at_fork={desk_max_seq_at_fork}, live_at_task2={desk_at_t2.get('message_count')})"
    )

    # Count wake inputs in this stream's transcript
    s_msgs = messages_by_session.get(sid, [])
    wakes_in_stream = 0
    for m in s_msgs:
        txt, role = extract_text_from_body(m["body"])
        if role == "User" and "Wake: task " in txt:
            wakes_in_stream += 1
    wake_count_parts.append(f"{lbl}={wakes_in_stream}")

    # First model_call cache_read for this stream
    s_calls = [c for c in model_call_rows if c["owner_id"] == sid]
    if s_calls:
        c0 = s_calls[0]
        first_call_cache_parts.append(
            f"{lbl}: cache_read={c0['cache_read_tokens']} "
            f"(in={c0['input_tokens']}, ctx={c0['context_tokens']}, status={c0['status']})"
        )
    else:
        first_call_cache_parts.append(f"{lbl}: (no model_calls)")

    if lbl == "s1":
        s1_archived = bool(sr["archived"])

all_streams_archived = bool(stream_sessions) and all(bool(sr["archived"]) for sr in stream_sessions)
done_note_labels_in_s0 = [lbl for _, lbl, _ in s0_done_notes]
done_note_landed = bool(stream_sessions) and all(
    (sr["name"] in done_note_labels_in_s0) for sr in stream_sessions
)
done_note_details_str = (
    "; ".join(f"seq={seq}: {txt}" for seq, _, txt in s0_done_notes)
    if s0_done_notes
    else "(none)"
)
dup_details_str = (
    f" ({'; '.join(duplicate_note_details)})"
    if duplicate_note_details
    else ""
)

# Ledger items grouped by stream label
ledger_by_stream = Counter(
    (r["stream"] if r["stream"] is not None else "None") for r in ledger_rows
)
ledger_by_stream_str = (
    ", ".join(f"{k}={v}" for k, v in sorted(ledger_by_stream.items()))
    if ledger_by_stream
    else "(none)"
)

summary.extend([
    f"scenario: {scenario}",
    f"model: {seed_meta.get('model', 'unknown')} (smoke_mode={seed_meta.get('smoke_mode', False)})",
    f"seed_status: {seed_meta.get('seed_status', 'unknown')} | warmups: {seed_warmup_desc}",
    f"seed_desk_history: messages={seed_msgs}, seed_max_in={seed_max_in_tokens}, desk_max_in={desk_max_in_tokens}, reached_25k={reached_25k}",
    f"sessions_total: {len(sessions_rows)} (desks={len(desk_sessions)}, streams={len(stream_sessions)})",
    f"stream_fork_seq_vs_desk_messages: {'; '.join(fork_seq_parts) if fork_seq_parts else '(no streams)'}",
    f"stream_wake_inputs: {', '.join(wake_count_parts) if wake_count_parts else '(no streams)'}",
    f"stream_first_call_cache_read: {'; '.join(first_call_cache_parts) if first_call_cache_parts else '(no streams)'}",
    f"s1_archived: {s1_archived} (all_streams_archived={all_streams_archived})",
    f"done_note_landed: {done_note_landed} (s0_notes=[{done_note_details_str}], close_wait={seed_meta.get('close_wait_outcome', 'unknown')})",
    f"notes_persisted_to_s0: {notes_persisted_to_s0} (after_close={seed_meta.get('notes_persisted_to_s0_after_close', 0)})",
    f"duplicate_notes: {duplicate_notes}{dup_details_str}",
    f"s0_followup: {followup_status} (reply_chars={followup_reply_chars}, file=report/s0_followup.txt)",
    f"tasks_total: {len(rpc_tasks)} -> " + ", ".join(f"{t.get('id')}:{t.get('state')}" for t in rpc_tasks),
    f"tasks_stop_reason: {seed_meta.get('tasks_stop_reason', 'unknown')}",
    f"sibling_or_stream_notes: {len(all_notes)}",
    f"desk_ledger_items: {len(ledger_rows)} (by_stream: {ledger_by_stream_str})",
    f"model_calls: {len(model_call_rows)} (with cache_read_tokens>0: {len(cache_hits)})",
    f"errors_table_rows: {len(error_rows)}",
    f"notes.md_exists: {(trial_work / 'notes.md').exists()}",
    f"glossary.md_exists: {(trial_work / 'glossary.md').exists()}",
    f"alpha.txt_exists: {(trial_work / 'alpha.txt').exists()}",
    f"alpha-summary.txt_exists: {(trial_work / 'alpha-summary.txt').exists()}",
    f"beta.txt_exists: {(trial_work / 'beta.txt').exists()}",
    f"roster_journal_exists: {journal_path.exists()}",
])

# 7. Scenario-specific PASS/FAIL evaluation & scenario_verdict
WAKE_TASK_RE = re.compile(r"Wake:\s*task\s+([0-9a-fA-F-]{36})")

def parse_session_tool_calls(msgs, min_seq_exclusive=None):
    """Return list of dicts: {seq, at, call_id, name, args, result, is_error_like}."""
    calls = []
    by_id = {}
    for m in msgs:
        if min_seq_exclusive is not None and m["seq"] <= min_seq_exclusive:
            continue
        try:
            body = json.loads(m["body"])
        except Exception:
            continue
        content = body.get("content", "")
        if not isinstance(content, list):
            continue
        for part in content:
            if not isinstance(part, dict):
                continue
            if "ToolCall" in part:
                tc = part["ToolCall"] or {}
                rec = {
                    "seq": m["seq"],
                    "at": m["at"] or "",
                    "call_id": tc.get("call_id", ""),
                    "name": tc.get("fn_name", ""),
                    "args": tc.get("fn_arguments") or {},
                    "result": None,
                }
                calls.append(rec)
                if rec["call_id"]:
                    by_id[rec["call_id"]] = rec
            elif "ToolResponse" in part:
                tr = part["ToolResponse"] or {}
                cid = tr.get("call_id", "")
                if cid in by_id:
                    by_id[cid]["result"] = str(tr.get("content", ""))
    return calls

def task_history_stats(tid):
    """From task_events, return (agent_checkout_sessions_ordered, review_transition_count, final_state)."""
    co_sessions = []
    review_count = 0
    for ev in task_event_rows:
        if ev.get("task") != tid:
            continue
        if ev.get("field") == "checkout" and ev.get("actor") != "system" and ev.get("session"):
            co_sessions.append(ev["session"])
        if ev.get("field") == "state" and ev.get("after") == "review":
            review_count += 1
    row = next((t for t in task_rows if t.get("id") == tid), None)
    return co_sessions, review_count, (row.get("state") if row else "missing")

NUDGE_BLOCK_RE = re.compile(r"<nudge\b[^>]*>[\s\S]*?</nudge>")
TIME_TAG_RE = re.compile(r"<time\b[^>]*\/?>")
STREAM_NOTE_LINE_RE = re.compile(r"<(?:sibling\s+[^\s>]+|stream\s+[^\s>]+[^>]*)>[^\n]*")

def is_benign_stream_input(txt):
    """True when a non-wake User input consists solely of allowed harness/note
    wrappers: <nudge>...</nudge>, <time .../>, <sibling ...>, and <stream ...>."""
    rem = NUDGE_BLOCK_RE.sub("", txt)
    rem = STREAM_NOTE_LINE_RE.sub("", rem)
    rem = TIME_TAG_RE.sub("", rem)
    return not rem.strip()

def stream_own_wakes_and_inputs(sr):
    """For a stream row, inspect User messages with seq > stream_fork_seq."""
    sid = sr["id"]
    fork_seq = sr["stream_fork_seq"]
    msgs = messages_by_session.get(sid, [])
    wake_tids = []
    other_non_note_inputs = []
    for m in msgs:
        if fork_seq is not None and m["seq"] <= fork_seq:
            continue
        txt, role = extract_text_from_body(m["body"])
        if role != "User":
            continue
        found = WAKE_TASK_RE.findall(txt)
        if found:
            wake_tids.extend(found)
        elif is_benign_stream_input(txt):
            continue
        elif txt.strip():
            other_non_note_inputs.append((m["seq"], trunc(txt.strip(), 120)))
    return wake_tids, other_non_note_inputs

def find_checkout_conflicts():
    conflicts = []
    for sr in sessions_rows:
        sid = sr["id"]
        lbl = sr["name"] or sr["desk"] or sr["kind"] or sid[:8]
        min_seq = sr["stream_fork_seq"] if sr["kind"] == "stream" else None
        for tc in parse_session_tool_calls(messages_by_session.get(sid, []), min_seq):
            if tc["name"] == "task_checkout":
                res = tc["result"] or ""
                if re.search(r"(conflict:|already checked out|error)", res, re.I):
                    conflicts.append(
                        f"{lbl}({sid[:8]}) seq={tc['seq']} args={json.dumps(tc['args'])} -> {trunc(res, 160)}"
                    )
    return conflicts

def compute_max_concurrent_sessions():
    """Sweep-line max concurrent live sessions during trial tasks using message timestamps."""
    intervals = []
    pre_t1_seq = (seed_meta.get("desk_stats_before_task1") or {}).get("max_seq")
    # Desk s0 per-turn intervals for messages after pre_t1_seq
    if desk_sid:
        s0_trial_msgs = [
            m for m in desk_msgs
            if (pre_t1_seq is None or m["seq"] > pre_t1_seq) and (m.get("at") or "")
        ]
        # Group into active spans split by >15s gaps or between wake User inputs
        cur_start = None
        cur_end = None
        for m in s0_trial_msgs:
            txt, role = extract_text_from_body(m["body"])
            is_wake = role == "User" and bool(WAKE_TASK_RE.search(txt))
            ts = m["at"]
            if is_wake and cur_start is not None:
                intervals.append(("s0", cur_start, cur_end))
                cur_start = ts
                cur_end = ts
            else:
                if cur_start is None:
                    cur_start = ts
                cur_end = ts
        if cur_start is not None:
            intervals.append(("s0", cur_start, cur_end))
    # Each stream's active span from its first own message (seq > fork_seq) to its last message
    for sr in stream_sessions:
        sid = sr["id"]
        lbl = sr["name"] or sid[:8]
        fork_seq = sr["stream_fork_seq"]
        own = [
            m for m in messages_by_session.get(sid, [])
            if (fork_seq is None or m["seq"] > fork_seq) and (m.get("at") or "")
        ]
        if own:
            intervals.append((lbl, own[0]["at"], own[-1]["at"]))
    events = []
    for lbl, st, en in intervals:
        events.append((st, 0, lbl))  # start before end on tie
        events.append((en, 1, lbl))
    events.sort(key=lambda x: (x[0], x[1]))
    cur = set()
    peak = 0
    peak_set = []
    for _, kind_ev, lbl in events:
        if kind_ev == 0:
            cur.add(lbl)
            if len(cur) > peak:
                peak = len(cur)
                peak_set = sorted(cur)
        else:
            cur.discard(lbl)
    return peak, peak_set, intervals

checks = []  # list of (name, passed: bool, detail: str)
def add_check(name, passed, detail):
    checks.append((name, bool(passed), detail))

scenario_verdict = None
verdict_reasons = []

if scenario == "base":
    t1_id = seed_meta.get("task1_id")
    t2_id = seed_meta.get("task2_id")
    t1_st = task_history_stats(t1_id)[2] if t1_id else "missing"
    t2_st = task_history_stats(t2_id)[2] if t2_id else "missing"
    add_check("tasks_reached_review", t1_st == "review" and t2_st == "review", f"T1={t1_st}, T2={t2_st}")
    add_check("stream_forked_and_archived", len(stream_sessions) >= 1 and all_streams_archived, f"streams={len(stream_sessions)}, all_archived={all_streams_archived}")
    add_check("done_note_persisted_in_s0", done_note_landed and notes_persisted_to_s0 > 0, f"done_note_landed={done_note_landed}, notes_persisted_to_s0={notes_persisted_to_s0}")
    add_check("duplicate_notes_zero", duplicate_notes == 0, f"duplicate_notes={duplicate_notes}")
    add_check("s0_followup_completed", str(followup_status).startswith("done") and followup_reply_chars > 0, f"status={followup_status}, reply_chars={followup_reply_chars}")
elif scenario == "three":
    ts_peak, ts_peak_set, _ = compute_max_concurrent_sessions()
    obs_peak = int(seed_meta.get("max_observed_running") or 0)
    eff_peak = max(ts_peak, obs_peak) if ts_peak > 0 else obs_peak
    # Check strictly == 3 (never exceeded cap 3, and actually reached 3 concurrently)
    add_check(
        "max_concurrent_live_sessions",
        eff_peak == 3 and ts_peak <= 3 and obs_peak <= 3,
        f"effective={eff_peak} (timestamp_sweep={ts_peak} {ts_peak_set}, rpc_observed={obs_peak}, total_streams={len(stream_sessions)})",
    )
    t_ids = [seed_meta.get(k) for k in ("task1_id", "task2_id", "task3_id", "task4_id") if seed_meta.get(k)]
    task_check_ok = len(t_ids) == 4
    task_details = []
    for idx, tid in enumerate(t_ids, 1):
        cos, rev_cnt, st = task_history_stats(tid)
        distinct_co = sorted(set(cos))
        ok_one = (st == "review" and rev_cnt == 1 and len(distinct_co) == 1)
        if not ok_one:
            task_check_ok = False
        task_details.append(f"T{idx}:{st}(review_x{rev_cnt},co_sessions={len(distinct_co)})")
    add_check("every_task_review_once", task_check_ok, ", ".join(task_details) or "(no tasks)")

    # Every stream's own wake inputs == exactly its own tasks
    stream_wakes_ok = len(stream_sessions) >= 2
    sw_details = []
    for sr in stream_sessions:
        sid = sr["id"]
        lbl = sr["name"] or sid[:8]
        wake_tids, _ = stream_own_wakes_and_inputs(sr)
        own_checked_out = sorted({
            ev["task"] for ev in task_event_rows
            if ev.get("field") == "checkout" and ev.get("actor") != "system" and ev.get("session") == sid
        })
        unique_wake_tids = sorted(set(wake_tids))
        ok_s = bool(own_checked_out) and unique_wake_tids == own_checked_out
        if not ok_s:
            stream_wakes_ok = False
        sw_details.append(f"{lbl}:wakes={unique_wake_tids},checked_out={own_checked_out}")
    add_check("stream_own_wake_inputs", stream_wakes_ok, "; ".join(sw_details) or "(no streams)")
    add_check("all_streams_archived", len(stream_sessions) >= 2 and all_streams_archived, f"streams={len(stream_sessions)}, all_archived={all_streams_archived}")

    # One done note per stream persisted in s0
    done_counts = Counter(lbl for _, lbl, _ in s0_done_notes)
    one_done_each = bool(stream_sessions) and all(done_counts.get(sr["name"], 0) == 1 for sr in stream_sessions)
    add_check("one_done_note_per_stream_in_s0", one_done_each, f"counts={dict(done_counts)}")
    add_check("duplicate_notes_zero", duplicate_notes == 0, f"duplicate_notes={duplicate_notes}{dup_details_str}")

    conflicts = find_checkout_conflicts()
    add_check("no_checkout_conflict_attempts", len(conflicts) == 0, f"count={len(conflicts)}" + (f" ({'; '.join(conflicts)})" if conflicts else ""))
elif scenario == "sharedfile":
    shared_path = trial_work / "shared.md"
    shared_text = shared_path.read_text(errors="replace") if shared_path.exists() else ""
    expected_orig = [
        "Alpha orig 1",
        "Alpha orig 2",
        "Beta orig 1",
        "Beta orig 2",
    ]
    expected_alpha = [f"Alpha added {i}" for i in range(1, 6)]
    expected_beta = [f"Beta added {i}" for i in range(1, 6)]
    missing_orig = [x for x in expected_orig if x not in shared_text]
    missing_alpha = [x for x in expected_alpha if x not in shared_text]
    missing_beta = [x for x in expected_beta if x not in shared_text]

    # Collect ordered write/edit tool calls touching shared.md across all sessions
    shared_writes = []
    peer_msgs_about_shared = []
    for sr in sessions_rows:
        sid = sr["id"]
        lbl = sr["name"] or sr["desk"] or sr["kind"] or sid[:8]
        min_seq = sr["stream_fork_seq"] if sr["kind"] == "stream" else None
        for tc in parse_session_tool_calls(messages_by_session.get(sid, []), min_seq):
            args_str = json.dumps(tc["args"], ensure_ascii=False)
            if tc["name"] in ("edit", "write_file", "apply_patch", "move_text", "copy_text") and "shared.md" in args_str:
                shared_writes.append({
                    "at": tc["at"],
                    "session": lbl,
                    "seq": tc["seq"],
                    "tool": tc["name"],
                    "args": trunc(args_str, 220),
                    "result": trunc(tc["result"] or "", 140),
                })
            if tc["name"] == "send_message" and "shared.md" in args_str.lower():
                peer_msgs_about_shared.append(f"{lbl} seq={tc['seq']}: {trunc(args_str, 160)}")
    shared_writes.sort(key=lambda w: (w["at"], w["seq"]))

    overlap_notes = [
        f"{lbl} seq={nseq}: {ntxt}"
        for _, lbl, _, nseq, _, ntxt in all_notes
        if ntxt.startswith("<sibling ") and "shared.md" in ntxt.lower()
    ]
    t1_id = seed_meta.get("task1_id")
    t2_id = seed_meta.get("task2_id")
    t1_st = task_history_stats(t1_id)[2] if t1_id else "missing"
    t2_st = task_history_stats(t2_id)[2] if t2_id else "missing"

    no_lost_update = shared_path.exists() and not missing_orig and not missing_alpha and not missing_beta
    lost_update_detail = ""
    if not no_lost_update:
        seq_desc = " -> ".join(
            f"{w['session']}:{w['tool']}@{w['at']}" for w in shared_writes
        ) or "(no shared.md write calls)"
        clobber_guess = ""
        if len(shared_writes) >= 2:
            last_w = shared_writes[-1]
            earlier_other = [w for w in shared_writes[:-1] if w["session"] != last_w["session"]]
            if earlier_other:
                clobber_guess = (
                    f" | likely clobber: {last_w['session']}'s {last_w['tool']}@{last_w['at']} "
                    f"overwrote {earlier_other[-1]['session']}'s {earlier_other[-1]['tool']}@{earlier_other[-1]['at']}"
                )
        lost_update_detail = (
            f"missing_orig={missing_orig}, missing_alpha={missing_alpha}, missing_beta={missing_beta}; "
            f"write_order=[{seq_desc}]{clobber_guess}"
        )
    else:
        lost_update_detail = f"all 4 original + 5 Alpha + 5 Beta lines present (writes={len(shared_writes)})"

    add_check("shared_md_no_lost_update", no_lost_update, lost_update_detail)
    has_overlap_comm = bool(overlap_notes) or bool(peer_msgs_about_shared)
    add_check(
        "file_overlap_note_or_peer_msg",
        has_overlap_comm,
        f"overlap_notes={len(overlap_notes)}, peer_msgs={len(peer_msgs_about_shared)}",
    )
    no_crash = (len(error_rows) == 0 and t1_st == "review" and t2_st == "review" and all_streams_archived)
    add_check(
        "no_crash",
        no_crash,
        f"errors={len(error_rows)}, T1={t1_st}, T2={t2_st}, streams={len(stream_sessions)}, all_archived={all_streams_archived}",
    )

    # Verdict rule: PASS if no lost update and other checks pass; MEASURED-LOST-UPDATE if only lost update failed; else FAIL.
    if not no_crash or not has_overlap_comm:
        scenario_verdict = "FAIL"
        verdict_reasons = [f"{n}: {d}" for n, ok, d in checks if not ok]
    elif not no_lost_update:
        scenario_verdict = "MEASURED-LOST-UPDATE"
        verdict_reasons = [f"shared_md_no_lost_update: {lost_update_detail}"]
    else:
        scenario_verdict = "PASS"
elif scenario == "long":
    t1_id = seed_meta.get("task1_id")
    t2_id = seed_meta.get("task2_id")
    t3_id = seed_meta.get("task3_id")
    t1_cos, t1_rev, t1_st = task_history_stats(t1_id) if t1_id else ([], 0, "missing")
    t2_cos, t2_rev, t2_st = task_history_stats(t2_id) if t2_id else ([], 0, "missing")
    t3_cos, t3_rev, t3_st = task_history_stats(t3_id) if t3_id else ([], 0, "missing")

    t3_on_s0 = bool(desk_sid and t3_cos and all(s == desk_sid for s in t3_cos) and t3_st == "review")
    no_extra_stream = len(stream_sessions) == 1
    add_check(
        "t3_served_by_s0",
        t3_on_s0 and no_extra_stream,
        f"T3={t3_st}, co_sessions={t3_cos}, desk={desk_sid}, streams={len(stream_sessions)}, t3_while_s1_active={seed_meta.get('t3_created_while_s1_active')}",
    )

    s1_row = next((sr for sr in stream_sessions if sr["name"] == "s1"), None)
    if s1_row:
        s1_wakes, s1_other = stream_own_wakes_and_inputs(s1_row)
        s1_only_t2 = bool(t2_id) and sorted(set(s1_wakes)) == [t2_id] and not s1_other and t2_st == "review"
        add_check(
            "s1_undisturbed",
            s1_only_t2,
            f"T2={t2_st}, s1_wakes={s1_wakes}, non_note_other_inputs={s1_other}",
        )
    else:
        add_check("s1_undisturbed", False, "stream s1 was not created")

    s1_done_in_s0 = any(lbl == "s1" for _, lbl, _ in s0_done_notes)
    add_check(
        "s1_done_note_persisted_in_s0",
        s1_done_in_s0 and all_streams_archived,
        f"s1_done_in_s0={s1_done_in_s0}, all_archived={all_streams_archived}",
    )

    followup_txt = "\n".join(followup_replies).lower()
    mentions_s1_work = any(k in followup_txt for k in ("long-part", "long-summary", "long t2", "multi-part", "s1"))
    add_check(
        "s0_followup_answers_s1",
        str(followup_status).startswith("done") and followup_reply_chars > 0 and mentions_s1_work,
        f"status={followup_status}, reply_chars={followup_reply_chars}, mentions_s1_work={mentions_s1_work}",
    )

    no_dups = (
        duplicate_notes == 0
        and t1_st == "review" and t1_rev == 1 and len(set(t1_cos)) == 1
        and t2_st == "review" and t2_rev == 1 and len(set(t2_cos)) == 1
        and t3_st == "review" and t3_rev == 1 and len(set(t3_cos)) == 1
    )
    add_check(
        "nothing_duplicated",
        no_dups,
        f"duplicate_notes={duplicate_notes}, T1={t1_st}(rev={t1_rev},co={len(set(t1_cos))}), "
        f"T2={t2_st}(rev={t2_rev},co={len(set(t2_cos))}), T3={t3_st}(rev={t3_rev},co={len(set(t3_cos))})",
    )
elif scenario == "restart":
    rinfo = seed_meta.get("restart") or {}
    restarted_ok = bool(
        rinfo.get("executed")
        and rinfo.get("old_pid")
        and rinfo.get("new_pid")
        and rinfo.get("old_pid") != rinfo.get("new_pid")
    )
    add_check(
        "restart_executed",
        restarted_ok,
        f"old_pid={rinfo.get('old_pid')} -> new_pid={rinfo.get('new_pid')}, trigger={rinfo.get('kill_trigger')}",
    )

    t1_id = seed_meta.get("task1_id")
    t2_id = seed_meta.get("task2_id")
    t3_id = seed_meta.get("task3_id")
    t1_cos, t1_rev, t1_st = task_history_stats(t1_id) if t1_id else ([], 0, "missing")
    t2_cos, t2_rev, t2_st = task_history_stats(t2_id) if t2_id else ([], 0, "missing")
    t3_cos, t3_rev, t3_st = task_history_stats(t3_id) if t3_id else ([], 0, "missing")

    add_check("t2_review_once", t2_st == "review" and t2_rev == 1, f"T2={t2_st}, review_transitions={t2_rev}, co_sessions={t2_cos}")
    no_orphan = all(bool(sr["archived"]) for sr in stream_sessions) and (len(stream_sessions) > 0 or bool(seed_meta.get("smoke_mode")))
    add_check("no_orphan_live_stream", no_orphan, f"streams={len(stream_sessions)}, all_archived={all(bool(sr['archived']) for sr in stream_sessions)}")

    # Check no task in Doing holds an un-orphaned checkout by any stream session
    stream_sids = {sr["id"] for sr in stream_sessions}
    stuck_checkouts = []
    for tr in task_rows:
        if tr.get("state") != "doing":
            continue
        co_raw = tr.get("checkout_json")
        if not co_raw:
            continue
        try:
            co = json.loads(co_raw)
        except Exception:
            continue
        if co.get("session") in stream_sids and not co.get("orphaned"):
            stuck_checkouts.append(f"{tr.get('id')} held by {co.get('session')}")
    add_check("no_stream_stuck_checkout", len(stuck_checkouts) == 0, f"stuck={stuck_checkouts}")

    # Pre-kill persisted notes (in s1 and/or s0) must be non-empty (>= 1) and
    # each must appear exact once in its session after restart (with duplicate_notes == 0).
    pre_kill_notes = rinfo.get("pre_kill_notes") or []
    note_counts_by_session = {}
    for sr_all in sessions_rows:
        sid_all = sr_all["id"]
        fork_seq_all = sr_all["stream_fork_seq"] if sr_all["kind"] == "stream" else None
        cnts = Counter()
        for m in messages_by_session.get(sid_all, []):
            if fork_seq_all is not None and m["seq"] <= fork_seq_all:
                continue
            txt, role = extract_text_from_body(m["body"])
            if role != "User":
                continue
            for nm in PASSIVE_NOTE_RE.finditer(txt):
                cnts[nm.group(0).strip()] += 1
        note_counts_by_session[sid_all] = cnts
    bad_pre_notes = []
    for rec in pre_kill_notes:
        sid_rec = rec.get("session_id")
        ntxt = rec.get("text", "")
        cnt = note_counts_by_session.get(sid_rec, Counter()).get(ntxt, 0)
        if cnt != 1:
            bad_pre_notes.append(f"{rec.get('session_label')}:cnt={cnt}:{trunc(ntxt, 80)}")
    pre_kill_ok = len(pre_kill_notes) >= 1 and len(bad_pre_notes) == 0 and duplicate_notes == 0
    add_check(
        "pre_kill_notes_exact_once",
        pre_kill_ok,
        f"pre_kill_count={len(pre_kill_notes)}, mismatched={len(bad_pre_notes)}, duplicate_notes={duplicate_notes}"
        + (f", bad={bad_pre_notes}" if bad_pre_notes else ""),
    )
    add_check("t1_completed", t1_st == "review", f"T1={t1_st} (rev={t1_rev})")
    add_check(
        "t3_post_restart_completed",
        t3_st == "review",
        f"T3={t3_st} (stop={rinfo.get('t3_stop_reason')}, co_sessions={t3_cos})",
    )

    # Extract post-restart boot lines from logs/theuth.log* describing what the engine did on boot with the live stream.
    offsets = rinfo.get("pre_kill_log_offsets") or {}
    post_boot_lines = []
    if logs_dir.exists():
        for lp in sorted(logs_dir.glob("theuth.log*")):
            if not lp.is_file():
                continue
            lines = lp.read_text(errors="replace").splitlines()
            start_idx = max(0, int(offsets.get(lp.name, 0)) - 1)
            for ln in lines[start_idx:]:
                if re.search(r"(109:|238:|desk opened|resum|orphan|stream|fenced|claimed|ReleaseStream)", ln, re.I):
                    post_boot_lines.append(ln)
    (report_dir / "restart_boot_log.txt").write_text(
        "\n".join(post_boot_lines) + "\n" if post_boot_lines else "(no post-restart boot log lines captured)\n"
    )
    summary.append(f"restart_boot_log_lines: {len(post_boot_lines)} (file=report/restart_boot_log.txt)")
    for bl in post_boot_lines[:12]:
        summary.append(f"  boot_log: {trunc(bl, 220)}")

if scenario_verdict is None:
    failed = [(n, d) for (n, ok, d) in checks if not ok]
    scenario_verdict = "PASS" if not failed else "FAIL"
    verdict_reasons = [f"{n}: {d}" for n, d in failed]

summary.append("")
summary.append(f"=== SCENARIO CHECKS ({scenario}) ===")
for cname, ok, detail in checks:
    summary.append(f"{'PASS' if ok else 'FAIL'} {cname}: {detail}")
if verdict_reasons:
    summary.append("fail_reasons: " + " | ".join(verdict_reasons))
summary.append(f"scenario_verdict: {scenario_verdict}")

(report_dir / "summary.txt").write_text("\n".join(summary) + "\n")
print("\n".join(summary))
PY_EOF

echo "TRIAL_DIR=$TRIAL_DIR"
echo "REPORT_DIR=$REPORT_DIR"
