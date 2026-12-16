//! `<data_dir>/tasks.sqlite`: `tasks`, `wakes`, `task_events`, `write_budget`, `packets` (67 §7, 101).
//! Plain row access; the rules live in [`crate::ledger`].

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

use crate::packet::Packet;
use crate::types::{
    Checkout, ItemEvent, ItemId, Owner, Priority, StageTree, StaleDoingTask, Task, TaskEvent,
    TaskFilter, TaskId, TaskState, Wake, WakeComment, WakeReason,
};

/// Origin stamped into every `hlc`: the mesh engine id once known, else `local`.
static HLC_ORIGIN: OnceLock<String> = OnceLock::new();
/// Process-wide hybrid logical clock: `(wall_ms, counter)` of the last stamp.
static HLC: Mutex<(u64, u32)> = Mutex::new((0, 0));

/// Name the HLC origin (once; later calls are ignored).
pub fn set_hlc_origin(origin: &str) {
    let _ = HLC_ORIGIN.set(origin.to_owned());
}

/// Next HLC stamp as [`replica::Hlc::to_text`] (67 2.5: one format, so the
/// replica keeps the task's own stamp instead of re-stamping the row on capture).
pub fn hlc(now_ms: u64) -> String {
    let mut g = HLC.lock().unwrap_or_else(|e| e.into_inner());
    if now_ms > g.0 {
        *g = (now_ms, 0);
    } else {
        g.1 += 1;
    }
    replica::Hlc {
        wall_ms: g.0,
        counter: g.1,
        origin: replica::PeerId(HLC_ORIGIN.get().map_or("local", String::as_str).to_owned()),
    }
    .to_text()
}

/// Outcome of [`Store::budget_write`] (99 WRITE-CAP-LINE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteCharge {
    /// The write may proceed (the task is within the session's budget).
    pub allowed: bool,
    /// Distinct foreign tasks the session has charged within the window.
    pub used: u32,
}

struct LocalClock {
    origin: String,
    state: Mutex<(u64, u32)>,
}

/// Handle to `<data_dir>/tasks.sqlite`. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    /// Optional per-store HLC origin and clock state (used in multi-node tests
    /// so in-process stores stamp distinct origins with independent clocks).
    local_clock: Option<Arc<LocalClock>>,
}

/// One `tasks` row as sqlite hands it back.
#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    key: Option<String>,
    title: String,
    brief: String,
    owner: String,
    state: String,
    reviewer: Option<String>,
    blockers_json: String,
    resolved_blockers_json: String,
    parent: Option<String>,
    project: Option<String>,
    where_: Option<String>,
    harness: Option<String>,
    external_json: String,
    thread: Option<String>,
    checkout_json: Option<String>,
    schedule_name: Option<String>,
    schedule_fire_ms: Option<i64>,
    created_by: String,
    created_ms: i64,
    updated_ms: i64,
    no_progress_count: i64,
    next_wake_after_ms: Option<i64>,
    done_when: Option<String>,
    attachments_json: String,
    priority: String,
    home: Option<String>,
    accent: Option<String>,
    item: Option<String>,
    graph: Option<String>,
    stage: Option<String>,
    params_json: Option<String>,
    assign_json: Option<String>,
    rounds_json: Option<String>,
    tree_json: Option<String>,
}

fn state_of(s: &str) -> TaskState {
    match s {
        "backlog" => TaskState::Backlog,
        "doing" => TaskState::Doing,
        "review" => TaskState::Review,
        "blocked" => TaskState::Blocked,
        "done" => TaskState::Done,
        "cancelled" => TaskState::Cancelled,
        _ => TaskState::Todo,
    }
}

fn reason_of(s: &str) -> WakeReason {
    match s {
        "comment" => WakeReason::Comment,
        "mention" => WakeReason::Mention,
        "schedule" => WakeReason::Schedule,
        "answer" => WakeReason::Answer,
        "review" => WakeReason::Review,
        "resume" => WakeReason::Resume,
        "resumed" => WakeReason::Resumed,
        "manual" => WakeReason::Manual,
        "reassigned" => WakeReason::Reassigned,
        "blockers_resolved" => WakeReason::BlockersResolved,
        "children_completed" => WakeReason::ChildrenCompleted,
        "anomaly" => WakeReason::Anomaly,
        _ => WakeReason::Assigned,
    }
}

impl From<Row> for Task {
    fn from(r: Row) -> Self {
        Self {
            id: TaskId(r.id),
            key: r.key,
            title: r.title,
            brief: r.brief,
            resolved_blockers: serde_json::from_str(&r.resolved_blockers_json).unwrap_or_default(),
            owner: r.owner.parse().unwrap_or(Owner::User),
            state: state_of(&r.state),
            reviewer: r.reviewer.and_then(|s| s.parse().ok()),
            blockers: serde_json::from_str(&r.blockers_json).unwrap_or_default(),
            blocks: Vec::new(),
            parent: r.parent.map(TaskId),
            project: r.project,
            where_: r.where_,
            harness: r.harness,
            external: serde_json::from_str(&r.external_json).unwrap_or_default(),
            thread: r.thread,
            checkout: r
                .checkout_json
                .and_then(|c| serde_json::from_str::<Checkout>(&c).ok()),
            schedule: r
                .schedule_name
                .zip(r.schedule_fire_ms)
                .map(|(n, f)| (n, f as u64)),
            created_by: r.created_by,
            created_ms: r.created_ms as u64,
            updated_ms: r.updated_ms as u64,
            no_progress_count: r.no_progress_count as u32,
            next_wake_after_ms: r.next_wake_after_ms.map(|v| v as u64),
            done_when: r.done_when,
            attachments: serde_json::from_str(&r.attachments_json).unwrap_or_default(),
            priority: Priority::parse(&r.priority).unwrap_or_default(),
            home: r.home,
            accent: r.accent,
            item: r.item.map(ItemId),
            cost: None,
            cost_flag: None,
            graph: r.graph,
            stage: r.stage,
            params: r
                .params_json
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            assign: r
                .assign_json
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            rounds: r
                .rounds_json
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            tree: r
                .tree_json
                .and_then(|s| serde_json::from_str::<StageTree>(&s).ok()),
        }
    }
}

const COLS: &str = "id, key, title, brief, owner, state, reviewer, blockers_json, parent, project, where_, \
                    harness, external_json, thread, checkout_json, schedule_name, schedule_fire_ms, \
                    created_by, created_ms, updated_ms, no_progress_count, next_wake_after_ms, done_when, \
                    attachments_json, priority, home, resolved_blockers_json, accent, item, \
                    graph, stage, params_json, assign_json, rounds_json, tree_json";

impl Store {
    /// Open or create the file and run the migrations.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("auto_vacuum", "INCREMENTAL")
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("tasks", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run migrations")?;
        let store = Self {
            pool,
            local_clock: None,
        };
        store
            .dedup_upkeep_items(platform::time::now_ms())
            .await
            .context("dedup upkeep items")?;
        store.backfill_keys().await.context("backfill keys")?;
        if let Err(e) =
            platform::startup::ensure_incremental_auto_vacuum(&store.pool, path, "tasks").await
        {
            tracing::warn!("tasks: auto_vacuum migration failed: {e:#}; continuing");
        }
        Ok(store)
    }

    /// Return a handle to the same pool that stamps `hlc` with an independent
    /// per-store clock and `origin` instead of the process-wide static.
    pub fn with_hlc_origin(mut self, origin: impl Into<String>) -> Self {
        self.local_clock = Some(Arc::new(LocalClock {
            origin: origin.into(),
            state: Mutex::new((0, 0)),
        }));
        self
    }

    fn hlc_origin(&self) -> String {
        if let Some(clk) = &self.local_clock {
            clk.origin.clone()
        } else {
            HLC_ORIGIN.get().map_or("local", String::as_str).to_owned()
        }
    }

    pub(crate) fn stamp_hlc(&self, now_ms: u64, observed: Option<&replica::Hlc>) -> String {
        let tick = |g: &mut (u64, u32)| {
            if let Some(seen) = observed
                && (seen.wall_ms, seen.counter) > *g
            {
                *g = (seen.wall_ms, seen.counter);
            }
            if now_ms > g.0 {
                *g = (now_ms, 0);
            } else {
                g.1 += 1;
            }
            *g
        };
        if let Some(clk) = &self.local_clock {
            let mut g = clk.state.lock().unwrap_or_else(|e| e.into_inner());
            let (wall_ms, counter) = tick(&mut g);
            replica::Hlc {
                wall_ms,
                counter,
                origin: replica::PeerId(clk.origin.clone()),
            }
            .to_text()
        } else {
            let mut g = HLC.lock().unwrap_or_else(|e| e.into_inner());
            let (wall_ms, counter) = tick(&mut g);
            replica::Hlc {
                wall_ms,
                counter,
                origin: replica::PeerId(
                    HLC_ORIGIN.get().map_or("local", String::as_str).to_owned(),
                ),
            }
            .to_text()
        }
    }

    /// The underlying pool (`replica::attach` takes it).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Insert `t`, or update the row to `t` (`hlc` stamped now). 182 M2b: an
    /// UPSERT, not a replace — the capture logs only the columns that changed,
    /// so an unrelated write never re-announces a `home` or `checkout` this
    /// engine merely holds (possibly stale) under a fresh clock.
    pub async fn put(&self, t: &Task) -> anyhow::Result<()> {
        self.put_inner(t, false).await
    }

    /// Like [`Self::put`], recording the row's previously observed `hlc` in
    /// `reopened_after` atomically with the new `state` so the `tasks.state`
    /// merge policy recognizes an explicit reopen out of `done`/`cancelled`.
    pub async fn put_reopen(&self, t: &Task) -> anyhow::Result<()> {
        self.put_inner(t, true).await
    }

    async fn put_inner(&self, t: &Task, reopen: bool) -> anyhow::Result<()> {
        static SET: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            COLS.split(',')
                .map(str::trim)
                .filter(|c| *c != "id")
                .chain(["hlc"])
                .map(|c| format!("{c} = excluded.{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        });
        let mut conn = self.pool.acquire().await?;
        let prev_hlc_text: Option<String> =
            sqlx::query_scalar("SELECT hlc FROM tasks WHERE id = ?")
                .bind(&t.id.0)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
        let next_hlc = self.stamp_hlc(t.updated_ms, prev_hlc.as_ref());
        let sql = if reopen {
            format!(
                "INSERT INTO tasks ({COLS}, hlc) VALUES \
                 (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36) \
                 ON CONFLICT(id) DO UPDATE SET {}, \
                 reopened_after = CASE \
                     WHEN ?37 IS NOT NULL AND (tasks.reopened_after IS NULL OR ?37 > tasks.reopened_after) \
                     THEN ?37 ELSE tasks.reopened_after END",
                *SET
            )
        } else {
            format!(
                "INSERT INTO tasks ({COLS}, hlc) VALUES \
                 (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36) \
                 ON CONFLICT(id) DO UPDATE SET {}",
                *SET
            )
        };
        let params_json = (!t.params.is_empty())
            .then(|| serde_json::to_string(&t.params))
            .transpose()?;
        let assign_json = (!t.assign.is_empty())
            .then(|| serde_json::to_string(&t.assign))
            .transpose()?;
        let rounds_json = (!t.rounds.is_empty())
            .then(|| serde_json::to_string(&t.rounds))
            .transpose()?;
        let tree_json = t.tree.as_ref().map(serde_json::to_string).transpose()?;
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&t.id.0)
            .bind(&t.key)
            .bind(&t.title)
            .bind(&t.brief)
            .bind(t.owner.to_string())
            .bind(t.state.as_str())
            .bind(t.reviewer.as_ref().map(ToString::to_string))
            .bind(serde_json::to_string(&t.blockers)?)
            .bind(t.parent.as_ref().map(|p| p.0.as_str()))
            .bind(&t.project)
            .bind(&t.where_)
            .bind(&t.harness)
            .bind(serde_json::to_string(&t.external)?)
            .bind(&t.thread)
            .bind(t.checkout.as_ref().map(serde_json::to_string).transpose()?)
            .bind(t.schedule.as_ref().map(|s| s.0.as_str()))
            .bind(t.schedule.as_ref().map(|s| s.1 as i64))
            .bind(&t.created_by)
            .bind(t.created_ms as i64)
            .bind(t.updated_ms as i64)
            .bind(t.no_progress_count as i64)
            .bind(t.next_wake_after_ms.map(|v| v as i64))
            .bind(&t.done_when)
            .bind(serde_json::to_string(&t.attachments)?)
            .bind(t.priority.as_str())
            .bind(&t.home)
            .bind(serde_json::to_string(&t.resolved_blockers)?)
            .bind(&t.accent)
            .bind(t.item.as_ref().map(|i| i.0.as_str()))
            .bind(&t.graph)
            .bind(&t.stage)
            .bind(params_json)
            .bind(assign_json)
            .bind(rounds_json)
            .bind(tree_json)
            .bind(&next_hlc);
        if reopen {
            q = q.bind(prev_hlc_text.as_deref());
        }
        q.execute(&mut *conn).await?;
        Ok(())
    }

    /// One task.
    pub async fn get(&self, id: &TaskId) -> anyhow::Result<Option<Task>> {
        let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE id = ?"
        )))
        .bind(&id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Task::from))
    }

    /// The task of a schedule fire, if one exists (67 §7.4 coalescing key).
    pub async fn by_schedule(&self, name: &str, fire_ms: u64) -> anyhow::Result<Option<Task>> {
        let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE schedule_name = ? AND schedule_fire_ms = ?"
        )))
        .bind(name)
        .bind(fire_ms as i64)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Task::from))
    }

    /// Tasks matching `filter`, project (NULL last) then oldest first.
    pub async fn list(&self, f: &TaskFilter) -> anyhow::Result<Vec<Task>> {
        let states = f
            .state
            .as_ref()
            .map(|s| serde_json::to_string(&s.iter().map(|s| s.as_str()).collect::<Vec<_>>()))
            .transpose()?;
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE (?1 IS NULL OR owner = ?1) \
             AND (?2 IS NULL OR state IN (SELECT value FROM json_each(?2))) \
             AND (?3 IS NULL OR where_ = ?3) AND (?4 IS NULL OR project = ?4) \
             AND (?5 IS NULL OR item = ?5) \
             ORDER BY project IS NULL, project, created_ms"
        )))
        .bind(&f.owner)
        .bind(states)
        .bind(&f.engine)
        .bind(&f.project)
        .bind(&f.item)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Task::from).collect())
    }

    /// Tasks whose blockers name `blocker`, any state (the inverse link), oldest first.
    // ponytail: LIKE over blockers_json; a blockers table if boards grow past thousands.
    pub async fn blocked_on(&self, blocker: &str) -> anyhow::Result<Vec<Task>> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE blockers_json LIKE ? ORDER BY created_ms"
        )))
        .bind(format!("%{}%", serde_json::to_string(blocker)?))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(Task::from)
            .filter(|t| t.blockers.iter().any(|b| b == blocker))
            .collect())
    }

    /// Direct children of `parent`, any state, oldest first.
    pub async fn children(&self, parent: &TaskId) -> anyhow::Result<Vec<Task>> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE parent = ? ORDER BY created_ms"
        )))
        .bind(&parent.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Task::from).collect())
    }

    /// 243 D6 step 3: per-agent open task load (`todo | doing | review | blocked`, owned or
    /// reviewed) and warm-project agents (owned or reviewed a `done` task in `project` with
    /// `updated_ms >= warm_since_ms`).
    pub async fn task_counts(
        &self,
        project: Option<&str>,
        warm_since_ms: u64,
    ) -> anyhow::Result<crate::graph::resolve::TaskCounts> {
        let mut counts = crate::graph::resolve::TaskCounts::default();
        let open_rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT owner, reviewer FROM tasks WHERE state IN ('todo', 'doing', 'review', 'blocked')",
        )
        .fetch_all(&self.pool)
        .await?;
        for (owner, reviewer) in open_rows {
            if let Some(a) = owner.strip_prefix("agent:") {
                *counts.open_tasks.entry(a.to_owned()).or_insert(0) += 1;
            }
            if let Some(r) = reviewer.as_deref().and_then(|s| s.strip_prefix("agent:"))
                && Some(r) != owner.strip_prefix("agent:")
            {
                *counts.open_tasks.entry(r.to_owned()).or_insert(0) += 1;
            }
        }
        if let Some(proj) = project {
            let warm_rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT owner, reviewer FROM tasks \
                 WHERE project = ? AND state = 'done' AND updated_ms >= ?",
            )
            .bind(proj)
            .bind(warm_since_ms as i64)
            .fetch_all(&self.pool)
            .await?;
            for (owner, reviewer) in warm_rows {
                if let Some(a) = owner.strip_prefix("agent:") {
                    counts.warm_agents.insert(a.to_owned());
                }
                if let Some(r) = reviewer.as_deref().and_then(|s| s.strip_prefix("agent:")) {
                    counts.warm_agents.insert(r.to_owned());
                }
            }
        }
        Ok(counts)
    }

    /// 243 D11 restart recovery: graph tasks currently `doing` without a checkout
    /// (mechanical action stages).
    pub async fn graph_tasks_in_action(&self) -> anyhow::Result<Vec<Task>> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks \
             WHERE graph IS NOT NULL AND stage IS NOT NULL \
             AND state = 'doing' AND checkout_json IS NULL \
             ORDER BY created_ms"
        )))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Task::from).collect())
    }

    /// Session IDs currently holding an active (non-orphaned) checkout on any
    /// non-terminal task (`state NOT IN ('done', 'cancelled')`).
    pub async fn active_checkout_sessions(
        &self,
    ) -> anyhow::Result<std::collections::HashSet<runtime::SessionId>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT checkout_json FROM tasks \
             WHERE state NOT IN ('done', 'cancelled') AND checkout_json IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = std::collections::HashSet::new();
        for (raw,) in rows {
            let Ok(checkout) = serde_json::from_str::<Checkout>(&raw) else {
                continue;
            };
            if checkout.orphaned {
                continue;
            }
            let trimmed = checkout
                .session
                .strip_prefix("session:")
                .unwrap_or(&checkout.session);
            if let Ok(sid) = trimmed.parse::<runtime::SessionId>() {
                out.insert(sid);
            }
        }
        Ok(out)
    }

    /// Append one event, stamping a uuidv7 `id`, `origin`, and causal `hlc`.
    pub async fn add_event(&self, task: &TaskId, e: &TaskEvent) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        let prev_hlc_text: Option<String> =
            sqlx::query_scalar("SELECT MAX(hlc) FROM task_events WHERE task = ?")
                .bind(&task.0)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
        let next_hlc = self.stamp_hlc(e.at_ms, prev_hlc.as_ref());
        let origin = self.hlc_origin();
        let id = uuid::Uuid::now_v7().to_string();
        sqlx::query(
            "INSERT INTO task_events (id, task, at_ms, actor, session, field, before, after, origin, hlc) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&task.0)
        .bind(e.at_ms as i64)
        .bind(&e.actor)
        .bind(&e.session)
        .bind(&e.field)
        .bind(&e.before)
        .bind(&e.after)
        .bind(&origin)
        .bind(&next_hlc)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Events of `task`, ordered by `hlc` ascending (then `id`).
    pub async fn events(&self, task: &TaskId) -> anyhow::Result<Vec<TaskEvent>> {
        type R = (
            i64,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<R> = sqlx::query_as(
            "SELECT at_ms, actor, session, field, before, after FROM task_events \
             WHERE task = ? ORDER BY hlc ASC, id ASC",
        )
        .bind(&task.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(at_ms, actor, session, field, before, after)| TaskEvent {
                at_ms: at_ms as u64,
                actor,
                session,
                field,
                before,
                after,
            })
            .collect())
    }

    /// The newest event of `task` on `field`.
    pub async fn last_event(
        &self,
        task: &TaskId,
        field: &str,
    ) -> anyhow::Result<Option<TaskEvent>> {
        Ok(self
            .events(task)
            .await?
            .into_iter()
            .rev()
            .find(|e| e.field == field))
    }

    /// Raise a wake inside a single `BEGIN IMMEDIATE` transaction:
    /// - Thread-chatter wakes (`Comment` / `Mention`, [`WakeReason::is_absorbable`])
    ///   coalesce into any existing unclaimed wake for the same `(agent, task)`
    ///   (keeping the highest-priority reason, including while paused), and any
    ///   stronger wake absorbs existing unclaimed `Comment` / `Mention` rows.
    /// - Distinct non-absorbable lifecycle wakes (`Assigned`, `Reassigned`,
    ///   `Review`, `BlockersResolved`, `ChildrenCompleted`, `Resume`, `Resumed`,
    ///   `Schedule`, `Manual`, `Answer`) never absorb each other; they only
    ///   coalesce with identical reasons (via `key`) or absorb `Comment`/`Mention`.
    /// - When no eligible unclaimed row exists (or `task` is `None`), inserts a
    ///   new row or increments and re-queues a claimed row with the same `key`
    ///   (67 §7.3).
    pub async fn raise(
        &self,
        agent: &str,
        task: Option<&TaskId>,
        reason: WakeReason,
        now_ms: u64,
    ) -> anyhow::Result<Wake> {
        self.raise_with_body(agent, task, reason, None, None, now_ms)
            .await
    }

    /// Like [`Self::raise`], with an optional custom coalescing `key_override` and
    /// optional `body` payload (used for task-less engine wakes such as `anomaly`).
    pub async fn raise_with_body(
        &self,
        agent: &str,
        task: Option<&TaskId>,
        reason: WakeReason,
        key_override: Option<&str>,
        body: Option<&str>,
        now_ms: u64,
    ) -> anyhow::Result<Wake> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let coalesced_key = if key_override.is_none()
            && let Some(tid) = task
        {
            let unclaimed: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT id, reason, count FROM wakes \
                 WHERE agent = ? AND task = ? AND claimed_by IS NULL \
                 ORDER BY created_ms, id",
            )
            .bind(agent)
            .bind(&tid.0)
            .fetch_all(&mut *tx)
            .await?;
            let target: Option<(String, WakeReason, Vec<String>, i64)> = if reason.is_absorbable() {
                let anchor = unclaimed
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, r_str, _))| !reason_of(r_str).is_absorbable())
                    .max_by(|(i_a, (_, r_a, _)), (i_b, (_, r_b, _))| {
                        reason_of(r_a)
                            .priority()
                            .cmp(&reason_of(r_b).priority())
                            .then_with(|| i_b.cmp(i_a))
                    })
                    .map(|(idx, _)| idx);
                if let Some(anchor_idx) = anchor {
                    let (keep_id, winner_str, anchor_cnt) = &unclaimed[anchor_idx];
                    let winner = reason_of(winner_str);
                    let mut total_count = *anchor_cnt + 1;
                    let mut extras = Vec::new();
                    for (idx, (id, r_str, cnt)) in unclaimed.iter().enumerate() {
                        if idx != anchor_idx && reason_of(r_str).is_absorbable() {
                            extras.push(id.clone());
                            total_count += *cnt;
                        }
                    }
                    Some((keep_id.clone(), winner, extras, total_count))
                } else if !unclaimed.is_empty() {
                    let mut winner = reason;
                    let mut total_count: i64 = 1;
                    for (_, r_str, cnt) in &unclaimed {
                        let r = reason_of(r_str);
                        if r.priority() > winner.priority() {
                            winner = r;
                        }
                        total_count += *cnt;
                    }
                    let keep_idx = unclaimed
                        .iter()
                        .position(|(_, r_str, _)| reason_of(r_str) == winner)
                        .unwrap_or(0);
                    let keep_id = unclaimed[keep_idx].0.clone();
                    let extras = unclaimed
                        .iter()
                        .enumerate()
                        .filter(|(idx, _)| *idx != keep_idx)
                        .map(|(_, (id, _, _))| id.clone())
                        .collect();
                    Some((keep_id, winner, extras, total_count))
                } else {
                    None
                }
            } else {
                let participating: Vec<usize> = unclaimed
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, r_str, _))| {
                        let r = reason_of(r_str);
                        r == reason || r.is_absorbable()
                    })
                    .map(|(idx, _)| idx)
                    .collect();
                if !participating.is_empty() {
                    let keep_idx = participating
                        .iter()
                        .copied()
                        .find(|&idx| reason_of(&unclaimed[idx].1) == reason)
                        .unwrap_or(participating[0]);
                    let keep_id = unclaimed[keep_idx].0.clone();
                    let mut total_count: i64 = 1;
                    let mut extras = Vec::new();
                    for idx in participating {
                        let (id, _, cnt) = &unclaimed[idx];
                        total_count += *cnt;
                        if idx != keep_idx {
                            extras.push(id.clone());
                        }
                    }
                    Some((keep_id, reason, extras, total_count))
                } else {
                    None
                }
            };
            if let Some((keep_id, winner, extras, new_count)) = target {
                let new_key = Wake::key_of(agent, Some(tid), winner);
                let stamp = hlc(now_ms);
                for extra_id in &extras {
                    sqlx::query("DELETE FROM wakes WHERE id = ?")
                        .bind(extra_id)
                        .execute(&mut *tx)
                        .await?;
                }
                let conflict: Option<(String, i64)> =
                    sqlx::query_as("SELECT id, count FROM wakes WHERE key = ? AND id != ?")
                        .bind(&new_key)
                        .bind(&keep_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                if let Some((claimed_id, claimed_count)) = conflict {
                    sqlx::query("DELETE FROM wakes WHERE id = ?")
                        .bind(&keep_id)
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query(
                        "UPDATE wakes SET count = ?, claimed_by = NULL, hlc = ?, body = COALESCE(?, body) WHERE id = ?",
                    )
                    .bind(claimed_count + new_count)
                    .bind(&stamp)
                    .bind(body)
                    .bind(&claimed_id)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE wakes SET reason = ?, key = ?, count = ?, hlc = ?, body = COALESCE(?, body) WHERE id = ?",
                    )
                    .bind(winner.as_str())
                    .bind(&new_key)
                    .bind(new_count)
                    .bind(&stamp)
                    .bind(body)
                    .bind(&keep_id)
                    .execute(&mut *tx)
                    .await?;
                }
                Some(new_key)
            } else {
                None
            }
        } else {
            None
        };
        let key = match coalesced_key {
            Some(k) => k,
            None => {
                let key = key_override
                    .map(str::to_owned)
                    .unwrap_or_else(|| Wake::key_of(agent, task, reason));
                sqlx::query(
                    "INSERT INTO wakes (id, agent, task, reason, key, count, claimed_by, created_ms, hlc, body) \
                     VALUES (?, ?, ?, ?, ?, 1, NULL, ?, ?, ?) \
                     ON CONFLICT(key) DO UPDATE SET count = count + 1, claimed_by = NULL, hlc = excluded.hlc, body = COALESCE(excluded.body, wakes.body)",
                )
                .bind(uuid::Uuid::now_v7().to_string())
                .bind(agent)
                .bind(task.map(|t| t.0.as_str()))
                .bind(reason.as_str())
                .bind(&key)
                .bind(now_ms as i64)
                .bind(hlc(now_ms))
                .bind(body)
                .execute(&mut *tx)
                .await?;
                key
            }
        };
        type R = (
            String,
            String,
            Option<String>,
            String,
            String,
            i64,
            Option<String>,
            i64,
            Option<String>,
        );
        let row: Option<R> = sqlx::query_as(
            "SELECT id, agent, task, reason, key, count, claimed_by, created_ms, body FROM wakes \
             WHERE key = ? ORDER BY created_ms, id LIMIT 1",
        )
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.map(
            |(id, agent, task, reason, key, count, claimed_by, created_ms, body)| Wake {
                id,
                agent,
                task: task.map(TaskId),
                reason: reason_of(&reason),
                key,
                count: count as u32,
                claimed_by,
                created_ms: created_ms as u64,
                body,
            },
        )
        .ok_or_else(|| anyhow::anyhow!("wake vanished"))
    }

    /// Wakes satisfying `cond` (one `?` bound to `arg`), oldest first.
    async fn wakes_where(&self, cond: &str, arg: &str) -> anyhow::Result<Vec<Wake>> {
        type R = (
            String,
            String,
            Option<String>,
            String,
            String,
            i64,
            Option<String>,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, agent, task, reason, key, count, claimed_by, created_ms, body FROM wakes \
             WHERE {cond} ORDER BY created_ms, id"
        )))
        .bind(arg)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, agent, task, reason, key, count, claimed_by, created_ms, body)| Wake {
                    id,
                    agent,
                    task: task.map(TaskId),
                    reason: reason_of(&reason),
                    key,
                    count: count as u32,
                    claimed_by,
                    created_ms: created_ms as u64,
                    body,
                },
            )
            .collect())
    }

    /// `doing` tasks owned by an agent whose last progress note or task event is
    /// at least `stale_ms` old at `now_ms`, keyed by bare agent name.
    pub async fn stale_doing(
        &self,
        now_ms: u64,
        stale_ms: u64,
    ) -> anyhow::Result<HashMap<String, Vec<StaleDoingTask>>> {
        let doing = self
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await?;
        if doing.is_empty() {
            return Ok(HashMap::new());
        }
        let max_events: HashMap<String, u64> = sqlx::query_as::<_, (String, i64)>(
            "SELECT task, MAX(at_ms) FROM task_events \
             WHERE task IN (SELECT id FROM tasks WHERE state = 'doing') \
             GROUP BY task",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(task, at)| (task, at.max(0) as u64))
        .collect();
        let mut out: HashMap<String, Vec<StaleDoingTask>> = HashMap::new();
        for t in doing {
            let Owner::Agent(agent) = t.owner else {
                continue;
            };
            let progress_ms = t.checkout.as_ref().map_or(0, |c| c.progress_at_ms);
            let event_ms = max_events.get(&t.id.0).copied().unwrap_or(0);
            let last_activity = progress_ms.max(event_ms);
            let baseline = if last_activity > 0 {
                last_activity
            } else {
                t.updated_ms.max(t.created_ms)
            };
            if now_ms.saturating_sub(baseline) >= stale_ms {
                out.entry(agent).or_default().push(StaleDoingTask {
                    id: t.id,
                    session: t.checkout.map(|c| c.session),
                });
            }
        }
        for tasks in out.values_mut() {
            tasks.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        }
        Ok(out)
    }

    /// Every wake, oldest first.
    pub async fn wakes(&self) -> anyhow::Result<Vec<Wake>> {
        // `1 = ?` with a TEXT bind is `1 = '1'`, which is false in sqlite (no column affinity).
        self.wakes_where("? = '1'", "1").await
    }

    /// 01a25c7c-8688: whether `session` (or its `desk` agent) has a pending wake
    /// in `wakes` or a blocked task waiting on a live blocker task (`todo`,
    /// `doing`, or `review`).
    pub async fn has_pending_wake_for(
        &self,
        session: &str,
        desk: Option<&str>,
    ) -> anyhow::Result<bool> {
        // 1. Queued wake row in `wakes` for this desk agent or claimed by this session.
        let wake_row: Option<(i64,)> = if let Some(agent) = desk {
            sqlx::query_as(
                "SELECT 1 FROM wakes WHERE agent = ?1 OR claimed_by = ?2 LIMIT 1",
            )
            .bind(agent)
            .bind(session)
            .fetch_optional(&self.pool)
            .await?
        } else {
            sqlx::query_as("SELECT 1 FROM wakes WHERE claimed_by = ?1 LIMIT 1")
                .bind(session)
                .fetch_optional(&self.pool)
                .await?
        };
        if wake_row.is_some() {
            return Ok(true);
        }

        // 2. Blocked tasks owned by `agent:<desk>` or checked out by `session` whose
        //    `blockers_json` names a live blocker task (`todo` | `doing` | `review`).
        let checkout_needle = format!("\"session\":\"{session}\"");
        let blocked_rows: Vec<(String,)> = if let Some(agent) = desk {
            let owner = format!("agent:{agent}");
            sqlx::query_as(
                "SELECT blockers_json FROM tasks \
                 WHERE state = 'blocked' \
                   AND (owner = ?1 OR checkout_json LIKE ?2)",
            )
            .bind(owner)
            .bind(format!("%{checkout_needle}%"))
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT blockers_json FROM tasks \
                 WHERE state = 'blocked' AND checkout_json LIKE ?1",
            )
            .bind(format!("%{checkout_needle}%"))
            .fetch_all(&self.pool)
            .await?
        };

        for (blockers_json,) in blocked_rows {
            let blockers: Vec<String> =
                serde_json::from_str(&blockers_json).unwrap_or_default();
            for blocker in blockers {
                if blocker.contains(':') || blocker == crate::ledger::NO_CONTINUATION {
                    continue;
                }
                let live: Option<(i64,)> = sqlx::query_as(
                    "SELECT 1 FROM tasks \
                     WHERE id = ?1 AND state IN ('todo', 'doing', 'review') LIMIT 1",
                )
                .bind(&blocker)
                .fetch_optional(&self.pool)
                .await?;
                if live.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Set (or clear) `claimed_by` of one wake.
    pub async fn claim(&self, id: &str, by: Option<&str>, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query("UPDATE wakes SET claimed_by = ?, hlc = ? WHERE id = ?")
            .bind(by)
            .bind(hlc(now_ms))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete the claimed wakes of `agent` about `task` (a wake completed).
    pub async fn finish_wakes(&self, agent: &str, task: &TaskId) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM wakes WHERE agent = ? AND task = ? AND claimed_by IS NOT NULL")
            .bind(agent)
            .bind(&task.0)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete one wake (its desk turn ended, or it was found stale).
    pub async fn finish_wake(&self, id: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM wakes WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete every wake (claimed or unclaimed) referencing `task` (e.g. when
    /// the task is parked after exhausting its wake retry cap).
    pub async fn finish_all_wakes_for_task(&self, task: &TaskId) -> anyhow::Result<u64> {
        Ok(sqlx::query("DELETE FROM wakes WHERE task = ?")
            .bind(&task.0)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    /// STALE-WAKE-DESKS: delete every wake on `task` whose reason has no
    /// purpose in `state` ([`WakeReason::applies_to`]); a closed task loses
    /// them all. Returns how many went.
    pub async fn drop_stale_wakes(&self, task: &TaskId, state: TaskState) -> anyhow::Result<u64> {
        let stale: Vec<&str> = WakeReason::ALL
            .iter()
            .filter(|r| !r.applies_to(state))
            .map(|r| r.as_str())
            .collect();
        if stale.is_empty() {
            return Ok(0);
        }
        let marks = vec!["?"; stale.len()].join(", ");
        let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM wakes WHERE task = ? AND reason IN ({marks})"
        )))
        .bind(&task.0);
        for r in stale {
            q = q.bind(r);
        }
        Ok(q.execute(&self.pool).await?.rows_affected())
    }

    /// Un-claim every wake claimed by `by` (the desk turn that took them is
    /// gone: an episode closed, a desk reopened, a delivery never returned).
    /// They are dispatched again and validated then.
    pub async fn release_claimed_by(&self, by: &str, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query("UPDATE wakes SET claimed_by = NULL, hlc = ? WHERE claimed_by = ?")
            .bind(hlc(now_ms))
            .bind(by)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 182 D10: delete the claimed wakes on `task` — it moved, so they were
    /// delivered to the old home's desks; the move's `reassigned` wake is the
    /// new home's, and a claim left behind would hold its agent busy.
    /// Unclaimed wakes stay for the new home to deliver.
    pub async fn drop_claimed_wakes(&self, task: &TaskId) -> anyhow::Result<u64> {
        Ok(
            sqlx::query("DELETE FROM wakes WHERE task = ? AND claimed_by IS NOT NULL")
                .bind(&task.0)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    /// Charge a write by `session` to a task outside its line against a budget
    /// of `cap` distinct tasks within `window_ms` (99 WRITE-CAP-LINE; `0` =
    /// the session's lifetime). A repeat write to a task already charged is
    /// free and does not refresh `at_ms`. Rows older than the window are
    /// pruned first; `used` is the session's count after the attempt.
    pub async fn budget_write(
        &self,
        session: &str,
        task: &TaskId,
        cap: u32,
        now_ms: u64,
        window_ms: u64,
    ) -> anyhow::Result<WriteCharge> {
        if window_ms > 0 {
            sqlx::query("DELETE FROM write_budget WHERE session = ?1 AND at_ms < ?2")
                .bind(session)
                .bind(now_ms.saturating_sub(window_ms) as i64)
                .execute(&self.pool)
                .await?;
        }
        sqlx::query(
            "INSERT OR IGNORE INTO write_budget (session, task, at_ms) SELECT ?1, ?2, ?3 \
             WHERE (SELECT COUNT(*) FROM write_budget WHERE session = ?1) < ?4",
        )
        .bind(session)
        .bind(&task.0)
        .bind(now_ms as i64)
        .bind(cap)
        .execute(&self.pool)
        .await?;
        let (n,): (u32,) =
            sqlx::query_as("SELECT COUNT(*) FROM write_budget WHERE session = ? AND task = ?")
                .bind(session)
                .bind(&task.0)
                .fetch_one(&self.pool)
                .await?;
        let (used,): (u32,) = sqlx::query_as("SELECT COUNT(*) FROM write_budget WHERE session = ?")
            .bind(session)
            .fetch_one(&self.pool)
            .await?;
        Ok(WriteCharge {
            allowed: n > 0,
            used,
        })
    }

    /// How many distinct foreign tasks `session` has charged within
    /// `window_ms` (`0` = ever). Reads only.
    pub async fn budget_used(
        &self,
        session: &str,
        now_ms: u64,
        window_ms: u64,
    ) -> anyhow::Result<u32> {
        let cutoff = if window_ms > 0 {
            now_ms.saturating_sub(window_ms) as i64
        } else {
            i64::MIN
        };
        let (n,): (u32,) =
            sqlx::query_as("SELECT COUNT(*) FROM write_budget WHERE session = ?1 AND at_ms >= ?2")
                .bind(session)
                .bind(cutoff)
                .fetch_one(&self.pool)
                .await?;
        Ok(n)
    }

    /// Mark chat message `(sender, timestamp)` as answered (67 §4.7).
    /// `Ok(true)` = first to mark it; `Ok(false)` = some engine already had.
    pub async fn mark_answered(
        &self,
        sender: &str,
        timestamp: u64,
        now_ms: u64,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "INSERT OR IGNORE INTO answered (id, sender, timestamp, hlc) VALUES (?, ?, ?, ?)",
        )
        .bind(format!("{sender}:{timestamp}"))
        .bind(sender)
        .bind(timestamp as i64)
        .bind(hlc(now_ms))
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Insert or replace one packet (101 §3; `hlc` stamped from `at_ms`).
    pub async fn put_packet(&self, p: &Packet) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO packets (key, task, kind, json, at_ms, hlc) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&p.key)
        .bind(&p.task.0)
        .bind(p.kind.as_str())
        .bind(serde_json::to_string(p)?)
        .bind(p.at_ms as i64)
        .bind(hlc(p.at_ms))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// One packet by key.
    pub async fn packet(&self, key: &str) -> anyhow::Result<Option<Packet>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT json FROM packets WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|(j,)| serde_json::from_str(&j).map_err(Into::into))
            .transpose()
    }

    /// Every packet of `tasks`, newest first. Rows that no longer parse are skipped.
    pub async fn packets_for(&self, tasks: &[TaskId]) -> anyhow::Result<Vec<Packet>> {
        let ids = serde_json::to_string(&tasks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>())?;
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT json FROM packets WHERE task IN (SELECT value FROM json_each(?)) \
             ORDER BY at_ms DESC",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(j,)| serde_json::from_str(&j).ok())
            .collect())
    }

    /// 182 D7: ids of tasks with a local `created` event at or after `since_ms`
    /// (`origin IS NULL` for pre-0014 rows, `'local'` before `SetEngine`, or
    /// matching `engine`; excludes peer-replicated rows).
    pub async fn created_here(
        &self,
        since_ms: u64,
        engine: &str,
    ) -> anyhow::Result<HashSet<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT task FROM task_events \
             WHERE field = 'created' AND at_ms >= ?1 \
               AND (origin IS NULL OR origin = 'local' OR origin = ?2)",
        )
        .bind(since_ms as i64)
        .bind(engine)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(t,)| t).collect())
    }

    /// 182 D7: `engine` ran its home backfill already.
    pub async fn backfilled(&self, engine: &str) -> anyhow::Result<bool> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT at_ms FROM home_backfill WHERE engine = ?")
                .bind(engine)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }

    /// 182 D7: record that `engine` ran its home backfill.
    pub async fn mark_backfilled(&self, engine: &str, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query("INSERT OR IGNORE INTO home_backfill (engine, at_ms) VALUES (?, ?)")
            .bind(engine)
            .bind(now_ms as i64)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Record one thread entry locally (`kind`: `comment` | `note` | `say` | `event`).
    pub async fn add_thread_entry(
        &self,
        task: &TaskId,
        at_ms: u64,
        actor: &str,
        kind: &str,
        text: &str,
        rendered: &str,
    ) -> anyhow::Result<i64> {
        let res = sqlx::query(
            "INSERT INTO task_thread_entries (task, at_ms, actor, kind, text, rendered) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&task.0)
        .bind(at_ms as i64)
        .bind(actor)
        .bind(kind)
        .bind(text)
        .bind(rendered)
        .execute(&self.pool)
        .await?;
        Ok(res.last_insert_rowid())
    }

    /// Whether `task` has any recorded rows in `task_thread_entries`.
    pub async fn has_thread_entries(&self, task: &TaskId) -> anyhow::Result<bool> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT 1 FROM task_thread_entries WHERE task = ? LIMIT 1")
                .bind(&task.0)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }

    /// Rendered thread entries of `task` at or after `since_ms`, oldest first.
    pub async fn thread_entries_since(
        &self,
        task: &TaskId,
        since_ms: u64,
    ) -> anyhow::Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT rendered FROM task_thread_entries \
             WHERE task = ? AND at_ms >= ? ORDER BY id",
        )
        .bind(&task.0)
        .bind(since_ms as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(r,)| r).collect())
    }

    /// Latest `task_thread_entries.id` for `task` (`0` when none).
    pub async fn latest_thread_entry_id(&self, task: &TaskId) -> anyhow::Result<i64> {
        let (id,): (i64,) =
            sqlx::query_as("SELECT COALESCE(MAX(id), 0) FROM task_thread_entries WHERE task = ?")
                .bind(&task.0)
                .fetch_one(&self.pool)
                .await?;
        Ok(id)
    }

    /// Comments (`kind = 'comment'`) on `task` strictly after `after_id`, excluding `exclude_actor`,
    /// oldest first, returning `(entry_id, WakeComment)`.
    pub async fn comments_since(
        &self,
        task: &TaskId,
        after_id: i64,
        exclude_actor: &str,
    ) -> anyhow::Result<Vec<(i64, WakeComment)>> {
        let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
            "SELECT id, actor, at_ms, text FROM task_thread_entries \
             WHERE task = ? AND kind = 'comment' AND id > ? AND actor != ? ORDER BY id",
        )
        .bind(&task.0)
        .bind(after_id)
        .bind(exclude_actor)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, actor, at_ms, text)| {
                (
                    id,
                    WakeComment {
                        actor,
                        at_ms: at_ms as u64,
                        text,
                    },
                )
            })
            .collect())
    }

    /// Last delivered `task_thread_entries.id` for `(agent, task)` (`0` when never woken).
    pub async fn wake_cursor(&self, agent: &str, task: &TaskId) -> anyhow::Result<i64> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT last_entry_id FROM task_wake_cursors WHERE agent = ? AND task = ?",
        )
        .bind(agent)
        .bind(&task.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map_or(0, |(id,)| id))
    }

    /// Advance `(agent, task)`'s wake delivery cursor monotonically.
    pub async fn advance_wake_cursor(
        &self,
        agent: &str,
        task: &TaskId,
        last_entry_id: i64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO task_wake_cursors (agent, task, last_entry_id, last_wake_ms) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(agent, task) DO UPDATE SET \
               last_entry_id = MAX(last_entry_id, excluded.last_entry_id), \
               last_wake_ms = MAX(last_wake_ms, excluded.last_wake_ms)",
        )
        .bind(agent)
        .bind(&task.0)
        .bind(last_entry_id)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Raw `task_events` rows across `tasks`, optionally bounded by `since_ms` (inclusive) and
    /// `kinds` (`task_events.field`), ordered by `hlc ASC, id ASC`.
    pub async fn events_for_tasks(
        &self,
        tasks: &[TaskId],
        since_ms: Option<u64>,
        kinds: Option<&[String]>,
    ) -> anyhow::Result<Vec<StoredTaskEvent>> {
        if tasks.is_empty() || kinds.is_some_and(|k| k.is_empty()) {
            return Ok(Vec::new());
        }
        let ids_json =
            serde_json::to_string(&tasks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>())?;
        let kinds_json = kinds.map(serde_json::to_string).transpose()?;
        type R = (String, i64, String, String, Option<String>, Option<String>);
        let rows: Vec<R> = sqlx::query_as(
            "SELECT task, at_ms, actor, field, before, after FROM task_events \
             WHERE task IN (SELECT value FROM json_each(?1)) \
               AND (?2 IS NULL OR at_ms >= ?2) \
               AND (?3 IS NULL OR field IN (SELECT value FROM json_each(?3))) \
             ORDER BY hlc ASC, id ASC",
        )
        .bind(ids_json)
        .bind(since_ms.map(|v| v as i64))
        .bind(kinds_json)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(task, at_ms, actor, field, before, after)| StoredTaskEvent {
                    task: TaskId(task),
                    at_ms: at_ms as u64,
                    actor,
                    field,
                    before,
                    after,
                },
            )
            .collect())
    }

    /// Raw `task_thread_entries` rows (`comment` and `note`) across `tasks`, optionally bounded
    /// by `since_ms` (inclusive), ordered by `at_ms ASC, id ASC`.
    pub async fn comment_thread_entries_for_tasks(
        &self,
        tasks: &[TaskId],
        since_ms: Option<u64>,
    ) -> anyhow::Result<Vec<StoredThreadEntry>> {
        if tasks.is_empty() {
            return Ok(Vec::new());
        }
        let ids_json =
            serde_json::to_string(&tasks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>())?;
        type R = (String, i64, String, String, String);
        let rows: Vec<R> = sqlx::query_as(
            "SELECT task, at_ms, actor, kind, text FROM task_thread_entries \
             WHERE task IN (SELECT value FROM json_each(?1)) \
               AND kind IN ('comment', 'note') \
               AND (?2 IS NULL OR at_ms >= ?2) \
             ORDER BY at_ms ASC, id ASC",
        )
        .bind(ids_json)
        .bind(since_ms.map(|v| v as i64))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(task, at_ms, actor, kind, text)| StoredThreadEntry {
                task: TaskId(task),
                at_ms: at_ms as u64,
                actor,
                kind,
                text,
            })
            .collect())
    }

    /// Minimal metadata for up to the most recent [`DONE_PEER_CAP`] `done` tasks
    /// owned by each of `owners`, in one batched query (indexed by
    /// `tasks_owner_state(owner, state)`). Used for per-owner cost-flag medians.
    pub async fn done_tasks_for_owners(
        &self,
        owners: &[Owner],
    ) -> anyhow::Result<Vec<DonePeerSummary>> {
        if owners.is_empty() {
            return Ok(Vec::new());
        }
        let mut owner_strs: Vec<String> = owners.iter().map(ToString::to_string).collect();
        owner_strs.sort_unstable();
        owner_strs.dedup();
        let owners_json = serde_json::to_string(&owner_strs)?;
        type R = (String, String, Option<String>, i64, i64);
        let rows: Vec<R> = sqlx::query_as(
            "SELECT id, owner, checkout_json, created_ms, updated_ms FROM ( \
                 SELECT id, owner, checkout_json, created_ms, updated_ms, \
                        ROW_NUMBER() OVER (PARTITION BY owner ORDER BY updated_ms DESC, id DESC) AS rn \
                 FROM tasks \
                 WHERE state = 'done' AND owner IN (SELECT value FROM json_each(?1)) \
             ) WHERE rn <= ?2",
        )
        .bind(owners_json)
        .bind(DONE_PEER_CAP as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, owner, checkout_json, created_ms, updated_ms)| DonePeerSummary {
                    id: TaskId(id),
                    owner: owner.parse().unwrap_or(Owner::User),
                    checkout: checkout_json.and_then(|c| serde_json::from_str::<Checkout>(&c).ok()),
                    created_ms: created_ms as u64,
                    updated_ms: updated_ms as u64,
                },
            )
            .collect())
    }

    /// Checkout-lifecycle events (`checkout`, `state`, `owner`) across `tasks`, ordered
    /// causally (`hlc ASC, id ASC`), grouped by task id in one batched query.
    pub async fn checkout_lifecycle_events(
        &self,
        tasks: &[TaskId],
    ) -> anyhow::Result<HashMap<TaskId, Vec<CheckoutLifecycleEvent>>> {
        if tasks.is_empty() {
            return Ok(HashMap::new());
        }
        let mut ids: Vec<&str> = tasks.iter().map(|t| t.0.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        let ids_json = serde_json::to_string(&ids)?;
        type R = (
            String,
            i64,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<R> = sqlx::query_as(
            "SELECT task, at_ms, session, field, before, after FROM task_events \
             WHERE task IN (SELECT value FROM json_each(?1)) \
               AND field IN ('checkout', 'state', 'owner') \
             ORDER BY task, hlc ASC, id ASC",
        )
        .bind(ids_json)
        .fetch_all(&self.pool)
        .await?;
        let mut out: HashMap<TaskId, Vec<CheckoutLifecycleEvent>> = HashMap::new();
        for (task, at_ms, session, field, before, after) in rows {
            out.entry(TaskId(task))
                .or_default()
                .push(CheckoutLifecycleEvent {
                    at_ms: at_ms as u64,
                    session,
                    field,
                    before,
                    after,
                });
        }
        Ok(out)
    }

    // ---- items & item_events -----------------------------------------------

    /// Insert or update an item row (UPSERT so `replica::attach` captures only changed columns).
    pub async fn put_item(&self, item: &StoredItem) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        let prev_hlc_text: Option<String> =
            sqlx::query_scalar("SELECT hlc FROM items WHERE id = ?")
                .bind(&item.id.0)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
        let next_hlc = self.stamp_hlc(item.updated_ms, prev_hlc.as_ref());
        let order_json = serde_json::to_string(&item.task_order)?;
        sqlx::query(
            "INSERT INTO items (id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms, hlc) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
             ON CONFLICT(id) DO UPDATE SET \
               key = excluded.key, \
               project = excluded.project, \
               name = excluded.name, \
               outcome = excluded.outcome, \
               owner = excluded.owner, \
               is_upkeep = excluded.is_upkeep, \
               task_order_json = excluded.task_order_json, \
               created_ms = excluded.created_ms, \
               closed_ms = excluded.closed_ms, \
               updated_ms = excluded.updated_ms, \
               hlc = excluded.hlc",
        )
        .bind(&item.id.0)
        .bind(&item.key)
        .bind(&item.project)
        .bind(&item.name)
        .bind(&item.outcome)
        .bind(item.owner.to_string())
        .bind(i64::from(item.is_upkeep))
        .bind(order_json)
        .bind(item.created_ms as i64)
        .bind(item.closed_ms.map(|v| v as i64))
        .bind(item.updated_ms as i64)
        .bind(&next_hlc)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// One stored item row by id.
    pub async fn get_item(&self, id: &ItemId) -> anyhow::Result<Option<StoredItem>> {
        let row: Option<ItemRow> = sqlx::query_as(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items WHERE id = ?",
        )
        .bind(&id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(StoredItem::from))
    }

    /// Every stored item row matching optional `project` / `owner`, project (NULL last) then
    /// non-Upkeep before Upkeep, then oldest first.
    pub async fn list_items(
        &self,
        project: Option<&str>,
        owner: Option<&str>,
    ) -> anyhow::Result<Vec<StoredItem>> {
        let rows: Vec<ItemRow> = sqlx::query_as(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items \
             WHERE (?1 IS NULL OR project = ?1) AND (?2 IS NULL OR owner = ?2) \
             ORDER BY project IS NULL, project, is_upkeep, created_ms, id",
        )
        .bind(project)
        .bind(owner)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(StoredItem::from).collect())
    }

    /// Existing built-in Upkeep item for `project` (`None` = unfiled), if already created.
    ///
    /// When duplicate legacy rows transiently exist before dedup runs, prefers
    /// the deterministic canonical id (`ItemId::upkeep_for(project)`), then the
    /// oldest `(created_ms ASC, id ASC)`.
    pub async fn upkeep_item(&self, project: Option<&str>) -> anyhow::Result<Option<StoredItem>> {
        let canonical = ItemId::upkeep_for(project);
        let row: Option<ItemRow> = sqlx::query_as(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items \
             WHERE is_upkeep = 1 AND project IS ?1 \
             ORDER BY (id = ?2) DESC, created_ms ASC, id ASC LIMIT 1",
        )
        .bind(project)
        .bind(&canonical.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(StoredItem::from))
    }

    /// Atomically return or create the built-in Upkeep item for an already-normalized
    /// `project` (`None` = unfiled) inside a single `BEGIN IMMEDIATE` transaction.
    ///
    /// - If any `is_upkeep = 1` row already exists for `project` (including a
    ///   pre-existing legacy random-id row), returns `(existing, false)` so tasks
    ///   referencing it keep resolving without disruption.
    /// - Otherwise inserts a new row using the deterministic id
    ///   [`ItemId::upkeep_for`] with `ON CONFLICT(id) DO NOTHING`, re-reading on
    ///   conflict so concurrent callers converge on a single row and only the
    ///   creator observes `created = true`.
    pub async fn ensure_upkeep(
        &self,
        project: Option<&str>,
        name: &str,
        outcome: &str,
        now_ms: u64,
    ) -> anyhow::Result<(StoredItem, bool)> {
        let canonical = ItemId::upkeep_for(project);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(existing) = sqlx::query_as::<_, ItemRow>(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items \
             WHERE is_upkeep = 1 AND project IS ?1 \
             ORDER BY (id = ?2) DESC, created_ms ASC, id ASC LIMIT 1",
        )
        .bind(project)
        .bind(&canonical.0)
        .fetch_optional(&mut *tx)
        .await?
        {
            tx.commit().await?;
            return Ok((StoredItem::from(existing), false));
        }

        let item_key = self.mint_item_key_in_tx(&mut tx, project, now_ms).await?;
        let row = StoredItem {
            id: canonical,
            key: Some(item_key),
            project: project.map(str::to_owned),
            name: name.to_owned(),
            outcome: outcome.to_owned(),
            owner: Owner::User,
            is_upkeep: true,
            task_order: Vec::new(),
            created_ms: now_ms,
            closed_ms: None,
            updated_ms: now_ms,
        };
        let next_hlc = self.stamp_hlc(now_ms, None);
        let order_json = serde_json::to_string(&row.task_order)?;
        let res = sqlx::query(
            "INSERT INTO items (id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms, hlc) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(&row.id.0)
        .bind(&row.key)
        .bind(&row.project)
        .bind(&row.name)
        .bind(&row.outcome)
        .bind(row.owner.to_string())
        .bind(1i64)
        .bind(order_json)
        .bind(row.created_ms as i64)
        .bind(Option::<i64>::None)
        .bind(row.updated_ms as i64)
        .bind(&next_hlc)
        .execute(&mut *tx)
        .await?;

        if res.rows_affected() == 1 {
            tx.commit().await?;
            return Ok((row, true));
        }

        let existing: ItemRow = sqlx::query_as(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items WHERE id = ?",
        )
        .bind(&row.id.0)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((StoredItem::from(existing), false))
    }

    /// Deterministically collapse any duplicate per-project `is_upkeep = 1` rows
    /// (for example after syncing two peers that each created legacy random-id
    /// Upkeep rows before the fix) and re-point any tasks or `item_events` that
    /// reference a retired Upkeep id.
    ///
    /// Winner selection is identical on every peer:
    /// 1. Prefer the deterministic canonical id ([`ItemId::upkeep_for`]) if present;
    /// 2. Otherwise the oldest `(created_ms ASC, id ASC)`.
    ///
    /// Returns the total number of rows mutated (deleted duplicate Upkeep rows,
    /// updated winner task orders, re-pointed tasks, and re-pointed item events).
    pub async fn dedup_upkeep_items(&self, now_ms: u64) -> anyhow::Result<usize> {
        let has_work: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM items WHERE is_upkeep = 1
                GROUP BY (project IS NULL), project
                HAVING COUNT(*) > 1
            ) OR EXISTS(
                SELECT 1 FROM items i JOIN upkeep_redirects r ON i.id = r.old_id
                WHERE i.is_upkeep = 1
            ) OR EXISTS(
                SELECT 1 FROM tasks t JOIN upkeep_redirects r ON t.item = r.old_id
            ) OR EXISTS(
                SELECT 1 FROM item_events e
                WHERE e.item IN (SELECT old_id FROM upkeep_redirects)
                   OR e.from_item IN (SELECT old_id FROM upkeep_redirects)
                   OR e.to_item IN (SELECT old_id FROM upkeep_redirects)
            )",
        )
        .fetch_one(&self.pool)
        .await?;
        if !has_work {
            return Ok(0);
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut mutated: usize = 0;

        let upkeeps: Vec<ItemRow> = sqlx::query_as(
            "SELECT id, key, project, name, outcome, owner, is_upkeep, task_order_json, \
             created_ms, closed_ms, updated_ms FROM items WHERE is_upkeep = 1",
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut by_project: std::collections::BTreeMap<Option<String>, Vec<StoredItem>> =
            std::collections::BTreeMap::new();
        for row in upkeeps {
            let item = StoredItem::from(row);
            by_project
                .entry(item.project.clone())
                .or_default()
                .push(item);
        }

        for (project, mut rows) in by_project {
            let canonical = ItemId::upkeep_for(project.as_deref());
            rows.sort_by(|a, b| cmp_upkeep_winner(&canonical, a, b));
            let mut winner = rows.remove(0);
            // Clear any prior outgoing redirect for the surviving winner before
            // inserting loser redirects or rewriting chains to point at it, so
            // a stale `(winner -> loser)` entry can never become `(winner -> winner)`.
            sqlx::query("DELETE FROM upkeep_redirects WHERE old_id = ?1")
                .bind(&winner.id.0)
                .execute(&mut *tx)
                .await?;
            if rows.is_empty() {
                continue;
            }
            let orig_order_len = winner.task_order.len();
            for loser in rows {
                if loser.id == winner.id {
                    continue;
                }
                for tid in loser.task_order {
                    if !winner.task_order.contains(&tid) {
                        winner.task_order.push(tid);
                    }
                }
                sqlx::query(
                    "INSERT OR REPLACE INTO upkeep_redirects (old_id, new_id) VALUES (?1, ?2)",
                )
                .bind(&loser.id.0)
                .bind(&winner.id.0)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE upkeep_redirects SET new_id = ?1 WHERE new_id = ?2 AND old_id <> ?1",
                )
                .bind(&winner.id.0)
                .bind(&loser.id.0)
                .execute(&mut *tx)
                .await?;
                let del = sqlx::query("DELETE FROM items WHERE id = ?")
                    .bind(&loser.id.0)
                    .execute(&mut *tx)
                    .await?;
                mutated += del.rows_affected() as usize;
            }
            if winner.task_order.len() != orig_order_len {
                let prev_hlc_text: Option<String> =
                    sqlx::query_scalar("SELECT hlc FROM items WHERE id = ?")
                        .bind(&winner.id.0)
                        .fetch_optional(&mut *tx)
                        .await?
                        .flatten();
                let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
                let next_hlc = self.stamp_hlc(now_ms, prev_hlc.as_ref());
                let order_json = serde_json::to_string(&winner.task_order)?;
                sqlx::query("UPDATE items SET task_order_json = ?1, hlc = ?2 WHERE id = ?3")
                    .bind(order_json)
                    .bind(&next_hlc)
                    .bind(&winner.id.0)
                    .execute(&mut *tx)
                    .await?;
                mutated += 1;
            }
        }

        let redirects: HashMap<String, String> =
            sqlx::query_as::<_, (String, String)>("SELECT old_id, new_id FROM upkeep_redirects")
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();

        if !redirects.is_empty() {
            let stale_tasks: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT t.id, r.new_id, t.hlc \
                 FROM tasks t JOIN upkeep_redirects r ON t.item = r.old_id",
            )
            .fetch_all(&mut *tx)
            .await?;
            for (task_id, new_item, prev_hlc_text) in stale_tasks {
                let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
                let next_hlc = self.stamp_hlc(now_ms, prev_hlc.as_ref());
                sqlx::query("UPDATE tasks SET item = ?1, hlc = ?2 WHERE id = ?3")
                    .bind(&new_item)
                    .bind(&next_hlc)
                    .bind(&task_id)
                    .execute(&mut *tx)
                    .await?;
                mutated += 1;
            }

            type EventRedirectRow = (
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
            );
            let stale_events: Vec<EventRedirectRow> = sqlx::query_as(
                "SELECT id, item, from_item, to_item, hlc FROM item_events \
                 WHERE item IN (SELECT old_id FROM upkeep_redirects) \
                    OR from_item IN (SELECT old_id FROM upkeep_redirects) \
                    OR to_item IN (SELECT old_id FROM upkeep_redirects)",
            )
            .fetch_all(&mut *tx)
            .await?;
            for (event_id, item, from_item, to_item, prev_hlc_text) in stale_events {
                let new_item = redirects.get(&item).cloned().unwrap_or(item);
                let new_from = from_item.map(|id| redirects.get(&id).cloned().unwrap_or(id));
                let new_to = to_item.map(|id| redirects.get(&id).cloned().unwrap_or(id));
                let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
                let next_hlc = self.stamp_hlc(now_ms, prev_hlc.as_ref());
                sqlx::query(
                    "UPDATE item_events SET item = ?1, from_item = ?2, to_item = ?3, hlc = ?4 \
                     WHERE id = ?5",
                )
                .bind(&new_item)
                .bind(&new_from)
                .bind(&new_to)
                .bind(&next_hlc)
                .bind(&event_id)
                .execute(&mut *tx)
                .await?;
                mutated += 1;
            }
        }

        tx.commit().await?;
        Ok(mutated)
    }

    /// Tasks belonging to `item`, oldest first.
    pub async fn tasks_in_item(&self, item: &ItemId) -> anyhow::Result<Vec<Task>> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM tasks WHERE item = ? ORDER BY created_ms ASC, id ASC"
        )))
        .bind(&item.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Task::from).collect())
    }

    /// Append one item-level event row, stamping uuidv7 `id`, `origin`, and causal `hlc`.
    pub async fn add_item_event(&self, e: &ItemEvent) -> anyhow::Result<ItemEvent> {
        let mut conn = self.pool.acquire().await?;
        let prev_hlc_text: Option<String> =
            sqlx::query_scalar("SELECT MAX(hlc) FROM item_events WHERE item = ?")
                .bind(&e.item.0)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
        let next_hlc = self.stamp_hlc(e.at_ms, prev_hlc.as_ref());
        let origin = self.hlc_origin();
        let id = if e.id.is_empty() {
            uuid::Uuid::now_v7().to_string()
        } else {
            e.id.clone()
        };
        sqlx::query(
            "INSERT INTO item_events (id, item, kind, task, from_item, to_item, actor, at_ms, origin, hlc) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(&id)
        .bind(&e.item.0)
        .bind(&e.kind)
        .bind(e.task.as_ref().map(|t| t.0.as_str()))
        .bind(e.from_item.as_ref().map(|i| i.0.as_str()))
        .bind(e.to_item.as_ref().map(|i| i.0.as_str()))
        .bind(&e.actor)
        .bind(e.at_ms as i64)
        .bind(&origin)
        .bind(&next_hlc)
        .execute(&mut *conn)
        .await?;
        Ok(ItemEvent { id, ..e.clone() })
    }

    /// Item-level events of `item`, ordered by `hlc` ascending (then `id`).
    pub async fn item_events(&self, item: &ItemId) -> anyhow::Result<Vec<ItemEvent>> {
        type R = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i64,
        );
        let rows: Vec<R> = sqlx::query_as(
            "SELECT id, item, kind, task, from_item, to_item, actor, at_ms FROM item_events \
             WHERE item = ? ORDER BY hlc ASC, id ASC",
        )
        .bind(&item.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, item, kind, task, from_item, to_item, actor, at_ms)| ItemEvent {
                    id,
                    item: ItemId(item),
                    kind,
                    task: task.map(TaskId),
                    from_item: from_item.map(ItemId),
                    to_item: to_item.map(ItemId),
                    actor,
                    at_ms: at_ms as u64,
                },
            )
            .collect())
    }
}

/// Total order for selecting the surviving Upkeep item within a project:
/// 1. The deterministic canonical id ([`ItemId::upkeep_for`]) always wins.
/// 2. Otherwise the oldest `(created_ms ASC, id ASC)`.
///
/// Used by [`Store::dedup_upkeep_items`] (called both on [`Store::open`] and
/// during replica convergence) so every peer and every code path agrees on one
/// winner.
fn cmp_upkeep_winner(canonical: &ItemId, a: &StoredItem, b: &StoredItem) -> std::cmp::Ordering {
    (a.id != *canonical)
        .cmp(&(b.id != *canonical))
        .then_with(|| a.created_ms.cmp(&b.created_ms))
        .then_with(|| a.id.cmp(&b.id))
}

/// Raw `items` table row as sqlite returns it.
#[derive(sqlx::FromRow)]
struct ItemRow {
    id: String,
    key: Option<String>,
    project: Option<String>,
    name: String,
    outcome: String,
    owner: String,
    is_upkeep: i64,
    task_order_json: String,
    created_ms: i64,
    closed_ms: Option<i64>,
    updated_ms: i64,
}

/// Persisted fields of one item (before computed status, counts, edges, and tasks are attached).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredItem {
    /// uuidv7.
    pub id: ItemId,
    /// Human-readable project-scoped item key (e.g. `"T-7"`).
    pub key: Option<String>,
    /// Project label (`None` = unfiled).
    pub project: Option<String>,
    /// Short name.
    pub name: String,
    /// One-sentence outcome.
    pub outcome: String,
    /// Owner.
    pub owner: Owner,
    /// Built-in per-project Upkeep item (never closes).
    pub is_upkeep: bool,
    /// Explicit task ordering (task ids).
    pub task_order: Vec<TaskId>,
    /// ms since epoch.
    pub created_ms: u64,
    /// ms since epoch when closed (`None` while open).
    pub closed_ms: Option<u64>,
    /// ms since epoch of last write.
    pub updated_ms: u64,
}

impl From<ItemRow> for StoredItem {
    fn from(r: ItemRow) -> Self {
        Self {
            id: ItemId(r.id),
            key: r.key,
            project: r.project,
            name: r.name,
            outcome: r.outcome,
            owner: r.owner.parse().unwrap_or(Owner::User),
            is_upkeep: r.is_upkeep != 0,
            task_order: serde_json::from_str(&r.task_order_json).unwrap_or_default(),
            created_ms: r.created_ms as u64,
            closed_ms: r.closed_ms.map(|v| v as u64),
            updated_ms: r.updated_ms as u64,
        }
    }
}

/// Maximum number of recent `done` peers fetched per owner for cost-flag medians.
pub const DONE_PEER_CAP: usize = 50;

/// Minimal row of a `done` task needed to compute same-owner cost medians.
#[derive(Clone, Debug)]
pub struct DonePeerSummary {
    /// Task id.
    pub id: TaskId,
    /// Task owner.
    pub owner: Owner,
    /// Current checkout, if any.
    pub checkout: Option<Checkout>,
    /// Creation timestamp (ms since epoch).
    pub created_ms: u64,
    /// Last update timestamp (ms since epoch).
    pub updated_ms: u64,
}

/// One checkout-lifecycle `task_events` row (`checkout`, `state`, or `owner`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutLifecycleEvent {
    /// ms since epoch.
    pub at_ms: u64,
    /// Session column recorded on the event, if any.
    pub session: Option<String>,
    /// Field name (`checkout` | `state` | `owner`).
    pub field: String,
    /// Previous value, if any.
    pub before: Option<String>,
    /// New value, if any.
    pub after: Option<String>,
}

/// One `task_events` row with its owning task id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTaskEvent {
    /// Full task id.
    pub task: TaskId,
    /// ms since epoch.
    pub at_ms: u64,
    /// Actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
    /// Event field (`comment`, `note`, `state`, `owner`, `wake`, `checkout`, …).
    pub field: String,
    /// Previous value, if any.
    pub before: Option<String>,
    /// New value (or 80-char snippet for comments/notes), if any.
    pub after: Option<String>,
}

/// One `task_thread_entries` row carrying full comment/note text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredThreadEntry {
    /// Full task id.
    pub task: TaskId,
    /// ms since epoch.
    pub at_ms: u64,
    /// Actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
    /// `comment` or `note`.
    pub kind: String,
    /// Full unclipped raw markdown text.
    pub text: String,
}

#[cfg(test)]
mod tests {
    /// 67 2.5: the stamp parses as a `replica::Hlc` (so the replica keeps it) and
    /// two stamps in one millisecond stay ordered by the counter.
    #[test]
    fn hlc_text_round_trips_through_replica() {
        let a = super::hlc(1_700_000_000_000);
        let b = super::hlc(1_700_000_000_000);
        let pa = replica::Hlc::parse(&a).expect("parseable");
        let pb = replica::Hlc::parse(&b).expect("parseable");
        assert_eq!(pa.to_text(), a);
        assert!(pa < pb, "{a} < {b}");
        assert_eq!(pa.origin, pb.origin);
    }

    /// 99 WRITE-CAP-LINE: migration 0006 gives `write_budget` an `at_ms`, and
    /// `budget_used` counts a row inside the window but not outside it.
    #[tokio::test]
    async fn write_budget_at_ms_is_windowed() {
        let dir = tempfile::tempdir().unwrap();
        let s = super::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        sqlx::query("INSERT INTO write_budget (session, task, at_ms) VALUES ('s', 't', 1000)")
            .execute(&s.pool)
            .await
            .unwrap();
        assert_eq!(s.budget_used("s", 1500, 1000).await.unwrap(), 1);
        assert_eq!(s.budget_used("s", 2001, 1000).await.unwrap(), 0);
        assert_eq!(
            s.budget_used("s", 2001, 0).await.unwrap(),
            1,
            "0 = lifetime"
        );
        let c = s
            .budget_write("s", &super::TaskId("u".into()), 1, 2001, 1000)
            .await
            .unwrap();
        assert_eq!(
            c,
            super::WriteCharge {
                allowed: true,
                used: 1
            },
            "old row pruned"
        );
    }

    /// Migration 0014 preserves pre-existing `task_events` rows with valid
    /// uuidv7 ids and sortable HLCs, preserves `activity_cursor.last_event`,
    /// distinguishes local vs peer `created_here`, and ensures the local
    /// `activity` tail sees peer-arrived events once (even with an older HLC).
    #[tokio::test]
    async fn migration_0014_preserves_rows_and_activity_tail_sees_peer_events_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.sqlite");

        // Create a pre-0014 database by applying migrations 1..=13 directly.
        let opts = super::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let raw_pool = super::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&raw_pool)
        .await
        .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        for m in migrator.iter().filter(|m| m.version < 14) {
            sqlx::raw_sql(m.sql.clone())
                .execute(&raw_pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                 VALUES (?, ?, 1, ?, 0)",
            )
            .bind(m.version)
            .bind(&*m.description)
            .bind(&*m.checksum)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Seed 3 pre-existing rows (two sharing at_ms = 1_700_000_000_000) and
        // an activity cursor that already processed rows 1 and 2 (leaving row 3 untailed).
        let legacy_task = super::TaskId::new();
        sqlx::query(
            "INSERT INTO task_events (id, task, at_ms, actor, session, field, before, after) VALUES
                (1, ?1, 1700000000000, 'user', NULL, 'created', NULL, 'owner user'),
                (2, ?1, 1700000000000, 'agent:ops', 's1', 'state', 'todo', 'doing'),
                (3, ?1, 1700000005000, 'agent:ops', 's1', 'comment', NULL, 'untailled before 0014')",
        )
        .bind(&legacy_task.0)
        .execute(&raw_pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO activity_cursor (id, last_event) VALUES (1, 2)")
            .execute(&raw_pool)
            .await
            .unwrap();
        raw_pool.close().await;

        // Opening Store runs migration 0014.
        let store = super::Store::open(&path)
            .await
            .unwrap()
            .with_hlc_origin("engine-a");

        // All 3 pre-existing rows are preserved in exact original order.
        let events = store.events(&legacy_task).await.unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].field, "created");
        assert_eq!(events[0].actor, "user");
        assert_eq!(events[1].field, "state");
        assert_eq!(events[1].actor, "agent:ops");
        assert_eq!(events[1].before.as_deref(), Some("todo"));
        assert_eq!(events[1].after.as_deref(), Some("doing"));
        assert_eq!(events[2].field, "comment");
        assert_eq!(events[2].after.as_deref(), Some("untailled before 0014"));

        // Every migrated row has a valid RFC 9562 uuidv7 id, valid ascending HLC, and origin NULL.
        let raw_rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT id, origin, hlc FROM task_events WHERE task = ? ORDER BY hlc ASC, id ASC",
        )
        .bind(&legacy_task.0)
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(raw_rows.len(), 3);
        for (id, origin, hlc) in &raw_rows {
            let parsed_uuid = uuid::Uuid::parse_str(id).expect("valid uuid");
            assert_eq!(parsed_uuid.get_version_num(), 7, "uuidv7: {id}");
            assert_eq!(origin.as_deref(), None, "pre-0014 origin should be NULL");
            let hlc_str = hlc.as_deref().expect("migrated hlc");
            assert!(
                replica::Hlc::parse(hlc_str).is_some(),
                "valid hlc: {hlc_str}"
            );
        }
        assert!(raw_rows[0].2 < raw_rows[1].2);
        assert!(raw_rows[1].2 < raw_rows[2].2);

        // Activity cursor preserved: first tail_once sees only row 3, then nothing.
        let tailed = crate::activity::tail_once(store.pool()).await.unwrap();
        assert_eq!(tailed.len(), 1);
        assert_eq!(tailed[0].kind, crate::activity::ActivityKind::TaskCommented);
        assert_eq!(tailed[0].actor, "agent:ops");
        assert!(
            crate::activity::tail_once(store.pool())
                .await
                .unwrap()
                .is_empty()
        );

        // Simulate a peer-replicated event arriving with an OLDER timestamp & HLC
        // (e.g. after a partition heals) — replica inserts directly into `task_events`.
        let peer_event_id = uuid::Uuid::now_v7().to_string();
        let older_peer_hlc = replica::Hlc {
            wall_ms: 1_699_999_999_000,
            counter: 0,
            origin: replica::PeerId("engine-b".into()),
        }
        .to_text();
        sqlx::query(
            "INSERT INTO task_events (id, task, at_ms, actor, session, field, before, after, origin, hlc)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&peer_event_id)
        .bind(&legacy_task.0)
        .bind(1_699_999_999_000_i64)
        .bind("agent:peer")
        .bind(Option::<String>::None)
        .bind("comment")
        .bind(Option::<String>::None)
        .bind(Some("arrived from peer"))
        .bind(Some("engine-b"))
        .bind(&older_peer_hlc)
        .execute(store.pool())
        .await
        .unwrap();

        // HLC ordering puts the older peer event first in `store.events`, with original actor.
        let ordered = store.events(&legacy_task).await.unwrap();
        assert_eq!(ordered.len(), 4);
        assert_eq!(ordered[0].actor, "agent:peer");
        assert_eq!(ordered[0].after.as_deref(), Some("arrived from peer"));

        // Local activity tail still sees the late-arriving peer event exactly once.
        let peer_tail = crate::activity::tail_once(store.pool()).await.unwrap();
        assert_eq!(peer_tail.len(), 1);
        assert_eq!(
            peer_tail[0].kind,
            crate::activity::ActivityKind::TaskCommented
        );
        assert_eq!(peer_tail[0].actor, "agent:peer");
        assert!(
            crate::activity::tail_once(store.pool())
                .await
                .unwrap()
                .is_empty(),
            "peer event must not be tailed more than once"
        );

        // `created_here` includes pre-0014 local tasks (origin NULL) and excludes peer-created ones.
        let peer_task = super::TaskId::new();
        let peer_created_id = uuid::Uuid::now_v7().to_string();
        let peer_created_hlc = replica::Hlc {
            wall_ms: 1_700_000_010_000,
            counter: 0,
            origin: replica::PeerId("engine-b".into()),
        }
        .to_text();
        sqlx::query(
            "INSERT INTO task_events (id, task, at_ms, actor, session, field, before, after, origin, hlc)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&peer_created_id)
        .bind(&peer_task.0)
        .bind(1_700_000_010_000_i64)
        .bind("agent:peer")
        .bind(Option::<String>::None)
        .bind("created")
        .bind(Option::<String>::None)
        .bind(Some("owner user"))
        .bind(Some("engine-b"))
        .bind(&peer_created_hlc)
        .execute(store.pool())
        .await
        .unwrap();

        let created = store.created_here(0, "engine-a").await.unwrap();
        assert!(created.contains(&legacy_task.0));
        assert!(!created.contains(&peer_task.0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn raise_coalescing_is_atomic_under_concurrency() {
        let dir = tempfile::tempdir().unwrap();
        let s = super::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        // 1. Absorbable chatter (`Comment`, `Mention`) + one lifecycle wake (`Assigned`)
        //    coalesce atomically into a single `Assigned` row with summed count 16.
        let tid = super::TaskId("t-concurrent".into());
        let reasons = [
            super::WakeReason::Comment,
            super::WakeReason::Mention,
            super::WakeReason::Comment,
            super::WakeReason::Assigned,
        ];
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(16));
        let mut handles = Vec::with_capacity(16);
        for i in 0..16u64 {
            let store = s.clone();
            let tid = tid.clone();
            let barrier = barrier.clone();
            let reason = reasons[(i as usize) % reasons.len()];
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                store.raise("ops", Some(&tid), reason, 1_000 + i).await
            }));
        }
        for h in handles {
            h.await.unwrap().expect("concurrent raise must succeed");
        }
        let matching: Vec<_> = s
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.agent == "ops" && w.task.as_ref() == Some(&tid))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "expected exactly one coalesced wake row, got: {matching:?}"
        );
        assert_eq!(
            matching[0].count, 16,
            "expected summed count == 16, got: {:?}",
            matching[0]
        );
        assert_eq!(
            matching[0].reason,
            super::WakeReason::Assigned,
            "expected highest-priority reason Assigned, got: {:?}",
            matching[0]
        );

        // 2. Distinct lifecycle wakes (`Answer`, `Assigned`) are preserved separately
        //    while absorbing concurrent `Comment` / `Mention` raises with no lost counts.
        let tid2 = super::TaskId("t-concurrent-distinct".into());
        let distinct_reasons = [
            super::WakeReason::Comment,
            super::WakeReason::Mention,
            super::WakeReason::Answer,
            super::WakeReason::Assigned,
        ];
        let barrier2 = std::sync::Arc::new(tokio::sync::Barrier::new(16));
        let mut handles2 = Vec::with_capacity(16);
        for i in 0..16u64 {
            let store = s.clone();
            let tid = tid2.clone();
            let barrier = barrier2.clone();
            let reason = distinct_reasons[(i as usize) % distinct_reasons.len()];
            handles2.push(tokio::spawn(async move {
                barrier.wait().await;
                store.raise("ops", Some(&tid), reason, 2_000 + i).await
            }));
        }
        for h in handles2 {
            h.await.unwrap().expect("concurrent raise must succeed");
        }
        let matching2: Vec<_> = s
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.agent == "ops" && w.task.as_ref() == Some(&tid2))
            .collect();
        assert_eq!(
            matching2.len(),
            2,
            "distinct lifecycle wakes Answer and Assigned must both survive: {matching2:?}"
        );
        assert!(
            matching2
                .iter()
                .any(|w| w.reason == super::WakeReason::Assigned)
        );
        assert!(
            matching2
                .iter()
                .any(|w| w.reason == super::WakeReason::Answer)
        );
        assert_eq!(
            matching2.iter().map(|w| w.count).sum::<u32>(),
            16,
            "expected total summed count == 16, got: {matching2:?}"
        );
    }

    #[tokio::test]
    async fn anomaly_wake_body_and_stale_doing_query() {
        let dir = tempfile::tempdir().unwrap();
        let s = super::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        let w = s
            .raise_with_body(
                "eng-lead",
                None,
                super::WakeReason::Anomaly,
                Some("eng-lead||anomaly|looper|spawns"),
                Some("rule: spawns, value: 12, threshold: 10"),
                10_000,
            )
            .await
            .unwrap();
        assert_eq!(w.reason, super::WakeReason::Anomaly);
        assert_eq!(w.reason.as_str(), "anomaly");
        assert_eq!(
            w.body.as_deref(),
            Some("rule: spawns, value: 12, threshold: 10")
        );
        let loaded = s.wakes().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].reason, super::WakeReason::Anomaly);
        assert_eq!(loaded[0].body, w.body);

        // Stale doing check: one stale doing task (3h+ old), one fresh doing task, one todo task.
        let t0 = 100_000_000_u64;
        let stale_ms = 3 * 60 * 60 * 1000;
        let mk = |id: &str, state: super::TaskState, progress_at_ms: u64| super::Task {
            id: super::TaskId(id.into()),
            key: None,
            title: id.into(),
            brief: String::new(),
            owner: super::Owner::Agent("backend-b".into()),
            state,
            reviewer: None,
            blockers: vec![],
            resolved_blockers: vec![],
            blocks: vec![],
            parent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            thread: None,
            checkout: Some(super::Checkout {
                session: format!("sess-{id}"),
                engine: "local".into(),
                epoch: 1,
                progress_at_ms,
                orphaned: false,
                taken: false,
            }),
            schedule: None,
            created_by: "user".into(),
            created_ms: t0,
            updated_ms: t0,
            no_progress_count: 0,
            next_wake_after_ms: None,
            done_when: None,
            attachments: vec![],
            priority: super::Priority::Medium,
            home: None,
            cost: None,
            cost_flag: None,
            accent: None,
            item: None,
            graph: None,
            stage: None,
            params: Default::default(),
            assign: Default::default(),
            rounds: Default::default(),
            tree: None,
        };
        let t_stale = mk("t-stale", super::TaskState::Doing, t0);
        let t_fresh = mk("t-fresh", super::TaskState::Doing, t0 + stale_ms - 1_000);
        let t_todo = mk("t-todo", super::TaskState::Todo, t0);
        s.put(&t_stale).await.unwrap();
        s.put(&t_fresh).await.unwrap();
        s.put(&t_todo).await.unwrap();

        let res = s
            .stale_doing(t0 + stale_ms + 1_000, stale_ms)
            .await
            .unwrap();
        let list = res.get("backend-b").expect("backend-b stale list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id.0, "t-stale");
        assert_eq!(list[0].session.as_deref(), Some("sess-t-stale"));

        // Adding a recent event on t-stale clears it from stale_doing.
        s.add_event(
            &t_stale.id,
            &super::TaskEvent {
                at_ms: t0 + stale_ms,
                actor: "agent:backend-b".into(),
                session: Some("sess-t-stale".into()),
                field: "note".into(),
                before: None,
                after: Some("progress".into()),
            },
        )
        .await
        .unwrap();
        let res2 = s
            .stale_doing(t0 + stale_ms + 1_000, stale_ms)
            .await
            .unwrap();
        assert!(
            res2.is_empty(),
            "recent event must clear stale_doing: {res2:?}"
        );
    }

    /// Migration 0017 collapses pre-existing duplicate per-project Upkeep rows
    /// (both named projects and `project IS NULL`), re-points `tasks.item` and
    /// `item_events` from losers to the oldest winner, deletes the losers, and
    /// subsequent `ensure_upkeep` keeps using the surviving legacy winner.
    #[tokio::test]
    async fn migration_0017_dedups_preexisting_upkeep_rows_and_repoints_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.sqlite");

        // Create a pre-0017 database by applying migrations 1..=16 directly.
        let opts = super::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let raw_pool = super::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&raw_pool)
        .await
        .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        for m in migrator.iter().filter(|m| m.version < 17) {
            sqlx::raw_sql(m.sql.clone())
                .execute(&raw_pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                 VALUES (?, ?, 1, ?, 0)",
            )
            .bind(m.version)
            .bind(&*m.description)
            .bind(&*m.checksum)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Seed duplicate random-id Upkeep rows for "theuth" and for unfiled (NULL),
        // plus one regular non-Upkeep item in "theuth".
        let winner_id = super::ItemId::new();
        let loser_id = super::ItemId::new();
        let regular_id = super::ItemId::new();
        let null_winner_id = super::ItemId::new();
        let null_loser_id = super::ItemId::new();

        for (id, proj, name, is_upkeep, created_ms) in [
            (&winner_id.0, Some("theuth"), "Upkeep", 1i64, 1_000i64),
            (&loser_id.0, Some("theuth"), "Upkeep", 1i64, 2_000i64),
            (&regular_id.0, Some("theuth"), "Feature X", 0i64, 1_500i64),
            (&null_winner_id.0, None, "Upkeep", 1i64, 1_000i64),
            (&null_loser_id.0, None, "Upkeep", 1i64, 3_000i64),
        ] {
            sqlx::query(
                "INSERT INTO items (id, project, name, outcome, owner, is_upkeep, task_order_json, \
                 created_ms, closed_ms, updated_ms) \
                 VALUES (?1, ?2, ?3, '', 'user', ?4, '[]', ?5, NULL, ?5)",
            )
            .bind(id)
            .bind(proj)
            .bind(name)
            .bind(is_upkeep)
            .bind(created_ms)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Seed tasks pointing to winner, loser, regular item, and unfiled loser.
        let t_win = super::TaskId::new();
        let t_lose = super::TaskId::new();
        let t_reg = super::TaskId::new();
        let t_null_lose = super::TaskId::new();
        for (tid, proj, item_id) in [
            (&t_win.0, Some("theuth"), &winner_id.0),
            (&t_lose.0, Some("theuth"), &loser_id.0),
            (&t_reg.0, Some("theuth"), &regular_id.0),
            (&t_null_lose.0, None, &null_loser_id.0),
        ] {
            sqlx::query(
                "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, project, \
                 external_json, created_by, created_ms, updated_ms, item) \
                 VALUES (?1, 't', '', 'user', 'todo', '[]', ?2, '[]', 'user', 1000, 1000, ?3)",
            )
            .bind(tid)
            .bind(proj)
            .bind(item_id)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Seed an item_event referencing the loser Upkeep item.
        sqlx::query(
            "INSERT INTO item_events (id, item, kind, task, from_item, to_item, actor, at_ms) \
             VALUES ('ev1', ?1, 'task_moved', ?2, ?3, ?1, 'user', 2000)",
        )
        .bind(&loser_id.0)
        .bind(&t_lose.0)
        .bind(&regular_id.0)
        .execute(&raw_pool)
        .await
        .unwrap();

        raw_pool.close().await;

        // Opening Store runs migration 0017_upkeep_dedup.sql.
        let store = super::Store::open(&path).await.unwrap();

        // Exactly one Upkeep item remains for "theuth" and one for unfiled; regular item kept.
        let theuth_items = store.list_items(Some("theuth"), None).await.unwrap();
        let theuth_upkeeps: Vec<_> = theuth_items.iter().filter(|i| i.is_upkeep).collect();
        assert_eq!(
            theuth_upkeeps.len(),
            1,
            "expected 1 upkeep: {theuth_items:?}"
        );
        assert_eq!(theuth_upkeeps[0].id, winner_id);
        assert!(theuth_items.iter().any(|i| i.id == regular_id));
        assert!(store.get_item(&loser_id).await.unwrap().is_none());

        let all_items = store.list_items(None, None).await.unwrap();
        let null_upkeeps: Vec<_> = all_items
            .iter()
            .filter(|i| i.is_upkeep && i.project.is_none())
            .collect();
        assert_eq!(null_upkeeps.len(), 1);
        assert_eq!(null_upkeeps[0].id, null_winner_id);
        assert!(store.get_item(&null_loser_id).await.unwrap().is_none());

        // Every task resolves to the surviving winner item (zero data loss).
        assert_eq!(
            store.get(&t_win).await.unwrap().unwrap().item.as_ref(),
            Some(&winner_id)
        );
        assert_eq!(
            store.get(&t_lose).await.unwrap().unwrap().item.as_ref(),
            Some(&winner_id)
        );
        assert_eq!(
            store.get(&t_reg).await.unwrap().unwrap().item.as_ref(),
            Some(&regular_id)
        );
        assert_eq!(
            store
                .get(&t_null_lose)
                .await
                .unwrap()
                .unwrap()
                .item
                .as_ref(),
            Some(&null_winner_id)
        );

        // Item event was re-pointed to the winner.
        let evs = store.item_events(&winner_id).await.unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].item, winner_id);
        assert_eq!(evs[0].to_item.as_ref(), Some(&winner_id));

        // Subsequent ensure_upkeep keeps returning the surviving pre-existing random-id winner.
        let (ensured, created) = store
            .ensure_upkeep(Some("theuth"), "Upkeep", "outcome", 5_000)
            .await
            .unwrap();
        assert!(!created);
        assert_eq!(ensured.id, winner_id);
        assert_eq!(
            store
                .list_items(Some("theuth"), None)
                .await
                .unwrap()
                .iter()
                .filter(|i| i.is_upkeep)
                .count(),
            1
        );
    }

    /// B1 regression: opening a pre-0017 DB seeded with an OLDER legacy random-id
    /// Upkeep `L` and a NEWER canonical `C = ItemId::upkeep_for(project)` must
    /// keep `C` (canonical-first, matching `dedup_upkeep_items`), merge
    /// `task_order`, re-point both tasks to `C`, record `L -> C` in
    /// `upkeep_redirects`, and leave no `old_id = C` or `old_id = new_id` rows.
    #[tokio::test]
    async fn open_dedup_prefers_newer_canonical_over_older_legacy_upkeep() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.sqlite");

        // Build a pre-0017 DB (migrations 1..=16 only).
        let opts = super::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let raw_pool = super::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&raw_pool)
        .await
        .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        for m in migrator.iter().filter(|m| m.version < 17) {
            sqlx::raw_sql(m.sql.clone())
                .execute(&raw_pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                 VALUES (?, ?, 1, ?, 0)",
            )
            .bind(m.version)
            .bind(&*m.description)
            .bind(&*m.checksum)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        let proj = "theuth";
        let legacy_id = super::ItemId::new();
        let canon_id = super::ItemId::upkeep_for(Some(proj));
        assert_ne!(legacy_id, canon_id);

        let t_legacy = super::TaskId::new();
        let t_canon = super::TaskId::new();

        // Older legacy L (created_ms = 1_000) + newer canonical C (created_ms = 5_000).
        for (id, created_ms, order_json) in [
            (
                &legacy_id.0,
                1_000i64,
                serde_json::to_string(&vec![&t_legacy]).unwrap(),
            ),
            (
                &canon_id.0,
                5_000i64,
                serde_json::to_string(&vec![&t_canon]).unwrap(),
            ),
        ] {
            sqlx::query(
                "INSERT INTO items (id, project, name, outcome, owner, is_upkeep, task_order_json, \
                 created_ms, closed_ms, updated_ms) \
                 VALUES (?1, ?2, 'Upkeep', '', 'user', 1, ?3, ?4, NULL, ?4)",
            )
            .bind(id)
            .bind(proj)
            .bind(order_json)
            .bind(created_ms)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        for (tid, item_id) in [(&t_legacy.0, &legacy_id.0), (&t_canon.0, &canon_id.0)] {
            sqlx::query(
                "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, project, \
                 external_json, created_by, created_ms, updated_ms, item) \
                 VALUES (?1, 't', '', 'user', 'todo', '[]', ?2, '[]', 'user', 1000, 1000, ?3)",
            )
            .bind(tid)
            .bind(proj)
            .bind(item_id)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        raw_pool.close().await;

        // Opening Store runs migration 0017 + Rust startup dedup.
        let store = super::Store::open(&path).await.unwrap();

        let items = store.list_items(Some(proj), None).await.unwrap();
        let upkeeps: Vec<_> = items.iter().filter(|i| i.is_upkeep).collect();
        assert_eq!(upkeeps.len(), 1, "expected 1 upkeep, got {items:?}");
        assert_eq!(
            upkeeps[0].id, canon_id,
            "canonical Upkeep C must survive over older legacy L"
        );
        assert!(store.get_item(&legacy_id).await.unwrap().is_none());
        assert!(
            upkeeps[0].task_order.contains(&t_canon) && upkeeps[0].task_order.contains(&t_legacy),
            "expected merged task_order on winner C, got {:?}",
            upkeeps[0].task_order
        );

        // Both tasks point to C.
        assert_eq!(
            store.get(&t_legacy).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );
        assert_eq!(
            store.get(&t_canon).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );

        // Redirect table has L -> C, no old_id = C rows, and no self-redirects.
        let redirects: Vec<(String, String)> =
            sqlx::query_as("SELECT old_id, new_id FROM upkeep_redirects")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert_eq!(
            redirects,
            vec![(legacy_id.0.clone(), canon_id.0.clone())],
            "expected exact redirect L -> C, got {redirects:?}"
        );
        assert!(
            !redirects.iter().any(|(old, _)| old == &canon_id.0),
            "must have no old_id = C rows: {redirects:?}"
        );
        assert!(
            !redirects.iter().any(|(old, new)| old == new),
            "must have no self-redirect rows: {redirects:?}"
        );
    }

    /// B2 regression: seeding a prior `(winner -> loser)` redirect before
    /// running `dedup_upkeep_items` must clear `old_id = winner` without
    /// creating a `(winner -> winner)` self-redirect, and a second dedup pass
    /// must be a no-op (`Ok(0)`).
    #[tokio::test]
    async fn dedup_upkeep_clears_prior_winner_redirect_without_self_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();

        let proj = "proj-b2";
        let legacy_id = super::ItemId::new();
        let canon_id = super::ItemId::upkeep_for(Some(proj));
        let older_retired = super::ItemId::new();
        assert_ne!(legacy_id, canon_id);

        for (id, created_ms) in [(&legacy_id, 1_000u64), (&canon_id, 5_000u64)] {
            store
                .put_item(&super::StoredItem {
                    id: id.clone(),
                    key: None,
                    project: Some(proj.to_owned()),
                    name: "Upkeep".into(),
                    outcome: String::new(),
                    owner: super::Owner::User,
                    is_upkeep: true,
                    task_order: Vec::new(),
                    created_ms,
                    closed_ms: None,
                    updated_ms: created_ms,
                })
                .await
                .unwrap();
        }

        let t_canon = super::TaskId::new();
        let t_legacy = super::TaskId::new();
        for (tid, item_id) in [(&t_canon, &canon_id), (&t_legacy, &legacy_id)] {
            sqlx::query(
                "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, project, \
                 external_json, created_by, created_ms, updated_ms, item) \
                 VALUES (?1, 't', '', 'user', 'todo', '[]', ?2, '[]', 'user', 1000, 1000, ?3)",
            )
            .bind(&tid.0)
            .bind(proj)
            .bind(&item_id.0)
            .execute(store.pool())
            .await
            .unwrap();
        }

        // Seed a prior reversed redirect `(winner -> loser)` plus a chained
        // redirect `(older_retired -> loser)`.
        sqlx::query("INSERT INTO upkeep_redirects (old_id, new_id) VALUES (?1, ?2)")
            .bind(&canon_id.0)
            .bind(&legacy_id.0)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO upkeep_redirects (old_id, new_id) VALUES (?1, ?2)")
            .bind(&older_retired.0)
            .bind(&legacy_id.0)
            .execute(store.pool())
            .await
            .unwrap();

        let first = store.dedup_upkeep_items(6_000).await.unwrap();
        assert!(first > 0, "first dedup pass must collapse loser");

        assert!(store.get_item(&canon_id).await.unwrap().is_some());
        assert!(store.get_item(&legacy_id).await.unwrap().is_none());
        assert_eq!(
            store.get(&t_canon).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );
        assert_eq!(
            store.get(&t_legacy).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );

        let redirects: Vec<(String, String)> =
            sqlx::query_as("SELECT old_id, new_id FROM upkeep_redirects ORDER BY old_id")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert!(
            !redirects.iter().any(|(old, new)| old == new),
            "must have no self-redirect rows: {redirects:?}"
        );
        assert!(
            !redirects.iter().any(|(old, _)| old == &canon_id.0),
            "must have no old_id = winner rows: {redirects:?}"
        );
        assert!(
            redirects
                .iter()
                .any(|(old, new)| old == &legacy_id.0 && new == &canon_id.0),
            "expected L -> C redirect: {redirects:?}"
        );
        assert!(
            redirects
                .iter()
                .any(|(old, new)| old == &older_retired.0 && new == &canon_id.0),
            "expected flattened chain older_retired -> C: {redirects:?}"
        );

        // Second pass must be a complete no-op.
        let second = store.dedup_upkeep_items(7_000).await.unwrap();
        assert_eq!(second, 0, "second dedup pass must be a no-op");

        // Table CHECK (old_id <> new_id) rejects direct self-redirect inserts.
        let self_insert =
            sqlx::query("INSERT INTO upkeep_redirects (old_id, new_id) VALUES (?1, ?1)")
                .bind(&canon_id.0)
                .execute(store.pool())
                .await;
        assert!(
            self_insert.is_err(),
            "CHECK (old_id <> new_id) must reject self-redirect"
        );
    }

    #[tokio::test]
    async fn has_pending_wake_for_checks_wakes_and_live_task_blockers() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("tasks.sqlite")).await.unwrap();
        let sid = "01900000-0000-7000-8000-000000000001";

        // 1. Nothing pending -> false.
        assert!(!store.has_pending_wake_for(sid, Some("dev")).await.unwrap());

        // 2. A blocked task owned by agent:dev waiting on a live (`doing`) blocker -> true.
        sqlx::query(
            "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, created_by, created_ms, updated_ms) \
             VALUES ('blocker-live', 'Blocker', '', 'agent:ops', 'doing', '[]', 'user', 1, 1)",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, created_by, created_ms, updated_ms) \
             VALUES ('waiter', 'Waiter', '', 'agent:dev', 'blocked', '[\"blocker-live\"]', 'user', 2, 2)",
        )
        .execute(store.pool())
        .await
        .unwrap();
        assert!(store.has_pending_wake_for(sid, Some("dev")).await.unwrap());

        // 3. Once the blocker is `done` (not live), returns false.
        sqlx::query("UPDATE tasks SET state = 'done' WHERE id = 'blocker-live'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(!store.has_pending_wake_for(sid, Some("dev")).await.unwrap());

        // 4. A human `decision:*` blocker does not count as a live automated blocker.
        sqlx::query("UPDATE tasks SET blockers_json = '[\"decision:d1\"]' WHERE id = 'waiter'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(!store.has_pending_wake_for(sid, Some("dev")).await.unwrap());

        // 5. A row in `wakes` for the desk agent -> true.
        sqlx::query(
            "INSERT INTO wakes (id, agent, task, reason, key, created_ms) \
             VALUES ('w1', 'dev', 'waiter', 'assigned', 'dev|waiter|assigned', 3)",
        )
        .execute(store.pool())
        .await
        .unwrap();
        assert!(store.has_pending_wake_for(sid, Some("dev")).await.unwrap());
    }

    #[tokio::test]
    async fn active_checkout_sessions_returns_only_non_orphaned_open_checkouts() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        let active_plain = runtime::SessionId::new();
        let active_prefixed = runtime::SessionId::new();
        let orphaned_sess = runtime::SessionId::new();
        let done_sess = runtime::SessionId::new();

        let mk = |id: &str, state: super::TaskState, session: String, orphaned: bool| super::Task {
            id: super::TaskId(id.into()),
            key: None,
            title: id.into(),
            brief: String::new(),
            owner: super::Owner::Agent("theuth".into()),
            state,
            reviewer: None,
            blockers: vec![],
            resolved_blockers: vec![],
            blocks: vec![],
            parent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            thread: None,
            checkout: Some(super::Checkout {
                session,
                engine: "local".into(),
                epoch: 1,
                progress_at_ms: 1_000,
                orphaned,
                taken: false,
            }),
            schedule: None,
            created_by: "user".into(),
            created_ms: 1_000,
            updated_ms: 1_000,
            no_progress_count: 0,
            next_wake_after_ms: None,
            done_when: None,
            attachments: vec![],
            priority: super::Priority::Medium,
            home: None,
            cost: None,
            cost_flag: None,
            accent: None,
            item: None,
            graph: None,
            stage: None,
            params: Default::default(),
            assign: Default::default(),
            rounds: Default::default(),
            tree: None,
        };

        store
            .put(&mk(
                "t-active",
                super::TaskState::Doing,
                active_plain.to_string(),
                false,
            ))
            .await
            .unwrap();
        store
            .put(&mk(
                "t-prefixed",
                super::TaskState::Doing,
                format!("session:{active_prefixed}"),
                false,
            ))
            .await
            .unwrap();
        store
            .put(&mk(
                "t-orphaned",
                super::TaskState::Doing,
                orphaned_sess.to_string(),
                true,
            ))
            .await
            .unwrap();
        store
            .put(&mk(
                "t-done",
                super::TaskState::Done,
                done_sess.to_string(),
                false,
            ))
            .await
            .unwrap();

        let got = store.active_checkout_sessions().await.unwrap();
        assert_eq!(
            got,
            std::collections::HashSet::from([active_plain, active_prefixed])
        );
    }
}
