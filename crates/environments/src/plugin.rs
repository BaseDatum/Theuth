//! `EnvironmentsService`, Kameo actor, `EnvOverlay` implementation, auto-off timers,
//! `env_test` runner, and `EnvironmentsPlugin` (design doc 232 §5, §6, §8, §9, §15).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use chrono::{SecondsFormat, Utc};
use kameo::actor::Spawn as _;
use kameo::message::{Context, Message};
use parking_lot::{Mutex, RwLock};
use runtime::{Runtime, SessionId};
use tools::spawn_wrap::{
    ActiveEnvSummary as WireActiveEnvSummary, EnvOverlay, GuardProfile, PerEnvOverlay,
    SessionOverlay, install_env_overlay, spawn_wrap, sync_overlay_cache,
};
use wire::RuntimeWire as _;

use crate::login::LoginRunner;
use crate::materialize::{
    ToolsSecretExpander, cleanup_session_dir, compute_deny_paths, compute_effective_confinement,
    default_runtime_root, explicit_path_grants, materialize_in, materialize_single_with,
    materialize_with, merge_policy, prune_session_env_dirs, resolved_sockets, sweep_runtime_dir,
};
use crate::model::{
    AccessDecision, AccessRequest, AccessRequestDecision, AccessRequestItemInput,
    AccessRequestScope, AccessSearchResult, ActiveEnvSummary, AddAllowPatternResult, CheckItem,
    CheckKind, CheckReport, DeleteEnvironmentResult, EnvStatus, Environment, EnvironmentChangeKind,
    EnvironmentSummary, EnvironmentsEvent, ExplainResult, ExplainTarget, Fence, GuardMode,
    LoginStatus, MachineInventory, MaterializedEnv, PolicyRules, Primitive,
    RevokeAllowPatternResult, SessionEnvironmentsState,
};
use crate::store::{ENVIRONMENTS_DIR, EnvStore, StoreError};
use crate::wildcard::{explain, explain_with_relays};

/// Kameo registry name of [`EnvironmentsActor`].
pub const ENVIRONMENTS_ACTOR: &str = "environments";

/// Maximum duration for a single `env_test` command probe.
const TEST_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Periodic login health-check interval for active environments (§16.2).
const LOGIN_CHECK_INTERVAL: Duration = Duration::from_secs(600);

/// Maximum `auto_off` extension window (8 hours).
pub const MAX_EXTEND_MINUTES: u64 = 8 * 60;
const MAX_EXTEND_DURATION: Duration = Duration::from_secs(MAX_EXTEND_MINUTES * 60);

/// Reply wrapper carrying the shared [`EnvironmentsService`].
#[derive(Clone, kameo::Reply)]
pub struct ServiceHandle(pub Arc<EnvironmentsService>);

/// Ask [`EnvironmentsActor`] for its shared [`EnvironmentsService`].
#[derive(Clone, Copy, Debug, Default)]
pub struct GetService;

/// Kameo actor registered under [`ENVIRONMENTS_ACTOR`].
#[derive(kameo::Actor)]
pub struct EnvironmentsActor {
    service: Arc<EnvironmentsService>,
}

impl EnvironmentsActor {
    /// Wrap `service` in an actor.
    #[must_use]
    pub fn new(service: Arc<EnvironmentsService>) -> Self {
        Self { service }
    }
}

impl Message<GetService> for EnvironmentsActor {
    type Reply = ServiceHandle;

    async fn handle(&mut self, _: GetService, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        ServiceHandle(self.service.clone())
    }
}

#[derive(Clone)]
struct SessionRuntimeState {
    active_names: Vec<String>,
    #[allow(dead_code)]
    materialized: MaterializedEnv,
    overlay: SessionOverlay,
    expires_at_ms: HashMap<String, i64>,
}

/// Core environments runtime service shared by RPC handlers, agent tools, and the `EnvOverlay` hook.
pub struct EnvironmentsService {
    store: EnvStore,
    rt: Runtime,
    runtime_root: PathBuf,
    vault: RwLock<Option<Arc<secrets::Vault>>>,
    sessions: RwLock<HashMap<SessionId, SessionRuntimeState>>,
    /// Ephemeral per-session access grants (`(env_name, primitive)`), cleared on session end or
    /// when `env_name` is toggled off (§24.3).
    session_grants: RwLock<HashMap<SessionId, Vec<(String, Primitive)>>>,
    timers: Mutex<HashMap<(SessionId, String), tokio::task::JoinHandle<()>>>,
    /// Per-request-id async mutexes serializing `resolve_access_request` (B3).
    resolve_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    login_runner: Arc<LoginRunner>,
    /// Test-only per-service `SpawnWrap` override so parallel unit tests never race on the
    /// process-wide `SPAWN_WRAP` global.
    #[cfg(test)]
    spawn_wrap_override: RwLock<Option<Option<Arc<dyn tools::spawn_wrap::SpawnWrap>>>>,
    /// Test-only counter incremented whenever `CloseSessionEnvMcp` + `BumpHiddenEpoch` fires (M6).
    #[cfg(test)]
    mcp_notify_count: std::sync::atomic::AtomicUsize,
}

impl EnvironmentsService {
    /// Create a new service backed by `store` and `runtime_root`.
    #[must_use]
    pub fn new(store: EnvStore, rt: Runtime, runtime_root: PathBuf) -> Self {
        Self {
            store,
            rt,
            runtime_root,
            vault: RwLock::new(None),
            sessions: RwLock::new(HashMap::new()),
            session_grants: RwLock::new(HashMap::new()),
            timers: Mutex::new(HashMap::new()),
            resolve_locks: Mutex::new(HashMap::new()),
            login_runner: Arc::new(LoginRunner::new()),
            #[cfg(test)]
            spawn_wrap_override: RwLock::new(None),
            #[cfg(test)]
            mcp_notify_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Return the per-request-id async mutex serializing `resolve_access_request` (B3).
    pub(crate) fn access_request_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.resolve_locks.lock();
        map.entry(id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Resolve the active `SpawnWrap` implementation (respecting test-only per-instance override).
    pub(crate) fn current_spawn_wrap(&self) -> Option<Arc<dyn tools::spawn_wrap::SpawnWrap>> {
        #[cfg(test)]
        if let Some(over) = self.spawn_wrap_override.read().as_ref() {
            return over.clone();
        }
        spawn_wrap()
    }

    /// Test-only: install a per-instance `SpawnWrap` override (`Some(wrap)` or `None`).
    #[cfg(test)]
    pub(crate) fn set_test_spawn_wrap(&self, wrap: Option<Arc<dyn tools::spawn_wrap::SpawnWrap>>) {
        *self.spawn_wrap_override.write() = Some(wrap);
    }

    /// Test-only: number of times `notify_mcp_and_registry` fired on this service.
    #[cfg(test)]
    pub(crate) fn test_mcp_notify_count(&self) -> usize {
        self.mcp_notify_count
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Return `true` when `session` is currently operating inside a guarded environment (B2).
    #[must_use]
    pub fn is_session_guarded(&self, session: SessionId) -> bool {
        self.sessions.read().get(&session).is_some_and(|s| {
            s.overlay.guarded
                || s.active_names
                    .iter()
                    .any(|n| n != crate::model::MACHINE_ENV_NAME)
        }) || tools::spawn_wrap::cached_session_overlay(session).is_some_and(|o| {
            o.guarded
                || o.env_names
                    .iter()
                    .any(|n| n != crate::model::MACHINE_ENV_NAME)
        }) || self
            .current_spawn_wrap()
            .is_some_and(|w| w.is_guarded(session))
    }

    /// M6: notify the MCP actor to drop per-env MCP instances for `session` and bump the
    /// `ToolRegistry` hidden-tools epoch whenever the session's MCP set or guard policy changes.
    async fn notify_mcp_and_registry(&self, session: SessionId) {
        #[cfg(test)]
        self.mcp_notify_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        if let Ok(Some(mcp)) = kameo::actor::ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
            && let Err(e) = mcp.tell(tools::CloseSessionEnvMcp { session }).await
        {
            tracing::warn!(%session, "environments: CloseSessionEnvMcp failed: {e}");
        }
        if let Ok(Some(reg)) =
            kameo::actor::ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
            && let Err(e) = reg.tell(tools::BumpHiddenEpoch).await
        {
            tracing::warn!(%session, "environments: BumpHiddenEpoch failed: {e}");
        }
    }

    /// Underlying YAML store.
    #[must_use]
    pub fn store(&self) -> &EnvStore {
        &self.store
    }

    /// Runtime handle.
    #[must_use]
    pub fn runtime(&self) -> &Runtime {
        &self.rt
    }

    /// Shared login health checker & runner (§16.2, §19.3).
    #[must_use]
    pub fn login_runner(&self) -> &Arc<LoginRunner> {
        &self.login_runner
    }

    /// Current engine identifier used for `machine.<engine>.inventory.yaml` (§20.1).
    #[must_use]
    pub fn engine_id(&self) -> String {
        let m = platform::process::machine();
        if !m.name.trim().is_empty() {
            m.name.clone()
        } else {
            "local".to_owned()
        }
    }

    /// Read this engine's [`MachineInventory`] (§20.1, §23.2).
    pub fn get_machine_inventory(&self) -> Result<MachineInventory, StoreError> {
        let eng = self.engine_id();
        self.store.get_machine_inventory(&eng)
    }

    /// Write this engine's [`MachineInventory`] (metadata only, §20.1, §23.2).
    pub fn put_machine_inventory(
        &self,
        inv: MachineInventory,
    ) -> Result<MachineInventory, StoreError> {
        let eng = self.engine_id();
        self.store.put_machine_inventory(inv, &eng)
    }

    /// 232 §17.4 L6 / §23.2: add a per-session, per-environment command prefix allow pattern
    /// in memory and persisted on disk.
    pub fn add_allow_pattern(
        &self,
        session: SessionId,
        env: String,
        prefix: String,
        ttl_secs: u64,
    ) -> Result<AddAllowPatternResult, StoreError> {
        let pat = tools::registry::add_env_allow_pattern(session, env, prefix, ttl_secs)
            .map_err(StoreError::Invalid)?;
        let all = tools::registry::list_env_allow_patterns(session);
        self.store.save_allow_patterns(session, &all)?;
        Ok(AddAllowPatternResult {
            id: pat.id,
            expires_at_ms: pat.expires_at_ms,
        })
    }

    /// 232 §23.2: list active allow patterns for `session` (hydrating from disk if needed).
    #[must_use]
    pub fn list_allow_patterns(&self, session: SessionId) -> Vec<tools::registry::EnvAllowPattern> {
        let mem = tools::registry::list_env_allow_patterns(session);
        if !mem.is_empty() {
            return mem;
        }
        let disk = self.store.load_allow_patterns(session);
        if !disk.is_empty() {
            tools::registry::restore_env_allow_patterns(session, disk);
            return tools::registry::list_env_allow_patterns(session);
        }
        Vec::new()
    }

    /// 232 §23.2: revoke one allow pattern by `id` for `session`.
    pub fn revoke_allow_pattern(
        &self,
        session: SessionId,
        id: &str,
    ) -> Result<RevokeAllowPatternResult, StoreError> {
        // Ensure persisted patterns are loaded into memory before revoking.
        let _ = self.list_allow_patterns(session);
        let revoked = tools::registry::revoke_env_allow_pattern(session, id);
        if revoked {
            let remaining = tools::registry::list_env_allow_patterns(session);
            self.store.save_allow_patterns(session, &remaining)?;
        }
        Ok(RevokeAllowPatternResult { revoked })
    }

    /// Attach the process secrets vault once it opens so materialized secrets are registered
    /// with the output scrubber (`Vault::remember_external`).
    pub fn attach_vault(&self, vault: Arc<secrets::Vault>) {
        *self.vault.write() = Some(vault);
    }

    fn current_vault(&self) -> Option<Arc<secrets::Vault>> {
        self.vault.read().clone()
    }

    /// Expose the attached vault handle for metadata-only discovery (`vault.list()`, §24.1).
    pub(crate) fn vault_handle(&self) -> Option<Arc<secrets::Vault>> {
        self.current_vault()
    }

    /// Active environment names currently mounted on `session`.
    #[must_use]
    pub fn active_env_names_for_session(&self, session: SessionId) -> Vec<String> {
        self.sessions
            .read()
            .get(&session)
            .map(|s| s.active_names.clone())
            .unwrap_or_default()
    }

    /// Current materialized [`SessionOverlay`] for `session`, if any.
    #[must_use]
    pub fn session_overlay(&self, session: SessionId) -> Option<SessionOverlay> {
        self.sessions
            .read()
            .get(&session)
            .map(|s| s.overlay.clone())
    }

    /// Record ephemeral per-session primitives for `(session, env)` (cleared on session end or
    /// env toggle-off, §24.3).
    pub fn add_ephemeral_session_grants(
        &self,
        session: SessionId,
        env_name: &str,
        adds: &[Primitive],
    ) {
        let mut guard = self.session_grants.write();
        let entry = guard.entry(session).or_default();
        for prim in adds {
            let pair = (env_name.to_owned(), prim.clone());
            if !entry.contains(&pair) {
                entry.push(pair);
            }
        }
    }

    /// All active ephemeral primitives currently granted to `session` (§24.3).
    #[must_use]
    pub fn ephemeral_grants_for_session(&self, session: SessionId) -> Vec<Primitive> {
        self.session_grants
            .read()
            .get(&session)
            .map(|pairs| pairs.iter().map(|(_, p)| p.clone()).collect())
            .unwrap_or_default()
    }

    /// Search available access metadata across vault, external managers, Machine inventory,
    /// configured MCP servers, and approved environments (§24.1). Never returns secret values.
    pub async fn search_access(
        &self,
        session: SessionId,
        query: Option<&str>,
        kinds: Option<&[String]>,
    ) -> Vec<AccessSearchResult> {
        let sources = crate::access::collect_search_sources(self, session, query).await;
        let active = self.active_env_names_for_session(session);
        let ephemeral = self.ephemeral_grants_for_session(session);
        crate::access::search_access_with_sources(&sources, &active, &ephemeral, query, kinds)
    }

    /// Create or dedupe a pending access request (§24.2).
    pub async fn request_access(
        self: &Arc<Self>,
        session: SessionId,
        env: Option<String>,
        items: Vec<AccessRequestItemInput>,
        reason: String,
        scope: AccessRequestScope,
    ) -> Result<(AccessRequest, bool), StoreError> {
        crate::access::create_or_dedupe_access_request(self, session, env, items, reason, scope)
            .await
    }

    /// List replicated access requests (§24.3).
    pub fn list_access_requests(
        &self,
        session: Option<SessionId>,
        pending_only: bool,
    ) -> Result<Vec<AccessRequest>, StoreError> {
        self.store.list_access_requests(session, pending_only)
    }

    /// Resolve a pending access request (caller MUST enforce direct human press first, §24.3).
    pub async fn resolve_access_request(
        self: &Arc<Self>,
        id: &str,
        decision: AccessRequestDecision,
        note: Option<String>,
    ) -> Result<AccessRequest, StoreError> {
        crate::access::resolve_access_request(self, id, decision, note).await
    }

    /// Return all sessions currently carrying `name`, sorted by UUID.
    #[must_use]
    pub fn active_sessions_for(&self, name: &str) -> Vec<SessionId> {
        let mut sessions: Vec<SessionId> = self
            .sessions
            .read()
            .iter()
            .filter_map(|(sid, state)| state.active_names.iter().any(|n| n == name).then_some(*sid))
            .collect();
        sessions.sort_by_key(|s| s.0);
        sessions
    }

    /// Return `true` if `name` is active on `session`.
    #[must_use]
    pub fn is_active_on(&self, session: SessionId, name: &str) -> bool {
        self.sessions
            .read()
            .get(&session)
            .is_some_and(|s| s.active_names.iter().any(|n| n == name))
    }

    /// Compute effective `(guard, hidden_paths)` for one environment on this machine.
    #[must_use]
    pub fn effective_confinement(
        &self,
        env: &Environment,
        inventory: Option<&MachineInventory>,
    ) -> (GuardMode, Vec<String>) {
        compute_effective_confinement(env, inventory, &self.rt.data_dir, None)
    }

    /// Populate transient derived `guard` and `hidden_paths` on `env` for wire responses.
    fn with_confinement(
        &self,
        mut env: Environment,
        inventory: Option<&MachineInventory>,
    ) -> Environment {
        let (guard, hidden_paths) = self.effective_confinement(&env, inventory);
        env.guard = guard;
        env.hidden_paths = hidden_paths;
        env
    }

    /// List all environments as [`EnvironmentSummary`] with live `active_sessions`, `needs_login`,
    /// effective `guard`, and `hidden_paths`.
    pub fn list_summaries(&self) -> Result<Vec<EnvironmentSummary>, StoreError> {
        let envs = self.store.list()?;
        let inventory = self.get_machine_inventory().ok();
        Ok(envs
            .iter()
            .map(|e| {
                let needs_login = self.login_runner.needs_login(&e.name);
                let (guard, hidden_paths) = self.effective_confinement(e, inventory.as_ref());
                e.summary_with_confinement(
                    self.active_sessions_for(&e.name),
                    needs_login,
                    guard,
                    hidden_paths,
                )
            })
            .collect())
    }

    /// Load a single environment definition by name (`"machine"` returns synthesized Machine),
    /// enriched with effective `guard` and `hidden_paths` on this machine.
    pub fn get(&self, name: &str) -> Result<Environment, StoreError> {
        let env = self.store.get(name)?;
        let inventory = self.get_machine_inventory().ok();
        Ok(self.with_confinement(env, inventory.as_ref()))
    }

    /// Load the pinned approved snapshot for `name` (refuses drafts and archived envs).
    pub fn get_approved_snapshot(&self, name: &str) -> Result<Environment, StoreError> {
        self.store.get_approved_snapshot(name)
    }

    /// Create or replace an environment; always writes `status: draft` and emits `EnvironmentsChanged`.
    pub async fn put(&self, env: Environment) -> Result<(Environment, Vec<String>), StoreError> {
        let (saved, warnings) = self.store.put(env)?;
        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: saved.name.clone(),
                kind: EnvironmentChangeKind::Put,
            })
            .await;
        let inventory = self.get_machine_inventory().ok();
        Ok((self.with_confinement(saved, inventory.as_ref()), warnings))
    }

    /// Approve an environment (caller MUST enforce human press / approval card first).
    ///
    /// L1 (§17.4): writes `.approved/<name>.<rev>.yaml` and rematerializes every live session
    /// currently carrying `name`.
    pub async fn approve(self: &Arc<Self>, name: &str) -> Result<Environment, StoreError> {
        let approved = self.store.approve(name)?;
        let affected = self.active_sessions_for(&approved.name);
        for session in affected {
            let active = self
                .sessions
                .read()
                .get(&session)
                .map(|s| s.active_names.clone())
                .unwrap_or_default();
            if !active.is_empty()
                && let Err(e) = self.reconcile_session(session, active).await
            {
                tracing::warn!(
                    %session,
                    env = %approved.name,
                    "environments: rematerialize on approve failed: {e:#}"
                );
            }
        }
        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: approved.name.clone(),
                kind: EnvironmentChangeKind::Approved,
            })
            .await;
        let inventory = self.get_machine_inventory().ok();
        Ok(self.with_confinement(approved, inventory.as_ref()))
    }

    /// Archive an environment (§21.3): live sessions carrying it are **paused** (every tool call
    /// refused with `environment <name> is archived — re-activate it or pick another`) and never
    /// widen to Machine.
    pub async fn archive(self: &Arc<Self>, name: &str) -> Result<Environment, StoreError> {
        let archived = self.store.archive(name)?;
        let affected = self.active_sessions_for(&archived.name);
        for session in affected {
            tools::registry::set_session_env_paused(session, Some(archived.name.clone()));
            self.notify_mcp_and_registry(session).await;
            let summaries = self.build_session_summaries(session);
            self.rt
                .publish(EnvironmentsEvent::SessionEnvironmentsChanged {
                    session,
                    active: summaries,
                })
                .await;
        }
        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: archived.name.clone(),
                kind: EnvironmentChangeKind::Archived,
            })
            .await;
        let inventory = self.get_machine_inventory().ok();
        Ok(self.with_confinement(archived, inventory.as_ref()))
    }

    /// Unarchive an environment (§21.3); if restored to `Approved`, unpauses live sessions that
    /// were paused on `name` (when no other active env on that session is archived) and
    /// rematerializes them.
    pub async fn unarchive(self: &Arc<Self>, name: &str) -> Result<Environment, StoreError> {
        let restored = self.store.unarchive(name)?;
        let affected = self.active_sessions_for(&restored.name);
        for session in affected {
            let active = self
                .sessions
                .read()
                .get(&session)
                .map(|s| s.active_names.clone())
                .unwrap_or_default();
            let still_archived = active.iter().find(|n| {
                self.store
                    .get(n)
                    .map(|e| e.status == EnvStatus::Archived)
                    .unwrap_or(true)
            });
            if let Some(other) = still_archived {
                tools::registry::set_session_env_paused(session, Some(other.clone()));
            } else {
                tools::registry::set_session_env_paused(session, None);
                if (restored.status == EnvStatus::Approved || restored.approved_revision.is_some())
                    && !active.is_empty()
                    && let Err(e) = self.reconcile_session(session, active).await
                {
                    tracing::warn!(
                        %session,
                        env = %restored.name,
                        "environments: rematerialize on unarchive failed: {e:#}"
                    );
                }
            }
        }
        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: restored.name.clone(),
                kind: EnvironmentChangeKind::Unarchived,
            })
            .await;
        let inventory = self.get_machine_inventory().ok();
        Ok(self.with_confinement(restored, inventory.as_ref()))
    }

    /// Delete an environment from disk.
    ///
    /// §21.3: live sessions carrying a deleted active environment fail closed (**paused**, never
    /// silently widened to Machine) until the user picks another environment or switches it off.
    pub async fn delete(
        self: &Arc<Self>,
        name: &str,
    ) -> Result<DeleteEnvironmentResult, StoreError> {
        let detached_sessions = self.active_sessions_for(name);
        self.store.delete(name)?;
        self.login_runner.clear_env(name);

        for session in &detached_sessions {
            tools::registry::set_session_env_paused(*session, Some(name.to_owned()));
            self.notify_mcp_and_registry(*session).await;
            let summaries = self.build_session_summaries(*session);
            self.rt
                .publish(EnvironmentsEvent::SessionEnvironmentsChanged {
                    session: *session,
                    active: summaries,
                })
                .await;
        }

        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: name.to_owned(),
                kind: EnvironmentChangeKind::Deleted,
            })
            .await;

        Ok(DeleteEnvironmentResult {
            deleted: true,
            detached_sessions,
        })
    }

    /// Evaluate `explain()` for one stored environment against `target` (annotated with any
    /// active loopback relay port if `name` is active on a guarded session, §23.3).
    pub fn explain_one(
        &self,
        name: &str,
        target: ExplainTarget,
    ) -> Result<ExplainResult, StoreError> {
        let env = self.store.get(name)?;
        if let Some(wrap) = spawn_wrap()
            && let Some(sid) = self.active_sessions_for(name).first().copied()
        {
            let relays = wrap.relays(sid);
            if !relays.is_empty() {
                return Ok(explain_with_relays(&[&env], target, &relays));
            }
        }
        Ok(explain(&[&env], target))
    }

    fn build_session_summaries(&self, session: SessionId) -> Vec<ActiveEnvSummary> {
        let paused_env = tools::registry::session_env_paused(session);
        let inventory = self.get_machine_inventory().ok();
        let (names, expires) = self
            .sessions
            .read()
            .get(&session)
            .map(|s| (s.active_names.clone(), s.expires_at_ms.clone()))
            .unwrap_or_default();
        names
            .iter()
            .map(|n| {
                let needs_login = self.login_runner.needs_login(n);
                let login_exp = self.login_runner.earliest_expiry_ms(n);
                let is_paused = paused_env.as_deref() == Some(n.as_str())
                    || paused_env
                        .as_deref()
                        .is_some_and(|p| p.starts_with(&format!("environment {n} ")));
                match self.store.get(n) {
                    Ok(env) => {
                        let (guard, _) = self.effective_confinement(&env, inventory.as_ref());
                        let mut summary = env.active_summary_full(
                            expires.get(n).copied(),
                            needs_login,
                            login_exp,
                            is_paused,
                        );
                        summary.guard = guard;
                        summary
                    }
                    Err(_) => ActiveEnvSummary {
                        name: n.clone(),
                        title: n.clone(),
                        parent: crate::model::default_parent(),
                        color: crate::model::EnvColor::Neutral,
                        rules: PolicyRules::Normal,
                        fence: Fence::Open,
                        guard: GuardMode::Off,
                        expires_at_ms: expires.get(n).copied(),
                        needs_login,
                        login_expires_at_ms: login_exp,
                        archived: true,
                        paused: true,
                    },
                }
            })
            .collect()
    }

    /// True if `name` is currently active in `session`.
    #[must_use]
    pub fn is_env_active_in_session(&self, session: SessionId, name: &str) -> bool {
        self.sessions
            .read()
            .get(&session)
            .is_some_and(|s| s.active_names.iter().any(|n| n == name))
    }

    /// Run `env_test` probes as a non-human caller (agent default; see [`Self::test_environment_as`]).
    pub async fn test_environment(
        &self,
        name: &str,
        commands: Vec<String>,
        deny_paths: Vec<String>,
        deny_hosts: Vec<String>,
    ) -> Result<CheckReport, StoreError> {
        self.test_environment_as(name, commands, deny_paths, deny_hosts, false)
            .await
    }

    /// Run `env_test` probes against an environment, attach the resulting [`CheckReport`] to
    /// `<name>.yaml`, and emit `EnvironmentsChanged { kind: Tested }`.
    ///
    /// Security invariants (B2 / R6 #1):
    /// - Guarded sessions may NEVER call `env_test` as a non-human caller.
    /// - Non-human callers may test an `approved` environment ONLY when it is already active in
    ///   `caller_session`; otherwise a human press is required (telling the agent to use `env_request`).
    /// - For drafts, non-human callers validate narrowing against the approved parent, ALWAYS run
    ///   guarded, and NEVER expand secret refs (replacing them with placeholders and reporting
    ///   `"secret not expanded in draft test"`).
    /// - Probe commands NEVER use `data_dir` as `cwd` (always an isolated temp directory).
    /// - Fail closed if guard is wanted and `SpawnWrap` is unavailable (never falls back to
    ///   unsandboxed `/bin/sh`).
    pub async fn test_environment_as(
        &self,
        name: &str,
        commands: Vec<String>,
        deny_paths: Vec<String>,
        deny_hosts: Vec<String>,
        is_human_press: bool,
    ) -> Result<CheckReport, StoreError> {
        self.test_environment_for_session(
            name,
            commands,
            deny_paths,
            deny_hosts,
            is_human_press,
            None,
        )
        .await
    }

    /// Session-aware variant of [`Self::test_environment_as`] used by the `env_test` tool.
    pub async fn test_environment_for_session(
        &self,
        name: &str,
        commands: Vec<String>,
        deny_paths: Vec<String>,
        deny_hosts: Vec<String>,
        is_human_press: bool,
        caller_session: Option<SessionId>,
    ) -> Result<CheckReport, StoreError> {
        if !is_human_press && caller_session.is_some_and(|s| self.is_session_guarded(s)) {
            return Err(StoreError::Invalid(
                "env_test is denied in a guarded session: ask the user or use env_request_access"
                    .to_owned(),
            ));
        }

        let current = self.store.get(name)?;
        if current.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{name}` is archived and cannot be tested"
            )));
        }

        let (env, is_draft_agent_test) = if is_human_press {
            crate::store::validate_environment(&current)?;
            self.store.validate_narrowing(&current)?;
            (current, false)
        } else if current.status == EnvStatus::Approved {
            if !caller_session.is_some_and(|s| self.is_env_active_in_session(s, name)) {
                return Err(StoreError::Invalid(format!(
                    "env_test for approved environment `{name}` requires `{name}` to be active in \
                     this session or a human press; use `env_request` to request activation"
                )));
            }
            let snap = self.store.get_approved_snapshot(name)?;
            crate::store::validate_environment(&snap)?;
            (snap, false)
        } else {
            // Draft tested by an agent / non-human caller: validate narrowing against the
            // approved parent, run guarded, and NEVER expand secret refs.
            crate::store::validate_environment(&current)?;
            self.store.validate_narrowing(&current)?;
            (current, true)
        };

        let tmp = tempfile::Builder::new()
            .prefix("theuth-env-test-")
            .tempdir()
            .map_err(|e| StoreError::Io(format!("create env_test temp dir: {e}")))?;
        let work_tmp = tempfile::Builder::new()
            .prefix("theuth-env-test-cwd-")
            .tempdir()
            .map_err(|e| StoreError::Io(format!("create env_test work dir: {e}")))?;

        let test_session = SessionId::new();
        let mat = if is_draft_agent_test {
            let no_secrets = DraftPlaceholderExpander;
            materialize_in(tmp.path(), test_session, &[&env], &no_secrets)
                .await
                .map_err(|e| StoreError::Invalid(format!("materialize failed: {e:#}")))?
        } else {
            let expander = ToolsSecretExpander {
                vault: self.current_vault(),
            };
            materialize_in(tmp.path(), test_session, &[&env], &expander)
                .await
                .map_err(|e| StoreError::Invalid(format!("materialize failed: {e:#}")))?
        };

        let merged = merge_policy(&[&env])
            .map_err(|e| StoreError::Invalid(format!("policy merge failed: {e:#}")))?;

        let inventory = self.get_machine_inventory().ok();
        let guard_deny_paths = compute_deny_paths(&[&env], inventory.as_ref(), &self.rt.data_dir);
        let want_guard = is_draft_agent_test
            || env.effective_guard_with_denies(!guard_deny_paths.is_empty())
                == GuardMode::Sandboxed;

        let active_wrap = self.current_spawn_wrap();
        let mut guard_configured = false;
        if want_guard {
            let Some(wrap) = active_wrap.as_ref() else {
                return Err(StoreError::Io(format!(
                    "env_test for `{name}` requires guard SpawnWrap, but none is installed"
                )));
            };
            let profile = GuardProfile {
                session: test_session,
                env_names: vec![env.name.clone()],
                config_dir: mat.config_dir.clone(),
                cwd: work_tmp.path().to_path_buf(),
                read_only: merged.rules == PolicyRules::ReadOnly,
                paths: merged.guard_path_grants(),
                host_rules: merged.host_rules.clone(),
                sockets: merged.sockets.clone(),
                keychain: merged.keychain,
                allow_listen: merged.allow_listen.clone(),
                upstream_proxy: merged.upstream_proxy.clone(),
                presets: merged.presets.clone(),
                fence: merged.fence.as_str().to_owned(),
                deny_paths: guard_deny_paths,
            };
            wrap.configure_session(profile)
                .await
                .map_err(|e| StoreError::Io(format!("configure test guard session: {e:#}")))?;
            guard_configured = true;
        }

        let mut items =
            Vec::with_capacity(commands.len() + deny_paths.len() + deny_hosts.len() + 1);

        if is_draft_agent_test && !mat.secret_refs.is_empty() {
            items.push(CheckItem {
                kind: CheckKind::Command,
                target: "secrets".to_owned(),
                ok: true,
                detail: format!(
                    "secret not expanded in draft test ({} ref(s))",
                    mat.secret_refs.len()
                ),
            });
        }

        // 1. Command probes (ALWAYS in isolated temp cwd, never data_dir)
        for cmd in commands {
            let item = run_probe_command(
                test_session,
                &cmd,
                &mat.env,
                guard_configured,
                active_wrap.as_deref(),
                work_tmp.path(),
            )
            .await;
            items.push(item);
        }

        // 2. Deny-path probes
        for path in deny_paths {
            let res = explain(
                &[&env],
                ExplainTarget::Path {
                    target: path.clone(),
                    write: false,
                },
            );
            let ok = res.decision == AccessDecision::Deny;
            let detail = if ok {
                format!("denied ({})", res.reason)
            } else {
                format!("unexpectedly allowed ({})", res.reason)
            };
            items.push(CheckItem {
                kind: CheckKind::DenyPath,
                target: path,
                ok,
                detail,
            });
        }

        // 3. Deny-host probes
        for host in deny_hosts {
            let res = explain(
                &[&env],
                ExplainTarget::Host {
                    target: host.clone(),
                },
            );
            let ok = res.decision == AccessDecision::Deny;
            let detail = if ok {
                format!("denied ({})", res.reason)
            } else {
                format!("unexpectedly allowed ({})", res.reason)
            };
            items.push(CheckItem {
                kind: CheckKind::DenyHost,
                target: host,
                ok,
                detail,
            });
        }

        if guard_configured
            && let Some(wrap) = active_wrap.as_ref()
            && let Err(e) = wrap.clear_session(test_session).await
        {
            tracing::warn!("environments: failed to clear env_test guard session: {e:#}");
        }

        let passed = items.iter().all(|i| i.ok);
        let report = CheckReport {
            ran_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            passed,
            items,
        };

        self.store.set_checks(name, report.clone())?;
        self.rt
            .publish(EnvironmentsEvent::EnvironmentsChanged {
                name: name.to_owned(),
                kind: EnvironmentChangeKind::Tested,
            })
            .await;

        Ok(report)
    }

    /// Reconcile a session's active environments: materialize files, update sync rules,
    /// configure/clear guard, arm/cancel `auto_off` timers, and broadcast `SessionEnvironmentsChanged`.
    pub async fn reconcile_session(
        self: &Arc<Self>,
        session: SessionId,
        active: Vec<String>,
    ) -> anyhow::Result<()> {
        let prev_overlay = self
            .sessions
            .read()
            .get(&session)
            .map(|s| s.overlay.clone());

        if active.is_empty() {
            self.cancel_all_timers(session);
            self.sessions.write().remove(&session);
            self.session_grants.write().remove(&session);
            tools::registry::set_session_env_paused(session, None);
            sync_overlay_cache(session, None);
            if prev_overlay.is_some() {
                self.notify_mcp_and_registry(session).await;
            }
            if let Some(wrap) = self.current_spawn_wrap()
                && let Err(e) = wrap.clear_session(session).await
            {
                tracing::warn!(%session, "environments: guard clear_session failed: {e:#}");
            }
            if let Err(e) = cleanup_session_dir(&self.runtime_root, session) {
                tracing::warn!(%session, "environments: cleanup dir failed: {e:#}");
            }
            self.rt
                .publish(EnvironmentsEvent::SessionEnvironmentsChanged {
                    session,
                    active: Vec::new(),
                })
                .await;
            return Ok(());
        }

        // L1 (§17.4), §21.3, §25: load pinned approved snapshots; fail closed if any active env
        // is missing on this machine or archived (pausing rather than silently widening to Machine).
        let mut envs = Vec::with_capacity(active.len());
        for name in &active {
            match self.store.get_approved_snapshot(name) {
                Ok(env) => envs.push(env),
                Err(StoreError::NotFound(_)) => {
                    let machine = self.engine_id();
                    let reason = format!("environment {name} is not defined on {machine}");
                    tools::registry::set_session_env_paused(session, Some(reason.clone()));
                    bail!("{reason}");
                }
                Err(e) => {
                    if self
                        .store
                        .get(name)
                        .is_ok_and(|cur| cur.status == EnvStatus::Archived)
                    {
                        tools::registry::set_session_env_paused(session, Some(name.clone()));
                    }
                    bail!("{e}");
                }
            }
        }
        // All active envs are valid & approved -> clear any prior paused state.
        tools::registry::set_session_env_paused(session, None);
        // Hydrate persisted L6 allow patterns for this session.
        let persisted_patterns = self.store.load_allow_patterns(session);
        if !persisted_patterns.is_empty() {
            tools::registry::restore_env_allow_patterns(session, persisted_patterns);
        }

        // Drop any ephemeral session grants belonging to environments toggled off (§24.3),
        // and apply remaining ephemeral grants in-memory onto their target environments.
        let matching_grants: Vec<(String, Primitive)> = {
            let mut guard = self.session_grants.write();
            if let Some(list) = guard.get_mut(&session) {
                list.retain(|(env_name, _)| active.iter().any(|a| a == env_name));
                if list.is_empty() {
                    guard.remove(&session);
                    Vec::new()
                } else {
                    list.clone()
                }
            } else {
                Vec::new()
            }
        };
        if !matching_grants.is_empty() {
            for env in &mut envs {
                let extra: Vec<Primitive> = matching_grants
                    .iter()
                    .filter(|(target, _)| target == &env.name)
                    .map(|(_, p)| p.clone())
                    .collect();
                if !extra.is_empty() {
                    crate::access::merge_primitives_into_env(env, &extra);
                }
            }
        }

        let env_refs: Vec<&Environment> = envs.iter().collect();
        let merged = merge_policy(&env_refs)?;
        let inventory = self.get_machine_inventory().ok();
        let deny_paths = compute_deny_paths(&env_refs, inventory.as_ref(), &self.rt.data_dir);

        // L9 (§17.4): Windows supports host-tier (fence: open), refuses guard confinement.
        #[cfg(windows)]
        if merged.fence >= Fence::Standard
            || envs.iter().any(|e| e.policy.guard == GuardMode::Sandboxed)
        {
            bail!(
                "guard confinement is not supported on Windows; use fence: open (host tier) or run on macOS/Linux"
            );
        }

        let vault = self.current_vault();
        // Run merged materialization first to enforce L2 collision detection across active envs,
        // then materialize each active environment into its own isolated `<config_dir>/envs/<name>/`
        // directory and prune loose top-level files so unrequested envs' files are never exposed.
        let materialized =
            materialize_with(&self.runtime_root, session, &env_refs, vault.as_ref()).await?;

        let mut per_env = Vec::with_capacity(envs.len());
        for env in &envs {
            let single =
                materialize_single_with(&self.runtime_root, session, env, vault.as_ref()).await?;
            let host_rules: Vec<String> = env
                .primitives
                .iter()
                .filter_map(|p| match p {
                    Primitive::Host { rule } => Some(rule.clone()),
                    _ => None,
                })
                .collect();
            per_env.push(PerEnvOverlay {
                name: env.name.clone(),
                rules: env.policy.rules.as_str().to_owned(),
                path_grants: explicit_path_grants(env),
                host_rules,
                mcp_servers: single.mcp_servers.keys().cloned().collect(),
                mcp_env: single.mcp_servers,
                env: single.env,
                config_dir: Some(single.config_dir),
                sockets: resolved_sockets(env),
            });
        }
        prune_session_env_dirs(&self.runtime_root, session, &active);

        let rules_str = if merged.rules == PolicyRules::Normal {
            None
        } else {
            Some(merged.rules.as_str().to_owned())
        };
        let derived_guarded = envs
            .iter()
            .any(|e| e.effective_guard_with_denies(!deny_paths.is_empty()) == GuardMode::Sandboxed);

        // Configure or tear down guard sandbox before publishing overlay.
        let mut active_guarded = false;
        if derived_guarded {
            if let Some(wrap) = self.current_spawn_wrap() {
                let cwd = tools::seat::seat_of(session)
                    .cwd
                    .unwrap_or_else(|| self.rt.data_dir.clone());
                let profile = GuardProfile {
                    session,
                    env_names: active.clone(),
                    config_dir: materialized.config_dir.clone(),
                    cwd,
                    read_only: merged.rules == PolicyRules::ReadOnly,
                    paths: merged.guard_path_grants(),
                    host_rules: merged.host_rules.clone(),
                    sockets: merged.sockets.clone(),
                    keychain: merged.keychain,
                    allow_listen: merged.allow_listen.clone(),
                    upstream_proxy: merged.upstream_proxy.clone(),
                    presets: merged.presets.clone(),
                    fence: merged.fence.as_str().to_owned(),
                    deny_paths: deny_paths.clone(),
                };
                if let Err(e) = wrap.configure_session(profile).await {
                    let reason = format!(
                        "guard configuration failed for environment(s) [{}] (fence `{}`): {e:#}",
                        active.join(", "),
                        merged.fence.as_str()
                    );
                    tools::registry::set_session_env_paused(session, Some(reason.clone()));
                    bail!("{reason}");
                }
                active_guarded = true;
            } else {
                // B9: fail closed for ALL fences (including Open) when guard confinement is
                // required and SpawnWrap is unavailable — pause the session with a clear reason
                // instead of silently setting `active_guarded = false`.
                let reason = format!(
                    "guard required for environment(s) [{}] (fence `{}`), but guard SpawnWrap is unavailable",
                    active.join(", "),
                    merged.fence.as_str()
                );
                tools::registry::set_session_env_paused(session, Some(reason.clone()));
                bail!("{reason}");
            }
        } else if let Some(wrap) = self.current_spawn_wrap()
            && let Err(e) = wrap.clear_session(session).await
        {
            tracing::warn!(%session, "environments: guard clear_session failed: {e:#}");
        }

        let overlay = SessionOverlay {
            env_names: active.clone(),
            env: materialized.env.clone(),
            config_dir: Some(materialized.config_dir.clone()),
            mcp_env: materialized.mcp_servers.clone(),
            mcp_servers: materialized.mcp_servers.keys().cloned().collect(),
            rules: rules_str.clone(),
            rules_env: merged.rules_env.clone(),
            guarded: active_guarded,
            path_grants: merged.overlay_path_grants(),
            host_rules: merged.host_rules.clone(),
            allow_host_automation: merged.allow_host_automation,
            fence: merged.fence.as_str().to_owned(),
            deny_paths,
            per_env,
        };

        // Update sync policy & MCP unhiding caches for ToolRegistry (§15.2).
        sync_overlay_cache(session, Some(&overlay));

        // M6: when MCP server set or guard policy changes, close per-env MCP instances and
        // bump ToolRegistry's hidden-tools epoch so tools/processes reflect the new policy.
        let mcp_or_guard_changed = match &prev_overlay {
            None => true,
            Some(prev) => {
                prev.mcp_servers != overlay.mcp_servers
                    || prev.mcp_env != overlay.mcp_env
                    || prev.guarded != overlay.guarded
                    || prev.fence != overlay.fence
                    || prev.rules != overlay.rules
                    || prev.deny_paths != overlay.deny_paths
                    || prev.path_grants != overlay.path_grants
                    || prev.host_rules != overlay.host_rules
                    || prev.allow_host_automation != overlay.allow_host_automation
                    || prev.per_env != overlay.per_env
            }
        };
        if mcp_or_guard_changed {
            self.notify_mcp_and_registry(session).await;
        }

        // Run login health checks in the background at activation so `reconcile_session` never
        // blocks the `Agents` actor mailbox waiting on login check subprocesses (§16.2).
        for env in &envs {
            let has_logins = env
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Login { .. }));
            if has_logins {
                let login_runner = self.login_runner.clone();
                let rt = self.rt.clone();
                let env_clone = env.clone();
                let env_vars = overlay
                    .resolve_env_for_names(std::slice::from_ref(&env.name))
                    .unwrap_or_else(|_| materialized.env.clone());
                tokio::spawn(async move {
                    let logins = login_runner.check_env(&env_clone, &env_vars).await;
                    let needs_login = logins.iter().any(|l| l.state == LoginStatus::Expired);
                    let login_expires_at_ms = logins.iter().filter_map(|l| l.expires_at_ms).min();
                    rt.publish(EnvironmentsEvent::LoginState {
                        name: env_clone.name,
                        logins,
                        needs_login,
                        login_expires_at_ms,
                    })
                    .await;
                });
            }
        }

        // Preserve existing expiry timestamps for environments already active on this session,
        // cancel removed timers, and arm timers for newly activated environments with `auto_off`.
        let prev_expires: HashMap<String, i64> = self
            .sessions
            .read()
            .get(&session)
            .map(|s| s.expires_at_ms.clone())
            .unwrap_or_default();

        // Cancel timers for envs that are no longer active on this session.
        {
            let mut timers = self.timers.lock();
            let to_cancel: Vec<(SessionId, String)> = timers
                .keys()
                .filter(|(sid, name)| *sid == session && !active.iter().any(|a| a == name))
                .cloned()
                .collect();
            for key in to_cancel {
                if let Some(handle) = timers.remove(&key) {
                    handle.abort();
                }
            }
        }

        let mut next_expires: HashMap<String, i64> = HashMap::new();
        let mut timers_to_spawn: Vec<(String, Duration, i64)> = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        for env in &envs {
            if let Some(dur) = env
                .policy
                .auto_off_duration()
                .map_err(|e| anyhow::anyhow!(e))?
            {
                if let Some(&existing) = prev_expires.get(&env.name) {
                    next_expires.insert(env.name.clone(), existing);
                } else {
                    let dur_ms = i64::try_from(dur.as_millis()).unwrap_or(i64::MAX);
                    let exp = now_ms.saturating_add(dur_ms);
                    next_expires.insert(env.name.clone(), exp);
                    timers_to_spawn.push((env.name.clone(), dur, exp));
                }
            }
        }

        let summaries: Vec<ActiveEnvSummary> = envs
            .iter()
            .map(|e| {
                let needs_login = self.login_runner.needs_login(&e.name);
                let login_exp = self.login_runner.earliest_expiry_ms(&e.name);
                e.active_summary_full(
                    next_expires.get(&e.name).copied(),
                    needs_login,
                    login_exp,
                    false,
                )
            })
            .collect();

        self.sessions.write().insert(
            session,
            SessionRuntimeState {
                active_names: active,
                materialized,
                overlay,
                expires_at_ms: next_expires,
            },
        );
        for (env_name, dur, exp) in timers_to_spawn {
            self.spawn_auto_off_timer(session, env_name, dur, exp);
        }

        self.rt
            .publish(EnvironmentsEvent::SessionEnvironmentsChanged {
                session,
                active: summaries,
            })
            .await;

        Ok(())
    }

    /// Reset the `auto_off` timer for active environment `env_name` on `session` to
    /// `now + minutes` (if given) or `now + policy.auto_off`, capped at 8 hours.
    /// Returns the session's updated [`ActiveEnvSummary`] list and publishes
    /// [`EnvironmentsEvent::SessionEnvironmentsChanged`].
    pub async fn extend_session_environment(
        self: &Arc<Self>,
        session: SessionId,
        env_name: &str,
        minutes: Option<u64>,
    ) -> Result<Vec<ActiveEnvSummary>, StoreError> {
        let env_name = env_name.trim();
        if env_name.is_empty() {
            return Err(StoreError::Invalid(
                "environment name must not be empty".to_owned(),
            ));
        }
        if !self.is_active_on(session, env_name) {
            return Err(StoreError::Invalid(format!(
                "environment `{env_name}` is not active on session {session}"
            )));
        }

        let dur = match minutes {
            Some(0) => {
                return Err(StoreError::Invalid("minutes must be at least 1".to_owned()));
            }
            Some(m) => Duration::from_secs(m.min(MAX_EXTEND_MINUTES) * 60),
            None => {
                let env = self.store.get(env_name)?;
                let policy_dur = env
                    .policy
                    .auto_off_duration()
                    .map_err(StoreError::Invalid)?
                    .ok_or_else(|| {
                        StoreError::Invalid(format!(
                            "environment `{env_name}` has no auto_off policy; specify `minutes`"
                        ))
                    })?;
                policy_dur.min(MAX_EXTEND_DURATION)
            }
        };

        // Abort any existing timer before arming the replacement.
        if let Some(prev) = self.timers.lock().remove(&(session, env_name.to_owned())) {
            prev.abort();
        }

        let now_ms = Utc::now().timestamp_millis();
        let dur_ms = i64::try_from(dur.as_millis()).unwrap_or(i64::MAX);
        let new_exp = now_ms.saturating_add(dur_ms);

        {
            let mut sessions = self.sessions.write();
            let Some(state) = sessions.get_mut(&session) else {
                return Err(StoreError::Invalid(format!(
                    "environment `{env_name}` is not active on session {session}"
                )));
            };
            if !state.active_names.iter().any(|n| n == env_name) {
                return Err(StoreError::Invalid(format!(
                    "environment `{env_name}` is not active on session {session}"
                )));
            }
            state.expires_at_ms.insert(env_name.to_owned(), new_exp);
        }

        self.spawn_auto_off_timer(session, env_name.to_owned(), dur, new_exp);

        let summaries = self.build_session_summaries(session);
        self.rt
            .publish(EnvironmentsEvent::SessionEnvironmentsChanged {
                session,
                active: summaries.clone(),
            })
            .await;

        Ok(summaries)
    }

    fn cancel_all_timers(&self, session: SessionId) {
        let mut timers = self.timers.lock();
        let keys: Vec<(SessionId, String)> = timers
            .keys()
            .filter(|(sid, _)| *sid == session)
            .cloned()
            .collect();
        for key in keys {
            if let Some(handle) = timers.remove(&key) {
                handle.abort();
            }
        }
    }

    fn spawn_auto_off_timer(
        self: &Arc<Self>,
        session: SessionId,
        env_name: String,
        dur: Duration,
        armed_exp: i64,
    ) {
        let svc = Arc::clone(self);
        let name_for_task = env_name.clone();
        let handle = tokio::spawn(async move {
            tokio::select! {
                _ = svc.rt.shutdown.cancelled() => return,
                _ = tokio::time::sleep(dur) => {}
            }
            // If `extend_session_environment` pushed `expires_at_ms` later before this old task
            // was aborted, ignore the stale wakeup so we never deactivate an extended env.
            let Some(current_exp) = svc
                .sessions
                .read()
                .get(&session)
                .and_then(|s| s.expires_at_ms.get(&name_for_task).copied())
            else {
                return;
            };
            if current_exp > armed_exp {
                return;
            }
            let mut now_ms = Utc::now().timestamp_millis();
            if current_exp > now_ms {
                let rem_ms = (current_exp - now_ms) as u64;
                if rem_ms <= 5_000 {
                    tokio::select! {
                        _ = svc.rt.shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(rem_ms)) => {}
                    }
                    now_ms = Utc::now().timestamp_millis();
                }
            }
            if current_exp > now_ms {
                tracing::debug!(
                    %session,
                    env = %name_for_task,
                    expires_at_ms = current_exp,
                    now_ms,
                    "environments: auto_off wakeup before expiry; skipping"
                );
                return;
            }
            tracing::info!(
                %session,
                env = %name_for_task,
                "environments: auto_off timer fired; deactivating environment"
            );
            svc.timers.lock().remove(&(session, name_for_task.clone()));
            let has_agent_actor =
                kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten()
                    .is_some();
            if has_agent_actor {
                // R6 #6: use dedicated internal auto-off path that verifies `expires_at_ms <= now`,
                // persists to DurableStore, and tears down without hitting the human-press gate
                // (never falls back to local-only teardown, which would desync memory and store).
                if let Err(err) = agent::rpc_tooling::auto_off_session_environment(
                    session,
                    &name_for_task,
                    current_exp,
                    now_ms,
                )
                .await
                {
                    tracing::warn!(
                        %session,
                        env = %name_for_task,
                        "environments: internal auto_off deactivation failed: {err:#}"
                    );
                }
            } else if let Err(err) = svc.deactivate_env_locally(session, &name_for_task).await {
                tracing::warn!(
                    %session,
                    env = %name_for_task,
                    "environments: local auto_off teardown failed: {err:#}"
                );
            }
        });
        if let Some(prev) = self.timers.lock().insert((session, env_name), handle) {
            prev.abort();
        }
    }

    /// Local fallback when `set_session_environments` RPC is not mounted (e.g. unit tests).
    pub(crate) async fn deactivate_env_locally(
        self: &Arc<Self>,
        session: SessionId,
        env_name: &str,
    ) -> anyhow::Result<()> {
        let remaining: Vec<String> = self
            .sessions
            .read()
            .get(&session)
            .map(|s| {
                s.active_names
                    .iter()
                    .filter(|n| n.as_str() != env_name)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.reconcile_session(session, remaining).await
    }
}

/// Wrapper installing `Arc<EnvironmentsService>` as the global [`EnvOverlay`] hook (§15.2).
struct ServiceOverlay(Arc<EnvironmentsService>);

#[async_trait::async_trait]
impl EnvOverlay for ServiceOverlay {
    async fn overlay(&self, session: SessionId) -> anyhow::Result<Option<SessionOverlay>> {
        Ok(self
            .0
            .sessions
            .read()
            .get(&session)
            .map(|s| s.overlay.clone()))
    }

    async fn session_changed(&self, session: SessionId, active: Vec<String>) -> anyhow::Result<()> {
        self.0.reconcile_session(session, active).await
    }

    async fn describe_active(
        &self,
        session: SessionId,
        active: &[String],
    ) -> anyhow::Result<Vec<WireActiveEnvSummary>> {
        let inventory = self.0.get_machine_inventory().ok();
        let expires_map: HashMap<String, i64> = self
            .0
            .sessions
            .read()
            .get(&session)
            .map(|s| s.expires_at_ms.clone())
            .unwrap_or_default();
        let mut out = Vec::with_capacity(active.len());
        for name in active {
            if let Ok(env) = self.0.store.get(name) {
                let (guard, _) = self.0.effective_confinement(&env, inventory.as_ref());
                out.push(WireActiveEnvSummary {
                    name: env.name,
                    title: env.title,
                    color: env.color.as_str().to_owned(),
                    rules: env.policy.rules.as_str().to_owned(),
                    guard: guard.as_str().to_owned(),
                    expires_at_ms: expires_map.get(name).copied(),
                });
            } else {
                out.push(WireActiveEnvSummary {
                    name: name.clone(),
                    title: name.clone(),
                    color: "neutral".to_owned(),
                    rules: "normal".to_owned(),
                    guard: "off".to_owned(),
                    expires_at_ms: expires_map.get(name).copied(),
                });
            }
        }
        Ok(out)
    }

    async fn validate_activate(&self, _session: SessionId, name: &str) -> anyhow::Result<()> {
        let env = self.0.store.get(name).map_err(|e| anyhow::anyhow!("{e}"))?;
        if env.status == EnvStatus::Archived {
            bail!("environment `{name}` is archived — unarchive it before activating");
        }
        if env.status != EnvStatus::Approved && env.approved_revision.is_none() {
            bail!("environment `{name}` is a draft and cannot be activated until approved");
        }
        if env.policy.guard == GuardMode::Vm {
            bail!("environment `{name}` uses guard: vm, which is not implemented in v1");
        }
        Ok(())
    }
}

/// Implementation of [`agent::env_hooks::EnvRuntimeHook`] bridging `agent`/`schedule`
/// to [`EnvironmentsService`] (232 §17.4 L3/L4/L8, §21.3, §21.4, §23.2).
struct ServiceRuntimeHook(Arc<EnvironmentsService>);

#[async_trait::async_trait]
impl agent::env_hooks::EnvRuntimeHook for ServiceRuntimeHook {
    async fn describe_active(
        &self,
        session: SessionId,
        active: &[String],
    ) -> anyhow::Result<Vec<agent::env_hooks::SessionActiveEnv>> {
        let expires_map: HashMap<String, i64> = self
            .0
            .sessions
            .read()
            .get(&session)
            .map(|s| s.expires_at_ms.clone())
            .unwrap_or_default();
        let inventory = self.0.get_machine_inventory().ok();
        let paused_env = tools::registry::session_env_paused(session);
        let mut out = Vec::with_capacity(active.len());
        for name in active {
            let needs_login = self.0.login_runner.needs_login(name);
            let login_expires_at_ms = self.0.login_runner.earliest_expiry_ms(name);
            let is_paused = paused_env.as_deref() == Some(name.as_str())
                || paused_env
                    .as_deref()
                    .is_some_and(|p| p.starts_with(&format!("environment {name} ")));
            if let Ok(env) = self.0.store.get(name) {
                let archived = env.status == EnvStatus::Archived;
                let (guard, _) = self.0.effective_confinement(&env, inventory.as_ref());
                out.push(agent::env_hooks::SessionActiveEnv {
                    name: env.name.clone(),
                    title: env.title.clone(),
                    color: env.color.as_str().to_owned(),
                    rules: env.policy.rules.as_str().to_owned(),
                    guard: guard.as_str().to_owned(),
                    expires_at_ms: expires_map.get(name).copied(),
                    needs_login,
                    login_expires_at_ms,
                    parent: env.effective_parent().to_owned(),
                    fence: env.policy.fence.as_str().to_owned(),
                    archived,
                    paused: is_paused || archived,
                });
            } else {
                out.push(agent::env_hooks::SessionActiveEnv {
                    name: name.clone(),
                    title: name.clone(),
                    color: "neutral".to_owned(),
                    rules: "normal".to_owned(),
                    guard: "off".to_owned(),
                    expires_at_ms: expires_map.get(name).copied(),
                    needs_login,
                    login_expires_at_ms,
                    parent: crate::model::default_parent(),
                    fence: Fence::Open.as_str().to_owned(),
                    archived: true,
                    paused: true,
                });
            }
        }
        Ok(out)
    }

    fn is_archived(&self, name: &str) -> bool {
        self.0
            .store
            .get(name)
            .is_ok_and(|e| e.status == EnvStatus::Archived)
    }

    fn exists(&self, name: &str) -> bool {
        self.0.store.get(name).is_ok()
    }

    async fn check_schedule_environments(&self, env_names: &[String]) -> Result<(), String> {
        for name in env_names {
            let env = self
                .0
                .store
                .get(name)
                .map_err(|e| format!("environment `{name}` unavailable: {e}"))?;
            if env.status == EnvStatus::Archived {
                return Err(format!("environment `{name}` is archived"));
            }
            let pinned = self
                .0
                .store
                .get_approved_snapshot(name)
                .map_err(|e| format!("{e}"))?;
            if pinned.policy.rules == PolicyRules::AskAll {
                return Err(format!(
                    "environment `{name}` has policy `ask_all` and cannot run unattended"
                ));
            }
            let has_logins = pinned
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Login { .. }));
            if has_logins {
                let (overlay_env, _tmp) =
                    crate::login::build_lightweight_overlay_async(pinned.clone()).await;
                let states = self.0.login_runner.check_env(&pinned, &overlay_env).await;
                if let Some(bad) = states.iter().find(|s| s.state == LoginStatus::Expired) {
                    return Err(format!(
                        "environment `{name}` login `{}` failed health check: {}",
                        bad.name, bad.detail
                    ));
                }
            }
        }
        Ok(())
    }

    async fn session_moved(&self, session: SessionId, active: &[String]) -> anyhow::Result<()> {
        let mut failed_any = false;
        for name in active {
            let env = match self.0.store.get_approved_snapshot(name) {
                Ok(e) => e,
                Err(StoreError::NotFound(_)) => {
                    let machine = self.0.engine_id();
                    let reason = format!("environment {name} is not defined on {machine}");
                    tools::registry::set_session_env_paused(session, Some(reason.clone()));
                    return Err(anyhow::anyhow!("{reason}"));
                }
                Err(e) => {
                    tools::registry::set_session_env_paused(session, Some(name.clone()));
                    return Err(anyhow::anyhow!("{e}"));
                }
            };
            let mut check_items = Vec::new();
            // Verify declared non-glob path primitives exist on the destination engine (L4).
            for p in &env.primitives {
                if let Primitive::Path { glob, .. } = p
                    && !glob.contains('*')
                    && !glob.contains('?')
                {
                    let expanded = access_rules::normalize_path_with_home(glob, None)
                        .unwrap_or_else(|_| glob.clone());
                    if !std::path::Path::new(&expanded).exists() {
                        check_items.push(CheckItem {
                            kind: CheckKind::DenyPath,
                            target: glob.clone(),
                            ok: false,
                            detail: format!("missing path on moved engine: {expanded}"),
                        });
                    }
                }
            }
            // Verify logins on destination engine (L4).
            if env
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Login { .. }))
            {
                let (overlay_env, _tmp) =
                    crate::login::build_lightweight_overlay_async(env.clone()).await;
                let states = self.0.login_runner.check_env(&env, &overlay_env).await;
                for st in states {
                    if st.state == LoginStatus::Expired {
                        check_items.push(CheckItem {
                            kind: CheckKind::Command,
                            target: format!("login:{}", st.name),
                            ok: false,
                            detail: format!("login expired on moved engine: {}", st.detail),
                        });
                    }
                }
            }
            if !check_items.is_empty() {
                failed_any = true;
                let report = CheckReport {
                    ran_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                    passed: false,
                    items: check_items,
                };
                let _ = self.0.store.set_checks(&env.name, report);
                tools::registry::set_session_env_paused(session, Some(env.name.clone()));
            }
        }
        if failed_any {
            bail!("moved session failed environment checks on destination engine (fail closed)");
        }
        self.0.reconcile_session(session, active.to_vec()).await
    }

    async fn session_ended(&self, session: SessionId) {
        self.0.cancel_all_timers(session);
        let had_env = self.0.sessions.write().remove(&session).is_some();
        self.0.session_grants.write().remove(&session);
        self.0.store.remove_allow_patterns(session);
        tools::registry::set_session_env_paused(session, None);
        tools::registry::clear_env_allow_patterns(session);
        sync_overlay_cache(session, None);
        if had_env {
            self.0.notify_mcp_and_registry(session).await;
        }
        if let Some(wrap) = self.0.current_spawn_wrap() {
            let _ = wrap.clear_session(session).await;
        }
        let _ = cleanup_session_dir(&self.0.runtime_root, session);
    }

    fn context_summary(&self, _session: SessionId, active: &[String]) -> Option<String> {
        if active.is_empty() {
            return None;
        }
        let mut envs = Vec::new();
        for name in active {
            if let Ok(env) = self.0.store.get(name) {
                envs.push(env);
            }
        }
        let refs: Vec<&Environment> = envs.iter().collect();
        let merged = merge_policy(&refs).ok();
        let fence = merged.as_ref().map_or("open", |m| m.fence.as_str());
        let env_list = if envs.is_empty() {
            active.join(", ")
        } else {
            envs.iter()
                .map(|e| format!("{} (rules {})", e.name, e.policy.rules.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let example = active.first().map(String::as_str).unwrap_or("<name>");
        Some(format!(
            "{env_list} [fence {fence}] — pass env: [\"{example}\"] on shell/start commands that need an environment's credentials; omit env when not needed"
        ))
    }
}

/// 232 §21.1: project default environments with mode `"on"` (excluding archived environments).
/// 232 §21.1 & §22: project default environments with their `(env, mode)` pairs (`"on"` | `"available"`),
/// excluding archived environments. Registered with 233's `agent::workspaces::register_project_env_source`
/// at plugin start so `new_item_defaults` composes 232's reader.
pub async fn project_environments_with_modes(project: &str) -> Vec<(String, String)> {
    let Ok(Some(agents)) = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
    else {
        return Vec::new();
    };
    let Ok(store) = agents.ask(agent::DurableStore).await else {
        return Vec::new();
    };
    project_environments_with_modes_in(&store, project)
        .await
        .unwrap_or_default()
}

/// [`project_environments_with_modes`] on a store the caller already holds — the form the
/// registered 233 source uses, since it runs inside the `Agents` actor and must not ask it.
/// Propagates store errors so session creation fails closed rather than widening to Machine.
pub async fn project_environments_with_modes_in(
    store: &agent::store::Store,
    project: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    Ok(store
        .project_environments(project)
        .await?
        .into_iter()
        .filter(|m| !agent::env_hooks::is_env_archived(&m.env))
        .map(|m| (m.env, m.mode))
        .collect())
}

/// 232 §21.1, §25: project default environments with mode `"on"` (excludes archived environments
/// and environments not defined on this machine).
pub async fn project_environments(project: &str) -> Vec<String> {
    project_environments_with_modes(project)
        .await
        .into_iter()
        .filter(|(env, mode)| mode == "on" && agent::env_hooks::is_env_defined_here(env))
        .map(|(env, _)| env)
        .collect()
}

/// 232 §21.1, §25: workspace default environments with mode `"on"` (reads 233's `workspace_environments`
/// table via `agent::Store::workspace_environments`, treating NULL mode as `"on"` and excluding
/// soft-deleted workspaces, archived environments, and environments not defined on this machine).
pub async fn workspace_environments(workspace_id: &str) -> Vec<String> {
    let Ok(Some(agents)) = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
    else {
        return Vec::new();
    };
    let Ok(store) = agents.ask(agent::DurableStore).await else {
        return Vec::new();
    };
    store
        .workspace_environments(workspace_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|m| {
            m.mode == "on"
                && !agent::env_hooks::is_env_archived(&m.env)
                && agent::env_hooks::is_env_defined_here(&m.env)
        })
        .map(|m| m.env)
        .collect()
}

/// Invoke `AgentToolingApi::set_session_environments` in-process over `agent::rpc_module` (§13.4).
pub(crate) async fn call_set_session_environments(
    rt: &Runtime,
    session: SessionId,
    name: &str,
    on: bool,
) -> anyhow::Result<SessionEnvironmentsState> {
    if kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .is_none()
    {
        bail!("agent actor is not running");
    }
    let mut methods: jsonrpsee::Methods = agent::rpc_module(rpc_core::Server::new(rt.clone()))
        .module
        .into();
    methods
        .extensions_mut()
        .insert(rpc_core::RpcPeer::internal());
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "set_session_environments",
        "params": {
            "session": session,
            "name": name,
            "on": on,
        }
    });
    let (raw, _) = methods
        .raw_json_request(&req.to_string(), 1)
        .await
        .context("dispatch set_session_environments")?;
    let val: serde_json::Value =
        serde_json::from_str(raw.get()).context("parse set_session_environments response")?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("set_session_environments failed");
        bail!("{msg}");
    }
    let result = val
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing result in set_session_environments response"))?;
    serde_json::from_value(result).context("decode SessionEnvironmentsState")
}

/// Non-expanding [`crate::materialize::SecretExpander`] used for agent-initiated draft `env_test`
/// runs (B2): replaces every `{{secret:...}}` placeholder with a safe literal marker and NEVER
/// touches the vault or external secret backends.
struct DraftPlaceholderExpander;

impl DraftPlaceholderExpander {
    fn replace_in_value(val: &mut serde_json::Value, refs: &[String]) {
        match val {
            serde_json::Value::String(s) => {
                for r in refs {
                    if s.contains(r.as_str()) {
                        *s = s.replace(r.as_str(), "<secret-not-expanded>");
                    }
                }
            }
            serde_json::Value::Array(arr) => {
                for item in arr {
                    Self::replace_in_value(item, refs);
                }
            }
            serde_json::Value::Object(map) => {
                for v in map.values_mut() {
                    Self::replace_in_value(v, refs);
                }
            }
            _ => {}
        }
    }
}

#[async_trait::async_trait]
impl crate::materialize::SecretExpander for DraftPlaceholderExpander {
    async fn expand_and_scrub(
        &self,
        _session: SessionId,
        payload: &mut serde_json::Value,
        refs: &[String],
    ) -> anyhow::Result<()> {
        if !refs.is_empty() {
            Self::replace_in_value(payload, refs);
        }
        Ok(())
    }
}

async fn run_probe_command(
    session: SessionId,
    cmd: &str,
    env_map: &std::collections::BTreeMap<String, String>,
    guarded: bool,
    wrap: Option<&dyn tools::spawn_wrap::SpawnWrap>,
    cwd: &std::path::Path,
) -> CheckItem {
    let mut policy_file_to_cleanup: Option<PathBuf> = None;
    let mut command = if guarded {
        let Some(wrap) = wrap else {
            return CheckItem {
                kind: CheckKind::Command,
                target: cmd.to_owned(),
                ok: false,
                detail: "guard: sandboxed requires guard SpawnWrap plugin".to_owned(),
            };
        };
        match wrap.wrap_shell(session, cmd, cwd, env_map, false).await {
            Ok(wrapped) => {
                policy_file_to_cleanup = wrapped.policy_file;
                let mut c = tokio::process::Command::new(&wrapped.program);
                c.args(&wrapped.args).current_dir(cwd);
                for (k, v) in &wrapped.env {
                    c.env(k, v);
                }
                c
            }
            Err(e) => {
                return CheckItem {
                    kind: CheckKind::Command,
                    target: cmd.to_owned(),
                    ok: false,
                    detail: format!("guard wrap failed: {e:#}"),
                };
            }
        }
    } else {
        #[cfg(unix)]
        let mut c = {
            let mut c = tokio::process::Command::new("/bin/sh");
            c.arg("-c").arg(cmd);
            c
        };
        #[cfg(windows)]
        let mut c = {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(cmd);
            c
        };
        c.current_dir(cwd);
        for (k, v) in env_map {
            c.env(k, v);
        }
        c
    };

    command.kill_on_drop(true);
    let output_res = tokio::time::timeout(TEST_CMD_TIMEOUT, command.output()).await;
    if let Some(p) = policy_file_to_cleanup {
        let _ = std::fs::remove_file(p);
    }
    let output = match output_res {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return CheckItem {
                kind: CheckKind::Command,
                target: cmd.to_owned(),
                ok: false,
                detail: format!("spawn error: {e}"),
            };
        }
        Err(_) => {
            return CheckItem {
                kind: CheckKind::Command,
                target: cmd.to_owned(),
                ok: false,
                detail: format!("timed out after {}s", TEST_CMD_TIMEOUT.as_secs()),
            };
        }
    };

    let code = output.status.code().unwrap_or(-1);
    let raw_snippet = if output.status.success() {
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.trim().is_empty() {
            String::from_utf8_lossy(&output.stdout).into_owned()
        } else {
            stderr.into_owned()
        }
    };
    let redacted = tools::secrets::redact(&raw_snippet);
    let first_line = redacted.trim().lines().next().unwrap_or("").trim();
    let snippet: String = first_line.chars().take(160).collect();
    let detail = if snippet.is_empty() {
        format!("exit {code}")
    } else {
        format!("exit {code} ({snippet})")
    };

    CheckItem {
        kind: CheckKind::Command,
        target: cmd.to_owned(),
        ok: output.status.success(),
        detail,
    }
}

/// Declare wire events emitted by the environments plugin.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    rt.register_wire_event::<EnvironmentsEvent>().await
}

/// Native plugin registering the `environments` actor, YAML mirror, `EnvOverlay` hook,
/// and six agent tools (design doc 232).
pub struct EnvironmentsPlugin;

impl Default for EnvironmentsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvironmentsPlugin {
    /// Create a new [`EnvironmentsPlugin`].
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl runtime::Plugin for EnvironmentsPlugin {
    fn name(&self) -> &'static str {
        "environments"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;

        let env_dir = rt.data_dir.join(ENVIRONMENTS_DIR);
        let store = EnvStore::open(env_dir).map_err(|e| anyhow::anyhow!("{e}"))?;

        let runtime_root = default_runtime_root();
        sweep_runtime_dir(&runtime_root);

        let service = Arc::new(EnvironmentsService::new(store, rt.clone(), runtime_root));

        // Install the process-wide `EnvOverlay`, `EnvRuntimeHook`, and 233 `project_env_source`
        // hooks (§15.2, §21–§23).
        install_env_overlay(Arc::new(ServiceOverlay(service.clone())));
        agent::env_hooks::install_env_runtime_hook(Arc::new(ServiceRuntimeHook(service.clone())));
        agent::workspaces::register_project_env_source(Arc::new(
            |store: agent::store::Store, project: String| {
                Box::pin(async move { project_environments_with_modes_in(&store, &project).await })
            },
        ));

        let actor = EnvironmentsActor::spawn(EnvironmentsActor::new(service.clone()));
        actor.register(ENVIRONMENTS_ACTOR)?;

        tokio::spawn(crate::tools::register(rt.clone(), service.clone()));
        tokio::spawn(crate::access::register_attention_source(
            rt.clone(),
            service.clone(),
        ));
        // Attach the already-open vault synchronously (startup DAG ensures `secrets` ran first)
        // so early `materialize_with` calls don't observe `vault == None`; if the vault is sealed
        // at boot, fall back to attaching asynchronously once unlocked.
        if let Some(vault) = secrets::handle(rt).await {
            service.attach_vault(vault);
        } else {
            tokio::spawn(attach_vault_when_open(rt.clone(), service.clone()));
        }
        tokio::spawn(periodic_login_check_loop(rt.clone(), service));
        Ok(())
    }
}

/// Periodic 10-minute login health-check loop for all currently active environments (§16.2).
async fn periodic_login_check_loop(rt: Runtime, service: Arc<EnvironmentsService>) {
    let mut interval = tokio::time::interval(LOGIN_CHECK_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // First tick fires immediately; skip so activation checks aren't duplicated at boot.
    interval.tick().await;
    loop {
        tokio::select! {
            _ = rt.shutdown.cancelled() => return,
            _ = interval.tick() => {}
        }
        // Snapshot distinct active env names + one representative overlay env map per env.
        let targets: Vec<(String, std::collections::BTreeMap<String, String>)> = {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for state in service.sessions.read().values() {
                for name in &state.active_names {
                    if seen.insert(name.clone()) {
                        out.push((name.clone(), state.materialized.env.clone()));
                    }
                }
            }
            out
        };
        for (name, overlay_env) in targets {
            let Ok(env) = service.store.get_approved_snapshot(&name) else {
                continue;
            };
            if !env
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Login { .. }))
            {
                continue;
            }
            let logins = service.login_runner.check_env(&env, &overlay_env).await;
            let needs_login = logins.iter().any(|l| l.state == LoginStatus::Expired);
            let login_expires_at_ms = logins.iter().filter_map(|l| l.expires_at_ms).min();
            rt.publish(EnvironmentsEvent::LoginState {
                name: env.name,
                logins,
                needs_login,
                login_expires_at_ms,
            })
            .await;
        }
    }
}

async fn attach_vault_when_open(rt: Runtime, service: Arc<EnvironmentsService>) {
    let vault = tokio::select! {
        _ = rt.shutdown.cancelled() => return,
        v = secrets::handle_when_open(&rt) => v,
    };
    if let Some(vault) = vault {
        service.attach_vault(vault);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::{BTreeMap, HashMap};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use parking_lot::Mutex;
    use runtime::SessionId;
    use tools::spawn_wrap::{GuardProfile, SpawnSpec, SpawnWrap, WrappedCommand};

    pub type WrapShellCall = (SessionId, PathBuf, BTreeMap<String, String>);

    /// Lightweight in-memory [`SpawnWrap`] for unit tests that records every `GuardProfile`
    /// configured and wraps `wrap_shell` into `/bin/sh -c` without touching the global static.
    #[derive(Default)]
    pub(crate) struct MockSpawnWrap {
        pub profiles: Mutex<HashMap<SessionId, GuardProfile>>,
        pub wrap_shell_calls: Mutex<Vec<WrapShellCall>>,
    }

    impl MockSpawnWrap {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
    }

    #[async_trait::async_trait]
    impl SpawnWrap for MockSpawnWrap {
        async fn configure_session(&self, profile: GuardProfile) -> anyhow::Result<()> {
            self.profiles.lock().insert(profile.session, profile);
            Ok(())
        }

        async fn clear_session(&self, session: SessionId) -> anyhow::Result<()> {
            self.profiles.lock().remove(&session);
            Ok(())
        }

        fn is_guarded(&self, session: SessionId) -> bool {
            self.profiles.lock().contains_key(&session)
        }

        async fn wrap_command(&self, spec: SpawnSpec) -> anyhow::Result<WrappedCommand> {
            Ok(WrappedCommand {
                program: spec.program,
                args: spec.args,
                env: spec.env,
                policy_file: None,
            })
        }

        async fn wrap_shell(
            &self,
            session: SessionId,
            script: &str,
            cwd: &Path,
            per_call_env: &BTreeMap<String, String>,
            _persist_state: bool,
        ) -> anyhow::Result<WrappedCommand> {
            self.wrap_shell_calls
                .lock()
                .push((session, cwd.to_path_buf(), per_call_env.clone()));
            #[cfg(unix)]
            let (program, args) = (
                PathBuf::from("/bin/sh"),
                vec!["-c".to_owned(), script.to_owned()],
            );
            #[cfg(windows)]
            let (program, args) = (
                PathBuf::from("cmd"),
                vec!["/C".to_owned(), script.to_owned()],
            );
            Ok(WrappedCommand {
                program,
                args,
                env: per_call_env.clone(),
                policy_file: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::model::{EnvColor, EnvPolicy, PathAccess, Primitive};
    use crate::plugin::test_support::MockSpawnWrap;
    use crate::wildcard::explain_with_home;

    fn make_service(tmp: &Path) -> Arc<EnvironmentsService> {
        let rt = Runtime::new(Default::default(), tmp.to_path_buf());
        let store = EnvStore::open(tmp.join(ENVIRONMENTS_DIR)).unwrap();
        let runtime_root = tmp.join("runtime");
        let svc = Arc::new(EnvironmentsService::new(store, rt, runtime_root));
        svc.set_test_spawn_wrap(Some(MockSpawnWrap::new()));
        svc
    }

    fn make_service_without_wrap(tmp: &Path) -> Arc<EnvironmentsService> {
        let rt = Runtime::new(Default::default(), tmp.to_path_buf());
        let store = EnvStore::open(tmp.join(ENVIRONMENTS_DIR)).unwrap();
        let runtime_root = tmp.join("runtime");
        let svc = Arc::new(EnvironmentsService::new(store, rt, runtime_root));
        svc.set_test_spawn_wrap(None);
        svc
    }

    fn simple_env(name: &str, auto_off: Option<&str>, inherit: bool) -> Environment {
        Environment {
            name: name.to_owned(),
            title: format!("Title {name}"),
            parent: crate::model::default_parent(),
            color: EnvColor::Green,
            status: EnvStatus::Draft,
            created_by: "agent:test".to_owned(),
            primitives: vec![
                Primitive::Var {
                    key: "HELLO_ENV".to_owned(),
                    value: format!("val-{name}"),
                },
                Primitive::File {
                    filename: "conf.txt".to_owned(),
                    content: "hello=world\n".to_owned(),
                    env: Some("CONF_PATH".to_owned()),
                    mode: None,
                },
                Primitive::Path {
                    glob: "~/work/**".to_owned(),
                    access: PathAccess::Readwrite,
                },
                Primitive::Host {
                    rule: "*.example.com:443".to_owned(),
                },
            ],
            policy: EnvPolicy {
                rules: PolicyRules::AskWrites,
                guard: GuardMode::Off,
                auto_off: auto_off.map(str::to_owned),
                inherit_to_subagents: inherit,
                ..Default::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    #[test]
    fn skill_constant_is_embedded() {
        assert!(!crate::ENVIRONMENTS_SKILL.trim().is_empty());
        assert!(crate::ENVIRONMENTS_SKILL.contains("env_put"));
    }

    #[test]
    fn explain_on_section_3_example() {
        let mut env: Environment =
            serde_yaml::from_str(crate::model::tests::DOC_SECTION_3_YAML).unwrap();
        // §3 example was written before §20 introduced `fence: open` default; exercise §4 strict rules.
        env.policy.fence = Fence::Strict;
        let home = Path::new("/Users/ops");

        // Hosts
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Host {
                    target: "sts.us-east-1.amazonaws.com:443".to_owned()
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Host {
                    target: "sts.gov-east-1.amazonaws.com:443".to_owned()
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Deny
        );
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Host {
                    target: "a.us5.datadoghq.com:443".to_owned()
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Host {
                    target: "a.us5.extra.datadoghq.com:443".to_owned()
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Deny
        );
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Host {
                    target: "10.40.8.12:443".to_owned()
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Allow
        );
        let imds = explain_with_home(
            &[&env],
            ExplainTarget::Host {
                target: "169.254.169.254:80".to_owned(),
            },
            Some(home),
            &[],
        );
        assert_eq!(imds.decision, AccessDecision::Deny);
        assert_eq!(imds.reason, "implicit private/metadata deny");

        // Paths
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Path {
                    target: "~/.aws/sso/cache/token.json".to_owned(),
                    write: false
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&env],
                ExplainTarget::Path {
                    target: "~/.ssh/id_ed25519".to_owned(),
                    write: false
                },
                Some(home),
                &[]
            )
            .decision,
            AccessDecision::Deny
        );
    }

    #[tokio::test]
    async fn service_draft_gate_overlay_test_and_auto_off_timer() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let overlay = ServiceOverlay(svc.clone());
        let session = SessionId::new();

        // Bare session returns None
        assert!(overlay.overlay(session).await.unwrap().is_none());

        // Put saves as draft; activation fails until approved
        let (saved, _) = svc
            .put(simple_env("short-ttl", Some("150ms"), true))
            .await
            .unwrap();
        assert_eq!(saved.status, EnvStatus::Draft);
        assert!(
            overlay
                .validate_activate(session, "short-ttl")
                .await
                .is_err()
        );
        assert!(
            overlay
                .session_changed(session, vec!["short-ttl".to_owned()])
                .await
                .is_err()
        );

        // env_test works on draft (guarded, via MockSpawnWrap) and attaches checks
        let mut env_for_test = simple_env("short-ttl", Some("150ms"), true);
        env_for_test.policy.fence = Fence::Standard;
        let (saved, _) = svc.put(env_for_test).await.unwrap();
        assert_eq!(saved.status, EnvStatus::Draft);
        let report = svc
            .test_environment(
                "short-ttl",
                vec!["test \"$HELLO_ENV\" = \"val-short-ttl\"".to_owned()],
                vec!["~/.ssh/id_ed25519".to_owned()],
                vec!["169.254.169.254:80".to_owned()],
            )
            .await
            .unwrap();
        assert!(report.passed, "report={report:?}");
        assert_eq!(report.items.len(), 3);
        assert_eq!(svc.get("short-ttl").unwrap().checks, Some(report));

        // Approve and activate
        svc.approve("short-ttl").await.unwrap();
        assert!(
            overlay
                .validate_activate(session, "short-ttl")
                .await
                .is_ok()
        );

        overlay
            .session_changed(session, vec!["short-ttl".to_owned()])
            .await
            .unwrap();

        let ov = overlay
            .overlay(session)
            .await
            .unwrap()
            .expect("active overlay");
        assert_eq!(
            ov.env.get("HELLO_ENV").map(String::as_str),
            Some("val-short-ttl")
        );
        assert_eq!(ov.rules.as_deref(), Some("ask_writes"));
        assert_eq!(ov.rules_env.as_deref(), Some("short-ttl"));
        assert_eq!(ov.per_env.len(), 1);
        assert_eq!(ov.per_env[0].name, "short-ttl");
        assert_eq!(ov.per_env[0].rules, "ask_writes");
        assert!(
            ov.per_env[0]
                .config_dir
                .as_ref()
                .unwrap()
                .join("conf.txt")
                .exists()
        );
        assert!(!ov.config_dir.as_ref().unwrap().join("conf.txt").exists());
        assert_eq!(
            tools::spawn_wrap::session_rules(session),
            Some(("ask_writes".to_owned(), "short-ttl".to_owned()))
        );

        let described = overlay
            .describe_active(session, &["short-ttl".to_owned()])
            .await
            .unwrap();
        assert_eq!(described.len(), 1);
        assert!(described[0].expires_at_ms.is_some());

        // Wait for auto_off timer to fire and tear down the session cleanly
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(overlay.overlay(session).await.unwrap().is_none());
        assert_eq!(tools::spawn_wrap::session_rules(session), None);
        assert!(!ov.config_dir.unwrap().exists());
    }

    #[tokio::test]
    async fn archive_pauses_session_l1_rematerializes_and_l3_l4_hooks_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let overlay = ServiceOverlay(svc.clone());
        let hook = ServiceRuntimeHook(svc.clone());
        let session = SessionId::new();

        // Create, approve v1, activate
        let env1 = simple_env("prod-svc", None, false);
        svc.put(env1).await.unwrap();
        svc.approve("prod-svc").await.unwrap();
        overlay
            .session_changed(session, vec!["prod-svc".to_owned()])
            .await
            .unwrap();
        let ov1 = overlay.overlay(session).await.unwrap().unwrap();
        assert_eq!(
            ov1.env.get("HELLO_ENV").map(String::as_str),
            Some("val-prod-svc")
        );

        // L1: edit into draft v2 -> live session still works; approving v2 rematerializes live session
        let mut v2 = svc.get("prod-svc").unwrap();
        v2.primitives[0] = Primitive::Var {
            key: "HELLO_ENV".to_owned(),
            value: "val-v2".to_owned(),
        };
        svc.put(v2).await.unwrap();
        svc.approve("prod-svc").await.unwrap();
        let ov2 = overlay.overlay(session).await.unwrap().unwrap();
        assert_eq!(ov2.env.get("HELLO_ENV").map(String::as_str), Some("val-v2"));

        // §21.3: archive pauses live session (never widens to Machine); unarchive resumes
        svc.archive("prod-svc").await.unwrap();
        assert_eq!(
            tools::registry::session_env_paused(session).as_deref(),
            Some("prod-svc")
        );
        // L3: schedule check rejects archived env
        assert!(
            agent::env_hooks::EnvRuntimeHook::check_schedule_environments(
                &hook,
                &["prod-svc".to_owned()],
            )
            .await
            .is_err()
        );
        svc.unarchive("prod-svc").await.unwrap();
        assert_eq!(tools::registry::session_env_paused(session), None);

        // L3: ask_all env rejected for unattended schedules
        let mut ask_env = simple_env("ask-all-env", None, false);
        ask_env.policy.rules = PolicyRules::AskAll;
        svc.put(ask_env).await.unwrap();
        svc.approve("ask-all-env").await.unwrap();
        let err = agent::env_hooks::EnvRuntimeHook::check_schedule_environments(
            &hook,
            &["ask-all-env".to_owned()],
        )
        .await
        .unwrap_err();
        assert!(err.contains("ask_all"), "{err}");

        // L4: session move fails closed into Checks when a declared literal path is missing
        let mut missing_env = simple_env("missing-path-env", None, false);
        missing_env.primitives.push(Primitive::Path {
            glob: "/nonexistent/theuth-l4-test-dir/file.txt".to_owned(),
            access: PathAccess::Read,
        });
        svc.put(missing_env).await.unwrap();
        svc.approve("missing-path-env").await.unwrap();
        let moved_session = SessionId::new();
        let res = agent::env_hooks::EnvRuntimeHook::session_moved(
            &hook,
            moved_session,
            &["missing-path-env".to_owned()],
        )
        .await;
        assert!(res.is_err());
        assert_eq!(
            tools::registry::session_env_paused(moved_session).as_deref(),
            Some("missing-path-env")
        );
        let checks = svc
            .get("missing-path-env")
            .unwrap()
            .checks
            .expect("checks recorded");
        assert!(!checks.passed);

        // Clean up global static state
        agent::env_hooks::EnvRuntimeHook::session_ended(&hook, session).await;
        agent::env_hooks::EnvRuntimeHook::session_ended(&hook, moved_session).await;
    }

    #[tokio::test]
    async fn session_overlay_populates_fence_and_deny_paths_matching_guard_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let overlay = ServiceOverlay(svc.clone());
        let session = SessionId::new();

        let env = simple_env("open-creds", None, false);
        svc.put(env).await.unwrap();
        svc.approve("open-creds").await.unwrap();
        overlay
            .session_changed(session, vec!["open-creds".to_owned()])
            .await
            .unwrap();

        let ov = overlay.overlay(session).await.unwrap().unwrap();
        assert_eq!(ov.fence, "open");
        assert!(
            ov.deny_paths.contains(&svc.rt.data_dir),
            "overlay.deny_paths must include data_dir: {:?}",
            ov.deny_paths
        );
        if let Some(home) = dirs::home_dir() {
            assert!(
                ov.deny_paths.contains(&home.join(".aws/credentials")),
                "overlay.deny_paths must include ~/.aws/credentials: {:?}",
                ov.deny_paths
            );
        }

        // Strict env overrides fence to "strict"
        let mut strict_env = simple_env("strict-env", None, false);
        strict_env.policy.fence = Fence::Strict;
        svc.put(strict_env).await.unwrap();
        svc.approve("strict-env").await.unwrap();
        // reconcile without SpawnWrap installed should fail closed and pause session
        svc.set_test_spawn_wrap(None);
        let err = overlay
            .session_changed(session, vec!["strict-env".to_owned()])
            .await;
        assert!(err.is_err());
        assert!(tools::registry::session_env_paused(session).is_some());

        overlay.session_changed(session, Vec::new()).await.unwrap();
    }

    #[tokio::test]
    async fn b2_env_test_draft_never_expands_secrets_uses_temp_cwd_and_fails_closed_without_wrap() {
        let tmp = tempfile::tempdir().unwrap();
        let svc_no_wrap = make_service_without_wrap(tmp.path());
        let mut draft = simple_env("draft-sec", None, false);
        draft.primitives.push(Primitive::Secret {
            key: "MY_SECRET".to_owned(),
            secret_ref: "{{secret:super-secret-ref}}".to_owned(),
        });
        svc_no_wrap.put(draft).await.unwrap();

        // Without SpawnWrap installed, env_test MUST fail closed (never fall back to unsandboxed /bin/sh).
        let err = svc_no_wrap
            .test_environment("draft-sec", vec!["echo hi".to_owned()], vec![], vec![])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("SpawnWrap"), "{err}");

        // With MockSpawnWrap installed, agent draft test:
        // 1. NEVER expands secret refs (replaces with placeholder and reports 'secret not expanded in draft test')
        // 2. Runs guarded via wrap_shell with cwd = isolated temp dir (NEVER data_dir!)
        let mock = MockSpawnWrap::new();
        svc_no_wrap.set_test_spawn_wrap(Some(mock.clone()));
        let report = svc_no_wrap
            .test_environment_as(
                "draft-sec",
                vec!["test \"$MY_SECRET\" = \"<secret-not-expanded>\"".to_owned()],
                vec![],
                vec![],
                false,
            )
            .await
            .unwrap();
        assert!(report.passed, "report={report:?}");
        assert!(
            report
                .items
                .iter()
                .any(|i| i.detail.contains("secret not expanded in draft test")),
            "expected draft secret notice in report: {report:?}"
        );

        let calls = mock.wrap_shell_calls.lock().clone();
        assert_eq!(calls.len(), 1);
        let (_sid, cwd, env_map) = &calls[0];
        assert_ne!(cwd, &svc_no_wrap.rt.data_dir, "cwd must never be data_dir");
        assert_eq!(
            env_map.get("MY_SECRET").map(String::as_str),
            Some("<secret-not-expanded>")
        );
    }

    #[tokio::test]
    async fn b9_open_fence_fails_closed_and_pauses_session_when_spawn_wrap_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service_without_wrap(tmp.path());
        let session = SessionId::new();

        let env = simple_env("open-no-wrap", None, false);
        assert_eq!(env.policy.fence, Fence::Open);
        svc.put(env).await.unwrap();
        svc.approve("open-no-wrap").await.unwrap();

        let err = svc
            .reconcile_session(session, vec!["open-no-wrap".to_owned()])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("SpawnWrap"), "{err}");
        let paused = tools::registry::session_env_paused(session)
            .expect("B9: session must be paused when SpawnWrap is unavailable for Open fence");
        assert!(paused.contains("open-no-wrap"), "{paused}");
        assert!(svc.session_overlay(session).is_none());

        // Cleanup global static
        tools::registry::set_session_env_paused(session, None);
    }

    #[tokio::test]
    async fn m6_reconcile_session_notifies_mcp_and_registry_on_mcp_or_guard_change() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        let env1 = simple_env("m6-env", None, false);
        svc.put(env1).await.unwrap();
        svc.approve("m6-env").await.unwrap();

        assert_eq!(svc.test_mcp_notify_count(), 0);

        // 1. Entering env mode triggers CloseSessionEnvMcp + BumpHiddenEpoch.
        svc.reconcile_session(session, vec!["m6-env".to_owned()])
            .await
            .unwrap();
        assert_eq!(svc.test_mcp_notify_count(), 1);

        // 2. Identical reconcile (no MCP or guard change) does NOT redundantly trigger.
        svc.reconcile_session(session, vec!["m6-env".to_owned()])
            .await
            .unwrap();
        assert_eq!(svc.test_mcp_notify_count(), 1);

        // 3. Adding an MCP server and approving triggers notification.
        let mut env2 = svc.get("m6-env").unwrap();
        env2.primitives.push(Primitive::Mcp {
            server: "github".to_owned(),
            env: Default::default(),
        });
        svc.put(env2).await.unwrap();
        svc.approve("m6-env").await.unwrap();
        assert_eq!(svc.test_mcp_notify_count(), 2);

        // 4. Changing guard policy (fence Open -> Standard) triggers notification.
        let mut env3 = svc.get("m6-env").unwrap();
        env3.policy.fence = Fence::Standard;
        svc.put(env3).await.unwrap();
        svc.approve("m6-env").await.unwrap();
        assert_eq!(svc.test_mcp_notify_count(), 3);

        // 5. Turning off all envs triggers notification.
        svc.reconcile_session(session, Vec::new()).await.unwrap();
        assert_eq!(svc.test_mcp_notify_count(), 4);
    }

    #[tokio::test]
    async fn r6_auto_off_timer_deactivates_without_human_card_and_respects_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        let env = simple_env("auto-off-fast", Some("1s"), false);
        svc.put(env).await.unwrap();
        svc.approve("auto-off-fast").await.unwrap();

        svc.reconcile_session(session, vec!["auto-off-fast".to_owned()])
            .await
            .unwrap();
        assert!(svc.is_env_active_in_session(session, "auto-off-fast"));

        // Wait for the 1s auto_off timer to fire and tear down without needing any approval card.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while svc.is_env_active_in_session(session, "auto-off-fast")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !svc.is_env_active_in_session(session, "auto-off-fast"),
            "auto_off timer must deactivate expired environment"
        );
    }

    static ENV_HOOK_TEST_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

    #[tokio::test]
    async fn joint_workspace_and_project_environments_readers_and_new_item_defaults() {
        let _lock = ENV_HOOK_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let agents = agent::spawn_test_agents(rt.clone(), |_| false)
            .await
            .unwrap();
        let store = agents.ask(agent::DurableStore).await.unwrap();

        // Register 232's project_environments reader with 233's register_project_env_source.
        agent::workspaces::register_project_env_source(Arc::new(
            |store: agent::store::Store, project: String| {
                Box::pin(async move { project_environments_with_modes_in(&store, &project).await })
            },
        ));

        store
            .create_workspace(
                "ws-live",
                "Live Space",
                &["Acme".into()],
                None,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-live", "ws-on", true, "on")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-live", "ws-avail", true, "available")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-live", "ws-removed", true, "on")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-live", "ws-removed", false, "on")
            .await
            .unwrap();

        // Soft-deleted workspace must return empty from workspace_environments.
        store
            .create_workspace("ws-dead", "Dead", &[], None, None, None, 1001)
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-dead", "ghost-env", true, "on")
            .await
            .unwrap();
        store.delete_workspace("ws-dead", 1002).await.unwrap();

        // Project defaults: proj-on=on, proj-avail=available.
        store
            .set_project_environment("Acme", "proj-on", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Acme", "proj-avail", true, Some("available"))
            .await
            .unwrap();

        // 1. environments::workspace_environments reads 233's workspace_environments table.
        assert_eq!(workspace_environments("ws-live").await, vec!["ws-on"]);
        assert!(workspace_environments("ws-dead").await.is_empty());
        assert!(workspace_environments("main").await.is_empty());

        // 2. environments::project_environments_with_modes + project_environments read 232's table.
        assert_eq!(project_environments("Acme").await, vec!["proj-on"]);
        assert_eq!(
            project_environments_with_modes("Acme").await,
            vec![
                ("proj-avail".to_owned(), "available".to_owned()),
                ("proj-on".to_owned(), "on".to_owned()),
            ]
        );

        // 3. 233's new_item_defaults composes the registered 232 reader + 233 workspace defaults.
        let defaults = agent::workspaces::new_item_defaults(Some("ws-live".into()), None)
            .await
            .unwrap();
        assert_eq!(defaults.project.as_deref(), Some("Acme"));
        assert_eq!(defaults.environments, vec!["proj-on", "ws-on"]);
        assert_eq!(defaults.available, vec!["proj-avail", "ws-avail"]);

        // 4. Regression (Bug #2 / joint review #8): CreateSession on `Agents` with a registered
        //    project_env_source must not self-ask `Agents` and deadlock.
        let created = tokio::time::timeout(
            Duration::from_secs(5),
            agents.ask(agent::CreateSession {
                options: agent::CreateSessionOptions {
                    project: Some("Acme".into()),
                    workspace: Some("ws-live".into()),
                    ..Default::default()
                },
                peer: None,
            }),
        )
        .await
        .expect("CreateSession with registered project_env_source must not self-ask deadlock")
        .expect("CreateSession failed");
        let saved_envs = store.session_environments(created.session).await.unwrap();
        assert_eq!(saved_envs, vec!["proj-on", "ws-on"]);
        tools::registry::set_session_env_paused(created.session, None);

        agent::workspaces::clear_project_env_source();
        agents.kill();
        agents.wait_for_shutdown().await;
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(agent::AGENT_ACTOR);
        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn s25_session_moved_missing_env_pauses_fail_closed_with_machine_name() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let hook = ServiceRuntimeHook(svc.clone());
        let moved_session = SessionId::new();
        let machine = svc.engine_id();

        let err = agent::env_hooks::EnvRuntimeHook::session_moved(
            &hook,
            moved_session,
            &["only-on-source-box".to_owned()],
        )
        .await
        .expect_err("moving a session with an env undefined on destination must fail closed");

        let expected = format!("environment only-on-source-box is not defined on {machine}");
        assert_eq!(err.to_string(), expected);
        assert_eq!(
            tools::registry::session_env_paused(moved_session).as_deref(),
            Some(expected.as_str())
        );

        // reconcile_session (e.g. lazy restore or explicit toggle of a missing env) also pauses
        // fail closed with the exact same reason instead of widening to Machine.
        let explicit_session = SessionId::new();
        let err2 = svc
            .reconcile_session(explicit_session, vec!["only-on-source-box".to_owned()])
            .await
            .expect_err("missing active env must fail closed");
        assert_eq!(err2.to_string(), expected);
        assert_eq!(
            tools::registry::session_env_paused(explicit_session).as_deref(),
            Some(expected.as_str())
        );

        agent::env_hooks::EnvRuntimeHook::session_ended(&hook, moved_session).await;
        agent::env_hooks::EnvRuntimeHook::session_ended(&hook, explicit_session).await;
    }

    #[tokio::test]
    async fn s25_defaults_skip_and_report_missing_env_but_explicit_toggle_does_not_skip() {
        let _lock = ENV_HOOK_TEST_LOCK.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let hook = Arc::new(ServiceRuntimeHook(svc.clone()));

        // Only `local-ok` is defined on this machine; `remote-only` and `remote-avail` are not.
        svc.put(simple_env("local-ok", None, false)).await.unwrap();
        svc.approve("local-ok").await.unwrap();

        let prev_hook = agent::env_hooks::env_runtime_hook();
        agent::env_hooks::install_env_runtime_hook(hook);

        let store = agent::store::Store::open_memory().await.unwrap();
        store
            .create_project("Acme", &agent::store::projects::ProjectPatch::default())
            .await
            .unwrap();
        store
            .set_project_environment("Acme", "local-ok", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Acme", "remote-only", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Acme", "remote-avail", true, Some("available"))
            .await
            .unwrap();

        // Project/workspace defaults naming envs missing on THIS machine are skipped & reported
        // (not an error).
        let defaults =
            agent::workspaces::resolve_new_item_defaults(&store, None, Some("Acme"), None, None)
                .await
                .unwrap();
        assert_eq!(defaults.environments, vec!["local-ok"]);
        assert!(defaults.available.is_empty());
        assert_eq!(
            defaults.skipped_environments,
            vec!["remote-avail", "remote-only"]
        );

        // Explicit session toggle naming a missing env is NOT skipped (so activation fails closed
        // and pauses the session rather than widening to Machine).
        let explicit = agent::workspaces::resolve_new_item_defaults(
            &store,
            None,
            Some("Acme"),
            None,
            Some(&["remote-only".to_owned()]),
        )
        .await
        .unwrap();
        assert_eq!(explicit.environments, vec!["remote-only"]);

        // Restore previous global hook (or clear it so sibling tests are unaffected).
        match prev_hook {
            Some(prev) => agent::env_hooks::install_env_runtime_hook(prev),
            None => agent::env_hooks::clear_env_runtime_hook(),
        }
    }

    #[tokio::test]
    async fn reconcile_session_runs_login_checks_in_background() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        let mut env = simple_env("slow-login", None, false);
        env.primitives.push(Primitive::Login {
            name: "sso".to_owned(),
            command: "true".to_owned(),
            check: Some("sleep 1".to_owned()),
            device_code: false,
            interactive: false,
            grants: Vec::new(),
        });
        svc.put(env).await.unwrap();
        svc.approve("slow-login").await.unwrap();

        tokio::time::timeout(
            Duration::from_millis(500),
            svc.reconcile_session(session, vec!["slow-login".to_owned()]),
        )
        .await
        .expect("reconcile_session must not block on slow login check subprocesses")
        .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while svc.login_runner().cached_for_env("slow-login").is_empty()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let states = svc.login_runner().cached_for_env("slow-login");
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].name, "sso");
        assert_eq!(states[0].state, LoginStatus::Ok);
    }

    #[tokio::test]
    async fn service_exposes_effective_guard_and_hidden_paths_for_open_env_and_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());

        // Populate machine inventory with a kube context and a gcloud config.
        svc.put_machine_inventory(MachineInventory {
            engine: "test-host".to_owned(),
            scanned_at_ms: 1_700_000_000_000,
            items: vec![
                crate::model::InventoryItem {
                    kind: "kube_context".to_owned(),
                    name: "rwx".to_owned(),
                    detail: String::new(),
                    paths: vec!["~/.kube/config".to_owned(), "~/.kube/rwx/**".to_owned()],
                },
                crate::model::InventoryItem {
                    kind: "gcloud_config".to_owned(),
                    name: "default".to_owned(),
                    detail: String::new(),
                    paths: vec!["~/.config/gcloud".to_owned()],
                },
            ],
        })
        .unwrap();

        // Create k8s-rwx-like env: fence open, stored policy.guard = off, two kube paths.
        let mut env = simple_env("k8s-rwx", None, false);
        env.policy.fence = Fence::Open;
        env.policy.guard = GuardMode::Off;
        env.primitives = vec![
            Primitive::Path {
                glob: "~/.kube/config".to_owned(),
                access: crate::model::PathAccess::Read,
            },
            Primitive::Path {
                glob: "~/.kube/rwx/**".to_owned(),
                access: crate::model::PathAccess::Read,
            },
        ];
        let (saved, _) = svc.put(env).await.unwrap();
        assert_eq!(saved.guard, GuardMode::Sandboxed);
        assert!(saved.hidden_paths.iter().any(|p| p == "~/.config/gcloud"));
        assert!(saved.hidden_paths.iter().any(|p| p == "theuth data"));

        // Verify on-disk YAML does NOT persist transient top-level `guard` or `hidden_paths`.
        let raw_yaml =
            std::fs::read_to_string(tmp.path().join("environments/k8s-rwx.yaml")).unwrap();
        assert!(
            !raw_yaml.contains("\nhidden_paths:") && !raw_yaml.starts_with("hidden_paths:"),
            "transient hidden_paths must not be written to YAML:\n{raw_yaml}"
        );

        let approved = svc.approve("k8s-rwx").await.unwrap();
        assert_eq!(approved.guard, GuardMode::Sandboxed);

        // get_environment returns effective guard (sandboxed) even though stored policy.guard is off.
        let detail = svc.get("k8s-rwx").unwrap();
        assert_eq!(detail.policy.guard, GuardMode::Off);
        assert_eq!(detail.guard, GuardMode::Sandboxed);
        assert!(
            detail.hidden_paths.iter().any(|p| p == "~/.config/gcloud"),
            "expected ~/.config/gcloud in hidden_paths: {:?}",
            detail.hidden_paths
        );
        assert!(
            detail.hidden_paths.iter().any(|p| p == "theuth data"),
            "expected 'theuth data' in hidden_paths: {:?}",
            detail.hidden_paths
        );
        assert!(
            !detail.hidden_paths.iter().any(|p| p == "~/.kube/config"),
            "kept ~/.kube/config should not be hidden: {:?}",
            detail.hidden_paths
        );

        // list_environments summary also exposes effective guard and hidden_paths.
        let summaries = svc.list_summaries().unwrap();
        let k8s_summary = summaries.iter().find(|s| s.name == "k8s-rwx").unwrap();
        assert_eq!(k8s_summary.guard, GuardMode::Sandboxed);
        assert!(
            k8s_summary
                .hidden_paths
                .iter()
                .any(|p| p == "~/.config/gcloud")
        );
        assert!(k8s_summary.hidden_paths.iter().any(|p| p == "theuth data"));

        // EnvOverlay::describe_active and ServiceRuntimeHook::describe_active derive sandboxed too.
        let sid = SessionId::new();
        let overlay_hook = ServiceOverlay(svc.clone());
        let overlay_active = overlay_hook
            .describe_active(sid, &["k8s-rwx".to_owned()])
            .await
            .unwrap();
        assert_eq!(overlay_active[0].guard, "sandboxed");

        let runtime_hook = ServiceRuntimeHook(svc.clone());
        let runtime_active = agent::env_hooks::EnvRuntimeHook::describe_active(
            &runtime_hook,
            sid,
            &["k8s-rwx".to_owned()],
        )
        .await
        .unwrap();
        assert_eq!(runtime_active[0].guard, "sandboxed");

        // Machine environment reports guard: off and empty hidden_paths.
        let machine = svc.get(crate::model::MACHINE_ENV_NAME).unwrap();
        assert_eq!(machine.guard, GuardMode::Off);
        assert!(machine.hidden_paths.is_empty());
    }
}
