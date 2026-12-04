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
//! parts. The read transaction is rolled back and closed synchronously when
//! done.
//!
//! Resumable snapshots: each non-empty [`Msg::Snapshot`] part carries an
//! optional backward-compatible [`SnapshotCursor`] trailer `(table_idx,
//! last_rowid)`. If the stream breaks mid-snapshot, the receiver advertises
//! its last committed [`SnapshotCheckpoint`] in the next [`Msg::Hello`]
//! trailer and the sender resumes from that rowid instead of restarting from
//! table 0, rowid 0 (whenever `session_log` still covers `base_seq + 1..` so
//! concurrent writes replay cleanly afterward).
//!
//! Apply: every entry through `sqlite3changeset_apply` (using
//! `tokio::task::block_in_place` on multi-threaded runtimes so async workers
//! and QUIC keepalives are never starved) with the incoming row winning,
//! except rows of a session whose local fence epoch is higher than the
//! snapshot's `sessions` row says — those records are dropped through a
//! `sqlite3changegroup`. A snapshot travels as [`Msg::Snapshot`] parts
//! followed by an empty terminator; the cursor moves on the terminator only.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::time::Duration;

use agent::store::{ATTACHED, Store};
use anyhow::Context as _;
use libsqlite3_sys as ffi;
use replica::PeerId;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection as _, Row as _, SqliteConnection};

use crate::apply::apply_changeset;
use crate::types::{MAX_FRAME, Msg, SnapshotCheckpoint, SnapshotCursor};

/// Dedicated `BEGIN DEFERRED` read connection opened directly against the
/// store's WAL database file. Never touches `Store::write` or `Store::read`,
/// and closes synchronously on [`Self::finish`] so `TEMP` tables and WAL read
/// marks vanish immediately.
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

    async fn with_raw<R>(
        &mut self,
        f: impl FnOnce(NonNull<ffi::sqlite3>) -> R,
    ) -> anyhow::Result<R> {
        let mut handle = self.deref_mut().lock_handle().await?;
        Ok(f(handle.as_raw_handle()))
    }

    /// Run `f` with the raw `sqlite3*` on a blocking thread so changeset
    /// serialization never starves tokio async workers. Moves the owned
    /// connection into the blocking task so future cancellation stays safe.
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
/// Changesets at or above this size offload `scan_sessions`/`filter` FFI work
/// to `tokio::task::spawn_blocking`.
const BLOCKING_SCAN_MIN: usize = 32 * 1024;

/// One applied `sessions` record: id, owner, epoch, and the local fence
/// `(epoch, owner)` before it — `None` when the session was unknown here.
/// A snapshot that raises the epoch of a session this engine owned must
/// demote it like a log row does (68 §4.3; 139 T3: a partitioned owner
/// re-syncing from a pruned outbox).
pub type AppliedSession = (String, String, u32, Option<(u32, String)>);

/// Summary returned by [`stream_parts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamReport {
    /// Log position the emitted snapshot is current to (equals the checkpoint's
    /// `base_seq` when resumed, or the WAL snapshot's `head_seq` otherwise).
    pub current_to_seq: u64,
    /// Log head observed in the read snapshot (`>= current_to_seq`). When
    /// `current_to_seq < head_seq` for our own origin, the caller immediately
    /// ships `session_log` rows `(current_to_seq + 1)..=head_seq`.
    pub head_seq: u64,
    /// Individual rows exceeding [`ENTRY_MAX`] that could not fit one frame.
    pub left_out: u64,
    /// Non-empty parts emitted (excluding the empty terminator).
    pub parts_sent: u64,
    /// `true` when the snapshot resumed from the peer's checkpoint.
    pub resumed: bool,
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
/// Runs inside a single `Store::begin_read()` transaction (never holding the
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
    let report = stream_parts(store, origin, None, &mut collect).await?;
    let snapshot = Msg::Snapshot {
        origin: origin.clone(),
        current_to_seq: report.current_to_seq,
        tables: collect.0,
        resume: None,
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
    resume: Option<&SnapshotCheckpoint>,
    sink: &mut S,
) -> anyhow::Result<StreamReport> {
    stream_parts_with_limits(store, None, origin, resume, CHUNK_ROWS, PART_BYTES, sink).await
}

/// [`stream_parts`] with an optional pre-known database file path and explicit
/// chunk/part limits (exposed for `sync` and tests).
pub(crate) async fn stream_parts_with_limits<S: PartSink>(
    store: &Store,
    db_path: Option<&Path>,
    origin: &PeerId,
    resume: Option<&SnapshotCheckpoint>,
    chunk_rows: i64,
    part_bytes: usize,
    sink: &mut S,
) -> anyhow::Result<StreamReport> {
    let mut left_out = 0u64;
    let mut parts_sent = 0u64;
    let owned_path;
    let path = match db_path {
        Some(p) => p,
        None => {
            owned_path = resolve_db_path(store).await?;
            owned_path.as_path()
        }
    };
    let mut tx = ReadTx::open(path).await?;

    // First SELECT against `main` pins one consistent SQLite WAL read snapshot
    // for both `head_seq`/`min_log_seq` and every subsequent table scan.
    let is_self = origin.0 == store.engine();
    let (head_seq, min_log_seq) = if is_self {
        let (min_s, max_s): (Option<i64>, Option<i64>) =
            sqlx::query_as("SELECT MIN(seq), MAX(seq) FROM main.session_log")
                .fetch_one(&mut *tx)
                .await?;
        (
            u64::try_from(max_s.unwrap_or(0))?,
            min_s.map(|s| u64::try_from(s).unwrap_or(0)),
        )
    } else {
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM main.session_cursors WHERE origin = ? AND peer = ''",
        )
        .bind(&origin.0)
        .fetch_optional(&mut *tx)
        .await?;
        (u64::try_from(seq.unwrap_or(0))?, None)
    };

    let (current_to_seq, start_table, start_rowid, resumed) =
        resolve_resume(is_self, head_seq, min_log_seq, resume);

    // Materialize the owned session ids once into `temp` so every child table
    // chunk probes an indexed in-memory PK instead of rescanning `main.sessions`.
    sqlx::query("CREATE TEMP TABLE _snap_sessions (id TEXT PRIMARY KEY)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO temp._snap_sessions SELECT id FROM main.sessions WHERE owner = ?")
        .bind(&origin.0)
        .execute(&mut *tx)
        .await?;

    for (table, _) in &ATTACHED[start_table..] {
        let cols = table_info(&mut tx, table).await?;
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
        .execute(&mut *tx)
        .await?;
    }

    let mut part: Vec<(String, Vec<u8>)> = Vec::new();
    let mut part_size = 0usize;
    let mut part_cursor: Option<SnapshotCursor> = None;

    for (offset, &(table, col)) in ATTACHED[start_table..].iter().enumerate() {
        let table_idx = start_table + offset;
        let table_idx_u16 = u16::try_from(table_idx)?;
        let is_sessions = table == "sessions";
        let filter = if is_sessions {
            "owner = ?".to_owned()
        } else {
            format!("\"{col}\" IN (SELECT id FROM temp._snap_sessions)")
        };
        let mut last: i64 = if table_idx == start_table {
            start_rowid
        } else {
            0
        };
        loop {
            let q = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT rowid FROM main.\"{table}\" WHERE rowid > ? AND {filter} ORDER BY rowid LIMIT {chunk_rows}"
            )))
            .bind(last);
            let ids: Vec<i64> = if is_sessions {
                q.bind(&origin.0).fetch_all(&mut *tx).await?
            } else {
                q.fetch_all(&mut *tx).await?
            };
            let Some(&end) = ids.last() else {
                break;
            };
            // A chunk over one part is halved until it fits; a single row over
            // one frame cannot travel at all and is left out, loudly.
            // Pushing (mid, hi) before (lo, mid) visits ranges in ascending rowid
            // order so `SnapshotCursor` advances monotonically.
            let mut ranges = vec![(0, ids.len())];
            while let Some((lo, hi)) = ranges.pop() {
                let scratch = tx
                    .with_raw(|db| unsafe { Scratch::create(db, table) })
                    .await??;
                let ins = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO temp.\"{table}\" SELECT * FROM main.\"{table}\" WHERE rowid BETWEEN ? AND ? AND {filter}"
                )))
                .bind(ids[lo])
                .bind(ids[hi - 1]);
                if is_sessions {
                    ins.bind(&origin.0).execute(&mut *tx).await?;
                } else {
                    ins.execute(&mut *tx).await?;
                }
                let bytes = tx
                    .with_raw_blocking(move |_db| {
                        let out = scratch.changeset();
                        drop(scratch);
                        out
                    })
                    .await??;
                sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM temp.\"{table}\"")))
                    .execute(&mut *tx)
                    .await?;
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
                            resume: part_cursor.take(),
                        };
                        part_size = 0;
                        sink.send_part(msg).await?;
                        parts_sent += 1;
                        tokio::task::yield_now().await;
                    }
                    part_size += bytes.len();
                    part.push((table.to_owned(), bytes));
                    part_cursor = Some(SnapshotCursor {
                        table_idx: table_idx_u16,
                        last_rowid: ids[hi - 1],
                    });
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
            resume: part_cursor.take(),
        };
        sink.send_part(msg).await?;
        parts_sent += 1;
    }

    // Release the WAL read mark synchronously before sending the terminator.
    tx.finish().await?;

    sink.send_part(Msg::Snapshot {
        origin: origin.clone(),
        current_to_seq,
        tables: Vec::new(),
        resume: None,
    })
    .await?;

    Ok(StreamReport {
        current_to_seq,
        head_seq,
        left_out,
        parts_sent,
        resumed,
    })
}

/// Decide whether a peer's [`SnapshotCheckpoint`] can be resumed safely on
/// this WAL snapshot (`head_seq`, `min_log_seq`).
fn resolve_resume(
    is_self: bool,
    head_seq: u64,
    min_log_seq: Option<u64>,
    resume: Option<&SnapshotCheckpoint>,
) -> (u64, usize, i64, bool) {
    let Some(cp) = resume else {
        return (head_seq, 0, 0, false);
    };
    let idx = usize::from(cp.table_idx);
    if idx >= ATTACHED.len() || cp.last_rowid < 0 {
        return (head_seq, 0, 0, false);
    }
    if is_self {
        let log_covers = cp.base_seq == head_seq
            || (cp.base_seq < head_seq && min_log_seq.is_some_and(|m| m <= cp.base_seq + 1));
        if !log_covers {
            return (head_seq, 0, 0, false);
        }
        // `pty_screens` has a foreign key to `jobs`: if new writes landed
        // after `base_seq`, step back to `jobs` rather than starting inside
        // `pty_screens` where a newer `jobs` row might not be applied until
        // the post-snapshot log delta replays.
        let jobs_idx = ATTACHED.iter().position(|(t, _)| *t == "jobs");
        let pty_idx = ATTACHED.iter().position(|(t, _)| *t == "pty_screens");
        if cp.base_seq < head_seq
            && let (Some(j), Some(p)) = (jobs_idx, pty_idx)
            && idx > j
            && idx <= p
        {
            return (cp.base_seq, j, 0, true);
        }
        (cp.base_seq, idx, cp.last_rowid, true)
    } else if cp.base_seq == head_seq {
        (head_seq, idx, cp.last_rowid, true)
    } else {
        (head_seq, 0, 0, false)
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
        ..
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
                resume: None,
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
            resume: None,
        });
    }
    parts.push(Msg::Snapshot {
        origin,
        current_to_seq,
        tables: Vec::new(),
        resume: None,
    });
    parts
}

/// Refresh `fenced` against current local fences when resuming a snapshot
/// across a reconnect: if a session applied in an earlier stream was taken
/// locally while disconnected, its remaining child rows must be filtered out.
pub(crate) async fn refresh_fenced(
    store: &Store,
    db_path: Option<&Path>,
    sessions: &[AppliedSession],
    fenced: &mut HashSet<String>,
) -> anyhow::Result<()> {
    if sessions.is_empty() {
        return Ok(());
    }
    let owned_path;
    let path = match db_path {
        Some(p) => p,
        None => {
            owned_path = resolve_db_path(store).await?;
            owned_path.as_path()
        }
    };
    let mut tx = ReadTx::open(path).await?;
    let local = local_fences(&mut tx).await?;
    tx.finish().await?;
    for (id, _own, ep, _before) in sessions {
        if local.get(id).is_some_and(|(e, _)| *e > *ep) {
            fenced.insert(id.clone());
        }
    }
    Ok(())
}

/// Apply one part. `fenced` accumulates the sessions this snapshot may not
/// touch (their `sessions` record came in an earlier part); `move_cursor`
/// jumps `(origin, "")` to `current_to_seq` (never backwards) and raises the
/// fence of every session the snapshot owns. Returns the `sessions` records
/// applied by this part.
pub async fn apply(
    store: &Store,
    part: &Msg,
    fenced: &mut HashSet<String>,
    move_cursor: bool,
) -> anyhow::Result<Vec<AppliedSession>> {
    let Msg::Snapshot {
        origin,
        current_to_seq,
        tables,
        ..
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
            let scanned = if changeset.len() >= BLOCKING_SCAN_MIN {
                let buf = changeset.clone();
                tokio::task::spawn_blocking(move || scan_sessions(&buf, idx, owner_idx, epoch_idx))
                    .await??
            } else {
                scan_sessions(changeset, idx, owner_idx, epoch_idx)?
            };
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
        } else if changeset.len() >= BLOCKING_SCAN_MIN {
            let buf = changeset.clone();
            let fset = fenced.clone();
            let filtered =
                tokio::task::spawn_blocking(move || filter(&buf, idx, &fset)).await??;
            Cow::Owned(filtered)
        } else {
            Cow::Owned(filter(changeset, idx, fenced)?)
        };
        if !bytes.is_empty() {
            let skipped = apply_changeset(&mut tx, &bytes).await?;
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

/// A `sqlite3session` on the `temp` database watching one table. `Send`
/// because it only lives while its dedicated read connection is exclusively
/// owned by the snapshot transaction that created it.
struct Scratch(NonNull<ffi::sqlite3_session>);

unsafe impl Send for Scratch {}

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
