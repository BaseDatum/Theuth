//! Part 2 behavioral guardrail detector tests (flag-only, NEVER auto-kill or pause):
//! - Pacer fixture fires exactly once (a second pass does not add a second item).
//! - Real worker (read_file/shell calls, or replies >= 10 words, or non-consecutive) does not fire.
//! - Spawn loop: 6 near-identical spawns in one hour fire once (including digit/whitespace
//!   normalisation, 200-char prefix match, and >= 0.9 token-set Jaccard).
//! - Spawn loop: 6 different briefs do not fire.
//! - Spawn loop: 5 near-identical spawns do not fire (and spawns older than 1h roll out).

use super::*;
use crate::guardrail::{GuardrailAlert, GuardrailKind};

fn py_sleep(code: &str) -> agent::TurnToolCall {
    agent::TurnToolCall {
        name: "python".into(),
        code: Some(code.into()),
        inner_calls: Vec::new(),
    }
}

fn py_inner(inner: &[&str]) -> agent::TurnToolCall {
    agent::TurnToolCall {
        name: "python".into(),
        code: Some("await tool()".into()),
        inner_calls: inner.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn direct_tool(name: &str) -> agent::TurnToolCall {
    agent::TurnToolCall {
        name: name.into(),
        code: None,
        inner_calls: Vec::new(),
    }
}

/// Pacer fixture fires exactly once (second pass does not add a second Attention item),
/// raises one owner Attention item with turn count + sample reply, and NEVER pauses or stops.
#[test]
fn pacer_fixture_fires_exactly_once_and_does_not_pause() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR, attention::ATTENTION_ACTOR]);
        let data = tmp("guardrail-pacer-once");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let att_store = crate::store::Store::open(&data.join("attention.sqlite"))
            .await
            .unwrap();
        let att = attention::Attention::start(&rt, &att_store).await.unwrap();

        let desk = runtime::SessionId::new();
        let sub = runtime::SessionId::new();
        shared.set_desk("ops", desk);
        let lineage = [sub, desk];
        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());

        // Turn 1: python asyncio.sleep + short reply ("ok").
        agent::AgentLimitGate::record_completed_turn(
            &gate,
            sub,
            &lineage,
            true,
            &[py_sleep("import asyncio\nawait asyncio.sleep(60)")],
            "ok",
        );
        // Turn 2: python cell whose only await is remind_me_in + short reply.
        agent::AgentLimitGate::record_completed_turn(
            &gate,
            sub,
            &lineage,
            true,
            &[py_inner(&["remind_me_in"])],
            "waiting",
        );
        assert!(
            actor.ask(ListGuardrailAlerts).await.unwrap().is_empty(),
            "2 turns must not fire pacer (threshold N=3)"
        );

        // Turn 3: no tool at all + short reply ("ok") -> triggers pacer alert.
        agent::AgentLimitGate::record_completed_turn(&gate, sub, &lineage, true, &[], "ok");

        let alerts = actor.ask(ListGuardrailAlerts).await.unwrap();
        assert_eq!(alerts.len(), 1, "pacer must fire on 3rd consecutive turn");
        let expected_id = GuardrailAlert::attention_id(GuardrailKind::Pacer, sub);
        assert_eq!(alerts[0].id, expected_id);
        assert_eq!(alerts[0].agent.as_deref(), Some("ops"));
        assert!(
            alerts[0].title.contains("3") && alerts[0].detail.contains("ok"),
            "evidence must include turn count and sample reply: {:?}",
            alerts[0]
        );

        // Attention actor surfaces the exact single owner Attention item.
        let items = att.ask(attention::ForceRecheck).await.unwrap();
        let matching: Vec<_> = items.iter().filter(|i| i.id == expected_id).collect();
        assert_eq!(
            matching.len(),
            1,
            "Attention must contain exactly one pacer item: {items:?}"
        );
        assert!(
            matching[0].detail.as_deref().unwrap_or("").contains("ok"),
            "Attention detail must carry sample reply: {:?}",
            matching[0]
        );
        let base_reason = matching[0]
            .reasons
            .iter()
            .find(|r| r.signal == attention::AttentionSignal::Base)
            .expect("pacer Attention item must have a base reason");
        assert_eq!(base_reason.text, "pacer pattern");
        assert!(!base_reason.text.contains("budget"));

        // Second pass (3 more pacer turns) MUST NOT add a second alert or Attention item.
        for _ in 0..3 {
            agent::AgentLimitGate::record_completed_turn(
                &gate,
                sub,
                &lineage,
                true,
                &[py_sleep("await asyncio.sleep(30)")],
                "ok",
            );
        }
        assert_eq!(
            actor.ask(ListGuardrailAlerts).await.unwrap().len(),
            1,
            "second pass must not duplicate pacer alert"
        );
        let items2 = att.ask(attention::ForceRecheck).await.unwrap();
        assert_eq!(
            items2.iter().filter(|i| i.id == expected_id).count(),
            1,
            "second pass must not add a second Attention item"
        );

        // Flag-only: agent MUST NOT be paused.
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "pacer detector must never pause the agent"
        );

        att.kill();
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// A real worker (turns with read_file/shell calls, or replies >= 10 words, or
/// non-consecutive pacer turns, or a non-subagent root) does not fire.
#[test]
fn real_worker_does_not_fire_pacer() {
    let shared = desk::Shared::default();
    let tracker = crate::guardrail::GuardrailTracker::default();
    let desk = runtime::SessionId::new();
    shared.set_desk("ops", desk);
    let t0 = 1_700_000_000_000u64;

    // Worker A: calls read_file and shell (direct and inside python) with short "ok" replies.
    let worker_a = runtime::SessionId::new();
    assert!(
        tracker
            .record_completed_turn_at(
                &shared,
                worker_a,
                &[worker_a, desk],
                true,
                &[direct_tool("read_file")],
                "ok",
                t0,
            )
            .is_none()
    );
    assert!(
        tracker
            .record_completed_turn_at(
                &shared,
                worker_a,
                &[worker_a, desk],
                true,
                &[direct_tool("shell")],
                "ok",
                t0 + 1_000,
            )
            .is_none()
    );
    assert!(
        tracker
            .record_completed_turn_at(
                &shared,
                worker_a,
                &[worker_a, desk],
                true,
                &[py_inner(&["remind_me_in", "read_file"])],
                "ok",
                t0 + 2_000,
            )
            .is_none()
    );

    // Worker B: no tools / sleep only, but replies have >= 10 words.
    let worker_b = runtime::SessionId::new();
    let long_reply = "I reviewed the build output and confirmed all ten unit tests passed cleanly";
    assert!(long_reply.split_whitespace().count() >= 10);
    for i in 0..4 {
        assert!(
            tracker
                .record_completed_turn_at(
                    &shared,
                    worker_b,
                    &[worker_b, desk],
                    true,
                    &[py_sleep("await asyncio.sleep(5)")],
                    long_reply,
                    t0 + i * 1_000,
                )
                .is_none()
        );
    }

    // Worker C: 2 pacer turns, then 1 real shell turn, then 2 pacer turns (never 3 in a row).
    let worker_c = runtime::SessionId::new();
    let turns = [
        (vec![], "ok"),
        (vec![py_sleep("await asyncio.sleep(10)")], "ok"),
        (vec![direct_tool("shell")], "done"),
        (vec![], "ok"),
        (vec![py_inner(&["remind_me_in"])], "ok"),
    ];
    for (idx, (tools, reply)) in turns.iter().enumerate() {
        assert!(
            tracker
                .record_completed_turn_at(
                    &shared,
                    worker_c,
                    &[worker_c, desk],
                    true,
                    tools,
                    reply,
                    t0 + (idx as u64) * 1_000,
                )
                .is_none()
        );
    }

    // Non-subagent root session with 3 short no-tool turns must not fire pacer.
    for i in 0..3 {
        assert!(
            tracker
                .record_completed_turn_at(&shared, desk, &[desk], false, &[], "ok", t0 + i * 1_000)
                .is_none()
        );
    }

    assert!(
        tracker.alerts().is_empty(),
        "real workers and non-subagents must not trigger pacer alerts: {:?}",
        tracker.alerts()
    );
}

/// Spawn loop: 6 near-identical spawns within one hour fire EXACTLY ONCE (deduped across
/// further spawns), surface one Attention item with brief prefix + count, and never pause.
#[test]
fn spawn_loop_six_near_identical_spawns_fires_once() {
    with_engine_lock(async {
        let _guard = RegistryGuard::new(&[ROSTER_ACTOR, attention::ATTENTION_ACTOR]);
        let data = tmp("guardrail-spawn-loop-once");
        let dir = data.join(file::DIR);
        std::fs::write(dir.join("ops.md"), "---\ntitle: Ops\n---\nYou run ops.\n").unwrap();

        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let limits = r.limits.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();

        let att_store = crate::store::Store::open(&data.join("attention.sqlite"))
            .await
            .unwrap();
        let att = attention::Attention::start(&rt, &att_store).await.unwrap();

        let desk = runtime::SessionId::new();
        shared.set_desk("ops", desk);
        let gate = crate::limits::RosterLimitGate::new(shared.clone(), limits.clone());

        // 5 near-identical spawns (varying digits and whitespace) do not fire yet.
        for i in 1..=5 {
            let brief = format!("Poll   CI status for shard {i} and report ok");
            agent::AgentLimitGate::record_spawn_brief(&gate, desk, &[desk], &brief);
        }
        assert!(
            actor.ask(ListGuardrailAlerts).await.unwrap().is_empty(),
            "5 near-identical spawns must not trigger spawn loop"
        );

        // 6th near-identical spawn fires once.
        agent::AgentLimitGate::record_spawn_brief(
            &gate,
            desk,
            &[desk],
            "Poll CI status for shard 6 and report ok",
        );
        let expected_id = GuardrailAlert::attention_id(GuardrailKind::SpawnLoop, desk);
        let alerts = actor.ask(ListGuardrailAlerts).await.unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].id, expected_id);
        assert_eq!(alerts[0].agent.as_deref(), Some("ops"));
        assert!(
            alerts[0].title.contains("6") && alerts[0].detail.contains("Poll CI status"),
            "evidence must include spawn count and brief prefix: {:?}",
            alerts[0]
        );

        // 7th and 8th near-identical spawns must NOT add a second Attention item.
        for i in 7..=8 {
            let brief = format!("Poll CI status for shard {i} and report ok");
            agent::AgentLimitGate::record_spawn_brief(&gate, desk, &[desk], &brief);
        }
        let items = att.ask(attention::ForceRecheck).await.unwrap();
        let matching: Vec<_> = items.iter().filter(|i| i.id == expected_id).collect();
        assert_eq!(
            matching.len(),
            1,
            "Attention must contain exactly one spawn-loop item: {items:?}"
        );
        let base_reason = matching[0]
            .reasons
            .iter()
            .find(|r| r.signal == attention::AttentionSignal::Base)
            .expect("spawn-loop Attention item must have a base reason");
        assert_eq!(base_reason.text, "spawn loop");
        assert!(!base_reason.text.contains("budget"));
        assert!(
            !actor.ask(GetAgent("ops".into())).await.unwrap().paused,
            "spawn loop detector must never pause the agent"
        );

        // Also verify both similarity branches independently on fresh parents:
        // (a) first 200 chars match with distinct tails beyond 200 chars;
        // (b) different headers before char 200, but token-set Jaccard >= 0.9.
        let p_prefix = runtime::SessionId::new();
        let common_210 =
            "inspect the deployment pipeline logs carefully and check every step ".repeat(4);
        assert!(common_210.len() > 200);
        for i in 1..=6 {
            let brief = format!("{common_210} unique_tail_alpha_{i} extra_{}", "z".repeat(i));
            let res = limits.guardrails().record_spawn_brief_at(
                &shared,
                p_prefix,
                &[p_prefix],
                &brief,
                1_700_000_000_000 + (i as u64) * 1_000,
            );
            assert_eq!(res.is_some(), i == 6, "prefix match at i={i}");
        }

        let p_jaccard = runtime::SessionId::new();
        let body = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango";
        // Vary one token out of 21 tokens: Jaccard = 20 / 22 = 0.909 >= 0.9 (first 200 chars differ).
        for (idx, tag) in ["aa", "bb", "cc", "dd", "ee", "ff"].iter().enumerate() {
            let brief = format!("{tag} {body}");
            let res = limits.guardrails().record_spawn_brief_at(
                &shared,
                p_jaccard,
                &[p_jaccard],
                &brief,
                1_700_000_000_000 + (idx as u64) * 1_000,
            );
            assert_eq!(res.is_some(), idx == 5, "jaccard >= 0.9 match at idx={idx}");
        }

        att.kill();
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    });
}

/// Spawn loop: 6 genuinely different briefs in one hour do not fire.
#[test]
fn spawn_loop_six_different_briefs_does_not_fire() {
    let shared = desk::Shared::default();
    let tracker = crate::guardrail::GuardrailTracker::default();
    let parent = runtime::SessionId::new();
    let t0 = 1_700_000_000_000u64;
    let briefs = [
        "Audit SQL migrations for missing foreign key indexes",
        "Benchmark markdown renderer throughput on large tables",
        "Refactor websocket reconnect backoff timer in client",
        "Draft release notes covering desktop tray improvements",
        "Investigate flaky TLS handshake timeout on Linux runners",
        "Add unit tests for calendar timezone DST transitions",
    ];
    for (idx, brief) in briefs.iter().enumerate() {
        assert!(
            tracker
                .record_spawn_brief_at(&shared, parent, &[parent], brief, t0 + (idx as u64) * 1_000)
                .is_none(),
            "different brief #{idx} must not trigger spawn loop"
        );
    }
    assert!(tracker.alerts().is_empty());
}

/// Spawn loop: 5 near-identical spawns in one hour do not fire, and entries older
/// than one hour roll out of the window.
#[test]
fn spawn_loop_five_near_identical_spawns_does_not_fire() {
    let shared = desk::Shared::default();
    let tracker = crate::guardrail::GuardrailTracker::default();
    let parent = runtime::SessionId::new();
    let t0 = 1_700_000_000_000u64;
    for i in 1..=5 {
        let brief = format!("Check build queue worker {i} and confirm green");
        assert!(
            tracker
                .record_spawn_brief_at(&shared, parent, &[parent], &brief, t0 + (i as u64) * 1_000)
                .is_none(),
            "5 near-identical spawns must not trigger spawn loop"
        );
    }
    assert!(tracker.alerts().is_empty());

    // A 6th identical spawn > 1 hour later rolls the first 5 out of the window -> still no fire.
    assert!(
        tracker
            .record_spawn_brief_at(
                &shared,
                parent,
                &[parent],
                "Check build queue worker 6 and confirm green",
                t0 + crate::limits::WINDOW_MS + 60_000,
            )
            .is_none(),
        "spawns older than 60m must expire from the rolling window"
    );
    assert!(tracker.alerts().is_empty());
}
