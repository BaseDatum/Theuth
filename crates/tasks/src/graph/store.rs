//! Database persistence for approved graph versions (`graph_versions`, replicated)
//! and pending draft approval tasks (`graph_proposals`, local-only).

use anyhow::Context as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::Row as _;

use crate::store::Store;

/// One approved graph version stored in `graph_versions` (243 D3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphVersion {
    /// Replicated primary key: `<name>@<version>`.
    pub id: String,
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Monotonically increasing version number per graph name (starts at 1).
    pub version: u32,
    /// SHA-256 hex digest of `text`.
    pub sha256: String,
    /// Exact approved markdown + YAML front-matter text.
    pub text: String,
    /// Actor who approved this version (e.g. `"user"`).
    pub approved_by: String,
    /// Approval timestamp in Unix epoch milliseconds.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub approved_ms: u64,
}

/// One pending agent proposal recorded in `graph_proposals` (243 D14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphProposal {
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Actor that proposed the draft (e.g. `"agent:eng-lead"`).
    pub proposed_by: String,
    /// Id of the `Approve graph <name>` task owned by the user.
    pub task_id: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_ms: u64,
}

/// Handle over `tasks.sqlite` for `graph_versions` and `graph_proposals`.
#[derive(Clone)]
pub struct GraphStore {
    store: Store,
}

impl GraphStore {
    /// Wrap a tasks [`Store`] for graph version and proposal persistence.
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Format the primary key of a `graph_versions` row (`<name>@<version>`).
    pub fn version_id(name: &str, version: u32) -> String {
        format!("{name}@{version}")
    }

    /// Record a new approved version (`latest + 1`) for `name`, stamping `hlc`
    /// so `replica::attach` replicates the row across the mesh.
    pub async fn record_approval(
        &self,
        name: &str,
        sha256: &str,
        text: &str,
        approved_by: &str,
        approved_ms: u64,
    ) -> anyhow::Result<GraphVersion> {
        let next_ver = self
            .latest_version(name)
            .await?
            .map_or(1, |v| v.version.saturating_add(1));
        let id = Self::version_id(name, next_ver);
        let hlc = self.store.stamp_hlc(approved_ms, None);
        sqlx::query(
            "INSERT INTO graph_versions (id, name, version, sha256, text, approved_by, approved_ms, hlc)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               version = excluded.version,
               sha256 = excluded.sha256,
               text = excluded.text,
               approved_by = excluded.approved_by,
               approved_ms = excluded.approved_ms,
               hlc = excluded.hlc",
        )
        .bind(&id)
        .bind(name)
        .bind(i64::from(next_ver))
        .bind(sha256)
        .bind(text)
        .bind(approved_by)
        .bind(approved_ms as i64)
        .bind(&hlc)
        .execute(self.store.pool())
        .await
        .with_context(|| format!("insert graph_versions {id}"))?;
        Ok(GraphVersion {
            id,
            name: name.to_owned(),
            version: next_ver,
            sha256: sha256.to_owned(),
            text: text.to_owned(),
            approved_by: approved_by.to_owned(),
            approved_ms,
        })
    }

    /// Latest approved version of `name`, if any.
    pub async fn latest_version(&self, name: &str) -> anyhow::Result<Option<GraphVersion>> {
        let row = sqlx::query(
            "SELECT id, name, version, sha256, text, approved_by, approved_ms
             FROM graph_versions
             WHERE name = ?
             ORDER BY version DESC
             LIMIT 1",
        )
        .bind(name)
        .fetch_optional(self.store.pool())
        .await
        .with_context(|| format!("select latest graph_version for {name}"))?;
        Ok(row.map(row_to_version))
    }

    /// Specific approved version of `name` (`version >= 1`).
    pub async fn get_version(
        &self,
        name: &str,
        version: u32,
    ) -> anyhow::Result<Option<GraphVersion>> {
        let id = Self::version_id(name, version);
        let row = sqlx::query(
            "SELECT id, name, version, sha256, text, approved_by, approved_ms
             FROM graph_versions
             WHERE id = ?",
        )
        .bind(&id)
        .fetch_optional(self.store.pool())
        .await
        .with_context(|| format!("select graph_version {id}"))?;
        Ok(row.map(row_to_version))
    }

    /// Every approved version of `name`, ordered newest first.
    pub async fn list_versions(&self, name: &str) -> anyhow::Result<Vec<GraphVersion>> {
        let rows = sqlx::query(
            "SELECT id, name, version, sha256, text, approved_by, approved_ms
             FROM graph_versions
             WHERE name = ?
             ORDER BY version DESC",
        )
        .bind(name)
        .fetch_all(self.store.pool())
        .await
        .with_context(|| format!("list graph_versions for {name}"))?;
        Ok(rows.into_iter().map(row_to_version).collect())
    }

    /// Latest approved version for every graph name present in `graph_versions`.
    pub async fn all_latest_versions(&self) -> anyhow::Result<Vec<GraphVersion>> {
        let rows = sqlx::query(
            "SELECT gv.id, gv.name, gv.version, gv.sha256, gv.text, gv.approved_by, gv.approved_ms
             FROM graph_versions gv
             INNER JOIN (
                 SELECT name, MAX(version) AS max_ver
                 FROM graph_versions
                 GROUP BY name
             ) latest ON gv.name = latest.name AND gv.version = latest.max_ver
             ORDER BY gv.name ASC",
        )
        .fetch_all(self.store.pool())
        .await
        .context("list all latest graph_versions")?;
        Ok(rows.into_iter().map(row_to_version).collect())
    }

    /// Record or replace the pending approval task for a drafted graph (243 D14).
    /// Returns the previous `task_id` if one was replaced.
    pub async fn put_proposal(
        &self,
        name: &str,
        proposed_by: &str,
        task_id: &str,
        created_ms: u64,
    ) -> anyhow::Result<Option<String>> {
        let prev = self.get_proposal(name).await?.map(|p| p.task_id);
        sqlx::query(
            "INSERT INTO graph_proposals (name, proposed_by, task_id, created_ms)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(name) DO UPDATE SET
               proposed_by = excluded.proposed_by,
               task_id = excluded.task_id,
               created_ms = excluded.created_ms",
        )
        .bind(name)
        .bind(proposed_by)
        .bind(task_id)
        .bind(created_ms as i64)
        .execute(self.store.pool())
        .await
        .with_context(|| format!("upsert graph_proposals {name}"))?;
        Ok(prev)
    }

    /// Read the pending proposal for `name`, if any.
    pub async fn get_proposal(&self, name: &str) -> anyhow::Result<Option<GraphProposal>> {
        let row = sqlx::query(
            "SELECT name, proposed_by, task_id, created_ms
             FROM graph_proposals
             WHERE name = ?",
        )
        .bind(name)
        .fetch_optional(self.store.pool())
        .await
        .with_context(|| format!("select graph_proposals {name}"))?;
        Ok(row.map(|r| GraphProposal {
            name: r.get("name"),
            proposed_by: r.get("proposed_by"),
            task_id: r.get("task_id"),
            created_ms: r.get::<i64, _>("created_ms").max(0) as u64,
        }))
    }

    /// Delete and return the pending proposal for `name`, if any.
    pub async fn take_proposal(&self, name: &str) -> anyhow::Result<Option<GraphProposal>> {
        let prev = self.get_proposal(name).await?;
        if prev.is_some() {
            sqlx::query("DELETE FROM graph_proposals WHERE name = ?")
                .bind(name)
                .execute(self.store.pool())
                .await
                .with_context(|| format!("delete graph_proposals {name}"))?;
        }
        Ok(prev)
    }
}

fn row_to_version(r: sqlx::sqlite::SqliteRow) -> GraphVersion {
    GraphVersion {
        id: r.get("id"),
        name: r.get("name"),
        version: r.get::<i64, _>("version").max(0) as u32,
        sha256: r.get("sha256"),
        text: r.get("text"),
        approved_by: r.get("approved_by"),
        approved_ms: r.get::<i64, _>("approved_ms").max(0) as u64,
    }
}
