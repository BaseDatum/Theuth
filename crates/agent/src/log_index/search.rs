//! `log_search`, `log_describe`, prefetch (235 §6). Lane B.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, SecondsFormat};
use runtime::SessionId;
use rusqlite::{Connection, OptionalExtension as _, ToSql, types::Value};
use serde::Serialize;

use super::LogConfig;

/// Default progress-handler deadline (ms) for search queries (FTS5, trigram, and LIKE scan) when the caller
/// has no [`LogConfig`] (prefetch, tests). `log_search` passes `agent.log.query_ms` instead.
const SEARCH_TIMEOUT_MS: u64 = 2_000;
/// Maximum unique 3-char trigrams emitted into a single `events_tri MATCH` expression.
const MAX_TRIGRAM_TERMS: usize = 64;
/// Maximum candidate terms examined per `prefetch` call.
const PREFETCH_MAX_CANDIDATES: usize = 32;
/// Maximum rare terms included in a `prefetch` query.
const PREFETCH_MAX_TERMS: usize = 6;
/// Maximum hits fetched for `prefetch`.
const PREFETCH_MAX_HITS: usize = 6;

/// Session scope for [`search`].
#[derive(Clone, Debug)]
pub enum Scope {
    /// Restrict search to one session.
    Session(SessionId),
    /// Restrict search to an explicit allowlist of sessions (isolated memory).
    Sessions(Vec<SessionId>),
    /// Search across all indexed sessions.
    All,
}

/// Optional structured filters applied alongside a [`search`] query.
#[derive(Clone, Debug, Default)]
pub struct SearchFilter {
    /// Match only events with this `kind` (`text | call | result | thinking | binary`).
    pub kind: Option<String>,
    /// Match only events for this tool name.
    pub tool: Option<String>,
    /// Inclusive lower bound on `events.at` (unix ms).
    pub since_ms: Option<i64>,
    /// Inclusive upper bound on `events.at` (unix ms).
    pub until_ms: Option<i64>,
}

/// One ranked match returned by [`search`].
#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    /// Session UUID string.
    pub session: String,
    /// 238 §3.3: stream label (`"s0"`, `"s1"`, …) when the hit belongs to a desk or stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// `messages.seq` address for `log_read`.
    pub seq: i64,
    /// Content part index within the message.
    pub part: i64,
    /// RFC 3339 UTC timestamp when available.
    pub at: Option<String>,
    /// Message role (`user | assistant | tool | system`).
    pub role: &'static str,
    /// Extracted event kind.
    pub kind: String,
    /// Associated tool name for calls and results.
    pub tool: Option<String>,
    /// Highlighted snippet with `[` and `]` around matches.
    pub snippet: String,
}

enum QueryRoute<'a> {
    Fts(Cow<'a, str>),
    Substring(&'a str),
}

/// A single token made only of alphanumerics plus `-` / `_` (at least one alphanumeric), e.g.
/// `eng-lead`, `log_search`, `2026-11-08`. `unicode61` indexes `-` and `_` as separators, so the
/// quoted FTS5 phrase `"eng-lead"` matches the adjacent tokens `eng lead` exactly as indexed.
fn is_separator_word(token: &str) -> bool {
    token.chars().any(char::is_alphanumeric)
        && token.chars().any(|c| c == '-' || c == '_')
        && token
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

fn route_query(q: &str) -> QueryRoute<'_> {
    let trimmed = q.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
        return QueryRoute::Substring(&trimmed[1..trimmed.len() - 1]);
    }
    if !trimmed.contains(char::is_whitespace) {
        if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
            return QueryRoute::Fts(Cow::Borrowed(trimmed));
        }
        // Single-word FTS5 prefix wildcard such as `pump*`.
        if let Some(stem) = trimmed.strip_suffix('*')
            && !stem.is_empty()
            && stem.chars().all(char::is_alphanumeric)
        {
            return QueryRoute::Fts(Cow::Borrowed(trimmed));
        }
        // Hyphenated / snake_case / date tokens: phrase over the separator-split tokens.
        // Chars are only alphanumeric, `-`, `_`, so no `"` escaping is needed.
        if is_separator_word(trimmed) {
            return QueryRoute::Fts(Cow::Owned(format!("\"{trimmed}\"")));
        }
        if trimmed.chars().any(|c| !c.is_alphanumeric()) {
            return QueryRoute::Substring(trimmed);
        }
    }
    QueryRoute::Fts(Cow::Borrowed(trimmed))
}

fn role_name(role: i64) -> &'static str {
    match role {
        0 => "user",
        1 => "assistant",
        2 => "tool",
        3 => "system",
        _ => "unknown",
    }
}

fn format_at_ms(ms: Option<i64>) -> Option<String> {
    ms.and_then(DateTime::from_timestamp_millis)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn has_trigram_table(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'events_tri'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

fn quote_fts_fallback(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split_whitespace()
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

fn push_scope_and_filter(
    sql: &mut String,
    params: &mut Vec<Value>,
    scope: &Scope,
    f: &SearchFilter,
) -> bool {
    match scope {
        Scope::All => {}
        Scope::Session(id) => {
            sql.push_str(" AND s.uuid = ?");
            params.push(Value::Text(id.to_string()));
        }
        Scope::Sessions(ids) => {
            if ids.is_empty() {
                return false;
            }
            sql.push_str(" AND s.uuid IN (");
            for (i, id) in ids.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
                params.push(Value::Text(id.to_string()));
            }
            sql.push(')');
        }
    }
    push_filter(sql, params, f);
    true
}

/// Append the structured [`SearchFilter`] predicates (kind / tool / time window) over alias `e`.
fn push_filter(sql: &mut String, params: &mut Vec<Value>, f: &SearchFilter) {
    if let Some(ref kind) = f.kind {
        sql.push_str(" AND e.kind = ?");
        params.push(Value::Text(kind.clone()));
    }
    if let Some(ref tool) = f.tool {
        sql.push_str(" AND e.tool = ?");
        params.push(Value::Text(tool.clone()));
    }
    if let Some(since) = f.since_ms {
        sql.push_str(" AND e.at >= ?");
        params.push(Value::Integer(since));
    }
    if let Some(until) = f.until_ms {
        sql.push_str(" AND e.at <= ?");
        params.push(Value::Integer(until));
    }
}

/// Build a `[match]` snippet around the first case-insensitive occurrence of
/// `needle` in `text`, bounded to ~32 whitespace-delimited tokens / ~240 bytes.
fn substring_snippet(text: &str, needle: &str) -> String {
    if text.is_empty() || needle.is_empty() {
        return String::new();
    }
    // Find match in a way that preserves byte offsets on ASCII and falls back
    // cleanly for multi-byte UTF-8 case folding.
    let (match_start, match_end) = find_ci_span(text, needle).unwrap_or((0, 0));
    if match_start == match_end {
        return truncate_snippet(text, 240);
    }

    const CONTEXT_BYTES: usize = 96;
    let mut win_start = text.floor_char_boundary(match_start.saturating_sub(CONTEXT_BYTES));
    // Snap forward to a word boundary when trimming the left side.
    if win_start > 0
        && let Some(rel) = text[win_start..match_start].find(char::is_whitespace)
    {
        let next = win_start + rel;
        win_start = text[next..match_start]
            .find(|c: char| !c.is_whitespace())
            .map_or(match_start, |r| next + r);
    }

    let raw_end = (match_end + CONTEXT_BYTES).min(text.len());
    let mut win_end = text.floor_char_boundary(raw_end);
    if win_end < text.len()
        && let Some(rel) = text[match_end..win_end].rfind(char::is_whitespace)
    {
        win_end = match_end + rel;
    }

    let mut out = String::new();
    if win_start > 0 {
        out.push('…');
    }
    out.push_str(&text[win_start..match_start]);
    out.push('[');
    out.push_str(&text[match_start..match_end]);
    out.push(']');
    out.push_str(&text[match_end..win_end]);
    if win_end < text.len() {
        out.push('…');
    }
    collapse_newlines(&out)
}

fn find_ci_span(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if haystack.is_ascii() && needle.is_ascii() {
        let h = haystack.to_ascii_lowercase();
        let n = needle.to_ascii_lowercase();
        let start = h.find(&n)?;
        return Some((start, start + needle.len()));
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return None;
    }
    let hay_indexed: Vec<(usize, char)> = haystack
        .char_indices()
        .flat_map(|(idx, ch)| ch.to_lowercase().map(move |lc| (idx, lc)))
        .collect();
    for i in 0..hay_indexed.len() {
        if i + needle_chars.len() > hay_indexed.len() {
            break;
        }
        if (0..needle_chars.len()).all(|j| hay_indexed[i + j].1 == needle_chars[j]) {
            let start = hay_indexed[i].0;
            let last_char_start = hay_indexed[i + needle_chars.len() - 1].0;
            let end = haystack[last_char_start..]
                .chars()
                .next()
                .map_or(haystack.len(), |c| last_char_start + c.len_utf8());
            return Some((start, end));
        }
    }
    None
}

fn collapse_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_nl = false;
    for c in s.chars() {
        if c == '\n' || c == '\r' {
            if !prev_nl {
                out.push(' ');
                prev_nl = true;
            }
        } else {
            out.push(c);
            prev_nl = false;
        }
    }
    out
}

fn truncate_snippet(s: &str, max_bytes: usize) -> String {
    let flat = collapse_newlines(s);
    if flat.len() <= max_bytes {
        return flat;
    }
    let cut = flat.floor_char_boundary(max_bytes.saturating_sub(3));
    format!("{}…", &flat[..cut])
}

fn escape_like(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for c in needle.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// Build an FTS5 `events_tri MATCH` expression from 3-char sliding windows.
///
/// Each 3-char window is a single trigram token wrapped in quotes (so `_`, `%`,
/// punctuation, and whitespace are matched literally, and multi-trigram needles
/// work on `detail=none` tables where multi-token FTS5 phrases are disallowed).
fn trigram_match_expr(needle: &str) -> Option<String> {
    if needle.contains('\0') {
        return None;
    }
    let chars: Vec<char> = needle.chars().collect();
    if chars.len() < 3 {
        return None;
    }
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for win in chars.windows(3) {
        let tri: String = win.iter().collect();
        let key = tri.to_lowercase();
        if seen.insert(key) {
            terms.push(format!("\"{}\"", tri.replace('"', "\"\"")));
            if terms.len() >= MAX_TRIGRAM_TERMS {
                break;
            }
        }
    }
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

struct TimeoutGuard<'a> {
    conn: &'a Connection,
    timed_out: Arc<AtomicBool>,
}

impl<'a> TimeoutGuard<'a> {
    fn install(conn: &'a Connection, timeout_ms: u64) -> rusqlite::Result<Self> {
        let timed_out = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&timed_out);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        conn.progress_handler(
            1000,
            Some(move || {
                if Instant::now() >= deadline {
                    flag.store(true, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            }),
        )?;
        Ok(Self { conn, timed_out })
    }

    fn is_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed)
    }
}

impl Drop for TimeoutGuard<'_> {
    fn drop(&mut self) {
        let _ = self.conn.progress_handler(0, None::<fn() -> bool>);
    }
}

enum FtsError {
    TimedOut,
    Sql(rusqlite::Error),
}

fn search_fts_with_timeout(
    conn: &Connection,
    fts_expr: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    timeout_ms: u64,
) -> Result<Vec<Hit>, FtsError> {
    let mut sql = String::from(
        "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, \
                snippet(events_fts, 0, '[', ']', '…', 32), s.stream_label \
         FROM events_fts \
         JOIN events e ON e.id = events_fts.rowid \
         JOIN sessions s ON s.sid = e.sid \
         WHERE events_fts MATCH ?",
    );
    let mut params = vec![Value::Text(fts_expr.to_owned())];
    if !push_scope_and_filter(&mut sql, &mut params, scope, f) {
        return Ok(Vec::new());
    }
    sql.push_str(" ORDER BY bm25(events_fts), e.at DESC LIMIT ?");
    params.push(Value::Integer(limit as i64));

    let guard = TimeoutGuard::install(conn, timeout_ms).map_err(FtsError::Sql)?;
    let map_err = |e: rusqlite::Error| {
        if guard.is_timed_out() {
            FtsError::TimedOut
        } else {
            FtsError::Sql(e)
        }
    };

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = conn.prepare(&sql).map_err(map_err)?;
    let rows = stmt
        .query_map(param_refs.as_slice(), |row| {
            let role_num: i64 = row.get(4)?;
            let raw_snip: String = row.get(7)?;
            Ok(Hit {
                session: row.get(0)?,
                stream: row.get(8)?,
                seq: row.get(1)?,
                part: row.get(2)?,
                at: format_at_ms(row.get(3)?),
                role: role_name(role_num),
                kind: row.get(5)?,
                tool: row.get(6)?,
                snippet: collapse_newlines(&raw_snip),
            })
        })
        .map_err(map_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(map_err)?);
    }
    Ok(out)
}

#[cfg(test)]
fn search_substring_with_timeout(
    conn: &Connection,
    needle: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    timeout_ms: u64,
) -> anyhow::Result<Vec<Hit>> {
    search_substring_traced(
        conn,
        needle,
        scope,
        f,
        limit,
        timeout_ms,
        &mut SearchTrace::default(),
    )
}

/// Substring search. A single-session scope takes [`scan_session_substring`] (newest-first, stops at
/// `limit`); desk / all scopes keep the trigram-intersection (or LIKE-scan) plan.
fn search_substring_traced(
    conn: &Connection,
    needle: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    timeout_ms: u64,
    trace: &mut SearchTrace,
) -> anyhow::Result<Vec<Hit>> {
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    if let Scope::Session(id) = scope {
        return scan_session_substring(conn, needle, *id, f, limit, timeout_ms, trace);
    }

    let like_pat = escape_like(needle);
    let tri_expr = if has_trigram_table(conn) {
        trigram_match_expr(needle)
    } else {
        None
    };

    let mut sql = String::new();
    let mut params = Vec::new();

    if let Some(expr) = tri_expr {
        sql.push_str(
            "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, e.text, s.stream_label \
             FROM events_tri \
             JOIN events e ON e.id = events_tri.rowid \
             JOIN sessions s ON s.sid = e.sid \
             WHERE events_tri MATCH ? AND e.text LIKE ? ESCAPE '\\'",
        );
        params.push(Value::Text(expr));
        params.push(Value::Text(like_pat));
    } else {
        sql.push_str(
            "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, e.text, s.stream_label \
             FROM events e \
             JOIN sessions s ON s.sid = e.sid \
             WHERE e.text LIKE ? ESCAPE '\\'",
        );
        params.push(Value::Text(like_pat));
    }

    if !push_scope_and_filter(&mut sql, &mut params, scope, f) {
        return Ok(Vec::new());
    }
    sql.push_str(" ORDER BY e.at DESC, e.id DESC LIMIT ?");
    params.push(Value::Integer(limit as i64));

    let guard = TimeoutGuard::install(conn, timeout_ms)?;

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) if guard.is_timed_out() => {
            anyhow::bail!("substring search timed out after {timeout_ms} ms");
        }
        Err(e) => return Err(e.into()),
    };
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let role_num: i64 = row.get(4)?;
        let text: String = row.get(7)?;
        Ok(Hit {
            session: row.get(0)?,
            stream: row.get(8)?,
            seq: row.get(1)?,
            part: row.get(2)?,
            at: format_at_ms(row.get(3)?),
            role: role_name(role_num),
            kind: row.get(5)?,
            tool: row.get(6)?,
            snippet: substring_snippet(&text, needle),
        })
    });

    let mut out = Vec::new();
    match rows {
        Ok(iter) => {
            for r in iter {
                match r {
                    Ok(hit) => out.push(hit),
                    Err(_) if guard.is_timed_out() => {
                        anyhow::bail!("substring search timed out after {timeout_ms} ms");
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Err(_) if guard.is_timed_out() => {
            anyhow::bail!("substring search timed out after {timeout_ms} ms");
        }
        Err(e) => return Err(e.into()),
    }
    Ok(out)
}

/// Observability seam for [`search_cfg_traced`]: what a search actually did.
#[derive(Debug, Default)]
struct SearchTrace {
    /// Progress-handler deadline (ms) the search ran under.
    timeout_ms: u64,
    /// Rows visited by the session-scoped substring scan; `None` when another plan ran.
    session_rows_scanned: Option<usize>,
}

/// Session-scoped substring search (gap 7b): resolve the session to its `sid`, walk that session's
/// events newest-first through `events_sid_seq`, apply the same `LIKE … ESCAPE` match as the global
/// plan, and stop stepping as soon as `limit` hits are collected. Work is bounded by the distance to the
/// `limit`-th match inside this session, never by other sessions' volume.
fn scan_session_substring(
    conn: &Connection,
    needle: &str,
    session: SessionId,
    f: &SearchFilter,
    limit: usize,
    timeout_ms: u64,
    trace: &mut SearchTrace,
) -> anyhow::Result<Vec<Hit>> {
    trace.session_rows_scanned = Some(0);
    let Some((sid, stream)) = conn
        .query_row(
            "SELECT sid, stream_label FROM sessions WHERE uuid = ?",
            [session.to_string()],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let session_uuid = session.to_string();

    // The LIKE verdict is a result column (not a WHERE term) so the scan stays a lazy, ordered walk of
    // the index that this function can count and abandon after `limit` matches.
    let mut sql = String::from(
        "SELECT e.seq, e.part, e.at, e.role, e.kind, e.tool, e.text LIKE ? ESCAPE '\\', e.text \
         FROM events e INDEXED BY events_sid_seq \
         WHERE e.sid = ?",
    );
    let mut params = vec![Value::Text(escape_like(needle)), Value::Integer(sid)];
    push_filter(&mut sql, &mut params, f);
    sql.push_str(" ORDER BY e.seq DESC, e.id DESC");

    let guard = TimeoutGuard::install(conn, timeout_ms)?;
    let timed_out = || anyhow::anyhow!("substring search timed out after {timeout_ms} ms");

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) if guard.is_timed_out() => return Err(timed_out()),
        Err(e) => return Err(e.into()),
    };
    let mut rows = match stmt.query(param_refs.as_slice()) {
        Ok(r) => r,
        Err(_) if guard.is_timed_out() => return Err(timed_out()),
        Err(e) => return Err(e.into()),
    };

    let mut out = Vec::new();
    let mut scanned = 0usize;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(_) if guard.is_timed_out() => return Err(timed_out()),
            Err(e) => return Err(e.into()),
        };
        scanned += 1;
        trace.session_rows_scanned = Some(scanned);
        if row.get::<_, i64>(6)? == 0 {
            continue;
        }
        let text: String = row.get(7)?;
        let role_num: i64 = row.get(3)?;
        out.push(Hit {
            session: session_uuid.clone(),
            stream: stream.clone(),
            seq: row.get(0)?,
            part: row.get(1)?,
            at: format_at_ms(row.get(2)?),
            role: role_name(role_num),
            kind: row.get(4)?,
            tool: row.get(5)?,
            snippet: substring_snippet(&text, needle),
        });
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

/// Word/phrase (incl. single `-`/`_` tokens as a quoted phrase) → events_fts (bm25); a single code/path-punctuated token or a `backticked` query → events_tri (substring);
/// trigram off → LIKE scan bounded by the progress handler.
pub fn search(
    conn: &Connection,
    q: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
) -> anyhow::Result<Vec<Hit>> {
    search_impl(
        conn,
        q,
        scope,
        f,
        limit,
        SEARCH_TIMEOUT_MS,
        &mut SearchTrace::default(),
    )
}

/// [`search`] under the configured `agent.log.query_ms` deadline (what `log_search` calls).
pub fn search_with_cfg(
    conn: &Connection,
    q: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    cfg: &LogConfig,
) -> anyhow::Result<Vec<Hit>> {
    search_cfg_traced(conn, q, scope, f, limit, cfg, &mut SearchTrace::default())
}

fn search_cfg_traced(
    conn: &Connection,
    q: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    cfg: &LogConfig,
    trace: &mut SearchTrace,
) -> anyhow::Result<Vec<Hit>> {
    search_impl(conn, q, scope, f, limit, u64::from(cfg.query_ms), trace)
}

fn search_impl(
    conn: &Connection,
    q: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
    timeout_ms: u64,
    trace: &mut SearchTrace,
) -> anyhow::Result<Vec<Hit>> {
    trace.timeout_ms = timeout_ms;
    let trimmed = q.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    match route_query(trimmed) {
        QueryRoute::Substring(needle) => {
            search_substring_traced(conn, needle, scope, f, limit, timeout_ms, trace)
        }
        QueryRoute::Fts(expr) => {
            match search_fts_with_timeout(conn, &expr, scope, f, limit, timeout_ms) {
                Ok(hits) => Ok(hits),
                Err(FtsError::TimedOut) => {
                    anyhow::bail!("FTS5 search timed out after {timeout_ms} ms");
                }
                Err(FtsError::Sql(first_err)) => {
                    // Fall back to literal quoted tokens when raw FTS5 syntax fails.
                    if let Some(quoted) = quote_fts_fallback(&expr)
                        && quoted != *expr
                    {
                        match search_fts_with_timeout(conn, &quoted, scope, f, limit, timeout_ms) {
                            Ok(hits) => return Ok(hits),
                            Err(FtsError::TimedOut) => {
                                anyhow::bail!("FTS5 search timed out after {timeout_ms} ms");
                            }
                            Err(FtsError::Sql(_)) => {}
                        }
                    }
                    Err(first_err).context("FTS5 query failed")
                }
            }
        }
    }
}

/// Render search hits for the tool's text output, strictly bounded by `max_bytes`.
pub fn render_hits(hits: &[Hit], max_bytes: usize) -> String {
    if hits.is_empty() {
        return "No matches.".to_owned();
    }
    if max_bytes == 0 {
        return String::new();
    }

    let mut out = String::new();
    let total = hits.len();
    for (idx, h) in hits.iter().enumerate() {
        let mut entry = String::new();
        let _ = write!(entry, "seq={}.{} session={}", h.seq, h.part, h.session);
        if let Some(ref st) = h.stream {
            let _ = write!(entry, " stream={st}");
        }
        let _ = write!(entry, " role={} kind={}", h.role, h.kind);
        if let Some(ref tool) = h.tool {
            let _ = write!(entry, " tool={tool}");
        }
        if let Some(ref at) = h.at {
            let _ = write!(entry, " at={at}");
        }
        entry.push('\n');
        entry.push_str("  ");
        entry.push_str(&h.snippet);
        if idx + 1 < total {
            entry.push('\n');
        }

        let remaining = total - idx;
        let note = format!("\n[… {remaining} more hits omitted]");
        if !out.is_empty() && out.len() + entry.len() > max_bytes {
            if out.len() + note.len() <= max_bytes {
                out.push_str(&note);
            } else {
                let keep = max_bytes.saturating_sub(note.len());
                let cut = out.floor_char_boundary(keep);
                out.truncate(cut);
                if out.len() + note.len() <= max_bytes {
                    out.push_str(&note);
                }
            }
            return out;
        }
        if out.is_empty() && entry.len() > max_bytes {
            let cut_note = if remaining > 1 {
                format!("…\n[… {} more hits omitted]", remaining - 1)
            } else {
                "…".to_owned()
            };
            let keep = max_bytes.saturating_sub(cut_note.len());
            let cut = entry.floor_char_boundary(keep);
            out.push_str(&entry[..cut]);
            if out.len() + cut_note.len() <= max_bytes {
                out.push_str(&cut_note);
            }
            return out;
        }
        out.push_str(&entry);
    }
    out
}

/// Describe the queryable views, per-kind counts, seq/date ranges, and example queries.
///
/// When `allowed` is `Some(ids)` (isolated-memory desk), summary counts/dates are restricted to
/// `ids` and FTS tables/examples (which `guard::query` blocks under isolation) are omitted.
pub fn describe(
    conn: &Connection,
    session: SessionId,
    allowed: Option<&[SessionId]>,
) -> anyhow::Result<String> {
    let isolated = allowed.is_some();
    let sess_uuid = session.to_string();
    let session_allowed = allowed.is_none_or(|ids| ids.contains(&session));

    let (sess_min, sess_max, sess_total): (Option<i64>, Option<i64>, i64) = if session_allowed {
        conn.query_row(
            "SELECT MIN(e.seq), MAX(e.seq), COUNT(*) \
             FROM events e JOIN sessions s ON s.sid = e.sid \
             WHERE s.uuid = ?1",
            [&sess_uuid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    } else {
        (None, None, 0)
    };

    let mut sess_kinds = Vec::new();
    if session_allowed {
        let mut stmt = conn.prepare(
            "SELECT e.kind, COUNT(*) \
             FROM events e JOIN sessions s ON s.sid = e.sid \
             WHERE s.uuid = ?1 \
             GROUP BY e.kind ORDER BY COUNT(*) DESC, e.kind ASC",
        )?;
        let rows = stmt.query_map([&sess_uuid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for r in rows {
            sess_kinds.push(r?);
        }
    }

    let (all_total, all_min_at, all_max_at, all_sessions, all_kinds) = match allowed {
        None => {
            let (total, min_at, max_at): (i64, Option<i64>, Option<i64>) =
                conn.query_row("SELECT COUNT(*), MIN(at), MAX(at) FROM events", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
            let sessions: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
            let mut kinds = Vec::new();
            let mut stmt = conn.prepare(
                "SELECT kind, COUNT(*) FROM events GROUP BY kind ORDER BY COUNT(*) DESC, kind ASC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows {
                kinds.push(r?);
            }
            (total, min_at, max_at, sessions, kinds)
        }
        Some([]) => (0, None, None, 0, Vec::new()),
        Some(ids) => {
            let placeholders = vec!["?"; ids.len()].join(", ");
            let params: Vec<Value> = ids.iter().map(|id| Value::Text(id.to_string())).collect();
            let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();

            let totals_sql = format!(
                "SELECT COUNT(*), MIN(e.at), MAX(e.at) \
                 FROM events e JOIN sessions s ON s.sid = e.sid \
                 WHERE s.uuid IN ({placeholders})"
            );
            let (total, min_at, max_at): (i64, Option<i64>, Option<i64>) =
                conn.query_row(&totals_sql, param_refs.as_slice(), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;

            let sessions_sql =
                format!("SELECT COUNT(*) FROM sessions WHERE uuid IN ({placeholders})");
            let sessions: i64 =
                conn.query_row(&sessions_sql, param_refs.as_slice(), |r| r.get(0))?;

            let kinds_sql = format!(
                "SELECT e.kind, COUNT(*) \
                 FROM events e JOIN sessions s ON s.sid = e.sid \
                 WHERE s.uuid IN ({placeholders}) \
                 GROUP BY e.kind ORDER BY COUNT(*) DESC, e.kind ASC"
            );
            let mut kinds = Vec::new();
            let mut stmt = conn.prepare(&kinds_sql)?;
            let rows = stmt.query_map(param_refs.as_slice(), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for r in rows {
                kinds.push(r?);
            }
            (total, min_at, max_at, sessions, kinds)
        }
    };

    let mut out = String::new();
    out.push_str("Views (for log_query):\n");
    out.push_str(
        "  events(id, session, seq, part, at, role, kind, tool, call_id, is_error, bytes, text)\n",
    );
    out.push_str("    role: 0=user, 1=assistant, 2=tool, 3=system · at: unix ms\n");
    out.push_str("  sessions(session, title, kind, created)\n");
    if !isolated {
        let trigram_on = has_trigram_table(conn);
        out.push_str(
            "  events_fts(text)  -- FTS5 porter unicode61 (join events_fts.rowid = events.id)\n",
        );
        let _ = writeln!(
            out,
            "  events_tri(text)  -- FTS5 trigram ({})",
            if trigram_on { "enabled" } else { "disabled" }
        );
    }

    out.push('\n');
    let seq_range = match (sess_min, sess_max) {
        (Some(a), Some(b)) => format!("{a}..={b}"),
        _ => "none".to_owned(),
    };
    let _ = writeln!(
        out,
        "This session ({sess_uuid}): {sess_total} events, seq {seq_range}"
    );
    if !sess_kinds.is_empty() {
        let parts: Vec<String> = sess_kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        let _ = writeln!(out, "  kinds: {}", parts.join(", "));
    }

    let date_range = match (format_at_ms(all_min_at), format_at_ms(all_max_at)) {
        (Some(a), Some(b)) => format!("{a} .. {b}"),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => "none".to_owned(),
    };
    let scope_label = if isolated {
        "Allowed scope"
    } else {
        "Whole log"
    };
    let _ = writeln!(
        out,
        "{scope_label}: {all_sessions} sessions, {all_total} events, dates {date_range}"
    );
    if !all_kinds.is_empty() {
        let parts: Vec<String> = all_kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        let _ = writeln!(out, "  kinds: {}", parts.join(", "));
    }

    out.push('\n');
    out.push_str("Example queries:\n");
    if isolated {
        out.push_str("  1. SELECT tool, COUNT(*) AS calls, SUM(COALESCE(is_error, 0)) AS errs FROM events WHERE kind = 'result' GROUP BY tool ORDER BY calls DESC LIMIT 15\n");
        out.push_str("  2. SELECT session, MIN(seq) AS first_seq, MAX(seq) AS last_seq, COUNT(*) AS rows FROM events GROUP BY session ORDER BY MAX(at) DESC LIMIT 10\n");
        out.push_str("  3. SELECT seq, kind, tool, substr(text, 1, 120) AS preview FROM events WHERE is_error = 1 ORDER BY seq DESC LIMIT 10");
    } else {
        out.push_str("  1. SELECT e.seq, e.kind, e.tool, snippet(events_fts, 0, '[', ']', '…', 20) FROM events_fts JOIN events e ON e.id = events_fts.rowid WHERE events_fts MATCH '\"prefix cache\"' ORDER BY bm25(events_fts) LIMIT 10\n");
        out.push_str("  2. SELECT tool, COUNT(*) AS calls, SUM(COALESCE(is_error, 0)) AS errs FROM events WHERE kind = 'result' GROUP BY tool ORDER BY calls DESC LIMIT 15\n");
        out.push_str("  3. SELECT session, MIN(seq) AS first_seq, MAX(seq) AS last_seq, COUNT(*) AS rows FROM events GROUP BY session ORDER BY MAX(at) DESC LIMIT 10");
    }

    Ok(out)
}

fn extract_candidate_terms(text: &str) -> Vec<String> {
    let stripped = crate::clock::strip(text);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in stripped.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if raw.len() < 3 || !raw.chars().any(char::is_alphabetic) {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            out.push(lower);
            if out.len() >= PREFETCH_MAX_CANDIDATES {
                break;
            }
        }
    }
    out
}

/// Prefetch: rare terms (doc freq < 1 %, ≤ 6) of `text`, scoped to `session`, rendered ≤ `bytes`; None when nothing.
pub fn prefetch(conn: &Connection, session: SessionId, text: &str, bytes: usize) -> Option<String> {
    if bytes == 0 || text.trim().is_empty() {
        return None;
    }
    let total_docs: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .ok()?;
    if total_docs <= 0 {
        return None;
    }

    let candidates = extract_candidate_terms(text);
    if candidates.is_empty() {
        return None;
    }

    let mut rare: Vec<(i64, String)> = Vec::new();
    let mut df_stmt = conn
        .prepare("SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH ?1")
        .ok()?;

    for term in candidates {
        let fts_term = format!("\"{}\"", term.replace('"', "\"\""));
        let df: i64 = match df_stmt.query_row([&fts_term], |r| r.get(0)) {
            Ok(n) => n,
            Err(_) => continue,
        };
        if df > 0 && (df as i128) * 100 < (total_docs as i128) {
            rare.push((df, term));
        }
    }
    drop(df_stmt);

    if rare.is_empty() {
        return None;
    }
    rare.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rare.truncate(PREFETCH_MAX_TERMS);

    let expr = rare
        .iter()
        .map(|(_, t)| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");

    let hits = search(
        conn,
        &expr,
        &Scope::Session(session),
        &SearchFilter::default(),
        PREFETCH_MAX_HITS,
    )
    .ok()?;
    if hits.is_empty() {
        return None;
    }
    let rendered = render_hits(&hits, bytes);
    (!rendered.is_empty()).then_some(rendered)
}

#[cfg(test)]
pub(crate) mod test_support {
    use runtime::SessionId;
    use rusqlite::Connection;

    pub fn open_test_log(with_trigram: bool) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE sessions(sid INTEGER PRIMARY KEY, uuid TEXT UNIQUE NOT NULL, title TEXT, kind TEXT, created INTEGER, stream_of TEXT, stream_label TEXT);
             CREATE TABLE events(
               id INTEGER PRIMARY KEY, sid INTEGER NOT NULL, seq INTEGER NOT NULL, part INTEGER NOT NULL,
               at INTEGER, role INTEGER NOT NULL, kind TEXT NOT NULL, tool TEXT, call_id TEXT, is_error INTEGER,
               bytes INTEGER NOT NULL, text TEXT NOT NULL, UNIQUE(sid, seq, part));
             CREATE INDEX events_sid_seq ON events(sid, seq);
             CREATE INDEX events_tool ON events(tool, sid) WHERE tool IS NOT NULL;
             CREATE INDEX events_at ON events(at);
             CREATE VIRTUAL TABLE events_fts USING fts5(text, content='events', content_rowid='id', tokenize='porter unicode61', detail=full);
             CREATE TABLE markers(sid INTEGER NOT NULL, n INTEGER NOT NULL, from_seq INTEGER NOT NULL, to_seq INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(sid, n));
             CREATE TABLE session_state(sid INTEGER PRIMARY KEY, previous_mode TEXT);",
        )
        .unwrap();
        if with_trigram {
            conn.execute_batch(
                "CREATE VIRTUAL TABLE events_tri USING fts5(text, content='events', content_rowid='id', tokenize='trigram', detail=none);",
            )
            .unwrap();
        }
        conn
    }

    pub fn insert_session(conn: &Connection, sid: i64, id: SessionId, title: &str) {
        conn.execute(
            "INSERT INTO sessions(sid, uuid, title, kind, created) VALUES (?1, ?2, ?3, 'chat', 1733200000000)",
            rusqlite::params![sid, id.to_string(), title],
        )
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_event(
        conn: &Connection,
        sid: i64,
        seq: i64,
        part: i64,
        at: i64,
        role: i64,
        kind: &str,
        tool: Option<&str>,
        is_error: Option<i64>,
        text: &str,
        with_trigram: bool,
    ) -> i64 {
        conn.execute(
            "INSERT INTO events(sid, seq, part, at, role, kind, tool, call_id, is_error, bytes, text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10)",
            rusqlite::params![sid, seq, part, at, role, kind, tool, is_error, text.len() as i64, text],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO events_fts(rowid, text) VALUES (?1, ?2)",
            rusqlite::params![id, text],
        )
        .unwrap();
        if with_trigram {
            conn.execute(
                "INSERT INTO events_tri(rowid, text) VALUES (?1, ?2)",
                rusqlite::params![id, text],
            )
            .unwrap();
        }
        id
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn word_phrase_trigram_and_scope_search() {
        let conn = open_test_log(true);
        let s1 = SessionId::new();
        let s2 = SessionId::new();
        insert_session(&conn, 1, s1, "alpha");
        insert_session(&conn, 2, s2, "beta");

        insert_event(
            &conn,
            1,
            10,
            0,
            1_733_200_100_000,
            0,
            "text",
            None,
            None,
            "Let us inspect the prefix cache invariant in crates/agent/src/endless/pump.rs today.",
            true,
        );
        insert_event(
            &conn,
            1,
            11,
            0,
            1_733_200_200_000,
            2,
            "result",
            Some("shell"),
            Some(1),
            "error[E0277]: prc_v2 failed inside pump.rs line 42",
            true,
        );
        insert_event(
            &conn,
            2,
            5,
            0,
            1_733_200_300_000,
            1,
            "text",
            None,
            None,
            "The prefix cache works across sessions too.",
            true,
        );

        // Word search scoped to s1
        let hits = search(
            &conn,
            "invariant",
            &Scope::Session(s1),
            &SearchFilter::default(),
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].seq, 10);
        assert_eq!(hits[0].role, "user");
        assert!(
            hits[0].snippet.contains("[invariant]"),
            "{}",
            hits[0].snippet
        );

        // Phrase search across All
        let hits = search(
            &conn,
            "\"prefix cache\"",
            &Scope::All,
            &SearchFilter::default(),
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 2);

        // Scope::Sessions
        let hits = search(
            &conn,
            "\"prefix cache\"",
            &Scope::Sessions(vec![s2]),
            &SearchFilter::default(),
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session, s2.to_string());

        // Trigram routing for punctuated single token
        let hits = search(&conn, "prc_v2", &Scope::All, &SearchFilter::default(), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].seq, 11);
        assert!(hits[0].snippet.contains("[prc_v2]"), "{}", hits[0].snippet);

        // Trigram routing for backticked token
        let hits = search(&conn, "`E0277`", &Scope::All, &SearchFilter::default(), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[E0277]"), "{}", hits[0].snippet);

        // Filter by tool & kind & time
        let f = SearchFilter {
            kind: Some("result".into()),
            tool: Some("shell".into()),
            since_ms: Some(1_733_200_150_000),
            until_ms: Some(1_733_200_250_000),
        };
        let hits = search(&conn, "pump.rs", &Scope::All, &f, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tool.as_deref(), Some("shell"));
    }

    #[test]
    fn fallback_scan_when_trigram_table_absent() {
        let conn = open_test_log(false);
        let s1 = SessionId::new();
        insert_session(&conn, 1, s1, "no-tri");
        insert_event(
            &conn,
            1,
            1,
            0,
            1_733_200_000_000,
            1,
            "text",
            None,
            None,
            "found prc_v2 without trigram table",
            false,
        );
        let hits = search(&conn, "prc_v2", &Scope::All, &SearchFilter::default(), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[prc_v2]"));
    }

    #[test]
    fn describe_and_render_cap_and_prefetch() {
        let conn = open_test_log(true);
        let s1 = SessionId::new();
        insert_session(&conn, 1, s1, "desc");
        // Insert 120 filler rows so a unique term has df < 1% (1 / 121 < 0.01)
        for i in 0..120 {
            insert_event(
                &conn,
                1,
                i,
                0,
                1_733_200_000_000 + i * 1000,
                0,
                "text",
                None,
                None,
                "common routine filler words repeated everywhere",
                true,
            );
        }
        insert_event(
            &conn,
            1,
            200,
            0,
            1_733_200_500_000,
            1,
            "text",
            None,
            None,
            "rarely mentioned zephyranthes calibration note",
            true,
        );

        let desc = describe(&conn, s1, None).unwrap();
        assert!(desc.contains("events(id, session, seq"));
        assert!(desc.contains("events_fts(text)"));
        assert!(desc.contains("Whole log:"));
        assert!(desc.contains("seq 0..=200"));
        assert!(desc.contains("Example queries:"));

        // Prefetch should pick up `zephyranthes` (df = 1 / 121 < 1%) and ignore `common`
        let pf = prefetch(&conn, s1, "check zephyranthes common filler", 500).unwrap();
        assert!(pf.contains("zephyranthes"), "{pf}");
        assert!(pf.len() <= 500);

        // Common-only prompt returns None
        assert!(prefetch(&conn, s1, "common routine filler", 500).is_none());

        // render_hits obeys max_bytes
        let hits = search(
            &conn,
            "common",
            &Scope::Session(s1),
            &SearchFilter::default(),
            20,
        )
        .unwrap();
        let rendered = render_hits(&hits, 200);
        assert!(rendered.len() <= 200, "len={}", rendered.len());
    }

    #[test]
    fn describe_honours_allowed_and_omits_fts_under_isolation() {
        let mut conn = open_test_log(true);
        let s1 = SessionId::new();
        let s2 = SessionId::new();
        insert_session(&conn, 1, s1, "one");
        insert_session(&conn, 2, s2, "two");
        insert_event(
            &conn,
            1,
            0,
            0,
            1_733_200_000_000,
            0,
            "text",
            None,
            None,
            "s1 hello",
            true,
        );
        // s2 has a distinct kind ("thinking") and much later timestamp (2025/2026) that must not leak.
        insert_event(
            &conn,
            2,
            0,
            0,
            1_800_000_000_000,
            1,
            "thinking",
            None,
            None,
            "s2 private thought",
            true,
        );

        let desc = describe(&conn, s1, Some(&[s1])).unwrap();
        assert!(
            desc.contains("Allowed scope: 1 sessions, 1 events"),
            "{desc}"
        );
        assert!(!desc.contains("Whole log:"), "{desc}");
        assert!(!desc.contains("events_fts"), "{desc}");
        assert!(!desc.contains("events_tri"), "{desc}");
        assert!(!desc.contains("thinking"), "{desc}");
        assert!(!desc.contains("2027-"), "{desc}");

        // Every example query printed under isolation must succeed under guard::query.
        let cfg = crate::log_index::LogConfig::default();
        let examples: Vec<&str> = desc
            .lines()
            .filter_map(|l| {
                l.trim()
                    .strip_prefix("1. ")
                    .or_else(|| l.trim().strip_prefix("2. "))
                    .or_else(|| l.trim().strip_prefix("3. "))
            })
            .collect();
        assert_eq!(examples.len(), 3, "{desc}");
        for sql in examples {
            let res = crate::log_index::guard::query(&mut conn, sql, Some(&[s1]), &cfg);
            assert!(
                res.is_ok(),
                "isolated example query failed: {sql} => {res:?}"
            );
        }

        // Empty allowlist reports 0 sessions and 0 events even for current session.
        let empty = describe(&conn, s1, Some(&[])).unwrap();
        assert!(empty.contains("0 events, seq none"), "{empty}");
        assert!(
            empty.contains("Allowed scope: 0 sessions, 0 events"),
            "{empty}"
        );
    }

    #[test]
    fn trigram_match_and_like_escape_treat_wildcards_literally() {
        for with_trigram in [true, false] {
            let conn = open_test_log(with_trigram);
            let s1 = SessionId::new();
            insert_session(&conn, 1, s1, "wild");

            insert_event(
                &conn,
                1,
                1,
                0,
                1_733_200_000_000,
                0,
                "text",
                None,
                None,
                "decoy axb and 1000 and abc and v1x2 and aXb",
                with_trigram,
            );
            insert_event(
                &conn,
                1,
                2,
                0,
                1_733_200_100_000,
                0,
                "text",
                None,
                None,
                "literal a_b and 100% and ___ and v1_2 and a\\b and 5% and q_",
                with_trigram,
            );
            // Out-of-order trigrams of prc_v2 should NOT match literal prc_v2.
            insert_event(
                &conn,
                1,
                3,
                0,
                1_733_200_200_000,
                0,
                "text",
                None,
                None,
                "prc xxx rc_ xxx c_v xxx _v2",
                with_trigram,
            );
            insert_event(
                &conn,
                1,
                4,
                0,
                1_733_200_300_000,
                0,
                "text",
                None,
                None,
                "real prc_v2 hit",
                with_trigram,
            );

            for (query, expected_seq) in [
                ("a_b", 2),
                ("100%", 2),
                ("___", 2),
                ("v1_2", 2),
                ("a\\b", 2),
                ("5%", 2),
                ("q_", 2),
                ("prc_v2", 4),
            ] {
                let hits = search(&conn, query, &Scope::All, &SearchFilter::default(), 10).unwrap();
                assert_eq!(
                    hits.len(),
                    1,
                    "with_trigram={with_trigram} query={query:?} hits={hits:?}"
                );
                assert_eq!(
                    hits[0].seq, expected_seq,
                    "with_trigram={with_trigram} query={query:?}"
                );
            }

            if with_trigram {
                // Verify EXPLAIN QUERY PLAN uses the events_tri FTS5 index (not a full scan).
                for needle in ["a_b", "___", "prc_v2"] {
                    let expr = trigram_match_expr(needle).unwrap();
                    let plan: String = conn
                        .query_row(
                            "EXPLAIN QUERY PLAN \
                             SELECT e.id FROM events_tri \
                             JOIN events e ON e.id = events_tri.rowid \
                             WHERE events_tri MATCH ?1 AND e.text LIKE ?2 ESCAPE '\\'",
                            rusqlite::params![expr, escape_like(needle)],
                            |r| r.get(3),
                        )
                        .unwrap();
                    assert!(
                        plan.contains("events_tri VIRTUAL TABLE INDEX 0:M"),
                        "expected FTS5 MATCH index plan for {needle:?}, got: {plan}"
                    );
                }
            }
        }
    }

    #[test]
    fn progress_handler_guards_fts_trigram_and_like_search_paths() {
        let conn = open_test_log(true);
        let s1 = SessionId::new();
        insert_session(&conn, 1, s1, "timeout");
        for i in 0..500 {
            insert_event(
                &conn,
                1,
                i,
                0,
                1_733_200_000_000 + i,
                0,
                "text",
                None,
                None,
                "alpha_beta needle token repeated across many rows",
                true,
            );
        }

        // timeout_ms = 0 causes the installed progress handler to fire immediately on all paths.
        let fts_res = search_fts_with_timeout(
            &conn,
            "needle",
            &Scope::All,
            &SearchFilter::default(),
            10,
            0,
        );
        assert!(
            matches!(fts_res, Err(FtsError::TimedOut)),
            "FTS path must enforce progress timeout"
        );

        let tri_res = search_substring_with_timeout(
            &conn,
            "alpha_beta",
            &Scope::All,
            &SearchFilter::default(),
            10,
            0,
        );
        assert!(
            tri_res
                .as_ref()
                .is_err_and(|e| format!("{e:#}").contains("timed out")),
            "trigram path must enforce progress timeout, got: {tri_res:?}"
        );

        // Non-matching short needle forces a full table LIKE scan (>1000 VDBE ops) so the
        // progress handler triggers even with LIMIT 10 and the events_at index.
        let like_res = search_substring_with_timeout(
            &conn,
            "z_",
            &Scope::All,
            &SearchFilter::default(),
            10,
            0,
        );
        assert!(
            like_res
                .as_ref()
                .is_err_and(|e| format!("{e:#}").contains("timed out")),
            "LIKE path must enforce progress timeout, got: {like_res:?}"
        );
    }

    #[test]
    fn render_hits_includes_stream_label() {
        let conn = open_test_log(true);
        let desk = SessionId::new();
        let s1 = SessionId::new();
        let plain = SessionId::new();
        insert_session(&conn, 1, desk, "Desk");
        insert_session(&conn, 2, s1, "Desk · s1");
        insert_session(&conn, 3, plain, "Plain");
        conn.execute("UPDATE sessions SET stream_label = 's0' WHERE sid = 1", [])
            .unwrap();
        conn.execute(
            "UPDATE sessions SET stream_of = ?1, stream_label = 's1' WHERE sid = 2",
            [desk.to_string()],
        )
        .unwrap();
        insert_event(
            &conn,
            1,
            10,
            0,
            1_733_200_000_000,
            1,
            "text",
            None,
            None,
            "renewed staging cert from s0",
            true,
        );
        insert_event(
            &conn,
            2,
            14,
            0,
            1_733_200_005_000,
            1,
            "text",
            None,
            None,
            "renewed staging cert from s1",
            true,
        );
        insert_event(
            &conn,
            3,
            5,
            0,
            1_733_200_001_000,
            1,
            "text",
            None,
            None,
            "renewed staging cert from plain",
            true,
        );

        let hits = search(
            &conn,
            "staging cert",
            &Scope::All,
            &SearchFilter::default(),
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 3);
        let rendered = render_hits(&hits, 4096);
        assert!(
            rendered.contains(&format!(
                "seq=10.0 session={desk} stream=s0 role=assistant kind=text"
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "seq=14.0 session={s1} stream=s1 role=assistant kind=text"
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!("seq=5.0 session={plain} role=assistant kind=text")),
            "plain session omits stream= label: {rendered}"
        );
    }

    fn route_of(q: &str) -> (&'static str, String) {
        match route_query(q) {
            QueryRoute::Fts(e) => ("fts", e.to_string()),
            QueryRoute::Substring(n) => ("substring", n.to_string()),
        }
    }

    #[test]
    fn route_query_sends_hyphenated_and_snake_case_to_fts_phrase_and_backticks_to_substring() {
        let fts = |s: &str| ("fts", s.to_string());
        let sub = |s: &str| ("substring", s.to_string());

        // `-` / `_` tokens → quoted FTS5 phrase.
        assert_eq!(route_of("eng-lead"), fts("\"eng-lead\""));
        assert_eq!(route_of("log_search"), fts("\"log_search\""));
        assert_eq!(route_of("backend-c"), fts("\"backend-c\""));
        assert_eq!(route_of("2026-11-08"), fts("\"2026-11-08\""));
        assert_eq!(route_of("  eng-lead  "), fts("\"eng-lead\""));
        // Edge cases: separators around/between alphanumerics still phrase; no alphanumeric → scan.
        assert_eq!(route_of("-x"), fts("\"-x\""));
        assert_eq!(route_of("a--b"), fts("\"a--b\""));
        assert_eq!(route_of("_"), sub("_"));
        assert_eq!(route_of("--"), sub("--"));

        // Backticks, paths and code punctuation stay on the substring path.
        assert_eq!(route_of("`eng-lead`"), sub("eng-lead"));
        assert_eq!(
            route_of("crates/agent/src/loop_.rs"),
            sub("crates/agent/src/loop_.rs")
        );
        assert_eq!(route_of("pump.rs"), sub("pump.rs"));
        assert_eq!(route_of("a::b"), sub("a::b"));
        assert_eq!(route_of("x[0]"), sub("x[0]"));
        assert_eq!(route_of("[x]"), sub("[x]"));
        assert_eq!(route_of("k=v"), sub("k=v"));
        assert_eq!(route_of("eng-lead.rs"), sub("eng-lead.rs"));

        // Unchanged: plain word, prefix wildcard, quoted phrase, multi-word.
        assert_eq!(route_of("pump"), fts("pump"));
        assert_eq!(route_of("pump*"), fts("pump*"));
        assert_eq!(route_of("\"eng lead\""), fts("\"eng lead\""));
        assert_eq!(route_of("eng-lead said"), fts("eng-lead said"));

        // UTF-8: no panic on backtick slicing, sensible routing.
        assert_eq!(route_of("café-crème"), fts("\"café-crème\""));
        assert_eq!(route_of("日本_語"), fts("\"日本_語\""));
        assert_eq!(route_of("`é`"), sub("é"));
        assert_eq!(route_of("`日本_語`"), sub("日本_語"));
        assert_eq!(route_of("é"), fts("é"));
        assert_eq!(route_of("é*"), fts("é*"));
        assert_eq!(route_of("`"), sub("`"));
    }

    #[test]
    fn search_finds_hyphenated_snake_case_and_date_tokens_via_fts_phrase() {
        let conn = open_test_log(true);
        let s1 = SessionId::new();
        insert_session(&conn, 1, s1, "alpha");
        let texts = [
            "eng-lead said hi",
            "log_search works",
            "eng and lead apart",
            "deploy on 2026-11-08 done",
            "café-crème served",
            "eng-leadership notes",
        ];
        for (i, t) in texts.iter().enumerate() {
            insert_event(
                &conn,
                1,
                i as i64 + 1,
                0,
                1_733_200_000_000,
                1,
                "text",
                None,
                None,
                t,
                true,
            );
        }
        let run = |q: &str| {
            search(&conn, q, &Scope::All, &SearchFilter::default(), 10)
                .unwrap()
                .iter()
                .map(|h| h.seq)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        };
        // unicode61 splits on `-`/`_`, so "eng-lead" = adjacent tokens `eng lead`: the
        // non-adjacent "eng and lead apart" must NOT match, and neither does the longer token
        // "eng-leadership" (the unfixed substring scan returns both).
        assert_eq!(run("eng-lead"), vec![1]);
        assert_eq!(run("log_search"), vec![2]);
        assert_eq!(run("2026-11-08"), vec![4]);
        assert_eq!(run("café-crème"), vec![5]);
        // Backticks still use the literal substring path: "eng-leadership" contains it.
        assert_eq!(run("`eng-lead`"), vec![1, 6]);
    }

    /// Gap 7b: a session-scoped substring search must (a) run under the configured `query_ms`, and
    /// (b) walk only that session's events newest-first, stopping at LIMIT, however much noise the other
    /// sessions hold.
    #[test]
    fn substring_session_scope_stops_at_limit_and_honors_timeout_cfg() {
        const LIMIT: usize = 5;
        const DISTRACTORS: i64 = 4;
        const NOISE_PER_SESSION: i64 = 400;
        const BASE: i64 = 1_733_200_000_000;

        let conn = open_test_log(true);
        let target = SessionId::new();
        insert_session(&conn, 1, target, "target");
        let distractors: Vec<SessionId> = (0..DISTRACTORS).map(|_| SessionId::new()).collect();
        for (i, id) in distractors.iter().enumerate() {
            insert_session(&conn, 2 + i as i64, *id, "noise");
        }
        let add = |sid: i64, seq: i64, at: i64, text: &str| {
            insert_event(&conn, sid, seq, 0, at, 1, "text", None, None, text, true);
        };

        // Target: 12 events, every one containing the substring except seq 9, so the newest-first walk
        // sees 11, 10, (9 skipped), 8, 7, 6 and must stop there.
        let utf8_text = "caf\u{e9} \u{65e5}\u{672c}\u{8a9e} \u{1F680} launch ndl_xyz";
        for seq in 0..12 {
            let text = if seq == 9 {
                "unrelated chatter without it".to_owned()
            } else {
                format!("target ndl_xyz hit number {seq}")
            };
            add(1, seq, BASE + seq, &text);
        }
        // Distractors: newer `at` than the target and the same trigrams / the substring itself.
        for (i, _) in distractors.iter().enumerate() {
            for seq in 0..NOISE_PER_SESSION {
                add(
                    2 + i as i64,
                    seq,
                    BASE + 1_000 + seq,
                    &format!("noise ndl_xyz row {seq} of distractor {i}"),
                );
            }
        }

        let cfg = LogConfig {
            query_ms: 1_234,
            ..LogConfig::default()
        };
        let mut trace = SearchTrace::default();
        let hits = search_cfg_traced(
            &conn,
            "`ndl_xyz`",
            &Scope::Session(target),
            &SearchFilter::default(),
            LIMIT,
            &cfg,
            &mut trace,
        )
        .unwrap();

        // Only the target session, newest first, exactly LIMIT.
        assert_eq!(hits.len(), LIMIT);
        assert!(hits.iter().all(|h| h.session == target.to_string()));
        assert_eq!(
            hits.iter().map(|h| h.seq).collect::<Vec<_>>(),
            vec![11, 10, 8, 7, 6]
        );
        assert!(hits[0].snippet.contains("[ndl_xyz]"), "{}", hits[0].snippet);

        // Configured deadline, not SEARCH_TIMEOUT_MS.
        assert_ne!(SEARCH_TIMEOUT_MS, 1_234);
        assert_eq!(trace.timeout_ms, 1_234);

        // Early stop: visited rows are bounded by the distance to the LIMIT-th hit, while the log holds
        // DISTRACTORS * NOISE_PER_SESSION other matching rows.
        let scanned = trace.session_rows_scanned.expect("session path ran");
        assert!(
            (LIMIT..=LIMIT + 2).contains(&scanned),
            "scanned {scanned} rows for LIMIT {LIMIT}"
        );
        assert!(scanned < (DISTRACTORS * NOISE_PER_SESSION) as usize / 100);

        // Every distractor also matches on its own (the noise is real), and stays scoped.
        for id in &distractors {
            let hs = search(
                &conn,
                "`ndl_xyz`",
                &Scope::Session(*id),
                &SearchFilter::default(),
                LIMIT,
            )
            .unwrap();
            assert_eq!(hs.len(), LIMIT);
            assert!(hs.iter().all(|h| h.session == id.to_string()));
        }

        // Unknown session -> no hits and no scan.
        let mut t2 = SearchTrace::default();
        let none = search_cfg_traced(
            &conn,
            "`ndl_xyz`",
            &Scope::Session(SessionId::new()),
            &SearchFilter::default(),
            LIMIT,
            &cfg,
            &mut t2,
        )
        .unwrap();
        assert!(none.is_empty());
        assert_eq!(t2.session_rows_scanned, Some(0));

        // Structured filters still apply in the session path.
        let f = SearchFilter {
            since_ms: Some(BASE + 7),
            ..SearchFilter::default()
        };
        let hits = search(&conn, "`ndl_xyz`", &Scope::Session(target), &f, 50).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.seq).collect::<Vec<_>>(),
            vec![11, 10, 8, 7]
        );

        // Timeout handling survives on the session path: a deadline of 0 ms aborts a long non-matching walk.
        let slow = SessionId::new();
        insert_session(&conn, 100, slow, "slow");
        conn.execute_batch("BEGIN").unwrap();
        for seq in 0..3_000 {
            add(100, seq, BASE + seq, "nothing to see here");
        }
        conn.execute_batch("COMMIT").unwrap();
        let mut t3 = SearchTrace::default();
        let err = search_impl(
            &conn,
            "`ndl_xyz`",
            &Scope::Session(slow),
            &SearchFilter::default(),
            LIMIT,
            0,
            &mut t3,
        )
        .expect_err("0 ms deadline must interrupt the session scan");
        assert!(
            format!("{err:#}").contains("timed out after 0 ms"),
            "{err:#}"
        );

        // UTF-8: multi-byte needles match in the session path exactly as in the global path (the
        // snippet is cut on char boundaries). 1- and 2-char needles skip trigrams and use LIKE.
        add(1, 20, BASE + 20, utf8_text);
        add(2, 900, BASE + 5_000, utf8_text);
        for needle in [
            "caf\u{e9}",
            "\u{e9}",
            "\u{65e5}\u{672c}",
            "\u{1F680}",
            "\u{672c}\u{8a9e} \u{1F680} la",
        ] {
            let q = format!("`{needle}`");
            let session_hits = search(
                &conn,
                &q,
                &Scope::Session(target),
                &SearchFilter::default(),
                LIMIT,
            )
            .unwrap();
            assert_eq!(session_hits.len(), 1, "needle {needle:?}");
            assert_eq!(session_hits[0].seq, 20);
            assert!(
                session_hits[0].snippet.contains(&format!("[{needle}]")),
                "{}",
                session_hits[0].snippet
            );
            let global: Vec<(i64, i64, String)> =
                search(&conn, &q, &Scope::All, &SearchFilter::default(), 50)
                    .unwrap()
                    .into_iter()
                    .filter(|h| h.session == target.to_string())
                    .map(|h| (h.seq, h.part, h.snippet))
                    .collect();
            let scoped: Vec<(i64, i64, String)> = session_hits
                .into_iter()
                .map(|h| (h.seq, h.part, h.snippet))
                .collect();
            assert_eq!(scoped, global, "needle {needle:?}");
        }
    }
}
