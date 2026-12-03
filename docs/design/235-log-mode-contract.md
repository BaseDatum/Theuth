# 235 — Log mode: lane contract

Status: binding for the build lanes of design 235 (`docs/design/235-log-mode.md`). Committed with the module skeleton on `feat/235-log-mode`. Where this file and the design differ, **this file wins** (it records build decisions made after the design).

## Build decisions beyond the design

- **B1. The index is fed by a follower only.** `log.sqlite` is always filled by tailing `sessions.sqlite`'s `messages` by `rowid` from `meta.cursor`. The store does not pass `ChatMessage`s; after each commit it sends a cheap `LogNotice::Wake`. This covers all 15 insert paths, `fork` and mesh replication (`ApplyTx`) in one mechanism. In-place `UPDATE messages SET body` (`finish_tool_call`, `edit_message`) is not re-indexed: the log is treated as immutable (documented limitation).
- **B2. `tool` and `is_error` on results** come from joining `tool_calls(session_id, call_id)` in the follower (and from the matching `ToolCall` part when `tool_calls` has no row).
- **B3. Private (`:memory:`) stores never get a sink.** `MemoryMode::Log` is refused for private sessions with the message `log mode needs the on-disk index; private sessions cannot use it`.
- **B4. Markers are built from the cut `ChatMessage`s in memory** (deterministic, no dependency on index lag) and **persisted in `log.sqlite`** (`markers` table), not in `sessions.sqlite` (no wire-schema bump). A rebuild of the index file preserves the `markers` and `session_state` tables. Deleting the index file loses markers; the view is then empty until the next trim.
- **B5. `/log off` returns to the previous mode**, stored in `log.sqlite` `session_state.previous_mode` (fallback `epochs`).
- **B6. One sqlite library for the index: `rusqlite` 0.38, `features = ["hooks"]`, never `bundled`** (the workspace patches `libsqlite3-sys` to `vendor/libsqlite3-sys`, which compiles FTS5, JSON1, the authorizer and the progress handler in). All index I/O runs on a dedicated writer thread or in `tokio::task::spawn_blocking`.
- **B7. No change to `sessions.sqlite`'s schema** (`sessions.memory` is already TEXT; `"log"` needs no migration) and no `SESSIONS_WIRE_SCHEMA` bump.
- **B8. Wire:** additive only. Lanes do **not** run `just wire-schema-accept` or regenerate bindings; the integrator does once, at the end (Sky asked for it on main).

## Files and owners (disjoint — edit only your own)

| Lane | Owns |
|---|---|
| **A index** | `crates/agent/Cargo.toml`, `crates/agent/src/log_index/mod.rs`, `config.rs`, `schema.rs`, `extract.rs`, `writer.rs`, `crates/agent/src/store.rs` (sink field + `set_log_sink` + wake/delete notices only) |
| **B tools** | `crates/agent/src/log_index/search.rs`, `guard.rs`, `markers.rs`, `read.rs`, `crates/agent/src/loop_/log_tools.rs` |
| **C1 mode** | `crates/agent/src/loop_.rs`, `crates/agent/src/repl.rs`, `crates/agent/src/prompt_sections.rs`, `crates/agent/src/endless/mod.rs`, `crates/agent/src/endless/pump.rs`, `crates/agent/src/endless_ext.rs`, `crates/agent/src/frame.rs`, `crates/agent/src/store/endless.rs` |
| **C2 plumbing** | `crates/agent/src/lib.rs`, `crates/agent/src/supervisor.rs`, `crates/agent/src/rpc_settings.rs`, `crates/agent/src/rpc_machines.rs`, `crates/agent/src/rpc_turns.rs`, `crates/roster/**`, `crates/meeting/**`, `crates/tui/**`, `crates/theuth/src/main.rs` |
| **D UI** | `crates/desktop/ui/src/**` (Memory.tsx, MemoryPanel.tsx, slash.ts, requirements.ts, ContextMeter.tsx, NewChatPane.tsx, SessionList.tsx, hud/scene/model.ts, agents/RuntimeAccessFields.tsx, agents/wizard.ts, agents/HireWizard.tsx, and the git-ignored `src/rpc/bindings/` which D hand-patches) |

The skeleton commit already contains: `pub mod log_index;` in `lib.rs`, `pub(crate) mod log_tools;` beside `endless_tools` in `loop_.rs`, the `rusqlite` dependency, and every new file listed above with its module doc. Do not move those lines.

## Types and signatures (exact; other lanes code against them)

### A — `crate::log_index` (mod.rs re-exports everything below)

```rust
// config.rs
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct LogConfig {
    pub index: bool,            // true
    pub trigram: bool,          // true
    pub index_cap_chars: u32,   // 65_536   (4_096..=1_048_576)
    pub marker_turns: u32,      // 8        (1..=64)
    pub marker_bytes: u32,      // 300      (120..=1_000)
    pub view_bytes: u32,        // 16_000   (4_000..=64_000)
    pub prefetch_bytes: u32,    // 2_000    (0..=8_000)
    pub query_ms: u32,          // 2_000    (200..=10_000)
    pub query_rows: u32,        // 200      (10..=2_000)
    pub query_bytes: u32,       // 16_000   (2_000..=64_000)
}
impl Default for LogConfig { /* the defaults above */ }
impl LogConfig { pub fn validate(&self) -> Result<(), String>; } // message names key, value and range

// mod.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LogIndexState { Off, Building, Ready, Rebuilding, Error }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LogIndexStatus {
    pub state: LogIndexState,
    pub percent: u8,                 // backfill progress over messages rowids
    pub rows: u64,                   // events rows
    pub sessions: u64,
    pub bytes: u64,                  // file size incl. -wal
    pub last_optimize: Option<String>, // RFC 3339
    pub error: Option<String>,
    pub path: String,
}

pub enum LogNotice { Wake, SessionsDeleted(Vec<runtime::SessionId>) }

#[derive(Clone, Default)]
pub struct LogSink(/* Option<tokio::sync::mpsc::UnboundedSender<LogNotice>> */);
impl LogSink { pub fn none() -> Self; pub fn send(&self, n: LogNotice); }  // never blocks, never errors

#[derive(Clone)]
pub struct LogIndex(/* Arc<Inner> */);
impl LogIndex {
    /// Opens or creates `path` (0600), starts the writer thread (follower, backfill,
    /// nightly-ish optimise). Returns at once; backfill runs in the background.
    /// `sessions_db` is the path of sessions.sqlite (opened read-only by the follower).
    pub async fn open(path: std::path::PathBuf, sessions_db: std::path::PathBuf, cfg: LogConfig) -> anyhow::Result<LogIndex>;
    pub fn disabled() -> LogIndex;                       // state Off; every reader call errs "log index is off"
    pub fn sink(&self) -> LogSink;
    pub fn status(&self) -> LogIndexStatus;
    /// Ok when every messages row of `session` up to the cursor is indexed; Err(percent) while building.
    pub fn session_ready(&self, session: runtime::SessionId) -> Result<(), u8>;
    pub fn config(&self) -> LogConfig;
    pub fn set_config(&self, cfg: LogConfig);            // trigram off → drop events_tri; on → rebuild it in background
    pub async fn rebuild(&self) -> anyhow::Result<()>;   // build new file beside, swap atomically, keep markers + session_state
    pub async fn delete(&self) -> anyhow::Result<()>;    // remove file; state Off until next open/rebuild
    /// A fresh read-only connection to log.sqlite: query_only=1, mmap_size 2 GiB, busy_timeout 2 s.
    pub fn reader(&self) -> anyhow::Result<rusqlite::Connection>;
    /// A fresh read-only connection to sessions.sqlite (for log_read).
    pub fn sessions_reader(&self) -> anyhow::Result<rusqlite::Connection>;
    // Markers and session state (tables in log.sqlite, B4/B5):
    pub async fn markers(&self, session: runtime::SessionId) -> anyhow::Result<Vec<markers::Marker>>;
    pub async fn append_markers(&self, session: runtime::SessionId, m: Vec<markers::Marker>) -> anyhow::Result<()>;
    pub async fn replace_markers(&self, session: runtime::SessionId, m: Vec<markers::Marker>) -> anyhow::Result<()>; // coarsening
    pub async fn previous_mode(&self, session: runtime::SessionId) -> Option<String>;
    pub async fn set_previous_mode(&self, session: runtime::SessionId, mode: &str) -> anyhow::Result<()>;
}
```

### Schema of `log.sqlite` (A creates; B queries; WAL; page_size 8192)

```sql
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);   -- schema_version=1, extractor_version=1, cursor=<messages.rowid>, last_optimize
CREATE TABLE sessions(sid INTEGER PRIMARY KEY, uuid TEXT UNIQUE NOT NULL, title TEXT, kind TEXT, created INTEGER);
CREATE TABLE events(
  id INTEGER PRIMARY KEY, sid INTEGER NOT NULL, seq INTEGER NOT NULL, part INTEGER NOT NULL,
  at INTEGER, role INTEGER NOT NULL, kind TEXT NOT NULL, tool TEXT, call_id TEXT, is_error INTEGER,
  bytes INTEGER NOT NULL, text TEXT NOT NULL, UNIQUE(sid, seq, part));
CREATE INDEX events_sid_seq ON events(sid, seq);
CREATE INDEX events_tool ON events(tool, sid) WHERE tool IS NOT NULL;
CREATE INDEX events_at ON events(at);
CREATE VIRTUAL TABLE events_fts USING fts5(text, content='events', content_rowid='id', tokenize='porter unicode61', detail=full);
CREATE VIRTUAL TABLE events_tri USING fts5(text, content='events', content_rowid='id', tokenize='trigram', detail=none);  -- only when trigram=true
-- external-content FTS: every events insert/delete is mirrored into events_fts/events_tri in the same transaction
-- (insert: INSERT INTO events_fts(rowid,text); delete: INSERT INTO events_fts(events_fts,rowid,text) VALUES('delete',id,text)).
CREATE TABLE markers(sid INTEGER NOT NULL, n INTEGER NOT NULL, from_seq INTEGER NOT NULL, to_seq INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(sid, n));  -- body = serde_json of markers::Marker
CREATE TABLE session_state(sid INTEGER PRIMARY KEY, previous_mode TEXT);
```
`role`: 0 user, 1 assistant, 2 tool, 3 system. `kind`: `text | call | result | thinking | binary`. `at`: unix ms from `messages.at`. Extraction per design 235 §5.3 (`ThoughtSignature` not indexed; `ReasoningContent` → `thinking`; binary → `[image: name, N bytes]`). The extractor parses `body` with `serde_json` (not SQL json functions).

### A — `crate::store` (store.rs)
```rust
impl Store {
    /// Attach the index sink (never on a private store). Store keeps it in a OnceLock/ArcSwap.
    pub fn set_log_sink(&self, sink: crate::log_index::LogSink);
}
```
`WriteTx::log_and_commit` and `ApplyTx::commit` send `LogNotice::Wake` after a successful commit. `delete_session` sends `LogNotice::SessionsDeleted(ids)` after commit. Nothing else in store.rs changes.

### B — `crate::log_index::{search, guard, markers, read}`
```rust
// search.rs
#[derive(Clone, Debug)]
pub enum Scope { Session(runtime::SessionId), Sessions(Vec<runtime::SessionId>), All }
#[derive(Clone, Debug, Default)]
pub struct SearchFilter { pub kind: Option<String>, pub tool: Option<String>, pub since_ms: Option<i64>, pub until_ms: Option<i64> }
#[derive(Clone, Debug, Serialize)]
pub struct Hit { pub session: String, pub seq: i64, pub part: i64, pub at: Option<String>, pub role: &'static str, pub kind: String, pub tool: Option<String>, pub snippet: String }
/// Word/phrase → events_fts (bm25); a single punctuated token or a `backticked` query → events_tri (substring);
/// trigram off → LIKE scan bounded by the progress handler.
pub fn search(conn: &rusqlite::Connection, q: &str, scope: &Scope, f: &SearchFilter, limit: usize) -> anyhow::Result<Vec<Hit>>;
pub fn render_hits(hits: &[Hit], max_bytes: usize) -> String;         // the tool's text output
pub fn describe(conn: &rusqlite::Connection, session: runtime::SessionId) -> anyhow::Result<String>;
/// Prefetch: rare terms (doc freq < 1 %, ≤ 6) of `text`, scoped to `session`, rendered ≤ `bytes`; None when nothing.
pub fn prefetch(conn: &rusqlite::Connection, session: runtime::SessionId, text: &str, bytes: usize) -> Option<String>;

// guard.rs
/// Read-only SQL. Installs the authorizer (SELECT/READ on the temp views + base tables, allowlisted functions;
/// denies ATTACH, PRAGMA, writes, load_extension), a progress handler aborting after cfg.query_ms, creates the
/// temp views `events` and `sessions` of design 235 §6.4 (filtered to `allowed` when Some), caps rows/bytes.
pub fn query(conn: &mut rusqlite::Connection, sql: &str, allowed: Option<&[runtime::SessionId]>, cfg: &super::LogConfig) -> anyhow::Result<String>;

// markers.rs  (pure; no I/O)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker { pub from_seq: i64, pub to_seq: i64, pub from_at: Option<String>, pub to_at: Option<String>, pub turns: u32,
    pub tools: Vec<(String, u32)>, pub files: Vec<String>, pub errors: u32, pub error_tools: Vec<String>, pub users: Vec<String> }
pub struct MarkerTurn<'a> { pub from_seq: i64, pub to_seq: i64, pub from_at: Option<chrono::DateTime<chrono::Utc>>, pub to_at: Option<chrono::DateTime<chrono::Utc>>, pub messages: &'a [genai::chat::ChatMessage] }
/// One marker per `cfg.marker_turns` turns, in order.
pub fn build(turns: &[MarkerTurn<'_>], cfg: &super::LogConfig) -> Vec<Marker>;
/// `<log seq="a-b" at="…" turns="n">tools: … · files: … · errors: … · user: "…"</log>`, ≤ cfg.marker_bytes.
pub fn render(m: &Marker, cfg: &super::LogConfig) -> String;
/// Merge the oldest half into markers covering `factor` (4) times the turns each; newest half untouched.
pub fn coarsen(ms: &[Marker], factor: usize) -> Vec<Marker>;

// read.rs
pub struct ReadOut { pub text: String, pub next_seq: Option<i64>, pub binaries: Vec<(String /*name*/, String /*mime*/, Vec<u8>)> }
/// Verbatim rows [from, to] of `session` from sessions.sqlite `messages`, rendered like the tail; capped at `cap` bytes.
pub fn read(sessions: &rusqlite::Connection, session: runtime::SessionId, from: i64, to: Option<i64>, cap: usize) -> anyhow::Result<ReadOut>;
```

### B — `crate::loop_::log_tools`
```rust
pub const LOG_DESCRIBE: &str = "log_describe";
pub const LOG_SEARCH: &str = "log_search";
pub const LOG_READ: &str = "log_read";
pub const LOG_QUERY: &str = "log_query";
pub fn is_local(name: &str) -> bool;
pub fn specs() -> Vec<tools::ToolSpec>;   // Risk::ReadOnly, direct: true, like endless_tools::specs
/// `allowed`: Some(sessions) for isolated-memory desks (scope clamped, log_query views filtered); None = all.
/// `scratch_root`: where log_read writes binaries (same 0700/0600 pattern as endless_tools::write_binary).
pub async fn run(log: &crate::log_index::LogIndex, session: runtime::SessionId, allowed: Option<Vec<runtime::SessionId>>,
                 name: &str, args: serde_json::Value, scratch_root: &std::path::Path) -> tools::ToolOutput;
pub fn discard(out: &tools::ToolOutput);  // delete scratch binaries after attach
```
Args (schemars): `log_describe {}`; `log_search {q, scope?: "session"|"all"|<uuid>, kind?, tool?, since?, until?, limit?}`; `log_read {seq_from, seq_to?, session?, full?}`; `log_query {sql}`. Refusal while `session_ready` is Err: `index building (N %); log_read works now` (log_read never refuses for that).

### C1 — mode (`crate::endless::MemoryMode`, loop_.rs)
- `MemoryMode::Log` with `as_str` `"log"`, `FromStr` accepting `"log"`.
- `Agent::with_log(self, log: LogIndex) -> Self` beside `with_endless` (loop_.rs); field `log: Option<LogIndex>` on the shared struct (and repl.rs where `endless` is mirrored).
- Frame per design 235 §3: system gets the `core.log` section (prompt_sections.rs), view = one `ViewBlock { text, mark: true }` per trim's marker batch (append-only), then the ledger snapshot as the last `ViewBlock { mark: false }`; tail and trim reuse `endless/tail.rs` and the 201 marks/cold rules; at a trim build markers from the cut turns (`markers::build`), `append_markers`, and coarsen (`replace_markers`) when the rendered view passes `view_bytes`.
- Direct tools in log mode: the four `log_*` (from session creation) + `ledger`; no `zoom/recall/date`. Dispatch in `run_tools` via `log_tools::run`.
- Prefetch: `<log_hits>` note in the input block via `search::prefetch`, budget `prefetch_bytes`.
- `set_memory`: `→ Log` (store previous mode via `set_previous_mode`; if over high mark, trim now and write markers), `Log → previous` (to `epochs`: markers rendered as the epoch head text; to `endless`: 201's switch-on path). Private sessions refuse (B3). External harness sessions refuse like endless.
- Per-turn `log: turn` tracing line: `cache_read, cache_write, prompt, tail_bytes, view_bytes, log_calls, log_ms`.

### C2 — plumbing
- `AgentConfig.log: LogConfig` (config.yaml `agent.log`), loaded and applied live.
- Supervisor `start`: `LogIndex::open(data_dir/"log.sqlite", data_dir/"sessions.sqlite", cfg.log)` when `cfg.log.index`, else `LogIndex::disabled()`; `store.set_log_sink(index.sink())`; pass to every loop with `.with_log(index.clone())` where `.with_endless` is passed.
- Actor messages + RPC methods (rpc_settings.rs, listed in rpc_machines.rs): `log_settings_get() -> LogConfig`, `log_settings_set(config: LogConfig) -> LogConfig` (validates, persists `agent.log` via `write_nested_config_value`, applies live), `log_index_status() -> LogIndexStatus`, `log_index_rebuild() -> LogIndexStatus`, `log_index_delete() -> LogIndexStatus`.
- `set_session_memory` accepts `"log"`; supervisor refuses it for private and external-harness sessions with the B3 message / the endless one.
- Roster `memory: log` parse + render, error text `epochs|fractal|endless|log`. Meeting exhaustive matches handle `Log` like `Epochs` (meetings do not use log mode).
- `SetSessionMemory` (lib.rs) gains `restore_previous: bool` (`#[serde(default)]`); C2 threads it through rpc_turns/supervisor to the loop's `SetMemoryNow` (loop_.rs, C1 adds the same field and honours it: back to `previous_mode`, fallback `epochs`).
- TUI: `/log on` → `set_session_memory(session, Log)`; `/log off` → `restore_previous: true`.
- CLI: `t log status`, `t log reindex` (RPC `log_index_rebuild`).

### D — UI
- Settings › Context: a "Log" section with the ten `LogConfig` keys, status (state, percent, rows, sessions, size, last optimise), Rebuild and Delete buttons (labels say the consequence: "Rebuild index (≈1 min)", "Delete index file").
- Memory panel: mode picker `epochs | endless | log`; in log mode show markers (render the `log_hits`-free view text), tail fill against the marks, trims and coarsenings, index readiness.
- Slash `/log on|off` (`set_session_memory` with `restore_previous: true` for off).
- Agent page: a `Context mode` select (`Use default` = unset, `Epochs`, `Fractal context`, `Log`) — unset must stay unset.
- Bindings: hand-add the TS types for `LogConfig`, `LogIndexStatus`, `LogIndexState`, `MemoryMode` `'log'`, `SetSessionMemory.restore_previous` to the git-ignored `src/rpc/bindings/` and call the five RPCs through one helper module `src/lib/logIndex.ts`.

## Rules for every lane
- Work autonomously; do not stop at a plan; do not spawn research subagents; deadline in your brief.
- Edit only your owned files. Compile errors in files you do not own are another lane mid-edit: do not fix them; code against this contract.
- Never `git stash`, `git reset`, `git checkout -- …`, `git add -A`, `git commit -a`. Commit path-scoped: `git -c commit.gpgsign=false commit -m "<lane>: …" -- <your paths>`.
- `rustfmt --edition 2024 <file>` on your files only, never `cargo fmt`.
- Builds: one cargo command at a time under the machine lock: `until mkdir /tmp/theuth-build.lock 2>/dev/null; do sleep 10; done; CARGO_BUILD_JOBS=6 CARGO_TARGET_DIR=/Users/sky/Develop/skymoore/theuth-wt/log-mode/target cargo …; rmdir /tmp/theuth-build.lock; sleep 45`. Prefer `cargo check -p agent` / `cargo test -p agent --lib <filter>`; never a workspace-wide build or test. Never remove a lock you did not take.
- No `bun install`; UI uses the existing `node_modules` (symlinked) and runs single vitest files only.
- Do not run `just wire-schema-accept`, `just ts-desktop`, or touch `crates/theuth/tests/fixtures/wire/`.
