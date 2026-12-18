//! Writer thread: follower, backfill, reconciliation, rebuild, optimise (235 §5.4). Lane A.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use parking_lot::{Condvar, Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::oneshot;

use super::config::LogConfig;
use super::extract::{ExtractedEvent, ToolResultMeta, parse_timestamp_ms, try_extract_message};
use super::schema::{
    self, META_CURSOR, META_FTS_PENDING, META_LAST_OPTIMIZE, META_SOURCE_PATH, META_TRI_PENDING,
};
use super::{LogIndexState, LogIndexStatus, LogNotice};

/// Maximum `messages` rows pulled from `sessions.sqlite` per follower batch (brief / 235 §5.4).
const BATCH_SIZE: i64 = 2_000;
/// Periodic follower poll interval when idle (brief).
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Short backoff after a transient `SQLITE_BUSY` / `SQLITE_LOCKED` error.
const BUSY_RETRY_INTERVAL: Duration = Duration::from_millis(150);
/// Periodic per-session reconciliation cadence when idle.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
/// Optimize FTS5 shadow tables after this many newly indexed event rows (brief / 235 §5.4).
const OPTIMIZE_EVERY_ROWS: u64 = 50_000;
/// Cap on in-memory `(session_id, call_id) -> tool_name` cache entries.
const CALL_CACHE_CAP: usize = 50_000;
/// Default backfill wall-time duty cycle percentage (`1..=100`). At `20`, backfill
/// works at most ~20% of wall time (`sleep = 4 * work`) between full batches.
const DEFAULT_BACKFILL_DUTY_PCT: u32 = 20;
const MIN_BACKFILL_DUTY_PCT: u32 = 1;
const MAX_BACKFILL_DUTY_PCT: u32 = 100;
/// Cap on a single inter-batch backfill sleep so transient stalls do not pause backfill
/// for an unexpectedly long interval.
const MAX_BACKFILL_SLEEP: Duration = Duration::from_secs(5);

/// Parse the backfill duty cycle override (`1..=100`); defaults to [`DEFAULT_BACKFILL_DUTY_PCT`].
fn parse_backfill_duty_pct(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .map(|v| v.clamp(MIN_BACKFILL_DUTY_PCT, MAX_BACKFILL_DUTY_PCT))
        .unwrap_or(DEFAULT_BACKFILL_DUTY_PCT)
}

/// Read the backfill duty cycle from `THEUTH_LOG_BACKFILL_DUTY_PCT`
/// (or `THEUTH_AGENT__LOG__BACKFILL_DUTY_PCT` following the `THEUTH_<SECTION>__<KEY>` convention).
fn backfill_duty_pct() -> u32 {
    let raw = std::env::var("THEUTH_LOG_BACKFILL_DUTY_PCT")
        .ok()
        .or_else(|| std::env::var("THEUTH_AGENT__LOG__BACKFILL_DUTY_PCT").ok());
    parse_backfill_duty_pct(raw.as_deref())
}

/// Compute the sleep duration after a backfill batch of length `work` to stay within
/// `duty_pct`% wall-time duty cycle: `work / (work + sleep) = duty / 100`,
/// i.e. `sleep = work * (100 - duty) / duty`, clamped to `max_sleep`.
fn backfill_pace_sleep(work: Duration, duty_pct: u32, max_sleep: Duration) -> Duration {
    if work.is_zero() {
        return Duration::ZERO;
    }
    let duty = duty_pct.clamp(MIN_BACKFILL_DUTY_PCT, MAX_BACKFILL_DUTY_PCT);
    if duty >= MAX_BACKFILL_DUTY_PCT {
        return Duration::ZERO;
    }
    let sleep_ns = work
        .as_nanos()
        .saturating_mul(u128::from(MAX_BACKFILL_DUTY_PCT - duty))
        / u128::from(duty);
    let sleep = Duration::from_nanos(sleep_ns.min(u128::from(u64::MAX)) as u64);
    sleep.min(max_sleep)
}

/// Best-effort lower the writer thread's priority on Linux so background
/// backfill never starves foreground Tokio workers or desktop tunnels.
/// On macOS, the duty-cycle pacing already covers backfill without risking
/// `PRIO_DARWIN_BG` I/O throttling on live indexing or lock priority inversion.
fn lower_writer_thread_priority() {
    #[cfg(target_os = "linux")]
    {
        // On Linux, `PRIO_PROCESS` with `who = 0` adjusts only the calling kernel thread.
        // Bump niceness by +10 (at least nice 10, capped at 19) so even under a service
        // unit with `Nice=5` the log-index thread yields to Tokio workers.
        // SAFETY: `getpriority`/`setpriority` are thread-safe libc syscalls with scalar arguments.
        unsafe {
            let current = libc::getpriority(libc::PRIO_PROCESS, 0);
            let target = current.saturating_add(10).clamp(10, 19);
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, target);
        }
    }
}

/// Writer-preferring readers-writer gate protecting `log.sqlite` file swaps/deletes.
///
/// Readers hold an owned [`SwapReadGuard`] for the full lifetime of their `rusqlite::Connection`
/// (via [`super::LogReader`]) so `do_rebuild()` and `do_delete()` wait for all open readers to
/// close their file descriptors and WAL/SHM mappings before unlinking or renaming `log.sqlite`.
pub(crate) struct SwapGate {
    state: Mutex<SwapGateState>,
    cv: Condvar,
}

struct SwapGateState {
    readers: usize,
    writers_waiting: usize,
    writer_active: bool,
}

pub(crate) struct SwapReadGuard {
    gate: Arc<SwapGate>,
}

pub(crate) struct SwapWriteGuard<'a> {
    gate: &'a SwapGate,
}

impl SwapGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SwapGateState {
                readers: 0,
                writers_waiting: 0,
                writer_active: false,
            }),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn read(self: &Arc<Self>) -> SwapReadGuard {
        let mut st = self.state.lock();
        while st.writer_active || st.writers_waiting > 0 {
            self.cv.wait(&mut st);
        }
        st.readers += 1;
        SwapReadGuard {
            gate: Arc::clone(self),
        }
    }

    pub(crate) fn write(&self) -> SwapWriteGuard<'_> {
        let mut st = self.state.lock();
        st.writers_waiting += 1;
        while st.writer_active || st.readers > 0 {
            self.cv.wait(&mut st);
        }
        st.writers_waiting -= 1;
        st.writer_active = true;
        SwapWriteGuard { gate: self }
    }
}

impl Drop for SwapReadGuard {
    fn drop(&mut self) {
        let mut st = self.gate.state.lock();
        st.readers -= 1;
        if st.readers == 0 {
            self.gate.cv.notify_all();
        }
    }
}

impl Drop for SwapWriteGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.gate.state.lock();
        st.writer_active = false;
        self.gate.cv.notify_all();
    }
}

/// Serialized marker row passed to the writer thread.
#[derive(Clone, Debug)]
pub(crate) struct MarkerRow {
    pub from_seq: i64,
    pub to_seq: i64,
    pub body: String,
}

/// Commands sent from `LogIndex` handles to the writer thread.
pub(crate) enum WriterCmd {
    ConfigUpdated(LogConfig),
    Rebuild(oneshot::Sender<Result<()>>),
    Delete(oneshot::Sender<Result<()>>),
    AppendMarkers {
        uuid: String,
        rows: Vec<MarkerRow>,
        reply: oneshot::Sender<Result<()>>,
    },
    ReplaceMarkers {
        uuid: String,
        rows: Vec<MarkerRow>,
        reply: oneshot::Sender<Result<()>>,
    },
    SetPreviousMode {
        uuid: String,
        mode: String,
        reply: oneshot::Sender<Result<()>>,
    },
}

/// Live status snapshot shared between the writer thread and readers.
#[derive(Clone, Debug)]
pub(crate) struct SharedState {
    pub status: LogIndexStatus,
    pub cursor: i64,
    pub fts_pending: bool,
}

/// Wake/command mailbox between `LogSink` / `LogIndex` and the writer thread.
pub(crate) struct Signal {
    state: Mutex<QueueState>,
    cv: Condvar,
    shutdown_flag: Arc<AtomicBool>,
}

struct QueueState {
    woke: bool,
    shutdown: bool,
    deleted: Vec<runtime::SessionId>,
    cmds: VecDeque<WriterCmd>,
}

impl Signal {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                woke: true,
                shutdown: false,
                deleted: Vec::new(),
                cmds: VecDeque::new(),
            }),
            cv: Condvar::new(),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) fn send_notice(&self, notice: LogNotice) {
        let mut q = self.state.lock();
        if q.shutdown {
            return;
        }
        match notice {
            LogNotice::Wake => q.woke = true,
            LogNotice::SessionsDeleted(ids) => q.deleted.extend(ids),
        }
        self.cv.notify_one();
    }

    pub(crate) fn send_cmd(&self, cmd: WriterCmd) -> Result<()> {
        let mut q = self.state.lock();
        if q.shutdown {
            return Err(anyhow!("log index writer is shut down"));
        }
        q.cmds.push_back(cmd);
        self.cv.notify_one();
        Ok(())
    }

    pub(crate) fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        let mut q = self.state.lock();
        q.shutdown = true;
        self.cv.notify_all();
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
    }

    fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown_flag)
    }
}

struct BatchDrain {
    shutdown: bool,
    woke: bool,
    deleted: Vec<runtime::SessionId>,
    cmds: Vec<WriterCmd>,
}

impl Signal {
    fn drain_locked(q: &mut QueueState) -> BatchDrain {
        let woke = std::mem::replace(&mut q.woke, false);
        let deleted = std::mem::take(&mut q.deleted);
        let cmds: Vec<WriterCmd> = q.cmds.drain(..).collect();
        BatchDrain {
            shutdown: q.shutdown,
            woke,
            deleted,
            cmds,
        }
    }

    fn drain_now(&self) -> BatchDrain {
        let mut q = self.state.lock();
        Self::drain_locked(&mut q)
    }

    fn wait_or_poll(&self, timeout: Duration) -> BatchDrain {
        let mut q = self.state.lock();
        if !q.shutdown && !q.woke && q.deleted.is_empty() && q.cmds.is_empty() {
            let _ = self.cv.wait_for(&mut q, timeout);
        }
        Self::drain_locked(&mut q)
    }

    /// Sleep up to `timeout` between backfill batches, waking early only on
    /// shutdown or an explicit command so live `Wake` notices do not defeat pacing.
    fn wait_backfill_pace(&self, timeout: Duration) -> BatchDrain {
        let mut q = self.state.lock();
        if !timeout.is_zero() && !q.shutdown && q.cmds.is_empty() {
            let deadline = Instant::now() + timeout;
            while !q.shutdown && q.cmds.is_empty() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() || self.cv.wait_for(&mut q, rem).timed_out() {
                    break;
                }
            }
        }
        Self::drain_locked(&mut q)
    }

    /// Sleep up to `timeout` during a rebuild batch loop, waking early only on shutdown
    /// (without draining queued commands).
    fn wait_shutdown_for(&self, timeout: Duration) {
        if timeout.is_zero() {
            return;
        }
        let mut q = self.state.lock();
        let deadline = Instant::now() + timeout;
        while !q.shutdown {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() || self.cv.wait_for(&mut q, rem).timed_out() {
                break;
            }
        }
    }

    /// Wait indefinitely while the index is disabled or deleted: only explicit
    /// commands (`ConfigUpdated`, `Rebuild`, etc.) or shutdown wake the thread.
    fn wait_until_cmd_or_shutdown(&self) -> BatchDrain {
        let mut q = self.state.lock();
        while !q.shutdown && q.cmds.is_empty() {
            q.woke = false;
            q.deleted.clear();
            self.cv.wait(&mut q);
        }
        Self::drain_locked(&mut q)
    }
}

/// Initialization arguments for spawning the background writer thread.
pub(crate) struct WriterInit {
    pub path: PathBuf,
    pub sessions_db: PathBuf,
    pub cfg: LogConfig,
    pub cfg_shared: Arc<RwLock<LogConfig>>,
    pub signal: Arc<Signal>,
    pub shared: Arc<RwLock<SharedState>>,
    pub swap_gate: Arc<SwapGate>,
    pub initial_conn: Option<Connection>,
    pub initial_needs_rebuild: bool,
}

/// Spawn the writer thread for an open `LogIndex`.
pub(crate) fn spawn_writer(init: WriterInit) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("theuth-log-index".to_owned())
        .spawn(move || {
            lower_writer_thread_priority();
            let mut worker = WriterWorker::new(init);
            worker.run();
        })
        .context("spawn log index writer thread")
}

struct SessionMeta {
    title: Option<String>,
    kind: Option<String>,
    created: Option<i64>,
    stream_of: Option<String>,
    stream_label: Option<String>,
}

struct PreparedMessage {
    session_id: String,
    seq: i64,
    at_ms: Option<i64>,
    events: Vec<ExtractedEvent>,
}

struct SavedMarker {
    uuid: String,
    n: i64,
    from_seq: i64,
    to_seq: i64,
    body: String,
}

struct SavedState {
    uuid: String,
    previous_mode: Option<String>,
}

struct SourceSessionStats {
    max_seq: i64,
    count: i64,
}

struct LocalSessionStats {
    sid: i64,
    uuid: String,
    title: Option<String>,
    stream_of: Option<String>,
    stream_label: Option<String>,
    max_seq: Option<i64>,
    distinct_seqs: i64,
}

/// Installs a SQLite progress handler that aborts long-running FTS/trigram operations
/// as soon as `shutdown_flag` is set, and always clears the handler on drop.
struct ShutdownProgressGuard<'a> {
    conn: &'a Connection,
}

impl<'a> ShutdownProgressGuard<'a> {
    fn install(conn: &'a Connection, shutdown_flag: Arc<AtomicBool>) -> Self {
        let _ = conn.progress_handler(1_000, Some(move || shutdown_flag.load(Ordering::Acquire)));
        Self { conn }
    }
}

impl Drop for ShutdownProgressGuard<'_> {
    fn drop(&mut self) {
        let _ = self.conn.progress_handler(0, None::<fn() -> bool>);
    }
}

/// Ensures temporary `.rebuild` database files are removed on error or shutdown abort.
struct TempDbCleanup<'a> {
    path: &'a Path,
    armed: bool,
}

impl<'a> TempDbCleanup<'a> {
    fn new(path: &'a Path) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDbCleanup<'_> {
    fn drop(&mut self) {
        if self.armed {
            remove_db_files(self.path);
        }
    }
}

struct WriterWorker {
    path: PathBuf,
    sessions_db: PathBuf,
    cfg: LogConfig,
    cfg_shared: Arc<RwLock<LogConfig>>,
    signal: Arc<Signal>,
    shared: Arc<RwLock<SharedState>>,
    swap_gate: Arc<SwapGate>,
    log_conn: Option<Connection>,
    sessions_conn: Option<Connection>,
    needs_rebuild: bool,
    cursor: i64,
    fts_pending: bool,
    trigram_present: bool,
    rows_since_optimize: u64,
    sid_cache: HashMap<String, i64>,
    call_cache: HashMap<(String, String), String>,
    /// Tracks `(src_max_seq, src_msg_count)` already reconciled per session UUID so
    /// messages that legitimately extract to 0 events are not rescanned repeatedly.
    reconciled_stats: HashMap<String, (i64, i64)>,
    last_reconcile: Instant,
    reconcile_needed: bool,
    backfill_duty_pct: u32,
    /// UNF-25: reads this file's checkpoint results and warns on a WAL that is
    /// oversize or keeps growing.
    wal_watch: platform::wal::WalWatch,
}

impl WriterWorker {
    fn new(init: WriterInit) -> Self {
        let (cursor, fts_pending, trigram_present) = if let Some(ref conn) = init.initial_conn {
            let c = schema::get_meta(conn, META_CURSOR)
                .ok()
                .flatten()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let fp = schema::get_meta(conn, META_FTS_PENDING)
                .ok()
                .flatten()
                .as_deref()
                == Some("1");
            let tp = schema::has_trigram_table(conn).unwrap_or(false);
            (c, fp, tp)
        } else {
            (0, false, false)
        };

        Self {
            wal_watch: platform::wal::WalWatch::new("log.sqlite", init.path.clone()),
            path: init.path,
            sessions_db: init.sessions_db,
            cfg: init.cfg,
            cfg_shared: init.cfg_shared,
            signal: init.signal,
            shared: init.shared,
            swap_gate: init.swap_gate,
            log_conn: init.initial_conn,
            sessions_conn: None,
            needs_rebuild: init.initial_needs_rebuild,
            cursor,
            fts_pending,
            trigram_present,
            rows_since_optimize: 0,
            sid_cache: HashMap::new(),
            call_cache: HashMap::new(),
            reconciled_stats: HashMap::new(),
            last_reconcile: Instant::now() - RECONCILE_INTERVAL,
            reconcile_needed: true,
            backfill_duty_pct: backfill_duty_pct(),
        }
    }

    fn run(&mut self) {
        if self.needs_rebuild && self.cfg.index && !self.signal.is_shutdown() {
            self.needs_rebuild = false;
            if let Err(e) = self.do_rebuild()
                && !self.signal.is_shutdown()
            {
                tracing::warn!("log index startup rebuild failed: {e:#}");
                self.set_error(format!("{e:#}"));
            }
        }

        // Reconcile trigram table with initial config if already open.
        if self.cfg.index
            && self.log_conn.is_some()
            && !self.signal.is_shutdown()
            && let Err(e) = self.reconcile_trigram()
            && !self.signal.is_shutdown()
        {
            tracing::warn!("log index trigram reconcile failed: {e:#}");
        }

        let mut caught_up = false;
        let mut transient_retry = false;
        let mut last_backfill_work = Duration::ZERO;
        loop {
            if self.signal.is_shutdown() {
                break;
            }

            let batch = if !self.cfg.index || self.log_conn.is_none() {
                transient_retry = false;
                last_backfill_work = Duration::ZERO;
                self.signal.wait_until_cmd_or_shutdown()
            } else if transient_retry {
                transient_retry = false;
                last_backfill_work = Duration::ZERO;
                self.signal.wait_or_poll(BUSY_RETRY_INTERVAL)
            } else if caught_up {
                last_backfill_work = Duration::ZERO;
                self.signal.wait_or_poll(POLL_INTERVAL)
            } else {
                // Backfill in progress: pace batches with a duty-cycle sleep so
                // foreground readers, turns, and desktop tunnels are not starved.
                let sleep = backfill_pace_sleep(
                    last_backfill_work,
                    self.backfill_duty_pct,
                    MAX_BACKFILL_SLEEP,
                );
                if sleep.is_zero() {
                    thread::yield_now();
                    self.signal.drain_now()
                } else {
                    self.signal.wait_backfill_pace(sleep)
                }
            };

            if batch.shutdown || self.signal.is_shutdown() {
                break;
            }

            // Process explicit commands first.
            for cmd in batch.cmds {
                if self.signal.is_shutdown() {
                    return;
                }
                self.handle_cmd(cmd);
            }

            if self.signal.is_shutdown() {
                break;
            }

            // Process session deletions before following new rows.
            if !batch.deleted.is_empty() {
                let uuids: Vec<String> = batch.deleted.iter().map(ToString::to_string).collect();
                match self.delete_session_uuids(&uuids) {
                    Ok(()) => {
                        self.reconcile_needed = true;
                    }
                    Err(e) if is_anyhow_busy_or_locked(&e) => {
                        tracing::debug!(
                            "log index delete sessions transient busy/locked; will retry: {e:#}"
                        );
                        self.reconcile_needed = true;
                        transient_retry = true;
                    }
                    Err(e) => {
                        tracing::warn!("log index delete sessions failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                    }
                }
            }

            if !self.cfg.index || self.log_conn.is_none() {
                caught_up = true;
                continue;
            }

            if batch.woke {
                self.reconcile_needed = true;
            }

            let step_start = Instant::now();
            match self.step_follower() {
                Ok(more) => {
                    caught_up = !more;
                    last_backfill_work = if more {
                        step_start.elapsed()
                    } else {
                        Duration::ZERO
                    };
                }
                Err(e) if is_anyhow_busy_or_locked(&e) => {
                    tracing::debug!("log index follower transient busy/locked; will retry: {e:#}");
                    transient_retry = true;
                    caught_up = true;
                    last_backfill_work = Duration::ZERO;
                    continue;
                }
                Err(e) => {
                    if !self.signal.is_shutdown() {
                        tracing::warn!("log index follower step failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                    }
                    caught_up = true;
                    last_backfill_work = Duration::ZERO;
                    continue;
                }
            }

            // Once caught up on the fast path, run per-session reconciliation on wakes,
            // deletes, or periodic sweeps (catching reused rowids, remote deletes, and
            // updated session titles).
            if caught_up
                && !self.fts_pending
                && (self.reconcile_needed || self.last_reconcile.elapsed() >= RECONCILE_INTERVAL)
            {
                match self.reconcile_sessions(None) {
                    Ok(()) => {}
                    Err(e) if is_anyhow_busy_or_locked(&e) => {
                        tracing::debug!(
                            "log index reconcile transient busy/locked; will retry: {e:#}"
                        );
                        self.reconcile_needed = true;
                        transient_retry = true;
                    }
                    Err(e) => {
                        if !self.signal.is_shutdown() {
                            tracing::warn!("log index reconcile failed: {e:#}");
                            self.set_error(format!("{e:#}"));
                        }
                    }
                }
            }
        }
    }

    /// Handle one command.
    fn handle_cmd(&mut self, cmd: WriterCmd) {
        match cmd {
            WriterCmd::ConfigUpdated(new_cfg) => {
                self.cfg = new_cfg;
                if !self.cfg.index {
                    let _guard = self.swap_gate.write();
                    self.log_conn = None;
                    self.sid_cache.clear();
                    self.call_cache.clear();
                    self.reconciled_stats.clear();
                    let mut st = self.shared.write();
                    st.status.state = LogIndexState::Off;
                    st.status.error = None;
                    return;
                }
                if self.log_conn.is_none() {
                    if let Err(e) = self.reopen_or_create() {
                        tracing::warn!("log index reopen failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                        return;
                    }
                    self.reconcile_needed = true;
                }
                if self.needs_rebuild {
                    self.needs_rebuild = false;
                    if let Err(e) = self.do_rebuild()
                        && !self.signal.is_shutdown()
                    {
                        tracing::warn!("log index rebuild on reopen failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                    }
                    return;
                }
                if self.log_conn.is_some() {
                    if let Err(e) = self.reconcile_trigram() {
                        if !self.signal.is_shutdown() {
                            tracing::warn!("log index trigram update failed: {e:#}");
                            self.set_error(format!("{e:#}"));
                        }
                    } else {
                        let force = if self.shared.read().status.state == LogIndexState::Off {
                            Some(LogIndexState::Building)
                        } else {
                            None
                        };
                        self.refresh_status_counts(force);
                    }
                }
            }
            WriterCmd::Rebuild(reply) => {
                let res = self.do_rebuild();
                if let Err(ref e) = res
                    && !self.signal.is_shutdown()
                {
                    self.set_error(format!("{e:#}"));
                }
                let _ = reply.send(res);
            }
            WriterCmd::Delete(reply) => {
                let res = self.do_delete();
                let _ = reply.send(res);
            }
            WriterCmd::AppendMarkers { uuid, rows, reply } => {
                let res = self.do_append_markers(&uuid, &rows);
                let _ = reply.send(res);
            }
            WriterCmd::ReplaceMarkers { uuid, rows, reply } => {
                let res = self.do_replace_markers(&uuid, &rows);
                let _ = reply.send(res);
            }
            WriterCmd::SetPreviousMode { uuid, mode, reply } => {
                let res = self.do_set_previous_mode(&uuid, &mode);
                let _ = reply.send(res);
            }
        }
    }

    fn reopen_or_create(&mut self) -> Result<()> {
        let _guard = self.swap_gate.write();
        let existed = self.path.exists();
        let conn = schema::open_writer(&self.path)?;
        let needs_rebuild = if existed {
            !schema::versions_match(&conn)?
        } else {
            schema::init_schema(&conn, self.cfg.trigram)?;
            let _ = schema::set_meta(&conn, META_SOURCE_PATH, &self.sessions_db.to_string_lossy());
            schema::chmod_sidecars(&self.path);
            false
        };
        if needs_rebuild {
            self.needs_rebuild = true;
            self.cursor = 0;
            self.fts_pending = true;
            self.trigram_present = false;
        } else {
            let _ = schema::set_meta(&conn, META_SOURCE_PATH, &self.sessions_db.to_string_lossy());
            self.cursor = schema::get_meta(&conn, META_CURSOR)?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            self.fts_pending = schema::get_meta(&conn, META_FTS_PENDING)?.as_deref() == Some("1");
            self.trigram_present = schema::has_trigram_table(&conn)?;
            schema::chmod_sidecars(&self.path);
        }
        self.sid_cache.clear();
        self.call_cache.clear();
        self.reconciled_stats.clear();
        self.log_conn = Some(conn);
        drop(_guard);
        let init_state = if needs_rebuild {
            LogIndexState::Rebuilding
        } else {
            LogIndexState::Building
        };
        self.refresh_status_counts(Some(init_state));
        Ok(())
    }

    fn reconcile_trigram(&mut self) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Ok(());
        };
        if self.signal.is_shutdown() {
            return Ok(());
        }
        let has = schema::has_trigram_table(conn)?;
        let tri_pending = schema::get_meta(conn, META_TRI_PENDING)?.as_deref() == Some("1");
        self.trigram_present = has;

        if self.cfg.trigram && (!has || (tri_pending && !self.fts_pending)) {
            let tx = conn.transaction()?;
            {
                let _progress = ShutdownProgressGuard::install(&tx, self.signal.shutdown_flag());
                schema::create_trigram_table(&tx)?;
                if !self.fts_pending {
                    tx.execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                        .context("rebuild events_tri after enabling trigram")?;
                    schema::set_meta(&tx, META_TRI_PENDING, "0")?;
                } else {
                    schema::set_meta(&tx, META_TRI_PENDING, "1")?;
                }
            }
            tx.commit()?;
            self.trigram_present = true;
            schema::chmod_sidecars(&self.path);
        } else if !self.cfg.trigram && has {
            let tx = conn.transaction()?;
            schema::drop_trigram_table(&tx)?;
            schema::set_meta(&tx, META_TRI_PENDING, "0")?;
            tx.commit()?;
            self.trigram_present = false;
        }
        Ok(())
    }

    fn ensure_sessions_conn(&mut self) -> Result<bool> {
        if self.sessions_conn.is_some() {
            return Ok(true);
        }
        if !self.sessions_db.exists() {
            return Ok(false);
        }
        match schema::open_sessions_reader(&self.sessions_db) {
            Ok(conn) => {
                self.sessions_conn = Some(conn);
                Ok(true)
            }
            Err(e) => {
                tracing::debug!("sessions.sqlite not ready yet: {e:#}");
                Ok(false)
            }
        }
    }

    /// Pull up to `BATCH_SIZE` rows from `sessions.sqlite` past `self.cursor`.
    /// Returns `Ok(true)` if more rows remain to be backfilled, `Ok(false)` when caught up.
    fn step_follower(&mut self) -> Result<bool> {
        if !self.ensure_sessions_conn()? {
            self.refresh_status_counts(Some(LogIndexState::Ready));
            return Ok(false);
        }

        let max_rowid: i64 = {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            match sconn.query_row("SELECT COALESCE(MAX(rowid), 0) FROM messages", [], |r| {
                r.get(0)
            }) {
                Ok(v) => v,
                Err(ref e) if sqlite_msg_contains(e, "no such table") => {
                    self.refresh_status_counts(Some(LogIndexState::Ready));
                    return Ok(false);
                }
                Err(e) => return Err(e).context("query max rowid in sessions.sqlite"),
            }
        };

        // Rowids regressed (deletes at tail or VACUUM): reconcile per-session right now
        // and reset the cursor to `max_rowid` once reconciliation succeeds.
        if max_rowid < self.cursor {
            if self.fts_pending {
                self.finish_bulk_fts()?;
            }
            self.reconcile_sessions(Some(max_rowid))?;
            self.mark_ready(max_rowid);
            return Ok(false);
        }

        // Decide whether to enter bulk FTS mode on initial empty backfill.
        if self.cursor == 0
            && !self.fts_pending
            && max_rowid > BATCH_SIZE
            && let Some(ref conn) = self.log_conn
        {
            let ev_count: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
            if ev_count == 0 {
                schema::set_meta(conn, META_FTS_PENDING, "1")?;
                if self.trigram_present {
                    schema::set_meta(conn, META_TRI_PENDING, "1")?;
                }
                self.fts_pending = true;
            }
        }

        // Read one batch of raw messages from sessions.sqlite.
        let raw_rows: Vec<RawMessage> = {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let mut stmt = sconn.prepare_cached(
                "SELECT rowid, session_id, seq, at, body \
                 FROM messages \
                 WHERE rowid > ?1 \
                 ORDER BY rowid ASC \
                 LIMIT ?2",
            )?;
            let mapped = stmt.query_map(params![self.cursor, BATCH_SIZE], |r| {
                Ok(RawMessage {
                    rowid: r.get(0)?,
                    session_id: r.get(1)?,
                    seq: r.get(2)?,
                    at: r.get(3)?,
                    body: r.get(4)?,
                })
            })?;
            let mut v = Vec::new();
            for row in mapped {
                v.push(row?);
            }
            v
        };

        if raw_rows.is_empty() {
            if self.fts_pending {
                self.finish_bulk_fts()?;
            }
            self.mark_ready(max_rowid);
            return Ok(false);
        }

        let batch_len = raw_rows.len() as i64;
        let last_rowid = raw_rows.last().expect("non-empty batch").rowid;
        let more_after_batch = batch_len == BATCH_SIZE && last_rowid < max_rowid;

        if more_after_batch || self.fts_pending {
            self.update_progress(LogIndexState::Building, self.cursor, max_rowid);
        }

        let cap_chars = self.cfg.index_cap_chars as usize;
        let mirror_fts = !self.fts_pending;
        let trigram = self.trigram_present;

        // Pre-fetch session metadata & tool_calls lookups using sessions_conn before opening
        // the write transaction on log_conn.
        let mut new_session_meta: HashMap<String, SessionMeta> = HashMap::new();
        {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            for msg in &raw_rows {
                if !self.sid_cache.contains_key(&msg.session_id)
                    && !new_session_meta.contains_key(&msg.session_id)
                {
                    let info = lookup_session_meta(sconn, &msg.session_id)?;
                    new_session_meta.insert(msg.session_id.clone(), info);
                }
            }
        }

        // Extract all messages in this batch.
        let mut prepared_rows: Vec<PreparedMessage> = Vec::with_capacity(raw_rows.len());
        {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let log_conn_ref = self.log_conn.as_ref();
            for msg in &raw_rows {
                let at_ms = parse_timestamp_ms(msg.at.as_deref());
                let sid_cached = self.sid_cache.get(&msg.session_id).copied();
                let extracted =
                    match try_extract_message(&msg.body, msg.seq, cap_chars, |call_id| {
                        resolve_tool_result(
                            sconn,
                            log_conn_ref,
                            &self.call_cache,
                            &msg.session_id,
                            sid_cached,
                            call_id,
                        )
                    }) {
                        Ok(evs) => evs,
                        Err(e) if is_anyhow_busy_or_locked(&e) => return Err(e),
                        Err(e) => {
                            tracing::debug!(
                                "log index skip malformed message rowid={} seq={}: {e:#}",
                                msg.rowid,
                                msg.seq
                            );
                            Vec::new()
                        }
                    };
                for ev in &extracted {
                    if ev.kind == "call"
                        && let (Some(cid), Some(tool)) = (&ev.call_id, &ev.tool)
                    {
                        if self.call_cache.len() >= CALL_CACHE_CAP {
                            self.call_cache.clear();
                        }
                        self.call_cache
                            .insert((msg.session_id.clone(), cid.clone()), tool.clone());
                    }
                }
                prepared_rows.push(PreparedMessage {
                    session_id: msg.session_id.clone(),
                    seq: msg.seq,
                    at_ms,
                    events: extracted,
                });
            }
        }

        // Write the entire batch in one transaction on log.sqlite.
        let inserted_events = {
            let conn = self.log_conn.as_mut().expect("log_conn");
            let tx = conn.transaction()?;
            let mut inserted: u64 = 0;

            for item in prepared_rows {
                let sid = ensure_sid_in_tx(
                    &tx,
                    &mut self.sid_cache,
                    &item.session_id,
                    new_session_meta.get(&item.session_id),
                )?;
                inserted = inserted.saturating_add(insert_events_in_tx(
                    &tx,
                    sid,
                    item.seq,
                    item.at_ms,
                    &item.events,
                    mirror_fts,
                    trigram,
                )?);
            }

            tx.execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (META_CURSOR, last_rowid.to_string()),
            )?;
            tx.commit()?;
            inserted
        };

        self.cursor = last_rowid;
        schema::chmod_sidecars(&self.path);

        if mirror_fts {
            self.rows_since_optimize = self.rows_since_optimize.saturating_add(inserted_events);
            if self.rows_since_optimize >= OPTIMIZE_EVERY_ROWS {
                self.optimize_fts()?;
            }
        }

        if more_after_batch {
            self.update_progress(LogIndexState::Building, self.cursor, max_rowid);
            Ok(true)
        } else {
            if self.fts_pending {
                self.finish_bulk_fts()?;
            }
            self.mark_ready(max_rowid);
            Ok(false)
        }
    }

    /// Per-session `(MAX(seq), COUNT)` reconciliation against `sessions.sqlite`:
    /// - Purges sessions in `log.sqlite` that are absent from `sessions.sqlite` (remote deletes).
    /// - Syncs updated non-empty `sessions.title` values.
    /// - Backfills any session with missing `seq` rows using `INSERT OR IGNORE` (rowid reuse).
    /// - Optionally resets `meta.cursor` to `reset_cursor_to` upon completion.
    fn reconcile_sessions(&mut self, reset_cursor_to: Option<i64>) -> Result<()> {
        if self.fts_pending || self.log_conn.is_none() || !self.ensure_sessions_conn()? {
            return Ok(());
        }
        if self.signal.is_shutdown() {
            return Ok(());
        }

        type LiveSessionMeta = (Option<String>, Option<String>, Option<String>);
        type SessionMetaUpdate = (i64, Option<String>, Option<String>, Option<String>);

        // 1. Read live sessions and per-session message summaries from sessions.sqlite.
        let (live_sessions, src_stats) = {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let mut live: HashMap<String, LiveSessionMeta> = HashMap::new();
            match sconn.prepare_cached("SELECT id, title, stream_of, name, desk FROM sessions") {
                Ok(mut stmt) => {
                    let rows = stmt.query_map([], |r| {
                        let id: String = r.get(0)?;
                        let title: Option<String> = r.get(1)?;
                        let stream_of: Option<String> = r.get(2)?;
                        let name: Option<String> = r.get(3)?;
                        let desk: Option<String> = r.get(4)?;
                        let stream_label = compute_stream_label(
                            stream_of.as_deref(),
                            name.as_deref(),
                            desk.as_deref(),
                        );
                        Ok((id, title, stream_of, stream_label))
                    })?;
                    for row in rows {
                        let (id, title, stream_of, stream_label) = row?;
                        live.insert(id, (title, stream_of, stream_label));
                    }
                }
                Err(ref e) if sqlite_msg_contains(e, "no such column") => {
                    if let Ok(mut stmt) = sconn.prepare_cached("SELECT id, title FROM sessions") {
                        let rows = stmt.query_map([], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                        })?;
                        for row in rows {
                            let (id, title) = row?;
                            live.insert(id, (title, None, None));
                        }
                    }
                }
                Err(ref e) if sqlite_msg_contains(e, "no such table") => {}
                Err(e) => return Err(e).context("read live sessions for reconciliation"),
            }

            let mut stats: HashMap<String, SourceSessionStats> = HashMap::new();
            match sconn.prepare_cached(
                "SELECT session_id, MAX(seq), COUNT(*) FROM messages GROUP BY session_id",
            ) {
                Ok(mut stmt) => {
                    let rows = stmt.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })?;
                    for row in rows {
                        let (sid, max_seq, count) = row?;
                        stats.insert(sid, SourceSessionStats { max_seq, count });
                    }
                }
                Err(ref e) if sqlite_msg_contains(e, "no such table") => {
                    return Ok(());
                }
                Err(e) => return Err(e).context("read message stats for reconciliation"),
            }
            (live, stats)
        };

        // 2. Read local sessions and per-session event summaries from log.sqlite.
        let local_by_uuid: HashMap<String, LocalSessionStats> = {
            let conn = self.log_conn.as_ref().expect("log_conn");
            let mut stmt = conn.prepare_cached(
                "SELECT s.sid, s.uuid, s.title, s.stream_of, s.stream_label, MAX(e.seq), COUNT(DISTINCT e.seq) \
                 FROM sessions s \
                 LEFT JOIN events e ON e.sid = s.sid \
                 GROUP BY s.sid",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(LocalSessionStats {
                    sid: r.get(0)?,
                    uuid: r.get(1)?,
                    title: r.get(2)?,
                    stream_of: r.get(3)?,
                    stream_label: r.get(4)?,
                    max_seq: r.get(5)?,
                    distinct_seqs: r.get(6)?,
                })
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let st = row?;
                map.insert(st.uuid.clone(), st);
            }
            map
        };

        // 3. Purge sessions absent from sessions.sqlite (e.g. deleted remotely via ApplyTx).
        let stale_uuids: Vec<String> = local_by_uuid
            .keys()
            .filter(|uuid| !live_sessions.contains_key(*uuid) && !src_stats.contains_key(*uuid))
            .cloned()
            .collect();
        let mut changed_anything = false;
        if !stale_uuids.is_empty() {
            self.delete_session_uuids(&stale_uuids)?;
            changed_anything = true;
        }

        // 4. Sync updated non-empty session titles and stream labels.
        let meta_updates: Vec<SessionMetaUpdate> = local_by_uuid
            .values()
            .filter_map(|local| {
                let (src_title, src_stream_of, src_stream_label) =
                    live_sessions.get(&local.uuid)?;
                let next_title = match src_title.as_deref() {
                    Some(t) if !t.is_empty() => Some(t.to_owned()),
                    _ => local.title.clone(),
                };
                if next_title == local.title
                    && *src_stream_of == local.stream_of
                    && *src_stream_label == local.stream_label
                {
                    return None;
                }
                Some((
                    local.sid,
                    next_title,
                    src_stream_of.clone(),
                    src_stream_label.clone(),
                ))
            })
            .collect();
        if !meta_updates.is_empty()
            && let Some(ref mut conn) = self.log_conn
        {
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "UPDATE sessions SET title = ?1, stream_of = ?2, stream_label = ?3 WHERE sid = ?4",
                )?;
                for (sid, title, stream_of, stream_label) in meta_updates {
                    stmt.execute(params![title, stream_of, stream_label, sid])?;
                }
            }
            tx.commit()?;
        }

        // 5. Backfill any session whose (MAX(seq), COUNT) lags behind sessions.sqlite.
        let mut to_backfill: Vec<(String, i64, i64)> = Vec::new();
        for (uuid, src) in &src_stats {
            let needs = match local_by_uuid.get(uuid) {
                None => true,
                Some(local) => {
                    let behind_max = local.max_seq.is_none_or(|m| m < src.max_seq);
                    let behind_count = local.distinct_seqs < src.count;
                    if !behind_max && !behind_count {
                        self.reconciled_stats.remove(uuid);
                        false
                    } else {
                        self.reconciled_stats.get(uuid) != Some(&(src.max_seq, src.count))
                    }
                }
            };
            if needs {
                to_backfill.push((uuid.clone(), src.max_seq, src.count));
            }
        }

        for (uuid, src_max_seq, src_count) in to_backfill {
            if self.signal.is_shutdown() {
                return Ok(());
            }
            let added = self.backfill_session(&uuid)?;
            if added > 0 {
                changed_anything = true;
            }
            self.reconciled_stats.insert(uuid, (src_max_seq, src_count));
        }

        // 6. Reset cursor if requested (after rowid regression was reconciled).
        if let Some(new_cursor) = reset_cursor_to
            && let Some(ref conn) = self.log_conn
        {
            schema::set_meta(conn, META_CURSOR, &new_cursor.to_string())?;
            self.cursor = new_cursor;
            changed_anything = true;
        }

        self.last_reconcile = Instant::now();
        self.reconcile_needed = false;
        if changed_anything {
            self.refresh_status_counts(None);
        }
        Ok(())
    }

    /// Backfill any missing `seq` rows of `uuid` from `sessions.sqlite` using `INSERT OR IGNORE`.
    fn backfill_session(&mut self, uuid: &str) -> Result<u64> {
        let existing_seqs: HashSet<i64> = {
            let Some(ref conn) = self.log_conn else {
                return Ok(0);
            };
            let sid: Option<i64> = conn
                .query_row("SELECT sid FROM sessions WHERE uuid = ?1", [uuid], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(sid) = sid {
                self.sid_cache.insert(uuid.to_owned(), sid);
                let mut stmt =
                    conn.prepare_cached("SELECT DISTINCT seq FROM events WHERE sid = ?1")?;
                let iter = stmt.query_map([sid], |r| r.get::<_, i64>(0))?;
                let mut set = HashSet::new();
                for r in iter {
                    set.insert(r?);
                }
                set
            } else {
                HashSet::new()
            }
        };

        let missing_rows: Vec<RawMessage> = {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let mut stmt = sconn.prepare_cached(
                "SELECT rowid, session_id, seq, at, body \
                 FROM messages \
                 WHERE session_id = ?1 \
                 ORDER BY seq ASC",
            )?;
            let iter = stmt.query_map([uuid], |r| {
                Ok(RawMessage {
                    rowid: r.get(0)?,
                    session_id: r.get(1)?,
                    seq: r.get(2)?,
                    at: r.get(3)?,
                    body: r.get(4)?,
                })
            })?;
            let mut rows = Vec::new();
            for row in iter {
                let msg = row?;
                if !existing_seqs.contains(&msg.seq) {
                    rows.push(msg);
                }
            }
            rows
        };

        if missing_rows.is_empty() {
            return Ok(0);
        }

        let meta = if !self.sid_cache.contains_key(uuid) {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            Some(lookup_session_meta(sconn, uuid)?)
        } else {
            None
        };

        let cap_chars = self.cfg.index_cap_chars as usize;
        let sid_cached = self.sid_cache.get(uuid).copied();
        let mut prepared: Vec<PreparedMessage> = Vec::with_capacity(missing_rows.len());
        {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let log_conn_ref = self.log_conn.as_ref();
            for msg in &missing_rows {
                let at_ms = parse_timestamp_ms(msg.at.as_deref());
                let extracted =
                    match try_extract_message(&msg.body, msg.seq, cap_chars, |call_id| {
                        resolve_tool_result(
                            sconn,
                            log_conn_ref,
                            &self.call_cache,
                            &msg.session_id,
                            sid_cached,
                            call_id,
                        )
                    }) {
                        Ok(evs) => evs,
                        Err(e) if is_anyhow_busy_or_locked(&e) => return Err(e),
                        Err(e) => {
                            tracing::debug!(
                                "log index reconcile skip malformed message seq={}: {e:#}",
                                msg.seq
                            );
                            Vec::new()
                        }
                    };
                for ev in &extracted {
                    if ev.kind == "call"
                        && let (Some(cid), Some(tool)) = (&ev.call_id, &ev.tool)
                    {
                        if self.call_cache.len() >= CALL_CACHE_CAP {
                            self.call_cache.clear();
                        }
                        self.call_cache
                            .insert((msg.session_id.clone(), cid.clone()), tool.clone());
                    }
                }
                prepared.push(PreparedMessage {
                    session_id: msg.session_id.clone(),
                    seq: msg.seq,
                    at_ms,
                    events: extracted,
                });
            }
        }

        let mirror_fts = !self.fts_pending;
        let trigram = self.trigram_present;
        let inserted = {
            let Some(ref mut conn) = self.log_conn else {
                return Ok(0);
            };
            let tx = conn.transaction()?;
            let sid = ensure_sid_in_tx(&tx, &mut self.sid_cache, uuid, meta.as_ref())?;
            let mut count: u64 = 0;
            for item in prepared {
                count = count.saturating_add(insert_events_in_tx(
                    &tx,
                    sid,
                    item.seq,
                    item.at_ms,
                    &item.events,
                    mirror_fts,
                    trigram,
                )?);
            }
            tx.commit()?;
            count
        };

        if inserted > 0 {
            schema::chmod_sidecars(&self.path);
            if mirror_fts {
                self.rows_since_optimize = self.rows_since_optimize.saturating_add(inserted);
                if self.rows_since_optimize >= OPTIMIZE_EVERY_ROWS {
                    self.optimize_fts()?;
                }
            }
        }

        Ok(inserted)
    }

    fn finish_bulk_fts(&mut self) -> Result<()> {
        let Some(ref conn) = self.log_conn else {
            return Ok(());
        };
        if self.signal.is_shutdown() {
            return Ok(());
        }
        let _progress = ShutdownProgressGuard::install(conn, self.signal.shutdown_flag());
        conn.execute_batch("INSERT INTO events_fts(events_fts) VALUES('rebuild');")
            .context("bulk rebuild events_fts")?;
        if self.trigram_present {
            conn.execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                .context("bulk rebuild events_tri")?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(conn, META_FTS_PENDING, "0")?;
        schema::set_meta(conn, META_TRI_PENDING, "0")?;
        schema::set_meta(conn, META_LAST_OPTIMIZE, &now)?;
        self.fts_pending = false;
        self.rows_since_optimize = 0;
        schema::chmod_sidecars(&self.path);
        Ok(())
    }

    fn optimize_fts(&mut self) -> Result<()> {
        let Some(ref conn) = self.log_conn else {
            return Ok(());
        };
        if self.signal.is_shutdown() {
            return Ok(());
        }
        let _progress = ShutdownProgressGuard::install(conn, self.signal.shutdown_flag());
        conn.execute_batch("INSERT INTO events_fts(events_fts) VALUES('optimize');")
            .context("optimize events_fts")?;
        if self.trigram_present {
            conn.execute_batch("INSERT INTO events_tri(events_tri) VALUES('optimize');")
                .context("optimize events_tri")?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(conn, META_LAST_OPTIMIZE, &now)?;
        // UNF-25: read the result instead of discarding it (log.sqlite reached 2.6 GB on P50).
        let mode = platform::wal::Mode::Passive;
        match conn.query_row(mode.pragma(), [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            Ok((busy, log, done)) => {
                self.wal_watch
                    .observe(mode, platform::wal::Checkpoint::from_row(busy, log, done));
            }
            Err(e) => tracing::debug!("log index: wal_checkpoint(PASSIVE): {e}"),
        }
        self.rows_since_optimize = 0;
        Ok(())
    }

    fn delete_session_uuids(&mut self, uuids: &[String]) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Ok(());
        };
        if uuids.is_empty() {
            return Ok(());
        }
        let mirror_fts = !self.fts_pending;
        let trigram = self.trigram_present;

        let tx = conn.transaction()?;
        for uuid in uuids {
            let sid: Option<i64> = tx
                .query_row("SELECT sid FROM sessions WHERE uuid = ?1", [uuid], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(sid) = sid else {
                self.sid_cache.remove(uuid);
                self.reconciled_stats.remove(uuid);
                continue;
            };

            if mirror_fts {
                let mut rows_to_del: Vec<(i64, String)> = Vec::new();
                {
                    let mut stmt =
                        tx.prepare_cached("SELECT id, text FROM events WHERE sid = ?1")?;
                    let iter = stmt.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    for r in iter {
                        rows_to_del.push(r?);
                    }
                }
                if !rows_to_del.is_empty() {
                    let mut del_fts = tx.prepare_cached(
                        "INSERT INTO events_fts(events_fts, rowid, text) VALUES('delete', ?1, ?2)",
                    )?;
                    let mut del_tri = if trigram {
                        Some(tx.prepare_cached(
                            "INSERT INTO events_tri(events_tri, rowid, text) VALUES('delete', ?1, ?2)",
                        )?)
                    } else {
                        None
                    };
                    for (rowid, text) in rows_to_del {
                        del_fts.execute(params![rowid, text])?;
                        if let Some(ref mut tri) = del_tri {
                            tri.execute(params![rowid, text])?;
                        }
                    }
                }
            }

            tx.execute("DELETE FROM events WHERE sid = ?1", [sid])?;
            tx.execute("DELETE FROM markers WHERE sid = ?1", [sid])?;
            tx.execute("DELETE FROM session_state WHERE sid = ?1", [sid])?;
            tx.execute("DELETE FROM sessions WHERE sid = ?1", [sid])?;
            self.sid_cache.remove(uuid);
            self.reconciled_stats.remove(uuid);
        }
        tx.commit()?;
        self.refresh_status_counts(None);
        Ok(())
    }

    fn do_append_markers(&mut self, uuid: &str, rows: &[MarkerRow]) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Err(anyhow!("log index is off"));
        };
        if rows.is_empty() {
            return Ok(());
        }
        let sconn_opt = self.sessions_conn.as_ref();
        let meta = if !self.sid_cache.contains_key(uuid) {
            sconn_opt.and_then(|sc| lookup_session_meta(sc, uuid).ok())
        } else {
            None
        };
        let tx = conn.transaction()?;
        let sid = ensure_sid_in_tx(&tx, &mut self.sid_cache, uuid, meta.as_ref())?;
        let next_n: i64 = tx.query_row(
            "SELECT COALESCE(MAX(n) + 1, 0) FROM markers WHERE sid = ?1",
            [sid],
            |r| r.get(0),
        )?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO markers(sid, n, from_seq, to_seq, body) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (idx, row) in rows.iter().enumerate() {
                stmt.execute(params![
                    sid,
                    next_n + idx as i64,
                    row.from_seq,
                    row.to_seq,
                    row.body
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn do_replace_markers(&mut self, uuid: &str, rows: &[MarkerRow]) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Err(anyhow!("log index is off"));
        };
        let sconn_opt = self.sessions_conn.as_ref();
        let meta = if !self.sid_cache.contains_key(uuid) {
            sconn_opt.and_then(|sc| lookup_session_meta(sc, uuid).ok())
        } else {
            None
        };
        let tx = conn.transaction()?;
        let sid = ensure_sid_in_tx(&tx, &mut self.sid_cache, uuid, meta.as_ref())?;
        tx.execute("DELETE FROM markers WHERE sid = ?1", [sid])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO markers(sid, n, from_seq, to_seq, body) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (idx, row) in rows.iter().enumerate() {
                stmt.execute(params![sid, idx as i64, row.from_seq, row.to_seq, row.body])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn do_set_previous_mode(&mut self, uuid: &str, mode: &str) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Err(anyhow!("log index is off"));
        };
        let sconn_opt = self.sessions_conn.as_ref();
        let meta = if !self.sid_cache.contains_key(uuid) {
            sconn_opt.and_then(|sc| lookup_session_meta(sc, uuid).ok())
        } else {
            None
        };
        let tx = conn.transaction()?;
        let sid = ensure_sid_in_tx(&tx, &mut self.sid_cache, uuid, meta.as_ref())?;
        tx.execute(
            "INSERT INTO session_state(sid, previous_mode) VALUES (?1, ?2) \
             ON CONFLICT(sid) DO UPDATE SET previous_mode = excluded.previous_mode",
            params![sid, mode],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Build a fresh index file beside `self.path`, preserving `markers` and `session_state`,
    /// then swap it into place atomically.
    fn do_rebuild(&mut self) -> Result<()> {
        if self.signal.is_shutdown() {
            return Err(anyhow!("log index rebuild aborted by shutdown"));
        }

        {
            let mut st = self.shared.write();
            st.status.state = LogIndexState::Rebuilding;
            st.status.percent = 0;
            st.status.error = None;
        }

        // Snapshot existing markers and session_state keyed by session UUID.
        let mut saved_markers: Vec<SavedMarker> = Vec::new();
        let mut saved_states: Vec<SavedState> = Vec::new();
        if let Some(ref conn) = self.log_conn {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.uuid, m.n, m.from_seq, m.to_seq, m.body \
                 FROM markers m JOIN sessions s ON s.sid = m.sid \
                 ORDER BY s.uuid, m.n ASC",
            ) && let Ok(iter) = stmt.query_map([], |r| {
                Ok(SavedMarker {
                    uuid: r.get(0)?,
                    n: r.get(1)?,
                    from_seq: r.get(2)?,
                    to_seq: r.get(3)?,
                    body: r.get(4)?,
                })
            }) {
                for row in iter.flatten() {
                    saved_markers.push(row);
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.uuid, st.previous_mode \
                 FROM session_state st JOIN sessions s ON s.sid = st.sid",
            ) && let Ok(iter) = stmt.query_map([], |r| {
                Ok(SavedState {
                    uuid: r.get(0)?,
                    previous_mode: r.get(1)?,
                })
            }) {
                for row in iter.flatten() {
                    saved_states.push(row);
                }
            }
        }

        let tmp_path = schema::sidecar_path(&self.path, ".rebuild");
        remove_db_files(&tmp_path);
        let mut cleanup = TempDbCleanup::new(&tmp_path);

        let mut new_conn = schema::open_writer(&tmp_path)?;
        schema::init_schema(&new_conn, self.cfg.trigram)?;
        schema::set_meta(
            &new_conn,
            META_SOURCE_PATH,
            &self.sessions_db.to_string_lossy(),
        )?;
        schema::set_meta(&new_conn, META_FTS_PENDING, "1")?;
        if self.cfg.trigram {
            schema::set_meta(&new_conn, META_TRI_PENDING, "1")?;
        }
        schema::chmod_sidecars(&tmp_path);

        let mut new_sid_cache: HashMap<String, i64> = HashMap::new();
        let mut new_call_cache: HashMap<(String, String), String> = HashMap::new();
        let mut new_cursor: i64 = 0;

        let has_sessions_db = self.ensure_sessions_conn()?;
        if has_sessions_db {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let max_rowid: i64 = sconn
                .query_row("SELECT COALESCE(MAX(rowid), 0) FROM messages", [], |r| {
                    r.get(0)
                })
                .unwrap_or(0);
            let cap_chars = self.cfg.index_cap_chars as usize;
            let mut chmodded_after_first_batch = false;

            loop {
                if self.signal.is_shutdown() {
                    return Err(anyhow!("log index rebuild aborted by shutdown"));
                }
                let batch_start = Instant::now();

                let raw_rows: Vec<RawMessage> = {
                    let mut stmt = sconn.prepare_cached(
                        "SELECT rowid, session_id, seq, at, body \
                         FROM messages \
                         WHERE rowid > ?1 \
                         ORDER BY rowid ASC \
                         LIMIT ?2",
                    )?;
                    let mapped = stmt.query_map(params![new_cursor, BATCH_SIZE], |r| {
                        Ok(RawMessage {
                            rowid: r.get(0)?,
                            session_id: r.get(1)?,
                            seq: r.get(2)?,
                            at: r.get(3)?,
                            body: r.get(4)?,
                        })
                    })?;
                    let mut v = Vec::new();
                    for row in mapped {
                        v.push(row?);
                    }
                    v
                };

                if raw_rows.is_empty() {
                    break;
                }

                let last_rowid = raw_rows.last().expect("non-empty").rowid;
                let tx = new_conn.transaction()?;
                for msg in &raw_rows {
                    let meta = if !new_sid_cache.contains_key(&msg.session_id) {
                        Some(lookup_session_meta(sconn, &msg.session_id)?)
                    } else {
                        None
                    };
                    let sid =
                        ensure_sid_in_tx(&tx, &mut new_sid_cache, &msg.session_id, meta.as_ref())?;
                    let at_ms = parse_timestamp_ms(msg.at.as_deref());
                    let extracted =
                        match try_extract_message(&msg.body, msg.seq, cap_chars, |call_id| {
                            resolve_tool_result(
                                sconn,
                                Some(&tx),
                                &new_call_cache,
                                &msg.session_id,
                                Some(sid),
                                call_id,
                            )
                        }) {
                            Ok(evs) => evs,
                            Err(e) if is_anyhow_busy_or_locked(&e) => return Err(e),
                            Err(_) => Vec::new(),
                        };

                    let mut ins_ev = tx.prepare_cached(
                        "INSERT OR IGNORE INTO events \
                         (sid, seq, part, at, role, kind, tool, call_id, is_error, bytes, text) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )?;
                    for ev in extracted {
                        if ev.kind == "call"
                            && let (Some(cid), Some(tool)) = (&ev.call_id, &ev.tool)
                        {
                            if new_call_cache.len() >= CALL_CACHE_CAP {
                                new_call_cache.clear();
                            }
                            new_call_cache
                                .insert((msg.session_id.clone(), cid.clone()), tool.clone());
                        }
                        ins_ev.execute(params![
                            sid,
                            msg.seq,
                            ev.part,
                            at_ms,
                            ev.role,
                            ev.kind,
                            ev.tool,
                            ev.call_id,
                            ev.is_error,
                            ev.bytes,
                            ev.text,
                        ])?;
                    }
                }
                tx.execute(
                    "INSERT INTO meta(key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (META_CURSOR, last_rowid.to_string()),
                )?;
                tx.commit()?;

                if !chmodded_after_first_batch {
                    schema::chmod_sidecars(&tmp_path);
                    chmodded_after_first_batch = true;
                }

                new_cursor = last_rowid;
                self.update_progress(LogIndexState::Rebuilding, new_cursor, max_rowid);

                if (raw_rows.len() as i64) < BATCH_SIZE {
                    break;
                }
                let sleep = backfill_pace_sleep(
                    batch_start.elapsed(),
                    self.backfill_duty_pct,
                    MAX_BACKFILL_SLEEP,
                );
                if sleep.is_zero() {
                    thread::yield_now();
                } else {
                    self.signal.wait_shutdown_for(sleep);
                }
            }
        }

        if self.signal.is_shutdown() {
            return Err(anyhow!("log index rebuild aborted by shutdown"));
        }

        // Restore preserved markers and session_state into the rebuilt DB.
        if !saved_markers.is_empty() || !saved_states.is_empty() {
            let sconn_opt = self.sessions_conn.as_ref();
            let tx = new_conn.transaction()?;
            for row in saved_markers {
                let meta = if !new_sid_cache.contains_key(&row.uuid) {
                    sconn_opt.and_then(|sc| lookup_session_meta(sc, &row.uuid).ok())
                } else {
                    None
                };
                let sid = ensure_sid_in_tx(&tx, &mut new_sid_cache, &row.uuid, meta.as_ref())?;
                tx.execute(
                    "INSERT OR REPLACE INTO markers(sid, n, from_seq, to_seq, body) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![sid, row.n, row.from_seq, row.to_seq, row.body],
                )?;
            }
            for row in saved_states {
                let meta = if !new_sid_cache.contains_key(&row.uuid) {
                    sconn_opt.and_then(|sc| lookup_session_meta(sc, &row.uuid).ok())
                } else {
                    None
                };
                let sid = ensure_sid_in_tx(&tx, &mut new_sid_cache, &row.uuid, meta.as_ref())?;
                tx.execute(
                    "INSERT OR REPLACE INTO session_state(sid, previous_mode) VALUES (?1, ?2)",
                    params![sid, row.previous_mode],
                )?;
            }
            tx.commit()?;
        }

        // Build FTS tables in one pass (interruptible by shutdown).
        {
            let _progress = ShutdownProgressGuard::install(&new_conn, self.signal.shutdown_flag());
            new_conn
                .execute_batch("INSERT INTO events_fts(events_fts) VALUES('rebuild');")
                .context("rebuild events_fts in temp index")?;
            if self.cfg.trigram {
                new_conn
                    .execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                    .context("rebuild events_tri in temp index")?;
            }
        }
        if self.signal.is_shutdown() {
            return Err(anyhow!("log index rebuild aborted by shutdown"));
        }

        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(&new_conn, META_FTS_PENDING, "0")?;
        schema::set_meta(&new_conn, META_TRI_PENDING, "0")?;
        schema::set_meta(&new_conn, META_LAST_OPTIMIZE, &now)?;

        // Verify a complete WAL checkpoint and switch to journal_mode=DELETE before swap so
        // no -wal/-shm sidecars exist on the staged file.
        let (busy, log_frames, checkpointed): (i64, i64, i64) = new_conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .context("checkpoint rebuilt log index WAL")?;
        if busy != 0 || log_frames != checkpointed {
            return Err(anyhow!(
                "incomplete WAL checkpoint before swap (busy={busy}, log={log_frames}, checkpointed={checkpointed})"
            ));
        }
        let mode: String = new_conn
            .pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))
            .context("switch rebuilt log index to DELETE journal mode")?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(anyhow!(
                "expected journal_mode=DELETE before swap, got `{mode}`"
            ));
        }
        drop(new_conn);
        remove_sidecars(&tmp_path);

        if self.signal.is_shutdown() {
            return Err(anyhow!("log index rebuild aborted by shutdown"));
        }

        // Atomically replace the live file under swap_gate.write() so all active readers
        // finish and drop their fds before we unlink sidecars and rename the new file in.
        {
            let _guard = self.swap_gate.write();
            self.log_conn = None;
            remove_sidecars(&self.path);
            fs::rename(&tmp_path, &self.path).with_context(|| {
                format!(
                    "atomic rename {} -> {}",
                    tmp_path.display(),
                    self.path.display()
                )
            })?;
            cleanup.disarm();
            schema::ensure_private_file(&self.path)?;
            let reopened = schema::open_writer(&self.path)?;
            schema::chmod_sidecars(&self.path);
            self.trigram_present = schema::has_trigram_table(&reopened)?;
            self.log_conn = Some(reopened);
        }

        self.cursor = new_cursor;
        self.fts_pending = false;
        self.rows_since_optimize = 0;
        self.sid_cache = new_sid_cache;
        self.call_cache = new_call_cache;
        self.reconciled_stats.clear();
        self.last_reconcile = Instant::now();
        self.reconcile_needed = false;
        self.cfg.index = true;
        self.cfg_shared.write().index = true;
        self.mark_ready(new_cursor);
        Ok(())
    }

    fn do_delete(&mut self) -> Result<()> {
        {
            let _guard = self.swap_gate.write();
            self.log_conn = None;
            remove_db_files(&self.path);
            let mut st = self.shared.write();
            st.status.state = LogIndexState::Off;
            st.status.percent = 0;
            st.status.rows = 0;
            st.status.sessions = 0;
            st.status.bytes = 0;
            st.status.last_optimize = None;
            st.status.error = None;
            st.cursor = 0;
            st.fts_pending = false;
        }
        self.cursor = 0;
        self.fts_pending = false;
        self.trigram_present = false;
        self.rows_since_optimize = 0;
        self.sid_cache.clear();
        self.call_cache.clear();
        self.reconciled_stats.clear();
        Ok(())
    }

    fn update_progress(&self, state: LogIndexState, cursor: i64, max_rowid: i64) {
        let pct = calc_percent(cursor, max_rowid, true);
        let mut st = self.shared.write();
        st.status.state = state;
        st.status.percent = pct;
        st.status.bytes = schema::db_file_bytes(&self.path);
        st.status.error = None;
        st.cursor = cursor;
        st.fts_pending = self.fts_pending;
    }

    fn mark_ready(&self, _max_rowid: i64) {
        self.refresh_status_counts(Some(LogIndexState::Ready));
    }

    fn refresh_status_counts(&self, force_state: Option<LogIndexState>) {
        let (rows, sessions, last_opt) = if let Some(ref conn) = self.log_conn {
            let r: u64 = conn
                .query_row("SELECT COUNT(*) FROM events", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64;
            let s: u64 = conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64;
            let lo = schema::get_meta(conn, META_LAST_OPTIMIZE).ok().flatten();
            (r, s, lo)
        } else {
            (0, 0, None)
        };
        let bytes = schema::db_file_bytes(&self.path);
        let mut st = self.shared.write();
        if let Some(state) = force_state {
            st.status.state = state;
            if state == LogIndexState::Ready {
                st.status.percent = 100;
                st.status.error = None;
            }
        }
        st.status.rows = rows;
        st.status.sessions = sessions;
        st.status.bytes = bytes;
        st.status.last_optimize = last_opt;
        st.cursor = self.cursor;
        st.fts_pending = self.fts_pending;
    }

    fn set_error(&self, msg: String) {
        let mut st = self.shared.write();
        st.status.state = LogIndexState::Error;
        st.status.error = Some(msg);
    }
}

struct RawMessage {
    rowid: i64,
    session_id: String,
    seq: i64,
    at: Option<String>,
    body: String,
}

/// Returns `true` when `e` is a SQLite engine error whose message contains `needle`.
///
/// Handles both `rusqlite::Error::SqliteFailure(_, Some(msg))` and, when workspace
/// feature unification turns on `rusqlite/modern_sqlite`, `rusqlite::Error::SqlInputError`.
/// Because `SqlInputError` is `#[cfg(feature = "modern_sqlite")]`-gated inside `rusqlite`
/// itself and `agent` builds both with and without that dependency feature, we cannot name
/// the variant here; instead we identify it as a non-`SqliteFailure` error whose
/// `std::error::Error::source()` is a `rusqlite::ffi::Error` and inspect its formatted
/// message.
fn sqlite_msg_contains(e: &rusqlite::Error, needle: &str) -> bool {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.contains(needle),
        rusqlite::Error::SqliteFailure(_, None)
        | rusqlite::Error::FromSqlConversionFailure(..)
        | rusqlite::Error::ToSqlConversionFailure(..) => false,
        other => {
            let has_ffi_source = std::error::Error::source(other)
                .and_then(|src| src.downcast_ref::<rusqlite::ffi::Error>())
                .is_some();
            has_ffi_source && other.to_string().contains(needle)
        }
    }
}

fn is_sqlite_busy_or_locked(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _,
        )
    )
}

fn is_anyhow_busy_or_locked(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(is_sqlite_busy_or_locked)
    })
}

fn calc_percent(cursor: i64, max_rowid: i64, in_progress: bool) -> u8 {
    if max_rowid <= 0 {
        return if in_progress { 99 } else { 100 };
    }
    let c = cursor.max(0) as u128;
    let m = max_rowid as u128;
    if c >= m {
        return if in_progress { 99 } else { 100 };
    }
    ((c * 99) / m).min(99) as u8
}

fn compute_stream_label(
    stream_of: Option<&str>,
    name: Option<&str>,
    desk: Option<&str>,
) -> Option<String> {
    if stream_of.is_some() {
        name.filter(|s| !s.is_empty()).map(str::to_owned)
    } else if desk.is_some() {
        Some("s0".to_owned())
    } else {
        None
    }
}

fn lookup_session_meta(sconn: &Connection, uuid: &str) -> Result<SessionMeta> {
    match sconn.prepare_cached(
        "SELECT title, kind, created_at, stream_of, name, desk FROM sessions WHERE id = ?1",
    ) {
        Ok(mut stmt) => {
            type MetaRow = (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            );
            let row: Option<MetaRow> = stmt
                .query_row([uuid], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })
                .optional()
                .context("query sessions metadata")?;
            return Ok(match row {
                Some((title, kind, created_at, stream_of, name, desk)) => {
                    let stream_label = compute_stream_label(
                        stream_of.as_deref(),
                        name.as_deref(),
                        desk.as_deref(),
                    );
                    SessionMeta {
                        title,
                        kind,
                        created: parse_timestamp_ms(created_at.as_deref()),
                        stream_of,
                        stream_label,
                    }
                }
                None => SessionMeta {
                    title: None,
                    kind: None,
                    created: None,
                    stream_of: None,
                    stream_label: None,
                },
            });
        }
        Err(ref e) if sqlite_msg_contains(e, "no such table") => {
            return Ok(SessionMeta {
                title: None,
                kind: None,
                created: None,
                stream_of: None,
                stream_label: None,
            });
        }
        Err(ref e) if sqlite_msg_contains(e, "no such column") => {
            // Fall back for synthetic test databases without 238 columns.
        }
        Err(e) => return Err(e).context("prepare sessions metadata lookup"),
    }
    let mut stmt = sconn
        .prepare_cached("SELECT title, kind, created_at FROM sessions WHERE id = ?1")
        .context("prepare sessions metadata lookup (fallback)")?;
    let row: Option<(Option<String>, Option<String>, Option<String>)> = stmt
        .query_row([uuid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .context("query sessions metadata")?;
    Ok(match row {
        Some((title, kind, created_at)) => SessionMeta {
            title,
            kind,
            created: parse_timestamp_ms(created_at.as_deref()),
            stream_of: None,
            stream_label: None,
        },
        None => SessionMeta {
            title: None,
            kind: None,
            created: None,
            stream_of: None,
            stream_label: None,
        },
    })
}

fn ensure_sid_in_tx(
    tx: &rusqlite::Transaction<'_>,
    sid_cache: &mut HashMap<String, i64>,
    uuid: &str,
    meta: Option<&SessionMeta>,
) -> Result<i64> {
    if let Some(&sid) = sid_cache.get(uuid) {
        return Ok(sid);
    }
    if let Some(sid) = tx
        .query_row("SELECT sid FROM sessions WHERE uuid = ?1", [uuid], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
    {
        sid_cache.insert(uuid.to_owned(), sid);
        return Ok(sid);
    }
    let (title, kind, created, stream_of, stream_label) = meta
        .map(|m| {
            (
                m.title.as_deref(),
                m.kind.as_deref(),
                m.created,
                m.stream_of.as_deref(),
                m.stream_label.as_deref(),
            )
        })
        .unwrap_or((None, None, None, None, None));
    tx.execute(
        "INSERT INTO sessions(uuid, title, kind, created, stream_of, stream_label) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![uuid, title, kind, created, stream_of, stream_label],
    )?;
    let sid = tx.last_insert_rowid();
    sid_cache.insert(uuid.to_owned(), sid);
    Ok(sid)
}

fn insert_events_in_tx(
    tx: &rusqlite::Transaction<'_>,
    sid: i64,
    seq: i64,
    at_ms: Option<i64>,
    events: &[ExtractedEvent],
    mirror_fts: bool,
    trigram: bool,
) -> Result<u64> {
    if events.is_empty() {
        return Ok(0);
    }
    let mut ins_ev = tx.prepare_cached(
        "INSERT OR IGNORE INTO events \
         (sid, seq, part, at, role, kind, tool, call_id, is_error, bytes, text) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    let mut ins_fts = if mirror_fts {
        Some(tx.prepare_cached("INSERT INTO events_fts(rowid, text) VALUES (?1, ?2)")?)
    } else {
        None
    };
    let mut ins_tri = if mirror_fts && trigram {
        Some(tx.prepare_cached("INSERT INTO events_tri(rowid, text) VALUES (?1, ?2)")?)
    } else {
        None
    };

    let mut inserted: u64 = 0;
    for ev in events {
        let changed = ins_ev.execute(params![
            sid,
            seq,
            ev.part,
            at_ms,
            ev.role,
            ev.kind,
            ev.tool,
            ev.call_id,
            ev.is_error,
            ev.bytes,
            ev.text,
        ])?;
        if changed > 0 {
            inserted += 1;
            if let Some(ref mut fts_stmt) = ins_fts {
                let rowid = tx.last_insert_rowid();
                fts_stmt.execute(params![rowid, ev.text])?;
                if let Some(ref mut tri_stmt) = ins_tri {
                    tri_stmt.execute(params![rowid, ev.text])?;
                }
            }
        }
    }
    Ok(inserted)
}

/// Resolve `tool` and `is_error` for a `ToolResponse` part (contract B2):
/// 1. Join `tool_calls(session_id, call_id)` in `sessions.sqlite`.
/// 2. Fall back to the matching `ToolCall` part cached in memory or already in `log.sqlite`.
fn resolve_tool_result(
    sconn: &Connection,
    log_conn: Option<&Connection>,
    call_cache: &HashMap<(String, String), String>,
    session_id: &str,
    sid_cached: Option<i64>,
    call_id: &str,
) -> Result<ToolResultMeta> {
    match sconn.prepare_cached(
        "SELECT name, is_error FROM tool_calls WHERE session_id = ?1 AND call_id = ?2",
    ) {
        Ok(mut stmt) => {
            if let Some((name, is_err)) = stmt
                .query_row(params![session_id, call_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .optional()
                .context("query tool_calls for tool result metadata")?
            {
                return Ok(ToolResultMeta {
                    tool: Some(name),
                    is_error: Some(is_err != 0),
                });
            }
        }
        Err(ref e) if sqlite_msg_contains(e, "no such table") => {}
        Err(e) => return Err(e).context("prepare tool_calls lookup"),
    }

    if let Some(tool) = call_cache.get(&(session_id.to_owned(), call_id.to_owned())) {
        return Ok(ToolResultMeta {
            tool: Some(tool.clone()),
            is_error: None,
        });
    }

    if let (Some(conn), Some(sid)) = (log_conn, sid_cached) {
        let mut stmt = conn
            .prepare_cached(
                "SELECT tool FROM events WHERE sid = ?1 AND call_id = ?2 AND kind = 'call' LIMIT 1",
            )
            .context("prepare log events tool fallback")?;
        if let Some(tool) = stmt
            .query_row(params![sid, call_id], |r| r.get::<_, Option<String>>(0))
            .optional()
            .context("query log events tool fallback")?
        {
            return Ok(ToolResultMeta {
                tool,
                is_error: None,
            });
        }
    }

    Ok(ToolResultMeta::default())
}

fn remove_sidecars(path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let p = schema::sidecar_path(path, suffix);
        let _ = fs::remove_file(p);
    }
}

fn remove_db_files(path: &Path) {
    let _ = fs::remove_file(path);
    remove_sidecars(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_msg_contains_matches_sqlite_failure_and_rejects_other_variants() {
        let col_err = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some("no such column: stream_of".to_owned()),
        );
        assert!(sqlite_msg_contains(&col_err, "no such column"));
        assert!(!sqlite_msg_contains(&col_err, "no such table"));

        let no_msg = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            None,
        );
        assert!(!sqlite_msg_contains(&no_msg, "no such column"));
        assert!(!sqlite_msg_contains(&no_msg, "SQL"));

        let non_sqlite = rusqlite::Error::InvalidColumnName("no such column: stream_of".to_owned());
        assert!(!sqlite_msg_contains(&non_sqlite, "no such column"));

        let from_sql = rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR)),
        );
        assert!(!sqlite_msg_contains(&from_sql, "SQL"));
    }

    #[test]
    fn sqlite_msg_contains_matches_prepare_errors_under_both_feature_sets() {
        // Under `rusqlite/modern_sqlite`, `prepare` returns `Error::SqlInputError`;
        // without it, `prepare` returns `Error::SqliteFailure`. Both must match.
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .expect("create table");

        let col_err = conn.prepare("SELECT stream_of FROM t").unwrap_err();
        assert!(
            sqlite_msg_contains(&col_err, "no such column"),
            "expected 'no such column' match for {col_err:?}"
        );
        assert!(!sqlite_msg_contains(&col_err, "no such table"));

        let tbl_err = conn.prepare("SELECT 1 FROM nonexistent_table").unwrap_err();
        assert!(
            sqlite_msg_contains(&tbl_err, "no such table"),
            "expected 'no such table' match for {tbl_err:?}"
        );
        assert!(!sqlite_msg_contains(&tbl_err, "no such column"));

        let syntax_err = conn.prepare("SELECT * FROM").unwrap_err();
        assert!(!sqlite_msg_contains(&syntax_err, "no such column"));
        assert!(!sqlite_msg_contains(&syntax_err, "no such table"));
    }

    #[test]
    fn backfill_pace_sleep_respects_duty_cycle_and_bounds() {
        let cap = Duration::from_secs(5);
        // Zero work needs no sleep.
        assert_eq!(backfill_pace_sleep(Duration::ZERO, 20, cap), Duration::ZERO);
        // 20% duty cycle => work / (work + sleep) = 1/5 => sleep = 4 * work.
        assert_eq!(
            backfill_pace_sleep(Duration::from_millis(100), 20, cap),
            Duration::from_millis(400)
        );
        // 50% duty cycle => sleep = work.
        assert_eq!(
            backfill_pace_sleep(Duration::from_millis(250), 50, cap),
            Duration::from_millis(250)
        );
        // 100% (or >100%) duty cycle => unpaced (zero sleep).
        assert_eq!(
            backfill_pace_sleep(Duration::from_millis(100), 100, cap),
            Duration::ZERO
        );
        assert_eq!(
            backfill_pace_sleep(Duration::from_millis(100), 150, cap),
            Duration::ZERO
        );
        // 0% is clamped to 1% (sleep = 99 * work), then capped at max_sleep.
        assert_eq!(
            backfill_pace_sleep(Duration::from_millis(10), 0, cap),
            Duration::from_millis(990)
        );
        assert_eq!(backfill_pace_sleep(Duration::from_secs(2), 20, cap), cap);
    }

    #[test]
    fn parse_backfill_duty_pct_defaults_and_clamps() {
        assert_eq!(parse_backfill_duty_pct(None), DEFAULT_BACKFILL_DUTY_PCT);
        assert_eq!(parse_backfill_duty_pct(Some("")), DEFAULT_BACKFILL_DUTY_PCT);
        assert_eq!(
            parse_backfill_duty_pct(Some("not-a-number")),
            DEFAULT_BACKFILL_DUTY_PCT
        );
        assert_eq!(parse_backfill_duty_pct(Some(" 35 ")), 35);
        assert_eq!(parse_backfill_duty_pct(Some("0")), MIN_BACKFILL_DUTY_PCT);
        assert_eq!(parse_backfill_duty_pct(Some("250")), MAX_BACKFILL_DUTY_PCT);
    }

    #[test]
    fn wait_backfill_pace_ignores_wake_but_wakes_on_cmd_and_shutdown() {
        // Wake notices must not bypass the pacing sleep.
        let sig = Signal::new();
        let _ = sig.drain_now(); // clear initial woke=true
        let sig_wake = Arc::clone(&sig);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            sig_wake.send_notice(LogNotice::Wake);
        });
        let start = Instant::now();
        let drained = sig.wait_backfill_pace(Duration::from_millis(80));
        t.join().unwrap();
        assert!(
            start.elapsed() >= Duration::from_millis(60),
            "Wake should not cut backfill pacing short (elapsed={:?})",
            start.elapsed()
        );
        assert!(drained.woke);

        // Explicit commands wake immediately.
        let sig = Signal::new();
        let _ = sig.drain_now();
        let sig_cmd = Arc::clone(&sig);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            let _ = sig_cmd.send_cmd(WriterCmd::ConfigUpdated(LogConfig::default()));
        });
        let start = Instant::now();
        let drained = sig.wait_backfill_pace(Duration::from_secs(2));
        t.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "Command should wake backfill pacing promptly (elapsed={:?})",
            start.elapsed()
        );
        assert_eq!(drained.cmds.len(), 1);

        // Shutdown wakes immediately.
        let sig = Signal::new();
        let _ = sig.drain_now();
        let sig_sd = Arc::clone(&sig);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            sig_sd.shutdown();
        });
        let start = Instant::now();
        let drained = sig.wait_backfill_pace(Duration::from_secs(2));
        t.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "Shutdown should wake backfill pacing promptly (elapsed={:?})",
            start.elapsed()
        );
        assert!(drained.shutdown);
    }

    #[tokio::test]
    async fn schema_drift_missing_stream_of_degrades_to_ready_with_title_and_kind() {
        use crate::log_index::{LogIndex, tests::create_test_sessions_db};

        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        sconn
            .execute_batch(
                "DROP INDEX IF EXISTS sessions_stream_of; \
                 ALTER TABLE sessions DROP COLUMN stream_of;",
            )
            .expect("drop stream_of column to simulate older sessions schema");
        assert!(
            sconn.prepare("SELECT stream_of FROM sessions").is_err(),
            "stream_of column must be absent"
        );

        let sid = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, ?2, ?3, 'test-model', 'chat')",
                params![sid.to_string(), "2026-12-03T08:00:00+00:00", "Legacy Alpha"],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, ?3)",
                params![
                    sid.to_string(),
                    r#"{"role":"User","content":[{"Text":"hello from pre-stream schema"}]}"#,
                    "2026-12-03T08:01:00+00:00"
                ],
            )
            .unwrap();

        let idx = LogIndex::open(log_path, sessions_path, LogConfig::default())
            .await
            .expect("open log index");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            assert_ne!(
                st.state,
                LogIndexState::Error,
                "log index entered Error state on missing stream_of: {st:?}"
            );
            if st.state == LogIndexState::Ready && st.rows >= 1 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Ready; status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        {
            let r = idx.reader().expect("reader");
            let (title, kind, stream_of, stream_label): (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = r
                .query_row(
                    "SELECT title, kind, stream_of, stream_label FROM sessions WHERE uuid = ?1",
                    [sid.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .expect("indexed session row");
            assert_eq!(title.as_deref(), Some("Legacy Alpha"));
            assert_eq!(kind.as_deref(), Some("chat"));
            assert_eq!(stream_of, None);
            assert_eq!(stream_label, None);
        }

        // Exercise reconcile_sessions' no-such-column fallback by renaming the session
        // and waking the writer.
        sconn
            .execute(
                "UPDATE sessions SET title = 'Legacy Alpha Renamed' WHERE id = ?1",
                params![sid.to_string()],
            )
            .unwrap();
        idx.sink().send(LogNotice::Wake);

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            assert_ne!(
                st.state,
                LogIndexState::Error,
                "log index entered Error during reconcile on missing stream_of: {st:?}"
            );
            let title: Option<String> = idx
                .reader()
                .expect("reader")
                .query_row(
                    "SELECT title FROM sessions WHERE uuid = ?1",
                    [sid.to_string()],
                    |row| row.get(0),
                )
                .expect("indexed session title");
            if title.as_deref() == Some("Legacy Alpha Renamed") && st.state == LogIndexState::Ready
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for reconciled title; title={title:?}, status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let st = idx.status();
        assert_eq!(st.state, LogIndexState::Ready);
        assert_eq!(st.error, None);
    }

    #[tokio::test]
    async fn schema_drift_missing_tool_calls_table_degrades_to_ready() {
        use crate::log_index::{LogIndex, tests::create_test_sessions_db};

        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        sconn
            .execute_batch("DROP TABLE tool_calls;")
            .expect("drop tool_calls table");

        let sid = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, ?2, ?3, 'test-model', 'chat')",
                params![sid.to_string(), "2026-12-03T08:00:00+00:00", "No Tool Calls"],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, ?3)",
                params![
                    sid.to_string(),
                    r#"{"role":"Assistant","content":[{"ToolCall":{"call_id":"tc-1","fn_name":"read_file","fn_arguments":{"path":"README.md"}}}]}"#,
                    "2026-12-03T08:01:00+00:00"
                ],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 1, ?2, ?3)",
                params![
                    sid.to_string(),
                    r#"{"role":"Tool","content":[{"ToolResponse":{"call_id":"tc-1","content":"ok"}}]}"#,
                    "2026-12-03T08:01:01+00:00"
                ],
            )
            .unwrap();

        let idx = LogIndex::open(log_path, sessions_path, LogConfig::default())
            .await
            .expect("open log index");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            assert_ne!(
                st.state,
                LogIndexState::Error,
                "log index entered Error state on missing tool_calls table: {st:?}"
            );
            if st.state == LogIndexState::Ready && st.rows >= 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Ready; status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let r = idx.reader().expect("reader");
        let tool: Option<String> = r
            .query_row(
                "SELECT tool FROM events WHERE kind = 'result' AND call_id = 'tc-1'",
                [],
                |row| row.get(0),
            )
            .expect("tool result row");
        assert_eq!(tool.as_deref(), Some("read_file"));
        assert_eq!(idx.status().error, None);
    }

    #[tokio::test]
    async fn schema_drift_missing_messages_table_stays_ready() {
        use crate::log_index::LogIndex;

        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        // Empty sessions DB with no tables exercises step_follower + reconcile_sessions
        // no-such-table fallbacks.
        let sconn = Connection::open(&sessions_path).expect("open empty sessions.sqlite");
        sconn
            .execute_batch("PRAGMA journal_mode = WAL;")
            .expect("enable WAL");
        drop(sconn);

        let idx = LogIndex::open(log_path, sessions_path, LogConfig::default())
            .await
            .expect("open log index");

        // Wait for the initial step_follower + reconcile_sessions cycle to finish.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            assert_ne!(
                st.state,
                LogIndexState::Error,
                "log index entered Error on empty sessions DB: {st:?}"
            );
            if st.state == LogIndexState::Ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Ready on empty sessions DB; status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // Flush another wake + writer-thread round-trip so step_follower,
        // lookup_session_meta, and reconcile_sessions all run against the empty DB.
        idx.sink().send(LogNotice::Wake);
        let probe = runtime::SessionId::new();
        idx.set_previous_mode(probe, "endless")
            .await
            .expect("set_previous_mode on empty sessions DB");
        idx.set_previous_mode(probe, "endless")
            .await
            .expect("second writer round-trip");

        let st = idx.status();
        assert_eq!(
            st.state,
            LogIndexState::Ready,
            "expected Ready on empty sessions DB; status={st:?}"
        );
        assert_eq!(st.rows, 0);
        assert_eq!(st.error, None);
    }
}
