//! Writer thread: follower, backfill, rebuild, optimise (232 §5.4). Lane A.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use parking_lot::{Condvar, Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::oneshot;

use super::config::LogConfig;
use super::extract::{ToolResultMeta, extract_message, parse_timestamp_ms};
use super::schema::{self, META_CURSOR, META_FTS_PENDING, META_LAST_OPTIMIZE, META_SOURCE_PATH};
use super::{LogIndexState, LogIndexStatus, LogNotice};

/// Maximum `messages` rows pulled from `sessions.sqlite` per follower batch (brief / 232 §5.4).
const BATCH_SIZE: i64 = 2_000;
/// Periodic follower poll interval when idle (brief).
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Optimize FTS5 shadow tables after this many newly indexed event rows (brief / 232 §5.4).
const OPTIMIZE_EVERY_ROWS: u64 = 50_000;
/// Cap on in-memory `(session_id, call_id) -> tool_name` cache entries.
const CALL_CACHE_CAP: usize = 50_000;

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
        let mut q = self.state.lock();
        q.shutdown = true;
        self.cv.notify_one();
    }
}

struct BatchDrain {
    shutdown: bool,
    woke: bool,
    deleted: Vec<runtime::SessionId>,
    cmds: Vec<WriterCmd>,
}

impl Signal {
    fn drain_now(&self) -> BatchDrain {
        let mut q = self.state.lock();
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

    fn wait_or_poll(&self, timeout: Duration) -> BatchDrain {
        let mut q = self.state.lock();
        if !q.shutdown && !q.woke && q.deleted.is_empty() && q.cmds.is_empty() {
            let _ = self.cv.wait_for(&mut q, timeout);
        }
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
}

/// Spawn the writer thread for an open `LogIndex`.
pub(crate) fn spawn_writer(
    path: PathBuf,
    sessions_db: PathBuf,
    cfg: LogConfig,
    signal: Arc<Signal>,
    shared: Arc<RwLock<SharedState>>,
    swap_lock: Arc<RwLock<()>>,
    initial_conn: Option<Connection>,
    initial_needs_rebuild: bool,
) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("theuth-log-index".to_owned())
        .spawn(move || {
            let mut worker = WriterWorker::new(
                path,
                sessions_db,
                cfg,
                signal,
                shared,
                swap_lock,
                initial_conn,
                initial_needs_rebuild,
            );
            worker.run();
        })
        .context("spawn log index writer thread")
}

struct WriterWorker {
    path: PathBuf,
    sessions_db: PathBuf,
    cfg: LogConfig,
    signal: Arc<Signal>,
    shared: Arc<RwLock<SharedState>>,
    swap_lock: Arc<RwLock<()>>,
    log_conn: Option<Connection>,
    sessions_conn: Option<Connection>,
    needs_rebuild: bool,
    cursor: i64,
    fts_pending: bool,
    trigram_present: bool,
    rows_since_optimize: u64,
    sid_cache: HashMap<String, i64>,
    call_cache: HashMap<(String, String), String>,
}

impl WriterWorker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: PathBuf,
        sessions_db: PathBuf,
        cfg: LogConfig,
        signal: Arc<Signal>,
        shared: Arc<RwLock<SharedState>>,
        swap_lock: Arc<RwLock<()>>,
        initial_conn: Option<Connection>,
        initial_needs_rebuild: bool,
    ) -> Self {
        let (cursor, fts_pending, trigram_present) = if let Some(ref conn) = initial_conn {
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
            path,
            sessions_db,
            cfg,
            signal,
            shared,
            swap_lock,
            log_conn: initial_conn,
            sessions_conn: None,
            needs_rebuild: initial_needs_rebuild,
            cursor,
            fts_pending,
            trigram_present,
            rows_since_optimize: 0,
            sid_cache: HashMap::new(),
            call_cache: HashMap::new(),
        }
    }

    fn run(&mut self) {
        if self.needs_rebuild && self.cfg.index {
            self.needs_rebuild = false;
            if let Err(e) = self.do_rebuild() {
                tracing::warn!("log index startup rebuild failed: {e:#}");
                self.set_error(format!("{e:#}"));
            }
        }

        // Reconcile trigram table with initial config if already open.
        if self.cfg.index && self.log_conn.is_some() {
            if let Err(e) = self.reconcile_trigram() {
                tracing::warn!("log index trigram reconcile failed: {e:#}");
            }
        }

        let mut caught_up = false;
        loop {
            let batch = if caught_up || !self.cfg.index || self.log_conn.is_none() {
                self.signal.wait_or_poll(POLL_INTERVAL)
            } else {
                // Backfill in progress: yield briefly between batches so foreground
                // readers and turns are not starved.
                thread::yield_now();
                self.signal.drain_now()
            };

            if batch.shutdown {
                break;
            }

            // Process explicit commands first.
            for cmd in batch.cmds {
                self.handle_cmd(cmd);
            }

            // Process session deletions before following new rows.
            if !batch.deleted.is_empty() {
                if let Err(e) = self.handle_sessions_deleted(&batch.deleted) {
                    tracing::warn!("log index delete sessions failed: {e:#}");
                    self.set_error(format!("{e:#}"));
                }
            }

            if !self.cfg.index || self.log_conn.is_none() {
                caught_up = true;
                continue;
            }

            match self.step_follower() {
                Ok(more) => {
                    caught_up = !more;
                    if batch.woke && caught_up {
                        // Already checked after the wake.
                    }
                }
                Err(e) => {
                    tracing::warn!("log index follower step failed: {e:#}");
                    self.set_error(format!("{e:#}"));
                    caught_up = true;
                }
            }
        }
    }

    fn handle_cmd(&mut self, cmd: WriterCmd) {
        match cmd {
            WriterCmd::ConfigUpdated(new_cfg) => {
                let was_index = self.cfg.index;
                self.cfg = new_cfg;
                if !self.cfg.index {
                    let mut st = self.shared.write();
                    st.status.state = LogIndexState::Off;
                    st.status.error = None;
                    return;
                }
                if !was_index && self.log_conn.is_none() {
                    if let Err(e) = self.reopen_or_create() {
                        tracing::warn!("log index reopen failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                        return;
                    }
                }
                if self.log_conn.is_some() {
                    if let Err(e) = self.reconcile_trigram() {
                        tracing::warn!("log index trigram update failed: {e:#}");
                        self.set_error(format!("{e:#}"));
                    } else {
                        self.refresh_status_counts(None);
                    }
                }
            }
            WriterCmd::Rebuild(reply) => {
                let res = self.do_rebuild();
                if let Err(ref e) = res {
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
        let _guard = self.swap_lock.write();
        let conn = schema::open_writer(&self.path)?;
        let existed_valid = schema::versions_match(&conn)?;
        if !existed_valid {
            schema::init_schema(&conn, self.cfg.trigram)?;
        }
        let _ = schema::set_meta(&conn, META_SOURCE_PATH, &self.sessions_db.to_string_lossy());
        self.cursor = schema::get_meta(&conn, META_CURSOR)?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        self.fts_pending = schema::get_meta(&conn, META_FTS_PENDING)?.as_deref() == Some("1");
        self.trigram_present = schema::has_trigram_table(&conn)?;
        self.sid_cache.clear();
        self.log_conn = Some(conn);
        drop(_guard);
        self.refresh_status_counts(Some(LogIndexState::Building));
        Ok(())
    }

    fn reconcile_trigram(&mut self) -> Result<()> {
        let Some(ref conn) = self.log_conn else {
            return Ok(());
        };
        let has = schema::has_trigram_table(conn)?;
        self.trigram_present = has;
        if self.cfg.trigram && !has {
            schema::create_trigram_table(conn)?;
            if !self.fts_pending {
                conn.execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                    .context("rebuild events_tri after enabling trigram")?;
            }
            self.trigram_present = true;
            schema::chmod_sidecars(&self.path);
        } else if !self.cfg.trigram && has {
            schema::drop_trigram_table(conn)?;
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
                Err(rusqlite::Error::SqliteFailure(_, Some(ref msg)))
                    if msg.contains("no such table") =>
                {
                    self.refresh_status_counts(Some(LogIndexState::Ready));
                    return Ok(false);
                }
                Err(e) => return Err(e).context("query max rowid in sessions.sqlite"),
            }
        };

        // Decide whether to enter bulk FTS mode on initial empty backfill.
        if self.cursor == 0 && !self.fts_pending && max_rowid > BATCH_SIZE {
            if let Some(ref conn) = self.log_conn {
                let ev_count: i64 =
                    conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
                if ev_count == 0 {
                    schema::set_meta(conn, META_FTS_PENDING, "1")?;
                    self.fts_pending = true;
                }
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
        let mut new_session_meta: HashMap<String, (Option<String>, Option<String>, Option<i64>)> =
            HashMap::new();
        {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            for msg in &raw_rows {
                if !self.sid_cache.contains_key(&msg.session_id)
                    && !new_session_meta.contains_key(&msg.session_id)
                {
                    let info = lookup_session_meta(sconn, &msg.session_id);
                    new_session_meta.insert(msg.session_id.clone(), info);
                }
            }
        }

        // Extract all messages in this batch.
        let mut prepared_rows: Vec<(
            String,
            i64,
            Option<i64>,
            Vec<super::extract::ExtractedEvent>,
        )> = Vec::with_capacity(raw_rows.len());
        {
            let sconn = self.sessions_conn.as_ref().expect("sessions_conn");
            let log_conn_ref = self.log_conn.as_ref();
            for msg in &raw_rows {
                let at_ms = parse_timestamp_ms(msg.at.as_deref());
                let sid_cached = self.sid_cache.get(&msg.session_id).copied();
                let extracted = match extract_message(&msg.body, msg.seq, cap_chars, |call_id| {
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
                prepared_rows.push((msg.session_id.clone(), msg.seq, at_ms, extracted));
            }
        }

        // Write the entire batch in one transaction on log.sqlite.
        let inserted_events = {
            let conn = self.log_conn.as_mut().expect("log_conn");
            let tx = conn.transaction()?;
            let mut inserted: u64 = 0;

            for (session_uuid, seq, at_ms, events) in prepared_rows {
                let sid = ensure_sid_in_tx(
                    &tx,
                    &mut self.sid_cache,
                    &session_uuid,
                    new_session_meta.get(&session_uuid),
                )?;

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

    fn finish_bulk_fts(&mut self) -> Result<()> {
        let Some(ref conn) = self.log_conn else {
            return Ok(());
        };
        conn.execute_batch("INSERT INTO events_fts(events_fts) VALUES('rebuild');")
            .context("bulk rebuild events_fts")?;
        if self.trigram_present {
            conn.execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                .context("bulk rebuild events_tri")?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(conn, META_FTS_PENDING, "0")?;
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
        conn.execute_batch("INSERT INTO events_fts(events_fts) VALUES('optimize');")
            .context("optimize events_fts")?;
        if self.trigram_present {
            conn.execute_batch("INSERT INTO events_tri(events_tri) VALUES('optimize');")
                .context("optimize events_tri")?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(conn, META_LAST_OPTIMIZE, &now)?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        self.rows_since_optimize = 0;
        Ok(())
    }

    fn handle_sessions_deleted(&mut self, ids: &[runtime::SessionId]) -> Result<()> {
        let Some(ref mut conn) = self.log_conn else {
            return Ok(());
        };
        let mirror_fts = !self.fts_pending;
        let trigram = self.trigram_present;

        let tx = conn.transaction()?;
        for id in ids {
            let uuid = id.to_string();
            let sid: Option<i64> = tx
                .query_row("SELECT sid FROM sessions WHERE uuid = ?1", [&uuid], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(sid) = sid else {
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
            self.sid_cache.remove(&uuid);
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
            sconn_opt.map(|sc| lookup_session_meta(sc, uuid))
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
            sconn_opt.map(|sc| lookup_session_meta(sc, uuid))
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
            sconn_opt.map(|sc| lookup_session_meta(sc, uuid))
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
        {
            let mut st = self.shared.write();
            st.status.state = LogIndexState::Rebuilding;
            st.status.percent = 0;
            st.status.error = None;
        }

        // Snapshot existing markers and session_state keyed by session UUID.
        let mut saved_markers: Vec<(String, i64, i64, i64, String)> = Vec::new();
        let mut saved_states: Vec<(String, Option<String>)> = Vec::new();
        if let Some(ref conn) = self.log_conn {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.uuid, m.n, m.from_seq, m.to_seq, m.body \
                 FROM markers m JOIN sessions s ON s.sid = m.sid \
                 ORDER BY s.uuid, m.n ASC",
            ) {
                if let Ok(iter) = stmt.query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                }) {
                    for row in iter.flatten() {
                        saved_markers.push(row);
                    }
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.uuid, st.previous_mode \
                 FROM session_state st JOIN sessions s ON s.sid = st.sid",
            ) {
                if let Ok(iter) = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))) {
                    for row in iter.flatten() {
                        saved_states.push(row);
                    }
                }
            }
        }

        let tmp_path = schema::sidecar_path(&self.path, ".rebuild");
        remove_db_files(&tmp_path);

        let mut new_conn = schema::open_writer(&tmp_path)?;
        schema::init_schema(&new_conn, self.cfg.trigram)?;
        schema::set_meta(
            &new_conn,
            META_SOURCE_PATH,
            &self.sessions_db.to_string_lossy(),
        )?;
        schema::set_meta(&new_conn, META_FTS_PENDING, "1")?;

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

            loop {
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
                        Some(lookup_session_meta(sconn, &msg.session_id))
                    } else {
                        None
                    };
                    let sid =
                        ensure_sid_in_tx(&tx, &mut new_sid_cache, &msg.session_id, meta.as_ref())?;
                    let at_ms = parse_timestamp_ms(msg.at.as_deref());
                    let extracted =
                        match extract_message(&msg.body, msg.seq, cap_chars, |call_id| {
                            resolve_tool_result(
                                sconn,
                                None,
                                &new_call_cache,
                                &msg.session_id,
                                Some(sid),
                                call_id,
                            )
                        }) {
                            Ok(evs) => evs,
                            Err(_) => Vec::new(),
                        };

                    let mut ins_ev = tx.prepare_cached(
                        "INSERT OR IGNORE INTO events \
                         (sid, seq, part, at, role, kind, tool, call_id, is_error, bytes, text) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )?;
                    for ev in extracted {
                        if ev.kind == "call"
                            && let (Some(ref cid), Some(ref tool)) = (&ev.call_id, &ev.tool)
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

                new_cursor = last_rowid;
                self.update_progress(LogIndexState::Rebuilding, new_cursor, max_rowid);
                thread::yield_now();

                if (raw_rows.len() as i64) < BATCH_SIZE {
                    break;
                }
            }
        }

        // Restore preserved markers and session_state into the rebuilt DB.
        if !saved_markers.is_empty() || !saved_states.is_empty() {
            let sconn_opt = self.sessions_conn.as_ref();
            let tx = new_conn.transaction()?;
            for (uuid, n, from_seq, to_seq, body) in saved_markers {
                let meta = if !new_sid_cache.contains_key(&uuid) {
                    sconn_opt.map(|sc| lookup_session_meta(sc, &uuid))
                } else {
                    None
                };
                let sid = ensure_sid_in_tx(&tx, &mut new_sid_cache, &uuid, meta.as_ref())?;
                tx.execute(
                    "INSERT OR REPLACE INTO markers(sid, n, from_seq, to_seq, body) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![sid, n, from_seq, to_seq, body],
                )?;
            }
            for (uuid, prev_mode) in saved_states {
                let meta = if !new_sid_cache.contains_key(&uuid) {
                    sconn_opt.map(|sc| lookup_session_meta(sc, &uuid))
                } else {
                    None
                };
                let sid = ensure_sid_in_tx(&tx, &mut new_sid_cache, &uuid, meta.as_ref())?;
                tx.execute(
                    "INSERT OR REPLACE INTO session_state(sid, previous_mode) VALUES (?1, ?2)",
                    params![sid, prev_mode],
                )?;
            }
            tx.commit()?;
        }

        // Build FTS tables in one pass.
        new_conn
            .execute_batch("INSERT INTO events_fts(events_fts) VALUES('rebuild');")
            .context("rebuild events_fts in temp index")?;
        if self.cfg.trigram {
            new_conn
                .execute_batch("INSERT INTO events_tri(events_tri) VALUES('rebuild');")
                .context("rebuild events_tri in temp index")?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        schema::set_meta(&new_conn, META_FTS_PENDING, "0")?;
        schema::set_meta(&new_conn, META_LAST_OPTIMIZE, &now)?;

        // Fold temp WAL into main temp file before atomic swap.
        let _ = new_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        drop(new_conn);
        remove_sidecars(&tmp_path);

        // Atomically replace the live file under swap_lock so new readers never see a stale WAL.
        {
            let _guard = self.swap_lock.write();
            self.log_conn = None;
            remove_sidecars(&self.path);
            fs::rename(&tmp_path, &self.path).with_context(|| {
                format!(
                    "atomic rename {} -> {}",
                    tmp_path.display(),
                    self.path.display()
                )
            })?;
            schema::ensure_private_file(&self.path)?;
            let reopened = schema::open_writer(&self.path)?;
            self.trigram_present = schema::has_trigram_table(&reopened)?;
            self.log_conn = Some(reopened);
        }

        self.cursor = new_cursor;
        self.fts_pending = false;
        self.rows_since_optimize = 0;
        self.sid_cache = new_sid_cache;
        self.call_cache = new_call_cache;
        self.cfg.index = true;
        self.mark_ready(new_cursor);
        Ok(())
    }

    fn do_delete(&mut self) -> Result<()> {
        {
            let _guard = self.swap_lock.write();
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

fn lookup_session_meta(
    sconn: &Connection,
    uuid: &str,
) -> (Option<String>, Option<String>, Option<i64>) {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = sconn
        .prepare_cached("SELECT title, kind, created_at FROM sessions WHERE id = ?1")
        .ok()
        .and_then(|mut stmt| {
            stmt.query_row([uuid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()
                .ok()
                .flatten()
        });
    match row {
        Some((title, kind, created_at)) => (title, kind, parse_timestamp_ms(created_at.as_deref())),
        None => (None, None, None),
    }
}

fn ensure_sid_in_tx(
    tx: &rusqlite::Transaction<'_>,
    sid_cache: &mut HashMap<String, i64>,
    uuid: &str,
    meta: Option<&(Option<String>, Option<String>, Option<i64>)>,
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
    let (title, kind, created) = meta
        .map(|(t, k, c)| (t.as_deref(), k.as_deref(), *c))
        .unwrap_or((None, None, None));
    tx.execute(
        "INSERT INTO sessions(uuid, title, kind, created) VALUES (?1, ?2, ?3, ?4)",
        params![uuid, title, kind, created],
    )?;
    let sid = tx.last_insert_rowid();
    sid_cache.insert(uuid.to_owned(), sid);
    Ok(sid)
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
) -> ToolResultMeta {
    if let Ok(mut stmt) = sconn.prepare_cached(
        "SELECT name, is_error FROM tool_calls WHERE session_id = ?1 AND call_id = ?2",
    ) {
        if let Ok(Some((name, is_err))) = stmt
            .query_row(params![session_id, call_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()
        {
            return ToolResultMeta {
                tool: Some(name),
                is_error: Some(is_err != 0),
            };
        }
    }

    if let Some(tool) = call_cache.get(&(session_id.to_owned(), call_id.to_owned())) {
        return ToolResultMeta {
            tool: Some(tool.clone()),
            is_error: None,
        };
    }

    if let (Some(conn), Some(sid)) = (log_conn, sid_cached) {
        if let Ok(mut stmt) = conn.prepare_cached(
            "SELECT tool FROM events WHERE sid = ?1 AND call_id = ?2 AND kind = 'call' LIMIT 1",
        ) {
            if let Ok(Some(tool)) = stmt
                .query_row(params![sid, call_id], |r| r.get::<_, Option<String>>(0))
                .optional()
            {
                return ToolResultMeta {
                    tool,
                    is_error: None,
                };
            }
        }
    }

    ToolResultMeta::default()
}

fn remove_sidecars(path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let p = schema::sidecar_path(path, suffix);
        let _ = fs::remove_file(p);
    }
}

fn remove_db_files(path: &Path) {
    let _ = fs::remove_file(path);
    remove_sidecars(path);
}
