//! Design 233: replicated workspace lens store (`workspaces`, `workspace_projects`,
//! `workspace_environments`). All three tables ride the stage-1 record replica
//! ([`Store::replicate_records`]): single-column primary keys, `hlc TEXT`, no constraints,
//! and soft deletion only (`deleted_ms`, `present = 0`; never `DELETE` rows).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::Store;
use crate::workspaces::{
    ENV_MODE_ON, STATUS_ACTIVE, STATUS_ARCHIVED, Workspace, WorkspaceEnvEntry,
};

/// The replicated workspace tables, attached by [`Store::replicate_records`].
pub const WORKSPACE_TABLES: [&str; 3] =
    ["workspaces", "workspace_projects", "workspace_environments"];

/// One-time `local_meta` marker written after re-announcing workspace rows on upgrade (design 233 §11).
pub const WORKSPACES_REANNOUNCED_META_KEY: &str = "workspaces_reannounced_v1";

/// ASCII Unit Separator (`0x1F`) used for synthetic keys `"<workspace_id>\u{1f}<project|env>"`.
/// Disallowed in project labels (`char::is_control`) and environment names (`[a-z0-9-]`).
pub const KEY_SEP: char = '\u{1f}';

/// Reserved lens id for the synthesized Main view (never a SQL row).
pub const MAIN_WORKSPACE_ID: &str = "main";

/// Build the synthetic primary key `"<workspace_id>\u{1f}<item>"`.
pub fn synthetic_key(workspace_id: &str, item: &str) -> String {
    format!("{workspace_id}{KEY_SEP}{item}")
}

/// True when `id` names the reserved built-in Main lens (`"main"`, case-insensitive).
pub fn is_reserved_workspace_id(id: &str) -> bool {
    id.trim().eq_ignore_ascii_case(MAIN_WORKSPACE_ID)
}

/// Partial update to a live workspace row. `None` leaves a field unchanged; `Some(None)` clears
/// nullable fields (`color`, `icon`). Callers validate inputs before writing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspacePatch {
    /// New display name.
    pub name: Option<String>,
    /// New lifecycle status (`"active"` | `"archived"`).
    pub status: Option<String>,
    /// New fractional sort key.
    pub sort_key: Option<String>,
    /// New palette key (`Some(None)` clears).
    pub color: Option<Option<String>>,
    /// New Lucide icon key (`Some(None)` clears).
    pub icon: Option<Option<String>>,
}

type WsRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

const WS_COLS: &str = "id, name, status, sort_key, color, icon, created_ms, deleted_ms";

/// Base-62 alphabet in strict ASCII byte order (`0-9 < A-Z < a-z`).
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Allocate an ASCII fractional sort key strictly greater than `last` (or `"a0"` if empty/none).
pub fn next_sort_key(last: Option<&str>) -> String {
    let Some(prev) = last.filter(|s| !s.is_empty()) else {
        return "a0".to_owned();
    };
    let bytes = prev.as_bytes();
    if let Some(&tail) = bytes.last()
        && let Some(pos) = BASE62.iter().position(|&b| b == tail)
        && pos + 1 < BASE62.len()
    {
        let mut out = prev[..prev.len() - 1].to_owned();
        out.push(BASE62[pos + 1] as char);
        return out;
    }
    format!("{prev}0")
}

fn hydrate_row(
    (id, name, status, sort_key, color, icon, created_ms, _deleted_ms): WsRow,
    projects: Vec<String>,
    environments: Vec<WorkspaceEnvEntry>,
) -> Workspace {
    Workspace {
        id,
        name: name.unwrap_or_default(),
        status: status.unwrap_or_else(|| STATUS_ACTIVE.to_owned()),
        sort_key: sort_key.unwrap_or_default(),
        color,
        icon,
        created_ms,
        projects,
        environments,
    }
}

fn normalize_env_mode(mode: Option<String>) -> String {
    match mode.as_deref() {
        Some(m) if !m.is_empty() => m.to_owned(),
        _ => ENV_MODE_ON.to_owned(),
    }
}

async fn load_members_tx(
    tx: &mut sqlx::SqliteConnection,
    workspace_id: &str,
) -> anyhow::Result<(Vec<String>, Vec<WorkspaceEnvEntry>)> {
    let projects: Vec<String> = sqlx::query_scalar(
        "SELECT project FROM workspace_projects \
         WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND project IS NOT NULL \
         ORDER BY project",
    )
    .bind(workspace_id)
    .fetch_all(&mut *tx)
    .await?;

    let env_rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT env, mode FROM workspace_environments \
         WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND env IS NOT NULL \
         ORDER BY env",
    )
    .bind(workspace_id)
    .fetch_all(&mut *tx)
    .await?;

    let environments = env_rows
        .into_iter()
        .map(|(env, mode)| WorkspaceEnvEntry {
            env,
            mode: normalize_env_mode(mode),
        })
        .collect();

    Ok((projects, environments))
}

impl Store {
    /// Design 233 §11: one-time re-announcement of workspace tables after upgrade so peers
    /// that dropped parked batches during the 7-day TTL window converge cleanly.
    pub async fn reannounce_workspaces_once(
        &self,
        handle: &replica::ReplicaHandle,
    ) -> anyhow::Result<u64> {
        let already: Option<String> =
            sqlx::query_scalar("SELECT value FROM local_meta WHERE key = ?")
                .bind(WORKSPACES_REANNOUNCED_META_KEY)
                .fetch_optional(&self.write)
                .await?;
        if already.is_some() {
            return Ok(0);
        }
        let mut total = 0u64;
        for table in WORKSPACE_TABLES {
            total += handle.reannounce(table, "id <> ?", "", None).await?;
        }
        sqlx::query("INSERT OR REPLACE INTO local_meta (key, value) VALUES (?, '1')")
            .bind(WORKSPACES_REANNOUNCED_META_KEY)
            .execute(&self.write)
            .await?;
        Ok(total)
    }

    /// All live workspaces (`deleted_ms IS NULL`), ordered by `(sort_key, created_ms, id)`.
    /// When `include_archived` is false, excludes rows with `status == 'archived'`.
    pub async fn workspaces_list(&self, include_archived: bool) -> anyhow::Result<Vec<Workspace>> {
        let query = if include_archived {
            format!(
                "SELECT {WS_COLS} FROM workspaces \
                 WHERE deleted_ms IS NULL \
                 ORDER BY COALESCE(sort_key, ''), COALESCE(created_ms, 0), id"
            )
        } else {
            format!(
                "SELECT {WS_COLS} FROM workspaces \
                 WHERE deleted_ms IS NULL AND COALESCE(status, 'active') = 'active' \
                 ORDER BY COALESCE(sort_key, ''), COALESCE(created_ms, 0), id"
            )
        };
        let rows: Vec<WsRow> = sqlx::query_as(sqlx::AssertSqlSafe(query))
            .fetch_all(&self.read)
            .await?;

        let proj_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT workspace_id, project FROM workspace_projects \
             WHERE COALESCE(present, 0) = 1 AND workspace_id IS NOT NULL AND project IS NOT NULL \
             ORDER BY workspace_id, project",
        )
        .fetch_all(&self.read)
        .await?;

        let mut projects_by_ws: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (ws_id, project) in proj_rows {
            projects_by_ws.entry(ws_id).or_default().push(project);
        }

        let env_rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT workspace_id, env, mode FROM workspace_environments \
             WHERE COALESCE(present, 0) = 1 AND workspace_id IS NOT NULL AND env IS NOT NULL \
             ORDER BY workspace_id, env",
        )
        .fetch_all(&self.read)
        .await?;

        let mut envs_by_ws: BTreeMap<String, Vec<WorkspaceEnvEntry>> = BTreeMap::new();
        for (ws_id, env, mode) in env_rows {
            envs_by_ws
                .entry(ws_id)
                .or_default()
                .push(WorkspaceEnvEntry {
                    env,
                    mode: normalize_env_mode(mode),
                });
        }

        Ok(rows
            .into_iter()
            .filter(|r| !is_reserved_workspace_id(&r.0))
            .map(|row| {
                let projects = projects_by_ws.remove(&row.0).unwrap_or_default();
                let environments = envs_by_ws.remove(&row.0).unwrap_or_default();
                hydrate_row(row, projects, environments)
            })
            .collect())
    }

    /// One live workspace by id (`None` if missing, soft-deleted, or `"main"`).
    pub async fn workspace_get(&self, id: &str) -> anyhow::Result<Option<Workspace>> {
        if is_reserved_workspace_id(id) {
            return Ok(None);
        }
        let row: Option<WsRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {WS_COLS} FROM workspaces WHERE id = ? AND deleted_ms IS NULL"
        )))
        .bind(id)
        .fetch_optional(&self.read)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let projects: Vec<String> = sqlx::query_scalar(
            "SELECT project FROM workspace_projects \
             WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND project IS NOT NULL \
             ORDER BY project",
        )
        .bind(id)
        .fetch_all(&self.read)
        .await?;
        let env_rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT env, mode FROM workspace_environments \
             WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND env IS NOT NULL \
             ORDER BY env",
        )
        .bind(id)
        .fetch_all(&self.read)
        .await?;
        let environments = env_rows
            .into_iter()
            .map(|(env, mode)| WorkspaceEnvEntry {
                env,
                mode: normalize_env_mode(mode),
            })
            .collect();
        Ok(Some(hydrate_row(row, projects, environments)))
    }

    /// Create a new workspace row and optional initial project memberships.
    /// Rejects `"main"` and any already-existing (including soft-deleted) id.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_workspace(
        &self,
        id: &str,
        name: &str,
        projects: &[String],
        color: Option<&str>,
        icon: Option<&str>,
        sort_key: Option<&str>,
        now_ms: i64,
    ) -> anyhow::Result<Workspace> {
        anyhow::ensure!(
            !is_reserved_workspace_id(id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let existing: Option<Option<i64>> =
            sqlx::query_scalar("SELECT deleted_ms FROM workspaces WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        match existing {
            Some(Some(_)) => anyhow::bail!("workspace {id:?} was deleted and cannot be recreated"),
            Some(None) => anyhow::bail!("workspace {id:?} already exists"),
            None => {}
        }

        let sort_key = match sort_key {
            Some(k) => k.to_owned(),
            None => {
                let last: Option<String> = sqlx::query_scalar(
                    "SELECT sort_key FROM workspaces \
                     WHERE deleted_ms IS NULL AND sort_key IS NOT NULL \
                     ORDER BY sort_key DESC LIMIT 1",
                )
                .fetch_optional(&mut *tx)
                .await?;
                next_sort_key(last.as_deref())
            }
        };

        sqlx::query(
            "INSERT INTO workspaces (id, name, status, sort_key, color, icon, created_ms, deleted_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
        )
        .bind(id)
        .bind(name)
        .bind(STATUS_ACTIVE)
        .bind(&sort_key)
        .bind(color)
        .bind(icon)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let unique_projects: BTreeSet<&str> = projects.iter().map(String::as_str).collect();
        for p in &unique_projects {
            let pk = synthetic_key(id, p);
            sqlx::query(
                "INSERT INTO workspace_projects (id, workspace_id, project, present) \
                 VALUES (?, ?, ?, 1) \
                 ON CONFLICT(id) DO UPDATE SET \
                 workspace_id = excluded.workspace_id, project = excluded.project, present = 1",
            )
            .bind(&pk)
            .bind(id)
            .bind(*p)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(Workspace {
            id: id.to_owned(),
            name: name.to_owned(),
            status: STATUS_ACTIVE.to_owned(),
            sort_key,
            color: color.map(str::to_owned),
            icon: icon.map(str::to_owned),
            created_ms: Some(now_ms),
            projects: unique_projects.into_iter().map(str::to_owned).collect(),
            environments: Vec::new(),
        })
    }

    /// Patch a live workspace's mutable columns. Refuses `"main"` and soft-deleted/missing rows.
    pub async fn update_workspace(
        &self,
        id: &str,
        patch: &WorkspacePatch,
    ) -> anyhow::Result<Workspace> {
        anyhow::ensure!(
            !is_reserved_workspace_id(id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let row: Option<WsRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {WS_COLS} FROM workspaces WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, name, status, sort_key, color, icon, created_ms, deleted_ms)) = row else {
            anyhow::bail!("no workspace {id:?}");
        };
        anyhow::ensure!(deleted_ms.is_none(), "workspace {id:?} is deleted");

        let next_name = patch
            .name
            .clone()
            .unwrap_or_else(|| name.unwrap_or_default());
        let next_status = patch
            .status
            .clone()
            .unwrap_or_else(|| status.unwrap_or_else(|| STATUS_ACTIVE.to_owned()));
        let next_sort_key = patch
            .sort_key
            .clone()
            .unwrap_or_else(|| sort_key.unwrap_or_default());
        let next_color = match &patch.color {
            Some(c) => c.clone(),
            None => color,
        };
        let next_icon = match &patch.icon {
            Some(i) => i.clone(),
            None => icon,
        };

        sqlx::query(
            "UPDATE workspaces SET name = ?, status = ?, sort_key = ?, color = ?, icon = ? \
             WHERE id = ?",
        )
        .bind(&next_name)
        .bind(&next_status)
        .bind(&next_sort_key)
        .bind(&next_color)
        .bind(&next_icon)
        .bind(&id)
        .execute(&mut *tx)
        .await?;

        let (projects, environments) = load_members_tx(&mut tx, &id).await?;
        tx.commit().await?;
        Ok(Workspace {
            id,
            name: next_name,
            status: next_status,
            sort_key: next_sort_key,
            color: next_color,
            icon: next_icon,
            created_ms,
            projects,
            environments,
        })
    }

    /// Add and/or remove project memberships on a live workspace via `present = 1` / `present = 0`
    /// toggles (never `DELETE`).
    pub async fn set_workspace_projects(
        &self,
        id: &str,
        add: &[String],
        remove: &[String],
    ) -> anyhow::Result<Workspace> {
        anyhow::ensure!(
            !is_reserved_workspace_id(id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let row: Option<WsRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {WS_COLS} FROM workspaces WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            anyhow::bail!("no workspace {id:?}");
        };
        anyhow::ensure!(row.7.is_none(), "workspace {id:?} is deleted");

        for p in add {
            let pk = synthetic_key(id, p);
            sqlx::query(
                "INSERT INTO workspace_projects (id, workspace_id, project, present) \
                 VALUES (?, ?, ?, 1) \
                 ON CONFLICT(id) DO UPDATE SET \
                 workspace_id = excluded.workspace_id, project = excluded.project, present = 1",
            )
            .bind(&pk)
            .bind(id)
            .bind(p)
            .execute(&mut *tx)
            .await?;
        }
        for p in remove {
            let pk = synthetic_key(id, p);
            sqlx::query(
                "INSERT INTO workspace_projects (id, workspace_id, project, present) \
                 VALUES (?, ?, ?, 0) \
                 ON CONFLICT(id) DO UPDATE SET \
                 workspace_id = excluded.workspace_id, project = excluded.project, present = 0",
            )
            .bind(&pk)
            .bind(id)
            .bind(p)
            .execute(&mut *tx)
            .await?;
        }

        let (projects, environments) = load_members_tx(&mut tx, id).await?;
        tx.commit().await?;
        Ok(hydrate_row(row, projects, environments))
    }

    /// Archive a live workspace (`status = 'archived'`) and return the active projects that
    /// belonged exclusively to this workspace (and no other live active workspace).
    pub async fn archive_workspace(&self, id: &str) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(
            !is_reserved_workspace_id(id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let deleted: Option<Option<i64>> =
            sqlx::query_scalar("SELECT deleted_ms FROM workspaces WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        match deleted {
            None => anyhow::bail!("no workspace {id:?}"),
            Some(Some(_)) => anyhow::bail!("workspace {id:?} is deleted"),
            Some(None) => {}
        }

        let own_projects: Vec<String> = sqlx::query_scalar(
            "SELECT project FROM workspace_projects \
             WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND project IS NOT NULL \
             ORDER BY project",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;

        let elsewhere: HashSet<String> = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT wp.project FROM workspace_projects wp \
             JOIN workspaces w ON w.id = wp.workspace_id \
             WHERE wp.workspace_id != ? \
               AND w.deleted_ms IS NULL \
               AND COALESCE(w.status, 'active') = 'active' \
               AND COALESCE(wp.present, 0) = 1 \
               AND wp.project IS NOT NULL",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();

        let archived_projects: HashSet<String> =
            sqlx::query_scalar::<_, String>("SELECT name FROM projects WHERE status = 'archived'")
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();

        sqlx::query("UPDATE workspaces SET status = ? WHERE id = ?")
            .bind(STATUS_ARCHIVED)
            .bind(id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        let projects_only_here = own_projects
            .into_iter()
            .filter(|p| !elsewhere.contains(p) && !archived_projects.contains(p))
            .collect();
        Ok(projects_only_here)
    }

    /// Restore an archived workspace back to `active`. Refuses `"main"` and soft-deleted rows.
    pub async fn restore_workspace(&self, id: &str) -> anyhow::Result<Workspace> {
        self.update_workspace(
            id,
            &WorkspacePatch {
                status: Some(STATUS_ACTIVE.to_owned()),
                ..Default::default()
            },
        )
        .await
    }

    /// Soft-delete a workspace (`deleted_ms = now_ms`) and mark its project/environment rows
    /// `present = 0` for hygiene. Never `DELETE`s rows. Returns whether a live row was deleted.
    pub async fn delete_workspace(&self, id: &str, now_ms: i64) -> anyhow::Result<bool> {
        anyhow::ensure!(
            !is_reserved_workspace_id(id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let deleted: Option<Option<i64>> =
            sqlx::query_scalar("SELECT deleted_ms FROM workspaces WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let did_delete = match deleted {
            Some(None) => {
                sqlx::query("UPDATE workspaces SET deleted_ms = ? WHERE id = ?")
                    .bind(now_ms)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE workspace_projects SET present = 0 \
                     WHERE workspace_id = ? AND COALESCE(present, 0) = 1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE workspace_environments SET present = 0 \
                     WHERE workspace_id = ? AND COALESCE(present, 0) = 1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                true
            }
            Some(Some(_)) | None => false,
        };
        tx.commit().await?;
        Ok(did_delete)
    }

    /// Environment defaults attached (`present = 1`) to a live workspace.
    /// Returns empty when the workspace is `"main"`, missing, or soft-deleted.
    pub async fn workspace_environments(
        &self,
        workspace_id: &str,
    ) -> anyhow::Result<Vec<WorkspaceEnvEntry>> {
        if is_reserved_workspace_id(workspace_id) {
            return Ok(Vec::new());
        }
        let live: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM workspaces WHERE id = ? AND deleted_ms IS NULL")
                .bind(workspace_id)
                .fetch_optional(&self.read)
                .await?;
        if live.is_none() {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT env, mode FROM workspace_environments \
             WHERE workspace_id = ? AND COALESCE(present, 0) = 1 AND env IS NOT NULL \
             ORDER BY env",
        )
        .bind(workspace_id)
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(env, mode)| WorkspaceEnvEntry {
                env,
                mode: normalize_env_mode(mode),
            })
            .collect())
    }

    /// Attach (`on = true`) or detach (`on = false`) an environment default on a live workspace.
    /// Soft toggle (`present = 1 | 0`), never `DELETE`. Returns the workspace's live environments.
    pub async fn set_workspace_environment(
        &self,
        workspace_id: &str,
        env: &str,
        on: bool,
        mode: &str,
    ) -> anyhow::Result<Vec<WorkspaceEnvEntry>> {
        anyhow::ensure!(
            !is_reserved_workspace_id(workspace_id),
            "workspace id {MAIN_WORKSPACE_ID:?} is reserved"
        );
        let mut tx = self.begin_write().await?;
        let deleted: Option<Option<i64>> =
            sqlx::query_scalar("SELECT deleted_ms FROM workspaces WHERE id = ?")
                .bind(workspace_id)
                .fetch_optional(&mut *tx)
                .await?;
        match deleted {
            None => anyhow::bail!("no workspace {workspace_id:?}"),
            Some(Some(_)) => anyhow::bail!("workspace {workspace_id:?} is deleted"),
            Some(None) => {}
        }

        let pk = synthetic_key(workspace_id, env);
        let present: i64 = if on { 1 } else { 0 };
        sqlx::query(
            "INSERT INTO workspace_environments (id, workspace_id, env, mode, present) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET \
             workspace_id = excluded.workspace_id, env = excluded.env, \
             mode = excluded.mode, present = excluded.present",
        )
        .bind(&pk)
        .bind(workspace_id)
        .bind(env)
        .bind(mode)
        .bind(present)
        .execute(&mut *tx)
        .await?;

        let (_, environments) = load_members_tx(&mut tx, workspace_id).await?;
        tx.commit().await?;
        Ok(environments)
    }

    /// Mark every `workspace_projects` row for `project` as `present = 0` (soft toggle so it
    /// replicates). Returns `(rows_cleared, emptied_workspace_ids)` where `emptied_workspace_ids`
    /// lists the live workspaces that held `project` and now have zero present projects.
    pub async fn detach_project_from_workspaces(
        &self,
        project: &str,
    ) -> anyhow::Result<(u64, Vec<String>)> {
        let mut tx = self.begin_write().await?;
        let affected_ws: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT workspace_id FROM workspace_projects \
             WHERE project = ? AND COALESCE(present, 0) = 1 AND workspace_id IS NOT NULL \
             ORDER BY workspace_id",
        )
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;

        if affected_ws.is_empty() {
            tx.commit().await?;
            return Ok((0, Vec::new()));
        }

        let cleared = sqlx::query(
            "UPDATE workspace_projects SET present = 0 \
             WHERE project = ? AND COALESCE(present, 0) = 1",
        )
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let mut emptied = Vec::new();
        for ws_id in affected_ws {
            let live: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM workspaces WHERE id = ? AND deleted_ms IS NULL")
                    .bind(&ws_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if live.is_none() {
                continue;
            }
            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM workspace_projects \
                 WHERE workspace_id = ? AND COALESCE(present, 0) = 1",
            )
            .bind(&ws_id)
            .fetch_one(&mut *tx)
            .await?;
            if remaining == 0 {
                emptied.push(ws_id);
            }
        }

        tx.commit().await?;
        Ok((cleared, emptied))
    }

    /// Test helper: raw `present` column for `(workspace_id, project)` in `workspace_projects`.
    #[cfg(test)]
    pub(crate) async fn workspace_project_present(
        &self,
        workspace_id: &str,
        project: &str,
    ) -> anyhow::Result<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT present FROM workspace_projects WHERE id = ?")
                .bind(synthetic_key(workspace_id, project))
                .fetch_optional(&self.read)
                .await?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open(name: &str) -> (Store, crate::TestDir) {
        let dir = crate::test_dir(name);
        let store = Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        (store, dir)
    }

    #[test]
    fn next_sort_key_is_strictly_increasing() {
        let mut prev = next_sort_key(None);
        assert_eq!(prev, "a0");
        for _ in 0..200 {
            let next = next_sort_key(Some(&prev));
            assert!(next > prev, "{next:?} must be > {prev:?}");
            prev = next;
        }
        assert!(next_sort_key(Some("~")).as_str() > "~");
    }

    #[tokio::test]
    async fn crud_soft_delete_and_present_toggles() {
        let (store, _dir) = open("ws-crud").await;
        assert!(store.workspaces_list(true).await.unwrap().is_empty());

        let w1 = store
            .create_workspace(
                "ws-1",
                "Client A",
                &["Alpha".into(), "Beta".into()],
                Some("lapis"),
                Some("Briefcase"),
                None,
                100,
            )
            .await
            .unwrap();
        assert_eq!(w1.status, "active");
        assert_eq!(w1.sort_key, "a0");
        assert_eq!(w1.projects, ["Alpha", "Beta"]);

        let w2 = store
            .create_workspace("ws-2", "Client B", &["Beta".into()], None, None, None, 200)
            .await
            .unwrap();
        assert_eq!(w2.sort_key, "a1");

        // Update name, clear color, reorder before w1.
        let w2 = store
            .update_workspace(
                "ws-2",
                &WorkspacePatch {
                    name: Some("Client B!".into()),
                    sort_key: Some("a0".into()),
                    color: Some(Some("ochre".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(w2.name, "Client B!");
        assert_eq!(w2.color.as_deref(), Some("ochre"));

        // Tie on sort_key breaks by created_ms (w1=100 before w2=200).
        let list = store.workspaces_list(true).await.unwrap();
        let ids: Vec<_> = list.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["ws-1", "ws-2"]);

        // Toggle project off and back on — row stays in SQLite, never DELETEd.
        let w1 = store
            .set_workspace_projects("ws-1", &["Gamma".into()], &["Alpha".into()])
            .await
            .unwrap();
        assert_eq!(w1.projects, ["Beta", "Gamma"]);
        let present_alpha: i64 =
            sqlx::query_scalar("SELECT present FROM workspace_projects WHERE id = ?")
                .bind(synthetic_key("ws-1", "Alpha"))
                .fetch_one(&store.read)
                .await
                .unwrap();
        assert_eq!(present_alpha, 0);

        let w1 = store
            .set_workspace_projects("ws-1", &["Alpha".into()], &[])
            .await
            .unwrap();
        assert_eq!(w1.projects, ["Alpha", "Beta", "Gamma"]);

        // Archive returns only projects exclusive to ws-1 (Beta is also in active ws-2).
        let only_here = store.archive_workspace("ws-1").await.unwrap();
        assert_eq!(only_here, ["Alpha", "Gamma"]);
        assert_eq!(
            store.workspaces_list(false).await.unwrap().len(),
            1,
            "archived excluded when include_archived=false"
        );
        assert_eq!(
            store.workspaces_list(true).await.unwrap().len(),
            2,
            "archived included when include_archived=true"
        );

        // Restore brings it back to active.
        let w1 = store.restore_workspace("ws-1").await.unwrap();
        assert_eq!(w1.status, "active");

        // Soft-delete marks deleted_ms and clears present=0 without deleting rows.
        assert!(store.delete_workspace("ws-1", 500).await.unwrap());
        assert!(!store.delete_workspace("ws-1", 600).await.unwrap());
        assert!(store.workspace_get("ws-1").await.unwrap().is_none());
        let row_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workspaces WHERE id = 'ws-1'")
                .fetch_one(&store.read)
                .await
                .unwrap();
        assert_eq!(row_count, 1, "soft delete must never DELETE the row");
        // Cannot recreate or update a deleted id.
        assert!(
            store
                .create_workspace("ws-1", "Again", &[], None, None, None, 700)
                .await
                .is_err()
        );
        assert!(
            store
                .update_workspace("ws-1", &WorkspacePatch::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn main_is_reserved_and_refused_on_all_writes() {
        let (store, _dir) = open("ws-main").await;
        for bad in ["main", "MAIN", " Main "] {
            assert!(
                store
                    .create_workspace(bad, "Main", &[], None, None, None, 1)
                    .await
                    .is_err()
            );
            assert!(
                store
                    .update_workspace(bad, &WorkspacePatch::default())
                    .await
                    .is_err()
            );
            assert!(
                store
                    .set_workspace_projects(bad, &["A".into()], &[])
                    .await
                    .is_err()
            );
            assert!(store.archive_workspace(bad).await.is_err());
            assert!(store.restore_workspace(bad).await.is_err());
            assert!(store.delete_workspace(bad, 1).await.is_err());
            assert!(
                store
                    .set_workspace_environment(bad, "dev", true, "on")
                    .await
                    .is_err()
            );
            assert!(store.workspace_get(bad).await.unwrap().is_none());
            assert!(store.workspace_environments(bad).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn null_column_defaults_match_replica_contract() {
        let (store, _dir) = open("ws-nulls").await;
        // Simulate partial rows arriving column-by-column from replica.
        sqlx::query("INSERT INTO workspaces (id, name) VALUES ('ws-p', 'Partial')")
            .execute(&store.write)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO workspace_projects (id, workspace_id, project) VALUES (?, 'ws-p', 'A')",
        )
        .bind(synthetic_key("ws-p", "A"))
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_environments (id, workspace_id, env, present) VALUES (?, 'ws-p', 'dev', 1)",
        )
        .bind(synthetic_key("ws-p", "dev"))
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_environments (id, workspace_id, env) VALUES (?, 'ws-p', 'off-null')",
        )
        .bind(synthetic_key("ws-p", "off-null"))
        .execute(&store.write)
        .await
        .unwrap();

        let ws = store.workspace_get("ws-p").await.unwrap().unwrap();
        assert_eq!(ws.status, "active", "NULL status reads as active");
        assert!(ws.projects.is_empty(), "NULL present reads as 0");
        assert_eq!(
            ws.environments,
            [WorkspaceEnvEntry {
                env: "dev".into(),
                mode: "on".into(),
            }],
            "NULL mode reads as on; NULL present reads as 0"
        );
    }

    #[tokio::test]
    async fn environments_toggle_and_soft_delete() {
        let (store, _dir) = open("ws-envs").await;
        store
            .create_workspace("ws-e", "Env WS", &[], None, None, None, 10)
            .await
            .unwrap();

        let envs = store
            .set_workspace_environment("ws-e", "prod", true, "available")
            .await
            .unwrap();
        assert_eq!(
            envs,
            [WorkspaceEnvEntry {
                env: "prod".into(),
                mode: "available".into(),
            }]
        );

        let envs = store
            .set_workspace_environment("ws-e", "dev", true, "on")
            .await
            .unwrap();
        assert_eq!(
            envs,
            [
                WorkspaceEnvEntry {
                    env: "dev".into(),
                    mode: "on".into(),
                },
                WorkspaceEnvEntry {
                    env: "prod".into(),
                    mode: "available".into(),
                },
            ]
        );

        // Turn off `prod` — row stays with present = 0.
        let envs = store
            .set_workspace_environment("ws-e", "prod", false, "available")
            .await
            .unwrap();
        assert_eq!(
            envs,
            [WorkspaceEnvEntry {
                env: "dev".into(),
                mode: "on".into(),
            }]
        );
        let present: i64 =
            sqlx::query_scalar("SELECT present FROM workspace_environments WHERE id = ?")
                .bind(synthetic_key("ws-e", "prod"))
                .fetch_one(&store.read)
                .await
                .unwrap();
        assert_eq!(present, 0);
    }

    #[tokio::test]
    async fn workspace_tables_do_not_bump_session_wire_schema() {
        assert_eq!(crate::store::SESSIONS_WIRE_SCHEMA, 106);
        for t in WORKSPACE_TABLES {
            assert!(
                !super::super::capture::ATTACHED.iter().any(|(a, _)| *a == t),
                "{t} must not be in session capture"
            );
        }
    }

    /// Two engines on the real record replica: concurrent project membership edits merge without
    /// clobbering, environment defaults replicate, and a soft-deleted workspace never resurrects
    /// on a late column update.
    #[tokio::test]
    async fn workspaces_and_memberships_ride_the_record_replica() {
        let open_rep = |name: &'static str| async move {
            let (store, dir) = open(name).await;
            let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap();
            let handle = engine
                .attach(&store.write, &WORKSPACE_TABLES)
                .await
                .unwrap();
            (store, engine, handle, dir)
        };
        let (a, ea, ha, _da) = open_rep("ws-rep-a").await;
        let (b, eb, hb, _db) = open_rep("ws-rep-b").await;
        let mut a_feed = ea.subscribe();
        let mut b_feed = eb.subscribe();
        let drain = |feed: &mut tokio::sync::broadcast::Receiver<replica::ChangeBatch>| {
            let mut out = Vec::new();
            while let Ok(batch) = feed.try_recv() {
                out.push(batch);
            }
            out
        };

        // Create workspace on A and sync to B.
        a.create_workspace("ws-1", "Shared", &["Base".into()], None, None, None, 1)
            .await
            .unwrap();
        ha.flush().await.unwrap();
        for batch in drain(&mut a_feed) {
            eb.apply(&batch).await.unwrap();
        }
        assert_eq!(
            b.workspace_get("ws-1").await.unwrap().unwrap().projects,
            ["Base"]
        );

        // Concurrent membership edits: A adds Alpha + env dev, B adds Beta + env prod.
        a.set_workspace_projects("ws-1", &["Alpha".into()], &[])
            .await
            .unwrap();
        a.set_workspace_environment("ws-1", "dev", true, "on")
            .await
            .unwrap();
        b.set_workspace_projects("ws-1", &["Beta".into()], &[])
            .await
            .unwrap();
        b.set_workspace_environment("ws-1", "prod", true, "available")
            .await
            .unwrap();

        ha.flush().await.unwrap();
        hb.flush().await.unwrap();
        for batch in drain(&mut a_feed) {
            eb.apply(&batch).await.unwrap();
        }
        for batch in drain(&mut b_feed) {
            ea.apply(&batch).await.unwrap();
        }

        for ws in [
            a.workspace_get("ws-1").await.unwrap().unwrap(),
            b.workspace_get("ws-1").await.unwrap().unwrap(),
        ] {
            assert_eq!(ws.projects, ["Alpha", "Base", "Beta"]);
            assert_eq!(
                ws.environments,
                [
                    WorkspaceEnvEntry {
                        env: "dev".into(),
                        mode: "on".into(),
                    },
                    WorkspaceEnvEntry {
                        env: "prod".into(),
                        mode: "available".into(),
                    },
                ]
            );
        }

        // Soft-delete on A replicates to B; late column edit on B never resurrects on A.
        assert!(a.delete_workspace("ws-1", 100).await.unwrap());
        ha.flush().await.unwrap();
        for batch in drain(&mut a_feed) {
            eb.apply(&batch).await.unwrap();
        }
        assert!(b.workspace_get("ws-1").await.unwrap().is_none());

        sqlx::query("UPDATE workspaces SET name = 'LateEdit' WHERE id = 'ws-1'")
            .execute(&b.write)
            .await
            .unwrap();
        hb.flush().await.unwrap();
        for batch in drain(&mut b_feed) {
            ea.apply(&batch).await.unwrap();
        }
        assert!(
            a.workspace_get("ws-1").await.unwrap().is_none(),
            "late edit must never resurrect a soft-deleted workspace"
        );
    }

    #[tokio::test]
    async fn reannounce_workspaces_once_converges_peer_and_runs_only_once() {
        let open_rep = |name: &'static str| async move {
            let (store, dir) = open(name).await;
            let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap();
            let handle = engine
                .attach(&store.write, &WORKSPACE_TABLES)
                .await
                .unwrap();
            (store, engine, handle, dir)
        };
        let (a, ea, ha, _da) = open_rep("ws-reannounce-a").await;
        let (b, eb, _hb, _db) = open_rep("ws-reannounce-b").await;
        let mut a_feed = ea.subscribe();

        a.create_workspace(
            "ws-1",
            "Client A",
            &["Alpha".into()],
            None,
            None,
            Some("a0"),
            1,
        )
        .await
        .unwrap();
        a.set_workspace_environment("ws-1", "dev", true, "on")
            .await
            .unwrap();
        ha.flush().await.unwrap();
        // Simulate B having missed/dropped the initial batches.
        while a_feed.try_recv().is_ok() {}
        assert!(b.workspace_get("ws-1").await.unwrap().is_none());

        // First reannounce emits all workspace rows and sets `workspaces_reannounced_v1`.
        let n = a.reannounce_workspaces_once(&ha).await.unwrap();
        assert_eq!(n, 3, "1 workspace + 1 project + 1 environment row");
        while let Ok(batch) = a_feed.try_recv() {
            eb.apply(&batch).await.unwrap();
        }
        let ws = b
            .workspace_get("ws-1")
            .await
            .unwrap()
            .expect("peer B converged after re-announce");
        assert_eq!(ws.name, "Client A");
        assert_eq!(ws.projects, ["Alpha"]);
        assert_eq!(
            ws.environments,
            [WorkspaceEnvEntry {
                env: "dev".into(),
                mode: "on".into(),
            }]
        );

        // Second call is a no-op because `workspaces_reannounced_v1` is recorded.
        let again = a.reannounce_workspaces_once(&ha).await.unwrap();
        assert_eq!(again, 0);
        assert!(a_feed.try_recv().is_err(), "no duplicate batches emitted");
    }
}
