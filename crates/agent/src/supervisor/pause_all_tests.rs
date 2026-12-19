//! Isolated integration tests for the mesh-wide master kill switch (`pause_all`),
//! covering items 1, 2, 7, 8, and 9 against isolated temp data dirs, a mock HTTP
//! provider (`wiremock`), and a stub ACP harness (never touching `~/.theuth` or
//! any live engine).

use std::time::Duration;

use kameo::actor::Spawn as _;
use runtime::{PauseAll, Runtime, SessionId, TurnId};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{With, agents_with, rooted, tap};
use super::{Agents, Live, LiveActor, SpawnChild, bare_agents};
use crate::durability::{ResumeKind, StepKind};
use crate::store::Store;
use crate::{
    AGENT_ACTOR, AgentEvent, Delivery, OwnerCreateSession, OwnerSendInput, PauseAllGet,
    PauseAllSet, SendInput, SessionKind, SideCall, SideCallable,
};

/// Register `agents` as `AGENT_ACTOR` inside `with_test_registry`, clearing any
/// lingering or dead entry left in Kameo's process-global `ACTOR_REGISTRY`.
async fn register_test_agents(agents: &kameo::actor::ActorRef<Agents>) {
    if let Ok(Some(prev)) = kameo::actor::ActorRef::<Agents>::lookup(AGENT_ACTOR) {
        prev.kill();
        prev.wait_for_shutdown().await;
    }
    kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(AGENT_ACTOR);
    agents.register(AGENT_ACTOR).unwrap();
}

async fn unregister_test_agents(agents: &kameo::actor::ActorRef<Agents>) {
    agents.kill();
    agents.wait_for_shutdown().await;
    kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(AGENT_ACTOR);
}

/// Test-only message to seed legacy round-4 `pause_all_queued.json` entries so
/// restart/resume recovery tests continue exercising the old-rule path without
/// double delivery.
struct QueueLegacyPausedInput {
    session: SessionId,
    text: String,
}

impl kameo::message::Message<QueueLegacyPausedInput> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: QueueLegacyPausedInput,
        _: &mut kameo::message::Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.queue_owner_input_while_paused(m.session, None, m.text, Vec::new(), None, false)
            .await
    }
}

const SSE_OK: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n\
                      data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                      data: [DONE]\n\n";

fn attach_mock_gateway(a: &mut Agents, server: &MockServer) {
    a.auth.gateways.write().unwrap().insert(
        "mockgw".into(),
        crate::providers::Gateway {
            base_url: format!("{}/v1/", server.uri()),
            key: "test-key".into(),
            ..Default::default()
        },
    );
    a.default_model = "mockgw/fake-model".into();
    a.set_test_keyed(|ns| ns == "mockgw");
}

async fn wait_for_requests(server: &MockServer, want: usize, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if server
            .received_requests()
            .await
            .is_some_and(|r| r.len() >= want)
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {want} mock provider request(s)"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Item 1: a running turn on a root chat stops immediately when `pause_all` turns ON.
#[test]
fn pause_all_stops_running_turn() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Start a real turn that blocks inside the mock HTTP provider stream.
        agents
            .ask(SendInput {
                session: Some(root),
                text: "long task".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;

        // Engage pause_all: the running turn must be cancelled immediately.
        let state = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(state.paused);
        assert!(state.since_ms.is_some());
        assert!(state.set_by.is_some());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut cancelled = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
                && matches!(
                    ev,
                    AgentEvent::TurnFinished { session, ref stop_reason, .. }
                        if session == root && stop_reason == "cancelled"
                )
            {
                cancelled = true;
                break;
            }
        }
        assert!(cancelled, "expected running turn on {root} to be cancelled");

        // Verify no running turns remain and resuming does NOT replay the interrupted turn.
        let state_off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(state_off, PauseAll::inactive());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "interrupted turn must not be replayed on resume"
        );
    });
}

/// Item 2: `pause_all` stops BOTH a running native subagent AND a local external-harness
/// (stub ACP) child.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_stops_native_and_acp_subagents() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let dir = rt.data_dir.clone();
        let mut rx = tap(&rt).await;
        let (agents, parent) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // 1. Spawn a native subagent whose turn hangs on the mock provider.
        let (_, native_child, queued) = agents
            .ask(SpawnChild {
                parent,
                name: Some("native-worker".into()),
                role: None,
                task: "do work".into(),
                agent: None,
                cwd: None,
                model: Some("mockgw/fake-model".into()),
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        assert!(queued.is_none());
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;

        // 2. Register a local external-harness (stub ACP) child under `parent`.
        let acp_child_id = SessionId::new();
        store
            .create_session(
                acp_child_id,
                "stub-acp",
                Some(parent),
                Some("acp-worker"),
                None,
            )
            .await
            .unwrap();
        let entries: std::collections::BTreeMap<String, acp::Entry> =
            serde_yaml::from_str("stub-acp:\n  command: /nonexistent/theuth-stub-acp\n").unwrap();
        let acp_actor = crate::acp_child::AcpChild::spawn(crate::acp_child::AcpChild::new(
            acp_child_id,
            "stub-acp".into(),
            acp::Transport::Process(entries["stub-acp"].config()),
            dir,
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            store.clone(),
            rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        let acp_ref = acp_actor.clone();
        agents
            .ask(With(move |a: &mut Agents| {
                a.sessions.insert(
                    acp_child_id,
                    Live {
                        actor: LiveActor::Acp(acp_ref),
                        parent: Some((parent, "acp-worker".into())),
                        kind: SessionKind::Chat,
                        direct_owner_turn: None,
                    },
                );
            }))
            .await
            .unwrap();

        // Engage pause_all: BOTH native and external ACP subagents must stop.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Local stub ACP child must shut down immediately.
        tokio::time::timeout(Duration::from_secs(5), acp_actor.wait_for_shutdown())
            .await
            .expect("stub ACP child should shut down on pause_all");

        // Native subagent's running turn must be cancelled.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut native_cancelled = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
                && matches!(
                    ev,
                    AgentEvent::TurnFinished { session, ref stop_reason, .. }
                        if session == native_child && stop_reason == "cancelled"
                )
            {
                native_cancelled = true;
                break;
            }
        }
        assert!(
            native_cancelled,
            "native subagent {native_child} turn should be cancelled on pause_all"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
    });
}

/// Item 7: while paused, a mock provider sees ZERO calls — including direct
/// `Backend::stream` and `SideCall` (side call returns the paused error and is not retried).
#[test]
fn pause_all_blocks_provider_and_side_calls() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        attach_mock_gateway(&mut a, &server);
        let auth_clone = a.auth.clone();
        let client_clone = a.client.clone();
        let resolved = a
            .catalog
            .resolve("mockgw/fake-model", &|ns| ns == "mockgw")
            .unwrap();
        let (agents, root) = rooted(a).await;

        // Engage pause_all.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // 1. SideCall through Agents must fail fast with the paused error.
        let side_err = agents
            .ask(SideCall {
                session: root,
                role: crate::ModelRole::Title,
                system: "title".into(),
                user: "hello".into(),
                budget: Duration::from_secs(5),
                kind: crate::cost::CallKind::Title,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&side_err.to_string()),
            "expected paused error from SideCall, got: {side_err}"
        );

        // 2. SideCallable must also report paused.
        let callable_err = agents
            .ask(SideCallable { session: root })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&callable_err.to_string()),
            "expected paused error from SideCallable, got: {callable_err}"
        );

        // 3. Provider-client chokepoint (`Backend::stream`) backstop must refuse with paused error.
        let backend = crate::backend::Backend::for_model(&resolved, &client_clone, &auth_clone);
        let req = genai::chat::ChatRequest::new(vec![genai::chat::ChatMessage::user("ping")]);
        let stream_err = backend
            .stream(&resolved, req, &genai::chat::ChatOptions::default(), root)
            .await
            .err()
            .expect("Backend::stream must fail while paused");
        assert!(
            runtime::is_paused_error(&stream_err),
            "expected paused error from Backend::stream, got: {stream_err}"
        );

        // Zero HTTP requests reached the mock provider.
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "mock provider must see ZERO calls while pause_all is ON"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
    });
}

/// Item 8 + B8: paused state survives an engine restart, a shutdown-suspended turn
/// does NOT resume while paused, and on resume the skipped turn is closed without
/// replaying while spared child results are delivered once.
#[test]
fn pause_all_survives_restart_and_skips_suspended_turn_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-restart");
        let dir = scratch.path().to_path_buf();

        // First engine boot: create a session with a shutdown-suspended open turn,
        // plus a parent/child pair with a spared child result, engage pause_all, then stop.
        let sid = SessionId::new();
        let turn = TurnId::new();
        let parent = SessionId::new();
        let child = SessionId::new();
        let persisted_state = {
            let rt = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a = bare_agents(rt, Some("eng-1"), true).await;
            attach_mock_gateway(&mut a, &server);
            a.store
                .create_session(sid, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            a.store
                .step(
                    sid,
                    turn,
                    StepKind::InputAccepted,
                    None,
                    &serde_json::json!({ "source": "user" }),
                )
                .await
                .unwrap();
            a.store
                .step(
                    sid,
                    turn,
                    StepKind::Suspended,
                    None,
                    &serde_json::json!({ "reason": "shutdown", "ran_ms": 100 }),
                )
                .await
                .unwrap();

            // Seed a parent/child pair with an accepted spared child result (`result:<turn>`).
            a.store
                .create_session(parent, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            a.store
                .create_session(
                    child,
                    "mockgw/fake-model",
                    Some(parent),
                    Some("worker"),
                    None,
                )
                .await
                .unwrap();
            let child_turn = TurnId::new();
            let from = format!("session:{child}");
            let to = format!("session:{parent}");
            let rid = format!("result:{child_turn}");
            a.store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&rid),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "spared child result body",
                })
                .await
                .unwrap();

            let agents = Agents::spawn(a);
            let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);
            agents.kill();
            agents.wait_for_shutdown().await;
            st
        };

        // Second engine boot on the SAME data_dir: must come back paused and NOT resume the turn.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(
            rt2.is_paused_all(),
            "new Runtime must load paused state from <data_dir>/pause_all.json"
        );
        assert_eq!(rt2.pause_all_state(), persisted_state);

        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a2, &server);
        let store2 = a2.store.clone();
        let open = a2.open_here().await;
        assert_eq!(open.len(), 1, "open shutdown-suspended turn must exist");
        let plan = a2.store.resume_plan(sid, turn).await.unwrap();
        assert_eq!(plan.kind, ResumeKind::Suspended);
        assert_eq!(
            store2.spared_child_results().await.unwrap().len(),
            1,
            "spared child result must exist before boot pass"
        );

        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        assert_eq!(agents2.ask(PauseAllGet).await.unwrap(), persisted_state);

        // Run the production boot pass while paused: must skip turn resume and spared delivery.
        agents2.tell(super::ActivityRegistered).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "shutdown-suspended turn and spared result must NOT run while paused"
        );

        // Drain any non-turn events before resume.
        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // Resume: skipped suspended turn must be closed WITHOUT replaying, and
        // spared child result must arrive once on `parent`.
        let off = agents2.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut sid_started = 0usize;
        let mut parent_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == sid => {
                    sid_started += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == parent => {
                    parent_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if parent_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            sid_started, 0,
            "skipped shutdown-suspended turn must NOT replay on resume"
        );
        assert_eq!(
            parent_finished, 1,
            "spared child result must be delivered exactly once after resume"
        );
        let open_after = store2.open_turns(crate::store::Scope::Here).await.unwrap();
        assert!(
            open_after.is_empty(),
            "skipped open turns must be closed on resume so a later restart won't replay them; still open: {open_after:?}"
        );
        let plan_after = store2.resume_plan(sid, turn).await.unwrap();
        assert_eq!(
            plan_after.last,
            crate::durability::LastStep::Finished,
            "skipped turn journal must be closed as Finished"
        );
        let parent_msgs = store2.messages(parent).await.unwrap();
        let got_spared = parent_msgs.iter().any(|(_, m)| {
            m.content
                .joined_texts()
                .is_some_and(|t| t.contains("spared child result body"))
        });
        assert!(
            got_spared,
            "parent transcript must contain spared child result"
        );
    });
}

/// Round-4 legacy recovery (updated in Round 5): owner inputs queued under the old
/// round-4 rule (`pause_all_queued.json` with `already_persisted = true`) start NO turn
/// while paused and start EXACTLY ONE turn after resume without duplicating user rows.
#[test]
fn pause_all_queues_owner_chat_message_and_runs_one_turn_on_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store: Store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Engage pause_all.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Seed two legacy round-4 queued owner messages: both recorded in transcript, zero turns started.
        agents
            .ask(QueueLegacyPausedInput {
                session: root,
                text: "queued message one".into(),
            })
            .await
            .unwrap();
        agents
            .ask(QueueLegacyPausedInput {
                session: root,
                text: "queued message two".into(),
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "owner messages sent while paused must start NO turn"
        );

        // Transcript already holds both user messages while paused.
        let history_paused = store.messages(root).await.unwrap();
        let user_texts: Vec<String> = history_paused
            .iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::User)
            .map(|(_, m)| m.content.joined_texts().unwrap_or_default())
            .collect();
        assert_eq!(
            user_texts,
            vec!["queued message one", "queued message two"],
            "owner messages must be recorded in transcript immediately while paused"
        );

        // Resume: must start EXACTLY ONE turn (one TurnStarted, one TurnFinished,
        // one assistant message, and no duplicate user rows).
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut started_count = 0usize;
        let mut finished_count = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == root => {
                    started_count += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == root => {
                    finished_count += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished_count >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            started_count, 1,
            "expected EXACTLY ONE TurnStarted after resume for queued owner input"
        );
        assert_eq!(
            finished_count, 1,
            "expected EXACTLY ONE TurnFinished after resume for queued owner input"
        );

        let history_after = store.messages(root).await.unwrap();
        let user_texts_after: Vec<String> = history_after
            .iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::User)
            .map(|(_, m)| m.content.joined_texts().unwrap_or_default())
            .collect();
        assert_eq!(
            user_texts_after,
            vec!["queued message one", "queued message two"],
            "resume must not duplicate already-persisted user messages"
        );
        let assistant_count = history_after
            .iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::Assistant)
            .count();
        assert_eq!(
            assistant_count, 1,
            "expected EXACTLY ONE assistant reply for the single resumed turn"
        );
    });
}

/// Wire contract check: `AgentEvent::PauseAllChanged` serializes onto `agent.events` v1
/// with explicit `null`s for `since_ms` and `set_by` while not paused, `session() == None`,
/// and `policy.always_wanted == true`.
#[tokio::test]
async fn pause_all_changed_serializes_exact_wire_frame_with_nulls() {
    use wire::RuntimeWire as _;
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    crate::declare_wire(&rt).await.unwrap();
    let mut feed = rt.wire_events();

    let inactive_ev = AgentEvent::pause_all_changed(PauseAll::inactive());
    assert_eq!(inactive_ev.session(), None);
    rt.publish(inactive_ev).await;

    let frame = tokio::time::timeout(Duration::from_secs(2), feed.recv())
        .await
        .expect("inactive frame in time")
        .expect("wire feed open");
    let desc = frame.descriptor.as_ref().expect("event descriptor");
    assert_eq!(desc.topic, "agent.events");
    assert_eq!(desc.version, 1);
    assert!(frame.policy.always_wanted);
    assert_eq!(frame.policy.session, None);

    let envelope = serde_json::json!({
        "topic": desc.topic,
        "version": desc.version,
        "event": frame.event,
    });
    assert_eq!(
        envelope,
        serde_json::json!({
            "topic": "agent.events",
            "version": 1,
            "event": {
                "type": "PauseAllChanged",
                "paused": false,
                "since_ms": null,
                "set_by": null
            }
        })
    );
    let obj = envelope["event"].as_object().expect("event is object");
    assert!(obj.contains_key("since_ms") && obj["since_ms"].is_null());
    assert!(obj.contains_key("set_by") && obj["set_by"].is_null());

    let raw_event = serde_json::to_string(&frame.event).unwrap();
    assert!(
        raw_event.contains(r#""type":"PauseAllChanged""#),
        "{raw_event}"
    );
    assert!(raw_event.contains(r#""paused":false"#), "{raw_event}");
    assert!(raw_event.contains(r#""since_ms":null"#), "{raw_event}");
    assert!(raw_event.contains(r#""set_by":null"#), "{raw_event}");

    let active_ev =
        AgentEvent::pause_all_changed(PauseAll::active(1_700_000_000_000, "mac-studio"));
    assert_eq!(active_ev.session(), None);
    rt.publish(active_ev).await;

    let frame_on = tokio::time::timeout(Duration::from_secs(2), feed.recv())
        .await
        .expect("active frame in time")
        .expect("wire feed open");
    let desc_on = frame_on
        .descriptor
        .as_ref()
        .expect("active event descriptor");
    let envelope_on = serde_json::json!({
        "topic": desc_on.topic,
        "version": desc_on.version,
        "event": frame_on.event,
    });
    assert_eq!(
        envelope_on,
        serde_json::json!({
            "topic": "agent.events",
            "version": 1,
            "event": {
                "type": "PauseAllChanged",
                "paused": true,
                "since_ms": 1_700_000_000_000u64,
                "set_by": "mac-studio"
            }
        })
    );
    rt.shutdown.cancel();
}

/// B9: `compact::classify` classifies the paused error as `Deterministic` (never retried).
#[test]
fn pause_all_error_classified_deterministic() {
    assert_eq!(
        crate::compact::classify(runtime::PAUSED_ERROR),
        crate::compact::Failure::Deterministic,
        "exact PAUSED_ERROR must classify as Deterministic"
    );
    assert_eq!(
        crate::compact::classify("provider refused: engine is paused"),
        crate::compact::Failure::Deterministic,
        "wrapped PAUSED_ERROR must classify as Deterministic"
    );
}

/// B9: While paused, `Regenerate`/`EditTurn`/`RestartTurn`, `Compact`/`CompactNow`,
/// and blocker `SteerAdvisory` refuse cleanly and start NO turn.
#[test]
fn pause_all_refuses_restart_compact_and_steer_advisory() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Seed a completed turn in the transcript so Regenerate/EditTurn have a valid opener seq.
        let opener_seq = store
            .append(root, &genai::chat::ChatMessage::user("first turn"))
            .await
            .unwrap();
        store
            .append(root, &genai::chat::ChatMessage::assistant("first reply"))
            .await
            .unwrap();
        // Materialize the live native session actor.
        let native = agents
            .ask(With(move |a: &mut Agents| {
                a.live(root).and_then(|actor| actor.native().ok().cloned())
            }))
            .await
            .unwrap()
            .expect("rooted session is live native");

        // Engage pause_all.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Drain events so far.
        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // 1. Regenerate -> paused error.
        let regen_err = agents
            .ask(crate::Regenerate {
                session: root,
                turn: opener_seq,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&regen_err.to_string()),
            "Regenerate while paused must fail with paused error, got: {regen_err}"
        );

        // 2. EditTurn -> paused error.
        let edit_err = agents
            .ask(crate::EditTurn {
                session: root,
                turn: opener_seq,
                text: "edited".into(),
                files: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&edit_err.to_string()),
            "EditTurn while paused must fail with paused error, got: {edit_err}"
        );

        // 3. Direct Session RestartTurn -> paused error.
        let restart_err = native
            .ask(crate::loop_::RestartTurn {
                turn: opener_seq,
                input: Some(("direct restart".into(), Vec::new())),
                ticket: None,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&restart_err.to_string()),
            "RestartTurn while paused must fail with paused error, got: {restart_err}"
        );

        // 4. Compact and direct CompactNow -> paused error.
        let compact_err = agents
            .ask(crate::Compact {
                session: root,
                style: None,
                head: None,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&compact_err.to_string()),
            "Compact while paused must fail with paused error, got: {compact_err}"
        );
        let compact_now_err = native
            .ask(crate::loop_::CompactNow {
                style: None,
                head: None,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&compact_now_err.to_string()),
            "CompactNow while paused must fail with paused error, got: {compact_now_err}"
        );

        // 5. Blocker SteerAdvisory must start NO turn while paused.
        let adv = crate::Advisory {
            advisor: SessionId::new(),
            step: 1,
            turn: Some(opener_seq),
            at_ms: 1_000,
            notes: vec![crate::AdvisoryNote {
                severity: crate::AdvisorSeverity::Blocker,
                note: "stop and fix".into(),
            }],
            kind: crate::AdvisoryKind::Review,
        };
        native
            .tell(crate::loop_::SteerAdvisory {
                advisory: adv,
                text: "blocker steer".into(),
                ticket: None,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut turn_started = false;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(ev, AgentEvent::TurnStarted { session, .. } if session == root) {
                turn_started = true;
            }
        }
        assert!(
            !turn_started,
            "RestartTurn/CompactNow/SteerAdvisory must NOT emit TurnStarted while paused"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "zero provider requests while paused"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
    });
}

/// B6: When the gate is paused (e.g. by MeshPlugin startup reconcile) while
/// `Agents.pause_all_applied.paused == false`, `PauseAllSet { paused: false }`
/// must still unpause the gate, emit `PauseAllChanged`, and release held work.
#[test]
fn pause_all_resume_works_when_gate_paused_without_agents_applied() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Simulate startup reconcile pausing the gate before Agents applied it.
        rt.pause_all_gate()
            .set(PauseAll::active(1_700_000_000_123, "remote-hub"))
            .unwrap();
        assert!(rt.is_paused_all());
        let applied_paused = agents
            .ask(With(|a: &mut Agents| a.pause_all_applied.paused))
            .await
            .unwrap();
        assert!(
            !applied_paused,
            "precondition: Agents.pause_all_applied.paused must be false"
        );

        // Queue owner input while the gate is paused.
        agents
            .ask(SendInput {
                session: Some(root),
                text: "held while gate-only paused".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(server.received_requests().await.unwrap().len(), 0);

        // Drain prior events before resuming.
        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // Resume via PauseAllSet { paused: false }.
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());
        assert!(
            !rt.is_paused_all(),
            "gate must be unpaused after PauseAllSet(false) even when pause_all_applied was false"
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut saw_pause_changed = false;
        let mut saw_turn_finished = false;
        while tokio::time::Instant::now() < deadline && !(saw_pause_changed && saw_turn_finished) {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                match ev {
                    AgentEvent::PauseAllChanged { paused: false, .. } => {
                        saw_pause_changed = true;
                    }
                    AgentEvent::TurnFinished { session, .. } if session == root => {
                        saw_turn_finished = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_pause_changed,
            "PauseAllSet(false) must emit AgentEvent::PauseAllChanged {{ paused: false }}"
        );
        assert!(
            saw_turn_finished,
            "PauseAllSet(false) must release held queued input and finish a turn"
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    });
}

#[cfg(not(target_os = "ios"))]
fn count_acp_prompts(log_path: &std::path::Path) -> usize {
    let Ok(raw) = std::fs::read_to_string(log_path) else {
        return 0;
    };
    raw.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v.get("method").and_then(|m| m.as_str()) == Some("session/prompt"))
        .count()
}

/// B1 (inject_as): While paused, a `job_result` delivered via `Notice::TerminalResult`
/// (`inject` -> `inject_as`) to a native root and a stub-ACP root starts NO turn and sends
/// NO ACP `session/prompt`, then delivers exactly one turn each after resume.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_holds_inject_as_for_native_and_acp_roots_until_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let data_dir = rt.data_dir.clone();
        let acp_log = super::tests::install_py_fake_harness(&data_dir);
        let mut rx = tap(&rt).await;
        let (agents, native_root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let acp_root = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;

        // Engage pause_all before any job_result arrives.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // Deliver job_result wake-ups into both the native root and the stub-ACP root.
        let mk_result = |session: SessionId, id: &str| super::Notice::TerminalResult {
            session,
            event: tools::JobEvent::Finished {
                session,
                id: tools::JobId(id.into()),
                command: "echo done".into(),
                exit: tools::JobExit::Exited(0),
                secs: 1,
                output: format!("job output for {id}"),
                inline: false,
                pty: false,
                kind: tools::JobKind::Shell,
                files: Vec::new(),
                structured: None,
            },
        };
        agents
            .tell(mk_result(native_root, "j-native"))
            .await
            .unwrap();
        agents.tell(mk_result(acp_root, "j-acp")).await.unwrap();

        tokio::time::sleep(Duration::from_millis(350)).await;
        let mut paused_starts = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if let AgentEvent::TurnStarted { session, .. } = ev {
                paused_starts.push(session);
            }
        }
        assert!(
            paused_starts.is_empty(),
            "expected NO TurnStarted while paused, saw: {paused_starts:?}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "native provider must see 0 requests while paused"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "stub ACP harness must receive 0 session/prompt calls while paused"
        );

        // Resume: each root must run EXACTLY ONE turn.
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut native_started = 0usize;
        let mut native_finished = 0usize;
        let mut acp_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == native_root => {
                    native_started += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == native_root => {
                    native_finished += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_root => {
                    acp_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if native_finished >= 1 && acp_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            native_started, 1,
            "expected exactly 1 TurnStarted on native root after resume"
        );
        assert_eq!(
            native_finished, 1,
            "expected exactly 1 TurnFinished on native root after resume"
        );
        let native_assistant = agents
            .ask(With(move |a: &mut Agents| a.store.clone()))
            .await
            .unwrap()
            .messages(native_root)
            .await
            .unwrap()
            .into_iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::Assistant)
            .count();
        assert_eq!(
            native_assistant, 1,
            "expected exactly 1 assistant reply on native root after resume"
        );
        assert_eq!(
            acp_finished, 1,
            "expected exactly 1 TurnFinished on stub ACP root after resume"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "expected exactly 1 session/prompt on stub ACP root after resume"
        );
    });
}

/// B1 (route_parked): While paused, releasing parked inputs via `ReleaseParked`
/// (`route_parked`) holds the delivery instead of starting a turn, and delivers it
/// once on resume.
#[test]
fn pause_all_holds_route_parked_until_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Seed a parked talk input on `root`.
        let agents_ref = agents.clone();
        agents
            .ask(With(move |a: &mut Agents| {
                let ticket =
                    a.ledger
                        .admit(root, crate::continuation::InputOrigin::Automatic, None);
                a.talk.insert(
                    root,
                    super::Talk {
                        live: crate::TalkLive {
                            open: false,
                            promote_after_ms: None,
                        },
                        parked: vec![super::ParkedInput {
                            text: "parked wake payload".into(),
                            files: Vec::new(),
                            ticket,
                            scope: None,
                            origin: None,
                        }],
                        timer: None,
                        epoch: 7,
                        me: agents_ref,
                    },
                );
            }))
            .await
            .unwrap();

        // Engage pause_all, then fire ReleaseParked while paused.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        agents
            .tell(super::ReleaseParked {
                session: root,
                epoch: 7,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(250)).await;
        let mut paused_starts = 0usize;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(ev, AgentEvent::TurnStarted { session, .. } if session == root) {
                paused_starts += 1;
            }
        }
        assert_eq!(
            paused_starts, 0,
            "route_parked must NOT start a turn while paused"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "provider must see 0 requests while paused"
        );

        // Resume: the held parked wake must run exactly once.
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut started = 0usize;
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == root => {
                    started += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == root => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(started, 1, "expected 1 TurnStarted after resume");
        assert_eq!(finished, 1, "expected 1 TurnFinished after resume");
        let assistant_count = agents
            .ask(With(move |a: &mut Agents| a.store.clone()))
            .await
            .unwrap()
            .messages(root)
            .await
            .unwrap()
            .into_iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::Assistant)
            .count();
        assert_eq!(
            assistant_count, 1,
            "expected exactly 1 assistant reply for held route_parked wake"
        );
    });
}

/// B4: Owner input queued while paused — in both a native chat and a stub-ACP chat —
/// survives a restart while paused (`list_queued` shows it) and runs exactly one turn
/// each with the text intact after resume.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_queued_owner_input_survives_restart_native_and_acp() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-queued-restart");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        // Boot 1: create a native chat and a stub-ACP chat, pause, queue owner input in both, stop.
        let (native_sid, acp_sid) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            attach_mock_gateway(&mut a1, &server);
            let native_sid = SessionId::new();
            a1.store
                .create_session(native_sid, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let acp_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);

            agents1
                .ask(QueueLegacyPausedInput {
                    session: native_sid,
                    text: "native queued across restart".into(),
                })
                .await
                .unwrap();
            agents1
                .ask(QueueLegacyPausedInput {
                    session: acp_sid,
                    text: "acp queued across restart".into(),
                })
                .await
                .unwrap();

            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(server.received_requests().await.unwrap().len(), 0);
            assert_eq!(count_acp_prompts(&acp_log), 0);

            agents1.kill();
            agents1.wait_for_shutdown().await;
            (native_sid, acp_sid)
        };

        // Boot 2 on the same data_dir: still paused, queued inputs intact, then resume.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all(), "Boot 2 must come back paused");
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a2, &server);
        let store2 = a2.store.clone();
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;

        let native_q = agents2
            .ask(crate::ListQueued {
                session: native_sid,
            })
            .await
            .unwrap();
        assert_eq!(
            native_q.len(),
            1,
            "native queued input must survive restart in list_queued"
        );
        assert_eq!(native_q[0].text, "native queued across restart");

        let acp_q = agents2
            .ask(crate::ListQueued { session: acp_sid })
            .await
            .unwrap();
        assert_eq!(
            acp_q.len(),
            1,
            "ACP queued input must survive restart in list_queued"
        );
        assert_eq!(acp_q[0].text, "acp queued across restart");

        // Resume: both chats must run exactly one turn with their queued text intact.
        let off = agents2.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut native_started = 0usize;
        let mut native_finished = 0usize;
        let mut acp_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == native_sid => {
                    native_started += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == native_sid => {
                    native_finished += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_sid => {
                    acp_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if native_finished >= 1 && acp_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(native_started, 1, "expected 1 TurnStarted for native chat");
        assert_eq!(
            native_finished, 1,
            "expected 1 TurnFinished for native chat"
        );
        assert_eq!(acp_finished, 1, "expected 1 TurnFinished for ACP chat");
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "expected exactly 1 ACP session/prompt after resume"
        );
        let acp_raw = std::fs::read_to_string(&acp_log).unwrap();
        assert!(
            acp_raw.contains("acp queued across restart"),
            "ACP prompt must carry the queued text intact; log:\n{acp_raw}"
        );

        let msgs = store2.messages(native_sid).await.unwrap();
        let user_texts: Vec<String> = msgs
            .iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::User)
            .map(|(_, m)| m.content.joined_texts().unwrap_or_default())
            .collect();
        assert_eq!(
            user_texts,
            vec!["native queued across restart"],
            "native user text must stay intact without duplication"
        );
        let assistant_count = msgs
            .iter()
            .filter(|(_, m)| m.role == genai::chat::ChatRole::Assistant)
            .count();
        assert_eq!(
            assistant_count, 1,
            "expected 1 assistant reply on native chat"
        );
    });
}

/// B5 (agent half): A held peer message and a held automatic routed wake survive
/// a restart while paused and are each delivered exactly once after resume.
#[test]
fn pause_all_held_peer_and_routed_wake_survive_restart() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-held-restart");
        let dir = scratch.path().to_path_buf();

        // Boot 1: create sender, peer receiver, and routed-wake receiver; pause; hold both; stop.
        let (peer_receiver, routed_receiver) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            attach_mock_gateway(&mut a1, &server);
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let sender = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let peer_receiver = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let routed_receiver = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);

            // Hold a peer message while paused.
            let receipt = agents1
                .ask(super::Deliver {
                    from: sender,
                    to: format!("session:{peer_receiver}"),
                    text: "held peer message across restart".into(),
                    await_reply: false,
                    reply_to: None,
                    request_id: None,
                    admitted: tokio_util::sync::CancellationToken::new(),
                })
                .await
                .unwrap();
            assert_eq!(receipt.receipt.state, crate::PeerMessageState::Accepted);

            // Hold an automatic routed wake (job_result) while paused.
            agents1
                .tell(super::Notice::TerminalResult {
                    session: routed_receiver,
                    event: tools::JobEvent::Finished {
                        session: routed_receiver,
                        id: tools::JobId("j-held".into()),
                        command: "echo wake".into(),
                        exit: tools::JobExit::Exited(0),
                        secs: 1,
                        output: "held routed wake across restart".into(),
                        inline: false,
                        pty: false,
                        kind: tools::JobKind::Shell,
                        files: Vec::new(),
                        structured: None,
                    },
                })
                .await
                .unwrap();

            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(server.received_requests().await.unwrap().len(), 0);

            agents1.kill();
            agents1.wait_for_shutdown().await;
            (peer_receiver, routed_receiver)
        };

        // Boot 2 on the same data_dir: still paused, then resume -> both delivered once.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all(), "Boot 2 must come back paused");
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a2, &server);
        let store2 = a2.store.clone();
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;

        let off = agents2.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut peer_finished = 0usize;
        let mut routed_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == peer_receiver => {
                    peer_finished += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. }))
                    if session == routed_receiver =>
                {
                    routed_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if peer_finished >= 1 && routed_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            peer_finished, 1,
            "held peer message must survive restart and deliver once after resume"
        );
        assert_eq!(
            routed_finished, 1,
            "held routed wake must survive restart and deliver once after resume"
        );

        let peer_msgs = store2.messages(peer_receiver).await.unwrap();
        let has_peer_text = peer_msgs.iter().any(|(_, m)| {
            m.content
                .joined_texts()
                .is_some_and(|t| t.contains("held peer message across restart"))
        });
        assert!(
            has_peer_text,
            "peer receiver transcript must contain held peer text"
        );

        let routed_msgs = store2.messages(routed_receiver).await.unwrap();
        let has_routed_text = routed_msgs.iter().any(|(_, m)| {
            m.content
                .joined_texts()
                .is_some_and(|t| t.contains("held routed wake across restart"))
        });
        assert!(
            has_routed_text,
            "routed receiver transcript must contain held job output"
        );
    });
}

/// B3 (Agents half): a replicated `pause_all` update arriving from the mesh
/// (`PauseAllGate` updated + `MeshEvent::Changed { reason: "pause_all" }`)
/// cancels a running turn on `Agents` and emits `AgentEvent::PauseAllChanged`.
#[test]
fn pause_all_replicated_mesh_event_cancels_running_turn_and_emits_changed() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        rt.subscribe::<Agents, mesh::MeshEvent>(&agents).await;

        // Start a running turn that blocks inside the mock HTTP provider stream.
        agents
            .ask(SendInput {
                session: Some(root),
                text: "work interrupted by replicated pause".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;

        // Simulate the production mesh replica watcher receiving a remote pause:
        // update the runtime gate and publish `MeshEvent::Changed { reason: "pause_all" }`.
        let replicated = PauseAll::active(1_700_000_009_000, "remote-peer");
        rt.pause_all_gate().set(replicated.clone()).unwrap();
        rt.publish(mesh::MeshEvent::Changed {
            reason: "pause_all".into(),
        })
        .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut turn_cancelled = false;
        let mut saw_pause_changed = false;
        while tokio::time::Instant::now() < deadline && !(turn_cancelled && saw_pause_changed) {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                match ev {
                    AgentEvent::TurnFinished {
                        session,
                        ref stop_reason,
                        ..
                    } if session == root && stop_reason == "cancelled" => {
                        turn_cancelled = true;
                    }
                    AgentEvent::PauseAllChanged {
                        paused: true,
                        since_ms: Some(1_700_000_009_000),
                        ref set_by,
                    } if set_by.as_deref() == Some("remote-peer") => {
                        saw_pause_changed = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            turn_cancelled,
            "replicated pause_all must cancel the running turn on Agents"
        );
        assert!(
            saw_pause_changed,
            "replicated pause_all must emit AgentEvent::PauseAllChanged"
        );

        // Queue an owner message while paused by the replicated pause, then trigger
        // replicated resume: must emit PauseAllChanged { paused: false } AND release
        // the queued turn (proving replicated release actually ran).
        agents
            .ask(SendInput {
                session: Some(root),
                text: "queued during replicated pause".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "queued message must not start a turn while paused by replicated pause"
        );

        // Replicated resume must unpause, emit PauseAllChanged { paused: false },
        // and release the queued turn.
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;
        rt.pause_all_gate().set(PauseAll::inactive()).unwrap();
        rt.publish(mesh::MeshEvent::Changed {
            reason: "pause_all".into(),
        })
        .await;
        let resume_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut saw_resume_changed = false;
        let mut saw_released_turn = false;
        while tokio::time::Instant::now() < resume_deadline
            && !(saw_resume_changed && saw_released_turn)
        {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                match ev {
                    AgentEvent::PauseAllChanged { paused: false, .. } => {
                        saw_resume_changed = true;
                    }
                    AgentEvent::TurnFinished {
                        session,
                        ref stop_reason,
                        ..
                    } if session == root && stop_reason != "cancelled" => {
                        saw_released_turn = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_resume_changed,
            "replicated resume must emit AgentEvent::PauseAllChanged {{ paused: false }}"
        );
        assert!(
            saw_released_turn,
            "replicated resume must call pause_all_release and deliver queued work"
        );
    });
}

/// B7: The local kill-switch stop must NEVER wait on mesh replication/flush:
/// even when the Mesh actor's `SetPauseAll` is stalled (blocked on a locked mesh DB),
/// `PauseAllSet { paused: true }` cancels the running turn and SIGSTOPs the agent
/// background job immediately.
#[cfg(unix)]
#[test]
fn pause_all_local_stop_does_not_wait_on_stalled_mesh() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let data_dir = rt.data_dir.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // Spawn and register a real production Mesh actor on an isolated mesh.sqlite.
        let mesh_db = data_dir.join("mesh.sqlite");
        let mesh_store = mesh::store::Store::open(&mesh_db, mesh::EngineId("eng-b7".into()))
            .await
            .unwrap();
        let test_mesh = mesh::start_pause_all_test_mesh(
            rt.clone(),
            mesh_store.clone(),
            None,
            platform::process::hostname(),
        )
        .await
        .unwrap();
        test_mesh.actor.register(mesh::MESH_ACTOR).unwrap();

        // Start a real agent PTY job (`sleep 60`) via `Jobs` and capture its PID.
        let jobs = kameo::actor::ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            .unwrap()
            .expect("jobs actor registered");
        let pid_file = data_dir.join("b7_sleep.pid");
        let cmd = format!("echo $$ > {:?}; exec sleep 60", pid_file.display());
        let pty_args: tools::pty::StartArgs =
            serde_json::from_value(serde_json::json!({ "command": cmd })).unwrap();
        let _ = jobs
            .ask(tools::pty::StartPty {
                session: root,
                call_id: "c_b7_job".into(),
                args: pty_args,
                cwd: data_dir.clone(),
                ready_timeout: Duration::from_secs(5),
                idle_after: None,
                root: data_dir.clone(),
                activity: None,
                pty_shell: Some(std::path::PathBuf::from("/bin/sh")),
                program: Some((std::path::PathBuf::from("/bin/sh"), vec!["-c".into(), cmd])),
                cell: None,
            })
            .await
            .unwrap();
        let job_id = jobs
            .ask(tools::ListJobs(root))
            .await
            .unwrap()
            .into_iter()
            .next()
            .expect("agent PTY job listed")
            .id;
        let pid_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let job_pid: u32 = loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = raw.trim().parse::<u32>()
            {
                break p;
            }
            assert!(
                tokio::time::Instant::now() < pid_deadline,
                "agent job did not write its pid file in time"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        // Start a running turn blocking on the mock HTTP provider.
        agents
            .ask(SendInput {
                session: Some(root),
                text: "turn during stalled mesh".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;

        // Stall Mesh's `SetPauseAll` by holding an EXCLUSIVE SQLite write lock on mesh.sqlite.
        let lock_conn = rusqlite::Connection::open(&mesh_db).unwrap();
        lock_conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        // Engage pause_all: must complete promptly locally WITHOUT waiting on the stalled Mesh.
        let pause_res = tokio::time::timeout(
            Duration::from_secs(2),
            agents.ask(PauseAllSet { paused: true }),
        )
        .await;
        let st = match pause_res {
            Ok(Ok(st)) => st,
            Ok(Err(e)) => {
                let _ = lock_conn.execute_batch("ROLLBACK;");
                let _ = jobs
                    .ask(tools::CancelJob {
                        session: root,
                        id: job_id,
                        origin: tools::CancelOrigin::Ui,
                    })
                    .await;
                test_mesh.shutdown().await;
                panic!("PauseAllSet failed: {e}");
            }
            Err(_) => {
                // Clean up before panicking so we leave no leaked sleep process.
                let _ = lock_conn.execute_batch("ROLLBACK;");
                let _ = jobs
                    .ask(tools::CancelJob {
                        session: root,
                        id: job_id,
                        origin: tools::CancelOrigin::Ui,
                    })
                    .await;
                test_mesh.shutdown().await;
                panic!(
                    "PauseAllSet(true) waited on stalled mesh replication instead of engaging locally at once"
                );
            }
        };
        assert!(st.paused);

        // Verify the running turn was cancelled while mesh is STILL stalled.
        let cancel_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut cancelled = false;
        while tokio::time::Instant::now() < cancel_deadline {
            if let Ok(Some(AgentEvent::TurnFinished {
                session,
                ref stop_reason,
                ..
            })) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
                && session == root
                && stop_reason == "cancelled"
            {
                cancelled = true;
                break;
            }
        }
        assert!(
            cancelled,
            "running turn must be cancelled even while mesh is stalled"
        );

        // Verify the agent job was SIGSTOPped ('T') while mesh is STILL stalled.
        let stop_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut stopped_ok = false;
        while tokio::time::Instant::now() < stop_deadline {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &job_pid.to_string()])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if stat.starts_with('T') {
                stopped_ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            stopped_ok,
            "agent background job (pid {job_pid}) must be SIGSTOPped even while mesh is stalled"
        );

        // Release the SQLite lock: background replication should land in mesh_meta["pause_all"].
        lock_conn.execute_batch("ROLLBACK;").unwrap();
        drop(lock_conn);
        let rep_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < rep_deadline {
            if mesh_store.pause_all_get().await.unwrap() == Some(st.clone()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            mesh_store.pause_all_get().await.unwrap(),
            Some(st),
            "background mesh replication should land once mesh unblocks"
        );

        // Resume and clean up the spawned sleep job + mesh actor.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let _ = jobs
            .ask(tools::CancelJob {
                session: root,
                id: job_id,
                origin: tools::CancelOrigin::Ui,
            })
            .await;
        test_mesh.shutdown().await;
    });
}

/// Round-3 Item 1: un-pausing one agent's tree (`ResumeTree`) while global `pause_all`
/// is ON starts NO turn on the native desk and sends NO `session/prompt` to a stub ACP
/// child, and delivers each held item exactly once after global resume.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_resume_tree_during_global_pause_holds_work_until_global_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let data_dir = rt.data_dir.clone();
        let acp_log = super::tests::install_py_fake_harness(&data_dir);
        let mut rx = tap(&rt).await;
        let (agents, desk) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // 1. Individually pause `desk`'s tree, then queue held work on both `desk` (native)
        //    and a stub-ACP child under `desk`.
        let _ = agents.ask(super::PauseTree { desk }).await.unwrap();

        agents
            .tell(super::Notice::TerminalResult {
                session: desk,
                event: tools::JobEvent::Finished {
                    session: desk,
                    id: tools::JobId("j-tree-native".into()),
                    command: "echo tree".into(),
                    exit: tools::JobExit::Exited(0),
                    secs: 1,
                    output: "held while desk paused".into(),
                    inline: false,
                    pty: false,
                    kind: tools::JobKind::Shell,
                    files: Vec::new(),
                    structured: None,
                },
            })
            .await
            .unwrap();

        let (_, acp_child, _) = agents
            .ask(SpawnChild {
                parent: desk,
                name: Some("acp-tree-worker".into()),
                role: None,
                task: "acp brief held while desk paused".into(),
                agent: Some("pyfake".into()),
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(server.received_requests().await.unwrap().len(), 0);
        assert_eq!(count_acp_prompts(&acp_log), 0);

        // 2. Engage global pause_all, then un-pause this ONE agent's tree while global pause is ON.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        let _ = agents.ask(super::ResumeTree { desk }).await.unwrap();

        // Wait and verify NOTHING ran while global pause_all is ON.
        tokio::time::sleep(Duration::from_millis(350)).await;
        let mut paused_starts = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if let AgentEvent::TurnStarted { session, .. } = ev {
                paused_starts.push(session);
            }
        }
        assert!(
            paused_starts.is_empty(),
            "ResumeTree during global pause_all must start NO turn, saw: {paused_starts:?}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "ResumeTree during global pause_all must send 0 provider requests"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "ResumeTree during global pause_all must send 0 ACP session/prompt calls"
        );

        // 3. Globally resume: both held items must be delivered exactly once.
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut desk_finished = 0usize;
        let mut acp_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == desk => {
                    desk_finished += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_child => {
                    acp_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if desk_finished >= 1 && acp_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            desk_finished, 1,
            "native desk held work must be delivered once after global resume"
        );
        assert_eq!(
            acp_finished, 1,
            "stub ACP child held work must be delivered once after global resume"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "stub ACP child must receive exactly 1 session/prompt after global resume"
        );
    });
}

/// Round-3 Item 2(a): crash mid-release (after the gate is saved unpaused and before
/// queued/held delivery completes) must preserve both persistence files and deliver
/// every queued owner input and held wake exactly once after restart.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_crash_mid_release_redelivers_once_after_restart() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-crash-mid-release");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        // Boot 1: pause, persist queued native + ACP owner inputs and held peer + routed wakes,
        // then simulate crash right after saving the gate unpaused and before delivery.
        let (native_sid, acp_sid, peer_receiver, routed_receiver) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            attach_mock_gateway(&mut a1, &server);
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let native_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let acp_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let sender = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let peer_receiver = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let routed_receiver = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);

            agents1
                .ask(QueueLegacyPausedInput {
                    session: native_sid,
                    text: "crash-mid-release native".into(),
                })
                .await
                .unwrap();
            agents1
                .ask(QueueLegacyPausedInput {
                    session: acp_sid,
                    text: "crash-mid-release acp".into(),
                })
                .await
                .unwrap();
            agents1
                .ask(super::Deliver {
                    from: sender,
                    to: format!("session:{peer_receiver}"),
                    text: "crash-mid-release peer".into(),
                    await_reply: false,
                    reply_to: None,
                    request_id: None,
                    admitted: tokio_util::sync::CancellationToken::new(),
                })
                .await
                .unwrap();
            agents1
                .tell(super::Notice::TerminalResult {
                    session: routed_receiver,
                    event: tools::JobEvent::Finished {
                        session: routed_receiver,
                        id: tools::JobId("j-crash".into()),
                        command: "echo crash".into(),
                        exit: tools::JobExit::Exited(0),
                        secs: 1,
                        output: "crash-mid-release routed".into(),
                        inline: false,
                        pty: false,
                        kind: tools::JobKind::Shell,
                        files: Vec::new(),
                        structured: None,
                    },
                })
                .await
                .unwrap();

            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(dir.join("pause_all_queued.json").exists());
            assert!(dir.join("pause_all_held.json").exists());

            // Simulate a crash mid-release: enter production `PauseAllSet { paused: false }`
            // (which saves the gate unpaused and enters `pause_all_release`), abort right
            // before delivery, and assert BOTH persistence files are still intact on disk.
            agents1
                .ask(With(|a: &mut Agents| {
                    a.pause_all_abort_before_deliver = true;
                }))
                .await
                .unwrap();
            let off = agents1.ask(PauseAllSet { paused: false }).await.unwrap();
            assert_eq!(off, PauseAll::inactive());
            assert!(
                dir.join("pause_all_queued.json").exists(),
                "release must NOT delete pause_all_queued.json before delivering its items"
            );
            assert!(
                dir.join("pause_all_held.json").exists(),
                "release must NOT delete pause_all_held.json before delivering its items"
            );
            agents1.kill();
            agents1.wait_for_shutdown().await;
            (native_sid, acp_sid, peer_receiver, routed_receiver)
        };

        // Boot 2 (unpaused): must deliver all queued inputs and held wakes exactly once and remove files.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(
            !rt2.is_paused_all(),
            "Boot 2 must start unpaused after gate save"
        );
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a2, &server);
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let (mut n_done, mut a_done, mut p_done, mut r_done) = (0usize, 0usize, 0usize, 0usize);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == native_sid => {
                    n_done += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_sid => {
                    a_done += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == peer_receiver => {
                    p_done += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. }))
                    if session == routed_receiver =>
                {
                    r_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if n_done >= 1 && a_done >= 1 && p_done >= 1 && r_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            n_done, 1,
            "queued native owner input must be delivered once after mid-release crash"
        );
        assert_eq!(
            a_done, 1,
            "queued ACP owner input must be delivered once after mid-release crash"
        );
        assert_eq!(
            p_done, 1,
            "held peer wake must be delivered once after mid-release crash"
        );
        assert_eq!(
            r_done, 1,
            "held routed wake must be delivered once after mid-release crash"
        );
        assert_eq!(count_acp_prompts(&acp_log), 1, "ACP prompt must fire once");
        assert!(
            !dir.join("pause_all_queued.json").exists(),
            "pause_all_queued.json must be removed once delivered"
        );
        assert!(
            !dir.join("pause_all_held.json").exists(),
            "pause_all_held.json must be removed once delivered"
        );
    });
}

/// Round-3 Item 2(b): an UNPAUSED boot finding leftover `pause_all_queued.json` and
/// `pause_all_held.json` delivers each item once and removes both files.
#[test]
fn pause_all_unpaused_boot_with_leftover_files_delivers_once_and_removes_files() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-unpaused-boot-leftovers");
        let dir = scratch.path().to_path_buf();

        // Seed sessions and leftover persistence files while the gate file is absent (unpaused).
        let (native_sid, routed_sid) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            attach_mock_gateway(&mut a1, &server);
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let native_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let routed_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            let _ = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            agents1
                .ask(QueueLegacyPausedInput {
                    session: native_sid,
                    text: "leftover queued owner input".into(),
                })
                .await
                .unwrap();
            agents1
                .tell(super::Notice::TerminalResult {
                    session: routed_sid,
                    event: tools::JobEvent::Finished {
                        session: routed_sid,
                        id: tools::JobId("j-leftover".into()),
                        command: "echo leftover".into(),
                        exit: tools::JobExit::Exited(0),
                        secs: 1,
                        output: "leftover held routed wake".into(),
                        inline: false,
                        pty: false,
                        kind: tools::JobKind::Shell,
                        files: Vec::new(),
                        structured: None,
                    },
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;

            agents1.kill();
            agents1.wait_for_shutdown().await;
            // Remove pause_all.json so Boot 2 boots cleanly UNPAUSED with leftover files.
            let _ = std::fs::remove_file(dir.join(runtime::pause_all::PAUSE_ALL_FILE));
            (native_sid, routed_sid)
        };

        assert!(dir.join("pause_all_queued.json").exists());
        assert!(dir.join("pause_all_held.json").exists());

        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(!rt2.is_paused_all());
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a2, &server);
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let (mut n_done, mut r_done) = (0usize, 0usize);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == native_sid => {
                    n_done += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == routed_sid => {
                    r_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if n_done >= 1 && r_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            n_done, 1,
            "unpaused boot must deliver leftover queued input once"
        );
        assert_eq!(
            r_done, 1,
            "unpaused boot must deliver leftover held wake once"
        );
        assert!(
            !dir.join("pause_all_queued.json").exists(),
            "leftover pause_all_queued.json must be removed"
        );
        assert!(
            !dir.join("pause_all_held.json").exists(),
            "leftover pause_all_held.json must be removed"
        );
    });
}

/// Non-blocking: a quiet (`wake: false`) `HarnessDeliver` held during `pause_all`
/// stays quiet on resume (delivers `MessageDelivered` without starting a waking turn).
#[test]
fn pause_all_quiet_result_stays_quiet_on_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        agents
            .tell(super::HarnessDeliver {
                session: root,
                kind: "job quiet-1".into(),
                text: "quiet body".into(),
                wrapped: "<job_result>quiet body</job_result>".into(),
                wake: false,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(server.received_requests().await.unwrap().len(), 0);

        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut delivered = false;
        let mut started = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(150), rx.recv()).await {
                Ok(Some(AgentEvent::MessageDelivered {
                    session, ref text, ..
                })) if session == root && text == "quiet body" => {
                    delivered = true;
                }
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == root => {
                    started += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if delivered => break,
                Err(_) => {}
            }
        }
        assert!(delivered, "quiet result must be delivered on resume");
        assert_eq!(
            started, 0,
            "quiet result must NOT start a waking turn on resume"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "quiet result must trigger 0 provider requests on resume"
        );
    });
}

/// Non-blocking (B8): an ACP session with an open journal turn across a paused boot
/// is closed as `"cancelled"` on resume (matching native) and NOT respawned/re-prompted.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_paused_boot_closes_acp_open_turn_without_reprompting() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("pause-b8-acp-boot");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        // Boot 1: create an ACP session with an open journal turn, pause_all ON, stop.
        let (acp_sid, acp_turn) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            let store1 = a1.store.clone();
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let acp_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            store1
                .set_acp_session(acp_sid, "fake-sid-b8")
                .await
                .unwrap();
            store1
                .append(
                    acp_sid,
                    &genai::chat::ChatMessage::user("interrupted acp prompt"),
                )
                .await
                .unwrap();

            let acp_turn = TurnId::new();
            store1
                .step(
                    acp_sid,
                    acp_turn,
                    StepKind::InputAccepted,
                    None,
                    &serde_json::json!({ "source": "input", "text": "interrupted acp prompt" }),
                )
                .await
                .unwrap();

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);
            agents1.kill();
            agents1.wait_for_shutdown().await;
            store1.close().await;
            (acp_sid, acp_turn)
        };

        // Boot 2: boots paused, runs ActivityRegistered, then resumes -> ACP turn must be
        // closed as Finished ("cancelled") with ZERO session/prompt calls.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all());
        tools::registry::start(&rt2).await.unwrap();
        let a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        let store2 = a2.store.clone();
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(count_acp_prompts(&acp_log), 0);

        let off = agents2.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());
        tokio::time::sleep(Duration::from_millis(350)).await;

        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "interrupted ACP turn at a paused boot must NOT be re-prompted on resume"
        );
        let open_after = store2.open_turns(crate::store::Scope::Here).await.unwrap();
        assert!(
            open_after.is_empty(),
            "ACP open turn must be closed on resume; still open: {open_after:?}"
        );
        let plan_after = store2.resume_plan(acp_sid, acp_turn).await.unwrap();
        assert_eq!(
            plan_after.last,
            crate::durability::LastStep::Finished,
            "ACP turn journal must be closed as Finished"
        );
        // Non-blocking 9: ACP journal closed as `"cancelled"` + `last_stop` updated so a
        // subsequent `ResumeChild` sees cancelled and returns `Idle` without re-prompting.
        let resumed = agents2
            .ask(super::ResumeChild { session: acp_sid })
            .await
            .unwrap();
        assert_eq!(
            resumed,
            super::ChildResumed::Idle,
            "after paused-boot ACP cleanup, ResumeChild must reconnect Idle without re-prompting"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "ResumeChild after paused-boot ACP cleanup must send 0 prompts"
        );
    });
}

/// Round-4 Blocking 1: `ResumeChild` must be refused with `PAUSED_ERROR` while `pause_all`
/// is ON (including after a paused boot with an ACP child mid-prompt), sending 0 prompts
/// to the stub harness.
#[cfg(not(target_os = "ios"))]
#[test]
fn pause_all_resume_child_refused_while_paused_with_zero_prompts() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("pause-r4-resume-child");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        // Boot 1: create an ACP child with a stored harness session id and a dangling user
        // prompt (`midprompt == true`), engage pause_all, and stop.
        let acp_sid = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            let store1 = a1.store.clone();
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let acp_sid = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            store1.set_acp_session(acp_sid, "fake-sid-1").await.unwrap();
            store1
                .append(acp_sid, &genai::chat::ChatMessage::user("interrupted work"))
                .await
                .unwrap();
            assert!(
                store1.midprompt(acp_sid).await.unwrap(),
                "test setup: ACP child must read midprompt == true"
            );

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);
            agents1.kill();
            agents1.wait_for_shutdown().await;
            acp_sid
        };

        // Boot 2 (paused): `ResumeChild` must return PAUSED_ERROR and send 0 prompts.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all(), "Boot 2 must start paused");
        tools::registry::start(&rt2).await.unwrap();
        let a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;

        let res = agents2.ask(super::ResumeChild { session: acp_sid }).await;
        match res {
            Ok(_) => panic!("ResumeChild must fail with PAUSED_ERROR while pause_all is ON"),
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains(runtime::PAUSED_ERROR),
                    "expected PAUSED_ERROR from ResumeChild while paused, got: {msg}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "ResumeChild while pause_all is ON must send 0 prompts to the stub harness"
        );
    });
}

/// Round-4 Blocking 2: a peer message held during global `pause_all` for an individually
/// paused agent must NOT start a turn on global resume (179 D6); it moves into that
/// agent's per-agent hold and runs exactly once when `ResumeTree` lifts the per-agent pause.
#[test]
fn pause_all_held_peer_respects_per_agent_pause_on_global_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let desk_x = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        let sender = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        // 1. Individually pause X, then engage global pause_all.
        let _ = agents.ask(super::PauseTree { desk: desk_x }).await.unwrap();
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // 2. Deliver a peer message to X while BOTH per-agent pause and global pause_all are ON.
        agents
            .ask(super::Deliver {
                from: sender,
                to: format!("session:{desk_x}"),
                text: "peer message for paused agent X".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(server.received_requests().await.unwrap().len(), 0);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // 3. Global resume: X is STILL individually paused -> 0 turns on X!
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());
        tokio::time::sleep(Duration::from_millis(350)).await;

        let mut started_while_x_paused = 0usize;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(ev, AgentEvent::TurnStarted { session, .. } if session == desk_x) {
                started_while_x_paused += 1;
            }
        }
        assert_eq!(
            started_while_x_paused, 0,
            "global resume must NOT start a turn on individually paused agent X"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "global resume must send 0 provider requests for still-paused agent X"
        );

        // 4. Now lift X's per-agent pause (`ResumeTree`): peer message runs exactly once.
        let _ = agents
            .ask(super::ResumeTree { desk: desk_x })
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut x_finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == desk_x => {
                    x_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if x_finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            x_finished, 1,
            "ResumeTree X must deliver the held peer message exactly once"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "expected exactly 1 provider request on X after ResumeTree"
        );
    });
}

/// Round-4 Blocking 3: when a desk has a running turn suspended by `PauseTree`, global
/// `pause_all` engages, and `ResumeTree` happens during global `pause_all`, the suspended
/// open turn must NOT run during the pause and must resume EXACTLY ONCE on global resume.
#[test]
fn pause_all_resume_tree_with_open_turn_resumes_once_on_global_release() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        // First request hangs so PauseTree suspends the turn mid-flight; second succeeds quickly.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.durability.drain_secs = 1;
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, desk) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // 1. Start a running turn on `desk`.
        agents
            .ask(SendInput {
                session: Some(desk),
                text: "open turn before PauseTree".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;

        // 2. PauseTree suspends the running turn and leaves it open in SQLite.
        let report = agents.ask(super::PauseTree { desk }).await.unwrap();
        assert_eq!(
            report.suspended.len(),
            1,
            "PauseTree must suspend the running turn"
        );
        assert!(
            store.open_turn(desk).await.unwrap().is_some(),
            "suspended turn must remain open in SQLite"
        );

        // 3. Engage global pause_all, then ResumeTree during global pause_all.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        let _ = agents.ask(super::ResumeTree { desk }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(350)).await;

        let mut paused_activity = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(
                ev,
                AgentEvent::TurnStarted { session, .. }
                    | AgentEvent::TurnResumed { session, .. }
                    if session == desk
            ) {
                paused_activity.push(format!("{ev:?}"));
            }
        }
        assert!(
            paused_activity.is_empty(),
            "ResumeTree during global pause_all must NOT resume open turn while paused: {paused_activity:?}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "must send 0 new provider requests while global pause_all is ON"
        );

        // 4. Global resume: the suspended open turn must resume and finish EXACTLY ONCE.
        let off = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert_eq!(off, PauseAll::inactive());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) if session == desk && stop_reason != "cancelled" => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "suspended open turn from ResumeTree during pause_all must resume exactly once on global release"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "expected 1 initial suspended request + 1 resumed request"
        );
        assert!(
            store.open_turn(desk).await.unwrap().is_none(),
            "resumed turn must be closed after finishing"
        );
    });
}

/// Round-4 Blocking 3 (unpaused boot dedup): if the engine crashes mid-release with
/// `pause_all_resume_trees.json` on disk (gate already saved unpaused), the unpaused boot
/// must resume the recorded desk's suspended open turn ONCE (not twice via `resume_scan` +
/// `deliver_pause_all_leftovers`) and remove the leftover file.
#[test]
fn pause_all_resume_tree_unpaused_boot_resumes_open_turn_once() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-r4-resume-tree-unpaused-boot");
        let dir = scratch.path().to_path_buf();

        let desk = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            {
                let cfg = std::sync::Arc::make_mut(&mut a1.cfg);
                cfg.durability.drain_secs = 1;
                cfg.auto_title = false;
                cfg.suggestions = false;
                cfg.knowledge_peek = false;
            }
            attach_mock_gateway(&mut a1, &server);
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let desk = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            agents1
                .ask(SendInput {
                    session: Some(desk),
                    text: "suspended turn across unpaused boot".into(),
                    files: Vec::new(),
                    delivery: Delivery::default(),
                    id: None,
                    channel: None,
                    origin: None,
                })
                .await
                .unwrap();
            wait_for_requests(&server, 1, Duration::from_secs(5)).await;

            let report = agents1.ask(super::PauseTree { desk }).await.unwrap();
            assert_eq!(report.suspended.len(), 1);
            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);
            let _ = agents1.ask(super::ResumeTree { desk }).await.unwrap();
            assert!(
                dir.join("pause_all_resume_trees.json").exists(),
                "ResumeTree during global pause_all must persist pause_all_resume_trees.json"
            );

            // Simulate crash right after saving gate unpaused and before leftovers run.
            agents1
                .ask(With(|a: &mut Agents| {
                    a.pause_all_abort_before_deliver = true;
                }))
                .await
                .unwrap();
            let _ = agents1.ask(PauseAllSet { paused: false }).await.unwrap();
            assert!(dir.join("pause_all_resume_trees.json").exists());
            agents1.kill();
            agents1.wait_for_shutdown().await;
            rt1.shutdown.cancel();
            if let Ok(mut reg) = kameo::registry::ACTOR_REGISTRY.lock() {
                reg.remove(tools::REGISTRY_ACTOR);
            }
            desk
        };

        // Boot 2 (unpaused): must resume the open turn ONCE (total requests == 2) and delete file.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(!rt2.is_paused_all());
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a2.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        attach_mock_gateway(&mut a2, &server);
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) if session == desk && stop_reason != "cancelled" => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            finished, 1,
            "unpaused boot with leftover pause_all_resume_trees.json must resume open turn ONCE"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "expected 1 initial suspended request + 1 resumed request (no double resume)"
        );
        assert!(
            !dir.join("pause_all_resume_trees.json").exists(),
            "pause_all_resume_trees.json must be removed after delivery"
        );
    });
}

/// Round-4 Non-blocking 5: crashing after delivering and persisting the first queued session
/// preserves the second queued session on disk; Boot 2 delivers ONLY the remaining session
/// and removes `pause_all_queued.json`.
#[test]
fn pause_all_crash_after_first_queued_delivery_delivers_remaining_once() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-r4-crash-after-one");
        let dir = scratch.path().to_path_buf();

        let (s1, s2, boot1_done) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            attach_mock_gateway(&mut a1, &server);
            let mut rx1 = tap(&rt1).await;
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let s1 = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let s2 = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            let _ = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            for (sid, msg) in [(s1, "queued one"), (s2, "queued two")] {
                agents1
                    .ask(QueueLegacyPausedInput {
                        session: sid,
                        text: msg.into(),
                    })
                    .await
                    .unwrap();
            }

            // Abort right after delivering + persisting the FIRST session.
            agents1
                .ask(With(|a: &mut Agents| {
                    a.pause_all_abort_after_first_queued = true;
                }))
                .await
                .unwrap();
            let _ = agents1.ask(PauseAllSet { paused: false }).await.unwrap();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let mut first_done = None;
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                    tokio::time::timeout(Duration::from_millis(150), rx1.recv()).await
                    && (session == s1 || session == s2)
                {
                    first_done = Some(session);
                    break;
                }
            }
            let first_done = first_done.expect("first session must finish before crash");
            assert!(
                dir.join("pause_all_queued.json").exists(),
                "second session must still be persisted in pause_all_queued.json"
            );
            agents1.kill();
            agents1.wait_for_shutdown().await;
            (s1, s2, first_done)
        };

        let remaining = if boot1_done == s1 { s2 } else { s1 };
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(!rt2.is_paused_all());
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a2.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        attach_mock_gateway(&mut a2, &server);
        let mut rx2 = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut boot2_finished = Vec::new();
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx2.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. }))
                    if session == s1 || session == s2 =>
                {
                    boot2_finished.push(session);
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if !boot2_finished.is_empty() => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            boot2_finished,
            vec![remaining],
            "Boot 2 must deliver ONLY the remaining un-persisted session"
        );
        assert!(
            !dir.join("pause_all_queued.json").exists(),
            "pause_all_queued.json must be removed once all sessions are delivered"
        );
    });
}

/// Round-4 Non-blocking 6: coalesced duplicate automatic wakes held while `pause_all` is ON
/// must release their dropped ledger ticket (and network scope work) on global release.
#[test]
fn pause_all_coalesced_duplicate_releases_ledger_ticket_and_scope() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Enqueue two identical automatic wakes for the same session so the 2nd is coalesced.
        for _ in 0..2 {
            agents
                .tell(super::Notice::TerminalResult {
                    session: root,
                    event: tools::JobEvent::Finished {
                        session: root,
                        id: tools::JobId("j-dup".into()),
                        command: "echo dup".into(),
                        exit: tools::JobExit::Exited(0),
                        secs: 1,
                        output: "same output".into(),
                        inline: false,
                        pty: false,
                        kind: tools::JobKind::Shell,
                        files: Vec::new(),
                        structured: None,
                    },
                })
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(150)).await;

        let pending_before = agents
            .ask(With(move |a: &mut Agents| a.ledger.pending_for_test(root)))
            .await
            .unwrap();
        assert_eq!(
            pending_before.len(),
            2,
            "both held wakes must hold ledger tickets while paused"
        );
        let mut ticket_ids: Vec<u64> = pending_before.into_iter().map(|(id, _)| id).collect();
        ticket_ids.sort_unstable();
        let dup_ticket_id = ticket_ids[1];

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == root => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "duplicate automatic wakes must coalesce to 1 turn"
        );
        let pending_after = agents
            .ask(With(move |a: &mut Agents| a.ledger.pending_for_test(root)))
            .await
            .unwrap();
        assert!(
            !pending_after.iter().any(|(id, _)| *id == dup_ticket_id),
            "coalesced duplicate wake must release its ledger ticket {dup_ticket_id}; still pending: {pending_after:?}"
        );
    });
}

/// Round-4 Non-blocking 8a: `SpawnChild` during `pause_all` exercises the `start_child_turn`
/// gate (`supervisor.rs:8080`) — holds the brief with no cap timer armed (`timer.is_none()`),
/// sends 0 provider requests while paused, and runs once on global resume.
#[test]
fn pause_all_gate_start_child_turn_8080() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: root,
                name: Some("paused-spawn".into()),
                role: None,
                task: "brief during global pause".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;

        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "SpawnChild while pause_all is ON must send 0 provider requests"
        );
        let timer_armed = agents
            .ask(With(move |a: &mut Agents| {
                a.child_turns
                    .get(&child)
                    .is_some_and(|ct| ct.timer.is_some())
            }))
            .await
            .unwrap();
        assert!(
            !timer_armed,
            "start_child_turn gate must NOT arm the child runtime timer while pause_all is ON"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut child_done = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == child => {
                    child_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if child_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            child_done, 1,
            "held SpawnChild brief must run once after global resume"
        );
    });
}

/// Round-4 Non-blocking 8b: `AdvisorInput` during `pause_all` exercises the `route()` gate
/// (`supervisor.rs:2220`) — holds the update with 0 turns while paused and delivers once
/// on global resume.
#[test]
fn pause_all_gate_route_advisor_input_2220() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let advisor = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        agents
            .tell(crate::advisor::AdvisorInput {
                advisor,
                text: "advisor update while paused".into(),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;

        let mut paused_turns = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(
                ev,
                AgentEvent::TurnStarted { session, .. }
                    | AgentEvent::TurnFinished { session, .. }
                    if session == advisor
            ) {
                paused_turns.push(format!("{ev:?}"));
            }
        }
        assert!(
            paused_turns.is_empty(),
            "route() gate must hold AdvisorInput without starting any turn while pause_all is ON; saw: {paused_turns:?}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "route() gate must hold AdvisorInput with 0 provider requests while pause_all is ON"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) if session == advisor && stop_reason != "cancelled" => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "held AdvisorInput must run once after global resume"
        );
        assert!(
            !server.received_requests().await.unwrap().is_empty(),
            "held AdvisorInput must reach the provider after global resume"
        );
    });
}

/// Round-4 Non-blocking 8c: `replay()` during `pause_all` exercises the `replay()` gate
/// (`supervisor.rs:8268`) — re-holds items into `pause_all_held` without delivering them.
#[test]
fn pause_all_gate_replay_8268() {
    crate::with_test_registry(async {
        let (_scratch, mut a) = agents_with(true).await;
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let sid = SessionId::new();
        a.store
            .create_session(sid, &a.default_model, None, None, None)
            .await
            .unwrap();

        a.apply_pause_all(PauseAll::active(1_000, "test-engine"), false)
            .await
            .unwrap();
        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        a.replay(
            sid,
            vec![super::Held::Quiet {
                text: "<job_result>quiet during replay</job_result>".into(),
                files: Vec::new(),
                from: "job replay-1".into(),
                raw_text: "quiet during replay".into(),
            }],
        )
        .await;

        assert_eq!(
            a.pause_all_held.len(),
            1,
            "replay() gate must re-hold items into pause_all_held while pause_all is ON"
        );
        let mut delivered = false;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            if matches!(ev, AgentEvent::MessageDelivered { session, .. } if session == sid) {
                delivered = true;
            }
        }
        assert!(
            !delivered,
            "replay() gate must NOT deliver Quiet items while pause_all is ON"
        );
    });
}

/// Round-4 Non-blocking 8d: late `TreeStopped` (after `self.paused` was lifted) while
/// `pause_all` is ON exercises `pause.rs:622` — records the tree for global release instead
/// of attempting to resume immediately during the pause.
#[test]
fn pause_all_gate_tree_stopped_622() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let desk = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        // Seed a suspended open turn on `desk` (as left by a draining PauseTree).
        let turn = TurnId::new();
        let _ = store
            .append(desk, &genai::chat::ChatMessage::user("late stop turn"))
            .await
            .unwrap();
        store
            .step(
                desk,
                turn,
                StepKind::InputAccepted,
                None,
                &serde_json::json!({ "source": "user", "text": "late stop turn" }),
            )
            .await
            .unwrap();
        store
            .step(
                desk,
                turn,
                StepKind::Suspended,
                None,
                &serde_json::json!({ "reason": super::pause::PAUSED, "ran_ms": 100 }),
            )
            .await
            .unwrap();

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Simulate overdue un-pause (`self.paused` no longer contains `desk`, `self.pausing`
        // still awaits the late `TreeStopped` with empty `waiting`).
        agents
            .ask(With(move |a: &mut Agents| {
                a.pausing.insert(
                    desk,
                    super::pause::Pausing {
                        deadline: std::time::Instant::now(),
                        waiting: Vec::new(),
                    },
                );
            }))
            .await
            .unwrap();
        agents
            .ask(super::pause::TreeStopped {
                desk,
                stopped: Vec::new(),
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "late TreeStopped during pause_all must NOT start a turn while paused"
        );
        let recorded = agents
            .ask(With(move |a: &mut Agents| {
                a.pause_all_resume_trees.contains(&desk)
            }))
            .await
            .unwrap();
        assert!(
            recorded,
            "pause.rs:622 gate must record late-stopped unpaused tree for global release"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) if session == desk && stop_reason != "cancelled" => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "late-stopped tree recorded by pause.rs:622 must resume once on global release"
        );
    });
}

/// Round-4 Non-blocking 8e: `deliver_spared` for a remote-owned parent while `pause_all` is ON
/// exercises `waits.rs:312` — refuses remote forwarding, clears `enqueued`, and leaves the
/// exchange row `Accepted` (instead of failing it via an attempted `forward_peer`).
#[test]
fn pause_all_gate_deliver_spared_remote_312() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("pause-r4-gate-waits-312");
        let dir = scratch.path().to_path_buf();
        let db = dir.join("sessions.sqlite");
        let parent = SessionId::new();
        let child = SessionId::new();

        // Seed `parent` (owned by `remote-engine`), `child`, and an accepted exchange under
        // `remote-engine`, then reopen on `local-engine` so `remote_owner(parent)` is `Some`.
        let (from, receipt) = {
            let remote_store = Store::open(&db, Some(mesh::EngineId("remote-engine".into())))
                .await
                .unwrap();
            remote_store
                .create_session(parent, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            remote_store
                .create_session(child, "mockgw/fake-model", Some(parent), None, None)
                .await
                .unwrap();
            let from = format!("session:{child}");
            let to = format!("session:{parent}");
            let receipt = remote_store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: None,
                    reply_to: None,
                    request_scope: None,
                    generation: 1,
                    body: "spared result for remote parent",
                })
                .await
                .unwrap();
            remote_store.close().await;
            (from, receipt)
        };

        let rt = Runtime::new(figment::Figment::new(), dir);
        let mut a = bare_agents(rt, Some("local-engine"), true).await;
        assert_eq!(
            a.remote_owner(parent).await.as_deref(),
            Some("remote-engine"),
            "test setup: parent must be owned by remote-engine"
        );
        let record = crate::PeerRecord {
            receipt: receipt.clone(),
            from,
            session: parent,
            text: "spared result for remote parent".into(),
            created_at: chrono::Utc::now(),
            request_scope: None,
            contact_mode: None,
            files: Vec::new(),
        };

        a.apply_pause_all(PauseAll::active(1_000, "test-engine"), false)
            .await
            .unwrap();
        a.deliver_spared(record, true).await;

        assert!(
            !a.enqueued.contains(&receipt.id),
            "waits.rs:312 gate must remove exchange id from enqueued on paused refusal"
        );
        let stored = a
            .store
            .exchange_receipt(receipt.id)
            .await
            .unwrap()
            .expect("exchange receipt must still exist");
        assert_eq!(
            stored.state,
            crate::PeerMessageState::Accepted,
            "waits.rs:312 gate must refuse remote forward and leave exchange Accepted while pause_all is ON"
        );
    });
}

// =============================================================================
// Round 5 tests: pause holds AUTOMATION, not the owner's supervised work, plus
// Change B actor-level turn-start safety nets (Session::start_turn & AcpChild).
// =============================================================================

/// Round 5 / Change B (native): a raw `UserInput` tell injected directly into a
/// live NON-owner native `Session` actor while paused starts ZERO turns and keeps
/// the input pending; after resume it runs EXACTLY ONE turn.
#[test]
fn round5_native_raw_tell_held_in_non_owner_session_until_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let native = agents
            .ask(With(move |a: &mut Agents| {
                a.live(root).and_then(|actor| actor.native().ok().cloned())
            }))
            .await
            .unwrap()
            .expect("live native actor");

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        while tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_ok()
        {}

        // Inject raw `UserInput` directly to the native `Session` actor (bypassing supervisor routing).
        let input_id = runtime::InputId::new();
        native
            .tell(crate::loop_::UserInput {
                id: Some(input_id),
                text: "raw tell while paused".into(),
                files: Vec::new(),
                channel: None,
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut started_while_paused = 0usize;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            if matches!(ev, AgentEvent::TurnStarted { session, .. } if session == root) {
                started_while_paused += 1;
            }
        }
        assert_eq!(
            started_while_paused, 0,
            "raw tell to non-owner native Session while paused must emit ZERO TurnStarted"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "zero provider calls while paused"
        );
        let pending = native.ask(crate::loop_::QueuedInputs).await.unwrap();
        assert_eq!(
            pending.len(),
            1,
            "raw tell must stay pending in Session queue while paused"
        );
        assert_eq!(pending[0].text, "raw tell while paused");

        // Resume: held input drains automatically and runs EXACTLY ONE turn.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let (mut started, mut finished) = (0usize, 0usize);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == root => {
                    started += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == root => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(started, 1, "expected exactly 1 TurnStarted after resume");
        assert_eq!(finished, 1, "expected exactly 1 TurnFinished after resume");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    });
}

/// Round 5 / Change B (ACP): a raw `UserInput` tell injected directly into a live
/// NON-owner `AcpChild` stub while paused sends ZERO `session/prompt` calls to the
/// stub; after resume it sends EXACTLY ONE `session/prompt`.
#[cfg(not(target_os = "ios"))]
#[test]
fn round5_acp_raw_tell_held_in_non_owner_child_until_resume() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("round5-acp-raw-tell");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        let rt = Runtime::new(figment::Figment::new(), dir);
        tools::registry::start(&rt).await.unwrap();
        let a = bare_agents(rt.clone(), Some("eng-1"), true).await;
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let acp_sid = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;

        // Wait for pyfake harness to connect cleanly before pausing.
        tokio::time::sleep(Duration::from_millis(250)).await;
        let acp_actor = agents
            .ask(With(move |a: &mut Agents| match a.live(acp_sid) {
                Some(LiveActor::Acp(actor)) => Some(actor.clone()),
                _ => None,
            }))
            .await
            .unwrap()
            .expect("live ACP actor");

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Inject raw `UserInput` directly to the non-owner AcpChild actor.
        acp_actor
            .tell(crate::loop_::UserInput {
                id: Some(runtime::InputId::new()),
                text: "raw acp tell while paused".into(),
                files: Vec::new(),
                channel: None,
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "raw tell to non-owner AcpChild while paused must send ZERO session/prompt to stub"
        );

        // Resume: held ACP input drains and sends EXACTLY ONE session/prompt.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_sid => {
                    finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if finished >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "expected 1 TurnFinished on ACP stub after resume"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "expected exactly 1 session/prompt on ACP stub after resume"
        );
    });
}

/// Round 5: owner-origin input into a native owner root chat while paused runs a
/// turn and reaches the mock provider, while a background side call (title) on
/// that same owner-driven session is STILL refused with `PAUSED_ERROR`.
#[test]
fn round5_owner_origin_native_root_runs_while_paused_and_side_call_refused() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Owner-origin input into native root runs while paused.
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(root),
                text: "owner debugging while paused".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) if session == root => {
                    assert_eq!(stop_reason, "stop");
                    finished += 1;
                    break;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => {}
            }
        }
        assert_eq!(
            finished, 1,
            "owner-origin input into native root while paused must finish a turn"
        );
        assert!(
            rt.is_owner_driven(root),
            "root must be marked owner-driven while paused"
        );
        let reqs_after_turn = server.received_requests().await.unwrap().len();
        assert!(
            reqs_after_turn >= 1,
            "mock provider must see owner-driven turn calls while paused"
        );

        // Side call (Title) on the SAME owner-driven session must STILL be refused
        // (while SideCallable passes for owner-driven sessions so Explain/Escalate can run).
        let side_err = agents
            .ask(SideCall {
                session: root,
                role: crate::ModelRole::Title,
                system: "title".into(),
                user: "owner debugging while paused".into(),
                budget: Duration::from_secs(5),
                kind: crate::cost::CallKind::Title,
            })
            .await
            .unwrap_err();
        assert!(
            runtime::is_paused_error(&side_err.to_string()),
            "side call (title) must still be refused while paused, got: {side_err}"
        );
        assert!(
            agents.ask(SideCallable { session: root }).await.is_ok(),
            "SideCallable must allow owner-driven sessions while paused"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            reqs_after_turn,
            "refused title side call must send ZERO requests to mock provider"
        );
    });
}

/// Round 5: owner-origin input in an ACP owner root chat while paused runs.
#[cfg(not(target_os = "ios"))]
#[test]
fn round5_owner_origin_acp_root_runs_while_paused() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("round5-owner-acp-root");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        let rt = Runtime::new(figment::Figment::new(), dir);
        tools::registry::start(&rt).await.unwrap();
        let a = bare_agents(rt.clone(), Some("eng-1"), true).await;
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let acp_sid = agents
            .ask(OwnerCreateSession(crate::CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    ..Default::default()
                },
                peer: None,
            }))
            .await
            .unwrap()
            .session;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(acp_sid),
                text: "owner prompt on acp root while paused".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let mut finished = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && session == acp_sid
            {
                finished = true;
                break;
            }
        }
        assert!(
            finished,
            "owner-origin input on ACP owner root chat must run and finish while paused"
        );
        assert!(
            count_acp_prompts(&acp_log) >= 1,
            "ACP stub must receive session/prompt while paused"
        );
        assert!(rt.is_paused_all(), "pause_all must still be ON");
    });
}

/// Round 5: under pause, an owner-started session spawns a native subagent AND an
/// ACP stub child; both children run while paused, and their results return to the
/// parent and start the parent's next turn.
#[cfg(not(target_os = "ios"))]
#[test]
fn round5_owner_tree_spawns_native_and_acp_subagents_and_results_return_while_paused() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("round5-owner-subagents");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        let rt = Runtime::new(figment::Figment::new(), dir);
        tools::registry::start(&rt).await.unwrap();
        let mut a = bare_agents(rt.clone(), Some("eng-1"), true).await;
        attach_mock_gateway(&mut a, &server);
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        register_test_agents(&agents).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Start an owner session while paused and run its initial turn.
        let parent = agents
            .ask(OwnerCreateSession(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            }))
            .await
            .unwrap()
            .session;
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(parent),
                text: "owner parent initial turn".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == parent
            {
                break;
            }
        }
        assert!(rt.is_owner_driven(parent));

        // Spawn a native subagent under the owner-driven parent while paused.
        let (_, native_child, _) = agents
            .ask(SpawnChild {
                parent,
                name: Some("native-helper".into()),
                role: None,
                task: "run native helper task".into(),
                model: None,
                effort: None,
                cap: None,
                agent: None,
                cwd: None,
                skills: Vec::new(),
                call_id: "c-native-child".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        assert!(
            rt.pause_all_gate()
                .same_owner_driven_tree(parent, native_child),
            "native child must inherit owner-driven tree from parent"
        );

        // Spawn an ACP stub subagent under the owner-driven parent while paused.
        let (_, acp_child, _) = agents
            .ask(SpawnChild {
                parent,
                name: Some("acp-helper".into()),
                role: None,
                task: "run acp helper task".into(),
                model: None,
                effort: None,
                cap: None,
                agent: Some("pyfake".into()),
                cwd: None,
                skills: Vec::new(),
                call_id: "c-acp-child".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        assert!(
            rt.pause_all_gate()
                .same_owner_driven_tree(parent, acp_child),
            "ACP child must inherit owner-driven tree from parent"
        );

        // Wait for BOTH children to finish AND for parent to run follow-up turn(s)
        // triggered by their returned results — all while pause_all stays ON.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut native_done = false;
        let mut acp_done = false;
        let mut parent_followup = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == native_child => {
                    native_done = true;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == acp_child => {
                    acp_done = true;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == parent => {
                    parent_followup += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if native_done && acp_done && parent_followup >= 1 => break,
                Err(_) => {}
            }
        }
        assert!(
            native_done,
            "native subagent must run and finish while paused"
        );
        assert!(
            acp_done,
            "ACP stub subagent must run and finish while paused"
        );
        assert!(
            count_acp_prompts(&acp_log) >= 1,
            "ACP stub subagent must receive session/prompt while paused"
        );
        assert!(
            parent_followup >= 1,
            "child results must return to owner parent and start parent's next turn while paused"
        );
        assert!(rt.is_paused_all(), "pause_all must still be ON");
        unregister_test_agents(&agents).await;
    });
}

/// Round 5: a desk's task wake and a reminder in another tree stay held while the
/// owner tree runs; both are delivered once after resume.
#[test]
fn round5_desk_wake_and_reminder_in_other_tree_held_while_owner_tree_runs() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, owner_root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let desk = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store.set_desk(desk, Some("ops")).await.unwrap();
        let other = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Send a desk board wake (non-owner SendInput) AND a reminder wake to `other`,
        // while simultaneously running an owner-driven turn in `owner_root`.
        agents
            .ask(SendInput {
                session: Some(desk),
                text: "board task assignment".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        agents
            .tell(super::HarnessDeliver {
                session: other,
                kind: "reminder r1".into(),
                text: "periodic check".into(),
                wrapped: "<reminder id=\"r1\">periodic check</reminder>".into(),
                wake: true,
            })
            .await
            .unwrap();
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(owner_root),
                text: "owner work while paused".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut owner_done = 0usize;
        let mut desk_started = 0usize;
        let mut other_started = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == owner_root => {
                    owner_done += 1;
                }
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == desk => {
                    desk_started += 1;
                }
                Ok(Some(AgentEvent::TurnStarted { session, .. })) if session == other => {
                    other_started += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if owner_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(owner_done, 1, "owner tree must run while paused");
        assert_eq!(
            desk_started, 0,
            "desk board wake must stay held while paused"
        );
        assert_eq!(
            other_started, 0,
            "reminder in other tree must stay held while paused"
        );

        // Resume: desk wake and reminder each deliver ONCE.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let (mut desk_done, mut other_done) = (0usize, 0usize);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == desk => {
                    desk_done += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == other => {
                    other_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if desk_done >= 1 && other_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(desk_done, 1, "desk wake must deliver once after resume");
        assert_eq!(other_done, 1, "reminder must deliver once after resume");
    });
}

/// Round 5: a peer message from a held tree into the owner tree stays held
/// (cross-tree), while a within-tree peer message flows immediately.
#[test]
fn round5_cross_tree_peer_held_while_within_tree_peer_flows() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, owner_root) = rooted(a).await;
        register_test_agents(&agents).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let held_peer = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        // Put both roots in Owner peer scope so cross-tree peer delivery is policy-permitted.
        agents
            .ask(crate::SetPeerScope {
                root: owner_root,
                scope: crate::PeerScope::Owner,
                alias: None,
            })
            .await
            .unwrap();
        agents
            .ask(crate::SetPeerScope {
                root: held_peer,
                scope: crate::PeerScope::Owner,
                alias: None,
            })
            .await
            .unwrap();

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // Drive owner_root so it is marked owner-driven, and spawn a child in the SAME tree.
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(owner_root),
                text: "owner tree boot".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == owner_root
            {
                break;
            }
        }

        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: owner_root,
                name: Some("in-tree-child".into()),
                role: None,
                task: "say hi".into(),
                model: None,
                effort: None,
                cap: None,
                agent: None,
                cwd: None,
                skills: Vec::new(),
                call_id: "c-peer-child".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        // Wait for child's initial turn + parent's result turn to settle.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut child_done = false;
        let mut parent_result_done = false;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == child => {
                    child_done = true;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == owner_root => {
                    parent_result_done = true;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if child_done && parent_result_done => break,
                Err(_) => {}
            }
        }
        assert!(child_done && parent_result_done);

        // 1. Cross-tree peer message: held_peer -> owner_root MUST stay held while paused.
        agents
            .ask(super::Deliver {
                from: held_peer,
                to: format!("session:{owner_root}"),
                text: "CROSS_TREE_PEER_MSG".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let msgs_while_paused = store.messages(owner_root).await.unwrap();
        let has_cross_tree = msgs_while_paused.iter().any(|(_, m)| {
            m.content
                .joined_texts()
                .is_some_and(|t| t.contains("CROSS_TREE_PEER_MSG"))
        });
        assert!(
            !has_cross_tree,
            "cross-tree peer message from held tree into owner tree must stay held while paused"
        );

        // 2. Within-tree peer message: child -> owner_root MUST flow while paused.
        agents
            .ask(super::Deliver {
                from: child,
                to: format!("session:{owner_root}"),
                text: "WITHIN_TREE_PEER_MSG".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut within_done = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == owner_root
            {
                within_done = true;
                break;
            }
        }
        assert!(
            within_done,
            "within-tree peer message must run while paused"
        );
        let msgs_after_within = store.messages(owner_root).await.unwrap();
        assert!(
            msgs_after_within.iter().any(|(_, m)| m
                .content
                .joined_texts()
                .is_some_and(|t| t.contains("WITHIN_TREE_PEER_MSG"))),
            "within-tree peer message must be delivered to owner_root while paused"
        );
        assert!(
            !msgs_after_within.iter().any(|(_, m)| m
                .content
                .joined_texts()
                .is_some_and(|t| t.contains("CROSS_TREE_PEER_MSG"))),
            "cross-tree peer message must STILL be held while paused"
        );

        // 3. Resume: held cross-tree peer message now delivers once.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut cross_done = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == owner_root
            {
                cross_done = true;
                break;
            }
        }
        assert!(
            cross_done,
            "held cross-tree peer message must deliver after resume"
        );
        let msgs_after_resume = store.messages(owner_root).await.unwrap();
        assert!(
            msgs_after_resume.iter().any(|(_, m)| m
                .content
                .joined_texts()
                .is_some_and(|t| t.contains("CROSS_TREE_PEER_MSG"))),
            "cross-tree peer message must appear in transcript after resume"
        );
        unregister_test_agents(&agents).await;
    });
}

/// Round 5: a child's initial assignment (`InputOrigin::External`, NOT `Owner`)
/// to a non-owner session does NOT run while paused; runs once after resume.
#[test]
fn round5_non_owner_child_initial_assignment_external_does_not_run_while_paused() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, non_owner_parent) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        assert!(!rt.is_owner_driven(non_owner_parent));

        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: non_owner_parent,
                name: Some("held-child".into()),
                role: None,
                task: "initial assignment with External origin".into(),
                model: None,
                effort: None,
                cap: None,
                agent: None,
                cwd: None,
                skills: Vec::new(),
                call_id: "c-held-child".into(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        assert!(
            !rt.is_owner_driven(child),
            "child of non-owner parent must NOT be owner-driven"
        );

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "non-owner child initial assignment (External, not Owner) must NOT run while paused"
        );

        // Resume: child runs once.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut child_done = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == child => {
                    child_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if child_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(child_done, 1, "held child brief must run once after resume");
    });
}

/// Round 5: owner new session (`OwnerCreateSession` + `OwnerSendInput`) while
/// paused runs immediately.
#[test]
fn round5_owner_new_session_create_and_send_input_runs_while_paused() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        let sid = agents
            .ask(OwnerCreateSession(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            }))
            .await
            .unwrap()
            .session;
        assert!(rt.is_owner_driven(sid));

        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(sid),
                text: "fix issue in new owner chat".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut finished = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished {
                session,
                stop_reason,
                ..
            })) = tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == sid
            {
                assert_eq!(stop_reason, "stop");
                finished = true;
                break;
            }
        }
        assert!(
            finished,
            "owner create_session + send_input while paused must run and finish"
        );
        assert!(!server.received_requests().await.unwrap().is_empty());
    });
}

/// Round 5 / Edge 4: owner types directly into a desk session while paused ->
/// that turn runs, while a board wake (`SendInput`, non-owner) to that SAME desk
/// stays held until resume.
#[test]
fn round5_owner_types_into_desk_runs_while_board_wake_stays_held() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let desk = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store.set_desk(desk, Some("ops")).await.unwrap();

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);

        // 1. Owner types directly into the desk session -> runs immediately while paused!
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(desk),
                text: "OWNER_DESK_FIX".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut owner_turn_done = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
                && session == desk
            {
                owner_turn_done = true;
                break;
            }
        }
        assert!(
            owner_turn_done,
            "owner typing directly into desk session must run while paused"
        );
        let reqs_after_owner = server.received_requests().await.unwrap().len();
        assert_eq!(reqs_after_owner, 1);

        // 2. Automated board wake arrives at that SAME desk (non-owner SendInput) -> MUST stay held!
        agents
            .ask(SendInput {
                session: Some(desk),
                text: "DESK_BOARD_WAKE".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            reqs_after_owner,
            "board wake to owner-driven desk must stay held while paused"
        );
        let msgs_paused = store.messages(desk).await.unwrap();
        assert!(
            !msgs_paused.iter().any(|(_, m)| m
                .content
                .joined_texts()
                .is_some_and(|t| t.contains("DESK_BOARD_WAKE"))),
            "board wake must not enter desk transcript while paused"
        );

        // 3. Resume -> held board wake now runs ONCE.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut wake_done = 0usize;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == desk => {
                    wake_done += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if wake_done >= 1 => break,
                Err(_) => {}
            }
        }
        assert_eq!(
            wake_done, 1,
            "held desk board wake must run once after resume"
        );
        let msgs_after = store.messages(desk).await.unwrap();
        assert!(
            msgs_after.iter().any(|(_, m)| m
                .content
                .joined_texts()
                .is_some_and(|t| t.contains("DESK_BOARD_WAKE"))),
            "board wake must appear in desk transcript after resume"
        );
    });
}

/// Test helper message to exercise an idempotent `apply_pause_all(active)` even if
/// `pause_all_applied` has not yet recorded the active state (e.g., race with mesh sync
/// or paused boot).
struct ApplyPauseAllForceReengageForTest(PauseAll);

impl kameo::message::Message<ApplyPauseAllForceReengageForTest> for Agents {
    type Reply = Result<PauseAll, String>;

    async fn handle(
        &mut self,
        m: ApplyPauseAllForceReengageForTest,
        _: &mut kameo::message::Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Simulate `pause_all_applied` lagging behind the already-active runtime gate.
        self.pause_all_applied = PauseAll::inactive();
        self.apply_pause_all(m.0, false).await
    }
}

/// Test helper message to fetch a session's live native actor ref.
struct LiveNativeForTest(SessionId);

impl kameo::message::Message<LiveNativeForTest> for Agents {
    type Reply = Option<kameo::actor::ActorRef<crate::loop_::Session>>;

    async fn handle(
        &mut self,
        m: LiveNativeForTest,
        _: &mut kameo::message::Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.live(m.0).and_then(|a| a.native().ok()).cloned()
    }
}

/// Test helper message to inject a quiet notice (`wake = false`) through `inject_as`.
struct InjectQuietForTest {
    to: SessionId,
    from: String,
    text: String,
    wrapped: String,
}

impl kameo::message::Message<InjectQuietForTest> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        m: InjectQuietForTest,
        _: &mut kameo::message::Context<Self, Self::Reply>,
    ) {
        self.inject_as(m.to, &m.from, m.text, m.wrapped, Vec::new(), None, false)
            .await;
    }
}

/// Round 5 follow-up: idempotent `pause_all_set(true)` while ALREADY paused must NOT
/// cancel owner-driven trees started during the pause (even if `apply_pause_all` runs
/// its engage path while the gate is already paused).
#[test]
fn round5_idempotent_pause_all_set_preserves_owner_tree() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        // Hold the owner's turn in-flight long enough for idempotent PauseAllSet(true) to arrive.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(500))
                    .set_body_raw(SSE_OK, "text/event-stream"),
            )
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        let (agents, owner_root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        // 1. Fresh pause-ON (`false -> true`).
        assert!(
            agents
                .ask(PauseAllSet { paused: true })
                .await
                .unwrap()
                .paused
        );

        // 2. Owner starts a turn while paused -> marks owner_root owner-driven and hits provider.
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(owner_root),
                text: "owner turn during pause".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();
        wait_for_requests(&server, 1, Duration::from_secs(5)).await;
        assert!(rt.is_owner_driven(owner_root));

        // 3. Idempotent PauseAllSet(true) AND forced re-engage while gate is already paused:
        // MUST preserve `owner_root` and MUST NOT cancel its running turn.
        assert!(
            agents
                .ask(PauseAllSet { paused: true })
                .await
                .unwrap()
                .paused
        );
        assert!(
            agents
                .ask(ApplyPauseAllForceReengageForTest(PauseAll::active(
                    runtime::pause_all::now_ms() + 10,
                    "remote-peer",
                )))
                .await
                .unwrap()
                .paused
        );
        assert!(
            rt.is_owner_driven(owner_root),
            "idempotent pause_all_set(true) must preserve owner-driven tree mark"
        );

        // 4. The owner's in-flight turn must finish with `stop`, NOT `cancelled`.
        let mut stop_reason_seen = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished {
                session,
                stop_reason,
                ..
            })) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && session == owner_root
            {
                stop_reason_seen = Some(stop_reason);
                break;
            }
        }
        assert_eq!(
            stop_reason_seen.as_deref(),
            Some("stop"),
            "owner turn started during pause must NOT be cancelled by idempotent pause_all_set(true)"
        );
    });
}

/// Round 5 follow-up: owner-driven marks persist across a paused restart (`pause_all_owner_trees.json`),
/// so paused boot resumes owner-tree open turns (native) while leaving non-owner open turns suspended;
/// on later global release, `pause_all_cleanup_paused_boot` closes only the non-owner turn and skips
/// the owner tree.
#[test]
fn round5_paused_restart_resumes_owner_tree_and_cleanup_skips_it() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-r5-restart-owner");
        let dir = scratch.path().to_path_buf();
        let owner_sid = SessionId::new();
        let held_sid = SessionId::new();

        // Boot 1: engage pause_all, mark `owner_sid` owner-driven (persisted to
        // `pause_all_owner_trees.json`), and leave open turns in SQLite for BOTH sessions.
        {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            rt1.pause_all_gate()
                .set(PauseAll::active(1_000, "test-engine"))
                .unwrap();
            rt1.pause_all_gate().mark_owner_driven(owner_sid, owner_sid);
            assert!(
                dir.join(runtime::pause_all::PAUSE_ALL_OWNER_TREES_FILE)
                    .exists(),
                "pause_all_owner_trees.json must be written when marking owner-driven"
            );

            let store1 = Store::open(&dir.join("sessions.sqlite"), None)
                .await
                .unwrap();
            for (sid, text) in [(owner_sid, "owner open work"), (held_sid, "auto open work")] {
                store1
                    .create_session(sid, "mockgw/fake-model", None, None, None)
                    .await
                    .unwrap();
                let tid = runtime::TurnId::new();
                store1
                    .append(sid, &genai::chat::ChatMessage::user(text))
                    .await
                    .unwrap();
                store1
                    .step(
                        sid,
                        tid,
                        StepKind::InputAccepted,
                        None,
                        &serde_json::json!({ "source": "user" }),
                    )
                    .await
                    .unwrap();
                store1
                    .step(
                        sid,
                        tid,
                        StepKind::Suspended,
                        None,
                        &serde_json::json!({ "reason": "shutdown", "ran_ms": 100 }),
                    )
                    .await
                    .unwrap();
            }
            store1.close().await;
        }

        // Boot 2 (paused): `owner_sid` reloads as owner-driven; `ActivityRegistered` resumes
        // ONLY `owner_sid`, while `held_sid` stays suspended with 0 calls.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all(), "Boot 2 must start paused");
        assert!(
            rt2.is_owner_driven(owner_sid),
            "Boot 2 must reload owner_sid from pause_all_owner_trees.json"
        );
        assert!(!rt2.is_owner_driven(held_sid));
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), None, true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a2.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        attach_mock_gateway(&mut a2, &server);
        let store2 = a2.store.clone();
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let mut owner_finished = false;
        let mut held_finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished {
                    session,
                    stop_reason,
                    ..
                })) => {
                    if session == owner_sid {
                        assert_eq!(stop_reason, "stop");
                        owner_finished = true;
                        break;
                    }
                    if session == held_sid {
                        held_finished = true;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {}
            }
        }
        assert!(
            owner_finished,
            "persisted owner-driven session must resume and finish on paused boot"
        );
        assert!(
            !held_finished,
            "non-owner session must stay suspended on paused boot"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "only the owner-driven open turn may call the provider on paused boot"
        );
        assert!(
            store2.open_turn(held_sid).await.unwrap().is_some(),
            "non-owner open turn must remain open while paused"
        );

        // Resume OFF: cleanup closes non-owner open turn as `cancelled` and deletes owner-trees file.
        let _ = agents2.ask(PauseAllSet { paused: false }).await.unwrap();
        assert!(
            store2.open_turn(held_sid).await.unwrap().is_none(),
            "paused-boot cleanup must close non-owner open turn on resume"
        );
        assert!(
            !dir.join(runtime::pause_all::PAUSE_ALL_OWNER_TREES_FILE)
                .exists(),
            "pause_all_owner_trees.json must be deleted on resume"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "closing non-owner open turn must not call provider"
        );
    });
}

/// Round 5 follow-up: owner actions (`Compact`, `CompactNow`, `HarvestNow`, `EndlessFold`,
/// `ResumeChild`, `route_parked`) and owner-turn-blocking side calls (`ExplainSideCall`,
/// `SideCall { kind: Escalate }`) RUN in an owner-driven tree while paused; background side
/// calls (`Title`, `Consult`) and non-owner calls stay refused with `PAUSED_ERROR`.
#[test]
fn round5_owner_actions_and_side_calls_while_paused() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, owner_sid) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let held_sid = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        // Pause engine, then drive `owner_sid` via OwnerSendInput so its native actor is live
        // and marked owner-driven.
        assert!(
            agents
                .ask(PauseAllSet { paused: true })
                .await
                .unwrap()
                .paused
        );
        agents
            .ask(OwnerSendInput(SendInput {
                session: Some(owner_sid),
                text: "prime owner session".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            }))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && session == owner_sid
            {
                break;
            }
        }
        assert!(rt.is_owner_driven(owner_sid));
        let reqs_base = server.received_requests().await.unwrap().len();
        assert_eq!(reqs_base, 1);

        // 1. RUN: `SideCall { kind: Escalate }` (knowledge_peek / decision oracle) on owner tree.
        let esc_reply = agents
            .ask(SideCall {
                session: owner_sid,
                role: crate::ModelRole::Session,
                system: "decide".into(),
                user: "check".into(),
                budget: Duration::from_secs(5),
                kind: crate::cost::CallKind::Escalate,
            })
            .await
            .expect("SideCall(Escalate) in owner tree must succeed while paused");
        assert!(!esc_reply.text.is_empty());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            reqs_base + 1
        );

        // 2. RUN: `ExplainSideCall` on owner tree via live native session actor.
        let owner_actor = agents
            .ask(LiveNativeForTest(owner_sid))
            .await
            .unwrap()
            .expect("owner native actor live");
        let explain_reply = owner_actor
            .ask(crate::approval_explain::ExplainSideCall {
                system: "explain".into(),
                user: "tool call".into(),
                budget: Duration::from_secs(5),
                max_tokens: 128,
                cancel: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .expect("ExplainSideCall in owner tree must succeed while paused");
        assert!(!explain_reply.text.is_empty());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            reqs_base + 2
        );

        // 3. RUN (past pause gate): `Compact`, `HarvestNow`, `EndlessFold`, `SideCallable`, `ResumeChild`
        // for owner-driven sessions must NOT fail with PAUSED_ERROR.
        let compact_res = agents
            .ask(crate::Compact {
                session: owner_sid,
                style: None,
                head: None,
            })
            .await;
        if let Err(e) = &compact_res {
            assert!(
                !runtime::is_paused_error(&e.to_string()),
                "Compact in owner tree must not hit PAUSED_ERROR, got: {e}"
            );
        }
        let harvest_res = owner_actor.ask(crate::loop_::HarvestNow).await;
        if let Err(e) = &harvest_res {
            assert!(
                !runtime::is_paused_error(&e.to_string()),
                "HarvestNow in owner tree must not hit PAUSED_ERROR, got: {e}"
            );
        }
        let fold_res = agents.ask(crate::EndlessFold { session: owner_sid }).await;
        if let Err(e) = &fold_res {
            assert!(
                !runtime::is_paused_error(&e.to_string()),
                "EndlessFold in owner tree must not hit PAUSED_ERROR, got: {e}"
            );
        }
        assert!(
            agents
                .ask(SideCallable { session: owner_sid })
                .await
                .is_ok(),
            "SideCallable must allow owner-driven session while paused"
        );
        // `ResumeChild` on an owner-driven session passes the pause_all gate (fails with
        // "not an external harness", NOT PAUSED_ERROR), whereas on `held_sid` it returns PAUSED_ERROR.
        let owner_rc_err = agents
            .ask(super::ResumeChild { session: owner_sid })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !runtime::is_paused_error(&owner_rc_err),
            "ResumeChild on owner-driven session must pass pause_all gate, got: {owner_rc_err}"
        );
        let held_rc_err = agents
            .ask(super::ResumeChild { session: held_sid })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            runtime::is_paused_error(&held_rc_err),
            "ResumeChild on non-owner session must return PAUSED_ERROR, got: {held_rc_err}"
        );

        // 4. HOLD / REFUSE even in owner tree: `Title`, `Consult` side calls.
        for kind in [crate::cost::CallKind::Title, crate::cost::CallKind::Consult] {
            let err = agents
                .ask(SideCall {
                    session: owner_sid,
                    role: crate::ModelRole::Session,
                    system: "bg".into(),
                    user: "bg".into(),
                    budget: Duration::from_secs(5),
                    kind,
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                runtime::is_paused_error(&err),
                "background SideCall({kind:?}) must stay refused even in owner tree, got: {err}"
            );
        }

        // 5. Non-owner session actions stay refused with PAUSED_ERROR.
        let held_compact_err = agents
            .ask(crate::Compact {
                session: held_sid,
                style: None,
                head: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(runtime::is_paused_error(&held_compact_err));
        let held_fold_err = agents
            .ask(crate::EndlessFold { session: held_sid })
            .await
            .unwrap_err()
            .to_string();
        assert!(runtime::is_paused_error(&held_fold_err));
        let _ = store;
    });
}

/// Round 5 follow-up: `deliver_spared` to a remote owner (`waits.rs:312`) passes the pause
/// gate when the child/parent belongs to an owner-driven tree spanning mesh engines.
#[test]
fn round5_deliver_spared_remote_owner_tree_forwards_while_paused() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("pause-r5-waits-remote-owner");
        let dir = scratch.path().to_path_buf();
        let db = dir.join("sessions.sqlite");
        let parent = SessionId::new();
        let child = SessionId::new();

        let (from, receipt) = {
            let remote_store = Store::open(&db, Some(mesh::EngineId("remote-engine".into())))
                .await
                .unwrap();
            remote_store
                .create_session(parent, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            remote_store
                .create_session(child, "mockgw/fake-model", Some(parent), None, None)
                .await
                .unwrap();
            let from = format!("session:{child}");
            let to = format!("session:{parent}");
            let receipt = remote_store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: None,
                    reply_to: None,
                    request_scope: None,
                    generation: 1,
                    body: "spared result for remote owner parent",
                })
                .await
                .unwrap();
            remote_store.close().await;
            (from, receipt)
        };

        let rt = Runtime::new(figment::Figment::new(), dir);
        let mut a = bare_agents(rt, Some("local-engine"), true).await;
        a.apply_pause_all(PauseAll::active(1_000, "test-engine"), false)
            .await
            .unwrap();
        // Mark the child as belonging to an owner-driven tree while paused.
        a.rt.pause_all_gate().mark_owner_driven(child, parent);

        let record = crate::PeerRecord {
            receipt: receipt.clone(),
            from,
            session: parent,
            text: "spared result for remote owner parent".into(),
            created_at: chrono::Utc::now(),
            request_scope: None,
            contact_mode: None,
            files: Vec::new(),
        };
        a.deliver_spared(record, true).await;

        let stored = a
            .store
            .exchange_receipt(receipt.id)
            .await
            .unwrap()
            .expect("exchange receipt must exist");
        assert_eq!(
            stored.state,
            crate::PeerMessageState::Failed,
            "owner-driven remote spared result must pass waits.rs:312 gate and attempt forward_peer (not stay Accepted)"
        );
    });
}

/// Round 5 / F3: coalesce key includes kind, files, and `InputId` so a `Routed` and `Quiet`
/// item with the same `(sid, text)`, or two `Routed` items with distinct `InputId` / `files`,
/// do NOT collapse into one.
#[test]
fn round5_f3_coalesce_preserves_kind_files_and_id() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents_with(true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        tools::registry::start(&a.rt).await.unwrap();
        attach_mock_gateway(&mut a, &server);
        let rt = a.rt.clone();
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let (agents, sid) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        assert!(
            agents
                .ask(PauseAllSet { paused: true })
                .await
                .unwrap()
                .paused
        );

        // (a) Same `(sid, text)` as BOTH `Routed` AND `Quiet` -> BOTH must deliver on resume!
        agents
            .ask(SendInput {
                session: Some(sid),
                text: "SHARED_TEXT".into(),
                files: Vec::new(),
                delivery: Delivery::default(),
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        agents
            .ask(InjectQuietForTest {
                to: sid,
                from: "job j1".into(),
                text: "SHARED_TEXT".into(),
                wrapped: "SHARED_TEXT".into(),
            })
            .await
            .unwrap();

        // (b) Two `Routed` items with identical text `"ID_TEXT"` but DIFFERENT `InputId`s ->
        // NEITHER may collapse into the other.
        let id1 = runtime::InputId::new();
        let id2 = runtime::InputId::new();
        for id in [id1, id2] {
            agents
                .ask(SendInput {
                    session: Some(sid),
                    text: "ID_TEXT".into(),
                    files: Vec::new(),
                    delivery: Delivery::NextTurn,
                    id: Some(id),
                    channel: None,
                    origin: None,
                })
                .await
                .unwrap();
        }

        // (c) Round 6 / Non-blocking 3: Two `Routed` items with identical text `"FILE_TEXT"`
        // and `id: None` but DISTINCT `files` -> NEITHER may collapse into the other.
        let file_a = rt.data_dir.join("f3-a.txt");
        let file_b = rt.data_dir.join("f3-b.txt");
        std::fs::write(&file_a, "alpha").unwrap();
        std::fs::write(&file_b, "beta").unwrap();
        for f in [file_a, file_b] {
            agents
                .ask(SendInput {
                    session: Some(sid),
                    text: "FILE_TEXT".into(),
                    files: vec![f],
                    delivery: Delivery::NextTurn,
                    id: None,
                    channel: None,
                    origin: None,
                })
                .await
                .unwrap();
        }

        // Resume -> deliver all held items.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();

        let mut quiet_delivered = 0usize;
        let mut turns_finished = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                Ok(Some(AgentEvent::MessageDelivered { session, from, .. }))
                    if session == sid && from == "job j1" =>
                {
                    quiet_delivered += 1;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == sid => {
                    turns_finished += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if quiet_delivered >= 1 && turns_finished >= 5 => break,
                Err(_) => {}
            }
        }

        assert_eq!(
            quiet_delivered, 1,
            "F3: Quiet item with same (sid, text) as Routed must NOT be collapsed"
        );
        let msgs = store.messages(sid).await.unwrap();
        let id_text_count = msgs
            .iter()
            .filter(|(_, m)| {
                m.role == genai::chat::ChatRole::User
                    && m.content
                        .joined_texts()
                        .is_some_and(|t| t.contains("ID_TEXT"))
            })
            .count();
        assert_eq!(
            id_text_count, 2,
            "F3: two Routed items with distinct InputIds must both be delivered, got {id_text_count}"
        );
        let file_text_count = msgs
            .iter()
            .filter(|(_, m)| {
                m.role == genai::chat::ChatRole::User
                    && m.content
                        .joined_texts()
                        .is_some_and(|t| t.contains("FILE_TEXT"))
            })
            .count();
        assert_eq!(
            file_text_count, 2,
            "F3: two Routed items with distinct files must both be delivered, got {file_text_count}"
        );
    });
}

/// Round 5 / F4: globally held `Quiet` and `Routed` items for a per-agent-paused desk stay
/// durably in `pause_all_held.json` across global resume AND crash/restart until `ResumeTree`
/// lifts that desk's per-agent pause, then deliver once and remove the file.
#[test]
fn round5_f4_per_agent_paused_quiet_and_routed_survive_crash_after_global_resume() {
    crate::with_test_registry(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
            .mount(&server)
            .await;

        let scratch = crate::test_dir("pause-r5-f4-per-agent");
        let dir = scratch.path().to_path_buf();
        let held_file = dir.join("pause_all_held.json");

        // Boot 1: create desk `ops` marked per-agent paused in `agents/ops.md`, engage global
        // `pause_all`, hold a `Quiet` AND a `Routed` item, then lift global `pause_all` OFF
        // while `ops` stays individually paused, and crash Boot 1.
        let desk = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a1 = bare_agents(rt1.clone(), None, true).await;
            {
                let cfg = std::sync::Arc::make_mut(&mut a1.cfg);
                cfg.auto_title = false;
                cfg.suggestions = false;
                cfg.knowledge_peek = false;
            }
            attach_mock_gateway(&mut a1, &server);
            let store1 = a1.store.clone();
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let desk = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            store1.set_desk(desk, Some("ops")).await.unwrap();
            std::fs::create_dir_all(dir.join("agents")).unwrap();
            std::fs::write(
                dir.join("agents/ops.md"),
                "---\npaused: true\n---\nops charter\n",
            )
            .unwrap();
            let _ = agents1.ask(super::PauseTree { desk }).await.unwrap();

            assert!(
                agents1
                    .ask(PauseAllSet { paused: true })
                    .await
                    .unwrap()
                    .paused
            );
            agents1
                .ask(InjectQuietForTest {
                    to: desk,
                    from: "job j9".into(),
                    text: "F4_QUIET_NOTICE".into(),
                    wrapped: "<message from=\"job j9\">F4_QUIET_NOTICE</message>".into(),
                })
                .await
                .unwrap();
            agents1
                .ask(SendInput {
                    session: Some(desk),
                    text: "F4_ROUTED_WAKE".into(),
                    files: Vec::new(),
                    delivery: Delivery::default(),
                    id: None,
                    channel: None,
                    origin: None,
                })
                .await
                .unwrap();
            assert!(held_file.exists());

            // Global release while `desk` is still individually paused: items must NOT deliver
            // AND `pause_all_held.json` must remain on disk!
            let _ = agents1.ask(PauseAllSet { paused: false }).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(server.received_requests().await.unwrap().len(), 0);
            assert!(
                held_file.exists(),
                "F4: pause_all_held.json must keep Quiet/Routed items for still-paused desk on disk"
            );

            agents1.kill();
            agents1.wait_for_shutdown().await;
            rt1.shutdown.cancel();
            if let Ok(mut reg) = kameo::registry::ACTOR_REGISTRY.lock() {
                reg.remove(tools::REGISTRY_ACTOR);
            }
            desk
        };

        // Boot 2 (unpaused, `ops` STILL paused via `agents/ops.md`): items still stay durable
        // on disk until `ResumeTree(desk)`, then deliver once and delete `pause_all_held.json`.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(!rt2.is_paused_all());
        tools::registry::start(&rt2).await.unwrap();
        let mut a2 = bare_agents(rt2.clone(), None, true).await;
        {
            let cfg = std::sync::Arc::make_mut(&mut a2.cfg);
            cfg.auto_title = false;
            cfg.suggestions = false;
            cfg.knowledge_peek = false;
        }
        attach_mock_gateway(&mut a2, &server);
        let store2 = a2.store.clone();
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(
            server.received_requests().await.unwrap().len(),
            0,
            "Boot 2 must not deliver while desk is still per-agent paused"
        );
        assert!(
            held_file.exists(),
            "F4: pause_all_held.json must remain on disk across unpaused boot while desk is paused"
        );

        // Lift per-agent pause -> both Quiet and Routed items deliver once and file is removed!
        let _ = agents2.ask(super::ResumeTree { desk }).await.unwrap();

        let mut quiet_seen = false;
        let mut turn_done = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::MessageDelivered { session, from, .. }))
                    if session == desk && from == "job j9" =>
                {
                    quiet_seen = true;
                }
                Ok(Some(AgentEvent::TurnFinished { session, .. })) if session == desk => {
                    turn_done = true;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if quiet_seen && turn_done => break,
                Err(_) => {}
            }
        }
        assert!(
            quiet_seen,
            "F4: durable Quiet item must deliver on ResumeTree after crash"
        );
        assert!(
            turn_done,
            "F4: durable Routed item must run a turn on ResumeTree after crash"
        );
        assert!(
            !held_file.exists(),
            "F4: pause_all_held.json must be removed once ResumeTree drains the desk's items"
        );
        let msgs = store2.messages(desk).await.unwrap();
        assert!(msgs.iter().any(|(_, m)| {
            m.content
                .joined_texts()
                .is_some_and(|t| t.contains("F4_ROUTED_WAKE"))
        }));
    });
}

/// Round 5 / F5: `deliver_pause_all_resume_trees` honours `durability.resume: ask | off`
/// instead of unconditionally auto-resuming open turns.
#[test]
fn round5_f5_deliver_pause_all_resume_trees_respects_durability_resume_ask_and_off() {
    for mode in [
        crate::durability::ResumeMode::Ask,
        crate::durability::ResumeMode::Off,
    ] {
        crate::with_test_registry(async move {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
                .mount(&server)
                .await;

            let scratch = crate::test_dir(&format!("pause-r5-f5-{mode:?}"));
            let dir = scratch.path().to_path_buf();
            let desk = SessionId::new();
            let turn = runtime::TurnId::new();
            let resume_file = dir.join("pause_all_resume_trees.json");

            // Seed an open turn on `desk` and a leftover `pause_all_resume_trees.json`
            // (as if `desk` was un-paused during global pause before a crash/resume).
            {
                let store = Store::open(&dir.join("sessions.sqlite"), None)
                    .await
                    .unwrap();
                store
                    .create_session(desk, "mockgw/fake-model", None, None, None)
                    .await
                    .unwrap();
                store
                    .append(desk, &genai::chat::ChatMessage::user("deferred open turn"))
                    .await
                    .unwrap();
                store
                    .step(
                        desk,
                        turn,
                        StepKind::InputAccepted,
                        None,
                        &serde_json::json!({ "source": "user" }),
                    )
                    .await
                    .unwrap();
                store
                    .step(
                        desk,
                        turn,
                        StepKind::Suspended,
                        None,
                        &serde_json::json!({ "reason": "shutdown", "ran_ms": 100 }),
                    )
                    .await
                    .unwrap();
                store.close().await;
                std::fs::write(&resume_file, serde_json::to_string(&vec![desk]).unwrap()).unwrap();
            }

            let rt = Runtime::new(figment::Figment::new(), dir.clone());
            tools::registry::start(&rt).await.unwrap();
            let mut a = bare_agents(rt.clone(), None, true).await;
            {
                let cfg = std::sync::Arc::make_mut(&mut a.cfg);
                cfg.durability.resume = mode;
                cfg.auto_title = false;
                cfg.suggestions = false;
                cfg.knowledge_peek = false;
            }
            attach_mock_gateway(&mut a, &server);
            let store = a.store.clone();
            let mut rx = tap(&rt).await;
            let agents = Agents::spawn(a);
            rt.subscribe::<Agents, AgentEvent>(&agents).await;
            agents.tell(super::ActivityRegistered).await.unwrap();

            tokio::time::sleep(Duration::from_millis(350)).await;
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                0,
                "F5 ({mode:?}): deliver_pause_all_resume_trees must NOT auto-resume open turns"
            );
            assert!(
                !resume_file.exists(),
                "F5 ({mode:?}): pause_all_resume_trees.json must be cleaned up after processing"
            );
            assert!(
                store.open_turn(desk).await.unwrap().is_some(),
                "F5 ({mode:?}): open turn must remain surfaced in SQLite (not auto-resumed)"
            );

            // Under `Ask`, an explicit owner `ResumeTurn` still resumes it once.
            if mode == crate::durability::ResumeMode::Ask {
                agents
                    .tell(super::ResumeTurn {
                        session: desk,
                        turn,
                        cause: None,
                        from: None,
                    })
                    .await
                    .unwrap();
                let mut done = false;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while tokio::time::Instant::now() < deadline {
                    if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                        tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                        && session == desk
                    {
                        done = true;
                        break;
                    }
                }
                assert!(
                    done,
                    "F5 (Ask): explicit owner ResumeTurn must resume the surfaced open turn"
                );
                assert_eq!(server.received_requests().await.unwrap().len(), 1);
            }

            agents.kill();
            agents.wait_for_shutdown().await;
            rt.shutdown.cancel();
        });
    }
}

/// Round 6 / Blocking 1a: an owner-driven ACP child resumes and ACTUALLY sends
/// `session/prompt` to the stub harness on `ResumeChild` while `pause_all` is ON
/// (`AcpChild::synthetic` / `queue_respawn` must pass `allow_paused: rt.is_owner_driven(id)`).
#[cfg(not(target_os = "ios"))]
#[test]
fn round6_owner_acp_child_resumes_on_resume_child_while_paused() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("round6-owner-acp-resume-child");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        let rt = Runtime::new(figment::Figment::new(), dir);
        tools::registry::start(&rt).await.unwrap();
        let a = bare_agents(rt.clone(), Some("eng-1"), true).await;
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let owner_root = SessionId::new();
        let acp_sid = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store
            .set_acp_session(acp_sid, "fake-sid-r6-resume")
            .await
            .unwrap();
        store
            .append(
                acp_sid,
                &genai::chat::ChatMessage::user("interrupted owner acp work"),
            )
            .await
            .unwrap();
        assert!(
            store.midprompt(acp_sid).await.unwrap(),
            "ACP child must look mid-prompt so ResumeChild sends Respawn"
        );

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        rt.pause_all_gate().mark_owner_driven(acp_sid, owner_root);
        assert!(rt.is_owner_driven(acp_sid));

        let resumed = agents
            .ask(super::ResumeChild { session: acp_sid })
            .await
            .expect("owner-driven ACP child must be allowed to ResumeChild while paused");
        assert_eq!(resumed, super::ChildResumed::Prompted);

        let mut finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && session == acp_sid
            {
                finished = true;
                break;
            }
        }
        assert!(rt.is_paused_all(), "pause_all must still be ON");
        assert!(
            finished,
            "owner-driven ACP child must complete its respawn prompt while paused (not stall in AcpChild::next)"
        );
        assert!(
            count_acp_prompts(&acp_log) >= 1,
            "stub ACP harness must receive session/prompt for owner ResumeChild while paused"
        );

        agents.kill();
        agents.wait_for_shutdown().await;
        rt.shutdown.cancel();
    });
}

/// Round 6 / Blocking 1b: on a paused boot, a persisted owner-driven ACP child
/// relaunches via `ActivityRegistered` -> `respawn_acp_children` -> `relaunch_acp_child`
/// -> `Respawn` and ACTUALLY sends `session/prompt` to the stub harness while STILL paused,
/// while a non-owner ACP child with an open turn stays held with 0 prompts.
#[cfg(not(target_os = "ios"))]
#[test]
fn round6_owner_acp_tree_relaunches_on_paused_boot() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("round6-owner-acp-paused-boot");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);
        let owner_root = SessionId::new();

        // Boot 1: create an owner-driven ACP child and a non-owner ACP child, both with
        // stored harness session ids and open journal turns; engage pause_all and persist
        // the owner tree before shutting down.
        let (owner_acp, non_owner_acp) = {
            let rt1 = Runtime::new(figment::Figment::new(), dir.clone());
            let a1 = bare_agents(rt1.clone(), Some("eng-1"), true).await;
            let store1 = a1.store.clone();
            let agents1 = Agents::spawn(a1);
            rt1.subscribe::<Agents, AgentEvent>(&agents1).await;

            let owner_acp = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let non_owner_acp = agents1
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;

            for (sid, hs, text) in [
                (owner_acp, "fake-sid-r6-owner", "owner acp boot work"),
                (
                    non_owner_acp,
                    "fake-sid-r6-non-owner",
                    "non-owner acp boot work",
                ),
            ] {
                store1.set_acp_session(sid, hs).await.unwrap();
                store1
                    .append(sid, &genai::chat::ChatMessage::user(text))
                    .await
                    .unwrap();
                store1
                    .step(
                        sid,
                        TurnId::new(),
                        StepKind::InputAccepted,
                        None,
                        &serde_json::json!({ "source": "input", "text": text }),
                    )
                    .await
                    .unwrap();
            }

            let st = agents1.ask(PauseAllSet { paused: true }).await.unwrap();
            assert!(st.paused);
            rt1.pause_all_gate()
                .mark_owner_driven(owner_acp, owner_root);
            assert!(
                dir.join(runtime::pause_all::PAUSE_ALL_OWNER_TREES_FILE)
                    .exists(),
                "pause_all_owner_trees.json must persist owner_acp across reboot"
            );

            agents1.kill();
            agents1.wait_for_shutdown().await;
            store1.close().await;
            (owner_acp, non_owner_acp)
        };

        // Boot 2: boots paused; ActivityRegistered relaunches ONLY owner_acp and delivers
        // its respawn prompt to the stub harness while still paused.
        let rt2 = Runtime::new(figment::Figment::new(), dir.clone());
        assert!(rt2.is_paused_all(), "Boot 2 must start paused");
        assert!(
            rt2.is_owner_driven(owner_acp),
            "Boot 2 must reload owner_acp from pause_all_owner_trees.json"
        );
        assert!(!rt2.is_owner_driven(non_owner_acp));

        tools::registry::start(&rt2).await.unwrap();
        let a2 = bare_agents(rt2.clone(), Some("eng-1"), true).await;
        let mut rx = tap(&rt2).await;
        let agents2 = Agents::spawn(a2);
        rt2.subscribe::<Agents, AgentEvent>(&agents2).await;
        agents2.tell(super::ActivityRegistered).await.unwrap();

        let mut owner_finished = false;
        let mut non_owner_finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(AgentEvent::TurnFinished { session, .. })) => {
                    if session == owner_acp {
                        owner_finished = true;
                        break;
                    }
                    if session == non_owner_acp {
                        non_owner_finished = true;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {}
            }
        }
        assert!(rt2.is_paused_all(), "pause_all must still be ON");
        assert!(
            owner_finished,
            "persisted owner-driven ACP child must relaunch and complete its respawn prompt on paused boot"
        );
        assert!(
            !non_owner_finished,
            "non-owner ACP child must NOT relaunch on paused boot"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "only the owner-driven ACP child may send session/prompt on paused boot"
        );

        agents2.kill();
        agents2.wait_for_shutdown().await;
        rt2.shutdown.cancel();
    });
}

/// Round 6 / Blocking 1c: a non-owner ACP child stays held while `pause_all` is ON
/// (both `ResumeChild` refused with `PAUSED_ERROR` and a direct `Respawn` held in
/// `AcpChild::next` until global resume). Must stay green both with and without the fix.
#[cfg(not(target_os = "ios"))]
#[test]
fn round6_non_owner_acp_child_stays_held_while_paused() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("round6-non-owner-acp-held");
        let dir = scratch.path().to_path_buf();
        let acp_log = super::tests::install_py_fake_harness(&dir);

        let rt = Runtime::new(figment::Figment::new(), dir);
        tools::registry::start(&rt).await.unwrap();
        let a = bare_agents(rt.clone(), Some("eng-1"), true).await;
        let store = a.store.clone();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;

        let acp_sid = agents
            .ask(crate::CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store
            .set_acp_session(acp_sid, "fake-sid-r6-non-owner-held")
            .await
            .unwrap();
        store
            .append(
                acp_sid,
                &genai::chat::ChatMessage::user("non-owner interrupted work"),
            )
            .await
            .unwrap();

        // Wait for pyfake harness to connect before pausing.
        tokio::time::sleep(Duration::from_millis(250)).await;
        let acp_actor = agents
            .ask(With(move |a: &mut Agents| match a.live(acp_sid) {
                Some(LiveActor::Acp(actor)) => Some(actor.clone()),
                _ => None,
            }))
            .await
            .unwrap()
            .expect("live ACP actor");

        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        assert!(!rt.is_owner_driven(acp_sid));

        // 1. ResumeChild on non-owner ACP child is refused with PAUSED_ERROR.
        let err = agents
            .ask(super::ResumeChild { session: acp_sid })
            .await
            .expect_err("ResumeChild on non-owner ACP child must be refused while paused");
        assert!(
            runtime::is_paused_error(&err.to_string()),
            "expected PAUSED_ERROR, got: {err}"
        );

        // 2. Even a direct `Respawn` on the live non-owner AcpChild stays held while paused.
        acp_actor
            .tell(crate::acp_child::Respawn(4000))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            count_acp_prompts(&acp_log),
            0,
            "non-owner ACP child Respawn must send 0 prompts to stub harness while paused"
        );

        // 3. Global resume drains the held respawn prompt exactly once.
        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        let mut finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(AgentEvent::TurnFinished { session, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && session == acp_sid
            {
                finished = true;
                break;
            }
        }
        assert!(
            finished,
            "held non-owner ACP child Respawn must drain after global resume"
        );
        assert_eq!(
            count_acp_prompts(&acp_log),
            1,
            "non-owner ACP child must send exactly 1 prompt after global resume"
        );

        agents.kill();
        agents.wait_for_shutdown().await;
        rt.shutdown.cancel();
    });
}

/// Durable parked child result pause guard (`deliver_parked_to`): while `pause_all` is ON
/// for a non-owner-driven tree, neither local flush (`DeliverParkedChildResult`) nor remote
/// forwarding claims or delivers the parked exchange — the row stays `parked = 1` until
/// global resume, when it is delivered exactly once.
#[test]
fn pause_all_holds_parked_child_result_and_delivers_once_after_resume() {
    crate::with_test_registry(async {
        // Part 1: local archived-stream parked result + DeliverParkedChildResult while paused
        // -> stays parked with 0 deliveries -> delivers exactly once to owner desk on resume.
        let (_scratch, mut a) = agents_with(true).await;
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, crate::endless::MemoryMode::Log)
            .await
            .unwrap();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        agents
            .ask(super::SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(super::ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                role: None,
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        agents
            .ask(super::ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let report_body = "parked child report held across pause_all";
        let ct = TurnId::new();
        agents
            .ask(super::PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let _ = agents.ask(super::ListActivity).await.unwrap();
        assert_eq!(
            store.parked_exchanges().await.unwrap().len(),
            1,
            "child result must be durably parked before pause_all"
        );
        while rx.try_recv().is_ok() {}

        // Engage global pause_all on this non-owner-driven tree, then flush.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        assert!(!rt.is_owner_driven(child) && !rt.is_owner_driven(desk));

        agents
            .ask(super::DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents.ask(super::ListActivity).await.unwrap();

        // While paused: parked row MUST stay parked (`parked = 1`) and ZERO deliveries occur.
        assert_eq!(
            store.parked_exchanges().await.unwrap().len(),
            1,
            "parked child result must stay parked while pause_all is ON"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted {
                session, ref text, ..
            }
            | AgentEvent::MessageDelivered {
                session, ref text, ..
            } = ev
                && text.contains(report_body)
            {
                panic!(
                    "parked child result must NOT deliver while pause_all is ON (got {session})"
                );
            }
        }

        // Resume: parked result delivers ONCE to `desk`, never to archived `s1`.
        let st = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        assert!(!st.paused);

        let mut delivered_to_desk = 0usize;
        let mut s1_reopened = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. },
                )) if text.contains(report_body) => {
                    if session == desk {
                        delivered_to_desk += 1;
                    }
                    if session == s1 {
                        s1_reopened = true;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) if delivered_to_desk > 0 => break,
                Err(_) => {}
            }
        }
        assert!(
            !s1_reopened,
            "archived stream s1 must never receive parked result on resume"
        );
        assert_eq!(
            delivered_to_desk, 1,
            "parked child result must deliver exactly once to owner desk after resume"
        );
        assert!(
            store.parked_exchanges().await.unwrap().is_empty(),
            "parked row must be claimed after resume"
        );

        // Re-issuing DeliverParkedChildResult after resume must NOT deliver a second time.
        agents
            .ask(super::DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents.ask(super::ListActivity).await.unwrap();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted { session, text, .. }
            | AgentEvent::MessageDelivered { session, text, .. } = ev
                && text.contains(report_body)
            {
                panic!("duplicate delivery after resume (got {session})");
            }
        }

        agents.kill();
        agents.wait_for_shutdown().await;
        rt.shutdown.cancel();

        // Part 2: remote-owned target while pause_all is ON must keep the row parked & Accepted
        // instead of claiming it and attempting `forward_peer`.
        let rscratch = crate::test_dir("pause-parked-remote");
        let rdir = rscratch.path().to_path_buf();
        let rdb = rdir.join("sessions.sqlite");
        let remote_target = SessionId::new();
        let remote_child = SessionId::new();
        let receipt = {
            let remote_store = Store::open(&rdb, Some(mesh::EngineId("remote-engine".into())))
                .await
                .unwrap();
            remote_store
                .create_session(remote_target, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            remote_store
                .create_session(
                    remote_child,
                    "mockgw/fake-model",
                    Some(remote_target),
                    None,
                    None,
                )
                .await
                .unwrap();
            let from = format!("session:{remote_child}");
            let to = format!("session:{remote_target}");
            let (receipt, _) = remote_store
                .park_exchange(&crate::store::communication::AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(remote_child),
                    recipient_session: Some(remote_target),
                    request_id: Some("result:remote-parked-1"),
                    reply_to: None,
                    request_scope: None,
                    generation: 1,
                    body: "parked result for remote target",
                })
                .await
                .unwrap();
            remote_store.close().await;
            receipt
        };

        let rrt = Runtime::new(figment::Figment::new(), rdir);
        let mut ra = bare_agents(rrt.clone(), Some("local-engine"), true).await;
        assert_eq!(
            ra.remote_owner(remote_target).await.as_deref(),
            Some("remote-engine"),
            "test setup: target must be owned by remote-engine"
        );
        ra.apply_pause_all(PauseAll::active(1_000, "test-engine"), false)
            .await
            .unwrap();
        ra.deliver_parked_to(remote_child, remote_target).await;

        assert_eq!(
            ra.store
                .parked_exchanges_for_child(remote_child)
                .await
                .unwrap()
                .len(),
            1,
            "deliver_parked_to must keep parked row intact for remote target while paused"
        );
        let stored = ra
            .store
            .exchange_receipt(receipt.id)
            .await
            .unwrap()
            .expect("parked receipt must still exist");
        assert_eq!(
            stored.state,
            crate::PeerMessageState::Accepted,
            "deliver_parked_to must not forward/fail remote parked exchange while paused"
        );
        rrt.shutdown.cancel();
    });
}

/// Guard 1 (`supervisor.rs` `deliver_result`): while `pause_all` is ON and neither child nor
/// remote-owned parent is owner-driven, a child's turn-final result for a parent owned by
/// another engine is NOT forwarded (`deliver_result` returns `Ok(false)` and leaves the exchange
/// `Accepted` with 0 `forward_peer` calls), and after resume it is forwarded exactly once.
#[test]
fn paused_result_for_remote_owned_parent_is_held_then_delivered_once_after_resume() {
    crate::with_test_registry(async {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let scratch = crate::test_dir("pause-remote-deliver-result");
        let dir = scratch.path().to_path_buf();

        // In-process loopback mesh switch between local-engine and remote-engine so every
        // `forward_peer` call is observed and counted without touching any live engine.
        type ForwardedCall = (SessionId, SessionId, uuid::Uuid, String);
        let net = super::peer_mesh::loopback::nodes(&["local-engine", "remote-engine"]);
        let forwarded = Arc::new(AtomicUsize::new(0));
        let captured: Arc<tokio::sync::Mutex<Vec<ForwardedCall>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let remote_loop = net[1].clone();
        let fwd_count = forwarded.clone();
        let fwd_log = captured.clone();
        let server_task = tokio::spawn(async move {
            use replica::Transport;
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            while let Ok((_, stream)) = remote_loop.accept(replica::ALPN_RPC).await {
                let fwd_count = fwd_count.clone();
                let fwd_log = fwd_log.clone();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(stream);
                    let mut line = String::new();
                    if BufReader::new(read).read_line(&mut line).await.is_ok() && !line.is_empty() {
                        let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(req["method"], super::peer_mesh::METHOD);
                        let session: SessionId =
                            serde_json::from_value(req["params"][0].clone()).unwrap();
                        let envelope: crate::PeerEnvelope =
                            serde_json::from_value(req["params"][1].clone()).unwrap();
                        let receipt = crate::PeerReceipt {
                            id: envelope.id,
                            to: format!("session:{session}"),
                            state: crate::PeerMessageState::Accepted,
                            reply_to: envelope.reply_to,
                            reply: None,
                            answered_by: None,
                            error: None,
                            task_id: None,
                        };
                        fwd_log.lock().await.push((
                            session,
                            envelope.from,
                            envelope.id,
                            envelope.text,
                        ));
                        fwd_count.fetch_add(1, Ordering::SeqCst);
                        let rp = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": receipt,
                        });
                        let _ = write.write_all(format!("{rp}\n").as_bytes()).await;
                        let _ = write.flush().await;
                    }
                });
            }
        });

        let parent = SessionId::new();
        let child = SessionId::new();
        let body = "child final result for remote parent";

        // Phase 1: pause the engine, then deliver the local child's turn-final result to a
        // parent owned by `remote-engine`. Guard 1 must hold it (`Ok(false)`, 0 forwards).
        let receipt_id = {
            let rt = Runtime::new(figment::Figment::new(), dir.clone());
            let mut a = bare_agents(rt.clone(), Some("local-engine"), true).await;
            a.transport = Some(net[0].clone());

            a.store
                .create_session(parent, "mockgw/fake-model", None, None, None)
                .await
                .unwrap();
            a.store.owned_elsewhere(parent, "remote-engine").await;
            a.store
                .create_session(
                    child,
                    "mockgw/fake-model",
                    Some(parent),
                    Some("worker"),
                    None,
                )
                .await
                .unwrap();
            a.mirror(parent).await;
            a.mirror(child).await;
            assert_eq!(
                a.remote_owner(parent).await.as_deref(),
                Some("remote-engine"),
                "test setup: parent must be owned by remote-engine"
            );
            assert!(
                a.remote_owner(child).await.is_none(),
                "test setup: child must be owned locally"
            );

            let st = a
                .apply_pause_all(PauseAll::active(1_000, "test-engine"), false)
                .await
                .unwrap();
            assert!(st.paused);
            assert!(!rt.is_owner_driven(child) && !rt.is_owner_driven(parent));

            let turn = TurnId::new();
            let delivered = a
                .deliver_result(
                    child,
                    turn,
                    parent,
                    body,
                    Some(body),
                    None,
                    false,
                    false,
                    false,
                )
                .await
                .unwrap();
            assert!(
                !delivered,
                "deliver_result must hold remote-parent result and return Ok(false) while paused"
            );
            assert_eq!(
                forwarded.load(Ordering::SeqCst),
                0,
                "forward_peer must NOT be called while pause_all is ON"
            );

            let spared = a.store.spared_child_results().await.unwrap();
            assert_eq!(
                spared.len(),
                1,
                "held child result must remain a spared accepted exchange row"
            );
            let id = spared[0].receipt.id;
            assert_eq!(
                spared[0].receipt.state,
                crate::PeerMessageState::Accepted,
                "held exchange must remain Accepted while paused"
            );
            assert!(
                !a.enqueued.contains(&id),
                "paused guard must remove exchange id from enqueued"
            );

            a.store.close().await;
            rt.shutdown.cancel();
            id
        };

        // Phase 2: paused boot on the same data dir keeps the row held; resuming via
        // `apply_pause_all(PauseAll::inactive(), false)` triggers `deliver_spared_results`
        // (`pause_all.rs`) and forwards it to `remote-engine` exactly ONCE.
        let rt2 = Runtime::new(figment::Figment::new(), dir);
        assert!(
            rt2.is_paused_all(),
            "paused state must persist across paused restart"
        );
        let mut a2 = bare_agents(rt2.clone(), Some("local-engine"), true).await;
        a2.transport = Some(net[0].clone());
        a2.mirror(parent).await;
        a2.mirror(child).await;
        assert_eq!(
            a2.remote_owner(parent).await.as_deref(),
            Some("remote-engine"),
            "parent must remain owned by remote-engine after reopen"
        );

        let open = a2.open_here().await;
        a2.deliver_spared_results(&open).await;
        assert_eq!(
            forwarded.load(Ordering::SeqCst),
            0,
            "deliver_spared_results must still hold remote-parent result while paused"
        );

        let st_off = a2
            .apply_pause_all(PauseAll::inactive(), false)
            .await
            .unwrap();
        assert_eq!(st_off, PauseAll::inactive());
        assert_eq!(
            forwarded.load(Ordering::SeqCst),
            1,
            "held remote-parent result must be forwarded exactly once after resume"
        );
        {
            let log = captured.lock().await;
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].0, parent);
            assert_eq!(log[0].1, child);
            assert_eq!(log[0].2, receipt_id);
            assert_eq!(log[0].3, body);
        }

        // Idempotent second resume must NOT duplicate the forward.
        let _ = a2
            .apply_pause_all(PauseAll::inactive(), false)
            .await
            .unwrap();
        assert_eq!(
            forwarded.load(Ordering::SeqCst),
            1,
            "idempotent resume must not duplicate remote forward"
        );

        a2.store.close().await;
        rt2.shutdown.cancel();
        server_task.abort();
    });
}

/// Guard 2 (`supervisor.rs` `ReparentChild`): reparenting a non-owner-driven child under an
/// owner-driven parent inherits owner-driven tree membership on both the store-reparent path
/// and the already-current-parent path.
#[test]
fn reparented_child_of_owner_driven_parent_inherits_owner_driven() {
    crate::with_test_registry(async {
        let (_scratch, mut a) = agents_with(true).await;
        let rt = a.rt.clone();
        let store = a.store.clone();

        let (old_parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (owner_parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);

        // Engage pause_all, then mark `owner_parent` as owner-driven.
        let st = agents.ask(PauseAllSet { paused: true }).await.unwrap();
        assert!(st.paused);
        rt.pause_all_gate()
            .mark_owner_driven(owner_parent, owner_parent);
        assert!(rt.is_owner_driven(owner_parent));
        assert!(!rt.is_owner_driven(old_parent));

        // Case 1: store-reparent path (`current_parent != Some(new_parent)`).
        let child_moved = SessionId::new();
        store
            .create_session(
                child_moved,
                "mockgw/fake-model",
                Some(old_parent),
                Some("worker-moved"),
                None,
            )
            .await
            .unwrap();
        assert!(
            !rt.is_owner_driven(child_moved),
            "child must start non-owner-driven before ReparentChild"
        );

        let moved = agents
            .ask(super::ReparentChild {
                child: child_moved,
                old_parent: Some(old_parent),
                new_parent: owner_parent,
            })
            .await
            .unwrap();
        assert!(moved, "ReparentChild must succeed for store-reparent path");
        assert_eq!(
            store.session(child_moved).await.unwrap().unwrap().parent,
            Some(owner_parent)
        );
        assert!(
            rt.is_owner_driven(child_moved),
            "reparented child must inherit owner-driven from new_parent (store-reparent path)"
        );
        assert!(
            rt.pause_all_gate()
                .same_owner_driven_tree(owner_parent, child_moved),
            "reparented child must belong to new_parent's owner-driven tree"
        );

        // Case 2: already-current-parent path (`current_parent == Some(new_parent)`).
        let child_same = SessionId::new();
        store
            .create_session(
                child_same,
                "mockgw/fake-model",
                Some(owner_parent),
                Some("worker-same"),
                None,
            )
            .await
            .unwrap();
        assert!(
            !rt.is_owner_driven(child_same),
            "second child must start non-owner-driven before idempotent ReparentChild"
        );

        let stayed = agents
            .ask(super::ReparentChild {
                child: child_same,
                old_parent: None,
                new_parent: owner_parent,
            })
            .await
            .unwrap();
        assert!(
            stayed,
            "ReparentChild must succeed for already-current-parent path"
        );
        assert!(
            rt.is_owner_driven(child_same),
            "child already under owner_parent must inherit owner-driven via ReparentChild"
        );
        assert!(
            rt.pause_all_gate()
                .same_owner_driven_tree(owner_parent, child_same),
            "already-current-parent child must belong to owner_parent's owner-driven tree"
        );

        let _ = agents.ask(PauseAllSet { paused: false }).await.unwrap();
        agents.kill();
        agents.wait_for_shutdown().await;
        rt.shutdown.cancel();
    });
}
