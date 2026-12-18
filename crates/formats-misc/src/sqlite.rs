//! SQLite 3 databases (`db sqlite sqlite3 db3 s3db itdb`): schema, row counts, one read-only statement.
//!
//! The file is opened `SQLITE_OPEN_READ_ONLY` through a `file:…?immutable=1` URI (no locks, no journal, a live
//! `-wal` is ignored), with `SQLITE_DBCONFIG_DEFENSIVE` on, `trusted_schema` and triggers off, `query_only`,
//! `ATTACH` disabled by limit, and a progress handler that interrupts at `Ctx::deadline`. Extension loading is not
//! compiled in. A query is one statement SQLite itself reports as read-only and that starts with SELECT, WITH,
//! VALUES or EXPLAIN.

use std::path::Path;
use std::time::Instant;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::{arg_usize, clip, hex};

static INFO: FormatInfo = FormatInfo {
    id: "sqlite",
    name: "SQLite 3 database",
    family: "database",
    extensions: &["db", "sqlite", "sqlite3", "db3", "s3db", "itdb"],
    used_for: "SQLite databases (app stores, caches, iTunes/Photos/browser DBs): schema, row counts, one read-only SELECT as rows or CSV",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["csv", "json"],
};

const MAGIC: &[u8] = b"SQLite format 3\0";
/// Longest cell text shown in a JSON summary.
const CELL_TEXT: usize = 2048;
/// Longest schema SQL shown per object.
const SCHEMA_SQL: usize = 4000;
/// Largest string or blob SQLite will materialise.
const MAX_VALUE_BYTES: i32 = 64 * 1024 * 1024;
/// Rows a convert writes at most.
const CONVERT_ROWS: usize = 1_000_000;

pub(crate) struct Sqlite;

impl Format for Sqlite {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(MAGIC) {
            return 0;
        }
        // GeoPackage (formats-gis) claims its own application ids.
        let gpkg = head
            .get(68..72)
            .is_some_and(|a| a == b"GPKG" || a == b"GP10" || a == b"GP11");
        if gpkg { 40 } else { 80 }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "counts": {"type": "boolean", "description": "Count rows of every ordinary table (default true; each count stops at the deadline)."}
            }}),
            Op::Query | Op::Convert => json!({"type": "object", "properties": {
                "sql": {"type": "string", "description": "One read-only statement: SELECT, WITH … SELECT, VALUES or EXPLAIN. No ATTACH, PRAGMA writes or DML. Example: SELECT name, count(*) FROM t GROUP BY 1"},
                "table": {"type": "string", "description": "Shorthand for SELECT * FROM <table> (ignored when `sql` is given)."},
                "limit": {"type": "integer", "description": "Rows returned (query default 100, capped by max_rows; convert default and cap 1,000,000)."},
                "offset": {"type": "integer", "description": "Rows skipped first (with `table`)."}
            }}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let conn = open(ctx, path)?;
        let counts = args.get("counts").and_then(Value::as_bool).unwrap_or(true);
        let header = header(path)?;
        let mut truncated = false;
        let mut tables = Vec::new();
        let mut others = Vec::new();
        let mut stmt = conn
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")
            .map_err(|e| sql_err(ctx, e))?;
        let objects: Vec<(String, String, String, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .and_then(|rows| rows.collect())
            .map_err(|e| sql_err(ctx, e))?;
        for (kind, name, tbl, sql) in &objects {
            ctx.check_deadline()?;
            if tables.len() + others.len() >= ctx.max_rows {
                truncated = true;
                break;
            }
            let sql_text = sql.as_deref().map(|s| clip(s, SCHEMA_SQL));
            if kind != "table" {
                others.push(json!({"type": kind, "name": name, "table": tbl, "sql": sql_text}));
                continue;
            }
            let virt = sql.as_deref().is_some_and(|s| {
                s.trim_start()
                    .to_ascii_uppercase()
                    .starts_with("CREATE VIRTUAL")
            });
            let columns = if virt {
                Vec::new()
            } else {
                columns(&conn, name).unwrap_or_default()
            };
            let rows = if counts && !virt && Instant::now() < ctx.deadline {
                conn.query_row(&format!("SELECT count(*) FROM {}", ident(name)), [], |r| {
                    r.get::<_, i64>(0)
                })
                .ok()
            } else {
                None
            };
            let mut t = json!({"name": name, "columns": columns, "rows": rows});
            if virt {
                t["virtual"] = json!(true);
                t["sql"] = json!(sql_text);
            }
            tables.push(t);
        }
        let mut summary = json!({
            "format": "sqlite",
            "header": header,
            "sqlite_version": rusqlite::version(),
            "tables": tables,
            "objects": others,
        });
        let mut notes = Vec::new();
        if wal_sibling(path) {
            notes.push("a -wal file sits next to this database: opened immutable, so pages not yet checkpointed into the main file are not shown; copy db, -wal and -shm together and checkpoint the copy to see them");
        }
        if Instant::now() >= ctx.deadline {
            notes.push("deadline reached: some row counts are missing");
            truncated = true;
        }
        if !notes.is_empty() {
            summary["notes"] = json!(notes);
        }
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn has_text(&self) -> bool {
        true
    }

    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        let conn = open(ctx, path)?;
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name")
            .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
            .map_err(|e| sql_err(ctx, e))?;
        let mut units = Vec::new();
        let mut total = 0usize;
        for table in &tables {
            ctx.check_deadline()?;
            let t = ident(table);
            // Rowid order where the table has one (WITHOUT ROWID and some virtual tables do not).
            let stmt = conn
                .prepare(&format!("SELECT * FROM {t} ORDER BY rowid"))
                .or_else(|_| conn.prepare(&format!("SELECT * FROM {t}")));
            let Ok(mut stmt) = stmt else { continue };
            let names: Vec<String> = stmt.column_names().into_iter().map(String::from).collect();
            let mut rows = stmt.query([]).map_err(|e| sql_err(ctx, e))?;
            let mut n = 0usize;
            loop {
                let row = match rows.next() {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(e) => return Err(sql_err(ctx, e)),
                };
                n += 1;
                if n.is_multiple_of(256) {
                    ctx.check_deadline()?;
                }
                if total > ctx.max_text {
                    return Ok(units);
                }
                let mut text = String::new();
                for (i, name) in names.iter().enumerate() {
                    let v = match row.get_ref(i).map_err(|e| sql_err(ctx, e))? {
                        ValueRef::Null | ValueRef::Blob(_) => continue,
                        ValueRef::Integer(i) => i.to_string(),
                        ValueRef::Real(f) => f.to_string(),
                        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
                    };
                    if !text.is_empty() {
                        text.push_str(" | ");
                    }
                    text.push_str(name);
                    text.push('=');
                    text.push_str(&v);
                }
                if text.is_empty() {
                    continue;
                }
                total += text.len();
                units.push(TextUnit::at(format!("table {table}, row {n}"), text));
            }
        }
        Ok(units)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let conn = open(ctx, path)?;
        let limit = arg_usize(args, "limit", 100, ctx.max_rows);
        let (columns, rows, more) = run(ctx, &conn, args, limit)?;
        let mut text_bytes = 0usize;
        let mut out = Vec::with_capacity(rows.len());
        let mut truncated = more;
        for r in rows {
            let row: Vec<Value> = r.iter().map(cell_json).collect();
            text_bytes += row.iter().map(|v| v.to_string().len()).sum::<usize>();
            if text_bytes > ctx.max_text && !out.is_empty() {
                truncated = true;
                break;
            }
            out.push(row);
        }
        let summary =
            json!({"columns": columns, "rows": out, "row_count": out.len(), "more": truncated});
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let conn = open(ctx, path)?;
        let limit = arg_usize(args, "limit", CONVERT_ROWS, CONVERT_ROWS);
        let (columns, rows, more) = run(ctx, &conn, args, limit)?;
        let stem = args.get("table").and_then(Value::as_str).unwrap_or("query");
        let out = ctx.out_path(stem, to);
        match to {
            "csv" => {
                let text: Vec<Vec<String>> = rows
                    .iter()
                    .map(|r| r.iter().map(cell_text).collect())
                    .collect();
                formats::table::write_csv(&columns, &text, &out)?;
            }
            "json" => {
                let objs: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        Value::Object(
                            columns
                                .iter()
                                .cloned()
                                .zip(r.iter().map(cell_json))
                                .collect(),
                        )
                    })
                    .collect();
                std::fs::write(
                    &out,
                    serde_json::to_vec_pretty(&objs).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
            }
            other => return Err(FmtError::Unsupported(format!("sqlite convert to {other}"))),
        }
        let summary = json!({"rows": rows.len(), "columns": columns, "more": more, "path": out});
        Ok(OpResult {
            summary,
            outputs: vec![Output::file(out)],
            truncated: more,
        })
    }
}

/// An owned cell.
enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(usize, Vec<u8>),
}

fn cell_json(c: &Cell) -> Value {
    match c {
        Cell::Null => Value::Null,
        Cell::Int(i) => json!(i),
        Cell::Real(f) => json!(f),
        Cell::Text(s) => json!(clip(s, CELL_TEXT)),
        Cell::Blob(n, head) => json!({"blob_bytes": n, "head_hex": hex(head)}),
    }
}

fn cell_text(c: &Cell) -> String {
    match c {
        Cell::Null => String::new(),
        Cell::Int(i) => i.to_string(),
        Cell::Real(f) => f.to_string(),
        Cell::Text(s) => s.clone(),
        Cell::Blob(n, _) => format!("<blob {n} bytes>"),
    }
}

/// Open `path` read-only, immutable and defensive, interrupting at `ctx.deadline`.
fn open(ctx: &Ctx, path: &Path) -> Result<Connection, FmtError> {
    let head = formats::read_head(path)?;
    if !head.starts_with(MAGIC) {
        return Err(FmtError::Parse(
            "not an SQLite 3 database (no `SQLite format 3` header)".into(),
        ));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri(path)?, flags)
        .map_err(|e| FmtError::Parse(format!("sqlite open: {e}")))?;
    let cfg = |c: DbConfig, on: bool| conn.set_db_config(c, on).map(|_| ());
    cfg(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .and_then(|()| cfg(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false))
        .and_then(|()| cfg(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false))
        .and_then(|()| conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0).map(|_| ()))
        .and_then(|()| {
            conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_VALUE_BYTES)
                .map(|_| ())
        })
        .and_then(|()| {
            conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 100_000)
                .map(|_| ())
        })
        .and_then(|()| conn.pragma_update(None, "query_only", true))
        .map_err(|e| FmtError::Other(format!("sqlite hardening: {e}")))?;
    let deadline = ctx.deadline;
    conn.progress_handler(10_000, Some(move || Instant::now() >= deadline))
        .map_err(|e| FmtError::Other(format!("sqlite progress handler: {e}")))?;
    Ok(conn)
}

/// `file:` URI for `path` with `immutable=1`; every byte outside the unreserved set and `/` is percent-encoded.
fn uri(path: &Path) -> Result<String, FmtError> {
    let abs = std::path::absolute(path)?;
    let s = abs
        .to_str()
        .ok_or_else(|| FmtError::Args("database path is not valid UTF-8".into()))?;
    let mut s = s.replace('\\', "/");
    if !s.starts_with('/') {
        s.insert(0, '/'); // Windows drive path: file:/C:/…
    }
    let mut out = String::from("file:");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push_str("?mode=ro&immutable=1");
    Ok(out)
}

fn wal_sibling(path: &Path) -> bool {
    let mut name = path.as_os_str().to_owned();
    name.push("-wal");
    Path::new(&name).exists()
}

/// Facts from the 100-byte file header.
fn header(path: &Path) -> Result<Value, FmtError> {
    let h = formats::read_head(path)?;
    if h.len() < 100 {
        return Err(FmtError::Parse(
            "SQLite header shorter than 100 bytes".into(),
        ));
    }
    let be32 = |o: usize| u32::from_be_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
    let ps = u16::from_be_bytes([h[16], h[17]]);
    let page_size = if ps == 1 { 65536 } else { u32::from(ps) };
    let encoding = match be32(56) {
        1 => "UTF-8",
        2 => "UTF-16le",
        3 => "UTF-16be",
        _ => "unset",
    };
    let file_bytes = std::fs::metadata(path)?.len();
    Ok(json!({
        "file_bytes": file_bytes,
        "page_size": page_size,
        "page_count": be32(28),
        "journal": if h[18] == 2 || h[19] == 2 { "wal" } else { "rollback" },
        "encoding": encoding,
        "user_version": be32(60),
        "application_id": format!("0x{:08x}", be32(68)),
        "schema_format": be32(44),
        "freelist_pages": be32(36),
        "written_by_sqlite": be32(96),
    }))
}

fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare("SELECT name, type, \"notnull\", pk FROM pragma_table_info(?1)")?;
    stmt.query_map([table], |r| {
        Ok(json!({
            "name": r.get::<_, String>(0)?,
            "type": r.get::<_, String>(1)?,
            "not_null": r.get::<_, i64>(2)? != 0,
            "pk": r.get::<_, i64>(3)? != 0,
        }))
    })?
    .collect()
}

/// `name` as a quoted SQL identifier.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The statement `args` asks for: `sql`, else `SELECT * FROM <table>` with `offset`.
fn statement(args: &Value) -> Result<String, FmtError> {
    if let Some(sql) = args
        .get("sql")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let first = sql
            .trim_start()
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if !matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "EXPLAIN") {
            return Err(FmtError::Args(format!(
                "only SELECT / WITH / VALUES / EXPLAIN statements run here, not {first:?}"
            )));
        }
        return Ok(sql.to_string());
    }
    let table = args
        .get("table")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("give `sql` (one SELECT) or `table`".into()))?;
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    Ok(format!(
        "SELECT * FROM {} LIMIT -1 OFFSET {offset}",
        ident(table)
    ))
}

/// Column names, rows, and whether more rows existed past the limit.
type Rows = (Vec<String>, Vec<Vec<Cell>>, bool);

/// Run the statement of `args`, keeping at most `limit` rows.
fn run(ctx: &Ctx, conn: &Connection, args: &Value, limit: usize) -> Result<Rows, FmtError> {
    let sql = statement(args)?;
    let mut stmt = conn.prepare(&sql).map_err(|e| sql_err(ctx, e))?;
    if !stmt.readonly() {
        return Err(FmtError::Args("the statement is not read-only".into()));
    }
    let columns: Vec<String> = stmt.column_names().into_iter().map(String::from).collect();
    let n = columns.len();
    let mut rows = stmt.query([]).map_err(|e| sql_err(ctx, e))?;
    let mut out = Vec::new();
    let mut more = false;
    while let Some(r) = rows.next().map_err(|e| sql_err(ctx, e))? {
        if out.len() >= limit {
            more = true;
            break;
        }
        let mut row = Vec::with_capacity(n);
        for i in 0..n {
            let v = r.get_ref(i).map_err(|e| sql_err(ctx, e))?;
            row.push(match v {
                ValueRef::Null => Cell::Null,
                ValueRef::Integer(i) => Cell::Int(i),
                ValueRef::Real(f) => Cell::Real(f),
                ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(b) => Cell::Blob(b.len(), b[..b.len().min(16)].to_vec()),
            });
        }
        out.push(row);
    }
    Ok((columns, out, more))
}

fn sql_err(ctx: &Ctx, e: rusqlite::Error) -> FmtError {
    if Instant::now() >= ctx.deadline {
        return FmtError::Timeout;
    }
    FmtError::Args(format!("sqlite: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn db(dir: &Path) -> std::path::PathBuf {
        let p = dir.join("my db #1?.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE tracks(id INTEGER PRIMARY KEY, title TEXT NOT NULL, secs REAL, art BLOB);
             CREATE INDEX tracks_title ON tracks(title);
             CREATE VIEW long AS SELECT * FROM tracks WHERE secs > 200;
             CREATE TABLE log(msg TEXT);
             CREATE TRIGGER t AFTER INSERT ON tracks BEGIN INSERT INTO log VALUES ('x'); END;
             INSERT INTO tracks(title, secs, art) VALUES ('One', 180.5, x'89504e47'), ('Two', 240, NULL), ('Three', 301, NULL);",
        )
        .unwrap();
        p
    }

    fn ctx(dir: &Path) -> Ctx {
        Ctx::new(dir.join("out"), Duration::from_secs(20)).unwrap()
    }

    #[test]
    fn inspect_lists_schema_and_counts() {
        let d = tempfile::tempdir().unwrap();
        let p = db(d.path());
        let head = formats::read_head(&p).unwrap();
        assert_eq!(Sqlite.sniff(&p, &head), 80);
        let r = Sqlite.inspect(&ctx(d.path()), &p, &json!({})).unwrap();
        let tables = r.summary["tables"].as_array().unwrap();
        let tracks = tables.iter().find(|t| t["name"] == "tracks").unwrap();
        assert_eq!(tracks["rows"], 3);
        assert_eq!(tracks["columns"][1]["name"], "title");
        assert_eq!(tracks["columns"][1]["not_null"], true);
        let kinds: Vec<&str> = r.summary["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["type"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"index") && kinds.contains(&"view") && kinds.contains(&"trigger"));
        assert_eq!(r.summary["header"]["encoding"], "UTF-8");
    }

    #[test]
    fn query_returns_rows_and_refuses_writes() {
        let d = tempfile::tempdir().unwrap();
        let p = db(d.path());
        let c = ctx(d.path());
        let r = Sqlite
            .query(
                &c,
                &p,
                &json!({"sql": "SELECT title, secs, art FROM tracks ORDER BY id"}),
            )
            .unwrap();
        assert_eq!(r.summary["columns"], json!(["title", "secs", "art"]));
        assert_eq!(r.summary["rows"][0][0], "One");
        assert_eq!(r.summary["rows"][0][2]["blob_bytes"], 4);
        assert_eq!(r.summary["rows"][0][2]["head_hex"], "89504e47");
        let r = Sqlite
            .query(&c, &p, &json!({"table": "long", "limit": 1}))
            .unwrap();
        assert_eq!(r.summary["rows"][0][1], "Two");
        assert!(r.truncated);
        for bad in [
            "DELETE FROM tracks",
            "SELECT 1; DELETE FROM tracks",
            "ATTACH DATABASE 'x.db' AS x",
            "PRAGMA writable_schema=1",
            "WITH x AS (SELECT 1) DELETE FROM tracks",
        ] {
            assert!(
                Sqlite.query(&c, &p, &json!({"sql": bad})).is_err(),
                "{bad} ran"
            );
        }
        let n: i64 = Connection::open(&p)
            .unwrap()
            .query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn runaway_query_hits_the_deadline() {
        let d = tempfile::tempdir().unwrap();
        let p = db(d.path());
        let mut c = ctx(d.path());
        c.deadline = Instant::now() + Duration::from_millis(200);
        let sql =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n) SELECT count(*) FROM n";
        assert!(matches!(
            Sqlite.query(&c, &p, &json!({"sql": sql})),
            Err(FmtError::Timeout)
        ));
    }

    #[test]
    fn convert_writes_csv() {
        let d = tempfile::tempdir().unwrap();
        let p = db(d.path());
        let r = Sqlite
            .convert(&ctx(d.path()), &p, "csv", &json!({"table": "tracks"}))
            .unwrap();
        let text = std::fs::read_to_string(&r.outputs[0].path).unwrap();
        assert!(
            text.starts_with("id,title,secs,art\n1,One,180.5,<blob 4 bytes>\n"),
            "{text}"
        );
    }

    #[test]
    fn text_units_per_row() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("notes.db");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT, img BLOB);
             INSERT INTO notes(body) VALUES ('first');
             INSERT INTO notes(body, img) VALUES ('flamingo', x'00ff');",
        )
        .unwrap();
        drop(c);
        let u = Sqlite.text(&ctx(d.path()), &p).unwrap();
        let hit = u.iter().find(|u| u.text.contains("flamingo")).unwrap();
        assert_eq!(hit.loc.as_deref(), Some("table notes, row 2"));
        assert_eq!(hit.text, "id=2 | body=flamingo");
        assert!(!hit.numbered);
        assert_eq!(u.len(), 2);
    }
}
