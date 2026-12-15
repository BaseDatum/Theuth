//! One derived SQLite per root (60 §4). `CREATE … IF NOT EXISTS`, no
//! migrations: a schema change bumps [`SCHEMA_VERSION`] and the file is
//! removed and rebuilt (10 §3, §11). Nothing here is truth; `rm` at will.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions,
    SqliteQueryResult, SqliteSynchronous,
};
use sqlx::{Connection, FromRow, QueryBuilder};

use crate::parse::ParsedFile;

/// DB file paths opened by this process (checked by background stale-index cleanup
/// so an active root's database is never removed).
static OPEN_PATHS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

/// Whether `path` has been opened as an active codeindex store in this process.
pub(crate) fn is_open(path: &Path) -> bool {
    OPEN_PATHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(path)
}

/// Bump on any DDL change; a mismatch deletes the file (60 §4).
/// 2: `imports.id`, `refs.qualifier` (step 2). 3: receiver-call confidence
/// and stoplist change stored `refs` rows (step 3). 4: `symbols.moniker`
/// and the `symbols_tri` trigram table (CI-SEARCH). 5: `files.content_hash`
/// for racy-mtime and single-file freshness checks.
pub const SCHEMA_VERSION: &str = "5";

/// Rows per multi-row `INSERT` (≤ 12 binds each; SQLite allows 32 766).
const ROWS_PER_INSERT: usize = 500;
/// 60 §4, plus `imports.id` (the resolver updates rows by key) and
/// `refs.qualifier` (60 §20).
const DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS files (
  id           INTEGER PRIMARY KEY,
  path         TEXT NOT NULL UNIQUE,
  mtime_ns     INTEGER NOT NULL,
  size         INTEGER NOT NULL,
  content_hash TEXT NOT NULL DEFAULT '',
  language     TEXT NOT NULL,
  package      TEXT,
  lines        INTEGER NOT NULL,
  parse_errors INTEGER NOT NULL DEFAULT 0,
  is_test      INTEGER NOT NULL DEFAULT 0,
  rank         REAL NOT NULL DEFAULT 0.0
)",
    "CREATE TABLE IF NOT EXISTS symbols (
  id        INTEGER PRIMARY KEY,
  file_id   INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  name      TEXT NOT NULL,
  kind      TEXT NOT NULL,
  parent_id INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
  line_start INTEGER NOT NULL, line_end INTEGER NOT NULL,
  byte_start INTEGER NOT NULL, byte_end   INTEGER NOT NULL,
  signature TEXT NOT NULL,
  docs      TEXT,
  exported  INTEGER NOT NULL DEFAULT 0,
  rank      REAL NOT NULL DEFAULT 0.0,
  moniker   TEXT NOT NULL
)",
    "CREATE INDEX IF NOT EXISTS symbols_file ON symbols(file_id)",
    "CREATE INDEX IF NOT EXISTS symbols_name ON symbols(name)",
    "CREATE INDEX IF NOT EXISTS symbols_moniker ON symbols(moniker)",
    "CREATE INDEX IF NOT EXISTS symbols_parent_id ON symbols(parent_id)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
  name, signature, docs, path UNINDEXED, symbol_id UNINDEXED,
  tokenize = 'porter unicode61 remove_diacritics 2'
)",
    // Names only, for infix `code_find` (60 §8): FTS5's trigram tokenizer
    // answers `LIKE '%reg%istry%'` from the index (0.1 ms warm here vs 0.3 ms
    // for a hand-rolled postings table and 1 ms for a `symbols.name LIKE` scan).
    "CREATE VIRTUAL TABLE IF NOT EXISTS symbols_tri USING fts5(name, tokenize = 'trigram')",
    "CREATE TABLE IF NOT EXISTS imports (
  id         INTEGER PRIMARY KEY,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  specifier  TEXT NOT NULL,
  target_file INTEGER REFERENCES files(id) ON DELETE SET NULL,
  names      TEXT,
  line       INTEGER NOT NULL,
  provenance TEXT NOT NULL
)",
    "CREATE INDEX IF NOT EXISTS imports_file ON imports(file_id)",
    "CREATE INDEX IF NOT EXISTS imports_target ON imports(target_file)",
    "CREATE TABLE IF NOT EXISTS refs (
  id         INTEGER PRIMARY KEY,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  from_symbol INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
  name       TEXT NOT NULL,
  kind       TEXT NOT NULL,
  line       INTEGER NOT NULL,
  qualifier  TEXT,
  to_symbol  INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
  candidates INTEGER NOT NULL DEFAULT 0,
  provenance TEXT NOT NULL,
  confidence REAL NOT NULL
)",
    "CREATE INDEX IF NOT EXISTS refs_file ON refs(file_id)",
    "CREATE INDEX IF NOT EXISTS refs_from_symbol ON refs(from_symbol)",
    "CREATE INDEX IF NOT EXISTS refs_to ON refs(to_symbol)",
    "CREATE INDEX IF NOT EXISTS refs_name ON refs(name)",
    "CREATE TABLE IF NOT EXISTS cochanges (
  file_a INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  file_b INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  count  INTEGER NOT NULL,
  PRIMARY KEY (file_a, file_b)
)",
    "CREATE INDEX IF NOT EXISTS cochanges_file_b ON cochanges(file_b)",
];

/// Open (creating) the index for `root` at `path`; a schema mismatch or an
/// unusable file removes `path`, `-wal`, `-shm` and starts over.
pub async fn open(path: &Path, root: &Path) -> anyhow::Result<SqlitePool> {
    match open_db(path).await {
        Ok(pool) if schema_version(&pool).await.as_deref() == Some(SCHEMA_VERSION) => {
            if let Err(e) =
                platform::startup::ensure_incremental_auto_vacuum(&pool, path, "codeindex").await
            {
                tracing::warn!("codeindex: auto_vacuum migration failed: {e:#}; continuing");
            }
            OPEN_PATHS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(path.to_path_buf());
            return Ok(pool);
        }
        Ok(pool) => {
            if !schema_version(&pool).await.is_none_or(|v| v.is_empty()) {
                tracing::info!(path = %path.display(), "codeindex schema changed; rebuilding");
            }
            pool.close().await;
        }
        Err(e) => {
            tracing::warn!(error = format!("{e:#}"), path = %path.display(), "codeindex unusable; rebuilding");
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let pool = open_db(path)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for (k, v) in [
        ("schema_version", SCHEMA_VERSION.to_owned()),
        ("root", root.to_string_lossy().into_owned()),
        ("created_at", now.to_string()),
    ] {
        set_meta(&pool, k, &v).await?;
    }
    if let Err(e) =
        platform::startup::ensure_incremental_auto_vacuum(&pool, path, "codeindex").await
    {
        tracing::warn!("codeindex: auto_vacuum migration failed: {e:#}; continuing");
    }
    OPEN_PATHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf());
    Ok(pool)
}

async fn open_db(path: &Path) -> anyhow::Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .pragma("auto_vacuum", "INCREMENTAL")
        .pragma("temp_store", "MEMORY")
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await?;
    for sql in DDL {
        sqlx::query(*sql).execute(&pool).await?;
    }
    Ok(pool)
}

async fn schema_version(pool: &SqlitePool) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM meta WHERE key = 'schema_version'")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Upsert one `meta` row.
pub async fn set_meta(pool: &SqlitePool, key: &str, value: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(())
}

/// One `meta` value.
pub async fn meta(pool: &SqlitePool, key: &str) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT value FROM meta WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await?)
}

/// `files` as the reconcile diff reads it: path → (id, mtime_ns, size).
pub async fn known_files(pool: &SqlitePool) -> anyhow::Result<HashMap<String, (i64, i64, i64)>> {
    let rows: Vec<(i64, String, i64, i64)> =
        sqlx::query_as("SELECT id, path, mtime_ns, size FROM files")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, path, mtime, size)| (path, (id, mtime, size)))
        .collect())
}

/// Stored metadata of an indexed file for change detection.
#[derive(Clone, Debug)]
pub struct KnownFile {
    /// `files.id`.
    pub id: i64,
    /// `files.mtime_ns`.
    pub mtime_ns: i64,
    /// `files.size`.
    pub size: i64,
    /// SHA-256 hex of the indexed file bytes (`""` for unparsed `other` files).
    pub content_hash: String,
}

/// `files` metadata for change detection: path → [`KnownFile`].
pub async fn known_file_states(pool: &SqlitePool) -> anyhow::Result<HashMap<String, KnownFile>> {
    let rows: Vec<(i64, String, i64, i64, String)> =
        sqlx::query_as("SELECT id, path, mtime_ns, size, content_hash FROM files")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, path, mtime_ns, size, content_hash)| {
            (
                path,
                KnownFile {
                    id,
                    mtime_ns,
                    size,
                    content_hash,
                },
            )
        })
        .collect())
}

/// Row counts for `Stats` and the envelope.
#[derive(Clone, Copy, Debug, Default, FromRow)]
pub struct Counts {
    /// `files` rows.
    pub files: i64,
    /// `files` with `language <> 'other'`.
    pub parsed_files: i64,
    /// `symbols` rows.
    pub symbols: i64,
    /// `refs` rows.
    pub refs: i64,
    /// `refs` with a `to_symbol`.
    pub resolved: i64,
    /// `refs` with `provenance = 'ambiguous'`.
    pub ambiguous: i64,
    /// `imports` rows.
    pub imports: i64,
    /// `imports` with `provenance = 'unresolved'`.
    pub unresolved_imports: i64,
    /// `cochanges` rows.
    pub cochange_pairs: i64,
}

/// Count files, symbols, refs, imports and co-change pairs.
pub async fn counts(pool: &SqlitePool) -> anyhow::Result<Counts> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM files) AS files, (SELECT count(*) FROM files WHERE language <> 'other') AS parsed_files, \
         (SELECT count(*) FROM symbols) AS symbols, (SELECT count(*) FROM refs) AS refs, \
         (SELECT count(*) FROM refs WHERE to_symbol IS NOT NULL) AS resolved, \
         (SELECT count(*) FROM refs WHERE provenance = 'ambiguous') AS ambiguous, \
         (SELECT count(*) FROM imports) AS imports, \
         (SELECT count(*) FROM imports WHERE provenance = 'unresolved') AS unresolved_imports, \
         (SELECT count(*) FROM cochanges) AS cochange_pairs",
    )
    .fetch_one(pool)
    .await?)
}

/// A file to (re)write: its walk facts plus the parse result (`None` for `other`).
pub struct FileWrite<'a> {
    /// Root-relative, forward slashes.
    pub path: &'a str,
    /// Sync key (60 §5.4).
    pub mtime_ns: i64,
    /// Sync key.
    pub size: i64,
    /// SHA-256 hex of the parsed bytes (`""` for unparsed `other` files).
    pub content_hash: &'a str,
    /// `files.language`.
    pub language: &'a str,
    /// `files.is_test` path heuristic.
    pub is_test: bool,
    /// `files.package` (60 §6.1), from the workspace model.
    pub package: Option<String>,
    /// Parse output; `None` writes the `files` row only.
    pub parsed: Option<&'a ParsedFile<'a>>,
}

/// One reconcile write (60 §5.4): delete the rows of removed and changed
/// files (cascades; FTS by rowid), insert the new ones. One transaction.
/// Returns the affected set: paths of the files whose `imports.target_file`
/// or `refs.to_symbol` pointed into a removed file (read before the cascade
/// nulls them), for the resolver to redo.
pub async fn apply(
    pool: &SqlitePool,
    removed: &[i64],
    writes: &[FileWrite<'_>],
) -> anyhow::Result<Vec<String>> {
    let mut tx = pool.begin().await?;
    let mut affected: Vec<String> = Vec::new();
    for batch in removed.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT DISTINCT f.path FROM files f WHERE f.id IN (SELECT file_id FROM imports WHERE target_file IN (",
        );
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(") UNION SELECT r.file_id FROM refs r JOIN symbols s ON s.id = r.to_symbol WHERE s.file_id IN (");
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push("))");
        let rows: Vec<(String,)> = q.build_query_as().fetch_all(&mut *tx).await?;
        affected.extend(rows.into_iter().map(|(p,)| p));
    }
    for id in removed {
        for sql in [
            "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE file_id = ?)",
            "DELETE FROM symbols_tri WHERE rowid IN (SELECT id FROM symbols WHERE file_id = ?)",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        }
        sqlx::query("DELETE FROM files WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    for w in writes {
        let (lines, parse_errors) = w.parsed.map_or((0, false), |p| (p.lines, p.has_errors));
        let file_id = sqlx::query(
            "INSERT INTO files (path, mtime_ns, size, content_hash, language, package, lines, parse_errors, is_test) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(w.path)
        .bind(w.mtime_ns)
        .bind(w.size)
        .bind(w.content_hash)
        .bind(w.language)
        .bind(&w.package)
        .bind(lines)
        .bind(parse_errors)
        .bind(w.is_test)
        .execute(&mut *tx)
        .await
        .map(|r: SqliteQueryResult| r.last_insert_rowid())?;
        let Some(p) = w.parsed else { continue };
        for batch in p.imports.chunks(ROWS_PER_INSERT) {
            let mut q = QueryBuilder::new(
                "INSERT INTO imports (file_id, specifier, names, line, provenance) ",
            );
            q.push_values(batch, |mut b, i| {
                b.push_bind(file_id)
                    .push_bind(&i.specifier)
                    .push_bind(i.names.as_ref().and_then(|n| serde_json::to_string(n).ok()))
                    .push_bind(i.line)
                    .push_bind("unresolved");
            });
            q.build().execute(&mut *tx).await?;
        }
        if p.symbols.is_empty() && p.refs.is_empty() {
            continue;
        }
        // Symbol ids are assigned explicitly as `max(id) + 1 ..`: this
        // transaction is the only writer, and parents precede children
        // (parse sorts by range), so `parent_id` and `from_symbol` are known
        // before the insert and rows go in batches instead of one by one.
        let first: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) + 1 FROM symbols")
            .fetch_one(&mut *tx)
            .await?;
        let monikers = crate::parse::monikers(w.language, w.path, &p.symbols);
        let mut inserted = 0usize;
        for (bi, batch) in p.symbols.chunks(ROWS_PER_INSERT).enumerate() {
            let base = bi * ROWS_PER_INSERT;
            let mut q = QueryBuilder::new(
                "INSERT INTO symbols (id, file_id, name, kind, parent_id, line_start, line_end, byte_start, byte_end, signature, docs, exported, moniker) ",
            );
            q.push_values(batch.iter().enumerate(), |mut b, (i, s)| {
                b.push_bind(first + (base + i) as i64)
                    .push_bind(file_id)
                    .push_bind(&s.name)
                    .push_bind(s.kind)
                    .push_bind(s.parent.map(|pi| first + pi as i64))
                    .push_bind(s.line_start)
                    .push_bind(s.line_end)
                    .push_bind(s.byte_start)
                    .push_bind(s.byte_end)
                    .push_bind(&s.signature)
                    .push_bind(&s.docs)
                    .push_bind(s.exported)
                    .push_bind(&monikers[base + i]);
            });
            inserted += q.build().execute(&mut *tx).await?.rows_affected() as usize;
            let mut q = QueryBuilder::new(
                "INSERT INTO symbols_fts (rowid, name, signature, docs, path, symbol_id) ",
            );
            q.push_values(batch.iter().enumerate(), |mut b, (i, s)| {
                let id = first + (base + i) as i64;
                b.push_bind(id)
                    .push_bind(&s.name)
                    .push_bind(&s.signature)
                    .push_bind(&s.docs)
                    .push_bind(w.path)
                    .push_bind(id);
            });
            q.build().execute(&mut *tx).await?;
            let mut q = QueryBuilder::new("INSERT INTO symbols_tri (rowid, name) ");
            q.push_values(batch.iter().enumerate(), |mut b, (i, s)| {
                b.push_bind(first + (base + i) as i64).push_bind(&s.name);
            });
            q.build().execute(&mut *tx).await?;
        }
        if inserted != p.symbols.len() {
            anyhow::bail!("symbol id assignment drifted for {}", w.path);
        }
        for batch in p.refs.chunks(ROWS_PER_INSERT) {
            let mut q = QueryBuilder::new(
                "INSERT INTO refs (file_id, from_symbol, name, kind, line, qualifier, provenance, confidence) ",
            );
            q.push_values(batch, |mut b, r| {
                b.push_bind(file_id)
                    .push_bind(r.from.map(|i| first + i as i64))
                    .push_bind(&r.name)
                    .push_bind(r.kind)
                    .push_bind(r.line)
                    .push_bind(&r.qualifier)
                    .push_bind("none")
                    .push_bind(0.0f64);
            });
            q.build().execute(&mut *tx).await?;
        }
    }
    sqlx::query(
        "INSERT INTO meta (key, value) VALUES ('last_reconcile_at', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .to_string(),
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    affected.sort_unstable();
    affected.dedup();
    Ok(affected)
}

/// A `code_find` hit (60 §8).
#[derive(Clone, Debug, FromRow, serde::Serialize)]
pub struct FindRow {
    /// `symbols.id`.
    pub symbol_id: i64,
    /// Symbol name.
    pub name: String,
    /// Tags syntax type.
    pub kind: String,
    /// Root-relative path.
    pub path: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// The definition line, trimmed.
    pub signature: String,
    /// `pub` / `export` / Uppercase / not `_` (60 §4).
    pub exported: bool,
    /// PageRank (0.0 until step 3).
    pub rank: f64,
    /// Stable identity (60 §8): `<language>:<path>#<Qualified.Name>(<kind>)`.
    pub moniker: String,
    /// How the query hit: `exact` | `prefix` | `infix` (name, case-insensitive) | `text` (signature/docs words).
    #[sqlx(rename = "match")]
    #[serde(rename = "match")]
    pub matched: String,
}

/// `code_find` (60 §8). `exact`: `symbols.name = name` only. Otherwise the
/// union of exact name, case-insensitive infix over names through the
/// trigram table (`tool registry` → `%tool%registry%` → `ToolRegistry`) and
/// FTS5 word-prefix over name/signature/docs; each row says which tier hit,
/// and rows come tier first, then rank, then path and line.
pub async fn find(
    pool: &SqlitePool,
    name: &str,
    kind: Option<&str>,
    exact: bool,
    limit: i64,
) -> anyhow::Result<Vec<FindRow>> {
    const EXACT: &str = "SELECT s.id AS symbol_id, s.name, s.kind, f.path, s.line_start, s.line_end, s.signature, s.exported, s.rank, s.moniker, 'exact' AS match \
         FROM symbols s JOIN files f ON f.id = s.file_id \
         WHERE s.name = ?1 AND (?5 IS NULL OR s.kind = ?5) \
         ORDER BY s.rank DESC, f.path, s.line_start LIMIT ?6";
    // The trigram hits are used twice (tier and filter): a materialized CTE
    // computes them once (0.26 ms vs 0.47 ms warm on 20k symbols).
    const TIERED: &str = "WITH tri AS MATERIALIZED (SELECT rowid AS id FROM symbols_tri WHERE name LIKE ?3) \
         SELECT s.id AS symbol_id, s.name, s.kind, f.path, s.line_start, s.line_end, s.signature, s.exported, s.rank, s.moniker, \
         CASE WHEN s.name = ?1 THEN 'exact' WHEN s.name LIKE ?2 THEN 'prefix' WHEN s.id IN tri THEN 'infix' ELSE 'text' END AS match \
         FROM symbols s JOIN files f ON f.id = s.file_id \
         WHERE (s.name = ?1 OR s.id IN tri OR s.id IN (SELECT rowid FROM symbols_fts WHERE symbols_fts MATCH ?4)) \
           AND (?5 IS NULL OR s.kind = ?5) \
         ORDER BY CASE match WHEN 'exact' THEN 0 WHEN 'prefix' THEN 1 WHEN 'infix' THEN 2 ELSE 3 END, \
                  s.rank DESC, f.path, s.line_start LIMIT ?6";
    let infix = like_pattern(name);
    let rows = sqlx::query_as::<_, FindRow>(if exact { EXACT } else { TIERED })
        .bind(name)
        .bind(&infix[1..])
        .bind(&infix)
        .bind(fts_prefix(name))
        .bind(kind)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// `%tok%tok2%`: every whitespace-separated token as an infix, `%` stripped
/// from user text (`_` stays: a one-char wildcard over-matches `open_db` by
/// `openXdb` at worst). `[1..]` is the prefix form `tok%tok2%`.
fn like_pattern(name: &str) -> String {
    let mut q = String::with_capacity(name.len() + 4);
    q.push('%');
    for tok in name.split_whitespace() {
        let tok = tok.replace('%', "");
        if tok.is_empty() {
            continue;
        }
        q.push_str(&tok);
        q.push('%');
    }
    q
}

/// `"tok"* "tok2"*`: every whitespace-separated token as a quoted prefix,
/// so user text can never be FTS syntax.
fn fts_prefix(name: &str) -> String {
    let mut q = String::with_capacity(name.len() + 8);
    for tok in name.split_whitespace() {
        let tok = tok.replace('"', "");
        if tok.is_empty() {
            continue;
        }
        if !q.is_empty() {
            q.push(' ');
        }
        q.push('"');
        q.push_str(&tok);
        q.push_str("\"*");
    }
    if q.is_empty() {
        q.push_str("\"\"");
    }
    q
}

/// `files` row as `code_outline` shows it.
#[derive(Clone, Debug, FromRow)]
pub struct FileInfo {
    /// `files.id`.
    pub id: i64,
    /// Root-relative path.
    pub path: String,
    /// `files.mtime_ns`.
    pub mtime_ns: i64,
    /// `files.size`.
    pub size: i64,
    /// SHA-256 hex of the indexed file bytes (`""` for unparsed `other` files).
    pub content_hash: String,
    /// `files.language`.
    pub language: String,
    /// Line count.
    pub lines: i64,
    /// tree-sitter `has_errors`.
    pub parse_errors: bool,
}

/// The `files` row for `path`, if indexed.
pub async fn file(pool: &SqlitePool, path: &str) -> anyhow::Result<Option<FileInfo>> {
    Ok(sqlx::query_as(
        "SELECT id, path, mtime_ns, size, content_hash, language, lines, parse_errors FROM files WHERE path = ?",
    )
    .bind(path)
    .fetch_optional(pool)
    .await?)
}

/// One symbol of a file, for the outline tree.
#[derive(Clone, Debug, FromRow)]
pub struct OutlineRow {
    /// `symbols.id`.
    pub id: i64,
    /// `symbols.parent_id`.
    pub parent_id: Option<i64>,
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// Definition line.
    pub signature: String,
    /// Exported heuristic.
    pub exported: bool,
    /// Stable identity (60 §8).
    pub moniker: String,
}

/// A file's symbols in source order.
pub async fn outline(pool: &SqlitePool, file_id: i64) -> anyhow::Result<Vec<OutlineRow>> {
    Ok(sqlx::query_as(
        "SELECT id, parent_id, name, kind, line_start, line_end, signature, exported, moniker FROM symbols WHERE file_id = ? ORDER BY byte_start, byte_end DESC",
    )
    .bind(file_id)
    .fetch_all(pool)
    .await?)
}

/// One `imports` row as `code_outline` shows it (60 §8).
#[derive(Clone, Debug, FromRow, serde::Serialize)]
pub struct OutlineImport {
    /// As written.
    pub specifier: String,
    /// Target path, `None` when external/unresolved.
    pub target: Option<String>,
    /// JSON array of names, or `None` for a glob.
    pub names: Option<String>,
    /// 1-based.
    pub line: i64,
    /// 60 §4.
    pub provenance: String,
}

/// A file's imports in source order.
pub async fn file_imports(pool: &SqlitePool, file_id: i64) -> anyhow::Result<Vec<OutlineImport>> {
    Ok(sqlx::query_as(
        "SELECT i.specifier, t.path AS target, i.names, i.line, i.provenance FROM imports i \
         LEFT JOIN files t ON t.id = i.target_file WHERE i.file_id = ? ORDER BY i.line, i.id",
    )
    .bind(file_id)
    .fetch_all(pool)
    .await?)
}

// --- resolution (60 §6) ---------------------------------------------------

/// `files` as the resolver reads it.
#[derive(Clone, Debug, FromRow)]
pub struct FileRef {
    /// `files.id`.
    pub id: i64,
    /// Root-relative.
    pub path: String,
    /// `files.language`.
    pub language: String,
    /// `files.package`.
    pub package: Option<String>,
    /// `files.is_test`.
    pub is_test: bool,
}

/// Every `files` row.
pub async fn all_files(pool: &SqlitePool) -> anyhow::Result<Vec<FileRef>> {
    Ok(
        sqlx::query_as("SELECT id, path, language, package, is_test FROM files")
            .fetch_all(pool)
            .await?,
    )
}

/// An `imports` row as the resolver reads and rewrites it.
#[derive(Clone, Debug, FromRow)]
pub struct ImportRow {
    /// `imports.id`.
    pub id: i64,
    /// Importing file.
    pub file_id: i64,
    /// As written.
    pub specifier: String,
    /// JSON array or `None` (glob).
    pub names: Option<String>,
    /// Resolved target.
    pub target_file: Option<i64>,
    /// 60 §4.
    pub provenance: String,
}

/// Every `imports` row (the module tree and re-exports need all of them).
pub async fn all_imports(pool: &SqlitePool) -> anyhow::Result<Vec<ImportRow>> {
    Ok(
        sqlx::query_as(
            "SELECT id, file_id, specifier, names, target_file, provenance FROM imports",
        )
        .fetch_all(pool)
        .await?,
    )
}

/// A `symbols` row as a resolution candidate.
#[derive(Clone, Debug, FromRow)]
pub struct SymRow {
    /// `symbols.id`.
    pub id: i64,
    /// Defining file.
    pub file_id: i64,
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// Enclosing definition (for Rust methods: the `impl`'s type, 60 §20).
    pub parent_id: Option<i64>,
}

/// Every `symbols` row.
// ponytail: loads the whole table each reconcile (13k rows here, ~10 ms);
// narrow to the names the changed refs use if a root has millions.
pub async fn all_symbols(pool: &SqlitePool) -> anyhow::Result<Vec<SymRow>> {
    Ok(sqlx::query_as(
        "SELECT id, file_id, name, kind, line_start, line_end, parent_id FROM symbols",
    )
    .fetch_all(pool)
    .await?)
}

/// A `refs` row to resolve.
#[derive(Clone, Debug, FromRow)]
pub struct RefRow {
    /// `refs.id`.
    pub id: i64,
    /// Referencing file.
    pub file_id: i64,
    /// Referenced name.
    pub name: String,
    /// `call` | `type` | `class` | `implementation`.
    pub kind: String,
    /// 1-based.
    pub line: i64,
    /// `a::b` / `obj` before the name, when plain.
    pub qualifier: Option<String>,
}

/// The refs of `file_ids`.
pub async fn refs_of(pool: &SqlitePool, file_ids: &[i64]) -> anyhow::Result<Vec<RefRow>> {
    let mut out = Vec::new();
    for batch in file_ids.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT id, file_id, name, kind, line, qualifier FROM refs WHERE file_id IN (",
        );
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(")");
        out.extend(q.build_query_as::<RefRow>().fetch_all(pool).await?);
    }
    Ok(out)
}

/// Resolution result for one `imports` row.
pub struct ImportUpdate {
    /// `imports.id`.
    pub id: i64,
    /// Target, `None` for external/unresolved.
    pub target_file: Option<i64>,
    /// 60 §4.
    pub provenance: String,
}

/// Write import targets: rows into a temp table in batches, one `UPDATE …
/// FROM` (one statement per row cost seconds in step 1).
pub async fn update_imports(pool: &SqlitePool, updates: &[ImportUpdate]) -> anyhow::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    sqlx::query("CREATE TEMP TABLE IF NOT EXISTS imp_res (id INTEGER PRIMARY KEY, target_file INTEGER, provenance TEXT NOT NULL)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM imp_res").execute(&mut *tx).await?;
    for batch in updates.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new("INSERT INTO imp_res (id, target_file, provenance) ");
        q.push_values(batch, |mut b, u| {
            b.push_bind(u.id)
                .push_bind(u.target_file)
                .push_bind(&u.provenance);
        });
        q.build().execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE imports SET target_file = r.target_file, provenance = r.provenance FROM imp_res r WHERE imports.id = r.id")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM imp_res").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Resolution result for one `refs` row (60 §6.2).
pub struct RefUpdate {
    /// `refs.id`.
    pub id: i64,
    /// Picked definition.
    pub to_symbol: Option<i64>,
    /// Definitions with that name and a compatible kind, root-wide.
    pub candidates: i64,
    /// `same_file|import|package|unique|ambiguous|none`.
    pub provenance: &'static str,
    /// 1.0 / 0.8 / 0.6 / 0.0; receiver calls 0.4 / 0.3 (60 §21).
    pub confidence: f64,
}

/// Write ref resolutions, the same way as [`update_imports`].
pub async fn update_refs(pool: &SqlitePool, updates: &[RefUpdate]) -> anyhow::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    sqlx::query(
        "CREATE TEMP TABLE IF NOT EXISTS ref_res (id INTEGER PRIMARY KEY, to_symbol INTEGER, candidates INTEGER NOT NULL, provenance TEXT NOT NULL, confidence REAL NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM ref_res").execute(&mut *tx).await?;
    for batch in updates.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "INSERT INTO ref_res (id, to_symbol, candidates, provenance, confidence) ",
        );
        q.push_values(batch, |mut b, u| {
            b.push_bind(u.id)
                .push_bind(u.to_symbol)
                .push_bind(u.candidates)
                .push_bind(u.provenance)
                .push_bind(u.confidence);
        });
        q.build().execute(&mut *tx).await?;
    }
    sqlx::query(
        "UPDATE refs SET to_symbol = r.to_symbol, candidates = r.candidates, provenance = r.provenance, confidence = r.confidence \
         FROM ref_res r WHERE refs.id = r.id",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM ref_res").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

// --- code_refs (60 §8) ----------------------------------------------------

/// A definition as `code_refs` names it.
#[derive(Clone, Debug, FromRow, serde::Serialize)]
pub struct Definition {
    /// `symbols.id`.
    pub symbol_id: i64,
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: String,
    /// Root-relative path.
    pub path: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// Definition line.
    pub signature: String,
    /// Stable identity (60 §8).
    pub moniker: String,
}

/// Shared `SELECT` tail for [`Definition`] (a macro so `concat!` keeps the
/// SQL a literal for sqlx's injection check).
macro_rules! def_cols {
    () => {
        "s.id AS symbol_id, s.name, s.kind, f.path, s.line_start, s.line_end, s.signature, s.moniker \
         FROM symbols s JOIN files f ON f.id = s.file_id"
    };
}

/// Definitions by exact name, by path then line.
pub async fn definitions_named(pool: &SqlitePool, name: &str) -> anyhow::Result<Vec<Definition>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        def_cols!(),
        " WHERE s.name = ? ORDER BY f.path, s.line_start"
    ))
    .bind(name)
    .fetch_all(pool)
    .await?)
}

/// The definition with `symbols.id = id`.
pub async fn definition_by_id(pool: &SqlitePool, id: i64) -> anyhow::Result<Option<Definition>> {
    Ok(
        sqlx::query_as(concat!("SELECT ", def_cols!(), " WHERE s.id = ?"))
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

/// The definition with `symbols.moniker = moniker`.
pub async fn definition_by_moniker(
    pool: &SqlitePool,
    moniker: &str,
) -> anyhow::Result<Option<Definition>> {
    Ok(
        sqlx::query_as(concat!("SELECT ", def_cols!(), " WHERE s.moniker = ?"))
            .bind(moniker)
            .fetch_optional(pool)
            .await?,
    )
}

/// The innermost definition of `path` whose lines contain `line`.
pub async fn definition_at(
    pool: &SqlitePool,
    path: &str,
    line: i64,
) -> anyhow::Result<Option<Definition>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        def_cols!(),
        " WHERE f.path = ?1 AND s.line_start <= ?2 AND ?2 <= s.line_end ORDER BY (s.line_end - s.line_start) LIMIT 1"
    ))
    .bind(path)
    .bind(line)
    .fetch_optional(pool)
    .await?)
}

/// One reference as `code_refs` lists it.
#[derive(Clone, Debug, FromRow, serde::Serialize)]
pub struct RefHit {
    /// File of the reference.
    pub path: String,
    /// 1-based.
    pub line: i64,
    /// Referenced name.
    pub name: String,
    /// Enclosing definition of the reference, `None` at module scope.
    pub from_symbol: Option<String>,
    /// `call` | `type` | `class` | `implementation`.
    pub kind: String,
    /// 60 §6.2.
    pub provenance: String,
    /// 60 §6.2.
    pub confidence: f64,
    /// `direction=out`: `path:line` of the definition this reference resolved to.
    pub target: Option<String>,
}

/// Shared `SELECT` tail for [`RefHit`].
macro_rules! ref_cols {
    () => {
        "f.path, r.line, r.name, fs.name AS from_symbol, r.kind, r.provenance, r.confidence, \
         CASE WHEN t.id IS NULL THEN NULL ELSE tf.path || ':' || t.line_start END AS target \
         FROM refs r JOIN files f ON f.id = r.file_id LEFT JOIN symbols fs ON fs.id = r.from_symbol \
         LEFT JOIN symbols t ON t.id = r.to_symbol LEFT JOIN files tf ON tf.id = t.file_id"
    };
}

/// References resolved to `symbol_id` (`direction=in`), by path and line.
pub async fn refs_to(
    pool: &SqlitePool,
    symbol_id: i64,
    kind: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<RefHit>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        ref_cols!(),
        " WHERE r.to_symbol = ?1 AND (?2 IS NULL OR r.kind = ?2) ORDER BY f.path, r.line LIMIT ?3"
    ))
    .bind(symbol_id)
    .bind(kind)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// References made from inside `symbol_id` (`direction=out`), in source order.
pub async fn refs_from(
    pool: &SqlitePool,
    symbol_id: i64,
    kind: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<RefHit>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        ref_cols!(),
        " WHERE r.from_symbol = ?1 AND (?2 IS NULL OR r.kind = ?2) ORDER BY r.line LIMIT ?3"
    ))
    .bind(symbol_id)
    .bind(kind)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// Refs named `name` that stayed ambiguous (60 §6.2 rule 5): the honest
/// residue `code_refs` reports beside the resolved list.
pub async fn ambiguous_named(
    pool: &SqlitePool,
    name: &str,
    kind: Option<&str>,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM refs WHERE name = ?1 AND provenance = 'ambiguous' AND (?2 IS NULL OR kind = ?2)",
    )
    .bind(name)
    .bind(kind)
    .fetch_one(pool)
    .await?)
}

// --- rank (60 §7) ---------------------------------------------------------

/// How many `INSERT` statements and SQLite commits [`update_ranks`] executed.
/// One `INSERT` covers up to [`ROWS_PER_INSERT`] rows; a per-row write would
/// report one insert per row, and dropping the wrapping transaction reports
/// one commit per autocommit statement instead of `1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RankInserts {
    /// `INSERT` statements that wrote `files.rank`.
    pub files: usize,
    /// `INSERT` statements that wrote `symbols.rank`.
    pub symbols: usize,
    /// SQLite transaction commits observed on the connection during the write.
    pub commits: usize,
}

/// Rows per `INSERT` in [`update_ranks`]. The repo test asserts the write
/// used this batch size rather than one statement (and one fsync) per row.
pub fn rank_rows_per_insert() -> usize {
    ROWS_PER_INSERT
}

/// Store the unpersonalised ranks: `files.rank` for every graph node,
/// `symbols.rank` reset to 0 then set for the ranked definitions. Two
/// temp-table `UPDATE … FROM`s in one transaction (one commit, not one
/// per row).
pub async fn update_ranks(
    pool: &SqlitePool,
    files: &[(i64, f64)],
    symbols: &[(i64, f64)],
) -> anyhow::Result<RankInserts> {
    let mut conn = pool.acquire().await?;
    let commits = Arc::new(AtomicUsize::new(0));
    {
        let counter = Arc::clone(&commits);
        conn.lock_handle().await?.set_commit_hook(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            true
        });
    }
    let res = update_ranks_on(&mut conn, files, symbols).await;
    if let Ok(mut handle) = conn.lock_handle().await {
        handle.remove_commit_hook();
    }
    let (file_inserts, symbol_inserts) = res?;
    Ok(RankInserts {
        files: file_inserts,
        symbols: symbol_inserts,
        commits: commits.load(Ordering::Relaxed),
    })
}

async fn update_ranks_on(
    conn: &mut SqliteConnection,
    files: &[(i64, f64)],
    symbols: &[(i64, f64)],
) -> anyhow::Result<(usize, usize)> {
    let mut tx = conn.begin().await?;
    sqlx::query(
        "CREATE TEMP TABLE IF NOT EXISTS rank_res (id INTEGER PRIMARY KEY, rank REAL NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    let (mut file_inserts, mut symbol_inserts) = (0usize, 0usize);
    for (table, rows) in [("files", files), ("symbols", symbols)] {
        sqlx::query("DELETE FROM rank_res")
            .execute(&mut *tx)
            .await?;
        for batch in rows.chunks(ROWS_PER_INSERT) {
            let mut q = QueryBuilder::new("INSERT INTO rank_res (id, rank) ");
            q.push_values(batch, |mut b, (id, rank)| {
                b.push_bind(id).push_bind(rank);
            });
            q.build().execute(&mut *tx).await?;
            if table == "symbols" {
                symbol_inserts += 1;
            } else {
                file_inserts += 1;
            }
        }
        if table == "symbols" {
            sqlx::query("UPDATE symbols SET rank = 0.0 WHERE rank <> 0.0")
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE symbols SET rank = r.rank FROM rank_res r WHERE symbols.id = r.id")
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("UPDATE files SET rank = r.rank FROM rank_res r WHERE files.id = r.id")
                .execute(&mut *tx)
                .await?;
        }
    }
    sqlx::query("DELETE FROM rank_res")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((file_inserts, symbol_inserts))
}

/// The stored map: every ranked definition, best first (`code_map` without
/// `focus` is a lookup, 60 §7).
pub async fn ranked_tags(pool: &SqlitePool) -> anyhow::Result<Vec<crate::rank::Tag>> {
    #[derive(FromRow)]
    struct Row {
        path: String,
        line: i64,
        kind: String,
        name: String,
        signature: String,
        moniker: String,
        rank: f64,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT f.path, s.line_start AS line, s.kind, s.name, s.signature, s.moniker, s.rank FROM symbols s JOIN files f ON f.id = s.file_id \
         WHERE s.rank > 0 ORDER BY s.rank DESC, f.path, s.line_start",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| crate::rank::Tag {
            path: r.path,
            line: r.line,
            kind: r.kind,
            name: r.name,
            signature: r.signature,
            moniker: r.moniker,
            rank: r.rank,
        })
        .collect())
}

/// Refs inside a line span of a file that resolved to something
/// (`code_symbol` callees), in source order.
pub async fn refs_in_span(
    pool: &SqlitePool,
    path: &str,
    line_start: i64,
    line_end: i64,
) -> anyhow::Result<Vec<RefHit>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        ref_cols!(),
        " WHERE f.path = ?1 AND r.line BETWEEN ?2 AND ?3 AND r.to_symbol IS NOT NULL ORDER BY r.line LIMIT ?4"
    ))
    .bind(path)
    .bind(line_start)
    .bind(line_end)
    .bind(ROWS_PER_INSERT as i64 * 2)
    .fetch_all(pool)
    .await?)
}

// --- git: co-change and code_impact (60 §8, §0.11) ------------------------

/// Replace `cochanges` wholesale (`file_a < file_b`) and record the walked
/// HEAD in `meta.cochange_head` and `meta.git_head`, one transaction.
pub async fn replace_cochanges(
    pool: &SqlitePool,
    rows: &[(i64, i64, i64)],
    head: &str,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM cochanges")
        .execute(&mut *tx)
        .await?;
    for batch in rows.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new("INSERT INTO cochanges (file_a, file_b, count) ");
        q.push_values(batch, |mut b, (a, c, n)| {
            b.push_bind(a).push_bind(c).push_bind(n);
        });
        q.build().execute(&mut *tx).await?;
    }
    for key in ["cochange_head", "git_head"] {
        sqlx::query("INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(head)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Files that changed together with `file_id` most often: `(path, count)`.
pub async fn cochange_partners(
    pool: &SqlitePool,
    file_id: i64,
    limit: i64,
) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT f.path, c.count FROM cochanges c JOIN files f ON f.id = CASE WHEN c.file_a = ?1 THEN c.file_b ELSE c.file_a END \
         WHERE c.file_a = ?1 OR c.file_b = ?1 ORDER BY c.count DESC, f.path LIMIT ?2",
    )
    .bind(file_id)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// Files referencing any of `symbol_ids` with `confidence ≥ 0.5` (the rank
/// graph's cut): distinct `(file_id, name, target file_id)`.
pub async fn referencers(
    pool: &SqlitePool,
    symbol_ids: &[i64],
) -> anyhow::Result<Vec<(i64, String, i64)>> {
    let mut out = Vec::new();
    for batch in symbol_ids.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT DISTINCT r.file_id, r.name, s.file_id FROM refs r JOIN symbols s ON s.id = r.to_symbol WHERE r.confidence >= 0.5 AND r.to_symbol IN (",
        );
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(")");
        out.extend(
            q.build_query_as::<(i64, String, i64)>()
                .fetch_all(pool)
                .await?,
        );
    }
    Ok(out)
}

/// References into the changed symbols that `code_impact` does not count:
/// resolved below the 0.5 cut, or same-name and `ambiguous`.
pub async fn impact_skipped(
    pool: &SqlitePool,
    symbol_ids: &[i64],
    names: &[&str],
) -> anyhow::Result<i64> {
    let mut n = 0i64;
    for batch in symbol_ids.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT count(*) FROM refs WHERE confidence < 0.5 AND to_symbol IN (",
        );
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(")");
        n += q.build_query_scalar::<i64>().fetch_one(pool).await?;
    }
    for batch in names.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT count(*) FROM refs WHERE provenance = 'ambiguous' AND name IN (",
        );
        let mut sep = q.separated(", ");
        for name in batch {
            sep.push_bind(*name);
        }
        q.push(")");
        n += q.build_query_scalar::<i64>().fetch_one(pool).await?;
    }
    Ok(n)
}

/// Every resolved `imports` edge `(file_id, target_file)` that is a use, not
/// a `mod x;` declaration (60 §21).
pub async fn import_edges(pool: &SqlitePool) -> anyhow::Result<Vec<(i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT file_id, target_file FROM imports WHERE target_file IS NOT NULL AND target_file <> file_id \
         AND specifier NOT LIKE 'mod:%'",
    )
    .fetch_all(pool)
    .await?)
}

// --- code_map render facts and cache (60 §7, CI-RENDER) -------------------

/// Badge data for the map render: per file the distinct files that import
/// or reference it (`imports.target_file` ∪ `refs.to_symbol` at
/// `confidence ≥ 0.5`, `mod:` rows excluded like the rank graph), the files
/// with `mtime_ns ≥ since_ns`, per definition its cross-file resolved
/// references, and every parsed file's path (directory coverage).
pub async fn map_facts(pool: &SqlitePool, since_ns: i64) -> anyhow::Result<crate::rank::MapFacts> {
    let importers: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.path, count(*) FROM (\
           SELECT target_file AS dst, file_id AS src FROM imports \
             WHERE target_file IS NOT NULL AND target_file <> file_id AND specifier NOT LIKE 'mod:%' \
           UNION \
           SELECT s.file_id, r.file_id FROM refs r JOIN symbols s ON s.id = r.to_symbol \
             WHERE r.confidence >= 0.5 AND r.file_id <> s.file_id\
         ) e JOIN files f ON f.id = e.dst GROUP BY e.dst",
    )
    .fetch_all(pool)
    .await?;
    let recent: Vec<String> = sqlx::query_scalar("SELECT path FROM files WHERE mtime_ns >= ?")
        .bind(since_ns)
        .fetch_all(pool)
        .await?;
    let callers: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT f.path, s.line_start, count(*) FROM refs r JOIN symbols s ON s.id = r.to_symbol JOIN files f ON f.id = s.file_id \
         WHERE r.confidence >= 0.5 AND r.file_id <> s.file_id GROUP BY s.id",
    )
    .fetch_all(pool)
    .await?;
    let files: Vec<String> =
        sqlx::query_scalar("SELECT path FROM files WHERE language <> 'other' ORDER BY path")
            .fetch_all(pool)
            .await?;
    let mut out = crate::rank::MapFacts {
        importers: importers.into_iter().collect(),
        recent: recent.into_iter().collect(),
        callers: HashMap::new(),
        files,
    };
    for (path, line, n) in callers {
        // Two definitions on one line (rare) share the badge.
        *out.callers.entry((path, line)).or_default() += n;
    }
    Ok(out)
}

/// `(files rows, max mtime_ns)`: the index state a rendered map depends on.
pub async fn map_state(pool: &SqlitePool) -> anyhow::Result<(i64, i64)> {
    Ok(
        sqlx::query_as("SELECT count(*), coalesce(max(mtime_ns), 0) FROM files")
            .fetch_one(pool)
            .await?,
    )
}

// --- codemap skeleton aggregates (147 §5.8 item 4) ---------------------------

/// One parsed file as the skeleton aggregates it by path prefix: rank
/// share, lines, tests, recency and the `(mtime_ns, size)` sync key that
/// feeds the facts hash (§5.4).
#[derive(Clone, Debug, FromRow)]
pub struct FileFact {
    /// Root-relative.
    pub path: String,
    /// `files.language`.
    pub language: String,
    /// Line count.
    pub lines: i64,
    /// Stored unpersonalised rank.
    pub rank: f64,
    /// `files.is_test`.
    pub is_test: bool,
    /// Sync key.
    pub mtime_ns: i64,
    /// Sync key.
    pub size: i64,
    /// Definitions in the file.
    pub symbols: i64,
}

/// Every parsed file with its facts, by path. One query; the skeleton
/// groups by any prefix in memory (a `GROUP BY` per depth would need one
/// query per unit level).
pub async fn file_facts(pool: &SqlitePool) -> anyhow::Result<Vec<FileFact>> {
    Ok(sqlx::query_as(
        "SELECT f.path, f.language, f.lines, f.rank, f.is_test, f.mtime_ns, f.size, \
         (SELECT count(*) FROM symbols s WHERE s.file_id = f.id) AS symbols \
         FROM files f WHERE f.language <> 'other' ORDER BY f.path",
    )
    .fetch_all(pool)
    .await?)
}

/// One file→file edge of the skeleton: resolved `imports` (not `mod:`) or
/// cross-file `refs` at `confidence ≥ min`, grouped per file pair with the
/// row count, one sample line and the mean confidence (§5.2).
#[derive(Clone, Debug, FromRow)]
pub struct FileEdge {
    /// Root-relative referencing file.
    pub from: String,
    /// Root-relative target file.
    pub to: String,
    /// `imports` | `refs`.
    pub kind: String,
    /// Rows grouped under this pair.
    pub count: i64,
    /// The first line of the pair in `from` (`path#L` sample).
    pub line: i64,
    /// Mean `refs.confidence`; 1.0 for imports.
    pub confidence: f64,
}

/// Every file→file import and ref edge (§5.2); `mod:` rows and same-file
/// refs excluded like the rank graph. Two `GROUP BY`s over the pair.
pub async fn file_edges(pool: &SqlitePool, min_confidence: f64) -> anyhow::Result<Vec<FileEdge>> {
    let mut out: Vec<FileEdge> = sqlx::query_as(
        "SELECT a.path AS \"from\", b.path AS \"to\", 'imports' AS kind, count(*) AS count, min(i.line) AS line, 1.0 AS confidence \
         FROM imports i JOIN files a ON a.id = i.file_id JOIN files b ON b.id = i.target_file \
         WHERE i.target_file IS NOT NULL AND i.target_file <> i.file_id AND i.specifier NOT LIKE 'mod:%' \
         GROUP BY i.file_id, i.target_file",
    )
    .fetch_all(pool)
    .await?;
    let refs: Vec<FileEdge> = sqlx::query_as(
        "SELECT a.path AS \"from\", b.path AS \"to\", 'refs' AS kind, count(*) AS count, min(r.line) AS line, avg(r.confidence) AS confidence \
         FROM refs r JOIN symbols s ON s.id = r.to_symbol JOIN files a ON a.id = r.file_id JOIN files b ON b.id = s.file_id \
         WHERE r.confidence >= ? AND r.file_id <> s.file_id \
         GROUP BY r.file_id, s.file_id",
    )
    .bind(min_confidence)
    .fetch_all(pool)
    .await?;
    out.extend(refs);
    Ok(out)
}

/// One symbol of a leaf listing (§4.5 `MapListing`): a lens row plus its
/// cross-file caller count and the file's distinct importers.
#[derive(Clone, Debug, FromRow)]
pub struct ListingRow {
    /// Stable identity.
    pub moniker: String,
    /// Root-relative path.
    pub path: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// Kind.
    pub kind: String,
    /// Name.
    pub name: String,
    /// Definition line.
    pub signature: String,
    /// Stored rank.
    pub rank: f64,
    /// `symbols.exported`.
    pub exported: bool,
    /// Cross-file resolved references to this definition.
    pub callers: i64,
    /// `files.mtime_ns`.
    pub mtime_ns: i64,
    /// `files.is_test`.
    pub is_test: bool,
}

/// The `limit` best-ranked definitions under `prefix` (a directory — with
/// its trailing `/` — or one file path), the count of all ranked ones there,
/// and per listed file its distinct importers (`imports.target_file` ∪
/// `refs.to_symbol` at `confidence ≥ 0.5`).
pub async fn unit_listing(
    pool: &SqlitePool,
    prefix: &str,
    limit: i64,
) -> anyhow::Result<(Vec<ListingRow>, i64, HashMap<String, i64>)> {
    let n = i64::try_from(prefix.len()).unwrap_or(i64::MAX);
    let rows: Vec<ListingRow> = sqlx::query_as(
        "SELECT s.moniker, f.path, s.line_start, s.line_end, s.kind, s.name, s.signature, s.rank, s.exported, \
         (SELECT count(*) FROM refs r WHERE r.to_symbol = s.id AND r.confidence >= 0.5 AND r.file_id <> s.file_id) AS callers, \
         f.mtime_ns, f.is_test \
         FROM symbols s JOIN files f ON f.id = s.file_id \
         WHERE (f.path = ?1 OR substr(f.path, 1, ?2) = ?1) AND s.rank > 0 \
         ORDER BY s.rank DESC, f.path, s.line_start LIMIT ?3",
    )
    .bind(prefix)
    .bind(n)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM symbols s JOIN files f ON f.id = s.file_id \
         WHERE (f.path = ?1 OR substr(f.path, 1, ?2) = ?1) AND s.rank > 0",
    )
    .bind(prefix)
    .bind(n)
    .fetch_one(pool)
    .await?;
    let importers: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.path, count(DISTINCT e.src) FROM (\
           SELECT target_file AS dst, file_id AS src FROM imports \
             WHERE target_file IS NOT NULL AND target_file <> file_id AND specifier NOT LIKE 'mod:%' \
           UNION \
           SELECT s.file_id, r.file_id FROM refs r JOIN symbols s ON s.id = r.to_symbol \
             WHERE r.confidence >= 0.5 AND r.file_id <> s.file_id\
         ) e JOIN files f ON f.id = e.dst WHERE f.path = ?1 OR substr(f.path, 1, ?2) = ?1 GROUP BY e.dst",
    )
    .bind(prefix)
    .bind(n)
    .fetch_all(pool)
    .await?;
    Ok((rows, total, importers.into_iter().collect()))
}

/// Prefix of every rendered-map cache row in `meta`.
const MAP_CACHE: &str = "map_cache:";

/// A cached `code_map` envelope for `key` (see [`crate::tools`]).
pub async fn map_cache_get(pool: &SqlitePool, key: &str) -> anyhow::Result<Option<String>> {
    meta(pool, &format!("{MAP_CACHE}{key}")).await
}

/// Store one rendered map and drop every cached map whose key does not
/// start with `state` (the index moved on; only the current state's
/// renders are worth keeping).
pub async fn map_cache_put(
    pool: &SqlitePool,
    state: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM meta WHERE key LIKE ? AND key NOT LIKE ?")
        .bind(format!("{MAP_CACHE}%"))
        .bind(format!("{MAP_CACHE}{state}%"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(format!("{MAP_CACHE}{key}"))
    .bind(value)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `imports` rows of `file_ids` that stayed unresolved.
pub async fn unresolved_imports_in(pool: &SqlitePool, file_ids: &[i64]) -> anyhow::Result<i64> {
    let mut n = 0i64;
    for batch in file_ids.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(
            "SELECT count(*) FROM imports WHERE provenance = 'unresolved' AND file_id IN (",
        );
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(")");
        n += q.build_query_scalar::<i64>().fetch_one(pool).await?;
    }
    Ok(n)
}

// --- test → subject (60 §8 `test_subject`) --------------------------------

/// `meta` key of the `{test path: subject path}` JSON map.
const TEST_SUBJECTS_KEY: &str = "test_subjects";

/// Import counts from test files into non-test files, for the "file it
/// imports most" fallback: `(test file_id, target file_id, imports)`.
pub async fn test_import_counts(pool: &SqlitePool) -> anyhow::Result<Vec<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT i.file_id, i.target_file, count(*) FROM imports i \
         JOIN files f ON f.id = i.file_id JOIN files t ON t.id = i.target_file \
         WHERE f.is_test = 1 AND t.is_test = 0 AND i.target_file <> i.file_id AND i.specifier NOT LIKE 'mod:%' \
         GROUP BY i.file_id, i.target_file",
    )
    .fetch_all(pool)
    .await?)
}

/// Replace the stored test → subject map.
pub async fn set_test_subjects(
    pool: &SqlitePool,
    map: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    set_meta(pool, TEST_SUBJECTS_KEY, &serde_json::to_string(map)?).await
}

/// The stored test → subject map (empty before the first write).
pub async fn test_subjects(pool: &SqlitePool) -> anyhow::Result<BTreeMap<String, String>> {
    Ok(match meta(pool, TEST_SUBJECTS_KEY).await? {
        Some(s) => serde_json::from_str(&s)?,
        None => BTreeMap::new(),
    })
}

// --- codemap lenses (73 §5.3) ----------------------------------------------

/// One definition with everything a lens row shows.
#[derive(Clone, Debug, FromRow)]
pub struct SymbolRow {
    /// `symbols.id`.
    pub symbol_id: i64,
    /// Root-relative path.
    pub path: String,
    /// `files.language`.
    pub language: String,
    /// `files.is_test`.
    pub is_test: bool,
    /// Stable identity.
    pub moniker: String,
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: String,
    /// 1-based.
    pub line_start: i64,
    /// 1-based, inclusive.
    pub line_end: i64,
    /// Definition line.
    pub signature: String,
    /// Stored (unpersonalised) rank.
    pub rank: f64,
    /// `symbols.exported`.
    pub exported: bool,
}

macro_rules! symbol_row_cols {
    () => {
        "s.id AS symbol_id, f.path, f.language, f.is_test, s.moniker, s.name, s.kind, s.line_start, s.line_end, \
         s.signature, s.rank, s.exported FROM symbols s JOIN files f ON f.id = s.file_id"
    };
}

/// The stored map as lens rows: the `limit` best-ranked definitions and the
/// count of all ranked ones (`codemap_here` without focus, a lookup).
pub async fn ranked_symbol_rows(
    pool: &SqlitePool,
    limit: i64,
) -> anyhow::Result<(Vec<SymbolRow>, i64)> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        symbol_row_cols!(),
        " WHERE s.rank > 0 ORDER BY s.rank DESC, f.path, s.line_start LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let total = sqlx::query_scalar("SELECT count(*) FROM symbols WHERE rank > 0")
        .fetch_one(pool)
        .await?;
    Ok((rows, total))
}

/// Lens rows for `ids`, in no particular order.
pub async fn symbol_rows(pool: &SqlitePool, ids: &[i64]) -> anyhow::Result<Vec<SymbolRow>> {
    let mut out = Vec::with_capacity(ids.len());
    for batch in ids.chunks(ROWS_PER_INSERT) {
        let mut q = QueryBuilder::new(concat!("SELECT ", symbol_row_cols!(), " WHERE s.id IN ("));
        let mut sep = q.separated(", ");
        for id in batch {
            sep.push_bind(id);
        }
        q.push(")");
        out.extend(q.build_query_as::<SymbolRow>().fetch_all(pool).await?);
    }
    Ok(out)
}

/// One side of the butterfly (73 §6.3): a referencing (or referenced)
/// definition — or, for module-scope references, the file — with the edge
/// summary. `symbol_id`/`moniker`/… are `None` for a file node.
#[derive(Clone, Debug, FromRow)]
pub struct Neighbour {
    /// `symbols.id`, `None` for a file node.
    pub symbol_id: Option<i64>,
    /// Root-relative path.
    pub path: String,
    /// `files.language`.
    pub language: String,
    /// `files.is_test`.
    pub is_test: bool,
    /// Definition fields, `None` for a file node.
    pub moniker: Option<String>,
    /// Definition fields, `None` for a file node.
    pub name: Option<String>,
    /// Definition fields, `None` for a file node.
    pub kind: Option<String>,
    /// Definition span; for a file node the first reference line, twice.
    pub line_start: i64,
    /// Definition span; for a file node the first reference line, twice.
    pub line_end: i64,
    /// Definition line, empty for a file node.
    pub signature: String,
    /// References bundled into this edge.
    pub count: i64,
    /// Best confidence among them, and that reference's kind/provenance.
    pub confidence: f64,
    /// Best confidence among them, and that reference's kind/provenance.
    pub ref_kind: String,
    /// Best confidence among them, and that reference's kind/provenance.
    pub provenance: String,
}

/// Who references `symbol_id`, one row per referencing definition (or file
/// at module scope), best confidence then most references first; the
/// definition's own body is excluded.
pub async fn callers_of(pool: &SqlitePool, symbol_id: i64) -> anyhow::Result<Vec<Neighbour>> {
    Ok(sqlx::query_as(
        "SELECT r.from_symbol AS symbol_id, f.path, f.language, f.is_test, s.moniker, s.name, s.kind, \
           coalesce(s.line_start, min(r.line)) AS line_start, coalesce(s.line_end, min(r.line)) AS line_end, \
           coalesce(s.signature, '') AS signature, count(*) AS count, max(r.confidence) AS confidence, \
           r.kind AS ref_kind, r.provenance \
         FROM refs r JOIN files f ON f.id = r.file_id LEFT JOIN symbols s ON s.id = r.from_symbol \
         WHERE r.to_symbol = ?1 AND (r.from_symbol IS NULL OR r.from_symbol <> ?1) \
         GROUP BY coalesce(r.from_symbol, -r.file_id) \
         ORDER BY confidence DESC, count DESC, f.path, line_start",
    )
    .bind(symbol_id)
    .fetch_all(pool)
    .await?)
}

/// What the definition spanning `path:line_start-line_end` references, one
/// row per referenced definition (itself excluded), best confidence then
/// most references first.
pub async fn callees_of(
    pool: &SqlitePool,
    symbol_id: i64,
    path: &str,
    line_start: i64,
    line_end: i64,
) -> anyhow::Result<Vec<Neighbour>> {
    Ok(sqlx::query_as(
        "SELECT s.id AS symbol_id, f.path, f.language, f.is_test, s.moniker, s.name, s.kind, \
           s.line_start, s.line_end, s.signature, count(*) AS count, max(r.confidence) AS confidence, \
           r.kind AS ref_kind, r.provenance \
         FROM refs r JOIN files rf ON rf.id = r.file_id JOIN symbols s ON s.id = r.to_symbol JOIN files f ON f.id = s.file_id \
         WHERE rf.path = ?1 AND r.line BETWEEN ?2 AND ?3 AND r.to_symbol <> ?4 \
         GROUP BY r.to_symbol \
         ORDER BY confidence DESC, count DESC, f.path, s.line_start",
    )
    .bind(path)
    .bind(line_start)
    .bind(line_end)
    .bind(symbol_id)
    .fetch_all(pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_prefix_quotes_every_token() {
        assert_eq!(fts_prefix("ToolRegistry"), "\"ToolRegistry\"*");
        assert_eq!(
            fts_prefix("open db\" OR x"),
            "\"open\"* \"db\"* \"OR\"* \"x\"*"
        );
        assert_eq!(fts_prefix("  "), "\"\"");
    }

    #[test]
    fn like_pattern_joins_tokens_and_strips_wildcards() {
        assert_eq!(like_pattern("Registry"), "%Registry%");
        assert_eq!(like_pattern("tool  registry"), "%tool%registry%");
        assert_eq!(like_pattern("a%b %"), "%ab%");
    }

    #[tokio::test]
    async fn fk_indexes_prevent_cascade_scans_and_backfill_existing_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("index.sqlite");
        let pool = open(&db_path, dir.path()).await.unwrap();

        // Seed rows exercising all three FK relationships (symbols.parent_id,
        // refs.from_symbol, cochanges.file_b).
        let f1: i64 = sqlx::query_scalar(
            "INSERT INTO files (path, mtime_ns, size, language, lines) VALUES ('a.rs', 1, 10, 'rust', 5) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let f2: i64 = sqlx::query_scalar(
            "INSERT INTO files (path, mtime_ns, size, language, lines) VALUES ('b.rs', 1, 10, 'rust', 5) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let parent_sym: i64 = sqlx::query_scalar(
            "INSERT INTO symbols (file_id, name, kind, line_start, line_end, byte_start, byte_end, signature, moniker) \
             VALUES (?, 'Parent', 'struct', 1, 5, 0, 10, 'struct Parent', 'a.rs::Parent') RETURNING id",
        )
        .bind(f1)
        .fetch_one(&pool)
        .await
        .unwrap();
        let child_sym: i64 = sqlx::query_scalar(
            "INSERT INTO symbols (file_id, name, kind, parent_id, line_start, line_end, byte_start, byte_end, signature, moniker) \
             VALUES (?, 'child', 'fn', ?, 1, 2, 0, 5, 'fn child()', 'b.rs::child') RETURNING id",
        )
        .bind(f2)
        .bind(parent_sym)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO refs (file_id, from_symbol, name, kind, line, to_symbol, provenance, confidence) \
             VALUES (?, ?, 'Parent', 'call', 2, ?, 'resolved', 1.0)",
        )
        .bind(f2)
        .bind(parent_sym)
        .bind(child_sym)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO cochanges (file_a, file_b, count) VALUES (?, ?, 3)")
            .bind(f1)
            .bind(f2)
            .execute(&pool)
            .await
            .unwrap();

        // Simulate an existing schema_version=4 DB missing the 3 new FK indexes,
        // then reopen and verify `open` adds them without wiping existing rows.
        for idx in ["symbols_parent_id", "refs_from_symbol", "cochanges_file_b"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DROP INDEX {idx}")))
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let pool = open(&db_path, dir.path()).await.unwrap();
        let file_count: i64 = sqlx::query_scalar("SELECT count(*) FROM files")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(file_count, 2, "existing v4 DB must not be rebuilt");

        for (sql, expected_idx) in [
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM symbols WHERE parent_id = 1",
                "symbols_parent_id",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM refs WHERE from_symbol = 1",
                "refs_from_symbol",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM cochanges WHERE file_b = 1",
                "cochanges_file_b",
            ),
        ] {
            let plan: Vec<(i64, i64, i64, String)> =
                sqlx::query_as(sql).fetch_all(&pool).await.unwrap();
            let details: Vec<&str> = plan.iter().map(|r| r.3.as_str()).collect();
            assert!(
                details.iter().any(|d| d.contains(expected_idx)),
                "expected index {expected_idx} in query plan for `{sql}`, got {details:?}"
            );
        }

        // Verify cascading delete succeeds and nulls/removes child FK rows.
        sqlx::query("DELETE FROM files WHERE id = ?")
            .bind(f1)
            .execute(&pool)
            .await
            .unwrap();
        let remaining_parent: Option<i64> =
            sqlx::query_scalar("SELECT parent_id FROM symbols WHERE id = ?")
                .bind(child_sym)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining_parent, None);
        let remaining_cochanges: i64 = sqlx::query_scalar("SELECT count(*) FROM cochanges")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining_cochanges, 0);
    }

    #[tokio::test]
    async fn update_ranks_commits_in_a_single_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("index.sqlite");
        let pool = open(&db_path, dir.path()).await.unwrap();

        let count = ROWS_PER_INSERT + 5;
        let mut tx = pool.begin().await.unwrap();
        let mut file_ranks = Vec::with_capacity(count);
        let mut sym_ranks = Vec::with_capacity(count);
        for i in 0..count {
            let fid: i64 = sqlx::query_scalar(
                "INSERT INTO files (path, mtime_ns, size, language, lines) VALUES (?, 1, 10, 'rust', 5) RETURNING id",
            )
            .bind(format!("f{i}.rs"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            let sid: i64 = sqlx::query_scalar(
                "INSERT INTO symbols (file_id, name, kind, line_start, line_end, byte_start, byte_end, signature, moniker) \
                 VALUES (?, ?, 'fn', 1, 2, 0, 5, 'fn f()', ?) RETURNING id",
            )
            .bind(fid)
            .bind(format!("f{i}"))
            .bind(format!("f{i}.rs::f{i}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            file_ranks.push((fid, (i + 1) as f64));
            sym_ranks.push((sid, (i + 1) as f64 * 0.5));
        }
        tx.commit().await.unwrap();

        let cold = update_ranks(&pool, &file_ranks, &sym_ranks).await.unwrap();
        assert_eq!(cold.files, count.div_ceil(ROWS_PER_INSERT));
        assert_eq!(cold.symbols, count.div_ceil(ROWS_PER_INSERT));
        assert_eq!(
            cold.commits, 1,
            "update_ranks must commit once across all file/symbol batches"
        );

        let warm = update_ranks(&pool, &file_ranks, &sym_ranks).await.unwrap();
        assert_eq!(warm.files, cold.files);
        assert_eq!(warm.symbols, cold.symbols);
        assert_eq!(
            warm.commits, 1,
            "warm update_ranks must also commit in a single transaction"
        );
    }
}
