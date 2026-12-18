//! 70 COMPACT-QUEUE: input arriving while a compaction runs is queued, never
//! cancels it, and opens the next turn in arrival order once the summary
//! commits; a failed or interrupted compaction rolls back to the
//! pre-compaction transcript and leaves the queue intact. Driven through the
//! real [`Session`] actor (`UserInput` / `CompactNow` / `CancelTurn` /
//! `TurnDone`) against the fake provider of [`super::vision_fallback_tests`].
//! One tokio test: the tool registry is a process-global actor bound to the
//! runtime that spawned it.

use std::time::Duration;

use kameo::actor::Spawn as _;

use super::vision_fallback_tests::{Fake, Harness, system, texts};
use super::*;

/// How long the fake holds the summariser: long enough for two inputs to
/// land mid-compaction, short enough for the 10 s event timeout.
const HOLD: Duration = Duration::from_secs(2);

const JOB: &str =
    "<job_result id=\"j1\" command=\"make\" exit=\"0\" secs=\"3\">\nok\n</job_result>";
const HUMAN: &str = "And then do this.";

fn user_input(id: Option<InputId>, text: &str) -> UserInput {
    UserInput {
        channel: None,
        id,
        text: text.into(),
        files: Vec::new(),
        ticket: None,
        scope: None,
        defer: false,
        origin: None,
    }
}

fn turn_texts(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnStarted { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn count(events: &[AgentEvent], f: impl Fn(&AgentEvent) -> bool) -> usize {
    events.iter().filter(|e| f(e)).count()
}

fn stop_reasons(events: &[AgentEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnFinished { stop_reason, .. } => Some(stop_reason.as_str()),
            _ => None,
        })
        .collect()
}

/// A session actor with two settled turns of history (something to fold).
async fn seeded(fake: Fake) -> (Harness, ActorRef<Session>) {
    let mut h = Harness::new(fake).await;
    let actor = h.actor("openai/textonly").await;
    for text in ["First question.", "Second question."] {
        actor.tell(user_input(None, text)).await.unwrap();
        h.drain().await;
    }
    (h, actor)
}

/// Start a manual compaction off the mailbox and return once `Compacting` fired.
async fn compacting(
    h: &mut Harness,
    actor: &ActorRef<Session>,
) -> tokio::task::JoinHandle<Result<u32, String>> {
    let a = actor.clone();
    let task = tokio::spawn(async move {
        a.ask(CompactNow {
            style: Some(CompactStyle::Summary),
            head: None,
        })
        .await
        .map_err(|e| e.to_string())
    });
    h.drain_until(|e| matches!(e, AgentEvent::Compacting { .. }))
        .await;
    assert!(actor.ask(IsRunning).await.unwrap(), "busy while compacting");
    task
}

/// A job result and an identified human message land mid-compaction.
async fn two_inputs(actor: &ActorRef<Session>) -> InputId {
    actor.tell(user_input(None, JOB)).await.unwrap();
    let human = InputId::new();
    actor.tell(user_input(Some(human), HUMAN)).await.unwrap();
    human
}

/// Both inputs opened exactly one turn, in arrival order, delivered once.
fn assert_one_turn_in_order(events: &[AgentEvent], human: InputId) {
    assert_eq!(
        count(
            events,
            |e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == human)
        ),
        1,
        "the human message shows as queued while the compaction runs"
    );
    assert_eq!(
        count(
            events,
            |e| matches!(e, AgentEvent::InputInjected { id, .. } if *id == human)
        ),
        1,
        "delivered exactly once"
    );
    let texts = turn_texts(events);
    assert_eq!(texts.len(), 1, "one turn for both inputs: {texts:?}");
    assert_eq!(texts[0], format!("{JOB}\n{HUMAN}"));
}

#[test]
fn input_during_compaction_queues_and_never_cancels_it() {
    crate::with_test_registry(scenarios());
}

async fn scenarios() {
    let scratch = crate::test_dir("compact-queue-reg");
    let reg_dir = scratch.path().to_path_buf();
    let reg_rt = Runtime::new(figment::Figment::new(), reg_dir.clone());
    tools::registry::start(&reg_rt).await.unwrap();

    manual_compaction_commits_then_the_queue_opens_a_turn().await;
    auto_compaction_mid_turn_commits_and_the_queue_follows().await;
    failed_compaction_rolls_back_and_keeps_the_queue().await;
    interrupted_compaction_rolls_back_and_keeps_the_queue().await;
    hold_queue_stop_during_compaction_holds_the_queue().await;
    session_head_forces_a_text_summary_without_a_model_call().await;
}

/// `/compact` mini-turn: the inputs wait, the epoch commits, one turn follows.
async fn manual_compaction_commits_then_the_queue_opens_a_turn() {
    let (mut h, actor) = seeded(Fake::compact_held(HOLD)).await;
    let task = compacting(&mut h, &actor).await;
    let human = two_inputs(&actor).await;

    let events = h
        .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    assert_eq!(task.await.unwrap(), Ok(1), "compaction committed epoch 1");
    assert_eq!(
        count(&events, |e| matches!(e, AgentEvent::Compacted { .. })),
        1
    );
    assert_eq!(count(&events, |e| matches!(e, AgentEvent::Error { .. })), 0);
    assert_one_turn_in_order(&events, human);
    assert!(actor.ask(QueuedInputs).await.unwrap().is_empty());

    let (epoch, head, history) = h.store.frame(h.id).await.unwrap();
    assert_eq!(epoch, 1);
    assert!(head.is_some());
    let texts: Vec<String> = history.iter().map(|(_, m)| text_of(&m.content)).collect();
    assert!(
        texts.iter().any(|t| t.contains("<job_result")),
        "the job result is in the new epoch's tail: {texts:?}"
    );
}

/// Auto-compaction inside a running turn (07 §8.1): the inputs steer-queue
/// behind the summariser, the turn finishes normally, then they open a turn.
async fn auto_compaction_mid_turn_commits_and_the_queue_follows() {
    let (mut h, actor) = seeded(Fake::compact_held(HOLD)).await;
    // Trigger at the next call: a one-token threshold — raised to
    // `fixed + MIN_HEADROOM` (81 COMPACT-FLOOR), so the input is big enough
    // to project past it.
    actor
        .tell(SetCompactionOverride(CompactionOverride {
            at_tokens: Some(1),
            hint: None,
            head: None,
        }))
        .await
        .unwrap();
    let big = format!(
        "Third question, which compacts first. {}",
        "x".repeat(4 * compact::MIN_HEADROOM as usize + 4_000)
    );
    actor.tell(user_input(None, &big)).await.unwrap();
    h.drain_until(|e| matches!(e, AgentEvent::Compacting { .. }))
        .await;
    // Back to the configured threshold so the queued turn does not compact again.
    actor
        .tell(SetCompactionOverride(CompactionOverride::default()))
        .await
        .unwrap();
    let human = two_inputs(&actor).await;

    // `InputQueued` fires during the compacting turn; the injection and the
    // turn the inputs open come after it, so both drains are read together.
    let mut events = h.drain().await;
    assert_eq!(
        count(&events, |e| matches!(e, AgentEvent::Compacted { .. })),
        1
    );
    assert_eq!(count(&events, |e| matches!(e, AgentEvent::Error { .. })), 0);
    assert_eq!(
        stop_reasons(&events),
        ["stop"],
        "the compacting turn finishes normally"
    );
    // No tool round in this turn, so the inputs open the next one.
    events.extend(h.drain().await);
    assert_eq!(stop_reasons(&events), ["stop", "stop"]);
    let events: Vec<AgentEvent> = events
        .into_iter()
        .filter(|e| !matches!(e, AgentEvent::TurnStarted { text, .. } if text.starts_with("Third")))
        .collect();
    assert_one_turn_in_order(&events, human);
    assert_eq!(h.store.frame(h.id).await.unwrap().0, 1);
}

/// A summariser refusal: `Err`, nothing persisted, epoch unchanged, and the
/// queued inputs open their turn as if the compaction never ran.
async fn failed_compaction_rolls_back_and_keeps_the_queue() {
    let (mut h, actor) = seeded(Fake::compact_refused()).await;
    let before = h.store.frame(h.id).await.unwrap();
    let task = compacting(&mut h, &actor).await;
    let human = two_inputs(&actor).await;

    let events = h
        .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    let err = task.await.unwrap().unwrap_err();
    assert!(err.starts_with("summariser:"), "{err}");
    assert_eq!(
        count(&events, |e| matches!(e, AgentEvent::Compacted { .. })),
        0
    );
    assert_one_turn_in_order(&events, human);

    let after = h.store.frame(h.id).await.unwrap();
    assert_eq!(after.0, 0, "no epoch row");
    assert!(after.1.is_none(), "no head");
    let seqs = |f: &(u32, Option<ChatMessage>, Vec<(i64, ChatMessage)>)| {
        f.2.iter().map(|(s, _)| *s).collect::<Vec<_>>()
    };
    assert_eq!(
        &seqs(&after)[..before.2.len()],
        &seqs(&before)[..],
        "the pre-compaction transcript is intact; the queued turn appends after it"
    );
}

/// An explicit interrupt during compaction: the summariser call is cancelled,
/// nothing is persisted, and the queued inputs still open their turn.
async fn interrupted_compaction_rolls_back_and_keeps_the_queue() {
    let (mut h, actor) = seeded(Fake::compact_held(HOLD)).await;
    let task = compacting(&mut h, &actor).await;
    let human = two_inputs(&actor).await;
    actor
        .tell(CancelTurn {
            keep: None,
            drain_queue: false,
            hold_queue: false,
        })
        .await
        .unwrap();

    let events = h
        .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    let err = task.await.unwrap().unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(
        count(&events, |e| matches!(e, AgentEvent::Compacted { .. })),
        0
    );
    assert_one_turn_in_order(&events, human);
    assert_eq!(
        stop_reasons(&events),
        ["stop"],
        "the cancel hit the compaction, not the queued turn"
    );

    let (epoch, head, _) = h.store.frame(h.id).await.unwrap();
    assert_eq!(epoch, 0);
    assert!(head.is_none());
}

/// A Stop with the opt-in `hold_queue` during a compaction is honoured: the cancel hits the
/// compaction exactly as above (rolled back, epoch and history untouched), and the identified
/// inputs that queued meanwhile stay queued, listed `held`, with no turn started — until
/// released, when they open their turn as if the compaction never ran. Safe because the held
/// inputs leave the steer queue at the Stop: the compaction's handback (`TurnDone`) drains
/// only what is still there. Without the flag (every test above) the queue drains as ever.
async fn hold_queue_stop_during_compaction_holds_the_queue() {
    let (mut h, actor) = seeded(Fake::compact_held(HOLD)).await;
    let task = compacting(&mut h, &actor).await;
    let ids = [InputId::new(), InputId::new()];
    for (id, text) in ids.iter().zip(["First held.", "Second held."]) {
        actor.tell(user_input(Some(*id), text)).await.unwrap();
    }
    actor
        .tell(CancelTurn {
            keep: None,
            drain_queue: false,
            hold_queue: true,
        })
        .await
        .unwrap();

    let events = h
        .drain_until(
            |e| matches!(e, AgentEvent::ContextChanged { reason, .. } if reason == "settled"),
        )
        .await;
    let err = task.await.unwrap().unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(
        count(&events, |e| matches!(e, AgentEvent::Compacted { .. })),
        0
    );
    assert!(
        turn_texts(&events).is_empty(),
        "held inputs open no turn: {events:#?}"
    );
    let listed = actor.ask(QueuedInputs).await.unwrap();
    assert_eq!(
        listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
        [(ids[0], true), (ids[1], true)]
    );
    let (epoch, head, _) = h.store.frame(h.id).await.unwrap();
    assert_eq!(epoch, 0);
    assert!(head.is_none());

    assert_eq!(actor.ask(ReleaseHeld::default()).await.unwrap(), ids);
    let events = h
        .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    assert_eq!(turn_texts(&events), ["First held.\nSecond held."]);
    assert!(actor.ask(QueuedInputs).await.unwrap().is_empty());
}

/// `meetings/02-live.md` §0.2 (b): a session head (`SetCompaction{head}`)
/// makes an auto compaction a Summary over that body whatever the configured
/// style — `snap` on a vision model rasterises nothing and the summariser
/// (which here would refuse) is never called; the body lands in the frame
/// head and in `epoch_1.summary.md`.
async fn session_head_forces_a_text_summary_without_a_model_call() {
    const HEAD: &str = "# Meeting: standup\nLive topics: none.";
    let mut h = Harness::new(Fake::compact_refused()).await;
    let actor = h.actor_styled("openai/eyes", CompactStyle::Snap).await;
    for text in ["First question.", "Second question."] {
        actor.tell(user_input(None, text)).await.unwrap();
        h.drain().await;
    }
    actor
        .tell(SetCompactionOverride(CompactionOverride {
            at_tokens: Some(1),
            hint: None,
            head: Some(HEAD.into()),
        }))
        .await
        .unwrap();
    // The one-token override is raised to `fixed + MIN_HEADROOM` (81
    // COMPACT-FLOOR); the input must project past it to compact at all.
    let big = format!(
        "Third question, which compacts first. {}",
        "x".repeat(4 * compact::MIN_HEADROOM as usize + 4_000)
    );
    actor.tell(user_input(None, &big)).await.unwrap();
    let events = h.drain().await;

    let styles: Vec<CompactStyle> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Compacted { style, .. } => Some(*style),
            _ => None,
        })
        .collect();
    assert_eq!(styles, [CompactStyle::Summary]);
    assert_eq!(count(&events, |e| matches!(e, AgentEvent::Error { .. })), 0);
    assert_eq!(stop_reasons(&events), ["stop"]);
    // No summariser, no vision call: only main calls (and a title call at
    // most) reached the provider.
    for b in h.requests().await {
        assert_ne!(system(&b), vision::VISION_SYSTEM);
        assert!(
            !texts(&b).join("\n").contains(compact::COMPACT_INSTRUCTION),
            "summariser called"
        );
    }

    let (epoch, head, _) = h.store.frame(h.id).await.unwrap();
    assert_eq!(epoch, 1);
    let head = head.expect("a head");
    assert!(head.content.binaries().is_empty(), "no snap frames");
    let text = text_of(&head.content);
    assert!(text.contains(HEAD), "{text}");
    let summary = std::fs::read_to_string(
        h.dir
            .join("spill")
            .join(h.id.to_string())
            .join("epoch_1.summary.md"),
    )
    .unwrap();
    assert!(summary.contains(HEAD), "{summary}");
}

/// 171F4: `ListQueued` carries each steer's attached files beside its text and channel (a client that reloads while
/// the steer waits shows its thumbnails); harness inputs (no id) stay out.
#[test]
fn listed_queue_carries_attached_files() {
    let input = |text: &str, files: Vec<PathBuf>| Input {
        channel: None,
        text: text.into(),
        files,
        context: Vec::new(),
        replay: None,
        ticket: None,
        scope: None,
        peer: None,
        defer: false,
        advisory: None,
        passive: false,
        persist_when_idle: false,
        already_persisted: false,
        allow_paused: false,
        origin: None,
        guest: None,
    };
    let (a, b) = (InputId::new(), InputId::new());
    let shot = PathBuf::from("/Users/sky/Desktop/preview diff.png");
    let listed = queued_inputs(
        &[],
        &[
            (Some(a), input(HUMAN, vec![shot.clone()])),
            (None, input(JOB, Vec::new())),
            (Some(b), input("plain", Vec::new())),
        ],
    );
    assert_eq!(
        listed
            .iter()
            .map(|q| (q.id, q.text.as_str(), q.files.clone()))
            .collect::<Vec<_>>(),
        [(a, HUMAN, vec![shot]), (b, "plain", Vec::new())]
    );
    // An input without files serializes as before (no `files` key).
    let plain = serde_json::to_value(&listed[1]).unwrap();
    assert!(plain.get("files").is_none(), "{plain}");
}

#[test]
fn subagent_compaction_defaults_and_overrides() {
    crate::with_test_registry(subagent_compaction_scenarios());
}

async fn subagent_compaction_scenarios() {
    let scratch = crate::test_dir("subagent-compact-reg");
    let reg_dir = scratch.path().to_path_buf();
    let reg_rt = Runtime::new(figment::Figment::new(), reg_dir.clone());
    tools::registry::start(&reg_rt).await.unwrap();

    // 1. Thresholds: root chat stays 80%, native subagent defaults to 50%,
    //    desk stream is NOT treated as a subagent, and explicit config /
    //    per-session overrides win.
    {
        let h = Harness::new(Fake::compact_refused()).await;
        let cfg = AgentConfig {
            suggestions: false,
            ..AgentConfig::default()
        };
        let mut root = h
            .session_with("openai/eyes", CompactStyle::Summary, cfg.clone())
            .await;
        let mut root_turn = Turn::new(
            root.shared.clone(),
            None,
            CancellationToken::new(),
            root.state.take().unwrap(),
        );
        assert_eq!(root_turn.threshold(100_000), Some(80_000));
        assert_eq!(
            root_turn.effective_compact_style(true),
            CompactStyle::Summary
        );

        let mut sub = h
            .session_with("openai/eyes", CompactStyle::Summary, cfg.clone())
            .await;
        sub.shared.depth = 1;
        let mut sub_turn = Turn::new(
            sub.shared.clone(),
            None,
            CancellationToken::new(),
            sub.state.take().unwrap(),
        );
        assert_eq!(sub_turn.threshold(100_000), Some(50_000));
        assert_eq!(sub_turn.effective_compact_style(true), CompactStyle::Snap);
        assert_eq!(
            sub_turn.effective_compact_style(false),
            CompactStyle::Summary
        );

        // Per-session CompactionOverride wins over the 50% subagent default.
        *sub.shared.compaction.write() = CompactionOverride {
            at_tokens: Some(40_000),
            hint: None,
            head: None,
        };
        assert_eq!(sub_turn.threshold(100_000), Some(40_000));

        // Desk stream (depth = 1, kind = Stream) is NOT a subagent.
        let desk_id = SessionId::new();
        let mut stream = h
            .session_with("openai/eyes", CompactStyle::Summary, cfg.clone())
            .await;
        stream.shared.depth = 1;
        stream = stream
            .with_kind(SessionKind::Stream)
            .with_stream(Some(desk_id), Some("s1".into()));
        let mut stream_turn = Turn::new(
            stream.shared.clone(),
            None,
            CancellationToken::new(),
            stream.state.take().unwrap(),
        );
        assert_eq!(stream_turn.threshold(100_000), Some(80_000));
        assert_eq!(
            stream_turn.effective_compact_style(true),
            CompactStyle::Summary
        );

        // Explicit `agent.subagents.compact_at` and `compact_style` win over defaults.
        let mut override_cfg = cfg;
        override_cfg.subagents.compact_at = Some(0.75);
        override_cfg.subagents.compact_style = Some(CompactStyle::Cut);
        let mut sub_ov = h
            .session_with("openai/eyes", CompactStyle::Summary, override_cfg)
            .await;
        sub_ov.shared.depth = 1;
        let mut sub_ov_turn = Turn::new(
            sub_ov.shared.clone(),
            None,
            CancellationToken::new(),
            sub_ov.state.take().unwrap(),
        );
        assert_eq!(sub_ov_turn.threshold(100_000), Some(75_000));
        assert_eq!(sub_ov_turn.effective_compact_style(true), CompactStyle::Cut);
    }

    // 2. End-to-end: vision-capable subagent (`openai/eyes`) with default
    //    `agent.compact_style = Summary` compacts via `CompactStyle::Snap`
    //    and writes PNG archive frames without calling the summariser.
    {
        let mut h = Harness::new(Fake::compact_refused()).await;
        let cfg = AgentConfig {
            suggestions: false,
            ..AgentConfig::default()
        };
        let mut s = h
            .session_with("openai/eyes", CompactStyle::Summary, cfg)
            .await;
        s.shared.depth = 1;
        let actor = Session::spawn(s);
        for text in ["First subagent turn.", "Second subagent turn."] {
            actor.tell(user_input(None, text)).await.unwrap();
            h.drain().await;
        }
        let epoch = actor
            .ask(CompactNow {
                style: None,
                head: None,
            })
            .await
            .unwrap();
        assert_eq!(epoch, 1);
        let (stored_epoch, head, _) = h.store.frame(h.id).await.unwrap();
        assert_eq!(stored_epoch, 1);
        let head = head.expect("snap head stored");
        assert!(
            !head.content.binaries().is_empty(),
            "vision-capable subagent must rasterise snap PNG frames"
        );
        let head_text = head.content.joined_texts().unwrap_or_default();
        assert_eq!(compact::style_of_head(&head_text), CompactStyle::Snap);
    }

    // 3. End-to-end: text-only subagent (`openai/textonly`) falls back to
    //    classic `CompactStyle::Summary` (no error, no snap frames).
    {
        let mut h = Harness::new(Fake::compact_held(Duration::ZERO)).await;
        let cfg = AgentConfig {
            suggestions: false,
            ..AgentConfig::default()
        };
        let mut s = h
            .session_with("openai/textonly", CompactStyle::Summary, cfg)
            .await;
        s.shared.depth = 1;
        let actor = Session::spawn(s);
        for text in ["First text-only turn.", "Second text-only turn."] {
            actor.tell(user_input(None, text)).await.unwrap();
            h.drain().await;
        }
        let epoch = actor
            .ask(CompactNow {
                style: None,
                head: None,
            })
            .await
            .unwrap();
        assert_eq!(epoch, 1);
        let (stored_epoch, head, _) = h.store.frame(h.id).await.unwrap();
        assert_eq!(stored_epoch, 1);
        let head = head.expect("summary head stored");
        assert!(head.content.binaries().is_empty(), "no snap frames");
        let head_text = head.content.joined_texts().unwrap_or_default();
        assert_eq!(compact::style_of_head(&head_text), CompactStyle::Summary);
    }

    // 4. End-to-end: explicit `agent.subagents.compact_style: Cut` overrides
    //    the vision-capable subagent's Snap default.
    {
        let mut h = Harness::new(Fake::compact_refused()).await;
        let mut cfg = AgentConfig {
            suggestions: false,
            ..AgentConfig::default()
        };
        cfg.subagents.compact_style = Some(CompactStyle::Cut);
        let mut s = h
            .session_with("openai/eyes", CompactStyle::Summary, cfg)
            .await;
        s.shared.depth = 1;
        let actor = Session::spawn(s);
        for text in ["First cut turn.", "Second cut turn."] {
            actor.tell(user_input(None, text)).await.unwrap();
            h.drain().await;
        }
        let epoch = actor
            .ask(CompactNow {
                style: None,
                head: None,
            })
            .await
            .unwrap();
        assert_eq!(epoch, 1);
        let (_, head, _) = h.store.frame(h.id).await.unwrap();
        let head = head.expect("cut head stored");
        assert!(
            head.content.binaries().is_empty(),
            "cut produces no snap frames"
        );
        let head_text = head.content.joined_texts().unwrap_or_default();
        assert_eq!(compact::style_of_head(&head_text), CompactStyle::Cut);
    }
}
