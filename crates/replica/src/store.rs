//! `<data_dir>/replica.sqlite`: sync bookkeeping — the outbox of every batch
//! held (own and relayed), per-column shadow clocks, tombstones, this
//! replica's identity and HLC. Replicated rows never live here; they stay in
//! the owning plugin's file.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row as _, SqliteConnection, SqliteExecutor};

use crate::types::{Hlc, PeerId};

/// Handle to `<data_dir>/replica.sqlite`. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Open or create the file and run the migrations.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5))
            .pragma("temp_store", "MEMORY")
            .pragma("cache_size", "-32000")
            .pragma("mmap_size", "67108864")
            .pragma("journal_size_limit", "33554432")
            .pragma("auto_vacuum", "INCREMENTAL");
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("replica", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run migrations")?;
        if let Err(e) =
            platform::startup::ensure_incremental_auto_vacuum(&pool, path, "replica").await
        {
            tracing::warn!("replica: auto_vacuum migration failed: {e:#}; continuing");
        }
        Ok(Self { pool })
    }

    /// The underlying pool, for the sync engine.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// This replica's origin id, generated (uuid v7) on first call.
    pub async fn identity(&self) -> anyhow::Result<PeerId> {
        if let Some(row) = sqlx::query("SELECT peer FROM identity WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?
        {
            return Ok(PeerId(row.get(0)));
        }
        let id = uuid::Uuid::now_v7().to_string();
        sqlx::query("INSERT OR IGNORE INTO identity (id, peer) VALUES (1, ?)")
            .bind(&id)
            .execute(&self.pool)
            .await?;
        // Another connection may have won the race: read back.
        let row = sqlx::query("SELECT peer FROM identity WHERE id = 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(PeerId(row.get(0)))
    }

    /// `(wall_ms, counter)` persisted by [`save_clock`]; zero if never.
    pub async fn load_clock(&self) -> anyhow::Result<(u64, u32)> {
        let row = sqlx::query("SELECT wall_ms, counter FROM clock WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| (r.get::<i64, _>(0) as u64, r.get::<i64, _>(1) as u32))
            .unwrap_or_default())
    }

    /// Highest `seq` held per origin: what this engine has, for `Hello`.
    pub async fn version_vector(&self) -> anyhow::Result<HashMap<PeerId, u64>> {
        let rows = sqlx::query("SELECT origin, MAX(seq) FROM outbox GROUP BY origin")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| (PeerId(r.get(0)), r.get::<i64, _>(1) as u64))
            .collect())
    }

    /// Lowest `seq` still held of `origin`, `None` when nothing is; anything below was pruned.
    pub async fn oldest_seq(&self, origin: &PeerId) -> anyhow::Result<Option<u64>> {
        let row = sqlx::query("SELECT MIN(seq) FROM outbox WHERE origin = ?")
            .bind(&origin.0)
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get::<Option<i64>, _>(0).map(|s| s as u64))
    }

    /// Encoded batches of `origin` with `seq > after`, in order.
    pub async fn batches_after(&self, origin: &PeerId, after: u64) -> anyhow::Result<Vec<Vec<u8>>> {
        let rows =
            sqlx::query("SELECT batch FROM outbox WHERE origin = ? AND seq > ? ORDER BY seq")
                .bind(&origin.0)
                .bind(after as i64)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|r| r.get(0)).collect())
    }

    /// Whether `(origin, seq)` was already applied (or produced) here.
    pub async fn has_batch(&self, origin: &PeerId, seq: u64) -> anyhow::Result<bool> {
        Ok(
            sqlx::query("SELECT 1 FROM outbox WHERE origin = ? AND seq = ?")
                .bind(&origin.0)
                .bind(seq as i64)
                .fetch_optional(&self.pool)
                .await?
                .is_some(),
        )
    }

    /// Load every persisted remote peer version vector and its last-seen timestamp.
    pub async fn load_peer_vv(
        &self,
    ) -> anyhow::Result<HashMap<PeerId, (HashMap<PeerId, u64>, u64)>> {
        let rows: Vec<(String, String, i64, i64)> =
            sqlx::query_as("SELECT peer, origin, seq, last_seen_ms FROM peer_vv")
                .fetch_all(&self.pool)
                .await?;
        let mut out: HashMap<PeerId, (HashMap<PeerId, u64>, u64)> = HashMap::new();
        for (peer, origin, seq, last_seen_ms) in rows {
            let entry = out
                .entry(PeerId(peer))
                .or_insert_with(|| (HashMap::new(), 0));
            if !origin.is_empty() {
                entry.0.insert(PeerId(origin), seq.max(0) as u64);
            }
            entry.1 = entry.1.max(last_seen_ms.max(0) as u64);
        }
        Ok(out)
    }

    /// Replace the persisted version vector of `peer` with `vv` (authoritative on `Hello`).
    pub async fn save_peer_vv(
        &self,
        peer: &PeerId,
        vv: &HashMap<PeerId, u64>,
        last_seen_ms: u64,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM peer_vv WHERE peer = ?")
            .bind(&peer.0)
            .execute(&mut *tx)
            .await?;
        if vv.is_empty() {
            sqlx::query(
                "INSERT INTO peer_vv (peer, origin, seq, last_seen_ms) VALUES (?, '', 0, ?)",
            )
            .bind(&peer.0)
            .bind(last_seen_ms as i64)
            .execute(&mut *tx)
            .await?;
        } else {
            for (origin, seq) in vv {
                sqlx::query(
                    "INSERT INTO peer_vv (peer, origin, seq, last_seen_ms) VALUES (?, ?, ?, ?)",
                )
                .bind(&peer.0)
                .bind(&origin.0)
                .bind(*seq as i64)
                .bind(last_seen_ms as i64)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Advance one `(peer, origin)` seq and `last_seen_ms` in `peer_vv`.
    pub async fn upsert_peer_vv_entry(
        &self,
        peer: &PeerId,
        origin: &PeerId,
        seq: u64,
        last_seen_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO peer_vv (peer, origin, seq, last_seen_ms) VALUES (?, ?, ?, ?)
             ON CONFLICT (peer, origin) DO UPDATE SET
                 seq = max(peer_vv.seq, excluded.seq),
                 last_seen_ms = max(peer_vv.last_seen_ms, excluded.last_seen_ms)",
        )
        .bind(&peer.0)
        .bind(&origin.0)
        .bind(seq as i64)
        .bind(last_seen_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Load each remote peer's highest negotiated replication protocol version.
    pub async fn load_peer_protos(&self) -> anyhow::Result<HashMap<PeerId, u8>> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT peer, protocol FROM peer_proto")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(peer, proto)| (PeerId(peer), proto.clamp(0, u8::MAX as i64) as u8))
            .collect())
    }

    /// Persist `peer`'s highest negotiated replication protocol version.
    pub async fn record_peer_proto(&self, peer: &PeerId, protocol: u8) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO peer_proto (peer, protocol) VALUES (?, ?)
             ON CONFLICT (peer) DO UPDATE SET protocol = max(peer_proto.protocol, excluded.protocol)",
        )
        .bind(&peer.0)
        .bind(i64::from(protocol))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Next synthetic sequence number for `'__repair__'` entries in `parked` and
    /// `skewed`, seeded above any persisted row so restarts never collide on
    /// `INSERT OR IGNORE`.
    pub async fn next_repair_seq(&self) -> anyhow::Result<u64> {
        let parked_max: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) FROM parked WHERE origin = '__repair__'",
        )
        .fetch_one(&self.pool)
        .await?;
        let skewed_max: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) FROM skewed WHERE origin = '__repair__'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok((parked_max.max(skewed_max).max(0) as u64) + 1)
    }

    /// Run periodic WAL checkpoint, incremental vacuum, and query planner optimization.
    pub async fn maintain_pragmas(&self) -> anyhow::Result<()> {
        sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&self.pool)
            .await?;
        sqlx::query("PRAGMA incremental_vacuum(500)")
            .execute(&self.pool)
            .await?;
        sqlx::query("PRAGMA optimize").execute(&self.pool).await?;
        Ok(())
    }
}

/// Remember the clock so a restart never stamps below an earlier write.
pub(crate) async fn save_clock(
    exec: impl SqliteExecutor<'_>,
    wall_ms: u64,
    counter: u32,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO clock (id, wall_ms, counter) VALUES (1, ?, ?)
         ON CONFLICT (id) DO UPDATE SET wall_ms = excluded.wall_ms, counter = excluded.counter",
    )
    .bind(wall_ms as i64)
    .bind(i64::from(counter))
    .execute(exec)
    .await?;
    Ok(())
}

/// Insert one encoded batch; a duplicate `(origin, seq)` is ignored.
pub(crate) async fn insert_batch(
    exec: impl SqliteExecutor<'_>,
    origin: &PeerId,
    seq: u64,
    bytes: &[u8],
) -> anyhow::Result<()> {
    sqlx::query("INSERT OR IGNORE INTO outbox (origin, seq, batch) VALUES (?, ?, ?)")
        .bind(&origin.0)
        .bind(seq as i64)
        .bind(bytes)
        .execute(exec)
        .await?;
    Ok(())
}

/// Shadow clocks of every column of one row.
pub(crate) async fn col_clocks(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
) -> anyhow::Result<HashMap<String, Hlc>> {
    let rows =
        sqlx::query("SELECT column_name, hlc FROM col_clock WHERE table_name = ? AND pk = ?")
            .bind(table)
            .bind(pk)
            .fetch_all(&mut *conn)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r.get(0), Hlc::parse(r.get::<&str, _>(1))?)))
        .collect())
}

/// Record the clock of a column write (newer replaces older; the caller
/// already compared).
pub(crate) async fn set_col_clock(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
    column: &str,
    hlc: &Hlc,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO col_clock (table_name, pk, column_name, hlc) VALUES (?, ?, ?, ?)
         ON CONFLICT (table_name, pk, column_name) DO UPDATE SET hlc = excluded.hlc",
    )
    .bind(table)
    .bind(pk)
    .bind(column)
    .bind(hlc.to_text())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The row's tombstone clock, if it was deleted.
pub(crate) async fn tombstone(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
) -> anyhow::Result<Option<Hlc>> {
    let row = sqlx::query("SELECT hlc FROM tombstone WHERE table_name = ? AND pk = ?")
        .bind(table)
        .bind(pk)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.and_then(|r| Hlc::parse(r.get::<&str, _>(0))))
}

/// The row died at `hlc`: drop its column clocks, remember the tombstone.
pub(crate) async fn bury(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
    hlc: &Hlc,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM col_clock WHERE table_name = ? AND pk = ?")
        .bind(table)
        .bind(pk)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO tombstone (table_name, pk, hlc) VALUES (?, ?, ?)
         ON CONFLICT (table_name, pk) DO UPDATE SET hlc = excluded.hlc",
    )
    .bind(table)
    .bind(pk)
    .bind(hlc.to_text())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The row came back: forget the tombstone.
pub(crate) async fn unbury(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM tombstone WHERE table_name = ? AND pk = ?")
        .bind(table)
        .bind(pk)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// One parked future-skewed batch loaded from `skewed`.
pub(crate) struct SkewedRow {
    pub(crate) origin: String,
    pub(crate) seq: i64,
    pub(crate) batch: Vec<u8>,
}

/// Persist a future-skewed batch without recording it in `outbox`.
/// Uses `INSERT OR IGNORE` so resends of an already-parked `(origin, seq)`
/// keep the original `parked_at` timestamp for TTL expiry.
pub(crate) async fn park_skewed(
    conn: &mut SqliteConnection,
    origin: &PeerId,
    seq: u64,
    max_wall_ms: u64,
    batch_bytes: &[u8],
    parked_at: u64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO skewed (origin, seq, max_wall_ms, batch, parked_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&origin.0)
    .bind(i64::try_from(seq)?)
    .bind(i64::try_from(max_wall_ms)?)
    .bind(batch_bytes)
    .bind(i64::try_from(parked_at)?)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Expire skewed batches older than `ttl_ms` and keep at most `max_per_origin`
/// per origin (oldest `seq` dropped first). Returns `(expired, over_cap)`.
pub(crate) async fn bound_skewed(
    conn: &mut SqliteConnection,
    origin: &PeerId,
    now_ms: u64,
    ttl_ms: u64,
    max_per_origin: i64,
) -> anyhow::Result<(u64, u64)> {
    let cutoff = i64::try_from(now_ms.saturating_sub(ttl_ms))?;
    let expired = sqlx::query("DELETE FROM skewed WHERE parked_at < ?")
        .bind(cutoff)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let over = sqlx::query(
        "DELETE FROM skewed WHERE origin = ?1 AND seq IN \
         (SELECT seq FROM skewed WHERE origin = ?1 ORDER BY seq DESC LIMIT -1 OFFSET ?2)",
    )
    .bind(&origin.0)
    .bind(max_per_origin)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok((expired, over))
}

/// Expire skewed batches older than `ttl_ms`.
pub(crate) async fn expire_skewed(
    pool: &SqlitePool,
    now_ms: u64,
    ttl_ms: u64,
) -> anyhow::Result<u64> {
    let cutoff = i64::try_from(now_ms.saturating_sub(ttl_ms))?;
    Ok(sqlx::query("DELETE FROM skewed WHERE parked_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await?
        .rows_affected())
}

/// Skewed batches whose `max_wall_ms` is now within `max_allowed_wall_ms`,
/// ordered by `(origin, seq)` so earlier batches apply first.
pub(crate) async fn ready_skewed(
    pool: &SqlitePool,
    max_allowed_wall_ms: u64,
) -> anyhow::Result<Vec<SkewedRow>> {
    let rows = sqlx::query(
        "SELECT origin, seq, batch FROM skewed WHERE max_wall_ms <= ? ORDER BY origin, seq",
    )
    .bind(i64::try_from(max_allowed_wall_ms)?)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SkewedRow {
            origin: r.get(0),
            seq: r.get(1),
            batch: r.get(2),
        })
        .collect())
}

/// Delete one entry from `skewed`.
pub(crate) async fn delete_skewed(
    exec: impl SqliteExecutor<'_>,
    origin: &str,
    seq: i64,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM skewed WHERE origin = ? AND seq = ?")
        .bind(origin)
        .bind(seq)
        .execute(exec)
        .await?;
    Ok(())
}

/// Whether `skewed` holds any rows at all.
pub(crate) async fn has_any_skewed(pool: &SqlitePool) -> anyhow::Result<bool> {
    Ok(sqlx::query("SELECT 1 FROM skewed LIMIT 1")
        .fetch_optional(pool)
        .await?
        .is_some())
}

/// One stashed unknown-column write loaded from `stash`.
pub(crate) struct StashRow {
    pub(crate) pk: String,
    pub(crate) column_name: String,
    pub(crate) hlc: String,
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) stashed_at: i64,
}

/// Stash an unknown column write, keeping only the highest HLC per
/// `(table_name, pk, column_name)`.
pub(crate) async fn stash_put(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
    column: &str,
    hlc: &Hlc,
    value: Option<&[u8]>,
    stashed_at: u64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO stash (table_name, pk, column_name, hlc, value, stashed_at) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT (table_name, pk, column_name) DO UPDATE SET \
             hlc        = excluded.hlc, \
             value      = excluded.value, \
             stashed_at = excluded.stashed_at \
         WHERE excluded.hlc > stash.hlc",
    )
    .bind(table)
    .bind(pk)
    .bind(column)
    .bind(hlc.to_text())
    .bind(value)
    .bind(i64::try_from(stashed_at)?)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Expire stashed entries older than `ttl_ms` and enforce the global `max_rows`
/// cap (dropping oldest by `stashed_at ASC, hlc ASC`). Returns `(expired, over_cap)`.
pub(crate) async fn bound_stash(
    conn: &mut SqliteConnection,
    now_ms: u64,
    ttl_ms: u64,
    max_rows: i64,
) -> anyhow::Result<(u64, u64)> {
    let cutoff = i64::try_from(now_ms.saturating_sub(ttl_ms))?;
    let expired = sqlx::query("DELETE FROM stash WHERE stashed_at < ?")
        .bind(cutoff)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM stash")
        .fetch_one(&mut *conn)
        .await?;
    let over = if total > max_rows {
        let excess = total - max_rows;
        sqlx::query(
            "DELETE FROM stash WHERE rowid IN \
             (SELECT rowid FROM stash ORDER BY stashed_at ASC, hlc ASC LIMIT ?)",
        )
        .bind(excess)
        .execute(&mut *conn)
        .await?
        .rows_affected()
    } else {
        0
    };
    Ok((expired, over))
}

/// All stashed unknown-column entries for `table`.
pub(crate) async fn stash_for_table(
    pool: &SqlitePool,
    table: &str,
) -> anyhow::Result<Vec<StashRow>> {
    let rows = sqlx::query(
        "SELECT pk, column_name, hlc, value, stashed_at FROM stash \
         WHERE table_name = ? ORDER BY pk, column_name",
    )
    .bind(table)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| StashRow {
            pk: r.get(0),
            column_name: r.get(1),
            hlc: r.get(2),
            value: r.get(3),
            stashed_at: r.get(4),
        })
        .collect())
}

/// Delete one replayed or invalid entry from `stash`.
pub(crate) async fn stash_delete(
    conn: &mut SqliteConnection,
    table: &str,
    pk: &str,
    column: &str,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM stash WHERE table_name = ? AND pk = ? AND column_name = ?")
        .bind(table)
        .bind(pk)
        .bind(column)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Every `(table_name, pk, column_name, hlc)` row in `col_clock`, for
/// `theuth/records/2` range-based set reconciliation.
pub(crate) async fn all_col_clocks(
    conn: &mut SqliteConnection,
) -> anyhow::Result<Vec<(String, String, String, String)>> {
    let rows = sqlx::query_as("SELECT table_name, pk, column_name, hlc FROM col_clock")
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows)
}

/// Every `(table_name, pk, hlc)` row in `tombstone`, for `theuth/records/2`
/// range-based set reconciliation.
pub(crate) async fn all_tombstones(
    conn: &mut SqliteConnection,
) -> anyhow::Result<Vec<(String, String, String)>> {
    let rows = sqlx::query_as("SELECT table_name, pk, hlc FROM tombstone")
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows)
}
