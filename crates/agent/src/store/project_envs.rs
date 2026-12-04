//! Per-project default environments (`project_environments`, migration 0084) and
//! read-only lookup of 233's `workspace_environments` table when present
//! (design doc 232 §21.1–§21.2, §22).

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use super::Store;

/// Replicated record table attached by [`Store::replicate_records`].
pub const PROJECT_ENV_TABLES: [&str; 1] = ["project_environments"];

/// Unit-separator delimiter between `<project>` and `<env>` in `project_environments.id`.
pub const MEMBERSHIP_ID_SEP: char = '\u{1f}';

/// One project or workspace environment membership row (§22, §23.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvMembership {
    /// Environment slug name.
    pub env: String,
    /// `"on"` (switched on in every new session) or `"available"` (pinned in `+` sheet, off until pressed).
    pub mode: String,
}

/// Wire response of `get_project_environments` / `set_project_environments` (§23.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProjectEnvironmentsResponse {
    /// Project default environments with their membership mode (`on` | `available`).
    pub environments: Vec<EnvMembership>,
}

/// New-session environment resolution result (§21.1, §22).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedSessionEnvs {
    /// Environments switched on at session creation (empty = Machine).
    pub active: Vec<String>,
    /// Environments pinned as `available` (off until pressed; excludes anything already in `active`).
    pub available: Vec<String>,
}

#[derive(FromRow)]
struct MembershipRow {
    env: Option<String>,
    mode: Option<String>,
}

/// Normalize nullable `mode` column: `NULL` or `"on"` -> `"on"`, `"available"` -> `"available"`.
#[must_use]
pub fn normalize_mode(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim) {
        Some("available") => "available",
        _ => "on",
    }
}

/// Validate an explicit RPC `mode` argument (`"on"` | `"available"`).
pub fn validate_mode(raw: Option<&str>) -> Result<&'static str, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("on") => Ok("on"),
        Some("available") => Ok("available"),
        Some(other) => Err(format!(
            "invalid environment mode `{other}` (expected `on` or `available`)"
        )),
    }
}

/// Deterministic primary key `<project>\u{1f}<env>` for `project_environments` (§21.2).
#[must_use]
pub fn project_env_id(project: &str, env: &str) -> String {
    format!("{project}{MEMBERSHIP_ID_SEP}{env}")
}

impl Store {
    /// List active `project_environments` entries for `project` (`present = 1`),
    /// sorted by `env`. Treats `mode IS NULL` as `"on"` (§22).
    pub async fn project_environments(&self, project: &str) -> anyhow::Result<Vec<EnvMembership>> {
        let project = project.trim();
        if project.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<MembershipRow> = sqlx::query_as(
            "SELECT env, mode FROM project_environments \
             WHERE project = ? AND present = 1 \
             ORDER BY env",
        )
        .bind(project)
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let env = r.env?.trim().to_owned();
                (!env.is_empty()).then(|| EnvMembership {
                    env,
                    mode: normalize_mode(r.mode.as_deref()).to_owned(),
                })
            })
            .collect())
    }

    /// Add/update (`on = true`) or remove (`on = false`, tombstone `present = 0`) one
    /// `(project, env)` membership in `project_environments`, returning the updated list.
    pub async fn set_project_environment(
        &self,
        project: &str,
        env: &str,
        on: bool,
        mode: Option<&str>,
    ) -> anyhow::Result<Vec<EnvMembership>> {
        let project = project.trim();
        let env = env.trim();
        anyhow::ensure!(!project.is_empty(), "project must not be empty");
        anyhow::ensure!(!env.is_empty(), "environment name must not be empty");
        let mode_str = validate_mode(mode).map_err(anyhow::Error::msg)?;
        let id = project_env_id(project, env);
        let present: i64 = if on { 1 } else { 0 };
        let mut tx = self.begin_write().await?;
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM project_environments WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        if exists.is_some() {
            if on {
                sqlx::query(
                    "UPDATE project_environments SET project = ?, env = ?, present = 1, mode = ? WHERE id = ?",
                )
                .bind(project)
                .bind(env)
                .bind(mode_str)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query("UPDATE project_environments SET present = 0 WHERE id = ?")
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
            }
        } else {
            sqlx::query(
                "INSERT INTO project_environments (id, project, env, present, mode) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(project)
            .bind(env)
            .bind(present)
            .bind(mode_str)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.project_environments(project).await
    }

    /// Tombstone (`present = 0`) every active `project_environments` row for `project`.
    /// Returns the number of rows tombstoned.
    pub async fn clear_project_environments(&self, project: &str) -> anyhow::Result<u64> {
        let project = project.trim();
        if project.is_empty() {
            return Ok(0);
        }
        let mut tx = self.begin_write().await?;
        let n = sqlx::query(
            "UPDATE project_environments SET present = 0 WHERE project = ? AND present = 1",
        )
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }

    /// Read 233's `workspace_environments` table when present; returns empty when the table
    /// does not exist yet (232 §21.1, §22).
    pub async fn workspace_environments(
        &self,
        workspace_id: &str,
    ) -> anyhow::Result<Vec<EnvMembership>> {
        let workspace_id = workspace_id.trim();
        if workspace_id.is_empty() {
            return Ok(Vec::new());
        }
        let table_exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'workspace_environments'",
        )
        .fetch_optional(&self.read)
        .await?;
        if table_exists.is_none() {
            return Ok(Vec::new());
        }
        let rows: Vec<MembershipRow> = sqlx::query_as(
            "SELECT env, mode FROM workspace_environments \
             WHERE workspace_id = ? AND present = 1 \
             ORDER BY env",
        )
        .bind(workspace_id)
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let env = r.env?.trim().to_owned();
                (!env.is_empty()).then(|| EnvMembership {
                    env,
                    mode: normalize_mode(r.mode.as_deref()).to_owned(),
                })
            })
            .collect())
    }

    /// Resolve a new session's environments per §21.1 + §22:
    /// Precedence: **explicit session toggle > project default ∪ workspace default > Machine**.
    /// Archived environments are never resolved as defaults (§21.3).
    /// When both project and workspace defaults exist, `on ∪ on` wins over `available ∪ available`.
    pub async fn resolve_new_session_environments(
        &self,
        explicit: Option<&[String]>,
        project: Option<&str>,
        workspace_id: Option<&str>,
    ) -> anyhow::Result<ResolvedSessionEnvs> {
        let mut proj_entries = match project {
            Some(p) if !p.trim().is_empty() => self.project_environments(p).await?,
            _ => Vec::new(),
        };
        let mut ws_entries = match workspace_id {
            Some(w) if !w.trim().is_empty() => self.workspace_environments(w).await?,
            _ => Vec::new(),
        };
        proj_entries.retain(|m| !crate::env_hooks::is_env_archived(&m.env));
        ws_entries.retain(|m| !crate::env_hooks::is_env_archived(&m.env));

        let mut active: Vec<String> = Vec::new();
        let mut active_set: HashSet<String> = HashSet::new();
        if let Some(exp) = explicit {
            for name in exp {
                let n = name.trim();
                if !n.is_empty()
                    && !crate::env_hooks::is_env_archived(n)
                    && active_set.insert(n.to_owned())
                {
                    active.push(n.to_owned());
                }
            }
        } else {
            for entry in proj_entries.iter().chain(ws_entries.iter()) {
                if entry.mode == "on" && active_set.insert(entry.env.clone()) {
                    active.push(entry.env.clone());
                }
            }
        }

        let mut available: Vec<String> = Vec::new();
        let mut avail_set: HashSet<String> = HashSet::new();
        for entry in proj_entries.iter().chain(ws_entries.iter()) {
            if !active_set.contains(&entry.env) && avail_set.insert(entry.env.clone()) {
                available.push(entry.env.clone());
            }
        }

        Ok(ResolvedSessionEnvs { active, available })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[tokio::test]
    async fn project_and_workspace_environments_and_resolution() {
        let store = Store::open_memory().await.unwrap();

        // Empty initially
        assert!(store.project_environments("acme").await.unwrap().is_empty());
        assert!(store.workspace_environments("ws-1").await.unwrap().is_empty());

        // Set project defaults: dev=on, prod=available
        let list = store
            .set_project_environment("acme", "acme-dev", true, Some("on"))
            .await
            .unwrap();
        assert_eq!(
            list,
            vec![EnvMembership {
                env: "acme-dev".into(),
                mode: "on".into()
            }]
        );
        let list = store
            .set_project_environment("acme", "acme-prod", true, Some("available"))
            .await
            .unwrap();
        assert_eq!(list.len(), 2);

        // Simulate 233 workspace_environments table existing with NULL mode (= on) and staging=available
        sqlx::query(
            "CREATE TABLE workspace_environments (\
             id TEXT PRIMARY KEY, workspace_id TEXT, env TEXT, present INTEGER, mode TEXT, hlc TEXT)",
        )
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_environments (id, workspace_id, env, present, mode) VALUES \
             ('ws-1\x1fws-base', 'ws-1', 'ws-base', 1, NULL), \
             ('ws-1\x1facme-prod', 'ws-1', 'acme-prod', 1, 'on'), \
             ('ws-1\x1fws-stage', 'ws-1', 'ws-stage', 1, 'available')",
        )
        .execute(&store.write)
        .await
        .unwrap();

        // Union: on ∪ on (acme-dev, acme-prod, ws-base); acme-prod 'on' wins over 'available';
        // ws-stage remains in available.
        let resolved = store
            .resolve_new_session_environments(None, Some("acme"), Some("ws-1"))
            .await
            .unwrap();
        assert_eq!(
            resolved.active,
            vec!["acme-dev", "acme-prod", "ws-base"]
        );
        assert_eq!(resolved.available, vec!["ws-stage"]);

        // Explicit overrides project/workspace defaults
        let exp = store
            .resolve_new_session_environments(
                Some(&["custom-only".to_owned()]),
                Some("acme"),
                Some("ws-1"),
            )
            .await
            .unwrap();
        assert_eq!(exp.active, vec!["custom-only"]);
        assert!(exp.available.contains(&"acme-dev".to_owned()));

        // Removing writes tombstone present = 0
        let after = store
            .set_project_environment("acme", "acme-dev", false, None)
            .await
            .unwrap();
        assert_eq!(
            after,
            vec![EnvMembership {
                env: "acme-prod".into(),
                mode: "available".into()
            }]
        );
    }

    #[tokio::test]
    async fn fork_preserves_session_environments() {
        let store = Store::open_memory().await.unwrap();
        let src = runtime::SessionId::new();
        store.create_session(src, "src", None, None, None).await.unwrap();
        store
            .set_session_environments(src, &["acme-dev".to_owned(), "acme-stage".to_owned()])
            .await
            .unwrap();
        store
            .append(src, &genai::chat::ChatMessage::user("hello"))
            .await
            .unwrap();
        let forked = store.fork(src, None, None).await.unwrap();
        let envs = store.session_environments(forked).await.unwrap();
        assert_eq!(envs, vec!["acme-dev".to_owned(), "acme-stage".to_owned()]);
    }
}
