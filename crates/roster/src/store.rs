//! `<data_dir>/roster.sqlite`: `agents`, `episodes`, `proposals`, `budget`,
//! `budget_override` (67 §6).

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

use crate::types::{AgentFile, Episode};

/// One pending shared knowledge (`procedure`/`warning`) approval review row in
/// `knowledge_proposals`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeProposalRow {
    /// Concept id (`procedures/foo`).
    pub concept_id: String,
    /// Concept owner (`agent:<name>` or `user`).
    pub owner: String,
    /// Reviewer (`agent:<manager>` or `user`).
    pub reviewer: String,
    /// Review task id filed in `tasks` (or a bare uuid when tasks was down).
    pub task_id: String,
    /// Concept title at proposal time.
    pub title: String,
    /// Concept type (`procedure` or `warning`).
    pub type_: String,
    /// Target visibility (`team` or `shared`).
    pub visibility: String,
    /// ms since epoch when the proposal was filed.
    pub created_ms: u64,
}

/// Handle to `<data_dir>/roster.sqlite`. Cheap to clone.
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
            .pragma("auto_vacuum", "INCREMENTAL")
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("roster", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run migrations")?;
        if let Err(e) =
            platform::startup::ensure_incremental_auto_vacuum(&pool, path, "roster").await
        {
            tracing::warn!("roster: auto_vacuum migration failed: {e:#}; continuing");
        }
        Ok(Self { pool })
    }

    /// The underlying pool (`replica::attach` takes it).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Mirror one parsed file into `agents` (67 §5.1: a hand edit is a record write).
    pub async fn upsert_agent(&self, f: &AgentFile, mtime_ms: u64) -> anyhow::Result<()> {
        let mut fm = serde_json::to_value(f)?;
        if let Some(o) = fm.as_object_mut() {
            o.remove("body");
        }
        sqlx::query(
            "INSERT INTO agents (name, front_matter_json, body, mtime_ms) VALUES (?, ?, ?, ?) \
             ON CONFLICT(name) DO UPDATE SET front_matter_json = excluded.front_matter_json, \
             body = excluded.body, mtime_ms = excluded.mtime_ms",
        )
        .bind(f.name.as_str())
        .bind(fm.to_string())
        .bind(&f.body)
        .bind(mtime_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The file is gone: drop its row.
    pub async fn delete_agent(&self, name: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM agents WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Names with a row (the mirror as of the last reconcile).
    pub async fn agent_names(&self) -> anyhow::Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT name FROM agents ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(|(n,)| n).collect())
    }

    /// Every mirrored agent row as stored in `agents`; rows that no longer parse are skipped.
    pub async fn list_agents(&self) -> anyhow::Result<Vec<AgentFile>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT front_matter_json, body FROM agents ORDER BY name")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(fm, body)| {
                let mut v: serde_json::Value = serde_json::from_str(&fm).ok()?;
                v.as_object_mut()?.insert("body".into(), body.into());
                serde_json::from_value(v).ok()
            })
            .collect())
    }

    /// 182 D8: `engine`'s roster is `files`: rows written where they changed
    /// (each write replicates), rows of agents it no longer has removed.
    pub async fn put_engine_agents(&self, engine: &str, files: &[AgentFile]) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        for f in files {
            let mut fm = serde_json::to_value(f)?;
            if let Some(o) = fm.as_object_mut() {
                o.remove("body");
            }
            sqlx::query(
                "INSERT INTO engine_agents (id, engine, name, file_json) VALUES (?, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET file_json = excluded.file_json \
                 WHERE file_json IS NOT excluded.file_json",
            )
            .bind(format!("{engine}/{}", f.name.as_str()))
            .bind(engine)
            .bind(f.name.as_str())
            .bind(fm.to_string())
            .execute(&mut *tx)
            .await?;
        }
        let keep =
            serde_json::to_string(&files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>())?;
        sqlx::query(
            "DELETE FROM engine_agents WHERE engine = ? AND name NOT IN (SELECT value FROM json_each(?))",
        )
        .bind(engine)
        .bind(keep)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 182 D8: every engine's agents as `(engine, file without body)`, by
    /// name then engine; rows that no longer parse are skipped.
    pub async fn engine_agents(&self) -> anyhow::Result<Vec<(String, AgentFile)>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT engine, file_json FROM engine_agents ORDER BY name, engine")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(e, j)| {
                let mut v: serde_json::Value = serde_json::from_str(&j).ok()?;
                v.as_object_mut()?.insert("body".into(), "".into());
                Some((e, serde_json::from_value(v).ok()?))
            })
            .collect())
    }

    /// 182 D8: the engines whose roster has `name`.
    pub async fn engines_with(&self, name: &str) -> anyhow::Result<Vec<String>> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT engine FROM engine_agents WHERE name = ? ORDER BY engine")
                .bind(name)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(e,)| e).collect())
    }

    /// A desk opened (67 §6.2).
    pub async fn open_episode(
        &self,
        agent: &str,
        session: &str,
        now_ms: u64,
    ) -> anyhow::Result<Episode> {
        let ep = Episode {
            id: uuid::Uuid::now_v7().to_string(),
            agent: agent.to_owned(),
            session: session.to_owned(),
            opened_ms: now_ms,
            closed_ms: None,
            reason: None,
        };
        sqlx::query("INSERT INTO episodes (id, agent, session, opened_ms) VALUES (?, ?, ?, ?)")
            .bind(&ep.id)
            .bind(&ep.agent)
            .bind(&ep.session)
            .bind(ep.opened_ms as i64)
            .execute(&self.pool)
            .await?;
        Ok(ep)
    }

    /// A desk closed: `reason` is `idle | context | thread_end | lease | shutdown | …`.
    pub async fn close_episode(&self, id: &str, now_ms: u64, reason: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE episodes SET closed_ms = ?, reason = ? WHERE id = ?")
            .bind(now_ms as i64)
            .bind(reason)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Episodes still open (the desks of the previous run, at startup).
    pub async fn open_episodes(&self) -> anyhow::Result<Vec<Episode>> {
        let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
            "SELECT id, agent, session, opened_ms FROM episodes WHERE closed_ms IS NULL ORDER BY opened_ms",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, agent, session, opened_ms)| Episode {
                id,
                agent,
                session,
                opened_ms: opened_ms as u64,
                closed_ms: None,
                reason: None,
            })
            .collect())
    }

    /// A pending hire (67 §6.5).
    pub async fn insert_proposal(
        &self,
        name: &str,
        proposed_by: &str,
        approval_id: &str,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO proposals (name, proposed_by, approval_id, created_ms) VALUES (?, ?, ?, ?) \
             ON CONFLICT(name) DO UPDATE SET proposed_by = excluded.proposed_by, \
             approval_id = excluded.approval_id, created_ms = excluded.created_ms",
        )
        .bind(name)
        .bind(proposed_by)
        .bind(approval_id)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Approved or withdrawn: the row's approval id when a row was there.
    pub async fn delete_proposal(&self, name: &str) -> anyhow::Result<Option<String>> {
        let r: Option<(String,)> =
            sqlx::query_as("DELETE FROM proposals WHERE name = ? RETURNING approval_id")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(r.map(|(id,)| id))
    }

    /// Record a pending shared knowledge approval review (replaces any stale row
    /// for the same `concept_id`).
    pub async fn insert_knowledge_proposal(
        &self,
        row: &KnowledgeProposalRow,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO knowledge_proposals \
             (concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(concept_id) DO UPDATE SET \
             owner = excluded.owner, reviewer = excluded.reviewer, task_id = excluded.task_id, \
             title = excluded.title, type_ = excluded.type_, visibility = excluded.visibility, \
             created_ms = excluded.created_ms",
        )
        .bind(&row.concept_id)
        .bind(&row.owner)
        .bind(&row.reviewer)
        .bind(&row.task_id)
        .bind(&row.title)
        .bind(&row.type_)
        .bind(&row.visibility)
        .bind(row.created_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Look up an existing pending knowledge review by `concept_id`.
    pub async fn get_knowledge_proposal(
        &self,
        concept_id: &str,
    ) -> anyhow::Result<Option<KnowledgeProposalRow>> {
        let r: Option<(String, String, String, String, String, String, String, i64)> =
            sqlx::query_as(
                "SELECT concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms \
                 FROM knowledge_proposals WHERE concept_id = ?",
            )
            .bind(concept_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(
            |(concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms)| {
                KnowledgeProposalRow {
                    concept_id,
                    owner,
                    reviewer,
                    task_id,
                    title,
                    type_,
                    visibility,
                    created_ms: created_ms.max(0) as u64,
                }
            },
        ))
    }

    /// Refresh title/type/visibility of an existing pending proposal without
    /// replacing its task or timestamp.
    pub async fn update_knowledge_proposal_meta(
        &self,
        concept_id: &str,
        title: &str,
        type_: &str,
        visibility: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE knowledge_proposals SET title = ?, type_ = ?, visibility = ? \
             WHERE concept_id = ?",
        )
        .bind(title)
        .bind(type_)
        .bind(visibility)
        .bind(concept_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Approved, withdrawn, or deleted: remove the row and return it if present.
    pub async fn delete_knowledge_proposal(
        &self,
        concept_id: &str,
    ) -> anyhow::Result<Option<KnowledgeProposalRow>> {
        let r: Option<(String, String, String, String, String, String, String, i64)> =
            sqlx::query_as(
                "DELETE FROM knowledge_proposals WHERE concept_id = ? \
                 RETURNING concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms",
            )
            .bind(concept_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(
            |(concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms)| {
                KnowledgeProposalRow {
                    concept_id,
                    owner,
                    reviewer,
                    task_id,
                    title,
                    type_,
                    visibility,
                    created_ms: created_ms.max(0) as u64,
                }
            },
        ))
    }

    /// Every pending knowledge review routed to the owner (`reviewer = 'user'`),
    /// oldest first, for [`crate::attention`].
    pub async fn list_owner_knowledge_proposals(
        pool: &SqlitePool,
    ) -> anyhow::Result<Vec<KnowledgeProposalRow>> {
        let rows: Vec<(String, String, String, String, String, String, String, i64)> =
            sqlx::query_as(
                "SELECT concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms \
                 FROM knowledge_proposals WHERE reviewer = 'user' ORDER BY created_ms",
            )
            .fetch_all(pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(
                |(concept_id, owner, reviewer, task_id, title, type_, visibility, created_ms)| {
                    KnowledgeProposalRow {
                        concept_id,
                        owner,
                        reviewer,
                        task_id,
                        title,
                        type_,
                        visibility,
                        created_ms: created_ms.max(0) as u64,
                    }
                },
            )
            .collect())
    }

    /// 67 §6.4: `delta` more spent by `agent` on this `engine` in `month`.
    pub async fn add_spent(
        &self,
        agent: &str,
        month: &str,
        engine: &str,
        delta: f64,
        currency: &str,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO budget (id, agent, month, engine, spent, currency, updated_ms) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET spent = spent + excluded.spent, currency = excluded.currency, \
             updated_ms = excluded.updated_ms",
        )
        .bind(format!("{agent}|{month}|{engine}"))
        .bind(agent)
        .bind(month)
        .bind(engine)
        .bind(delta)
        .bind(currency)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The month's spend across every engine.
    pub async fn spent_month(&self, agent: &str, month: &str) -> anyhow::Result<f64> {
        let (sum,): (f64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(spent), 0.0) FROM budget WHERE agent = ? AND month = ?",
        )
        .bind(agent)
        .bind(month)
        .fetch_one(&self.pool)
        .await?;
        Ok(sum)
    }

    /// The manager un-paused an over-cap agent: no re-pause this month.
    pub async fn set_override(&self, agent: &str, month: &str, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query("INSERT OR IGNORE INTO budget_override (id, agent, month, created_ms) VALUES (?, ?, ?, ?)")
            .bind(format!("{agent}|{month}"))
            .bind(agent)
            .bind(month)
            .bind(now_ms as i64)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether the month's cap was overridden for `agent`.
    pub async fn has_override(&self, agent: &str, month: &str) -> anyhow::Result<bool> {
        let r: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM budget_override WHERE id = ?")
            .bind(format!("{agent}|{month}"))
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn list_agents_round_trips_parsed_agent_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&tmp.path().join("roster.sqlite"))
            .await
            .unwrap();
        let alice = crate::file::parse(
            "alice",
            "---\ntitle: Engineer\nmodel: claude-sonnet\ntools: mutating\n---\nShip reliable software.\n",
        )
        .unwrap();
        store.upsert_agent(&alice, 1_700_000_000_000).await.unwrap();
        let listed = store.list_agents().await.unwrap();
        assert_eq!(listed, vec![alice]);
    }
}
