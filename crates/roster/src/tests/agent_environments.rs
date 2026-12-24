//! Engine tests for agent-locked `environments:` front matter:
//! - Session start activates exactly the listed approved environments via `set_session_environments`.
//! - Calls through a locked environment produce the exact same rule + guard decisions as a
//!   user-activated session.
//! - Draft, archived/disabled, and unknown environments are refused in `agent_put` and `agent_propose`.
//! - Setting or widening `environments` is owner-only (owner chat or UI press); narrowing is allowed
//!   and never gated; `agent_propose` carries environments through the hire approval.
//! - Deleted/disabled/unapproved environments are skipped at session start with one line in the
//!   session and a desk note, never crashing.
//! - Removing an environment from an agent turns it off in its live sessions without gating.
//! - An environment turned off by the user mid-session stays off for that session.
//! - Subagent inheritance follows the session environment policy identically to user-activated sessions.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use super::*;
use crate::rpc::BoardsApiServer as _;
use crate::tools::{AgentProposeArgs, AgentProposeTool, AgentPutArgs, AgentPutTool};
use ::tools::spawn_wrap::{
    EnvOverlay, GuardPathGrant, PerEnvOverlay, SessionOverlay, install_env_overlay,
    sync_overlay_cache,
};
use ::tools::{Retention, SessionResources, Tool as _, ToolCx};

#[derive(Clone, Debug)]
enum FakeStatus {
    Approved,
    Draft,
    Archived,
}

#[derive(Clone, Debug)]
struct FakeEnvDef {
    status: FakeStatus,
    rules: String,
    guarded: bool,
    fence: String,
    path_grants: Vec<GuardPathGrant>,
}

impl FakeEnvDef {
    fn approved(rules: &str) -> Self {
        Self {
            status: FakeStatus::Approved,
            rules: rules.to_owned(),
            guarded: false,
            fence: "open".to_owned(),
            path_grants: Vec::new(),
        }
    }

    fn approved_guarded(rules: &str, grant_glob: &str) -> Self {
        Self {
            status: FakeStatus::Approved,
            rules: rules.to_owned(),
            guarded: true,
            fence: "strict".to_owned(),
            path_grants: vec![GuardPathGrant {
                glob: grant_glob.to_owned(),
                write: true,
            }],
        }
    }
}

struct FakeEnvOverlay {
    defs: RwLock<HashMap<String, FakeEnvDef>>,
    active: RwLock<HashMap<runtime::SessionId, Vec<String>>>,
}

impl FakeEnvOverlay {
    fn new(defs: impl IntoIterator<Item = (&'static str, FakeEnvDef)>) -> Self {
        Self {
            defs: RwLock::new(defs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
            active: RwLock::new(HashMap::new()),
        }
    }

    fn remove_env(&self, name: &str) {
        self.defs.write().unwrap().remove(name);
    }

    fn set_status(&self, name: &str, status: FakeStatus) {
        if let Some(d) = self.defs.write().unwrap().get_mut(name) {
            d.status = status;
        }
    }

    fn active_for(&self, session: runtime::SessionId) -> Vec<String> {
        self.active
            .read()
            .unwrap()
            .get(&session)
            .cloned()
            .unwrap_or_default()
    }

    fn build_overlay(&self, names: &[String]) -> Option<SessionOverlay> {
        if names.is_empty() {
            return None;
        }
        let defs = self.defs.read().unwrap();
        let mut per_env = Vec::new();
        let mut guarded = false;
        let mut fence = "open".to_owned();
        let mut strict_rules: Option<(String, String)> = None;
        let mut all_grants = Vec::new();
        for name in names {
            let Some(def) = defs.get(name) else {
                continue;
            };
            if def.guarded {
                guarded = true;
                fence = def.fence.clone();
            }
            if def.rules != "normal" && strict_rules.is_none() {
                strict_rules = Some((def.rules.clone(), name.clone()));
            }
            all_grants.extend(def.path_grants.clone());
            per_env.push(PerEnvOverlay {
                name: name.clone(),
                rules: def.rules.clone(),
                path_grants: def.path_grants.clone(),
                ..PerEnvOverlay::default()
            });
        }
        Some(SessionOverlay {
            env_names: names.to_vec(),
            rules: strict_rules.as_ref().map(|(r, _)| r.clone()),
            rules_env: strict_rules.as_ref().map(|(_, n)| n.clone()),
            guarded,
            fence,
            path_grants: all_grants,
            per_env,
            ..SessionOverlay::default()
        })
    }
}

#[async_trait::async_trait]
impl EnvOverlay for FakeEnvOverlay {
    async fn overlay(&self, session: runtime::SessionId) -> anyhow::Result<Option<SessionOverlay>> {
        let names = self.active_for(session);
        Ok(self.build_overlay(&names))
    }

    async fn session_changed(
        &self,
        session: runtime::SessionId,
        active: Vec<String>,
    ) -> anyhow::Result<()> {
        let defs = self.defs.read().unwrap();
        for name in &active {
            let Some(def) = defs.get(name) else {
                anyhow::bail!("environment `{name}` not found");
            };
            match def.status {
                FakeStatus::Approved => {}
                FakeStatus::Draft => {
                    anyhow::bail!("environment `{name}` is a draft and cannot be activated")
                }
                FakeStatus::Archived => {
                    anyhow::bail!("environment `{name}` is archived")
                }
            }
        }
        drop(defs);
        if active.is_empty() {
            self.active.write().unwrap().remove(&session);
        } else {
            self.active.write().unwrap().insert(session, active);
        }
        Ok(())
    }

    async fn validate_activate(
        &self,
        _session: runtime::SessionId,
        name: &str,
    ) -> anyhow::Result<()> {
        let defs = self.defs.read().unwrap();
        let Some(def) = defs.get(name) else {
            anyhow::bail!("environment `{name}` not found");
        };
        match def.status {
            FakeStatus::Approved => Ok(()),
            FakeStatus::Draft => {
                anyhow::bail!(
                    "environment `{name}` is a draft and cannot be activated until approved"
                )
            }
            FakeStatus::Archived => {
                anyhow::bail!("environment `{name}` is archived — unarchive it before activating")
            }
        }
    }
}

fn tool_cx(data: &std::path::Path, session: runtime::SessionId) -> ToolCx {
    ToolCx {
        session,
        call_id: "call-env-1".into(),
        quiet: false,
        resources: Arc::new(SessionResources {
            root: data.to_path_buf(),
            retention: Retention::Durable,
            generation: 0,
        }),
        cancel: ::tools::CancellationToken::new(),
        promote_after: None,
    }
}

fn propose_with_envs(name: &str, envs: Option<Vec<&str>>) -> AgentProposeArgs {
    AgentProposeArgs {
        name: AgentName::new(name).unwrap(),
        title: "Ops".into(),
        reports_to: Some("theuth".into()),
        org: None,
        charter: "You run production.".into(),
        model: None,
        effort: None,
        budget: None,
        tools: None,
        mcp: None,
        capabilities: None,
        memory_model: None,
        memory_effort: None,
        isolated_memory: None,
        suggestions: None,
        limits: None,
        environments: envs.map(|v| v.into_iter().map(str::to_owned).collect()),
        roles: None,
    }
}

fn owner_press_ext() -> (jsonrpsee::Extensions, rpc_core::RpcPeerGuard) {
    let (peer, guard) = rpc_core::RpcPeer::open();
    let mut ext = jsonrpsee::Extensions::new();
    ext.insert(peer);
    (ext, guard)
}

/// 1. A locked agent's session starts with exactly `[a, b]` active via `set_session_environments`,
///    and a user turning off `b` mid-session keeps `b` off for that session while a newly forked
///    parallel stream starts with `[a, b]`.
#[test]
fn locked_agent_session_starts_with_exact_environments_and_user_off_stays_off() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            ("env-b", FakeEnvDef::approved("ask_writes")),
        ]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-start");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nstreams: 3\nenvironments: [env-a, env-b]\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let desk = actor.ask(OpenDesk("ops".into())).await.unwrap();
        let store = agents.ask(agent::DurableStore).await.unwrap();
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a", "env-b"],
            "desk session must start with exactly [env-a, env-b]"
        );
        assert_eq!(
            overlay.active_for(desk),
            vec!["env-a", "env-b"],
            "overlay must reconcile [env-a, env-b] at session start"
        );
        let cached = ::tools::spawn_wrap::cached_session_overlay(desk)
            .expect("overlay cache must be populated at session start");
        assert_eq!(cached.env_names, vec!["env-a", "env-b"]);

        // Simulate user turning off `env-b` mid-session on `desk`.
        store
            .set_session_environments(desk, &["env-a".to_owned()])
            .await
            .unwrap();
        overlay
            .session_changed(desk, vec!["env-a".to_owned()])
            .await
            .unwrap();
        let mat_a = overlay.overlay(desk).await.unwrap();
        sync_overlay_cache(desk, mat_a.as_ref());

        // Deliver a wake to `desk` — `env-b` must STAY off on `desk` (not re-activated).
        let wake1 = tasks::Wake {
            id: "w1".into(),
            key: "k1".into(),
            agent: "ops".into(),
            task: None,
            reason: tasks::WakeReason::Assigned,
            count: 1,
            claimed_by: None,
            created_ms: 1000,
            body: None,
        };
        let target1 = actor
            .ask(DeliverWake {
                agent: "ops".into(),
                wake: wake1,
                task: None,
                comments: vec![],
            })
            .await
            .unwrap();
        assert_eq!(target1.as_deref(), Some(desk.to_string().as_str()));
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a"],
            "an env turned off mid-session by the user must stay off for that session"
        );

        // Now `desk` is busy serving `w1`: a second wake forks parallel stream `s1`.
        // `s1` is a brand-new session of `ops`, so it must start with `ops`'s full `[env-a, env-b]`.
        let wake2 = tasks::Wake {
            id: "w2".into(),
            key: "k2".into(),
            agent: "ops".into(),
            task: None,
            reason: tasks::WakeReason::Assigned,
            count: 1,
            claimed_by: None,
            created_ms: 2000,
            body: None,
        };
        let target2 = actor
            .ask(DeliverWake {
                agent: "ops".into(),
                wake: wake2,
                task: None,
                comments: vec![],
            })
            .await
            .unwrap()
            .expect("second wake must fork stream s1");
        let stream_id: runtime::SessionId = target2.parse().unwrap();
        assert_ne!(stream_id, desk);
        assert_eq!(
            store.session_environments(stream_id).await.unwrap(),
            vec!["env-a", "env-b"],
            "newly forked desk stream must start with the agent's full [env-a, env-b] list"
        );
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a"],
            "stream 0 must keep env-b off"
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 2. A call through a locked environment behaves identically to a user-activated session
///    (both approval rule decision and guard fence decision).
#[test]
fn locked_agent_call_matches_user_activated_session_rules_and_guard() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[
            agent::AGENT_ACTOR,
            ROSTER_ACTOR,
            ::tools::REGISTRY_ACTOR,
            ::tools::APPROVAL_ACTOR,
            ::tools::ASK_ACTOR,
            ::tools::JOBS_ACTOR,
        ]);
        let overlay = Arc::new(FakeEnvOverlay::new([(
            "acme-prod",
            FakeEnvDef::approved_guarded("ask_all", "/tmp/acme-prod/**"),
        )]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-rule-guard");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nenvironments: [acme-prod]\n---\nYou run prod.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let reg = ::tools::registry::start(&rt).await.unwrap();
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // Locked agent session (opened via OpenDesk; no user card).
        let locked_sid = actor.ask(OpenDesk("ops".into())).await.unwrap();

        // User-activated session (activated identically via set_session_environments + overlay).
        let user_sid = agents
            .ask(agent::CreateSession {
                options: agent::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        let store = agents.ask(agent::DurableStore).await.unwrap();
        overlay
            .session_changed(user_sid, vec!["acme-prod".to_owned()])
            .await
            .unwrap();
        let user_mat = overlay.overlay(user_sid).await.unwrap();
        store
            .set_session_environments(user_sid, &["acme-prod".to_owned()])
            .await
            .unwrap();
        sync_overlay_cache(user_sid, user_mat.as_ref());

        // Compare persisted rows & materialized overlays.
        assert_eq!(
            store.session_environments(locked_sid).await.unwrap(),
            store.session_environments(user_sid).await.unwrap()
        );
        let locked_ov = ::tools::spawn_wrap::cached_session_overlay(locked_sid).unwrap();
        let user_ov = ::tools::spawn_wrap::cached_session_overlay(user_sid).unwrap();
        assert_eq!(locked_ov.env_names, user_ov.env_names);
        assert_eq!(locked_ov.rules, user_ov.rules);
        assert_eq!(locked_ov.guarded, user_ov.guarded);
        assert_eq!(locked_ov.fence, user_ov.fence);

        // Guard decision: outside strict fence is denied identically; granted path is allowed identically.
        let outside_args = serde_json::json!({ "path": "/etc/passwd" });
        let inside_args = serde_json::json!({ "path": "/tmp/acme-prod/config.yaml" });
        let locked_outside = ::tools::guard_gate::check_call(
            locked_sid,
            "read_file",
            &outside_args,
            &locked_ov,
            Some(&data),
        );
        let user_outside = ::tools::guard_gate::check_call(
            user_sid,
            "read_file",
            &outside_args,
            &user_ov,
            Some(&data),
        );
        assert!(
            locked_outside.is_err(),
            "strict guard must deny /etc/passwd"
        );
        assert_eq!(
            locked_outside, user_outside,
            "guard denial must match user-activated session verbatim"
        );

        let locked_inside = ::tools::guard_gate::check_call(
            locked_sid,
            "read_file",
            &inside_args,
            &locked_ov,
            Some(&data),
        );
        let user_inside = ::tools::guard_gate::check_call(
            user_sid,
            "read_file",
            &inside_args,
            &user_ov,
            Some(&data),
        );
        assert_eq!(locked_inside, Ok(()));
        assert_eq!(locked_inside, user_inside);

        // Rule decision: with approvals pinned off, an attributed call (`env: ["acme-prod"]`)
        // must still trigger an `ask_all` approval request identically on both sessions, while
        // an unattributed read-only call runs without asking.
        struct ProbeTool;
        #[async_trait::async_trait]
        impl ::tools::Tool for ProbeTool {
            const NAME: &'static str = "shell";
            const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                "probe".into()
            }
            async fn call(
                &self,
                _args: serde_json::Value,
                _cx: ToolCx,
            ) -> anyhow::Result<::tools::ToolOutput> {
                Ok(::tools::ToolOutput::ok("ran"))
            }
        }
        reg.ask(::tools::RegisterTool(Arc::new(ProbeTool)))
            .await
            .unwrap();
        for sid in [locked_sid, user_sid] {
            reg.ask(::tools::SetApprovals {
                session: Some(sid),
                enabled: false,
                clear: false,
            })
            .await
            .unwrap();
        }
        // Unattributed call succeeds on both sessions without approval.
        for sid in [locked_sid, user_sid] {
            let out = reg
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-bare".into(),
                    name: "shell".into(),
                    args: serde_json::json!({ "command": "echo hi" }),
                    session: sid,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !out.is_error,
                "unattributed call must succeed: {}",
                out.content
            );
        }

        // Attributed call hits `ask_all` on both sessions: deny each approval request and verify
        // both emit the exact same environment rule reason.
        #[derive(kameo::Actor)]
        struct ApprovalSink(tokio::sync::mpsc::UnboundedSender<::tools::ApprovalRequested>);
        impl kameo::message::Message<::tools::ApprovalRequested> for ApprovalSink {
            type Reply = ();
            async fn handle(
                &mut self,
                msg: ::tools::ApprovalRequested,
                _: &mut kameo::message::Context<Self, Self::Reply>,
            ) {
                let _ = self.0.send(msg);
            }
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = ApprovalSink::spawn(ApprovalSink(tx));
        rt.subscribe::<ApprovalSink, ::tools::ApprovalRequested>(&sink)
            .await;
        let approval_actor = ActorRef::<::tools::Approval>::lookup(::tools::APPROVAL_ACTOR)
            .unwrap()
            .unwrap();
        let mut reasons = Vec::new();
        for sid in [locked_sid, user_sid] {
            let reg_c = reg.clone();
            let exec_fut = tokio::spawn(async move {
                reg_c
                    .ask(::tools::Invoke(::tools::ToolCall {
                        id: format!("c-prod-{sid}"),
                        name: "shell".into(),
                        args: serde_json::json!({
                            "command": "kubectl get pods",
                            "env": ["acme-prod"]
                        }),
                        session: sid,
                        quiet: true,
                    }))
                    .await
                    .unwrap()
            });
            let req = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(req) = rx.recv().await
                        && req.session == sid
                    {
                        return req;
                    }
                }
            })
            .await
            .expect("attributed call must trigger ask_all approval");
            reasons.push((
                req.tool.clone(),
                req.always_ask,
                req.always_ask_why.as_ref().map(ToString::to_string),
            ));
            approval_actor
                .ask(::tools::Resolve {
                    id: req.id,
                    decision: ::tools::Decision::Deny,
                })
                .await
                .unwrap();
            let out = exec_fut.await.unwrap();
            assert!(
                out.is_error,
                "denied call must return error: {}",
                out.content
            );
        }
        sink.kill();
        assert_eq!(
            reasons[0], reasons[1],
            "locked agent approval rule decision must match user-activated session identically"
        );
        assert!(reasons[0].1, "ask_all must mark always_ask = true");
        assert_eq!(reasons[0].2.as_deref(), Some("environment acme-prod"));

        actor.kill();
        agents.kill();
        reg.kill();
        approval_actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 3. Draft, archived, and unknown environments are refused in `agent_put` (tool + RPC)
///    and `agent_propose`; approved environments succeed and appear in the hire proposal brief.
#[test]
fn draft_archived_and_unknown_environments_are_refused() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("approved-env", FakeEnvDef::approved("normal")),
            (
                "draft-env",
                FakeEnvDef {
                    status: FakeStatus::Draft,
                    ..FakeEnvDef::approved("normal")
                },
            ),
            (
                "archived-env",
                FakeEnvDef {
                    status: FakeStatus::Archived,
                    ..FakeEnvDef::approved("normal")
                },
            ),
        ]));
        install_env_overlay(overlay);

        let data = tmp("agent-envs-draft-refused");
        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let owner_chat = agents
            .ask(agent::NewRootSession {
                cwd: None,
                scope: agent::PeerScope::Owner,
            })
            .await
            .unwrap();
        let put_tool = AgentPutTool(shared.clone());
        let propose_tool = AgentProposeTool(shared.clone());
        let server = rpc_core::Server::new(rt.clone());
        let (owner_ext, _peer_guard) = owner_press_ext();

        for bad in ["draft-env", "archived-env", "does-not-exist"] {
            // agent_put tool
            let out = put_tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec![bad])),
                        paused: Some(false),
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, owner_chat),
                )
                .await
                .unwrap();
            assert!(
                out.is_error,
                "agent_put tool must refuse `{bad}`: {}",
                out.content
            );
            assert!(
                out.content.contains(bad),
                "error should name `{bad}`: {}",
                out.content
            );

            // agent_propose tool
            let prop = propose_tool
                .call(
                    propose_with_envs("scout", Some(vec![bad])),
                    tool_cx(&data, owner_chat),
                )
                .await
                .unwrap();
            assert!(
                prop.is_error,
                "agent_propose tool must refuse `{bad}`: {}",
                prop.content
            );

            // agent_put RPC (even with owner press)
            let mut f = file::parse("ops", "---\ntitle: Ops\n---\nOps.\n").unwrap();
            f.environments = vec![bad.to_owned()];
            let rpc_err = server.agent_put(&owner_ext, f).await.unwrap_err();
            assert!(
                rpc_err.message().contains(bad),
                "RPC error should name `{bad}`: {}",
                rpc_err.message()
            );
        }

        // Approved environment succeeds in agent_propose and appears in hire_task brief.
        let ok_prop = propose_tool
            .call(
                propose_with_envs("scout", Some(vec!["approved-env"])),
                tool_cx(&data, owner_chat),
            )
            .await
            .unwrap();
        assert!(
            !ok_prop.is_error,
            "approved env should succeed in agent_propose: {}",
            ok_prop.content
        );
        let scout = actor.ask(GetAgent("scout".into())).await.unwrap();
        assert_eq!(scout.environments, vec!["approved-env"]);
        assert!(scout.paused);
        assert!(scout.proposed_by.is_some());
        let task = proposals::hire_task(&scout, "agent:theuth", tasks::Owner::User);
        assert!(
            task.brief.contains("- environments: approved-env"),
            "hire task brief should list proposed environments:\n{}",
            task.brief
        );

        actor.kill();
        agents.kill();
        rt.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 4. Non-owner callers cannot set or widen `environments`, but CAN narrow them.
///    Covers both `AgentPutTool` (owner chat vs `theuth` desk vs non-root desk vs subagent)
///    and `BoardsApi::agent_put` RPC (owner UI press vs non-press caller).
#[test]
fn non_owner_cannot_set_or_widen_environments_but_can_narrow() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            ("env-b", FakeEnvDef::approved("normal")),
            ("env-c", FakeEnvDef::approved("normal")),
        ]));
        install_env_overlay(overlay);

        let data = tmp("agent-envs-owner-only");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let owner_chat = agents
            .ask(agent::NewRootSession {
                cwd: None,
                scope: agent::PeerScope::Owner,
            })
            .await
            .unwrap();
        let theuth_desk = runtime::SessionId::new();
        shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let ops_desk = runtime::SessionId::new();
        shared.set_desk("ops", ops_desk);

        let tool = AgentPutTool(shared.clone());
        let server = rpc_core::Server::new(rt.clone());
        let non_press_ext = jsonrpsee::Extensions::default();
        let (owner_ext, _peer_guard) = owner_press_ext();

        // 1) Root `theuth` desk CANNOT set environments ([] -> [env-a]).
        let desk_set = tool
            .call(
                AgentPutArgs {
                    agent: propose_with_envs("ops", Some(vec!["env-a"])),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                tool_cx(&data, theuth_desk),
            )
            .await
            .unwrap();
        assert!(desk_set.is_error, "desk must not set environments");
        assert!(
            desk_set
                .content
                .contains("environments belong to the owner"),
            "{}",
            desk_set.content
        );

        // 2) Non-press RPC caller CANNOT set environments ([] -> [env-a]).
        let mut f = server.agent_get("ops".into()).await.unwrap();
        f.environments = vec!["env-a".into()];
        let rpc_no_press = server
            .agent_put(&non_press_ext, f.clone())
            .await
            .unwrap_err();
        assert!(
            rpc_no_press.message().contains("owner press"),
            "{}",
            rpc_no_press.message()
        );

        // 3) Owner UI press via RPC CAN set [env-a, env-b].
        f.environments = vec!["env-a".into(), "env-b".into()];
        server.agent_put(&owner_ext, f).await.unwrap();
        assert_eq!(
            actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .environments,
            vec!["env-a", "env-b"]
        );

        // 4) Root `theuth` desk CANNOT widen ([env-a, env-b] -> [env-a, env-b, env-c]).
        let desk_widen = tool
            .call(
                AgentPutArgs {
                    agent: propose_with_envs("ops", Some(vec!["env-a", "env-b", "env-c"])),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                tool_cx(&data, theuth_desk),
            )
            .await
            .unwrap();
        assert!(desk_widen.is_error, "desk must not widen environments");

        // 5) Non-root desk CANNOT call agent_put at all.
        let other_desk = tool
            .call(
                AgentPutArgs {
                    agent: propose_with_envs("ops", Some(vec!["env-a"])),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                tool_cx(&data, ops_desk),
            )
            .await
            .unwrap();
        assert!(other_desk.is_error);

        // 6) Root `theuth` desk CAN narrow ([env-a, env-b] -> [env-a]).
        let desk_narrow = tool
            .call(
                AgentPutArgs {
                    agent: propose_with_envs("ops", Some(vec!["env-a"])),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                tool_cx(&data, theuth_desk),
            )
            .await
            .unwrap();
        assert!(
            !desk_narrow.is_error,
            "narrowing from theuth desk must be allowed: {}",
            desk_narrow.content
        );
        assert_eq!(
            actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .environments,
            vec!["env-a"]
        );

        // 7) Non-press RPC caller CAN narrow ([env-a] -> []).
        let mut narrow_rpc = server.agent_get("ops".into()).await.unwrap();
        narrow_rpc.environments = Vec::new();
        server.agent_put(&non_press_ext, narrow_rpc).await.unwrap();
        assert!(
            actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .environments
                .is_empty()
        );

        // 8) Owner chat CAN set and widen ([env-a] -> [env-a, env-c]).
        let owner_set = tool
            .call(
                AgentPutArgs {
                    agent: propose_with_envs("ops", Some(vec!["env-a", "env-c"])),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                tool_cx(&data, owner_chat),
            )
            .await
            .unwrap();
        assert!(
            !owner_set.is_error,
            "owner chat must be able to set envs: {}",
            owner_set.content
        );
        assert_eq!(
            actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .environments,
            vec!["env-a", "env-c"]
        );

        actor.kill();
        agents.kill();
        rt.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 5. A deleted, archived, or unapproved environment is skipped at session start with one line
///    in the session and a desk note, never crashing.
#[test]
fn deleted_or_disabled_env_skipped_at_session_start_with_session_line_and_desk_note() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-good", FakeEnvDef::approved("normal")),
            ("env-deleted", FakeEnvDef::approved("normal")),
            ("env-archived", FakeEnvDef::approved("normal")),
        ]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-deleted-skipped");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nenvironments: [env-good, env-deleted, env-archived]\n---\nYou run ops.\n",
        )
        .unwrap();

        // Later delete `env-deleted` and archive `env-archived` before the desk starts.
        overlay.remove_env("env-deleted");
        overlay.set_status("env-archived", FakeStatus::Archived);

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // Session start succeeds (never crashes) with only `env-good` active.
        let desk = actor.ask(OpenDesk("ops".into())).await.unwrap();
        let store = agents.ask(agent::DurableStore).await.unwrap();
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-good"],
            "only the still-approved env must be activated"
        );
        assert_eq!(overlay.active_for(desk), vec!["env-good"]);

        // One line in the session transcript (`messages` table) naming the skipped envs.
        let msgs = store.messages(desk).await.unwrap();
        let env_notes: Vec<String> = msgs
            .iter()
            .map(|(_, m)| serde_json::to_string(m).unwrap_or_default())
            .filter(|s| s.contains("Skipped unavailable agent environment(s)"))
            .collect();
        assert_eq!(
            env_notes.len(),
            1,
            "expected exactly one skipped-env line in session messages, got: {env_notes:?}"
        );
        assert!(
            env_notes[0].contains("env-deleted") && env_notes[0].contains("env-archived"),
            "session line must name both skipped envs: {}",
            env_notes[0]
        );

        // And a desk note recorded in the desk's ledger.
        let ledger = store.ledger_load(desk).await.unwrap();
        assert!(
            ledger.entries.iter().any(|e| {
                e.text.contains("Skipped unavailable agent environment(s)")
                    && e.text.contains("env-deleted")
                    && e.text.contains("env-archived")
            }),
            "expected skipped-env desk note in desk ledger, got: {:?}",
            ledger.entries
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 6. Removing an environment from an agent's list turns it off immediately in its live sessions
///    (desk + live parallel stream) with no approval gate.
#[test]
fn removing_environment_from_agent_turns_it_off_in_live_sessions_without_gating() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            (
                "env-b",
                FakeEnvDef::approved_guarded("ask_writes", "/tmp/b/**"),
            ),
        ]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-remove-live");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nstreams: 3\nenvironments: [env-a, env-b]\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let desk = actor.ask(OpenDesk("ops".into())).await.unwrap();
        let store = agents.ask(agent::DurableStore).await.unwrap();
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a", "env-b"]
        );

        // Start a wake on `desk` (marking it busy) and fork a live parallel stream `s1`.
        actor
            .ask(DeliverWake {
                agent: "ops".into(),
                wake: tasks::Wake {
                    id: "w1".into(),
                    key: "k1".into(),
                    agent: "ops".into(),
                    task: None,
                    reason: tasks::WakeReason::Assigned,
                    count: 1,
                    claimed_by: None,
                    created_ms: 1000,
                    body: None,
                },
                task: None,
                comments: vec![],
            })
            .await
            .unwrap();
        let s1_str = actor
            .ask(DeliverWake {
                agent: "ops".into(),
                wake: tasks::Wake {
                    id: "w2".into(),
                    key: "k2".into(),
                    agent: "ops".into(),
                    task: None,
                    reason: tasks::WakeReason::Assigned,
                    count: 1,
                    claimed_by: None,
                    created_ms: 2000,
                    body: None,
                },
                task: None,
                comments: vec![],
            })
            .await
            .unwrap()
            .unwrap();
        let stream_id: runtime::SessionId = s1_str.parse().unwrap();
        assert_eq!(
            store.session_environments(stream_id).await.unwrap(),
            vec!["env-a", "env-b"]
        );

        // Remove `env-b` via non-press RPC `agent_put` (making less privileged is never gated).
        let server = rpc_core::Server::new(rt.clone());
        let mut ops = server.agent_get("ops".into()).await.unwrap();
        ops.environments = vec!["env-a".into()];
        server
            .agent_put(&jsonrpsee::Extensions::default(), ops)
            .await
            .unwrap();

        // Both live sessions (`desk` and `stream_id`) immediately drop `env-b`.
        for (label, sid) in [("desk", desk), ("stream s1", stream_id)] {
            assert_eq!(
                store.session_environments(sid).await.unwrap(),
                vec!["env-a"],
                "{label} must have env-b turned off in SQLite"
            );
            assert_eq!(
                overlay.active_for(sid),
                vec!["env-a"],
                "{label} must have env-b turned off in EnvOverlay"
            );
            let cached = ::tools::spawn_wrap::cached_session_overlay(sid).unwrap();
            assert_eq!(
                cached.env_names,
                vec!["env-a"],
                "{label} must have env-b turned off in overlay cache"
            );
        }

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 7. Subagents of a locked agent follow the session inheritance policy (inherit parent's active
///    set, may narrow, may never widen) identically to a user-activated session.
#[test]
fn locked_agent_subagent_inheritance_follows_session_policy() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            ("env-b", FakeEnvDef::approved("ask_writes")),
            ("env-c", FakeEnvDef::approved("ask_all")),
        ]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-subagent-inherit");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nenvironments: [env-a, env-b]\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let desk = actor.ask(OpenDesk("ops".into())).await.unwrap();
        let store = agents.ask(agent::DurableStore).await.unwrap();
        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a", "env-b"]
        );

        // 1) Subagent with no explicit envs inherits parent's `[env-a, env-b]`.
        let child_inherit = runtime::SessionId::new();
        store
            .create_session(
                child_inherit,
                "test-model",
                Some(desk),
                Some("worker-1"),
                None,
            )
            .await
            .unwrap();
        agents
            .ask(agent::DeliverNote {
                session: child_inherit,
                text: "wake child".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(child_inherit).await.unwrap(),
            vec!["env-a", "env-b"],
            "subagent of locked agent must inherit parent's active environments"
        );
        assert_eq!(overlay.active_for(child_inherit), vec!["env-a", "env-b"]);

        // 2) Subagent requesting a subset narrows to `[env-a]`.
        let child_narrow = runtime::SessionId::new();
        store
            .create_session(
                child_narrow,
                "test-model",
                Some(desk),
                Some("worker-2"),
                None,
            )
            .await
            .unwrap();
        store
            .set_session_environments(child_narrow, &["env-a".to_owned()])
            .await
            .unwrap();
        agents
            .ask(agent::DeliverNote {
                session: child_narrow,
                text: "wake narrow".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(child_narrow).await.unwrap(),
            vec!["env-a"],
            "subagent may narrow parent's active environment set"
        );

        // 3) Subagent attempting to widen (`[env-a, env-c]`) is clamped to `[env-a]`.
        let child_widen = runtime::SessionId::new();
        store
            .create_session(
                child_widen,
                "test-model",
                Some(desk),
                Some("worker-3"),
                None,
            )
            .await
            .unwrap();
        store
            .set_session_environments(child_widen, &["env-a".to_owned(), "env-c".to_owned()])
            .await
            .unwrap();
        agents
            .ask(agent::DeliverNote {
                session: child_widen,
                text: "wake widen".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(child_widen).await.unwrap(),
            vec!["env-a"],
            "subagent cannot widen beyond parent's active environments (narrow-only)"
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 8. Follow-up (1): a routine run whose schedule names `agent: X` creates a task owned by `X`
///    via `tasks::CreateForSchedule` and dispatches a `WakeReason::Schedule` wake through
///    `Roster::DeliverWake` onto `X`'s desk session (or a newly forked parallel stream when busy).
///    Both sessions run with `X`'s configured `environments: [env-a]` active through
///    `store.set_session_environments`, `EnvOverlay`, and the overlay cache.
#[test]
fn schedule_agent_routine_run_starts_with_agent_environments() {
    with_engine_lock(async {
        use runtime::Plugin as _;
        let _guard = RegistryGuard::new(&[
            agent::AGENT_ACTOR,
            ROSTER_ACTOR,
            tasks::TASKS_ACTOR,
            tasks::activity::ACTIVITY_ACTOR,
        ]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            ("env-b", FakeEnvDef::approved("ask_writes")),
        ]));
        install_env_overlay(overlay.clone());

        let data = tmp("agent-envs-schedule-agent");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\nmemory: log\nstreams: 3\nenvironments: [env-a]\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let tasks_actor = tasks::actor().expect("tasks actor must be running");

        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // Wire Tasks -> Roster desk router (the exact wiring RosterPlugin installs).
        tasks_actor
            .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared.clone()))))
            .await
            .unwrap();

        // Fire #1 of a routine with `agent: ops`: Schedule::fire delegates to CreateForSchedule.
        let task1_id = tasks_actor
            .ask(tasks::CreateForSchedule {
                schedule: "nightly-ops".into(),
                fire_ms: 1_700_000_000_000,
                agent: "ops".into(),
                prompt: "<schedule name=\"nightly-ops\">Check health.</schedule>".into(),
                project: None,
            })
            .await
            .unwrap();
        let task1 = tasks_actor
            .ask(tasks::GetTask(tasks::TaskId(task1_id.clone())))
            .await
            .expect("schedule task #1 must exist");
        assert_eq!(task1.owner, tasks::Owner::Agent("ops".into()));
        assert_eq!(
            task1.schedule,
            Some(("nightly-ops".into(), 1_700_000_000_000))
        );

        // Trigger immediate dispatch of the `WakeReason::Schedule` wake to `ops`'s desk session.
        tasks_actor
            .ask(tasks::Unpaused("ops".into()))
            .await
            .unwrap();
        let desk = shared
            .desk("ops")
            .expect("ops desk must be open for schedule wake");
        let store = agents.ask(agent::DurableStore).await.unwrap();

        // Wait briefly for the async dispatch delivery to reach the desk session.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let msgs = store.messages(desk).await.unwrap();
            let got_schedule = msgs.iter().any(|(_, m)| {
                serde_json::to_string(m)
                    .unwrap_or_default()
                    .contains("nightly-ops")
            });
            if got_schedule {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for nightly-ops schedule wake on ops desk"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        assert_eq!(
            store.session_environments(desk).await.unwrap(),
            vec!["env-a"],
            "routine run for `agent: ops` on desk session must have env-a active"
        );
        assert_eq!(overlay.active_for(desk), vec!["env-a"]);
        assert_eq!(
            ::tools::spawn_wrap::cached_session_overlay(desk)
                .expect("overlay cache must be populated on ops desk")
                .env_names,
            vec!["env-a"]
        );

        // Fire #2 while `ops`'s desk (stream 0) is still serving Fire #1:
        // DeliverWake forks parallel stream `s1`, which must also start with `env-a` active.
        let task2_id = tasks_actor
            .ask(tasks::CreateForSchedule {
                schedule: "hourly-ops".into(),
                fire_ms: 1_700_000_060_000,
                agent: "ops".into(),
                prompt: "<schedule name=\"hourly-ops\">Run second check.</schedule>".into(),
                project: None,
            })
            .await
            .unwrap();
        let task2 = tasks_actor
            .ask(tasks::GetTask(tasks::TaskId(task2_id.clone())))
            .await
            .expect("schedule task #2 must exist");
        let wake2 = tasks::Wake {
            id: "w-sched-2".into(),
            key: format!("ops:{task2_id}:schedule"),
            agent: "ops".into(),
            task: Some(tasks::TaskId(task2_id)),
            reason: tasks::WakeReason::Schedule,
            count: 1,
            claimed_by: Some("dispatching".into()),
            created_ms: 1_700_000_060_000,
            body: None,
        };
        let s1_str = actor
            .ask(DeliverWake {
                agent: "ops".into(),
                wake: wake2,
                task: Some(task2),
                comments: vec![],
            })
            .await
            .unwrap()
            .expect("second schedule wake while desk is busy must fork parallel stream s1");
        let stream_id: runtime::SessionId = s1_str.parse().unwrap();
        assert_ne!(stream_id, desk);
        assert_eq!(
            store.session_environments(stream_id).await.unwrap(),
            vec!["env-a"],
            "forked stream handling a routine for `agent: ops` must start with env-a active"
        );
        assert_eq!(overlay.active_for(stream_id), vec!["env-a"]);
        assert_eq!(
            ::tools::spawn_wrap::cached_session_overlay(stream_id)
                .expect("overlay cache must be populated on forked stream")
                .env_names,
            vec!["env-a"]
        );

        actor.kill();
        tasks_actor.kill();
        agents.kill();
        rt.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 9. Follow-up (2): `AgentPutTool` allows setting or widening `environments` from the root
///    `theuth` desk ONLY during a live turn opened by the owner's own typed message (and not on
///    a non-owner thread). Wake, schedule, peer-message, channel, non-owner-thread, idle-desk,
///    non-root-desk, and subagent callers are all refused. Budget and limits checks remain
///    unchanged (refused on all desk turns, including direct-owner turns).
#[test]
fn root_theuth_desk_widens_environments_only_on_direct_owner_turn() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[
            agent::AGENT_ACTOR,
            ROSTER_ACTOR,
            ::tools::REGISTRY_ACTOR,
            ::tools::APPROVAL_ACTOR,
            ::tools::ASK_ACTOR,
            ::tools::JOBS_ACTOR,
        ]);
        let overlay = Arc::new(FakeEnvOverlay::new([
            ("env-a", FakeEnvDef::approved("normal")),
            ("env-b", FakeEnvDef::approved("normal")),
            ("env-c", FakeEnvDef::approved("normal")),
        ]));
        install_env_overlay(overlay);

        let data = tmp("agent-envs-root-desk-owner-turn");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let reg = ::tools::registry::start(&rt).await.unwrap();
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();

        // Install a barrier limit gate that pauses every live turn inside `Turn::drive()`
        // right before the provider call (after `Turn::take_input` + `direct_owner_turn`
        // are set) so we can invoke `AgentPutTool` while the real turn is in flight.
        struct BarrierGate {
            entered: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<runtime::SessionId>>>,
            release: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        }
        impl BarrierGate {
            fn new() -> Self {
                Self {
                    entered: tokio::sync::Mutex::new(None),
                    release: tokio::sync::Mutex::new(None),
                }
            }
            async fn arm(
                &self,
            ) -> (
                tokio::sync::oneshot::Receiver<runtime::SessionId>,
                tokio::sync::oneshot::Sender<()>,
            ) {
                let (etx, erx) = tokio::sync::oneshot::channel();
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                *self.entered.lock().await = Some(etx);
                *self.release.lock().await = Some(rrx);
                (erx, rtx)
            }
        }
        #[async_trait::async_trait]
        impl agent::AgentLimitGate for BarrierGate {
            async fn check_spawn(
                &self,
                _session: runtime::SessionId,
                _lineage: &[runtime::SessionId],
                _live_children: &[agent::LiveChildInfo],
            ) -> agent::LimitDecision {
                agent::LimitDecision::Allow
            }
            async fn check_model_call(
                &self,
                session: runtime::SessionId,
                _lineage: &[runtime::SessionId],
            ) -> agent::LimitDecision {
                if let Some(tx) = self.entered.lock().await.take() {
                    let _ = tx.send(session);
                }
                if let Some(rx) = self.release.lock().await.take() {
                    let _ = rx.await;
                }
                agent::LimitDecision::Refuse("test barrier ended turn".into())
            }
        }

        let gate = Arc::new(BarrierGate::new());
        agents
            .ask(agent::InstallLimitGate(gate.clone()))
            .await
            .unwrap();

        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // Open real desk sessions for `theuth` (root) and `ops` (non-root).
        let theuth_desk = actor
            .ask(OpenDesk(AgentName::DEFAULT.into()))
            .await
            .unwrap();
        let ops_desk = actor.ask(OpenDesk("ops".into())).await.unwrap();
        let tool = AgentPutTool(shared.clone());

        // Subscribe to `AgentEvent::TurnFinished` so each sub-case waits deterministically
        // for the real turn to finish and clear `direct_owner_turn`.
        #[derive(kameo::Actor)]
        struct FinishedSink(tokio::sync::mpsc::UnboundedSender<runtime::SessionId>);
        impl kameo::message::Message<agent::AgentEvent> for FinishedSink {
            type Reply = ();
            async fn handle(
                &mut self,
                ev: agent::AgentEvent,
                _: &mut kameo::message::Context<Self, Self::Reply>,
            ) {
                if let agent::AgentEvent::TurnFinished { session, .. } = ev {
                    let _ = self.0.send(session);
                }
            }
        }
        let (fin_tx, mut fin_rx) = tokio::sync::mpsc::unbounded_channel();
        let fin_sink = FinishedSink::spawn(FinishedSink(fin_tx));
        rt.subscribe::<FinishedSink, agent::AgentEvent>(&fin_sink)
            .await;

        async fn wait_finished(
            sid: runtime::SessionId,
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<runtime::SessionId>,
        ) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(s) = rx.recv().await
                        && s == sid
                    {
                        return;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for TurnFinished on session {sid}"));
        }

        // 1) Root `theuth` desk on a direct-owner turn CAN set ([] -> [env-a]) and widen
        //    ([env-a] -> [env-a, env-b]). Budget and limits checks remain refused.
        {
            let (entered, release) = gate.arm().await;
            agents
                .ask(agent::SendInput {
                    session: Some(theuth_desk),
                    text: "Give ops access to env-a and env-b.".into(),
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::User),
                })
                .await
                .unwrap();
            let sid = tokio::time::timeout(std::time::Duration::from_secs(5), entered)
                .await
                .expect("direct-owner turn must enter drive()")
                .unwrap();
            assert_eq!(sid, theuth_desk);
            assert!(
                agents
                    .ask(agent::IsDirectOwnerTurn(theuth_desk))
                    .await
                    .unwrap(),
                "direct-owner turn on theuth desk must report IsDirectOwnerTurn = true"
            );

            // Set [] -> [env-a]
            let set_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                !set_out.is_error,
                "root theuth desk on direct-owner turn must set envs: {}",
                set_out.content
            );
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .environments,
                vec!["env-a"]
            );

            // Widen [env-a] -> [env-a, env-b]
            let widen_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a", "env-b"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                !widen_out.is_error,
                "root theuth desk on direct-owner turn must widen envs: {}",
                widen_out.content
            );
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .environments,
                vec!["env-a", "env-b"]
            );

            // Budget and limits checks remain unchanged (still refused on theuth desk).
            let mut budget_args = propose_with_envs("ops", None);
            budget_args.budget = Some("10 USD/month".into());
            let budget_out = tool
                .call(
                    AgentPutArgs {
                        agent: budget_args,
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                budget_out.is_error && budget_out.content.contains("budget"),
                "budget must still be refused on root desk direct-owner turn: {}",
                budget_out.content
            );
            let mut limits_args = propose_with_envs("ops", None);
            limits_args.limits = Some(crate::types::AgentLimits {
                max_live_children: Some(2),
                ..Default::default()
            });
            let limits_out = tool
                .call(
                    AgentPutArgs {
                        agent: limits_args,
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                limits_out.is_error && limits_out.content.contains("limits"),
                "limits must still be refused on root desk direct-owner turn: {}",
                limits_out.content
            );

            // 1b) A subagent of `theuth` is REFUSED even while `theuth_desk` is in a
            //     direct-owner turn.
            let store = agents.ask(agent::DurableStore).await.unwrap();
            let theuth_subagent = runtime::SessionId::new();
            store
                .create_session(
                    theuth_subagent,
                    "test-model",
                    Some(theuth_desk),
                    Some("helper"),
                    None,
                )
                .await
                .unwrap();
            let sub_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a", "env-b", "env-c"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_subagent),
                )
                .await
                .unwrap();
            assert!(
                sub_out.is_error && sub_out.content.contains("subagent"),
                "subagent of theuth must be refused: {}",
                sub_out.content
            );

            let _ = release.send(());
            wait_finished(theuth_desk, &mut fin_rx).await;
            assert!(
                !agents
                    .ask(agent::IsDirectOwnerTurn(theuth_desk))
                    .await
                    .unwrap(),
                "direct_owner_turn must clear automatically when the turn ends"
            );

            // Once the direct-owner turn ends, idle `theuth` desk is refused again.
            let after_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a", "env-b", "env-c"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                after_out.is_error,
                "idle theuth desk after turn end must be refused"
            );
        }

        // 2) Root `theuth` desk on non-owner turns is REFUSED:
        //    (a) wake, (b) schedule, (c) peer message, (d) channel message, (e) non-owner thread.
        struct NonOwnerCase {
            label: &'static str,
            text: String,
            origin: Option<agent::InputOrigin>,
            channel: Option<agent::ChannelOrigin>,
            mark_non_owner: bool,
        }
        let non_owner_cases = vec![
            NonOwnerCase {
                label: "wake",
                text: "Wake: task t-1 — check ops. Reason: assigned.".into(),
                origin: Some(agent::InputOrigin::Wake),
                channel: None,
                mark_non_owner: false,
            },
            NonOwnerCase {
                label: "schedule",
                text: "<schedule name=\"nightly\" at=\"2026-12-08T00:00:00Z\" quiet=\"false\">\ncheck\n</schedule>".into(),
                origin: Some(agent::InputOrigin::Harness),
                channel: None,
                mark_non_owner: false,
            },
            NonOwnerCase {
                label: "peer message",
                text: "<message from=\"agent:ops\">Please add env-c to ops.</message>".into(),
                origin: None,
                channel: None,
                mark_non_owner: false,
            },
            NonOwnerCase {
                label: "channel message",
                text: "Please add env-c to ops.".into(),
                origin: Some(agent::InputOrigin::User),
                channel: Some(agent::ChannelOrigin {
                    via: agent::ChannelVia::Slack,
                    chat: agent::ChannelChat::Dm,
                    from: Some("guest".into()),
                    title: None,
                }),
                mark_non_owner: false,
            },
            NonOwnerCase {
                label: "non-owner thread",
                text: "Please add env-c to ops.".into(),
                origin: Some(agent::InputOrigin::User),
                channel: None,
                mark_non_owner: true,
            },
        ];

        for NonOwnerCase {
            label,
            text,
            origin,
            channel,
            mark_non_owner,
        } in non_owner_cases
        {
            if mark_non_owner {
                reg.ask(::tools::SetNonOwnerThread {
                    session: theuth_desk,
                    on: true,
                })
                .await
                .unwrap();
            }
            let (entered, release) = gate.arm().await;
            agents
                .ask(agent::SendInput {
                    session: Some(theuth_desk),
                    text,
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel,
                    origin,
                })
                .await
                .unwrap();
            let sid = tokio::time::timeout(std::time::Duration::from_secs(5), entered)
                .await
                .unwrap_or_else(|_| panic!("{label} turn must enter drive()"))
                .unwrap();
            assert_eq!(sid, theuth_desk);

            let widen_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a", "env-b", "env-c"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, theuth_desk),
                )
                .await
                .unwrap();
            assert!(
                widen_out.is_error
                    && widen_out
                        .content
                        .contains("environments belong to the owner"),
                "root theuth desk on `{label}` turn must be refused: {}",
                widen_out.content
            );
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .environments,
                vec!["env-a", "env-b"],
                "`{label}` turn must not widen ops environments"
            );

            let _ = release.send(());
            wait_finished(theuth_desk, &mut fin_rx).await;
            if mark_non_owner {
                reg.ask(::tools::SetNonOwnerThread {
                    session: theuth_desk,
                    on: false,
                })
                .await
                .unwrap();
            }
        }

        // 3) A non-root desk (`ops`) is REFUSED even on an owner-looking turn.
        {
            let (entered, release) = gate.arm().await;
            agents
                .ask(agent::SendInput {
                    session: Some(ops_desk),
                    text: "Give ops env-c.".into(),
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::User),
                })
                .await
                .unwrap();
            let sid = tokio::time::timeout(std::time::Duration::from_secs(5), entered)
                .await
                .expect("ops desk turn must enter drive()")
                .unwrap();
            assert_eq!(sid, ops_desk);
            assert!(
                agents
                    .ask(agent::IsDirectOwnerTurn(ops_desk))
                    .await
                    .unwrap(),
                "ops desk has an owner-looking turn in flight"
            );

            let non_root_out = tool
                .call(
                    AgentPutArgs {
                        agent: propose_with_envs("ops", Some(vec!["env-a", "env-b", "env-c"])),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, ops_desk),
                )
                .await
                .unwrap();
            assert!(
                non_root_out.is_error,
                "non-root desk must be refused even on an owner-looking turn: {}",
                non_root_out.content
            );
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .environments,
                vec!["env-a", "env-b"]
            );

            let _ = release.send(());
            wait_finished(ops_desk, &mut fin_rx).await;
        }

        fin_sink.kill();
        actor.kill();
        agents.kill();
        reg.kill();
        rt.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&data);
    });
}
