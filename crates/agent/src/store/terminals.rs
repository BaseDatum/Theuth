//! Durable terminal history store (design doc 234 §3–§4).
//!
//! Backs `terminal_records`, `terminal_commands`, and the engine-local FTS5
//! virtual table `terminal_history_fts` (migration `0090_terminal_history.sql`),
//! plus on-disk paged transcript/event reads under `<data_dir>/terminals/<ulid>/`.
//!
//! `terminal_records` and `terminal_commands` ride `replica::attach` via
//! [`Store::replicate_records`] (`ALPN_RECORDS`); `terminal_history_fts` is
//! strictly engine-local and rebuilt on local writes and peer replica batches.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

use ::search::{MatchRange, SearchPage};
use anyhow::Context as _;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};
use tools::terminal_history::{
    TerminalCommand, TerminalEvent, TerminalFinalize, TerminalKind, TerminalRecord,
    TerminalRecordId, TerminalState, events_jsonl_path, plain_txt_path, raw_log_path, raw_zst_path,
    terminal_dir,
};

use super::Store;

/// Replicated terminal history tables attached in [`Store::replicate_records`].
pub const TERMINAL_REPLICA_TABLES: &[&str] = &["terminal_records", "terminal_commands"];

/// Maximum bytes indexed into `terminal_history_fts.body_text` per terminal (1 MiB, head+tail).
const FTS_BODY_MAX_BYTES: usize = 1024 * 1024;
/// Default page size for `terminal_read_page` (16 KiB).
const DEFAULT_READ_LIMIT: u32 = 16 * 1024;
/// Hard max page size for `terminal_read_page` (64 KiB).
const MAX_READ_LIMIT: u32 = 64 * 1024;
/// Default page size for `terminal_read_events`.
const DEFAULT_EVENTS_LIMIT: u32 = 100;
/// Hard max page size for `terminal_read_events`.
const MAX_EVENTS_LIMIT: u32 = 500;
/// Default page size for `terminal_list`.
const DEFAULT_LIST_LIMIT: u32 = 50;
/// Hard max page size for `terminal_list`.
const MAX_LIST_LIMIT: u32 = 200;
/// FTS5 snippet highlight start sentinel.
const MARK_START: char = '\u{1}';
/// FTS5 snippet highlight end sentinel.
const MARK_END: char = '\u{2}';
/// FTS5 snippet width in tokens.
const SNIPPET_TOKENS: u32 = 24;

/// Enforced at every SQL query and FTS5 join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityScope {
    /// Owner UI / owner RPCs: all terminals visible.
    Owner,
    /// Agent tools (`search()`, `terminal_read`): only `agent_visible = 1`.
    Agent,
}

/// Keyset pagination cursor for [`Store::terminal_list`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalCursor {
    /// Start timestamp (unix ms) of the last returned record.
    pub started_ms: i64,
    /// Record id of the last returned record (tie-breaker).
    pub id: TerminalRecordId,
}

/// Query filter for [`Store::terminal_list`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListFilter {
    /// Restrict to one terminal kind.
    #[serde(default)]
    pub kind: Option<TerminalKind>,
    /// Restrict to one owning engine id.
    #[serde(default)]
    pub engine: Option<String>,
    /// Restrict to one owning session id.
    #[serde(default)]
    pub session_id: Option<SessionId>,
    /// Restrict to one lifecycle state.
    #[serde(default)]
    pub state: Option<TerminalState>,
    /// Return only pinned records.
    #[serde(default)]
    pub pinned_only: bool,
    /// Return only records where `agent_visible == true`.
    #[serde(default)]
    pub agent_visible_only: bool,
    /// Optional search query filter.
    #[serde(default)]
    pub query: Option<String>,
    /// Keyset pagination cursor (return rows strictly older than this cursor).
    #[serde(default)]
    pub before: Option<TerminalCursor>,
    /// Maximum records to return (default 50, clamped to 1..=200).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Paginated list response from [`Store::terminal_list`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalListPage {
    /// Matching terminal records ordered by `(started_ms DESC, id DESC)`.
    pub records: Vec<TerminalRecord>,
    /// Cursor to pass as `before` for the next page, if `has_more` is true.
    pub next_cursor: Option<TerminalCursor>,
    /// Whether further matching records exist beyond this page.
    pub has_more: bool,
}

/// Which transcript byte stream to read in [`Store::terminal_read_page`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ReadStream {
    /// Rendered, post-scrubbed plain-text transcript (`plain.txt`).
    #[default]
    Plain,
    /// Raw scrubbed escape stream (`raw.log` or `raw.log.zst`).
    Raw,
}

/// Request parameters for [`Store::terminal_read_page`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPageReq {
    /// Which stream to read (`plain` default, or `raw`).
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

/// Paged transcript response from [`Store::terminal_read_page`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalReadPage {
    /// Scrubbed transcript text for this page.
    pub text: String,
    /// Inclusive starting byte offset of `text` in the addressed stream/slice.
    pub start: u64,
    /// Exclusive ending byte offset of `text` in the addressed stream/slice.
    pub end: u64,
    /// Total byte length of the addressed stream/slice.
    pub total_bytes: u64,
    /// True when `end >= total_bytes`.
    pub eof: bool,
    /// Bytes dropped from the middle by per-terminal truncation.
    pub truncated_middle_bytes: u64,
    /// True if served from replicated `plain_summary` because owning engine was offline.
    pub partial_remote_offline: bool,
    /// Optional human-readable notice (truncation, offline summary, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Result summary from [`Store::terminal_gc`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalGcReport {
    /// Number of unpinned non-running terminals evicted.
    pub evicted_count: u64,
    /// Disk bytes reclaimed from evicted terminals.
    pub freed_bytes: u64,
    /// Remaining tracked local disk bytes after GC.
    pub remaining_bytes: u64,
    /// True if pinned and/or running terminals alone still exceed `max_total_bytes`.
    pub over_cap_pinned_or_running: bool,
}

/// One ranked terminal search hit returned by [`Store::terminal_search`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalSearchHit {
    /// Terminal record id.
    pub id: TerminalRecordId,
    /// `theuth://terminals/<id>[#cmd-<seq>]`
    pub href: String,
    /// Terminal kind (`agent_pty` | `owner_pty` | `shell_job`).
    pub kind: TerminalKind,
    /// Owning mesh engine id (`""` on lone engine).
    pub engine: String,
    /// Owning session id (`None` for `owner_pty`).
    pub session_id: Option<SessionId>,
    /// Optional terminal label.
    pub name: Option<String>,
    /// Command line or login shell program.
    pub command: String,
    /// Initial working directory.
    pub cwd: String,
    /// Lifecycle state.
    pub state: TerminalState,
    /// Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`).
    pub exit: Option<String>,
    /// Start timestamp in unix ms.
    pub started_ms: i64,
    /// End timestamp in unix ms.
    pub ended_ms: Option<i64>,
    /// Whether the record is pinned against GC eviction.
    pub pinned: bool,
    /// Whether agents are allowed to search/read this terminal.
    pub agent_visible: bool,
    /// Matched command seq if the best match fell inside a segmented command.
    pub command_seq: Option<u32>,
    /// True if full transcript files reside on this engine; false if replicated summary only.
    pub is_local_transcript: bool,
    /// Highlighted snippet around the match.
    pub snippet: String,
    /// Highlight ranges in Unicode scalar offsets of `snippet`.
    pub ranges: Vec<MatchRange>,
}

const RECORD_COLS: &str = "\
    id, kind, engine, session_id, job_id, call_id, name, command, cwd, last_cwd, \
    state, exit, exit_code, started_ms, ended_ms, rows, cols, agent_visible, \
    visible_sessions_json, pinned, has_shell_integration, total_raw_bytes, \
    total_plain_bytes, raw_truncated_bytes, raw_head_bytes, raw_compressed, \
    disk_bytes, plain_summary, updated_ms";

const RECORD_COLS_R: &str = "\
    r.id, r.kind, r.engine, r.session_id, r.job_id, r.call_id, r.name, r.command, r.cwd, r.last_cwd, \
    r.state, r.exit, r.exit_code, r.started_ms, r.ended_ms, r.rows, r.cols, r.agent_visible, \
    r.visible_sessions_json, r.pinned, r.has_shell_integration, r.total_raw_bytes, \
    r.total_plain_bytes, r.raw_truncated_bytes, r.raw_head_bytes, r.raw_compressed, \
    r.disk_bytes, r.plain_summary, r.updated_ms";

#[derive(FromRow)]
struct RecordRow {
    id: String,
    kind: String,
    engine: String,
    session_id: Option<String>,
    job_id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    command: String,
    cwd: String,
    last_cwd: Option<String>,
    state: String,
    exit: Option<String>,
    exit_code: Option<i64>,
    started_ms: i64,
    ended_ms: Option<i64>,
    rows: Option<i64>,
    cols: Option<i64>,
    agent_visible: i64,
    visible_sessions_json: String,
    pinned: i64,
    has_shell_integration: i64,
    total_raw_bytes: i64,
    total_plain_bytes: i64,
    raw_truncated_bytes: i64,
    raw_head_bytes: i64,
    raw_compressed: i64,
    disk_bytes: i64,
    plain_summary: String,
    updated_ms: i64,
}

impl RecordRow {
    fn into_record(self) -> TerminalRecord {
        let visible_sessions = parse_visible_sessions(&self.visible_sessions_json);
        let kind = TerminalKind::parse(&self.kind).unwrap_or(TerminalKind::AgentPty);
        let session_id = self
            .session_id
            .as_deref()
            .and_then(|s| s.parse::<SessionId>().ok());
        let opener = TerminalRecord::derive_opener(kind, session_id, &self.engine);
        TerminalRecord {
            id: TerminalRecordId(self.id),
            kind,
            engine: self.engine,
            opener,
            session_id,
            job_id: self.job_id,
            call_id: self.call_id,
            name: self.name,
            command: self.command,
            cwd: self.cwd,
            last_cwd: self.last_cwd,
            state: TerminalState::parse(&self.state).unwrap_or(TerminalState::Lost),
            exit: self.exit,
            exit_code: self.exit_code.and_then(|v| i32::try_from(v).ok()),
            started_ms: self.started_ms,
            ended_ms: self.ended_ms,
            rows: self.rows.and_then(|v| u16::try_from(v).ok()),
            cols: self.cols.and_then(|v| u16::try_from(v).ok()),
            agent_visible: self.agent_visible != 0,
            visible_sessions,
            pinned: self.pinned != 0,
            has_shell_integration: self.has_shell_integration != 0,
            total_raw_bytes: u64::try_from(self.total_raw_bytes).unwrap_or(0),
            total_plain_bytes: u64::try_from(self.total_plain_bytes).unwrap_or(0),
            raw_truncated_bytes: u64::try_from(self.raw_truncated_bytes).unwrap_or(0),
            raw_head_bytes: u64::try_from(self.raw_head_bytes).unwrap_or(0),
            raw_compressed: self.raw_compressed != 0,
            disk_bytes: u64::try_from(self.disk_bytes).unwrap_or(0),
            plain_summary: self.plain_summary,
            updated_ms: self.updated_ms,
        }
    }
}

#[derive(FromRow)]
struct CommandRow {
    id: String,
    terminal_id: String,
    seq: i64,
    command_text: Option<String>,
    cwd: Option<String>,
    exit_code: Option<i64>,
    started_ms: i64,
    ended_ms: Option<i64>,
    raw_start: i64,
    raw_end: Option<i64>,
    plain_start: i64,
    plain_end: Option<i64>,
    output_preview: String,
}

impl CommandRow {
    fn into_command(self) -> TerminalCommand {
        TerminalCommand {
            id: self.id,
            terminal_id: TerminalRecordId(self.terminal_id),
            seq: u32::try_from(self.seq).unwrap_or(0),
            command_text: self.command_text,
            cwd: self.cwd,
            exit_code: self.exit_code.and_then(|v| i32::try_from(v).ok()),
            started_ms: self.started_ms,
            ended_ms: self.ended_ms,
            raw_start: u64::try_from(self.raw_start).unwrap_or(0),
            raw_end: self.raw_end.and_then(|v| u64::try_from(v).ok()),
            plain_start: u64::try_from(self.plain_start).unwrap_or(0),
            plain_end: self.plain_end.and_then(|v| u64::try_from(v).ok()),
            output_preview: self.output_preview,
        }
    }
}

#[derive(FromRow)]
struct SearchRow {
    #[sqlx(flatten)]
    rec: RecordRow,
    title_snip: String,
    cwd_snip: String,
    cmd_snip: String,
    body_snip: String,
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn parse_visible_sessions(json: &str) -> Vec<SessionId> {
    let raw: Vec<String> = serde_json::from_str(json).unwrap_or_default();
    let mut out = Vec::with_capacity(raw.len());
    for s in raw {
        if let Ok(id) = s.parse::<SessionId>()
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

fn serialize_visible_sessions(sessions: &[SessionId]) -> String {
    let mut dedup: Vec<String> = Vec::with_capacity(sessions.len());
    for s in sessions {
        let text = s.to_string();
        if !dedup.contains(&text) {
            dedup.push(text);
        }
    }
    serde_json::to_string(&dedup).unwrap_or_else(|_| "[]".to_owned())
}

fn merge_visible_sessions(existing: &[SessionId], incoming: &[SessionId]) -> Vec<SessionId> {
    let mut out = Vec::with_capacity(existing.len() + incoming.len());
    for &s in existing.iter().chain(incoming.iter()) {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Cap text indexed into FTS5 `body_text` to `FTS_BODY_MAX_BYTES` (20% head + 80% tail).
fn cap_fts_body(text: &str) -> String {
    if text.len() <= FTS_BODY_MAX_BYTES {
        return text.to_owned();
    }
    let sep = "\n…\n";
    let budget = FTS_BODY_MAX_BYTES.saturating_sub(sep.len());
    let head_target = budget / 5;
    let tail_target = budget.saturating_sub(head_target);

    let mut head_end = head_target.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(tail_target);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if tail_start <= head_end {
        return text.to_owned();
    }
    let mut out = String::with_capacity(head_end + sep.len() + (text.len() - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(sep);
    out.push_str(&text[tail_start..]);
    out
}

/// Build an FTS5 `MATCH` expression from a user search query.
/// Each whitespace-separated word containing at least one alphanumeric character is quoted
/// and given a prefix `*`, joined with `AND` so multi-word queries narrow results accurately.
fn fts_query(q: &str) -> String {
    q.split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Strip FTS5 `MARK_START`/`MARK_END` markers into plain text and Unicode scalar `MatchRange`s.
fn strip_snippet_markers(raw: &str) -> (String, Vec<MatchRange>) {
    let mut clean = String::with_capacity(raw.len());
    let mut ranges = Vec::new();
    let mut scalar_idx: u32 = 0;
    let mut open_start: Option<u32> = None;

    for ch in raw.chars() {
        if ch == MARK_START {
            open_start = Some(scalar_idx);
        } else if ch == MARK_END {
            if let Some(start) = open_start.take()
                && scalar_idx > start
            {
                ranges.push(MatchRange {
                    start,
                    end: scalar_idx,
                });
            }
        } else {
            clean.push(ch);
            scalar_idx = scalar_idx.saturating_add(1);
        }
    }
    if let Some(start) = open_start
        && scalar_idx > start
    {
        ranges.push(MatchRange {
            start,
            end: scalar_idx,
        });
    }
    (clean, ranges)
}

/// Read `plain_path` from disk for FTS5 indexing if it exists and is non-empty.
async fn read_plain_for_fts(plain_path: &Path) -> Option<String> {
    let path = plain_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&path).ok()?;
        if bytes.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// Rebuild the `terminal_history_fts` row for `terminal_id` inside an active write transaction.
///
/// When `full_plain_text` is `Some(text)`, that text (capped and scrubbed) replaces `body_text`.
/// When `full_plain_text` is `None`:
/// - If `preserve_longer_body` is true and an existing FTS row holds a longer `body_text` than
///   `rec.plain_summary`, that existing `body_text` is kept (so metadata-only updates never
///   downgrade full local transcript indexing).
/// - Otherwise `rec.plain_summary` is used.
async fn reindex_fts_in(
    tx: &mut SqliteConnection,
    terminal_id: &str,
    full_plain_text: Option<&str>,
    preserve_longer_body: bool,
) -> anyhow::Result<()> {
    let existing_body: Option<String> = if full_plain_text.is_none() && preserve_longer_body {
        sqlx::query_scalar("SELECT body_text FROM terminal_history_fts WHERE terminal_id = ?")
            .bind(terminal_id)
            .fetch_optional(&mut *tx)
            .await?
    } else {
        None
    };

    let rec: Option<RecordRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RECORD_COLS} FROM terminal_records WHERE id = ?"
    )))
    .bind(terminal_id)
    .fetch_optional(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM terminal_history_fts WHERE terminal_id = ?")
        .bind(terminal_id)
        .execute(&mut *tx)
        .await?;

    let Some(rec) = rec else {
        return Ok(());
    };

    let cmds: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT command_text, output_preview FROM terminal_commands \
         WHERE terminal_id = ? ORDER BY seq ASC",
    )
    .bind(terminal_id)
    .fetch_all(&mut *tx)
    .await?;

    let title_and_command = build_title_and_command_fts(&rec);
    let cwd_text = build_cwd_fts(&rec);
    let commands_text = build_commands_fts(&cmds);

    let raw_body = match full_plain_text {
        Some(full) => cap_fts_body(full),
        None => match existing_body {
            Some(prev) if prev.len() > rec.plain_summary.len() => prev,
            _ => cap_fts_body(&rec.plain_summary),
        },
    };
    let body_text = tools::secrets::redact(&raw_body).into_owned();

    sqlx::query(
        "INSERT INTO terminal_history_fts \
         (terminal_id, title_and_command, cwd, commands_text, body_text) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(terminal_id)
    .bind(&title_and_command)
    .bind(&cwd_text)
    .bind(&commands_text)
    .bind(&body_text)
    .execute(&mut *tx)
    .await?;

    Ok(())
}

fn build_title_and_command_fts(rec: &RecordRow) -> String {
    let mut title_and_command = String::new();
    if let Some(name) = rec.name.as_deref()
        && !name.is_empty()
    {
        title_and_command.push_str(name);
        title_and_command.push(' ');
    }
    title_and_command.push_str(&rec.command);
    tools::secrets::redact(&title_and_command).into_owned()
}

fn build_cwd_fts(rec: &RecordRow) -> String {
    let mut cwd_text = rec.cwd.clone();
    if let Some(last) = rec.last_cwd.as_deref()
        && !last.is_empty()
        && last != rec.cwd
    {
        if !cwd_text.is_empty() {
            cwd_text.push(' ');
        }
        cwd_text.push_str(last);
    }
    tools::secrets::redact(&cwd_text).into_owned()
}

fn build_commands_fts(cmds: &[(Option<String>, String)]) -> String {
    let mut commands_text = String::new();
    for (cmd_text, preview) in cmds {
        if let Some(ct) = cmd_text
            && !ct.is_empty()
        {
            if !commands_text.is_empty() {
                commands_text.push('\n');
            }
            commands_text.push_str(ct);
        }
        if !preview.is_empty() {
            if !commands_text.is_empty() {
                commands_text.push('\n');
            }
            commands_text.push_str(preview);
        }
    }
    tools::secrets::redact(&commands_text).into_owned()
}

pub(crate) enum GrepMatcher {
    Regex(regex::Regex),
    Substring(String),
}

impl GrepMatcher {
    fn compile(pattern: &str) -> anyhow::Result<Self> {
        if pattern.starts_with('/') && pattern.ends_with('/') && pattern.len() >= 2 {
            let re = regex::Regex::new(&pattern[1..pattern.len() - 1])
                .with_context(|| format!("invalid grep regex {pattern:?}"))?;
            Ok(Self::Regex(re))
        } else {
            Ok(Self::Substring(pattern.to_lowercase()))
        }
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Regex(re) => re.is_match(line),
            Self::Substring(needle) => line.to_lowercase().contains(needle),
        }
    }
}

/// Adjust `[lo, hi)` within `bytes` onto valid UTF-8 boundaries and apply overlap-window
/// secret scrubbing matching `rpc_jobs/history.rs:read_log_with`.
pub(crate) fn scrub_window_with(
    bytes: &[u8],
    lo: usize,
    hi: usize,
    spans: &impl Fn(&str) -> Vec<Range<usize>>,
    redact: &impl Fn(&str) -> String,
) -> (String, usize, usize) {
    let mut lo = lo.min(bytes.len());
    let mut hi = hi.min(bytes.len());
    while lo < bytes.len() && bytes[lo] & 0xc0 == 0x80 {
        lo += 1;
    }
    hi = hi.max(lo);
    while hi > lo && hi < bytes.len() && bytes[hi] & 0xc0 == 0x80 {
        hi -= 1;
    }
    if let Err(error) = std::str::from_utf8(&bytes[lo..hi])
        && error.error_len().is_none()
    {
        hi = lo + error.valid_up_to();
    }

    let text = String::from_utf8_lossy(bytes);
    let (text_lo, text_hi) = if matches!(text, Cow::Borrowed(_)) {
        (lo, hi)
    } else {
        let start = String::from_utf8_lossy(&bytes[..lo]).len();
        (start, start + String::from_utf8_lossy(&bytes[lo..hi]).len())
    };

    let mut page = Cow::Borrowed(&text.as_bytes()[text_lo..text_hi]);
    for span in spans(&text) {
        if (span.start < text_lo && span.end > text_lo)
            || (span.start < text_hi && span.end > text_hi)
        {
            let a = span.start.max(text_lo) - text_lo;
            let b = span.end.min(text_hi) - text_lo;
            if a < b {
                page.to_mut()[a..b].fill(b'*');
            }
        }
    }
    let scrubbed = redact(&String::from_utf8_lossy(&page));
    (scrubbed, lo, hi)
}

/// Read a paged slice from an uncompressed file with overlap-window scrubbing and optional grep.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_uncompressed_page_with(
    path: &Path,
    span_start: u64,
    span_end: Option<u64>,
    offset: Option<u64>,
    limit: u64,
    grep: Option<&GrepMatcher>,
    context: usize,
    spans: &impl Fn(&str) -> Vec<Range<usize>>,
    redact: &impl Fn(&str) -> String,
) -> anyhow::Result<TerminalReadPage> {
    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    let slice_start = span_start.min(file_len);
    let slice_end = span_end.unwrap_or(file_len).min(file_len).max(slice_start);
    let slice_len = slice_end - slice_start;

    if let Some(matcher) = grep {
        file.seek(SeekFrom::Start(slice_start))?;
        let mut reader = BufReader::new(file.take(slice_len));
        return grep_stream_lines(&mut reader, Some(slice_len), offset, limit, matcher, redact);
    }

    let rel_start = offset
        .unwrap_or_else(|| slice_len.saturating_sub(limit))
        .min(slice_len);
    let rel_end = rel_start.saturating_add(limit).min(slice_len);

    let abs_start = slice_start + rel_start;
    let abs_end = slice_start + rel_end;
    let ctx = context as u64 + 3;
    let base = abs_start.saturating_sub(ctx).max(slice_start);
    let stop = abs_end.saturating_add(ctx).min(slice_end);

    file.seek(SeekFrom::Start(base))?;
    let mut bytes = Vec::with_capacity((stop - base) as usize);
    file.take(stop - base).read_to_end(&mut bytes)?;

    let (text, lo, hi) = scrub_window_with(
        &bytes,
        (abs_start - base) as usize,
        (abs_end - base) as usize,
        spans,
        redact,
    );
    let out_start = (base - slice_start) + lo as u64;
    let out_end = (base - slice_start) + hi as u64;
    Ok(TerminalReadPage {
        text,
        start: out_start,
        end: out_end,
        total_bytes: slice_len,
        eof: out_end >= slice_len,
        truncated_middle_bytes: 0,
        partial_remote_offline: false,
        notice: None,
    })
}

/// Read a paged slice from a zstd-compressed file (`raw.log.zst`) with streaming decompression,
/// overlap-window scrubbing, and optional grep.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_zst_page_with(
    path: &Path,
    span_start: u64,
    span_end: Option<u64>,
    offset: Option<u64>,
    limit: u64,
    grep: Option<&GrepMatcher>,
    context: usize,
    spans: &impl Fn(&str) -> Vec<Range<usize>>,
    redact: &impl Fn(&str) -> String,
) -> anyhow::Result<TerminalReadPage> {
    let file = std::fs::File::open(path)?;
    let mut dec = zstd::stream::Decoder::new(file)?;
    let ctx = context as u64 + 3;

    // Stream through the decompressed data, respecting `[span_start, span_end)` without
    // buffering the entire file into RAM.
    if let Some(matcher) = grep {
        if span_start > 0 {
            std::io::copy(&mut dec.by_ref().take(span_start), &mut std::io::sink())?;
        }
        return match span_end {
            Some(se) => {
                let max_len = se.saturating_sub(span_start);
                let mut reader = BufReader::new(dec.take(max_len));
                grep_stream_lines(&mut reader, None, offset, limit, matcher, redact)
            }
            None => {
                let mut reader = BufReader::new(dec);
                grep_stream_lines(&mut reader, None, offset, limit, matcher, redact)
            }
        };
    }

    match offset {
        Some(rel_start_req) => {
            let abs_target_start = span_start.saturating_add(rel_start_req);
            let abs_base = abs_target_start.saturating_sub(ctx).max(span_start);
            let abs_target_end = abs_target_start.saturating_add(limit);
            let abs_stop = match span_end {
                Some(se) => abs_target_end.saturating_add(ctx).min(se),
                None => abs_target_end.saturating_add(ctx),
            };

            let mut window = Vec::new();
            let mut pos: u64 = 0;
            let mut buf = [0u8; 32 * 1024];
            loop {
                let n = dec.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let chunk_start = pos;
                let chunk_end = pos + n as u64;
                pos = chunk_end;

                if chunk_end > abs_base && chunk_start < abs_stop {
                    let lo = chunk_start.max(abs_base);
                    let hi = chunk_end.min(abs_stop);
                    let s = (lo - chunk_start) as usize;
                    let e = (hi - chunk_start) as usize;
                    window.extend_from_slice(&buf[s..e]);
                }
                if let Some(se) = span_end
                    && pos >= se
                {
                    break;
                }
            }

            let slice_start = span_start.min(pos);
            let slice_end = span_end.unwrap_or(pos).min(pos).max(slice_start);
            let slice_len = slice_end - slice_start;
            if rel_start_req >= slice_len {
                return Ok(TerminalReadPage {
                    text: String::new(),
                    start: slice_len,
                    end: slice_len,
                    total_bytes: slice_len,
                    eof: true,
                    truncated_middle_bytes: 0,
                    partial_remote_offline: false,
                    notice: None,
                });
            }

            let rel_start = rel_start_req;
            let rel_end = rel_start.saturating_add(limit).min(slice_len);
            let actual_abs_start = slice_start + rel_start;
            let actual_abs_end = slice_start + rel_end;
            let window_lo = actual_abs_start.saturating_sub(abs_base) as usize;
            let window_hi = actual_abs_end.saturating_sub(abs_base) as usize;

            let (text, lo, hi) = scrub_window_with(&window, window_lo, window_hi, spans, redact);
            let out_start = abs_base.saturating_sub(slice_start) + lo as u64;
            let out_end = abs_base.saturating_sub(slice_start) + hi as u64;
            Ok(TerminalReadPage {
                text,
                start: out_start,
                end: out_end,
                total_bytes: slice_len,
                eof: out_end >= slice_len,
                truncated_middle_bytes: 0,
                partial_remote_offline: false,
                notice: None,
            })
        }
        None => {
            // Tail read: keep a rolling buffer of the last `limit + ctx` bytes in `[span_start, span_end)`.
            let cap = limit.saturating_add(ctx) as usize;
            let mut ring: VecDeque<u8> = VecDeque::with_capacity(cap.min(256 * 1024));
            let mut pos: u64 = 0;
            let mut slice_len: u64 = 0;
            let mut buf = [0u8; 32 * 1024];
            loop {
                let n = dec.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let chunk_start = pos;
                let chunk_end = pos + n as u64;
                pos = chunk_end;

                let keep_lo = chunk_start.max(span_start);
                let keep_hi = match span_end {
                    Some(se) => chunk_end.min(se),
                    None => chunk_end,
                };
                if keep_hi > keep_lo {
                    let s = (keep_lo - chunk_start) as usize;
                    let e = (keep_hi - chunk_start) as usize;
                    let chunk = &buf[s..e];
                    slice_len += chunk.len() as u64;
                    if chunk.len() >= cap {
                        ring.clear();
                        ring.extend(&chunk[chunk.len() - cap..]);
                    } else {
                        let overflow = (ring.len() + chunk.len()).saturating_sub(cap);
                        if overflow > 0 {
                            ring.drain(..overflow);
                        }
                        ring.extend(chunk);
                    }
                }
                if let Some(se) = span_end
                    && pos >= se
                {
                    break;
                }
            }

            let window: Vec<u8> = ring.into_iter().collect();
            let base_rel = slice_len.saturating_sub(window.len() as u64);
            let rel_start = slice_len.saturating_sub(limit);
            let lo_req = (rel_start - base_rel) as usize;
            let hi_req = window.len();
            let (text, lo, hi) = scrub_window_with(&window, lo_req, hi_req, spans, redact);
            let out_start = base_rel + lo as u64;
            let out_end = base_rel + hi as u64;
            Ok(TerminalReadPage {
                text,
                start: out_start,
                end: out_end,
                total_bytes: slice_len,
                eof: out_end >= slice_len,
                truncated_middle_bytes: 0,
                partial_remote_offline: false,
                notice: None,
            })
        }
    }
}

/// Read a paged slice from an in-memory string (replicated `plain_summary` / `output_preview`).
fn read_memory_page(
    source: &str,
    offset: Option<u64>,
    limit: u64,
    grep: Option<&GrepMatcher>,
    partial_remote_offline: bool,
    notice: Option<String>,
) -> anyhow::Result<TerminalReadPage> {
    let bytes = source.as_bytes();
    let total = bytes.len() as u64;
    if let Some(matcher) = grep {
        let mut cursor = std::io::Cursor::new(bytes);
        let mut page = grep_stream_lines(&mut cursor, Some(total), offset, limit, matcher, &|s| {
            tools::secrets::redact(s).into_owned()
        })?;
        page.partial_remote_offline = partial_remote_offline;
        page.notice = notice;
        return Ok(page);
    }

    let start = offset
        .unwrap_or_else(|| total.saturating_sub(limit))
        .min(total);
    let end = start.saturating_add(limit).min(total);
    let ctx = tools::secrets::max_literal_len() as u64 + 3;
    let base = start.saturating_sub(ctx);
    let stop = end.saturating_add(ctx).min(total);
    let window = &bytes[base as usize..stop as usize];
    let (text, lo, hi) = scrub_window_with(
        window,
        (start - base) as usize,
        (end - base) as usize,
        &tools::secrets::redact_spans,
        &|s| tools::secrets::redact(s).into_owned(),
    );
    let out_start = base + lo as u64;
    let out_end = base + hi as u64;
    Ok(TerminalReadPage {
        text,
        start: out_start,
        end: out_end,
        total_bytes: total,
        eof: out_end >= total,
        truncated_middle_bytes: 0,
        partial_remote_offline,
        notice,
    })
}

/// Per-line read cap for [`grep_stream_lines`] (256 KiB) so pathological newline-free
/// output streams cannot grow line buffers unboundedly.
const MAX_GREP_LINE_BYTES: usize = 256 * 1024;

/// Read up to `max_bytes` from `reader` stopping at the first `b'\n'` (inclusive).
/// Returns `(bytes_read, saw_newline)`.
fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<(usize, bool)> {
    buf.clear();
    let mut total = 0usize;
    while total < max_bytes {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok((total, false));
        }
        let scan_len = avail.len().min(max_bytes - total);
        if let Some(nl) = avail[..scan_len].iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            total += take;
            return Ok((total, true));
        }
        buf.extend_from_slice(&avail[..scan_len]);
        reader.consume(scan_len);
        total += scan_len;
    }
    Ok((total, false))
}

/// Stream lines from `reader`, redacting each line BEFORE applying `matcher`, and collect up to
/// `limit` bytes of `<line_no>: <line>\n` matches starting from byte offset `offset.unwrap_or(0)`.
fn grep_stream_lines(
    reader: &mut impl BufRead,
    known_total: Option<u64>,
    offset: Option<u64>,
    limit: u64,
    matcher: &GrepMatcher,
    redact: &impl Fn(&str) -> String,
) -> anyhow::Result<TerminalReadPage> {
    let min_offset = match known_total {
        Some(t) => offset.unwrap_or(0).min(t),
        None => offset.unwrap_or(0),
    };
    let mut raw_line = Vec::new();
    let mut pos: u64 = 0;
    let mut line_no: u64 = 0;
    let mut at_line_start = true;
    let mut out = String::new();
    let mut first_match_start: Option<u64> = None;
    let mut last_scanned_end: u64 = min_offset;
    let mut reached_limit = false;

    loop {
        let (n, saw_newline) = read_bounded_line(reader, &mut raw_line, MAX_GREP_LINE_BYTES)?;
        if n == 0 {
            break;
        }
        if at_line_start {
            line_no += 1;
        }
        at_line_start = saw_newline;

        let line_start = pos;
        let line_end = pos + n as u64;
        pos = line_end;
        if line_end <= min_offset {
            continue;
        }

        let lossy = String::from_utf8_lossy(&raw_line);
        let trimmed = lossy.trim_end_matches(['\r', '\n']);
        // Redact BEFORE grep matching so grep can never probe vaulted secrets.
        let clean = redact(trimmed);
        if matcher.is_match(&clean) {
            let formatted = format!("{line_no}: {clean}\n");
            if !out.is_empty() && (out.len() + formatted.len()) as u64 > limit {
                reached_limit = true;
                break;
            }
            if first_match_start.is_none() {
                first_match_start = Some(line_start);
            }
            if formatted.len() as u64 > limit {
                let mut cut = limit as usize;
                while cut > 0 && !formatted.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.push_str(&formatted[..cut]);
                last_scanned_end = line_end;
                reached_limit = match known_total {
                    Some(t) => line_end < t,
                    None => !reader.fill_buf()?.is_empty(),
                };
                break;
            }
            out.push_str(&formatted);
        }
        last_scanned_end = line_end;
    }

    let total_bytes = known_total.unwrap_or(if reached_limit {
        last_scanned_end.max(pos)
    } else {
        pos
    });
    let start = first_match_start.unwrap_or_else(|| min_offset.min(total_bytes));
    let end = if reached_limit {
        last_scanned_end
    } else {
        total_bytes
    };
    Ok(TerminalReadPage {
        text: out,
        start,
        end,
        total_bytes,
        eof: !reached_limit && end >= total_bytes,
        truncated_middle_bytes: 0,
        partial_remote_offline: false,
        notice: None,
    })
}

/// Scrub secrets from a [`TerminalEvent::Input`] (`text` and any [`tools::pty::Key::Paste`]),
/// clearing both if `suppressed_echo_off` is set.
pub(crate) fn scrub_terminal_event(ev: &mut TerminalEvent) {
    scrub_terminal_event_with(ev, &|s| tools::secrets::redact(s).into_owned());
}

fn scrub_terminal_event_with(ev: &mut TerminalEvent, redact: &impl Fn(&str) -> String) {
    if let TerminalEvent::Input {
        text,
        keys,
        suppressed_echo_off,
        ..
    } = ev
    {
        if *suppressed_echo_off {
            *text = None;
            keys.clear();
        } else {
            if let Some(t) = text {
                let clean = redact(t);
                if clean != *t {
                    *t = clean;
                }
            }
            for key in keys.iter_mut() {
                if let tools::pty::Key::Paste(s) = key {
                    let clean = redact(s);
                    if clean != *s {
                        *s = clean;
                    }
                }
            }
        }
    }
}

/// Write an event line to `<data_dir>/terminals/<id>/events.jsonl` with 0700 dir / 0600 file perms.
fn append_event_sync(
    data_dir: &Path,
    id: &TerminalRecordId,
    ev: &TerminalEvent,
) -> anyhow::Result<()> {
    let dir = terminal_dir(data_dir, id);
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }

    let path = events_jsonl_path(data_dir, id);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    let mut scrubbed = ev.clone();
    scrub_terminal_event(&mut scrubbed);
    let mut line = serde_json::to_string(&scrubbed)?;
    line.push('\n');
    file.write_all(line.as_bytes())?;
    Ok(())
}

/// Read paginated events from `<data_dir>/terminals/<id>/events.jsonl`, re-scrubbing input text
/// and pasted key payloads.
fn read_events_sync(
    data_dir: &Path,
    id: &TerminalRecordId,
    after_index: Option<u64>,
    limit: u32,
) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
    let path = events_jsonl_path(data_dir, id);
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0, true)),
        Err(e) => return Err(e.into()),
    };
    let reader = BufReader::new(file);
    let start_idx = after_index.unwrap_or(0);
    let max_items = limit as usize;

    let mut events = Vec::new();
    let mut total: u64 = 0;

    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(mut ev) = serde_json::from_str::<TerminalEvent>(trimmed) else {
            continue;
        };
        if total >= start_idx && events.len() < max_items {
            scrub_terminal_event(&mut ev);
            events.push(ev);
        }
        total += 1;
    }

    let next_index = start_idx.saturating_add(events.len() as u64).min(total);
    let eof = next_index >= total;
    Ok((events, next_index, eof))
}

impl Store {
    /// Insert (or upsert preserving sticky-true visibility) a `terminal_records` row and update FTS5.
    pub async fn terminal_insert(&self, rec: &TerminalRecord) -> anyhow::Result<()> {
        TerminalRecordId::parse(rec.id.as_str()).map_err(|e| anyhow::anyhow!(e))?;
        let mut tx = self.begin_write().await?;

        let existing: Option<(i64, String)> = sqlx::query_as(
            "SELECT agent_visible, visible_sessions_json FROM terminal_records WHERE id = ?",
        )
        .bind(rec.id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let (agent_visible, visible_sessions_json) = match existing {
            Some((prev_vis, prev_json)) => {
                let vis = rec.agent_visible || prev_vis != 0;
                let prev = parse_visible_sessions(&prev_json);
                let merged = merge_visible_sessions(&prev, &rec.visible_sessions);
                (vis, serialize_visible_sessions(&merged))
            }
            None => (
                rec.agent_visible,
                serialize_visible_sessions(&rec.visible_sessions),
            ),
        };

        sqlx::query(
            "INSERT INTO terminal_records ( \
                 id, kind, engine, session_id, job_id, call_id, name, command, cwd, last_cwd, \
                 state, exit, exit_code, started_ms, ended_ms, rows, cols, agent_visible, \
                 visible_sessions_json, pinned, has_shell_integration, total_raw_bytes, \
                 total_plain_bytes, raw_truncated_bytes, raw_head_bytes, raw_compressed, \
                 disk_bytes, plain_summary, updated_ms \
             ) VALUES ( \
                 ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
                 ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, \
                 ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, \
                 ?27, ?28, ?29 \
             ) ON CONFLICT(id) DO UPDATE SET \
                 kind = excluded.kind, \
                 engine = excluded.engine, \
                 session_id = excluded.session_id, \
                 job_id = excluded.job_id, \
                 call_id = excluded.call_id, \
                 name = excluded.name, \
                 command = excluded.command, \
                 cwd = excluded.cwd, \
                 last_cwd = COALESCE(excluded.last_cwd, terminal_records.last_cwd), \
                 state = excluded.state, \
                 exit = excluded.exit, \
                 exit_code = excluded.exit_code, \
                 started_ms = excluded.started_ms, \
                 ended_ms = excluded.ended_ms, \
                 rows = excluded.rows, \
                 cols = excluded.cols, \
                 agent_visible = MAX(terminal_records.agent_visible, excluded.agent_visible), \
                 visible_sessions_json = excluded.visible_sessions_json, \
                 pinned = excluded.pinned, \
                 has_shell_integration = MAX(terminal_records.has_shell_integration, excluded.has_shell_integration), \
                 total_raw_bytes = excluded.total_raw_bytes, \
                 total_plain_bytes = excluded.total_plain_bytes, \
                 raw_truncated_bytes = excluded.raw_truncated_bytes, \
                 raw_head_bytes = excluded.raw_head_bytes, \
                 raw_compressed = excluded.raw_compressed, \
                 disk_bytes = excluded.disk_bytes, \
                 plain_summary = excluded.plain_summary, \
                 updated_ms = excluded.updated_ms",
        )
        .bind(rec.id.as_str())
        .bind(rec.kind.as_str())
        .bind(&rec.engine)
        .bind(rec.session_id.map(|s| s.to_string()))
        .bind(&rec.job_id)
        .bind(&rec.call_id)
        .bind(&rec.name)
        .bind(&rec.command)
        .bind(&rec.cwd)
        .bind(&rec.last_cwd)
        .bind(rec.state.as_str())
        .bind(&rec.exit)
        .bind(rec.exit_code.map(i64::from))
        .bind(rec.started_ms)
        .bind(rec.ended_ms)
        .bind(rec.rows.map(i64::from))
        .bind(rec.cols.map(i64::from))
        .bind(i64::from(agent_visible))
        .bind(&visible_sessions_json)
        .bind(i64::from(rec.pinned))
        .bind(i64::from(rec.has_shell_integration))
        .bind(to_i64(rec.total_raw_bytes))
        .bind(to_i64(rec.total_plain_bytes))
        .bind(to_i64(rec.raw_truncated_bytes))
        .bind(to_i64(rec.raw_head_bytes))
        .bind(i64::from(rec.raw_compressed))
        .bind(to_i64(rec.disk_bytes))
        .bind(&rec.plain_summary)
        .bind(rec.updated_ms)
        .execute(&mut *tx)
        .await?;

        reindex_fts_in(&mut tx, rec.id.as_str(), None, true).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Update an existing `terminal_records` row (inserting if missing) while preserving
    /// monotonic `agent_visible` and unioned `visible_sessions`.
    pub async fn terminal_update(&self, rec: &TerminalRecord) -> anyhow::Result<()> {
        self.terminal_insert(rec).await
    }

    /// Mark an owner terminal as agent-visible (`agent_visible = 1`) and append `session` to its
    /// deduplicated `visible_sessions` list. Returns `true` if the row was updated.
    pub async fn terminal_mark_visible(
        &self,
        id: &TerminalRecordId,
        session: SessionId,
    ) -> anyhow::Result<bool> {
        let mut tx = self.begin_write().await?;
        let row: Option<(i64, String)> = sqlx::query_as(
            "SELECT agent_visible, visible_sessions_json FROM terminal_records WHERE id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let Some((was_visible, json)) = row else {
            return Ok(false);
        };
        let mut sessions = parse_visible_sessions(&json);
        let already_present = sessions.contains(&session);
        if !already_present {
            sessions.push(session);
        }
        if was_visible != 0 && already_present {
            return Ok(false);
        }

        let updated_json = serialize_visible_sessions(&sessions);
        let now_ms = platform::time::now_ms_i64();
        sqlx::query(
            "UPDATE terminal_records \
             SET agent_visible = 1, visible_sessions_json = ?, updated_ms = ? \
             WHERE id = ?",
        )
        .bind(&updated_json)
        .bind(now_ms)
        .bind(id.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Upsert a segmented command row in `terminal_commands` and refresh the parent's FTS5 row.
    pub async fn terminal_command_put(&self, cmd: &TerminalCommand) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;

        // Respect both PRIMARY KEY(id) and UNIQUE(terminal_id, seq).
        let existing_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM terminal_commands WHERE terminal_id = ? AND seq = ?",
        )
        .bind(cmd.terminal_id.as_str())
        .bind(i64::from(cmd.seq))
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(prev_id) = existing_id
            && prev_id != cmd.id
        {
            sqlx::query(
                "UPDATE terminal_commands SET \
                     command_text = ?1, cwd = ?2, exit_code = ?3, started_ms = ?4, ended_ms = ?5, \
                     raw_start = ?6, raw_end = ?7, plain_start = ?8, plain_end = ?9, \
                     output_preview = ?10 \
                 WHERE id = ?11",
            )
            .bind(&cmd.command_text)
            .bind(&cmd.cwd)
            .bind(cmd.exit_code.map(i64::from))
            .bind(cmd.started_ms)
            .bind(cmd.ended_ms)
            .bind(to_i64(cmd.raw_start))
            .bind(cmd.raw_end.map(to_i64))
            .bind(to_i64(cmd.plain_start))
            .bind(cmd.plain_end.map(to_i64))
            .bind(&cmd.output_preview)
            .bind(&prev_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO terminal_commands ( \
                     id, terminal_id, seq, command_text, cwd, exit_code, started_ms, ended_ms, \
                     raw_start, raw_end, plain_start, plain_end, output_preview \
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                 ON CONFLICT(id) DO UPDATE SET \
                     command_text = excluded.command_text, \
                     cwd = excluded.cwd, \
                     exit_code = excluded.exit_code, \
                     started_ms = excluded.started_ms, \
                     ended_ms = excluded.ended_ms, \
                     raw_start = excluded.raw_start, \
                     raw_end = excluded.raw_end, \
                     plain_start = excluded.plain_start, \
                     plain_end = excluded.plain_end, \
                     output_preview = excluded.output_preview",
            )
            .bind(&cmd.id)
            .bind(cmd.terminal_id.as_str())
            .bind(i64::from(cmd.seq))
            .bind(&cmd.command_text)
            .bind(&cmd.cwd)
            .bind(cmd.exit_code.map(i64::from))
            .bind(cmd.started_ms)
            .bind(cmd.ended_ms)
            .bind(to_i64(cmd.raw_start))
            .bind(cmd.raw_end.map(to_i64))
            .bind(to_i64(cmd.plain_start))
            .bind(cmd.plain_end.map(to_i64))
            .bind(&cmd.output_preview)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "UPDATE terminal_records SET has_shell_integration = 1 \
             WHERE id = ? AND has_shell_integration = 0",
        )
        .bind(cmd.terminal_id.as_str())
        .execute(&mut *tx)
        .await?;

        reindex_fts_in(&mut tx, cmd.terminal_id.as_str(), None, true).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Return all segmented commands for terminal `id` ordered by `seq ASC`, enforcing `scope`.
    pub async fn terminal_commands(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Vec<TerminalCommand>> {
        let mut sql = String::from(
            "SELECT c.id, c.terminal_id, c.seq, c.command_text, c.cwd, c.exit_code, \
             c.started_ms, c.ended_ms, c.raw_start, c.raw_end, c.plain_start, c.plain_end, \
             c.output_preview \
             FROM terminal_commands c \
             INNER JOIN terminal_records r ON r.id = c.terminal_id \
             WHERE c.terminal_id = ?",
        );
        if scope == VisibilityScope::Agent {
            sql.push_str(" AND r.agent_visible = 1");
        }
        sql.push_str(" ORDER BY c.seq ASC");

        let rows: Vec<CommandRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.as_str())
            .fetch_all(&self.read)
            .await?;
        Ok(rows.into_iter().map(CommandRow::into_command).collect())
    }

    /// Persist a periodic plain-text render checkpoint and reindex local FTS5 from `plain_path`.
    #[allow(clippy::too_many_arguments)]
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
    ) -> anyhow::Result<()> {
        let full_plain = read_plain_for_fts(plain_path).await;
        let now_ms = platform::time::now_ms_i64();

        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE terminal_records SET \
                 plain_summary = ?1, \
                 total_raw_bytes = ?2, \
                 total_plain_bytes = ?3, \
                 raw_truncated_bytes = ?4, \
                 raw_head_bytes = ?5, \
                 last_cwd = COALESCE(?6, last_cwd), \
                 updated_ms = ?7 \
             WHERE id = ?8",
        )
        .bind(plain_summary)
        .bind(to_i64(total_raw_bytes))
        .bind(to_i64(total_plain_bytes))
        .bind(to_i64(raw_truncated_bytes))
        .bind(to_i64(raw_head_bytes))
        .bind(last_cwd)
        .bind(now_ms)
        .bind(id.as_str())
        .execute(&mut *tx)
        .await?;

        reindex_fts_in(&mut tx, id.as_str(), full_plain.as_deref(), false).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Persist terminal settlement metadata, compression/disk counters, and final FTS5 index.
    pub async fn terminal_finalize(&self, fin: &TerminalFinalize) -> anyhow::Result<()> {
        let full_plain = read_plain_for_fts(&fin.plain_path).await;
        let now_ms = platform::time::now_ms_i64();

        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE terminal_records SET \
                 state = ?1, \
                 exit = ?2, \
                 exit_code = ?3, \
                 ended_ms = ?4, \
                 last_cwd = COALESCE(?5, last_cwd), \
                 has_shell_integration = MAX(has_shell_integration, ?6), \
                 total_raw_bytes = ?7, \
                 total_plain_bytes = ?8, \
                 raw_truncated_bytes = ?9, \
                 raw_head_bytes = ?10, \
                 raw_compressed = ?11, \
                 disk_bytes = ?12, \
                 plain_summary = ?13, \
                 updated_ms = ?14 \
             WHERE id = ?15",
        )
        .bind(fin.state.as_str())
        .bind(&fin.exit)
        .bind(fin.exit_code.map(i64::from))
        .bind(fin.ended_ms)
        .bind(&fin.last_cwd)
        .bind(i64::from(fin.has_shell_integration))
        .bind(to_i64(fin.total_raw_bytes))
        .bind(to_i64(fin.total_plain_bytes))
        .bind(to_i64(fin.raw_truncated_bytes))
        .bind(to_i64(fin.raw_head_bytes))
        .bind(i64::from(fin.raw_compressed))
        .bind(to_i64(fin.disk_bytes))
        .bind(&fin.plain_summary)
        .bind(now_ms)
        .bind(fin.id.as_str())
        .execute(&mut *tx)
        .await?;

        reindex_fts_in(&mut tx, fin.id.as_str(), full_plain.as_deref(), false).await?;
        tx.commit().await?;
        self.terminal_gc_notify.notify_one();
        Ok(())
    }

    /// Append one [`TerminalEvent`] JSON line to `<data_dir>/terminals/<id>/events.jsonl`.
    pub async fn terminal_append_event(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        ev: &TerminalEvent,
    ) -> anyhow::Result<()> {
        TerminalRecordId::parse(id.as_str()).map_err(|e| anyhow::anyhow!(e))?;
        let data_dir = data_dir.to_path_buf();
        let id = id.clone();
        let ev = ev.clone();
        tokio::task::spawn_blocking(move || append_event_sync(&data_dir, &id, &ev))
            .await
            .context("terminal_append_event task")?
    }

    /// Read paginated [`TerminalEvent`] rows from `<data_dir>/terminals/<id>/events.jsonl`,
    /// enforcing `scope`. Returns `(events, next_index, eof)`.
    pub async fn terminal_read_events(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
        TerminalRecordId::parse(id.as_str()).map_err(|e| anyhow::anyhow!(e))?;
        let Some(_rec) = self.terminal_get(id, scope).await? else {
            anyhow::bail!("terminal not found");
        };
        let data_dir = data_dir.to_path_buf();
        let id = id.clone();
        let limit = limit
            .unwrap_or(DEFAULT_EVENTS_LIMIT)
            .clamp(1, MAX_EVENTS_LIMIT);
        tokio::task::spawn_blocking(move || read_events_sync(&data_dir, &id, after_index, limit))
            .await
            .context("terminal_read_events task")?
    }

    /// Fetch a single `TerminalRecord` by id, enforcing `scope`.
    pub async fn terminal_get(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        let mut sql = format!("SELECT {RECORD_COLS} FROM terminal_records WHERE id = ?");
        if scope == VisibilityScope::Agent {
            sql.push_str(" AND agent_visible = 1");
        }
        let row: Option<RecordRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.as_str())
            .fetch_optional(&self.read)
            .await?;
        Ok(row.map(RecordRow::into_record))
    }

    /// Resolve the most recent `TerminalRecordId` for a `(session, job_id)` pair.
    pub async fn terminal_id_for_job(
        &self,
        session: SessionId,
        job_id: &str,
    ) -> anyhow::Result<Option<TerminalRecordId>> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM terminal_records \
             WHERE session_id = ? AND job_id = ? \
             ORDER BY started_ms DESC, id DESC LIMIT 1",
        )
        .bind(session.to_string())
        .bind(job_id)
        .fetch_optional(&self.read)
        .await?;
        Ok(id.map(TerminalRecordId))
    }

    /// List terminal records matching `filter` with keyset pagination, enforcing `scope`.
    pub async fn terminal_list(
        &self,
        filter: &TerminalListFilter,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalListPage> {
        let limit = filter
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);

        let mut sql = format!("SELECT {RECORD_COLS_R} FROM terminal_records r WHERE 1=1");
        enum BindVal {
            Text(String),
            Int(i64),
        }
        let mut binds: Vec<BindVal> = Vec::new();

        if scope == VisibilityScope::Agent || filter.agent_visible_only {
            sql.push_str(" AND r.agent_visible = 1");
        }
        if let Some(kind) = filter.kind {
            sql.push_str(" AND r.kind = ?");
            binds.push(BindVal::Text(kind.as_str().to_owned()));
        }
        if let Some(engine) = &filter.engine {
            sql.push_str(" AND r.engine = ?");
            binds.push(BindVal::Text(engine.clone()));
        }
        if let Some(session_id) = filter.session_id {
            sql.push_str(" AND r.session_id = ?");
            binds.push(BindVal::Text(session_id.to_string()));
        }
        if let Some(state) = filter.state {
            sql.push_str(" AND r.state = ?");
            binds.push(BindVal::Text(state.as_str().to_owned()));
        }
        if filter.pinned_only {
            sql.push_str(" AND r.pinned = 1");
        }
        if let Some(raw_q) = filter.query.as_deref() {
            let trimmed = raw_q.trim();
            if !trimmed.is_empty() {
                let expr = fts_query(trimmed);
                if !expr.is_empty() {
                    sql.push_str(
                        " AND r.id IN (SELECT terminal_id FROM terminal_history_fts \
                         WHERE terminal_history_fts MATCH ?)",
                    );
                    binds.push(BindVal::Text(expr));
                } else {
                    let like = format!("%{trimmed}%");
                    sql.push_str(
                        " AND (r.command LIKE ? OR COALESCE(r.name, '') LIKE ? \
                         OR r.cwd LIKE ? OR r.plain_summary LIKE ?)",
                    );
                    for _ in 0..4 {
                        binds.push(BindVal::Text(like.clone()));
                    }
                }
            }
        }
        if let Some(before) = &filter.before {
            sql.push_str(" AND (r.started_ms < ? OR (r.started_ms = ? AND r.id < ?))");
            binds.push(BindVal::Int(before.started_ms));
            binds.push(BindVal::Int(before.started_ms));
            binds.push(BindVal::Text(before.id.as_str().to_owned()));
        }

        sql.push_str(" ORDER BY r.started_ms DESC, r.id DESC LIMIT ?");
        binds.push(BindVal::Int(i64::from(limit) + 1));

        let mut q = sqlx::query_as::<_, RecordRow>(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                BindVal::Text(t) => q.bind(t),
                BindVal::Int(i) => q.bind(i),
            };
        }

        let mut records: Vec<TerminalRecord> = q
            .fetch_all(&self.read)
            .await?
            .into_iter()
            .map(RecordRow::into_record)
            .collect();

        let has_more = records.len() > limit as usize;
        records.truncate(limit as usize);
        let next_cursor = if has_more {
            records.last().map(|r| TerminalCursor {
                started_ms: r.started_ms,
                id: r.id.clone(),
            })
        } else {
            None
        };

        Ok(TerminalListPage {
            records,
            next_cursor,
            has_more,
        })
    }

    /// Full-text search across `terminal_history_fts` joined with `terminal_records`, enforcing `scope`.
    pub async fn terminal_search(
        &self,
        query: &str,
        limit: u32,
        scope: VisibilityScope,
    ) -> anyhow::Result<SearchPage<TerminalSearchHit>> {
        let limit = limit.clamp(1, ::search::MAX_LIMIT);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(SearchPage::ready(Vec::new(), limit));
        }
        let expr = fts_query(trimmed);
        if expr.is_empty() {
            return Ok(SearchPage::ready(Vec::new(), limit));
        }

        let mut sql = format!(
            "SELECT {RECORD_COLS_R}, \
             snippet(terminal_history_fts, 1, '{MARK_START}', '{MARK_END}', '…', {SNIPPET_TOKENS}) AS title_snip, \
             snippet(terminal_history_fts, 2, '{MARK_START}', '{MARK_END}', '…', {SNIPPET_TOKENS}) AS cwd_snip, \
             snippet(terminal_history_fts, 3, '{MARK_START}', '{MARK_END}', '…', {SNIPPET_TOKENS}) AS cmd_snip, \
             snippet(terminal_history_fts, 4, '{MARK_START}', '{MARK_END}', '…', {SNIPPET_TOKENS}) AS body_snip \
             FROM terminal_history_fts \
             INNER JOIN terminal_records r ON r.id = terminal_history_fts.terminal_id \
             WHERE terminal_history_fts MATCH ?"
        );
        if scope == VisibilityScope::Agent {
            sql.push_str(" AND r.agent_visible = 1");
        }
        sql.push_str(
            " ORDER BY bm25(terminal_history_fts, 0.0, 4.0, 2.0, 3.0, 1.0), \
             r.started_ms DESC LIMIT ?",
        );

        let rows: Vec<SearchRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(&expr)
            .bind(i64::from(limit) + 1)
            .fetch_all(&self.read)
            .await?;

        let terms: Vec<String> = trimmed
            .split_whitespace()
            .filter(|w| w.chars().any(char::is_alphanumeric))
            .map(str::to_lowercase)
            .collect();

        let my_engine = self.engine();
        let mut hits = Vec::with_capacity(rows.len());

        for row in rows {
            let rec = row.rec.into_record();
            let chosen_raw = [
                row.cmd_snip.as_str(),
                row.body_snip.as_str(),
                row.title_snip.as_str(),
                row.cwd_snip.as_str(),
            ]
            .into_iter()
            .find(|s| s.contains(MARK_START))
            .unwrap_or(if !row.body_snip.is_empty() {
                row.body_snip.as_str()
            } else {
                rec.command.as_str()
            });

            let (mut snippet, mut ranges) = strip_snippet_markers(chosen_raw);
            if let Cow::Owned(redacted) = tools::secrets::redact(&snippet) {
                snippet = redacted;
                ranges.clear();
            }

            let command_seq = if rec.has_shell_integration && !terms.is_empty() {
                self.matching_command_seq(&rec.id, &terms).await?
            } else {
                None
            };

            let href = match command_seq {
                Some(seq) => format!("{}#cmd-{seq}", rec.id.href()),
                None => rec.id.href(),
            };
            let is_local_transcript = rec.engine.is_empty() || rec.engine == my_engine;

            hits.push(TerminalSearchHit {
                id: rec.id,
                href,
                kind: rec.kind,
                engine: rec.engine,
                session_id: rec.session_id,
                name: rec.name,
                command: rec.command,
                cwd: rec.cwd,
                state: rec.state,
                exit: rec.exit,
                started_ms: rec.started_ms,
                ended_ms: rec.ended_ms,
                pinned: rec.pinned,
                agent_visible: rec.agent_visible,
                command_seq,
                is_local_transcript,
                snippet,
                ranges,
            });
        }

        Ok(SearchPage::ready(hits, limit))
    }

    async fn matching_command_seq(
        &self,
        id: &TerminalRecordId,
        terms: &[String],
    ) -> anyhow::Result<Option<u32>> {
        let rows: Vec<(i64, Option<String>, String)> = sqlx::query_as(
            "SELECT seq, command_text, output_preview FROM terminal_commands \
             WHERE terminal_id = ? ORDER BY seq ASC",
        )
        .bind(id.as_str())
        .fetch_all(&self.read)
        .await?;

        for (seq, cmd_text, preview) in rows {
            let cmd_lower = cmd_text.as_deref().unwrap_or("").to_lowercase();
            let prev_lower = preview.to_lowercase();
            if terms
                .iter()
                .all(|t| cmd_lower.contains(t) || prev_lower.contains(t))
            {
                return Ok(u32::try_from(seq).ok());
            }
        }
        Ok(None)
    }

    /// Read a paged transcript slice (`plain` or `raw`, supporting `.zst`, `command_seq`,
    /// `grep`, and read-time boundary-overlap secret scrubbing), enforcing `scope`.
    pub async fn terminal_read_page(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        req: &TerminalReadPageReq,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage> {
        TerminalRecordId::parse(id.as_str()).map_err(|e| anyhow::anyhow!(e))?;
        let Some(rec) = self.terminal_get(id, scope).await? else {
            anyhow::bail!("terminal not found");
        };

        let limit = u64::from(
            req.limit
                .unwrap_or(DEFAULT_READ_LIMIT)
                .clamp(1, MAX_READ_LIMIT),
        );
        let grep = req
            .grep
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(GrepMatcher::compile)
            .transpose()?;

        let cmd_row = if let Some(seq) = req.command_seq {
            let row: Option<CommandRow> = sqlx::query_as(
                "SELECT id, terminal_id, seq, command_text, cwd, exit_code, \
                 started_ms, ended_ms, raw_start, raw_end, plain_start, plain_end, output_preview \
                 FROM terminal_commands WHERE terminal_id = ? AND seq = ?",
            )
            .bind(id.as_str())
            .bind(i64::from(seq))
            .fetch_optional(&self.read)
            .await?;
            let Some(row) = row else {
                anyhow::bail!("command #{seq} not found");
            };
            Some(row.into_command())
        } else {
            None
        };

        let (span_start, span_end) = match (&cmd_row, req.stream) {
            (Some(c), ReadStream::Plain) => (c.plain_start, c.plain_end),
            (Some(c), ReadStream::Raw) => (c.raw_start, c.raw_end),
            (None, _) => (0, None),
        };

        let plain_path = plain_txt_path(data_dir, id);
        let raw_path = raw_log_path(data_dir, id);
        let zst_path = raw_zst_path(data_dir, id);
        let stream = req.stream;
        let offset = req.offset;

        let local_source = match stream {
            ReadStream::Plain => plain_path.exists().then_some((plain_path, false)),
            ReadStream::Raw => {
                if raw_path.exists() {
                    Some((raw_path, false))
                } else if zst_path.exists() {
                    Some((zst_path, true))
                } else {
                    None
                }
            }
        };

        if let Some((path, is_zst)) = local_source {
            let raw_truncated = rec.raw_truncated_bytes;
            let total_plain = rec.total_plain_bytes;
            let mut page = tokio::task::spawn_blocking(move || {
                let context = tools::secrets::max_literal_len();
                let redact = |s: &str| tools::secrets::redact(s).into_owned();
                if is_zst {
                    read_zst_page_with(
                        &path,
                        span_start,
                        span_end,
                        offset,
                        limit,
                        grep.as_ref(),
                        context,
                        &tools::secrets::redact_spans,
                        &redact,
                    )
                } else {
                    read_uncompressed_page_with(
                        &path,
                        span_start,
                        span_end,
                        offset,
                        limit,
                        grep.as_ref(),
                        context,
                        &tools::secrets::redact_spans,
                        &redact,
                    )
                }
            })
            .await
            .context("terminal_read_page task")??;

            page.truncated_middle_bytes = match stream {
                ReadStream::Raw => raw_truncated,
                ReadStream::Plain => {
                    if cmd_row.is_none() {
                        total_plain.saturating_sub(page.total_bytes)
                    } else {
                        0
                    }
                }
            };
            return Ok(page);
        }

        // Local transcript file not present: fall back to replicated summary/preview if available.
        let is_remote = !rec.engine.is_empty() && rec.engine != self.engine();
        if let Some(cmd) = &cmd_row
            && !cmd.output_preview.is_empty()
        {
            let notice = is_remote.then(|| {
                format!(
                    "owning engine {} is offline; showing replicated command preview",
                    rec.engine
                )
            });
            return read_memory_page(
                &cmd.output_preview,
                offset,
                limit,
                grep.as_ref(),
                is_remote,
                notice,
            );
        }

        if !rec.plain_summary.is_empty() {
            let notice = is_remote.then(|| {
                format!(
                    "owning engine {} is offline; showing replicated summary",
                    rec.engine
                )
            });
            return read_memory_page(
                &rec.plain_summary,
                offset,
                limit,
                grep.as_ref(),
                is_remote,
                notice,
            );
        }

        Ok(TerminalReadPage {
            text: String::new(),
            start: 0,
            end: 0,
            total_bytes: 0,
            eof: true,
            truncated_middle_bytes: rec.raw_truncated_bytes,
            partial_remote_offline: is_remote,
            notice: is_remote.then(|| {
                format!(
                    "owning engine {} is offline; no local transcript available",
                    rec.engine
                )
            }),
        })
    }

    /// Toggle `pinned` on a terminal record. Returns the updated record, or `None` if not found.
    pub async fn terminal_pin(
        &self,
        id: &TerminalRecordId,
        pinned: bool,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        let now_ms = platform::time::now_ms_i64();
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("UPDATE terminal_records SET pinned = ?, updated_ms = ? WHERE id = ?")
            .bind(i64::from(pinned))
            .bind(now_ms)
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        if n == 0 {
            return Ok(None);
        }
        self.terminal_get(id, VisibilityScope::Owner).await
    }

    /// Permanently delete a terminal record, its commands, its FTS5 row, and its local directory.
    pub async fn terminal_delete(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
    ) -> anyhow::Result<bool> {
        TerminalRecordId::parse(id.as_str()).map_err(|e| anyhow::anyhow!(e))?;
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM terminal_history_fts WHERE terminal_id = ?")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM terminal_commands WHERE terminal_id = ?")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?;
        let n = sqlx::query("DELETE FROM terminal_records WHERE id = ?")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;

        let dir = terminal_dir(data_dir, id);
        if let Err(e) = tokio::fs::remove_dir_all(&dir).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("232 terminal_delete: remove {}: {e}", dir.display());
        }
        Ok(n > 0)
    }

    /// Evict oldest unpinned non-running local terminals until tracked `disk_bytes <= max_total_bytes`.
    /// When `max_total_bytes == 0`, retention is unlimited and nothing is evicted.
    pub async fn terminal_gc(
        &self,
        data_dir: &Path,
        max_total_bytes: u64,
    ) -> anyhow::Result<TerminalGcReport> {
        let engine = self.engine();
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(disk_bytes), 0) FROM terminal_records WHERE engine = ?",
        )
        .bind(engine)
        .fetch_one(&self.read)
        .await?;
        let mut remaining = u64::try_from(total).unwrap_or(0);

        if max_total_bytes == 0 || remaining <= max_total_bytes {
            return Ok(TerminalGcReport {
                evicted_count: 0,
                freed_bytes: 0,
                remaining_bytes: remaining,
                over_cap_pinned_or_running: false,
            });
        }

        let candidates: Vec<(String, i64)> = sqlx::query_as(
            "SELECT id, disk_bytes FROM terminal_records \
             WHERE engine = ?1 AND pinned = 0 AND state != 'running' \
             ORDER BY COALESCE(ended_ms, started_ms) ASC, id ASC",
        )
        .bind(engine)
        .fetch_all(&self.read)
        .await?;

        let mut evicted_count: u64 = 0;
        let mut freed_bytes: u64 = 0;

        for (raw_id, disk) in candidates {
            if remaining <= max_total_bytes {
                break;
            }
            let Ok(id) = TerminalRecordId::parse(&raw_id) else {
                continue;
            };
            if self.terminal_gc_evict_candidate(data_dir, &id).await? {
                let bytes = u64::try_from(disk).unwrap_or(0);
                evicted_count += 1;
                freed_bytes = freed_bytes.saturating_add(bytes);
                remaining = remaining.saturating_sub(bytes);
            }
        }

        let over_cap_pinned_or_running = remaining > max_total_bytes;
        if over_cap_pinned_or_running {
            tracing::warn!(
                "234 terminal_gc: pinned/running terminals ({remaining} bytes) exceed cap ({max_total_bytes} bytes)"
            );
        }

        Ok(TerminalGcReport {
            evicted_count,
            freed_bytes,
            remaining_bytes: remaining,
            over_cap_pinned_or_running,
        })
    }

    /// Atomically evict one GC candidate only if it is STILL `pinned = 0 AND state != 'running'`
    /// inside the write transaction, preventing TOCTOU races with concurrent `terminal_pin`.
    /// Removes on-disk files only after the DB delete commits.
    pub(crate) async fn terminal_gc_evict_candidate(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
    ) -> anyhow::Result<bool> {
        let mut tx = self.begin_write().await?;
        let removed = sqlx::query(
            "DELETE FROM terminal_records WHERE id = ? AND pinned = 0 AND state != 'running'",
        )
        .bind(id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();

        if removed > 0 {
            sqlx::query("DELETE FROM terminal_history_fts WHERE terminal_id = ?")
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM terminal_commands WHERE terminal_id = ?")
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;

        if removed == 0 {
            return Ok(false);
        }

        let dir = terminal_dir(data_dir, id);
        if let Err(e) = tokio::fs::remove_dir_all(&dir).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("234 terminal_gc: remove {}: {e}", dir.display());
        }
        Ok(true)
    }

    /// Transition any local `running` terminal rows to `lost` on engine startup.
    /// Returns the ids transitioned so startup recovery can finalize/compress leftover `raw.log`.
    pub async fn terminal_recover_running_on_startup(
        &self,
    ) -> anyhow::Result<Vec<TerminalRecordId>> {
        let engine = self.engine();
        let now_ms = platform::time::now_ms_i64();
        let mut tx = self.begin_write().await?;

        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM terminal_records WHERE engine = ? AND state = 'running' \
             ORDER BY started_ms ASC, id ASC",
        )
        .bind(engine)
        .fetch_all(&mut *tx)
        .await?;

        if !ids.is_empty() {
            sqlx::query(
                "UPDATE terminal_records \
                 SET state = 'lost', exit = 'lost', ended_ms = COALESCE(ended_ms, ?1), updated_ms = ?1 \
                 WHERE engine = ?2 AND state = 'running'",
            )
            .bind(now_ms)
            .bind(engine)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        Ok(ids.into_iter().map(TerminalRecordId).collect())
    }

    /// Rebuild `terminal_history_fts` for `id`, indexing `full_plain_text` when provided or
    /// `plain_summary` otherwise.
    pub async fn terminal_reindex_fts(
        &self,
        id: &TerminalRecordId,
        full_plain_text: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        reindex_fts_in(&mut tx, id.as_str(), full_plain_text, false).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rebuild engine-local `terminal_history_fts` rows after a peer replica batch touches
    /// `terminal_records` or `terminal_commands` (design doc 232 §3, §4.2).
    pub async fn terminal_reindex_from_replicated(
        &self,
        affected_ids: &[String],
    ) -> anyhow::Result<()> {
        if affected_ids.is_empty() {
            return Ok(());
        }
        let unique: BTreeSet<&str> = affected_ids.iter().map(String::as_str).collect();
        let mut tx = self.begin_write().await?;
        for tid in unique {
            reindex_fts_in(&mut tx, tid, None, true).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Resolve parent `terminal_id` values for replicated `terminal_commands` primary keys.
    pub(crate) async fn terminal_ids_for_command_pks(
        &self,
        cmd_pks: &[String],
    ) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        for pk in cmd_pks {
            let tid: Option<String> =
                sqlx::query_scalar("SELECT terminal_id FROM terminal_commands WHERE id = ?")
                    .bind(pk)
                    .fetch_optional(&self.read)
                    .await?;
            if let Some(tid) = tid {
                out.push(tid);
            }
        }
        Ok(out)
    }

    /// Reconcile `terminal_history_fts` after a replicated `terminal_commands` delete whose
    /// parent `terminal_id` can no longer be resolved from `terminal_commands`.
    ///
    /// Scans FTS rows that currently carry non-empty `commands_text`, compares them against
    /// the current `terminal_commands` rows, and reindexes only the affected terminals
    /// (preserving any longer local `plain.txt` `body_text`).
    pub async fn terminal_reconcile_command_fts(&self) -> anyhow::Result<usize> {
        let fts_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT terminal_id, commands_text FROM terminal_history_fts \
             WHERE commands_text != ''",
        )
        .fetch_all(&self.read)
        .await?;
        if fts_rows.is_empty() {
            return Ok(0);
        }

        let all_cmds: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT terminal_id, command_text, output_preview \
             FROM terminal_commands ORDER BY terminal_id ASC, seq ASC",
        )
        .fetch_all(&self.read)
        .await?;
        let mut cmds_by_tid: HashMap<String, Vec<(Option<String>, String)>> = HashMap::new();
        for (tid, cmd_text, preview) in all_cmds {
            cmds_by_tid
                .entry(tid)
                .or_default()
                .push((cmd_text, preview));
        }

        let mut stale_ids: Vec<String> = Vec::new();
        for (tid, current_fts_cmds) in fts_rows {
            let expected = cmds_by_tid
                .get(&tid)
                .map(|rows| build_commands_fts(rows))
                .unwrap_or_default();
            if expected != current_fts_cmds {
                stale_ids.push(tid);
            }
        }

        if stale_ids.is_empty() {
            return Ok(0);
        }

        let mut tx = self.begin_write().await?;
        for tid in &stale_ids {
            reindex_fts_in(&mut tx, tid, None, true).await?;
        }
        tx.commit().await?;
        Ok(stale_ids.len())
    }

    /// Full reconciliation sweep for `terminal_history_fts` (used after a replica broadcast
    /// `RecvError::Lagged` where intermediate `terminal_records`/`terminal_commands` batches
    /// were skipped).
    ///
    /// Removes orphaned FTS rows whose `terminal_records` row was deleted, inserts missing FTS
    /// rows, and reindexes any record whose replicated metadata, commands, or summary drifted
    /// while preserving longer local `plain.txt` `body_text`.
    pub async fn terminal_reconcile_replicated_fts(&self) -> anyhow::Result<usize> {
        let records: Vec<RecordRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {RECORD_COLS} FROM terminal_records"
        )))
        .fetch_all(&self.read)
        .await?;

        let fts_rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT terminal_id, title_and_command, cwd, commands_text, body_text \
             FROM terminal_history_fts",
        )
        .fetch_all(&self.read)
        .await?;

        let all_cmds: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT terminal_id, command_text, output_preview \
             FROM terminal_commands ORDER BY terminal_id ASC, seq ASC",
        )
        .fetch_all(&self.read)
        .await?;

        let mut cmds_by_tid: HashMap<String, Vec<(Option<String>, String)>> = HashMap::new();
        for (tid, cmd_text, preview) in all_cmds {
            cmds_by_tid
                .entry(tid)
                .or_default()
                .push((cmd_text, preview));
        }

        let record_ids: BTreeSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
        let mut fts_by_tid: HashMap<String, (String, String, String, String)> =
            HashMap::with_capacity(fts_rows.len());
        let mut orphans: Vec<String> = Vec::new();
        for (tid, title, cwd, cmds, body) in fts_rows {
            if !record_ids.contains(tid.as_str()) {
                orphans.push(tid);
            } else {
                fts_by_tid.insert(tid, (title, cwd, cmds, body));
            }
        }

        let mut to_reindex: Vec<String> = Vec::new();
        for rec in &records {
            let expected_title = build_title_and_command_fts(rec);
            let expected_cwd = build_cwd_fts(rec);
            let expected_cmds = cmds_by_tid
                .get(&rec.id)
                .map(|rows| build_commands_fts(rows))
                .unwrap_or_default();
            let needs_reindex = match fts_by_tid.get(&rec.id) {
                None => true,
                Some((cur_title, cur_cwd, cur_cmds, cur_body)) => {
                    let expected_body = if cur_body.len() > rec.plain_summary.len() {
                        cur_body.clone()
                    } else {
                        tools::secrets::redact(&cap_fts_body(&rec.plain_summary)).into_owned()
                    };
                    *cur_title != expected_title
                        || *cur_cwd != expected_cwd
                        || *cur_cmds != expected_cmds
                        || *cur_body != expected_body
                }
            };
            if needs_reindex {
                to_reindex.push(rec.id.clone());
            }
        }

        if orphans.is_empty() && to_reindex.is_empty() {
            return Ok(0);
        }

        let mut tx = self.begin_write().await?;
        for tid in &orphans {
            sqlx::query(
                "DELETE FROM terminal_history_fts \
                 WHERE terminal_id = ? \
                   AND NOT EXISTS (SELECT 1 FROM terminal_records WHERE id = ?)",
            )
            .bind(tid)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
        }
        for tid in &to_reindex {
            reindex_fts_in(&mut tx, tid, None, true).await?;
        }
        tx.commit().await?;
        Ok(orphans.len() + to_reindex.len())
    }
}

#[cfg(test)]
#[path = "terminals_tests.rs"]
mod tests;
