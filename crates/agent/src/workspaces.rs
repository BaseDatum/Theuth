//! Design 233: workspaces are saved lenses over a set of project labels (`workspaces`,
//! `workspace_projects`, `workspace_environments`), replicated via the record replica
//! ([`Store::replicate_records`]). Main (`"main"`) is synthesized by clients and never stored
//! as a row.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use parking_lot::RwLock;
use platform::time::now_ms_i64 as now_ms;
use rpc_core::{Server, ask, stub_err};
use runtime::Runtime;
use serde::{Deserialize, Serialize};

use crate::store::Store;
use crate::store::workspaces::{
    MAIN_WORKSPACE_ID, WORKSPACE_TABLES, WorkspacePatch, is_reserved_workspace_id,
};
use crate::{AGENT_ACTOR, Agents, DurableStore, project, projects};

/// Workspace identifier (`"main"` is reserved and never persisted).
pub type WorkspaceId = String;

/// Active workspace lifecycle status.
pub const STATUS_ACTIVE: &str = "active";
/// Archived workspace lifecycle status.
pub const STATUS_ARCHIVED: &str = "archived";
/// Valid `Workspace::status` values.
pub const STATUSES: [&str; 2] = [STATUS_ACTIVE, STATUS_ARCHIVED];

/// Environment attached and switched ON by default.
pub const ENV_MODE_ON: &str = "on";
/// Environment pinned as available for one-tap activation.
pub const ENV_MODE_AVAILABLE: &str = "available";
/// Valid `WorkspaceEnvEntry::mode` values.
pub const ENV_MODES: [&str; 2] = [ENV_MODE_ON, ENV_MODE_AVAILABLE];

/// Longest accepted workspace name in UTF-8 bytes after trimming.
pub const NAME_MAX: usize = 128;
/// Longest accepted environment name in ASCII bytes (design 232 §13.1).
pub const ENV_NAME_MAX: usize = 48;

/// One environment default attached to a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceEnvEntry {
    /// Environment name (`^[a-z0-9][a-z0-9-]{0,47}$`).
    pub env: String,
    /// `"on"` | `"available"` (`NULL` in SQLite reads as `"on"`).
    pub mode: String,
}

/// Response of `get_workspace_environments` and `set_workspace_environments`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceEnvironments {
    /// Attached environment defaults (`present = 1`), sorted by name.
    pub environments: Vec<WorkspaceEnvEntry>,
}

/// One saved workspace lens as `workspaces_list` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Workspace {
    /// Stable workspace id (never `"main"`).
    pub id: WorkspaceId,
    /// Display name (trimmed, 1–128 UTF-8 bytes, no control chars).
    pub name: String,
    /// `"active"` | `"archived"`.
    pub status: String,
    /// Fractional ASCII sort key for `⌘2–9` ordering across devices.
    pub sort_key: String,
    /// Allow-listed palette key (`project::COLORS`), `None` for default.
    pub color: Option<String>,
    /// Allow-listed Lucide icon key (`project::ICONS`), `None` for default.
    pub icon: Option<String>,
    /// Creation timestamp (unix ms).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub created_ms: Option<i64>,
    /// Normalized project labels with `present = 1`, sorted.
    pub projects: Vec<String>,
    /// Attached environment defaults with `present = 1`, sorted by name.
    pub environments: Vec<WorkspaceEnvEntry>,
}

/// Response of `workspace_archive`: active projects exclusive to this workspace so the UI can
/// offer to archive them alongside the workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceArchived {
    /// Active projects that belonged ONLY to this workspace (and no other active workspace).
    pub projects_only_here: Vec<String>,
}

/// Response of `workspace_delete`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceDeleted {
    /// Whether a live workspace row was soft-deleted.
    pub deleted: bool,
}

/// Resolved defaults for creating a new item (session, note, task, etc.) in a lens/project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NewItemDefaults {
    /// Resolved project label (`None` in Main or an empty lens with no explicit pick).
    pub project: Option<String>,
    /// Environments switched ON by default (`mode = "on"`), sorted.
    pub environments: Vec<String>,
    /// Environments pinned as one-tap available chips (`mode = "available"`, disjoint from `environments`), sorted.
    pub available: Vec<String>,
    /// Default environment names skipped because they are not defined on this machine (232 §25).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_environments: Vec<String>,
}

/// Event: a workspace, project membership, or workspace environment default changed, here or on
/// another machine of the mesh. No body: reload with `workspaces_list`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct WorkspacesChanged {}

impl wire::WireEvent for WorkspacesChanged {
    const TOPIC: &'static str = "agent.workspaces";

    fn policy(json: &serde_json::Value) -> wire::EventPolicy {
        wire::EventPolicy {
            always_wanted: true,
            ..wire::EventPolicy::legacy_fields(json)
        }
    }
}

/// Publish [`WorkspacesChanged`] for every peer batch the replica applies to any workspace table
/// (local writes publish from their call). Ends with the feed.
pub(crate) fn watch(rt: Runtime, handle: &replica::ReplicaHandle) {
    let mut feed = handle.subscribe();
    let origin = handle.origin().clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match feed.recv().await {
                Ok(batch) => {
                    if batch.origin != origin
                        && batch
                            .changes
                            .iter()
                            .any(|c| WORKSPACE_TABLES.contains(&c.table.as_str()))
                    {
                        rt.publish(WorkspacesChanged {}).await;
                    }
                }
                Err(RecvError::Lagged(_)) => rt.publish(WorkspacesChanged {}).await,
                Err(RecvError::Closed) => return,
            }
        }
    });
}

/// Registered lookup for project-level default environments (populated by design 232
/// Environments at engine start via [`register_project_env_source`]; falls back to the
/// local [`Store::project_environments`] table when unregistered).
///
/// Each returned tuple is `(env_name, mode)` where `mode` is `"on"` or `"available"`.
pub type ProjectEnvFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<(String, String)>>> + Send>>;

/// Async lookup returning `(env, mode)` pairs configured on a project.
/// Gets the caller's [`Store`]: the source runs inside the `Agents` actor (CreateSession), so it
/// must never `ask` that actor for the store itself — that self-ask deadlocks new chats.
pub type ProjectEnvSource = Arc<dyn Fn(Store, String) -> ProjectEnvFuture + Send + Sync>;

static PROJECT_ENV_SOURCE: RwLock<Option<ProjectEnvSource>> = RwLock::new(None);

/// Register the lookup returning `(env, mode)` pairs configured on a project.
/// Replaces any previously registered source.
pub fn register_project_env_source(source: ProjectEnvSource) {
    *PROJECT_ENV_SOURCE.write() = Some(source);
}

/// Clear any registered project-env source (used by tests).
pub fn clear_project_env_source() {
    *PROJECT_ENV_SOURCE.write() = None;
}

async fn project_default_envs(store: &Store, project: &str) -> anyhow::Result<Vec<(String, String)>> {
    let source = PROJECT_ENV_SOURCE.read().clone();
    match source {
        Some(f) => f(store.clone(), project.to_owned()).await,
        None => Ok(store
            .project_environments(project)
            .await?
            .into_iter()
            .map(|m| (m.env, m.mode))
            .collect()),
    }
}

/// Single shared environment resolver (design 232 §21.1, §22, §25 & 233 §4.1):
/// resolves `(active_environments, available, skipped_defaults)` against an already-finalized
/// `project` and optional `lens` (workspace id) + optional `explicit_environments`.
///
/// - Archived environments are excluded from `explicit`, project defaults, and workspace defaults.
/// - Per-machine rule (232 §25): project/workspace defaults naming an environment not defined on
///   THIS machine are skipped and reported in `skipped_defaults` (not an error). Explicit session
///   toggles are NOT skipped here — an explicit toggle of a missing environment fails closed and
///   pauses the session.
/// - Archived, missing, soft-deleted, or `"main"` workspaces contribute no workspace defaults.
/// - Precedence: `explicit` > `project ∪ workspace` (`on` beats `available`) > Machine (empty).
pub async fn resolve_environment_defaults_with_skipped(
    store: &Store,
    lens: Option<&str>,
    project: Option<&str>,
    explicit_environments: Option<&[String]>,
) -> anyhow::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    let active_lens = match lens.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) if !is_reserved_workspace_id(id) => store
            .workspace_get(id)
            .await?
            .filter(|w| w.status == STATUS_ACTIVE),
        _ => None,
    };

    let mut proj_envs = match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => project_default_envs(store, p).await?,
        None => Vec::new(),
    };
    let mut ws_envs: Vec<(String, String)> = active_lens
        .as_ref()
        .map(|ws| {
            ws.environments
                .iter()
                .map(|e| (e.env.clone(), e.mode.clone()))
                .collect()
        })
        .unwrap_or_default();

    // 232 §21.3: archived environments are never activated or resolved as defaults.
    proj_envs.retain(|(env, _)| !crate::env_hooks::is_env_archived(env));
    ws_envs.retain(|(env, _)| !crate::env_hooks::is_env_archived(env));

    // 232 §25: environments are per-machine; a project/workspace default naming an environment
    // that does not exist on THIS machine is skipped and reported (never widened for explicit
    // session toggles).
    let mut skipped_set = BTreeSet::new();
    proj_envs.retain(|(env, _)| {
        let trimmed = env.trim();
        if trimmed.is_empty() || crate::env_hooks::is_env_defined_here(trimmed) {
            true
        } else {
            skipped_set.insert(trimmed.to_owned());
            false
        }
    });
    ws_envs.retain(|(env, _)| {
        let trimmed = env.trim();
        if trimmed.is_empty() || crate::env_hooks::is_env_defined_here(trimmed) {
            true
        } else {
            skipped_set.insert(trimmed.to_owned());
            false
        }
    });
    let skipped: Vec<String> = skipped_set.into_iter().collect();
    if !skipped.is_empty() {
        tracing::info!(
            skipped = ?skipped,
            ?project,
            ?lens,
            "environments: skipped default environment(s) not defined on this machine"
        );
    }

    let filtered_explicit: Option<Vec<String>> = explicit_environments.map(|exp| {
        exp.iter()
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty() && !crate::env_hooks::is_env_archived(e))
            .collect()
    });

    let (active, available) = merge_environment_defaults(
        filtered_explicit.as_deref(),
        &proj_envs,
        &ws_envs,
    );
    Ok((active, available, skipped))
}

/// Convenience wrapper over [`resolve_environment_defaults_with_skipped`] returning
/// `(active_environments, available)`.
pub async fn resolve_environment_defaults(
    store: &Store,
    lens: Option<&str>,
    project: Option<&str>,
    explicit_environments: Option<&[String]>,
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let (active, available, _skipped) =
        resolve_environment_defaults_with_skipped(store, lens, project, explicit_environments)
            .await?;
    Ok((active, available))
}

/// Combine explicit, project-default, and workspace-default environments according to design
/// 233 §4.1 & 232 §22:
/// - Precedence: `explicit` (caller) > `project_envs ∪ workspace_envs` > Machine (empty).
/// - Union rule: `on = proj.on ∪ ws.on`, `available = (proj.available ∪ ws.available) \ on`
///   (`on` beats `available`).
/// - When `explicit` is `Some(envs)`, `environments` is the caller's explicit set and `available`
///   excludes anything already in `environments`.
pub fn merge_environment_defaults(
    explicit: Option<&[String]>,
    project_envs: &[(String, String)],
    workspace_envs: &[(String, String)],
) -> (Vec<String>, Vec<String>) {
    let mut on_set = BTreeSet::new();
    let mut avail_set = BTreeSet::new();

    for (env, mode) in project_envs.iter().chain(workspace_envs.iter()) {
        let name = env.trim();
        if name.is_empty() {
            continue;
        }
        if mode == ENV_MODE_AVAILABLE {
            avail_set.insert(name.to_owned());
        } else {
            on_set.insert(name.to_owned());
        }
    }

    for e in &on_set {
        avail_set.remove(e);
    }

    let final_on: BTreeSet<String> = match explicit {
        Some(explicit_envs) => explicit_envs
            .iter()
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty())
            .collect(),
        None => on_set,
    };

    for e in &final_on {
        avail_set.remove(e);
    }

    (
        final_on.into_iter().collect(),
        avail_set.into_iter().collect(),
    )
}

/// Resolve [`NewItemDefaults`] against a specific [`Store`] with optional `last_project` and
/// `explicit_environments` overrides.
///
/// Project precedence: explicit `project` (if active) > `last_project` (if in active lens and
/// active) > first active project in `lens` > `None`.
/// Environment precedence: `explicit_environments` > project defaults ∪ workspace defaults
/// (`on` beats `available`) > Machine (empty).
pub async fn resolve_new_item_defaults(
    store: &Store,
    lens: Option<&str>,
    project: Option<&str>,
    last_project: Option<&str>,
    explicit_environments: Option<&[String]>,
) -> anyhow::Result<NewItemDefaults> {
    let archived_projects: HashSet<String> = store
        .archived_project_names()
        .await?
        .into_iter()
        .collect();

    let active_lens = match lens.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) if !is_reserved_workspace_id(id) => store
            .workspace_get(id)
            .await?
            .filter(|w| w.status == STATUS_ACTIVE),
        _ => None,
    };

    let explicit_project = match project {
        Some(p) if !p.trim().is_empty() => project::normalize_project(Some(p))
            .map_err(anyhow::Error::msg)?
            .filter(|p| !archived_projects.contains(p)),
        _ => None,
    };

    let resolved_project = if explicit_project.is_some() {
        explicit_project
    } else if let Some(ws) = &active_lens {
        let last = last_project
            .and_then(|lp| project::normalize_project(Some(lp)).ok().flatten())
            .filter(|lp| ws.projects.contains(lp) && !archived_projects.contains(lp));
        last.or_else(|| {
            ws.projects
                .iter()
                .find(|p| !archived_projects.contains(*p))
                .cloned()
        })
    } else {
        None
    };

    let (environments, available, skipped_environments) = resolve_environment_defaults_with_skipped(
        store,
        active_lens.as_ref().map(|ws| ws.id.as_str()),
        resolved_project.as_deref(),
        explicit_environments,
    )
    .await?;

    Ok(NewItemDefaults {
        project: resolved_project,
        environments,
        available,
        skipped_environments,
    })
}

/// Resolve [`NewItemDefaults`] for a new item given an optional workspace lens and explicit
/// project label, using the running agent supervisor's [`Store`].
pub async fn new_item_defaults(
    lens: Option<WorkspaceId>,
    project: Option<&str>,
) -> anyhow::Result<NewItemDefaults> {
    let (store, _) = projects::handles().await?;
    resolve_new_item_defaults(&store, lens.as_deref(), project, None, None).await
}

/// Validate a workspace name: trimmed, 1–128 UTF-8 bytes, no control characters.
pub fn check_workspace_name(name: &str) -> Result<String, String> {
    if name.chars().any(char::is_control) {
        return Err("workspace name must not contain control characters".into());
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("workspace name must not be empty".into());
    }
    if trimmed.len() > NAME_MAX {
        return Err(format!(
            "workspace name must be at most {NAME_MAX} bytes"
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a workspace id: trimmed, 1–128 bytes, no control chars, not `"main"`.
pub fn check_workspace_id(id: &str) -> Result<String, String> {
    if id.chars().any(char::is_control) {
        return Err("workspace id must not contain control characters".into());
    }
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("workspace id must not be empty".into());
    }
    if trimmed.len() > NAME_MAX {
        return Err(format!("workspace id must be at most {NAME_MAX} bytes"));
    }
    if is_reserved_workspace_id(trimmed) {
        return Err(format!("workspace id {MAIN_WORKSPACE_ID:?} is reserved"));
    }
    Ok(trimmed.to_owned())
}

/// Validate an environment name (`^[a-z0-9][a-z0-9-]{0,47}$`, design 232 §13.1).
pub fn check_env_name(env: &str) -> Result<String, String> {
    let trimmed = env.trim();
    if trimmed.is_empty() || trimmed.len() > ENV_NAME_MAX {
        return Err(format!(
            "environment name must be 1–{ENV_NAME_MAX} characters"
        ));
    }
    let mut bytes = trimmed.bytes();
    let first = bytes.next().unwrap();
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(format!(
            "environment name {trimmed:?} must start with [a-z0-9]"
        ));
    }
    if !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(format!(
            "environment name {trimmed:?} must contain only [a-z0-9-]"
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate an environment mode (`"on"` | `"available"`, defaulting to `"on"` when omitted).
pub fn check_env_mode(mode: Option<&str>) -> Result<String, String> {
    match mode {
        None => Ok(ENV_MODE_ON.to_owned()),
        Some(m) if ENV_MODES.contains(&m) => Ok(m.to_owned()),
        Some(m) => Err(format!(
            "environment mode {m:?} must be one of {}",
            ENV_MODES.join(", ")
        )),
    }
}

fn check_sort_key(key: &str) -> Result<String, String> {
    if key.chars().any(char::is_control) {
        return Err("sort_key must not contain control characters".into());
    }
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err("sort_key must be 1–256 bytes".into());
    }
    Ok(trimmed.to_owned())
}

fn clearable(v: Option<String>) -> Option<Option<String>> {
    v.map(|s| Some(s.trim().to_owned()).filter(|s| !s.is_empty()))
}

fn normalize_project_list(list: Option<Vec<String>>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in list.unwrap_or_default() {
        let p = project::normalize_project(Some(&raw))?
            .ok_or_else(|| "project must not be empty".to_owned())?;
        out.push(p);
    }
    Ok(out)
}

/// Cross-crate helper to read a workspace's environment defaults from the running supervisor's
/// store (for design 232 `environments::workspace_environments`).
pub async fn get_workspace_environments(
    workspace_id: &str,
) -> anyhow::Result<Vec<WorkspaceEnvEntry>> {
    let (store, _) = projects::handles().await?;
    store.workspace_environments(workspace_id).await
}

/// Workspace RPC methods (design 233).
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait WorkspacesApi {
    /// All live workspaces (active + archived by default, or active-only when
    /// `include_archived: false`), ordered by `(sort_key, created_ms, id)`. Main is NOT a row.
    #[method(name = "workspaces_list")]
    async fn workspaces_list(&self, include_archived: Option<bool>) -> RpcResult<Vec<Workspace>>;

    /// Create a workspace lens. Rejects `"main"` or invalid names/styles. `WorkspacesChanged` follows.
    #[method(name = "workspace_create")]
    async fn workspace_create(
        &self,
        name: String,
        projects: Option<Vec<String>>,
        color: Option<String>,
        icon: Option<String>,
        sort_key: Option<String>,
        id: Option<String>,
    ) -> RpcResult<Workspace>;

    /// Update a live workspace's name, color, icon, sort_key, or status (`""` clears color/icon).
    /// Rejects `"main"` or soft-deleted ids. `WorkspacesChanged` follows.
    #[method(name = "workspace_update")]
    async fn workspace_update(
        &self,
        id: String,
        name: Option<String>,
        color: Option<String>,
        icon: Option<String>,
        sort_key: Option<String>,
        status: Option<String>,
    ) -> RpcResult<Workspace>;

    /// Add and/or remove project labels on a live workspace (replicated `present = 1 | 0` toggles).
    /// `WorkspacesChanged` follows.
    #[method(name = "workspace_set_projects")]
    async fn workspace_set_projects(
        &self,
        id: String,
        add: Option<Vec<String>>,
        remove: Option<Vec<String>>,
    ) -> RpcResult<Workspace>;

    /// Archive a live workspace and return active projects exclusive to it (`projects_only_here`).
    /// `WorkspacesChanged` follows.
    #[method(name = "workspace_archive")]
    async fn workspace_archive(&self, id: String) -> RpcResult<WorkspaceArchived>;

    /// Restore an archived workspace back to `active`. `WorkspacesChanged` follows.
    #[method(name = "workspace_restore")]
    async fn workspace_restore(&self, id: String) -> RpcResult<Workspace>;

    /// Soft-delete a workspace (`deleted_ms`, clears memberships via `present = 0`). Rejects `"main"`.
    /// `WorkspacesChanged` follows when a live workspace was deleted.
    #[method(name = "workspace_delete")]
    async fn workspace_delete(&self, id: String) -> RpcResult<WorkspaceDeleted>;

    /// Read a workspace's default environments (`{ environments: [{ env, mode }] }`).
    #[method(name = "get_workspace_environments")]
    async fn get_workspace_environments(
        &self,
        workspace: String,
    ) -> RpcResult<WorkspaceEnvironments>;

    /// Attach (`on: true`) or detach (`on: false`) a default environment on a workspace.
    /// `mode` is `"on"` (default) or `"available"`. Turning on requires the owner's human press
    /// (219 §2.4); turning off is never gated. `WorkspacesChanged` follows.
    #[method(name = "set_workspace_environments", with_extensions)]
    async fn set_workspace_environments(
        &self,
        workspace: String,
        env: String,
        on: bool,
        mode: Option<String>,
    ) -> RpcResult<WorkspaceEnvironments>;

    /// Resolve new-item defaults (`project`, `environments`, `available`) for a lens/project.
    #[method(name = "new_item_defaults")]
    async fn new_item_defaults(
        &self,
        workspace: Option<String>,
        project: Option<String>,
        last_project: Option<String>,
    ) -> RpcResult<NewItemDefaults>;
}

fn invalid(msg: impl Into<String>) -> jsonrpsee::types::ErrorObjectOwned {
    jsonrpsee::types::ErrorObjectOwned::owned(
        jsonrpsee::types::error::INVALID_PARAMS_CODE,
        msg.into(),
        None::<()>,
    )
}

#[async_trait]
impl WorkspacesApiServer for Server {
    async fn workspaces_list(&self, include_archived: Option<bool>) -> RpcResult<Vec<Workspace>> {
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        store
            .workspaces_list(include_archived.unwrap_or(true))
            .await
            .map_err(stub_err)
    }

    async fn workspace_create(
        &self,
        name: String,
        projects_in: Option<Vec<String>>,
        color: Option<String>,
        icon: Option<String>,
        sort_key: Option<String>,
        id: Option<String>,
    ) -> RpcResult<Workspace> {
        let name = check_workspace_name(&name).map_err(invalid)?;
        let id = match id {
            Some(raw) => check_workspace_id(&raw).map_err(invalid)?,
            None => uuid::Uuid::now_v7().to_string(),
        };
        let normalized_projects = normalize_project_list(projects_in).map_err(invalid)?;
        let color = clearable(color).flatten();
        let icon = clearable(icon).flatten();
        project::validate_style(icon.as_deref(), color.as_deref()).map_err(invalid)?;
        let sort_key = sort_key
            .as_deref()
            .map(check_sort_key)
            .transpose()
            .map_err(invalid)?;

        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let ws = store
            .create_workspace(
                &id,
                &name,
                &normalized_projects,
                color.as_deref(),
                icon.as_deref(),
                sort_key.as_deref(),
                now_ms(),
            )
            .await
            .map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(ws)
    }

    async fn workspace_update(
        &self,
        id: String,
        name: Option<String>,
        color: Option<String>,
        icon: Option<String>,
        sort_key: Option<String>,
        status: Option<String>,
    ) -> RpcResult<Workspace> {
        let id = check_workspace_id(&id).map_err(invalid)?;
        let name = name
            .as_deref()
            .map(check_workspace_name)
            .transpose()
            .map_err(invalid)?;
        if let Some(s) = &status
            && !STATUSES.contains(&s.as_str())
        {
            return Err(invalid(format!(
                "status must be one of {}",
                STATUSES.join(", ")
            )));
        }
        let color = clearable(color);
        let icon = clearable(icon);
        project::validate_style(
            icon.clone().flatten().as_deref(),
            color.clone().flatten().as_deref(),
        )
        .map_err(invalid)?;
        let sort_key = sort_key
            .as_deref()
            .map(check_sort_key)
            .transpose()
            .map_err(invalid)?;

        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let ws = store
            .update_workspace(
                &id,
                &WorkspacePatch {
                    name,
                    status,
                    sort_key,
                    color,
                    icon,
                },
            )
            .await
            .map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(ws)
    }

    async fn workspace_set_projects(
        &self,
        id: String,
        add: Option<Vec<String>>,
        remove: Option<Vec<String>>,
    ) -> RpcResult<Workspace> {
        let id = check_workspace_id(&id).map_err(invalid)?;
        let add = normalize_project_list(add).map_err(invalid)?;
        let remove = normalize_project_list(remove).map_err(invalid)?;
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let ws = store
            .set_workspace_projects(&id, &add, &remove)
            .await
            .map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(ws)
    }

    async fn workspace_archive(&self, id: String) -> RpcResult<WorkspaceArchived> {
        let id = check_workspace_id(&id).map_err(invalid)?;
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let projects_only_here = store.archive_workspace(&id).await.map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(WorkspaceArchived { projects_only_here })
    }

    async fn workspace_restore(&self, id: String) -> RpcResult<Workspace> {
        let id = check_workspace_id(&id).map_err(invalid)?;
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let ws = store.restore_workspace(&id).await.map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(ws)
    }

    async fn workspace_delete(&self, id: String) -> RpcResult<WorkspaceDeleted> {
        let id = check_workspace_id(&id).map_err(invalid)?;
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let deleted = store
            .delete_workspace(&id, now_ms())
            .await
            .map_err(stub_err)?;
        if deleted {
            self.rt.publish(WorkspacesChanged {}).await;
        }
        Ok(WorkspaceDeleted { deleted })
    }

    async fn get_workspace_environments(
        &self,
        workspace: String,
    ) -> RpcResult<WorkspaceEnvironments> {
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let environments = store
            .workspace_environments(&workspace)
            .await
            .map_err(stub_err)?;
        Ok(WorkspaceEnvironments { environments })
    }

    async fn set_workspace_environments(
        &self,
        ext: &Extensions,
        workspace: String,
        env: String,
        on: bool,
        mode: Option<String>,
    ) -> RpcResult<WorkspaceEnvironments> {
        if on && !secrets::rpc::human_press(ext) {
            return Err(jsonrpsee::types::ErrorObjectOwned::owned(
                rpc_core::UNAUTHORIZED,
                "enabling a workspace default environment needs the owner's press",
                None::<()>,
            ));
        }
        let workspace = check_workspace_id(&workspace).map_err(invalid)?;
        let env = check_env_name(&env).map_err(invalid)?;
        let mode = check_env_mode(mode.as_deref()).map_err(invalid)?;
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let environments = store
            .set_workspace_environment(&workspace, &env, on, &mode)
            .await
            .map_err(stub_err)?;
        self.rt.publish(WorkspacesChanged {}).await;
        Ok(WorkspaceEnvironments { environments })
    }

    async fn new_item_defaults(
        &self,
        workspace: Option<String>,
        project: Option<String>,
        last_project: Option<String>,
    ) -> RpcResult<NewItemDefaults> {
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        resolve_new_item_defaults(
            &store,
            workspace.as_deref(),
            project.as_deref(),
            last_project.as_deref(),
            None,
        )
        .await
        .map_err(stub_err)
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(WorkspacesApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::projects::ProjectPatch;

    /// Serialize tests that install into the process-wide `PROJECT_ENV_SOURCE`.
    static ENV_SOURCE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct EnvSourceGuard;
    impl Drop for EnvSourceGuard {
        fn drop(&mut self) {
            *PROJECT_ENV_SOURCE.write() = None;
        }
    }

    async fn open(name: &str) -> (Store, crate::TestDir) {
        let dir = crate::test_dir(name);
        let store = Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        (store, dir)
    }

    #[test]
    fn name_id_env_and_mode_validation() {
        assert_eq!(check_workspace_name("  Client A ").unwrap(), "Client A");
        assert!(check_workspace_name("").is_err());
        assert!(check_workspace_name("   ").is_err());
        assert!(check_workspace_name("a\nb").is_err());
        assert!(check_workspace_name(&"x".repeat(129)).is_err());
        assert_eq!(check_workspace_name(&"x".repeat(128)).unwrap().len(), 128);

        assert!(check_workspace_id("main").is_err());
        assert!(check_workspace_id("MAIN").is_err());
        assert!(check_workspace_id(" Main ").is_err());
        assert!(check_workspace_id("").is_err());
        assert!(check_workspace_id("ws\u{1f}1").is_err());
        assert_eq!(check_workspace_id(" ws-1 ").unwrap(), "ws-1");

        assert_eq!(check_env_name("prod-1").unwrap(), "prod-1");
        assert!(check_env_name("").is_err());
        assert!(check_env_name("-bad").is_err());
        assert!(check_env_name("BadCase").is_err());
        assert!(check_env_name(&"a".repeat(49)).is_err());

        assert_eq!(check_env_mode(None).unwrap(), "on");
        assert_eq!(check_env_mode(Some("on")).unwrap(), "on");
        assert_eq!(check_env_mode(Some("available")).unwrap(), "available");
        assert!(check_env_mode(Some("off")).is_err());
    }

    #[test]
    fn merge_environment_defaults_precedence_and_union() {
        // Empty -> Machine (empty).
        assert_eq!(merge_environment_defaults(None, &[], &[]), (vec![], vec![]));

        // Union of project + workspace: on ∪ on, available ∪ available, on beats available.
        let proj = vec![
            ("p-on".into(), "on".into()),
            ("shared-conflict".into(), "on".into()),
            ("p-avail".into(), "available".into()),
        ];
        let ws = vec![
            ("w-on".into(), "on".into()),
            ("shared-conflict".into(), "available".into()),
            ("w-avail".into(), "available".into()),
            ("ws-wins".into(), "on".into()),
        ];
        let proj_with_avail = [proj.as_slice(), &[("ws-wins".into(), "available".into())]].concat();
        let (on, avail) = merge_environment_defaults(None, &proj_with_avail, &ws);
        assert_eq!(on, ["p-on", "shared-conflict", "w-on", "ws-wins"]);
        assert_eq!(avail, ["p-avail", "w-avail"]);

        // Explicit caller override beats both project and workspace defaults.
        let explicit = vec!["custom-env".to_owned(), "p-avail".to_owned()];
        let (on, avail) = merge_environment_defaults(Some(&explicit), &proj_with_avail, &ws);
        assert_eq!(on, ["custom-env", "p-avail"]);
        assert_eq!(avail, ["w-avail"]);

        // Explicit empty slice overrides to Machine (no active envs).
        let (on, avail) = merge_environment_defaults(Some(&[]), &proj_with_avail, &ws);
        assert!(on.is_empty());
        assert_eq!(avail, ["p-avail", "w-avail"]);
    }

    #[tokio::test]
    async fn resolve_new_item_defaults_with_registered_source_and_archived_skips() {
        let _lock = ENV_SOURCE_TEST_LOCK.lock().await;
        let _guard = EnvSourceGuard;
        let (store, _dir) = open("ws-defaults").await;

        store
            .create_project("Alpha", &ProjectPatch::default())
            .await
            .unwrap();
        store
            .create_project(
                "ArchivedProj",
                &ProjectPatch {
                    status: Some("archived".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-1",
                "Work",
                &["ArchivedProj".into(), "Alpha".into()],
                None,
                None,
                None,
                10,
            )
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-1", "ws-on", true, "on")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-1", "shared", true, "available")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-1", "ws-avail", true, "available")
            .await
            .unwrap();

        // Unregistered project env source -> workspace defaults only; archived project skipped.
        let d = resolve_new_item_defaults(&store, Some("ws-1"), None, Some("ArchivedProj"), None)
            .await
            .unwrap();
        assert_eq!(d.project.as_deref(), Some("Alpha"));
        assert_eq!(d.environments, ["ws-on"]);
        assert_eq!(d.available, ["shared", "ws-avail"]);

        // Register project env source -> union with workspace defaults, on beats available.
        register_project_env_source(Arc::new(|_store, proj| {
            Box::pin(async move {
                Ok(match proj.as_str() {
                    "Alpha" => vec![
                        ("proj-on".into(), "on".into()),
                        ("shared".into(), "on".into()),
                        ("proj-avail".into(), "available".into()),
                    ],
                    _ => vec![],
                })
            })
        }));

        let d = resolve_new_item_defaults(&store, Some("ws-1"), None, None, None)
            .await
            .unwrap();
        assert_eq!(d.project.as_deref(), Some("Alpha"));
        assert_eq!(d.environments, ["proj-on", "shared", "ws-on"]);
        assert_eq!(d.available, ["proj-avail", "ws-avail"]);

        // Store/source error must propagate (fail closed) rather than silently widening to Machine.
        register_project_env_source(Arc::new(|_store, _proj| {
            Box::pin(async move { Err(anyhow::anyhow!("project env store unavailable")) })
        }));
        let err = resolve_new_item_defaults(&store, None, Some("Alpha"), None, None)
            .await
            .expect_err("project env source errors must fail closed");
        assert!(err.to_string().contains("project env store unavailable"));

        // Restore working source for remaining assertions.
        register_project_env_source(Arc::new(|_store, proj| {
            Box::pin(async move {
                Ok(match proj.as_str() {
                    "Alpha" => vec![
                        ("proj-on".into(), "on".into()),
                        ("shared".into(), "on".into()),
                        ("proj-avail".into(), "available".into()),
                    ],
                    _ => vec![],
                })
            })
        }));

        // Main / None lens with no project -> Machine (empty).
        let d = resolve_new_item_defaults(&store, Some("main"), None, None, None)
            .await
            .unwrap();
        assert_eq!(d, NewItemDefaults::default());

        // Main lens with explicit project -> project defaults only.
        let d = resolve_new_item_defaults(&store, None, Some("Alpha"), None, None)
            .await
            .unwrap();
        assert_eq!(d.project.as_deref(), Some("Alpha"));
        assert_eq!(d.environments, ["proj-on", "shared"]);
        assert_eq!(d.available, ["proj-avail"]);

        // Archived workspace contributes neither project nor environments.
        store.archive_workspace("ws-1").await.unwrap();
        let d = resolve_new_item_defaults(&store, Some("ws-1"), None, None, None)
            .await
            .unwrap();
        assert_eq!(d, NewItemDefaults::default());
    }
}
