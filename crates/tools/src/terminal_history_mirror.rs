//! 232-MIRROR(L2): Temporary mirror of Lane L1's `crates/tools/src/terminal_history.rs`
//! and §2 `Journal` methods so Lane L2 compiles and tests standalone before L1 merges.
//! Integrator: delete this file once L1's `terminal_history.rs` and `journal.rs` land,
//! and switch `crates/tools/src/lib.rs` to `pub mod terminal_history;`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures::future::BoxFuture;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::pty::Key;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

static ULID_STATE: Mutex<(u64, u128)> = Mutex::new((0, 0));

/// 26-char uppercase Crockford Base32 ULID: `^[0-9A-HJKMNP-TV-Z]{26}$`.
/// 48-bit unix-ms timestamp (big-endian) + 80-bit monotonic random.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct TerminalRecordId(pub String);

impl TerminalRecordId {
    /// Mint a fresh, monotonic Crockford Base32 ULID.
    pub fn generate() -> Self {
        const MASK80: u128 = (1u128 << 80) - 1;
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut st = ULID_STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (ms, rand80) = if now_ms > st.0 {
            let r = uuid::Uuid::new_v4().as_u128() & MASK80;
            *st = (now_ms, r);
            (now_ms, r)
        } else {
            let next_r = (st.1 + 1) & MASK80;
            if next_r == 0 {
                st.0 = st.0.saturating_add(1);
                st.1 = 0;
            } else {
                st.1 = next_r;
            }
            (st.0, st.1)
        };
        drop(st);
        let n = (u128::from(ms & 0xFFFF_FFFF_FFFF) << 80) | rand80;
        let encoded: String = (0..26)
            .rev()
            .map(|i| char::from(CROCKFORD[((n >> (i * 5)) & 31) as usize]))
            .collect();
        Self(encoded)
    }

    /// Validate and wrap a 26-char Crockford Base32 ULID (rejects path chars, wrong length, I/L/O/U).
    pub fn parse(s: &str) -> Result<Self, String> {
        let bytes = s.as_bytes();
        if bytes.len() != 26 {
            return Err(format!(
                "invalid terminal id `{s}`: expected 26 Crockford Base32 characters"
            ));
        }
        if bytes[0] > b'7' || !bytes[0].is_ascii_digit() {
            return Err(format!("invalid terminal id `{s}`: timestamp overflow"));
        }
        if !bytes.iter().all(|b| CROCKFORD.contains(b)) {
            return Err(format!(
                "invalid terminal id `{s}`: contains non-Crockford-Base32 characters"
            ));
        }
        Ok(Self(s.to_owned()))
    }

    /// Borrow the underlying 26-char ULID string.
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
    /// Canonical string representation.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    /// Process still running.
    Running,
    /// Exited, timed out, or killed cleanly.
    Settled,
    /// Died with the engine or reaped after crash/transfer.
    Lost,
}

impl TerminalState {
    /// Canonical string representation.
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    /// The human owner typing via desktop/web/mobile/TUI viewer.
    Owner,
    /// An agent session acting via `send()`, `terminal_send`, `node_shell(input)`, or `shell()`.
    Session {
        /// Acting session id.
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
#[allow(missing_docs)]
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
#[allow(missing_docs)]
pub struct TerminalRecord {
    pub id: TerminalRecordId,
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
#[allow(missing_docs)]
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
#[allow(missing_docs)]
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
    /// `terminals.history` configuration.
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
/// Path to uncompressed raw transcript (`raw.log`).
pub fn raw_log_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log")
}
/// Path to zstd-compressed raw transcript (`raw.log.zst`).
pub fn raw_zst_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log.zst")
}
/// Path to rendered plain-text transcript (`plain.txt`).
pub fn plain_txt_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("plain.txt")
}
/// Path to append-only event journal (`events.jsonl`).
pub fn events_jsonl_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("events.jsonl")
}

// 232-MIRROR(L2): Extension trait mirroring §2 `Journal` methods until L1 adds them
// directly to `crates/tools/src/journal.rs`. Integrator deletes this trait and removes
// `use crate::terminal_history::TerminalJournalMirror;` imports.
/// Temporary mirror of §2 `Journal::terminal_*` methods.
pub trait TerminalJournalMirror: Send + Sync {
    /// Upsert a terminal record row.
    fn terminal_upsert(&self, record: TerminalRecord) -> BoxFuture<'_, ()>;
    /// Mark an owner terminal visible to `session`.
    fn terminal_mark_visible(&self, id: TerminalRecordId, session: SessionId) -> BoxFuture<'_, ()>;
    /// Persist a segmented command row.
    fn terminal_command(&self, cmd: TerminalCommand) -> BoxFuture<'_, ()>;
    /// Persist an async plain-text render checkpoint.
    #[allow(clippy::too_many_arguments)]
    fn terminal_checkpoint(
        &self,
        id: TerminalRecordId,
        plain_summary: String,
        total_raw_bytes: u64,
        total_plain_bytes: u64,
        raw_truncated_bytes: u64,
        raw_head_bytes: u64,
        last_cwd: Option<String>,
        plain_path: PathBuf,
    ) -> BoxFuture<'_, ()>;
    /// Persist terminal finalization on exit/close.
    fn terminal_finalize(&self, fin: TerminalFinalize) -> BoxFuture<'_, ()>;
}

#[cfg(test)]
pub(crate) mod test_spy {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, RwLock};

    #[derive(Clone, Debug)]
    pub(crate) enum Call {
        Upsert(TerminalRecord),
        MarkVisible(TerminalRecordId, SessionId),
        Command(TerminalCommand),
        Checkpoint {
            id: TerminalRecordId,
            plain_summary: String,
            total_raw_bytes: u64,
            total_plain_bytes: u64,
            raw_truncated_bytes: u64,
            raw_head_bytes: u64,
            last_cwd: Option<String>,
            plain_path: PathBuf,
        },
        Finalize(TerminalFinalize),
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    static LISTENERS: RwLock<Option<HashMap<u64, Arc<Mutex<Vec<Call>>>>>> = RwLock::new(None);

    pub(crate) struct SpyGuard {
        id: u64,
        pub(crate) calls: Arc<Mutex<Vec<Call>>>,
    }

    impl Drop for SpyGuard {
        fn drop(&mut self) {
            if let Ok(mut g) = LISTENERS.write()
                && let Some(map) = g.as_mut()
            {
                map.remove(&self.id);
            }
        }
    }

    pub(crate) fn install() -> SpyGuard {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut g = LISTENERS.write().expect("spy lock");
        g.get_or_insert_with(HashMap::new)
            .insert(id, Arc::clone(&calls));
        SpyGuard { id, calls }
    }

    pub(crate) fn record(call: Call) {
        if let Ok(g) = LISTENERS.read()
            && let Some(map) = g.as_ref()
        {
            for calls in map.values() {
                if let Ok(mut v) = calls.lock() {
                    v.push(call.clone());
                }
            }
        }
    }
}

impl<J: crate::journal::Journal + ?Sized> TerminalJournalMirror for J {
    fn terminal_upsert(&self, _record: TerminalRecord) -> BoxFuture<'_, ()> {
        #[cfg(test)]
        test_spy::record(test_spy::Call::Upsert(_record));
        Box::pin(async {})
    }

    fn terminal_mark_visible(&self, _id: TerminalRecordId, _session: SessionId) -> BoxFuture<'_, ()> {
        #[cfg(test)]
        test_spy::record(test_spy::Call::MarkVisible(_id, _session));
        Box::pin(async {})
    }

    fn terminal_command(&self, _cmd: TerminalCommand) -> BoxFuture<'_, ()> {
        #[cfg(test)]
        test_spy::record(test_spy::Call::Command(_cmd));
        Box::pin(async {})
    }

    fn terminal_checkpoint(
        &self,
        _id: TerminalRecordId,
        _plain_summary: String,
        _total_raw_bytes: u64,
        _total_plain_bytes: u64,
        _raw_truncated_bytes: u64,
        _raw_head_bytes: u64,
        _last_cwd: Option<String>,
        _plain_path: PathBuf,
    ) -> BoxFuture<'_, ()> {
        #[cfg(test)]
        test_spy::record(test_spy::Call::Checkpoint {
            id: _id,
            plain_summary: _plain_summary,
            total_raw_bytes: _total_raw_bytes,
            total_plain_bytes: _total_plain_bytes,
            raw_truncated_bytes: _raw_truncated_bytes,
            raw_head_bytes: _raw_head_bytes,
            last_cwd: _last_cwd,
            plain_path: _plain_path,
        });
        Box::pin(async {})
    }

    fn terminal_finalize(&self, _fin: TerminalFinalize) -> BoxFuture<'_, ()> {
        #[cfg(test)]
        test_spy::record(test_spy::Call::Finalize(_fin));
        Box::pin(async {})
    }
}
