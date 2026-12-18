//! Runtime hooks bridging `crates/agent` (and `crates/schedule`) to `crates/environments`
//! without introducing circular crate dependencies (design doc 232 §17.4, §21–§23).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::store::Store;

/// Wire summary of one active environment on a session (232 §19.1, §23.1, §23.2).
/// Matches `environments::ActiveEnvSummary` JSON shape identically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionActiveEnv {
    /// Environment slug name.
    pub name: String,
    /// Human-readable display title.
    pub title: String,
    /// Palette color (`neutral` | `blue` | `green` | `orange` | `red` | `purple`).
    pub color: String,
    /// Policy rules (`normal` | `ask_writes` | `ask_all` | `read_only`).
    pub rules: String,
    /// Derived guard mode (`off` | `sandboxed` | `vm`).
    pub guard: String,
    /// Optional `auto_off` expiration timestamp (Unix ms).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub expires_at_ms: Option<i64>,
    /// True when any `login` primitive needs sign-in (§16.3, §19.1).
    #[serde(default)]
    pub needs_login: bool,
    /// Earliest known credential expiry across logins (Unix ms, §17.3 A3, §19.1).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub login_expires_at_ms: Option<i64>,
    /// Parent environment name (`"machine"` by default, §20.1, §23.1).
    #[serde(default = "default_parent")]
    pub parent: String,
    /// Containment fence (`"open"` | `"standard"` | `"strict"`, §20.2, §23.1).
    #[serde(default = "default_fence")]
    pub fence: String,
    /// True when this environment definition is archived (§21.3, §23.1).
    #[serde(default)]
    pub archived: bool,
    /// True when this session is paused because this active env was archived/deleted (§21.3, §23.1).
    #[serde(default)]
    pub paused: bool,
}

fn default_parent() -> String {
    "machine".to_owned()
}

fn default_fence() -> String {
    "open".to_owned()
}

/// Extended wire response of `get_session_environments` / `set_session_environments`
/// (design doc 232 §13.4, §17.4 L5, §22, §23.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionEnvironmentsResponse {
    /// Active environments on this session.
    pub active: Vec<SessionActiveEnv>,
    /// Subset of active environments inherited from the parent session.
    pub inherited: Vec<String>,
    /// Environments queued to turn off once current jobs finish (`when: "after_jobs"`, §17.4 L5).
    #[serde(default)]
    pub pending_off: Vec<String>,
    /// Count of running env-bound background jobs/PTYs per active environment (§17.4 L5).
    #[serde(default)]
    pub running_jobs: BTreeMap<String, u32>,
    /// Project/workspace `available` environments offered as one-tap chips (§22, §23.2).
    #[serde(default)]
    pub available: Vec<String>,
}

/// Hook implemented by `crates/environments` and installed at plugin startup.
#[async_trait::async_trait]
pub trait EnvRuntimeHook: Send + Sync {
    /// Describe `active` environment names on `session` with full §23.1 metadata.
    async fn describe_active(
        &self,
        session: SessionId,
        active: &[String],
    ) -> anyhow::Result<Vec<SessionActiveEnv>>;

    /// Fast sync check: true when `name` is currently `EnvStatus::Archived`.
    fn is_archived(&self, name: &str) -> bool;

    /// Fast sync check: true when `name` exists on this machine (or is `"machine"`, 232 §25).
    /// Defaults to `true` when no local store is queried (e.g. test doubles).
    fn exists(&self, _name: &str) -> bool {
        true
    }

    /// 232 §17.4 L3: validate `env_names` for an unattended schedule run (rejects missing,
    /// draft, archived, `ask_all`, or failing `login.check` probes with a user-facing reason).
    async fn check_schedule_environments(&self, env_names: &[String]) -> Result<(), String>;

    /// 232 §17.4 L4: rematerialize `active` environments on this engine after a session move;
    /// missing paths or failing logins fail closed and record into Checks.
    async fn session_moved(&self, session: SessionId, active: &[String]) -> anyhow::Result<()>;

    /// 232 §17.4 L8: tear down materialized dir, timers, guard proxy, and allow patterns on end.
    async fn session_ended(&self, session: SessionId);

    /// 232 §21.4: concise summary of `active` environments for the per-turn agent context line,
    /// e.g. `"acme-prod (fence standard, rules ask_all)"`.
    fn context_summary(&self, session: SessionId, active: &[String]) -> Option<String>;
}

static HOOK: RwLock<Option<Arc<dyn EnvRuntimeHook>>> = RwLock::new(None);
static PENDING_OFF: RwLock<Option<HashMap<SessionId, Vec<String>>>> = RwLock::new(None);
static SESSION_LENS: RwLock<Option<HashMap<SessionId, String>>> = RwLock::new(None);

/// Install the process-wide [`EnvRuntimeHook`] (called by `EnvironmentsPlugin::start`).
pub fn install_env_runtime_hook(hook: Arc<dyn EnvRuntimeHook>) {
    *HOOK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
}

/// Clear the process-wide [`EnvRuntimeHook`] (for tests).
pub fn clear_env_runtime_hook() {
    *HOOK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Read the installed [`EnvRuntimeHook`], if any.
#[must_use]
pub fn env_runtime_hook() -> Option<Arc<dyn EnvRuntimeHook>> {
    HOOK.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// True when the installed environments service marks `name` as archived (§21.3).
#[must_use]
pub fn is_env_archived(name: &str) -> bool {
    env_runtime_hook().is_some_and(|h| h.is_archived(name))
}

/// True when `name` is defined on this machine (or no environments runtime is installed, 232 §25).
#[must_use]
pub fn is_env_defined_here(name: &str) -> bool {
    env_runtime_hook().is_none_or(|h| h.exists(name))
}

/// Record the workspace lens name in which `session` was created (§21.4 provenance).
pub fn set_session_created_lens(session: SessionId, lens: Option<String>) {
    let mut g = SESSION_LENS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match lens.filter(|s| !s.trim().is_empty()) {
        Some(l) => {
            g.get_or_insert_with(HashMap::new).insert(session, l);
        }
        None => {
            if let Some(m) = g.as_mut() {
                m.remove(&session);
            }
        }
    }
}

/// Return the workspace lens name in which `session` was created, if known (§21.4).
#[must_use]
pub fn session_created_lens(session: SessionId) -> Option<String> {
    SESSION_LENS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session).cloned())
}

/// Queue `env_name` for deferred off-toggle on `session` (`when: "after_jobs"`, §17.4 L5).
pub fn mark_pending_off(session: SessionId, env_name: &str) {
    let mut g = PENDING_OFF
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = g
        .get_or_insert_with(HashMap::new)
        .entry(session)
        .or_default();
    if !list.iter().any(|n| n == env_name) {
        list.push(env_name.to_owned());
    }
}

/// Remove `env_name` from `session`'s pending-off list.
pub fn clear_pending_off(session: SessionId, env_name: &str) {
    let mut g = PENDING_OFF
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(m) = g.as_mut()
        && let Some(list) = m.get_mut(&session)
    {
        list.retain(|n| n != env_name);
        if list.is_empty() {
            m.remove(&session);
        }
    }
}

/// Clear all pending-off entries for `session`.
pub fn clear_all_pending_off(session: SessionId) {
    if let Some(m) = PENDING_OFF
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        m.remove(&session);
    }
}

/// Return all environments currently queued for deferred off-toggle on `session`.
#[must_use]
pub fn pending_off_for(session: SessionId) -> Vec<String> {
    PENDING_OFF
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session))
        .cloned()
        .unwrap_or_default()
}

/// Count live env-bound background jobs/PTYs running in `session` (§17.4 L5).
pub async fn count_running_session_jobs(session: SessionId) -> u32 {
    let Some(jobs) = kameo::actor::ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
        .ok()
        .flatten()
    else {
        return 0;
    };
    let Ok(counts) = jobs.ask(tools::JobCounts(vec![session])).await else {
        return 0;
    };
    counts
        .get(&session)
        .map_or(0, |(pipes, ptys)| u32::from(*pipes) + u32::from(*ptys))
}

/// Build the per-environment `running_jobs` map for `active_names` on `session` (§23.2).
pub async fn running_jobs_map(
    session: SessionId,
    active_names: &[String],
) -> BTreeMap<String, u32> {
    if active_names.is_empty() {
        return BTreeMap::new();
    }
    let count = count_running_session_jobs(session).await;
    if count == 0 {
        return BTreeMap::new();
    }
    active_names
        .iter()
        .map(|name| (name.clone(), count))
        .collect()
}

/// 232 §17.4 L4: notify the environments runtime that `session` moved onto this engine.
pub async fn notify_session_moved(store: &Store, session: SessionId) {
    let Ok(active) = store.session_environments(session).await else {
        return;
    };
    if active.is_empty() {
        return;
    }
    if let Some(hook) = env_runtime_hook() {
        if let Err(e) = hook.session_moved(session, &active).await {
            tracing::warn!(%session, "environments: session move rematerialization failed: {e:#}");
        }
    } else if let Some(ov) = tools::spawn_wrap::env_overlay()
        && let Err(e) = ov.session_changed(session, active).await
    {
        tracing::warn!(%session, "environments: fallback session move reconcile failed: {e:#}");
    }
}

/// 232 §17.4 L8: notify the environments runtime that `session` ended or moved away.
pub async fn notify_session_ended(session: SessionId) {
    clear_all_pending_off(session);
    set_session_created_lens(session, None);
    tools::registry::set_session_env_paused(session, None);
    tools::registry::clear_env_allow_patterns(session);
    if let Some(hook) = env_runtime_hook() {
        hook.session_ended(session).await;
    } else {
        tools::spawn_wrap::sync_overlay_cache(session, None);
        if let Some(wrap) = tools::spawn_wrap::spawn_wrap() {
            let _ = wrap.clear_session(session).await;
        }
    }
}

/// 232 §21.4: build the per-turn agent context line strictly from the **session**
/// (never the UI's active lens):
/// `project: <p> · environments: <a, b> (fence open|standard|strict, rules …)`
/// plus ` · created in lens <name>` when known.
///
/// Returns `None` for bare sessions with no project, no active environments, and no lens
/// provenance so existing bare-session prompts stay byte-identical.
pub async fn session_context_line(store: &Store, session: SessionId) -> Option<String> {
    let row = store.session(session).await.ok().flatten();
    let project = row
        .as_ref()
        .and_then(|r| r.project.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let active = store
        .session_environments(session)
        .await
        .unwrap_or_default();
    let lens = session_created_lens(session);

    if project.is_none() && active.is_empty() && lens.is_none() {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = project {
        parts.push(format!("project: {p}"));
    }
    if active.is_empty() {
        parts.push("environments: machine (fence open, rules normal)".to_owned());
    } else if let Some(summary) =
        env_runtime_hook().and_then(|h| h.context_summary(session, &active))
    {
        parts.push(format!("environments: {summary}"));
    } else {
        let rules = tools::spawn_wrap::session_rules(session)
            .map(|(r, _)| r)
            .unwrap_or_else(|| "normal".to_owned());
        let fence = if tools::spawn_wrap::session_is_guarded(session) {
            "standard"
        } else {
            "open"
        };
        let example = active.first().map(String::as_str).unwrap_or("<name>");
        parts.push(format!(
            "environments: {} (fence {fence}, rules {rules}) — pass env: [\"{example}\"] on shell/start commands that need an environment's credentials; omit env when not needed",
            active.join(", ")
        ));
    }
    if let Some(l) = lens {
        parts.push(format!("created in lens {l}"));
    }

    Some(parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn context_line_reflects_session_project_envs_and_lens_only() {
        let store = Store::open_memory().await.unwrap();
        let bare = SessionId::new();
        store
            .create_session(bare, "bare", None, None, None)
            .await
            .unwrap();
        assert_eq!(session_context_line(&store, bare).await, None);

        let s = SessionId::new();
        store
            .create_session(s, "work", None, None, None)
            .await
            .unwrap();
        store.set_project(s, Some("acme")).await.unwrap();
        store
            .set_session_environments(s, &["acme-prod".to_owned()])
            .await
            .unwrap();
        set_session_created_lens(s, Some("Ops".to_owned()));

        let line = session_context_line(&store, s).await.expect("context line");
        assert!(line.contains("project: acme"), "{line}");
        assert!(line.contains("environments: acme-prod"), "{line}");
        assert!(line.contains(r#"env: ["acme-prod"]"#), "{line}");
        assert!(line.contains("created in lens Ops"), "{line}");

        set_session_created_lens(s, None);
    }
}
