# 234 — Terminal history: LANE CONTRACT (frozen for the build)

Status: contract rev 1 (2026-12-03). Binding for builders **L1–L6** and the **Integrator**.
Companion design: [`234-terminal-history.md`](./234-terminal-history.md).

Every lane codes against these exact type names, field names, serde tags, SQL columns, RPC names, and file boundaries. **Do not rename.** If a lane discovers a blocking mismatch, stop and record it in `docs/design/234-as-built-L<n>.md` rather than editing a file you do not own.

---

## 0. Rules for All Builders

1. **Disjoint file ownership.** Each lane edits ONLY its owned files (§9). All other files are read-only. Never fix compile errors outside your owned files.
2. **Wire/RPC fixtures rule.** **ONLY Lane L3** may introduce or modify RPC methods, `SearchCategory`, `TheuthKind`, `CiteKind`, or any wire-exposed schema type. No builder edits `crates/theuth/tests/fixtures/wire/*` or `crates/desktop/ui/src/rpc/bindings/*` directly; the **Integrator** regenerates both with `just wire-schema-accept` and `just ts-desktop-from-fixtures` after merging L3.
3. **Strict cell exclusion (171 §12.1).** Any job where `StartPty.cell.is_some()`, `PtyHandle.cell == true`, `tools::jobs::is_cell(name)`, `command.ends_with(CELL_COMMAND)`, or `log` ends with `CELL_LOG` MUST NEVER create a `TerminalRecord`, write under `<data_dir>/terminals/`, or appear in search/RPC/`terminal_read`.
4. **Temporary shims.** Any mirror type or local trait adapter used for standalone compilation carries `// 234-MIRROR(L<n>)`; any TS type shim waiting on regenerated bindings carries `// 234-TEMP(wire)`. The Integrator greps and removes both at integration.
5. **Dependencies.** Only one workspace dependency addition is permitted: `zstd = "0.13"` (already locked at `0.13.4` in `Cargo.lock:29072`). ULIDs use `uuid` (already in `crates/tools/Cargo.toml`) + Crockford Base32 encoding — do NOT add a `ulid` crate.

---

## 1. Core Domain Types (`crates/tools/src/terminal_history.rs`)

Owned by **L1** (re-exported from `crates/tools/src/lib.rs` by **L2**).

```rust
// crates/tools/src/terminal_history.rs
use std::fmt;
use std::path::{Path, PathBuf};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::jobs::JobExit;
use crate::pty::Key;

/// 26-char uppercase Crockford Base32 ULID: `^[0-9A-HJKMNP-TV-Z]{26}$`.
/// 48-bit unix-ms timestamp (big-endian) + 80-bit monotonic random.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct TerminalRecordId(pub String);

impl TerminalRecordId {
    /// Mint a fresh, monotonic Crockford Base32 ULID.
    pub fn generate() -> Self { /* 48-bit now_ms + 80-bit random, monotonic within ms */ }
    /// Validate and wrap a 26-char Crockford Base32 ULID (rejects path chars, wrong length, I/L/O/U).
    pub fn parse(s: &str) -> Result<Self, String> { /* ... */ }
    pub fn as_str(&self) -> &str { &self.0 }
    /// Canonical deep-link URI: `theuth://terminals/<ulid>`.
    pub fn href(&self) -> String { format!("theuth://terminals/{}", self.0) }
}
impl fmt::Display for TerminalRecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

/// Which kind of non-cell terminal this record represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalKind {
    /// Agent-started PTY (`start()`, `show_pty()`).
    AgentPty,
    /// Owner-opened interactive terminal (`engine_shell` / `OpenOwnerTerminal`).
    OwnerPty,
    /// Non-PTY `shell()` job (excluding `quiet: true` probes and `Promoted` jobs).
    ShellJob,
}

impl TerminalKind {
    pub const fn as_str(self) -> &'static str { /* "agent_pty" | "owner_pty" | "shell_job" */ }
    pub fn parse(s: &str) -> Option<Self> { /* inverse */ }
}

/// Lifecycle state of a recorded terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    Running,
    Settled,
    Lost,
}

impl TerminalState {
    pub const fn as_str(self) -> &'static str { /* "running" | "settled" | "lost" */ }
    pub fn parse(s: &str) -> Option<Self> { /* inverse */ }
}

/// Who produced an input event in `events.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    /// The human owner typing via desktop/web/mobile/TUI viewer.
    Owner,
    /// An agent session acting via `send()`, `terminal_send`, `node_shell(input)`, or `shell()`.
    Session {
        id: SessionId,
        /// Engine hosting that session (`""` on a lone engine).
        engine: String,
    },
}

/// OSC 133 mark kind mirrored on `TerminalEvent::Mark`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum OscMarkKind {
    /// OSC 133 ; A (prompt start).
    Ready,
    /// OSC 133 ; B (prompt end / command input start).
    PromptEnd,
    /// OSC 133 ; C (command execution start / output start).
    Start,
    /// OSC 133 ; D[;exit] (command finished).
    End,
}

/// One append-only event line in `<data_dir>/terminals/<ulid>/events.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalEvent {
    Input {
        at_ms: i64,
        actor: Actor,
        /// Scrubbed text sent; ALWAYS `None` when `suppressed_echo_off == true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Special keys sent; ALWAYS empty when `suppressed_echo_off == true`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keys: Vec<Key>,
        /// True when termios ECHO was off (or password prompt heuristic triggered); input omitted.
        #[serde(default)]
        suppressed_echo_off: bool,
        /// Logical byte offset in `raw.log` at the moment input was written.
        raw_offset: u64,
    },
    Resize {
        at_ms: i64,
        rows: u16,
        cols: u16,
        raw_offset: u64,
    },
    Cwd {
        at_ms: i64,
        cwd: String,
        raw_offset: u64,
    },
    Mark {
        at_ms: i64,
        kind: OscMarkKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        raw_offset: u64,
    },
    Exit {
        at_ms: i64,
        /// Same spelling as `JobExit::to_string()` (`exited <n>` | `timeout` | `killed` | `lost`).
        exit: String,
        raw_offset: u64,
    },
}

/// Canonical durable metadata row (`terminal_records` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalRecord {
    pub id: TerminalRecordId,
    pub kind: TerminalKind,
    /// Mesh engine id where the process ran and where `<data_dir>/terminals/<id>/` lives (`""` on lone engine).
    pub engine: String,
    /// Who opened this terminal (`Actor::Owner` for `OwnerPty`, `Actor::Session { id, engine }`
    /// for `AgentPty` / `ShellJob`). Derived from `(kind, session_id, engine)` on read so it
    /// never drifts from the SQLite columns.
    pub opener: Actor,
    /// Owning session for `AgentPty` / `ShellJob`; `None` for `OwnerPty`.
    pub session_id: Option<SessionId>,
    /// Live job/shell id on the owning engine (`"j3"`, `"main"`, etc.).
    pub job_id: Option<String>,
    /// Tool call id (`shell` / `start`) when started by a tool.
    pub call_id: Option<String>,
    /// Optional label (`start.name` or owner terminal name).
    pub name: Option<String>,
    /// Command line or login shell program.
    pub command: String,
    /// Initial working directory.
    pub cwd: String,
    /// Most recently observed working directory (updated via OSC 7 or `shell_cwd`).
    pub last_cwd: Option<String>,
    pub state: TerminalState,
    /// Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`); `None` while running.
    pub exit: Option<String>,
    /// Parsed numeric exit code when `exit` is `exited <n>`.
    pub exit_code: Option<i32>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
    /// Privacy flag: always `true` for `AgentPty`/`ShellJob`; `false` for `OwnerPty` until touched by a session.
    pub agent_visible: bool,
    /// Ordered, deduplicated sessions that created or made this terminal agent-visible.
    pub visible_sessions: Vec<SessionId>,
    /// Exempt from global retention eviction when `true`.
    pub pinned: bool,
    /// True once at least one OSC 133 `C` mark segmented a command.
    pub has_shell_integration: bool,
    /// Total logical raw bytes observed before truncation.
    pub total_raw_bytes: u64,
    /// Total logical plain-text bytes observed before truncation.
    pub total_plain_bytes: u64,
    /// Cumulative bytes dropped from the middle of `raw.log`.
    pub raw_truncated_bytes: u64,
    /// Head bytes preserved before the middle-truncation sentinel.
    pub raw_head_bytes: u64,
    /// True once `raw.log` was compressed to `raw.log.zst`.
    pub raw_compressed: bool,
    /// Total on-disk bytes of `<data_dir>/terminals/<id>/` (used by global retention GC).
    pub disk_bytes: u64,
    /// Bounded scrubbed plain-text summary (<= `summary_bytes`, default 32 KiB), replicated across the mesh.
    pub plain_summary: String,
    /// Updated unix ms (monotonic).
    pub updated_ms: i64,
}

/// One segmented command inside a terminal (`terminal_commands` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCommand {
    /// 26-char Crockford Base32 ULID primary key (single-column PK for `replica::attach`).
    pub id: String,
    pub terminal_id: TerminalRecordId,
    /// 1-based command sequence number within this terminal.
    pub seq: u32,
    /// Scrubbed command text (between OSC 133 B and C, or fallback input line); `None` if unavailable.
    pub command_text: Option<String>,
    /// Working directory when the command ran (from OSC 7 or terminal `last_cwd`).
    pub cwd: Option<String>,
    /// Exit code from `OSC 133 ; D ; <code>`; `None` while running or if interrupted without D.
    pub exit_code: Option<i32>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    /// Byte span in `raw.log` (uncompressed logical offsets).
    pub raw_start: u64,
    pub raw_end: Option<u64>,
    /// Byte span in `plain.txt`.
    pub plain_start: u64,
    pub plain_end: Option<u64>,
    /// Bounded scrubbed output preview (<= 2048 bytes, head+tail), replicated across the mesh.
    pub output_preview: String,
}

/// Finalization payload sent to `Journal::terminal_finalize` on terminal close/exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFinalize {
    pub id: TerminalRecordId,
    pub state: TerminalState,
    pub exit: Option<String>,
    pub exit_code: Option<i32>,
    pub ended_ms: i64,
    pub last_cwd: Option<String>,
    pub has_shell_integration: bool,
    pub total_raw_bytes: u64,
    pub total_plain_bytes: u64,
    pub raw_truncated_bytes: u64,
    pub raw_head_bytes: u64,
    pub raw_compressed: bool,
    pub disk_bytes: u64,
    pub plain_summary: String,
    /// Local path to `plain.txt` so the store indexes full plain text into engine-local FTS5.
    pub plain_path: PathBuf,
}

/// Config under `config.yaml` key `terminals:`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TerminalsConfig {
    pub history: TerminalHistoryConfig,
}

/// Config under `config.yaml` key `terminals.history:`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TerminalHistoryConfig {
    /// Master enable switch (default `true`).
    pub enabled: bool,
    /// Per-terminal raw byte cap (default 50 MiB = `52_428_800`).
    pub max_bytes_per_terminal: u64,
    /// Per-terminal plain.txt byte cap (default 10 MiB = `10_485_760`).
    pub max_plain_bytes_per_terminal: u64,
    /// Global local disk cap across all unpinned non-running terminals (default 2 GiB = `2_147_483_648`; `0` = unlimited).
    pub max_total_bytes: u64,
    /// Kill switch for spawn-time OSC 133/7 hook injection on all theuth-spawned terminals (default `true`).
    /// Applies to agent `start()` PTYs, `show_pty` with no job, desktop `/terminals`, and node owner terminals.
    /// Injected only via env/wrapper at spawn time — never modifies user dotfiles.
    pub shell_integration: bool,
    /// Async `plain.txt` render checkpoint interval in seconds (default `30`).
    pub checkpoint_secs: u64,
    /// Max bytes stored in replicated `terminal_records.plain_summary` (default `32_768`).
    pub summary_bytes: u64,
    /// zstd compression level on close, clamped to `1..=19` (default `3`).
    pub zstd_level: i32,
}

impl Default for TerminalHistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes_per_terminal: 50 * 1024 * 1024,
            max_plain_bytes_per_terminal: 10 * 1024 * 1024,
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            shell_integration: true,
            checkpoint_secs: 30,
            summary_bytes: 32 * 1024,
            zstd_level: 3,
        }
    }
}

/// On-disk layout helper rooted at `<data_dir>/terminals/<id>/`.
pub fn terminal_dir(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    data_dir.join("terminals").join(id.as_str())
}
pub fn raw_log_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log")
}
pub fn raw_zst_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log.zst")
}
pub fn plain_txt_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("plain.txt")
}
pub fn events_jsonl_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("events.jsonl")
}
```

---

## 2. Extended `Journal` Trait (`crates/tools/src/journal.rs`)

Owned by **L1**. Every new method has a default no-op implementation so existing test mocks (`NoopJournal`, `PinLog`, `FailAlwaysAsk`, `RecJournal`) keep compiling unchanged.

```rust
// Additions to `pub trait Journal: Send + Sync` in crates/tools/src/journal.rs
fn terminal_upsert(&self, _record: crate::terminal_history::TerminalRecord) -> BoxFuture<'_, ()> {
    Box::pin(async {})
}

fn terminal_mark_visible(
    &self,
    _id: crate::terminal_history::TerminalRecordId,
    _session: SessionId,
) -> BoxFuture<'_, ()> {
    Box::pin(async {})
}

fn terminal_command(&self, _cmd: crate::terminal_history::TerminalCommand) -> BoxFuture<'_, ()> {
    Box::pin(async {})
}

fn terminal_checkpoint(
    &self,
    _id: crate::terminal_history::TerminalRecordId,
    _plain_summary: String,
    _total_raw_bytes: u64,
    _total_plain_bytes: u64,
    _raw_truncated_bytes: u64,
    _raw_head_bytes: u64,
    _last_cwd: Option<String>,
    _plain_path: PathBuf,
) -> BoxFuture<'_, ()> {
    Box::pin(async {})
}

fn terminal_finalize(
    &self,
    _fin: crate::terminal_history::TerminalFinalize,
) -> BoxFuture<'_, ()> {
    Box::pin(async {})
}
```

`StoreJournal` (`crates/agent/src/durability/journal.rs`) stamps `record.engine = self.0.engine().to_owned()` (matching `StoreJournal::job` at `journal.rs:63`) and delegates every method to `Store`.

---

## 3. SQLite Migration (`crates/agent/migrations/0090_terminal_history.sql`)

Owned by **L1**. Highest existing migration is `0082_runtime_perf_indexes.sql`.

```sql
-- Design doc 234: terminal history as a first-class, searchable record.
-- `terminal_records` and `terminal_commands` ride `replica::attach` in
-- `Store::replicate_records()` (single-column TEXT PK + `hlc TEXT`), NOT
-- `capture::ATTACHED` (owner terminals have session_id = NULL).
-- `terminal_history_fts` is strictly engine-local and rebuilt locally on
-- local writes and peer replica batches.

CREATE TABLE terminal_records (
    id                    TEXT    PRIMARY KEY,       -- 26-char Crockford Base32 ULID
    kind                  TEXT    NOT NULL,          -- agent_pty | owner_pty | shell_job
    engine                TEXT    NOT NULL DEFAULT '',
    session_id            TEXT,                      -- NULL for owner_pty
    job_id                TEXT,                      -- e.g. j3, main
    call_id               TEXT,
    name                  TEXT,
    command               TEXT    NOT NULL,
    cwd                   TEXT    NOT NULL DEFAULT '',
    last_cwd              TEXT,
    state                 TEXT    NOT NULL,          -- running | settled | lost
    exit                  TEXT,                      -- exited <n> | timeout | killed | lost
    exit_code             INTEGER,
    started_ms            INTEGER NOT NULL,
    ended_ms              INTEGER,
    rows                  INTEGER,
    cols                  INTEGER,
    agent_visible         INTEGER NOT NULL DEFAULT 0,
    visible_sessions_json TEXT    NOT NULL DEFAULT '[]',
    pinned                INTEGER NOT NULL DEFAULT 0,
    has_shell_integration INTEGER NOT NULL DEFAULT 0,
    total_raw_bytes       INTEGER NOT NULL DEFAULT 0,
    total_plain_bytes     INTEGER NOT NULL DEFAULT 0,
    raw_truncated_bytes   INTEGER NOT NULL DEFAULT 0,
    raw_head_bytes        INTEGER NOT NULL DEFAULT 0,
    raw_compressed        INTEGER NOT NULL DEFAULT 0,
    disk_bytes            INTEGER NOT NULL DEFAULT 0,
    plain_summary         TEXT    NOT NULL DEFAULT '',
    updated_ms            INTEGER NOT NULL,
    hlc                   TEXT
);

CREATE INDEX idx_terminal_records_started
    ON terminal_records (started_ms DESC, id DESC);
CREATE INDEX idx_terminal_records_session_job
    ON terminal_records (session_id, job_id)
    WHERE session_id IS NOT NULL;
CREATE INDEX idx_terminal_records_gc
    ON terminal_records (engine, pinned, state, COALESCE(ended_ms, started_ms) ASC, id ASC);
CREATE INDEX idx_terminal_records_agent_visible
    ON terminal_records (agent_visible, started_ms DESC);

CREATE TABLE terminal_commands (
    id             TEXT    PRIMARY KEY,              -- 26-char Crockford Base32 ULID
    terminal_id    TEXT    NOT NULL REFERENCES terminal_records(id) ON DELETE CASCADE,
    seq            INTEGER NOT NULL,
    command_text   TEXT,
    cwd            TEXT,
    exit_code      INTEGER,
    started_ms     INTEGER NOT NULL,
    ended_ms       INTEGER,
    raw_start      INTEGER NOT NULL DEFAULT 0,
    raw_end        INTEGER,
    plain_start    INTEGER NOT NULL DEFAULT 0,
    plain_end      INTEGER,
    output_preview TEXT    NOT NULL DEFAULT '',
    hlc            TEXT
);

CREATE UNIQUE INDEX idx_terminal_commands_term_seq
    ON terminal_commands (terminal_id, seq);

-- Engine-local FTS5 index (never in capture::ATTACHED or replica::attach).
-- Tokeniser matches crates/document/src/index/db.rs:25.
CREATE VIRTUAL TABLE terminal_history_fts USING fts5(
    terminal_id UNINDEXED,
    title_and_command,
    cwd,
    commands_text,
    body_text,
    tokenize = 'porter unicode61 remove_diacritics 2'
);
```

In `crates/agent/src/store.rs`:
- `pub const TERMINAL_REPLICA_TABLES: &[&str] = &["terminal_records", "terminal_commands"];`
- `Store::replicate_records()` extends `tables` with `TERMINAL_REPLICA_TABLES`.
- In `replicate_records()`'s batch listener task, any peer batch containing `"terminal_records"` or `"terminal_commands"` triggers `store.terminal_reindex_from_replicated(&affected_ids).await`.

---

## 4. Store API (`crates/agent/src/store/terminals.rs`)

Owned by **L1**.

```rust
// crates/agent/src/store/terminals.rs
use std::path::Path;
use ::search::{MatchRange, SearchPage};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::terminal_history::{
    TerminalCommand, TerminalEvent, TerminalFinalize, TerminalKind, TerminalRecord,
    TerminalRecordId, TerminalState,
};

/// Enforced at every SQL query and FTS5 join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityScope {
    /// Owner UI / owner RPCs: all terminals visible.
    Owner,
    /// Agent tools (`search()`, `terminal_read`): only `agent_visible = 1`.
    Agent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCursor {
    pub started_ms: i64,
    pub id: TerminalRecordId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListFilter {
    #[serde(default)]
    pub kind: Option<TerminalKind>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    #[serde(default)]
    pub state: Option<TerminalState>,
    #[serde(default)]
    pub pinned_only: bool,
    #[serde(default)]
    pub agent_visible_only: bool,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub before: Option<TerminalCursor>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListPage {
    pub records: Vec<TerminalRecord>,
    pub next_cursor: Option<TerminalCursor>,
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ReadStream {
    #[default]
    Plain,
    Raw,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPageReq {
    #[serde(default)]
    pub stream: ReadStream,
    /// Byte offset; `None` returns the last page (tail).
    #[serde(default)]
    pub offset: Option<u64>,
    /// Max bytes to return (default 16 KiB, clamped to 1..=65536).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Restrict to the byte span of segmented command `seq`.
    #[serde(default)]
    pub command_seq: Option<u32>,
    /// Optional line filter (case-insensitive substring or regex when wrapped in `/…/`).
    #[serde(default)]
    pub grep: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPage {
    pub text: String,
    pub start: u64,
    pub end: u64,
    pub total_bytes: u64,
    pub eof: bool,
    pub truncated_middle_bytes: u64,
    /// True if served from replicated `plain_summary` because owning engine was offline.
    pub partial_remote_offline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalGcReport {
    pub evicted_count: u64,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
    pub over_cap_pinned_or_running: bool,
}

impl crate::store::Store {
    pub async fn terminal_insert(&self, rec: &TerminalRecord) -> anyhow::Result<()>;
    pub async fn terminal_update(&self, rec: &TerminalRecord) -> anyhow::Result<()>;
    pub async fn terminal_mark_visible(&self, id: &TerminalRecordId, session: SessionId) -> anyhow::Result<bool>;
    pub async fn terminal_command_put(&self, cmd: &TerminalCommand) -> anyhow::Result<()>;
    pub async fn terminal_commands(&self, id: &TerminalRecordId, scope: VisibilityScope) -> anyhow::Result<Vec<TerminalCommand>>;
    pub async fn terminal_checkpoint(
        &self,
        id: &TerminalRecordId,
        plain_summary: &str,
        total_raw_bytes: u64,
        total_plain_bytes: u64,
        raw_truncated_bytes: u64,
        raw_head_bytes: u64,
        last_cwd: Option<&str>,
        plain_path: &Path,
    ) -> anyhow::Result<()>;
    pub async fn terminal_finalize(&self, fin: &TerminalFinalize) -> anyhow::Result<()>;
    pub async fn terminal_append_event(&self, data_dir: &Path, id: &TerminalRecordId, ev: &TerminalEvent) -> anyhow::Result<()>;
    pub async fn terminal_read_events(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)>;
    pub async fn terminal_get(&self, id: &TerminalRecordId, scope: VisibilityScope) -> anyhow::Result<Option<TerminalRecord>>;
    pub async fn terminal_id_for_job(&self, session: SessionId, job_id: &str) -> anyhow::Result<Option<TerminalRecordId>>;
    pub async fn terminal_list(&self, filter: &TerminalListFilter, scope: VisibilityScope) -> anyhow::Result<TerminalListPage>;
    pub async fn terminal_search(&self, query: &str, limit: u32, scope: VisibilityScope) -> anyhow::Result<SearchPage<TerminalSearchHit>>;
    pub async fn terminal_read_page(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        req: &TerminalReadPageReq,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage>;
    pub async fn terminal_pin(&self, id: &TerminalRecordId, pinned: bool) -> anyhow::Result<Option<TerminalRecord>>;
    pub async fn terminal_delete(&self, data_dir: &Path, id: &TerminalRecordId) -> anyhow::Result<bool>;
    pub async fn terminal_gc(&self, data_dir: &Path, max_total_bytes: u64) -> anyhow::Result<TerminalGcReport>;
    pub async fn terminal_recover_running_on_startup(&self) -> anyhow::Result<Vec<TerminalRecordId>>;
    pub async fn terminal_reindex_fts(&self, id: &TerminalRecordId, full_plain_text: Option<&str>) -> anyhow::Result<()>;
}
```

---

## 5. Search Category & Hit Shape

Owned by **L3** (`crates/search/src/lib.rs`, `crates/agent/src/terminal_search.rs`, `crates/rpc-compose/src/search.rs`), consumed by **L5** and **L6**.

```rust
// crates/search/src/lib.rs
pub enum SearchCategory {
    Sessions,
    Artifacts,
    Knowledge,
    KnowledgeHistory,
    Notes,
    Meetings,
    Sources,
    Notebooks,
    /// Recorded terminal transcripts and segmented commands (234).
    Terminals,
}
// SearchCategory::ALL length changes from 8 to 9; Terminals is last.
```

```rust
// crates/agent/src/terminal_search.rs (re-exported by agent::store::terminals or agent::terminal_search)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalSearchHit {
    pub id: TerminalRecordId,
    /// `theuth://terminals/<id>[#cmd-<seq>]`
    pub href: String,
    pub kind: TerminalKind,
    pub engine: String,
    pub session_id: Option<SessionId>,
    pub name: Option<String>,
    pub command: String,
    pub cwd: String,
    pub state: TerminalState,
    pub exit: Option<String>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub pinned: bool,
    pub agent_visible: bool,
    /// Matched command seq if the best match fell inside a segmented command.
    pub command_seq: Option<u32>,
    /// True if full transcript files reside on this engine; false if replicated summary only.
    pub is_local_transcript: bool,
    pub snippet: String,
    pub ranges: Vec<MatchRange>,
}
```

In `crates/rpc-compose/src/search.rs`:
- `SearchGroup::Terminals { page: SearchPage<TerminalSearchHit> }`
- `pub enum SearchScope { Owner, Agent }`
- `pub async fn run_scoped(rt: &Runtime, query: String, categories: Option<Vec<SearchCategory>>, limit: Option<u32>, scope: SearchScope) -> Result<SearchResponse, String>`
- `pub async fn run(...)` stays as a thin wrapper calling `run_scoped(..., SearchScope::Owner)`.
- `SearchTool` calls `run_scoped(..., SearchScope::Agent)`.
- `agent::SearchTerminals { pub query: String, pub limit: Option<u32>, pub agent_only: bool }` message on `agent::Agents`.

---

## 6. Runtime Tool: `terminal_read` (`crates/agent/src/terminal_read.rs`)

Owned by **L3**. Registered on `ToolRegistry` as `"terminal_read"` with `Risk::ReadOnly`.

```rust
pub const NAME: &str = "terminal_read";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReadMode {
    #[default]
    Plain,
    Commands,
    Events,
    Raw,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalReadArgs {
    /// ULID, `theuth://terminals/<ulid>[#cmd-<n>|#L<line>]`, or live/recent session job id (`j3`).
    pub id: String,
    /// Output view: `plain` (default), `commands`, `events`, or `raw`.
    #[serde(default)]
    pub mode: TerminalReadMode,
    /// Byte offset (plain/raw) or event index (events). Omit for tail page (plain/raw) or start (events).
    #[serde(default)]
    pub offset: Option<u64>,
    /// Max bytes (plain/raw: default 16384, max 65536) or max events (events: default 100, max 500).
    #[serde(default)]
    pub limit: Option<u32>,
    /// In `plain`/`raw` or `commands` mode: read the exact output slice of segmented command `seq`.
    #[serde(default)]
    pub command_seq: Option<u32>,
    /// Optional line filter in `plain` mode (case-insensitive substring or `/regex/`).
    #[serde(default)]
    pub grep: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalReadResult {
    pub id: TerminalRecordId,
    pub href: String,
    pub kind: TerminalKind,
    pub engine: String,
    pub command: String,
    pub cwd: String,
    pub state: TerminalState,
    pub exit: Option<String>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub mode: TerminalReadMode,
    pub has_shell_integration: bool,
    pub from_remote_engine: bool,
    pub partial_remote_offline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eof: Option<bool>,
    #[serde(default)]
    pub truncated_middle_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<TerminalCommand>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<TerminalEvent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}
```

Privacy invariant: `terminal_read` ALWAYS queries with `VisibilityScope::Agent`. An `OwnerPty` with `agent_visible == false` returns `ToolOutput::err("terminal not found")`.

---

## 7. Owner RPCs (`crates/agent/src/rpc_terminals.rs`)

Owned by **L3** (mounted in `crates/agent/src/lib.rs:78` `rpc_module`). All methods have `audience = "owner"` and reject guest peers.

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalHistoryReadReq {
    pub id: TerminalRecordId,
    #[serde(flatten)]
    pub page: TerminalReadPageReq,
    /// Internal mesh forwarding flag: when true (forwarded from remote `terminal_read` tool),
    /// owning engine enforces `VisibilityScope::Agent`. Owner clients leave false/omitted.
    #[serde(default)]
    pub agent_scope: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalHistoryEventsResp {
    pub id: TerminalRecordId,
    pub events: Vec<TerminalEvent>,
    pub next_index: u64,
    pub eof: bool,
    pub partial_remote_offline: bool,
}

#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TerminalHistoryApi {
    #[method(name = "terminal_history_list", with_extensions)]
    async fn terminal_history_list(&self, filter: TerminalListFilter) -> RpcResult<TerminalListPage>;

    #[method(name = "terminal_history_get", with_extensions)]
    async fn terminal_history_get(&self, id: TerminalRecordId) -> RpcResult<TerminalRecord>;

    #[method(name = "terminal_history_read", with_extensions)]
    async fn terminal_history_read(&self, req: TerminalHistoryReadReq) -> RpcResult<TerminalReadPage>;

    #[method(name = "terminal_history_events", with_extensions)]
    async fn terminal_history_events(
        &self,
        id: TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: Option<bool>,
    ) -> RpcResult<TerminalHistoryEventsResp>;

    #[method(name = "terminal_history_commands", with_extensions)]
    async fn terminal_history_commands(&self, id: TerminalRecordId) -> RpcResult<Vec<TerminalCommand>>;

    #[method(name = "terminal_history_pin", with_extensions)]
    async fn terminal_history_pin(&self, id: TerminalRecordId, pinned: bool) -> RpcResult<TerminalRecord>;

    #[method(name = "terminal_history_delete", with_extensions)]
    async fn terminal_history_delete(&self, id: TerminalRecordId) -> RpcResult<bool>;
}
```

### Remote Fetch Seam Trait (`crates/agent/src/rpc_terminals.rs` → implemented in L4 `crates/agent/src/terminal_mesh.rs`)

```rust
#[async_trait::async_trait]
pub trait TerminalRemoteFetcher: Send + Sync {
    async fn read_remote_page(
        &self,
        engine: &str,
        req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, String>;

    async fn read_remote_events(
        &self,
        engine: &str,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, String>;

    async fn delete_remote(
        &self,
        engine: &str,
        id: &TerminalRecordId,
    ) -> Result<bool, String>;
}
```

L3 ships a `NoopRemoteFetcher` (returns `Err("remote engine offline")` so L3's fallback-to-summary path compiles and tests standalone). At integration, the Integrator installs L4's `MeshTerminalFetcher`.

### 7.1 List RPC & Row Shape (Shared with Unified Library `feat/unified-library`)

The Unified Library's pluggable `terminal` source adapter consumes **`terminal_history_list`** (owner RPC, `TerminalHistoryApi`).

- **RPC method:** `terminal_history_list(filter: TerminalListFilter) -> TerminalListPage`
- **Filter:** `{ kind?: 'agent_pty' | 'owner_pty' | 'shell_job', engine?: string, session_id?: string, state?: 'running' | 'settled' | 'lost', pinned_only?: boolean, agent_visible_only?: boolean, query?: string, before?: { started_ms: number, id: string }, limit?: number }`
- **Response:** `{ records: TerminalRecord[], next_cursor: { started_ms: number, id: string } | null, has_more: boolean }`

#### Row Shape (`TerminalRecord` wire JSON)

| Field | Type | Notes |
|---|---|---|
| `id` | `string` (26-char ULID) | Stable record id; viewer URL `/terminals/${id}`, deep link `theuth://terminals/${id}` |
| `name` | `string \| null` | Optional label (`start.name` or owner shell name); display title = `name \|\| command` |
| `command` | `string` | Command line or login shell program |
| `cwd` / `last_cwd` | `string` / `string \| null` | Initial cwd and latest observed cwd (via OSC 7 / `shell_cwd`) |
| `engine` | `string` | Owning mesh engine id (`""` on a lone engine) |
| `opener` | `{ kind: 'owner' } \| { kind: 'session', id: string, engine: string }` | Who opened the terminal (actor attribution); also paired with `kind` (`'agent_pty' \| 'owner_pty' \| 'shell_job'`) and `session_id: string \| null` |
| `started_ms` / `ended_ms` | `number` / `number \| null` | Unix ms timestamps (`updated_ms: number` also present for Library `updatedAt`) |
| `state` / `exit` / `exit_code` | `'running' \| 'settled' \| 'lost'` / `string \| null` / `number \| null` | Outcome (`"exited 0"`, `"killed"`, `"timeout"`, `"lost"`) and parsed numeric code |
| `agent_visible` | `boolean` | Privacy flag (`visible_sessions: string[]` lists the sessions that made it visible) |
| `pinned` | `boolean` | Exempt from global retention eviction |
| `disk_bytes` / `total_raw_bytes` / `total_plain_bytes` | `number` | Size metrics (`raw_compressed: boolean`, `raw_truncated_bytes: number`) |

#### Unified Library Adapter Mapping (L5)

- **Registry:** `crates/desktop/ui/src/components/library/librarySources.ts` exporting `librarySources: LibrarySource[]`.
- **Adapter interface:** `{ type, label, icon, subTypes?, useRows(): LibraryRow[], open(row) }` with `LibraryRow { id, type, sub?, title, project?, updatedAt, open() }`.
- **New file:** `crates/desktop/ui/src/components/library/terminalSource.ts` implementing `LibrarySource` with `type: 'terminal'`, `subTypes: ['live', 'history']`, combining live terminals (`sub: 'live'`) and durable records from `terminal_history_list` (`sub: 'history'`), plus a **one-line registration** in `crates/desktop/ui/src/components/library/librarySources.ts`.
- Each history row maps to `{ id: r.id, type: 'terminal', sub: 'history', title: r.name || r.command, project: undefined, updatedAt: r.ended_ms ?? r.updated_ms, open: () => navigate({ to: '/terminals/$id', params: { id: r.id } }) }` (live rows use `sub: 'live'` and open the live terminal pane/route or `/terminals/$id`).

---

## 8. Shared Render & OSC Seams (`crates/tools`)

### Shared `vt100` Render Helper (`crates/tools/src/render.rs`, owned by **L2**)

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderOptions {
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    pub head_cap: usize,
    /// When true, alternate-screen frames are omitted from `text`.
    pub drop_alt_screen: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub ansi: String,
    pub text: String,
    pub dropped_lines: u64,
    pub ended_in_alt_screen: bool,
}

pub fn render_with(
    bytes: &[u8],
    opts: &RenderOptions,
    line_filter: impl Fn(std::borrow::Cow<'_, str>, String) -> (std::borrow::Cow<'_, str>, String),
) -> Rendered;
```

`crates/cells/src/render.rs` delegates to `tools::render::render_with` passing `drop_alt_screen: false` and its `unecho` closure.

### OSC 133 `B` Mark & Segmentation Seam (L2 + L4)

- **L2** adds `MarkKind::PromptEnd` (`Some(b'B') => MarkKind::PromptEnd`) to `crates/tools/src/jobs.rs:995` and runs `scan_marks` on all non-cell PTYs.
- **L4** implements `crates/tools/src/osc_hooks.rs`:
  ```rust
  pub struct ShellHookInvocation {
      pub args: Vec<String>,
      pub extra_env: Vec<(String, String)>,
  }
  pub fn ensure_rc_files(data_dir: &Path) -> std::io::Result<PathBuf>;
  pub fn wrap_shell(program: &Path, base_args: &[String], rc_dir: &Path) -> Option<ShellHookInvocation>;
  ```
- **L4** implements `crates/tools/src/osc_segment.rs`:
  ```rust
  pub struct CommandSegmenter { /* state machine */ }
  impl CommandSegmenter {
      pub fn new(terminal_id: TerminalRecordId, initial_cwd: String) -> Self;
      pub fn on_input(&mut self, at_ms: i64, text: Option<&str>, suppressed_echo_off: bool);
      pub fn on_mark(&mut self, at_ms: i64, kind: OscMarkKind, exit_code: Option<i32>, cwd: Option<&str>, raw_offset: u64, plain_offset: u64, plain_slice_since_b: Option<&str>) -> Option<TerminalCommand>;
      pub fn on_exit(&mut self, at_ms: i64, exit_code: Option<i32>, raw_offset: u64, plain_offset: u64, output_tail: &str) -> Option<TerminalCommand>;
      pub fn has_shell_integration(&self) -> bool;
  }
  ```

---

## 9. Lane Split (6 Disjoint Builders)

| Lane | Deliverable | Owned Files (100% Disjoint) | Forbidden Files | Implements / Consumes | Standalone Compilation Strategy | Required Tests |
|---|---|---|---|---|---|---|
| **L1** | Core types, `Journal` seam, SQLite migration `0090`, `Store` CRUD/FTS5/GC/Pin, `StoreJournal`, replica table registration | `Cargo.toml` (only `[workspace.dependencies]` `zstd = "0.13"`), `crates/agent/Cargo.toml`, `crates/tools/src/terminal_history.rs` (new), `crates/tools/src/journal.rs`, `crates/agent/migrations/0090_terminal_history.sql` (new), `crates/agent/src/store/terminals.rs` (new), `crates/agent/src/store/terminals_tests.rs` (new), `crates/agent/src/store.rs`, `crates/agent/src/durability/journal.rs` | `crates/tools/src/{lib,pty,jobs,shell,shell_registry}.rs`, `crates/search/`, `crates/rpc-compose/`, `crates/agent/src/{lib,rpc_*,shells}.rs`, `crates/desktop/`, `crates/tui/` | **Implements** §1–§4 (`TerminalRecordId`, `TerminalRecord`, `TerminalCommand`, `TerminalEvent`, `Actor`, `TerminalHistoryConfig`, `Journal` methods, migration `0090`, `Store::terminal_*`, `StoreJournal`). **Consumes** `::search::{SearchPage, MatchRange}` (already in `agent`), `tools::secrets` (read-time re-scrub). | L1 lands first (or declares `#[path = ...]` / local `mod terminal_history;` inside `crates/tools/src/journal.rs` marked `// 234-MIRROR(L1)` until L2 exposes `pub mod terminal_history` in `tools/src/lib.rs`). Compiles & tests `cargo test -p tools --lib journal` and `cargo test -p agent --lib store::terminals`. | ULID monotonicity/validation; migration `0090` round-trip; `agent_visible` + `visible_sessions` monotonicity & privacy filtering (`Owner` vs `Agent`); FTS5 search + snippet ranges; `terminal_read_page` (plain, raw, `.zst`, grep, boundary overlap scrub); GC oldest-unpinned eviction + pinned/running exemption; startup `Running→Lost` recovery; replica peer-batch FTS reindex. |
| **L2** | Recorder in `crates/tools`: PTY/Owner/ShellJob recording, overlap scrubber, echo-off suppression, shared `vt100` renderer with alt-screen drop, middle truncation, zstd close compression, `MarkKind::PromptEnd` | `crates/tools/Cargo.toml`, `crates/tools/src/lib.rs`, `crates/tools/src/render.rs` (new), `crates/tools/src/terminal_log.rs` (new), `crates/tools/src/pty.rs`, `crates/tools/src/jobs.rs`, `crates/tools/src/shell.rs`, `crates/cells/src/render.rs` | `crates/agent/`, `crates/search/`, `crates/rpc-compose/`, `crates/tools/src/{journal.rs,terminal_history.rs,shell_registry.rs}`, `crates/desktop/`, `crates/tui/` | **Implements** §8 (`tools::render`), `TerminalRecorder`, streaming overlap scrubber, echo-off check (`tcgetattr` ECHO), actor input logging, `agent_visible` triggers on all 5 touchpoints (`AttachWatcher`, `SendInput`, `Wait`, `Screen`, `show_pty` via `AttachWatcher`), `CloseSessions` retention, `JobView.terminal_id`, `MarkKind::PromptEnd`. **Consumes** §1–§2 (`terminal_history`, `Journal`). | If built before L1 merges, keeps a temporary mirror `crates/tools/src/terminal_history_mirror.rs` (`// 234-MIRROR(L2)`) with §1 types; deleted at merge when L1's `terminal_history.rs` lands. | Cell kernel strict exclusion (`cell:` PTY creates 0 dirs & 0 journal calls); `OwnerPty` + `AgentPty` + `ShellJob` all write `<data_dir>/terminals/<ulid>/`; `CloseSessions` preserves terminal dirs; split-chunk + split-ANSI secret redaction; termios ECHO-off suppresses password bytes in `events.jsonl`; alt-screen frames dropped from `plain.txt` while preserved in `raw.log.zst`; 20%/80% middle truncation; zstd round-trip on close; `OSC 133 B` mark parsing; `cells::render` regression tests pass. |
| **L3** | `SearchCategory::Terminals`, `terminal_read` tool, `TerminalHistoryApi` owner RPCs, `theuth://terminals/` links, `JobView.terminal_id` lookup, background GC task. **ONLY lane adding RPC/wire schema types.** | `crates/search/src/lib.rs`, `crates/surface/src/anchor.rs`, `crates/document/src/notebook.rs`, `crates/agent/src/terminal_search.rs` (new), `crates/agent/src/terminal_read.rs` (new), `crates/agent/src/rpc_terminals.rs` (new), `crates/agent/src/rpc_jobs/history.rs`, `crates/agent/src/lib.rs`, `crates/rpc-compose/src/search.rs`, `crates/rpc-compose/src/api.rs` | `crates/tools/`, `crates/agent/src/store*`, `crates/agent/src/durability/`, `crates/agent/src/shells.rs`, `crates/desktop/`, `crates/tui/`, `crates/theuth/tests/fixtures/wire/*` (integrator runs `just wire-schema-accept`) | **Implements** §5–§7 (`SearchCategory::Terminals`, `TerminalSearchHit`, `SearchScope::Owner/Agent`, `TerminalReadTool`, `TerminalHistoryApi`, `TerminalRemoteFetcher` trait + `NoopRemoteFetcher`, `TheuthKind::Terminals`, `CiteKind::Terminals`). **Consumes** §1, §4 (`Store::terminal_*`). | If built before L1 merges, accesses store via a local `TerminalStoreBackend` trait in `crates/agent/src/rpc_terminals.rs` (`// 234-MIRROR(L3)`) backed by an in-memory fake in unit tests; Integrator wires `&Store` directly once L1 merges. | `search` RPC (`Owner` scope) sees private owner terminals; `search()` tool (`Agent` scope) hides `agent_visible = false` owner terminals and surfaces `agent_visible = true` ones; `terminal_read` enforces `Agent` scope (returns `"terminal not found"` on private owner terminal, refuses cell kernels, parses `theuth://terminals/<ulid>#cmd-2`, supports all 4 modes + `grep`); owner RPCs reject guest peers; `theuth://terminals/<id>` anchor parsing; `job_history` populates `terminal_id`. |
| **L4** | Phase 3: OSC 133 A/B/C/D + OSC 7 shell hooks, command segmentation state machine, and mesh `ALPN_RPC` remote transcript fetcher + read-through cache | `crates/tools/src/osc_hooks.rs` (new), `crates/tools/src/osc_segment.rs` (new), `crates/tools/src/shell_registry.rs`, `crates/agent/src/terminal_mesh.rs` (new), `crates/agent/src/shells.rs`, `crates/agent/tests/terminal_mesh_sync.rs` (new) | `crates/agent/src/store*`, `crates/agent/src/rpc_terminals.rs`, `crates/agent/src/lib.rs`, `crates/tools/src/{lib,pty,jobs,journal,terminal_history}.rs`, `crates/search/`, `crates/rpc-compose/`, `crates/desktop/`, `crates/tui/` | **Implements** §8 (`osc_hooks`, `CommandSegmenter`), `shell_registry` spawn-time wrapper invocation (`bash --rcfile`, `zsh ZDOTDIR` sourcing real `~/.zshenv`/`~/.zshrc`, `fish --init-command`, `pwsh`; default-on for all theuth-spawned terminals when `shell_integration == true`, never touching user dotfiles), and `MeshTerminalFetcher` implementing §7 `TerminalRemoteFetcher` over `ALPN_RPC`. **Consumes** §1, §4, §7, `agent::rpc_forward`. | `osc_hooks.rs` and `osc_segment.rs` compile as standalone unit-tested modules with local mirror types if built before L1/L2 (`// 234-MIRROR(L4)`); `terminal_mesh.rs` implements a local mirror of `TerminalRemoteFetcher` until L3 merges. | bash (`--rcfile`)/zsh (`ZDOTDIR` sourcing `~/.zshenv`/`~/.zshrc`)/fish (`--init-command`)/pwsh spawn-time wrapper generation never modifies user dotfiles, preserves user `PS1`/`HISTFILE`, and respects `THEUTH_OSC_INSTALLED` guard; `shell_integration = true` injects hooks on both agent `start()` interactive shells and owner terminals (`OpenOwnerTerminal`/`engine_shell`/`show_pty` login shell), while `shell_integration = false` disables injection cleanly; `CommandSegmenter` handles `A→B→C→D`, missing `B` (input fallback), Ctrl-C missing `D`, OSC 7 cwd tracking, and unmarked fallback (`has_shell_integration == false`); two-engine loopback mesh test replicates `terminal_records`/`terminal_commands`, indexes peer FTS5, fetches full transcript over `ALPN_RPC`, degrades to `plain_summary` when peer is offline, and preserves `agent_visible = false` privacy across engines. |
| **L5** | Desktop UI (TypeScript only; branches from `main` **after** `feat/unified-library` merges): Unified Library `terminalSource.ts` adapter (`live`/`history`) + 1-line registration in `librarySources.ts` (NO `/terminals` History tab), `/terminals/$id` viewer, `JobsSheet`/`JobCard` links, `SearchPanel` `terminals` hits, `theuth://terminals/` routing | `crates/desktop/ui/src/components/library/terminalSource.ts` (new), `crates/desktop/ui/src/components/library/librarySources.ts` (**one-line registration edit only**), `crates/desktop/ui/src/routes/terminals_.$id.tsx` (new), `crates/desktop/ui/src/components/cloud/TerminalHistoryViewer.tsx` (new), `crates/desktop/ui/src/components/chat/JobsSheet.tsx`, `crates/desktop/ui/src/components/chat/JobCard.tsx`, `crates/desktop/ui/src/components/search/SearchPanel.tsx`, `crates/desktop/ui/src/lib/search.ts`, `crates/desktop/ui/src/lib/citations.ts`, `crates/desktop/ui/src/lib/rpc.ts`, `crates/desktop/ui/src/lib/terminal-history-types.ts` (temp shim), plus sibling `*.test.ts(x)` files | ALL Rust files (`crates/**/*.rs`), `crates/desktop/ui/src/rpc/bindings/*`, `crates/desktop/ui/src/routes/terminals.tsx`, `crates/desktop/ui/src/components/cloud/TerminalsList.tsx`, and do NOT create `TerminalHistoryList.tsx` (no `/terminals` History tab) | **Consumes** §5 & §7/§7.1 wire types (`SearchCategory`, `TerminalSearchHit`, `TerminalRecord`, `TerminalCommand`, `TerminalEvent`, `terminal_history_*` RPCs) and the Unified Library `LibrarySource` / `LibraryRow` interface (`crates/desktop/ui/src/components/library/librarySources.ts`). | Branches from `main` after `feat/unified-library` merges. Defines local TS interface shims (`// 234-TEMP(wire)`) in `crates/desktop/ui/src/lib/terminal-history-types.ts` mirroring §1/§4/§5/§7 verbatim so `tsc` and `vitest` pass before `just ts-desktop-from-fixtures`. Integrator swaps imports to `@/rpc/bindings/*` and deletes the shim. | Vitest tests for `terminalSource.ts` (`type: 'terminal'`, `sub: 'live' \| 'history'`, `useRows()`, `open(row)` → `/terminals/$id`, `terminal_history_list` row consumption) and `librarySources.ts` registration; `parseTheuthHref`/`routeOf`/`locatorLabel` on `theuth://terminals/<id>[#cmd-3\|#L42]`; `SearchPanel` `'terminals'` chip + hit navigation; `TerminalHistoryViewer` Transcript/Commands/Timeline tabs, unmarked fallback, echo-off redaction pill, pin/delete, remote-offline banner; `JobCard` history link when `terminal_id` is set. |
| **L6** | TUI & iOS consumers for `SearchCategory::Terminals` | `crates/desktop/src/ios_engine.rs`, `crates/tui/src/components/search_attach/state.rs`, `crates/tui/src/components/search_attach/ui.rs` | `crates/search/`, `crates/rpc-compose/`, `crates/agent/`, `crates/tools/`, `crates/desktop/ui/` | **Consumes** §5 (`SearchCategory::Terminals`, `SearchGroup::Terminals`, `TerminalSearchHit`). | Merges immediately after L3 (or branches from L3's seam commit) since exhaustive `match SearchCategory` requires the new enum variant from L3. | `cargo check -p tui` & `cargo test -p tui search_attach`; iOS engine search category list & `SearchGroup::Terminals` dispatch unit test. |

---

## 10. Integrator Merge Order & Post-Merge Checklist

Merge lanes strictly in this order to guarantee zero rebase churn and clean wire/TS generation:

1. **Merge L1** (`Cargo.toml`, `crates/agent/Cargo.toml`, `tools/terminal_history.rs`, `tools/journal.rs`, migration `0090`, `agent/store/terminals.rs`, `agent/store.rs`, `agent/durability/journal.rs`).
2. **Merge L2** (`tools/Cargo.toml`, `tools/lib.rs`, `tools/render.rs`, `tools/terminal_log.rs`, `tools/pty.rs`, `tools/jobs.rs`, `tools/shell.rs`, `cells/render.rs`). Remove any `// 234-MIRROR(L1|L2)` shim. Verify `cargo test -p tools` and `cargo test -p cells render`.
3. **Merge L3** (`search`, `surface`, `document`, `agent/{terminal_search,terminal_read,rpc_terminals,rpc_jobs/history,lib}.rs`, `rpc-compose/{search,api}.rs`). Remove `// 234-MIRROR(L3)`.
4. **Merge L6** (`desktop/src/ios_engine.rs`, `tui/src/components/search_attach/{state,ui}.rs`) — immediately restores workspace-wide exhaustiveness on `SearchCategory::Terminals`.
5. **Merge L4** (`tools/{osc_hooks,osc_segment,shell_registry}.rs`, `agent/{terminal_mesh,shells}.rs`, `agent/tests/terminal_mesh_sync.rs`). Remove `// 234-MIRROR(L4)` and wire the 4 explicit glue sites:
   - `crates/tools/src/lib.rs`: add `pub mod osc_hooks; pub mod osc_segment;`
   - `crates/tools/src/pty.rs`: call `osc_hooks::wrap_shell` in both `StartPty` (non-cell PTYs) and `OpenOwnerTerminal` whenever `terminals.history.shell_integration == true` (spawn-time env/wrapper only, never touching user dotfiles)
   - `crates/tools/src/terminal_log.rs`: feed `scan_marks` + `Input` + `Exit` into `osc_segment::CommandSegmenter` and emit `Journal::terminal_command`
   - `crates/agent/src/lib.rs`: add `pub mod terminal_mesh;` and pass `Arc::new(terminal_mesh::MeshTerminalFetcher::new(...))` to `rpc_terminals` and `TerminalReadTool`
6. **Regenerate wire & TypeScript bindings (Integrator only)**:
   - Run `just wire-schema-accept` (updates `crates/theuth/tests/fixtures/wire/{openrpc-v1.json,methods.json,surface-catalog.json,surface-catalog-compact.txt,client-auxiliary.json}`).
   - Run `just ts-desktop-from-fixtures` (updates `crates/desktop/ui/src/rpc/bindings/*`).
7. **Prerequisite & Merge L5** (Desktop UI): **ensure `feat/unified-library` is merged to `main` BEFORE L5 branches/merges.** Merge L5 (`components/library/terminalSource.ts` + 1-line registration in `components/library/librarySources.ts`, `/terminals/$id`, `JobsSheet`/`JobCard`, `SearchPanel`, `citations.ts`). Replace `// 234-TEMP(wire)` imports with `@/rpc/bindings/*` and delete `crates/desktop/ui/src/lib/terminal-history-types.ts`.
8. **Final verification**:
   - `cargo test -p search -p tools -p cells -p agent -p rpc-compose -p tui`
   - `cargo test -p theuth --test wire_schema_snapshot`
   - `cd crates/desktop/ui && bun run typecheck && bun test`
