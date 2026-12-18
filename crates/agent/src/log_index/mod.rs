//! Design 235: the log index — `log.sqlite`, a derived, local, rebuildable index of
//! sessions.sqlite `messages` (see docs/design/235-log-mode-contract.md). Lane A.

pub mod config;
pub mod extract;
pub mod guard;
pub mod markers;
pub mod read;
pub mod schema;
pub mod search;
pub mod writer;

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::{Context, Result, anyhow};
use parking_lot::{Mutex, RwLock};
use rusqlite::OptionalExtension;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub use config::LogConfig;
use writer::{MarkerRow, SharedState, Signal, SwapGate, SwapReadGuard, WriterCmd, WriterInit};

/// Read-only SQLite connection wrapper returned by [`LogIndex::reader`] and
/// [`LogIndex::sessions_reader`].
///
/// For `log.sqlite` connections (`reader()`), holds a swap read guard for the
/// connection's full lifetime so `rebuild()` and `delete()` wait until all active
/// readers close their file descriptors and WAL/SHM mappings before unlinking or
/// renaming the database file.
pub struct LogReader {
    // Field order matters: Rust drops fields in declaration order, so `conn`
    // closes its file descriptors and WAL/SHM mappings BEFORE `_guard`
    // releases the swap read lock.
    conn: rusqlite::Connection,
    _guard: Option<SwapReadGuard>,
}

impl std::fmt::Debug for LogReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogReader")
            .field("guarded", &self._guard.is_some())
            .finish_non_exhaustive()
    }
}

impl std::ops::Deref for LogReader {
    type Target = rusqlite::Connection;

    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

impl std::ops::DerefMut for LogReader {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.conn
    }
}

/// Lifecycle state of the local log index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LogIndexState {
    /// Index is disabled or deleted.
    Off,
    /// Initial backfill or incremental catch-up is running.
    Building,
    /// Index is caught up and ready for queries.
    Ready,
    /// A full rebuild is in progress into a sidecar file.
    Rebuilding,
    /// Last writer operation encountered an error (see [`LogIndexStatus::error`]).
    Error,
}

/// Snapshot of `log.sqlite` health, size, and backfill progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LogIndexStatus {
    /// Current lifecycle state of the index.
    pub state: LogIndexState,
    /// Backfill progress over `messages` rowids (0..=100).
    pub percent: u8,
    /// Number of rows in `events`.
    pub rows: u64,
    /// Number of indexed sessions.
    pub sessions: u64,
    /// On-disk size of `log.sqlite` including `-wal`.
    pub bytes: u64,
    /// RFC 3339 timestamp of the last FTS optimize/rebuild.
    pub last_optimize: Option<String>,
    /// Last writer error, if any.
    pub error: Option<String>,
    /// Filesystem path of `log.sqlite`.
    pub path: String,
}

/// Notifications emitted by [`crate::store::Store`] after durable commits.
#[derive(Clone, Debug)]
pub enum LogNotice {
    /// One or more rows were committed to `sessions.sqlite`; wake the follower.
    Wake,
    /// These sessions were deleted from `sessions.sqlite`; purge their indexed data.
    SessionsDeleted(Vec<runtime::SessionId>),
}

/// Non-blocking, infallible post-commit notice sink attached to [`crate::store::Store`].
#[derive(Clone, Default)]
pub struct LogSink {
    signal: Option<Arc<Signal>>,
}

impl LogSink {
    /// A no-op sink (used when the index is disabled or on private stores).
    pub fn none() -> Self {
        Self { signal: None }
    }

    /// Deliver `n` to the writer thread. Never blocks and never errors.
    pub fn send(&self, n: LogNotice) {
        if let Some(ref sig) = self.signal {
            sig.send_notice(n);
        }
    }
}

struct Inner {
    path: Option<PathBuf>,
    sessions_db: Option<PathBuf>,
    cfg: Arc<RwLock<LogConfig>>,
    shared: Arc<RwLock<SharedState>>,
    swap_gate: Arc<SwapGate>,
    signal: Option<Arc<Signal>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(ref sig) = self.signal {
            sig.shutdown();
        }
        if let Some(handle) = self.thread.lock().take() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                // Never block a Tokio worker thread waiting for a rebuild/trigram pass to unwind.
                rt.spawn_blocking(move || {
                    let _ = handle.join();
                });
            } else {
                let _ = handle.join();
            }
        }
    }
}

/// Handle to the local derived log index (`~/.theuth/log.sqlite`). Cheap to clone.
#[derive(Clone)]
pub struct LogIndex {
    inner: Arc<Inner>,
}

impl LogIndex {
    /// Opens or creates `path` (0600), starts the writer thread (follower, backfill,
    /// periodic optimise). Returns at once; backfill runs in the background.
    /// `sessions_db` is the path of `sessions.sqlite` (opened read-only by the follower).
    pub async fn open(path: PathBuf, sessions_db: PathBuf, cfg: LogConfig) -> Result<LogIndex> {
        let open_path = path.clone();
        let open_sessions = sessions_db.clone();
        let open_cfg = cfg.clone();

        tokio::task::spawn_blocking(move || Self::open_sync(open_path, open_sessions, open_cfg))
            .await
            .context("join log index open task")?
    }

    fn open_sync(path: PathBuf, sessions_db: PathBuf, cfg: LogConfig) -> Result<LogIndex> {
        // UNF-25: a runaway log.sqlite-wal (2.6 GB on P50) is named at startup.
        platform::wal::check_size("log.sqlite", &path);
        let path_str = path.to_string_lossy().into_owned();
        let swap_gate = SwapGate::new();
        let signal = Signal::new();

        let (initial_conn, initial_needs_rebuild, initial_shared) = if !cfg.index {
            let shared = SharedState {
                status: LogIndexStatus {
                    state: LogIndexState::Off,
                    percent: 0,
                    rows: 0,
                    sessions: 0,
                    bytes: schema::db_file_bytes(&path),
                    last_optimize: None,
                    error: None,
                    path: path_str,
                },
                cursor: 0,
                fts_pending: false,
            };
            (None, false, shared)
        } else {
            let existed = path.exists();
            let conn = schema::open_writer(&path)?;
            let needs_rebuild = if existed {
                !schema::versions_match(&conn)?
            } else {
                schema::init_schema(&conn, cfg.trigram)?;
                let _ = schema::set_meta(
                    &conn,
                    schema::META_SOURCE_PATH,
                    &sessions_db.to_string_lossy(),
                );
                schema::chmod_sidecars(&path);
                false
            };

            let (cursor, fts_pending, rows, sessions, last_opt) = if needs_rebuild {
                (0, true, 0, 0, None)
            } else {
                let c = schema::get_meta(&conn, schema::META_CURSOR)?
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                let fp = schema::get_meta(&conn, schema::META_FTS_PENDING)?.as_deref() == Some("1");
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
                let lo = schema::get_meta(&conn, schema::META_LAST_OPTIMIZE)?;
                (c, fp, r, s, lo)
            };

            let max_source_rowid: i64 = if sessions_db.exists() {
                schema::open_sessions_reader(&sessions_db)
                    .ok()
                    .and_then(|sc| {
                        sc.query_row("SELECT COALESCE(MAX(rowid), 0) FROM messages", [], |r| {
                            r.get::<_, i64>(0)
                        })
                        .ok()
                    })
                    .unwrap_or(0)
            } else {
                0
            };

            let (state, percent) = if needs_rebuild {
                (LogIndexState::Rebuilding, 0)
            } else if fts_pending || max_source_rowid != cursor {
                let pct = if max_source_rowid > 0 {
                    (((cursor.max(0) as u128) * 99) / (max_source_rowid as u128)).min(99) as u8
                } else {
                    99
                };
                (LogIndexState::Building, pct)
            } else {
                (LogIndexState::Ready, 100)
            };

            let shared = SharedState {
                status: LogIndexStatus {
                    state,
                    percent,
                    rows,
                    sessions,
                    bytes: schema::db_file_bytes(&path),
                    last_optimize: last_opt,
                    error: None,
                    path: path_str,
                },
                cursor,
                fts_pending,
            };
            (Some(conn), needs_rebuild, shared)
        };

        let cfg_shared = Arc::new(RwLock::new(cfg.clone()));
        let shared = Arc::new(RwLock::new(initial_shared));
        let handle = writer::spawn_writer(WriterInit {
            path: path.clone(),
            sessions_db: sessions_db.clone(),
            cfg,
            cfg_shared: Arc::clone(&cfg_shared),
            signal: Arc::clone(&signal),
            shared: Arc::clone(&shared),
            swap_gate: Arc::clone(&swap_gate),
            initial_conn,
            initial_needs_rebuild,
        })?;

        Ok(Self {
            inner: Arc::new(Inner {
                path: Some(path),
                sessions_db: Some(sessions_db),
                cfg: cfg_shared,
                shared,
                swap_gate,
                signal: Some(signal),
                thread: Mutex::new(Some(handle)),
            }),
        })
    }

    /// A disabled handle: state `Off`; every reader/writer call errors with `"log index is off"`.
    pub fn disabled() -> LogIndex {
        let cfg = LogConfig {
            index: false,
            ..LogConfig::default()
        };
        let shared = SharedState {
            status: LogIndexStatus {
                state: LogIndexState::Off,
                percent: 0,
                rows: 0,
                sessions: 0,
                bytes: 0,
                last_optimize: None,
                error: None,
                path: String::new(),
            },
            cursor: 0,
            fts_pending: false,
        };
        Self {
            inner: Arc::new(Inner {
                path: None,
                sessions_db: None,
                cfg: Arc::new(RwLock::new(cfg)),
                shared: Arc::new(RwLock::new(shared)),
                swap_gate: SwapGate::new(),
                signal: None,
                thread: Mutex::new(None),
            }),
        }
    }

    /// Return a clonable post-commit notice sink for [`crate::store::Store::set_log_sink`].
    pub fn sink(&self) -> LogSink {
        LogSink {
            signal: self.inner.signal.clone(),
        }
    }

    /// Current status snapshot (state, percent, counts, bytes, last optimize, error, path).
    pub fn status(&self) -> LogIndexStatus {
        self.inner.shared.read().status.clone()
    }

    /// `Ok(())` when every `messages` row of `session` is indexed; `Err(percent)` while building or off.
    pub fn session_ready(&self, session: runtime::SessionId) -> Result<(), u8> {
        let (state, percent, fts_pending) = {
            let st = self.inner.shared.read();
            (st.status.state, st.status.percent, st.fts_pending)
        };
        match state {
            LogIndexState::Ready => Ok(()),
            LogIndexState::Off | LogIndexState::Error => Err(0),
            LogIndexState::Rebuilding => Err(percent),
            LogIndexState::Building => {
                if fts_pending {
                    return Err(percent);
                }
                // FTS is already live (incremental catch-up): compare per-session
                // MAX(seq) between sessions.sqlite and log.sqlite rather than rowids
                // so reused rowids cannot falsely report ready.
                let Ok(sconn) = self.sessions_reader() else {
                    return Err(percent);
                };
                let uuid = session.to_string();
                let src_max_seq: Option<i64> = sconn
                    .query_row(
                        "SELECT MAX(seq) FROM messages WHERE session_id = ?1",
                        [&uuid],
                        |r| r.get(0),
                    )
                    .ok()
                    .flatten();
                let Some(src_max) = src_max_seq else {
                    return Ok(());
                };
                let Ok(lconn) = self.reader() else {
                    return Err(percent);
                };
                let dst_max_seq: Option<i64> = lconn
                    .query_row(
                        "SELECT MAX(e.seq) \
                         FROM events e \
                         JOIN sessions s ON s.sid = e.sid \
                         WHERE s.uuid = ?1",
                        [&uuid],
                        |r| r.get(0),
                    )
                    .ok()
                    .flatten();
                match dst_max_seq {
                    Some(dst_max) if dst_max >= src_max => Ok(()),
                    _ => Err(percent),
                }
            }
        }
    }

    /// Current effective [`LogConfig`].
    pub fn config(&self) -> LogConfig {
        self.inner.cfg.read().clone()
    }

    /// Apply updated [`LogConfig`] live: trigram off drops `events_tri`; trigram on rebuilds
    /// it in the background on the writer thread.
    pub fn set_config(&self, cfg: LogConfig) {
        *self.inner.cfg.write() = cfg.clone();
        if let Some(ref sig) = self.inner.signal {
            let _ = sig.send_cmd(WriterCmd::ConfigUpdated(cfg));
        }
    }

    /// Build a fresh index file beside `log.sqlite`, swap atomically, preserving
    /// `markers` and `session_state`.
    pub async fn rebuild(&self) -> Result<()> {
        let Some(ref sig) = self.inner.signal else {
            return Err(anyhow!("log index is off"));
        };
        let (tx, rx) = oneshot::channel();
        sig.send_cmd(WriterCmd::Rebuild(tx))?;
        rx.await
            .context("log index writer dropped during rebuild")?
    }

    /// Remove `log.sqlite` and its `-wal`/`-shm` files; state becomes `Off` until next
    /// `open` or `rebuild`.
    pub async fn delete(&self) -> Result<()> {
        let Some(ref sig) = self.inner.signal else {
            return Ok(());
        };
        let (tx, rx) = oneshot::channel();
        sig.send_cmd(WriterCmd::Delete(tx))?;
        rx.await.context("log index writer dropped during delete")?
    }

    /// A fresh read-only connection to `log.sqlite`: `query_only=1`, `mmap_size` 2 GiB,
    /// `busy_timeout` 2 s. Holds the swap read guard for the returned [`LogReader`]'s lifetime.
    pub fn reader(&self) -> Result<LogReader> {
        let Some(ref path) = self.inner.path else {
            return Err(anyhow!("log index is off"));
        };
        let guard = self.inner.swap_gate.read();
        if self.inner.shared.read().status.state == LogIndexState::Off {
            return Err(anyhow!("log index is off"));
        }
        let conn = schema::open_reader(path)?;
        Ok(LogReader {
            conn,
            _guard: Some(guard),
        })
    }

    /// A fresh read-only connection to `sessions.sqlite` (for `log_read`).
    pub fn sessions_reader(&self) -> Result<LogReader> {
        let Some(ref path) = self.inner.sessions_db else {
            return Err(anyhow!("log index is off"));
        };
        let conn = schema::open_sessions_reader(path)?;
        Ok(LogReader { conn, _guard: None })
    }

    /// Read persisted trim markers for `session`, in order (`n ASC`).
    pub async fn markers(&self, session: runtime::SessionId) -> Result<Vec<markers::Marker>> {
        let this = self.clone();
        let uuid = session.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = this.reader()?;
            let mut stmt = conn.prepare(
                "SELECT m.body \
                 FROM markers m \
                 JOIN sessions s ON s.sid = m.sid \
                 WHERE s.uuid = ?1 \
                 ORDER BY m.n ASC",
            )?;
            let iter = stmt.query_map([uuid], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in iter {
                let body = row?;
                let marker: markers::Marker =
                    serde_json::from_str(&body).context("deserialize log marker")?;
                out.push(marker);
            }
            Ok(out)
        })
        .await
        .context("join markers read task")?
    }

    /// Append trim markers for `session` (append-only on trim).
    pub async fn append_markers(
        &self,
        session: runtime::SessionId,
        m: Vec<markers::Marker>,
    ) -> Result<()> {
        let Some(ref sig) = self.inner.signal else {
            return Err(anyhow!("log index is off"));
        };
        let rows = serialize_markers(&m)?;
        let (tx, rx) = oneshot::channel();
        sig.send_cmd(WriterCmd::AppendMarkers {
            uuid: session.to_string(),
            rows,
            reply: tx,
        })?;
        rx.await
            .context("log index writer dropped during append_markers")?
    }

    /// Replace all trim markers for `session` (used on coarsening).
    pub async fn replace_markers(
        &self,
        session: runtime::SessionId,
        m: Vec<markers::Marker>,
    ) -> Result<()> {
        let Some(ref sig) = self.inner.signal else {
            return Err(anyhow!("log index is off"));
        };
        let rows = serialize_markers(&m)?;
        let (tx, rx) = oneshot::channel();
        sig.send_cmd(WriterCmd::ReplaceMarkers {
            uuid: session.to_string(),
            rows,
            reply: tx,
        })?;
        rx.await
            .context("log index writer dropped during replace_markers")?
    }

    /// Read the stored previous memory mode for `session` (B5; fallback `"epochs"` in caller).
    pub async fn previous_mode(&self, session: runtime::SessionId) -> Option<String> {
        let this = self.clone();
        let uuid = session.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = this.reader().ok()?;
            conn.query_row(
                "SELECT st.previous_mode \
                 FROM session_state st \
                 JOIN sessions s ON s.sid = st.sid \
                 WHERE s.uuid = ?1",
                [uuid],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
        })
        .await
        .ok()
        .flatten()
    }

    /// Persist the previous memory mode for `session` (B5).
    pub async fn set_previous_mode(&self, session: runtime::SessionId, mode: &str) -> Result<()> {
        let Some(ref sig) = self.inner.signal else {
            return Err(anyhow!("log index is off"));
        };
        let (tx, rx) = oneshot::channel();
        sig.send_cmd(WriterCmd::SetPreviousMode {
            uuid: session.to_string(),
            mode: mode.to_owned(),
            reply: tx,
        })?;
        rx.await
            .context("log index writer dropped during set_previous_mode")?
    }

    /// Copy trim markers whose covered range fits within `max_seq` (`to_seq <= max_seq`)
    /// and `session_state.previous_mode` from `src` to `dst` after a session fork.
    /// No-op when the log index is `Off`.
    pub async fn copy_for_fork(
        &self,
        src: runtime::SessionId,
        dst: runtime::SessionId,
        max_seq: i64,
    ) -> Result<()> {
        if self.status().state == LogIndexState::Off {
            return Ok(());
        }
        let kept: Vec<markers::Marker> = self
            .markers(src)
            .await?
            .into_iter()
            .filter(|m| m.to_seq <= max_seq)
            .collect();
        if !kept.is_empty() {
            self.append_markers(dst, kept).await?;
        }
        if let Some(prev) = self.previous_mode(src).await {
            self.set_previous_mode(dst, &prev).await?;
        }
        Ok(())
    }
}

fn serialize_markers(items: &[markers::Marker]) -> Result<Vec<MarkerRow>> {
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let body = serde_json::to_string(item).context("serialize log marker")?;
        rows.push(MarkerRow {
            from_seq: item.from_seq,
            to_seq: item.to_seq,
            body,
        });
    }
    Ok(rows)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, Instant};

    use rusqlite::{Connection, params};

    use super::*;

    pub(crate) fn apply_test_sessions_migrations(conn: &Connection) {
        // Apply the real agent SQLite migrations (`crates/agent/migrations`,
        // including `0091_desk_streams.sql` for `stream_of`) so test fixtures
        // stay in lockstep with the product schema.
        for migration in sqlx::migrate!("./migrations").iter() {
            if !migration.migration_type.is_down_migration() {
                conn.execute_batch(migration.sql.as_str())
                    .unwrap_or_else(|e| {
                        panic!(
                            "apply agent migration {} ({}): {e}",
                            migration.version, migration.description
                        )
                    });
            }
        }
        // Guard against schema drift with `writer.rs`'s session metadata queries.
        conn.prepare(
            "SELECT title, kind, created_at, stream_of, name, desk FROM sessions WHERE id = ?1",
        )
        .expect("migrated sessions table must satisfy lookup_session_meta");
        conn.prepare("SELECT id, title, stream_of, name, desk FROM sessions")
            .expect("migrated sessions table must satisfy reconcile_sessions");
    }

    pub(crate) fn create_test_sessions_db(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).expect("open temp sessions.sqlite");
        conn.execute_batch("PRAGMA journal_mode = WAL;")
            .expect("enable WAL on temp sessions.sqlite");
        apply_test_sessions_migrations(&conn);
        conn
    }

    async fn wait_for_rows(idx: &LogIndex, expected: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            if st.state == LogIndexState::Ready && st.rows >= expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected} rows; status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn wait_for_exact_rows(idx: &LogIndex, expected: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = idx.status();
            if st.state == LogIndexState::Ready && st.rows == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for exact {expected} rows; status={st:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn disabled_index_reports_off_and_refuses_reader() {
        let idx = LogIndex::disabled();
        assert_eq!(idx.status().state, LogIndexState::Off);
        assert_eq!(idx.session_ready(runtime::SessionId::new()), Err(0));
        let err = idx.reader().unwrap_err().to_string();
        assert!(err.contains("log index is off"), "unexpected error: {err}");
        assert!(idx.previous_mode(runtime::SessionId::new()).await.is_none());
    }

    #[tokio::test]
    async fn follower_indexes_fts_trigram_deletes_and_rebuilds_preserving_markers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        let s2 = runtime::SessionId::new();

        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, ?2, ?3, 'test-model', 'chat')",
                params![s1.to_string(), "2026-12-03T08:00:00+00:00", "Alpha"],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, ?2, ?3, 'test-model', 'chat')",
                params![s2.to_string(), "2026-12-03T08:05:00+00:00", "Beta"],
            )
            .unwrap();

        // Insert messages for s1: user text, assistant call+thinking+thought_sig, tool result.
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, ?3)",
                params![
                    s1.to_string(),
                    r#"{"role":"User","content":[{"Text":"Investigate prc_v2_cache failure in pump.rs"}]}"#,
                    "2026-12-03T08:01:00+00:00"
                ],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 1, ?2, ?3)",
                params![
                    s1.to_string(),
                    r#"{"role":"Assistant","content":[{"ThoughtSignature":"sig-ignored"},{"ReasoningContent":"checking the pump module"},{"ToolCall":{"call_id":"tc-1","fn_name":"read_file","fn_arguments":{"path":"crates/agent/src/endless/pump.rs"}}}]}"#,
                    "2026-12-03T08:01:05+00:00"
                ],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO tool_calls(session_id, call_id, turn_id, at_seq, name, args, risk, state, is_error) VALUES (?1, 'tc-1', 'turn-1', 1, 'read_file', '{}', 'read_only', 'finished', 1)",
                params![s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 2, ?2, ?3)",
                params![
                    s1.to_string(),
                    r#"{"role":"Tool","content":[{"ToolResponse":{"call_id":"tc-1","content":"permission denied on prc_v2_cache"}}]}"#,
                    "2026-12-03T08:01:06+00:00"
                ],
            )
            .unwrap();

        // Insert one message for s2.
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, ?3)",
                params![
                    s2.to_string(),
                    r#"{"role":"User","content":[{"Text":"unique_beta_token in second session"}]}"#,
                    "2026-12-03T08:06:00+00:00"
                ],
            )
            .unwrap();

        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .expect("open log index");
        // s1 yields 4 events (user text, thinking, call, result) + s2 yields 1 event = 5 rows.
        wait_for_rows(&idx, 5).await;

        assert_eq!(idx.session_ready(s1), Ok(()));
        assert_eq!(idx.session_ready(s2), Ok(()));

        // Verify FTS word match, trigram LIKE, and tool/is_error join.
        {
            let r = idx.reader().expect("reader");
            let fts_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'permission'",
                    [],
                    |row| row.get(0),
                )
                .expect("fts query");
            assert_eq!(fts_hits, 1);

            let tri_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_tri WHERE text LIKE '%prc_v2_cache%'",
                    [],
                    |row| row.get(0),
                )
                .expect("trigram LIKE query");
            assert_eq!(tri_hits, 2);

            let (tool, is_error): (Option<String>, Option<i64>) = r
                .query_row(
                    "SELECT tool, is_error FROM events WHERE kind = 'result' AND call_id = 'tc-1'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("tool result metadata");
            assert_eq!(tool.as_deref(), Some("read_file"));
            assert_eq!(is_error, Some(1));
        }

        // Persist previous_mode and real Marker values through the public API.
        idx.set_previous_mode(s1, "endless")
            .await
            .expect("set previous_mode");
        assert_eq!(idx.previous_mode(s1).await.as_deref(), Some("endless"));

        let m1 = markers::Marker {
            from_seq: 0,
            to_seq: 2,
            from_at: Some("2026-12-03T08:01:00Z".to_owned()),
            to_at: Some("2026-12-03T08:01:06Z".to_owned()),
            turns: 1,
            tools: vec![("read_file".to_owned(), 1)],
            files: vec!["crates/agent/src/endless/pump.rs".to_owned()],
            errors: 1,
            error_tools: vec!["read_file".to_owned()],
            users: vec!["Investigate prc_v2_cache failure in pump.rs".to_owned()],
            ..Default::default()
        };
        idx.append_markers(s1, vec![m1.clone()])
            .await
            .expect("append markers");
        assert_eq!(
            idx.markers(s1).await.expect("read markers"),
            vec![m1.clone()]
        );

        // Rebuild must preserve markers + session_state and keep all indexed rows/FTS intact.
        idx.rebuild().await.expect("rebuild");
        assert_eq!(idx.status().state, LogIndexState::Ready);
        assert_eq!(idx.status().rows, 5);
        assert_eq!(idx.previous_mode(s1).await.as_deref(), Some("endless"));
        assert_eq!(
            idx.markers(s1).await.expect("markers after rebuild"),
            vec![m1.clone()]
        );

        // Coarsening via replace_markers replaces existing rows in order.
        let mut m_coarse = m1.clone();
        m_coarse.turns = 4;
        idx.replace_markers(s1, vec![m_coarse.clone()])
            .await
            .expect("replace markers");
        assert_eq!(
            idx.markers(s1).await.expect("markers after replace"),
            vec![m_coarse]
        );

        {
            let r = idx.reader().expect("reader after rebuild");
            let fts_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'unique_beta_token'",
                    [],
                    |row| row.get(0),
                )
                .expect("fts hit after rebuild");
            assert_eq!(fts_hits, 1);
        }

        // Incremental Wake: insert a ToolCall + ToolResponse WITHOUT a tool_calls row (B2 fallback).
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 3, ?2, ?3)",
                params![
                    s1.to_string(),
                    r#"{"role":"Assistant","content":[{"ToolCall":{"call_id":"tc-fallback","fn_name":"grep_code","fn_arguments":{"q":"xyz"}}}]}"#,
                    "2026-12-03T08:02:00+00:00"
                ],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 4, ?2, ?3)",
                params![
                    s1.to_string(),
                    r#"{"role":"Tool","content":[{"ToolResponse":{"call_id":"tc-fallback","content":"matched_fallback_line"}}]}"#,
                    "2026-12-03T08:02:01+00:00"
                ],
            )
            .unwrap();
        idx.sink().send(LogNotice::Wake);
        wait_for_rows(&idx, 7).await;
        {
            let r = idx.reader().expect("reader after wake");
            let (tool, is_err): (Option<String>, Option<i64>) = r
                .query_row(
                    "SELECT tool, is_error FROM events WHERE kind = 'result' AND call_id = 'tc-fallback'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("fallback tool result");
            assert_eq!(tool.as_deref(), Some("grep_code"));
            assert_eq!(is_err, None);
        }

        // Toggling trigram off drops events_tri; toggling back on rebuilds it.
        let mut no_tri = idx.config();
        no_tri.trigram = false;
        idx.set_config(no_tri);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let r = idx.reader().expect("reader");
            if !schema::has_trigram_table(&r).unwrap() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for events_tri drop"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mut with_tri = idx.config();
        with_tri.trigram = true;
        idx.set_config(with_tri);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let r = idx.reader().expect("reader");
            if schema::has_trigram_table(&r).unwrap() {
                let tri_hits: i64 = r
                    .query_row(
                        "SELECT COUNT(*) FROM events_tri WHERE text LIKE '%matched_fallback%'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                if tri_hits == 1 {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for events_tri rebuild"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // SessionsDeleted removes events, FTS entries, trigram entries, markers, and session_state.
        sconn
            .execute(
                "DELETE FROM messages WHERE session_id = ?1",
                [s2.to_string()],
            )
            .unwrap();
        sconn
            .execute("DELETE FROM sessions WHERE id = ?1", [s2.to_string()])
            .unwrap();
        idx.sink().send(LogNotice::SessionsDeleted(vec![s2]));
        wait_for_exact_rows(&idx, 6).await;
        {
            let r = idx.reader().expect("reader after delete");
            let fts_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'unique_beta_token'",
                    [],
                    |row| row.get(0),
                )
                .expect("fts after session delete");
            assert_eq!(fts_hits, 0);

            let tri_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_tri WHERE text LIKE '%unique_beta_token%'",
                    [],
                    |row| row.get(0),
                )
                .expect("trigram after session delete");
            assert_eq!(tri_hits, 0);
        }

        // Delete removes the file and puts index in Off state.
        idx.delete().await.expect("delete index");
        assert_eq!(idx.status().state, LogIndexState::Off);
        assert!(!log_path.exists());
        assert!(idx.reader().is_err());

        // Rebuild after delete recreates the file cleanly and preserves fallback tool resolution.
        idx.rebuild().await.expect("rebuild after delete");
        assert_eq!(idx.status().state, LogIndexState::Ready);
        assert!(idx.config().index);
        assert!(log_path.exists());
        {
            let r = idx.reader().expect("reader after second rebuild");
            let tool: Option<String> = r
                .query_row(
                    "SELECT tool FROM events WHERE kind = 'result' AND call_id = 'tc-fallback'",
                    [],
                    |row| row.get(0),
                )
                .expect("fallback tool after rebuild");
            assert_eq!(tool.as_deref(), Some("grep_code"));
        }
    }

    #[tokio::test]
    async fn store_hook_wakes_and_deletes_and_private_store_ignores_sink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let store = crate::store::Store::open(&sessions_path, None)
            .await
            .expect("open durable store");
        let idx = LogIndex::open(log_path, sessions_path, LogConfig::default())
            .await
            .expect("open log index");
        store.set_log_sink(idx.sink());

        // Private :memory: store must ignore set_log_sink (contract B3).
        let private_store = crate::store::Store::open_memory()
            .await
            .expect("open private store");
        private_store.set_log_sink(idx.sink());
        let priv_sid = runtime::SessionId::new();
        private_store
            .create_session(priv_sid, "test-model", None, None, None)
            .await
            .expect("create private session");
        private_store
            .append(
                priv_sid,
                &genai::chat::ChatMessage::user("top_secret_private_token"),
            )
            .await
            .expect("append private message");

        // Durable store write wakes the follower via WriteTx::log_and_commit.
        let sid = runtime::SessionId::new();
        store
            .create_session(sid, "test-model", None, None, None)
            .await
            .expect("create session");
        store
            .append(
                sid,
                &genai::chat::ChatMessage::user("durable_store_wake_token"),
            )
            .await
            .expect("append message");

        wait_for_rows(&idx, 1).await;
        {
            let r = idx.reader().expect("reader");
            let hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'durable_store_wake_token'",
                    [],
                    |row| row.get(0),
                )
                .expect("fts hit");
            assert_eq!(hits, 1);

            let priv_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'top_secret_private_token'",
                    [],
                    |row| row.get(0),
                )
                .expect("private fts hit");
            assert_eq!(priv_hits, 0);
        }

        // Deleting the session via Store sends SessionsDeleted and purges events + FTS.
        store.delete_session(sid).await.expect("delete session");
        wait_for_exact_rows(&idx, 0).await;
        {
            let r = idx.reader().expect("reader after delete");
            let hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'durable_store_wake_token'",
                    [],
                    |row| row.get(0),
                )
                .expect("fts after delete");
            assert_eq!(hits, 0);
        }
    }

    #[tokio::test]
    async fn rowid_reuse_reconciliation_indexes_reused_rowids_and_checks_session_ready() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        let s2 = runtime::SessionId::new();

        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'S1', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        for seq in 0..5_i64 {
            sconn
                .execute(
                    "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, ?2, ?3, '2026-12-03T08:01:00Z')",
                    params![
                        s1.to_string(),
                        seq,
                        format!(r#"{{"role":"User","content":[{{"Text":"old_session_msg_{seq}"}}]}}"#)
                    ],
                )
                .unwrap();
        }

        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .expect("open log index");
        wait_for_exact_rows(&idx, 5).await;

        // Delete s1 (rowids 1..=5) so SQLite reuses rowids 1..=3 for s2 (max_rowid < cursor).
        sconn
            .execute(
                "DELETE FROM messages WHERE session_id = ?1",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute("DELETE FROM sessions WHERE id = ?1", [s1.to_string()])
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T09:00:00Z', 'S2', 'test-model', 'chat')",
                [s2.to_string()],
            )
            .unwrap();
        for seq in 0..3_i64 {
            sconn
                .execute(
                    "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, ?2, ?3, '2026-12-03T09:01:00Z')",
                    params![
                        s2.to_string(),
                        seq,
                        format!(r#"{{"role":"User","content":[{{"Text":"reused_low_rowid_{seq}"}}]}}"#)
                    ],
                )
                .unwrap();
        }
        let max_rowid_now: i64 = sconn
            .query_row("SELECT MAX(rowid) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max_rowid_now, 3, "SQLite should have reused rowids 1..=3");

        // Verify session_ready compares per-session MAX(seq) rather than rowid <= cursor:
        // force state to Building momentarily before waking the follower; s2 has rowids 1..=3
        // (<= old cursor 5) yet 0 rows in log.sqlite, so session_ready(s2) MUST return Err!
        {
            let mut st = idx.inner.shared.write();
            st.status.state = LogIndexState::Building;
            st.status.percent = 50;
            st.fts_pending = false;
        }
        assert_eq!(idx.session_ready(s2), Err(50));

        // Wake the follower; rowid regression + reconciliation must purge s1 and index all 3 of s2.
        idx.sink().send(LogNotice::Wake);
        wait_for_exact_rows(&idx, 3).await;

        {
            let r = idx.reader().expect("reader");
            let old_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'old_session_msg_0'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(old_hits, 0);

            let new_hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'reused_low_rowid_2'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(new_hits, 1);
        }

        // Case 2: max_rowid equals cursor (or exceeds cursor) after deleting and reusing rowids.
        // Delete s2 (rowids 1..=3 -> cursor is 3), insert s3 with 4 rows (rowids 1..=4).
        // Fast path rowid > 3 only sees rowid 4 (seq 3); per-session reconciliation must backfill seqs 0..=2.
        let s3 = runtime::SessionId::new();
        sconn
            .execute(
                "DELETE FROM messages WHERE session_id = ?1",
                [s2.to_string()],
            )
            .unwrap();
        sconn
            .execute("DELETE FROM sessions WHERE id = ?1", [s2.to_string()])
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T10:00:00Z', 'S3', 'test-model', 'chat')",
                [s3.to_string()],
            )
            .unwrap();
        for seq in 0..4_i64 {
            sconn
                .execute(
                    "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, ?2, ?3, '2026-12-03T10:01:00Z')",
                    params![
                        s3.to_string(),
                        seq,
                        format!(r#"{{"role":"User","content":[{{"Text":"reused_exceed_rowid_{seq}"}}]}}"#)
                    ],
                )
                .unwrap();
        }
        idx.sink().send(LogNotice::Wake);
        wait_for_exact_rows(&idx, 4).await;

        {
            let r = idx.reader().expect("reader");
            for seq in 0..4_i64 {
                let hits: i64 = r
                    .query_row(
                        "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH ?1",
                        [format!("reused_exceed_rowid_{seq}")],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(hits, 1, "missing seq {seq} after rowid reuse");
            }
        }
    }

    #[tokio::test]
    async fn remote_delete_purge_and_title_sync_via_reconciliation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        let s2 = runtime::SessionId::new();

        // Start s1 with empty title (simulating brand-new session before auto-titling).
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', '', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:05:00Z', 'RemoteDeleted', 'test-model', 'chat')",
                [s2.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"keep_me_alpha"}]}"#],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:06:00Z')",
                params![s2.to_string(), r#"{"role":"User","content":[{"Text":"remote_deleted_secret"}]}"#],
            )
            .unwrap();

        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .expect("open log index");
        wait_for_exact_rows(&idx, 2).await;

        // Attach marker & previous_mode to s2 so we verify they are purged too.
        idx.set_previous_mode(s2, "epochs").await.unwrap();
        idx.append_markers(
            s2,
            vec![markers::Marker {
                from_seq: 0,
                to_seq: 0,
                from_at: None,
                to_at: None,
                turns: 1,
                tools: Vec::new(),
                files: Vec::new(),
                errors: 0,
                error_tools: Vec::new(),
                users: vec!["remote_deleted_secret".to_owned()],
                ..Default::default()
            }],
        )
        .await
        .unwrap();

        // Simulate remote ApplyTx delete (no SessionsDeleted notice, only Wake) + title update on s1.
        sconn
            .execute(
                "DELETE FROM messages WHERE session_id = ?1",
                [s2.to_string()],
            )
            .unwrap();
        sconn
            .execute("DELETE FROM sessions WHERE id = ?1", [s2.to_string()])
            .unwrap();
        sconn
            .execute(
                "UPDATE sessions SET title = 'Auto Titled Alpha' WHERE id = ?1",
                [s1.to_string()],
            )
            .unwrap();
        idx.sink().send(LogNotice::Wake);

        wait_for_exact_rows(&idx, 1).await;
        assert!(idx.previous_mode(s2).await.is_none());
        assert!(idx.markers(s2).await.unwrap().is_empty());

        let r = idx.reader().expect("reader");
        let fts_hits: i64 = r
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'remote_deleted_secret'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fts_hits, 0);
        let tri_hits: i64 = r
            .query_row(
                "SELECT COUNT(*) FROM events_tri WHERE text LIKE '%remote_deleted_secret%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tri_hits, 0);
        let synced_title: String = r
            .query_row(
                "SELECT title FROM sessions WHERE uuid = ?1",
                [s1.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(synced_title, "Auto Titled Alpha");
    }

    #[tokio::test]
    async fn reader_held_across_rebuild_blocks_swap_until_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'Hold', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"guard_swap_token"}]}"#],
            )
            .unwrap();

        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .expect("open log index");
        wait_for_exact_rows(&idx, 1).await;

        // Hold an open LogReader while rebuild runs in the background.
        let held_reader = idx.reader().expect("held reader");
        let rebuild_idx = idx.clone();
        let rebuild_task = tokio::spawn(async move { rebuild_idx.rebuild().await });

        // Give the writer thread time to build the temp DB and block on swap_gate.write().
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !rebuild_task.is_finished(),
            "rebuild must not swap/unlink log.sqlite while a LogReader is held"
        );

        // The held reader must still query cleanly without WAL/SHM corruption.
        let count_while_held: i64 = held_reader
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .expect("query through held reader during rebuild");
        assert_eq!(count_while_held, 1);

        // Dropping the reader releases the swap read guard and lets rebuild complete.
        drop(held_reader);
        tokio::time::timeout(Duration::from_secs(10), rebuild_task)
            .await
            .expect("rebuild should finish once reader drops")
            .expect("join rebuild task")
            .expect("rebuild ok");

        assert_eq!(idx.status().state, LogIndexState::Ready);
        let fresh = idx.reader().expect("fresh reader after rebuild");
        let hits: i64 = fresh
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'guard_swap_token'",
                [],
                |r| r.get(0),
            )
            .expect("fts after rebuild");
        assert_eq!(hits, 1);

        // Verify no leftover .rebuild temp files remain.
        assert!(!schema::sidecar_path(&log_path, ".rebuild").exists());
    }

    #[tokio::test]
    async fn busy_sessions_db_is_transient_and_recovers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        // Use DELETE journal mode so BEGIN EXCLUSIVE reliably triggers SQLITE_BUSY for readers.
        let sconn = Connection::open(&sessions_path).expect("open sessions");
        sconn
            .execute_batch("PRAGMA journal_mode = DELETE;")
            .unwrap();
        apply_test_sessions_migrations(&sconn);

        let s1 = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'Busy', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"before_busy_lock"}]}"#],
            )
            .unwrap();

        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .expect("open log index");
        wait_for_exact_rows(&idx, 1).await;

        // Hold an EXCLUSIVE lock on sessions.sqlite past the 2 s busy_timeout while waking follower.
        sconn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 1, ?2, '2026-12-03T08:02:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"after_busy_lock"}]}"#],
            )
            .unwrap();
        idx.sink().send(LogNotice::Wake);

        // Wait >2 s so the follower actually experiences SQLITE_BUSY.
        tokio::time::sleep(Duration::from_millis(2_400)).await;
        let st_during_busy = idx.status();
        assert_eq!(
            st_during_busy.state,
            LogIndexState::Ready,
            "SQLITE_BUSY must be transient and never flip Ready -> Error; status={st_during_busy:?}"
        );
        assert!(st_during_busy.error.is_none());
        assert_eq!(idx.session_ready(s1), Ok(()));

        // Release the lock; follower should retry promptly and index the new row.
        sconn.execute_batch("COMMIT;").unwrap();
        wait_for_exact_rows(&idx, 2).await;

        let r = idx.reader().expect("reader after busy recovery");
        let hits: i64 = r
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'after_busy_lock'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
    }

    #[tokio::test]
    async fn index_off_to_on_via_set_config_uses_same_writer_and_creates_no_file_while_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'OffOn', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"initial_while_off"}]}"#],
            )
            .unwrap();

        let off_cfg = LogConfig {
            index: false,
            ..LogConfig::default()
        };
        let idx = LogIndex::open(log_path.clone(), sessions_path.clone(), off_cfg)
            .await
            .expect("open with index=false");
        let sink = idx.sink();

        assert_eq!(idx.status().state, LogIndexState::Off);
        assert!(
            !log_path.exists(),
            "must not create log.sqlite while index=false"
        );
        assert!(idx.reader().is_err());

        // Wakes while off must keep it off and create no file.
        sink.send(LogNotice::Wake);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(idx.status().state, LogIndexState::Off);
        assert!(!log_path.exists());

        // Turn index on via set_config: same writer thread creates log.sqlite and backfills.
        idx.set_config(LogConfig {
            index: true,
            ..LogConfig::default()
        });
        wait_for_exact_rows(&idx, 1).await;
        assert!(log_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["", "-wal", "-shm"] {
                let p = if suffix.is_empty() {
                    log_path.clone()
                } else {
                    schema::sidecar_path(&log_path, suffix)
                };
                if p.exists() {
                    let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o600, "expected 0600 on {}", p.display());
                }
            }
        }

        // The original sink obtained while Off must wake the same writer thread!
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 1, ?2, '2026-12-03T08:02:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"after_turning_on"}]}"#],
            )
            .unwrap();
        sink.send(LogNotice::Wake);
        wait_for_exact_rows(&idx, 2).await;

        // Toggle Off -> On again and verify the same sink & handle keep working cleanly.
        idx.set_config(LogConfig {
            index: false,
            ..LogConfig::default()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while idx.status().state != LogIndexState::Off {
            assert!(Instant::now() < deadline, "timed out waiting for Off");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(idx.reader().is_err());

        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 2, ?2, '2026-12-03T08:03:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"after_second_on"}]}"#],
            )
            .unwrap();
        idx.set_config(LogConfig {
            index: true,
            ..LogConfig::default()
        });
        wait_for_exact_rows(&idx, 3).await;
        let r = idx.reader().expect("reader after second toggle");
        let hits: i64 = r
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'after_second_on'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
    }

    #[tokio::test]
    async fn trigram_pending_recovers_on_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let s1 = runtime::SessionId::new();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', 'Tri', 'test-model', 'chat')",
                [s1.to_string()],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO messages(session_id, seq, body, at) VALUES (?1, 0, ?2, '2026-12-03T08:01:00Z')",
                params![s1.to_string(), r#"{"role":"User","content":[{"Text":"tri_recovery_needle"}]}"#],
            )
            .unwrap();

        {
            let idx = LogIndex::open(
                log_path.clone(),
                sessions_path.clone(),
                LogConfig {
                    trigram: false,
                    ..LogConfig::default()
                },
            )
            .await
            .unwrap();
            wait_for_exact_rows(&idx, 1).await;
        }
        // Wait briefly for detached drop thread to release writer lock.
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Simulate a crashed half-created events_tri marked tri_pending = 1.
        {
            let conn = schema::open_writer(&log_path).unwrap();
            schema::create_trigram_table(&conn).unwrap();
            schema::set_meta(&conn, schema::META_TRI_PENDING, "1").unwrap();
        }

        // Reopen with trigram = true: writer must rebuild events_tri and clear tri_pending.
        let idx = LogIndex::open(
            log_path.clone(),
            sessions_path.clone(),
            LogConfig::default(),
        )
        .await
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let r = idx.reader().unwrap();
            let hits: i64 = r
                .query_row(
                    "SELECT COUNT(*) FROM events_tri WHERE text LIKE '%tri_recovery_needle%'",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            if hits == 1 {
                assert_eq!(
                    schema::get_meta(&r, schema::META_TRI_PENDING)
                        .unwrap()
                        .as_deref(),
                    Some("0")
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for events_tri recovery"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn copy_for_fork_filters_markers_by_max_seq_and_copies_previous_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_path = dir.path().join("sessions.sqlite");
        let log_path = dir.path().join("log.sqlite");

        let sconn = create_test_sessions_db(&sessions_path);
        let src = runtime::SessionId::new();
        let dst = runtime::SessionId::new();
        for (id, title) in [(src, "Src"), (dst, "Fork")] {
            sconn
                .execute(
                    "INSERT INTO sessions(id, created_at, title, model, kind) VALUES (?1, '2026-12-03T08:00:00Z', ?2, 'test-model', 'chat')",
                    params![id.to_string(), title],
                )
                .unwrap();
        }

        let idx = LogIndex::open(log_path, sessions_path, LogConfig::default())
            .await
            .expect("open log index");
        idx.set_previous_mode(src, "endless").await.unwrap();
        let m1 = markers::Marker {
            from_seq: 0,
            to_seq: 3,
            from_at: None,
            to_at: None,
            turns: 2,
            tools: vec![("read_file".into(), 1)],
            files: vec!["src/lib.rs".into()],
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["first".into()],
            ..Default::default()
        };
        let m2 = markers::Marker {
            from_seq: 4,
            to_seq: 7,
            from_at: None,
            to_at: None,
            turns: 2,
            tools: Vec::new(),
            files: Vec::new(),
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["second".into()],
            ..Default::default()
        };
        idx.append_markers(src, vec![m1.clone(), m2.clone()])
            .await
            .unwrap();

        // Cut at max_seq = 5 keeps m1 (to_seq 3 <= 5) and drops m2 (to_seq 7 > 5).
        idx.copy_for_fork(src, dst, 5).await.unwrap();
        assert_eq!(idx.markers(dst).await.unwrap(), vec![m1]);
        assert_eq!(idx.previous_mode(dst).await.as_deref(), Some("endless"));
        // Source unchanged.
        assert_eq!(idx.markers(src).await.unwrap().len(), 2);

        // Disabled index is a silent no-op.
        let off = LogIndex::disabled();
        off.copy_for_fork(src, dst, 5).await.unwrap();
    }
}
