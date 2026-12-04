//! Snapshot bootstrap (68 §6, decision 7): a peer with no cursor for an
//! origin (or whose cursor fell behind our pruned log) gets every current row
//! of that origin's sessions as INSERT changesets, one per attached table and
//! chunk of rows, tagged with the origin's log position they are current to.
//!
//! Build: inside one dedicated `BEGIN DEFERRED` read connection (the store's
//! write lock and writer pool are never held), the first `SELECT` pins one
//! consistent SQLite WAL snapshot (`current_to_seq` and all table rows come
//! from the exact same snapshot).
//! Every attached table gets a `TEMP` twin in the connection's private
//! in-memory `temp` database; a scratch `sqlite3session` on `temp` watches
//! one twin while filtered rowid chunks are copied in, and its changeset —
//! named after the real table — is streamed immediately in [`PART_BYTES`]
//! parts. The read transaction has a hard wall-clock lifetime cap
//! ([`READ_TX_MAX_LIFETIME`]) so a slow or stalled peer cannot starve WAL
//! checkpoints indefinitely, and is rolled back and closed synchronously on
//! completion or error (and closed on drop if cancelled). An interrupted
//! snapshot restarts from scratch on the next attempt.
//!
//! Apply: every entry through `sqlite3changeset_apply` (using
//! `tokio::task::block_in_place` on proven multi-threaded `sync` worker tasks
//! so async workers and QUIC keepalives are never starved) with the incoming
//! row winning, except rows of a session whose local fence epoch is higher
//! than the snapshot's `sessions` row says — those records are dropped through
//! a `sqlite3changegroup`. A snapshot travels as [`Msg::Snapshot`] parts
//! followed by an empty terminator; the cursor moves on the terminator only.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent::store::{ATTACHED, Store};
use anyhow::Context as _;
use libsqlite3_sys as ffi;
use replica::PeerId;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection as _, Row as _, SqliteConnection};

use crate::apply::{BLOCKING_SCAN_MIN, apply_changeset, run_sqlite_blocking};
use crate::types::{MAX_FRAME, Msg};

/// Dedicated `BEGIN DEFERRED` read connection opened directly against the
/// store's WAL database file. Never touches `Store::write` or `Store::read`
/// (there is no pooled path: `:memory:` stores are rejected by
/// [`resolve_db_path`]), rolls back and closes synchronously on
/// [`Self::finish`], and closes automatically on drop if cancelled so `TEMP`
/// tables and WAL read marks can never leak.
struct ReadTx {
    conn: Option<SqliteConnection>,
}

impl Deref for ReadTx {
    type Target = SqliteConnection;

    fn deref(&self) -> &SqliteConnection {
        self.conn.as_ref().expect("open snapshot read transaction")
    }
}

impl DerefMut for ReadTx {
    fn deref_mut(&mut self) -> &mut SqliteConnection {
        self.conn.as_mut().expect("open snapshot read transaction")
    }
}

impl ReadTx {
    async fn open(path: &Path) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(5))
            .pragma("cache_size", "-16000")
            .pragma("temp_store", "MEMORY");
        let mut conn = SqliteConnection::connect_with(&opts)
            .await
            .with_context(|| format!("open read snapshot on {}", path.display()))?;
        sqlx::query("BEGIN DEFERRED").execute(&mut conn).await?;
        Ok(Self { conn: Some(conn) })
    }

    /// Run `f` with the raw `sqlite3*` on a blocking thread so chunk capture
    /// and changeset serialization never starve tokio async workers. Moves the
    /// owned connection into the blocking task so future cancellation stays
    /// safe (if dropped mid-call, the dedicated connection closes as soon as
    /// `f` finishes, rolling back the read transaction and dropping `TEMP`).
    async fn with_raw_blocking<R, F>(&mut self, f: F) -> anyhow::Result<R>
    where
        R: Send + 'static,
        F: FnOnce(NonNull<ffi::sqlite3>) -> R + Send + 'static,
    {
        let mut conn = self.conn.take().expect("open snapshot read transaction");
        let rt = tokio::runtime::Handle::current();
        let (conn, out) = tokio::task::spawn_blocking(move || {
            let res = rt.block_on(conn.lock_handle()).map(|mut handle| {
                let raw = handle.as_raw_handle();
                f(raw)
            });
            (conn, res)
        })
        .await
        .context("snapshot read_tx blocking task panicked")?;
        self.conn = Some(conn);
        Ok(out?)
    }

    async fn finish(mut self) -> anyhow::Result<()> {
        if let Some(mut conn) = self.conn.take() {
            let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;
            let _ = conn.close().await;
        }
        Ok(())
    }
}

/// Resolve the on-disk SQLite filename backing `store` (`sqlite3_db_filename`
/// on `main`). Used only once when the caller did not already know the path
/// (e.g. standalone tests); production `Node` passes `rt.data_dir()/sessions.sqlite`
/// directly and never touches `Store::write`.
pub(crate) async fn resolve_db_path(store: &Store) -> anyhow::Result<PathBuf> {
    let mut tx = store.begin_apply().await?;
    let path = tx
        .with_raw(|db| unsafe {
            let p = ffi::sqlite3_db_filename(db.as_ptr(), c"main".as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy();
            (!s.is_empty()).then(|| PathBuf::from(s.into_owned()))
        })
        .await?;
    drop(tx);
    path.ok_or_else(|| anyhow::anyhow!("cannot snapshot an in-memory store without a file path"))
}

/// Rows per changeset query chunk: keeps every SQLite query and changeset
/// extraction brief (milliseconds) instead of holding a long monolithic step.
const CHUNK_ROWS: i64 = 500;
/// Payload per wire part: 1 MiB parts keep slow/starved links moving smoothly,
/// bound sender RAM to O(1 part), and keep each receiver apply transaction
/// short; a chunk over it is halved, a single row over it still goes alone.
pub(crate) const PART_BYTES: usize = 1024 * 1024;
/// Largest single entry: one frame less room for postcard framing.
const ENTRY_MAX: usize = MAX_FRAME - 1024 * 1024;
/// Maximum wall-clock lifetime for one snapshot's `BEGIN DEFERRED` read
/// transaction before aborting to avoid starving WAL checkpoints.
pub(crate) const READ_TX_MAX_LIFETIME: Duration = Duration::from_secs(120);

/// Error returned when a snapshot's read transaction exceeds its wall-clock
/// lifetime cap (`READ_TX_MAX_LIFETIME`).
#[derive(Debug)]
pub(crate) struct ReadTxExpired {
    pub elapsed: Duration,
    pub parts_sent: u64,
}

impl fmt::Display for ReadTxExpired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "snapshot read transaction exceeded lifetime cap ({} s elapsed, {} parts sent)",
            self.elapsed.as_secs(),
            self.parts_sent
        )
    }
}

impl std::error::Error for ReadTxExpired {}

/// One applied `sessions` record: id, owner, epoch, and the local fence
/// `(epoch, owner)` before it — `None` when the session was unknown here.
/// A snapshot that raises the epoch of a session this engine owned must
/// demote it like a log row does (68 §4.3; 139 T3: a partitioned owner
/// re-syncing from a pruned outbox).
pub type AppliedSession = (String, String, u32, Option<(u32, String)>);

/// Summary returned by [`stream_parts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamReport {
    /// Log position the emitted snapshot is current to (observed inside the
    /// pinned WAL read snapshot).
    pub current_to_seq: u64,
    /// Individual rows exceeding [`ENTRY_MAX`] that could not fit one frame.
    pub left_out: u64,
    /// Non-empty parts emitted (excluding the empty terminator).
    pub parts_sent: u64,
}

/// Receiver sink for streamed snapshot parts.
pub(crate) trait PartSink {
    fn send_part(&mut self, part: Msg) -> impl Future<Output = anyhow::Result<()>>;
}

impl<F, Fut> PartSink for F
where
    F: FnMut(Msg) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    fn send_part(&mut self, part: Msg) -> impl Future<Output = anyhow::Result<()>> {
        self(part)
    }
}

/// Build the snapshot of `origin`'s sessions this engine holds.
pub async fn build(store: &Store, origin: &PeerId) -> anyhow::Result<Msg> {
    Ok(build_counted(store, origin).await?.0)
}

/// [`build`], and how many rows were left out (each alone over [`ENTRY_MAX`]).
///
/// Runs inside a dedicated `BEGIN DEFERRED` read transaction (never holding the
/// store's write lock or writer pool).
pub async fn build_counted(store: &Store, origin: &PeerId) -> anyhow::Result<(Msg, u64)> {
    struct Collect(Vec<(String, Vec<u8>)>);
    impl PartSink for Collect {
        async fn send_part(&mut self, part: Msg) -> anyhow::Result<()> {
            if let Msg::Snapshot { tables, .. } = part {
                self.0.extend(tables);
            }
            Ok(())
        }
    }
    let mut collect = Collect(Vec::new());
    let report = stream_parts(store, origin, &mut collect).await?;
    let snapshot = Msg::Snapshot {
        origin: origin.clone(),
        current_to_seq: report.current_to_seq,
        tables: collect.0,
    };
    Ok((snapshot, report.left_out))
}

/// Stream a consistent snapshot of `origin` from a dedicated `BEGIN DEFERRED`
/// read connection, calling `sink.send_part` for each bounded [`Msg::Snapshot`]
/// part and finally for the empty terminator.
///
/// Never holds `Store::write` or `Store::begin_apply()` while building or
/// streaming.
pub(crate) async fn stream_parts<S: PartSink>(
    store: &Store,
    origin: &PeerId,
    sink: &mut S,
) -> anyhow::Result<StreamReport> {
    stream_parts_with_limits(
        store,
        None,
        origin,
        CHUNK_ROWS,
        PART_BYTES,
        READ_TX_MAX_LIFETIME,
        sink,
    )
    .await
}

/// [`stream_parts`] with an optional pre-known database file path and explicit
/// chunk/part/lifetime limits (exposed for `sync` and tests).
pub(crate) async fn stream_parts_with_limits<S: PartSink>(
    store: &Store,
    db_path: Option<&Path>,
    origin: &PeerId,
    chunk_rows: i64,
    part_bytes: usize,
    max_read_tx: Duration,
    sink: &mut S,
) -> anyhow::Result<StreamReport> {
    let owned_path;
    let path = match db_path {
        Some(p) => p,
        None => {
            owned_path = resolve_db_path(store).await?;
            owned_path.as_path()
        }
    };
    let mut tx = ReadTx::open(path).await?;
    let started = Instant::now();
    let res = stream_parts_inner(
        &mut tx,
        store,
        origin,
        chunk_rows,
        part_bytes,
        started,
        max_read_tx,
        sink,
    )
    .await;
    // Always roll back and close the dedicated read connection synchronously,
    // whether streaming succeeded (before sending the terminator) or failed.
    let finish_res = tx.finish().await;
    let (current_to_seq, left_out, parts_sent) = match res {
        Ok(v) => v,
        Err(e) => {
            if let Some(exp) = e.downcast_ref::<ReadTxExpired>() {
                tracing::warn!(
                    "sessions: aborting snapshot of {origin} after {} s ({} parts sent): \
                     read-tx exceeded {} s lifetime cap (releasing WAL read mark)",
                    exp.elapsed.as_secs(),
                    exp.parts_sent,
                    max_read_tx.as_secs()
                );
            }
            return Err(e);
        }
    };
    finish_res?;

    sink.send_part(Msg::Snapshot {
        origin: origin.clone(),
        current_to_seq,
        tables: Vec::new(),
    })
    .await?;

    Ok(StreamReport {
        current_to_seq,
        left_out,
        parts_sent,
    })
}

fn remaining_budget(
    started: Instant,
    max_read_tx: Duration,
    parts_sent: u64,
) -> anyhow::Result<Duration> {
    let elapsed = started.elapsed();
    if elapsed >= max_read_tx {
        return Err(ReadTxExpired {
            elapsed,
            parts_sent,
        }
        .into());
    }
    Ok(max_read_tx - elapsed)
}

async fn send_part_bounded<S: PartSink>(
    sink: &mut S,
    msg: Msg,
    started: Instant,
    max_read_tx: Duration,
    parts_sent: u64,
) -> anyhow::Result<()> {
    let rem = remaining_budget(started, max_read_tx, parts_sent)?;
    match tokio::time::timeout(rem, sink.send_part(msg)).await {
        Ok(r) => r,
        Err(_) => Err(ReadTxExpired {
            elapsed: started.elapsed(),
            parts_sent,
        }
        .into()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_parts_inner<S: PartSink>(
    tx: &mut ReadTx,
    store: &Store,
    origin: &PeerId,
    chunk_rows: i64,
    part_bytes: usize,
    started: Instant,
    max_read_tx: Duration,
    sink: &mut S,
) -> anyhow::Result<(u64, u64, u64)> {
    let mut left_out = 0u64;
    let mut parts_sent = 0u64;

    // First SELECT against `main` pins one consistent SQLite WAL read snapshot
    // for both `current_to_seq` and every subsequent table scan.
    // Note: `MAX(seq)` intentionally does NOT filter `orphaned = 0` — it must
    // match `Store::log_head()` (highest committed seq including any orphaned
    // tail) so a peer's cursor reaches `log_head()` and does not re-trigger
    // snapshots when the tail seq is orphaned.
    let is_self = origin.0 == store.engine();
    let current_to_seq = if is_self {
        let (max_s,): (Option<i64>,) = sqlx::query_as("SELECT MAX(seq) FROM main.session_log")
            .fetch_one(&mut **tx)
            .await?;
        u64::try_from(max_s.unwrap_or(0))?
    } else {
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM main.session_cursors WHERE origin = ? AND peer = ''",
        )
        .bind(&origin.0)
        .fetch_optional(&mut **tx)
        .await?;
        u64::try_from(seq.unwrap_or(0))?
    };

    // Materialize the owned session ids once into `temp` so every child table
    // chunk probes an indexed in-memory PK instead of rescanning `main.sessions`.
    sqlx::query("CREATE TEMP TABLE _snap_sessions (id TEXT PRIMARY KEY)")
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO temp._snap_sessions SELECT id FROM main.sessions WHERE owner = ?")
        .bind(&origin.0)
        .execute(&mut **tx)
        .await?;

    for (table, _) in ATTACHED {
        let cols = table_info(&mut *tx, table).await?;
        let pk: Vec<String> = {
            let mut keyed: Vec<&Column> = cols.iter().filter(|c| c.pk > 0).collect();
            keyed.sort_by_key(|c| c.pk);
            keyed.iter().map(|c| format!("\"{}\"", c.name)).collect()
        };
        anyhow::ensure!(!pk.is_empty(), "{table}: no primary key");
        let defs: Vec<String> = cols
            .iter()
            .map(|c| format!("\"{}\" {}", c.name, c.ty))
            .collect();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TEMP TABLE \"{table}\" ({}, PRIMARY KEY ({}))",
            defs.join(", "),
            pk.join(", ")
        )))
        .execute(&mut **tx)
        .await?;
    }

    let mut part: Vec<(String, Vec<u8>)> = Vec::new();
    let mut part_size = 0usize;

    for (table, col) in ATTACHED {
        remaining_budget(started, max_read_tx, parts_sent)?;
        let is_sessions = table == "sessions";
        let filter = if is_sessions {
            "owner = ?".to_owned()
        } else {
            format!("\"{col}\" IN (SELECT id FROM temp._snap_sessions)")
        };
        let insert_sql = Arc::new(CString::new(format!(
            "INSERT INTO temp.\"{table}\" SELECT * FROM main.\"{table}\" WHERE rowid BETWEEN ?1 AND ?2 AND {}",
            if is_sessions {
                "owner = ?3".to_owned()
            } else {
                filter.clone()
            }
        ))?);
        let delete_sql = Arc::new(CString::new(format!("DELETE FROM temp.\"{table}\""))?);
        let owner_arg: Option<Arc<str>> = is_sessions.then(|| Arc::from(origin.0.as_str()));

        let mut last = 0i64;
        loop {
            remaining_budget(started, max_read_tx, parts_sent)?;
            let q = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT rowid FROM main.\"{table}\" WHERE rowid > ? AND {filter} ORDER BY rowid LIMIT {chunk_rows}"
            )))
            .bind(last);
            let ids: Vec<i64> = if is_sessions {
                q.bind(&origin.0).fetch_all(&mut **tx).await?
            } else {
                q.fetch_all(&mut **tx).await?
            };
            let Some(&end) = ids.last() else {
                break;
            };
            // A chunk over one part is halved until it fits; a single row over
            // one frame cannot travel at all and is left out, loudly.
            let mut ranges = vec![(0, ids.len())];
            while let Some((lo, hi)) = ranges.pop() {
                remaining_budget(started, max_read_tx, parts_sent)?;
                let lo_rowid = ids[lo];
                let hi_rowid = ids[hi - 1];
                let insert_sql = insert_sql.clone();
                let delete_sql = delete_sql.clone();
                let owner_arg = owner_arg.clone();
                let bytes = tx
                    .with_raw_blocking(move |db| {
                        extract_chunk_changeset(
                            db,
                            table,
                            &insert_sql,
                            &delete_sql,
                            lo_rowid,
                            hi_rowid,
                            owner_arg.as_deref(),
                        )
                    })
                    .await??;
                if bytes.len() > part_bytes && hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    ranges.push((mid, hi));
                    ranges.push((lo, mid));
                } else if bytes.len() > ENTRY_MAX {
                    left_out += 1;
                    tracing::warn!(
                        "sessions: snapshot of {origin}: {table} rowid {} is {} bytes, over one \
                         {MAX_FRAME}-byte frame; it is left out and peers bootstrapping from this \
                         snapshot lack it",
                        ids[lo],
                        bytes.len()
                    );
                } else if !bytes.is_empty() {
                    if !part.is_empty() && part_size + bytes.len() > part_bytes {
                        let msg = Msg::Snapshot {
                            origin: origin.clone(),
                            current_to_seq,
                            tables: std::mem::take(&mut part),
                        };
                        part_size = 0;
                        send_part_bounded(sink, msg, started, max_read_tx, parts_sent).await?;
                        parts_sent += 1;
                        tokio::task::yield_now().await;
                    }
                    part_size += bytes.len();
                    part.push((table.to_owned(), bytes));
                }
            }
            last = end;
        }
    }

    if !part.is_empty() {
        let msg = Msg::Snapshot {
            origin: origin.clone(),
            current_to_seq,
            tables: part,
        };
        send_part_bounded(sink, msg, started, max_read_tx, parts_sent).await?;
        parts_sent += 1;
    }

    Ok((current_to_seq, left_out, parts_sent))
}

/// Inside a locked `sqlite3*` on a blocking thread: attach a `temp` session to
/// `table`, copy the `[lo_rowid, hi_rowid]` rows matching `filter` into
/// `temp."{table}"`, extract the changeset, delete the session, and clear
/// `temp."{table}"`. Running all steps inside one locked call ensures
/// [`Scratch`] never crosses an `.await` point and is always deleted while the
/// worker handle is exclusively held (preventing any race on cancellation).
fn extract_chunk_changeset(
    db: NonNull<ffi::sqlite3>,
    table: &str,
    insert_sql: &CString,
    delete_sql: &CString,
    lo_rowid: i64,
    hi_rowid: i64,
    owner: Option<&str>,
) -> anyhow::Result<Vec<u8>> {
    let scratch = unsafe { Scratch::create(db, table) }?;
    let res = (|| -> anyhow::Result<Vec<u8>> {
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(
                db.as_ptr(),
                insert_sql.as_ptr(),
                -1,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        anyhow::ensure!(
            rc == ffi::SQLITE_OK && !stmt.is_null(),
            "sqlite3_prepare_v2({table}) failed (rc {rc}: {})",
            sqlite_errmsg(db)
        );
        let step_res = (|| -> anyhow::Result<()> {
            let rc = unsafe { ffi::sqlite3_bind_int64(stmt, 1, lo_rowid) };
            anyhow::ensure!(rc == ffi::SQLITE_OK, "bind lo_rowid failed (rc {rc})");
            let rc = unsafe { ffi::sqlite3_bind_int64(stmt, 2, hi_rowid) };
            anyhow::ensure!(rc == ffi::SQLITE_OK, "bind hi_rowid failed (rc {rc})");
            if let Some(o) = owner {
                // `None` == SQLITE_STATIC: safe because `o` outlives `stmt`.
                let rc = unsafe {
                    ffi::sqlite3_bind_text(
                        stmt,
                        3,
                        o.as_ptr().cast::<c_char>(),
                        c_int::try_from(o.len())?,
                        None,
                    )
                };
                anyhow::ensure!(rc == ffi::SQLITE_OK, "bind owner failed (rc {rc})");
            }
            let rc = unsafe { ffi::sqlite3_step(stmt) };
            anyhow::ensure!(
                rc == ffi::SQLITE_DONE,
                "sqlite3_step INSERT temp.{table} failed (rc {rc}: {})",
                sqlite_errmsg(db)
            );
            Ok(())
        })();
        unsafe { ffi::sqlite3_finalize(stmt) };
        step_res?;
        scratch.changeset()
    })();
    drop(scratch);
    let rc = unsafe {
        ffi::sqlite3_exec(
            db.as_ptr(),
            delete_sql.as_ptr(),
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    let bytes = res?;
    anyhow::ensure!(
        rc == ffi::SQLITE_OK,
        "DELETE FROM temp.{table} failed (rc {rc}: {})",
        sqlite_errmsg(db)
    );
    Ok(bytes)
}

fn sqlite_errmsg(db: NonNull<ffi::sqlite3>) -> String {
    unsafe {
        let p = ffi::sqlite3_errmsg(db.as_ptr());
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// Cut a snapshot into frame-sized parts, ending with an empty terminator
/// that carries the cursor. A snapshot that already fits is one part plus
/// the terminator.
pub fn split(snapshot: Msg) -> Vec<Msg> {
    let Msg::Snapshot {
        origin,
        current_to_seq,
        tables,
    } = snapshot
    else {
        return vec![snapshot];
    };
    let mut parts = Vec::new();
    let mut part: Vec<(String, Vec<u8>)> = Vec::new();
    let mut size = 0;
    for entry in tables {
        if !part.is_empty() && size + entry.1.len() > PART_BYTES {
            parts.push(Msg::Snapshot {
                origin: origin.clone(),
                current_to_seq,
                tables: std::mem::take(&mut part),
            });
            size = 0;
        }
        size += entry.1.len();
        part.push(entry);
    }
    if !part.is_empty() {
        parts.push(Msg::Snapshot {
            origin: origin.clone(),
            current_to_seq,
            tables: part,
        });
    }
    parts.push(Msg::Snapshot {
        origin,
        current_to_seq,
        tables: Vec::new(),
    });
    parts
}

/// Apply one part. `fenced` accumulates the sessions this snapshot may not
/// touch (their `sessions` record came in an earlier part); `move_cursor`
/// jumps `(origin, "")` to `current_to_seq` (never backwards) and raises the
/// fence of every session the snapshot owns. Returns the `sessions` records
/// applied by this part.
///
/// Runs SQLite changeset operations inline so callers in any executor context
/// (including `current_thread` or `tokio::task::LocalSet`) cannot panic.
pub async fn apply(
    store: &Store,
    part: &Msg,
    fenced: &mut HashSet<String>,
    move_cursor: bool,
) -> anyhow::Result<Vec<AppliedSession>> {
    apply_inner(store, part, fenced, move_cursor, false).await
}

/// [`apply`] for `sessionsync::sync` reader tasks spawned on the
/// multi-threaded tokio pool (never inside a `LocalSet` / `spawn_local`),
/// offloading blocking SQLite changeset work via `tokio::task::block_in_place`.
pub(crate) async fn apply_offloaded(
    store: &Store,
    part: &Msg,
    fenced: &mut HashSet<String>,
    move_cursor: bool,
) -> anyhow::Result<Vec<AppliedSession>> {
    apply_inner(store, part, fenced, move_cursor, true).await
}

async fn apply_inner(
    store: &Store,
    part: &Msg,
    fenced: &mut HashSet<String>,
    move_cursor: bool,
    offload: bool,
) -> anyhow::Result<Vec<AppliedSession>> {
    let Msg::Snapshot {
        origin,
        current_to_seq,
        tables,
    } = part
    else {
        anyhow::bail!("not a snapshot: {}", part.tag());
    };
    let mut tx = store.begin_apply().await?;
    let mut applied = Vec::new();
    let mut schemas: HashMap<String, Vec<Column>> = HashMap::new();
    let mut cached_fences: Option<HashMap<String, (u32, String)>> = None;
    for (table, changeset) in tables {
        let Some((_, col)) = ATTACHED.iter().find(|(t, _)| *t == table) else {
            anyhow::bail!("snapshot names an unreplicated table {table}");
        };
        if !schemas.contains_key(table) {
            schemas.insert(table.clone(), table_info(&mut tx, table).await?);
        }
        let cols = &schemas[table];
        let position = |name: &str| -> anyhow::Result<c_int> {
            Ok(c_int::try_from(
                cols.iter()
                    .position(|c| c.name == name)
                    .ok_or_else(|| anyhow::anyhow!("{table}.{name} missing"))?,
            )?)
        };
        let idx = position(col)?;
        if table == "sessions" {
            let local = match &cached_fences {
                Some(m) => m,
                None => {
                    let m = local_fences(&mut tx).await?;
                    cached_fences.insert(m)
                }
            };
            let owner_idx = position("owner")?;
            let epoch_idx = position("epoch")?;
            let scanned =
                run_sqlite_blocking(offload && changeset.len() >= BLOCKING_SCAN_MIN, || {
                    scan_sessions(changeset, idx, owner_idx, epoch_idx)
                })?;
            for (id, own, ep) in scanned {
                match local.get(&id) {
                    Some((e, _)) if *e > ep => {
                        fenced.insert(id);
                    }
                    before => applied.push((id, own, ep, before.cloned())),
                }
            }
        }
        let bytes = if fenced.is_empty() {
            Cow::Borrowed(changeset.as_slice())
        } else {
            Cow::Owned(run_sqlite_blocking(
                offload && changeset.len() >= BLOCKING_SCAN_MIN,
                || filter(changeset, idx, fenced),
            )?)
        };
        if !bytes.is_empty() {
            let skipped = apply_changeset(&mut tx, &bytes, offload).await?;
            crate::apply::warn_skipped(origin, None, &skipped);
        }
    }
    if move_cursor {
        let seq = i64::try_from(*current_to_seq)?;
        sqlx::query(
            "INSERT INTO session_cursors (origin, peer, seq) VALUES (?, '', ?) \
             ON CONFLICT(origin, peer) DO UPDATE SET seq = max(session_cursors.seq, excluded.seq)",
        )
        .bind(&origin.0)
        .bind(seq)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO session_epochs (session_id, epoch, owner) \
             SELECT id, epoch, owner FROM sessions WHERE owner = ? \
             ON CONFLICT(session_id) DO UPDATE SET epoch = excluded.epoch, owner = excluded.owner \
             WHERE excluded.epoch > session_epochs.epoch",
        )
        .bind(&origin.0)
        .execute(&mut *tx)
        .await?;
        fenced.clear();
    }
    tx.commit().await?;
    // Yield between committed parts so QUIC keepalives and UI/RPC tasks get
    // scheduled promptly even on 2-vCPU hosts applying a multi-part snapshot.
    tokio::task::yield_now().await;
    Ok(applied)
}

/// `max(session_epochs, sessions row)` per session with its owner, as
/// `Store::fence` sees it.
async fn local_fences(conn: &mut SqliteConnection) -> anyhow::Result<HashMap<String, (u32, String)>> {
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT id, epoch, owner FROM main.sessions \
         UNION ALL SELECT session_id, epoch, owner FROM main.session_epochs",
    )
    .fetch_all(conn)
    .await?;
    let mut out: HashMap<String, (u32, String)> = HashMap::new();
    for (id, epoch, owner) in rows {
        let e = u32::try_from(epoch).unwrap_or(u32::MAX);
        let slot = out.entry(id).or_insert((0, String::new()));
        if e >= slot.0 {
            *slot = (e, owner);
        }
    }
    Ok(out)
}

struct Column {
    name: String,
    ty: String,
    pk: i64,
}

async fn table_info(conn: &mut SqliteConnection, table: &str) -> anyhow::Result<Vec<Column>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA main.table_info(\"{table}\")"
    )))
    .fetch_all(conn)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Column {
            name: r.get("name"),
            ty: r.get("type"),
            pk: r.get("pk"),
        })
        .collect())
}

/// A `sqlite3session` on the `temp` database watching one table. Lives only
/// within a single locked `extract_chunk_changeset` call on the blocking thread.
struct Scratch(NonNull<ffi::sqlite3_session>);

impl Scratch {
    /// # Safety
    /// `db` must stay open for the session's lifetime.
    unsafe fn create(db: NonNull<ffi::sqlite3>, table: &str) -> anyhow::Result<Self> {
        let mut raw: *mut ffi::sqlite3_session = ptr::null_mut();
        let rc = unsafe { ffi::sqlite3session_create(db.as_ptr(), c"temp".as_ptr(), &mut raw) };
        let ptr = NonNull::new(raw)
            .filter(|_| rc == ffi::SQLITE_OK)
            .ok_or_else(|| anyhow::anyhow!("sqlite3session_create(temp) failed (rc {rc})"))?;
        let name = CString::new(table)?;
        let rc = unsafe { ffi::sqlite3session_attach(ptr.as_ptr(), name.as_ptr()) };
        if rc != ffi::SQLITE_OK {
            unsafe { ffi::sqlite3session_delete(ptr.as_ptr()) };
            anyhow::bail!("sqlite3session_attach({table}) failed (rc {rc})");
        }
        Ok(Self(ptr))
    }

    fn changeset(&self) -> anyhow::Result<Vec<u8>> {
        let mut n: c_int = 0;
        let mut p: *mut c_void = ptr::null_mut();
        let rc = unsafe { ffi::sqlite3session_changeset(self.0.as_ptr(), &mut n, &mut p) };
        anyhow::ensure!(
            rc == ffi::SQLITE_OK,
            "sqlite3session_changeset failed (rc {rc})"
        );
        Ok(take_blob(p, n))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3session_delete(self.0.as_ptr()) };
    }
}

/// Copy an `sqlite3_malloc`ed buffer into a `Vec` and free it.
fn take_blob(p: *mut c_void, n: c_int) -> Vec<u8> {
    if p.is_null() || n <= 0 {
        return Vec::new();
    }
    let out = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), n as usize) }.to_vec();
    unsafe { ffi::sqlite3_free(p) };
    out
}

/// Owned changeset iterator; finalized on drop.
struct Iter(NonNull<ffi::sqlite3_changeset_iter>);

impl Iter {
    fn start(changeset: &[u8]) -> anyhow::Result<Self> {
        let mut raw: *mut ffi::sqlite3_changeset_iter = ptr::null_mut();
        let rc = unsafe {
            ffi::sqlite3changeset_start(
                &mut raw,
                c_int::try_from(changeset.len())?,
                changeset.as_ptr().cast::<c_void>().cast_mut(),
            )
        };
        NonNull::new(raw)
            .filter(|_| rc == ffi::SQLITE_OK)
            .map(Self)
            .ok_or_else(|| anyhow::anyhow!("sqlite3changeset_start failed (rc {rc})"))
    }

    fn next(&mut self) -> anyhow::Result<bool> {
        match unsafe { ffi::sqlite3changeset_next(self.0.as_ptr()) } {
            ffi::SQLITE_ROW => Ok(true),
            ffi::SQLITE_DONE => Ok(false),
            rc => anyhow::bail!("sqlite3changeset_next failed (rc {rc})"),
        }
    }

    fn table(&self) -> anyhow::Result<String> {
        let mut tab: *const c_char = ptr::null();
        let (mut ncol, mut op, mut indirect) = (0, 0, 0);
        let rc = unsafe {
            ffi::sqlite3changeset_op(self.0.as_ptr(), &mut tab, &mut ncol, &mut op, &mut indirect)
        };
        anyhow::ensure!(
            rc == ffi::SQLITE_OK && !tab.is_null(),
            "sqlite3changeset_op failed (rc {rc})"
        );
        Ok(unsafe { CStr::from_ptr(tab) }
            .to_string_lossy()
            .into_owned())
    }

    /// Column `i` as text: new.* first (INSERT/UPDATE), then old.* (DELETE,
    /// or an unchanged column of an UPDATE); `None` when undefined or NULL.
    fn text(&self, i: c_int) -> Option<String> {
        for get in [ffi::sqlite3changeset_new, ffi::sqlite3changeset_old] {
            let mut v: *mut ffi::sqlite3_value = ptr::null_mut();
            let rc = unsafe { get(self.0.as_ptr(), i, &mut v) };
            if rc != ffi::SQLITE_OK || v.is_null() {
                continue;
            }
            unsafe {
                if ffi::sqlite3_value_type(v) == ffi::SQLITE_NULL {
                    return None;
                }
                let p = ffi::sqlite3_value_text(v);
                let n = ffi::sqlite3_value_bytes(v);
                if p.is_null() || n < 0 {
                    return None;
                }
                return Some(
                    String::from_utf8_lossy(std::slice::from_raw_parts(p, n as usize)).into_owned(),
                );
            }
        }
        None
    }
}

impl Drop for Iter {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3changeset_finalize(self.0.as_ptr()) };
    }
}

/// `(id, owner, epoch)` of every `sessions` record.
fn scan_sessions(
    changeset: &[u8],
    id: c_int,
    owner: c_int,
    epoch: c_int,
) -> anyhow::Result<Vec<(String, String, u32)>> {
    let mut it = Iter::start(changeset)?;
    let mut out = Vec::new();
    while it.next()? {
        if it.table()? != "sessions" {
            continue;
        }
        let Some(sid) = it.text(id) else { continue };
        let ep = it.text(epoch).and_then(|e| e.parse().ok()).unwrap_or(1);
        out.push((sid, it.text(owner).unwrap_or_default(), ep));
    }
    Ok(out)
}

/// `changeset` without the records whose column `col` names a session in
/// `fenced`, rebuilt through a changegroup.
fn filter(changeset: &[u8], col: c_int, fenced: &HashSet<String>) -> anyhow::Result<Vec<u8>> {
    let mut it = Iter::start(changeset)?;
    let mut grp: *mut ffi::sqlite3_changegroup = ptr::null_mut();
    let rc = unsafe { ffi::sqlite3changegroup_new(&mut grp) };
    anyhow::ensure!(
        rc == ffi::SQLITE_OK && !grp.is_null(),
        "sqlite3changegroup_new failed (rc {rc})"
    );
    let result = (|| {
        while it.next()? {
            if it.text(col).is_some_and(|s| fenced.contains(&s)) {
                continue;
            }
            let rc = unsafe { ffi::sqlite3changegroup_add_change(grp, it.0.as_ptr()) };
            anyhow::ensure!(
                rc == ffi::SQLITE_OK,
                "sqlite3changegroup_add_change failed (rc {rc})"
            );
        }
        let mut n: c_int = 0;
        let mut p: *mut c_void = ptr::null_mut();
        let rc = unsafe { ffi::sqlite3changegroup_output(grp, &mut n, &mut p) };
        anyhow::ensure!(
            rc == ffi::SQLITE_OK,
            "sqlite3changegroup_output failed (rc {rc})"
        );
        Ok(take_blob(p, n))
    })();
    unsafe { ffi::sqlite3changegroup_delete(grp) };
    result
}
