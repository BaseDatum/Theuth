//! Engine-built team health counters, anomaly wakes, dedupe reset, RPC `team_health`,
//! and runtime tool `team_health(manager=None)` tests.

use std::collections::HashMap;
use std::path::Path;

use super::*;
use crate::config::TeamHealthConfig;
use crate::health::{AnomalyRule, TeamHealthReport};
use crate::limits::WINDOW_MS;
use crate::rpc::BoardsApiServer as _;
use crate::tools::{TeamHealthArgs, TeamHealthTool};
use ::tools::{Retention, SessionResources, Tool as _, ToolCx};

fn tool_cx(data: &Path, session: runtime::SessionId) -> ToolCx {
    ToolCx {
        session,
        call_id: "call-health-1".into(),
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

/// 1. Spawn-loop fixture agent (12 spawns in an hour, reporting to `eng-lead`) produces
///    exactly one `anomaly` wake for `eng-lead` carrying the numbers and session ids,
///    and a second tick produces no second wake.
/// 2. Normal agent (`steady`, 2 spawns) produces no wake.
/// 3. Both `team_health` RPC and runtime tool `team_health()` return the counters for both
///    and support optional `manager` filtering.
#[test]
fn spawn_loop_wakes_manager_once_with_evidence_and_normal_agent_does_not() {
    with_engine_lock(async {
        use runtime::Plugin as _;
        let _guard = RegistryGuard::new(&[
            ROSTER_ACTOR,
            tasks::TASKS_ACTOR,
            tasks::activity::ACTIVITY_ACTOR,
        ]);
        let data = tmp("team-health-spawn-loop");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nYou lead engineering.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("looper.md"),
            "---\ntitle: Looper\nreports_to: eng-lead\n---\nYou loop spawns.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("steady.md"),
            "---\ntitle: Steady\nreports_to: eng-lead\n---\nYou work steadily.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());

        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let health = r.health.clone();
        let health_cfg = r.cfg.team_health.clone();
        let roster_actor = Roster::spawn(r);
        roster_actor.register(ROSTER_ACTOR).unwrap();

        let looper_desk = runtime::SessionId::new();
        let steady_desk = runtime::SessionId::new();
        shared.set_desk("looper", looper_desk);
        shared.set_desk("steady", steady_desk);

        // Drive 12 spawns for looper and 2 for steady through the same RosterLimitGate hook
        // used by agent::Agents (before Tasks starts so Tick 1 sees all 12 deterministically).
        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone())
            .with_health(health.clone(), health_cfg);

        let mut looper_children = Vec::new();
        for _ in 0..12 {
            let d =
                agent::AgentLimitGate::check_spawn(&gate, looper_desk, &[looper_desk], &[]).await;
            assert!(matches!(d, agent::LimitDecision::Allow));
            let child = runtime::SessionId::new();
            agent::AgentLimitGate::record_spawned_child(&gate, &[looper_desk], child);
            looper_children.push(child);
        }
        let mut steady_children = Vec::new();
        for _ in 0..2 {
            let d =
                agent::AgentLimitGate::check_spawn(&gate, steady_desk, &[steady_desk], &[]).await;
            assert!(matches!(d, agent::LimitDecision::Allow));
            let child = runtime::SessionId::new();
            agent::AgentLimitGate::record_spawned_child(&gate, &[steady_desk], child);
            steady_children.push(child);
        }

        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let tasks_actor = tasks::actor().expect("tasks up");

        // Tick 1: evaluate at now_ms().
        let t0 = now_ms();
        roster_actor.ask(CheckTeamHealthAt(t0)).await.unwrap();

        let wakes = tasks_actor.ask(tasks::ListWakes).await.unwrap();
        let anomaly_wakes: Vec<_> = wakes
            .iter()
            .filter(|w| w.reason == tasks::WakeReason::Anomaly)
            .collect();
        assert_eq!(
            anomaly_wakes.len(),
            1,
            "expected exactly one anomaly wake for eng-lead, got {anomaly_wakes:?}"
        );
        let w = anomaly_wakes[0];
        assert_eq!(w.agent, "eng-lead");
        assert_eq!(w.task, None);
        assert_eq!(w.count, 1);
        let body = w.body.as_deref().expect("anomaly wake must carry body");
        assert!(body.contains("looper"), "body missing agent: {body}");
        assert!(body.contains("spawns"), "body missing rule: {body}");
        assert!(body.contains("12"), "body missing value: {body}");
        assert!(body.contains("10"), "body missing threshold: {body}");
        assert!(
            body.contains(&looper_desk.to_string()),
            "body missing parent session id: {body}"
        );
        for child in &looper_children {
            assert!(
                body.contains(&child.to_string()),
                "body missing spawned child session id {child}: {body}"
            );
        }
        assert!(
            !body.contains("steady"),
            "normal agent must not appear in anomaly wake: {body}"
        );

        // Desk wake rendering embeds the anomaly evidence block.
        let rendered = desk::wake_text(w, None);
        assert!(
            rendered.contains("Reason: anomaly.")
                && rendered.contains("<anomaly>")
                && rendered.contains("looper")
                && rendered.contains("12"),
            "unexpected rendered wake text: {rendered}"
        );

        // Tick 2 (60s later): must NOT produce a second wake or bump count.
        roster_actor
            .ask(CheckTeamHealthAt(t0 + 60_000))
            .await
            .unwrap();
        let wakes_after = tasks_actor.ask(tasks::ListWakes).await.unwrap();
        let anomaly_after: Vec<_> = wakes_after
            .iter()
            .filter(|w| w.reason == tasks::WakeReason::Anomaly)
            .collect();
        assert_eq!(anomaly_after.len(), 1);
        assert_eq!(
            anomaly_after[0].count, 1,
            "second tick must not re-raise the same anomaly wake"
        );

        // Query RPC `team_health` (default = all managed agents, and filtered by manager).
        let rpc = rpc_core::Server::new(rt.clone());
        let all_report = rpc.team_health(None).await.unwrap();
        assert_eq!(all_report.window_ms, WINDOW_MS);
        assert!(all_report.generated_ms > 0);
        assert_eq!(all_report.agents.len(), 3, "eng-lead + looper + steady");

        let eng_report = rpc.team_health(Some("eng-lead".into())).await.unwrap();
        assert_eq!(eng_report.agents.len(), 2);
        let looper_row = eng_report
            .agents
            .iter()
            .find(|a| a.agent == "looper")
            .expect("looper row");
        let steady_row = eng_report
            .agents
            .iter()
            .find(|a| a.agent == "steady")
            .expect("steady row");
        assert_eq!(looper_row.manager, "eng-lead");
        assert_eq!(looper_row.spawns, 12);
        assert_eq!(looper_row.anomalies.len(), 1);
        assert_eq!(looper_row.anomalies[0].rule, AnomalyRule::Spawns);
        assert_eq!(looper_row.anomalies[0].value, 12);
        assert_eq!(looper_row.anomalies[0].threshold, 10);
        assert!(
            looper_row.anomalies[0]
                .sessions
                .contains(&looper_desk.to_string())
        );
        assert_eq!(steady_row.manager, "eng-lead");
        assert_eq!(steady_row.spawns, 2);
        assert!(steady_row.anomalies.is_empty());

        // Runtime tool `team_health(manager="eng-lead")` returns the same wire shape.
        let tool_out = TeamHealthTool
            .call(
                TeamHealthArgs {
                    manager: Some("eng-lead".into()),
                },
                tool_cx(&data, runtime::SessionId::new()),
            )
            .await
            .unwrap();
        assert!(!tool_out.is_error, "{}", tool_out.content);
        let tool_report: TeamHealthReport =
            serde_json::from_value(tool_out.structured.expect("structured dict")).unwrap();
        assert_eq!(tool_report.window_ms, WINDOW_MS);
        assert_eq!(tool_report.agents, eng_report.agents);

        rt.shutdown.cancel();
        roster_actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 4. `stale_doing`: a `doing` task owned by an agent with no progress note or event for >= 3h
///    triggers a `stale_doing` anomaly and wakes the manager once; a progress note clears it.
#[test]
fn stale_doing_wakes_manager_and_progress_note_clears_it() {
    with_engine_lock(async {
        use runtime::Plugin as _;
        let _guard = RegistryGuard::new(&[
            ROSTER_ACTOR,
            tasks::TASKS_ACTOR,
            tasks::activity::ACTIVITY_ACTOR,
        ]);
        let data = tmp("team-health-stale-doing");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("backend-b.md"),
            "---\ntitle: Backend B\nreports_to: eng-lead\n---\nBackend.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let tasks_actor = tasks::actor().expect("tasks up");

        let r = roster_on(rt.clone(), &data).await;
        let roster_actor = Roster::spawn(r);
        roster_actor.register(ROSTER_ACTOR).unwrap();

        let created = tasks_actor
            .ask(tasks::CreateTask {
                input: tasks::TaskCreate {
                    state: tasks::TaskState::Todo,
                    title: "Long-running job".into(),
                    brief: "Work on it".into(),
                    owner: tasks::Owner::Agent("backend-b".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: None,
                    attachments: vec![],
                    priority: None,
                    blockers: vec![],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                created_by: "user".into(),
                session: None,
            })
            .await
            .unwrap();
        let checkout_sid = runtime::SessionId::new().to_string();
        let checked = tasks_actor
            .ask(tasks::CheckoutTask {
                id: created.id.clone(),
                session: checkout_sid.clone(),
                actor: "agent:backend-b".into(),
            })
            .await
            .unwrap();
        let base_ms = checked
            .checkout
            .as_ref()
            .expect("checkout present")
            .progress_at_ms;
        let three_hours_ms = 3 * 60 * 60 * 1000;

        // At +2 hours: NOT stale yet.
        let t_fresh = base_ms + 2 * 60 * 60 * 1000;
        roster_actor.ask(CheckTeamHealthAt(t_fresh)).await.unwrap();
        let report_fresh = roster_actor
            .ask(TeamHealthQueryAt {
                manager: Some("eng-lead".into()),
                now_ms: t_fresh,
            })
            .await
            .unwrap();
        let row_fresh = &report_fresh.agents[0];
        assert!(row_fresh.stale_doing.is_empty());
        assert!(row_fresh.anomalies.is_empty());
        assert!(
            tasks_actor
                .ask(tasks::ListWakes)
                .await
                .unwrap()
                .iter()
                .all(|w| w.reason != tasks::WakeReason::Anomaly)
        );

        // At +3 hours + 1 minute: stale_doing breaches and wakes eng-lead once.
        let t_stale = base_ms + three_hours_ms + 60_000;
        roster_actor.ask(CheckTeamHealthAt(t_stale)).await.unwrap();
        let report_stale = roster_actor
            .ask(TeamHealthQueryAt {
                manager: Some("eng-lead".into()),
                now_ms: t_stale,
            })
            .await
            .unwrap();
        let row_stale = &report_stale.agents[0];
        assert_eq!(row_stale.stale_doing, vec![created.id.0.clone()]);
        assert_eq!(row_stale.anomalies.len(), 1);
        assert_eq!(row_stale.anomalies[0].rule, AnomalyRule::StaleDoing);
        assert_eq!(row_stale.anomalies[0].value, 1);
        assert_eq!(row_stale.anomalies[0].threshold, 1);
        assert_eq!(row_stale.anomalies[0].sessions, vec![checkout_sid.clone()]);

        let anomaly_wakes: Vec<_> = tasks_actor
            .ask(tasks::ListWakes)
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.reason == tasks::WakeReason::Anomaly)
            .collect();
        assert_eq!(anomaly_wakes.len(), 1);
        assert_eq!(anomaly_wakes[0].agent, "eng-lead");
        let body = anomaly_wakes[0].body.as_deref().unwrap();
        assert!(body.contains("stale_doing"), "{body}");
        assert!(body.contains("backend-b"), "{body}");
        assert!(body.contains(&created.id.0), "{body}");
        assert!(body.contains(&checkout_sid), "{body}");

        // Second tick 1 min later does NOT raise a second wake.
        roster_actor
            .ask(CheckTeamHealthAt(t_stale + 60_000))
            .await
            .unwrap();
        let anomaly_after: Vec<_> = tasks_actor
            .ask(tasks::ListWakes)
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.reason == tasks::WakeReason::Anomaly)
            .collect();
        assert_eq!(anomaly_after.len(), 1);
        assert_eq!(anomaly_after[0].count, 1);

        // Posting a progress note refreshes `progress_at_ms` + adds an event, clearing stale_doing at now_ms().
        tasks_actor
            .ask(tasks::CommentTask {
                id: created.id.clone(),
                text: "Still working, halfway done.".into(),
                progress: true,
                actor: "agent:backend-b".into(),
                session: Some(checkout_sid),
            })
            .await
            .unwrap();
        let report_cleared = roster_actor
            .ask(TeamHealthQueryAt {
                manager: Some("eng-lead".into()),
                now_ms: now_ms() + 1_000,
            })
            .await
            .unwrap();
        assert!(report_cleared.agents[0].stale_doing.is_empty());
        assert!(report_cleared.agents[0].anomalies.is_empty());

        rt.shutdown.cancel();
        roster_actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 5. Repeated identical tool calls: 8 consecutive calls with the same `(tool_name, args_hash)`
///    in one session trigger `repeated_calls` and wake the manager; different args or tool name
///    resets the streak, and separate sessions track streaks independently.
#[test]
fn repeated_identical_tool_calls_wakes_manager_and_different_call_resets_streak() {
    with_engine_lock(async {
        let data = tmp("team-health-repeated-calls");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("worker.md"),
            "---\ntitle: Worker\nreports_to: eng-lead\n---\nWorker.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let health = r.health.clone();
        let cfg = TeamHealthConfig::default();

        let s1 = runtime::SessionId::new();
        let s2 = runtime::SessionId::new();
        shared.set_desk("worker", s1);
        let h_a = agent::hash_json_value(&serde_json::json!({"path": "/tmp/a", "n": 1}));
        // Object key order independence:
        let h_a_reordered = agent::hash_json_value(&serde_json::json!({"n": 1, "path": "/tmp/a"}));
        assert_eq!(h_a, h_a_reordered);
        let h_b = agent::hash_json_value(&serde_json::json!({"path": "/tmp/b", "n": 1}));
        assert_ne!(h_a, h_b);

        let t0 = 10_000_000_u64;
        // 7 identical calls in s1 + 3 in s2 (descendant of s1) -> max streak is 7 (< 8).
        for i in 0..7 {
            health.record_tool_result_at(&shared, &cfg, s1, &[s1], "read_file", h_a, false, t0 + i);
        }
        for i in 0..3 {
            health.record_tool_result_at(
                &shared,
                &cfg,
                s2,
                &[s2, s1],
                "read_file",
                h_a,
                false,
                t0 + 10 + i,
            );
        }
        let wakes_7 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t0 + 20);
        assert!(
            wakes_7.is_empty(),
            "7 in a row must not trigger: {wakes_7:?}"
        );
        let snap_7 = health.snapshot_at(
            &shared,
            &cfg,
            Some("eng-lead"),
            &[],
            &HashMap::new(),
            t0 + 20,
        );
        assert_eq!(snap_7.agents[0].repeated_calls, 7);
        assert!(snap_7.agents[0].anomalies.is_empty());

        // 8th identical call in s1 -> breaches repeated_calls == 8 with session s1 only!
        health.record_tool_result_at(
            &shared,
            &cfg,
            s1,
            &[s1],
            "read_file",
            h_a_reordered,
            false,
            t0 + 25,
        );
        let wakes_8 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t0 + 30);
        assert_eq!(wakes_8.len(), 1);
        assert_eq!(wakes_8[0].manager, "eng-lead");
        assert_eq!(wakes_8[0].agent, "worker");
        assert_eq!(wakes_8[0].anomaly.rule, AnomalyRule::RepeatedCalls);
        assert_eq!(wakes_8[0].anomaly.value, 8);
        assert_eq!(wakes_8[0].anomaly.threshold, 8);
        assert_eq!(wakes_8[0].anomaly.sessions, vec![s1.to_string()]);

        // A call with different args in s1 resets s1's streak to 1 (s2 still at 3).
        health.record_tool_result_at(&shared, &cfg, s1, &[s1], "read_file", h_b, false, t0 + 40);
        let snap_reset = health.snapshot_at(
            &shared,
            &cfg,
            Some("eng-lead"),
            &[],
            &HashMap::new(),
            t0 + 45,
        );
        assert_eq!(snap_reset.agents[0].repeated_calls, 3);
        assert!(snap_reset.agents[0].anomalies.is_empty());

        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 6. Dedupe reset: once an `(agent, rule)` breaches, it wakes once and stays suppressed
///    until the counter stays below threshold for a full window (`WINDOW_MS`); a brief dip
///    under threshold does NOT reset dedupe, while staying below for a full window DOES.
#[test]
fn dedupe_resets_only_after_full_window_below_threshold() {
    with_engine_lock(async {
        let data = tmp("team-health-dedupe-reset");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("looper.md"),
            "---\ntitle: Looper\nreports_to: eng-lead\n---\nLooper.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let health = r.health.clone();
        let cfg = TeamHealthConfig::default();

        let desk = runtime::SessionId::new();
        shared.set_desk("looper", desk);

        let burst = |at_ms: u64| {
            for i in 0..10 {
                let child = runtime::SessionId::new();
                health.record_spawn_at(&shared, &cfg, desk, &[desk], Some(child), at_ms + i);
            }
        };

        let t0 = 100_000_000_u64;
        // 1. First breach -> 1 wake.
        burst(t0);
        let w1 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t0 + 100);
        assert_eq!(w1.len(), 1);
        assert_eq!(w1[0].anomaly.rule, AnomalyRule::Spawns);

        // 2. Second tick while still breaching -> 0 wakes.
        let w2 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t0 + 60_000);
        assert!(w2.is_empty());

        // 3. Old burst expires -> below threshold at t_below1.
        let t_below1 = t0 + WINDOW_MS + 1_000;
        let w3 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_below1);
        assert!(w3.is_empty());

        // 4. Only half a window below threshold, then breaches again -> MUST stay deduped (0 wakes).
        let t_half = t_below1 + WINDOW_MS / 2;
        burst(t_half);
        let w4 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_half + 100);
        assert!(
            w4.is_empty(),
            "re-breaching after less than a full window below threshold must stay deduped"
        );

        // 5. Second burst expires -> below threshold at t_below2.
        let t_below2 = t_half + WINDOW_MS + 1_000;
        assert!(
            health
                .evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_below2)
                .is_empty()
        );

        // 6. Full window passes while remaining below threshold -> dedupe resets!
        let t_reset = t_below2 + WINDOW_MS;
        assert!(
            health
                .evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_reset)
                .is_empty()
        );

        // 7. New breach after full-window reset -> wakes again!
        burst(t_reset + 10);
        let w5 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_reset + 100);
        assert_eq!(
            w5.len(),
            1,
            "breaching again after a full window below threshold must wake again"
        );
        assert_eq!(w5[0].anomaly.rule, AnomalyRule::Spawns);
        assert_eq!(w5[0].anomaly.since_ms, t_reset + 100);

        // 8. Also test direct jump across a full window below threshold without an intermediate tick.
        let t_below3 = t_reset + WINDOW_MS + 1_000;
        assert!(
            health
                .evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_below3)
                .is_empty()
        );
        let t_jump = t_below3 + WINDOW_MS + 500;
        burst(t_jump);
        let w6 = health.evaluate_at(&shared, &cfg, &[], &HashMap::new(), t_jump + 100);
        assert_eq!(w6.len(), 1, "direct jump past full below-window must wake");

        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 7. Verify remaining rules (`live_children`, `model_calls`, `tokens`, `tool_errors`),
///    custom `TeamHealthConfig` thresholds, disabled (`0`) thresholds, and exclusion of
///    `theuth` and pending proposals.
#[test]
fn counters_live_children_model_calls_tokens_tool_errors_and_custom_thresholds() {
    with_engine_lock(async {
        let data = tmp("team-health-all-rules");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("busy.md"),
            "---\ntitle: Busy\nreports_to: eng-lead\n---\nBusy.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("candidate.md"),
            "---\ntitle: Candidate\nreports_to: eng-lead\npaused: true\nproposed_by: agent:eng-lead\n---\nProposed.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let health = r.health.clone();

        let cfg = TeamHealthConfig {
            spawns: 0, // disabled
            live_children: 2,
            model_calls: 3,
            tokens: 5_000,
            tool_errors: 2,
            stale_doing: 1,
            repeated_calls: 8,
            stale_doing_secs: 3 * 60 * 60,
        };

        let desk = runtime::SessionId::new();
        let child1 = runtime::SessionId::new();
        let child2 = runtime::SessionId::new();
        shared.set_desk("busy", desk);

        let t0 = 50_000_000_u64;
        // 5 spawns (rule disabled via threshold = 0 -> must NOT raise anomaly).
        for i in 0..5 {
            health.record_spawn_at(&shared, &cfg, desk, &[desk], None, t0 + i);
        }
        // 3 model calls (threshold 3).
        for i in 0..3 {
            health.record_model_call_at(&shared, &cfg, child1, &[child1, desk], t0 + 10 + i);
        }
        // 6000 tokens (threshold 5000).
        health.record_tokens_at(&shared, &cfg, child1, &[child1, desk], 2_500, t0 + 20);
        health.record_tokens_at(&shared, &cfg, child2, &[child2, desk], 3_500, t0 + 21);
        // 2 tool errors with distinct args (threshold 2).
        health.record_tool_result_at(
            &shared,
            &cfg,
            child1,
            &[child1, desk],
            "shell",
            1,
            true,
            t0 + 30,
        );
        health.record_tool_result_at(
            &shared,
            &cfg,
            child2,
            &[child2, desk],
            "shell",
            2,
            true,
            t0 + 31,
        );
        // 2 live children (threshold 2).
        let live = vec![
            make_live(child1, desk, "c1", vec![child1, desk]),
            make_live(child2, desk, "c2", vec![child2, desk]),
        ];

        let wakes = health.evaluate_at(&shared, &cfg, &live, &HashMap::new(), t0 + 40);
        let rules: Vec<AnomalyRule> = wakes.iter().map(|w| w.anomaly.rule).collect();
        assert_eq!(
            rules,
            vec![
                AnomalyRule::LiveChildren,
                AnomalyRule::ModelCalls,
                AnomalyRule::Tokens,
                AnomalyRule::ToolErrors,
            ]
        );
        assert!(
            wakes
                .iter()
                .all(|w| w.manager == "eng-lead" && w.agent == "busy")
        );

        let snap = health.snapshot_at(&shared, &cfg, None, &live, &HashMap::new(), t0 + 40);
        // `theuth` and proposed `candidate` are excluded; only `busy` and `eng-lead` appear.
        let names: Vec<&str> = snap.agents.iter().map(|a| a.agent.as_str()).collect();
        assert_eq!(names, vec!["busy", "eng-lead"]);
        let busy = &snap.agents[0];
        assert_eq!(busy.spawns, 5);
        assert_eq!(busy.live_children, 2);
        assert_eq!(busy.model_calls, 3);
        assert_eq!(busy.tokens, 6_000);
        assert_eq!(busy.tool_errors, 2);
        assert_eq!(busy.anomalies.len(), 4);

        let _ = std::fs::remove_dir_all(&data);
    });
}

/// 8. Counter update through `RosterLimitGate` automatically notifies `Roster` and raises
///    one `anomaly` wake for the manager with no manual tick needed.
#[test]
fn gate_hook_auto_wakes_manager_on_threshold_crossing() {
    with_engine_lock(async {
        use runtime::Plugin as _;
        let _guard = RegistryGuard::new(&[
            ROSTER_ACTOR,
            tasks::TASKS_ACTOR,
            tasks::activity::ACTIVITY_ACTOR,
        ]);
        let data = tmp("team-health-gate-auto-wake");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("eng-lead.md"),
            "---\ntitle: Eng Lead\nreports_to: theuth\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("looper.md"),
            "---\ntitle: Looper\nreports_to: eng-lead\n---\nLooper.\n",
        )
        .unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let tasks_actor = tasks::actor().expect("tasks up");

        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let health = r.health.clone();
        let health_cfg = r.cfg.team_health.clone();
        let roster_actor = Roster::spawn(r);
        roster_actor.register(ROSTER_ACTOR).unwrap();

        let desk = runtime::SessionId::new();
        shared.set_desk("looper", desk);

        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone())
            .with_health(health.clone(), health_cfg);

        for _ in 0..10 {
            let d = agent::AgentLimitGate::check_spawn(&gate, desk, &[desk], &[]).await;
            assert!(matches!(d, agent::LimitDecision::Allow));
            agent::AgentLimitGate::record_spawned_child(&gate, &[desk], runtime::SessionId::new());
        }

        // Wait briefly for the spawned `CheckTeamHealth` notification to reach Roster -> Tasks.
        let mut found = None;
        for _ in 0..50 {
            let wakes = tasks_actor.ask(tasks::ListWakes).await.unwrap();
            if let Some(w) = wakes
                .into_iter()
                .find(|w| w.reason == tasks::WakeReason::Anomaly)
            {
                found = Some(w);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let w = found.expect("gate hook must raise anomaly wake automatically");
        assert_eq!(w.agent, "eng-lead");
        assert_eq!(w.count, 1);
        let body = w.body.as_deref().unwrap();
        assert!(body.contains("looper") && body.contains("spawns"), "{body}");

        rt.shutdown.cancel();
        roster_actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}
