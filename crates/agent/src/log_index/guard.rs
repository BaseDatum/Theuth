//! `log_query`: read-only SQL with authorizer and time limit (232 §6.4). Lane B.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runtime::SessionId;
use rusqlite::Connection;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;

use super::LogConfig;

/// Allowlisted SQL functions for `log_query` (232 §6.4): core scalar,
/// aggregate/window, date/time, `json_*`, and FTS5 (`snippet`, `highlight`,
/// `bm25`). Everything else — notably `load_extension`, `readfile`,
/// `writefile`, `edit`, `sqlite_*` — is denied.
fn is_allowed_function(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        // Core scalar
        "abs"
            | "changes"
            | "char"
            | "coalesce"
            | "concat"
            | "concat_ws"
            | "format"
            | "glob"
            | "hex"
            | "ifnull"
            | "iif"
            | "instr"
            | "length"
            | "like"
            | "likelihood"
            | "likely"
            | "lower"
            | "ltrim"
            | "max"
            | "min"
            | "nullif"
            | "octet_length"
            | "printf"
            | "quote"
            | "random"
            | "replace"
            | "round"
            | "rtrim"
            | "sign"
            | "soundex"
            | "substr"
            | "substring"
            | "trim"
            | "typeof"
            | "unhex"
            | "unicode"
            | "unlikely"
            | "upper"
            | "zeroblob"
            // Aggregate and window
            | "avg"
            | "count"
            | "group_concat"
            | "string_agg"
            | "sum"
            | "total"
            | "row_number"
            | "rank"
            | "dense_rank"
            | "percent_rank"
            | "cume_dist"
            | "ntile"
            | "lag"
            | "lead"
            | "first_value"
            | "last_value"
            | "nth_value"
            // Date and time
            | "date"
            | "time"
            | "datetime"
            | "julianday"
            | "unixepoch"
            | "strftime"
            | "timediff"
            // JSON1
            | "json"
            | "jsonb"
            | "json_array"
            | "jsonb_array"
            | "json_array_length"
            | "json_error_position"
            | "json_extract"
            | "jsonb_extract"
            | "json_insert"
            | "jsonb_insert"
            | "json_object"
            | "jsonb_object"
            | "json_patch"
            | "jsonb_patch"
            | "json_pretty"
            | "json_remove"
            | "jsonb_remove"
            | "json_replace"
            | "jsonb_replace"
            | "json_set"
            | "jsonb_set"
            | "json_type"
            | "json_valid"
            | "json_quote"
            | "json_group_array"
            | "jsonb_group_array"
            | "json_group_object"
            | "jsonb_group_object"
            // FTS5
            | "snippet"
            | "highlight"
            | "bm25"
            | "fts5"
            | "match"
    )
}

fn is_fts_table(name: &str) -> bool {
    matches!(
        name,
        "events_fts"
            | "events_fts_data"
            | "events_fts_idx"
            | "events_fts_docsize"
            | "events_fts_config"
            | "events_fts_content"
            | "events_tri"
            | "events_tri_data"
            | "events_tri_idx"
            | "events_tri_docsize"
            | "events_tri_config"
            | "events_tri_content"
    )
}

fn authorize(ctx: AuthContext<'_>, isolated: bool) -> Authorization {
    match ctx.action {
        AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Function { function_name } => {
            if is_allowed_function(function_name) {
                Authorization::Allow
            } else {
                Authorization::Deny
            }
        }
        // FTS5 internally runs `PRAGMA main.data_version` on first read to detect
        // concurrent changes; allow only that read-only pragma when FTS is enabled.
        AuthAction::Pragma {
            pragma_name,
            pragma_value: None,
        } if !isolated && pragma_name.eq_ignore_ascii_case("data_version") => Authorization::Allow,
        AuthAction::Read { table_name, .. } => {
            // CTEs and subqueries have no schema (`database_name == None`); real
            // tables and views always carry a schema name (`"main"`, `"temp"`, ...).
            if ctx.database_name.is_none() {
                return Authorization::Allow;
            }
            if ctx.database_name == Some("temp") && matches!(table_name, "events" | "sessions") {
                return Authorization::Allow;
            }
            if matches!(table_name, "json_each" | "json_tree") {
                return Authorization::Allow;
            }
            if ctx.database_name == Some("main") {
                if matches!(table_name, "events" | "sessions") {
                    if isolated {
                        // In isolated-memory desks, base tables may only be read
                        // through the filtered temp views `events` and `sessions`.
                        if matches!(ctx.accessor, Some("events" | "sessions")) {
                            return Authorization::Allow;
                        }
                        return Authorization::Deny;
                    }
                    return Authorization::Allow;
                }
                if !isolated && is_fts_table(table_name) {
                    return Authorization::Allow;
                }
            }
            Authorization::Deny
        }
        _ => Authorization::Deny,
    }
}

struct GuardCleanup<'a>(&'a Connection);

impl Drop for GuardCleanup<'_> {
    fn drop(&mut self) {
        let _ = self
            .0
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        let _ = self.0.progress_handler(0, None::<fn() -> bool>);
        let _ = self.0.execute_batch("PRAGMA query_only = 1;");
    }
}

fn install_temp_views(conn: &Connection, allowed: Option<&[SessionId]>) -> rusqlite::Result<()> {
    // `CREATE TEMP VIEW` writes to the temp schema, which SQLite rejects when
    // `PRAGMA query_only = 1` is active; toggle off only for view setup, then
    // immediately restore `query_only = 1`.
    conn.execute_batch("PRAGMA query_only = 0;")?;
    let (events_where, sessions_where) = match allowed {
        None => (String::new(), String::new()),
        Some([]) => (" WHERE 0".to_owned(), " WHERE 0".to_owned()),
        Some(ids) => {
            let list = ids
                .iter()
                .map(|id| format!("'{}'", id.to_string().replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(" WHERE s.uuid IN ({list})"),
                format!(" WHERE uuid IN ({list})"),
            )
        }
    };
    let ddl = format!(
        "DROP VIEW IF EXISTS temp.events;
         DROP VIEW IF EXISTS temp.sessions;
         CREATE TEMP VIEW events AS
           SELECT e.id, s.uuid AS session, e.seq, e.part, e.at, e.role, e.kind, e.tool,
                  e.call_id, e.is_error, e.bytes, e.text
           FROM main.events e JOIN main.sessions s USING(sid){events_where};
         CREATE TEMP VIEW sessions AS
           SELECT uuid AS session, title, kind, created
           FROM main.sessions{sessions_where};
         PRAGMA query_only = 1;"
    );
    let res = conn.execute_batch(&ddl);
    let _ = conn.execute_batch("PRAGMA query_only = 1;");
    res
}

fn format_cell(v: ValueRef<'_>) -> String {
    match v {
        ValueRef::Null => "NULL".to_owned(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Blob(b) => format!("<blob {} bytes>", b.len()),
        ValueRef::Text(bytes) => {
            let s = String::from_utf8_lossy(bytes);
            let mut out = String::with_capacity(s.len());
            for c in s.chars() {
                match c {
                    '\n' => out.push_str("\\n"),
                    '\r' => {}
                    '|' => out.push_str("\\|"),
                    other => out.push(other),
                }
            }
            out
        }
    }
}

/// Read-only SQL. Installs the authorizer (SELECT/READ on the temp views + base tables, allowlisted functions;
/// denies ATTACH, PRAGMA, writes, load_extension), a progress handler aborting after cfg.query_ms, creates the
/// temp views `events` and `sessions` of design 232 §6.4 (filtered to `allowed` when Some), caps rows/bytes.
pub fn query(
    conn: &mut Connection,
    sql: &str,
    allowed: Option<&[SessionId]>,
    cfg: &LogConfig,
) -> anyhow::Result<String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        anyhow::bail!("SQL query is empty");
    }

    // Clear any prior hooks so view installation works cleanly if a connection is reused.
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
    conn.progress_handler(0, None::<fn() -> bool>)?;

    let _cleanup = GuardCleanup(conn);
    install_temp_views(conn, allowed)?;

    let isolated = allowed.is_some();
    conn.authorizer(Some(move |ctx: AuthContext<'_>| authorize(ctx, isolated)))?;

    let timed_out = Arc::new(AtomicBool::new(false));
    let timeout_flag = Arc::clone(&timed_out);
    let deadline = Instant::now() + Duration::from_millis(u64::from(cfg.query_ms));
    conn.progress_handler(
        1000,
        Some(move || {
            if Instant::now() >= deadline {
                timeout_flag.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        }),
    )?;

    let mut stmt = match conn.prepare(trimmed) {
        Ok(s) => s,
        Err(_) if timed_out.load(Ordering::Relaxed) => {
            anyhow::bail!("query timed out after {} ms", cfg.query_ms);
        }
        Err(e) => return Err(anyhow::anyhow!("SQL refused: {e}")),
    };

    let col_count = stmt.column_count();
    let headers: Vec<String> = (0..col_count)
        .map(|i| stmt.column_name(i).unwrap_or("?").to_owned())
        .collect();

    let max_rows = cfg.query_rows as usize;
    let max_bytes = cfg.query_bytes as usize;

    let mut out = String::new();
    if !headers.is_empty() {
        out.push_str(&headers.join(" | "));
        out.push('\n');
        let sep: Vec<&str> = headers.iter().map(|_| "---").collect();
        out.push_str(&sep.join(" | "));
    }

    let mut rows = match stmt.query([]) {
        Ok(r) => r,
        Err(_) if timed_out.load(Ordering::Relaxed) => {
            anyhow::bail!("query timed out after {} ms", cfg.query_ms);
        }
        Err(e) => return Err(anyhow::anyhow!("query failed: {e}")),
    };

    let mut row_count = 0usize;
    let mut cut_rows = false;
    let mut cut_bytes = false;

    loop {
        let next = match rows.next() {
            Ok(opt) => opt,
            Err(_) if timed_out.load(Ordering::Relaxed) => {
                anyhow::bail!("query timed out after {} ms", cfg.query_ms);
            }
            Err(e) => return Err(anyhow::anyhow!("query failed: {e}")),
        };
        let Some(row) = next else {
            break;
        };
        if row_count >= max_rows {
            cut_rows = true;
            break;
        }
        let mut line = String::new();
        for i in 0..col_count {
            if i > 0 {
                line.push_str(" | ");
            }
            let val = row.get_ref(i)?;
            line.push_str(&format_cell(val));
        }

        // Reserve space for a possible cut note so total stays <= max_bytes.
        let note_reserve = 48;
        if out.len() + 1 + line.len() + note_reserve > max_bytes {
            if row_count == 0 && out.len() + 1 < max_bytes {
                // Include a truncated prefix of the first row rather than returning 0 rows.
                out.push('\n');
                let avail = max_bytes.saturating_sub(out.len() + note_reserve);
                let cut = line.floor_char_boundary(avail);
                out.push_str(&line[..cut]);
                out.push('…');
            }
            cut_bytes = true;
            break;
        }
        out.push('\n');
        out.push_str(&line);
        row_count += 1;
    }

    if row_count == 0 && !cut_bytes {
        out.push_str("\n(0 rows)");
    } else if cut_rows {
        let _ = write!(out, "\n[… truncated at {max_rows} rows]");
    } else if cut_bytes {
        let _ = write!(out, "\n[… truncated at {max_bytes} bytes]");
    }

    if out.len() > max_bytes {
        let cut = out.floor_char_boundary(max_bytes);
        out.truncate(cut);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_index::search::test_support::{insert_event, insert_session, open_test_log};

    fn test_cfg() -> LogConfig {
        LogConfig {
            query_ms: 2_000,
            query_rows: 200,
            query_bytes: 16_000,
            ..LogConfig::default()
        }
    }

    #[test]
    fn allows_select_and_fts_and_enforces_isolated_views() {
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
            "alpha secret",
            true,
        );
        insert_event(
            &conn,
            2,
            0,
            0,
            1_733_200_100_000,
            0,
            "text",
            None,
            None,
            "beta secret",
            true,
        );

        let cfg = test_cfg();

        // Unrestricted sees both sessions and can join events_fts with snippet/bm25.
        let out = query(
            &mut conn,
            "SELECT e.session, e.seq, snippet(events_fts, 0, '[', ']', '…', 10) AS s \
             FROM events_fts JOIN events e ON e.id = events_fts.rowid \
             WHERE events_fts MATCH 'secret' ORDER BY bm25(events_fts)",
            None,
            &cfg,
        )
        .unwrap();
        assert!(out.contains(&s1.to_string()), "{out}");
        assert!(out.contains(&s2.to_string()), "{out}");
        assert!(out.contains("[secret]"), "{out}");

        // Isolated to s1 sees only s1 and cannot bypass via main.events or events_fts.
        let out = query(
            &mut conn,
            "SELECT session, text FROM events",
            Some(&[s1]),
            &cfg,
        )
        .unwrap();
        assert!(out.contains("alpha secret"), "{out}");
        assert!(!out.contains("beta secret"), "{out}");

        let bypass = query(&mut conn, "SELECT text FROM main.events", Some(&[s1]), &cfg);
        assert!(bypass.is_err(), "main.events bypass must fail");

        let fts_bypass = query(
            &mut conn,
            "SELECT text FROM events_fts WHERE events_fts MATCH 'secret'",
            Some(&[s1]),
            &cfg,
        );
        assert!(
            fts_bypass.is_err(),
            "direct events_fts under isolation must fail"
        );
    }

    #[test]
    fn authorizer_refuses_attach_pragma_insert_and_load_extension() {
        let mut conn = open_test_log(true);
        let cfg = test_cfg();

        for bad in [
            "ATTACH DATABASE ':memory:' AS other",
            "PRAGMA table_info(events)",
            "PRAGMA query_only = 0",
            "INSERT INTO sessions(sid, uuid) VALUES (99, 'x')",
            "DELETE FROM events",
            "UPDATE sessions SET title = 'pwn'",
            "DROP TABLE events",
            "CREATE TABLE evil(x)",
            "SELECT load_extension('evil')",
        ] {
            let res = query(&mut conn, bad, None, &cfg);
            assert!(res.is_err(), "expected refusal for: {bad}, got: {res:?}");
        }
    }

    #[test]
    fn progress_handler_aborts_recursive_cte_by_time() {
        let mut conn = open_test_log(false);
        let mut cfg = test_cfg();
        cfg.query_ms = 200;

        let start = Instant::now();
        let res = query(
            &mut conn,
            "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt) SELECT COUNT(*) FROM cnt",
            None,
            &cfg,
        );
        let elapsed = start.elapsed();
        assert!(res.is_err(), "infinite CTE must abort");
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.contains("timed out"), "unexpected error: {msg}");
        assert!(
            elapsed < Duration::from_secs(3),
            "took too long: {elapsed:?}"
        );
    }

    #[test]
    fn caps_rows_and_bytes_with_cut_note() {
        let mut conn = open_test_log(false);
        let s1 = SessionId::new();
        insert_session(&conn, 1, s1, "cap");
        for i in 0..30 {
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
                &format!("row-{i:02} {}", "x".repeat(80)),
                false,
            );
        }

        let mut cfg = test_cfg();
        cfg.query_rows = 5;
        let out = query(
            &mut conn,
            "SELECT seq, text FROM events ORDER BY seq",
            None,
            &cfg,
        )
        .unwrap();
        assert!(out.contains("truncated at 5 rows"), "{out}");

        cfg.query_rows = 100;
        cfg.query_bytes = 300;
        let out = query(
            &mut conn,
            "SELECT seq, text FROM events ORDER BY seq",
            None,
            &cfg,
        )
        .unwrap();
        assert!(out.len() <= 300, "len={} > 300", out.len());
        assert!(out.contains("truncated at 300 bytes"), "{out}");
    }
}
