//! Canonical domain types for durable terminal history (design doc 232 §1).
//!
//! Shared across `crates/tools` (recorder, `Journal` seam, OSC hooks/segmentation)
//! and `crates/agent` (SQLite `Store`, FTS5 search, `terminal_read` tool, owner RPCs,
//! and mesh replication).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::pty::Key;

/// Uppercase Crockford Base32 alphabet (`0-9`, `A-H`, `J-K`, `M-N`, `P-T`, `V-Z`).
const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Bitmask for 48-bit unix millisecond timestamp.
const TS_MASK: u64 = (1u64 << 48) - 1;
/// Bitmask for 80-bit random component.
const RAND_MASK: u128 = (1u128 << 80) - 1;

/// Monotonic generator state: `(last_ms, last_rand_80)`.
static ULID_STATE: Mutex<(u64, u128)> = Mutex::new((0, 0));

/// Encode a 128-bit integer as 26 uppercase Crockford Base32 characters (MSB first).
fn encode_crockford_128(n: u128) -> String {
    (0..26)
        .rev()
        .map(|i| char::from(CROCKFORD_ALPHABET[((n >> (i * 5)) & 31) as usize]))
        .collect()
}

/// Mint a fresh, monotonic 26-char Crockford Base32 ULID string
/// (48-bit unix-ms timestamp + 80-bit monotonic random).
pub fn generate_ulid() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
        & TS_MASK;
    let mut state = ULID_STATE.lock();
    let (ts, rand) = if now_ms > state.0 {
        let r = uuid::Uuid::new_v4().as_u128() & RAND_MASK;
        *state = (now_ms, r);
        (now_ms, r)
    } else {
        let next_rand = state.1 + 1;
        if next_rand <= RAND_MASK {
            state.1 = next_rand;
            (state.0, next_rand)
        } else {
            let next_ts = state.0.wrapping_add(1) & TS_MASK;
            *state = (next_ts, 0);
            (next_ts, 0)
        }
    };
    drop(state);
    let n = (u128::from(ts) << 80) | rand;
    encode_crockford_128(n)
}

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
        Self(generate_ulid())
    }

    /// Validate and wrap a 26-char Crockford Base32 ULID (rejects path chars, wrong length, I/L/O/U).
    pub fn parse(s: &str) -> Result<Self, String> {
        if s.len() != 26 {
            return Err(format!(
                "invalid terminal record id {s:?}: expected 26 characters, got {}",
                s.len()
            ));
        }
        if !s.bytes().all(|b| CROCKFORD_ALPHABET.contains(&b)) {
            return Err(format!(
                "invalid terminal record id {s:?}: must match ^[0-9A-HJKMNP-TV-Z]{{26}}$"
            ));
        }
        Ok(Self(s.to_owned()))
    }

    /// Borrow the underlying 26-character ULID string.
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

impl std::str::FromStr for TerminalRecordId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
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
    /// The SQLite column and wire spelling: `agent_pty` | `owner_pty` | `shell_job`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentPty => "agent_pty",
            Self::OwnerPty => "owner_pty",
            Self::ShellJob => "shell_job",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "agent_pty" => Self::AgentPty,
            "owner_pty" => Self::OwnerPty,
            "shell_job" => Self::ShellJob,
            _ => return None,
        })
    }
}

/// Lifecycle state of a recorded terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    /// Terminal process is currently running.
    Running,
    /// Terminal process exited, timed out, or was cancelled normally.
    Settled,
    /// Engine stopped or crashed while the terminal was running.
    Lost,
}

impl TerminalState {
    /// The SQLite column and wire spelling: `running` | `settled` | `lost`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Settled => "settled",
            Self::Lost => "lost",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "running" => Self::Running,
            "settled" => Self::Settled,
            "lost" => Self::Lost,
            _ => return None,
        })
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
pub enum TerminalEvent {
    /// Text or keystrokes sent to the terminal by an owner or agent session.
    Input {
        /// Unix timestamp in milliseconds when the input was written.
        at_ms: i64,
        /// Who produced the input.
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
    /// PTY viewport resize event.
    Resize {
        /// Unix timestamp in milliseconds.
        at_ms: i64,
        /// New viewport height in rows.
        rows: u16,
        /// New viewport width in columns.
        cols: u16,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// Working directory change observed via OSC 7 or `shell_cwd`.
    Cwd {
        /// Unix timestamp in milliseconds.
        at_ms: i64,
        /// Observed working directory path.
        cwd: String,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// Shell integration OSC 133 mark observed in output stream.
    Mark {
        /// Unix timestamp in milliseconds.
        at_ms: i64,
        /// OSC 133 mark kind (`A` / `B` / `C` / `D`).
        kind: OscMarkKind,
        /// Optional numeric exit code carried by `OSC 133 ; D ; <code>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
    /// Terminal process settlement event.
    Exit {
        /// Unix timestamp in milliseconds.
        at_ms: i64,
        /// Same spelling as [`crate::jobs::JobExit`]'s `to_string()` (`exited <n>` | `timeout` | `killed` | `lost`).
        exit: String,
        /// Logical byte offset in `raw.log`.
        raw_offset: u64,
    },
}

/// Canonical durable metadata row (`terminal_records` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalRecord {
    /// Stable 26-char Crockford Base32 ULID primary key.
    pub id: TerminalRecordId,
    /// Kind of non-cell terminal.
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
    /// Current lifecycle state.
    pub state: TerminalState,
    /// Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`); `None` while running.
    pub exit: Option<String>,
    /// Parsed numeric exit code when `exit` is `exited <n>`.
    pub exit_code: Option<i32>,
    /// Start timestamp in unix milliseconds.
    pub started_ms: i64,
    /// End timestamp in unix milliseconds; `None` while running.
    pub ended_ms: Option<i64>,
    /// PTY rows (if PTY).
    pub rows: Option<u16>,
    /// PTY columns (if PTY).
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

impl TerminalRecord {
    /// Derive [`Actor`] opener canonically from `(kind, session_id, engine)` per contract §1.
    pub fn derive_opener(kind: TerminalKind, session_id: Option<SessionId>, engine: &str) -> Actor {
        match (kind, session_id) {
            (TerminalKind::OwnerPty, _) => Actor::Owner,
            (_, Some(id)) => Actor::Session {
                id,
                engine: engine.to_owned(),
            },
            (_, None) => Actor::Owner,
        }
    }
}

/// One segmented command inside a terminal (`terminal_commands` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCommand {
    /// 26-char Crockford Base32 ULID primary key (single-column PK for `replica::attach`).
    pub id: String,
    /// Parent terminal record id.
    pub terminal_id: TerminalRecordId,
    /// 1-based command sequence number within this terminal.
    pub seq: u32,
    /// Scrubbed command text (between OSC 133 B and C, or fallback input line); `None` if unavailable.
    pub command_text: Option<String>,
    /// Working directory when the command ran (from OSC 7 or terminal `last_cwd`).
    pub cwd: Option<String>,
    /// Exit code from `OSC 133 ; D ; <code>`; `None` while running or if interrupted without D.
    pub exit_code: Option<i32>,
    /// Start timestamp in unix milliseconds.
    pub started_ms: i64,
    /// End timestamp in unix milliseconds; `None` while running.
    pub ended_ms: Option<i64>,
    /// Byte span start in `raw.log` (uncompressed logical offsets).
    pub raw_start: u64,
    /// Byte span end in `raw.log` (uncompressed logical offsets).
    pub raw_end: Option<u64>,
    /// Byte span start in `plain.txt`.
    pub plain_start: u64,
    /// Byte span end in `plain.txt`.
    pub plain_end: Option<u64>,
    /// Bounded scrubbed output preview (<= 2048 bytes, head+tail), replicated across the mesh.
    pub output_preview: String,
}

/// Finalization payload sent to `Journal::terminal_finalize` on terminal close/exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFinalize {
    /// Terminal record id being finalized.
    pub id: TerminalRecordId,
    /// Final lifecycle state (`Settled` or `Lost`).
    pub state: TerminalState,
    /// Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`).
    pub exit: Option<String>,
    /// Parsed numeric exit code when `exit` is `exited <n>`.
    pub exit_code: Option<i32>,
    /// End timestamp in unix milliseconds.
    pub ended_ms: i64,
    /// Most recently observed working directory.
    pub last_cwd: Option<String>,
    /// Whether OSC 133 segmented at least one command.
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
    /// Total on-disk bytes of `<data_dir>/terminals/<id>/`.
    pub disk_bytes: u64,
    /// Bounded scrubbed plain-text summary (<= `summary_bytes`).
    pub plain_summary: String,
    /// Local path to `plain.txt` so the store indexes full plain text into engine-local FTS5.
    pub plain_path: PathBuf,
}

/// Config under `config.yaml` key `terminals:`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TerminalsConfig {
    /// Durable terminal history settings (`terminals.history`).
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

/// Path to the uncompressed live raw log: `<data_dir>/terminals/<id>/raw.log`.
pub fn raw_log_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log")
}

/// Path to the compressed closed raw log: `<data_dir>/terminals/<id>/raw.log.zst`.
pub fn raw_zst_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("raw.log.zst")
}

/// Path to the rendered plain-text transcript: `<data_dir>/terminals/<id>/plain.txt`.
pub fn plain_txt_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("plain.txt")
}

/// Path to the append-only NDJSON event journal: `<data_dir>/terminals/<id>/events.jsonl`.
pub fn events_jsonl_path(data_dir: &Path, id: &TerminalRecordId) -> PathBuf {
    terminal_dir(data_dir, id).join("events.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_generation_is_valid_and_strictly_monotonic() {
        let mut prev = TerminalRecordId::generate();
        assert_eq!(prev.as_str().len(), 26);
        assert!(TerminalRecordId::parse(prev.as_str()).is_ok());
        assert_eq!(prev.href(), format!("theuth://terminals/{}", prev.as_str()));

        for _ in 0..500 {
            let next = TerminalRecordId::generate();
            assert!(
                TerminalRecordId::parse(next.as_str()).is_ok(),
                "generated invalid ULID: {}",
                next.as_str()
            );
            assert!(
                next > prev,
                "expected strict monotonicity: {prev} < {next}"
            );
            prev = next;
        }
    }

    #[test]
    fn ulid_parse_rejects_invalid_inputs() {
        let valid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert_eq!(TerminalRecordId::parse(valid).unwrap().as_str(), valid);

        // Wrong lengths
        assert!(TerminalRecordId::parse("").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FA").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAVX").is_err());

        // Excluded Crockford chars: I, L, O, U
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAI").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAL").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAO").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAU").is_err());

        // Lowercase and path traversal chars
        assert!(TerminalRecordId::parse("01arz3ndektsv4rrffq69g5fav").is_err());
        assert!(TerminalRecordId::parse("../01ARZ3NDEKTSV4RRFFQ69G5").is_err());
        assert!(TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5/AV").is_err());
    }

    #[test]
    fn kind_and_state_round_trip() {
        for k in [
            TerminalKind::AgentPty,
            TerminalKind::OwnerPty,
            TerminalKind::ShellJob,
        ] {
            assert_eq!(TerminalKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(TerminalKind::parse("cell"), None);

        for s in [
            TerminalState::Running,
            TerminalState::Settled,
            TerminalState::Lost,
        ] {
            assert_eq!(TerminalState::parse(s.as_str()), Some(s));
        }
        assert_eq!(TerminalState::parse("other"), None);
    }

    #[test]
    fn config_defaults_and_paths() {
        let cfg = TerminalsConfig::default();
        assert!(cfg.history.enabled);
        assert!(cfg.history.shell_integration);
        assert_eq!(cfg.history.max_bytes_per_terminal, 50 * 1024 * 1024);
        assert_eq!(cfg.history.max_plain_bytes_per_terminal, 10 * 1024 * 1024);
        assert_eq!(cfg.history.max_total_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(cfg.history.checkpoint_secs, 30);
        assert_eq!(cfg.history.summary_bytes, 32 * 1024);
        assert_eq!(cfg.history.zstd_level, 3);

        let id = TerminalRecordId::parse("01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap();
        let root = Path::new("/tmp/data");
        assert_eq!(
            terminal_dir(root, &id),
            PathBuf::from("/tmp/data/terminals/01ARZ3NDEKTSV4RRFFQ69G5FAV")
        );
        assert_eq!(
            raw_log_path(root, &id),
            PathBuf::from("/tmp/data/terminals/01ARZ3NDEKTSV4RRFFQ69G5FAV/raw.log")
        );
        assert_eq!(
            raw_zst_path(root, &id),
            PathBuf::from("/tmp/data/terminals/01ARZ3NDEKTSV4RRFFQ69G5FAV/raw.log.zst")
        );
        assert_eq!(
            plain_txt_path(root, &id),
            PathBuf::from("/tmp/data/terminals/01ARZ3NDEKTSV4RRFFQ69G5FAV/plain.txt")
        );
        assert_eq!(
            events_jsonl_path(root, &id),
            PathBuf::from("/tmp/data/terminals/01ARZ3NDEKTSV4RRFFQ69G5FAV/events.jsonl")
        );
    }

    #[test]
    fn event_and_actor_serde_tags() {
        let ev = TerminalEvent::Input {
            at_ms: 1_700_000_000_000,
            actor: Actor::Owner,
            text: None,
            keys: Vec::new(),
            suppressed_echo_off: true,
            raw_offset: 42,
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "input");
        assert_eq!(v["actor"]["kind"], "owner");
        assert_eq!(v["suppressed_echo_off"], true);
        assert!(v.get("text").is_none());
        assert!(v.get("keys").is_none());
        let round: TerminalEvent = serde_json::from_value(v).unwrap();
        assert_eq!(round, ev);
    }
}
