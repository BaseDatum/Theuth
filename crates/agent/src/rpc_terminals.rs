//! Owner RPCs for terminal history (`TerminalHistoryApi`, design doc 232 §3.4 & contract §7),
//! remote fetch seam (`TerminalRemoteFetcher`), and periodic retention GC task.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use parking_lot::RwLock;
use rpc_core::{Server, ask, failed};
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use search::SearchPage;
use serde::{Deserialize, Serialize};
use tools::pty::Key;

use crate::store::Store;
use crate::terminal_search::TerminalSearchHit;

// ============================================================================
// 232-MIRROR(L3): Core domain types from contract §1 & §4 until L1 merges.
// Integrator deletes this block and imports `tools::terminal_history::*` and
// `crate::store::terminals::*` directly once L1 + L2 land.
// ============================================================================

/// Crockford Base32 alphabet for 26-char ULIDs (232-MIRROR(L3)).
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 26-char uppercase Crockford Base32 ULID: `^[0-9A-HJKMNP-TV-Z]{26}$`.
/// 48-bit unix-ms timestamp (big-endian) + 80-bit monotonic random.
// 232-MIRROR(L3)
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct TerminalRecordId(pub String);

impl TerminalRecordId {
    /// Mint a fresh, monotonic Crockford Base32 ULID.
    pub fn generate() -> Self {
        use std::sync::Mutex;
        static STATE: Mutex<(u64, u128)> = Mutex::new((0, 0));
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let rand_bits = u128::from_be_bytes(*uuid::Uuid::new_v4().as_bytes()) & ((1u128 << 80) - 1);
        let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let (ts, rand) = if now_ms > guard.0 {
            *guard = (now_ms, rand_bits);
            (now_ms, rand_bits)
        } else {
            let next_rand = guard.1.wrapping_add(1) & ((1u128 << 80) - 1);
            let next_ts = if next_rand == 0 {
                guard.0.saturating_add(1)
            } else {
                guard.0
            };
            *guard = (next_ts, next_rand);
            (next_ts, next_rand)
        };
        let value: u128 = (u128::from(ts & ((1u64 << 48) - 1)) << 80) | rand;
        let mut buf = [0u8; 26];
        for i in 0..26 {
            let shift = (25 - i) * 5;
            buf[i] = CROCKFORD[((value >> shift) & 0x1f) as usize];
        }
        Self(String::from_utf8(buf.to_vec()).expect("ascii crockford"))
    }

    /// Validate and wrap a 26-char Crockford Base32 ULID (rejects path chars, wrong length, I/L/O/U).
    pub fn parse(s: &str) -> Result<Self, String> {
        let bytes = s.as_bytes();
        if bytes.len() != 26 {
            return Err(format!(
                "invalid terminal record id {s:?}: expected 26 Crockford Base32 characters"
            ));
        }
        if !bytes.iter().all(|b| CROCKFORD.contains(b)) {
            return Err(format!(
                "invalid terminal record id {s:?}: must match ^[0-9A-HJKMNP-TV-Z]{{26}}$"
            ));
        }
        Ok(Self(s.to_owned()))
    }

    /// Borrow the ULID string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Canonical deep-link URI: `theuth://terminals/<ulid>`.
    pub fn href(&self) -> String {
        format!("theuth://terminals/{}", self.0)
    }
}

impl fmt::Display for TerminalRecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which kind of non-cell terminal this record represents.
// 232-MIRROR(L3)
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
    /// Wire and SQL string form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentPty => "agent_pty",
            Self::OwnerPty => "owner_pty",
            Self::ShellJob => "shell_job",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "agent_pty" => Some(Self::AgentPty),
            "owner_pty" => Some(Self::OwnerPty),
            "shell_job" => Some(Self::ShellJob),
            _ => None,
        }
    }
}

/// Lifecycle state of a recorded terminal.
// 232-MIRROR(L3)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    /// Process is still running.
    Running,
    /// Process exited cleanly or was stopped/timed out.
    Settled,
    /// Process was still running when the engine died and was recovered as lost on startup.
    Lost,
}

impl TerminalState {
    /// Wire and SQL string form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Settled => "settled",
            Self::Lost => "lost",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "running" => Some(Self::Running),
            "settled" => Some(Self::Settled),
            "lost" => Some(Self::Lost),
            _ => None,
        }
    }
}

/// Who produced an input event in `events.jsonl`.
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    /// The human owner typing via desktop/web/mobile/TUI viewer.
    Owner,
    /// An agent session acting via `send()`, `terminal_send`, `node_shell(input)`, or `shell()`.
    Session {
        /// Session id.
        id: SessionId,
        /// Engine hosting that session (`""` on a lone engine).
        engine: String,
    },
}

/// OSC 133 mark kind mirrored on `TerminalEvent::Mark`.
// 232-MIRROR(L3)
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
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalEvent {
    /// Human or agent input sent to the terminal.
    Input {
        /// Event timestamp, unix ms.
        at_ms: i64,
        /// Who sent the input.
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
    /// Terminal grid resized.
    Resize {
        /// Event timestamp, unix ms.
        at_ms: i64,
        /// Terminal rows.
        rows: u16,
        /// Terminal columns.
        cols: u16,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// Working directory changed (OSC 7 or `shell_cwd`).
    Cwd {
        /// Event timestamp, unix ms.
        at_ms: i64,
        /// New working directory.
        cwd: String,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// OSC 133 mark observed in output.
    Mark {
        /// Event timestamp, unix ms.
        at_ms: i64,
        /// Mark kind.
        kind: OscMarkKind,
        /// Exit code on `End` marks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// Terminal process settled or lost.
    Exit {
        /// Event timestamp, unix ms.
        at_ms: i64,
        /// Same spelling as `JobExit::to_string()` (`exited <n>` | `timeout` | `killed` | `lost`).
        exit: String,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
}

/// Canonical durable metadata row (`terminal_records` table).
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalRecord {
    /// Stable ULID identity.
    pub id: TerminalRecordId,
    /// Kind of recorded terminal.
    pub kind: TerminalKind,
    /// Mesh engine id where the process ran and where `<data_dir>/terminals/<id>/` lives (`""` on lone engine).
    pub engine: String,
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
    /// Lifecycle state.
    pub state: TerminalState,
    /// Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`); `None` while running.
    pub exit: Option<String>,
    /// Parsed numeric exit code when `exit` is `exited <n>`.
    pub exit_code: Option<i32>,
    /// Start timestamp, unix ms.
    pub started_ms: i64,
    /// Settlement timestamp, unix ms.
    pub ended_ms: Option<i64>,
    /// Terminal rows.
    pub rows: Option<u16>,
    /// Terminal columns.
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
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCommand {
    /// 26-char Crockford Base32 ULID primary key (single-column PK for `replica::attach`).
    pub id: String,
    /// Owning terminal record id.
    pub terminal_id: TerminalRecordId,
    /// 1-based command sequence number within this terminal.
    pub seq: u32,
    /// Scrubbed command text (between OSC 133 B and C, or fallback input line); `None` if unavailable.
    pub command_text: Option<String>,
    /// Working directory when the command ran (from OSC 7 or terminal `last_cwd`).
    pub cwd: Option<String>,
    /// Exit code from `OSC 133 ; D ; <code>`; `None` while running or if interrupted without D.
    pub exit_code: Option<i32>,
    /// Command start timestamp, unix ms.
    pub started_ms: i64,
    /// Command end timestamp, unix ms.
    pub ended_ms: Option<i64>,
    /// Byte span in `raw.log` (uncompressed logical offsets).
    pub raw_start: u64,
    /// End byte offset in `raw.log`.
    pub raw_end: Option<u64>,
    /// Byte span in `plain.txt`.
    pub plain_start: u64,
    /// End byte offset in `plain.txt`.
    pub plain_end: Option<u64>,
    /// Bounded scrubbed output preview (<= 2048 bytes, head+tail), replicated across the mesh.
    pub output_preview: String,
}

/// Config under `config.yaml` key `terminals:`.
// 232-MIRROR(L3)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TerminalsConfig {
    /// Terminal history configuration.
    pub history: TerminalHistoryConfig,
}

/// Config under `config.yaml` key `terminals.history:`.
// 232-MIRROR(L3)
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

/// Enforced at every SQL query and FTS5 join.
// 232-MIRROR(L3)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityScope {
    /// Owner UI / owner RPCs: all terminals visible.
    Owner,
    /// Agent tools (`search()`, `terminal_read`): only `agent_visible = 1`.
    Agent,
}

/// Cursor for keyset pagination over terminal history.
// 232-MIRROR(L3)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCursor {
    /// Last returned record's start time, unix ms.
    pub started_ms: i64,
    /// Last returned record's ULID, breaking ties.
    pub id: TerminalRecordId,
}

/// Filter parameters for `terminal_history_list`.
// 232-MIRROR(L3)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListFilter {
    /// Restrict to one terminal kind.
    #[serde(default)]
    pub kind: Option<TerminalKind>,
    /// Restrict to one mesh engine id.
    #[serde(default)]
    pub engine: Option<String>,
    /// Restrict to one owning session.
    #[serde(default)]
    pub session_id: Option<SessionId>,
    /// Restrict to one lifecycle state.
    #[serde(default)]
    pub state: Option<TerminalState>,
    /// Only pinned terminals.
    #[serde(default)]
    pub pinned_only: bool,
    /// Only agent-visible terminals.
    #[serde(default)]
    pub agent_visible_only: bool,
    /// Optional substring or FTS query filter.
    #[serde(default)]
    pub query: Option<String>,
    /// Exclusive pagination cursor (`started_ms DESC, id DESC`).
    #[serde(default)]
    pub before: Option<TerminalCursor>,
    /// Max records to return.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Paginated reply of `terminal_history_list`.
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListPage {
    /// Matching terminal records, newest first.
    pub records: Vec<TerminalRecord>,
    /// Pass as `before` to fetch the next page.
    pub next_cursor: Option<TerminalCursor>,
    /// More matching records exist beyond this page.
    pub has_more: bool,
}

/// Which transcript byte stream to read.
// 232-MIRROR(L3)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ReadStream {
    /// Rendered plain text (`plain.txt`).
    #[default]
    Plain,
    /// Raw ANSI byte stream (`raw.log` or `raw.log.zst`).
    Raw,
}

/// Paged read parameters shared by store reads and `terminal_history_read`.
// 232-MIRROR(L3)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPageReq {
    /// Stream to read (`plain` or `raw`).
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

/// One paged slice of a terminal transcript.
// 232-MIRROR(L3)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPage {
    /// Scrubbed UTF-8 slice.
    pub text: String,
    /// Inclusive byte offset in the stream.
    pub start: u64,
    /// Exclusive byte offset in the stream.
    pub end: u64,
    /// Total stream bytes available.
    pub total_bytes: u64,
    /// True if this page reaches the end of the stream.
    pub eof: bool,
    /// Cumulative bytes truncated from the middle of the transcript.
    pub truncated_middle_bytes: u64,
    /// True if served from replicated `plain_summary` because owning engine was offline.
    pub partial_remote_offline: bool,
    /// Optional human-readable notice (e.g. offline degradation or truncation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Result of one global terminal history retention GC pass.
// 232-MIRROR(L3)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalGcReport {
    /// Number of unpinned settled/lost terminals evicted.
    pub evicted_count: u64,
    /// Disk bytes reclaimed.
    pub freed_bytes: u64,
    /// Remaining disk bytes across local terminals.
    pub remaining_bytes: u64,
    /// True if pinned and/or running terminals alone exceed `max_total_bytes`.
    pub over_cap_pinned_or_running: bool,
}

/// Store seam so L3 compiles and tests standalone before L1 merges `Store::terminal_*`.
// 232-MIRROR(L3)
#[async_trait]
pub trait TerminalStoreBackend: Send + Sync {
    /// Local mesh engine id (`""` on a lone engine).
    fn engine(&self) -> &str;

    /// Fetch one terminal record respecting `scope`.
    async fn terminal_get(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Option<TerminalRecord>>;

    /// Look up the terminal record id for `(session, job_id)`.
    async fn terminal_id_for_job(
        &self,
        session: SessionId,
        job_id: &str,
    ) -> anyhow::Result<Option<TerminalRecordId>>;

    /// Keyset-paginated listing respecting `scope`.
    async fn terminal_list(
        &self,
        filter: &TerminalListFilter,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalListPage>;

    /// Full-text search respecting `scope`.
    async fn terminal_search(
        &self,
        query: &str,
        limit: u32,
        scope: VisibilityScope,
    ) -> anyhow::Result<SearchPage<TerminalSearchHit>>;

    /// Read one scrubbed transcript page respecting `scope`.
    async fn terminal_read_page(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        req: &TerminalReadPageReq,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage>;

    /// Read paged `events.jsonl` entries respecting `scope`.
    async fn terminal_read_events(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)>;

    /// Read segmented OSC 133 commands for `id` respecting `scope`.
    async fn terminal_commands(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Vec<TerminalCommand>>;

    /// Pin or unpin a terminal record.
    async fn terminal_pin(
        &self,
        id: &TerminalRecordId,
        pinned: bool,
    ) -> anyhow::Result<Option<TerminalRecord>>;

    /// Delete a terminal record and its local files.
    async fn terminal_delete(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
    ) -> anyhow::Result<bool>;

    /// Run one retention GC pass under `max_total_bytes`.
    async fn terminal_gc(
        &self,
        data_dir: &Path,
        max_total_bytes: u64,
    ) -> anyhow::Result<TerminalGcReport>;

    /// Transition stale local `running` rows to `lost` on startup.
    async fn terminal_recover_running_on_startup(&self) -> anyhow::Result<Vec<TerminalRecordId>>;
}

/// Adapter backed by `crate::store::Store` (stubbed until L1 lands `Store::terminal_*`).
// 232-MIRROR(L3)
pub struct StoreTerminalBackend {
    store: Store,
}

impl StoreTerminalBackend {
    /// Wrap the durable store handle.
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl TerminalStoreBackend for StoreTerminalBackend {
    fn engine(&self) -> &str {
        self.store.engine()
    }

    async fn terminal_get(
        &self,
        _id: &TerminalRecordId,
        _scope: VisibilityScope,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_get(id, scope).await`.
        Ok(None)
    }

    async fn terminal_id_for_job(
        &self,
        _session: SessionId,
        _job_id: &str,
    ) -> anyhow::Result<Option<TerminalRecordId>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_id_for_job(session, job_id).await`.
        Ok(None)
    }

    async fn terminal_list(
        &self,
        _filter: &TerminalListFilter,
        _scope: VisibilityScope,
    ) -> anyhow::Result<TerminalListPage> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_list(filter, scope).await`.
        Ok(TerminalListPage {
            records: Vec::new(),
            next_cursor: None,
            has_more: false,
        })
    }

    async fn terminal_search(
        &self,
        _query: &str,
        limit: u32,
        _scope: VisibilityScope,
    ) -> anyhow::Result<SearchPage<TerminalSearchHit>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_search(query, limit, scope).await`.
        Ok(SearchPage::ready(Vec::new(), limit))
    }

    async fn terminal_read_page(
        &self,
        _data_dir: &Path,
        _id: &TerminalRecordId,
        _req: &TerminalReadPageReq,
        _scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_read_page(data_dir, id, req, scope).await`.
        anyhow::bail!("terminal not found")
    }

    async fn terminal_read_events(
        &self,
        _data_dir: &Path,
        _id: &TerminalRecordId,
        _after_index: Option<u64>,
        _limit: Option<u32>,
        _scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_read_events(data_dir, id, after_index, limit, scope).await`.
        anyhow::bail!("terminal not found")
    }

    async fn terminal_commands(
        &self,
        _id: &TerminalRecordId,
        _scope: VisibilityScope,
    ) -> anyhow::Result<Vec<TerminalCommand>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_commands(id, scope).await`.
        Ok(Vec::new())
    }

    async fn terminal_pin(
        &self,
        _id: &TerminalRecordId,
        _pinned: bool,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_pin(id, pinned).await`.
        Ok(None)
    }

    async fn terminal_delete(
        &self,
        _data_dir: &Path,
        _id: &TerminalRecordId,
    ) -> anyhow::Result<bool> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_delete(data_dir, id).await`.
        Ok(false)
    }

    async fn terminal_gc(
        &self,
        _data_dir: &Path,
        _max_total_bytes: u64,
    ) -> anyhow::Result<TerminalGcReport> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_gc(data_dir, max_total_bytes).await`.
        Ok(TerminalGcReport::default())
    }

    async fn terminal_recover_running_on_startup(&self) -> anyhow::Result<Vec<TerminalRecordId>> {
        // 232-MIRROR(L3): Integrator wires `self.store.terminal_recover_running_on_startup().await`.
        Ok(Vec::new())
    }
}

// ============================================================================
// Contract §7: Owner RPC wire types, TerminalRemoteFetcher seam, and API trait
// ============================================================================

/// Request payload for `terminal_history_read`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalHistoryReadReq {
    /// Target terminal record id.
    pub id: TerminalRecordId,
    /// Stream, byte offset, limit, command_seq, and grep options.
    #[serde(flatten)]
    #[cfg_attr(feature = "ts", ts(flatten))]
    pub page: TerminalReadPageReq,
    /// Internal mesh forwarding flag: when true (forwarded from remote `terminal_read` tool),
    /// owning engine enforces `VisibilityScope::Agent`. Owner clients leave false/omitted.
    #[serde(default)]
    pub agent_scope: bool,
}

/// Reply payload for `terminal_history_events`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalHistoryEventsResp {
    /// Target terminal record id.
    pub id: TerminalRecordId,
    /// Returned events in chronological order.
    pub events: Vec<TerminalEvent>,
    /// Pass as `after_index` to read subsequent events.
    pub next_index: u64,
    /// True once the end of `events.jsonl` was reached.
    pub eof: bool,
    /// True if the owning engine was unreachable so remote events could not be fetched.
    pub partial_remote_offline: bool,
}

/// Remote fetch seam implemented by L4 (`crates/agent/src/terminal_mesh.rs`) over `ALPN_RPC`.
#[async_trait]
pub trait TerminalRemoteFetcher: Send + Sync {
    /// Fetch a transcript page from `engine`.
    async fn read_remote_page(
        &self,
        engine: &str,
        req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, String>;

    /// Fetch paged events from `engine`.
    async fn read_remote_events(
        &self,
        engine: &str,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, String>;

    /// Delete a terminal's on-disk directory on `engine`.
    async fn delete_remote(
        &self,
        engine: &str,
        id: &TerminalRecordId,
    ) -> Result<bool, String>;
}

/// Default offline fetcher shipped by L3 until Integrator wires L4's `MeshTerminalFetcher`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopRemoteFetcher;

#[async_trait]
impl TerminalRemoteFetcher for NoopRemoteFetcher {
    async fn read_remote_page(
        &self,
        _engine: &str,
        _req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, String> {
        Err("remote engine offline".to_owned())
    }

    async fn read_remote_events(
        &self,
        _engine: &str,
        _id: &TerminalRecordId,
        _after_index: Option<u64>,
        _limit: Option<u32>,
        _agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, String> {
        Err("remote engine offline".to_owned())
    }

    async fn delete_remote(
        &self,
        _engine: &str,
        _id: &TerminalRecordId,
    ) -> Result<bool, String> {
        Err("remote engine offline".to_owned())
    }
}

fn remote_fetcher_slot() -> &'static RwLock<Arc<dyn TerminalRemoteFetcher>> {
    static SLOT: OnceLock<RwLock<Arc<dyn TerminalRemoteFetcher>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(NoopRemoteFetcher)))
}

/// Install the process-wide remote transcript fetcher (wired to L4's `MeshTerminalFetcher` at integration).
pub fn install_remote_fetcher(fetcher: Arc<dyn TerminalRemoteFetcher>) {
    *remote_fetcher_slot().write() = fetcher;
}

/// Return the currently installed remote transcript fetcher (defaults to [`NoopRemoteFetcher`]).
pub fn remote_fetcher() -> Arc<dyn TerminalRemoteFetcher> {
    remote_fetcher_slot().read().clone()
}

/// True when `record_engine` resides on another mesh engine than `local_engine`.
pub(crate) fn is_remote(record_engine: &str, local_engine: &str) -> bool {
    !record_engine.is_empty() && record_engine != local_engine
}

/// Owner-only terminal history RPC methods (design doc 232 §3.4).
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TerminalHistoryApi {
    /// Cursor-paginated list of recorded terminals (owner sees all, including private owner PTYs).
    #[method(name = "terminal_history_list", with_extensions)]
    async fn terminal_history_list(&self, filter: TerminalListFilter)
    -> RpcResult<TerminalListPage>;

    /// Full metadata for one recorded terminal by ULID.
    #[method(name = "terminal_history_get", with_extensions)]
    async fn terminal_history_get(&self, id: TerminalRecordId) -> RpcResult<TerminalRecord>;

    /// Paged scrubbed transcript read (`plain` or `raw`); forwards over `ALPN_RPC` when remote
    /// and degrades to replicated `plain_summary` if the owning engine is offline.
    #[method(name = "terminal_history_read", with_extensions)]
    async fn terminal_history_read(&self, req: TerminalHistoryReadReq)
    -> RpcResult<TerminalReadPage>;

    /// Paged actor-attributed `events.jsonl` reader; forwards over `ALPN_RPC` when remote.
    #[method(name = "terminal_history_events", with_extensions)]
    async fn terminal_history_events(
        &self,
        id: TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: Option<bool>,
    ) -> RpcResult<TerminalHistoryEventsResp>;

    /// Segmented OSC 133 commands for a recorded terminal (available offline via replica).
    #[method(name = "terminal_history_commands", with_extensions)]
    async fn terminal_history_commands(
        &self,
        id: TerminalRecordId,
    ) -> RpcResult<Vec<TerminalCommand>>;

    /// Toggle pin exemption from global retention eviction.
    #[method(name = "terminal_history_pin", with_extensions)]
    async fn terminal_history_pin(
        &self,
        id: TerminalRecordId,
        pinned: bool,
    ) -> RpcResult<TerminalRecord>;

    /// Delete a terminal record and its on-disk files (best-effort remote file delete when remote).
    #[method(name = "terminal_history_delete", with_extensions)]
    async fn terminal_history_delete(&self, id: TerminalRecordId) -> RpcResult<bool>;
}

/// Build a backend over `store` (uses the test override when installed under `test-support`).
// 232-MIRROR(L3)
pub(crate) fn backend_for(store: Store) -> Arc<dyn TerminalStoreBackend> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(overridden) = test_backend_slot().read().clone() {
        return overridden;
    }
    Arc::new(StoreTerminalBackend::new(store))
}

#[cfg(any(test, feature = "test-support"))]
fn test_backend_slot() -> &'static RwLock<Option<Arc<dyn TerminalStoreBackend>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn TerminalStoreBackend>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Install or clear an in-memory [`TerminalStoreBackend`] override for integration tests before L1 merges.
// 232-MIRROR(L3)
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_terminal_backend(backend: Option<Arc<dyn TerminalStoreBackend>>) {
    *test_backend_slot().write() = backend;
}

async fn store_backend() -> RpcResult<Arc<dyn TerminalStoreBackend>> {
    let store = ask::<crate::Agents, _>(crate::AGENT_ACTOR, crate::DurableStore).await?;
    Ok(backend_for(store))
}

#[async_trait]
impl TerminalHistoryApiServer for Server {
    async fn terminal_history_list(
        &self,
        ext: &Extensions,
        filter: TerminalListFilter,
    ) -> RpcResult<TerminalListPage> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_list(backend.as_ref(), &filter).await.map_err(failed)
    }

    async fn terminal_history_get(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<TerminalRecord> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_get(backend.as_ref(), &id).await.map_err(failed)
    }

    async fn terminal_history_read(
        &self,
        ext: &Extensions,
        req: TerminalHistoryReadReq,
    ) -> RpcResult<TerminalReadPage> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_read(backend.as_ref(), fetcher.as_ref(), &self.rt.data_dir, &req)
            .await
            .map_err(failed)
    }

    async fn terminal_history_events(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: Option<bool>,
    ) -> RpcResult<TerminalHistoryEventsResp> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_events(
            backend.as_ref(),
            fetcher.as_ref(),
            &self.rt.data_dir,
            &id,
            after_index,
            limit,
            agent_scope.unwrap_or(false),
        )
        .await
        .map_err(failed)
    }

    async fn terminal_history_commands(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<Vec<TerminalCommand>> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_commands(backend.as_ref(), &id).await.map_err(failed)
    }

    async fn terminal_history_pin(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
        pinned: bool,
    ) -> RpcResult<TerminalRecord> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_pin(backend.as_ref(), &id, pinned).await.map_err(failed)
    }

    async fn terminal_history_delete(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<bool> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_delete(backend.as_ref(), fetcher.as_ref(), &self.rt.data_dir, &id)
            .await
            .map_err(failed)
    }
}

/// Build this domain's RPC module.
pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        TerminalHistoryApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("agent RPC descriptors")
}

// ============================================================================
// Pure handler logic (shared between RPC server, terminal_read, and unit tests)
// ============================================================================

pub(crate) async fn handle_list(
    backend: &dyn TerminalStoreBackend,
    filter: &TerminalListFilter,
) -> Result<TerminalListPage, String> {
    backend
        .terminal_list(filter, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn handle_get(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
) -> Result<TerminalRecord, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())
}

pub(crate) async fn handle_read(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    req: &TerminalHistoryReadReq,
) -> Result<TerminalReadPage, String> {
    let id = TerminalRecordId::parse(req.id.as_str())?;
    let scope = if req.agent_scope {
        VisibilityScope::Agent
    } else {
        VisibilityScope::Owner
    };
    let rec = backend
        .terminal_get(&id, scope)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;

    if is_remote(&rec.engine, backend.engine()) {
        let mut fwd = req.clone();
        fwd.id = id.clone();
        match fetcher.read_remote_page(&rec.engine, &fwd).await {
            Ok(page) => Ok(page),
            Err(_) => {
                let commands = backend
                    .terminal_commands(&id, scope)
                    .await
                    .unwrap_or_default();
                Ok(fallback_read_page_from_summary(&rec, &commands, &req.page))
            }
        }
    } else {
        backend
            .terminal_read_page(data_dir, &id, &req.page, scope)
            .await
            .map_err(|e| e.to_string())
    }
}

pub(crate) async fn handle_events(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    id: &TerminalRecordId,
    after_index: Option<u64>,
    limit: Option<u32>,
    agent_scope: bool,
) -> Result<TerminalHistoryEventsResp, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    let scope = if agent_scope {
        VisibilityScope::Agent
    } else {
        VisibilityScope::Owner
    };
    let rec = backend
        .terminal_get(&id, scope)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;

    if is_remote(&rec.engine, backend.engine()) {
        match fetcher
            .read_remote_events(&rec.engine, &id, after_index, limit, agent_scope)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(_) => Ok(TerminalHistoryEventsResp {
                id,
                events: Vec::new(),
                next_index: after_index.unwrap_or(0),
                eof: true,
                partial_remote_offline: true,
            }),
        }
    } else {
        let (events, next_index, eof) = backend
            .terminal_read_events(data_dir, &id, after_index, limit, scope)
            .await
            .map_err(|e| e.to_string())?;
        Ok(TerminalHistoryEventsResp {
            id,
            events,
            next_index,
            eof,
            partial_remote_offline: false,
        })
    }
}

pub(crate) async fn handle_commands(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
) -> Result<Vec<TerminalCommand>, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    let _ = backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;
    backend
        .terminal_commands(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn handle_pin(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
    pinned: bool,
) -> Result<TerminalRecord, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    backend
        .terminal_pin(&id, pinned)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())
}

pub(crate) async fn handle_delete(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    id: &TerminalRecordId,
) -> Result<bool, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    if let Some(rec) = backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        && is_remote(&rec.engine, backend.engine())
    {
        if let Err(err) = fetcher.delete_remote(&rec.engine, &id).await {
            tracing::warn!(
                terminal_id = %id,
                engine = %rec.engine,
                error = %err,
                "remote terminal file delete failed; deleting replicated metadata locally"
            );
        }
    }
    backend
        .terminal_delete(data_dir, &id)
        .await
        .map_err(|e| e.to_string())
}

/// Degrade gracefully to replicated `plain_summary` (or replicated `TerminalCommand.output_preview`
/// when `command_seq` is requested) if the owning engine is unreachable.
pub(crate) fn fallback_read_page_from_summary(
    rec: &TerminalRecord,
    commands: &[TerminalCommand],
    req: &TerminalReadPageReq,
) -> TerminalReadPage {
    let source_text: &str = match req.command_seq {
        Some(seq) => commands
            .iter()
            .find(|c| c.seq == seq)
            .map(|c| c.output_preview.as_str())
            .unwrap_or(""),
        None => rec.plain_summary.as_str(),
    };
    let mut page = slice_text_page(
        source_text,
        req.offset,
        req.limit,
        req.grep.as_deref(),
        rec.raw_truncated_bytes,
    );
    page.partial_remote_offline = true;
    page.notice = Some(format!(
        "owning engine {} is offline; showing replicated summary",
        rec.engine
    ));
    page
}

/// Slice UTF-8 text into a scrubbed [`TerminalReadPage`] (tail when `offset` is `None`,
/// optional case-insensitive substring or `/regex/` line filter).
pub(crate) fn slice_text_page(
    source: &str,
    offset: Option<u64>,
    limit: Option<u32>,
    grep: Option<&str>,
    truncated_middle_bytes: u64,
) -> TerminalReadPage {
    let limit = u64::from(limit.unwrap_or(16 * 1024).clamp(1, 64 * 1024));
    let filtered = match grep.filter(|g| !g.is_empty()) {
        Some(pattern) => filter_lines(source, pattern),
        None => source.to_owned(),
    };
    let bytes = filtered.as_bytes();
    let total = bytes.len() as u64;
    let start = offset
        .unwrap_or_else(|| total.saturating_sub(limit))
        .min(total);
    let end = start.saturating_add(limit).min(total);
    let mut lo = start as usize;
    let mut hi = (end as usize).min(bytes.len());
    while lo < bytes.len() && !filtered.is_char_boundary(lo) {
        lo += 1;
    }
    hi = hi.max(lo);
    while hi > lo && !filtered.is_char_boundary(hi) {
        hi -= 1;
    }
    let text = tools::secrets::redact(&filtered[lo..hi]).into_owned();
    TerminalReadPage {
        text,
        start: lo as u64,
        end: hi as u64,
        total_bytes: total,
        eof: hi as u64 >= total,
        truncated_middle_bytes,
        partial_remote_offline: false,
        notice: None,
    }
}

/// Filter lines by case-insensitive substring or `/regex/` (with 1-based line numbers).
pub(crate) fn filter_lines(text: &str, pattern: &str) -> String {
    let regex = pattern
        .strip_prefix('/')
        .and_then(|s| s.strip_suffix('/'))
        .filter(|inner| !inner.is_empty())
        .and_then(|inner| regex::Regex::new(inner).ok());
    let needle_lower = pattern.to_lowercase();
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        let matched = match &regex {
            Some(re) => re.is_match(line),
            None => line.to_lowercase().contains(&needle_lower),
        };
        if matched {
            use std::fmt::Write as _;
            let _ = writeln!(out, "{}: {line}", idx + 1);
        }
    }
    out
}

// ============================================================================
// Background retention GC & startup recovery task (design doc 232 §2.1 & §2.7)
// ============================================================================

/// Startup delay before the first global retention GC pass (30 s per design §2.7).
const GC_STARTUP_DELAY: Duration = Duration::from_secs(30);
/// Periodic interval between global retention GC passes (5 min per design §2.7).
const GC_INTERVAL: Duration = Duration::from_secs(300);

/// Run one retention GC pass and return its report.
pub async fn run_gc_once(
    backend: &dyn TerminalStoreBackend,
    data_dir: &Path,
    max_total_bytes: u64,
) -> anyhow::Result<TerminalGcReport> {
    if max_total_bytes == 0 {
        return Ok(TerminalGcReport::default());
    }
    backend.terminal_gc(data_dir, max_total_bytes).await
}

/// Spawn startup `Running -> Lost` recovery and periodic global retention GC (30 s after startup,
/// then every 5 minutes) until `rt.shutdown` cancels.
pub fn start_gc_task(rt: Runtime, backend: Arc<dyn TerminalStoreBackend>) {
    let cfg = rt
        .section::<TerminalsConfig>("terminals")
        .unwrap_or_default();
    let data_dir: PathBuf = rt.data_dir.clone();
    tokio::spawn(async move {
        // Recover any local `running` rows left behind by a prior crash.
        match backend.terminal_recover_running_on_startup().await {
            Ok(ids) if !ids.is_empty() => {
                tracing::info!(
                    count = ids.len(),
                    "recovered stale running terminal records as lost"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "terminal history startup recovery failed");
            }
        }

        if !cfg.history.enabled || cfg.history.max_total_bytes == 0 {
            return;
        }
        let max_total_bytes = cfg.history.max_total_bytes;

        tokio::select! {
            _ = rt.shutdown.cancelled() => return,
            _ = tokio::time::sleep(GC_STARTUP_DELAY) => {}
        }

        let mut warned_over_cap = false;
        loop {
            match run_gc_once(backend.as_ref(), &data_dir, max_total_bytes).await {
                Ok(report) => {
                    if report.evicted_count > 0 {
                        tracing::info!(
                            evicted = report.evicted_count,
                            freed_bytes = report.freed_bytes,
                            remaining_bytes = report.remaining_bytes,
                            "terminal history retention GC reclaimed disk space"
                        );
                    }
                    if report.over_cap_pinned_or_running && !warned_over_cap {
                        tracing::warn!(
                            remaining_bytes = report.remaining_bytes,
                            cap_bytes = max_total_bytes,
                            "terminal history pinned/running records exceed max_total_bytes; refusing to evict them"
                        );
                        warned_over_cap = true;
                    } else if !report.over_cap_pinned_or_running {
                        warned_over_cap = false;
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "terminal history retention GC failed");
                }
            }

            tokio::select! {
                _ = rt.shutdown.cancelled() => return,
                _ = tokio::time::sleep(GC_INTERVAL) => {}
            }
        }
    });
}

// ============================================================================
// In-memory fake backend for standalone L3 tests (232-MIRROR(L3))
// ============================================================================

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use parking_lot::Mutex;
    use search::{MatchRange, SearchPage};
    use std::collections::HashMap;

    #[derive(Default)]
    struct Inner {
        records: HashMap<TerminalRecordId, TerminalRecord>,
        plain: HashMap<TerminalRecordId, String>,
        raw: HashMap<TerminalRecordId, String>,
        commands: HashMap<TerminalRecordId, Vec<TerminalCommand>>,
        events: HashMap<TerminalRecordId, Vec<TerminalEvent>>,
    }

    /// In-memory fake store backend used by L3 standalone tests and `rpc-compose` search tests.
    // 232-MIRROR(L3)
    pub struct FakeTerminalStore {
        engine: String,
        inner: Mutex<Inner>,
    }

    impl FakeTerminalStore {
        /// Create an empty fake store belonging to `engine`.
        pub fn new(engine: impl Into<String>) -> Self {
            Self {
                engine: engine.into(),
                inner: Mutex::new(Inner::default()),
            }
        }

        /// Insert a recorded terminal with its plain/raw transcripts, commands, and events.
        pub fn insert(
            &self,
            rec: TerminalRecord,
            plain: impl Into<String>,
            raw: impl Into<String>,
            commands: Vec<TerminalCommand>,
            events: Vec<TerminalEvent>,
        ) {
            let mut g = self.inner.lock();
            let id = rec.id.clone();
            g.records.insert(id.clone(), rec);
            g.plain.insert(id.clone(), plain.into());
            g.raw.insert(id.clone(), raw.into());
            g.commands.insert(id.clone(), commands);
            g.events.insert(id, events);
        }

        /// Inspect a stored record directly (bypasses scope checks).
        pub fn record(&self, id: &TerminalRecordId) -> Option<TerminalRecord> {
            self.inner.lock().records.get(id).cloned()
        }
    }

    fn visible(rec: &TerminalRecord, scope: VisibilityScope) -> bool {
        match scope {
            VisibilityScope::Owner => true,
            VisibilityScope::Agent => rec.agent_visible,
        }
    }

    #[async_trait]
    impl TerminalStoreBackend for FakeTerminalStore {
        fn engine(&self) -> &str {
            &self.engine
        }

        async fn terminal_get(
            &self,
            id: &TerminalRecordId,
            scope: VisibilityScope,
        ) -> anyhow::Result<Option<TerminalRecord>> {
            let g = self.inner.lock();
            Ok(g.records.get(id).filter(|r| visible(r, scope)).cloned())
        }

        async fn terminal_id_for_job(
            &self,
            session: SessionId,
            job_id: &str,
        ) -> anyhow::Result<Option<TerminalRecordId>> {
            let g = self.inner.lock();
            let mut matches: Vec<&TerminalRecord> = g
                .records
                .values()
                .filter(|r| r.session_id == Some(session) && r.job_id.as_deref() == Some(job_id))
                .collect();
            matches.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then_with(|| b.id.cmp(&a.id)));
            Ok(matches.first().map(|r| r.id.clone()))
        }

        async fn terminal_list(
            &self,
            filter: &TerminalListFilter,
            scope: VisibilityScope,
        ) -> anyhow::Result<TerminalListPage> {
            let g = self.inner.lock();
            let mut rows: Vec<TerminalRecord> = g
                .records
                .values()
                .filter(|r| visible(r, scope))
                .filter(|r| filter.kind.is_none_or(|k| r.kind == k))
                .filter(|r| filter.engine.as_deref().is_none_or(|e| r.engine == e))
                .filter(|r| filter.session_id.is_none_or(|s| r.session_id == Some(s)))
                .filter(|r| filter.state.is_none_or(|st| r.state == st))
                .filter(|r| !filter.pinned_only || r.pinned)
                .filter(|r| !filter.agent_visible_only || r.agent_visible)
                .filter(|r| {
                    filter.query.as_deref().is_none_or(|q| {
                        let ql = q.to_lowercase();
                        r.command.to_lowercase().contains(&ql)
                            || r.plain_summary.to_lowercase().contains(&ql)
                            || r.name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(&ql))
                    })
                })
                .filter(|r| {
                    filter.before.as_ref().is_none_or(|cur| {
                        (r.started_ms, r.id.as_str()) < (cur.started_ms, cur.id.as_str())
                    })
                })
                .cloned()
                .collect();
            rows.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then_with(|| b.id.cmp(&a.id)));
            let lim = filter.limit.unwrap_or(50).clamp(1, 200) as usize;
            let has_more = rows.len() > lim;
            rows.truncate(lim);
            let next_cursor = has_more.then(|| {
                let last = rows.last().expect("has_more implies non-empty");
                TerminalCursor {
                    started_ms: last.started_ms,
                    id: last.id.clone(),
                }
            });
            Ok(TerminalListPage {
                records: rows,
                next_cursor,
                has_more,
            })
        }

        async fn terminal_search(
            &self,
            query: &str,
            limit: u32,
            scope: VisibilityScope,
        ) -> anyhow::Result<SearchPage<TerminalSearchHit>> {
            let g = self.inner.lock();
            let ql = query.trim().to_lowercase();
            let mut hits = Vec::new();
            for rec in g.records.values().filter(|r| visible(r, scope)) {
                let plain = g
                    .plain
                    .get(&rec.id)
                    .map(String::as_str)
                    .unwrap_or(rec.plain_summary.as_str());
                let cmds = g.commands.get(&rec.id).map(Vec::as_slice).unwrap_or(&[]);
                let matched_cmd = cmds.iter().find(|c| {
                    c.command_text
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&ql))
                        || c.output_preview.to_lowercase().contains(&ql)
                });
                let haystack = if let Some(cmd) = matched_cmd {
                    if cmd
                        .output_preview
                        .to_lowercase()
                        .contains(&ql)
                    {
                        cmd.output_preview.as_str()
                    } else {
                        cmd.command_text.as_deref().unwrap_or("")
                    }
                } else if plain.to_lowercase().contains(&ql) {
                    plain
                } else if rec.command.to_lowercase().contains(&ql) {
                    rec.command.as_str()
                } else {
                    continue;
                };
                let start_byte = haystack.to_lowercase().find(&ql).unwrap_or(0);
                let start_char = haystack[..start_byte].chars().count() as u32;
                let end_char = start_char + query.trim().chars().count() as u32;
                let command_seq = matched_cmd.map(|c| c.seq);
                let href = match command_seq {
                    Some(seq) => format!("{}#cmd-{seq}", rec.id.href()),
                    None => rec.id.href(),
                };
                hits.push(TerminalSearchHit {
                    id: rec.id.clone(),
                    href,
                    kind: rec.kind,
                    engine: rec.engine.clone(),
                    session_id: rec.session_id,
                    name: rec.name.clone(),
                    command: rec.command.clone(),
                    cwd: rec.cwd.clone(),
                    state: rec.state,
                    exit: rec.exit.clone(),
                    started_ms: rec.started_ms,
                    ended_ms: rec.ended_ms,
                    pinned: rec.pinned,
                    agent_visible: rec.agent_visible,
                    command_seq,
                    is_local_transcript: !is_remote(&rec.engine, &self.engine),
                    snippet: haystack.to_owned(),
                    ranges: vec![MatchRange {
                        start: start_char,
                        end: end_char,
                    }],
                });
            }
            hits.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then_with(|| b.id.cmp(&a.id)));
            Ok(SearchPage::ready(hits, limit))
        }

        async fn terminal_read_page(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
            req: &TerminalReadPageReq,
            scope: VisibilityScope,
        ) -> anyhow::Result<TerminalReadPage> {
            let g = self.inner.lock();
            let rec = g
                .records
                .get(id)
                .filter(|r| visible(r, scope))
                .ok_or_else(|| anyhow::anyhow!("terminal not found"))?;
            let full = match req.stream {
                ReadStream::Plain => g
                    .plain
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or(rec.plain_summary.as_str()),
                ReadStream::Raw => g.raw.get(id).map(String::as_str).unwrap_or(""),
            };
            let slice = if let Some(seq) = req.command_seq {
                let cmd = g
                    .commands
                    .get(id)
                    .and_then(|cs| cs.iter().find(|c| c.seq == seq))
                    .ok_or_else(|| anyhow::anyhow!("command #{seq} not found"))?;
                let (s, e) = match req.stream {
                    ReadStream::Plain => (
                        cmd.plain_start as usize,
                        cmd.plain_end.unwrap_or(full.len() as u64) as usize,
                    ),
                    ReadStream::Raw => (
                        cmd.raw_start as usize,
                        cmd.raw_end.unwrap_or(full.len() as u64) as usize,
                    ),
                };
                let s = s.min(full.len());
                let e = e.min(full.len()).max(s);
                &full[s..e]
            } else {
                full
            };
            Ok(slice_text_page(
                slice,
                req.offset,
                req.limit,
                req.grep.as_deref(),
                rec.raw_truncated_bytes,
            ))
        }

        async fn terminal_read_events(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
            after_index: Option<u64>,
            limit: Option<u32>,
            scope: VisibilityScope,
        ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
            let g = self.inner.lock();
            if !g.records.get(id).is_some_and(|r| visible(r, scope)) {
                anyhow::bail!("terminal not found");
            }
            let all = g.events.get(id).map(Vec::as_slice).unwrap_or(&[]);
            let start = after_index.unwrap_or(0) as usize;
            let lim = limit.unwrap_or(100).clamp(1, 500) as usize;
            if start >= all.len() {
                return Ok((Vec::new(), all.len() as u64, true));
            }
            let end = (start + lim).min(all.len());
            Ok((all[start..end].to_vec(), end as u64, end >= all.len()))
        }

        async fn terminal_commands(
            &self,
            id: &TerminalRecordId,
            scope: VisibilityScope,
        ) -> anyhow::Result<Vec<TerminalCommand>> {
            let g = self.inner.lock();
            if !g.records.get(id).is_some_and(|r| visible(r, scope)) {
                return Ok(Vec::new());
            }
            Ok(g.commands.get(id).cloned().unwrap_or_default())
        }

        async fn terminal_pin(
            &self,
            id: &TerminalRecordId,
            pinned: bool,
        ) -> anyhow::Result<Option<TerminalRecord>> {
            let mut g = self.inner.lock();
            let Some(rec) = g.records.get_mut(id) else {
                return Ok(None);
            };
            rec.pinned = pinned;
            Ok(Some(rec.clone()))
        }

        async fn terminal_delete(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
        ) -> anyhow::Result<bool> {
            let mut g = self.inner.lock();
            g.plain.remove(id);
            g.raw.remove(id);
            g.commands.remove(id);
            g.events.remove(id);
            Ok(g.records.remove(id).is_some())
        }

        async fn terminal_gc(
            &self,
            _data_dir: &Path,
            max_total_bytes: u64,
        ) -> anyhow::Result<TerminalGcReport> {
            let mut g = self.inner.lock();
            let mut total: u64 = g
                .records
                .values()
                .filter(|r| r.engine == self.engine)
                .map(|r| r.disk_bytes)
                .sum();
            let mut candidates: Vec<(i64, TerminalRecordId, u64)> = g
                .records
                .values()
                .filter(|r| {
                    r.engine == self.engine && !r.pinned && r.state != TerminalState::Running
                })
                .map(|r| (r.ended_ms.unwrap_or(r.started_ms), r.id.clone(), r.disk_bytes))
                .collect();
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let mut evicted_count = 0;
            let mut freed_bytes = 0;
            for (_, id, bytes) in candidates {
                if total <= max_total_bytes {
                    break;
                }
                g.records.remove(&id);
                g.plain.remove(&id);
                g.raw.remove(&id);
                g.commands.remove(&id);
                g.events.remove(&id);
                total = total.saturating_sub(bytes);
                evicted_count += 1;
                freed_bytes += bytes;
            }
            Ok(TerminalGcReport {
                evicted_count,
                freed_bytes,
                remaining_bytes: total,
                over_cap_pinned_or_running: total > max_total_bytes,
            })
        }

        async fn terminal_recover_running_on_startup(
            &self,
        ) -> anyhow::Result<Vec<TerminalRecordId>> {
            let mut g = self.inner.lock();
            let mut recovered = Vec::new();
            for rec in g.records.values_mut() {
                if rec.engine == self.engine && rec.state == TerminalState::Running {
                    rec.state = TerminalState::Lost;
                    rec.exit = Some("lost".to_owned());
                    rec.ended_ms = Some(chrono::Utc::now().timestamp_millis());
                    recovered.push(rec.id.clone());
                }
            }
            Ok(recovered)
        }
    }

    /// Build a fixture [`TerminalRecord`] for tests.
    pub fn sample_record(
        id: &str,
        kind: TerminalKind,
        engine: &str,
        session_id: Option<SessionId>,
        job_id: Option<&str>,
        agent_visible: bool,
        started_ms: i64,
    ) -> TerminalRecord {
        TerminalRecord {
            id: TerminalRecordId::parse(id).unwrap(),
            kind,
            engine: engine.to_owned(),
            session_id,
            job_id: job_id.map(str::to_owned),
            call_id: None,
            name: None,
            command: "zsh".to_owned(),
            cwd: "/tmp".to_owned(),
            last_cwd: Some("/tmp".to_owned()),
            state: TerminalState::Settled,
            exit: Some("exited 0".to_owned()),
            exit_code: Some(0),
            started_ms,
            ended_ms: Some(started_ms + 5000),
            rows: Some(24),
            cols: Some(80),
            agent_visible,
            visible_sessions: session_id.into_iter().collect(),
            pinned: false,
            has_shell_integration: false,
            total_raw_bytes: 128,
            total_plain_bytes: 64,
            raw_truncated_bytes: 0,
            raw_head_bytes: 0,
            raw_compressed: true,
            disk_bytes: 1024,
            plain_summary: String::new(),
            updated_ms: started_ms + 5000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const ID_OWNER: &str = "01JXYZ00000000000000000001";
    const ID_AGENT: &str = "01JXYZ00000000000000000002";
    const ID_REMOTE: &str = "01JXYZ00000000000000000003";

    #[test]
    fn ulid_generate_is_monotonic_and_parse_validates() {
        let a = TerminalRecordId::generate();
        let b = TerminalRecordId::generate();
        assert!(b > a, "{a} should precede {b}");
        assert_eq!(TerminalRecordId::parse(a.as_str()).unwrap(), a);
        assert!(a.href().starts_with("theuth://terminals/"));
        assert!(TerminalRecordId::parse("short").is_err());
        // Lowercase and forbidden Crockford letters I/L/O/U must be rejected.
        assert!(TerminalRecordId::parse("01jxyz00000000000000000001").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000I").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000L").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000O").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000U").is_err());
        assert!(TerminalRecordId::parse("../etc/passwd0000000000000").is_err());
    }

    #[tokio::test]
    async fn owner_rpcs_reject_guest_peers() {
        let dir = crate::test_dir("rpc-terminals-guest");
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = Server::new(rt);
        let (guest_peer, _guard) = rpc_core::RpcPeer::guest("member-pubkey".into(), None);
        let mut guest_ext = Extensions::new();
        guest_ext.insert(guest_peer);
        let id = TerminalRecordId::parse(ID_OWNER).unwrap();

        assert!(
            TerminalHistoryApiServer::terminal_history_list(
                &server,
                &guest_ext,
                TerminalListFilter::default()
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_get(&server, &guest_ext, id.clone())
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_read(
                &server,
                &guest_ext,
                TerminalHistoryReadReq {
                    id: id.clone(),
                    page: TerminalReadPageReq::default(),
                    agent_scope: false,
                }
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_events(
                &server,
                &guest_ext,
                id.clone(),
                None,
                None,
                None
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_commands(&server, &guest_ext, id.clone())
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_pin(&server, &guest_ext, id.clone(), true)
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_delete(&server, &guest_ext, id)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn owner_handlers_list_paginate_read_pin_delete_and_degrade_offline() {
        let dir = crate::test_dir("rpc-terminals-handlers");
        let store = FakeTerminalStore::new("local-eng");
        let s1 = SessionId::new();

        let owner_rec = sample_record(ID_OWNER, TerminalKind::OwnerPty, "local-eng", None, Some("main"), false, 1000);
        let agent_rec = sample_record(ID_AGENT, TerminalKind::AgentPty, "local-eng", Some(s1), Some("j1"), true, 2000);
        let mut remote_rec = sample_record(
            ID_REMOTE,
            TerminalKind::AgentPty,
            "peer-eng",
            Some(s1),
            Some("j2"),
            true,
            3000,
        );
        remote_rec.plain_summary = "replicated summary line\nsecond line".to_owned();

        store.insert(owner_rec, "owner private output", "\x1b[31mowner\x1b[0m", vec![], vec![]);
        store.insert(
            agent_rec,
            "agent output\nerror: boom",
            "raw agent",
            vec![],
            vec![TerminalEvent::Input {
                at_ms: 2100,
                actor: Actor::Session {
                    id: s1,
                    engine: "local-eng".into(),
                },
                text: Some("cargo test\n".into()),
                keys: vec![],
                suppressed_echo_off: false,
                raw_offset: 0,
            }],
        );
        store.insert(remote_rec, "", "", vec![], vec![]);

        // Pagination: limit 2 returns newest 2 (`ID_REMOTE`, `ID_AGENT`), then cursor fetches `ID_OWNER`.
        let p1 = handle_list(
            &store,
            &TerminalListFilter {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p1.records.len(), 2);
        assert!(p1.has_more);
        assert_eq!(p1.records[0].id.as_str(), ID_REMOTE);
        assert_eq!(p1.records[1].id.as_str(), ID_AGENT);

        let p2 = handle_list(
            &store,
            &TerminalListFilter {
                before: p1.next_cursor,
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p2.records.len(), 1);
        assert!(!p2.has_more);
        assert_eq!(p2.records[0].id.as_str(), ID_OWNER);

        // Owner reads private OwnerPty, while forwarded agent_scope=true hides it.
        let owner_page = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_OWNER).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(owner_page.text, "owner private output");

        let err = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_OWNER).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "terminal not found");

        // Remote read with offline peer degrades to replicated plain_summary.
        let offline = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_REMOTE).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
        assert!(offline.partial_remote_offline);
        assert_eq!(offline.text, "replicated summary line\nsecond line");
        assert!(offline.notice.unwrap().contains("peer-eng is offline"));

        // Remote events degrade cleanly when peer is offline.
        let evs = handle_events(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalRecordId::parse(ID_REMOTE).unwrap(),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert!(evs.partial_remote_offline);
        assert!(evs.events.is_empty());
        assert!(evs.eof);

        // Pin & unpin.
        let pinned = handle_pin(&store, &TerminalRecordId::parse(ID_OWNER).unwrap(), true)
            .await
            .unwrap();
        assert!(pinned.pinned);

        // Delete remote triggers remote delete attempt + local deletion.
        struct SpyFetcher(AtomicBool);
        #[async_trait]
        impl TerminalRemoteFetcher for SpyFetcher {
            async fn read_remote_page(
                &self,
                _: &str,
                _: &TerminalHistoryReadReq,
            ) -> Result<TerminalReadPage, String> {
                Err("unused".into())
            }
            async fn read_remote_events(
                &self,
                _: &str,
                _: &TerminalRecordId,
                _: Option<u64>,
                _: Option<u32>,
                _: bool,
            ) -> Result<TerminalHistoryEventsResp, String> {
                Err("unused".into())
            }
            async fn delete_remote(&self, _: &str, _: &TerminalRecordId) -> Result<bool, String> {
                self.0.store(true, Ordering::SeqCst);
                Ok(true)
            }
        }
        let spy = SpyFetcher(AtomicBool::new(false));
        assert!(
            handle_delete(
                &store,
                &spy,
                dir.path(),
                &TerminalRecordId::parse(ID_REMOTE).unwrap()
            )
            .await
            .unwrap()
        );
        assert!(spy.0.load(Ordering::SeqCst));
        assert!(store.record(&TerminalRecordId::parse(ID_REMOTE).unwrap()).is_none());
    }

    #[tokio::test]
    async fn gc_evicts_oldest_unpinned_and_preserves_pinned_and_running() {
        let dir = crate::test_dir("rpc-terminals-gc");
        let store = FakeTerminalStore::new("local-eng");

        let mut old_unpinned =
            sample_record(ID_OWNER, TerminalKind::OwnerPty, "local-eng", None, None, false, 1000);
        old_unpinned.disk_bytes = 600;
        let mut pinned =
            sample_record(ID_AGENT, TerminalKind::AgentPty, "local-eng", None, None, true, 500);
        pinned.pinned = true;
        pinned.disk_bytes = 600;
        let mut running =
            sample_record(ID_REMOTE, TerminalKind::AgentPty, "local-eng", None, None, true, 400);
        running.state = TerminalState::Running;
        running.ended_ms = None;
        running.disk_bytes = 600;

        store.insert(old_unpinned, "", "", vec![], vec![]);
        store.insert(pinned, "", "", vec![], vec![]);
        store.insert(running, "", "", vec![], vec![]);

        let report = run_gc_once(&store, dir.path(), 1000).await.unwrap();
        assert_eq!(report.evicted_count, 1);
        assert_eq!(report.freed_bytes, 600);
        assert_eq!(report.remaining_bytes, 1200);
        assert!(report.over_cap_pinned_or_running);
        assert!(store.record(&TerminalRecordId::parse(ID_OWNER).unwrap()).is_none());
        assert!(store.record(&TerminalRecordId::parse(ID_AGENT).unwrap()).is_some());
        assert!(store.record(&TerminalRecordId::parse(ID_REMOTE).unwrap()).is_some());
    }
}
