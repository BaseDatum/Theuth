//! One replica: its identity, HLC, attached tables, capture and the change
//! feed. The plugin runs one per process behind [`crate::Replica`]; tests run
//! several in one process.
//!
//! Capture is trigger-based: `attach` installs `AFTER INSERT/UPDATE/DELETE`
//! triggers on each replicated table that append one `_replica_log` row per
//! changed column (per row for a delete) in the writer's own transaction, on
//! whichever pool connection wrote. A poll every [`POLL`] (or [`ReplicaHandle::flush`])
//! turns the log into one [`ChangeBatch`], stamps it, persists it to the
//! outbox and publishes it. The session extension was spiked
//! (`docs/design/67-replica-spike.md`) and captures only the connection it is
//! attached to; a pool that recycles connections cannot be hooked from outside.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::Context as _;
use parking_lot::Mutex;
use sqlx::{Row as _, SqlitePool};
use tokio::sync::broadcast;

use crate::store::{self, Store};
use crate::types::{Change, ChangeBatch, ColumnMerge, Hlc, PeerId};
use crate::value::Val;

/// Capture poll interval; a write is on the feed within this bound.
const POLL: Duration = Duration::from_millis(200);
/// Log rows folded into one batch per capture.
const BATCH_ROWS: i64 = 5000;
/// Change-feed subscribers behind by this many batches see `Lagged`.
const FEED_CAPACITY: usize = 1024;
/// A capture repeating an applied `(table, pk, column, value)` within this
/// window is counted as an echo.
const ECHO_WINDOW: Duration = Duration::from_millis(500);
/// Applied column writes remembered for echo detection.
const RECENT_CAP: usize = 1024;
/// Echo warnings are logged at most this often.
const WARN_EVERY: Duration = Duration::from_secs(60);
/// Maximum future wall-clock skew accepted from a peer's HLC (5 minutes).
pub const MAX_SKEW: Duration = Duration::from_secs(5 * 60);
/// Clock-skew warnings are logged at most this often per origin (10 minutes).
pub(crate) const SKEW_WARN_EVERY: Duration = Duration::from_secs(10 * 60);
/// Peers unseen longer than this do not pin outbox pruning; they recover via
/// [`Engine::snapshot_batch`] when they return.
pub(crate) const PEER_RETENTION: Duration = Duration::from_secs(7 * 86_400);
/// Hard row cap kept per origin in `outbox` regardless of peer state.
pub(crate) const OUTBOX_MAX_ROWS_PER_ORIGIN: u64 = 10_000;
/// Hard serialized `batch` byte cap kept per origin in `outbox` regardless of peer state.
pub(crate) const OUTBOX_MAX_BYTES_PER_ORIGIN: u64 = 32 * 1024 * 1024;
/// Outbox age and peer retention cap when every connected peer speaks
/// `theuth/records/2` (catch-up uses range-based set reconciliation rather
/// than outbox replay, so the outbox is only kept briefly for live relay
/// deduplication and any returning `records/1` peers).
pub(crate) const RECORDS2_OUTBOX_RETENTION: Duration = Duration::from_secs(24 * 3600);
/// Hard per-origin row cap in `outbox` when every connected peer speaks `records/2`.
pub(crate) const RECORDS2_OUTBOX_MAX_ROWS_PER_ORIGIN: u64 = 512;
/// Hard per-origin byte cap in `outbox` when every connected peer speaks `records/2`.
pub(crate) const RECORDS2_OUTBOX_MAX_BYTES_PER_ORIGIN: u64 = 2 * 1024 * 1024;
/// Minimum interval between triggered `theuth/records/2` resyncs per peer.
pub(crate) const RESYNC_MIN_INTERVAL: Duration = Duration::from_secs(30);
/// 254 P5: primary keys per `write_lock` hold in a deferred attach's orphan prune and backfill.
pub(crate) const SETTLE_CHUNK: usize = 500;
/// 254 P5: a deferred attach's reconciliation still running after this is warned about.
const SETTLE_WARN_AFTER: Duration = Duration::from_secs(120);

/// Replication counters (69 audit): every path that could echo or storm has a
/// number that would show it; `mesh_status.replica` reports them. All but
/// `outbox_rows` count column changes since start.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, rename = "ReplicaStats"))]
pub struct Stats {
    /// Captured from local writes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub captured: u64,
    /// Applied from peers' batches.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub applied: u64,
    /// Sent on a stream on behalf of another origin.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub relayed: u64,
    /// Captured within 500 ms of an apply of the same `(table, pk, column, value)`.
    /// Rising = a plugin writes back what replication just wrote.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub echo: u64,
    /// Batches held (own and relayed) after pruning.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub outbox_rows: u64,
    /// Batches parked for excessive future HLC clock skew since start.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub skewed: u64,
    /// Column changes and tombstones sent as repair items during `theuth/records/2` reconciliation.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reconciled_sent: u64,
    /// Column changes and tombstones received as repair items during `theuth/records/2` reconciliation.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reconciled_received: u64,
    /// 254 P5: tables whose deferred attach is still reconciling in the background.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub settling_tables: u64,
    /// 254 P5: how long the oldest of [`Self::settling_tables`] has been reconciling (ms; 0 = none).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub settling_ms: u64,
}

#[derive(Default)]
pub(crate) struct Counters {
    captured: AtomicU64,
    applied: AtomicU64,
    relayed: AtomicU64,
    echo: AtomicU64,
    last_echo_warn_ms: AtomicU64,
    pub(crate) skewed: AtomicU64,
    reconciled_sent: AtomicU64,
    reconciled_received: AtomicU64,
}

/// One applied column write, for echo detection.
struct Recent {
    table: String,
    pk: String,
    column: String,
    value: Option<Vec<u8>>,
    at_ms: u64,
}

/// The engine that syncs over the mesh ([`Engine::register_transport`] sets
/// it): what the process-wide [`stats`] reads.
static MESH_ENGINE: Mutex<Option<Weak<Engine>>> = Mutex::new(None);

/// 254 P5: the mesh's engine has tables whose deferred attach is still
/// reconciling ([`crate::sync::caught_up_with`]). `false` without a mesh engine:
/// no stream runs before the mesh registers its transport.
pub(crate) fn mesh_engine_settling() -> bool {
    MESH_ENGINE
        .lock()
        .as_ref()
        .and_then(Weak::upgrade)
        .is_some_and(|e| !e.settling.lock().is_empty())
}

/// F4: settles a deferred attach's tables when its background task ends
/// without finishing — a panic or a cancelled task — so they do not park
/// their remote changes for good.
struct SettleGuard {
    engine: Arc<Engine>,
    tables: Arc<[String]>,
    started: std::time::Instant,
    finished: bool,
    /// The 120 s "still settling" warning, cancelled when the run ends.
    watchdog: tokio::task::AbortHandle,
}

impl Drop for SettleGuard {
    fn drop(&mut self) {
        self.watchdog.abort();
        if !self.finished {
            tracing::error!(
                ms = self.started.elapsed().as_millis() as u64,
                "replica: settling {:?} ended early (panicked or cancelled); marking them settled",
                self.tables
            );
        }
        self.engine.finish_settle(&self.tables);
    }
}

/// Counters of the engine on the mesh; `None` before the replica plugin is
/// up and the mesh has registered its transport.
pub async fn stats() -> Option<Stats> {
    let engine = MESH_ENGINE.lock().as_ref()?.upgrade()?;
    engine.stats().await.ok()
}

/// Hybrid logical clock: `max(wall, last) + counter`, tie-broken by origin.
/// Public since 68 §3: the session log stamps its rows with it.
pub struct Clock {
    origin: PeerId,
    state: Mutex<(u64, u32)>,
    max_skew_ms: AtomicU64,
    now_offset_ms: AtomicI64,
}

impl Clock {
    /// A clock for `origin` that continues from `last` (`(0, 0)` for a fresh one).
    pub fn new(origin: PeerId, last: (u64, u32)) -> Self {
        Self {
            origin,
            state: Mutex::new(last),
            max_skew_ms: AtomicU64::new(MAX_SKEW.as_millis() as u64),
            now_offset_ms: AtomicI64::new(0),
        }
    }

    /// A stamp strictly above every earlier one, at least `wall_ms`.
    pub fn tick(&self, wall_ms: u64) -> Hlc {
        let mut s = self.state.lock();
        if wall_ms > s.0 {
            *s = (wall_ms, 0);
        } else {
            s.1 += 1;
        }
        Hlc {
            wall_ms: s.0,
            counter: s.1,
            origin: self.origin.clone(),
        }
    }

    /// Learn a stamp seen elsewhere so later ticks stay above it.
    /// Refuses to move the clock beyond `now + MAX_SKEW` (defence in depth).
    pub fn observe(&self, seen: &Hlc) {
        self.observe_at(seen, self.now_ms());
    }

    /// Like [`Self::observe`] against an explicit physical time `now_ms`.
    /// Returns `false` and leaves the clock unchanged when `seen.wall_ms > now_ms + max_skew`.
    pub fn observe_at(&self, seen: &Hlc, now_ms: u64) -> bool {
        let limit = now_ms.saturating_add(self.max_skew_ms.load(Relaxed));
        if seen.wall_ms > limit {
            return false;
        }
        let mut s = self.state.lock();
        if (seen.wall_ms, seen.counter) > *s {
            *s = (seen.wall_ms, seen.counter);
        }
        true
    }

    /// Current physical time in ms (with any test clock offset applied).
    pub(crate) fn now_ms(&self) -> u64 {
        let base = now_ms();
        let off = self.now_offset_ms.load(Relaxed);
        if off >= 0 {
            base.saturating_add(off as u64)
        } else {
            base.saturating_sub(off.unsigned_abs())
        }
    }

    pub(crate) fn max_skew_ms(&self) -> u64 {
        self.max_skew_ms.load(Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn set_max_skew(&self, max_skew: Duration) {
        self.max_skew_ms.store(max_skew.as_millis() as u64, Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn advance_now(&self, delta: Duration) {
        self.now_offset_ms
            .fetch_add(delta.as_millis() as i64, Relaxed);
    }

    pub(crate) fn snapshot(&self) -> (u64, u32) {
        *self.state.lock()
    }
}

pub(crate) use platform::time::now_ms;

/// What `attach` learned about one replicated table.
#[derive(Clone, Debug)]
pub(crate) struct TableInfo {
    pub(crate) pk: String,
    /// Replicated data columns: everything but the pk and `hlc`, in order.
    pub(crate) columns: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Attached {
    pub(crate) pool: SqlitePool,
    pub(crate) info: TableInfo,
    /// 254 P5: the attach's reconciliation is done; until then remote changes
    /// for the table park ([`Engine::settled`]). Always `true` after [`Engine::attach`].
    pub(crate) settled: Arc<std::sync::atomic::AtomicBool>,
}

/// A remote peer's last known version vector, when we last heard from it, and
/// the highest replication protocol version it has negotiated (`0` = unknown,
/// `1` = `theuth/records/1`, `2` = `theuth/records/2`).
#[derive(Clone, Debug, Default)]
pub(crate) struct RemotePeer {
    pub(crate) vv: HashMap<PeerId, u64>,
    pub(crate) last_seen_ms: u64,
    pub(crate) protocol: u8,
}

/// One replica. See the module docs.
pub struct Engine {
    pub(crate) store: Store,
    pub(crate) origin: PeerId,
    pub(crate) clock: Clock,
    /// Next `seq` of this origin's feed.
    next_seq: Mutex<u64>,
    /// Replicated table name → its pool and shape. Names are global: two
    /// plugins may not both replicate a table called `files`.
    pub(crate) tables: Mutex<HashMap<String, Attached>>,
    /// Every batch applied or captured, origin preserved: the UI feed and the
    /// live sync input.
    pub(crate) feed: broadcast::Sender<ChangeBatch>,
    /// Winning repair changes emitted to `outbox` for `theuth/records/1` peers
    /// (v2 peers receive them as `TAG_REPAIR` chunks instead, avoiding duplicate
    /// `TAG_BATCH` traffic and echo back to the repair source).
    pub(crate) v1_repair_feed: broadcast::Sender<ChangeBatch>,
    /// Serializes capture-persist and apply: one writer of `outbox`, the
    /// clocks and `seq` at a time.
    pub(crate) write_lock: tokio::sync::Mutex<()>,
    /// Per remote origin, the highest `seq` per origin it is known to hold
    /// (persisted in `peer_vv`, refreshed from its `Hello` and advanced as batches go each way).
    pub(crate) remote_vv: Mutex<HashMap<PeerId, RemotePeer>>,
    /// Active sync stream per remote replica origin so concurrent streams never race `remote_vv`.
    pub(crate) active_streams: Mutex<HashMap<PeerId, crate::sync::ActiveStream>>,
    /// Monotonic generation counter for `active_streams` entries.
    pub(crate) stream_gen: AtomicU64,
    /// Wakes parked dialers when an active inbound stream closes.
    pub(crate) stream_closed: tokio::sync::Notify,
    /// The mesh transport once registered, for other ALPN users (knowledge sync).
    pub(crate) transport: Mutex<Option<Arc<dyn crate::Transport>>>,
    pub(crate) counters: Counters,
    /// Applied column writes of the last [`ECHO_WINDOW`], oldest first.
    recent: Mutex<VecDeque<Recent>>,
    /// 180: `(origin, table)` pairs an apply problem was already warned
    /// about; repeats log at debug (a mixed fleet replays ~10⁵ batches).
    warned: Mutex<HashSet<(String, String)>>,
    /// Last `now_ms` a clock-skew warning was logged per origin (rate-limited to [`SKEW_WARN_EVERY`]).
    pub(crate) skew_warned: Mutex<HashMap<PeerId, u64>>,
    /// Fast-path flag: `true` while `skewed` may hold rows (starts `true` on open).
    pub(crate) has_skewed: AtomicBool,
    /// Per-engine synthetic sequence counter for `'__repair__'` rows in `parked`
    /// and `skewed`, seeded above any persisted `'__repair__'` seq on open.
    pub(crate) repair_park_seq: AtomicU64,
    /// Last `now_ms` a `theuth/records/2` resync was triggered per remote peer
    /// (rate-limited to [`RESYNC_MIN_INTERVAL`]).
    pub(crate) resync_last_ms: Mutex<HashMap<PeerId, u64>>,
    /// Per-`(table, column)` custom merge policies overriding default LWW.
    pub(crate) column_merges: Mutex<HashMap<(String, String), Arc<dyn ColumnMerge>>>,
    /// 254 P5: tables of [`Engine::attach_deferred`] whose background
    /// reconciliation has not finished, with when it started. Per engine (F8).
    pub(crate) settling: Mutex<HashMap<String, std::time::Instant>>,
    /// Bumped each time tables finish settling; [`ReplicaHandle::settled`] waits on it.
    settle_gen: tokio::sync::watch::Sender<u64>,
    /// Test hook: the next deferred settle panics (F4).
    #[cfg(test)]
    pub(crate) settle_panics: AtomicBool,
}

impl Engine {
    /// Open (or create) the bookkeeping file at `path`.
    pub async fn open(path: &Path) -> anyhow::Result<Arc<Self>> {
        let store = Store::open(path).await?;
        Self::with_store(store).await
    }

    pub(crate) async fn with_store(store: Store) -> anyhow::Result<Arc<Self>> {
        let origin = store.identity().await?;
        let clock = Clock::new(origin.clone(), store.load_clock().await?);
        let next_seq = store
            .version_vector()
            .await?
            .get(&origin)
            .copied()
            .unwrap_or(0)
            + 1;
        let peer_protos = store.load_peer_protos().await?;
        let persisted_vv: HashMap<PeerId, RemotePeer> = store
            .load_peer_vv()
            .await?
            .into_iter()
            .map(|(peer, (vv, last_seen_ms))| {
                let protocol = peer_protos.get(&peer).copied().unwrap_or(0);
                (
                    peer,
                    RemotePeer {
                        vv,
                        last_seen_ms,
                        protocol,
                    },
                )
            })
            .collect();
        let repair_park_seq = store.next_repair_seq().await?;
        let (feed, _) = broadcast::channel(FEED_CAPACITY);
        let (v1_repair_feed, _) = broadcast::channel(FEED_CAPACITY);
        Ok(Arc::new(Self {
            store,
            origin,
            clock,
            next_seq: Mutex::new(next_seq),
            tables: Mutex::new(HashMap::new()),
            feed,
            v1_repair_feed,
            write_lock: tokio::sync::Mutex::new(()),
            remote_vv: Mutex::new(persisted_vv),
            active_streams: Mutex::new(HashMap::new()),
            stream_gen: AtomicU64::new(0),
            stream_closed: tokio::sync::Notify::new(),
            transport: Mutex::new(None),
            counters: Counters::default(),
            recent: Mutex::new(VecDeque::new()),
            warned: Mutex::new(HashSet::new()),
            skew_warned: Mutex::new(HashMap::new()),
            has_skewed: AtomicBool::new(true),
            repair_park_seq: AtomicU64::new(repair_park_seq),
            resync_last_ms: Mutex::new(HashMap::new()),
            column_merges: Mutex::new(HashMap::new()),
            settling: Mutex::new(HashMap::new()),
            settle_gen: tokio::sync::watch::channel(0).0,
            #[cfg(test)]
            settle_panics: AtomicBool::new(false),
        }))
    }

    pub(crate) fn next_repair_seq(&self) -> u64 {
        self.repair_park_seq.fetch_add(1, Relaxed)
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub(crate) fn max_skew_ms(&self) -> u64 {
        self.clock.max_skew_ms()
    }

    #[cfg(test)]
    pub(crate) fn set_max_skew(&self, max_skew: Duration) {
        self.clock.set_max_skew(max_skew);
    }

    #[cfg(test)]
    pub(crate) fn advance_now(&self, delta: Duration) {
        self.clock.advance_now(delta);
    }

    /// Log an apply problem of `origin`'s rows in `table`: a warning the
    /// first time per pair, debug after.
    pub(crate) fn note(&self, origin: &PeerId, table: &str, msg: std::fmt::Arguments<'_>) {
        if self
            .warned
            .lock()
            .insert((origin.0.clone(), table.to_owned()))
        {
            tracing::warn!("replica: {msg} (further ones from {origin} in {table} at debug)");
        } else {
            tracing::debug!("replica: {msg}");
        }
    }

    /// This replica's origin id.
    pub fn origin(&self) -> &PeerId {
        &self.origin
    }

    /// Change notifications: every batch captured here or applied from a
    /// peer, `origin` preserved.
    pub fn subscribe(&self) -> broadcast::Receiver<ChangeBatch> {
        self.feed.subscribe()
    }

    /// Outbox batches emitted from winning `apply_repair` changes, consumed by
    /// `theuth/records/1` live streams.
    pub(crate) fn subscribe_v1_repairs(&self) -> broadcast::Receiver<ChangeBatch> {
        self.v1_repair_feed.subscribe()
    }

    /// A fresh stamp at least `wall_ms` (a file mtime, or [`now_ms`]).
    pub fn stamp(&self, wall_ms: u64) -> Hlc {
        self.clock.tick(wall_ms)
    }

    /// The transport the mesh registered; `None` before it did.
    pub fn transport(&self) -> Option<Arc<dyn crate::Transport>> {
        self.transport.lock().clone()
    }

    /// Register a custom [`ColumnMerge`] policy for `(table, column)`.
    ///
    /// Call before [`Self::attach`] so any parked changes replayed on attach
    /// observe the policy.
    pub fn set_column_merge(
        &self,
        table: impl Into<String>,
        column: impl Into<String>,
        policy: Arc<dyn ColumnMerge>,
    ) {
        self.column_merges
            .lock()
            .insert((table.into(), column.into()), policy);
    }

    /// Snapshot of custom column merge policies registered for `table`.
    pub(crate) fn column_merges_for(&self, table: &str) -> HashMap<String, Arc<dyn ColumnMerge>> {
        self.column_merges
            .lock()
            .iter()
            .filter(|((t, _), _)| t == table)
            .map(|((_, c), p)| (c.clone(), p.clone()))
            .collect()
    }

    /// Mark `tables` of `pool` as replicated: verify shape, install the
    /// capture triggers, start polling. Errors name the offending table.
    /// The tables' parked changes, stash, skew retry, orphan prune and
    /// col_clock backfill run before it returns; [`Self::attach_deferred`]
    /// returns before them.
    pub async fn attach(
        self: &Arc<Self>,
        pool: &SqlitePool,
        tables: &[&str],
    ) -> anyhow::Result<ReplicaHandle> {
        let infos = self.prepare_attach(pool, tables).await?;
        // 182: `write_lock` before the map insert (the order `apply` takes them):
        // no batch applies to these tables between their insert and the retry of
        // their parked changes — a partial update must not land ahead of the
        // parked insert of its row (it would fail NOT NULL and be skipped).
        let guard = self.write_lock.lock().await;
        self.register(pool, &infos, true)?;
        let names: Vec<&str> = infos.iter().map(|(t, _)| t.as_str()).collect();
        self.settle_parked_locked(&names).await;
        self.settle_stash_and_skew_locked(&names).await;
        if let Err(e) = self.prune_orphan_col_clocks_locked(&names).await {
            tracing::warn!("replica: prune orphan col_clock {names:?}: {e:#}");
        }
        if let Err(e) = self.backfill_col_clocks_locked(&names).await {
            tracing::warn!("replica: backfill col_clock {names:?}: {e:#}");
        }
        crate::sync::attached(&names);
        drop(guard);
        let names: Arc<[String]> = infos.into_iter().map(|(t, _)| t).collect();
        self.after_attach(&names).await;
        Ok(self.start_polling(pool, names))
    }

    /// 254 P5: [`Self::attach`] without waiting for the reconciliation. The
    /// shape check, the capture triggers and the registration happen here (a
    /// few ms per table); the parked-change retry, stash replay, skew retry,
    /// orphan prune and col_clock backfill — seconds to a minute on a large
    /// data dir — run in a background task.
    ///
    /// 182's ordering holds through a per-table settle flag rather than the
    /// lock: until the task has retried the tables' parked changes, a batch or
    /// repair touching them is parked exactly as for an unattached table
    /// ([`Self::settled`]). The task captures the tables' pending local writes,
    /// retries those parks and marks the tables settled under one `write_lock`
    /// hold; the stash replay and the skew retry each take it again (they apply
    /// to the now settled tables), and the orphan prune and the backfill take it
    /// per chunk of [`SETTLE_CHUNK`] pks, so other writers interleave.
    /// Until the whole run ends the tables count as settling
    /// ([`Self::settling_tables`]): `records/2` state leaves them out,
    /// [`crate::sync::caught_up_with`] stays `false` and
    /// [`ReplicaHandle::settled`] waits. Local writes are captured from the start.
    pub async fn attach_deferred(
        self: &Arc<Self>,
        pool: &SqlitePool,
        tables: &[&str],
    ) -> anyhow::Result<ReplicaHandle> {
        let infos = self.prepare_attach(pool, tables).await?;
        // F7: settling is recorded by `register`, after it succeeded — a
        // failed duplicate attach leaves another attach's settling state alone.
        self.register(pool, &infos, false)?;
        let names: Arc<[String]> = infos.iter().map(|(t, _)| t.clone()).collect();
        let this = self.clone();
        let task_names = names.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let _phase = platform::startup::scope(
                &format!(
                    "replica:settle:{}",
                    task_names.first().map_or("", String::as_str)
                ),
                "Settling replicated tables",
            );
            let watchdog = {
                let names = task_names.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(SETTLE_WARN_AFTER).await;
                    tracing::warn!(
                        "replica: {names:?} still settling after {} s",
                        SETTLE_WARN_AFTER.as_secs()
                    );
                })
            };
            // F4: a panic (or a cancelled task) must not leave the tables
            // parking their remote changes for good: the guard settles them.
            let mut guard = SettleGuard {
                engine: this.clone(),
                tables: task_names.clone(),
                started,
                finished: false,
                watchdog: watchdog.abort_handle(),
            };
            this.settle_deferred(&task_names).await;
            guard.finished = true;
            drop(guard);
            tracing::info!(
                ms = started.elapsed().as_millis() as u64,
                "replica: {task_names:?} settled"
            );
            this.after_attach(&task_names).await;
        });
        Ok(self.start_polling(pool, names))
    }

    /// The background half of [`Self::attach_deferred`].
    async fn settle_deferred(&self, names: &[String]) {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        {
            let _guard = self.write_lock.lock().await;
            #[cfg(test)]
            if self.settle_panics.load(Relaxed) {
                panic!("replica test: settle panics");
            }
            self.settle_parked_locked(&refs).await;
            // F2: settled before the stash replay and the skew retry, so what
            // they apply to these tables lands instead of parking again.
            self.mark_settled(names);
        }
        {
            let _guard = self.write_lock.lock().await;
            self.settle_stash_and_skew_locked(&refs).await;
        }
        for &table in &refs {
            self.prune_orphans_chunked(table).await;
            self.backfill_chunked(table).await;
        }
        self.finish_settle(names);
    }

    /// F1, 180 D1b: capture the tables' pending local writes, then retry
    /// their parked changes (a migration may have fixed what broke them) and
    /// re-announce the rows whose delete lost. Problems are logged, never
    /// returned: the rest of the reconciliation runs regardless (F5). Caller
    /// holds `write_lock`.
    async fn settle_parked_locked(&self, tables: &[&str]) {
        // Local writes logged while the table was unsettled (a plugin's start
        // writing its rows) happened before the parked changes are applied
        // here: stamp them first, as `apply_locked` does, so a stale shadow
        // clock does not let an older parked change win and the old log row's
        // capture then ship a value this replica no longer holds.
        for &table in tables {
            let attached = self.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            loop {
                match self
                    .capture_locked(&attached.pool, &[table.to_owned()])
                    .await
                {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!("replica: capture before settling {table}: {e:#}");
                        break;
                    }
                }
            }
        }
        match self.retry_parked_locked(tables).await {
            Ok((again, _)) => {
                for (attached, table, pk) in again {
                    match self
                        .row_as_changes(&attached, &table, &pk, &crate::Hlc::stand_in())
                        .await
                    {
                        Ok(changes) if !changes.is_empty() => {
                            if let Err(e) = self.emit_locked(changes).await {
                                tracing::warn!("replica: re-announce {table} pk {pk}: {e:#}");
                            }
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!("replica: re-announce {table} pk {pk}: {e:#}"),
                    }
                }
            }
            Err(e) => tracing::warn!("replica: retry parked {tables:?}: {e:#}"),
        }
    }

    /// The stash replay and the skew retry of an attach. Caller holds `write_lock`.
    async fn settle_stash_and_skew_locked(&self, tables: &[&str]) {
        if let Err(e) = self.replay_stash_locked(tables).await {
            tracing::warn!("replica: replay stash {tables:?}: {e:#}");
        }
        if let Err(e) = self.retry_skewed_locked().await {
            tracing::warn!("replica: retry skewed: {e:#}");
        }
    }

    /// The orphan `col_clock` prune of `table`, taking `write_lock` per batch.
    async fn prune_orphans_chunked(&self, table: &str) {
        let mut cursor: Option<String> = None;
        loop {
            let step = {
                let _guard = self.write_lock.lock().await;
                let attached = self.tables.lock().get(table).cloned();
                let Some(attached) = attached else { return };
                self.prune_orphan_chunk_locked(&attached, table, cursor.as_deref())
                    .await
            };
            match step {
                Ok((_, Some(next))) => cursor = Some(next),
                Ok((_, None)) => return,
                Err(e) => {
                    tracing::warn!("replica: prune orphan col_clock {table}: {e:#}");
                    return;
                }
            }
            tokio::task::yield_now().await;
        }
    }

    /// The `col_clock` backfill of `table`, taking `write_lock` per chunk of
    /// [`SETTLE_CHUNK`] pks (`INSERT OR IGNORE`: a clock written between two
    /// chunks is never overwritten).
    async fn backfill_chunked(&self, table: &str) {
        let attached = self.tables.lock().get(table).cloned();
        let Some(attached) = attached else { return };
        let pks = match self.backfill_candidates(&attached, table).await {
            Ok(pks) => pks,
            Err(e) => {
                tracing::warn!("replica: backfill col_clock {table}: {e:#}");
                return;
            }
        };
        for chunk in pks.chunks(SETTLE_CHUNK) {
            let r = {
                let _guard = self.write_lock.lock().await;
                self.backfill_pks_locked(&attached, table, chunk).await
            };
            if let Err(e) = r {
                tracing::warn!("replica: backfill col_clock {table}: {e:#}");
                return;
            }
            tokio::task::yield_now().await;
        }
    }

    /// Shape check and capture triggers of `tables` (no lock held).
    async fn prepare_attach(
        &self,
        pool: &SqlitePool,
        tables: &[&str],
    ) -> anyhow::Result<Vec<(String, TableInfo)>> {
        let mut infos = Vec::with_capacity(tables.len());
        for &t in tables {
            infos.push((t.to_owned(), inspect(pool, t).await?));
        }
        install_log(pool).await?;
        for (t, info) in &infos {
            install_triggers(pool, t, info)
                .await
                .with_context(|| format!("table {t}: install triggers"))?;
        }
        Ok(infos)
    }

    /// Insert `infos` into the attached map, all or none; unsettled ones are
    /// recorded as settling (254 P5) under the same map lock.
    fn register(
        &self,
        pool: &SqlitePool,
        infos: &[(String, TableInfo)],
        settled: bool,
    ) -> anyhow::Result<()> {
        let mut map = self.tables.lock();
        for (t, _) in infos {
            anyhow::ensure!(!map.contains_key(t), "table {t}: already attached");
        }
        if !settled {
            let now = std::time::Instant::now();
            let mut settling = self.settling.lock();
            for (t, _) in infos {
                settling.insert(t.clone(), now);
            }
        }
        for (t, info) in infos {
            map.insert(
                t.clone(),
                Attached {
                    pool: pool.clone(),
                    info: info.clone(),
                    settled: Arc::new(std::sync::atomic::AtomicBool::new(settled)),
                },
            );
        }
        Ok(())
    }

    /// `table` as remote changes may land on it: attached and settled
    /// (254 P5). `None` = park the change, as for an unattached table.
    pub(crate) fn settled(&self, table: &str) -> Option<Attached> {
        self.tables
            .lock()
            .get(table)
            .filter(|a| a.settled.load(Relaxed))
            .cloned()
    }

    /// Mark `tables` settled: remote changes apply to them from now on.
    fn mark_settled(&self, tables: &[String]) {
        let map = self.tables.lock();
        for t in tables {
            if let Some(a) = map.get(t) {
                a.settled.store(true, Relaxed);
            }
        }
    }

    /// The background reconciliation of `tables` is over (or died): settled,
    /// no longer settling, [`ReplicaHandle::settled`] waiters woken. Idempotent.
    fn finish_settle(&self, tables: &[String]) {
        self.mark_settled(tables);
        let refs: Vec<&str> = tables.iter().map(String::as_str).collect();
        crate::sync::attached(&refs);
        {
            let mut settling = self.settling.lock();
            for t in tables {
                settling.remove(t);
            }
        }
        self.settle_gen.send_modify(|g| *g += 1);
    }

    /// `table` was attached with [`Self::attach_deferred`] and its background
    /// reconciliation has not finished.
    pub(crate) fn is_settling(&self, table: &str) -> bool {
        self.settling.lock().contains_key(table)
    }

    /// Hold `write_lock`: nothing is captured, applied or settled until the guard
    /// drops. For tests that need a deferred attach's reconciliation to wait (254 P5).
    #[doc(hidden)]
    pub async fn hold_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// 254 P5: tables whose deferred reconciliation runs now, with how long it
    /// has run (ms), by name.
    pub fn settling_tables(&self) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = self
            .settling
            .lock()
            .iter()
            .map(|(t, since)| (t.clone(), since.elapsed().as_millis() as u64))
            .collect();
        v.sort();
        v
    }

    /// After the reconciliation, without `write_lock`: a late attach with
    /// `records/2` peers already connected.
    async fn after_attach(self: &Arc<Self>, names: &Arc<[String]>) {
        // When `records/2` peers are already connected on a late attach:
        // 1. Trigger a rate-limited resync (when a transport/dialer exists) so
        //    a late-attaching receiver whose parked entries expired or were
        //    evicted pulls missing rows from peers via `reconcile_stream`.
        // 2. For any remaining connected `records/2` peers (e.g., direct streams
        //    without a transport, or peers within the rate-limit window), push
        //    the newly attached tables' state since initial reconciliation
        //    omitted unattached tables from `build_state`.
        if self.has_connected_v2_peers() {
            let resynced = self.resync_v2_peers(None);
            if self.has_connected_v2_peers() {
                match crate::reconcile::collect_table_repair(self, names).await {
                    Ok(changes) if !changes.is_empty() => {
                        self.push_repair_to_v2_peers(None, &changes);
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("replica: post-attach repair push {names:?}: {e:#}"),
                }
            } else if resynced > 0 {
                tracing::info!(
                    "replica: late attach of {names:?} triggered records/2 resync with {resynced} peer(s)"
                );
            }
        }
    }

    /// The handle, and the capture poller of its tables.
    fn start_polling(self: &Arc<Self>, pool: &SqlitePool, names: Arc<[String]>) -> ReplicaHandle {
        let handle = ReplicaHandle {
            engine: self.clone(),
            pool: pool.clone(),
            tables: names,
        };
        let h = handle.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(POLL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if let Err(e) = h.engine.capture(&h.pool, &h.tables).await {
                    tracing::warn!("replica capture {:?}: {e:#}", h.tables);
                }
            }
        });
        handle
    }

    /// Fold pending `_replica_log` rows of `tables` into one batch: stamp,
    /// persist, publish, then clear the rows. Returns the batch if any.
    pub(crate) async fn capture(
        &self,
        pool: &SqlitePool,
        tables: &[String],
    ) -> anyhow::Result<Option<ChangeBatch>> {
        let _guard = self.write_lock.lock().await;
        self.capture_locked(pool, tables).await
    }

    /// [`Engine::capture`] with `write_lock` held by the caller.
    pub(crate) async fn capture_locked(
        &self,
        pool: &SqlitePool,
        tables: &[String],
    ) -> anyhow::Result<Option<ChangeBatch>> {
        let placeholders = vec!["?"; tables.len()].join(",");
        let sql = format!(
            "SELECT seq, tbl, pk, col, vtype, value, deleted, hlc FROM _replica_log
             WHERE tbl IN ({placeholders}) ORDER BY seq LIMIT {BATCH_ROWS}"
        );
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for t in tables {
            q = q.bind(t);
        }
        let rows = q.fetch_all(pool).await?;
        let Some(last) = rows.last() else {
            return Ok(None);
        };
        let max_seq: i64 = last.get("seq");

        let mut changes = Vec::with_capacity(rows.len());
        for row in &rows {
            let deleted: bool = row.get::<i64, _>("deleted") != 0;
            let written: Option<&str> = row.get("hlc");
            let hlc = match written.and_then(Hlc::parse) {
                Some(h) => {
                    self.clock.observe(&h);
                    h
                }
                None => self.clock.tick(self.now_ms()),
            };
            let value = if deleted {
                None
            } else {
                let vtype: &str = row.get("vtype");
                Val::from_log(row, vtype)?.encode()
            };
            changes.push(Change {
                table: row.get("tbl"),
                pk: row.get("pk"),
                column: row.get("col"),
                value,
                hlc,
                deleted,
            });
        }

        self.count_captured(&changes);
        let batch = self.emit_locked(changes).await?;

        let sql = format!("DELETE FROM _replica_log WHERE seq <= ? AND tbl IN ({placeholders})");
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(max_seq);
        for t in tables {
            q = q.bind(t);
        }
        q.execute(pool).await?;
        Ok(Some(batch))
    }

    /// Counters plus the outbox size.
    pub async fn stats(&self) -> anyhow::Result<Stats> {
        let settling = self.settling_tables();
        let outbox_rows: i64 = sqlx::query("SELECT COUNT(*) FROM outbox")
            .fetch_one(self.store.pool())
            .await?
            .get(0);
        Ok(Stats {
            captured: self.counters.captured.load(Relaxed),
            applied: self.counters.applied.load(Relaxed),
            relayed: self.counters.relayed.load(Relaxed),
            echo: self.counters.echo.load(Relaxed),
            outbox_rows: outbox_rows as u64,
            skewed: self.counters.skewed.load(Relaxed),
            reconciled_sent: self.counters.reconciled_sent.load(Relaxed),
            reconciled_received: self.counters.reconciled_received.load(Relaxed),
            settling_tables: settling.len() as u64,
            settling_ms: settling.iter().map(|(_, ms)| *ms).max().unwrap_or(0),
        })
    }

    /// This engine is the one syncing over the mesh: [`stats`] reads it.
    pub(crate) fn set_mesh_engine(self: &Arc<Self>) {
        *MESH_ENGINE.lock() = Some(Arc::downgrade(self));
    }

    /// `changes` were sent on a stream for `origin`.
    pub(crate) fn count_relayed(&self, changes: &[Change]) {
        self.counters
            .relayed
            .fetch_add(changes.len() as u64, Relaxed);
    }

    /// `changes` were sent as repair items during `theuth/records/2` reconciliation.
    pub(crate) fn count_reconciled_sent(&self, changes: &[Change]) {
        self.counters
            .reconciled_sent
            .fetch_add(changes.len() as u64, Relaxed);
    }

    /// `changes` were received as repair items during `theuth/records/2` reconciliation.
    pub(crate) fn count_reconciled_received(&self, changes: &[Change]) {
        self.counters
            .reconciled_received
            .fetch_add(changes.len() as u64, Relaxed);
    }

    /// `changes` were applied from a peer: count them and remember the
    /// column writes so a capture that repeats one is an echo.
    pub(crate) fn count_applied(&self, changes: &[Change]) {
        self.counters
            .applied
            .fetch_add(changes.len() as u64, Relaxed);
        let at_ms = now_ms();
        let mut recent = self.recent.lock();
        for c in changes {
            let Some(column) = &c.column else { continue };
            if c.deleted {
                continue;
            }
            if recent.len() == RECENT_CAP {
                recent.pop_front();
            }
            recent.push_back(Recent {
                table: c.table.clone(),
                pk: c.pk.clone(),
                column: column.clone(),
                value: c.value.clone(),
                at_ms,
            });
        }
    }

    /// `changes` were captured locally: count them, and count as echoes the
    /// ones repeating an applied write of the last [`ECHO_WINDOW`]. Warns
    /// (at most every [`WARN_EVERY`]) when there are any.
    fn count_captured(&self, changes: &[Change]) {
        self.counters
            .captured
            .fetch_add(changes.len() as u64, Relaxed);
        let now = now_ms();
        let echoes = {
            let mut recent = self.recent.lock();
            while recent
                .front()
                .is_some_and(|r| now.saturating_sub(r.at_ms) > ECHO_WINDOW.as_millis() as u64)
            {
                recent.pop_front();
            }
            changes
                .iter()
                .filter(|c| {
                    c.column.as_ref().is_some_and(|col| {
                        recent.iter().any(|r| {
                            r.table == c.table
                                && r.pk == c.pk
                                && r.column == *col
                                && r.value == c.value
                        })
                    })
                })
                .count() as u64
        };
        if echoes == 0 {
            return;
        }
        let total = self.counters.echo.fetch_add(echoes, Relaxed) + echoes;
        let last = self.counters.last_echo_warn_ms.load(Relaxed);
        if now.saturating_sub(last) >= WARN_EVERY.as_millis() as u64
            && self
                .counters
                .last_echo_warn_ms
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_ok()
        {
            let sample = changes
                .iter()
                .find(|c| c.column.is_some())
                .map(|c| format!("{}.{}", c.table, c.pk));
            tracing::warn!(
                "replica: {echoes} captured change(s) echo what a peer just wrote (total {total}); e.g. {}",
                sample.unwrap_or_default()
            );
        }
    }

    /// Publish `changes` as the next batch of this origin: outbox, shadow
    /// clocks, saved clock, feed. Caller holds `write_lock`.
    pub(crate) async fn emit_locked(&self, changes: Vec<Change>) -> anyhow::Result<ChangeBatch> {
        let seq = {
            let mut s = self.next_seq.lock();
            let seq = *s;
            *s += 1;
            seq
        };
        let batch = ChangeBatch {
            origin: self.origin.clone(),
            seq,
            changes,
        };
        let bytes = postcard::to_allocvec(&batch)?;

        let mut tx = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
        store::insert_batch(&mut *tx, &batch.origin, batch.seq, &bytes).await?;
        let mut revived = HashSet::new();
        for c in &batch.changes {
            if c.deleted {
                store::bury(&mut tx, &c.table, &c.pk, &c.hlc).await?;
            } else {
                if revived.insert((c.table.as_str(), c.pk.as_str())) {
                    store::unbury(&mut tx, &c.table, &c.pk).await?;
                }
                if let Some(col) = &c.column {
                    store::set_col_clock(&mut tx, &c.table, &c.pk, col, &c.hlc).await?;
                }
            }
        }
        let (wall, counter) = self.clock.snapshot();
        store::save_clock(&mut *tx, wall, counter).await?;
        tx.commit().await?;

        let _ = self.feed.send(batch.clone());
        Ok(batch)
    }

    /// Persist winning repair changes to `outbox` and publish them on
    /// `v1_repair_feed` so live and reconnecting `theuth/records/1` peers
    /// receive them (without echoing duplicate `TAG_BATCH` frames to v2 peers).
    /// Shadow clocks and tombstones were already committed by `apply_repair`.
    /// Caller holds `write_lock`.
    pub(crate) async fn emit_repair_outbox_locked(
        &self,
        changes: Vec<Change>,
    ) -> anyhow::Result<ChangeBatch> {
        let seq = {
            let mut s = self.next_seq.lock();
            let seq = *s;
            *s += 1;
            seq
        };
        let batch = ChangeBatch {
            origin: self.origin.clone(),
            seq,
            changes,
        };
        let bytes = postcard::to_allocvec(&batch)?;
        store::insert_batch(self.store.pool(), &batch.origin, batch.seq, &bytes).await?;
        let _ = self.v1_repair_feed.send(batch.clone());
        Ok(batch)
    }

    /// True when at least one active stream speaks `theuth/records/2`.
    pub(crate) fn has_connected_v2_peers(&self) -> bool {
        self.active_streams.lock().values().any(|s| s.is_records2())
    }

    /// Queue `changes` to be streamed as `TAG_REPAIR` chunks to every active
    /// `theuth/records/2` peer except `exclude`.
    pub(crate) fn push_repair_to_v2_peers(&self, exclude: Option<&PeerId>, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let active = self.active_streams.lock();
        for (peer, stream) in active.iter() {
            if exclude == Some(peer) {
                continue;
            }
            stream.send_repair(changes.to_vec());
        }
    }

    /// Cancel active `theuth/records/2` stream(s) so `dial()` reconnects and
    /// runs `reconcile_stream`. Only acts when a transport/dialer is registered
    /// (raw duplex streams without a dialer stay open).
    ///
    /// When `target` is `Some(peer)` and `peer` has an active v2 stream, only
    /// that peer is resynced; otherwise (e.g. a relayed batch whose origin is
    /// not a direct peer, or a late `attach`) every active v2 peer is eligible.
    /// Rate-limited to at most once per [`RESYNC_MIN_INTERVAL`] per peer.
    /// Returns the number of v2 streams cancelled.
    pub(crate) fn resync_v2_peers(&self, target: Option<&PeerId>) -> usize {
        if self.transport.lock().is_none() {
            return 0;
        }
        let now = self.now_ms();
        let min_interval_ms = RESYNC_MIN_INTERVAL.as_millis() as u64;
        let cancelled: Vec<(PeerId, crate::sync::ActiveStream)> = {
            let mut active = self.active_streams.lock();
            let candidates: Vec<PeerId> = match target {
                Some(p) if active.get(p).is_some_and(|s| s.is_records2()) => vec![p.clone()],
                _ => active
                    .iter()
                    .filter(|(_, s)| s.is_records2())
                    .map(|(p, _)| p.clone())
                    .collect(),
            };
            let mut last = self.resync_last_ms.lock();
            let mut out = Vec::new();
            for peer in candidates {
                let allowed = match last.get(&peer).copied() {
                    Some(prev) => now.saturating_sub(prev) >= min_interval_ms,
                    None => true,
                };
                if !allowed {
                    continue;
                }
                if let Some(stream) = active.remove(&peer) {
                    last.insert(peer.clone(), now);
                    out.push((peer, stream));
                }
            }
            out
        };
        if cancelled.is_empty() {
            return 0;
        }
        let peers: Vec<PeerId> = cancelled.into_iter().map(|(p, _)| p).collect();
        self.stream_closed.notify_waiters();
        tracing::info!(
            "replica: triggered records/2 resync for {} peer(s): {:?}",
            peers.len(),
            peers
        );
        peers.len()
    }

    /// Periodic background maintenance: prune outbox, retry ready skewed
    /// batches, checkpoint WAL, incrementally vacuum freed pages, and refresh
    /// query planner stats.
    pub async fn maintain(&self) -> anyhow::Result<()> {
        if let Err(e) = self.retry_skewed().await {
            tracing::warn!("replica: retry skewed: {e:#}");
        }
        let pruned = self.prune_outbox().await?;
        if pruned > 0 {
            tracing::debug!("replica: pruned {pruned} outbox row(s)");
        }
        self.store.maintain_pragmas().await
    }

    /// True when no connected peer speaks `records/1` and every known non-stale
    /// peer in `remote_vv` (within [`PEER_RETENTION`]) has proven
    /// `theuth/records/2` (and at least one such peer exists).
    #[cfg(test)]
    pub(crate) fn all_known_peers_records2(&self) -> bool {
        self.all_known_peers_records2_at(self.now_ms())
    }

    pub(crate) fn all_known_peers_records2_at(&self, now_ms: u64) -> bool {
        {
            let active = self.active_streams.lock();
            if active.values().any(|s| !s.is_records2()) {
                return false;
            }
        }
        let retention_ms = PEER_RETENTION.as_millis() as u64;
        let rv = self.remote_vv.lock();
        let mut non_stale = 0usize;
        for (peer, rp) in rv.iter() {
            if *peer == self.origin {
                continue;
            }
            if now_ms.saturating_sub(rp.last_seen_ms) > retention_ms {
                continue;
            }
            non_stale += 1;
            if rp.protocol < crate::sync::PROTO_RECORDS2 {
                return false;
            }
        }
        non_stale > 0
    }

    /// Drop batches every active peer already holds, plus enforce hard
    /// per-origin caps so an offline/retired peer or lone node can never wedge
    /// outbox pruning forever. Always keeps the newest batch (`MAX(seq)`) of
    /// each origin so `next_seq` and `Hello` stay accurate, and never deletes
    /// `col_clock` or `tombstone` data.
    ///
    /// Outbox retention policy:
    /// - Under `theuth/records/2`, catch-up uses range-based set reconciliation
    ///   (Negentropy over `col_clock` + `tombstone`), so the outbox is no longer
    ///   needed for catch-up — only for live relay deduplication (`has_batch`)
    ///   and for `theuth/records/1` peers.
    /// - When **every known non-stale peer in `remote_vv` has proven `records/2`**
    ///   (persisted across restarts in `peer_proto`), the outbox is capped small
    ///   and time-based: [`RECORDS2_OUTBOX_RETENTION`] (24 h age/peer retention),
    ///   [`RECORDS2_OUTBOX_MAX_ROWS_PER_ORIGIN`] (512 rows), and
    ///   [`RECORDS2_OUTBOX_MAX_BYTES_PER_ORIGIN`] (2 MiB) per origin.
    /// - When any known non-stale peer speaks `records/1` (even if currently
    ///   offline), has an unknown protocol, or no non-stale peers exist yet, the
    ///   full `records/1` window stays in effect ([`PEER_RETENTION`] = 7 d,
    ///   10,000 rows, 32 MiB per origin); `records/1` peers that still fall
    ///   behind `oldest_seq` recover via [`Engine::snapshot_batch`].
    pub async fn prune_outbox(&self) -> anyhow::Result<u64> {
        let now = self.now_ms();
        if self.all_known_peers_records2_at(now) {
            let retention_ms = RECORDS2_OUTBOX_RETENTION.as_millis() as u64;
            let mut deleted = self
                .prune_outbox_with_limits(
                    now,
                    retention_ms,
                    RECORDS2_OUTBOX_MAX_ROWS_PER_ORIGIN,
                    RECORDS2_OUTBOX_MAX_BYTES_PER_ORIGIN,
                )
                .await?;
            deleted += self.prune_outbox_by_age(now, retention_ms).await?;
            return Ok(deleted);
        }
        self.prune_outbox_with_limits(
            now,
            PEER_RETENTION.as_millis() as u64,
            OUTBOX_MAX_ROWS_PER_ORIGIN,
            OUTBOX_MAX_BYTES_PER_ORIGIN,
        )
        .await
    }

    pub(crate) async fn prune_outbox_with_limits(
        &self,
        now_ms: u64,
        retention_ms: u64,
        max_rows: u64,
        max_bytes: u64,
    ) -> anyhow::Result<u64> {
        let known = self.store.version_vector().await?;
        if known.is_empty() {
            return Ok(0);
        }

        // 1. Peer-acked floor across active (non-stale) peers.
        let peer_floors: Vec<(PeerId, u64)> = {
            let vv = self.remote_vv.lock();
            let mut active = Vec::with_capacity(vv.len());
            let mut unseen = false;
            let mut had_stale = false;
            let mut peers: HashSet<&PeerId> = known.keys().filter(|p| **p != self.origin).collect();
            peers.extend(vv.keys().filter(|p| **p != self.origin));
            for peer in peers {
                match vv.get(peer) {
                    None => {
                        unseen = true;
                        break;
                    }
                    Some(rp) if now_ms.saturating_sub(rp.last_seen_ms) > retention_ms => {
                        had_stale = true;
                    }
                    Some(rp) => active.push(&rp.vv),
                }
            }
            if unseen {
                Vec::new()
            } else if !active.is_empty() {
                known
                    .keys()
                    .map(|origin| {
                        let min = active
                            .iter()
                            .map(|m| m.get(origin).copied().unwrap_or(0))
                            .min()
                            .unwrap_or(0);
                        (origin.clone(), min)
                    })
                    .collect()
            } else if had_stale {
                // Every known peer has exceeded the retention window; keep only
                // the newest batch per origin (returning peers recover via snapshot).
                known
                    .iter()
                    .map(|(origin, max_seq)| (origin.clone(), *max_seq))
                    .collect()
            } else {
                Vec::new()
            }
        };

        let mut deleted = 0u64;
        for (origin, floor) in peer_floors {
            let Some(&max_seq) = known.get(&origin) else {
                continue;
            };
            deleted +=
                sqlx::query("DELETE FROM outbox WHERE origin = ?1 AND seq < ?2 AND seq < ?3")
                    .bind(&origin.0)
                    .bind(floor as i64)
                    .bind(max_seq as i64)
                    .execute(self.store.pool())
                    .await?
                    .rows_affected();
        }

        // 2. Hard per-origin row & byte caps (always enforced, including lone
        //    nodes or when an unseen peer exists). Never deletes `max_seq`.
        let keep_rows = max_rows.max(1);
        for (origin, &max_seq) in &known {
            deleted += sqlx::query(
                "DELETE FROM outbox WHERE origin = ?1 AND seq < ?2 \
                 AND seq NOT IN (SELECT seq FROM outbox WHERE origin = ?1 ORDER BY seq DESC LIMIT ?3)",
            )
            .bind(&origin.0)
            .bind(max_seq as i64)
            .bind(keep_rows as i64)
            .execute(self.store.pool())
            .await?
            .rows_affected();

            let total_bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(length(batch)), 0) FROM outbox WHERE origin = ?",
            )
            .bind(&origin.0)
            .fetch_one(self.store.pool())
            .await?;
            if (total_bytes.max(0) as u64) > max_bytes {
                let sizes: Vec<(i64, i64)> = sqlx::query_as(
                    "SELECT seq, length(batch) FROM outbox WHERE origin = ? ORDER BY seq DESC",
                )
                .bind(&origin.0)
                .fetch_all(self.store.pool())
                .await?;
                let mut acc = 0u64;
                let mut cutoff_le: Option<i64> = None;
                for (seq, len) in sizes {
                    acc = acc.saturating_add(len.max(0) as u64);
                    if acc > max_bytes && (seq as u64) < max_seq {
                        cutoff_le = Some(seq);
                        break;
                    }
                }
                if let Some(le_seq) = cutoff_le {
                    deleted += sqlx::query(
                        "DELETE FROM outbox WHERE origin = ?1 AND seq <= ?2 AND seq < ?3",
                    )
                    .bind(&origin.0)
                    .bind(le_seq)
                    .bind(max_seq as i64)
                    .execute(self.store.pool())
                    .await?
                    .rows_affected();
                }
            }
        }
        Ok(deleted)
    }

    /// Time-based outbox pruning used when every connected peer speaks
    /// `theuth/records/2`: walks each origin's oldest batches and drops those
    /// whose newest change HLC `wall_ms` is older than `max_age_ms`. Never
    /// deletes `MAX(seq)` of an origin and never touches `col_clock`/`tombstone`.
    pub(crate) async fn prune_outbox_by_age(
        &self,
        now_ms: u64,
        max_age_ms: u64,
    ) -> anyhow::Result<u64> {
        let known = self.store.version_vector().await?;
        let mut deleted = 0u64;
        for (origin, max_seq) in known {
            let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
                "SELECT seq, batch FROM outbox WHERE origin = ?1 AND seq < ?2 ORDER BY seq ASC",
            )
            .bind(&origin.0)
            .bind(max_seq as i64)
            .fetch_all(self.store.pool())
            .await?;
            let mut cutoff_le: Option<i64> = None;
            for (seq, bytes) in rows {
                let Ok(batch) = postcard::from_bytes::<ChangeBatch>(&bytes) else {
                    break;
                };
                let Some(newest_wall_ms) = batch.changes.iter().map(|c| c.hlc.wall_ms).max() else {
                    break;
                };
                if now_ms.saturating_sub(newest_wall_ms) > max_age_ms {
                    cutoff_le = Some(seq);
                } else {
                    break;
                }
            }
            if let Some(le_seq) = cutoff_le {
                deleted +=
                    sqlx::query("DELETE FROM outbox WHERE origin = ?1 AND seq <= ?2 AND seq < ?3")
                        .bind(&origin.0)
                        .bind(le_seq)
                        .bind(max_seq as i64)
                        .execute(self.store.pool())
                        .await?
                        .rows_affected();
            }
        }
        Ok(deleted)
    }
}

/// `PRAGMA table_info`: one pk column and an `hlc TEXT` column, or an error
/// naming the table.
async fn inspect(pool: &SqlitePool, table: &str) -> anyhow::Result<TableInfo> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA table_info({})",
        quote(table)
    )))
    .fetch_all(pool)
    .await
    .with_context(|| format!("table {table}: table_info"))?;
    anyhow::ensure!(!rows.is_empty(), "table {table}: does not exist");
    let mut pk = None;
    let mut columns = Vec::new();
    let mut hlc_ok = false;
    for r in &rows {
        let name: String = r.get("name");
        let ty: String = r.get("type");
        let pk_pos: i64 = r.get("pk");
        if pk_pos == 1 {
            pk = Some(name);
        } else if pk_pos > 1 {
            anyhow::bail!("table {table}: composite primary key is not supported");
        } else if name == "hlc" {
            hlc_ok = ty.to_ascii_uppercase().contains("TEXT");
        } else {
            columns.push(name);
        }
    }
    let pk = pk.ok_or_else(|| anyhow::anyhow!("table {table}: no primary key"))?;
    anyhow::ensure!(hlc_ok, "table {table}: needs an `hlc TEXT` column");
    Ok(TableInfo { pk, columns })
}

async fn install_log(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _replica_log (
            seq     INTEGER PRIMARY KEY AUTOINCREMENT,
            tbl     TEXT    NOT NULL,
            pk      TEXT    NOT NULL,
            col     TEXT,
            vtype   TEXT,
            value,
            deleted INTEGER NOT NULL,
            hlc     TEXT
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Recreate the three triggers; run at every attach so a migration that
/// added a column is picked up.
async fn install_triggers(pool: &SqlitePool, table: &str, info: &TableInfo) -> anyhow::Result<()> {
    let t = quote(table);
    let pk = quote(&info.pk);
    let lit = format!("'{}'", table.replace('\'', "''"));
    let mut sql = String::new();
    for kind in ["ai", "au", "ad"] {
        sql.push_str(&format!(
            "DROP TRIGGER IF EXISTS {};\n",
            quote(&format!("_replica_{kind}_{table}"))
        ));
    }
    sql.push_str(&format!(
        "CREATE TRIGGER {} AFTER INSERT ON {t} BEGIN\n",
        quote(&format!("_replica_ai_{table}"))
    ));
    for c in &info.columns {
        let c = quote(c);
        sql.push_str(&format!(
            "INSERT INTO _replica_log (tbl, pk, col, vtype, value, deleted, hlc) \
             VALUES ({lit}, CAST(NEW.{pk} AS TEXT), '{}', typeof(NEW.{c}), NEW.{c}, 0, NEW.\"hlc\");\n",
            c.trim_matches('"').replace('\'', "''")
        ));
    }
    sql.push_str("END;\n");
    sql.push_str(&format!(
        "CREATE TRIGGER {} AFTER UPDATE ON {t} BEGIN\n",
        quote(&format!("_replica_au_{table}"))
    ));
    for c in &info.columns {
        let c = quote(c);
        sql.push_str(&format!(
            "INSERT INTO _replica_log (tbl, pk, col, vtype, value, deleted, hlc) \
             SELECT {lit}, CAST(NEW.{pk} AS TEXT), '{}', typeof(NEW.{c}), NEW.{c}, 0, \
             CASE WHEN NEW.\"hlc\" IS NOT OLD.\"hlc\" THEN NEW.\"hlc\" END \
             WHERE NEW.{c} IS NOT OLD.{c};\n",
            c.trim_matches('"').replace('\'', "''")
        ));
    }
    sql.push_str("END;\n");
    sql.push_str(&format!(
        "CREATE TRIGGER {} AFTER DELETE ON {t} BEGIN\n\
         INSERT INTO _replica_log (tbl, pk, col, vtype, value, deleted, hlc) \
         VALUES ({lit}, CAST(OLD.{pk} AS TEXT), NULL, NULL, NULL, 1, NULL);\nEND;",
        quote(&format!("_replica_ad_{table}"))
    ));
    // ponytail: a pk rewrite (UPDATE … SET pk = …) is logged as column writes under the new pk
    // and no delete of the old one; split into delete + insert if a plugin ever does that.
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await?;
    Ok(())
}

/// Double-quote an identifier.
pub(crate) fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Handle to a set of replicated tables on one pool, returned by
/// [`Engine::attach`]. Cloneable; dropping every clone does not detach.
#[derive(Clone)]
pub struct ReplicaHandle {
    pub(crate) engine: Arc<Engine>,
    pub(crate) pool: SqlitePool,
    pub(crate) tables: Arc<[String]>,
}

impl std::fmt::Debug for ReplicaHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplicaHandle")
            .field("origin", &self.engine.origin)
            .field("tables", &self.tables)
            .finish()
    }
}

impl ReplicaHandle {
    /// Change notifications for the UI and for anyone projecting rows
    /// elsewhere: every batch captured here or applied from a peer, `origin`
    /// preserved. A lagging receiver sees `Lagged`, never a stop.
    pub fn subscribe(&self) -> broadcast::Receiver<ChangeBatch> {
        self.engine.subscribe()
    }

    /// This replica's origin id (the `origin` of batches written here).
    pub fn origin(&self) -> &PeerId {
        &self.engine.origin
    }

    /// 254 P5: wait until these tables' reconciliation is over — at once for
    /// [`Engine::attach`], when the background task of
    /// [`Engine::attach_deferred`] ends otherwise (its parked changes applied
    /// and published on the feed). For start-time one-shot readers that must
    /// see what peers wrote while this engine was down.
    pub async fn settled(&self) {
        let mut rx = self.engine.settle_gen.subscribe();
        loop {
            if !self.tables.iter().any(|t| self.engine.is_settling(t)) {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Whether these tables' reconciliation is over ([`Self::settled`] would return at once).
    pub fn is_settled(&self) -> bool {
        !self.tables.iter().any(|t| self.engine.is_settling(t))
    }

    /// A fresh HLC at least `wall_ms`, in text form for an `hlc` column.
    pub fn stamp(&self, wall_ms: u64) -> Hlc {
        self.engine.stamp(wall_ms)
    }

    /// Capture pending writes now instead of at the next poll; returns the
    /// batch if there was anything.
    pub async fn flush(&self) -> anyhow::Result<Option<ChangeBatch>> {
        self.engine.capture(&self.pool, &self.tables).await
    }

    /// Announce every row of these tables that carries no `hlc` — written
    /// before the attach (a pre-existing table joining replication) or by a
    /// writer that does not stamp — as one change per column, then stamp the
    /// rows so the next call skips them. The update trigger logs nothing for
    /// a stamp-only write, hence the explicit announce. Returns the row count.
    pub async fn announce_unstamped(&self) -> anyhow::Result<u64> {
        let _guard = self.engine.write_lock.lock().await;
        let mut n = 0;
        for table in self.tables.iter() {
            let attached = self.engine.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            let (t, pk) = (quote(table), quote(&attached.info.pk));
            let pks: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT CAST({pk} AS TEXT) FROM {t} WHERE \"hlc\" IS NULL"
            )))
            .fetch_all(&self.pool)
            .await?;
            if pks.is_empty() {
                continue;
            }
            let stamp = self.engine.clock.tick(now_ms());
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {t} SET \"hlc\" = ? WHERE \"hlc\" IS NULL"
            )))
            .bind(stamp.to_text())
            .execute(&self.pool)
            .await?;
            let mut changes = Vec::with_capacity(pks.len() * attached.info.columns.len());
            for (pk,) in &pks {
                changes.extend(
                    self.engine
                        .row_as_changes(&attached, table, pk, &stamp)
                        .await?,
                );
            }
            self.engine.emit_locked(changes).await?;
            n += pks.len() as u64;
        }
        Ok(n)
    }

    /// 182: announce again the rows of `table` matching `filter` (one `?`,
    /// bound to `arg`) — only `columns` when given — as one batch of this
    /// origin, each column under the clock it already holds. LWW-safe: a peer
    /// with a newer write keeps it, a peer that holds the same clock applies a
    /// no-op; a peer that skipped the column (its schema lacked it when the
    /// original batch arrived, and it recorded the batch anyway) gets it now.
    /// Returns the row count.
    pub async fn reannounce(
        &self,
        table: &str,
        filter: &str,
        arg: &str,
        columns: Option<&[&str]>,
    ) -> anyhow::Result<u64> {
        let _guard = self.engine.write_lock.lock().await;
        let attached = self.engine.tables.lock().get(table).cloned();
        let Some(attached) = attached else {
            anyhow::bail!("table {table}: not attached");
        };
        let pks: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT CAST({} AS TEXT) FROM {} WHERE {filter}",
            quote(&attached.info.pk),
            quote(table)
        )))
        .bind(arg)
        .fetch_all(&self.pool)
        .await?;
        let mut changes = Vec::new();
        for (pk,) in &pks {
            let mut row = self
                .engine
                .row_as_changes(&attached, table, pk, &Hlc::stand_in())
                .await?;
            if let Some(cols) = columns {
                row.retain(|c| c.column.as_deref().is_some_and(|n| cols.contains(&n)));
            }
            changes.extend(row);
        }
        if !changes.is_empty() {
            self.engine.emit_locked(changes).await?;
        }
        Ok(pks.len() as u64)
    }

    /// Announce this engine's own `engine_stats` row (`own_id`, the mesh id
    /// the row is keyed by) again as a fresh write: every column under one
    /// new stamp, changed or not. A peer that dropped columns it did not know
    /// yet (an older build) recorded the batch anyway, so sync never ships it
    /// again and the update trigger logs only changed columns. Returns
    /// `false` when the row is absent. Single-writer rows owned by this
    /// engine only: `own_id` must be the caller's own id — any other row
    /// would get a stale copy stamped over newer writes.
    pub async fn restamp_own_stats(&self, own_id: &str) -> anyhow::Result<bool> {
        self.restamp(RESTAMPABLE, own_id).await
    }

    /// [`ReplicaHandle::restamp_own_stats`] for `table`; refuses every table
    /// but [`RESTAMPABLE`] (multi-writer tables — tasks, agents, schedules,
    /// `mesh_meta` — would have newer data clobbered).
    pub(crate) async fn restamp(&self, table: &str, pk: &str) -> anyhow::Result<bool> {
        if table != RESTAMPABLE {
            anyhow::bail!("restamp {table}: only single-writer {RESTAMPABLE} rows");
        }
        let _guard = self.engine.write_lock.lock().await;
        let attached = self.engine.tables.lock().get(table).cloned();
        let Some(attached) = attached else {
            anyhow::bail!("table {table}: not attached");
        };
        // Pending log rows first: captured after this they would replace the
        // fresh shadow clocks with their older stamps.
        self.engine
            .capture_locked(&attached.pool, &[table.to_owned()])
            .await?;
        let stamp = self.engine.clock.tick(now_ms());
        // `hlc` is no replicated column: the trigger logs nothing for this.
        let hit = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {} SET \"hlc\" = ? WHERE {} = ?",
            quote(table),
            quote(&attached.info.pk)
        )))
        .bind(stamp.to_text())
        .bind(pk)
        .execute(&attached.pool)
        .await?
        .rows_affected();
        if hit == 0 {
            return Ok(false);
        }
        let mut changes = self
            .engine
            .row_as_changes(&attached, table, pk, &stamp)
            .await?;
        for c in &mut changes {
            c.hlc = stamp.clone();
        }
        self.engine.emit_locked(changes).await?;
        Ok(true)
    }

    /// The tables this handle replicates.
    pub fn tables(&self) -> &[String] {
        &self.tables
    }
}

/// The one table whose rows each have a single writer, the engine they name:
/// the only one [`ReplicaHandle::restamp`] touches.
const RESTAMPABLE: &str = "engine_stats";

#[cfg(test)]
mod tests {
    use super::*;

    async fn outbox_seqs(engine: &Engine, origin: &PeerId) -> Vec<i64> {
        sqlx::query_scalar("SELECT seq FROM outbox WHERE origin = ? ORDER BY seq ASC")
            .bind(&origin.0)
            .fetch_all(engine.store.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn prune_outbox_ignores_expired_peer_and_persists_peer_vv() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("replica.sqlite");
        let engine = Engine::open(&db_path).await.unwrap();
        let me = engine.origin().clone();

        for _ in 0..5 {
            engine.emit_locked(Vec::new()).await.unwrap();
        }
        assert_eq!(outbox_seqs(&engine, &me).await, vec![1, 2, 3, 4, 5]);

        let stale = PeerId("stale-peer".into());
        let active = PeerId("active-peer".into());
        let stale_vv: HashMap<PeerId, u64> = [(me.clone(), 1)].into_iter().collect();
        let active_vv: HashMap<PeerId, u64> = [(me.clone(), 5)].into_iter().collect();

        engine.learn_at(&stale, &stale_vv, 1_000);
        engine
            .store
            .save_peer_vv(&stale, &stale_vv, 1_000)
            .await
            .unwrap();
        engine.learn_at(&active, &active_vv, 9_000);
        engine
            .store
            .save_peer_vv(&active, &active_vv, 9_000)
            .await
            .unwrap();

        // Both peers are fresh at t=9_500 with retention=10_000: stale peer pins at seq 1.
        assert_eq!(
            engine
                .prune_outbox_with_limits(9_500, 10_000, 10_000, 32 * 1024 * 1024)
                .await
                .unwrap(),
            0
        );

        // With retention=1_000 at t=9_500, `stale` (8_500 ms old) is expired and ignored;
        // `active` acked seq 5 so seqs 1..=4 are pruned while seq 5 stays.
        let deleted = engine
            .prune_outbox_with_limits(9_500, 1_000, 10_000, 32 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(deleted, 4);
        assert_eq!(outbox_seqs(&engine, &me).await, vec![5]);

        // Reopen engine: `peer_vv` reloads persisted remote_vv + last_seen_ms.
        drop(engine);
        let reopened = Engine::open(&db_path).await.unwrap();
        {
            let rv = reopened.remote_vv.lock();
            assert_eq!(rv.get(&stale).map(|p| p.last_seen_ms), Some(1_000));
            assert_eq!(rv.get(&active).map(|p| p.last_seen_ms), Some(9_000));
        }
        // Emit 3 more batches (seqs 6..=8). At t=20_000 both peers are expired, so
        // prune_outbox drops seqs 5..=7 and keeps only MAX(seq) = 8.
        for _ in 0..3 {
            reopened.emit_locked(Vec::new()).await.unwrap();
        }
        assert_eq!(outbox_seqs(&reopened, &me).await, vec![5, 6, 7, 8]);
        let deleted = reopened
            .prune_outbox_with_limits(20_000, 1_000, 10_000, 32 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(deleted, 3);
        assert_eq!(outbox_seqs(&reopened, &me).await, vec![8]);
    }

    #[tokio::test]
    async fn prune_outbox_enforces_row_and_byte_caps_for_lone_node() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let me = engine.origin().clone();

        for i in 0..6 {
            let payload = Change {
                table: "items".into(),
                pk: format!("k{i}"),
                column: Some("val".into()),
                value: crate::value::Val::Text("x".repeat(1024)).encode(),
                hlc: engine.stamp(1_000 + i),
                deleted: false,
            };
            engine.emit_locked(vec![payload]).await.unwrap();
        }
        assert_eq!(outbox_seqs(&engine, &me).await, vec![1, 2, 3, 4, 5, 6]);

        // Lone node (no peers): row cap = 3 prunes seqs 1..=3.
        let deleted = engine
            .prune_outbox_with_limits(10_000, 1_000, 3, 32 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(deleted, 3);
        assert_eq!(outbox_seqs(&engine, &me).await, vec![4, 5, 6]);

        // Byte cap = 1_500 (each batch is ~1 KB): keeps only MAX(seq) = 6 (plus at most 1 if under cap).
        let deleted = engine
            .prune_outbox_with_limits(10_000, 1_000, 100, 500)
            .await
            .unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(outbox_seqs(&engine, &me).await, vec![6]);
    }
}
