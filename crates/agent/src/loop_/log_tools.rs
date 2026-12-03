//! 232 §6: the four direct tools of a log-mode session. Lane B.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use runtime::SessionId;
use serde::Deserialize;
use tools::{Risk, ToolOutput, ToolSpec};

use crate::log_index::{LogIndex, guard, read, search};

pub const LOG_DESCRIBE: &str = "log_describe";
pub const LOG_SEARCH: &str = "log_search";
pub const LOG_READ: &str = "log_read";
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
    /// Scope: `"session"` (default), `"all"`, or a session UUID.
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
            "Search the raw event log by FTS5 words/phrases/prefix or exact substring (punctuated single token or `backticked`). Returns seq addresses you can pass to log_read.",
            serde_json::to_value(schemars::schema_for!(LogSearchArgs)).unwrap_or_default(),
        ),
        spec(
            LOG_READ,
            "Read verbatim messages from the session log in [seq_from, seq_to] with role headers, tool calls/results, and attached binaries. Capped at 16 KiB (64 KiB with full=true) with next_seq paging.",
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

fn resolve_scope(
    raw: Option<&str>,
    session: SessionId,
    allowed: Option<&[SessionId]>,
) -> Result<search::Scope, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("session") => match allowed {
            Some(allow) if !allow.contains(&session) => Ok(search::Scope::Sessions(Vec::new())),
            _ => Ok(search::Scope::Session(session)),
        },
        Some("all") => match allowed {
            Some(allow) => Ok(search::Scope::Sessions(allow.to_vec())),
            None => Ok(search::Scope::All),
        },
        Some(other) => {
            let target: SessionId = other.parse().map_err(|_| {
                format!(
                    "invalid scope `{other}` (expected \"session\", \"all\", or a session UUID)"
                )
            })?;
            if let Some(allow) = allowed
                && !allow.contains(&target)
            {
                return Err(format!("session {target} is outside allowed memory scope"));
            }
            Ok(search::Scope::Session(target))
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
                search::describe(&conn, session)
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
            let scope = match resolve_scope(parsed.scope.as_deref(), session, allowed.as_deref()) {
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
            match tokio::task::spawn_blocking(move || -> anyhow::Result<ToolOutput> {
                let conn = log.sessions_reader()?;
                let mut out = read::read(&conn, target, seq_from, seq_to, cap)?;
                if let Some(next) = out.next_seq {
                    let _ = write!(
                        out.text,
                        "\n[more messages available: call log_read(seq_from={next})]"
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
            search::Scope::All
        ));

        // Restricted "all" -> Scope::Sessions([s1, s2])
        match resolve_scope(Some("all"), s1, Some(&[s1, s2])).unwrap() {
            search::Scope::Sessions(ids) => assert_eq!(ids, vec![s1, s2]),
            other => panic!("expected Scope::Sessions, got {other:?}"),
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
}
