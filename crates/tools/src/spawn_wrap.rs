//! Hooks connecting `crates/tools` (and `crates/agent`) to `crates/guard`
//! ([`SpawnWrap`], design doc 232 §13.3) and `crates/environments`
//! ([`EnvOverlay`], design doc 232 §15) without introducing circular crate
//! dependencies.
//!
//! Both hooks default to unset; bare sessions and builds without the plugins
//! incur only a cheap atomic/read-lock check with zero allocations.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One filesystem glob grant compiled into a [`GuardProfile`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardPathGrant {
    /// Absolute or `~`-prefixed glob pattern.
    pub glob: String,
    /// True for `readwrite`, false for `read`.
    pub write: bool,
}

impl access_rules::PathGrantLike for GuardPathGrant {
    fn glob(&self) -> &str {
        &self.glob
    }

    fn write(&self) -> bool {
        self.write
    }
}

/// Session-scoped sandbox + network-proxy policy compiled from active
/// environments (`guard: sandboxed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardProfile {
    /// Target session.
    pub session: SessionId,
    /// Active environment names contributing to this profile.
    pub env_names: Vec<String>,
    /// Materialized `<runtime>/env/<session>/` directory.
    pub config_dir: PathBuf,
    /// Session working directory.
    pub cwd: PathBuf,
    /// True when effective policy rules are `read_only`.
    pub read_only: bool,
    /// Filesystem grants merged across active environments.
    pub paths: Vec<GuardPathGrant>,
    /// Exact raw host rules from active environments.
    pub host_rules: Vec<String>,
    /// Unix socket connect grants merged across active environments (§19.2).
    #[serde(default)]
    pub sockets: Vec<PathBuf>,
    /// Whether OS keychain / secret-service access is granted (§19.2).
    #[serde(default)]
    pub keychain: bool,
    /// Loopback TCP ports guarded processes may bind (§19.2).
    #[serde(default)]
    pub allow_listen: Vec<u16>,
    /// Optional upstream HTTP proxy (`http://host:port`) the session proxy chains to (§19.2).
    #[serde(default)]
    pub upstream_proxy: Option<String>,
    /// Built-in sandbox presets active for this profile (e.g. `"toolchain-caches"`, §19.2).
    #[serde(default)]
    pub presets: Vec<String>,
    /// Enforcement fence level (`"open"` | `"standard"` | `"strict"`, §20.2, §23.3).
    #[serde(default = "default_guard_fence")]
    pub fence: String,
    /// Credential and sensitive paths denied in `open` and `standard` fences (§23.3).
    #[serde(default)]
    pub deny_paths: Vec<PathBuf>,
}

fn default_guard_fence() -> String {
    "open".to_owned()
}

impl Default for GuardProfile {
    fn default() -> Self {
        Self {
            session: SessionId(uuid::Uuid::nil()),
            env_names: Vec::new(),
            config_dir: PathBuf::new(),
            cwd: PathBuf::new(),
            read_only: false,
            paths: Vec::new(),
            host_rules: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            upstream_proxy: None,
            presets: Vec::new(),
            fence: default_guard_fence(),
            deny_paths: Vec::new(),
        }
    }
}

/// Loopback TCP relay mapping for an explicit `host:port` rule in `standard`/`strict`
/// fences (design doc 232 §23.3).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct RelayInfo {
    /// Exact upstream target (`host:port`, e.g. `db.example.com:5432`, `10.40.0.5:5432`).
    pub target: String,
    /// Local loopback TCP port listening on `127.0.0.1:<local_port>`.
    pub local_port: u16,
}

/// Unwrapped child-process launch parameters handed to [`SpawnWrap::wrap_command`].
#[derive(Clone, Debug)]
pub struct SpawnSpec {
    /// Target session.
    pub session: SessionId,
    /// Executable path or name.
    pub program: PathBuf,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Working directory for the child.
    pub cwd: PathBuf,
    /// Merged environment variables for the child.
    pub env: BTreeMap<String, String>,
    /// True when spawning inside a PTY (grants `/dev/tty`).
    pub is_pty: bool,
}

/// Rewritten command produced by [`SpawnWrap::wrap_command`] or
/// [`SpawnWrap::wrap_shell`].
#[derive(Clone, Debug)]
pub struct WrappedCommand {
    /// Trampoline executable (`t`).
    pub program: PathBuf,
    /// Trampoline argv (`guard-exec --policy <file> -- <program> <args...>`).
    pub args: Vec<String>,
    /// Environment including proxy variables.
    pub env: BTreeMap<String, String>,
    /// Optional policy file created for this spawn (unlinked by trampoline or on drop).
    pub policy_file: Option<PathBuf>,
}

/// Guard-mode process trampoline and per-session filtering proxy hook (232 §13.3).
/// Implemented by `crates/guard` and installed via [`install_spawn_wrap`].
#[async_trait::async_trait]
pub trait SpawnWrap: Send + Sync {
    /// Start or update the session's guard proxy and store its compiled profile.
    async fn configure_session(&self, profile: GuardProfile) -> anyhow::Result<()>;
    /// Tear down the session's guard proxy and remove its profile.
    async fn clear_session(&self, session: SessionId) -> anyhow::Result<()>;
    /// True if `session` currently has `guard: sandboxed` active.
    fn is_guarded(&self, session: SessionId) -> bool;
    /// Rewrite `spec` into `t guard-exec --policy <file> -- <program> <args...>`
    /// plus proxy env vars (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    /// Returns `Err` on unsupported OS (Windows) — never falls back silently.
    async fn wrap_command(&self, spec: SpawnSpec) -> anyhow::Result<WrappedCommand>;
    /// Execute one `shell()` script inside the sandboxed trampoline (`bash -c`),
    /// loading/persisting `cwd` and exported vars under `<config_dir>/shell-state.json`.
    async fn wrap_shell(
        &self,
        session: SessionId,
        script: &str,
        cwd: &Path,
        per_call_env: &BTreeMap<String, String>,
        persist_state: bool,
    ) -> anyhow::Result<WrappedCommand>;
    /// Loopback HTTP proxy URL (e.g. `http://127.0.0.1:<port>`) for `session` when guarded,
    /// used by in-daemon tools such as the headless browser (§17.1 H2).
    fn proxy_url(&self, _session: SessionId) -> Option<String> {
        None
    }
    /// Active loopback TCP relays for explicit `host:port` rules in `standard`/`strict`
    /// fences (§23.3).
    fn relays(&self, _session: SessionId) -> Vec<RelayInfo> {
        Vec::new()
    }
}

/// Materialized per-session environment overlay (232 §15, §19.2, §20.3).
#[derive(Clone, Debug)]
pub struct SessionOverlay {
    /// Active environment names in activation order.
    pub env_names: Vec<String>,
    /// Merged plain vars, expanded secrets, and generated file env vars.
    pub env: BTreeMap<String, String>,
    /// Per-session materialized config directory (`<runtime>/env/<session>/`).
    pub config_dir: Option<PathBuf>,
    /// Per-MCP-server environment variable overrides.
    pub mcp_env: BTreeMap<String, BTreeMap<String, String>>,
    /// MCP servers unhidden by active environments on this session.
    pub mcp_servers: Vec<String>,
    /// Strictest active policy rule (`normal` | `ask_writes` | `ask_all` | `read_only`).
    pub rules: Option<String>,
    /// Name of the environment that set `rules`.
    pub rules_env: Option<String>,
    /// True when any active environment has `guard: sandboxed`.
    pub guarded: bool,
    /// Merged path grants + login grants + preset grants (expanded `~`, §19.2).
    pub path_grants: Vec<GuardPathGrant>,
    /// Merged raw host rules across active environments (§19.2).
    pub host_rules: Vec<String>,
    /// Whether host automation tools are permitted while guarded (§17.1 H4, §19.2).
    pub allow_host_automation: bool,
    /// Enforcement fence level (`"open"` | `"standard"` | `"strict"`, §20.2, §20.3).
    pub fence: String,
    /// Credential and sensitive paths denied in `open` and `standard` fences (§20.3).
    pub deny_paths: Vec<PathBuf>,
}

impl Default for SessionOverlay {
    fn default() -> Self {
        Self {
            env_names: Vec::new(),
            env: BTreeMap::new(),
            config_dir: None,
            mcp_env: BTreeMap::new(),
            mcp_servers: Vec::new(),
            rules: None,
            rules_env: None,
            guarded: false,
            path_grants: Vec::new(),
            host_rules: Vec::new(),
            allow_host_automation: false,
            fence: default_guard_fence(),
            deny_paths: Vec::new(),
        }
    }
}

/// Wire summary of an active environment on a session (232 §13.2 / §13.4).
/// Matches `environments::ActiveEnvSummary` JSON shape identically without
/// pulling `crates/environments` into `crates/tools` or `crates/agent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveEnvSummary {
    /// Environment slug name.
    pub name: String,
    /// Human-readable display title.
    pub title: String,
    /// Palette color (`neutral` | `blue` | `green` | `orange` | `red` | `purple`).
    pub color: String,
    /// Policy rules (`normal` | `ask_writes` | `ask_all` | `read_only`).
    pub rules: String,
    /// Guard mode (`off` | `sandboxed` | `vm`).
    pub guard: String,
    /// Optional `auto_off` expiration timestamp (Unix ms).
    pub expires_at_ms: Option<i64>,
}

/// Wire response of `get_session_environments` / `set_session_environments`
/// (232 §13.2 / §13.4).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionEnvironmentsState {
    /// Active environments on this session.
    pub active: Vec<ActiveEnvSummary>,
    /// Subset of active environments inherited from the parent session.
    pub inherited: Vec<String>,
}

/// Environment overlay hook (232 §15). Implemented by `crates/environments` and
/// installed via [`install_env_overlay`].
#[async_trait::async_trait]
pub trait EnvOverlay: Send + Sync {
    /// Materialized overlay for `session`'s active environments; `None` when the session is bare.
    async fn overlay(&self, session: SessionId) -> anyhow::Result<Option<SessionOverlay>>;
    /// Active env names changed for `session` (toggle, auto-off, delete): rematerialize and
    /// reconfigure guard. Called by `set_session_environments` after persisting.
    async fn session_changed(&self, session: SessionId, active: Vec<String>) -> anyhow::Result<()>;

    /// Subset of `names` whose `policy.inherit_to_subagents` is true.
    /// Default is fail-closed (none inherited) unless overridden.
    async fn inheritable(&self, _names: &[String]) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Describe `active` environment names on `session` for the session-environments RPCs.
    /// Default builds minimal summaries from `overlay()` when available.
    async fn describe_active(
        &self,
        session: SessionId,
        active: &[String],
    ) -> anyhow::Result<Vec<ActiveEnvSummary>> {
        let ov = self.overlay(session).await.ok().flatten();
        Ok(active
            .iter()
            .map(|name| {
                let rules = ov
                    .as_ref()
                    .filter(|o| o.rules_env.as_deref() == Some(name.as_str()))
                    .and_then(|o| o.rules.clone())
                    .unwrap_or_else(|| "normal".to_owned());
                let guard = if ov.as_ref().is_some_and(|o| o.guarded) {
                    "sandboxed".to_owned()
                } else {
                    "off".to_owned()
                };
                ActiveEnvSummary {
                    name: name.clone(),
                    title: name.clone(),
                    color: "neutral".to_owned(),
                    rules,
                    guard,
                    expires_at_ms: None,
                }
            })
            .collect())
    }

    /// Validate that `name` exists and is `approved` before activating it on `session`.
    /// Default allows; `crates/environments` overrides to enforce `status == Approved`.
    async fn validate_activate(&self, _session: SessionId, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

static SPAWN_WRAP: RwLock<Option<Arc<dyn SpawnWrap>>> = RwLock::new(None);
static ENV_OVERLAY: RwLock<Option<Arc<dyn EnvOverlay>>> = RwLock::new(None);
static SESSION_RULES: RwLock<Option<HashMap<SessionId, (String, String)>>> = RwLock::new(None);
static SESSION_MCP_SERVERS: RwLock<Option<HashMap<SessionId, Vec<String>>>> = RwLock::new(None);
static SESSION_OVERLAYS: RwLock<Option<HashMap<SessionId, SessionOverlay>>> = RwLock::new(None);

/// Install (or replace) the process-wide [`SpawnWrap`] implementation.
pub fn install_spawn_wrap(wrap: Arc<dyn SpawnWrap>) {
    *SPAWN_WRAP
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wrap);
}

/// Clear the installed [`SpawnWrap`] (tests).
#[cfg(test)]
pub(crate) fn clear_spawn_wrap() {
    *SPAWN_WRAP
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Read the installed [`SpawnWrap`], if any.
#[must_use]
pub fn spawn_wrap() -> Option<Arc<dyn SpawnWrap>> {
    SPAWN_WRAP
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Install (or replace) the process-wide [`EnvOverlay`] implementation.
pub fn install_env_overlay(o: Arc<dyn EnvOverlay>) {
    *ENV_OVERLAY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(o);
}

/// Clear the installed [`EnvOverlay`] (tests).
#[cfg(test)]
pub(crate) fn clear_env_overlay() {
    *ENV_OVERLAY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Read the installed [`EnvOverlay`], if any.
#[must_use]
pub fn env_overlay() -> Option<Arc<dyn EnvOverlay>> {
    ENV_OVERLAY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Cheap sync read used by the policy path (`ToolRegistry::effective`).
/// Returns `(rules, env_name)` when an active environment enforces policy on `session`.
#[must_use]
pub fn session_rules(session: SessionId) -> Option<(String, String)> {
    SESSION_RULES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session).cloned())
}

/// Update the cached policy `(rules, env_name)` for `session`; `None` clears it.
pub fn set_session_rules(session: SessionId, rules: Option<(String, String)>) {
    let mut guard = SESSION_RULES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match rules {
        Some(pair) => {
            guard.get_or_insert_with(HashMap::new).insert(session, pair);
        }
        None => {
            if let Some(map) = guard.as_mut() {
                map.remove(&session);
            }
        }
    }
}

/// Cheap sync check used by `ToolRegistry` to unhide MCP servers enabled by an
/// active environment on `session`.
#[must_use]
pub fn session_unhides_mcp_server(session: SessionId, server: &str) -> bool {
    SESSION_MCP_SERVERS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session))
        .is_some_and(|servers| servers.iter().any(|s| s == server))
}

/// Update the cached list of MCP servers unhidden by active environments on `session`.
pub fn set_session_mcp_servers(session: SessionId, servers: Vec<String>) {
    let mut guard = SESSION_MCP_SERVERS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if servers.is_empty() {
        if let Some(map) = guard.as_mut() {
            map.remove(&session);
        }
    } else {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(session, servers);
    }
}

/// Cheap sync read of the cached [`SessionOverlay`] for `session`, if any.
#[must_use]
pub fn cached_session_overlay(session: SessionId) -> Option<SessionOverlay> {
    SESSION_OVERLAYS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session).cloned())
}

/// Cheap sync check: `true` when `session` currently has `guard: sandboxed` active.
#[must_use]
pub fn session_is_guarded(session: SessionId) -> bool {
    if SESSION_OVERLAYS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session))
        .is_some_and(|ov| ov.guarded)
    {
        return true;
    }
    spawn_wrap().is_some_and(|w| w.is_guarded(session))
}

/// Sync [`session_rules`], [`session_unhides_mcp_server`], and [`cached_session_overlay`]
/// caches from a fetched [`SessionOverlay`].
pub fn sync_overlay_cache(session: SessionId, overlay: Option<&SessionOverlay>) {
    match overlay {
        Some(ov) => {
            let rules = match (&ov.rules, &ov.rules_env) {
                (Some(r), Some(env)) if r != "normal" => Some((r.clone(), env.clone())),
                (Some(r), None) if r != "normal" => Some((
                    r.clone(),
                    ov.env_names
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "environment".to_owned()),
                )),
                _ => None,
            };
            set_session_rules(session, rules);
            set_session_mcp_servers(session, ov.mcp_servers.clone());
            SESSION_OVERLAYS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(HashMap::new)
                .insert(session, ov.clone());
        }
        None => {
            set_session_rules(session, None);
            set_session_mcp_servers(session, Vec::new());
            if let Some(map) = SESSION_OVERLAYS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
            {
                map.remove(&session);
            }
        }
    }
}

/// Resolve `overlay.env` plus any `config_dir`-derived env vars (`THEUTH_ENV_DIR`
/// and `{{env_file:<filename>}}` substitutions) into a fresh per-call map.
#[must_use]
pub fn resolved_overlay_env(overlay: &SessionOverlay) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in &overlay.env {
        let resolved = match &overlay.config_dir {
            Some(dir) => expand_env_file_placeholders(v, dir),
            None => v.clone(),
        };
        out.insert(k.clone(), resolved);
    }
    if let Some(dir) = &overlay.config_dir {
        out.entry("THEUTH_ENV_DIR".to_owned())
            .or_insert_with(|| dir.to_string_lossy().into_owned());
    }
    out
}

/// Replace `{{env_file:<filename>}}` occurrences with `<config_dir>/<filename>`.
pub(crate) fn expand_env_file_placeholders(input: &str, config_dir: &Path) -> String {
    const PREFIX: &str = "{{env_file:";
    const SUFFIX: &str = "}}";
    if !input.contains(PREFIX) {
        return input.to_owned();
    }
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(PREFIX) {
        result.push_str(&rest[..start]);
        let after = &rest[start + PREFIX.len()..];
        if let Some(end) = after.find(SUFFIX) {
            let filename = after[..end].trim();
            if !filename.is_empty() && !filename.contains('/') && !filename.contains('\\') {
                result.push_str(&config_dir.join(filename).to_string_lossy());
            } else {
                result.push_str(&rest[start..start + PREFIX.len() + end + SUFFIX.len()]);
            }
            rest = &after[end + SUFFIX.len()..];
        } else {
            result.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    result.push_str(rest);
    result
}

/// Fetch the materialized overlay for `session` (updating the sync policy/MCP
/// caches as a side-effect). Falls back to [`cached_session_overlay`] when no
/// [`EnvOverlay`] hook is installed.
pub async fn fetch_session_overlay(session: SessionId) -> anyhow::Result<Option<SessionOverlay>> {
    let Some(hook) = env_overlay() else {
        return Ok(cached_session_overlay(session));
    };
    let ov = hook.overlay(session).await?;
    sync_overlay_cache(session, ov.as_ref());
    Ok(ov)
}
