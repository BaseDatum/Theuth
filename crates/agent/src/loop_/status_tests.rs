//! 212 §13: `set_status` through a real [`Turn`] against the fake provider of
//! [`super::vision_fallback_tests`]: the direct call's state, events and title guards,
//! a user-named session keeping its title, the title model held off, the status nudge's
//! cadence, and a python cell's `set_status`. One tokio test: the tool registry is a
//! process-global actor bound to the runtime that spawned it. The python scenario needs a
//! worker (`$THEUTH_WORKER`, else `monty`/`t` on `PATH`) and skips without one.

use std::sync::atomic::Ordering::Relaxed;

use serde_json::{Value, json};
use wiremock::{Request, Respond, ResponseTemplate};

use super::runtime_bridge_tests::worker_pool;
use super::vision_fallback_tests::{Fake, Harness, body, sse, sse_tool_call, system};
use super::*;

const NUDGE: &str = "Status check: call set_status";

/// `(call_id, is_error, output)` of every `ToolCallFinished`, in order.
fn finished(events: &[AgentEvent]) -> Vec<(String, bool, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCallFinished {
                call_id,
                is_error,
                output,
                ..
            } => Some((call_id.clone(), *is_error, output.clone())),
            _ => None,
        })
        .collect()
}

/// `(status, title)` of every `StatusChanged`, in order.
fn statuses(events: &[AgentEvent]) -> Vec<(String, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::StatusChanged { status, title, .. } => {
                Some((status.clone(), title.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Titles of every `TitleChanged`, in order.
fn titles(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TitleChanged { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

/// The stored title of the harness's session.
async fn stored_title(h: &Harness) -> String {
    h.store.session(h.id).await.unwrap().unwrap().title
}

#[test]
fn set_status_state_events_guards_and_nudges() {
    crate::with_test_registry(Box::pin(scenarios()));
}

async fn scenarios() {
    let scratch = crate::test_dir("status-reg");
    let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    tools::registry::start(&reg_rt).await.unwrap();

    // Each scenario's future is boxed inside its own function so debug builds
    // do not stack every sub-scenario temporary in `scenarios`'s poll frame.
    type Scenario = std::pin::Pin<Box<dyn Future<Output = ()>>>;
    let scenarios: [fn() -> Scenario; 6] = [
        || Box::pin(direct_call_sets_state_events_and_title()),
        || Box::pin(user_named_session_keeps_its_title()),
        || Box::pin(title_model_is_held_by_either_guard()),
        || Box::pin(suggestions_only_for_interactive_root_chats()),
        || Box::pin(nudge_cadence()),
        || Box::pin(status_tool_off()),
    ];
    for scenario in scenarios {
        scenario().await;
    }
    if let Some(pool) = worker_pool().await {
        let cell: fn(Arc<Pool>) -> Scenario = |pool| Box::pin(cell_call_updates_the_turn(pool));
        cell(pool).await;
    }
}

/// §13.1: state, `StatusChanged`, `agent_titled` (live and stored), title + `TitleChanged`.
async fn direct_call_sets_state_events_and_title() {
    let args = json!({"status": "  reading the build lock code ", "title": "Fix the build lock"});
    let mut h = Harness::new(Fake::tool_call(status::NAME, &args)).await;
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    let shared = turn.shared.clone();
    let state = turn.run(tid, vec![h.input("go", false)]).await;
    let events = h.drain().await;
    assert_eq!(
        finished(&events),
        vec![(
            "call_bridge_1".to_owned(),
            false,
            "status set · title \"Fix the build lock\"".to_owned()
        )]
    );
    assert_eq!(
        statuses(&events),
        vec![(
            "reading the build lock code".to_owned(),
            Some("Fix the build lock".to_owned())
        )]
    );
    assert_eq!(titles(&events), vec!["Fix the build lock".to_owned()]);
    assert_eq!(state.status.as_deref(), Some("reading the build lock code"));
    assert_eq!(state.tool_calls_since_status, 0);
    assert!(shared.agent_titled.load(Relaxed));
    assert!(h.store.title_guard(h.id).await.unwrap().agent_titled);
    assert_eq!(stored_title(&h).await, "Fix the build lock");
}

/// §13.2: a user-named session keeps its title; the status still lands.
async fn user_named_session_keeps_its_title() {
    let args = json!({"status": "checking the lock", "title": "Something else entirely"});
    let mut h = Harness::new(Fake::tool_call(status::NAME, &args)).await;
    h.store.set_title(h.id, "Mine").await.unwrap();
    h.store.set_user_titled(h.id).await.unwrap();
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    turn.shared.user_titled.store(true, Relaxed);
    let state = turn.run(tid, vec![h.input("go", false)]).await;
    let events = h.drain().await;
    assert_eq!(
        finished(&events),
        vec![(
            "call_bridge_1".to_owned(),
            false,
            "status set · title kept: the user named this session".to_owned()
        )]
    );
    assert_eq!(
        statuses(&events),
        vec![("checking the lock".to_owned(), None)]
    );
    assert!(titles(&events).is_empty(), "{events:?}");
    assert_eq!(state.status.as_deref(), Some("checking the lock"));
    assert_eq!(stored_title(&h).await, "Mine");
    let guard = h.store.title_guard(h.id).await.unwrap();
    assert!(guard.user_titled && guard.agent_titled, "{guard:?}");
}

/// §13.3: a title-due turn runs the title model, unless the agent or the user named the
/// session, or (212 §15) the session started with `agent.auto_title` off.
async fn title_model_is_held_by_either_guard() {
    let input = "Walk me through the datacenter failover drill.";
    let titled = |agent: bool, user: bool, auto_title: bool| async move {
        let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
        let cfg = AgentConfig {
            auto_title,
            ..AgentConfig::default()
        };
        let (mut turn, tid) = h
            .turn_with("openai/textonly", CancellationToken::new(), cfg)
            .await;
        // `Session::start_turn` counts the user's chars; the harness bypasses it.
        turn.state.title_chars = input.len();
        turn.shared.agent_titled.store(agent, Relaxed);
        turn.shared.user_titled.store(user, Relaxed);
        assert_eq!(turn.shared.title_held(), agent || user);
        let mut state = turn.run(tid, vec![h.input(input, false)]).await;
        h.drain().await;
        let ran = match state.title_task.take() {
            Some(task) => {
                let _ = task.await;
                true
            }
            None => false,
        };
        (state.title_model, ran)
    };
    assert_eq!(
        titled(false, false, true).await,
        (true, true),
        "unguarded: ran"
    );
    assert_eq!(
        titled(true, false, true).await,
        (false, false),
        "agent_titled"
    );
    assert_eq!(
        titled(false, true, true).await,
        (false, false),
        "user_titled"
    );
    assert_eq!(
        titled(false, false, false).await,
        (false, false),
        "auto_title off"
    );
}

/// "What's next?": a root chat's normal turn end asks the title model and publishes
/// `Suggestions` after `TurnFinished`; a child session, an unattended (schedule) session,
/// a channel-opened turn or `agent.suggestions: false` makes no call at all.
async fn suggestions_only_for_interactive_root_chats() {
    #[derive(Clone, Copy, Default)]
    struct Case {
        child: bool,
        off: bool,
        unattended: bool,
        channel: bool,
    }
    let run = |c: Case| async move {
        let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
        if c.unattended {
            h.store.set_unattended(h.id).await.unwrap();
        }
        let cfg = AgentConfig {
            suggestions: !c.off,
            ..AgentConfig::default()
        };
        let (mut turn, tid) = h
            .turn_with("openai/textonly", CancellationToken::new(), cfg)
            .await;
        if c.child {
            turn.shared.depth = 1;
        }
        turn.channel_opened = c.channel;
        let mut state = turn.run(tid, vec![h.input("Fix the parser", false)]).await;
        let events = h.drain().await;
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::Suggestions { .. })),
            "never before TurnFinished"
        );
        if let Some(t) = state.title_task.take() {
            let _ = t.await;
        }
        state.suggest_task.take()?.await.unwrap();
        let late = h
            .drain_until(|e| matches!(e, AgentEvent::Suggestions { .. }))
            .await;
        match late.last() {
            Some(AgentEvent::Suggestions {
                session,
                turn,
                items,
            }) => {
                assert_eq!((*session, *turn), (h.id, tid));
                Some(items.clone())
            }
            other => panic!("{other:?}"),
        }
    };
    // The fake answers every side call with `FINAL`: one line, one suggestion.
    assert_eq!(
        run(Case::default()).await,
        Some(vec![super::vision_fallback_tests::FINAL.to_owned()]),
        "interactive root chat"
    );
    let none = |c: Case, why: &'static str| async move { assert_eq!(run(c).await, None, "{why}") };
    none(
        Case {
            child: true,
            ..Case::default()
        },
        "child session",
    )
    .await;
    none(
        Case {
            off: true,
            ..Case::default()
        },
        "agent.suggestions off",
    )
    .await;
    none(
        Case {
            unattended: true,
            ..Case::default()
        },
        "schedule run",
    )
    .await;
    none(
        Case {
            channel: true,
            ..Case::default()
        },
        "channel turn",
    )
    .await;
}

/// Desk "What's next?" suggestions:
/// - `attended_chat()` itself is true for a person-typed desk turn; `maybe_suggest`
///   gates desk sessions on `desk_suggestions && user_opened`.
/// - Publishes `Suggestions` iff the desk's agent has `suggestions` on, the turn was
///   opened by a direct user message (not a wake/harness notice), and global
///   `agent.suggestions` is on.
/// - Desk with `suggestions` off, wake-opened turns, global off, children, streams,
///   channel turns, and talks publish none.
#[test]
fn desk_suggestions_gate() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("desk-suggestions-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();

        struct DeskCase {
            desk_suggestions: bool,
            global_off: bool,
            child: bool,
            stream_kind: bool,
            channel: bool,
            talking: bool,
            seed_history: bool,
            input: String,
        }
        impl Default for DeskCase {
            fn default() -> Self {
                Self {
                    desk_suggestions: true,
                    global_off: false,
                    child: false,
                    stream_kind: false,
                    channel: false,
                    talking: false,
                    seed_history: false,
                    input: "Check the deploy logs".to_owned(),
                }
            }
        }

        let run = |c: DeskCase| async move {
            let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
            h.store.set_desk(h.id, Some("ops")).await.unwrap();
            if c.seed_history {
                h.store
                    .append(h.id, &ChatMessage::user("Earlier person ask"))
                    .await
                    .unwrap();
                h.store
                    .append(h.id, &ChatMessage::assistant("Earlier reply"))
                    .await
                    .unwrap();
            }
            let cfg = AgentConfig {
                suggestions: !c.global_off,
                ..AgentConfig::default()
            };
            let (mut turn, tid) = h
                .turn_with("openai/textonly", CancellationToken::new(), cfg)
                .await;
            turn.shared
                .desk_suggestions
                .store(c.desk_suggestions, Relaxed);
            if c.child {
                turn.shared.depth = 1;
            }
            if c.stream_kind {
                turn.shared.kind = SessionKind::Stream;
            }
            turn.channel_opened = c.channel;
            turn.shared.talking.store(c.talking, Relaxed);

            // Prove attended_chat() itself does not exclude a normal desk turn
            // (it was `row.desk.is_none()` in `maybe_suggest` that excluded desks).
            if !c.child && !c.stream_kind && !c.channel && !c.talking {
                assert!(
                    turn.attended_chat().await,
                    "desk session passes attended_chat()"
                );
            }

            let mut state = turn.run(tid, vec![h.input(&c.input, false)]).await;
            let events = h.drain().await;
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::Suggestions { .. })),
                "never before TurnFinished"
            );
            if let Some(t) = state.title_task.take() {
                let _ = t.await;
            }
            state.suggest_task.take()?.await.unwrap();
            let late = h
                .drain_until(|e| matches!(e, AgentEvent::Suggestions { .. }))
                .await;
            match late.last() {
                Some(AgentEvent::Suggestions {
                    session,
                    turn,
                    items,
                }) => {
                    assert_eq!((*session, *turn), (h.id, tid));
                    Some(items.clone())
                }
                other => panic!("{other:?}"),
            }
        };

        // 1) Suggestions on + person-typed desk turn -> publishes Suggestions.
        assert_eq!(
            run(DeskCase::default()).await,
            Some(vec![super::vision_fallback_tests::FINAL.to_owned()]),
            "desk with suggestions on and person-typed input"
        );

        // 2) Same desk with suggestions off -> none.
        assert_eq!(
            run(DeskCase {
                desk_suggestions: false,
                ..DeskCase::default()
            })
            .await,
            None,
            "desk with suggestions off"
        );

        // 3) Global agent.suggestions off -> none.
        assert_eq!(
            run(DeskCase {
                global_off: true,
                ..DeskCase::default()
            })
            .await,
            None,
            "global agent.suggestions off"
        );

        // 4) Wake-opened desk turns with suggestions on -> none.
        let now = chrono::Local::now();
        for (why, input) in [
            (
                "task assigned wake",
                "Wake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled.".to_owned(),
            ),
            (
                "task review wake",
                "Wake: task t-1 — Fix CI. Reason: review. Do not switch to another task until this wake is handled.".to_owned(),
            ),
            (
                "task comment wake",
                "Wake: task t-1 — Fix CI. Reason: comment. Do not switch to another task until this wake is handled.".to_owned(),
            ),
            (
                "task answer wake",
                "Wake: task t-1 — Fix CI. Reason: answer. Do not switch to another task until this wake is handled.".to_owned(),
            ),
            (
                "reminder wake",
                "<reminder id=\"r1\" after=\"60\" set_at=\"2026-12-06T10:00:00Z\" late=\"false\" at=\"10:01\">\ncheck deploy\n</reminder>".to_owned(),
            ),
            (
                "peer message wake",
                "<message from=\"agent:qa\" id=\"m1\">\nstatus?\n</message>".to_owned(),
            ),
            (
                "job_result wake",
                "<job_result id=\"j1\" command=\"ls\" exit=\"0\" secs=\"1\" at=\"10:01\">\nok\n</job_result>".to_owned(),
            ),
            (
                "job_idle wake",
                crate::supervisor::job_idle(
                    &tools::JobId("j4".into()),
                    "tail -f app.log",
                    None,
                    63,
                    912,
                    1,
                    None,
                    "",
                    ">>> \ncursor: row 1 col 5",
                    now,
                ),
            ),
            (
                "cell_result wake",
                "<cell_result run=\"r1\" name=\"check\" exit=\"0\" secs=\"1\" cwd=\"~\" interpreter=\"python\" edited=\"false\" pressed=\"user\" at=\"10:01\">\nok\n</cell_result>".to_owned(),
            ),
            (
                "surface_error wake",
                surface::surface_error_final(1),
            ),
            (
                "subagent_result wake",
                "<subagent_result id=\"sub-1\" stop=\"done\" at=\"10:01\">\nFinished checking the deploy logs; all green.\n</subagent_result>".to_owned(),
            ),
            (
                "real roster wake with <time> prefix and task tail",
                format!(
                    "{}\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled.\n\n<task id=\"t-1\" state=\"todo\" owner=\"agent:ops\" reviewer=\"user\">\nInvestigate flaky build on main.\n\nDone when: CI is green.\n</task>\n\n<comments>\n**user** (10:00): please check the failing test\n</comments>",
                    crate::clock::stamp(now, None),
                ),
            ),
            (
                "schedule wake",
                "<schedule name=\"daily\" at=\"2026-12-06T10:00:00Z\" quiet=\"false\">\ncheck metrics\n</schedule>".to_owned(),
            ),
            (
                "stream opening notice",
                "<stream>\nYou are parallel stream `s1` of agent `ops`'s desk (stream 0 is `s0`, `session:00000000-0000-0000-0000-000000000000`). Live sibling streams: s0 (session:00000000-0000-0000-0000-000000000000). You share this desk's log (`log_search(scope=\"desk\")`), desk-level ledger, and knowledge bundle; reach siblings directly with `send_message` / `discover_peers` when coordinating. Never write the desk journal (only `s0` writes the journal) — finish your assigned request and stop.\n</stream>\n\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled.".to_owned(),
            ),
            (
                "stream opening notice (bare)",
                "<stream>\nYou are parallel stream `s1` of agent `ops`'s desk (stream 0 is `s0`, `session:00000000-0000-0000-0000-000000000000`). Live sibling streams: s0 (session:00000000-0000-0000-0000-000000000000). You share this desk's log (`log_search(scope=\"desk\")`), desk-level ledger, and knowledge bundle; reach siblings directly with `send_message` / `discover_peers` when coordinating. Never write the desk journal (only `s0` writes the journal) — finish your assigned request and stop.\n</stream>".to_owned(),
            ),
            (
                "stream-done notice",
                "<stream s1 done> checked CI, 2 turns, $0.05".to_owned(),
            ),
            ("sibling note", "<sibling s1> checked out t-1".to_owned()),
            ("desk nudge", "<nudge>\nmove the task\n</nudge>".to_owned()),
            ("desk journal", "<journal>\nWrite your journal.\n</journal>".to_owned()),
        ] {
            assert_eq!(
                run(DeskCase {
                    seed_history: true,
                    input,
                    ..DeskCase::default()
                })
                .await,
                None,
                "{why}"
            );
        }

        // 5) Children, parallel streams, channel turns and talks stay excluded.
        assert_eq!(
            run(DeskCase {
                child: true,
                ..DeskCase::default()
            })
            .await,
            None,
            "child session"
        );
        assert_eq!(
            run(DeskCase {
                stream_kind: true,
                ..DeskCase::default()
            })
            .await,
            None,
            "stream session"
        );
        assert_eq!(
            run(DeskCase {
                channel: true,
                ..DeskCase::default()
            })
            .await,
            None,
            "channel turn"
        );
        assert_eq!(
            run(DeskCase {
                talking: true,
                ..DeskCase::default()
            })
            .await,
            None,
            "talk turn"
        );
    });
}

/// Regression guard for `user_opened` on desk sessions with prior person-typed
/// history: `suggest::digest` skips `<…>` rows and falls back to the seeded
/// earlier user turn, so `user_opened` (and structural peer/passive exclusions)
/// is the only guard stopping wake-opened turns from publishing `Suggestions`.
#[test]
fn desk_suggestions_wakes_with_seeded_history() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("desk-suggestions-wakes-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();

        enum WakeInput {
            Text(String),
            WithOrigin {
                text: String,
                origin: Option<crate::InputOrigin>,
                with_image: bool,
            },
            Peer {
                sender: &'static str,
                body: &'static str,
                child: bool,
                request_id: Option<String>,
            },
        }

        let run_after_seed = |wake: WakeInput| async move {
            let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
            h.store.set_desk(h.id, Some("ops")).await.unwrap();

            // Seed an earlier person-typed turn so `suggest::digest` has history
            // to fall back on when a later wake turn starts with `<…>`.
            let (seed_turn, seed_tid) = h.turn("openai/textonly", CancellationToken::new()).await;
            seed_turn.shared.desk_suggestions.store(true, Relaxed);
            let mut seed_state = seed_turn
                .run(seed_tid, vec![h.input("Check the deploy logs", false)])
                .await;
            h.drain().await;
            if let Some(t) = seed_state.title_task.take() {
                let _ = t.await;
            }
            let (_, _, seeded_history) = h.store.frame(h.id).await.unwrap();
            assert!(
                suggest::digest(&seeded_history).is_some(),
                "seeded person-typed turn must give suggest::digest history to fall back on"
            );

            // Build the second turn's opening input (struct-level PeerMeta for
            // peer messages and child results, matching production intake).
            let mut _policy_guard = None;
            let opener = match wake {
                WakeInput::Text(text) => h.input(&text, false),
                WakeInput::WithOrigin {
                    text,
                    origin,
                    with_image,
                } => Input {
                    origin,
                    ..h.input(&text, with_image)
                },
                WakeInput::Peer {
                    sender,
                    body,
                    child,
                    request_id,
                } => {
                    use crate::communication::{PeerScope, Policy};
                    let sender_id = SessionId::new();
                    let mut policy = Policy::new(true, "config");
                    policy.record_root(h.id, PeerScope::Owner).unwrap();
                    if child {
                        h.store
                            .create_session(
                                sender_id,
                                "openai/textonly",
                                Some(h.id),
                                Some("worker"),
                                None,
                            )
                            .await
                            .unwrap();
                        policy.record_child(sender_id, h.id).unwrap();
                    } else {
                        h.store
                            .create_session(sender_id, "openai/textonly", None, None, None)
                            .await
                            .unwrap();
                        policy.record_root(sender_id, PeerScope::Owner).unwrap();
                    }
                    let generation = policy.route(sender_id, h.id).unwrap();
                    let sender_key = if child {
                        format!("session:{sender_id}")
                    } else {
                        sender.to_owned()
                    };
                    let recipient_key = format!("session:{}", h.id);
                    let receipt = h
                        .store
                        .accept_exchange(&crate::store::communication::AcceptExchange {
                            sender: &sender_key,
                            recipient: &recipient_key,
                            sender_session: Some(sender_id),
                            recipient_session: Some(h.id),
                            request_id: request_id.as_deref(),
                            reply_to: None,
                            request_scope: None,
                            generation: i64::try_from(generation.revision()).unwrap(),
                            body,
                        })
                        .await
                        .unwrap();
                    let record = h
                        .store
                        .peer_record(h.id, receipt.id)
                        .await
                        .unwrap()
                        .unwrap();
                    let text = peer_wrapper(&record, false, chrono::Local::now());
                    _policy_guard = Some(policy);
                    Input {
                        text,
                        peer: Some(PeerMeta {
                            id: record.receipt.id,
                            generation,
                            isolated: false,
                            contact: None,
                        }),
                        origin: Some(crate::InputOrigin::Harness),
                        ..h.input("", false)
                    }
                }
            };

            let cfg = AgentConfig {
                suggestions: true,
                ..AgentConfig::default()
            };
            let (turn, tid) = h
                .turn_with("openai/textonly", CancellationToken::new(), cfg)
                .await;
            turn.shared.desk_suggestions.store(true, Relaxed);
            let mut state = turn.run(tid, vec![opener]).await;
            let events = h.drain().await;
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::Suggestions { .. })),
                "never before TurnFinished"
            );
            if let Some(t) = state.title_task.take() {
                let _ = t.await;
            }
            // Confirm the second turn actually ran and committed new rows (not refused/dropped).
            let (_, _, after_history) = h.store.frame(h.id).await.unwrap();
            assert!(
                after_history.len() > seeded_history.len(),
                "turn 2 must consume its opening input and reply"
            );
            state.suggest_task.take()?.await.unwrap();
            let late = h
                .drain_until(|e| matches!(e, AgentEvent::Suggestions { .. }))
                .await;
            match late.last() {
                Some(AgentEvent::Suggestions {
                    session,
                    turn,
                    items,
                }) => {
                    assert_eq!((*session, *turn), (h.id, tid));
                    Some(items.clone())
                }
                other => panic!("{other:?}"),
            }
        };

        // Control: a person-typed follow-up turn with seeded history DOES publish Suggestions.
        assert_eq!(
            run_after_seed(WakeInput::Text(
                "Follow up on the staging alerts".to_owned()
            ))
            .await,
            Some(vec![super::vision_fallback_tests::FINAL.to_owned()]),
            "person-typed follow-up with seeded history must publish Suggestions"
        );

        let now = chrono::Local::now();
        let cases: Vec<(&'static str, WakeInput)> = vec![
            (
                "reminder",
                WakeInput::Text(crate::supervisor::reminder(
                    "r1",
                    60,
                    "2026-12-06T10:00:00Z",
                    false,
                    "check deploy",
                    now,
                )),
            ),
            (
                "peer <message>",
                WakeInput::Peer {
                    sender: "agent:qa",
                    body: "status?",
                    child: false,
                    request_id: None,
                },
            ),
            (
                "<job_result>",
                WakeInput::Text(crate::supervisor::job_result(
                    &tools::JobId("j1".into()),
                    "ls",
                    &tools::JobExit::Exited(0),
                    1,
                    "ok",
                    tools::JobKind::Shell,
                    now,
                )),
            ),
            (
                "<schedule>",
                WakeInput::Text(
                    "<schedule name=\"daily\" at=\"2026-12-06T10:00:00Z\" quiet=\"false\">\ncheck metrics\n</schedule>"
                        .to_owned(),
                ),
            ),
            (
                "stream notice (<stream>)",
                WakeInput::Text(
                    "<stream s1 done> fix deploy → review: checked CI, 2 turns, $0.05".to_owned(),
                ),
            ),
            (
                "stream notice (<sibling>)",
                WakeInput::Text("<sibling s1> touched src/lib.rs".to_owned()),
            ),
            (
                "<nudge>",
                WakeInput::Text(
                    "<nudge>\nTask t-1 is still todo. Move it or close it.\n</nudge>".to_owned(),
                ),
            ),
            (
                "journal",
                WakeInput::Text(
                    "<journal>\nWrite your journal: Done / Open / Next / Notes, ≤ 8 KiB. Answer with the journal text only.\n</journal>"
                        .to_owned(),
                ),
            ),
            (
                "<job_idle>",
                WakeInput::Text(crate::supervisor::job_idle(
                    &tools::JobId("j4".into()),
                    "tail -f app.log",
                    None,
                    63,
                    912,
                    1,
                    None,
                    "",
                    ">>> \ncursor: row 1 col 5",
                    now,
                )),
            ),
            (
                "<cell_result>",
                WakeInput::Text(
                    "<cell_result run=\"r1\" name=\"check\" exit=\"0\" secs=\"1\" cwd=\"~\" interpreter=\"python\" edited=\"false\" pressed=\"user\" at=\"10:01\">\nok\n</cell_result>"
                        .to_owned(),
                ),
            ),
            (
                "<surface_error>",
                WakeInput::Text(surface::surface_error_final(1)),
            ),
            (
                "subagent result",
                WakeInput::Peer {
                    sender: "",
                    body: "Finished checking the deploy logs; all green.",
                    child: true,
                    request_id: Some(format!("result:{}", TurnId::new())),
                },
            ),
            (
                "real roster wake with <time now=…/> prefix and task tail (fallback text)",
                WakeInput::Text(format!(
                    "{}\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled.\n\n<task id=\"t-1\" state=\"todo\" owner=\"agent:ops\" reviewer=\"user\">\nInvestigate flaky build on main.\n\nDone when: CI is green.\n</task>\n\n<comments>\n**user** (10:00): please check the failing test\n</comments>",
                    crate::clock::stamp(now, None),
                )),
            ),
            (
                "real roster wake with <time now=…/> prefix and task tail (origin Wake)",
                WakeInput::WithOrigin {
                    text: format!(
                        "{}\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled.\n\n<task id=\"t-1\" state=\"todo\" owner=\"agent:ops\" reviewer=\"user\">\nInvestigate flaky build on main.\n\nDone when: CI is green.\n</task>",
                        crate::clock::stamp(now, None),
                    ),
                    origin: Some(crate::InputOrigin::Wake),
                    with_image: false,
                },
            ),
            (
                "<job_result> with attached file (origin Harness)",
                WakeInput::WithOrigin {
                    text: crate::supervisor::job_result(
                        &tools::JobId("j5".into()),
                        "screenshot",
                        &tools::JobExit::Exited(0),
                        1,
                        "captured",
                        tools::JobKind::Shell,
                        now,
                    ),
                    origin: Some(crate::InputOrigin::Harness),
                    with_image: true,
                },
            ),
        ];

        let mut failures = Vec::new();
        for (why, input) in cases {
            if let Some(items) = run_after_seed(input).await {
                failures.push(format!("{why}: unexpectedly published {items:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "wake turns published Suggestions with seeded history:\n{}",
            failures.join("\n")
        );
    });
}

/// Key structured-origin test: `user_opened` decides from `Input.origin` first,
/// before falling back to text-prefix/wrapper inspection.
/// - `origin: Some(InputOrigin::Wake)` with plain text matching no wrapper/prefix
///   ("please check the build") gets NO suggestions.
/// - The same plain text with `origin: Some(InputOrigin::User)` DOES get suggestions.
/// - `origin: Some(InputOrigin::Harness)` with attached files gets NO suggestions.
/// - `origin: Some(InputOrigin::User)` with a `channel` still gets NO suggestions.
/// - `origin: None` (unknown / older sender) falls back to the legacy text check.
#[test]
fn desk_suggestions_origin_overrides_text() {
    // Backward compatibility: older SendInput JSON without `origin` deserializes as None.
    let legacy: crate::SendInput =
        serde_json::from_str(r#"{"session":null,"text":"please check the build"}"#).unwrap();
    assert_eq!(legacy.origin, None);

    crate::with_test_registry(async {
        let scratch = crate::test_dir("desk-suggestions-origin-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();

        let run_case = |text: &'static str,
                        origin: Option<crate::InputOrigin>,
                        with_image: bool,
                        channel: Option<crate::ChannelOrigin>| async move {
            let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
            h.store.set_desk(h.id, Some("ops")).await.unwrap();
            // Seed prior person-typed history so `suggest::digest` always has
            // something to suggest unless `user_opened` gates it off.
            h.store
                .append(h.id, &ChatMessage::user("Earlier person ask"))
                .await
                .unwrap();
            h.store
                .append(h.id, &ChatMessage::assistant("Earlier reply"))
                .await
                .unwrap();

            let cfg = AgentConfig {
                suggestions: true,
                ..AgentConfig::default()
            };
            let (mut turn, tid) = h
                .turn_with("openai/textonly", CancellationToken::new(), cfg)
                .await;
            turn.shared.desk_suggestions.store(true, Relaxed);
            if channel.is_some() {
                turn.channel_opened = true;
            }
            let opener = Input {
                origin,
                channel,
                ..h.input(text, with_image)
            };
            let mut state = turn.run(tid, vec![opener]).await;
            h.drain().await;
            if let Some(t) = state.title_task.take() {
                let _ = t.await;
            }
            state.suggest_task.take()?.await.unwrap();
            let late = h
                .drain_until(|e| matches!(e, AgentEvent::Suggestions { .. }))
                .await;
            match late.last() {
                Some(AgentEvent::Suggestions { items, .. }) => Some(items.clone()),
                other => panic!("{other:?}"),
            }
        };

        let plain = "please check the build";
        let expected = Some(vec![super::vision_fallback_tests::FINAL.to_owned()]);

        // Key assertions: Wake with plain text -> NO suggestions; User with same text -> YES.
        assert_eq!(
            run_case(plain, Some(crate::InputOrigin::Wake), false, None).await,
            None,
            "origin Wake with plain text must publish no suggestions"
        );
        assert_eq!(
            run_case(plain, Some(crate::InputOrigin::User), false, None).await,
            expected,
            "origin User with plain text must publish suggestions"
        );

        // Harness origin with plain text AND an attached file -> NO suggestions.
        assert_eq!(
            run_case(plain, Some(crate::InputOrigin::Harness), true, None).await,
            None,
            "origin Harness with attached file must publish no suggestions"
        );

        // User origin overrides text that happens to look like a Wake prefix.
        assert_eq!(
            run_case(
                "Wake: task t-1 — Fix CI. Reason: assigned.",
                Some(crate::InputOrigin::User),
                false,
                None,
            )
            .await,
            expected,
            "origin User must publish suggestions even if text starts with Wake:"
        );

        // Existing channel exclusion stays intact even with origin User.
        let slack = Some(crate::ChannelOrigin {
            via: crate::communication::ChannelVia::Slack,
            chat: crate::communication::ChannelChat::Dm,
            from: None,
            title: None,
        });
        assert_eq!(
            run_case(plain, Some(crate::InputOrigin::User), false, slack).await,
            None,
            "channel turn must still publish no suggestions with origin User"
        );

        // Unknown origin (None) falls back to legacy text-prefix/wrapper check.
        assert_eq!(
            run_case(plain, None, false, None).await,
            expected,
            "unknown origin with plain text falls back to typed"
        );
        assert_eq!(
            run_case(
                "Wake: task t-1 — Fix CI. Reason: assigned.",
                None,
                false,
                None,
            )
            .await,
            None,
            "unknown origin with Wake: prefix falls back to not typed"
        );
    });
}

/// Forked desk stream opening notices (`<stream>\n…\n</stream>`), stream-done
/// notices (`<stream s1 done> …`), and `<sibling …>` notes must not set
/// `Turn.user_opened`; unrelated `<streamer>` tags and normal user input must.
#[test]
fn stream_notice_turn_does_not_set_user_opened() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("stream-notice-user-opened");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();

        let stream_notice = "<stream>\nYou are parallel stream `s1` of agent `ops`'s desk (stream 0 is `s0`, `session:00000000-0000-0000-0000-000000000000`). Live sibling streams: s0 (session:00000000-0000-0000-0000-000000000000). You share this desk's log (`log_search(scope=\"desk\")`), desk-level ledger, and knowledge bundle; reach siblings directly with `send_message` / `discover_peers` when coordinating. Never write the desk journal (only `s0` writes the journal) — finish your assigned request and stop.\n</stream>";
        let stream_first_input = format!(
            "{stream_notice}\n\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled."
        );
        let done_notice = "<stream s1 done> checked CI, 2 turns, $0.05";
        let sibling_note = "<sibling s1> checked out t-1";

        for (why, input, kind, want_user_opened) in [
            (
                "stream opening notice + wake",
                stream_first_input.as_str(),
                SessionKind::Stream,
                false,
            ),
            (
                "bare stream opening notice",
                stream_notice,
                SessionKind::Stream,
                false,
            ),
            ("stream-done notice", done_notice, SessionKind::Chat, false),
            ("sibling note", sibling_note, SessionKind::Chat, false),
            (
                "unrelated <streamer> tag",
                "<streamer> hello",
                SessionKind::Chat,
                true,
            ),
            (
                "person-typed message",
                "Check the deploy logs",
                SessionKind::Chat,
                true,
            ),
        ] {
            let mut h = Harness::new(Fake::harvest_held(Duration::ZERO)).await;
            h.store.set_desk(h.id, Some("ops")).await.unwrap();
            let (mut turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
            turn.shared.kind = kind;
            turn.settle_open_turns(tid).await;
            turn.take_input(h.input(input, false)).await;
            assert_eq!(turn.user_opened, want_user_opened, "{why}");
            let mut state = turn.drive(tid, None).await;
            h.drain().await;
            if let Some(t) = state.title_task.take() {
                let _ = t.await;
            }
            if let Some(t) = state.suggest_task.take() {
                let _ = t.await;
            }
        }
    });
}

/// The main model's script, by tool results so far: `steps[n]` is the call after `n`
/// results (`None` = the final reply). Every request's messages are kept.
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

/// Status nudges each main request carries, in request order.
async fn nudges(steps: Vec<Option<(&'static str, Value)>>, toolset: Option<Toolset>) -> Vec<usize> {
    let mut h = Harness::new(Script { steps }).await;
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    *turn.shared.toolset.write() = toolset;
    turn.run(tid, vec![h.input("go", false)]).await;
    h.drain().await;
    h.requests()
        .await
        .iter()
        .filter(|b| system(b).contains("## Guidance"))
        .map(|b| b["messages"].to_string().matches(NUDGE).count())
        .collect()
}

/// 212 §15: a session started with `agent.status_tool` off has no `set_status` in its tool
/// array, no status sentence in its prompt and no nudge, though its toolset lists the tool.
async fn status_tool_off() {
    let other = || Some(("nope_tool", json!({})));
    let mut h = Harness::new(Script {
        steps: vec![other(), other(), other(), other(), None],
    })
    .await;
    let cfg = AgentConfig {
        status_tool: false,
        ..AgentConfig::default()
    };
    let (turn, tid) = h
        .turn_with("openai/textonly", CancellationToken::new(), cfg)
        .await;
    *turn.shared.toolset.write() = Some(Toolset {
        tools: vec![status::NAME.to_owned()],
        prompts: vec![],
        runtime: false,
        hint_limit: Some(0),
        status_every: Some(1),
    });
    turn.run(tid, vec![h.input("go", false)]).await;
    h.drain().await;
    let main: Vec<Value> = h
        .requests()
        .await
        .into_iter()
        .filter(|b| system(b).contains("## Guidance"))
        .collect();
    assert_eq!(main.len(), 5);
    for b in &main {
        assert!(
            !b["tools"].to_string().contains(status::NAME),
            "{}",
            b["tools"]
        );
        assert!(!system(b).contains(status::PROMPT));
        assert!(!b["messages"].to_string().contains(NUDGE));
    }
}

/// §13.4: the first nudge after 2 calls without a status, then every `status_every`;
/// `set_status` resets the count; none with `Some(0)` or when the tool is not listed.
async fn nudge_cadence() {
    let other = || Some(("nope_tool", json!({})));
    let set = || Some((status::NAME, json!({"status": "working on it"})));
    let toolset = |tools: &[&str], every: u32| {
        Some(Toolset {
            tools: tools.iter().map(|s| (*s).to_owned()).collect(),
            prompts: vec![],
            runtime: false,
            hint_limit: Some(0),
            status_every: Some(every),
        })
    };
    // r0 → 1 call, r1 → 2: nudge before r2 (counter reset); `set_status` in r2;
    // r3 → 1, r4 → 2, r5 → 3: nudge before r6 only (2 < 3 after the first nudge).
    let steps = || vec![other(), other(), set(), other(), other(), other(), None];
    assert_eq!(
        nudges(steps(), toolset(&[status::NAME], 3)).await,
        [0, 0, 1, 1, 1, 1, 2]
    );
    // An ignored first nudge repeats only after `status_every` more calls.
    let ignored = vec![other(), other(), other(), other(), other(), None];
    assert_eq!(
        nudges(ignored, toolset(&[status::NAME], 3)).await,
        [0, 0, 1, 1, 1, 2]
    );
    assert_eq!(
        nudges(steps(), toolset(&[status::NAME], 0)).await,
        [0; 7],
        "status_every 0"
    );
    assert_eq!(
        nudges(
            vec![other(), other(), other(), other(), None],
            toolset(&["ask_user"], 3)
        )
        .await,
        [0; 5],
        "set_status not listed"
    );
}

/// The main model's script for the cell scenario: a cell that awaits `set_status` with a
/// title, then a final reply.
struct CellScript;

impl Respond for CellScript {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = body(req);
        if !system(&b).contains("## Runtime") {
            return sse("ok", "stop", (10, 5));
        }
        let results = b["messages"]
            .as_array()
            .map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
        match results {
            0 => sse_tool_call(
                "call_py",
                repl::NAME,
                &json!({"code": "r = await set_status(status=\"mapping the harness\", title=\"Map the harness\")\nprint(r)\nr = await set_status(status=\"reading  the\\n loop\")\nprint(r)"})
                    .to_string(),
            ),
            // A cell without tool calls: `python` itself does not count (212 §10).
            1 => sse_tool_call(
                "call_py2",
                repl::NAME,
                &json!({"code": "print(1)"}).to_string(),
            ),
            _ => sse("done", "stop", (10, 5)),
        }
    }
}

/// §13.5: `set_status` awaited in a cell updates the turn after the cell: state, counter,
/// events, title, guard; two calls in one cell apply in order, one `StatusChanged` each.
async fn cell_call_updates_the_turn(pool: Arc<Pool>) {
    let mut h = Harness::new(CellScript).await;
    h.pool = Some(pool);
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    let shared = turn.shared.clone();
    let state = turn.run(tid, vec![h.input("go", false)]).await;
    let events = h.drain().await;
    let done = finished(&events);
    let inner = |id: &str| {
        done.iter()
            .find(|(i, _, _)| i == id)
            .map(|(_, err, out)| (*err, out.clone()))
            .unwrap_or_else(|| panic!("the cell's {id} did not finish: {done:?}"))
    };
    assert_eq!(
        inner("call_py.1"),
        (false, "status set · title \"Map the harness\"".to_owned())
    );
    assert_eq!(inner("call_py.2"), (false, "status set".to_owned()));
    assert_eq!(
        statuses(&events),
        vec![
            (
                "mapping the harness".to_owned(),
                Some("Map the harness".to_owned())
            ),
            ("reading the loop".to_owned(), None),
        ]
    );
    assert_eq!(state.status.as_deref(), Some("reading the loop"));
    assert_eq!(
        state.tool_calls_since_status, 0,
        "reset after the cell; the bare cell adds nothing"
    );
    assert!(state.status_titled);
    assert!(shared.agent_titled.load(Relaxed));
    assert_eq!(stored_title(&h).await, "Map the harness");
}
