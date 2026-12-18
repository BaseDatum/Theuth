//! Engine startup progress (design doc 222): `<data_dir>/startup.json`, written
//! atomically (temp file + rename) on every phase/step change and by a 1 s
//! heartbeat thread while the engine is starting. The desktop shell tails it.
//!
//! One process-global reporter, set by [`init`] once the engine holds its data-dir
//! lock. Before that — and in tests, CLI subcommands and attached clients — every
//! call here is a no-op. After [`ready`] or [`failed`] the file is final: later
//! calls are no-ops too.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

/// The file name under the data dir.
pub const FILE: &str = "startup.json";
/// `done` keeps the last this many finished phases.
const DONE_CAP: usize = 200;
/// `warnings` keeps at most this many keys (the oldest goes).
const WARNINGS_CAP: usize = 32;
const HEARTBEAT: Duration = Duration::from_secs(1);

static REPORTER: OnceLock<Reporter> = OnceLock::new();

/// Start reporting for this boot: overwrites `<data_dir>/startup.json` with the
/// phase `lock` (begun at `since`) and starts the heartbeat thread. A second call
/// is ignored.
pub fn init(data_dir: &Path, since: Instant) {
    if REPORTER.get().is_some() {
        return;
    }
    let reporter = Reporter::new(data_dir, since, "lock", "Acquiring the engine lock");
    if REPORTER.set(reporter).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("startup-heartbeat".into())
        .spawn(|| {
            let Some(r) = REPORTER.get() else { return };
            loop {
                std::thread::sleep(HEARTBEAT);
                if !r.heartbeat() {
                    break;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "startup heartbeat thread");
    }
}

/// Whether [`init`] ran and startup is still in progress (`running` or `serving`).
pub fn active() -> bool {
    REPORTER.get().is_some_and(Reporter::running)
}

/// 254 P2: what is starting now, for a call that arrives early (`starting: <label>`): the shown phase's label, else
/// its id. `None` once startup is over or when nothing reports.
pub fn starting_label() -> Option<String> {
    REPORTER.get().and_then(Reporter::starting_label)
}

/// 254 P2: the RPC listener is bound and accepting connections: state `serving`. Phases and the heartbeat go on until
/// [`ready`]; a reader that only knows `running` and `ready` keeps waiting, which is what it did before.
pub fn serving() {
    if let Some(r) = REPORTER.get() {
        r.serving();
    }
}

/// Finish the current phase (into `done`) and start `id`.
pub fn phase(id: &str, label: &str, step: Option<(u64, u64)>) {
    if let Some(r) = REPORTER.get() {
        r.phase(id, label, step);
    }
}

/// Set the current phase's (or active scope's) step `n` of `of`.
pub fn step(n: u64, of: u64) {
    if let Some(r) = REPORTER.get() {
        r.step(n, of);
    }
}

/// Set the base phase's step `n` of `of` without modifying any open concurrent scopes.
pub fn phase_step(n: u64, of: u64) {
    if let Some(r) = REPORTER.get() {
        r.phase_step(n, of);
    }
}

/// A nested or concurrent phase (a plugin in the boot DAG or a migration inside
/// `plugin:<name>`): its exact wall-clock duration is recorded into `done` when
/// the returned guard drops, without clobbering other concurrent scopes.
pub fn scope(id: &str, label: &str) -> Scope<'static> {
    match REPORTER.get() {
        Some(r) => r.scope(id, label),
        None => Scope::none(),
    }
}

/// UNF-25: a standing warning in `startup.json` (`warnings`, one entry per
/// `key`, the newest `message` with its `at_ms` and a `count`), written now and
/// kept for the rest of this boot — also after [`ready`] or [`failed`], so the
/// desktop and a person reading the file see why a later start may be slow (a
/// runaway WAL). Logging is the caller's job.
pub fn warning(key: &str, message: &str) {
    if let Some(r) = REPORTER.get() {
        r.warning(key, message);
    }
}

/// The RPC listener is bound: state `ready`; the heartbeat stops.
pub fn ready() {
    if let Some(r) = REPORTER.get() {
        r.ready();
    }
}

/// Startup returned `error` before ready: state `failed`; the heartbeat stops.
pub fn failed(error: &str) {
    if let Some(r) = REPORTER.get() {
        r.failed(error);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Running,
    /// 254 P2: accepting connections; plugins still starting.
    Serving,
    Ready,
    Failed,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Serving => "serving",
            State::Ready => "ready",
            State::Failed => "failed",
        }
    }

    /// Still starting: phases, steps and the heartbeat are written.
    fn starting(self) -> bool {
        matches!(self, State::Running | State::Serving)
    }
}

#[derive(Clone, Debug)]
struct Active {
    id: String,
    label: String,
    step: Option<(u64, u64)>,
    since: Instant,
    /// `phase_ms`: epoch ms of `since`, fixed when the phase starts.
    since_ms: u64,
}

impl Active {
    fn now(id: &str, label: &str, step: Option<(u64, u64)>) -> Self {
        Active {
            id: id.to_owned(),
            label: label.to_owned(),
            step,
            since: Instant::now(),
            since_ms: now_ms(),
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveScope {
    token: u64,
    active: Active,
}

struct Done {
    phase: String,
    label: String,
    ms: u64,
}

struct Warning {
    key: String,
    message: String,
    at_ms: u64,
    count: u64,
}

struct Inner {
    path: PathBuf,
    tmp: PathBuf,
    pid: u32,
    started_ms: u64,
    seq: u64,
    next_scope: u64,
    state: State,
    active: Active,
    scopes: Vec<ActiveScope>,
    done: VecDeque<Done>,
    error: Option<String>,
    warnings: Vec<Warning>,
}

/// The reporter behind the free functions; one per boot.
pub struct Reporter {
    inner: Mutex<Inner>,
}

/// Guard of [`scope`]: on drop, this scope's exact duration moves to `done` and
/// any remaining active scope (or the interrupted base phase) continues — unless
/// a phase transition or terminal state already retired it.
#[must_use = "the nested phase ends when the guard drops"]
pub struct Scope<'a> {
    reporter: Option<&'a Reporter>,
    token: u64,
}

impl Scope<'_> {
    fn none() -> Self {
        Scope {
            reporter: None,
            token: 0,
        }
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        if let Some(r) = self.reporter.take() {
            r.end_scope(self.token);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Reporter {
    fn new(data_dir: &Path, since: Instant, id: &str, label: &str) -> Self {
        let started_ms = now_ms().saturating_sub(since.elapsed().as_millis() as u64);
        let pid = std::process::id();
        let inner = Inner {
            path: data_dir.join(FILE),
            tmp: data_dir.join(format!(".{FILE}.{pid}.tmp")),
            pid,
            started_ms,
            seq: 0,
            next_scope: 1,
            state: State::Running,
            active: Active {
                id: id.to_owned(),
                label: label.to_owned(),
                step: None,
                since,
                since_ms: started_ms,
            },
            scopes: Vec::new(),
            done: VecDeque::new(),
            error: None,
            warnings: Vec::new(),
        };
        inner.write();
        Reporter {
            inner: Mutex::new(inner),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn running(&self) -> bool {
        self.lock().state.starting()
    }

    fn phase(&self, id: &str, label: &str, step: Option<(u64, u64)>) {
        let mut g = self.lock();
        if !g.state.starting() {
            return;
        }
        g.finish_scopes();
        g.finish_active();
        g.active = Active::now(id, label, step);
        g.seq += 1;
        g.write();
    }

    fn step(&self, n: u64, of: u64) {
        let mut g = self.lock();
        if !g.state.starting() {
            return;
        }
        let target = match g.scopes.last_mut() {
            Some(scope) => &mut scope.active,
            None => &mut g.active,
        };
        if target.step == Some((n, of)) {
            return;
        }
        target.step = Some((n, of));
        g.seq += 1;
        g.write();
    }

    fn phase_step(&self, n: u64, of: u64) {
        let mut g = self.lock();
        if !g.state.starting() || g.active.step == Some((n, of)) {
            return;
        }
        g.active.step = Some((n, of));
        g.seq += 1;
        g.write();
    }

    fn scope(&self, id: &str, label: &str) -> Scope<'_> {
        let mut g = self.lock();
        if !g.state.starting() {
            return Scope::none();
        }
        let token = g.next_scope;
        g.next_scope += 1;
        g.scopes.push(ActiveScope {
            token,
            active: Active::now(id, label, None),
        });
        g.seq += 1;
        g.write();
        drop(g);
        Scope {
            reporter: Some(self),
            token,
        }
    }

    fn end_scope(&self, token: u64) {
        let mut g = self.lock();
        if !g.state.starting() {
            return;
        }
        let Some(pos) = g.scopes.iter().position(|s| s.token == token) else {
            return;
        };
        let finished = g.scopes.remove(pos);
        g.record_done(&finished.active);
        g.seq += 1;
        g.write();
    }

    /// Rewrite with a fresh `hb_ms`; `false` once startup is over.
    fn heartbeat(&self) -> bool {
        let g = self.lock();
        if !g.state.starting() {
            return false;
        }
        g.write();
        true
    }

    fn starting_label(&self) -> Option<String> {
        let g = self.lock();
        if !g.state.starting() {
            return None;
        }
        let shown = g.scopes.last().map_or(&g.active, |s| &s.active);
        Some(if shown.label.trim().is_empty() {
            shown.id.clone()
        } else {
            shown.label.clone()
        })
    }

    fn serving(&self) {
        let mut g = self.lock();
        if g.state != State::Running {
            return;
        }
        g.state = State::Serving;
        g.seq += 1;
        g.write();
    }

    fn ready(&self) {
        let mut g = self.lock();
        if !g.state.starting() {
            return;
        }
        g.finish_scopes();
        g.finish_active();
        g.active = Active::now("ready", "Ready", None);
        g.state = State::Ready;
        g.seq += 1;
        g.write();
    }

    fn failed(&self, error: &str) {
        let mut g = self.lock();
        if !g.state.starting() {
            return;
        }
        g.state = State::Failed;
        g.error = Some(error.to_owned());
        g.write();
    }

    /// Any state: warnings outlive startup. `seq` does not move (it tracks progress).
    fn warning(&self, key: &str, message: &str) {
        let mut g = self.lock();
        let at_ms = now_ms();
        if let Some(w) = g.warnings.iter_mut().find(|w| w.key == key) {
            w.message = message.to_owned();
            w.at_ms = at_ms;
            w.count += 1;
        } else {
            if g.warnings.len() == WARNINGS_CAP {
                g.warnings.remove(0);
            }
            g.warnings.push(Warning {
                key: key.to_owned(),
                message: message.to_owned(),
                at_ms,
                count: 1,
            });
        }
        g.write();
    }
}

impl Inner {
    fn record_done(&mut self, active: &Active) {
        if self.done.len() == DONE_CAP {
            self.done.pop_front();
        }
        self.done.push_back(Done {
            phase: active.id.clone(),
            label: active.label.clone(),
            ms: active.since.elapsed().as_millis() as u64,
        });
    }

    fn finish_scopes(&mut self) {
        let open = std::mem::take(&mut self.scopes);
        for scope in open {
            self.record_done(&scope.active);
        }
    }

    fn finish_active(&mut self) {
        let active = self.active.clone();
        self.record_done(&active);
    }

    fn json(&self) -> serde_json::Value {
        let shown = self.scopes.last().map_or(&self.active, |s| &s.active);
        let step = shown.step.or(self.active.step);
        json!({
            "v": 1,
            "pid": self.pid,
            "started_ms": self.started_ms,
            "seq": self.seq,
            "hb_ms": now_ms(),
            "state": self.state.as_str(),
            "phase": shown.id,
            "phase_ms": shown.since_ms,
            "label": shown.label,
            "step": step.map(|(n, of)| json!({"n": n, "of": of})),
            "done": self.done.iter().map(|d| json!({"phase": d.phase, "label": d.label, "ms": d.ms})).collect::<Vec<_>>(),
            "error": self.error,
            "warnings": self.warnings.iter().map(|w| json!({"key": w.key, "message": w.message, "at_ms": w.at_ms, "count": w.count})).collect::<Vec<_>>(),
        })
    }

    /// Temp file + rename in the same dir; a failure is logged, never fatal.
    fn write(&self) {
        let body = self.json().to_string();
        let res =
            std::fs::write(&self.tmp, body).and_then(|()| std::fs::rename(&self.tmp, &self.path));
        if let Err(e) = res {
            tracing::debug!(path = %self.path.display(), error = %e, "write startup.json");
        }
    }
}

/// `sqlx` migrations that report `migrate:<db>` with one step per pending migration.
#[cfg(feature = "sqlx")]
pub mod migrate {
    use std::collections::HashSet;

    use sqlx::migrate::{Migrate, MigrateError, Migrator};
    use sqlx::{SqliteConnection, SqlitePool};

    /// `db` names the store (`agent`, `mesh`, …): phase `migrate:<db>`.
    fn scope(db: &str) -> super::Scope<'static> {
        super::scope(
            &format!("migrate:{db}"),
            &format!("Migrating the {db} database"),
        )
    }

    /// Exactly `migrator.run(pool)`, reported as phase `migrate:<db>` with step
    /// n/of over the pending migrations. Applies them one `run_to` at a time, then
    /// a final `run` — the same checks in the same order, so the same errors.
    pub async fn run(db: &str, migrator: &Migrator, pool: &SqlitePool) -> Result<(), MigrateError> {
        if !super::active() {
            return migrator.run(pool).await;
        }
        // The probe's connection goes back before `run_to` (a 1-connection pool).
        let pending = match pool.acquire().await {
            Ok(mut conn) => pending(migrator, &mut conn).await,
            Err(_) => Vec::new(),
        };
        if pending.is_empty() {
            return migrator.run(pool).await;
        }
        let _scope = scope(db);
        let of = pending.len() as u64;
        for (i, version) in pending.into_iter().enumerate() {
            super::step(i as u64 + 1, of);
            migrator.run_to(version, pool).await?;
        }
        migrator.run(pool).await
    }

    /// [`run`] on one connection: exactly `migrator.run_direct(None, conn, false)`.
    pub async fn run_direct(
        db: &str,
        migrator: &Migrator,
        conn: &mut SqliteConnection,
    ) -> Result<(), MigrateError> {
        if !super::active() {
            return migrator.run_direct(None, conn, false).await;
        }
        let pending = pending(migrator, conn).await;
        if pending.is_empty() {
            return migrator.run_direct(None, conn, false).await;
        }
        let _scope = scope(db);
        let of = pending.len() as u64;
        for (i, version) in pending.into_iter().enumerate() {
            super::step(i as u64 + 1, of);
            migrator.run_direct(Some(version), conn, false).await?;
        }
        migrator.run_direct(None, conn, false).await
    }

    /// Versions `run` would apply, in order; empty when the probe fails (the
    /// caller then runs unreported and gets `run`'s own error).
    async fn pending(migrator: &Migrator, conn: &mut SqliteConnection) -> Vec<i64> {
        let table = &*migrator.table_name;
        if conn.ensure_migrations_table(table).await.is_err() {
            return Vec::new();
        }
        if !matches!(conn.dirty_version(table).await, Ok(None)) {
            return Vec::new();
        }
        let Ok(applied) = conn.list_applied_migrations(table).await else {
            return Vec::new();
        };
        let applied: HashSet<i64> = applied.into_iter().map(|m| m.version).collect();
        migrator
            .iter()
            .filter(|m| !m.migration_type.is_down_migration() && !applied.contains(&m.version))
            .map(|m| m.version)
            .collect()
    }
}

/// Ensure the SQLite database at `path` has `PRAGMA auto_vacuum = 2` (`INCREMENTAL`).
///
/// SQLite only applies `PRAGMA auto_vacuum = INCREMENTAL` when a database is
/// first created (before any page is written) or after a full `VACUUM`. On
/// existing databases whose header is `0` (`NONE`), periodic
/// `PRAGMA incremental_vacuum(N)` calls are silent no-ops and freed pages are
/// never returned to the OS.
///
/// Call once at store open, after migrations and before any other connection,
/// background task, trigger, or `sqlite3session` capture holds the file:
/// - Returns `Ok(false)` without touching the database for `:memory:` / private
///   / missing-file stores.
/// - Returns `Ok(false)` immediately when `PRAGMA auto_vacuum` is already `2`.
/// - When free disk space on `path`'s volume is below `2 * size_before + 10%`
///   or free disk space on `std::env::temp_dir()`'s volume is below
///   `size_before + 10%` (or either cannot be queried), logs a `WARN` once per
///   path per process and returns `Ok(false)` so the next startup retries.
/// - Otherwise temporarily switches the acquired connection to
///   `PRAGMA temp_store = FILE` (restoring the previous setting afterwards,
///   including on error) so `VACUUM` writes its temporary copy to disk rather
///   than RAM, runs `PRAGMA auto_vacuum = INCREMENTAL`, `VACUUM`, and
///   `PRAGMA wal_checkpoint(TRUNCATE)` on a single acquired connection with no
///   open transaction, logs before/after sizes and elapsed time at `INFO`, and
///   returns `Ok(true)`.
#[cfg(feature = "sqlx")]
pub async fn ensure_incremental_auto_vacuum(
    pool: &sqlx::SqlitePool,
    path: &Path,
    label: &str,
) -> anyhow::Result<bool> {
    ensure_incremental_auto_vacuum_with_probe(pool, path, label, free_disk_for_file).await
}

#[cfg(feature = "sqlx")]
fn free_disk_for_file(path: &Path) -> Option<u64> {
    crate::power::free_disk_bytes(path).or_else(|| {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        crate::power::free_disk_bytes(dir)
    })
}

#[cfg(feature = "sqlx")]
fn is_in_memory_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.is_empty() || s == ":memory:" || s.starts_with("file::memory:") || s.contains("mode=memory")
}

#[cfg(feature = "sqlx")]
fn wal_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

#[cfg(feature = "sqlx")]
async fn ensure_incremental_auto_vacuum_with_probe<F>(
    pool: &sqlx::SqlitePool,
    path: &Path,
    label: &str,
    free_disk: F,
) -> anyhow::Result<bool>
where
    F: Fn(&Path) -> Option<u64>,
{
    use anyhow::Context as _;
    use std::collections::HashSet;

    if is_in_memory_path(path) {
        return Ok(false);
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if !meta.is_file() {
        return Ok(false);
    }

    let mut conn = pool
        .acquire()
        .await
        .with_context(|| format!("{label}: acquire connection for auto_vacuum check"))?;

    // Guard against in-memory/temporary databases even if a caller passed a path.
    let db_list: Vec<(i64, String, String)> = sqlx::query_as("PRAGMA database_list")
        .persistent(false)
        .fetch_all(&mut *conn)
        .await
        .with_context(|| format!("{label}: read PRAGMA database_list"))?;
    let main_has_file = db_list
        .iter()
        .any(|(_, name, file)| name == "main" && !file.is_empty());
    if !main_has_file {
        return Ok(false);
    }

    // Force SQLite to reload page 1 (`lockBtree`) on this connection before
    // querying `PRAGMA auto_vacuum`: SQLite otherwise returns a stale cached
    // `BtShared::autoVacuum` if another connection already ran `VACUUM`.
    let _: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("{label}: refresh header via PRAGMA schema_version"))?;

    let mode: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("{label}: read PRAGMA auto_vacuum"))?;
    if mode == 2 {
        return Ok(false);
    }

    let wal_path = wal_path_for(path);
    let db_bytes = meta.len();
    let wal_bytes = std::fs::metadata(&wal_path).map_or(0, |m| m.len());
    let size_before = db_bytes.saturating_add(wal_bytes);
    // VACUUM in WAL mode needs room for both the temporary copy and WAL growth.
    let two_x = size_before.saturating_mul(2);
    let required_bytes = two_x.saturating_add(two_x.div_ceil(10));
    let temp_dir = std::env::temp_dir();
    let temp_required_bytes = size_before.saturating_add(size_before.div_ceil(10));

    let db_free = free_disk(path);
    let temp_free = free_disk(&temp_dir);
    let db_ok = matches!(db_free, Some(free) if free >= required_bytes);
    let temp_ok = matches!(temp_free, Some(free) if free >= temp_required_bytes);
    if !db_ok || !temp_ok {
        let should_warn = {
            static WARNED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
            let set = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
            set.lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(path.to_path_buf())
        };
        if should_warn {
            let free_str = db_free.map_or_else(|| "unknown".to_owned(), crate::fmt::bytes);
            let temp_free_str = temp_free.map_or_else(|| "unknown".to_owned(), crate::fmt::bytes);
            tracing::warn!(
                label,
                path = %path.display(),
                temp_dir = %temp_dir.display(),
                db_size = %crate::fmt::bytes(size_before),
                required = %crate::fmt::bytes(required_bytes),
                free = %free_str,
                temp_required = %crate::fmt::bytes(temp_required_bytes),
                temp_free = %temp_free_str,
                "skipping SQLite auto_vacuum migration: insufficient free disk space (will retry next start)"
            );
        }
        return Ok(false);
    }

    let _scope = scope(
        &format!("vacuum:{label}"),
        &format!("Compacting the {label} database"),
    );
    let started = Instant::now();
    tracing::info!(
        label,
        path = %path.display(),
        prev_mode = mode,
        size_before = %crate::fmt::bytes(size_before),
        "migrating SQLite database to auto_vacuum=INCREMENTAL via VACUUM"
    );

    // Stores typically configure `PRAGMA temp_store = MEMORY`; switch this
    // connection to `FILE` for `VACUUM` so the full temp copy does not land in
    // RAM (OOM risk on multi-GB databases), and always restore afterwards.
    let prev_temp_store: i64 = sqlx::query_scalar("PRAGMA temp_store")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("{label}: read PRAGMA temp_store"))?;
    sqlx::query("PRAGMA temp_store = FILE")
        .persistent(false)
        .execute(&mut *conn)
        .await
        .with_context(|| format!("{label}: set PRAGMA temp_store = FILE"))?;

    let vacuum_res: anyhow::Result<()> = async {
        sqlx::query("PRAGMA auto_vacuum = INCREMENTAL")
            .persistent(false)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("{label}: set PRAGMA auto_vacuum = INCREMENTAL"))?;
        sqlx::query("VACUUM")
            .persistent(false)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("{label}: VACUUM"))?;
        if let Err(e) = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .persistent(false)
            .execute(&mut *conn)
            .await
        {
            tracing::debug!(
                label,
                error = %e,
                "post-VACUUM wal_checkpoint(TRUNCATE) failed"
            );
        }
        Ok(())
    }
    .await;

    let restore_pragma = match prev_temp_store {
        1 => "PRAGMA temp_store = FILE",
        2 => "PRAGMA temp_store = MEMORY",
        _ => "PRAGMA temp_store = DEFAULT",
    };
    if let Err(e) = sqlx::query(restore_pragma)
        .persistent(false)
        .execute(&mut *conn)
        .await
    {
        tracing::warn!(
            label,
            prev_temp_store,
            error = %e,
            "failed to restore PRAGMA temp_store after VACUUM"
        );
    }
    vacuum_res?;

    let db_after = std::fs::metadata(path).map_or(0, |m| m.len());
    let wal_after = std::fs::metadata(&wal_path).map_or(0, |m| m.len());
    let size_after = db_after.saturating_add(wal_after);
    let elapsed = started.elapsed();
    tracing::info!(
        label,
        path = %path.display(),
        size_before = %crate::fmt::bytes(size_before),
        size_after = %crate::fmt::bytes(size_after),
        reclaimed = %crate::fmt::bytes(size_before.saturating_sub(size_after)),
        elapsed_ms = elapsed.as_millis() as u64,
        "SQLite auto_vacuum=INCREMENTAL migration complete"
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn dir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "platform-startup-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn read(d: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(d.join(FILE)).unwrap()).unwrap()
    }

    #[test]
    fn writes_atomically_without_leftovers() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        let v = read(&d);
        assert_eq!(v["v"], 1);
        assert_eq!(v["pid"], std::process::id());
        assert_eq!(v["state"], "running");
        assert_eq!(v["phase"], "lock");
        assert_eq!(
            v["phase_ms"], v["started_ms"],
            "the first phase starts the boot"
        );
        assert!(v["step"].is_null());
        assert!(v["error"].is_null());
        std::thread::sleep(Duration::from_millis(5));
        r.phase("config", "Reading config", Some((1, 2)));
        let phase_ms = read(&d)["phase_ms"].as_u64().unwrap();
        assert!(phase_ms > v["phase_ms"].as_u64().unwrap());
        r.step(2, 2);
        assert!(r.heartbeat());
        assert_eq!(
            read(&d)["phase_ms"],
            phase_ms,
            "steps and heartbeats keep phase_ms"
        );
        let names: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![FILE.to_owned()]);
        let v = read(&d);
        assert_eq!(v["step"], json!({"n": 2, "of": 2}));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn warnings_dedup_by_key_and_outlive_ready() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        assert_eq!(read(&d)["warnings"], json!([]));
        r.warning("wal:sessions.sqlite:oversize", "first");
        r.ready();
        r.warning("wal:sessions.sqlite:oversize", "second");
        r.warning("wal:log.sqlite:busy", "other");
        let v = read(&d);
        assert_eq!(v["state"], "ready");
        let w = v["warnings"].as_array().unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["key"], "wal:sessions.sqlite:oversize");
        assert_eq!(w[0]["message"], "second");
        assert_eq!(w[0]["count"], 2);
        assert_eq!(w[1]["key"], "wal:log.sqlite:busy");
        let seq = v["seq"].clone();
        r.warning("wal:log.sqlite:busy", "again");
        assert_eq!(read(&d)["seq"], seq, "warnings do not move seq");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn seq_moves_only_on_phase_or_step() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        assert_eq!(read(&d)["seq"], 0);
        let hb = read(&d)["hb_ms"].as_u64().unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(r.heartbeat());
        let v = read(&d);
        assert_eq!(v["seq"], 0);
        assert!(v["hb_ms"].as_u64().unwrap() > hb);
        r.phase("plugin:agent", "Starting agent", Some((1, 3)));
        assert_eq!(read(&d)["seq"], 1);
        r.step(2, 3);
        assert_eq!(read(&d)["seq"], 2);
        r.step(2, 3);
        assert_eq!(read(&d)["seq"], 2, "an unchanged step is no progress");
        r.failed("boom");
        let v = read(&d);
        assert_eq!(v["seq"], 2);
        assert_eq!(v["state"], "failed");
        assert_eq!(v["error"], "boom");
        assert!(!r.heartbeat(), "the heartbeat stops at failed");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn done_records_durations_and_ready_is_final() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        std::thread::sleep(Duration::from_millis(30));
        r.phase("config", "Reading config", None);
        r.ready();
        let v = read(&d);
        assert_eq!(v["state"], "ready");
        assert_eq!(v["phase"], "ready");
        let done = v["done"].as_array().unwrap();
        assert_eq!(done[0]["phase"], "lock");
        assert_eq!(done[0]["label"], "Lock");
        assert!(done[0]["ms"].as_u64().unwrap() >= 30);
        assert_eq!(done[1]["phase"], "config");
        r.phase("plugin:late", "Late", None);
        r.failed("late");
        let after = read(&d);
        assert_eq!(after["seq"], v["seq"]);
        assert_eq!(after["state"], "ready");
        assert!(!r.heartbeat());
        let _ = std::fs::remove_dir_all(d);
    }

    /// 254 P2: `serving` sits between `running` and `ready`: phases, steps and the heartbeat go on; `ready` ends it.
    #[test]
    fn serving_keeps_reporting_until_ready() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        r.phase("plugins", "Starting plugins", None);
        let _agent = r.scope("plugin:agent", "Starting agent");
        r.serving();
        let v = read(&d);
        assert_eq!(v["state"], "serving");
        assert_eq!(r.starting_label().as_deref(), Some("Starting agent"));
        assert!(r.heartbeat(), "the heartbeat goes on while serving");
        r.phase("plugins-late", "Late", None);
        assert_eq!(
            read(&d)["phase"],
            "plugins-late",
            "phases still move while serving"
        );
        r.serving();
        assert_eq!(read(&d)["seq"], read(&d)["seq"], "serving twice is a no-op");
        r.ready();
        let v = read(&d);
        assert_eq!(v["state"], "ready");
        assert!(r.starting_label().is_none());
        assert!(!r.heartbeat());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn done_is_capped() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        for i in 0..DONE_CAP + 10 {
            r.phase(&format!("p{i}"), "x", None);
        }
        let v = read(&d);
        let done = v["done"].as_array().unwrap();
        assert_eq!(done.len(), DONE_CAP);
        assert_eq!(done.last().unwrap()["phase"], format!("p{}", DONE_CAP + 8));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn scope_resumes_the_interrupted_phase() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        r.phase("plugin:agent", "Starting agent", Some((4, 9)));
        let parent_ms = read(&d)["phase_ms"].clone();
        {
            let _s = r.scope("migrate:agent", "Migrating agent.db");
            r.step(1, 2);
            let v = read(&d);
            assert_eq!(v["phase"], "migrate:agent");
            assert_eq!(v["step"], json!({"n": 1, "of": 2}));
        }
        let v = read(&d);
        assert_eq!(v["phase"], "plugin:agent");
        assert_eq!(v["step"], json!({"n": 4, "of": 9}));
        assert_eq!(
            v["phase_ms"], parent_ms,
            "the resumed phase keeps its start"
        );
        let done: Vec<_> = v["done"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["phase"].clone())
            .collect();
        assert_eq!(done, vec![json!("lock"), json!("migrate:agent")]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn concurrent_scopes_record_accurate_durations_without_clobbering() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        r.phase("plugins", "Starting plugins", Some((0, 3)));
        let base_ms = read(&d)["phase_ms"].clone();

        let s_a = r.scope("plugin:a", "Starting a");
        let s_b = r.scope("plugin:b", "Starting b");
        let s_c = r.scope("plugin:c", "Starting c");

        // Drop out of LIFO order: b (~20 ms), then a (~45 ms), then c (~70 ms).
        std::thread::sleep(Duration::from_millis(20));
        drop(s_b);
        r.phase_step(1, 3);
        let mid = read(&d);
        assert_eq!(mid["step"], json!({"n": 1, "of": 3}));
        assert!(
            mid["phase"] == "plugin:c" || mid["phase"] == "plugin:a",
            "active phase must show a still-running scope: {}",
            mid["phase"]
        );

        std::thread::sleep(Duration::from_millis(25));
        drop(s_a);
        r.phase_step(2, 3);

        std::thread::sleep(Duration::from_millis(25));
        drop(s_c);
        r.phase_step(3, 3);

        let v = read(&d);
        assert_eq!(v["phase"], "plugins");
        assert_eq!(v["phase_ms"], base_ms);
        assert_eq!(v["step"], json!({"n": 3, "of": 3}));

        let done = v["done"].as_array().unwrap();
        let phases: Vec<&str> = done
            .iter()
            .map(|entry| entry["phase"].as_str().unwrap())
            .collect();
        assert_eq!(phases, vec!["lock", "plugin:b", "plugin:a", "plugin:c"]);
        assert!(done[1]["ms"].as_u64().unwrap() >= 15);
        assert!(done[2]["ms"].as_u64().unwrap() >= 40);
        assert!(done[3]["ms"].as_u64().unwrap() >= 65);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn nested_migration_scope_during_concurrent_scopes_keeps_phase_step() {
        let d = dir();
        let r = Reporter::new(&d, Instant::now(), "lock", "Lock");
        r.phase("plugins", "Starting plugins", Some((5, 10)));

        let _p1 = r.scope("plugin:tasks", "Starting tasks");
        let _p2 = r.scope("plugin:roster", "Starting roster");
        assert_eq!(read(&d)["step"], json!({"n": 5, "of": 10}));

        {
            let _mig = r.scope("migrate:tasks", "Migrating the tasks database");
            r.step(1, 2);
            let v = read(&d);
            assert_eq!(v["phase"], "migrate:tasks");
            assert_eq!(v["step"], json!({"n": 1, "of": 2}));
        }

        let after_mig = read(&d);
        assert_eq!(after_mig["phase"], "plugin:roster");
        assert_eq!(after_mig["step"], json!({"n": 5, "of": 10}));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn free_functions_are_noops_uninitialised() {
        // Tests never call `init`: the global stays unset.
        phase("config", "Reading config", None);
        step(1, 2);
        phase_step(1, 2);
        drop(scope("migrate:x", "Migrating x.db"));
        ready();
        failed("x");
        assert!(!active());
        assert!(REPORTER.get().is_none());
    }

    #[cfg(feature = "sqlx")]
    #[tokio::test]
    async fn ensure_incremental_auto_vacuum_migrates_and_reclaims_space() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        let d = dir();
        let db = d.join("store.sqlite");
        // Create an existing database without auto_vacuum (simulating pre-migration
        // files on disk), populate it, delete most rows, and close it.
        {
            let legacy_opts = SqliteConnectOptions::new()
                .filename(&db)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal);
            let legacy_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(legacy_opts)
                .await
                .unwrap();
            sqlx::query("CREATE TABLE blob_rows (id INTEGER PRIMARY KEY, body BLOB NOT NULL)")
                .execute(&legacy_pool)
                .await
                .unwrap();
            let payload = vec![0xABu8; 4096];
            let mut tx = legacy_pool.begin().await.unwrap();
            for i in 0..400_i64 {
                sqlx::query("INSERT INTO blob_rows (id, body) VALUES (?, ?)")
                    .bind(i)
                    .bind(&payload)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            sqlx::query("DELETE FROM blob_rows WHERE id >= 20")
                .execute(&legacy_pool)
                .await
                .unwrap();
            sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&legacy_pool)
                .await
                .unwrap();
            legacy_pool.close().await;
        }

        // Reopen with `.pragma("auto_vacuum", "INCREMENTAL")` and `temp_store=MEMORY`
        // like production stores: on an existing file the header stays 0 until a full VACUUM runs.
        let opts = SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .pragma("auto_vacuum", "INCREMENTAL")
            .pragma("temp_store", "MEMORY");
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .unwrap();
        let payload = vec![0xABu8; 4096];

        // Use `.persistent(false)` on PRAGMA queries in the test because SQLite
        // bakes `PRAGMA auto_vacuum` into the prepared VDBE bytecode at prepare time.
        let mode_before: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode_before, 0, "existing WAL db starts with auto_vacuum=0");
        let pages_before: i64 = sqlx::query_scalar("PRAGMA page_count")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        let free_before: i64 = sqlx::query_scalar("PRAGMA freelist_count")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            free_before > 100,
            "expected substantial free pages before VACUUM"
        );
        let bytes_before = std::fs::metadata(&db).unwrap().len();

        let migrated = ensure_incremental_auto_vacuum(&pool, &db, "test")
            .await
            .unwrap();
        assert!(migrated, "first call must VACUUM and return true");

        // Refresh page 1 on an acquired connection before checking `PRAGMA auto_vacuum`
        // (another pooled connection opened pre-VACUUM would otherwise report a stale 0).
        let mut check_conn = pool.acquire().await.unwrap();
        let _: i64 = sqlx::query_scalar("PRAGMA schema_version")
            .persistent(false)
            .fetch_one(&mut *check_conn)
            .await
            .unwrap();
        let mode_after: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
            .persistent(false)
            .fetch_one(&mut *check_conn)
            .await
            .unwrap();
        let pages_after: i64 = sqlx::query_scalar("PRAGMA page_count")
            .persistent(false)
            .fetch_one(&mut *check_conn)
            .await
            .unwrap();
        let free_after: i64 = sqlx::query_scalar("PRAGMA freelist_count")
            .persistent(false)
            .fetch_one(&mut *check_conn)
            .await
            .unwrap();
        let temp_store_after: i64 = sqlx::query_scalar("PRAGMA temp_store")
            .persistent(false)
            .fetch_one(&mut *check_conn)
            .await
            .unwrap();
        drop(check_conn);
        let bytes_after = std::fs::metadata(&db).unwrap().len();
        assert_eq!(mode_after, 2, "auto_vacuum must be INCREMENTAL (2)");
        assert_eq!(
            temp_store_after, 2,
            "PRAGMA temp_store must be restored to MEMORY (2) after VACUUM"
        );
        assert!(
            pages_after < pages_before / 2,
            "page_count must shrink substantially: {pages_before} -> {pages_after}"
        );
        assert_eq!(free_after, 0);
        assert!(
            bytes_after < bytes_before / 2,
            "file size on disk must shrink: {bytes_before} -> {bytes_after}"
        );

        // Repeated calls across the multi-connection pool must all be no-ops returning false.
        for _ in 0..4 {
            let again = ensure_incremental_auto_vacuum(&pool, &db, "test")
                .await
                .unwrap();
            assert!(!again, "subsequent call must be a no-op returning false");
        }

        // Subsequent deletes + incremental_vacuum(500) now actually free pages.
        let mut tx = pool.begin().await.unwrap();
        for i in 1000..1200_i64 {
            sqlx::query("INSERT INTO blob_rows (id, body) VALUES (?, ?)")
                .bind(i)
                .bind(&payload)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let pages_grown: i64 = sqlx::query_scalar("PRAGMA page_count")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM blob_rows WHERE id >= 1000")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA incremental_vacuum(500)")
            .persistent(false)
            .execute(&pool)
            .await
            .unwrap();
        let pages_reclaimed: i64 = sqlx::query_scalar("PRAGMA page_count")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            pages_reclaimed < pages_grown,
            "incremental_vacuum must now shrink page_count: {pages_grown} -> {pages_reclaimed}"
        );

        pool.close().await;

        // Verify persisted header on a brand-new connection.
        let verify_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&db))
            .await
            .unwrap();
        let persisted_mode: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
            .persistent(false)
            .fetch_one(&verify_pool)
            .await
            .unwrap();
        assert_eq!(persisted_mode, 2, "auto_vacuum=2 must persist on disk");
        verify_pool.close().await;

        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(feature = "sqlx")]
    #[tokio::test]
    async fn ensure_incremental_auto_vacuum_skips_when_disk_short() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        let d = dir();
        let db = d.join("lowdisk.sqlite");
        let opts = SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE items (id INTEGER PRIMARY KEY, body BLOB NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO items (id, body) VALUES (1, ?)")
            .bind(vec![1u8; 32 * 1024])
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&pool)
            .await
            .unwrap();

        let size_before = std::fs::metadata(&db).unwrap().len()
            + std::fs::metadata(wal_path_for(&db)).map_or(0, |m| m.len());
        assert!(size_before > 32 * 1024);

        let ran_low =
            ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |_| Some(64))
                .await
                .unwrap();
        assert!(!ran_low, "must skip when free disk < 2*size_before + 10%");
        let ran_1_5x = ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |_| {
            Some(size_before + size_before / 2)
        })
        .await
        .unwrap();
        assert!(
            !ran_1_5x,
            "must skip at 1.5x size_before (WAL VACUUM requires >= 2*size_before + 10%)"
        );
        let ran_2x = ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |_| {
            Some(size_before * 2)
        })
        .await
        .unwrap();
        assert!(
            !ran_2x,
            "must skip at exactly 2*size_before (missing 10% headroom)"
        );
        let ran_temp_short =
            ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |p| {
                if p == db {
                    Some(size_before * 10)
                } else {
                    Some(64)
                }
            })
            .await
            .unwrap();
        assert!(
            !ran_temp_short,
            "must skip when std::env::temp_dir() volume is short"
        );
        let ran_temp_unknown =
            ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |p| {
                if p == db {
                    Some(size_before * 10)
                } else {
                    None
                }
            })
            .await
            .unwrap();
        assert!(
            !ran_temp_unknown,
            "must skip when std::env::temp_dir() free space is unavailable"
        );
        let ran_unknown =
            ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |_| None)
                .await
                .unwrap();
        assert!(!ran_unknown, "must skip when free disk is unavailable");

        let mode: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode, 0, "auto_vacuum must remain unchanged when skipped");

        let db_threshold = (size_before * 2) + (size_before * 2).div_ceil(10);
        let temp_threshold = size_before + size_before.div_ceil(10);
        let ran_ok = ensure_incremental_auto_vacuum_with_probe(&pool, &db, "lowdisk", |p| {
            if p == db {
                Some(db_threshold)
            } else {
                Some(temp_threshold)
            }
        })
        .await
        .unwrap();
        assert!(
            ran_ok,
            "must run once both DB (>= 2*size_before + 10%) and temp_dir (>= size_before + 10%) have room"
        );

        pool.close().await;
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(feature = "sqlx")]
    #[tokio::test]
    async fn ensure_incremental_auto_vacuum_restores_temp_store_on_success_and_error() {
        use sqlx::Connection as _;
        use sqlx::sqlite::{
            SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions,
        };

        let d = dir();
        let db = d.join("tempstore.sqlite");
        let opts = SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_millis(50));
        // Single-connection pool guarantees we observe the exact connection that ran VACUUM.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE items (id INTEGER PRIMARY KEY, body BLOB NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO items (id, body) VALUES (1, ?)")
            .bind(vec![0xCDu8; 16 * 1024])
            .execute(&pool)
            .await
            .unwrap();

        let temp_before: i64 = sqlx::query_scalar("PRAGMA temp_store")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(temp_before, 2, "pool connection must start at MEMORY (2)");

        // Hold a write transaction on a second connection: in WAL mode reads
        // (`PRAGMA schema_version` / `auto_vacuum`) still succeed, so we reach
        // `PRAGMA temp_store = FILE` and fail specifically on `VACUUM` with SQLITE_BUSY.
        let mut blocker = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&db)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut blocker)
            .await
            .unwrap();

        let err = ensure_incremental_auto_vacuum(&pool, &db, "tempstore-err")
            .await
            .expect_err("VACUUM under concurrent write transaction must fail");
        assert!(
            format!("{err:#}").contains("VACUUM"),
            "expected failure inside VACUUM after switching temp_store, got: {err:#}"
        );

        let temp_after_err: i64 = sqlx::query_scalar("PRAGMA temp_store")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            temp_after_err, 2,
            "PRAGMA temp_store must be restored to MEMORY (2) even when VACUUM fails"
        );

        sqlx::query("ROLLBACK").execute(&mut blocker).await.unwrap();
        blocker.close().await.unwrap();

        let migrated = ensure_incremental_auto_vacuum(&pool, &db, "tempstore-ok")
            .await
            .unwrap();
        assert!(migrated, "VACUUM must succeed once the lock clears");

        let temp_after_ok: i64 = sqlx::query_scalar("PRAGMA temp_store")
            .persistent(false)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            temp_after_ok, 2,
            "PRAGMA temp_store must be restored to MEMORY (2) after successful VACUUM"
        );

        pool.close().await;
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(feature = "sqlx")]
    #[tokio::test]
    async fn ensure_incremental_auto_vacuum_skips_in_memory_stores() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        let opts = SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(SqliteJournalMode::Memory);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE t (x INTEGER)")
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            !ensure_incremental_auto_vacuum(&pool, Path::new(":memory:"), "mem")
                .await
                .unwrap()
        );
        // Even if a real file path is passed alongside an in-memory pool,
        // `PRAGMA database_list` reports an empty filename and skips it.
        let d = dir();
        let dummy = d.join("dummy.sqlite");
        std::fs::write(&dummy, b"not-a-db").unwrap();
        assert!(
            !ensure_incremental_auto_vacuum(&pool, &dummy, "mem-dummy")
                .await
                .unwrap()
        );

        pool.close().await;
        let _ = std::fs::remove_dir_all(d);
    }
}
