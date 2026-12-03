# 232 — Terminal history as a first-class, searchable record

Status: design + frozen lane contract (2026-12-03).
Companion build contract: [`232-terminal-history-contract.md`](./232-terminal-history-contract.md).

## 0. Problem & Goals

Today terminal output in `theuth` is ephemeral, split, and unsearchable:

- **Owner terminals** (`OwnerTerminal`, `crates/tools/src/pty.rs:1504`) are created with `Log::new(None)` (`pty.rs:2751`) — no log file, no SQLite row, no history after close or engine restart.
- **Agent PTYs** (`StartPty`, `pty.rs:2293`) write `<root>/jobs/<session>/<id>.log`, but `CloseSessions` (`crates/tools/src/jobs.rs:2240-2325`) deletes those directories when a session closes, `job_log` refuses PTYs (`crates/agent/src/rpc_jobs/history.rs:158-160`), and `pty_screens` (`0033_durability.sql:96`) only keeps the last viewport snapshot.
- **Non-PTY `shell()` jobs** (`crates/tools/src/shell.rs`, `jobs.rs:1558`) write session-scoped log files that are also deleted on `CloseSessions` and never indexed for search.
- **No input attribution**: `write(pty, text, keys, human)` (`pty.rs:3548`) records only a transient `user_input: Option<Instant>` timestamp; neither human nor agent inputs are journaled.
- **No cross-engine or unified search**: `SearchCategory` (`crates/search/src/lib.rs:69`) covers sessions, artifacts, knowledge, notes, meetings, sources, and notebooks — never terminals.

This design makes every non-cell terminal a **first-class, durable, scrubbed, searchable record** with a stable ULID identity (`theuth://terminals/<ulid>`), unified across agent PTYs, owner terminals, and non-PTY `shell()` background jobs, across all three phases:

- **Phase 1**: Durable on-disk store + SQLite metadata + scrubbed transcripts + actor-attributed input journal + retention/pinning + zstd compression on close.
- **Phase 2**: `SearchCategory::Terminals` + `terminal_read` runtime tool + `theuth://terminals/<id>` links + owner RPCs + Desktop UI (Unified Library `terminal` adapter with `live`/`history` sub-types, `/terminals/$id` viewer, `JobsSheet` links, `SearchPanel` hits) + TUI/iOS search support.
- **Phase 3**: OSC 133 (`A`/`B`/`C`/`D`) + OSC 7 shell integration hooks + per-command segmentation + mesh replication of metadata/summaries and on-demand full transcript fetch over `ALPN_RPC`.

### Owner Decisions (Binding)

1. **Unified scope, strict cell exclusion.** Record every non-cell terminal in ONE history: agent PTYs (`start()`, `show_pty()`), owner terminals (`engine_shell` / `OpenOwnerTerminal`), and non-PTY `shell()` jobs. Cell kernels (`cell:` prefix, `CELL_COMMAND`, `CELL_LOG`, `StartPty.cell.is_some()`, `PtyHandle.cell == true`, per design 171 §12.1) are **strictly excluded** at every layer. `quiet: true` internal probes and `JobKind::Promoted` adopted tool calls are also excluded.
2. **Privacy (`agent_visible` + `visible_sessions`).** The owner can always list, search, read, pin, and inspect every terminal's history. An agent (`search()` tool, `terminal_read` tool) may search or read an owner terminal **only if** `agent_visible == true`. An owner terminal becomes `agent_visible = true` once any session attaches to it (`AttachWatcher`), sends to it (`SendInput`), waits on it (`Wait`), opens a screen on it (`Screen`), or calls `show_pty` on it. Record both `agent_visible` and the ordered, deduplicated list of `visible_sessions` that made it visible. Agent PTYs and `shell()` jobs start with `agent_visible = true` and their owning session in `visible_sessions`.
3. **Retention forever, bounded by size caps + zstd + pin.** No time-based TTL. Per-terminal raw cap (default `50 MiB`) truncates the middle while keeping head and tail. A configurable global cap (`terminals.history.max_total_bytes`, default `2 GiB`; `0` = unlimited) evicts the oldest unpinned settled/lost terminals first. A `pinned` flag exempts a terminal from global eviction. Raw transcripts compress with `zstd` on close (`raw.log` → `raw.log.zst`).
4. **Shell integration (OSC 133 A/B/C/D + OSC 7).** Enabled by default for **every** non-cell terminal `theuth` spawns — including agent `start()` interactive shells AND owner terminals opened inside `theuth` (`OpenOwnerTerminal` / `engine_shell` / `show_pty` login shell). Injected **only at spawn time** through the environment or a wrapper (`bash --rcfile` wrapper, `zsh` `ZDOTDIR` wrapper sourcing the real `~/.zshenv`/`~/.zshrc`, `fish --init-command`, `pwsh`). **Never modifies the user's dotfiles** (`~/.zshrc`, `~/.bashrc`, etc.), so shells started outside `theuth` stay untouched. Controlled by one kill-switch config key: `terminals.history.shell_integration` (default `true`). Passive parsing of OSC 133/7 emitted by any shell or prompt is always active and segments output best-effort into per-command rows (`terminal_commands`). Output without marks falls back cleanly to the actor-attributed input-event timeline (`events.jsonl`).
5. **Mesh architecture.** Replicate `terminal_records` (metadata + bounded plain-text summary) and `terminal_commands` (command rows + bounded previews) via the existing `replica::attach` mechanism in `Store::replicate_records` (`crates/agent/src/store.rs:1235`). Full transcripts (`raw.log(.zst)`, `plain.txt`, `events.jsonl`) remain on the owning engine and are fetched on demand over `ALPN_RPC` (`theuth/rpc/1`).

---

## 1. Architecture Overview

```
                     ┌──────────────────────────────────────────────────────────┐
                     │                    crates/tools                          │
  Owner UI ─────────▶│  OpenOwnerTerminal / OwnerTerminalInput / Resize / Close │
  Agent Tools ──────▶│  StartPty / Start (shell) / SendInput / Wait / Screen    │
  show_pty / attach ▶│  AttachWatcher                                           │
                     └─────────────────────────┬────────────────────────────────┘
                                               │ (non-cell guard: 171 §12.1)
                                               ▼
                     ┌──────────────────────────────────────────────────────────┐
                     │          TerminalRecorder (tools::terminal_log)          │
                     │  • mints TerminalRecordId (ULID)                         │
                     │  • streaming overlap scrubber → <dir>/raw.log            │
                     │  • termios ECHO check → <dir>/events.jsonl (Actor)       │
                     │  • OSC 133 A/B/C/D + OSC 7 scanner → CommandSegmenter    │
                     │  • async incremental vt100 worker → <dir>/plain.txt      │
                     │  • middle truncation (20% head / 80% tail)               │
                     │  • on close: final render + zstd → raw.log.zst           │
                     └─────────────────────────┬────────────────────────────────┘
                                               │ tools::Journal (async seam)
                                               ▼
                     ┌──────────────────────────────────────────────────────────┐
                     │          crates/agent (Store + StoreJournal)             │
                     │  SQLite (0083_terminal_history.sql):                     │
                     │    • terminal_records   ──┐                              │
                     │    • terminal_commands  ──┼─▶ replica::attach (ALPN_RECORDS)
                     │    • terminal_history_fts   (engine-local FTS5, rebuilt  │
                     │                              on local writes + peer sync)│
                     │  Disk: <data_dir>/terminals/<ulid>/                      │
                     │        {raw.log(.zst), plain.txt, events.jsonl}          │
                     └──────────┬──────────────────────────────┬────────────────┘
                                │                              │
                 owner scope    │                              │ agent scope (agent_visible=1)
                                ▼                              ▼
       ┌────────────────────────────────────┐   ┌───────────────────────────────────┐
       │ Owner RPCs (rpc_terminals.rs)      │   │ Agent Tools                       │
       │  • terminal_history_{list,get,     │   │  • search(categories=["terminals"])│
       │    read,events,commands,pin,delete}│   │  • terminal_read(...)             │
       │  • search RPC (SearchScope::Owner) │   │  (remote reads → ALPN_RPC)        │
       │  (remote reads → ALPN_RPC)         │   └───────────────────────────────────┘
       └────────────────┬───────────────────┘
                        ▼
       ┌────────────────────────────────────┐
       │ Desktop UI + TUI + iOS             │
       │  • Library terminal adapter        │
       │    (sub: live | history)           │
       │  • /terminals/$id viewer           │
       │  • JobsSheet / JobCard links       │
       │  • SearchPanel + theuth://terminals│
       └────────────────────────────────────┘
```

### Why `replica::attach` instead of `capture::ATTACHED` (`sessionsync`)?

Verified against `crates/agent/src/store/capture.rs:22-43` and `crates/agent/src/store.rs:1223-1259`:

- `capture::ATTACHED` (`sessionsync`, `ALPN_SESSIONS`) requires every row to belong to a `session_id` (each table names a `session_col`, and changesets are fenced per-session in `session_log`). **Owner terminals have `session_id = NULL`**, so they cannot live in `capture::ATTACHED`.
- `Store::replicate_records()` (`crates/agent/src/store.rs:1235`) ALREADY attaches global/cross-session tables (`projects`, `cost_owners`, `contacts::RECORD_TABLES`, `suffixes::SUFFIX_TABLES`) via `replica::attach(&self.write, &tables)` (`ALPN_RECORDS`, per-column LWW with single-column `PRIMARY KEY` and `hlc TEXT`).
- Putting `terminal_records` and `terminal_commands` on `Store::replicate_records()` replicates **all three terminal kinds uniformly** without adding any new ALPN or altering `capture::ATTACHED`.
- Furthermore, leaving the existing `jobs` table DDL untouched (linking `JobView.terminal_id` via an indexed lookup on `terminal_records(session_id, job_id)`) avoids any `sqlite3session` column-count mismatch during rolling mesh upgrades.

---

## 2. Phase 1 — Durable Store, Scrubbed Transcripts, Input Journal, Retention

### 2.1 Identity & On-Disk Layout

Every recorded terminal gets a **26-character uppercase Crockford Base32 ULID** (`TerminalRecordId`, regex `^[0-9A-HJKMNP-TV-Z]{26}$`, 48-bit unix ms timestamp + 80-bit random, monotonically ordered within the same millisecond). Generated using `uuid` (already in `crates/tools/Cargo.toml:26`) with the same Crockford encoder pattern established in `crates/cells/src/actor.rs:508` — no new ULID crate required.

Directory layout under `<data_dir>`:

```
<data_dir>/
  terminals/
    rc/                          # Phase 3 binary-owned shell integration scripts
      bash.rc
      zsh/{.zshenv,.zprofile,.zshrc,.zlogin}
      fish.fish
      pwsh.ps1
    .remote-cache/               # Phase 3 bounded LRU cache of fetched remote pages/files
      <ulid>/
        plain.txt
        events.jsonl
        raw.log.zst
    <ulid>/                      # Owning engine's canonical record (dir 0700, files 0600)
      raw.log                    # While running; removed after atomic rename to raw.log.zst
      raw.log.zst                # After close (zstd level 3, default)
      plain.txt                  # Rendered plain text (alt-screen dropped, post-render scrubbed)
      events.jsonl               # Append-only NDJSON of TerminalEvent rows
```

- **Cell kernel isolation (171 §12.1)**: Cell kernels continue using `<root>/jobs/<session>/<id>.cell.log` and `CloseSessions` continues removing those session dirs. Non-cell `AgentPty`, `OwnerPty`, and `ShellJob` logs write directly to `<data_dir>/terminals/<ulid>/raw.log`. `CloseSessions` (`crates/tools/src/jobs.rs:2240-2325`) MUST NOT remove `<data_dir>/terminals/<ulid>/` — it only cleans up legacy `<root>/jobs/<session>/` directories (cell kernels and pre-232 jobs).
- **`JobView.log`**: For non-cell jobs, `Job.log_path` points to `<data_dir>/terminals/<ulid>/raw.log` (or `raw.log.zst` after close), and `JobView` gains `terminal_id: Option<String>` so `job_log` and `JobsSheet` stay backwards-compatible while offering direct links to `/terminals/<ulid>`.
- **Permissions**: `<data_dir>/terminals/<ulid>` is created `0700` on Unix; all files inside are `0600`.
- **Crash recovery on startup**: On engine start, any `terminal_records` row with `engine = self.engine()` and `state = 'running'` is transitioned to `state = 'lost'` (`exit = 'lost'`, `ended_ms = now`). If `raw.log` exists without `raw.log.zst`, a low-priority startup task renders any missing/stale `plain.txt`, indexes FTS5, and compresses `raw.log` → `raw.log.zst`.

### 2.2 What Gets Recorded (Unified Scope)

| Source | `TerminalKind` | `session_id` | `job_id` | Initial `agent_visible` | `visible_sessions` initial |
|---|---|---|---|---|---|
| `start()` / `show_pty()` new PTY (`pty.rs:2293`) | `agent_pty` | `Some(session)` | `Some("j<n>")` | `true` | `[session]` |
| `OpenOwnerTerminal` / `engine_shell` (`pty.rs:2667`) | `owner_pty` | `None` | `Some("<shell_id>")` | `false` | `[]` |
| `shell()` background/inline job (`jobs.rs:1558`, `quiet == false`) | `shell_job` | `Some(session)` | `Some("j<n>")` | `true` | `[session]` |
| Cell kernel (`StartPty.cell.is_some()` / `is_cell()` / `CELL_COMMAND` / `CELL_LOG`) | **EXCLUDED** | — | — | — | — |
| `quiet: true` internal probes & `JobKind::Promoted` | **EXCLUDED** | — | — | — | — |

### 2.3 Privacy & `agent_visible` Transitions

Owner terminals start private (`agent_visible = false`, `visible_sessions = []`). Whenever ANY session `S` invokes one of the five agent-touch actions on an `OwnerPty`:

1. **Attach**: `AttachWatcher` (`pty.rs:3091`) — includes UI "attach terminal to chat" and `show_pty` attaching to an owner terminal (`crates/artifact/src/tileview.rs:246-254`).
2. **Send**: `SendInput` (`pty.rs:2453`) — includes `send()`, `terminal_send`, and `node_shell(action="input")`.
3. **Wait**: `Wait` (`pty.rs:2583`) — includes `wait()` and `terminal_wait`.
4. **Screen**: `Screen` (`pty.rs:2535`) — includes `screen()` and `terminal_screen`.
5. **Show**: `show_pty` (`crates/artifact/src/tileview.rs:110`) — calls `AttachWatcher` on non-own terminals, and also triggers visibility even if the terminal already finished.

On any of those five transitions:
- `OwnerTerminal` records `agent_visible = true` and appends `S` to `visible_sessions` (deduplicated, preserving first-seen order).
- `Jobs` calls `self.journal.terminal_mark_visible(ulid, S).await`.
- `Store::terminal_mark_visible` sets `agent_visible = 1`, merges `S` into `visible_sessions_json` (JSON array of session UUID strings), updates `hlc`, and triggers `replica` propagation.
- **Monotonicity**: Once `agent_visible = true`, it does not silently revert to `false`. On mesh LWW merge, `Store` treats `agent_visible` as sticky-true and `visible_sessions_json` as set-union on application if a concurrent conflict occurs (or per-column LWW where only transitions from `0 → 1` occur).
- **Enforcement**: Every read/list/search/events/commands query takes an explicit `VisibilityScope`:
  - `VisibilityScope::Owner`: no visibility filter (owner sees all records, including `agent_visible = false`). Owner RPCs MUST reject non-owner / guest `RpcPeer` callers.
  - `VisibilityScope::Agent`: adds `AND agent_visible = 1` to every SQL query and FTS5 join. On `terminal_read`, a private `OwnerPty` returns the exact same `"terminal not found"` error as an unknown ID (no existence oracle).

### 2.4 Scrubbing & Security Risks (Defense in Depth)

Four risks identified during codebase recon are addressed systematically:

1. **Passwords typed while echo is off (`termios` `ECHO` flag)**:
   - In `write(pty, text, keys, actor)` (`crates/tools/src/pty.rs:3548`), BEFORE recording `TerminalEvent::Input`:
     - On Unix (`cfg(all(unix, not(target_os = "ios")))`): obtain the master fd via `lock(&pty.master).as_ref().and_then(|m| m.as_raw_fd())` (exact pattern of `foreground_pgrp` at `pty.rs:3977`) and call `libc::tcgetattr(fd, &mut termios)`. If `tcgetattr` succeeds and `(termios.c_lflag & libc::ECHO) == 0`, echo is OFF.
     - When echo is OFF: **never write `text` or `keys` to `events.jsonl`**. Instead emit `TerminalEvent::Input { at_ms, actor, text: None, keys: Vec::new(), suppressed_echo_off: true, raw_offset }`.
     - If `tcgetattr` fails on a live PTY (or on Windows ConPTY where POSIX `tcgetattr` does not exist): fall back to inspecting whether the preceding non-empty output line ends with a password/passphrase prompt heuristic (`password:`, `passphrase`, `pin:`, `otp:`, `token:`, case-insensitive) — if so, set `suppressed_echo_off: true` and suppress input text; otherwise redact through `tools::secrets::redact` before journaling.
   - For agent `send()` calls that expanded `{{secret:...}}` placeholders: redact `text` with `tools::secrets::redact` before journaling `TerminalEvent::Input` so expanded secret literals never reach `events.jsonl`.

2. **Secrets split across chunk boundaries (`Log::push`)**:
   - Today `Log::push` (`jobs.rs:828`) scrubs chunk-locally only; a secret spanning two PTY reads escapes.
   - `TerminalRecorder` replaces chunk-local scrubbing with a **streaming overlap-window scrubber** (generalizing `read_log_with` in `crates/agent/src/rpc_jobs/history.rs:177-249`):
     - Keeps a trailing carry buffer of `min(max_literal_len() + 3, 4096)` UTF-8-aligned bytes.
     - Each chunk is appended to the carry; `tools::secrets::redact_spans` scans the combined window; only the safe prefix before `len - carry_cap` is flushed to `raw.log`; the remaining carry flushes on idle timeout (250 ms) or EOF/close after a final redaction pass.
     - Note: live `PtyHandle::stream` / `vt100` parser continues to receive chunks immediately with zero added latency (chunk-locally scrubbed as today); only the durable `raw.log` writer buffers the small overlap carry (bounded to 250 ms max delay).

3. **ANSI escape codes splitting a secret**:
   - A literal secret with embedded SGR escapes (e.g., `sk-live-\x1b[32m987654321`) evades raw-byte redaction.
   - After `vt100` renders `raw.log` into `plain.txt` (all ANSI/CSI/OSC sequences stripped), `TerminalRecorder` runs a **full post-render `tools::secrets::redact` pass** over the rendered plain text BEFORE writing `plain.txt`, BEFORE extracting `plain_summary` / `output_preview`, and BEFORE indexing `terminal_history_fts`.
   - **Read-time re-scrub**: `Store::terminal_read_page` also passes every returned page through the overlap-window redactor (`tools::secrets::redact` + boundary `redact_spans`, same algorithm as `rpc_jobs/history.rs:177-249`) so secrets added to the vault *after* a terminal ran are still scrubbed on read.

4. **Vault minimum length (< 8 characters)**:
   - `theuth`'s secret vault intentionally does not scrub literals shorter than 8 characters to avoid false positives.
   - This design documents that invariant explicitly: echo-off suppression is the primary protection for short interactive PINs/passwords, and post-render + read-time redaction protects all vault secrets ≥ 8 chars.

### 2.5 Async `vt100` Plain-Text Rendering & Full-Screen TUI Mitigation

- **Shared render helper (`crates/tools/src/render.rs`)**:
  - Extract the core `Head` callback + `render_capped` logic from `crates/cells/src/render.rs:15-180` into `crates/tools/src/render.rs`.
  - `crates/cells/src/render.rs` becomes a thin wrapper that calls `tools::render::render_with` and applies its cell-specific `unecho` filter (`cells/src/render.rs:55-87`).
- **Dropping full-screen TUI alternate-screen frames**:
  - `RenderOptions::drop_alt_screen = true` (default for terminal history):
    - `vt100::Callbacks::on_scroll` drops any row scrolled while `alternate_screen == true` (already done in `cells/src/render.rs:41`).
    - When `screen.alternate_screen()` is active at render flush (e.g., terminal exited or checkpointed inside `vim`/`htop`/`less`), omit the alternate-screen redraw buffer from `plain.txt` and emit a single sentinel line `[alternate screen active: <cols>x<rows>]`. Normal-screen scrollback before/after the TUI stays intact; `raw.log.zst` preserves all bytes for full xterm replay.
- **Zero hot-path cost (incremental background rendering)**:
  - `vt100::Parser` NEVER runs on the `Jobs` actor mailbox or inside `Log::push`.
  - Each active recorded PTY owns a lightweight incremental render cursor (`last_rendered_raw_offset: u64`, plus a background `vt100::Parser` held inside a `tokio::sync::Mutex` moved into `spawn_blocking` tasks) gated by a process-wide render semaphore (`MAX_CONCURRENT_RENDERS = 2`).
  - Render triggers:
    1. **Checkpoint**: every `terminals.history.checkpoint_secs` (default `30 s`) if `written > last_rendered_raw_offset`.
    2. **Idle**: after `5 s` of quiet output if `written > last_rendered_raw_offset`.
    3. **Exit / Close**: final drain + flush of remaining visible normal-screen rows + post-render scrub + `plain_summary` extraction + FTS5 update.
  - For `ShellJob` (non-PTY pipes): no `vt100` needed unless output contains `\x1b` / `\r`; fast path strips ANSI/CR or copies scrubbed UTF-8 directly to `plain.txt` on settlement.

### 2.6 Actor-Attributed Input Journal (`events.jsonl`)

Every terminal directory contains an append-only `events.jsonl` (one compact JSON object per line) recording:

- `Input`: `{ "type": "input", "at_ms": …, "actor": {"kind": "owner"} | {"kind": "session", "id": "<uuid>", "engine": "<eng>"}, "text": "…", "keys": […], "suppressed_echo_off": false, "raw_offset": 1234 }`
- `Resize`: `{ "type": "resize", "at_ms": …, "rows": 40, "cols": 120, "raw_offset": … }`
- `Cwd`: `{ "type": "cwd", "at_ms": …, "cwd": "/path", "raw_offset": … }` (from OSC 7 or `shell_cwd` changes)
- `Mark`: `{ "type": "mark", "at_ms": …, "kind": "ready"|"prompt_end"|"start"|"end", "exit_code": 0, "raw_offset": … }` (from OSC 133)
- `Exit`: `{ "type": "exit", "at_ms": …, "exit": "exited 0"|"killed"|"timeout"|"lost", "raw_offset": … }`

Actor attribution hooks:
- `OwnerTerminalInput` (`pty.rs:2887`) & `PtyInput` (`pty.rs:3479`, human typing in viewer) → `Actor::Owner`.
- `SendInput` (`pty.rs:2453`, agent `send()` / `terminal_send` / `node_shell(input)`) → `Actor::Session { id: m.session, engine: session_engine }`.
- `ShellJob` (`jobs.rs:1558`) → writes one initial `Input` event with `Actor::Session { id: m.session, engine }` and `text: Some(command)` at `raw_offset: 0`, followed by `Exit` on settlement.

### 2.7 Retention, Middle Truncation, zstd Compression, GC & Pinning

- **Per-terminal raw cap (`max_bytes_per_terminal`, default `50 MiB`)**:
  - Live writes append to `raw.log`. To avoid compacting on every chunk, compaction triggers at high-water mark `cap + cap / 10` (55 MiB at default) and once on close if `size > cap`.
  - **Middle truncation**: keeps first **20%** (`head_cap = cap / 5`, 10 MiB default) and last **80%** (`tail_cap = cap - head_cap - sentinel.len()`, ~40 MiB default), separated by:
    `\n\x1b[0m... [theuth: truncated <N> bytes from middle of terminal history] ...\n`
  - Written via `raw.log.tmp` → `sync_all()` → atomic `rename` over `raw.log`. Updates `raw_truncated_bytes` (cumulative dropped bytes) and `raw_head_bytes`.
  - `plain.txt` obeys the same 20% head / 80% tail rule under `max_plain_bytes_per_terminal` (default `10 MiB`).
- **zstd compression on close**:
  - When a terminal finishes (`Finished`, `OwnerTerminalFinished`, `CloseOwnerTerminal`, or startup recovery of `Lost`), after final middle truncation and final `plain.txt` render:
  - Stream-compress `raw.log` → `raw.log.zst.tmp` using `zstd::stream::Encoder::new(..., zstd_level)` (default level `3`, `zstd = "0.13"` already in `Cargo.lock:29072`), `finish()`, `sync_all()`, atomic rename to `raw.log.zst`, then unlink `raw.log`.
  - Record `raw_compressed = true`, `disk_bytes = sum(size of files in <dir>)`, `total_raw_bytes`, `total_plain_bytes` in `terminal_records`.
- **Global cap & GC (`max_total_bytes`, default `2 GiB`; `0` = unlimited)**:
  - Runs after every terminal finalize (debounced) and on a periodic background task (every 5 minutes + 30 s after startup).
  - Sums `disk_bytes` across local (`engine = self.engine()`) rows. While `total > max_total_bytes`, deletes oldest unpinned non-running rows (`WHERE engine = ?1 AND pinned = 0 AND state != 'running' ORDER BY COALESCE(ended_ms, started_ms) ASC, id ASC`):
    1. Removes `<data_dir>/terminals/<ulid>/` on disk.
    2. Deletes from `terminal_history_fts`, `terminal_commands`, and `terminal_records` in one `WriteTx` (replica propagates the delete tombstones).
  - Never evicts `pinned = 1` or `state = 'running'`. If pinned + running alone exceed the cap, logs one warning and stops.
- **Pinning**: `terminal_history_pin(id, pinned)` toggles `pinned` on `terminal_records` (replicated via `replica::attach`).

---

## 3. Phase 2 — Search, `terminal_read`, Links, RPCs, UI

### 3.1 Search (`SearchCategory::Terminals`)

- Add `SearchCategory::Terminals` (wire string `"terminals"`, 9th category at the end of `SearchCategory::ALL` in `crates/search/src/lib.rs:90`).
- **Index**: engine-local SQLite FTS5 virtual table `terminal_history_fts` (in `agent`'s DB, NOT in `capture::ATTACHED`, NOT in `replica::attach`), tokenized with `porter unicode61 remove_diacritics 2` (matching `crates/document/src/index/db.rs:25`).
  - Indexed columns: `title_and_command`, `cwd`, `commands_text`, `body_text` (`UNINDEXED`: `terminal_id`).
  - On the **owning engine**: `body_text` holds the scrubbed `plain.txt` (up to `max_plain_bytes_per_terminal`, or capped at 1 MiB for FTS5 indexing efficiency with head+tail), so full local history is FTS5-searchable!
  - On **remote replica engines**: `body_text` holds the replicated `plain_summary` (≤ 32 KiB) + replicated `terminal_commands.command_text` / `output_preview`, rebuilt automatically when `Store::replicate_records` receives a peer batch for `terminal_records` or `terminal_commands`!
  - Both local and remote hits carry `is_local_transcript: bool` so the UI/agent knows whether full transcript reads are local or fetched over `ALPN_RPC`.
- **Privacy scoping in `rpc-compose/src/search.rs`**:
  - Today `SearchTool` (`rpc-compose/src/search.rs:539`) and the `search` RPC (`rpc-compose/src/api.rs:220`) share `rpc_compose::search::run`.
  - Introduce `SearchScope { Owner, Agent }` and `run_scoped(rt, query, categories, limit, scope)`:
    - `search` RPC calls `run_scoped(..., SearchScope::Owner)` → `SearchTerminals { query, limit, agent_only: false }`.
    - `SearchTool` calls `run_scoped(..., SearchScope::Agent)` → `SearchTerminals { query, limit, agent_only: true }`.
  - In `Store::terminal_search`, `agent_only == true` appends `AND r.agent_visible = 1` and strictly excludes any unshared `OwnerPty`.
  - Update `SearchTool::PROMPT` (`rpc-compose/src/search.rs:427`) to document `terminals` and `theuth://terminals/<id>` citations.

### 3.2 Runtime Tool: `terminal_read`

Registered by `crates/agent` on `ToolRegistry` (`Risk::ReadOnly`, read-only approval policy):

- Accepts `id` as a bare ULID, `theuth://terminals/<ulid>[#cmd-<n>|#L<line>]`, or a live/recent `job_id` (e.g. `j3` in the calling session, resolved via `terminal_records(session_id, job_id)`).
- Always executes under **`VisibilityScope::Agent`**:
  - Cell kernels: refused (`CELL_REFUSED`).
  - Unshared owner terminals (`agent_visible == false`): returns error `"terminal not found"`.
- Supports four modes:
  - `plain` (default): paged scrubbed plain text (`offset`, `limit` default 16 KiB, max 64 KiB; omit `offset` to read the tail page, matching `job_log`). Optional `grep` regex/substring filter over lines with line numbers.
  - `commands`: lists segmented `TerminalCommand` rows (or if `command_seq` is set, returns that command's exact output slice from `plain.txt`!). If `has_shell_integration == false`, notes that no OSC 133 marks were present and returns the input-event timeline summary instead.
  - `events`: paged actor-attributed `TerminalEvent` timeline (`events.jsonl`).
  - `raw`: paged raw escape stream (decompressing `raw.log.zst` on the fly, still overlap-scrubbed).
- If `record.engine != self.engine()`: transparently fetches the requested page/events from `record.engine` over `ALPN_RPC` (Phase 3), falling back to replicated `plain_summary` + explicit `remote_offline: true` notice if the owning engine is unreachable!
- Returns both human-readable model text (with `theuth://terminals/<ulid>` link, metadata header, and slice) and structured JSON (`TerminalReadResult`).

### 3.3 Deep Links (`theuth://terminals/<id>`)

- Extend `TheuthKind` (`crates/surface/src/anchor.rs:43`) and `CiteKind` (`crates/document/src/notebook.rs:440`) with `Terminals` (`"terminals"`).
- Supported forms:
  - `theuth://terminals/<ulid>` — opens `/terminals/<ulid>`
  - `theuth://terminals/<ulid>#cmd-<n>` — opens `/terminals/<ulid>` scrolled to command `#n` (`Locator::Command(u32)`)
  - `theuth://terminals/<ulid>#L<line>` — opens `/terminals/<ulid>` scrolled to plain-text line `<line>` (`Locator::Line(u32)`)
- Extend `crates/desktop/ui/src/lib/citations.ts` (`parseTheuthHref`, `routeOf`, `locatorLabel`) to parse and route `theuth://terminals/<id>[#cmd-<n>|#L<line>]` to `/terminals/$id`.

### 3.4 Owner RPCs (`crates/agent/src/rpc_terminals.rs`)

Mounted as `TerminalHistoryApi` inside `agent::rpc_module` (`crates/agent/src/lib.rs:78`), `audience = "owner"` (guest peers refused):

- `terminal_history_list(req)` — cursor-paginated list with filters (`kind`, `engine`, `session_id`, `pinned_only`, `agent_visible_only`, `query`).
- `terminal_history_get(id)` — full `TerminalRecord` metadata (including `agent_visible`, `visible_sessions`, `pinned`, `disk_bytes`, `has_shell_integration`).
- `terminal_history_read(req)` — paged transcript read (`plain` | `raw`, optional `offset`, `limit`, `command_seq`, `grep`); forwards over `ALPN_RPC` to `rec.engine` when remote.
- `terminal_history_events(id, after_index, limit)` — paged `events.jsonl` reader; forwards over `ALPN_RPC` when remote.
- `terminal_history_commands(id)` — segmented `TerminalCommand` rows from SQLite (available even when owning engine is offline because `terminal_commands` replicates!).
- `terminal_history_pin(id, pinned)` — toggle pin exemption.
- `terminal_history_delete(id)` — delete record + local (or remote via `ALPN_RPC`) disk files.

### 3.5 Desktop UI, TUI, and iOS

- **Desktop UI** (branches from `main` **after** `feat/unified-library` merges):
  - **Unified Library `terminalSource` adapter (NO `/terminals` History tab)**: Do **not** add a History tab to `/terminals` (`routes/terminals.tsx` and `TerminalsList.tsx` stay untouched; do not build `TerminalHistoryList.tsx`). Instead, add `crates/desktop/ui/src/components/library/terminalSource.ts` implementing the Library source-adapter interface `{ type, label, icon, subTypes?, useRows(): LibraryRow[], open(row) }` with `LibraryRow { id, type, sub?, title, project?, updatedAt, open() }` — emitting `live` and `history` sub-types (opening `/terminals/$id` for history records) — and register it with a **one-line edit** in `crates/desktop/ui/src/components/library/librarySources.ts` (`librarySources: LibrarySource[]`).
  - `/terminals/$id` (`routes/terminals_.$id.tsx`, `components/cloud/TerminalHistoryViewer.tsx`): header with command, cwd, engine badge, exit badge, duration, size, pin/delete buttons, `agent_visible` indicator + session chips ("Visible to N sessions"), and if `state === 'running'` a "Jump to live terminal" button. Tabs for **Transcript** (clean plain text with search/line-jump + optional ANSI/xterm static replay toggle reading `raw`), **Commands** (OSC 133 segmented cards with exit code/cwd/duration, or graceful fallback notice pointing to Timeline when unmarked), and **Timeline** (actor-attributed `events.jsonl` showing Owner vs Agent session badges, echo-off redaction pill, resize/cwd/exit events).
  - `JobsSheet.tsx` & `JobCard.tsx`: when `job.terminal_id` is present, show a subtle "History" link opening `/terminals/${job.terminal_id}`.
  - `SearchPanel.tsx` & `lib/search.ts`: add `'terminals'` category chip (`Terminal` icon from `lucide-react`), hit row showing title/command, engine, kind badge, highlighted snippet, and `destinationHref` → `/terminals/${dest.id}` (with `#cmd-${dest.commandSeq}` or `#L${dest.line}` if present).
- **TUI & iOS**:
  - `crates/desktop/src/ios_engine.rs`: add `SearchCategory::Terminals` to `IOS_DEFAULT_SEARCH_CATEGORIES` and exhaustive `SearchGroup::Terminals` handling.
  - `crates/tui/src/components/search_attach/{state.rs,ui.rs}`: add `SearchCategory::Terminals` label/wire/preview row rendering.

---

## 4. Phase 3 — OSC 133/7 Shell Integration & Mesh Replication

### 4.1 OSC 133 A/B/C/D + OSC 7 Shell Integration

1. **Scanner extension (`crates/tools/src/jobs.rs:916-1021`)**:
   - Extend `MarkKind` with `PromptEnd` (`OSC 133 ; B`), alongside existing `Ready` (`A`), `Start` (`C`), `End` (`D[;exit]`), and `Cwd` (`OSC 7 ; file://<host><path>`).
   - `parse_mark` accepts `Some(b'B') => MarkKind::PromptEnd`. `cells` ignores `PromptEnd` (zero regression for design 171).
   - `Log::push` runs `scan_marks` for **every** non-cell PTY (not just `cell: true`!), sending marks to `TerminalRecorder`'s `CommandSegmenter` and journaling `TerminalEvent::Mark` / `TerminalEvent::Cwd`.

2. **Shell hook injection (`crates/tools/src/osc_hooks.rs`)**:
   - Written to `<data_dir>/terminals/rc/` (binary-owned, rewritten on startup, idempotent).
   - **Never modifies the user's dotfiles** (`~/.zshrc`, `~/.bashrc`, `~/.bash_profile`, `$PROFILE`, etc.) — hooks are injected strictly at spawn time via environment/wrapper arguments, so shells the owner opens outside `theuth` remain completely untouched.
   - **Unlike `cells/src/shell.rs`**, these hooks **preserve** the user's `PS1`/`PROMPT`, rc files, aliases, and `HISTFILE` — they only append lightweight OSC 133 A/B/C/D + OSC 7 emitters, guarded by `if [ -z "$THEUTH_OSC_INSTALLED" ]` so nested subshells don't double-emit:
     - **zsh**: temporary `ZDOTDIR=<rc>/zsh` wrapper that saves/restores the user's original `ZDOTDIR`, sources the user's real `.zshenv`/`.zprofile`/`.zshrc`/`.zlogin` first, then registers `precmd_functions` (emits `D;$?`, `OSC 7`, `A`, wraps `PROMPT` end with `B`) and `preexec_functions` (emits `C`).
     - **bash**: `--rcfile <rc>/bash.rc` wrapper (and/or `PROMPT_COMMAND` env injection) that sources `/etc/profile`, `~/.bash_profile` or `~/.bashrc` first, appends to `PROMPT_COMMAND` (`D;$?`, `OSC 7`, `A`), wraps `PS1` tail with `B`, and sets `PS0` to emit `C` (Bash ≥ 4.4; falls back cleanly to `DEBUG` trap on older macOS `/bin/bash` 3.2).
     - **fish**: `--init-command "source '<rc>/fish.fish'"` hooking `fish_prompt`, `fish_preexec`, `fish_postexec` without modifying `~/.config/fish/config.fish`.
     - **pwsh**: `-NoExit -Command ". '<rc>/pwsh.ps1'"` wrapping `prompt` to emit `D`/`OSC 7`/`A`/`B` and `PSReadLine` accept hook for `C`.
   - **Activation rules (Owner Decision #4)**:
     - **Every non-cell terminal `theuth` spawns** — agent `start()` interactive shells AND owner terminals opened inside `theuth` (`OpenOwnerTerminal` / `engine_shell` / `show_pty` login shell): ON by default whenever `terminals.history.shell_integration == true` (default `true`).
     - Setting `terminals.history.shell_integration: false` acts as a global kill switch that disables spawn-time injection for all terminals.
     - **Passive capture**: Even when the kill switch is `false`, `scan_marks` still parses any OSC 133/7 sequences emitted by the user's own shell/prompt (Starship, Oh My Zsh, Ghostty/iTerm2 shell integration, etc.).

3. **Best-effort command segmentation (`crates/tools/src/osc_segment.rs`)**:
   - State machine fed `(Mark, raw_offset, plain_offset, timestamp)` + `TerminalEvent::Input`:
     - `A` (Ready): if a prior command was open without `D` (e.g. Ctrl-C), finalize it with `exit_code = None`. Start prompt state.
     - `B` (PromptEnd): record `input_start_offset` (both raw and plain).
     - `C` (Start): extract `command_text` from plain text between `B` and `C` (or fallback: last non-suppressed `Input` line between `A` and `C`), scrubbed via `tools::secrets::redact`. Open a new `TerminalCommand` with `seq += 1`, `started_ms`, `cwd = current_cwd`, `raw_start = C.offset`, `plain_start`.
     - `D[;exit]` (End): close open command with `exit_code`, `ended_ms`, `raw_end = D.offset`, `plain_end`, and scrubbed `output_preview` (≤ 2 KiB head+tail of command output). Persist via `Journal::terminal_command`.
     - `Exit` (terminal exited): close any still-open command with terminal's exit code.
   - If a terminal emits zero `C` marks, `has_shell_integration` stays `false`, `terminal_commands` has 0 rows, and UI / `terminal_read(mode="commands")` falls back to the `events.jsonl` input timeline.

### 4.2 Mesh Replication & On-Demand `ALPN_RPC` Fetch

1. **Metadata & summary replication (`replica::attach`, `ALPN_RECORDS`)**:
   - `TERMINAL_REPLICA_TABLES = &["terminal_records", "terminal_commands"]` added to `Store::replicate_records()` (`crates/agent/src/store.rs:1235`).
   - Every replicated row carries:
     - `terminal_records`: full metadata, `engine` (owning engine mesh id), `agent_visible`, `visible_sessions_json`, `pinned`, `has_shell_integration`, `total_raw_bytes`, `total_plain_bytes`, `raw_truncated_bytes`, `disk_bytes`, bounded scrubbed `plain_summary` (≤ `summary_bytes`, default `32 KiB`, 20% head + 80% tail), and `hlc TEXT`.
     - `terminal_commands`: per-command metadata + bounded scrubbed `output_preview` (≤ `2 KiB`) + `hlc TEXT`.
   - When `Store::replicate_records`'s subscriber receives a peer batch mentioning `terminal_records` or `terminal_commands`, it updates the peer's local `terminal_history_fts` rows from the replicated `plain_summary` + `terminal_commands` — making **every engine's terminals immediately searchable across the entire mesh**, even when the owning engine is asleep or offline!
   - Privacy travels faithfully: `agent_visible` and `visible_sessions_json` replicate with `terminal_records`, so an agent on Engine B still cannot search or read an unshared `OwnerPty` created on Engine A.

2. **On-demand full transcript fetch (`ALPN_RPC`, `theuth/rpc/1`)**:
   - When `terminal_history_read`, `terminal_history_events`, or `terminal_read` targets a record whose `rec.engine` is non-empty and `rec.engine != self.engine()`:
     - Resolve peer via `agent::shells` / `rpc_forward` and forward the exact RPC (`terminal_history_read` / `terminal_history_events`) over **`ALPN_RPC`** (`forward::to_peer_via_translated`, reusing the exact transport path of `AgentTerminalMesh` at `crates/agent/src/shells.rs:148`!).
     - For agent calls (`terminal_read`), the receiving engine enforces `VisibilityScope::Agent` independently (zero trust in remote caller claims — `terminal_history_read` includes an `agent_scope: bool` flag or dedicated internal read path; owner RPCs enforce `RpcPeer::is_owner()`, while forwarded `terminal_read` sets `agent_scope = true` so the owning engine double-checks `agent_visible == true`!).
     - **Offline graceful degradation**: if the owning engine is unreachable, `terminal_history_read` / `terminal_read` returns the replicated `plain_summary` (or replicated `terminal_commands.output_preview` for `command_seq`) with `partial_remote_offline: true` and a clear notice (`"owning engine <engine> is offline; showing replicated summary"`).
     - **Read-through cache**: completed (`state != 'running'`) remote plain/event pages may be cached under `<data_dir>/terminals/.remote-cache/<ulid>/` with an LRU budget of `128 MiB` (evicted independently of local history).

---

## 5. Configuration (`config.yaml`)

New top-level `terminals:` section (parsed in `crates/tools/src/terminal_history.rs` as `TerminalsConfig` / `TerminalHistoryConfig`):

```yaml
terminals:
  history:
    enabled: true                      # Master switch (default: true)
    max_bytes_per_terminal: 52428800   # 50 MiB raw cap per terminal (middle-truncated)
    max_plain_bytes_per_terminal: 10485760  # 10 MiB plain.txt cap per terminal
    max_total_bytes: 2147483648        # 2 GiB global local cap (0 = unlimited)
    shell_integration: true            # Kill switch for spawn-time OSC 133/7 hooks on all theuth-spawned terminals (never edits user dotfiles)
    checkpoint_secs: 30                # Async plain.txt render checkpoint interval
    summary_bytes: 32768               # 32 KiB replicated plain_summary cap
    zstd_level: 3                      # zstd compression level on close (1..=19)
```

---

## 6. Decisions Made During Design

1. **ULID without a new crate**: Reuses `uuid` (already in `crates/tools/Cargo.toml`) + a 25-line monotonic Crockford Base32 ULID encoder matching `crates/cells/src/actor.rs:508`. Zero new crates for ULID; `zstd = "0.13"` is already resolved in `Cargo.lock:29072`.
2. **`replica::attach` over `capture::ATTACHED`**: Owner terminals have `session_id = NULL`, which is incompatible with session-fenced `capture::ATTACHED`. Attaching `terminal_records` + `terminal_commands` to `Store::replicate_records()` replicates all three terminal kinds uniformly and avoids altering the `jobs` table DDL on `sessionsync`.
3. **Middle truncation ratio (20% head / 80% tail)**: Preserves startup banners, environment headers, and initial errors (head) while dedicating most of the budget to recent commands and failure output (tail), with a 10% high-water buffer during streaming to prevent write amplification.
4. **Full eviction of unpinned records under global cap**: When `max_total_bytes` is exceeded, GC deletes both disk files and DB/FTS5 rows for oldest unpinned settled/lost terminals so SQLite and FTS5 stay bounded too. Running and pinned terminals are strictly exempt.
5. **Existence-hiding error on private owner terminals**: `terminal_read` returns `"terminal not found"` for unshared `OwnerPty` records (`agent_visible == false`), matching nonexistent IDs so agents cannot probe whether private owner terminals exist.
6. **Non-destructive shell integration**: Unlike `cells/src/shell.rs` (which clears `PS1` and `HISTFILE`), `osc_hooks.rs` preserves user prompts, rc files, and shell history, and guards against double-injection in nested subshells via `THEUTH_OSC_INSTALLED=1`.
7. **Separate `rpc_terminals.rs` module**: Keeps all new terminal history RPCs in a dedicated file mounted in `crates/agent/src/lib.rs`, avoiding merge contention on `rpc_jobs.rs` and `rpc_engine.rs`.
8. **Desktop `TerminalViewer.tsx` location**: Verified at `crates/desktop/ui/src/components/chat/TerminalViewer.tsx` (not `components/cloud/`). The history viewer lives in a dedicated `components/cloud/TerminalHistoryViewer.tsx` so live PTY streaming in `chat/TerminalViewer.tsx` stays untouched and risk-free.
