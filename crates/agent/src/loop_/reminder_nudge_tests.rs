//! End-to-end pending-reminders `<nudge>` tests through a real [`Turn`] and the
//! live [`tools::Jobs`] actor against the fake provider of [`super::vision_fallback_tests`].

use serde_json::{Value, json};
use wiremock::{Request, Respond, ResponseTemplate};

use super::vision_fallback_tests::{Fake, Harness, body, sse, sse_tool_call, system};
use super::*;

const REMINDER_NUDGE_TAIL: &str = "Cancel any that no longer apply with cancel_reminder.";

/// Main-model script driven by tool results seen in the request.
struct Script {
    steps: Vec<Option<(&'static str, Value)>>,
}

impl Respond for Script {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = body(req);
        if !system(&b).contains("## Guidance") {
            return sse("ok", "stop", (10, 5));
        }
        let results = b["messages"]
            .as_array()
            .map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
        match self.steps.get(results).cloned().flatten() {
            Some((name, args)) => {
                sse_tool_call(&format!("call_{results}"), name, &args.to_string())
            }
            None => sse("done", "stop", (10, 5)),
        }
    }
}

fn jobs_actor() -> ActorRef<tools::Jobs> {
    ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
        .unwrap()
        .expect("tools::registry::start must start JOBS_ACTOR")
}

async fn arm_reminder(session: SessionId, seconds: u64, message: &str) -> String {
    jobs_actor()
        .ask(tools::SetReminder {
            session,
            message: message.to_owned(),
            seconds,
            activity: None,
        })
        .await
        .unwrap()
        .id
}

async fn cancel_reminder(session: SessionId, id: &str) {
    jobs_actor()
        .ask(tools::CancelReminder {
            session,
            id: id.to_owned(),
        })
        .await
        .unwrap();
}

async fn main_requests(h: &Harness) -> Vec<Value> {
    h.requests()
        .await
        .into_iter()
        .filter(|b| system(b).contains("## Guidance"))
        .collect()
}

fn reminder_nudges_in(req: &Value) -> Vec<String> {
    req["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .filter(|s| s.starts_with("<nudge>\n") && s.contains(REMINDER_NUDGE_TAIL))
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn reminder_nudge_turn_boundary_cadence_and_event_exclusion() {
    crate::with_test_registry(scenarios());
}

async fn scenarios() {
    let scratch = crate::test_dir("reminder-nudge-reg");
    let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    tools::registry::start(&reg_rt).await.unwrap();

    no_nudge_without_pending_reminders().await;
    turn_boundary_throttle_and_change_detection().await;
    mid_turn_every_n_tool_calls().await;
    nudge_never_leaks_into_speech_or_channel_events().await;
}

/// Never emits a reminder nudge when no reminders are pending.
async fn no_nudge_without_pending_reminders() {
    let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    let _state = turn.run(tid, vec![h.input("hello", false)]).await;
    h.drain().await;
    let reqs = main_requests(&h).await;
    assert_eq!(reqs.len(), 1);
    assert!(reminder_nudges_in(&reqs[0]).is_empty(), "{reqs:?}");
}

/// Fires at the turn boundary when a reminder is pending, throttles on the
/// immediately following turn when unchanged, re-fires when the pending set
/// changes, and stops once all reminders are cancelled.
async fn turn_boundary_throttle_and_change_detection() {
    let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
    let cfg = AgentConfig {
        auto_title: false,
        suggestions: false,
        ..AgentConfig::default()
    };
    let (turn1, tid1) = h
        .turn_with("openai/textonly", CancellationToken::new(), cfg)
        .await;
    let shared = turn1.shared.clone();

    // Arm r1 before Turn 1: Turn 1 round 0 must nudge.
    let r1 = arm_reminder(h.id, 600, "check gate j1191").await;
    let state = turn1.run(tid1, vec![h.input("turn 1", false)]).await;
    h.drain().await;
    let reqs = main_requests(&h).await;
    assert_eq!(reqs.len(), 1);
    let nudges1 = reminder_nudges_in(&reqs[0]);
    assert_eq!(nudges1.len(), 1, "{nudges1:?}");
    assert!(nudges1[0].contains("1 reminder pending: r1"), "{nudges1:?}");
    assert!(nudges1[0].contains("check gate j1191"), "{nudges1:?}");

    // Turn 2 with unchanged pending set [r1]: throttled (cumulative nudges stays 1).
    let tid2 = TurnId::new();
    let turn2 = Turn::new(shared.clone(), Some(tid2), CancellationToken::new(), state);
    let state = turn2.run(tid2, vec![h.input("turn 2", false)]).await;
    h.drain().await;
    let reqs = main_requests(&h).await;
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reminder_nudges_in(&reqs[1]).len(),
        1,
        "unchanged consecutive turn must not repeat the nudge"
    );

    // Arm r2 -> pending set changed -> Turn 3 nudges with both r1 and r2.
    let r2 = arm_reminder(h.id, 1200, "ping release").await;
    let tid3 = TurnId::new();
    let turn3 = Turn::new(shared.clone(), Some(tid3), CancellationToken::new(), state);
    let state = turn3.run(tid3, vec![h.input("turn 3", false)]).await;
    h.drain().await;
    let reqs = main_requests(&h).await;
    assert_eq!(reqs.len(), 3);
    let nudges3 = reminder_nudges_in(&reqs[2]);
    assert_eq!(nudges3.len(), 2, "changed pending set must re-nudge");
    assert!(
        nudges3[1].contains("2 reminders pending:")
            && nudges3[1].contains(&r1)
            && nudges3[1].contains(&r2),
        "{nudges3:?}"
    );

    // Cancel both reminders -> Turn 4 emits no new nudge and clears fingerprint.
    cancel_reminder(h.id, &r1).await;
    cancel_reminder(h.id, &r2).await;
    let tid4 = TurnId::new();
    let turn4 = Turn::new(shared.clone(), Some(tid4), CancellationToken::new(), state);
    let state = turn4.run(tid4, vec![h.input("turn 4", false)]).await;
    h.drain().await;
    let reqs = main_requests(&h).await;
    assert_eq!(reqs.len(), 4);
    assert_eq!(
        reminder_nudges_in(&reqs[3]).len(),
        2,
        "no nudge once pending reminders are cleared"
    );
    assert_eq!(state.reminder_nudge.last_fingerprint, None);
}

/// Mid-turn cadence: with `status_every = 3` and a pending reminder, nudges at
/// round 0 (turn boundary), stays silent across rounds 1–2, and fires again at
/// round 3 after 3 tool calls.
async fn mid_turn_every_n_tool_calls() {
    let other = || Some(("nope_tool", json!({})));
    let steps = vec![other(), other(), other(), other(), None];
    let mut h = Harness::new(Script { steps }).await;
    let r1 = arm_reminder(h.id, 600, "check build").await;

    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    *turn.shared.toolset.write() = Some(Toolset {
        tools: vec![],
        prompts: vec![],
        runtime: false,
        hint_limit: Some(0),
        status_every: Some(3),
    });
    turn.run(tid, vec![h.input("go", false)]).await;
    h.drain().await;
    cancel_reminder(h.id, &r1).await;

    let counts: Vec<usize> = main_requests(&h)
        .await
        .iter()
        .map(|b| reminder_nudges_in(b).len())
        .collect();
    // r0: nudge (#1); r1 (1 call): no; r2 (2 calls): no; r3 (3 calls): nudge (#2); r4 (1 call): no.
    assert_eq!(counts, vec![1, 1, 1, 2, 2]);
}

/// The reminder nudge goes only into the model's context via `Turn::note`: it
/// emits no `TextDelta` or other event that Talk/TTS or Slack/Signal/Telegram
/// channels would speak or post.
async fn nudge_never_leaks_into_speech_or_channel_events() {
    let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
    let r1 = arm_reminder(h.id, 600, "secret reminder preview").await;

    let cfg = AgentConfig {
        auto_title: false,
        suggestions: false,
        ..AgentConfig::default()
    };
    let (turn, tid) = h
        .turn_with("openai/textonly", CancellationToken::new(), cfg)
        .await;
    turn.run(tid, vec![h.input("hello", false)]).await;
    let events = h.drain().await;
    cancel_reminder(h.id, &r1).await;

    // Confirm the nudge WAS injected into the model's request.
    let reqs = main_requests(&h).await;
    assert_eq!(reminder_nudges_in(&reqs[0]).len(), 1);

    // Confirm NO emitted AgentEvent carries the nudge text (Talk & channels only
    // read AgentEvent streams, notably TextDelta / TurnStarted / TurnFinished).
    for ev in &events {
        let serialized = serde_json::to_string(ev).unwrap();
        assert!(
            !serialized.contains(REMINDER_NUDGE_TAIL)
                && !serialized.contains("secret reminder preview")
                && !serialized.contains("<nudge>"),
            "nudge must never appear in emitted AgentEvent: {ev:?}"
        );
    }
}
