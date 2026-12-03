//! Design 232: the log index — `log.sqlite`, a derived, local, rebuildable index of
//! sessions.sqlite `messages` (see docs/design/232-log-mode-contract.md). Lane A.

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
use writer::{MarkerRow, SharedState, Signal, WriterCmd};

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
    cfg: RwLock<LogConfig>,
    shared: Arc<RwLock<SharedState>>,
    swap_lock: Arc<RwLock<()>>,
    signal: Option<Arc<Signal>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(ref sig) = self.signal {
            sig.shutdown();
        }
        if let Some(handle) = self.thread.lock().take() {
            let _ = handle.join();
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
        let path_str = path.to_string_lossy().into_owned();
        let swap_lock = Arc::new(RwLock::new(()));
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
            } else if fts_pending || max_source_rowid > cursor {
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

        let shared = Arc::new(RwLock::new(initial_shared));
        let handle = writer::spawn_writer(
            path.clone(),
            sessions_db.clone(),
            cfg.clone(),
            Arc::clone(&signal),
            Arc::clone(&shared),
            Arc::clone(&swap_lock),
            initial_conn,
            initial_needs_rebuild,
        )?;

        Ok(Self {
            inner: Arc::new(Inner {
                path: Some(path),
                sessions_db: Some(sessions_db),
                cfg: RwLock::new(cfg),
                shared,
                swap_lock,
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
                cfg: RwLock::new(cfg),
                shared: Arc::new(RwLock::new(shared)),
                swap_lock: Arc::new(RwLock::new(())),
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

    /// `Ok(())` when every `messages` row of `session` up to the cursor is indexed;
    /// `Err(percent)` while building or off.
    pub fn session_ready(&self, session: runtime::SessionId) -> Result<(), u8> {
        let (state, percent, cursor, fts_pending) = {
            let st = self.inner.shared.read();
            (
                st.status.state,
                st.status.percent,
                st.cursor,
                st.fts_pending,
            )
        };
        match state {
            LogIndexState::Ready => Ok(()),
            LogIndexState::Off | LogIndexState::Error => Err(0),
            LogIndexState::Rebuilding => Err(percent),
            LogIndexState::Building => {
                if fts_pending {
                    return Err(percent);
                }
                // FTS is already live (incremental catch-up): check whether this session
                // has any unindexed row past `cursor`.
                let Ok(sconn) = self.sessions_reader() else {
                    return Err(percent);
                };
                let max_for_session: Option<i64> = sconn
                    .query_row(
                        "SELECT MAX(rowid) FROM messages WHERE session_id = ?1",
                        [session.to_string()],
                        |r| r.get(0),
                    )
                    .ok()
                    .flatten();
                match max_for_session {
                    None => Ok(()),
                    Some(max_id) if max_id <= cursor => Ok(()),
                    Some(_) => Err(percent),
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
    /// `busy_timeout` 2 s.
    pub fn reader(&self) -> Result<rusqlite::Connection> {
        let Some(ref path) = self.inner.path else {
            return Err(anyhow!("log index is off"));
        };
        let _guard = self.inner.swap_lock.read();
        if self.inner.shared.read().status.state == LogIndexState::Off {
            return Err(anyhow!("log index is off"));
        }
        schema::open_reader(path)
    }

    /// A fresh read-only connection to `sessions.sqlite` (for `log_read`).
    pub fn sessions_reader(&self) -> Result<rusqlite::Connection> {
        let Some(ref path) = self.inner.sessions_db else {
            return Err(anyhow!("log index is off"));
        };
        schema::open_sessions_reader(path)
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
mod tests {
    use std::time::{Duration, Instant};

    use rusqlite::{Connection, params};

    use super::*;

    fn create_test_sessions_db(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).expect("open temp sessions.sqlite");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;\n\
             CREATE TABLE sessions (\n\
                 id TEXT PRIMARY KEY,\n\
                 created_at TEXT NOT NULL,\n\
                 title TEXT NOT NULL DEFAULT '',\n\
                 kind TEXT NOT NULL DEFAULT 'chat'\n\
             );\n\
             CREATE TABLE messages (\n\
                 session_id TEXT NOT NULL,\n\
                 seq INTEGER NOT NULL,\n\
                 body TEXT NOT NULL,\n\
                 at TEXT NULL,\n\
                 PRIMARY KEY (session_id, seq)\n\
             );\n\
             CREATE TABLE tool_calls (\n\
                 session_id TEXT NOT NULL,\n\
                 call_id TEXT NOT NULL,\n\
                 name TEXT NOT NULL,\n\
                 is_error INTEGER NOT NULL DEFAULT 0,\n\
                 PRIMARY KEY (session_id, call_id)\n\
             );",
        )
        .expect("create minimal sessions schema");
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
                "INSERT INTO sessions(id, created_at, title, kind) VALUES (?1, ?2, ?3, 'chat')",
                params![s1.to_string(), "2026-12-03T08:00:00+00:00", "Alpha"],
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO sessions(id, created_at, title, kind) VALUES (?1, ?2, ?3, 'chat')",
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
                "INSERT INTO tool_calls(session_id, call_id, name, is_error) VALUES (?1, 'tc-1', 'read_file', 1)",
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

        // Rebuild after delete recreates the file cleanly.
        idx.rebuild().await.expect("rebuild after delete");
        assert_eq!(idx.status().state, LogIndexState::Ready);
        assert!(log_path.exists());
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
}
