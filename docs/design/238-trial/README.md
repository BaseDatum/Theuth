# Design 238 — Desk Streams Live Trial Harness

Isolated two-stream live validation harness following `docs/design/238-desk-streams-contract.md` §5 (Option a).

## How to run

```bash
GOOGLE_API_KEY="<your-gemini-api-key>" bash /tmp/desk-fork/trial/trial.sh
```

### Environment variables

- **`GOOGLE_API_KEY`** (required for a live run): API key for the built-in `google` provider.
  - Provider resolution in `crates/agent/src/supervisor.rs::Auth::google_key`: vault `google` → legacy vault `gemini` → `GEMINI_API_KEY` → `GOOGLE_API_KEY` → `GOOGLE_GENERATIVE_AI_API_KEY`.
  - `crates/models/data/models.json` (`"google"` provider) lists `GOOGLE_API_KEY`, `GOOGLE_GENERATIVE_AI_API_KEY`, `GEMINI_API_KEY`.
  - `trial.sh` exports `GEMINI_API_KEY` and `GOOGLE_GENERATIVE_AI_API_KEY` from `GOOGLE_API_KEY` and clears unrelated provider keys so only the supplied Google key is used.
- **`TRIAL_MODEL`** (optional, default `google/gemini-2.5-flash`): built-in `google` provider flash model from `crates/models/data/models.json` (`protocol: gemini`, `tool_call: true`, `cost.cache_read: 0.03`).
- **`TRIAL_PORT`** (optional, default auto-selected free loopback port): isolated loopback RPC port. Never `7777`; fails fast if occupied when set explicitly.
- **`TRIAL_TIMEOUT_SECS`** (optional, default `600`): maximum seconds to wait for both tasks to leave `todo`/`doing`.
- **`T_BIN`** (optional, default `/Users/sky/Develop/skymoore/theuth-238/target/debug/t`): path to the built debug `t` binary.

### Smoke test (no real API key)

```bash
GOOGLE_API_KEY=invalid bash /tmp/desk-fork/trial/trial.sh
```

Boots the isolated headless engine, verifies `trial-desk` (`memory: log`, `streams: 2`) via `agent_get`, submits Task 1 and Task 2 via WebSocket JSON-RPC, observes the expected invalid-key model failure, stops the engine, and dumps the full report directory without deleting `TRIAL_DIR`.

## Isolation guarantees

- Scrubs all inherited `THEUTH_*` environment variables (such as `THEUTH_RPC__LISTEN` and `THEUTH_DATA_DIR`) and unrelated provider API keys before launching the isolated instance.
- Creates a fresh `TRIAL_DIR` via `mktemp -d /tmp/desk-fork/trial/run.XXXX` and passes `--data-dir "$TRIAL_DIR"` + `THEUTH_DATA_DIR="$TRIAL_DIR"`. Never touches `~/.theuth`.
- Uses `secrets.key_store: file` so macOS Keychain is never touched.
- Binds RPC only to `127.0.0.1:${TRIAL_PORT}` (dynamically chosen free port, never `7777`) and sets `mesh.relay: none`, `mesh.discovery: false`, `mesh.bind: 127.0.0.1:0`, `mesh.nearby: false`.
- Disables approvals (`tools.approvals: false`), disables document sharing (`documents.sharing: disabled`; public sharing defaults off in the fresh store), and disables all external channels/subsystems (`link`, `nodes`, `a2a`, `signal`, `slack`, `telegram`, `schedule`, `update`, `dreaming`, `sandbox`, `plugins`, `autoresearch`, `decision`, `double`, `voice`, `talk`, `meeting`, `computer`, `browser`, `mcp_server`, plus `subsystems.*: off`).
- Never deletes `TRIAL_DIR`; prints `TRIAL_DIR=...` and `REPORT_DIR=...` on exit.

## Output artifacts (`$TRIAL_DIR/report/`)

- `summary.txt` — high-level counts and pass-criteria flags
- `agent_check.json` — `agent_get("trial-desk")` verification (`memory: log`, `streams: 2`)
- `sessions.txt` / `sessions.json` — all session rows (`id`, `kind`, `parent`, `stream_of`, `stream_fork_seq`, `name`, `archived`, `desk`, `memory`, `title`)
- `transcripts.txt` and `transcripts/<label>_<id>.txt` — full readable transcript per session (role, tool calls, tool results truncated to 400 chars, `<sibling …>` / `<stream …>` note units)
- `sibling_notes.txt` — extracted `<sibling …>` and `<stream …>` note units across all streams
- `desk_ledger_items.txt` — `desk_ledger_items` and `desk_ledger_meta`
- `model_calls.txt` — `model_calls` token and prompt-cache stats (`input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`)
- `tasks.txt` / `tasks.json` — final task states, checkout sessions, and `tasks.sqlite` wakes
- `journal_check.txt` — whether `roster/journal/trial-desk.md` exists and which session (if any) referenced/wrote it
- `work_files.txt` — `alpha.txt`, `alpha-summary.txt`, and `beta.txt` contents and line counts
- `errors.txt` — `sessions.sqlite` `errors` rows and instance log (`logs/theuth.log*`) error/warning lines
- `engine_log_tail.txt` — last 200 lines of the instance log (`logs/theuth.log*` plus any stdout/stderr `engine.log`)

## Pass criteria (contract §5 / design 238 §5)

1. **Two live streams:** Both `s0` (desk, `desk = 'trial-desk'`) and `s1` (`kind = 'stream'`, `stream_of = s0.id`, `parent = s0.id`, `name = 's1'`) exist and ran overlapping turns.
2. **Independent deliverables & checkouts:** Both `work/alpha.txt` (30-line poem) and `work/beta.txt` exist; both tasks left `todo`/`doing` (reached `review`) with distinct checkout sessions (`s0` vs `s1`).
3. **Coherent transcripts & bounded passive notes:** Neither stream confuses its own work with its sibling's; `<sibling …>` note volume per turn is ≤ 3 (guaranteed ≤ 1 per sibling turn); `s1` used `discover_peers` + `send_message` to contact `s0`; `s0` received `<stream s1 done> …` when `s1` finished and archived (`archived = 1`).
4. **Shared desk ledger & journal invariant:** `desk_ledger_items` contains decisions recorded by both `s0` and `s1` plus `s1`'s closed summary entry; `roster/journal/trial-desk.md` was **not** written by `s1`.
5. **Prompt cache stability:** `model_calls.cache_read_tokens > 0` on `s1` and on `s0` turns following a sibling note (when the provider reports implicit/explicit cache hits for the prompt size).
