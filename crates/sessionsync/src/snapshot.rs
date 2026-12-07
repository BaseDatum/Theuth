//! Snapshot bootstrap (68 §6, decision 7): a peer with no cursor for an
//! origin (or whose cursor fell behind our pruned log) gets every current row
//! of that origin's sessions as INSERT changesets, one per attached table and
//! chunk of rows, tagged with the origin's log position they are current to.
//!
//! ## Chunked, resumable snapshots (default with `CAP_CHUNKED_SNAPSHOT`)
//!
//! Between peers that advertise [`crate::types::CAP_CHUNKED_SNAPSHOT`] in
//! `Msg::Hello`, a snapshot ships as a sequence of bounded
//! [`Msg::SnapshotChunk`] frames, each extracted inside its own short
//! `BEGIN DEFERRED` read connection (never holding `Store::write` or the
//! writer pool) and rolled back / closed synchronously *before* sending over
//! the network or waiting for [`Msg::SnapshotAck`]. Each chunk is bounded by
//! both a soft wall-clock budget ([`CHUNK_TIME_BUDGET`]) and row/byte budgets
//! ([`CHUNK_MAX_ROWS`], [`PART_BYTES`]), while still enforcing
//! [`READ_TX_MAX_LIFETIME`] (120 s) as a hard cap so no single read
//! transaction can starve WAL checkpoints.
//!
//! ### Consistency invariant
//!
//! 1. In the first chunk's read transaction, the sender captures `start_seq`
//!    (`S0`): the origin's committed log head (`MAX(seq)` for self, or
//!    `session_cursors(origin, '')` for a relayed origin).
//! 2. Table 0 (`sessions`) is scanned first in ascending `rowid` order,
//!    recording `sessions_max_rowid`. Every subsequent child table
//!    (`ATTACHED[1..]`) filters to `owner = origin AND rowid <= sessions_max_rowid`,
//!    so child rows shipped in snapshot chunks always reference a `sessions`
//!    row already shipped in table 0 (no foreign-key orphans for sessions
//!    created after table 0 finished).
//! 3. Later chunks may read rows written after `S0`. That is safe because
//!    apply is incoming-wins (`owner_wins` / `REPLACE`) and idempotent.
//! 4. On each chunk, the receiver atomically applies the changesets and
//!    persists the [`crate::types::SnapshotCursor`] (plus any session ids
//!    fenced in table 0) in `session_snapshot_resume`, then replies with
//!    [`Msg::SnapshotAck`]. If the stream breaks, reconnect `Hello` carries
//!    the durable resume cursor and shipping resumes from the last acked
//!    chunk rather than restarting from zero (provided `S0` is still
//!    reachable in the origin's log).
//! 5. On the final chunk (`done = true`), the receiver atomically advances
//!    `session_cursors(origin, '')` to `max(existing, S0)`, raises
//!    `session_epochs`, and deletes the `session_snapshot_resume` row.
//! 6. Immediately after the final chunk is acknowledged, the sender replays
//!    `session_log` incrementally from `S0` (`ship_log(after = S0)`), so every
//!    write (insert, update, delete, or new session) committed during the
//!    chunked copy arrives in commit order and the cursor converges to `head`.
//! 7. Fence-epoch rule: rows of any session whose local fence epoch is higher
//!    than the snapshot's `sessions` row are dropped through a
//!    `sqlite3changegroup` and persisted in `session_snapshot_resume.fenced_json`
//!    so fencing survives reconnects/restarts; child-table chunks also drop
//!    rows for any session whose local fence names a different owner.
//! 8. Prune-floor pin: for snapshots of the sender's own origin, the sender
//!    pins `session_log` pruning at `S0` in [`crate::sync::Node`] memory from
//!    the first chunk (refreshed on every [`Msg::SnapshotAck`], cleared once
//!    the final chunk and post-snapshot `ship_log(after = S0)` finish).
//!    [`crate::prune::tick_node`] never prunes below the minimum active pin
//!    even past [`crate::prune::MAX_LOG_ROWS`], so a long copy on a busy hub
//!    cannot prune `S0` mid-copy and livelock. Pins expire after
//!    [`crate::prune::SNAPSHOT_PIN_TTL`] without progress and are dropped with
//!    a warning if `head - S0` exceeds [`crate::prune::SNAPSHOT_PIN_MAX_ROWS`].
//!
//! ## Legacy single-transaction fallback
//!
//! Peers that do not advertise `CAP_CHUNKED_SNAPSHOT` receive the legacy
//! [`Msg::Snapshot`] stream built in one `BEGIN DEFERRED` read transaction
//! capped at [`READ_TX_MAX_LIFETIME`], ending with an empty terminator that
//! moves the cursor.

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
use crate::types::{MAX_FRAME, Msg, SnapshotCursor};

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
pub(crate) const CHUNK_ROWS: i64 = 500;
/// Payload per wire part / chunk: 1 MiB keeps slow/starved links moving
/// smoothly, bounds sender RAM to O(1 part), and keeps each receiver apply
/// transaction short; a sub-chunk over it is halved, a single row over it
/// still goes alone.
pub(crate) const PART_BYTES: usize = 1024 * 1024;
/// Maximum rows extracted inside one chunked snapshot read transaction.
pub(crate) const CHUNK_MAX_ROWS: usize = 2_000;
/// Soft wall-clock budget for one chunked snapshot read transaction: once at
/// least one row (or cursor advance) has been collected and this budget is
/// reached, the chunk finishes and closes its read transaction well before
/// [`READ_TX_MAX_LIFETIME`].
pub(crate) const CHUNK_TIME_BUDGET: Duration = Duration::from_secs(5);
/// Largest single entry: one frame less room for postcard framing.
const ENTRY_MAX: usize = MAX_FRAME - 1024 * 1024;
/// Maximum wall-clock lifetime for one snapshot's `BEGIN DEFERRED` read
/// transaction before aborting to avoid starving WAL checkpoints.
pub(crate) const READ_TX_MAX_LIFETIME: Duration = Duration::from_secs(120);

/// Budgets governing one chunk extraction inside [`extract_chunk`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChunkLimits {
    /// Rows per SQLite `SELECT rowid ... LIMIT` query.
    pub query_rows: i64,
    /// Target maximum changeset payload bytes per chunk.
    pub chunk_bytes: usize,
    /// Maximum rows per chunk.
    pub chunk_max_rows: usize,
    /// Soft time budget per chunk (capped below `max_read_tx`).
    pub chunk_time_budget: Duration,
    /// Hard read-transaction wall-clock lifetime cap (`READ_TX_MAX_LIFETIME`).
    pub max_read_tx: Duration,
    /// Tests: artificial delay per extracted row batch to simulate large/slow scans.
    #[cfg(test)]
    pub per_row_delay: Duration,
}

impl Default for ChunkLimits {
    fn default() -> Self {
        Self {
            query_rows: CHUNK_ROWS,
            chunk_bytes: PART_BYTES,
            chunk_max_rows: CHUNK_MAX_ROWS,
            chunk_time_budget: CHUNK_TIME_BUDGET,
            max_read_tx: READ_TX_MAX_LIFETIME,
            #[cfg(test)]
            per_row_delay: Duration::ZERO,
        }
    }
}

/// Output of one bounded [`extract_chunk`] read transaction.
#[derive(Debug)]
pub(crate) struct ExtractedChunk {
    /// Resume position *after* this chunk is applied.
    pub next_cursor: SnapshotCursor,
    /// `(table, changeset)` entries extracted in this chunk.
    pub tables: Vec<(String, Vec<u8>)>,
    /// `true` once every table in `ATTACHED` has been scanned.
    pub done: bool,
    /// Individual rows over [`ENTRY_MAX`] that could not fit one frame.
    pub left_out: u64,
    /// Tests: number of rows extracted in this chunk.
    #[cfg(test)]
    pub rows: usize,
    /// Tests: total changeset payload bytes extracted in this chunk.
    #[cfg(test)]
    pub bytes: usize,
    /// Tests: wall-clock duration of this chunk's read transaction.
    #[cfg(test)]
    pub elapsed: Duration,
}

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
    stream_parts_with_delay(
        store,
        db_path,
        origin,
        chunk_rows,
        part_bytes,
        max_read_tx,
        Duration::ZERO,
        sink,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_parts_with_delay<S: PartSink>(
    store: &Store,
    db_path: Option<&Path>,
    origin: &PeerId,
    chunk_rows: i64,
    part_bytes: usize,
    max_read_tx: Duration,
    per_row_delay: Duration,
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
        per_row_delay,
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

async fn sleep_bounded(
    delay: Duration,
    started: Instant,
    max_read_tx: Duration,
    parts_sent: u64,
) -> anyhow::Result<()> {
    if delay.is_zero() {
        return Ok(());
    }
    let rem = remaining_budget(started, max_read_tx, parts_sent)?;
    if delay >= rem {
        tokio::time::sleep(rem).await;
        return Err(ReadTxExpired {
            elapsed: started.elapsed(),
            parts_sent,
        }
        .into());
    }
    tokio::time::sleep(delay).await;
    Ok(())
}

async fn read_start_seq(tx: &mut ReadTx, store: &Store, origin: &PeerId) -> anyhow::Result<u64> {
    // First SELECT against `main` pins one consistent SQLite WAL read snapshot
    // for both `current_to_seq` and every subsequent table scan.
    // Note: `MAX(seq)` intentionally does NOT filter `orphaned = 0` — it must
    // match `Store::log_head()` (highest committed seq including any orphaned
    // tail) so a peer's cursor reaches `log_head()` and does not re-trigger
    // snapshots when the tail seq is orphaned.
    let is_self = origin.0 == store.engine();
    if is_self {
        let (max_s,): (Option<i64>,) = sqlx::query_as("SELECT MAX(seq) FROM main.session_log")
            .fetch_one(&mut **tx)
            .await?;
        Ok(u64::try_from(max_s.unwrap_or(0))?)
    } else {
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM main.session_cursors WHERE origin = ? AND peer = ''",
        )
        .bind(&origin.0)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(u64::try_from(seq.unwrap_or(0))?)
    }
}

async fn create_temp_table(tx: &mut ReadTx, table: &str) -> anyhow::Result<()> {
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
    Ok(())
}

/// Extract ONE bounded chunk of `origin`'s snapshot inside a dedicated short
/// `BEGIN DEFERRED` read transaction, closing the read transaction
/// synchronously before returning.
pub(crate) async fn extract_chunk(
    store: &Store,
    db_path: Option<&Path>,
    origin: &PeerId,
    cursor: Option<SnapshotCursor>,
    limits: ChunkLimits,
) -> anyhow::Result<ExtractedChunk> {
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
    let res = extract_chunk_inner(&mut tx, store, origin, cursor, started, limits).await;
    let finish_res = tx.finish().await;
    match res {
        #[cfg_attr(not(test), allow(unused_mut))]
        Ok(mut chunk) => {
            finish_res?;
            #[cfg(test)]
            {
                chunk.elapsed = started.elapsed();
            }
            Ok(chunk)
        }
        Err(e) => {
            if let Some(exp) = e.downcast_ref::<ReadTxExpired>() {
                tracing::warn!(
                    "sessions: aborting snapshot chunk of {origin} after {} s: \
                     read-tx exceeded {} s lifetime cap (releasing WAL read mark)",
                    exp.elapsed.as_secs(),
                    limits.max_read_tx.as_secs()
                );
            }
            Err(e)
        }
    }
}

async fn extract_chunk_inner(
    tx: &mut ReadTx,
    store: &Store,
    origin: &PeerId,
    cursor: Option<SnapshotCursor>,
    started: Instant,
    limits: ChunkLimits,
) -> anyhow::Result<ExtractedChunk> {
    let soft_budget = limits
        .chunk_time_budget
        .min(limits.max_read_tx / 2)
        .max(Duration::from_millis(1));
    #[cfg(test)]
    let per_row_delay = limits.per_row_delay;
    #[cfg(not(test))]
    let per_row_delay = Duration::ZERO;

    let initial_cur = match cursor {
        Some(c) => c,
        None => {
            let start_seq = read_start_seq(tx, store, origin).await?;
            let snapshot_id = (uuid::Uuid::new_v4().as_u128() as u64) | 1;
            SnapshotCursor {
                snapshot_id,
                start_seq,
                sessions_max_rowid: 0,
                table_idx: 0,
                last_rowid: 0,
            }
        }
    };
    let mut cur = initial_cur.clone();
    let mut tables_out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut chunk_bytes = 0usize;
    let mut chunk_rows = 0usize;
    let mut left_out = 0u64;
    let mut created_temp: HashSet<&'static str> = HashSet::new();
    let mut snap_sessions_ready = false;

    'tables: while (cur.table_idx as usize) < ATTACHED.len() {
        remaining_budget(started, limits.max_read_tx, 0)?;
        if (!tables_out.is_empty() || cur != initial_cur) && started.elapsed() >= soft_budget {
            break;
        }
        let (table, col) = ATTACHED[cur.table_idx as usize];
        let is_sessions = table == "sessions";
        if !is_sessions && !snap_sessions_ready {
            if cur.sessions_max_rowid <= 0 {
                // Origin owned no sessions when table 0 finished: skip child tables.
                cur.table_idx = u16::try_from(ATTACHED.len())?;
                cur.last_rowid = 0;
                break;
            }
            sqlx::query("CREATE TEMP TABLE _snap_sessions (id TEXT PRIMARY KEY)")
                .execute(&mut **tx)
                .await?;
            sqlx::query(
                "INSERT INTO temp._snap_sessions \
                 SELECT id FROM main.sessions WHERE owner = ? AND rowid <= ?",
            )
            .bind(&origin.0)
            .bind(cur.sessions_max_rowid)
            .execute(&mut **tx)
            .await?;
            snap_sessions_ready = true;
        }

        let filter = if is_sessions {
            "owner = ?".to_owned()
        } else {
            format!("\"{col}\" IN (SELECT id FROM temp._snap_sessions)")
        };
        let mut insert_sql: Option<Arc<CString>> = None;
        let mut delete_sql: Option<Arc<CString>> = None;
        let owner_arg: Option<Arc<str>> = is_sessions.then(|| Arc::from(origin.0.as_str()));

        loop {
            remaining_budget(started, limits.max_read_tx, 0)?;
            if (!tables_out.is_empty() || cur != initial_cur)
                && (chunk_rows >= limits.chunk_max_rows
                    || chunk_bytes >= limits.chunk_bytes
                    || started.elapsed() >= soft_budget)
            {
                break 'tables;
            }
            let remaining_rows =
                i64::try_from(limits.chunk_max_rows.saturating_sub(chunk_rows).max(1))
                    .unwrap_or(i64::MAX);
            let mut page_limit = limits.query_rows.min(remaining_rows).max(1);
            if !per_row_delay.is_zero() {
                page_limit = 1;
            }
            let q = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT rowid FROM main.\"{table}\" WHERE rowid > ? AND {filter} ORDER BY rowid LIMIT {page_limit}"
            )))
            .bind(cur.last_rowid);
            let ids: Vec<i64> = if is_sessions {
                q.bind(&origin.0).fetch_all(&mut **tx).await?
            } else {
                q.fetch_all(&mut **tx).await?
            };
            if ids.is_empty() {
                cur.table_idx += 1;
                cur.last_rowid = 0;
                break;
            }
            if created_temp.insert(table) {
                create_temp_table(tx, table).await?;
            }
            let ins = insert_sql
                .get_or_insert_with(|| {
                    Arc::new(
                        CString::new(format!(
                            "INSERT INTO temp.\"{table}\" SELECT * FROM main.\"{table}\" WHERE rowid BETWEEN ?1 AND ?2 AND {}",
                            if is_sessions {
                                "owner = ?3".to_owned()
                            } else {
                                filter.clone()
                            }
                        ))
                        .expect("valid SQL CString"),
                    )
                })
                .clone();
            let del = delete_sql
                .get_or_insert_with(|| {
                    Arc::new(
                        CString::new(format!("DELETE FROM temp.\"{table}\""))
                            .expect("valid SQL CString"),
                    )
                })
                .clone();

            let mut ranges = vec![(0, ids.len())];
            while let Some((lo, hi)) = ranges.pop() {
                remaining_budget(started, limits.max_read_tx, 0)?;
                let lo_rowid = ids[lo];
                let hi_rowid = ids[hi - 1];
                let ins_c = ins.clone();
                let del_c = del.clone();
                let owner_c = owner_arg.clone();
                let bytes = tx
                    .with_raw_blocking(move |db| {
                        extract_chunk_changeset(
                            db,
                            table,
                            &ins_c,
                            &del_c,
                            lo_rowid,
                            hi_rowid,
                            owner_c.as_deref(),
                        )
                    })
                    .await??;
                if bytes.len() > limits.chunk_bytes && hi - lo > 1 {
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
                    cur.last_rowid = hi_rowid;
                    if is_sessions {
                        cur.sessions_max_rowid = cur.sessions_max_rowid.max(hi_rowid);
                    }
                } else {
                    if !tables_out.is_empty() && chunk_bytes + bytes.len() > limits.chunk_bytes {
                        // Leave `cur.last_rowid` before this sub-range so the next chunk picks it up.
                        break 'tables;
                    }
                    if !bytes.is_empty() {
                        chunk_bytes += bytes.len();
                        tables_out.push((table.to_owned(), bytes));
                    }
                    chunk_rows += hi - lo;
                    cur.last_rowid = hi_rowid;
                    if is_sessions {
                        cur.sessions_max_rowid = cur.sessions_max_rowid.max(hi_rowid);
                    }
                    if !per_row_delay.is_zero() {
                        sleep_bounded(
                            per_row_delay.saturating_mul((hi - lo) as u32),
                            started,
                            limits.max_read_tx,
                            0,
                        )
                        .await?;
                    }
                    if chunk_rows >= limits.chunk_max_rows
                        || chunk_bytes >= limits.chunk_bytes
                        || started.elapsed() >= soft_budget
                    {
                        break 'tables;
                    }
                }
            }
        }
    }

    let done = (cur.table_idx as usize) >= ATTACHED.len();
    Ok(ExtractedChunk {
        next_cursor: cur,
        tables: tables_out,
        done,
        left_out,
        #[cfg(test)]
        rows: chunk_rows,
        #[cfg(test)]
        bytes: chunk_bytes,
        #[cfg(test)]
        elapsed: started.elapsed(),
    })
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
    per_row_delay: Duration,
    sink: &mut S,
) -> anyhow::Result<(u64, u64, u64)> {
    let mut left_out = 0u64;
    let mut parts_sent = 0u64;

    let current_to_seq = read_start_seq(tx, store, origin).await?;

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
        create_temp_table(tx, table).await?;
    }

    let mut part: Vec<(String, Vec<u8>)> = Vec::new();
    let mut part_size = 0usize;
    let page_limit = if !per_row_delay.is_zero() {
        1
    } else {
        chunk_rows
    };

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
                "SELECT rowid FROM main.\"{table}\" WHERE rowid > ? AND {filter} ORDER BY rowid LIMIT {page_limit}"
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
                    if !per_row_delay.is_zero() {
                        sleep_bounded(
                            per_row_delay.saturating_mul((hi - lo) as u32),
                            started,
                            max_read_tx,
                            parts_sent,
                        )
                        .await?;
                    }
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

/// Engine-local (unreplicated) table persisting in-progress chunked-snapshot
/// resume cursors and fenced-session sets across disconnects and restarts.
/// Each row records the `sender` peer that issued `snapshot_id` so the
/// receiver offers a resume cursor only back to that same sender.
const RESUME_TABLE_DDL: &str = "\
CREATE TABLE IF NOT EXISTS session_snapshot_resume (
    origin TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    snapshot_id INTEGER NOT NULL,
    start_seq INTEGER NOT NULL,
    sessions_max_rowid INTEGER NOT NULL,
    table_idx INTEGER NOT NULL,
    last_rowid INTEGER NOT NULL,
    fenced_json TEXT NOT NULL DEFAULT '[]'
)";

async fn ensure_resume_table(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    let cols = table_info(conn, "session_snapshot_resume").await?;
    if !cols.is_empty() && !cols.iter().any(|c| c.name == "sender") {
        // Transient engine-local resume table from before `sender` existed:
        // recreate it so unattributed rows cannot be offered to the wrong peer.
        sqlx::query("DROP TABLE session_snapshot_resume")
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query(RESUME_TABLE_DDL).execute(conn).await?;
    Ok(())
}

/// Read durable in-progress chunked-snapshot resume cursors without taking the
/// store's write lock. When `sender` is `Some(peer)`, only cursors recorded
/// from `peer` are returned (used when building `Msg::Hello` for `peer`).
pub(crate) async fn load_resumes(
    store: &Store,
    db_path: Option<&Path>,
    sender: Option<&PeerId>,
) -> anyhow::Result<Vec<(PeerId, SnapshotCursor)>> {
    let owned_path;
    let path = match db_path {
        Some(p) => p,
        None => {
            owned_path = resolve_db_path(store).await?;
            owned_path.as_path()
        }
    };
    let mut tx = ReadTx::open(path).await?;
    let res: anyhow::Result<Vec<(PeerId, SnapshotCursor)>> = async {
        let cols = table_info(&mut tx, "session_snapshot_resume").await?;
        if cols.is_empty() || !cols.iter().any(|c| c.name == "sender") {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, i64, i64, i64, i64, i64)> = match sender {
            Some(peer) => sqlx::query_as(
                "SELECT origin, snapshot_id, start_seq, sessions_max_rowid, table_idx, last_rowid \
                     FROM main.session_snapshot_resume WHERE sender = ? ORDER BY origin",
            )
            .bind(&peer.0)
            .fetch_all(&mut *tx)
            .await?,
            None => sqlx::query_as(
                "SELECT origin, snapshot_id, start_seq, sessions_max_rowid, table_idx, last_rowid \
                     FROM main.session_snapshot_resume ORDER BY origin",
            )
            .fetch_all(&mut *tx)
            .await?,
        };
        let mut out = Vec::with_capacity(rows.len());
        for (origin, snapshot_id, start_seq, sessions_max_rowid, table_idx, last_rowid) in rows {
            out.push((
                PeerId(origin),
                SnapshotCursor {
                    snapshot_id: snapshot_id as u64,
                    start_seq: u64::try_from(start_seq).unwrap_or(0),
                    sessions_max_rowid,
                    table_idx: u16::try_from(table_idx).unwrap_or(0),
                    last_rowid,
                },
            ));
        }
        Ok(out)
    }
    .await;
    let finish_res = tx.finish().await;
    let out = res?;
    finish_res?;
    Ok(out)
}

/// Delete any durable chunked-snapshot resume record for `origin` (e.g. when
/// explicitly requesting a fresh resnap).
pub(crate) async fn clear_resume(store: &Store, origin: &PeerId) -> anyhow::Result<()> {
    let mut tx = store.begin_apply().await?;
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM main.sqlite_master WHERE type = 'table' AND name = 'session_snapshot_resume'",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_some() {
        sqlx::query("DELETE FROM session_snapshot_resume WHERE origin = ?")
            .bind(&origin.0)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Apply one [`Msg::SnapshotChunk`] atomically with its durable resume cursor
/// (or final cursor advance + resume cleanup when `done` is `true`), offloading
/// blocking SQLite changeset work on multi-threaded runtimes.
///
/// Returns `(applied_flag, applied_sessions)` where `applied_flag` is `true`
/// when this chunk actually applied against a behind cursor (`false` when the
/// local cursor already reached `next_cursor.start_seq`).
pub(crate) async fn apply_chunk_offloaded(
    store: &Store,
    sender: &PeerId,
    origin: &PeerId,
    next_cursor: &SnapshotCursor,
    tables: &[(String, Vec<u8>)],
    done: bool,
) -> anyhow::Result<(bool, Vec<AppliedSession>)> {
    apply_chunk_inner(store, sender, origin, next_cursor, tables, done, true).await
}

async fn apply_chunk_inner(
    store: &Store,
    sender: &PeerId,
    origin: &PeerId,
    next_cursor: &SnapshotCursor,
    tables: &[(String, Vec<u8>)],
    done: bool,
    offload: bool,
) -> anyhow::Result<(bool, Vec<AppliedSession>)> {
    let mut tx = store.begin_apply().await?;
    ensure_resume_table(&mut tx).await?;

    let existing_cursor: Option<i64> =
        sqlx::query_scalar("SELECT seq FROM session_cursors WHERE origin = ? AND peer = ''")
            .bind(&origin.0)
            .fetch_optional(&mut *tx)
            .await?;
    let behind =
        existing_cursor.is_none_or(|c| u64::try_from(c).unwrap_or(0) < next_cursor.start_seq);
    if !behind {
        sqlx::query("DELETE FROM session_snapshot_resume WHERE origin = ?")
            .bind(&origin.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tokio::task::yield_now().await;
        return Ok((false, Vec::new()));
    }

    let existing_resume: Option<(String, i64, String)> = sqlx::query_as(
        "SELECT sender, snapshot_id, fenced_json FROM session_snapshot_resume WHERE origin = ?",
    )
    .bind(&origin.0)
    .fetch_optional(&mut *tx)
    .await?;
    let mut fenced: HashSet<String> = match existing_resume {
        Some((saved_sender, sid, json))
            if saved_sender == sender.0 && (sid as u64) == next_cursor.snapshot_id =>
        {
            serde_json::from_str::<Vec<String>>(&json)
                .unwrap_or_default()
                .into_iter()
                .collect()
        }
        _ => HashSet::new(),
    };

    let mut applied = Vec::new();
    let mut schemas: HashMap<String, Vec<Column>> = HashMap::new();
    let mut cached_fences: Option<HashMap<String, (u32, String)>> = None;

    for (table, changeset) in tables {
        let Some((_, col)) = ATTACHED.iter().find(|(t, _)| *t == table) else {
            anyhow::bail!("snapshot chunk names an unreplicated table {table}");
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
            let bytes = if fenced.is_empty() {
                Cow::Borrowed(changeset.as_slice())
            } else {
                Cow::Owned(run_sqlite_blocking(
                    offload && changeset.len() >= BLOCKING_SCAN_MIN,
                    || filter(changeset, idx, &fenced),
                )?)
            };
            if !bytes.is_empty() {
                let skipped = apply_changeset(&mut tx, &bytes, offload).await?;
                crate::apply::warn_skipped(origin, None, &skipped);
                sqlx::query(
                    "INSERT INTO session_epochs (session_id, epoch, owner) \
                     SELECT id, epoch, owner FROM sessions WHERE owner = ? \
                     ON CONFLICT(session_id) DO UPDATE SET epoch = excluded.epoch, owner = excluded.owner \
                     WHERE excluded.epoch > session_epochs.epoch",
                )
                .bind(&origin.0)
                .execute(&mut *tx)
                .await?;
                cached_fences = None;
            }
        } else {
            let local = match &cached_fences {
                Some(m) => m,
                None => {
                    let m = local_fences(&mut tx).await?;
                    cached_fences.insert(m)
                }
            };
            // Drop rows for sessions fenced in table 0 OR currently owned by
            // another engine locally (e.g. taken at a higher epoch mid-snapshot).
            let mut effective_fenced = fenced.clone();
            for (id, (_e, own)) in local {
                if !own.is_empty() && own != &origin.0 {
                    effective_fenced.insert(id.clone());
                }
            }
            let bytes = if effective_fenced.is_empty() {
                Cow::Borrowed(changeset.as_slice())
            } else {
                Cow::Owned(run_sqlite_blocking(
                    offload && changeset.len() >= BLOCKING_SCAN_MIN,
                    || filter(changeset, idx, &effective_fenced),
                )?)
            };
            if !bytes.is_empty() {
                let skipped = apply_changeset(&mut tx, &bytes, offload).await?;
                crate::apply::warn_skipped(origin, None, &skipped);
            }
        }
    }

    if done {
        let seq = i64::try_from(next_cursor.start_seq)?;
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
        sqlx::query("DELETE FROM session_snapshot_resume WHERE origin = ?")
            .bind(&origin.0)
            .execute(&mut *tx)
            .await?;
    } else {
        let mut fenced_vec: Vec<&String> = fenced.iter().collect();
        fenced_vec.sort();
        let fenced_json = serde_json::to_string(&fenced_vec)?;
        sqlx::query(
            "INSERT INTO session_snapshot_resume \
             (origin, sender, snapshot_id, start_seq, sessions_max_rowid, table_idx, last_rowid, fenced_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(origin) DO UPDATE SET \
               sender = excluded.sender, \
               snapshot_id = excluded.snapshot_id, \
               start_seq = excluded.start_seq, \
               sessions_max_rowid = excluded.sessions_max_rowid, \
               table_idx = excluded.table_idx, \
               last_rowid = excluded.last_rowid, \
               fenced_json = excluded.fenced_json",
        )
        .bind(&origin.0)
        .bind(&sender.0)
        .bind(next_cursor.snapshot_id as i64)
        .bind(i64::try_from(next_cursor.start_seq)?)
        .bind(next_cursor.sessions_max_rowid)
        .bind(i64::from(next_cursor.table_idx))
        .bind(next_cursor.last_rowid)
        .bind(&fenced_json)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    tokio::task::yield_now().await;
    Ok((true, applied))
}

/// `max(session_epochs, sessions row)` per session with its owner, as
/// `Store::fence` sees it.
async fn local_fences(
    conn: &mut SqliteConnection,
) -> anyhow::Result<HashMap<String, (u32, String)>> {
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
