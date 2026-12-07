//! Per-agent engine-enforced limits tests (concurrency, spawn rate, model call rate,
//! pause, single Attention item per breach episode, lift, file overrides, and root exemption).

use std::collections::HashMap;

use super::*;
use crate::rpc::BoardsApiServer as _;
use crate::types::{AgentLimits, EffectiveAgentLimits, default_max_model_calls_per_hour};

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

        // Register a desk session for `ops` and hold 6 live children via the gate & supervisor.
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
            live.push(agent::LiveChildInfo {
                session: child,
                name: Some(format!("kid-{i}")),
            });
        }

        // 7th live child must be refused with clear error, and must NOT pause the agent.
        let seventh = limits.check_spawn_for_test(&shared, desk, &[desk], &live, now_ms());
        match seventh {
            crate::limits::SpawnOutcome::Refuse { reason, .. } => {
                assert!(
                    reason.contains("max_live_children")
                        && reason.contains("ops")
                        && reason.contains("6"),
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
        let owner_decision =
            limits.check_spawn_for_test(&shared, owner_chat, &[owner_chat], &live, now_ms());
        assert!(
            matches!(owner_decision, crate::limits::SpawnOutcome::Allow),
            "owner chat must not be refused on max_live_children: {owner_decision:?}"
        );

        actor.kill();
        agents.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// Test 2: A spawn-rate breach (13th spawn within the hour) is refused, pauses the agent and
/// raises exactly one Attention item; a 14th attempt raises no second item.
#[test]
fn spawn_rate_breach_refuses_pauses_and_raises_single_attention_item() {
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
        for i in 1..=12 {
            let d = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
            assert_eq!(d, agent::LimitDecision::Allow, "spawn #{i} must be allowed");
            let child = runtime::SessionId::new();
            agent::AgentLimitGate::record_spawned_child(&gate, &[desk], child);
            spawned.push(child);
        }

        // 13th spawn breaches max_spawns_per_hour (12).
        let thirteenth = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
        let err = match thirteenth {
            agent::LimitDecision::Refuse(e) => e,
            agent::LimitDecision::Allow => panic!("13th spawn in an hour must be refused"),
        };
        assert!(
            err.contains("max_spawns_per_hour") && err.contains("ops"),
            "unexpected error: {err}"
        );
        assert!(
            actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "agent must be paused after spawn-rate breach"
        );

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1, "expected 1 breach episode: {breaches:?}");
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
        assert!(detail.starts_with("paused"), "detail: {detail}");
        assert!(
            detail.contains(&spawned.last().unwrap().to_string()),
            "evidence should name recent child id: {detail}"
        );
        assert_eq!(alert::class_of(item), Some(alert::AlertClass::NeedsYou));
        let first_at = item.at_ms;

        // 14th attempt is still refused and raises NO second Attention item (and keeps at_ms stable).
        let fourteenth = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
        assert!(matches!(fourteenth, agent::LimitDecision::Refuse(_)));
        let breaches2 = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(
            breaches2.len(),
            1,
            "repeated refusal must not raise a second breach"
        );
        assert_eq!(
            breaches2[0].at_ms, first_at,
            "breach episode timestamp must stay stable"
        );

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 3. A call-rate breach pauses the agent and raises exactly one Attention item.
#[test]
fn model_call_rate_breach_pauses_and_raises_single_attention_item() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR]);
        // Also verify budget derivation formula.
        assert_eq!(default_max_model_calls_per_hour(&Budget::None), 120);
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            }),
            120
        );
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 10.0,
                currency: "USD".into()
            }),
            30
        );
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 2.0,
                currency: "USD".into()
            }),
            20
        );
        assert_eq!(
            default_max_model_calls_per_hour(&Budget::Monthly {
                amount: 500.0,
                currency: "USD".into()
            }),
            600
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

        // 4th call breaches max_model_calls_per_hour (3).
        let fourth =
            agent::AgentLimitGate::check_model_call(&gate, child, &[child, stream, desk]).await;
        let err = match fourth {
            agent::LimitDecision::Refuse(e) => e,
            agent::LimitDecision::Allow => panic!("4th model call must be refused"),
        };
        assert!(
            err.contains("max_model_calls_per_hour") && err.contains("ops"),
            "unexpected error: {err}"
        );
        assert!(
            actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "agent must be paused after model call rate breach"
        );

        let breaches = actor.ask(ListLimitBreaches).await.unwrap();
        assert_eq!(breaches.len(), 1);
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

        // 5th call raises no second item.
        assert!(matches!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Refuse(_)
        ));
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 4. Lifting resumes the agent and the next spawn/call is allowed.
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

        // Breach spawn rate.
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
        assert!(actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert_eq!(actor.ask(ListLimitBreaches).await.unwrap().len(), 1);

        // Lift via RPC `agent_limit_lift`: resumes agent, clears breach, resets window.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift("ops".into(), None).await.unwrap();
        assert!(!actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert_eq!(
            agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await,
            agent::LimitDecision::Allow,
            "next spawn after lift must be allowed"
        );

        // Breach model call rate, then lift via `agent_pause("ops", false)` (existing Un-pause button).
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

        rpc.agent_pause("ops".into(), false).await.unwrap();
        assert!(!actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());
        assert_eq!(
            agent::AgentLimitGate::check_model_call(&gate, desk, &[desk]).await,
            agent::LimitDecision::Allow,
            "next model call after un-pause lift must be allowed"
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
        let raw = "---\ntitle: Ops\nbudget: 10 USD/month\nlimits:\n  max_live_children: 2\n  max_spawns_per_hour: 5\n---\nYou run ops.\n";
        std::fs::write(dir.join("ops.md"), raw).unwrap();

        let parsed = file::parse("ops", raw).unwrap();
        assert_eq!(
            parsed.limits,
            Some(AgentLimits {
                max_live_children: Some(2),
                max_spawns_per_hour: Some(5),
                max_model_calls_per_hour: None,
            })
        );
        assert_eq!(
            parsed.effective_limits(),
            EffectiveAgentLimits {
                max_live_children: 2,
                max_spawns_per_hour: 5,
                max_model_calls_per_hour: 30, // derived from 10 USD/month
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
            live.push(agent::LiveChildInfo {
                session: runtime::SessionId::new(),
                name: Some(format!("kid-{i}")),
            });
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

/// 6. The root theuth desk over a limit is not paused but gets the item.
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

        // Configure small limits on theuth via PutAgent (roster.theuth overrides).
        let mut tf = actor.ask(GetAgent("theuth".into())).await.unwrap();
        tf.limits = Some(AgentLimits {
            max_live_children: Some(2),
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

        // Lifting clears the breach and resets the window even for theuth.
        let rpc = rpc_core::Server::new(rt.clone());
        rpc.agent_limit_lift("theuth".into(), None).await.unwrap();
        assert!(actor.ask(ListLimitBreaches).await.unwrap().is_empty());

        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}
