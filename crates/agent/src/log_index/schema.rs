//! `log.sqlite` schema and migrations (235 contract). Lane A.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

/// Current `log.sqlite` schema version stored in `meta.schema_version`.
pub const SCHEMA_VERSION: u32 = 2;
/// Current message extractor version stored in `meta.extractor_version`.
pub const EXTRACTOR_VERSION: u32 = 1;

/// Meta key for the schema version integer.
pub const META_SCHEMA_VERSION: &str = "schema_version";
/// Meta key for the extractor version integer.
pub const META_EXTRACTOR_VERSION: &str = "extractor_version";
/// Meta key for the last indexed `messages.rowid` in `sessions.sqlite`.
pub const META_CURSOR: &str = "cursor";
/// Meta key for the RFC 3339 timestamp of the last FTS optimize/rebuild.
pub const META_LAST_OPTIMIZE: &str = "last_optimize";
/// Meta key indicating whether a bulk FTS rebuild is still pending (`"1"` or `"0"`).
pub const META_FTS_PENDING: &str = "fts_pending";
/// Meta key indicating whether a trigram FTS rebuild is still pending (`"1"` or `"0"`).
pub const META_TRI_PENDING: &str = "tri_pending";
/// Meta key recording the source `sessions.sqlite` path.
pub const META_SOURCE_PATH: &str = "source_path";

const BASE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS meta(
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions(
    sid INTEGER PRIMARY KEY,
    uuid TEXT UNIQUE NOT NULL,
    title TEXT,
    kind TEXT,
    created INTEGER,
    stream_of TEXT,
    stream_label TEXT
);
CREATE TABLE IF NOT EXISTS events(
    id INTEGER PRIMARY KEY,
    sid INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    part INTEGER NOT NULL,
    at INTEGER,
    role INTEGER NOT NULL,
    kind TEXT NOT NULL,
    tool TEXT,
    call_id TEXT,
    is_error INTEGER,
    bytes INTEGER NOT NULL,
    text TEXT NOT NULL,
    UNIQUE(sid, seq, part)
);
CREATE INDEX IF NOT EXISTS events_sid_seq ON events(sid, seq);
CREATE INDEX IF NOT EXISTS events_tool ON events(tool, sid) WHERE tool IS NOT NULL;
CREATE INDEX IF NOT EXISTS events_at ON events(at);
CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(
    text,
    content='events',
    content_rowid='id',
    tokenize='porter unicode61',
    detail=full
);
CREATE TABLE IF NOT EXISTS markers(
    sid INTEGER NOT NULL,
    n INTEGER NOT NULL,
    from_seq INTEGER NOT NULL,
    to_seq INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(sid, n)
);
CREATE TABLE IF NOT EXISTS session_state(
    sid INTEGER PRIMARY KEY,
    previous_mode TEXT
);
"#;

const TRIGRAM_DDL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS events_tri USING fts5(
    text,
    content='events',
    content_rowid='id',
    tokenize='trigram',
    detail=none
);
"#;

/// Ensure `path` and its parent directory exist, with `0600` permissions on Unix.
pub fn ensure_private_file(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent dir for {}", path.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if !path.exists() {
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
                .with_context(|| format!("create private file {}", path.display()))?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", path.display()))?;
    }
    Ok(())
}

/// Best-effort `0600` on `-wal`, `-shm`, and `-journal` sidecar files when present.
pub fn chmod_sidecars(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["-wal", "-shm", "-journal"] {
            let p = sidecar_path(path, suffix);
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Return `<path><suffix>` (e.g. `log.sqlite-wal`).
pub fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Total size in bytes of `path` plus `path-wal` (0 if missing).
pub fn db_file_bytes(path: &Path) -> u64 {
    let main = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let wal = fs::metadata(sidecar_path(path, "-wal"))
        .map(|m| m.len())
        .unwrap_or(0);
    main.saturating_add(wal)
}

/// Open a read-write connection to `log.sqlite` with private `0600` permissions.
///
/// 254 P6 (O10): `journal_size_limit` caps the WAL file at 64 MiB once a checkpoint has reset it. Without it
/// the file keeps its high-water mark for good (4.1 GB seen on the owner's data), and every open that has to
/// rebuild the WAL index (`-shm`) scans all of it.
pub fn open_writer(path: &Path) -> Result<Connection> {
    ensure_private_file(path)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("open log index writer {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA page_size = 8192;\n\
         PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA temp_store = MEMORY;\n\
         PRAGMA cache_size = -64000;\n\
         PRAGMA journal_size_limit = 67108864;\n\
         PRAGMA busy_timeout = 5000;",
    )
    .context("configure log index write pragmas")?;
    chmod_sidecars(path);
    Ok(conn)
}

/// Open a fresh read-only connection to `log.sqlite` per contract:
/// `query_only=1`, `mmap_size` 2 GiB, `busy_timeout` 2 s.
pub fn open_reader(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("open log index reader {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA query_only = 1;\n\
         PRAGMA mmap_size = 2147483648;\n\
         PRAGMA busy_timeout = 2000;\n\
         PRAGMA temp_store = MEMORY;",
    )
    .context("configure log index read pragmas")?;
    Ok(conn)
}

/// Open a fresh read-only connection to `sessions.sqlite` (for follower and `log_read`).
pub fn open_sessions_reader(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("open sessions.sqlite reader {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA query_only = 1;\n\
         PRAGMA busy_timeout = 2000;\n\
         PRAGMA temp_store = MEMORY;",
    )
    .context("configure sessions.sqlite read pragmas")?;
    Ok(conn)
}

/// Initialize the schema on an open write connection and seed version/cursor metadata if missing.
pub fn init_schema(conn: &Connection, trigram: bool) -> Result<()> {
    conn.execute_batch(BASE_DDL)
        .context("initialize log index base schema")?;
    if trigram {
        create_trigram_table(conn)?;
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO meta(key, value) VALUES (?1, ?2)",
        (META_SCHEMA_VERSION, SCHEMA_VERSION.to_string()),
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO meta(key, value) VALUES (?1, ?2)",
        (META_EXTRACTOR_VERSION, EXTRACTOR_VERSION.to_string()),
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO meta(key, value) VALUES (?1, '0')",
        [META_CURSOR],
    )?;
    tx.commit()?;
    Ok(())
}

/// Create the `events_tri` FTS5 trigram table if absent.
pub fn create_trigram_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(TRIGRAM_DDL)
        .context("create events_tri FTS5 table")
}

/// Drop the `events_tri` FTS5 trigram table if present.
pub fn drop_trigram_table(conn: &Connection) -> Result<()> {
    conn.execute_batch("DROP TABLE IF EXISTS events_tri;")
        .context("drop events_tri FTS5 table")
}

/// Return true if the `events_tri` virtual table currently exists.
pub fn has_trigram_table(conn: &Connection) -> Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'events_tri' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

/// Check whether `meta.schema_version` and `meta.extractor_version` match the compiled constants.
pub fn versions_match(conn: &Connection) -> Result<bool> {
    let has_meta: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if has_meta.is_none() {
        return Ok(false);
    }
    let sv = get_meta(conn, META_SCHEMA_VERSION)?;
    let ev = get_meta(conn, META_EXTRACTOR_VERSION)?;
    Ok(sv.as_deref() == Some(SCHEMA_VERSION.to_string().as_str())
        && ev.as_deref() == Some(EXTRACTOR_VERSION.to_string().as_str()))
}

/// Read one key from the `meta` table.
pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
        .with_context(|| format!("read meta key {key}"))
}

/// Upsert one key/value pair into the `meta` table.
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )
    .with_context(|| format!("write meta key {key}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_creates_all_tables_and_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.sqlite");
        let conn = open_writer(&path).expect("open writer");
        init_schema(&conn, true).expect("init schema");

        assert!(versions_match(&conn).expect("versions match"));
        assert!(has_trigram_table(&conn).expect("has trigram"));
        assert_eq!(get_meta(&conn, META_CURSOR).unwrap().as_deref(), Some("0"));

        let page_size: i64 = conn
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .expect("page_size");
        assert_eq!(page_size, 8192);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        drop_trigram_table(&conn).expect("drop trigram");
        assert!(!has_trigram_table(&conn).expect("no trigram"));
    }
}
