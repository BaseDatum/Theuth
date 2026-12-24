//! Per-agent engine-enforced limits tests (concurrency per session & agent-wide, spawn rate,
//! model call rate, single pause per episode, single Attention item with explicit Lift action,
//! safe lift on hand/budget-paused agents, file overrides, exempt `theuth` & owner chat,
//! and desk/subagent authority guards on `agent_put`).

use std::collections::HashMap;
use std::path::Path;

use super::*;
use crate::attention::LIMIT_LIFT_ACTION_ID;
use crate::rpc::BoardsApiServer as _;
use crate::tools::{AgentProposeArgs, AgentPutArgs, AgentPutTool};
use crate::types::{
    AgentLimits, DEFAULT_MAX_LIVE_CHILDREN, DEFAULT_MAX_LIVE_CHILDREN_AGENT,
    DEFAULT_MAX_MODEL_CALLS_PER_HOUR, DEFAULT_MAX_SPAWNS_PER_HOUR, EffectiveAgentLimits,
    default_max_model_calls_per_hour,
};
use ::tools::{Retention, SessionResources, Tool as _, ToolCx};

fn make_live(
    session: runtime::SessionId,
    parent: runtime::SessionId,
    name: &str,
    lineage: Vec<runtime::SessionId>,
) -> agent::LiveChildInfo {
    agent::LiveChildInfo {
        session,
        parent,
        name: Some(name.to_owned()),
        lineage,
    }
}

fn tool_cx(data: &Path, session: runtime::SessionId) -> ToolCx {
    ToolCx {
        session,
        call_id: "call-1".into(),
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

fn assert_lift_action(item: &attention::AttentionItem, expected_name: &str, expected_limit: &str) {
    let lift = item
        .actions
        .iter()
        .find(|a| a.id == LIMIT_LIFT_ACTION_ID)
        .unwrap_or_else(|| {
            panic!(
                "expected `{LIMIT_LIFT_ACTION_ID}` action on {}, got {:?}",
                item.id, item.actions
            )
        });
    assert_eq!(lift.label, "Lift");
    assert_eq!(lift.method, "agent_limit_lift");
    assert_eq!(
        lift.params.get("name").map(String::as_str),
        Some(expected_name),
        "unexpected lift name param: {:?}",
        lift.params
    );
    assert_eq!(
        lift.params.get("limit").map(String::as_str),
        Some(expected_limit),
        "unexpected lift limit param: {:?}",
        lift.params
    );
}

/// 1. The 7th live child of an agent session is refused with the limit error; the 6th is allowed.
#[test]
fn live_children_refuses_seventh_allows_sixth() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let data = tmp("limits-live-children");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        agents
            .ask(agent::InstallLimitGate(Arc::new(gate)))
            .await
            .unwrap();

        let desk = agents
            .ask(agent::CreateSession {
                options: agent::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        shared.set_desk("ops", desk);

        let mut live = Vec::new();
        for i in 1..=6 {
            let decision = limits.check_spawn_for_test(&shared, desk, &[desk], &live, now_ms());
            assert!(
                matches!(decision, crate::limits::SpawnOutcome::Allow),
                "child #{i} should be allowed: {decision:?}"
            );
            let child = runtime::SessionId::new();
            limits.record_spawned_child(&shared, &[desk], child);
            live.push(make_live(
                child,
                desk,
                &format!("kid-{i}"),
                vec![child, desk],
            ));
        }

        // 7th live child must be refused with clear error naming limits: in agents/ops.md, and must NOT pause.
        let seventh = limits.check_spawn_for_test(&shared, desk, &[desk], &live, now_ms());
        match seventh {
            crate::limits::SpawnOutcome::Refuse { reason, .. } => {
                assert!(
                    reason.contains("max_live_children")
                        && reason.contains("ops")
                        && reason.contains("6")
                        && reason.contains("limits:")
                        && reason.contains("agents/ops.md"),
                    "unexpected refusal reason: {reason}"
                );
            }
            other => panic!("expected 7th live child refusal, got {other:?}"),
        }
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "max_live_children refusal must not pause the agent"
        );

        // Owner's own chat (no roster agent) is NOT refused on live children.
        let owner_chat = runtime::SessionId::new();
        let owner_live: Vec<_> = (1..=6)
            .map(|i| {
                let c = runtime::SessionId::new();
                make_live(c, owner_chat, &format!("own-{i}"), vec![c, owner_chat])
            })
            .collect();
        let owner_decision =
            limits.check_spawn_for_test(&shared, owner_chat, &[owner_chat], &owner_live, now_ms());
        assert!(
            matches!(owner_decision, crate::limits::SpawnOutcome::Allow),
            "owner chat must not be refused on max_live_children: {owner_decision:?}"
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 1b. The agent-wide live-children cap (default 12) refuses the 13th across sessions
/// even when each individual session is under the per-session cap of 6.
#[test]
fn agent_wide_live_children_cap_refuses_thirteenth_across_two_sessions() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-agent-wide-live");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();
        std::fs::write(dir.join("qa.md"), "---\ntitle: QA\n---\nYou run qa.\n").unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let ops_desk = runtime::SessionId::new();
        shared.set_desk("ops", ops_desk);
        let ops_s1 = runtime::SessionId::new();
        shared.register_stream(ops_s1, ops_desk, "s1", "ops");
        let ops_s2 = runtime::SessionId::new();
        shared.register_stream(ops_s2, ops_desk, "s2", "ops");
        let qa_desk = runtime::SessionId::new();
        shared.set_desk("qa", qa_desk);

        // 5 live children on ops_s1 + 5 live children on ops_s2 + 2 on ops_desk = 12 live across ops.
        // Plus 4 live children on qa_desk that must NOT count against ops.
        let mut live = Vec::new();
        for i in 1..=5 {
            let c = runtime::SessionId::new();
            live.push(make_live(
                c,
                ops_s1,
                &format!("s1-kid-{i}"),
                vec![c, ops_s1, ops_desk],
            ));
        }
        for i in 1..=5 {
            let c = runtime::SessionId::new();
            live.push(make_live(
                c,
                ops_s2,
                &format!("s2-kid-{i}"),
                vec![c, ops_s2, ops_desk],
            ));
        }
        for i in 1..=4 {
            let c = runtime::SessionId::new();
            live.push(make_live(
                c,
                qa_desk,
                &format!("qa-kid-{i}"),
                vec![c, qa_desk],
            ));
        }

        // 11th and 12th across ops sessions (spawning from ops_desk which only has 0/1 live) succeed.
        for i in 1..=2 {
            let d = limits.check_spawn_for_test(&shared, ops_desk, &[ops_desk], &live, now_ms());
            assert!(
                matches!(d, crate::limits::SpawnOutcome::Allow),
                "agent-wide live child #{}/12 should be allowed: {d:?}",
                10 + i
            );
            let c = runtime::SessionId::new();
            live.push(make_live(
                c,
                ops_desk,
                &format!("d-kid-{i}"),
                vec![c, ops_desk],
            ));
        }

        // 13th live child on ops_desk (only 2 live in ops_desk < 6, but 12 live across ops == 12) MUST be refused!
        let thirteenth =
            limits.check_spawn_for_test(&shared, ops_desk, &[ops_desk], &live, now_ms());
        match thirteenth {
            crate::limits::SpawnOutcome::Refuse {
                reason,
                new_breach,
                pause_agent,
            } => {
                assert!(
                    reason.contains("max_live_children_agent")
                        && reason.contains("12")
                        && reason.contains("ops")
                        && reason.contains("limits:")
                        && reason.contains("agents/ops.md"),
                    "unexpected refusal reason: {reason}"
                );
                assert!(new_breach.is_none());
                assert!(pause_agent.is_none());
            }
            other => panic!("expected 13th agent-wide live child refusal, got {other:?}"),
        }
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "max_live_children_agent refusal must not pause the agent"
        );

        // Meanwhile `qa` (only 4 live) can still spawn freely.
        assert!(matches!(
            limits.check_spawn_for_test(&shared, qa_desk, &[qa_desk], &live, now_ms()),
            crate::limits::SpawnOutcome::Allow
        ));

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// A spawn-rate breach (31st spawn within the hour) refuses WITHOUT pausing and raises
/// exactly one Attention item with an explicit Lift action; a 32nd attempt returns `new_breach: None`.
#[test]
fn spawn_rate_breach_refuses_without_pausing_and_raises_single_attention_item() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-spawn-rate");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);

        let mut spawned = Vec::new();
        for i in 1..=DEFAULT_MAX_SPAWNS_PER_HOUR {
            let d = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
            assert_eq!(d, agent::LimitDecision::Allow, "spawn #{i} must be allowed");
            let child = runtime::SessionId::new();
            agent::AgentLimitGate::record_spawned_child(&gate, &[desk], child);
            spawned.push(child);
        }

        // 31st spawn breaches max_spawns_per_hour (30): refused WITHOUT pausing.
        let breach_attempt = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
        let err = match breach_attempt {
            agent::LimitDecision::Refuse(e) => e,
            agent::LimitDecision::Allow => panic!("31st spawn in an hour must be refused"),
        };
        assert!(
            err.contains("max_spawns_per_hour")
                && err.contains("ops")
                && err.contains("Attention › Lift")
                && err.contains("agent_limit_lift")
                && err.contains("limits:")
                && err.contains("agents/ops.md"),
            "unexpected error: {err}"
        );
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "spawn-rate breach must refuse WITHOUT pausing the agent"
        );

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1, "expected 1 breach episode: {breaches:?}");
        assert!(
            !breaches[0].paused,
            "spawn-rate breach must record paused=false"
        );
        let items = attention::derive(
            &attention::Inputs {
                limit_breaches: breaches.clone(),
                ..Default::default()
            },
            &HashMap::new(),
            now_ms(),
        );
        let limit_items: Vec<_> = items
            .iter()
            .filter(|i| i.id.starts_with("limit:"))
            .collect();
        assert_eq!(limit_items.len(), 1, "expected exactly 1 Attention item");
        let item = limit_items[0];
        assert_eq!(item.id, "limit:ops:max_spawns_per_hour");
        assert_eq!(item.agent.as_deref(), Some("ops"));
        assert!(item.title.contains("max_spawns_per_hour"), "{}", item.title);
        let detail = item.detail.as_deref().unwrap_or_default();
        assert!(detail.starts_with("refusing spawns"), "detail: {detail}");
        assert!(
            detail.contains(&spawned.last().unwrap().to_string()),
            "evidence should name recent child id: {detail}"
        );
        assert_eq!(alert::class_of(item), Some(alert::AlertClass::NeedsYou));
        assert_lift_action(item, "ops", "max_spawns_per_hour");
        let first_at = item.at_ms;

        // 32nd attempt is still refused and MUST report `new_breach: None` (catches `is_new = true` mutation).
        let repeat = limits.check_spawn_for_test(&shared, desk, &[desk], &[], now_ms());
        match repeat {
            crate::limits::SpawnOutcome::Refuse {
                new_breach,
                pause_agent,
                ..
            } => {
                assert!(
                    new_breach.is_none(),
                    "repeated spawn refusal in same episode must not emit a new breach"
                );
                assert!(pause_agent.is_none());
            }
            other => panic!("expected repeated refusal, got {other:?}"),
        }
        let breaches2 = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches2.len(), 1);
        assert_eq!(breaches2[0].at_ms, first_at);

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 3. A call-rate breach pauses the agent EXACTLY ONCE per episode and raises one Attention item.
#[test]
fn model_call_rate_breach_pauses_once_and_raises_single_attention_item() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        // Verify Round 2 flat defaults (budget ×3 formula dropped).
        assert_eq!(DEFAULT_MAX_LIVE_CHILDREN, 6);
        assert_eq!(DEFAULT_MAX_LIVE_CHILDREN_AGENT, 12);
        assert_eq!(DEFAULT_MAX_SPAWNS_PER_HOUR, 30);
        assert_eq!(DEFAULT_MAX_MODEL_CALLS_PER_HOUR, 1500);
        assert_eq!(default_max_model_calls_per_hour(&Budget::None), 1500);
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            }),
            1500
        );
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 10.0,
                currency: "USD".into()
            }),
            1500
        );
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 2.0,
                currency: "USD".into()
            }),
            1500
        );

        let data = tmp("limits-model-calls");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\nlimits:\n  max_model_calls_per_hour: 3\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        #[derive(kameo::Actor)]
        struct PauseActivitySink(tokio::sync::mpsc::UnboundedSender<tasks::activity::Record>);
        impl Message<tasks::activity::Record> for PauseActivitySink {
            type Reply = ();
            async fn handle(
                &mut self,
                msg: tasks::activity::Record,
                _: &mut Context<Self, Self::Reply>,
            ) {
                if msg.kind == tasks::activity::ActivityKind::AgentPaused {
                    let _ = self.0.send(msg);
                }
            }
        }
        let (pause_tx, mut pause_rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = PauseActivitySink::spawn(PauseActivitySink(pause_tx));
        rt.subscribe::<PauseActivitySink, tasks::activity::Record>(&sink)
            .await;

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);
        let stream = runtime::SessionId::new();
        shared.register_stream(stream, desk, "s1", "ops");
        let child = runtime::SessionId::new();

        // 3 calls spread across desk, stream, and descendant child all count toward `ops`.
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow
        );
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, stream, &[stream, desk]).await,
            agent::LimitDecision::Allow
        );
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, child, &[child, stream, desk]).await,
            agent::LimitDecision::Allow
        );

        // 4th call breaches max_model_calls_per_hour (3): refuses, pauses once, raises Attention item.
        let fourth =
            agent::AgentLimitGate::check_model_call(&gate, child, &[child, stream, desk]).await;
        let err = match fourth {
            agent::LimitDecision::Refuse(e) => e,
            agent::LimitDecision::Allow => panic!("4th model call must be refused"),
        };
        assert!(
            err.contains("max_model_calls_per_hour")
                && err.contains("ops")
                && err.contains("Attention › Lift")
                && err.contains("agent_limit_lift")
                && err.contains("limits:")
                && err.contains("agents/ops.md"),
            "unexpected error: {err}"
        );
        assert!(
            actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "agent must be paused after model call rate breach"
        );

        let first_pause = pause_rx
            .recv()
            .await
            .expect("first breach must record one AgentPaused activity");
        assert_eq!(first_pause.subject, "ops");
        assert_eq!(first_pause.actor, "system");

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1);
        assert!(breaches[0].paused);
        let items = attention::derive(
            &attention::Inputs {
                limit_breaches: breaches,
                ..Default::default()
            },
            &HashMap::new(),
            now_ms(),
        );
        let limit_items: Vec<_> = items
            .iter()
            .filter(|i| i.id == "limit:ops:max_model_calls_per_hour")
            .collect();
        assert_eq!(limit_items.len(), 1);
        assert_eq!(
            alert::class_of(limit_items[0]),
            Some(alert::AlertClass::NeedsYou)
        );
        assert_lift_action(limit_items[0], "ops", "max_model_calls_per_hour");

        // 5th call is refused, raises no second item, and MUST NOT pause a second time (catches `is_new = true`).
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), pause_rx.recv())
                .await
                .is_err(),
            "pause must happen exactly once per breach episode"
        );
        match limits.check_model_call_at(&shared, desk, &[desk], now_ms()) {
            crate::limits::ModelCallOutcome::Refuse {
                new_breach,
                pause_agent,
                ..
            } => {
                assert!(
                    new_breach.is_none(),
                    "repeated call-rate refusal in same episode must not emit a new breach"
                );
                assert!(
                    pause_agent.is_none(),
                    "repeated call-rate refusal in same episode must not request a second pause"
                );
            }
            other => panic!("expected repeated call-rate refusal, got {other:?}"),
        }
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        sink.kill();
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 4. Lifting clears a spawn-rate refusal, and resumes an agent paused by a call-rate breach.
#[test]
fn lifting_resumes_agent_and_allows_next_spawn_and_call() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-lift");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\nlimits:\n  max_spawns_per_hour: 2\n  max_model_calls_per_hour: 2\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);

        // Breach spawn rate: refuses WITHOUT pausing.
        for _ in 0..2 {
            assert_eq!(
                agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
                agent::LimitDecision::Allow
            );
        }
        assert!(matches!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(!actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        // Lift via RPC `agent_limit_lift`: clears breach and resets window.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift("ops".into(), Some(LimitKind::MaxSpawnsPerHour))
            .await
            .unwrap();
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert_eq!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Allow,
            "next spawn after lift must be allowed"
        );

        // Breach model call rate: pauses agent, then lift via `agent_limit_lift` resumes it.
        for _ in 0..2 {
            assert_eq!(
                agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
                agent::LimitDecision::Allow
            );
        }
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        rpc.agent_limit_lift("ops".into(), None).await.unwrap();
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "agent_limit_lift must resume an agent paused by a call-rate breach"
        );
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow,
            "next model call after lift must be allowed"
        );

        // Breach model call rate again, then lift via `agent_pause("ops", false)`.
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow
        );
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);

        rpc.agent_pause("ops".into(), false).await.unwrap();
        assert!(!actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow,
            "next model call after un-pause lift must be allowed"
        );

        // When BOTH spawn-rate and call-rate are breached simultaneously:
        // - lifting only spawn-rate leaves the agent paused for call-rate;
        // - lifting only call-rate resumes the agent without clearing a concurrent spawn-rate breach.
        // Already made 1 spawn above after the spawn-rate lift; 1 more reaches cap of 2, then 3rd breaches.
        assert_eq!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Allow
        );
        assert!(matches!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Refuse(_)
        ));
        // Already made 1 call above after un-pause; 1 more reaches cap of 2, then 3rd breaches.
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow
        );
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 2);

        // Lifting only spawn-rate must leave ops paused for its active call-rate breach.
        rpc.agent_limit_lift("ops".into(), Some(LimitKind::MaxSpawnsPerHour))
            .await
            .unwrap();
        assert!(
            actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "lifting spawn-rate while call-rate breach is active must keep agent paused"
        );
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        // Re-breach spawn-rate, then lift ONLY call-rate: must resume ops and keep spawn-rate breach.
        for _ in 0..2 {
            assert_eq!(
                agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
                agent::LimitDecision::Allow
            );
        }
        assert!(matches!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 2);
        rpc.agent_limit_lift("ops".into(), Some(LimitKind::MaxModelCallsPerHour))
            .await
            .unwrap();
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "lifting call-rate breach must resume agent even when spawn-rate breach remains"
        );
        let remaining = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].kind, LimitKind::MaxSpawnsPerHour);

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 4b. Lifting with no active breach leaves hand-paused and budget-paused agents paused
/// and never writes a monthly budget override.
#[test]
fn lift_with_no_breach_leaves_hand_paused_and_budget_paused_agents_paused() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-lift-noop-paused");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();
        std::fs::write(
            dir.join("capped.md"),
            "---\ntitle: Capped\nbudget: 10 USD/month\npaused: true\n---\nBudgeted agent.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let store = r.store.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let rpc = rpc_core::Server::new(rt.clone());

        // Hand-pause `ops`, then call `agent_limit_lift` with no breach: MUST stay paused.
        rpc.agent_pause("ops".into(), true).await.unwrap();
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        rpc.agent_limit_lift("ops".into(), None).await.unwrap();
        assert!(
            actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "lift on a hand-paused agent with no breach must leave it paused"
        );

        // Budget-paused `capped` over its monthly cap: lift with no breach MUST stay paused
        // and MUST NOT write a monthly budget override.
        let month = budget::month(now_ms());
        store
            .add_spent("capped", &month, "eng", 12.0, "USD", now_ms())
            .await
            .unwrap();
        rpc.agent_limit_lift("capped".into(), None).await.unwrap();
        assert!(
            actor.ask(GetAgent("capped".into())).await.unwrap().paused,
            "lift on a budget-paused agent with no breach must leave it paused"
        );
        assert!(
            !store.has_override("capped", &month).await.unwrap(),
            "lift with no breach must not write a monthly budget override"
        );

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 5. Limits read from the agent file override the defaults (e.g. max_live_children: 2 refuses the 3rd).
#[test]
fn agent_file_limits_override_defaults() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-file-override");
        let dir = data.join(file::DIR);
        let raw = "---\ntitle: Ops\nbudget: 10 USD/month\nlimits:\n  max_live_children: 2\n  max_live_children_agent: 8\n  max_spawns_per_hour: 5\n---\nYou run ops.\n";
        std::fs::write(dir.join("ops.md"), raw).unwrap();

        let parsed = file::parse("ops", raw).unwrap();
        assert_eq!(
            parsed.limits,
            Some(AgentLimits {
                max_live_children: Some(2),
                max_live_children_agent: Some(8),
                max_spawns_per_hour: Some(5),
                max_model_calls_per_hour: None,
            })
        );
        assert_eq!(
            parsed.effective_limits(),
            EffectiveAgentLimits {
                max_live_children: 2,
                max_live_children_agent: 8,
                max_spawns_per_hour: 5,
                max_model_calls_per_hour: DEFAULT_MAX_MODEL_CALLS_PER_HOUR,
            }
        );
        let rendered = file::render(&parsed);
        assert_eq!(file::parse("ops", &rendered).unwrap(), parsed);

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // RPC returns `limits` on `agent_get` and `effective_limits` on `agents_list`.
        let rpc = rpc_core::Server::new(rt.clone());
        let got = rpc.agent_get("ops".into()).await.unwrap();
        assert_eq!(got.limits, parsed.limits);
        let list = rpc.agents_list().await.unwrap();
        let ops_row = list.iter().find(|a| a.file.name.as_str() == "ops").unwrap();
        assert_eq!(ops_row.file.limits, parsed.limits);
        assert_eq!(ops_row.effective_limits, Some(parsed.effective_limits()));

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);

        let mut live = Vec::new();
        for i in 1..=2 {
            assert_eq!(
                agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &live).await,
                agent::LimitDecision::Allow,
                "live child #{i} must be allowed"
            );
            let child = runtime::SessionId::new();
            live.push(make_live(
                child,
                desk,
                &format!("kid-{i}"),
                vec![child, desk],
            ));
        }
        // 3rd live child refused under max_live_children: 2.
        let third = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &live).await;
        match third {
            agent::LimitDecision::Refuse(e) => {
                assert!(
                    e.contains("max_live_children") && e.contains("2") && e.contains("ops"),
                    "unexpected error: {e}"
                );
            }
            agent::LimitDecision::Allow => panic!("3rd live child must be refused"),
        }

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// The root theuth desk gets the same defaults, is never refused/paused, and gets an
/// Attention item with a working Lift action (`agent_limit_lift`).
#[test]
fn root_theuth_desk_over_limit_not_paused_but_gets_attention_item() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-theuth-exempt");
        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        // By default theuth has the same caps as hired agents (stays exempt from refusal/pause).
        let default_theuth = actor.ask(GetAgent("theuth".into())).await.unwrap();
        assert_eq!(
            default_theuth.effective_limits(),
            EffectiveAgentLimits {
                max_live_children: 6,
                max_live_children_agent: 12,
                max_spawns_per_hour: 30,
                max_model_calls_per_hour: 1500,
            }
        );

        // Configure small limits on theuth via PutAgent (roster.theuth overrides).
        let mut tf = default_theuth;
        tf.limits = Some(AgentLimits {
            max_live_children: Some(2),
            max_live_children_agent: Some(4),
            max_spawns_per_hour: Some(2),
            max_model_calls_per_hour: Some(2),
        });
        actor.ask(PutAgent(tf)).await.unwrap();

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let desk = runtime::SessionId::new();
        shared.set_desk(AgentName::DEFAULT, desk);

        // Over max_spawns_per_hour: NOT refused, NOT paused, raises exactly 1 Attention item.
        for i in 1..=4 {
            assert_eq!(
                agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
                agent::LimitDecision::Allow,
                "root theuth spawn #{i} must not be refused"
            );
        }
        assert!(
            !actor.ask(GetAgent("theuth".into())).await.unwrap().paused,
            "root theuth must never be paused"
        );
        assert!(!shared.is_paused(AgentName::DEFAULT));

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1, "expected 1 Attention breach for theuth");
        assert!(!breaches[0].paused);
        let items = attention::derive(
            &attention::Inputs {
                limit_breaches: breaches,
                ..Default::default()
            },
            &HashMap::new(),
            now_ms(),
        );
        let theuth_items: Vec<_> = items
            .iter()
            .filter(|i| i.id == "limit:theuth:max_spawns_per_hour")
            .collect();
        assert_eq!(theuth_items.len(), 1);
        assert_eq!(theuth_items[0].agent.as_deref(), Some("theuth"));
        assert_eq!(
            alert::class_of(theuth_items[0]),
            Some(alert::AlertClass::NeedsYou)
        );
        assert_lift_action(theuth_items[0], "theuth", "max_spawns_per_hour");

        // Lifting via the action's RPC method clears the breach cleanly for theuth.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift("theuth".into(), Some(LimitKind::MaxSpawnsPerHour))
            .await
            .unwrap();
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// An owner-chat breach is never refused/paused, gets an Attention item with a Lift action
/// targeting `session:<root>`, and lifting clears it cleanly.
#[test]
fn owner_chat_breach_gets_attention_item_with_lift_action() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        let data = tmp("limits-owner-chat");
        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());
        let owner_root = runtime::SessionId::new();
        let owner_child = runtime::SessionId::new();

        // Exceed DEFAULT_MAX_SPAWNS_PER_HOUR (30) across the owner chat tree: never refused.
        for i in 1..=(DEFAULT_MAX_SPAWNS_PER_HOUR + 2) {
            let d = agent::AgentLimitGate::check_spawn(
                &gate,
                owner_child,
                &[owner_child, owner_root],
                &[],
            )
            .await;
            assert_eq!(
                d,
                agent::LimitDecision::Allow,
                "owner chat spawn #{i} must never be refused"
            );
        }

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1, "expected 1 breach for owner chat");
        assert_eq!(breaches[0].agent, None);
        assert_eq!(breaches[0].session, Some(owner_root));
        assert!(!breaches[0].paused);

        let expected_id = format!("limit:session:{owner_root}:max_spawns_per_hour");
        let expected_target = format!("session:{owner_root}");
        let items = attention::derive(
            &attention::Inputs {
                limit_breaches: breaches,
                ..Default::default()
            },
            &HashMap::new(),
            now_ms(),
        );
        let owner_items: Vec<_> = items.iter().filter(|i| i.id == expected_id).collect();
        assert_eq!(owner_items.len(), 1, "expected owner-chat Attention item");
        assert_eq!(owner_items[0].agent, None);
        assert_eq!(
            owner_items[0].session.as_deref(),
            Some(owner_root.to_string().as_str())
        );
        assert_eq!(
            alert::class_of(owner_items[0]),
            Some(alert::AlertClass::NeedsYou)
        );
        assert_lift_action(owner_items[0], &expected_target, "max_spawns_per_hour");

        // Invoking `agent_limit_lift` with the Lift action's target clears the breach.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift(expected_target, Some(LimitKind::MaxSpawnsPerHour))
            .await
            .unwrap();
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// The root `theuth` desk (and its stream) is refused any `limits` edit via `agent_put`,
/// while omitting or keeping identical `limits` works and the owner's chat can edit `limits`.
#[test]
fn theuth_desk_is_refused_limits_edit_via_agent_put() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let data = tmp("limits-desk-edit-refused");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\nlimits:\n  max_live_children: 4\n  max_model_calls_per_hour: 500\n---\nYou run ops.\n",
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
        let theuth_stream = runtime::SessionId::new();
        shared.register_stream(theuth_stream, theuth_desk, "s1", AgentName::DEFAULT);

        let tool = AgentPutTool(shared.clone());
        let before = actor.ask(GetAgent("ops".into())).await.unwrap();

        // Both changing limits and clearing limits (`{}`) from theuth desk or its stream are refused.
        for (label, session) in [
            ("theuth desk", theuth_desk),
            ("theuth stream", theuth_stream),
        ] {
            for bad_limits in [
                serde_json::json!({ "max_model_calls_per_hour": 9999 }),
                serde_json::json!({}),
            ] {
                let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
                    "name": "ops",
                    "title": "Ops",
                    "charter": "You run ops.",
                    "limits": bad_limits
                }))
                .unwrap();
                let out = tool.call(args, tool_cx(&data, session)).await.unwrap();
                assert!(
                    out.is_error,
                    "{label} limits change ({bad_limits}) must be refused: {}",
                    out.content
                );
                assert!(
                    out.content.contains("limits belong to the owner"),
                    "{label}: unexpected refusal: {}",
                    out.content
                );
            }
        }
        assert_eq!(actor.ask(GetAgent("ops".into())).await.unwrap(), before);

        // Omitting `limits` from theuth desk keeps stored limits intact and succeeds.
        let keep_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops Updated",
            "charter": "You run ops."
        }))
        .unwrap();
        let keep_out = tool
            .call(keep_args, tool_cx(&data, theuth_desk))
            .await
            .unwrap();
        assert!(!keep_out.is_error, "{}", keep_out.content);
        let after_keep = actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after_keep.title, "Ops Updated");
        assert_eq!(after_keep.limits, before.limits);

        // Owner chat can update `limits` cleanly.
        let owner_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops Updated",
            "charter": "You run ops.",
            "limits": { "max_model_calls_per_hour": 2500, "max_live_children_agent": 16 }
        }))
        .unwrap();
        let owner_out = tool
            .call(owner_args, tool_cx(&data, owner_chat))
            .await
            .unwrap();
        assert!(!owner_out.is_error, "{}", owner_out.content);
        let after_owner = actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(
            after_owner.limits,
            Some(AgentLimits {
                max_live_children: None,
                max_live_children_agent: Some(16),
                max_spawns_per_hour: None,
                max_model_calls_per_hour: Some(2500),
            })
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// A child (subagent) session of a desk (even without `shared.inherit`) is refused `agent_put`,
/// so it cannot pass as the owner to raise limits or un-pause an agent.
#[test]
fn subagent_of_desk_is_refused_agent_put() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, ROSTER_ACTOR]);
        let data = tmp("limits-subagent-refused");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\npaused: true\nlimits:\n  max_model_calls_per_hour: 100\n---\nYou run ops.\n",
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

        // Create desks for `ops` and `theuth`, then spawn REAL child subagent sessions under them.
        // Deliberately do NOT call `shared.inherit(desk, child)` to test lineage resolution + child refusal.
        let ops_desk = agents
            .ask(agent::CreateSession {
                options: agent::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        shared.set_desk("ops", ops_desk);

        let theuth_desk = agents
            .ask(agent::CreateSession {
                options: agent::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let (_, ops_child, _) = agents
            .ask(agent::supervisor::SpawnChild {
                parent: ops_desk,
                name: Some("worker".into()),
                role: None,
                task: "help".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "c1".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        let (_, theuth_child, _) = agents
            .ask(agent::supervisor::SpawnChild {
                parent: theuth_desk,
                name: Some("helper".into()),
                role: None,
                task: "help".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "c2".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        assert_eq!(shared.agent_of(ops_child), None);
        assert_eq!(shared.agent_of(theuth_child), None);

        let tool = AgentPutTool(shared.clone());
        let before = actor.ask(GetAgent("ops".into())).await.unwrap();

        for (label, child) in [
            ("ops subagent", ops_child),
            ("theuth subagent", theuth_child),
        ] {
            let out = tool
                .call(
                    AgentPutArgs {
                        agent: AgentProposeArgs {
                            name: AgentName::new("ops").unwrap(),
                            title: "Ops".into(),
                            reports_to: None,
                            org: None,
                            charter: "You run ops.".into(),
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
                            limits: Some(AgentLimits {
                                max_live_children: None,
                                max_live_children_agent: None,
                                max_spawns_per_hour: None,
                                max_model_calls_per_hour: Some(99999),
                            }),
                            environments: None,
                            roles: None,
                        },
                        paused: Some(false),
                        subagents_exceed_parent: None,
                    },
                    tool_cx(&data, child),
                )
                .await
                .unwrap();
            assert!(
                out.is_error,
                "{label} must be refused agent_put: {}",
                out.content
            );
            assert!(
                out.content.contains("subagent"),
                "{label}: unexpected refusal: {}",
                out.content
            );
        }

        // `ops` stays paused with its original limits untouched.
        assert_eq!(actor.ask(GetAgent("ops".into())).await.unwrap(), before);

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// After a restart (empty in-memory breach map and `limit_paused`), `CheckPauseAgent`
/// (via `agent_put`) and `pause_agent` (`PauseAgentAs`) still consult `last_pause_was_limit`
/// so the `theuth` desk cannot un-pause a limit-paused agent, while owner lift works and
/// manually-paused agents can still be un-paused by the desk.
#[test]
fn theuth_desk_cannot_unpause_limit_paused_agent_after_restart() {
    with_engine_lock(async {
        use runtime::Plugin as _;
        let _guard = RegistryGuard::new(&[
            ROSTER_ACTOR,
            tasks::TASKS_ACTOR,
            tasks::activity::ACTIVITY_ACTOR,
        ]);
        let data = tmp("limits-unpause-after-restart");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\nlimits:\n  max_model_calls_per_hour: 1\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let activity =
            ActorRef::<tasks::activity::Activity>::lookup(tasks::activity::ACTIVITY_ACTOR)
                .unwrap()
                .expect("activity actor up");

        // Pre-restart Roster: breach model call rate so `ops` is paused by limit.
        let r1 = roster_on(rt.clone(), &data).await;
        let shared1 = r1.shared.clone();
        let limits1 = r1.limits.clone();
        let actor1 = Roster::spawn(r1);
        actor1.register(ROSTER_ACTOR).unwrap();

        let ops_desk = runtime::SessionId::new();
        shared1.set_desk("ops", ops_desk);
        let gate1 = crate::limits::RosterLimitGate::new(shared1, limits1);
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate1, ops_desk, &[ops_desk]).await,
            agent::LimitDecision::Allow
        );
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate1, ops_desk, &[ops_desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(actor1.ask(GetAgent("ops".into())).await.unwrap().paused);

        // Wait for the `AgentPaused` activity row to land before restarting Roster.
        let mut logged = false;
        for _ in 0..50 {
            let entries = activity
                .ask(tasks::activity::ListActivity(
                    tasks::activity::ActivityFilter {
                        kinds: Some(vec![tasks::activity::ActivityKind::AgentPaused]),
                        limit: Some(10),
                        ..Default::default()
                    },
                ))
                .await
                .unwrap();
            if entries
                .iter()
                .any(|e| e.subject == "ops" && e.summary.starts_with("paused ops: limit:"))
            {
                logged = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            logged,
            "limit pause activity must be persisted before restart"
        );

        // Simulate restart: drop Roster #1 and start fresh Roster #2 (in-memory limits empty).
        actor1.kill();
        actor1.wait_for_shutdown().await;
        let r2 = roster_on(rt.clone(), &data).await;
        let shared2 = r2.shared.clone();
        let actor2 = Roster::spawn(r2);
        actor2.register(ROSTER_ACTOR).unwrap();

        assert!(
            actor2.ask(ListLimitBreaches).await.unwrap().is_empty(),
            "post-restart in-memory breach map must be empty"
        );
        assert!(actor2.ask(GetAgent("ops".into())).await.unwrap().paused);

        let theuth_desk = runtime::SessionId::new();
        shared2.set_desk(AgentName::DEFAULT, theuth_desk);

        // 1) `agent_put` from `theuth` desk (`CheckPauseAgent`) must be refused.
        let tool = AgentPutTool(shared2.clone());
        let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run ops.",
            "paused": false
        }))
        .unwrap();
        let out = tool.call(args, tool_cx(&data, theuth_desk)).await.unwrap();
        assert!(
            out.is_error,
            "theuth desk must be refused un-pausing a limit-paused agent after restart: {}",
            out.content
        );
        assert!(
            out.content.contains("rate limit breach"),
            "unexpected refusal: {}",
            out.content
        );
        assert!(actor2.ask(GetAgent("ops".into())).await.unwrap().paused);

        // 2) Direct `PauseAgentAs` (`pause_agent`) with `allow_budget_override: false` must also be refused.
        let err = actor2
            .ask(PauseAgentAs {
                name: "ops".into(),
                paused: false,
                actor: "agent:theuth".into(),
                allow_budget_override: false,
            })
            .await
            .expect_err(
                "pause_agent must refuse non-owner un-pause of limit-paused agent after restart",
            );
        assert!(
            err.to_string().contains("rate limit breach"),
            "unexpected error: {err}"
        );
        assert!(actor2.ask(GetAgent("ops".into())).await.unwrap().paused);

        // 3) Owner lift resumes `ops`; then a manual pause CAN be un-paused by `theuth` desk.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift("ops".into(), None).await.unwrap();
        assert!(!actor2.ask(GetAgent("ops".into())).await.unwrap().paused);

        rpc.agent_pause("ops".into(), true).await.unwrap();
        assert!(actor2.ask(GetAgent("ops".into())).await.unwrap().paused);
        for _ in 0..50 {
            let entries = activity
                .ask(tasks::activity::ListActivity(
                    tasks::activity::ActivityFilter {
                        kinds: Some(vec![tasks::activity::ActivityKind::AgentPaused]),
                        limit: Some(10),
                        ..Default::default()
                    },
                ))
                .await
                .unwrap();
            if entries
                .first()
                .is_some_and(|e| e.subject == "ops" && e.summary == "paused ops")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let unpause_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run ops.",
            "paused": false
        }))
        .unwrap();
        let unpause_out = tool
            .call(unpause_args, tool_cx(&data, theuth_desk))
            .await
            .unwrap();
        assert!(
            !unpause_out.is_error,
            "theuth desk should still be able to un-pause a manually-paused agent: {}",
            unpause_out.content
        );
        assert!(!actor2.ask(GetAgent("ops".into())).await.unwrap().paused);

        actor2.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// When `agent_limit_lift` clears a breach but `resume_after_limit_lift` fails (e.g. monthly
/// budget cap), `LiftAgentLimits` must still notify `Attention` so the cleared limit card drops.
#[test]
fn limit_lift_notifies_attention_even_when_resume_errors_on_budget_cap() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR, attention::ATTENTION_ACTOR]);
        let data = tmp("limits-lift-budget-notify");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\nbudget: 10 USD/month\nlimits:\n  max_model_calls_per_hour: 1\n---\nYou run ops.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let store = r.store.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let att_store = crate::store::Store::open(&data.join("attention.sqlite"))
            .await
            .unwrap();
        let att = attention::Attention::start(&rt, &att_store).await.unwrap();

        // Put `ops` over its monthly budget cap so `resume_after_limit_lift` will error.
        let month = budget::month(now_ms());
        store
            .add_spent("ops", &month, "eng", 15.0, "USD", now_ms())
            .await
            .unwrap();

        // Trigger a model call rate breach on `ops`.
        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);
        let gate = crate::limits::RosterLimitGate::new(shared, limits);
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow
        );
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);

        let items = att.ask(attention::ForceRecheck).await.unwrap();
        assert!(
            items
                .iter()
                .any(|i| i.id == "limit:ops:max_model_calls_per_hour"),
            "Attention must show the limit breach card before lift: {items:?}"
        );

        // Lifting clears the breach, errors on monthly budget cap, AND must notify Attention.
        let rpc = rpc_core::Server::new(rt.clone());
        let err = rpc
            .agent_limit_lift("ops".into(), None)
            .await
            .expect_err("lift must return budget cap error when resume cannot un-pause");
        assert!(
            err.to_string().contains("budget cap"),
            "unexpected lift error: {err}"
        );
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);

        // Without calling `ForceRecheck` manually, `Attention` must drop the cleared limit item.
        let mut cleared = false;
        for _ in 0..100 {
            let cached = att.ask(attention::ListAttention).await.unwrap();
            if !cached
                .iter()
                .any(|i| i.id == "limit:ops:max_model_calls_per_hour")
            {
                cleared = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            cleared,
            "LiftAgentLimits must call notify_attention even when resume_after_limit_lift errors"
        );

        att.kill();
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}
