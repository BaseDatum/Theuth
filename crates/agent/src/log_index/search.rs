//! `log_search`, `log_describe`, prefetch (232 §6). Lane B.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, SecondsFormat};
use runtime::SessionId;
use rusqlite::{Connection, ToSql, types::Value};
use serde::Serialize;

/// Default progress-handler deadline (ms) for bounded LIKE scans when trigram is off.
const FALLBACK_SCAN_MS: u64 = 2_000;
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
    Fts(&'a str),
    Substring(&'a str),
}

fn route_query(q: &str) -> QueryRoute<'_> {
    let trimmed = q.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
        return QueryRoute::Substring(&trimmed[1..trimmed.len() - 1]);
    }
    if !trimmed.contains(char::is_whitespace) {
        if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
            return QueryRoute::Fts(trimmed);
        }
        // Single-word FTS5 prefix wildcard such as `pump*`.
        if let Some(stem) = trimmed.strip_suffix('*')
            && !stem.is_empty()
            && stem.chars().all(char::is_alphanumeric)
        {
            return QueryRoute::Fts(trimmed);
        }
        if trimmed.chars().any(|c| !c.is_alphanumeric()) {
            return QueryRoute::Substring(trimmed);
        }
    }
    QueryRoute::Fts(trimmed)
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
    true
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

struct ProgressGuard<'a>(&'a Connection);

impl Drop for ProgressGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

fn search_fts(
    conn: &Connection,
    fts_expr: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
) -> rusqlite::Result<Vec<Hit>> {
    let mut sql = String::from(
        "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, \
                snippet(events_fts, 0, '[', ']', '…', 32) \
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

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let role_num: i64 = row.get(4)?;
        let raw_snip: String = row.get(7)?;
        Ok(Hit {
            session: row.get(0)?,
            seq: row.get(1)?,
            part: row.get(2)?,
            at: format_at_ms(row.get(3)?),
            role: role_name(role_num),
            kind: row.get(5)?,
            tool: row.get(6)?,
            snippet: collapse_newlines(&raw_snip),
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn search_substring(
    conn: &Connection,
    needle: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
) -> anyhow::Result<Vec<Hit>> {
    if needle.is_empty() {
        return Ok(Vec::new());
    }

    let use_trigram = needle.chars().count() >= 3 && has_trigram_table(conn);
    let like_pat = format!("%{needle}%");
    let mut sql = String::new();
    let mut params = Vec::new();

    if use_trigram {
        sql.push_str(
            "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, e.text \
             FROM events_tri t \
             JOIN events e ON e.id = t.rowid \
             JOIN sessions s ON s.sid = e.sid \
             WHERE t.text LIKE ? AND instr(lower(e.text), lower(?)) > 0",
        );
        params.push(Value::Text(like_pat));
        params.push(Value::Text(needle.to_owned()));
    } else {
        sql.push_str(
            "SELECT s.uuid, e.seq, e.part, e.at, e.role, e.kind, e.tool, e.text \
             FROM events e \
             JOIN sessions s ON s.sid = e.sid \
             WHERE instr(lower(e.text), lower(?)) > 0",
        );
        params.push(Value::Text(needle.to_owned()));
    }

    if !push_scope_and_filter(&mut sql, &mut params, scope, f) {
        return Ok(Vec::new());
    }
    sql.push_str(" ORDER BY e.at DESC, e.id DESC LIMIT ?");
    params.push(Value::Integer(limit as i64));

    let timed_out = Arc::new(AtomicBool::new(false));
    let _guard = if !use_trigram {
        let flag = Arc::clone(&timed_out);
        let deadline = Instant::now() + Duration::from_millis(FALLBACK_SCAN_MS);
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
        Some(ProgressGuard(conn))
    } else {
        None
    };

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let role_num: i64 = row.get(4)?;
        let text: String = row.get(7)?;
        Ok(Hit {
            session: row.get(0)?,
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
                    Err(_) if timed_out.load(Ordering::Relaxed) => {
                        anyhow::bail!("substring scan timed out after {FALLBACK_SCAN_MS} ms");
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Err(_) if timed_out.load(Ordering::Relaxed) => {
            anyhow::bail!("substring scan timed out after {FALLBACK_SCAN_MS} ms");
        }
        Err(e) => return Err(e.into()),
    }
    Ok(out)
}

/// Word/phrase → events_fts (bm25); a single punctuated token or a `backticked` query → events_tri (substring);
/// trigram off → LIKE scan bounded by the progress handler.
pub fn search(
    conn: &Connection,
    q: &str,
    scope: &Scope,
    f: &SearchFilter,
    limit: usize,
) -> anyhow::Result<Vec<Hit>> {
    let trimmed = q.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    match route_query(trimmed) {
        QueryRoute::Substring(needle) => search_substring(conn, needle, scope, f, limit),
        QueryRoute::Fts(expr) => match search_fts(conn, expr, scope, f, limit) {
            Ok(hits) => Ok(hits),
            Err(first_err) => {
                // Fall back to literal quoted tokens when raw FTS5 syntax fails.
                if let Some(quoted) = quote_fts_fallback(expr)
                    && quoted != expr
                    && let Ok(hits) = search_fts(conn, &quoted, scope, f, limit)
                {
                    return Ok(hits);
                }
                Err(first_err).context("FTS5 query failed")
            }
        },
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
        let _ = write!(
            entry,
            "seq={}.{} session={} role={} kind={}",
            h.seq, h.part, h.session, h.role, h.kind
        );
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
pub fn describe(conn: &Connection, session: SessionId) -> anyhow::Result<String> {
    let sess_uuid = session.to_string();
    let (sess_min, sess_max, sess_total): (Option<i64>, Option<i64>, i64) = conn.query_row(
        "SELECT MIN(e.seq), MAX(e.seq), COUNT(*) \
         FROM events e JOIN sessions s ON s.sid = e.sid \
         WHERE s.uuid = ?1",
        [&sess_uuid],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;

    let mut sess_kinds = Vec::new();
    {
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

    let (all_total, all_min_at, all_max_at): (i64, Option<i64>, Option<i64>) =
        conn.query_row("SELECT COUNT(*), MIN(at), MAX(at) FROM events", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let all_sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;

    let mut all_kinds = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT kind, COUNT(*) FROM events GROUP BY kind ORDER BY COUNT(*) DESC, kind ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows {
            all_kinds.push(r?);
        }
    }

    let trigram_on = has_trigram_table(conn);

    let mut out = String::new();
    out.push_str("Views (for log_query):\n");
    out.push_str(
        "  events(id, session, seq, part, at, role, kind, tool, call_id, is_error, bytes, text)\n",
    );
    out.push_str("    role: 0=user, 1=assistant, 2=tool, 3=system · at: unix ms\n");
    out.push_str("  sessions(session, title, kind, created)\n");
    out.push_str(
        "  events_fts(text)  -- FTS5 porter unicode61 (join events_fts.rowid = events.id)\n",
    );
    let _ = writeln!(
        out,
        "  events_tri(text)  -- FTS5 trigram ({})",
        if trigram_on { "enabled" } else { "disabled" }
    );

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
    let _ = writeln!(
        out,
        "Whole log: {all_sessions} sessions, {all_total} events, dates {date_range}"
    );
    if !all_kinds.is_empty() {
        let parts: Vec<String> = all_kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        let _ = writeln!(out, "  kinds: {}", parts.join(", "));
    }

    out.push('\n');
    out.push_str("Example queries:\n");
    out.push_str("  1. SELECT e.seq, e.kind, e.tool, snippet(events_fts, 0, '[', ']', '…', 20) FROM events_fts JOIN events e ON e.id = events_fts.rowid WHERE events_fts MATCH '\"prefix cache\"' ORDER BY bm25(events_fts) LIMIT 10\n");
    out.push_str("  2. SELECT tool, COUNT(*) AS calls, SUM(COALESCE(is_error, 0)) AS errs FROM events WHERE kind = 'result' GROUP BY tool ORDER BY calls DESC LIMIT 15\n");
    out.push_str("  3. SELECT session, MIN(seq) AS first_seq, MAX(seq) AS last_seq, COUNT(*) AS rows FROM events GROUP BY session ORDER BY MAX(at) DESC LIMIT 10");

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
             CREATE TABLE sessions(sid INTEGER PRIMARY KEY, uuid TEXT UNIQUE NOT NULL, title TEXT, kind TEXT, created INTEGER);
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

        let desc = describe(&conn, s1).unwrap();
        assert!(desc.contains("events(id, session, seq"));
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
}
