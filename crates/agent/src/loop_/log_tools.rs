//! 235 §6: the four direct tools of a log-mode session. Lane B.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use runtime::SessionId;
use serde::Deserialize;
use tools::{Risk, ToolOutput, ToolSpec};

use crate::log_index::{LogIndex, guard, read, search};

/// Tool name for `log_describe`.
pub const LOG_DESCRIBE: &str = "log_describe";
/// Tool name for `log_search`.
pub const LOG_SEARCH: &str = "log_search";
/// Tool name for `log_read`.
pub const LOG_READ: &str = "log_read";
/// Tool name for `log_query`.
pub const LOG_QUERY: &str = "log_query";

const SEARCH_DEFAULT_LIMIT: usize = 10;
const SEARCH_MAX_LIMIT: usize = 50;
const SEARCH_MAX_BYTES: usize = 4 * 1024;
const READ_DEFAULT_BYTES: usize = 16 * 1024;
const READ_FULL_BYTES: usize = 64 * 1024;

/// Whether `name` is one of the log-mode tools.
pub fn is_local(name: &str) -> bool {
    matches!(name, LOG_DESCRIBE | LOG_SEARCH | LOG_READ | LOG_QUERY)
}

#[derive(Default, Deserialize, schemars::JsonSchema)]
struct LogDescribeArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
struct LogSearchArgs {
    /// Words, FTS5 phrase/boolean/prefix query, or a single punctuated token / `backticked` substring.
    q: String,
    /// Scope: `"session"` (default), `"desk"` (desk + all its streams), `"all"`, or a session UUID.
    #[serde(default)]
    scope: Option<String>,
    /// Optional event kind filter (`text`, `call`, `result`, `thinking`, `binary`).
    #[serde(default)]
    kind: Option<String>,
    /// Optional tool name filter.
    #[serde(default)]
    tool: Option<String>,
    /// Optional inclusive start timestamp (RFC 3339, `YYYY-MM-DD`, or unix ms).
    #[serde(default)]
    since: Option<String>,
    /// Optional inclusive end timestamp (RFC 3339, `YYYY-MM-DD`, or unix ms).
    #[serde(default)]
    until: Option<String>,
    /// Maximum hits to return (default 10, max 50).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct LogReadArgs {
    /// First `seq` to read (inclusive).
    seq_from: i64,
    /// Last `seq` to read (inclusive); omit to read forward until the byte cap.
    #[serde(default)]
    seq_to: Option<i64>,
    /// Session UUID; omit for the current session.
    #[serde(default)]
    session: Option<String>,
    /// Lift the byte cap from 16 KiB to 64 KiB.
    #[serde(default)]
    full: bool,
    /// Byte offset within `seq_from` to resume reading an oversized message.
    #[serde(default)]
    offset_bytes: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct LogQueryArgs {
    /// Read-only SQL `SELECT` over the `events`, `sessions`, `events_fts`, and `events_tri` views.
    sql: String,
}

/// Specs for the four log-mode tools (`Risk::ReadOnly`, `direct: true`, mirroring `endless_tools::specs`).
pub fn specs() -> Vec<ToolSpec> {
    let spec = |name: &str, description: &str, schema: serde_json::Value| ToolSpec {
        name: name.into(),
        description: description.into(),
        schema,
        risk: Risk::ReadOnly,
        direct: true,
        returns: "str".to_owned(),
    };
    vec![
        spec(
            LOG_DESCRIBE,
            "Describe the log index views and columns, event kind counts for this session and overall, seq/date ranges, and example queries.",
            serde_json::to_value(schemars::schema_for!(LogDescribeArgs)).unwrap_or_default(),
        ),
        spec(
            LOG_SEARCH,
            "Search the raw event log by FTS5 words/phrases/prefix or exact substring (punctuated single token or `backticked`). Scope may be \"session\" (default), \"desk\" (desk and all its streams), \"all\", or a session UUID. Returns seq addresses you can pass to log_read.",
            serde_json::to_value(schemars::schema_for!(LogSearchArgs)).unwrap_or_default(),
        ),
        spec(
            LOG_READ,
            "Read verbatim messages from the session log in [seq_from, seq_to] with role headers, tool calls/results, and attached binaries. Capped at 16 KiB (64 KiB with full=true) with next_seq and offset_bytes paging.",
            serde_json::to_value(schemars::schema_for!(LogReadArgs)).unwrap_or_default(),
        ),
        spec(
            LOG_QUERY,
            "Run a guarded read-only SQL SELECT against the log index views (`events`, `sessions`, `events_fts`, `events_tri`). Time-, row-, and byte-bounded.",
            serde_json::to_value(schemars::schema_for!(LogQueryArgs)).unwrap_or_default(),
        ),
    ]
}

fn parse_time_ms(raw: &str, end_of_day: bool) -> Result<i64, String> {
    let s = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.timestamp_millis());
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let time = if end_of_day {
            NaiveTime::from_hms_milli_opt(23, 59, 59, 999).unwrap()
        } else {
            NaiveTime::MIN
        };
        return Ok(Utc
            .from_utc_datetime(&date.and_time(time))
            .timestamp_millis());
    }
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    Err(format!(
        "invalid timestamp `{s}` (expected RFC 3339, YYYY-MM-DD, or unix ms)"
    ))
}

fn desk_family_scope(
    log: &LogIndex,
    session: SessionId,
    allowed: Option<&[SessionId]>,
) -> anyhow::Result<search::Scope> {
    let sconn = log.sessions_reader()?;
    let sid = session.to_string();
    let desk_id: String = sconn.query_row(
        "SELECT COALESCE((SELECT stream_of FROM sessions WHERE id = ?1), ?1)",
        [&sid],
        |r| r.get(0),
    )?;
    let mut stmt = sconn.prepare("SELECT id FROM sessions WHERE id = ?1 OR stream_of = ?1")?;
    let rows = stmt.query_map([&desk_id], |r| r.get::<_, String>(0))?;
    let mut family: Vec<SessionId> = Vec::new();
    for row in rows {
        if let Ok(id) = row?.parse::<SessionId>() {
            family.push(id);
        }
    }
    if family.is_empty() {
        family.push(session);
    }
    if let Some(allow) = allowed {
        family.retain(|id| allow.contains(id));
    }
    Ok(search::Scope::Sessions(family))
}

fn resolve_scope(
    raw: Option<&str>,
    session: SessionId,
    allowed: Option<&[SessionId]>,
) -> Result<Option<search::Scope>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("session") => match allowed {
            Some(allow) if !allow.contains(&session) => {
                Ok(Some(search::Scope::Sessions(Vec::new())))
            }
            _ => Ok(Some(search::Scope::Session(session))),
        },
        Some("desk") => Ok(None),
        Some("all") => match allowed {
            Some(allow) => Ok(Some(search::Scope::Sessions(allow.to_vec()))),
            None => Ok(Some(search::Scope::All)),
        },
        Some(other) => {
            let target: SessionId = other.parse().map_err(|_| {
                format!(
                    "invalid scope `{other}` (expected \"session\", \"desk\", \"all\", or a session UUID)"
                )
            })?;
            if let Some(allow) = allowed
                && !allow.contains(&target)
            {
                return Err(format!("session {target} is outside allowed memory scope"));
            }
            Ok(Some(search::Scope::Session(target)))
        }
    }
}

fn building_refusal(pct: u8) -> ToolOutput {
    ToolOutput::err(format!("index building ({pct} %); log_read works now"))
}

fn write_scratch_binary(
    scratch_root: &Path,
    session: SessionId,
    seq_from: i64,
    name: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    use std::io::Write as _;

    let safe_name = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("file");
    let dir = scratch_root.join(session.to_string());
    platform::files::private_dir(&dir)?;
    let path = dir.join(format!(
        "{seq_from}-{}-{safe_name}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&path)?.write_all(bytes)?;
    Ok(path)
}

/// `allowed`: Some(sessions) for isolated-memory desks (scope clamped, log_query views filtered); None = all.
/// `scratch_root`: where log_read writes binaries (same 0700/0600 pattern as endless_tools::write_binary).
pub async fn run(
    log: &LogIndex,
    session: SessionId,
    allowed: Option<Vec<SessionId>>,
    name: &str,
    args: serde_json::Value,
    scratch_root: &Path,
) -> ToolOutput {
    match name {
        LOG_DESCRIBE => {
            if !args.is_null()
                && let Err(e) = serde_json::from_value::<LogDescribeArgs>(args)
            {
                return ToolOutput::err(format!("log_describe: bad arguments: {e}"));
            }
            if let Err(pct) = log.session_ready(session) {
                return building_refusal(pct);
            }
            let log = log.clone();
            match tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                let conn = log.reader()?;
                search::describe(&conn, session, allowed.as_deref())
            })
            .await
            {
                Ok(Ok(text)) => ToolOutput::ok(text),
                Ok(Err(e)) => ToolOutput::err(format!("log_describe: {e:#}")),
                Err(e) => ToolOutput::err(format!("log_describe: worker failed: {e}")),
            }
        }
        LOG_SEARCH => {
            let parsed: LogSearchArgs = match serde_json::from_value(args) {
                Ok(a) => a,
                Err(e) => return ToolOutput::err(format!("log_search: bad arguments: {e}")),
            };
            if let Err(pct) = log.session_ready(session) {
                return building_refusal(pct);
            }
            let pre_scope = match resolve_scope(parsed.scope.as_deref(), session, allowed.as_deref()) {
                Ok(s) => s,
                Err(e) => return ToolOutput::err(format!("log_search: {e}")),
            };
            let since_ms = match parsed.since.as_deref() {
                Some(s) => match parse_time_ms(s, false) {
                    Ok(ms) => Some(ms),
                    Err(e) => return ToolOutput::err(format!("log_search: {e}")),
                },
                None => None,
            };
            let until_ms = match parsed.until.as_deref() {
                Some(s) => match parse_time_ms(s, true) {
                    Ok(ms) => Some(ms),
                    Err(e) => return ToolOutput::err(format!("log_search: {e}")),
                },
                None => None,
            };
            let limit = parsed
                .limit
                .unwrap_or(SEARCH_DEFAULT_LIMIT)
                .clamp(1, SEARCH_MAX_LIMIT);
            let filter = search::SearchFilter {
                kind: parsed.kind,
                tool: parsed.tool,
                since_ms,
                until_ms,
            };
            let cfg = log.config();
            let max_bytes = SEARCH_MAX_BYTES.min(cfg.query_bytes as usize);
            let log = log.clone();
            let q = parsed.q;
            match tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                let scope = match pre_scope {
                    Some(s) => s,
                    None => desk_family_scope(&log, session, allowed.as_deref())?,
                };
                let conn = log.reader()?;
                let hits = search::search(&conn, &q, &scope, &filter, limit)?;
                Ok(search::render_hits(&hits, max_bytes))
            })
            .await
            {
                Ok(Ok(text)) => ToolOutput::ok(text),
                Ok(Err(e)) => ToolOutput::err(format!("log_search: {e:#}")),
                Err(e) => ToolOutput::err(format!("log_search: worker failed: {e}")),
            }
        }
        LOG_READ => {
            let parsed: LogReadArgs = match serde_json::from_value(args) {
                Ok(a) => a,
                Err(e) => return ToolOutput::err(format!("log_read: bad arguments: {e}")),
            };
            let target = match parsed
                .session
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => match s.parse::<SessionId>() {
                    Ok(id) => id,
                    Err(_) => {
                        return ToolOutput::err(format!("log_read: `{s}` is not a session UUID"));
                    }
                },
                None => session,
            };
            if let Some(ref allow) = allowed
                && !allow.contains(&target)
            {
                return ToolOutput::err(format!(
                    "log_read: session {target} is outside allowed memory scope"
                ));
            }
            let cap = if parsed.full {
                READ_FULL_BYTES
            } else {
                READ_DEFAULT_BYTES
            };
            let log = log.clone();
            let scratch_root = scratch_root.to_path_buf();
            let seq_from = parsed.seq_from;
            let seq_to = parsed.seq_to;
            let offset_bytes = parsed.offset_bytes.unwrap_or(0);
            let full = parsed.full;
            match tokio::task::spawn_blocking(move || -> anyhow::Result<ToolOutput> {
                let conn = log.sessions_reader()?;
                let mut out = read::read(&conn, target, seq_from, seq_to, cap, offset_bytes)?;
                if let Some(next) = out.next_seq {
                    let mut hint_args = format!("seq_from={next}");
                    if let Some(to) = seq_to {
                        let _ = write!(hint_args, ", seq_to={to}");
                    }
                    if let Some(off) = out.next_offset_bytes {
                        let _ = write!(hint_args, ", offset_bytes={off}");
                    }
                    if target != session {
                        let _ = write!(hint_args, ", session=\"{target}\"");
                    }
                    if full {
                        hint_args.push_str(", full=true");
                    }
                    let _ = write!(
                        out.text,
                        "\n[more messages available: call log_read({hint_args})]"
                    );
                }
                let mut files = Vec::with_capacity(out.binaries.len());
                for (bname, _mime, bytes) in out.binaries {
                    match write_scratch_binary(&scratch_root, target, seq_from, &bname, &bytes) {
                        Ok(p) => files.push(p),
                        Err(e) => {
                            let _ = write!(
                                out.text,
                                "\n(attachment {bname} could not be written: {e})"
                            );
                        }
                    }
                }
                Ok(ToolOutput {
                    files,
                    ..ToolOutput::ok(out.text)
                })
            })
            .await
            {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => ToolOutput::err(format!("log_read: {e:#}")),
                Err(e) => ToolOutput::err(format!("log_read: worker failed: {e}")),
            }
        }
        LOG_QUERY => {
            let parsed: LogQueryArgs = match serde_json::from_value(args) {
                Ok(a) => a,
                Err(e) => return ToolOutput::err(format!("log_query: bad arguments: {e}")),
            };
            if let Err(pct) = log.session_ready(session) {
                return building_refusal(pct);
            }
            let cfg = log.config();
            let log = log.clone();
            let sql = parsed.sql;
            match tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                let mut conn = log.reader()?;
                guard::query(&mut conn, &sql, allowed.as_deref(), &cfg)
            })
            .await
            {
                Ok(Ok(text)) => ToolOutput::ok(text),
                Ok(Err(e)) => ToolOutput::err(format!("log_query: {e:#}")),
                Err(e) => ToolOutput::err(format!("log_query: worker failed: {e}")),
            }
        }
        other => ToolOutput::err(format!("{other} is not a log tool")),
    }
}

/// Delete scratch binaries written by `log_read` once attached to the tool response.
pub fn discard(out: &ToolOutput) {
    for f in &out.files {
        if let Err(e) = std::fs::remove_file(f)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %f.display(), "log_read scratch: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_are_read_only_direct_and_match_contract_args() {
        let s = specs();
        let names: Vec<&str> = s.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, [LOG_DESCRIBE, LOG_SEARCH, LOG_READ, LOG_QUERY]);
        assert!(
            s.iter()
                .all(|t| t.direct && t.risk == Risk::ReadOnly && t.returns == "str")
        );
        assert!(s[1].schema["properties"]["q"].is_object());
        assert!(s[1].schema["properties"]["scope"].is_object());
        assert!(s[2].schema["properties"]["seq_from"].is_object());
        assert!(s[2].schema["properties"]["full"].is_object());
        assert!(s[2].schema["properties"]["offset_bytes"].is_object());
        assert!(s[3].schema["properties"]["sql"].is_object());
        assert!(
            is_local(LOG_DESCRIBE)
                && is_local(LOG_SEARCH)
                && is_local(LOG_READ)
                && is_local(LOG_QUERY)
        );
        assert!(!is_local("zoom"));
    }

    #[test]
    fn scope_clamping_and_timestamp_parsing() {
        let s1 = SessionId::new();
        let s2 = SessionId::new();
        let s3 = SessionId::new();

        // Unrestricted "all" -> Scope::All
        assert!(matches!(
            resolve_scope(Some("all"), s1, None).unwrap(),
            Some(search::Scope::All)
        ));

        // Restricted "all" -> Scope::Sessions([s1, s2])
        match resolve_scope(Some("all"), s1, Some(&[s1, s2])).unwrap() {
            Some(search::Scope::Sessions(ids)) => assert_eq!(ids, vec![s1, s2]),
            other => panic!("expected Some(Scope::Sessions), got {other:?}"),
        }

        // Restricted explicit disallowed UUID -> Err
        assert!(resolve_scope(Some(&s3.to_string()), s1, Some(&[s1, s2])).is_err());

        // Timestamp parsing
        let start = parse_time_ms("2026-12-03", false).unwrap();
        let end = parse_time_ms("2026-12-03", true).unwrap();
        assert_eq!(end - start, 86_399_999);
        assert_eq!(parse_time_ms("2026-12-03T00:00:00Z", false).unwrap(), start);
        assert_eq!(
            parse_time_ms("1733200000000", false).unwrap(),
            1_733_200_000_000
        );
        assert!(parse_time_ms("not-a-date", false).is_err());
    }

    #[test]
    fn discard_removes_scratch_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = SessionId::new();
        let p = write_scratch_binary(dir.path(), s, 7, "shot.png", b"hello").unwrap();
        assert!(p.exists());
        let out = ToolOutput {
            files: vec![p.clone()],
            ..ToolOutput::ok("ok")
        };
        discard(&out);
        assert!(!p.exists());
        // Idempotent when already removed.
        discard(&out);
    }

    #[tokio::test]
    async fn run_refuses_while_not_ready_and_executes_all_four_tools() {
        use base64::Engine as _;
        use genai::chat::{ChatMessage, ContentPart, MessageContent};

        let scratch = tempfile::tempdir().unwrap();
        let s1 = SessionId::new();
        let s2 = SessionId::new();

        // Disabled index: describe/search/query return the exact building refusal message.
        let off = LogIndex::disabled();
        for (tool, args) in [
            (LOG_DESCRIBE, serde_json::json!({})),
            (LOG_SEARCH, serde_json::json!({"q": "hello"})),
            (LOG_QUERY, serde_json::json!({"sql": "SELECT 1"})),
        ] {
            let out = run(&off, s1, None, tool, args, scratch.path()).await;
            assert!(out.is_error, "{tool} should error when not ready");
            assert_eq!(out.content, "index building (0 %); log_read works now");
        }

        // Real LogIndex backed by a temporary sessions.sqlite
        let dir = tempfile::tempdir().unwrap();
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = rusqlite::Connection::open(&sessions_path).unwrap();
        sconn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE sessions (
                     id TEXT PRIMARY KEY,
                     created_at TEXT NOT NULL,
                     title TEXT NOT NULL DEFAULT '',
                     kind TEXT NOT NULL DEFAULT 'chat'
                 );
                 CREATE TABLE messages (
                     session_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     body TEXT NOT NULL,
                     at TEXT NULL,
                     excluded TEXT NULL,
                     PRIMARY KEY (session_id, seq)
                 );
                 CREATE TABLE tool_calls (
                     session_id TEXT NOT NULL,
                     call_id TEXT NOT NULL,
                     name TEXT NOT NULL,
                     is_error INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY (session_id, call_id)
                 );",
            )
            .unwrap();

        let png = b"\x89PNG\r\n\x1a\n1234";
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(png);
        let msg1 = ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text("alpha_marker_token in session one".into()),
            ContentPart::from_binary_base64("image/png", png_b64, Some("snap.png".into())),
        ]));
        let msg2 = ChatMessage::user("beta_only_secret in session two");

        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'S1', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, kind) VALUES (?1, '2026-12-03T08:05:00Z', 'S2', 'chat')",
                [s2.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                rusqlite::params![s1.to_string(), serde_json::to_string(&msg1).unwrap()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:06:00Z')",
                rusqlite::params![s2.to_string(), serde_json::to_string(&msg2).unwrap()],
            )
            .unwrap();

        let idx = LogIndex::open(
            log_path,
            sessions_path,
            crate::log_index::LogConfig::default(),
        )
        .await
        .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while idx.session_ready(s1).is_err() || idx.session_ready(s2).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "index did not become ready"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        // 1. log_describe (unrestricted and isolated)
        let desc = run(
            &idx,
            s1,
            None,
            LOG_DESCRIBE,
            serde_json::json!({}),
            scratch.path(),
        )
        .await;
        assert!(!desc.is_error, "{}", desc.content);
        assert!(desc.content.contains("events("), "{}", desc.content);
        assert!(
            desc.content.contains("Whole log: 2 sessions"),
            "{}",
            desc.content
        );
        assert!(desc.content.contains("events_fts"), "{}", desc.content);

        let desc_iso = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_DESCRIBE,
            serde_json::json!({}),
            scratch.path(),
        )
        .await;
        assert!(!desc_iso.is_error, "{}", desc_iso.content);
        assert!(
            desc_iso.content.contains("Allowed scope: 1 sessions"),
            "{}",
            desc_iso.content
        );
        assert!(
            !desc_iso.content.contains("Whole log:"),
            "{}",
            desc_iso.content
        );
        assert!(
            !desc_iso.content.contains("events_fts"),
            "{}",
            desc_iso.content
        );
        assert!(
            !desc_iso.content.contains("events_tri"),
            "{}",
            desc_iso.content
        );

        // 2. log_search (trigram + isolated scope clamping)
        let hit = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_SEARCH,
            serde_json::json!({"q": "alpha_marker_token", "scope": "all"}),
            scratch.path(),
        )
        .await;
        assert!(!hit.is_error, "{}", hit.content);
        assert!(
            hit.content.contains("[alpha_marker_token]"),
            "{}",
            hit.content
        );

        let hidden = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_SEARCH,
            serde_json::json!({"q": "beta_only_secret", "scope": "all"}),
            scratch.path(),
        )
        .await;
        assert!(!hidden.is_error, "{}", hidden.content);
        assert!(
            !hidden.content.contains("beta_only_secret"),
            "{}",
            hidden.content
        );

        // 3. log_read writes binary scratch file and discard removes it
        let read_out = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_READ,
            serde_json::json!({"seq_from": 0}),
            scratch.path(),
        )
        .await;
        assert!(!read_out.is_error, "{}", read_out.content);
        assert!(
            read_out.content.contains("alpha_marker_token"),
            "{}",
            read_out.content
        );
        assert_eq!(read_out.files.len(), 1);
        assert_eq!(std::fs::read(&read_out.files[0]).unwrap(), png);
        discard(&read_out);
        assert!(!read_out.files[0].exists());

        // log_read refuses disallowed session
        let denied_read = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_READ,
            serde_json::json!({"seq_from": 0, "session": s2.to_string()}),
            scratch.path(),
        )
        .await;
        assert!(denied_read.is_error);

        // 4. log_query respects isolated views and authorizer
        let q_out = run(
            &idx,
            s1,
            Some(vec![s1]),
            LOG_QUERY,
            serde_json::json!({"sql": "SELECT session, text FROM events"}),
            scratch.path(),
        )
        .await;
        assert!(!q_out.is_error, "{}", q_out.content);
        assert!(
            q_out.content.contains("alpha_marker_token"),
            "{}",
            q_out.content
        );
        assert!(
            !q_out.content.contains("beta_only_secret"),
            "{}",
            q_out.content
        );

        let bad_q = run(
            &idx,
            s1,
            None,
            LOG_QUERY,
            serde_json::json!({"sql": "PRAGMA user_version"}),
            scratch.path(),
        )
        .await;
        assert!(bad_q.is_error);

        // 5. log_read cross-session paging hint includes session= and offset_bytes=
        let huge = ChatMessage::user(format!("HEAD-{}-TAIL-END", "X".repeat(20_000)));
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 1, ?2, '2026-12-03T08:07:00Z')",
                rusqlite::params![s2.to_string(), serde_json::to_string(&huge).unwrap()],
            )
            .unwrap();
        let page1 = run(
            &idx,
            s1,
            None,
            LOG_READ,
            serde_json::json!({"seq_from": 1, "session": s2.to_string()}),
            scratch.path(),
        )
        .await;
        assert!(!page1.is_error, "{}", page1.content);
        assert!(page1.content.contains("HEAD-"), "{}", page1.content);
        assert!(!page1.content.contains("TAIL-END"), "{}", page1.content);
        let expected_sess = format!("session=\"{s2}\"");
        assert!(
            page1.content.contains(&expected_sess),
            "paging hint missing session=: {}",
            page1.content
        );
        assert!(
            page1.content.contains("offset_bytes="),
            "paging hint missing offset_bytes=: {}",
            page1.content
        );
        // Extract offset_bytes from hint and read the remainder of seq 1.
        let offset_str = page1
            .content
            .split("offset_bytes=")
            .nth(1)
            .and_then(|s| s.split([',', ')']).next())
            .unwrap();
        let offset: usize = offset_str.parse().unwrap();
        let page2 = run(
            &idx,
            s1,
            None,
            LOG_READ,
            serde_json::json!({"seq_from": 1, "session": s2.to_string(), "offset_bytes": offset}),
            scratch.path(),
        )
        .await;
        assert!(!page2.is_error, "{}", page2.content);
        assert!(page2.content.contains("TAIL-END"), "{}", page2.content);
        assert!(
            !page2.content.contains("more messages available"),
            "{}",
            page2.content
        );
    }

    #[tokio::test]
    async fn log_search_scope_desk_returns_all_streams_and_respects_isolation() {
        use genai::chat::ChatMessage;

        let dir = tempfile::tempdir().unwrap();
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");
        let scratch = tempfile::tempdir().unwrap();

        let store = crate::store::Store::open(&sessions_path, None).await.unwrap();
        let desk = SessionId::new();
        let other = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, crate::MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(desk, &ChatMessage::user("cert_rotation_probe from desk s0"))
            .await
            .unwrap();

        let (s1, _) = store.fork_stream(desk, "s1").await.unwrap();
        let (s2, _) = store.fork_stream(desk, "s2").await.unwrap();
        store
            .append(s1, &ChatMessage::user("cert_rotation_probe from stream s1"))
            .await
            .unwrap();
        store
            .append(s2, &ChatMessage::user("cert_rotation_probe from stream s2"))
            .await
            .unwrap();

        store
            .create_session(other, "m", None, None, None)
            .await
            .unwrap();
        store
            .append(
                other,
                &ChatMessage::user("cert_rotation_probe from unrelated chat"),
            )
            .await
            .unwrap();

        let idx = LogIndex::open(
            log_path,
            sessions_path,
            crate::log_index::LogConfig::default(),
        )
        .await
        .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while idx.session_ready(desk).is_err()
            || idx.session_ready(s1).is_err()
            || idx.session_ready(s2).is_err()
            || idx.session_ready(other).is_err()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "index did not become ready"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        // Wait briefly for all newly appended messages across the 4 sessions to be indexed.
        let hit = loop {
            let out = run(
                &idx,
                s1,
                None,
                LOG_SEARCH,
                serde_json::json!({"q": "cert_rotation_probe", "scope": "desk", "limit": 20}),
                scratch.path(),
            )
            .await;
            assert!(!out.is_error, "{}", out.content);
            if out.content.contains("stream=s0")
                && out.content.contains("stream=s1")
                && out.content.contains("stream=s2")
            {
                break out;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for all desk streams to be indexed: {}",
                out.content
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        };

        assert!(hit.content.contains(&desk.to_string()), "{}", hit.content);
        assert!(hit.content.contains(&s1.to_string()), "{}", hit.content);
        assert!(hit.content.contains(&s2.to_string()), "{}", hit.content);
        assert!(
            !hit.content.contains(&other.to_string()),
            "unrelated session must be excluded from scope=desk: {}",
            hit.content
        );

        // Isolated-memory clamping: allowed = [desk, s1] excludes s2 even inside the desk family.
        let isolated = run(
            &idx,
            s1,
            Some(vec![desk, s1]),
            LOG_SEARCH,
            serde_json::json!({"q": "cert_rotation_probe", "scope": "desk", "limit": 20}),
            scratch.path(),
        )
        .await;
        assert!(!isolated.is_error, "{}", isolated.content);
        assert!(
            isolated.content.contains(&desk.to_string())
                && isolated.content.contains(&s1.to_string()),
            "{}",
            isolated.content
        );
        assert!(
            !isolated.content.contains(&s2.to_string())
                && !isolated.content.contains(&other.to_string()),
            "isolated scope must clamp desk family: {}",
            isolated.content
        );

        // Plain non-desk session with scope="desk" searches only itself.
        let solo = run(
            &idx,
            other,
            None,
            LOG_SEARCH,
            serde_json::json!({"q": "cert_rotation_probe", "scope": "desk", "limit": 20}),
            scratch.path(),
        )
        .await;
        assert!(!solo.is_error, "{}", solo.content);
        assert!(solo.content.contains(&other.to_string()), "{}", solo.content);
        assert!(!solo.content.contains(&desk.to_string()), "{}", solo.content);
    }
}
