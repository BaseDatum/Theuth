//! `<data_dir>/mesh.sqlite`: `peers`, `engine_stats`, `availability`, `mesh_meta`,
//! `lease_log` (67 §4, 69 decision 8). All but `lease_log` replicate
//! (`replica::attach`); every write stamps `hlc` from the process clock so
//! peers merge it per column LWW.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

use crate::lease::Candidate;
use crate::pairing::PeerEntry;
use crate::types::{Accelerator, EngineClass, EngineId, EngineStats, HubPref};

/// 30 days in ms: the availability window (67 §4.5).
pub const WINDOW_MS: u64 = 30 * 24 * 3600 * 1000;

/// How long a cached 30-day availability ratio stays valid before recomputation (60 s).
pub const AVAILABILITY_CACHE_TTL_MS: u64 = 60_000;

/// Summary of one [`Store::compact_availability`] pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvailabilityCompaction {
    /// Rows deleted because `to_ms <= now_ms - WINDOW_MS`.
    pub expired: u64,
    /// Rows removed by merging adjacent same-`reachable` intervals (or dropping closed zero-length rows).
    pub merged: u64,
}

/// In-memory cache for [`Store::availability_30d`], invalidated on writes and bounded by
/// [`AVAILABILITY_CACHE_TTL_MS`].
#[derive(Default)]
struct AvailabilityCache {
    /// Monotonic counter bumped on every invalidation so an in-flight DB query never
    /// repopulates the cache with a stale ratio after a concurrent write.
    generation: u64,
    /// `subject -> (computed_at_ms, availability_30d)`.
    entries: HashMap<EngineId, (u64, f32)>,
    #[cfg(test)]
    db_queries: u64,
}

/// 183 R1 (S1): `peer_origin`, which engine introduced a peer row here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The introduced engine.
    pub id: EngineId,
    /// The engine whose peer set carried it first.
    pub by: EngineId,
    /// When it arrived here (ms since epoch).
    pub at_ms: u64,
    /// Held back here (no peer, row still live) because `by` was unpaired by then (183 R4).
    pub quarantined: bool,
    /// A user kept or dropped it.
    pub confirmed: bool,
}

/// 184 §8.1: one `peer_docs_seen` row, what a paired engine last said on its control connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocsSeen {
    /// The engine (the connection's authenticated `remote_id`).
    pub id: EngineId,
    /// Its `DocsSchema.schema`; 0 = never said, or silent 5 s on a connection (pre-184).
    pub docs_schema: u32,
    /// Its `DocsSchema.homes_on`.
    pub homes_on: bool,
    /// First listed here.
    pub first_ms: u64,
    /// Last heard on its control connection.
    pub heard_ms: Option<u64>,
}

/// Process-wide hybrid logical clock: `(wall_ms, counter)` of the last stamp
/// (the `tasks` store keeps the same shape).
static HLC: Mutex<(u64, u32)> = Mutex::new((0, 0));

/// Handle to `<data_dir>/mesh.sqlite`. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    /// This engine: the `hlc` origin, and never listed as its own peer.
    me: EngineId,
    /// Cached 30-day availability per subject, shared across clones of the store.
    avail_cache: Arc<Mutex<AvailabilityCache>>,
}

/// 184 §8.1, §9.3: what each paired engine last said on its authenticated control connection
/// (`Msg::DocsSchema`), local only, never replicated (no `hlc`, not attached). `docs_schema` 0 =
/// connected 5 s without a frame (a pre-184 build); `first_ms` = first listed here (the 7-day
/// staleness clock of a never-heard peer); `heard_ms` refreshed at most once a minute.
/// Created here, not by a numbered migration: an engine rolled back to a pre-184 build refuses a
/// database whose applied migrations it does not know (sqlx `VersionMissing`), which would stop
/// its mesh (§8.3, §15.3 check 17). Migrations run before this create on a fresh database, so a
/// later migration that touches `peer_docs_seen` must itself `CREATE TABLE IF NOT EXISTS` it first.
const CREATE_PEER_DOCS_SEEN: &str = "CREATE TABLE IF NOT EXISTS peer_docs_seen (
    id          TEXT PRIMARY KEY,
    docs_schema INTEGER NOT NULL DEFAULT 0,
    homes_on    INTEGER NOT NULL DEFAULT 0,
    first_ms    INTEGER NOT NULL,
    heard_ms    INTEGER
)";

/// Rollback-safe indexes on `availability` (created idempotently without a numbered migration,
/// following the 184 convention above):
/// - `availability_subject`: `(subject, to_ms)` (also created by `0003_replicable.sql`)
/// - `availability_subject_covering`: covering index for `SELECT from_ms, to_ms, reachable
///   FROM availability WHERE subject = ? AND to_ms > ?` (index-only scan, zero table lookups)
/// - `availability_to_ms`: fast expiry deletion (`DELETE FROM availability WHERE to_ms <= ?`)
const CREATE_AVAILABILITY_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS availability_subject ON availability (subject, to_ms)",
    "CREATE INDEX IF NOT EXISTS availability_subject_covering ON availability (subject, to_ms, from_ms, reachable)",
    "CREATE INDEX IF NOT EXISTS availability_to_ms ON availability (to_ms)",
];

impl Store {
    /// Open or create the file and run the migrations.
    pub async fn open(path: &Path, me: EngineId) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        let mut migrator = sqlx::migrate!("./migrations");
        // A database a build of this branch migrated before 0008 left `migrations/` (184).
        migrator.set_ignore_missing(true);
        platform::startup::migrate::run("mesh", &migrator, &pool)
            .await
            .context("run migrations")?;
        sqlx::query(CREATE_PEER_DOCS_SEEN)
            .execute(&pool)
            .await
            .context("create peer_docs_seen")?;
        let cols: Vec<String> = sqlx::query("PRAGMA table_info(engine_stats)")
            .fetch_all(&pool)
            .await
            .context("table_info engine_stats")?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();
        if !cols.iter().any(|c| c == "class_pinned") {
            sqlx::query(
                "ALTER TABLE engine_stats ADD COLUMN class_pinned INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&pool)
            .await
            .context("add engine_stats.class_pinned")?;
        }
        for &ddl in CREATE_AVAILABILITY_INDEXES {
            sqlx::query(ddl)
                .execute(&pool)
                .await
                .context("create availability index")?;
        }
        Ok(Self {
            pool,
            me,
            avail_cache: Arc::new(Mutex::new(AvailabilityCache::default())),
        })
    }

    /// The underlying pool (`replica::attach` takes it).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Next HLC stamp in `replica::Hlc` text form, so the replica observes
    /// our clock instead of re-stamping the row.
    fn hlc(&self, now_ms: u64) -> String {
        let mut g = HLC.lock().unwrap_or_else(|e| e.into_inner());
        if now_ms > g.0 {
            *g = (now_ms, 0);
        } else {
            g.1 += 1;
        }
        replica::Hlc {
            wall_ms: g.0,
            counter: g.1,
            origin: replica::PeerId(self.me.0.clone()),
        }
        .to_text()
    }

    // --- peers ---------------------------------------------------------

    /// Every row, tombstones included (what travels to other engines). Never
    /// this engine: replication brings in what peers wrote about us, which is
    /// not a peer.
    pub async fn peer_entries(&self) -> anyhow::Result<Vec<PeerEntry>> {
        let rows = sqlx::query(
            "SELECT id, name, addrs_json, hub_pref, added_ms, removed_ms FROM peers WHERE id != ? ORDER BY id",
        )
        .bind(&self.me.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| PeerEntry {
                id: EngineId(r.get::<String, _>("id")),
                name: r.get("name"),
                addrs: serde_json::from_str(&r.get::<String, _>("addrs_json")).unwrap_or_default(),
                hub_pref: hub_pref_from(&r.get::<String, _>("hub_pref")),
                added_ms: r.get::<i64, _>("added_ms") as u64,
                removed_ms: r.get::<Option<i64>, _>("removed_ms").map(|v| v as u64),
            })
            .collect())
    }

    /// 191: this engine's `added_ms` as the rows other machines wrote about it say.
    #[cfg(not(target_os = "ios"))]
    pub(crate) async fn self_added_ms(&self) -> anyhow::Result<Option<u64>> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT added_ms FROM peers WHERE id = ? AND removed_ms IS NULL")
                .bind(&self.me.0)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(ms,)| ms.max(0) as u64))
    }

    /// Live (not removed) peers.
    pub async fn peers(&self) -> anyhow::Result<Vec<PeerEntry>> {
        // 183 R4: a quarantined row stays live in the replicated table but is no peer here (paired set, status,
        // lease) until a user keeps it.
        let held: Vec<EngineId> = self
            .origins()
            .await?
            .into_iter()
            .filter(|o| o.quarantined && !o.confirmed)
            .map(|o| o.id)
            .collect();
        Ok(self
            .peer_entries()
            .await?
            .into_iter()
            .filter(|p| !p.removed() && !held.contains(&p.id))
            .collect())
    }

    /// Upsert one row verbatim.
    pub async fn put_peer(&self, p: &PeerEntry) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO peers (id, name, addrs_json, hub_pref, added_ms, removed_ms, hlc) VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, addrs_json = excluded.addrs_json,
             hub_pref = excluded.hub_pref, added_ms = excluded.added_ms, removed_ms = excluded.removed_ms,
             hlc = excluded.hlc",
        )
        .bind(&p.id.0)
        .bind(&p.name)
        .bind(serde_json::to_string(&p.addrs).unwrap_or_else(|_| "[]".into()))
        .bind(hub_pref_str(p.hub_pref))
        .bind(p.added_ms as i64)
        .bind(p.removed_ms.map(|v| v as i64))
        .bind(self.hlc(crate::identity::now_ms()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // --- peer_origin (183 R1, S1; local only) ----------------------------

    /// The first engine that brought `id` here; later ones change nothing.
    pub async fn record_origin(
        &self,
        id: &EngineId,
        by: &EngineId,
        at_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT OR IGNORE INTO peer_origin (id, by_engine, at_ms) VALUES (?, ?, ?)")
            .bind(&id.0)
            .bind(&by.0)
            .bind(at_ms as i64)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every recorded origin.
    pub async fn origins(&self) -> anyhow::Result<Vec<Origin>> {
        let rows: Vec<(String, String, i64, bool, bool)> = sqlx::query_as(
            "SELECT id, by_engine, at_ms, quarantined, confirmed FROM peer_origin ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, by, at, quarantined, confirmed)| Origin {
                id: EngineId(id),
                by: EngineId(by),
                at_ms: at as u64,
                quarantined,
                confirmed,
            })
            .collect())
    }

    /// Mark `id` quarantined (its row was tombstoned here).
    pub async fn set_quarantined(&self, id: &EngineId) -> anyhow::Result<()> {
        sqlx::query("UPDATE peer_origin SET quarantined = 1 WHERE id = ?")
            .bind(&id.0)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A user decided on quarantined `id`; `false` when it was not waiting.
    pub async fn confirm_origin(&self, id: &EngineId) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE peer_origin SET confirmed = 1 WHERE id = ? AND quarantined = 1 AND confirmed = 0",
        )
        .bind(&id.0)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// 184 §4.9: the tombstoned (unpaired) rows; quarantined rows stay live, so they are not here.
    pub async fn removed_peers(&self) -> anyhow::Result<Vec<EngineId>> {
        Ok(self
            .peer_entries()
            .await?
            .into_iter()
            .filter(PeerEntry::removed)
            .map(|p| p.id)
            .collect())
    }

    // --- peer_docs_seen (184 §8.1; local only) ----------------------------

    /// `ids` are paired here: a row each, `first_ms = now_ms` for a new one (the 7-day clock of a
    /// peer never heard); existing rows are untouched.
    pub async fn docs_listed(&self, ids: &[EngineId], now_ms: u64) -> anyhow::Result<()> {
        for id in ids {
            sqlx::query("INSERT OR IGNORE INTO peer_docs_seen (id, first_ms) VALUES (?, ?)")
                .bind(&id.0)
                .bind(now_ms as i64)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// What `id` said on its control connection (`schema` 0: silent, a pre-184 build), heard now.
    pub async fn docs_heard(
        &self,
        id: &EngineId,
        schema: u32,
        homes_on: bool,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO peer_docs_seen (id, docs_schema, homes_on, first_ms, heard_ms) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET docs_schema = excluded.docs_schema,
             homes_on = excluded.homes_on, heard_ms = excluded.heard_ms",
        )
        .bind(&id.0)
        .bind(i64::from(schema))
        .bind(homes_on)
        .bind(now_ms as i64)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// `id`'s control connection is still open: heard now, what it said unchanged.
    pub async fn docs_touch(&self, id: &EngineId, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO peer_docs_seen (id, first_ms, heard_ms) VALUES (?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET heard_ms = excluded.heard_ms",
        )
        .bind(&id.0)
        .bind(now_ms as i64)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every `peer_docs_seen` row.
    pub async fn docs_seen(&self) -> anyhow::Result<Vec<DocsSeen>> {
        let rows: Vec<(String, i64, bool, i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, docs_schema, homes_on, first_ms, heard_ms FROM peer_docs_seen ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, schema, homes_on, first, heard)| DocsSeen {
                id: EngineId(id),
                docs_schema: u32::try_from(schema).unwrap_or(0),
                homes_on,
                first_ms: first as u64,
                heard_ms: heard.map(|h| h as u64),
            })
            .collect())
    }

    // --- engine_stats --------------------------------------------------

    /// Upsert this engine's advertisement (the row is the truth; peers get it
    /// by replication). Returns the `hlc` stamped, for the heartbeat.
    pub async fn put_stats(
        &self,
        s: &EngineStats,
        hub_pref: HubPref,
        first_seen_ms: u64,
        updated_ms: u64,
    ) -> anyhow::Result<String> {
        let hlc = self.hlc(updated_ms);
        sqlx::query(
            "INSERT INTO engine_stats (id, uptime_since_ms, class, harnesses_json, repos_json, display, gpu,
                                       hub_pref, first_seen_ms, updated_ms, hlc, accelerator, os, os_name, arch, host, class_pinned)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET uptime_since_ms = excluded.uptime_since_ms, class = excluded.class,
             harnesses_json = excluded.harnesses_json, repos_json = excluded.repos_json, display = excluded.display,
             gpu = excluded.gpu, hub_pref = excluded.hub_pref, first_seen_ms = excluded.first_seen_ms,
             updated_ms = excluded.updated_ms, hlc = excluded.hlc, accelerator = excluded.accelerator,
             os = excluded.os, os_name = excluded.os_name, arch = excluded.arch, host = excluded.host,
             class_pinned = excluded.class_pinned",
        )
        .bind(&s.id.0)
        .bind(s.uptime_since_ms as i64)
        .bind(class_str(s.class))
        .bind(serde_json::to_string(&s.harnesses).unwrap_or_else(|_| "[]".into()))
        .bind(serde_json::to_string(&s.repos).unwrap_or_else(|_| "[]".into()))
        .bind(i32::from(s.display))
        .bind(i32::from(s.gpu))
        .bind(hub_pref_str(hub_pref))
        .bind(first_seen_ms as i64)
        .bind(updated_ms as i64)
        .bind(&hlc)
        .bind(s.accelerator.map(Accelerator::as_str))
        .bind(&s.os)
        .bind(&s.os_name)
        .bind(&s.arch)
        .bind(&s.host)
        .bind(i32::from(s.class_pinned))
        .execute(&self.pool)
        .await?;
        Ok(hlc)
    }

    /// Election inputs for `id` from its replicated row plus our ledger;
    /// `None` until the row has arrived (67 §4.5: nothing to request, the
    /// change feed delivers it).
    pub async fn candidate(
        &self,
        id: &EngineId,
        connected_since_ms: u64,
        now_ms: u64,
    ) -> anyhow::Result<Option<Candidate>> {
        let Some(r) = sqlx::query(
            "SELECT class, uptime_since_ms, hub_pref, first_seen_ms FROM engine_stats WHERE id = ?",
        )
        .bind(&id.0)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(Candidate {
            id: id.clone(),
            hub_pref: hub_pref_from(&r.get::<String, _>("hub_pref")),
            availability_30d: self.availability_30d(id, now_ms).await?,
            class: class_from(&r.get::<String, _>("class")),
            uptime_since_ms: r.get::<i64, _>("uptime_since_ms") as u64,
            first_seen_ms: r.get::<i64, _>("first_seen_ms") as u64,
            connected_since_ms,
        }))
    }

    /// Every known engine's stats (`availability_30d` filled from the ledger, cached).
    pub async fn stats(&self) -> anyhow::Result<Vec<EngineStats>> {
        let rows = sqlx::query(
            "SELECT id, uptime_since_ms, class, harnesses_json, repos_json, display, gpu, accelerator, os, os_name, arch, host, hub_pref, class_pinned FROM engine_stats ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        let now = crate::identity::now_ms();
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let id = EngineId(r.get::<String, _>("id"));
            let availability_30d = self.availability_30d(&id, now).await?;
            out.push(EngineStats {
                id,
                uptime_since_ms: r.get::<i64, _>("uptime_since_ms") as u64,
                class: class_from(&r.get::<String, _>("class")),
                availability_30d,
                harnesses: serde_json::from_str(&r.get::<String, _>("harnesses_json"))
                    .unwrap_or_default(),
                repos: serde_json::from_str(&r.get::<String, _>("repos_json")).unwrap_or_default(),
                display: r.get::<i32, _>("display") != 0,
                gpu: r.get::<i32, _>("gpu") != 0,
                accelerator: r
                    .get::<Option<String>, _>("accelerator")
                    .as_deref()
                    .and_then(Accelerator::parse),
                os: r.get("os"),
                os_name: r.get("os_name"),
                arch: r.get("arch"),
                host: r.get("host"),
                hub_pref: hub_pref_from(&r.get::<String, _>("hub_pref")),
                class_pinned: r.get::<i32, _>("class_pinned") != 0,
            });
        }
        Ok(out)
    }

    // --- availability --------------------------------------------------

    /// Invalidate cached 30-day availability for one subject.
    pub fn invalidate_availability_subject(&self, subject: &EngineId) {
        let mut cache = self.avail_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.entries.remove(subject);
    }

    /// Invalidate every cached 30-day availability entry.
    pub fn invalidate_availability_cache(&self) {
        let mut cache = self.avail_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.entries.clear();
    }

    /// Number of SQLite queries executed by [`Self::availability_30d`] (tests only).
    #[cfg(test)]
    pub(crate) fn availability_db_queries(&self) -> u64 {
        self.avail_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .db_queries
    }

    /// Open a new interval for `subject` as seen by `observer` (closing the
    /// previous open one at `now_ms`). When the latest interval for
    /// `(observer, subject)` already has the same `reachable` state and
    /// `from_ms <= now_ms`, extends that interval in place instead of inserting
    /// a duplicate row.
    pub async fn availability_open(
        &self,
        observer: &EngineId,
        subject: &EngineId,
        reachable: bool,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let latest: Option<(String, i64, i64, i32)> = sqlx::query_as(
            "SELECT id, from_ms, to_ms, reachable FROM availability
             WHERE observer = ? AND subject = ?
             ORDER BY from_ms DESC
             LIMIT 1",
        )
        .bind(&observer.0)
        .bind(&subject.0)
        .fetch_optional(&self.pool)
        .await?;

        let now_i64 = now_ms as i64;
        if let Some((latest_id, latest_from, latest_to, latest_reach)) = latest {
            if (latest_reach != 0) == reachable && now_i64 >= latest_from {
                if now_i64 > latest_to {
                    sqlx::query("UPDATE availability SET to_ms = ?, hlc = ? WHERE id = ?")
                        .bind(now_i64)
                        .bind(self.hlc(now_ms))
                        .bind(&latest_id)
                        .execute(&self.pool)
                        .await?;
                    self.invalidate_availability_subject(subject);
                }
                return Ok(());
            }
            if now_i64 > latest_to {
                sqlx::query("UPDATE availability SET to_ms = ?, hlc = ? WHERE id = ?")
                    .bind(now_i64)
                    .bind(self.hlc(now_ms))
                    .bind(&latest_id)
                    .execute(&self.pool)
                    .await?;
            }
        }

        sqlx::query(
            "INSERT OR REPLACE INTO availability (id, observer, subject, from_ms, to_ms, reachable, hlc)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(format!("{}|{}|{now_ms}", observer.0, subject.0))
        .bind(&observer.0)
        .bind(&subject.0)
        .bind(now_i64)
        .bind(now_i64)
        .bind(i32::from(reachable))
        .bind(self.hlc(now_ms))
        .execute(&self.pool)
        .await?;
        self.invalidate_availability_subject(subject);
        Ok(())
    }

    /// Extend the latest interval of `subject` (as seen by `observer`) to `now_ms`.
    /// A replicated write: [`Touches`] decides when a heartbeat gets to call it.
    pub async fn availability_touch(
        &self,
        observer: &EngineId,
        subject: &EngineId,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let now_i64 = now_ms as i64;
        let res = sqlx::query(
            "UPDATE availability SET to_ms = ?, hlc = ? WHERE observer = ? AND subject = ?
             AND from_ms = (SELECT MAX(from_ms) FROM availability WHERE observer = ? AND subject = ?)
             AND to_ms < ?",
        )
        .bind(now_i64)
        .bind(self.hlc(now_ms))
        .bind(&observer.0)
        .bind(&subject.0)
        .bind(&observer.0)
        .bind(&subject.0)
        .bind(now_i64)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() > 0 {
            self.invalidate_availability_subject(subject);
        }
        Ok(())
    }

    /// Reachable time ÷ observed time over the last 30 days, every observer's
    /// rows together (67 §4.5). No observations = `1.0`: an engine nobody has
    /// seen fail is not penalised (probation guards the newcomer case).
    ///
    /// Cached per subject for [`AVAILABILITY_CACHE_TTL_MS`] and invalidated on
    /// local, replicated, or compaction writes.
    pub async fn availability_30d(&self, subject: &EngineId, now_ms: u64) -> anyhow::Result<f32> {
        let generation = {
            let cache = self.avail_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&(cached_at, ratio)) = cache.entries.get(subject)
                && now_ms >= cached_at
                && now_ms - cached_at < AVAILABILITY_CACHE_TTL_MS
            {
                return Ok(ratio);
            }
            cache.generation
        };
        let ratio = self.availability_30d_uncached(subject, now_ms).await?;
        {
            let mut cache = self.avail_cache.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            {
                cache.db_queries += 1;
            }
            if cache.generation == generation {
                cache.entries.insert(subject.clone(), (now_ms, ratio));
            }
        }
        Ok(ratio)
    }

    /// Direct SQLite computation of 30-day availability (bypasses the cache).
    pub async fn availability_30d_uncached(
        &self,
        subject: &EngineId,
        now_ms: u64,
    ) -> anyhow::Result<f32> {
        let since = now_ms.saturating_sub(WINDOW_MS) as i64;
        let rows = sqlx::query(
            "SELECT from_ms, to_ms, reachable FROM availability WHERE subject = ? AND to_ms > ?",
        )
        .bind(&subject.0)
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        let (mut up, mut total) = (0u64, 0u64);
        for r in &rows {
            let from = (r.get::<i64, _>("from_ms") as u64).max(since as u64);
            let to = (r.get::<i64, _>("to_ms") as u64).min(now_ms);
            let len = to.saturating_sub(from);
            total += len;
            if r.get::<i32, _>("reachable") != 0 {
                up += len;
            }
        }
        Ok(if total == 0 {
            1.0
        } else {
            up as f32 / total as f32
        })
    }

    /// Compact `availability`:
    /// 1. Delete rows older than the 30-day window (`to_ms <= now_ms - WINDOW_MS`).
    /// 2. Drop closed zero-length intervals (`from_ms >= to_ms`) and merge adjacent
    ///    intervals with the same `reachable` value per `(observer, subject)`.
    ///
    /// Runs locally inside a `BEGIN IMMEDIATE` transaction and suppresses
    /// `_replica_log` entries so maintenance never broadcasts tombstone storms
    /// across the mesh. For remote observers (`observer != self.me`), the latest
    /// row is left untouched so incoming `UPDATE to_ms` deltas always find their pk.
    pub async fn compact_availability(&self, now_ms: u64) -> anyhow::Result<AvailabilityCompaction> {
        let cutoff = now_ms.saturating_sub(WINDOW_MS) as i64;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let has_replica_log: bool = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_replica_log'",
        )
        .fetch_one(&mut *tx)
        .await?
            > 0;
        let base_seq: i64 = if has_replica_log {
            sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM _replica_log")
                .fetch_one(&mut *tx)
                .await?
        } else {
            0
        };

        let expired = sqlx::query("DELETE FROM availability WHERE to_ms <= ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();

        let rows: Vec<(String, String, String, i64, i64, i32)> = sqlx::query_as(
            "SELECT id, observer, subject, from_ms, to_ms, reachable
             FROM availability
             ORDER BY observer, subject, from_ms ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut to_update: Vec<(&str, i64)> = Vec::new();
        let mut to_delete: Vec<&str> = Vec::new();

        let mut start = 0;
        while start < rows.len() {
            let obs = rows[start].1.as_str();
            let subj = rows[start].2.as_str();
            let mut end = start + 1;
            while end < rows.len() && rows[end].1 == obs && rows[end].2 == subj {
                end += 1;
            }
            let group = &rows[start..end];
            let is_mine = obs == self.me.0;
            // Keep a remote observer's latest row intact so live `UPDATE to_ms` deltas
            // from that observer never hit a missing primary key.
            let compact_len = if is_mine {
                group.len()
            } else {
                group.len().saturating_sub(1)
            };
            let latest_idx = group.len() - 1;

            let mut cur: Option<(&str, i64, i32, bool)> = None;
            for (idx, (id, _, _, from_ms, to_ms, reachable)) in
                group[..compact_len].iter().enumerate()
            {
                let is_last_overall = is_mine && idx == latest_idx;
                if !is_last_overall && from_ms >= to_ms {
                    to_delete.push(id.as_str());
                    continue;
                }
                match &mut cur {
                    Some((_, keep_to, keep_reach, dirty))
                        if *keep_reach == *reachable && *from_ms <= *keep_to =>
                    {
                        if *to_ms > *keep_to {
                            *keep_to = *to_ms;
                        }
                        *dirty = true;
                        to_delete.push(id.as_str());
                    }
                    other => {
                        if let Some((keep_id, keep_to, _, true)) = other.take() {
                            to_update.push((keep_id, keep_to));
                        }
                        *other = Some((id.as_str(), *to_ms, *reachable, false));
                    }
                }
            }
            if let Some((keep_id, keep_to, _, true)) = cur {
                to_update.push((keep_id, keep_to));
            }
            start = end;
        }

        for (id, to_ms) in &to_update {
            sqlx::query("UPDATE availability SET to_ms = ? WHERE id = ?")
                .bind(*to_ms)
                .bind(*id)
                .execute(&mut *tx)
                .await?;
        }
        for id in &to_delete {
            sqlx::query("DELETE FROM availability WHERE id = ?")
                .bind(*id)
                .execute(&mut *tx)
                .await?;
        }

        if has_replica_log {
            sqlx::query("DELETE FROM _replica_log WHERE tbl = 'availability' AND seq > ?")
                .bind(base_seq)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;

        let merged = to_delete.len() as u64;
        if expired > 0 || merged > 0 {
            self.invalidate_availability_cache();
        }
        Ok(AvailabilityCompaction { expired, merged })
    }

    // --- lease_log -----------------------------------------------------

    /// Append one lease change.
    pub async fn lease_log(
        &self,
        at_ms: u64,
        holder: Option<&EngineId>,
        reason: &str,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO lease_log (at_ms, holder, reason) VALUES (?, ?, ?)")
            .bind(at_ms as i64)
            .bind(holder.map(|h| h.0.as_str()))
            .bind(reason)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- mesh_meta (69 decision 8) --------------------------------------

    /// One mesh-wide value (`name`, …); `None` when no engine wrote it yet.
    pub async fn meta_get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM mesh_meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|r| r.get::<Option<String>, _>("value")))
    }

    /// Set a mesh-wide value (replicates LWW by `hlc`).
    pub async fn meta_set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO mesh_meta (key, value, hlc) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, hlc = excluded.hlc",
        )
        .bind(key)
        .bind(value)
        .bind(self.hlc(crate::identity::now_ms()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A default: write `value` only when `key` has no row yet, stamped at
    /// wall-clock zero instead of now — so any explicit [`Self::meta_set`]
    /// (stamped at its real time) beats every default in the per-column LWW
    /// merge, whichever engine wrote it first. Two engines' defaults meet
    /// when they pair (both started alone): the counter ranks them by age,
    /// `u32::MAX - first_seen_s`, so the OLDER engine's default wins — the
    /// host outlives the VM it creates (79 smoke bug 5: the tie fell to the
    /// larger origin id and the guest renamed the mesh). Returns whether this
    /// call wrote.
    pub async fn meta_default(
        &self,
        key: &str,
        value: &str,
        first_seen_ms: u64,
    ) -> anyhow::Result<bool> {
        let hlc = replica::Hlc {
            wall_ms: 0,
            counter: u32::MAX - u32::try_from(first_seen_ms / 1000).unwrap_or(u32::MAX),
            origin: replica::PeerId(self.me.0.clone()),
        }
        .to_text();
        let r = sqlx::query(
            "INSERT INTO mesh_meta (key, value, hlc) VALUES (?, ?, ?) ON CONFLICT(key) DO NOTHING",
        )
        .bind(key)
        .bind(value)
        .bind(hlc)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Read the replicated `mesh_meta["hub_force"]` directive (`{"target","at_ms"}`), if set.
    pub async fn hub_force_get(&self) -> anyhow::Result<Option<crate::lease::HubForce>> {
        let Some(raw) = self.meta_get("hub_force").await? else {
            return Ok(None);
        };
        match serde_json::from_str::<crate::lease::HubForce>(&raw) {
            Ok(f) => Ok(Some(f)),
            Err(e) => {
                tracing::debug!("mesh: malformed hub_force meta: {e}");
                Ok(None)
            }
        }
    }

    /// Write the replicated `mesh_meta["hub_force"]` directive (`{"target","at_ms"}`).
    pub async fn hub_force_set(&self, target: &EngineId, at_ms: u64) -> anyhow::Result<()> {
        let json = serde_json::to_string(&crate::lease::HubForce {
            target: target.clone(),
            at_ms,
        })?;
        self.meta_set("hub_force", &json).await
    }
}

/// When each connected peer's open interval last reached its row. Every
/// heartbeat used to `UPDATE availability` (a replicated batch every 10 s
/// per peer, idling forever); now open and close write, and a heartbeat
/// writes only when `every_ms` has passed since the last write.
pub struct Touches {
    every_ms: u64,
    last: HashMap<EngineId, u64>,
}

impl Touches {
    /// A gate that lets a heartbeat write every `every_ms`.
    pub fn new(every_ms: u64) -> Self {
        Self {
            every_ms,
            last: HashMap::new(),
        }
    }

    /// The row of `subject` was written at `now_ms` (interval opened or closed).
    pub fn wrote(&mut self, subject: &EngineId, now_ms: u64) {
        self.last.insert(subject.clone(), now_ms);
    }

    /// Heartbeat for `subject`: is a row write due? Records it when so.
    pub fn due(&mut self, subject: &EngineId, now_ms: u64) -> bool {
        let last = self.last.entry(subject.clone()).or_insert(now_ms);
        if now_ms.saturating_sub(*last) < self.every_ms {
            return false;
        }
        *last = now_ms;
        true
    }
}

/// `prefer | eligible | never` (the `hub_pref` column).
pub fn hub_pref_str(p: HubPref) -> &'static str {
    match p {
        HubPref::Prefer => "prefer",
        HubPref::Eligible => "eligible",
        HubPref::Never => "never",
    }
}

fn hub_pref_from(s: &str) -> HubPref {
    match s {
        "prefer" => HubPref::Prefer,
        "never" => HubPref::Never,
        _ => HubPref::Eligible,
    }
}

/// `server | desktop | laptop | container | vm` (the `class` column).
pub fn class_str(c: EngineClass) -> &'static str {
    match c {
        EngineClass::Server => "server",
        EngineClass::Desktop => "desktop",
        EngineClass::Laptop => "laptop",
        EngineClass::Container => "container",
        EngineClass::Vm => "vm",
    }
}

fn class_from(s: &str) -> EngineClass {
    match s {
        "server" => EngineClass::Server,
        "laptop" => EngineClass::Laptop,
        "container" => EngineClass::Container,
        "vm" => EngineClass::Vm,
        _ => EngineClass::Desktop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The replicated tables satisfy `replica::attach` (single-column pk, `hlc TEXT`),
    /// our writes carry parseable stamps in our origin, and the capture sees them.
    #[tokio::test]
    async fn tables_attach_to_replication() {
        let dir = tempfile::tempdir().unwrap();
        let me = EngineId("me".into());
        let store = Store::open(&dir.path().join("mesh.sqlite"), me.clone())
            .await
            .unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine
            .attach(
                store.pool(),
                &["peers", "engine_stats", "availability", "mesh_meta"],
            )
            .await
            .unwrap();
        let mut feed = handle.subscribe();

        let peer = EngineId("peer".into());
        store
            .availability_open(&me, &peer, true, 1_000)
            .await
            .unwrap();
        store.availability_touch(&me, &peer, 2_000).await.unwrap();
        let stats = EngineStats {
            id: me.clone(),
            uptime_since_ms: 0,
            class: EngineClass::Server,
            availability_30d: 1.0,
            harnesses: vec![],
            repos: vec![],
            display: false,
            gpu: false,
            accelerator: Some(Accelerator::Cuda),
            os: "linux".into(),
            os_name: "Arch Linux".into(),
            arch: "x86_64".into(),
            host: "xeus".into(),
            hub_pref: HubPref::Prefer,
            class_pinned: true,
        };
        let hlc = store
            .put_stats(&stats, HubPref::Prefer, 5, 3_000)
            .await
            .unwrap();
        assert_eq!(replica::Hlc::parse(&hlc).unwrap().origin.0, "me");

        // The 200 ms poller may already have captured some rows: drain the feed
        // until every table has been seen.
        let mut seen = std::collections::HashSet::new();
        let _ = handle.flush().await.unwrap();
        while seen.len() < 2 {
            let batch = tokio::time::timeout(Duration::from_secs(5), feed.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                batch.changes.iter().all(|c| c.hlc.origin.0 == "me"),
                "{batch:?}"
            );
            seen.extend(batch.changes.iter().map(|c| c.table.clone()));
            assert!(
                batch
                    .changes
                    .iter()
                    .all(|c| c.table != "availability" || c.pk == "me|peer|1000"),
                "{batch:?}"
            );
        }
        assert_eq!(store.availability_30d(&peer, 2_000).await.unwrap(), 1.0);

        let c = store.candidate(&me, 0, 3_000).await.unwrap().unwrap();
        assert!(
            (c.hub_pref, c.first_seen_ms, c.class) == (HubPref::Prefer, 5, EngineClass::Server)
        );
        assert!(store.candidate(&peer, 0, 3_000).await.unwrap().is_none());
        // 126 §8.4: the accelerator column round-trips.
        let all = store.stats().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].accelerator, Some(Accelerator::Cuda));
        assert_eq!(all[0].hub_pref, HubPref::Prefer);
        assert!(all[0].class_pinned);
        // 183 §9.2: the machine columns round-trip.
        assert_eq!(
            all[0],
            EngineStats {
                availability_30d: all[0].availability_30d,
                ..stats.clone()
            }
        );

        // Updating `hub_pref` + `class_pinned` via `put_stats` is captured by replica.
        let mut updated = stats;
        updated.hub_pref = HubPref::Never;
        updated.class_pinned = false;
        store
            .put_stats(&updated, HubPref::Never, 5, 4_000)
            .await
            .unwrap();
        let batch = handle.flush().await.unwrap().expect("updated stats batch");
        assert!(
            batch.changes.iter().any(|c| {
                c.table == "engine_stats" && c.column.as_deref() == Some("hub_pref")
            }),
            "hub_pref update must replicate: {batch:?}"
        );
        assert!(
            batch.changes.iter().any(|c| {
                c.table == "engine_stats" && c.column.as_deref() == Some("class_pinned")
            }),
            "class_pinned update must replicate: {batch:?}"
        );
        let all = store.stats().await.unwrap();
        assert_eq!(all[0].hub_pref, HubPref::Never);
        assert!(!all[0].class_pinned);
    }

    #[tokio::test]
    async fn hub_force_round_trips_through_mesh_meta() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId("me".into()))
            .await
            .unwrap();
        assert_eq!(store.hub_force_get().await.unwrap(), None);
        store
            .hub_force_set(&EngineId("target-1".into()), 123_456)
            .await
            .unwrap();
        assert_eq!(
            store.hub_force_get().await.unwrap(),
            Some(crate::lease::HubForce {
                target: EngineId("target-1".into()),
                at_ms: 123_456,
            })
        );
    }

    #[tokio::test]
    async fn meta_default_keeps_the_first_value_and_stamps_zero() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId("me".into()))
            .await
            .unwrap();
        assert_eq!(store.meta_get("name").await.unwrap(), None);
        assert!(store.meta_default("name", "work", 1_000).await.unwrap());
        assert!(!store.meta_default("name", "other", 1_000).await.unwrap());
        assert_eq!(
            store.meta_get("name").await.unwrap().as_deref(),
            Some("work")
        );
        let hlc: String = sqlx::query("SELECT hlc FROM mesh_meta WHERE key = 'name'")
            .fetch_one(store.pool())
            .await
            .unwrap()
            .get("hlc");
        assert_eq!(
            replica::Hlc::parse(&hlc).unwrap().wall_ms,
            0,
            "a default is stamped at zero, not now"
        );
        store.meta_set("name", "renamed").await.unwrap();
        assert_eq!(
            store.meta_get("name").await.unwrap().as_deref(),
            Some("renamed")
        );
    }

    /// One mesh store attached to its own replica engine.
    async fn side(
        name: &str,
    ) -> (
        Store,
        std::sync::Arc<replica::engine::Engine>,
        replica::engine::ReplicaHandle,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId(name.into()))
            .await
            .unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine.attach(store.pool(), &["mesh_meta"]).await.unwrap();
        (store, engine, handle, dir)
    }

    /// A rename on A, then a fresh B's default written *later*: the rename
    /// wins on both sides once the batches cross (before: B's default carried
    /// its first-seen stamp, newer than the rename, and won everywhere).
    #[tokio::test]
    async fn an_explicit_rename_beats_a_later_default_across_engines() {
        let (a, a_engine, a_handle, _da) = side("a").await;
        let (b, b_engine, b_handle, _db) = side("b").await;

        a.meta_set("name", "renamed").await.unwrap();
        b.meta_default("name", "b-host", 2_000_000).await.unwrap();

        while let Some(batch) = a_handle.flush().await.unwrap() {
            b_engine.apply(&batch).await.unwrap();
        }
        while let Some(batch) = b_handle.flush().await.unwrap() {
            a_engine.apply(&batch).await.unwrap();
        }
        assert_eq!(
            a.meta_get("name").await.unwrap().as_deref(),
            Some("renamed")
        );
        assert_eq!(
            b.meta_get("name").await.unwrap().as_deref(),
            Some("renamed")
        );
    }

    /// 79 smoke bug 5: a host (older identity) and the VM it just created (newer
    /// identity, larger origin id) both start alone and write their defaults;
    /// after pairing the host's name stands on both, whichever batch lands first.
    /// Batches travel by feed (as `sync` ships the outbox): an apply captures the
    /// receiver's pending local row into a batch `flush` never returns.
    #[tokio::test]
    async fn the_older_engines_default_wins_a_tie_of_defaults() {
        for host_first in [true, false] {
            let (host, host_engine, host_handle, _dh) = side("a-host").await;
            let (vm, vm_engine, vm_handle, _dv) = side("z-vm").await;
            let (mut host_feed, mut vm_feed) = (host_handle.subscribe(), vm_handle.subscribe());
            host.meta_default("name", "smoke-host", 1_700_000_000_000)
                .await
                .unwrap();
            vm.meta_default("name", "lab", 1_700_000_100_000)
                .await
                .unwrap();
            let host_to_vm = async {
                host_handle.flush().await.unwrap();
                while let Ok(batch) = host_feed.try_recv() {
                    vm_engine.apply(&batch).await.unwrap();
                }
            };
            let vm_to_host = async {
                vm_handle.flush().await.unwrap();
                while let Ok(batch) = vm_feed.try_recv() {
                    host_engine.apply(&batch).await.unwrap();
                }
            };
            if host_first {
                host_to_vm.await;
                vm_to_host.await;
            } else {
                vm_to_host.await;
                host_to_vm.await;
            }
            for s in [&host, &vm] {
                assert_eq!(
                    s.meta_get("name").await.unwrap().as_deref(),
                    Some("smoke-host"),
                    "host_first={host_first}"
                );
            }
        }
    }

    /// 69 audit, idle writer: three heartbeats while connected write no row
    /// (before: three replicated UPDATEs); the flush interval and the close do.
    #[tokio::test]
    async fn heartbeats_do_not_write_availability() {
        let dir = tempfile::tempdir().unwrap();
        let me = EngineId("me".into());
        let store = Store::open(&dir.path().join("mesh.sqlite"), me.clone())
            .await
            .unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine
            .attach(store.pool(), &["availability"])
            .await
            .unwrap();
        let mut feed = handle.subscribe();
        // Every batch (poller's or flush's) is on the feed once `flush` returns.
        let mut replicated = async || {
            handle.flush().await.unwrap();
            let mut changes = Vec::new();
            while let Ok(b) = feed.try_recv() {
                changes.extend(b.changes);
            }
            changes
        };
        let peer = EngineId("peer".into());
        let mut touches = Touches::new(600_000);

        // Connect: one write.
        store
            .availability_open(&me, &peer, true, 1_000)
            .await
            .unwrap();
        touches.wrote(&peer, 1_000);
        assert!(!replicated().await.is_empty());

        // Three 10 s heartbeats: zero writes.
        let mut writes = 0;
        for now in [11_000, 21_000, 31_000] {
            if touches.due(&peer, now) {
                store.availability_touch(&me, &peer, now).await.unwrap();
                writes += 1;
            }
        }
        assert_eq!(writes, 0);
        assert!(replicated().await.is_empty(), "a heartbeat replicated");

        // The flush interval elapsed: one write; disconnect closes: one write.
        assert!(touches.due(&peer, 601_000));
        assert!(!touches.due(&peer, 611_000));
        store.availability_touch(&me, &peer, 601_000).await.unwrap();
        store
            .availability_open(&me, &peer, false, 700_000)
            .await
            .unwrap();
        touches.wrote(&peer, 700_000);
        let changes = replicated().await;
        assert!(
            changes
                .iter()
                .any(|c| c.pk == "me|peer|1000" && c.column.as_deref() == Some("to_ms")),
            "{changes:?}"
        );
        assert!(
            changes.iter().any(|c| c.pk == "me|peer|700000"),
            "{changes:?}"
        );
        assert!((store.availability_30d(&peer, 700_000).await.unwrap() - 1.0).abs() < f32::EPSILON);
    }

    fn entry(id: &str, removed_ms: Option<u64>) -> PeerEntry {
        PeerEntry {
            id: EngineId(id.into()),
            name: id.into(),
            addrs: vec![],
            hub_pref: HubPref::Eligible,
            added_ms: 1,
            removed_ms,
        }
    }

    /// 184 §4.9: `RemovedPeers` lists the tombstones only: a live row, a quarantined (live) row
    /// and this engine's own row are not removed; a re-pair clears the tombstone.
    #[tokio::test]
    async fn removed_peers_are_the_tombstones_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId("me".into()))
            .await
            .unwrap();
        for e in [
            entry("me", Some(5)),
            entry("live", None),
            entry("gone", Some(9)),
            entry("held", None),
        ] {
            store.put_peer(&e).await.unwrap();
        }
        store
            .record_origin(&EngineId("held".into()), &EngineId("gone".into()), 10)
            .await
            .unwrap();
        store
            .set_quarantined(&EngineId("held".into()))
            .await
            .unwrap();
        assert_eq!(
            store.removed_peers().await.unwrap(),
            vec![EngineId("gone".into())]
        );
        store.put_peer(&entry("gone", None)).await.unwrap();
        assert!(store.removed_peers().await.unwrap().is_empty(), "re-paired");
    }

    /// 184 §8.3: the mesh database opens across builds: one that applied a migration this build
    /// does not know (a newer build's, or this branch's dev-only 0008) still opens, and
    /// `peer_docs_seen` is there without a numbered migration a pre-184 build would refuse.
    #[tokio::test]
    async fn a_database_with_an_unknown_migration_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.sqlite");
        let store = Store::open(&path, EngineId("me".into())).await.unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (99, 'from a newer build', 1, x'00', 0)",
        )
        .execute(store.pool())
        .await
        .unwrap();
        drop(store);
        let store = Store::open(&path, EngineId("me".into())).await.unwrap();
        store.docs_listed(&[EngineId("b".into())], 1).await.unwrap();
        assert_eq!(store.docs_seen().await.unwrap().len(), 1);
    }

    /// 184 §8.1: `peer_docs_seen` keeps the first listing, a frame sets what was said and when,
    /// a silence downgrades a new build to 0 (rollback), a touch moves only `heard_ms`.
    #[tokio::test]
    async fn peer_docs_seen_records_frames_silences_and_touches() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId("me".into()))
            .await
            .unwrap();
        let b = EngineId("b".into());
        store
            .docs_listed(std::slice::from_ref(&b), 100)
            .await
            .unwrap();
        store
            .docs_listed(std::slice::from_ref(&b), 200)
            .await
            .unwrap();
        let row = |schema, homes_on, heard_ms| DocsSeen {
            id: b.clone(),
            docs_schema: schema,
            homes_on,
            first_ms: 100,
            heard_ms,
        };
        assert_eq!(store.docs_seen().await.unwrap(), vec![row(0, false, None)]);
        store.docs_heard(&b, 2, true, 300).await.unwrap();
        assert_eq!(
            store.docs_seen().await.unwrap(),
            vec![row(2, true, Some(300))]
        );
        store.docs_touch(&b, 400).await.unwrap();
        assert_eq!(
            store.docs_seen().await.unwrap(),
            vec![row(2, true, Some(400))]
        );
        store.docs_heard(&b, 0, false, 500).await.unwrap();
        assert_eq!(
            store.docs_seen().await.unwrap(),
            vec![row(0, false, Some(500))]
        );
    }

    #[tokio::test]
    async fn availability_cache_matches_uncached_and_invalidates_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let me = EngineId("me".into());
        let peer_a = EngineId("peer-a".into());
        let peer_b = EngineId("peer-b".into());
        let store = Store::open(&dir.path().join("mesh.sqlite"), me.clone())
            .await
            .unwrap();

        let base = 100 * 86_400_000u64;
        store
            .availability_open(&me, &peer_a, true, base)
            .await
            .unwrap();
        store
            .availability_open(&me, &peer_a, false, base + 300_000)
            .await
            .unwrap();
        store
            .availability_touch(&me, &peer_a, base + 400_000)
            .await
            .unwrap();
        store
            .availability_open(&me, &peer_b, true, base)
            .await
            .unwrap();
        store
            .availability_touch(&me, &peer_b, base + 400_000)
            .await
            .unwrap();

        let now = base + 400_000;
        let expected_a = store.availability_30d_uncached(&peer_a, now).await.unwrap();
        let expected_b = store.availability_30d_uncached(&peer_b, now).await.unwrap();
        assert!((expected_a - 0.75).abs() < 1e-6);
        assert!((expected_b - 1.0).abs() < 1e-6);

        assert_eq!(store.availability_db_queries(), 0);
        let cached_a = store.availability_30d(&peer_a, now).await.unwrap();
        let cached_b = store.availability_30d(&peer_b, now).await.unwrap();
        assert_eq!(cached_a, expected_a);
        assert_eq!(cached_b, expected_b);
        assert_eq!(store.availability_db_queries(), 2);

        // Within the 60 s TTL, repeated reads hit the cache (zero DB queries).
        assert_eq!(
            store.availability_30d(&peer_a, now + 10_000).await.unwrap(),
            expected_a
        );
        assert_eq!(
            store
                .availability_30d(&peer_a, now + AVAILABILITY_CACHE_TTL_MS - 1)
                .await
                .unwrap(),
            expected_a
        );
        assert_eq!(store.availability_db_queries(), 2);

        // Once the TTL elapses, it recomputes.
        let after_ttl = now + AVAILABILITY_CACHE_TTL_MS;
        assert_eq!(
            store.availability_30d(&peer_a, after_ttl).await.unwrap(),
            store
                .availability_30d_uncached(&peer_a, after_ttl)
                .await
                .unwrap()
        );
        assert_eq!(store.availability_db_queries(), 3);

        // A write for peer_a invalidates peer_a only; peer_b stays cached.
        store
            .availability_touch(&me, &peer_a, now + 450_000)
            .await
            .unwrap();
        let expected_a2 = store
            .availability_30d_uncached(&peer_a, now + 450_000)
            .await
            .unwrap();
        assert_eq!(
            store
                .availability_30d(&peer_a, now + 450_000)
                .await
                .unwrap(),
            expected_a2
        );
        assert_eq!(store.availability_db_queries(), 4);

        // peer_b is still within its TTL from `now`.
        assert_eq!(
            store.availability_30d(&peer_b, now + 30_000).await.unwrap(),
            expected_b
        );
        assert_eq!(store.availability_db_queries(), 4);
    }

    #[tokio::test]
    async fn availability_open_extends_same_state_instead_of_inserting_rows() {
        let dir = tempfile::tempdir().unwrap();
        let me = EngineId("me".into());
        let peer = EngineId("peer".into());
        let store = Store::open(&dir.path().join("mesh.sqlite"), me.clone())
            .await
            .unwrap();

        let t0 = 1_000_000u64;
        // Repeated opens with the same state extend the open row rather than inserting duplicates.
        store.availability_open(&me, &peer, false, t0).await.unwrap();
        store
            .availability_open(&me, &peer, false, t0 + 10_000)
            .await
            .unwrap();
        store
            .availability_open(&me, &peer, false, t0 + 20_000)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM availability")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);

        // Flip to reachable=true, then repeat true: only 2 rows total.
        store
            .availability_open(&me, &peer, true, t0 + 30_000)
            .await
            .unwrap();
        store
            .availability_open(&me, &peer, true, t0 + 60_000)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM availability")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 2);

        // 30_000 ms down + 30_000 ms up = 0.5 availability.
        let ratio = store
            .availability_30d(&peer, t0 + 60_000)
            .await
            .unwrap();
        assert!((ratio - 0.5).abs() < 1e-6, "ratio={ratio}");
    }

    #[tokio::test]
    async fn compact_availability_preserves_percentages_and_skips_replica_storm() {
        let dir = tempfile::tempdir().unwrap();
        let me = EngineId("me".into());
        let peer = EngineId("peer".into());
        let store = Store::open(&dir.path().join("mesh.sqlite"), me.clone())
            .await
            .unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine
            .attach(store.pool(), &["availability"])
            .await
            .unwrap();

        let now = 200 * 86_400_000u64;
        let t0 = now - 1_000_000;
        let old = t0 - WINDOW_MS - 10_000;

        // Seed raw uncompacted rows directly (simulating a pre-fix bloated table).
        let raw_rows: Vec<(&str, &str, i64, i64, i32)> = vec![
            // Expired rows (outside 30d window).
            ("me", "peer", (old - 50_000) as i64, old as i64, 1),
            ("other", "peer", (old - 40_000) as i64, old as i64, 0),
            // Local observer: 3 adjacent reachable=1, 2 adjacent reachable=0, closed 0-ms row,
            // then a non-adjacent gap followed by reachable=0.
            ("me", "peer", t0 as i64, (t0 + 100_000) as i64, 1),
            ("me", "peer", (t0 + 100_000) as i64, (t0 + 250_000) as i64, 1),
            ("me", "peer", (t0 + 250_000) as i64, (t0 + 400_000) as i64, 1),
            ("me", "peer", (t0 + 400_000) as i64, (t0 + 500_000) as i64, 0),
            ("me", "peer", (t0 + 500_000) as i64, (t0 + 600_000) as i64, 0),
            ("me", "peer", (t0 + 600_000) as i64, (t0 + 600_000) as i64, 1),
            ("me", "peer", (t0 + 700_000) as i64, (t0 + 800_000) as i64, 0),
            // Remote observer: 3 adjacent reachable=1 (latest kept intact for live deltas).
            ("other", "peer", t0 as i64, (t0 + 100_000) as i64, 1),
            ("other", "peer", (t0 + 100_000) as i64, (t0 + 200_000) as i64, 1),
            ("other", "peer", (t0 + 200_000) as i64, (t0 + 300_000) as i64, 1),
        ];
        for (idx, (obs, subj, from_ms, to_ms, reach)) in raw_rows.iter().enumerate() {
            sqlx::query(
                "INSERT INTO availability (id, observer, subject, from_ms, to_ms, reachable, hlc)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(format!("{obs}|{subj}|{from_ms}|{idx}"))
            .bind(obs)
            .bind(subj)
            .bind(from_ms)
            .bind(to_ms)
            .bind(reach)
            .bind("0-0-me")
            .execute(store.pool())
            .await
            .unwrap();
        }
        // Drain the setup inserts so we can verify compaction produces zero replica writes.
        let _ = handle.flush().await.unwrap();

        let before = store.availability_30d_uncached(&peer, now).await.unwrap();
        let before_mid = store
            .availability_30d_uncached(&peer, t0 + 550_000)
            .await
            .unwrap();

        let stats = store.compact_availability(now).await.unwrap();
        assert_eq!(stats.expired, 2);
        assert_eq!(stats.merged, 5); // 2 local up + 1 local down + 1 zero-len + 1 remote up

        // Compaction suppresses `_replica_log` so no tombstone storm replicates across the mesh.
        assert!(handle.flush().await.unwrap().is_none());

        // Remaining rows: local = [t0, t0+400k, 1], [t0+400k, t0+600k, 0], [t0+700k, t0+800k, 0] (3)
        // + remote = [t0, t0+200k, 1], [t0+200k, t0+300k, 1] (2) = 5 total (down from 12).
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM availability")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(remaining, 5);

        let after = store.availability_30d_uncached(&peer, now).await.unwrap();
        let after_mid = store
            .availability_30d_uncached(&peer, t0 + 550_000)
            .await
            .unwrap();
        assert!((before - after).abs() < 1e-6, "before={before} after={after}");
        assert!(
            (before_mid - after_mid).abs() < 1e-6,
            "before_mid={before_mid} after_mid={after_mid}"
        );
    }

    #[tokio::test]
    async fn availability_query_uses_covering_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId("me".into()))
            .await
            .unwrap();
        let plan: Vec<String> = sqlx::query(
            "EXPLAIN QUERY PLAN SELECT from_ms, to_ms, reachable FROM availability WHERE subject = ? AND to_ms > ?",
        )
        .bind("peer")
        .bind(0i64)
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect();
        assert!(
            plan.iter()
                .any(|line| line.contains("COVERING INDEX availability_subject_covering")),
            "expected covering index in query plan, got: {plan:?}"
        );
    }
}
