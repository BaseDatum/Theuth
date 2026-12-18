//! Owner JSON-RPC API for environments (design doc 232 §9, §13.4, §16.3).

use std::sync::Arc;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{Server, UNAUTHORIZED};
use runtime::SessionId;
use uuid::Uuid;

use crate::model::{
    AccessRequest, AccessRequestDecision, ActiveEnvSummary, AddAllowPatternResult,
    CheckEnvironmentLoginsResult, CheckReport, DeleteEnvironmentResult, Environment,
    EnvironmentSummary, EnvironmentsEvent, ExplainResult, ExplainTarget, LoginOutcome, LoginStatus,
    MachineInventory, Primitive, RevokeAllowPatternResult, validate_environment_logins,
};
use crate::plugin::{ENVIRONMENTS_ACTOR, EnvironmentsActor, EnvironmentsService, GetService};
use crate::store::StoreError;

fn rpc_err(e: StoreError) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(e.rpc_code(), e.to_string(), None::<()>)
}

async fn service() -> RpcResult<Arc<EnvironmentsService>> {
    let actor = rpc_core::lookup::<EnvironmentsActor>(ENVIRONMENTS_ACTOR)?;
    let handle = rpc_core::send(&actor, GetService).await?;
    Ok(handle.0)
}

/// 219 §2.4 / 232 §9: direct authenticated owner press (not guest, not internal, not closed,
/// not forwarded from another engine).
fn is_human_press(ext: &Extensions) -> bool {
    secrets::rpc::human_press(ext) && ext.get::<agent::rpc_forward::Forwarded>().is_none()
}

/// Raise a human-only approval card (`env.approve`) when `approve_environment` is called
/// from an internal or forwarded connection rather than a direct UI press (§9).
async fn confirm_approve(name: &str) -> RpcResult<()> {
    let req = tools::approval::RequestApproval {
        session: SessionId(Uuid::nil()),
        tool: "env.approve".to_owned(),
        args: serde_json::json!({ "name": name }),
        risk: tools::Risk::Destructive,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    tools::ask_human_only(req).await.map_err(|e| {
        ErrorObjectOwned::owned(
            UNAUTHORIZED,
            format!("environment approval for `{name}` requires human owner confirmation: {e:#}"),
            None::<()>,
        )
    })?;
    Ok(())
}

/// Raise a human-only approval card (`env.login`) when `run_environment_login` is called
/// from an internal or forwarded connection rather than a direct UI press (§16.2, §16.3).
async fn confirm_login(name: &str, login: &str) -> RpcResult<()> {
    let req = tools::approval::RequestApproval {
        session: SessionId(Uuid::nil()),
        tool: "env.login".to_owned(),
        args: serde_json::json!({ "name": name, "login": login }),
        risk: tools::Risk::Destructive,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    tools::ask_human_only(req).await.map_err(|e| {
        ErrorObjectOwned::owned(
            UNAUTHORIZED,
            format!(
                "environment sign-in `{login}` for `{name}` requires human owner confirmation: {e:#}"
            ),
            None::<()>,
        )
    })?;
    Ok(())
}

/// Owner-audience RPC methods for managing environments (§13.4, §16.3).
#[rpc_core_macros::rpc_descriptors(
    owner = "environments",
    descriptors = rpc_descriptors,
    audience = "owner"
)]
#[rpc(server, client)]
pub trait EnvironmentsApi {
    /// List all environments with summaries, check status, and active sessions.
    #[method(name = "list_environments", with_extensions)]
    async fn list_environments(&self) -> RpcResult<Vec<EnvironmentSummary>>;

    /// Read a single environment definition by name (placeholders intact, never values).
    #[method(name = "get_environment", with_extensions)]
    async fn get_environment(&self, name: String) -> RpcResult<Environment>;

    /// Create or replace an environment definition. Always persisted with `status: "draft"`.
    #[method(name = "put_environment", with_extensions)]
    async fn put_environment(&self, env: Environment) -> RpcResult<Environment>;

    /// Approve a draft environment (`status: "approved"`). Enforces the 219 §2.4 human press rule.
    #[method(name = "approve_environment", with_extensions)]
    async fn approve_environment(&self, name: String) -> RpcResult<Environment>;

    /// Delete an environment file and detach it from any active sessions.
    #[method(name = "delete_environment", with_extensions)]
    async fn delete_environment(&self, name: String) -> RpcResult<DeleteEnvironmentResult>;

    /// Run command, deny-path, and deny-host probes against an environment and attach the report.
    #[method(name = "test_environment", with_extensions)]
    async fn test_environment(
        &self,
        name: String,
        commands: Option<Vec<String>>,
        deny_paths: Option<Vec<String>>,
        deny_hosts: Option<Vec<String>>,
    ) -> RpcResult<CheckReport>;

    /// Evaluate the wildcard matcher for one environment against a host or path target.
    #[method(name = "explain_environment", with_extensions)]
    async fn explain_environment(
        &self,
        name: String,
        target: ExplainTarget,
    ) -> RpcResult<ExplainResult>;

    /// Run a declared `login` flow outside any sandbox on human press (§16.3).
    #[method(name = "run_environment_login", with_extensions)]
    async fn run_environment_login(
        &self,
        name: String,
        login: String,
        session: Option<SessionId>,
    ) -> RpcResult<LoginOutcome>;

    /// Run all `login.check` health probes for an environment on demand (§16.3).
    #[method(name = "check_environment_logins", with_extensions)]
    async fn check_environment_logins(
        &self,
        name: String,
    ) -> RpcResult<CheckEnvironmentLoginsResult>;

    /// Read this engine's discovered credential inventory (`machine.<engine>.inventory.yaml`, §23.2).
    #[method(name = "get_machine_inventory", with_extensions)]
    async fn get_machine_inventory(&self) -> RpcResult<MachineInventory>;

    /// Save this engine's discovered credential inventory (metadata only, §23.2).
    #[method(name = "put_machine_inventory", with_extensions)]
    async fn put_machine_inventory(
        &self,
        inventory: MachineInventory,
    ) -> RpcResult<MachineInventory>;

    /// Archive an environment; pauses any live sessions carrying it (§21.3, §23.2).
    #[method(name = "archive_environment", with_extensions)]
    async fn archive_environment(&self, name: String) -> RpcResult<Environment>;

    /// Unarchive an environment; resumes paused sessions if approved (§21.3, §23.2).
    #[method(name = "unarchive_environment", with_extensions)]
    async fn unarchive_environment(&self, name: String) -> RpcResult<Environment>;

    /// Add a per-session, per-environment command-prefix allow pattern (max 1h TTL, §17.4 L6, §23.2).
    #[method(name = "add_env_allow_pattern", with_extensions)]
    async fn add_env_allow_pattern(
        &self,
        session: SessionId,
        env: String,
        prefix: String,
        ttl_secs: u64,
    ) -> RpcResult<AddAllowPatternResult>;

    /// List active per-session command-prefix allow patterns (§23.2).
    #[method(name = "list_env_allow_patterns", with_extensions)]
    async fn list_env_allow_patterns(
        &self,
        session: SessionId,
    ) -> RpcResult<Vec<tools::registry::EnvAllowPattern>>;

    /// Revoke one per-session command-prefix allow pattern by id (§23.2).
    #[method(name = "revoke_env_allow_pattern", with_extensions)]
    async fn revoke_env_allow_pattern(
        &self,
        session: SessionId,
        id: String,
    ) -> RpcResult<RevokeAllowPatternResult>;

    /// List replicated environment access requests (`status`: `"pending"` | `"all"`, §24.3).
    #[method(name = "list_access_requests", with_extensions)]
    async fn list_access_requests(
        &self,
        session: Option<SessionId>,
        status: Option<String>,
    ) -> RpcResult<Vec<AccessRequest>>;

    /// Resolve a pending access request (`decision`: `"add"` | `"session"` | `"deny"`).
    /// Direct human press only — internal, forwarded, guest, or double callers are rejected (§24.3).
    #[method(name = "resolve_access_request", with_extensions)]
    async fn resolve_access_request(
        &self,
        id: String,
        decision: AccessRequestDecision,
        note: Option<String>,
    ) -> RpcResult<AccessRequest>;

    /// Reset an active environment's `auto_off` timer to `now + minutes` (or `now + policy.auto_off`),
    /// capped at 8 hours. Direct human press only.
    #[method(name = "extend_session_environment", with_extensions)]
    async fn extend_session_environment(
        &self,
        session: SessionId,
        env: String,
        minutes: Option<u64>,
    ) -> RpcResult<Vec<ActiveEnvSummary>>;
}

#[async_trait]
impl EnvironmentsApiServer for Server {
    async fn list_environments(&self, ext: &Extensions) -> RpcResult<Vec<EnvironmentSummary>> {
        rpc_core::owner(ext)?;
        service().await?.list_summaries().map_err(rpc_err)
    }

    async fn get_environment(&self, ext: &Extensions, name: String) -> RpcResult<Environment> {
        rpc_core::owner(ext)?;
        service().await?.get(&name).map_err(rpc_err)
    }

    async fn put_environment(
        &self,
        ext: &Extensions,
        mut env: Environment,
    ) -> RpcResult<Environment> {
        rpc_core::owner(ext)?;
        if let Err(msg) = validate_environment_logins(&env) {
            return Err(rpc_err(StoreError::Invalid(msg)));
        }
        if env.created_by.trim().is_empty() {
            env.created_by = "human".to_owned();
        }
        let (saved, _warnings) = service().await?.put(env).await.map_err(rpc_err)?;
        Ok(saved)
    }

    async fn approve_environment(&self, ext: &Extensions, name: String) -> RpcResult<Environment> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            confirm_approve(&name).await?;
        }
        service().await?.approve(&name).await.map_err(rpc_err)
    }

    async fn delete_environment(
        &self,
        ext: &Extensions,
        name: String,
    ) -> RpcResult<DeleteEnvironmentResult> {
        rpc_core::owner(ext)?;
        service().await?.delete(&name).await.map_err(rpc_err)
    }

    async fn test_environment(
        &self,
        ext: &Extensions,
        name: String,
        commands: Option<Vec<String>>,
        deny_paths: Option<Vec<String>>,
        deny_hosts: Option<Vec<String>>,
    ) -> RpcResult<CheckReport> {
        rpc_core::owner(ext)?;
        let human = is_human_press(ext);
        service()
            .await?
            .test_environment_as(
                &name,
                commands.unwrap_or_default(),
                deny_paths.unwrap_or_default(),
                deny_hosts.unwrap_or_default(),
                human,
            )
            .await
            .map_err(rpc_err)
    }

    async fn explain_environment(
        &self,
        ext: &Extensions,
        name: String,
        target: ExplainTarget,
    ) -> RpcResult<ExplainResult> {
        rpc_core::owner(ext)?;
        service().await?.explain_one(&name, target).map_err(rpc_err)
    }

    async fn run_environment_login(
        &self,
        ext: &Extensions,
        name: String,
        login: String,
        session: Option<SessionId>,
    ) -> RpcResult<LoginOutcome> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            confirm_login(&name, &login).await?;
        }
        let svc = service().await?;
        run_environment_login_on(&svc, ext, &name, &login, session).await
    }

    async fn check_environment_logins(
        &self,
        ext: &Extensions,
        name: String,
    ) -> RpcResult<CheckEnvironmentLoginsResult> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "checking environment logins on demand requires a direct human press",
                None::<()>,
            ));
        }
        let svc = service().await?;
        check_environment_logins_on(&svc, ext, &name).await
    }

    async fn get_machine_inventory(&self, ext: &Extensions) -> RpcResult<MachineInventory> {
        rpc_core::owner(ext)?;
        service().await?.get_machine_inventory().map_err(rpc_err)
    }

    async fn put_machine_inventory(
        &self,
        ext: &Extensions,
        inventory: MachineInventory,
    ) -> RpcResult<MachineInventory> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .put_machine_inventory(inventory)
            .map_err(rpc_err)
    }

    async fn archive_environment(&self, ext: &Extensions, name: String) -> RpcResult<Environment> {
        rpc_core::owner(ext)?;
        service().await?.archive(&name).await.map_err(rpc_err)
    }

    async fn unarchive_environment(
        &self,
        ext: &Extensions,
        name: String,
    ) -> RpcResult<Environment> {
        rpc_core::owner(ext)?;
        // B8: unarchiving can resume paused sessions and restore approved state — direct human press only.
        if !is_human_press(ext) {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "unarchiving an environment requires a direct human press",
                None::<()>,
            ));
        }
        service().await?.unarchive(&name).await.map_err(rpc_err)
    }

    async fn add_env_allow_pattern(
        &self,
        ext: &Extensions,
        session: SessionId,
        env: String,
        prefix: String,
        ttl_secs: u64,
    ) -> RpcResult<AddAllowPatternResult> {
        rpc_core::owner(ext)?;
        // B8: adding an allow pattern bypasses ask_all/ask_writes approval cards — direct human press only.
        if !is_human_press(ext) {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "adding an environment allow pattern requires a direct human press",
                None::<()>,
            ));
        }
        service()
            .await?
            .add_allow_pattern(session, env, prefix, ttl_secs)
            .map_err(rpc_err)
    }

    async fn list_env_allow_patterns(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<Vec<tools::registry::EnvAllowPattern>> {
        rpc_core::owner(ext)?;
        Ok(service().await?.list_allow_patterns(session))
    }

    async fn revoke_env_allow_pattern(
        &self,
        ext: &Extensions,
        session: SessionId,
        id: String,
    ) -> RpcResult<RevokeAllowPatternResult> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .revoke_allow_pattern(session, &id)
            .map_err(rpc_err)
    }

    async fn list_access_requests(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        status: Option<String>,
    ) -> RpcResult<Vec<AccessRequest>> {
        rpc_core::owner(ext)?;
        let pending_only = match status.as_deref().map(str::trim) {
            None | Some("") | Some("all") => false,
            Some("pending") => true,
            Some(other) => {
                return Err(rpc_err(StoreError::Invalid(format!(
                    "invalid status `{other}` (expected `pending` or `all`)"
                ))));
            }
        };
        service()
            .await?
            .list_access_requests(session, pending_only)
            .map_err(rpc_err)
    }

    async fn resolve_access_request(
        &self,
        ext: &Extensions,
        id: String,
        decision: AccessRequestDecision,
        note: Option<String>,
    ) -> RpcResult<AccessRequest> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "resolving an access request requires a direct human press",
                None::<()>,
            ));
        }
        service()
            .await?
            .resolve_access_request(&id, decision, note)
            .await
            .map_err(rpc_err)
    }

    async fn extend_session_environment(
        &self,
        ext: &Extensions,
        session: SessionId,
        env: String,
        minutes: Option<u64>,
    ) -> RpcResult<Vec<ActiveEnvSummary>> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "extending a session environment auto-off timer requires a direct human press",
                None::<()>,
            ));
        }
        let svc = service().await?;
        extend_session_environment_on(&svc, ext, session, &env, minutes).await
    }
}

async fn extend_session_environment_on(
    svc: &Arc<EnvironmentsService>,
    ext: &Extensions,
    session: SessionId,
    env: &str,
    minutes: Option<u64>,
) -> RpcResult<Vec<ActiveEnvSummary>> {
    if !is_human_press(ext) {
        return Err(ErrorObjectOwned::owned(
            UNAUTHORIZED,
            "extending a session environment auto-off timer requires a direct human press",
            None::<()>,
        ));
    }
    svc.extend_session_environment(session, env, minutes)
        .await
        .map_err(rpc_err)
}

async fn run_environment_login_on(
    svc: &EnvironmentsService,
    ext: &Extensions,
    name: &str,
    login: &str,
    session: Option<SessionId>,
) -> RpcResult<LoginOutcome> {
    // B8: load ONLY the pinned approved snapshot — never run an unapproved draft's login.command.
    let env = svc.get_approved_snapshot(name).map_err(rpc_err)?;
    let exists = env
        .primitives
        .iter()
        .any(|p| matches!(p, Primitive::Login { name: n, .. } if n == login));
    if !exists {
        return Err(rpc_err(StoreError::Invalid(format!(
            "login `{login}` not found in approved environment `{name}`"
        ))));
    }

    let target_session = session.unwrap_or(SessionId(Uuid::nil()));
    let engine_is_headless =
        crate::login::is_engine_headless() || ext.get::<agent::rpc_forward::Forwarded>().is_some();

    let mut temp_dir_guard = None;
    let overlay_env = match tools::spawn_wrap::fetch_session_overlay(target_session).await {
        Ok(Some(ov)) => ov
            .resolve_env_for_names(std::slice::from_ref(&env.name))
            .unwrap_or_else(|_| tools::spawn_wrap::resolved_overlay_env(&ov)),
        _ => {
            let (map, tmp) = crate::login::build_lightweight_overlay_async(env.clone()).await;
            temp_dir_guard = tmp;
            map
        }
    };

    let outcome = svc
        .login_runner()
        .run_env_login(
            &env,
            login,
            target_session,
            &overlay_env,
            engine_is_headless,
            |_| {},
        )
        .await;
    drop(temp_dir_guard);

    let all_states = svc.login_runner().cached_for_env(&env.name);
    let needs_login = svc.login_runner().needs_login(&env.name);
    let login_expires_at_ms = svc.login_runner().earliest_expiry_ms(&env.name);
    svc.runtime()
        .publish(EnvironmentsEvent::LoginState {
            name: env.name,
            needs_login,
            login_expires_at_ms,
            logins: all_states,
        })
        .await;

    Ok(outcome)
}

async fn check_environment_logins_on(
    svc: &EnvironmentsService,
    ext: &Extensions,
    name: &str,
) -> RpcResult<CheckEnvironmentLoginsResult> {
    if !is_human_press(ext) {
        return Err(ErrorObjectOwned::owned(
            UNAUTHORIZED,
            "checking environment logins on demand requires a direct human press",
            None::<()>,
        ));
    }
    // B8: load ONLY the pinned approved snapshot — never run an unapproved draft's login.check.
    let env = svc.get_approved_snapshot(name).map_err(rpc_err)?;

    let active_sessions = svc.active_sessions_for(&env.name);
    let mut temp_dir_guard = None;
    let overlay_env = if let Some(&sid) = active_sessions.first()
        && let Ok(Some(ov)) = tools::spawn_wrap::fetch_session_overlay(sid).await
    {
        ov.resolve_env_for_names(std::slice::from_ref(&env.name))
            .unwrap_or_else(|_| tools::spawn_wrap::resolved_overlay_env(&ov))
    } else {
        let (map, tmp) = crate::login::build_lightweight_overlay_async(env.clone()).await;
        temp_dir_guard = tmp;
        map
    };

    let logins = svc.login_runner().check_env(&env, &overlay_env).await;
    drop(temp_dir_guard);

    let needs_login = logins.iter().any(|l| l.state == LoginStatus::Expired);
    let login_expires_at_ms = logins.iter().filter_map(|l| l.expires_at_ms).min();
    if !logins.is_empty() {
        svc.runtime()
            .publish(EnvironmentsEvent::LoginState {
                name: env.name,
                logins: logins.clone(),
                needs_login,
                login_expires_at_ms,
            })
            .await;
    }

    Ok(CheckEnvironmentLoginsResult { logins })
}

/// Registerable JSON-RPC module for this plugin.
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(EnvironmentsApiServer::into_rpc(server), rpc_descriptors())
        .expect("environments RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, EnvStatus, GuardMode};
    use crate::store::{ENVIRONMENTS_DIR, EnvStore};
    use runtime::Runtime;

    fn make_service(tmp: &std::path::Path) -> Arc<EnvironmentsService> {
        let rt = Runtime::new(Default::default(), tmp.to_path_buf());
        let store = EnvStore::open(tmp.join(ENVIRONMENTS_DIR)).unwrap();
        Arc::new(EnvironmentsService::new(store, rt, tmp.join("runtime")))
    }

    fn login_env(name: &str, cmd: &str, check: &str) -> Environment {
        Environment {
            name: name.to_owned(),
            title: format!("Login {name}"),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Draft,
            created_by: "human".to_owned(),
            primitives: vec![Primitive::Login {
                name: "sso".to_owned(),
                command: cmd.to_owned(),
                check: Some(check.to_owned()),
                device_code: true,
                interactive: false,
                grants: Vec::new(),
            }],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    #[test]
    fn human_press_accepts_direct_owner_and_rejects_internal_or_forwarded() {
        // Direct authenticated owner connection
        let (peer, _guard) = rpc_core::RpcPeer::open();
        let mut ext = Extensions::new();
        ext.insert(peer);
        assert!(is_human_press(&ext));

        // Internal peer rejected
        let mut internal_ext = Extensions::new();
        internal_ext.insert(rpc_core::RpcPeer::internal());
        assert!(!is_human_press(&internal_ext));

        // Forwarded peer rejected
        let (peer2, _guard2) = rpc_core::RpcPeer::open();
        let mut fwd_ext = Extensions::new();
        fwd_ext.insert(peer2);
        fwd_ext.insert(agent::rpc_forward::Forwarded(replica::PeerId(
            "peer-1".to_owned(),
        )));
        assert!(!is_human_press(&fwd_ext));
    }

    #[tokio::test]
    async fn b8_human_press_required_and_login_rpcs_use_approved_snapshot_only() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        svc.set_test_spawn_wrap(Some(crate::plugin::test_support::MockSpawnWrap::new()));
        let server = Server::new(svc.runtime().clone());

        // 1. Internal peer is rejected with UNAUTHORIZED on check_environment_logins,
        //    unarchive_environment, and add_env_allow_pattern.
        let mut internal_ext = Extensions::new();
        internal_ext.insert(rpc_core::RpcPeer::internal());

        let err1 = server
            .check_environment_logins(&internal_ext, "any".to_owned())
            .await
            .unwrap_err();
        assert_eq!(err1.code(), UNAUTHORIZED);

        let err2 = server
            .unarchive_environment(&internal_ext, "any".to_owned())
            .await
            .unwrap_err();
        assert_eq!(err2.code(), UNAUTHORIZED);

        let err3 = server
            .add_env_allow_pattern(
                &internal_ext,
                SessionId::new(),
                "any".to_owned(),
                "ls".to_owned(),
                60,
            )
            .await
            .unwrap_err();
        assert_eq!(err3.code(), UNAUTHORIZED);

        // 2. Direct owner press: draft-only env cannot run login.check or login.command!
        let (peer, _guard) = rpc_core::RpcPeer::open();
        let mut owner_ext = Extensions::new();
        owner_ext.insert(peer);

        let marker = tmp.path().join("draft-ran.txt");
        let draft_only = login_env(
            "draft-login",
            &format!("touch {}", marker.display()),
            &format!("touch {}", marker.display()),
        );
        svc.put(draft_only).await.unwrap();
        assert!(
            check_environment_logins_on(&svc, &owner_ext, "draft-login")
                .await
                .is_err()
        );
        assert!(
            run_environment_login_on(&svc, &owner_ext, "draft-login", "sso", None)
                .await
                .is_err()
        );
        assert!(
            !marker.exists(),
            "B8: draft login command/check must NEVER execute"
        );

        // 3. Approved env with a newer draft on disk runs ONLY the approved snapshot's commands.
        let approved_env = login_env("approved-login", "echo approved-cmd", "echo approved-check");
        svc.put(approved_env).await.unwrap();
        svc.approve("approved-login").await.unwrap();

        let draft_edit = login_env(
            "approved-login",
            &format!("touch {}", marker.display()),
            &format!("touch {}", marker.display()),
        );
        svc.put(draft_edit).await.unwrap();

        let checked = check_environment_logins_on(&svc, &owner_ext, "approved-login")
            .await
            .unwrap();
        assert_eq!(checked.logins.len(), 1);
        assert!(checked.logins[0].detail.contains("approved-check"));
        let ran = run_environment_login_on(&svc, &owner_ext, "approved-login", "sso", None)
            .await
            .unwrap();
        assert!(ran.output_tail.contains("approved-cmd"));
        assert!(
            !marker.exists(),
            "B8: newer draft login command/check must NEVER execute"
        );
    }

    #[tokio::test]
    async fn r5_extend_session_environment_requires_human_press_and_resets_auto_off_capped_at_8h() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        svc.set_test_spawn_wrap(Some(crate::plugin::test_support::MockSpawnWrap::new()));
        let server = Server::new(svc.runtime().clone());
        let session = SessionId::new();

        // 1. Internal and forwarded callers are rejected with UNAUTHORIZED.
        let mut internal_ext = Extensions::new();
        internal_ext.insert(rpc_core::RpcPeer::internal());
        let err = server
            .extend_session_environment(&internal_ext, session, "timed-env".to_owned(), Some(30))
            .await
            .unwrap_err();
        assert_eq!(err.code(), UNAUTHORIZED);

        let (fwd_peer, _fwd_guard) = rpc_core::RpcPeer::open();
        let mut fwd_ext = Extensions::new();
        fwd_ext.insert(fwd_peer);
        fwd_ext.insert(agent::rpc_forward::Forwarded(replica::PeerId(
            "peer-1".to_owned(),
        )));
        let err_fwd = extend_session_environment_on(&svc, &fwd_ext, session, "timed-env", Some(30))
            .await
            .unwrap_err();
        assert_eq!(err_fwd.code(), UNAUTHORIZED);

        // 2. Direct owner press with an approved env carrying `auto_off: 15m`.
        let (peer, _guard) = rpc_core::RpcPeer::open();
        let mut owner_ext = Extensions::new();
        owner_ext.insert(peer);

        let env = Environment {
            name: "timed-env".to_owned(),
            title: "Timed Env".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Orange,
            status: EnvStatus::Draft,
            created_by: "human".to_owned(),
            primitives: Vec::new(),
            policy: EnvPolicy {
                auto_off: Some("15m".to_owned()),
                ..EnvPolicy::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        svc.put(env).await.unwrap();
        svc.approve("timed-env").await.unwrap();

        // Inactive env fails cleanly.
        assert!(
            extend_session_environment_on(&svc, &owner_ext, session, "timed-env", None)
                .await
                .is_err()
        );

        // Activate on session.
        svc.reconcile_session(session, vec!["timed-env".to_owned()])
            .await
            .unwrap();

        // Zero minutes fails cleanly.
        assert!(
            extend_session_environment_on(&svc, &owner_ext, session, "timed-env", Some(0))
                .await
                .is_err()
        );

        // Extend using policy.auto_off (minutes = None) -> ~15 minutes from now.
        let before = chrono::Utc::now().timestamp_millis();
        let summaries = extend_session_environment_on(&svc, &owner_ext, session, "timed-env", None)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);
        let exp_policy = summaries[0].expires_at_ms.expect("expires_at_ms set");
        let delta_policy = exp_policy - before;
        assert!(
            (14 * 60_000..=16 * 60_000).contains(&delta_policy),
            "expected ~15m extension, got {delta_policy}ms"
        );

        // Extend with explicit minutes = 45 -> ~45 minutes from now.
        let before_45 = chrono::Utc::now().timestamp_millis();
        let summaries_45 =
            extend_session_environment_on(&svc, &owner_ext, session, "timed-env", Some(45))
                .await
                .unwrap();
        let exp_45 = summaries_45[0].expires_at_ms.expect("expires_at_ms set");
        let delta_45 = exp_45 - before_45;
        assert!(
            (44 * 60_000..=46 * 60_000).contains(&delta_45),
            "expected ~45m extension, got {delta_45}ms"
        );

        // Cap at 8 hours (480 minutes) even when a larger value is requested.
        let before_cap = chrono::Utc::now().timestamp_millis();
        let summaries_cap =
            extend_session_environment_on(&svc, &owner_ext, session, "timed-env", Some(1000))
                .await
                .unwrap();
        let exp_cap = summaries_cap[0].expires_at_ms.expect("expires_at_ms set");
        let delta_cap = exp_cap - before_cap;
        assert!(
            (479 * 60_000..=481 * 60_000).contains(&delta_cap),
            "expected 8h cap (~480m), got {delta_cap}ms"
        );
    }
}
