//! Task 01a2589c-e717: knowledge hints follow the action.
//!
//! 1. `hint_query` includes tool names alongside their arguments.
//! 2. Trigger tools (`task_create`, `task_update`, `task_draft`, `task_move`,
//!    `spawn_subagent`, `escalate`, `send_message`) immediately query
//!    `knowledge.hint_for` bypassing `hint_rounds`, appending matched hints to
//!    the tool's own result so the model can correct on the next round.
//! 3. Hints already shown in the session (`state.hinted`) are never repeated.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tools::{ErasedTool, ToolCx};
use wiremock::{Request, Respond, ResponseTemplate};

use super::vision_fallback_tests::{FINAL, Harness, MAIN_USAGE, body, sse, sse_tool_call};
use super::*;

/// Minimal direct stub tool for driving a real `Turn` through `ToolRegistry`.
struct StubTool {
    name: &'static str,
    risk: Risk,
    reply: &'static str,
}

impl ErasedTool for StubTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "stub".into(),
            schema: json!({"type": "object"}),
            risk: self.risk,
            direct: true,
            returns: "str".into(),
        }
    }

    fn call(&self, _: Value, _: ToolCx) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        let reply = self.reply;
        Box::pin(async move { Ok(ToolOutput::ok(reply)) })
    }
}

/// Scripted responder: yields one tool call per round from `script`, then
/// answers `FINAL`, while capturing every provider request body.
struct Scripted {
    script: Vec<(String, String, Value)>,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Respond for Scripted {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = body(req);
        let idx = {
            let mut log = self.requests.lock().unwrap();
            let idx = log.len();
            log.push(b);
            idx
        };
        if let Some((call_id, name, args)) = self.script.get(idx) {
            sse_tool_call(call_id, name, &args.to_string())
        } else {
            sse(FINAL, "stop", MAIN_USAGE)
        }
    }
}

/// All tool responses for `call_id` in `history`.
fn tool_response_for(history: &[(i64, ChatMessage)], call_id: &str) -> Option<String> {
    history.iter().find_map(|(_, m)| {
        m.content
            .tool_responses()
            .into_iter()
            .find(|r| r.call_id == call_id)
            .map(|r| r.content.clone())
    })
}

/// Start a registry with `echo`, `task_create`, and `task_update` plus main knowledge.
async fn start_env(dir: &Path) -> Arc<Knowledge> {
    let cfg = figment::Figment::new().merge(figment::providers::Serialized::defaults(json!({
        "tools": {"policy": {"read_only": "allow", "mutating": "allow", "destructive": "allow"}}
    })));
    let reg_rt = Runtime::new(cfg, dir.to_path_buf());
    let registry = tools::registry::start(&reg_rt).await.unwrap();
    for (name, risk, reply) in [
        ("echo", Risk::ReadOnly, "echo ok"),
        (
            "task_create",
            Risk::Mutating,
            r#"{"id":"t-1","state":"todo"}"#,
        ),
        (
            "task_update",
            Risk::Mutating,
            r#"{"id":"t-1","updated":true}"#,
        ),
    ] {
        registry
            .ask(tools::registry::RegisterTool(Arc::new(StubTool {
                name,
                risk,
                reply,
            })))
            .await
            .unwrap();
    }
    super::vision_fallback_tests::start_main_knowledge(&reg_rt).await;
    ActorRef::<KnowledgeActor>::lookup(KNOWLEDGE_ACTOR)
        .unwrap()
        .unwrap()
        .ask(knowledge::Handle)
        .await
        .unwrap()
}

#[test]
fn hint_query_includes_tool_names_and_args() {
    let create = ToolCall {
        call_id: "c1".into(),
        fn_name: "task_create".into(),
        fn_arguments: json!({
            "title": "Cut over staging",
            "brief": "Run the staging cutover checklist",
            "owner": "agent:ops",
        }),
        thought_signatures: None,
    };
    let spawn = ToolCall {
        call_id: "c2".into(),
        fn_name: "spawn_subagent".into(),
        fn_arguments: json!({ "task": "Verify canary metrics" }),
        thought_signatures: None,
    };
    let history = vec![
        (1, ChatMessage::user("Morning triage")),
        (
            2,
            ChatMessage::user("<knowledge>\n- `facts/old`\n</knowledge>"),
        ),
        (3, ChatMessage::from(vec![create, spawn])),
        (
            4,
            ChatMessage::from(vec![ToolResponse::new("c1", "hidden tool output")]),
        ),
    ];
    let q = hint_query(&history);
    assert!(
        q.contains("task_create"),
        "hint_query must include tool name `task_create`, got: {q:?}"
    );
    assert!(
        q.contains("spawn_subagent"),
        "hint_query must include tool name `spawn_subagent`, got: {q:?}"
    );
    assert!(
        q.contains("staging cutover checklist"),
        "hint_query must include tool args, got: {q:?}"
    );
    assert!(
        q.contains("Verify canary metrics"),
        "hint_query must include second tool args, got: {q:?}"
    );
    assert!(!q.contains("facts/old"), "wrapped note leaked: {q:?}");
    assert!(
        !q.contains("hidden tool output"),
        "tool result leaked: {q:?}"
    );
}

#[test]
fn trigger_tool_result_carries_matching_procedure() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("hint-trigger-proc");
        let knowledge = start_env(scratch.path()).await;
        knowledge
            .put(
                knowledge::Put {
                    id: "procedures/staging-cutover-checklist".into(),
                    type_: "procedure".into(),
                    title: "Staging cutover checklist".into(),
                    description: Some(
                        "Verify maintenance window and rollback plan before staging cutover"
                            .into(),
                    ),
                    tags: vec!["staging".into(), "cutover".into(), "task".into()],
                    body: "Before creating a staging cutover task, verify the maintenance window and rollback plan."
                        .into(),
                    ..Default::default()
                },
                knowledge::Source::User,
            )
            .await
            .unwrap();

        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let responder = Scripted {
            script: vec![
                // Round 0: non-trigger tool.
                ("c0".into(), "echo".into(), json!({"text": "ping"})),
                // Round 1 (well under hint_rounds = 4): trigger tool whose brief matches the procedure.
                (
                    "c1".into(),
                    "task_create".into(),
                    json!({
                        "title": "Run staging cutover",
                        "owner": "agent:ops",
                        "state": "todo",
                        "brief": "Execute the staging cutover checklist on west cluster",
                    }),
                ),
            ],
            requests: requests.clone(),
        };

        let mut h = Harness::new(responder).await;
        let (mut turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
        assert_eq!(
            turn.shared.cfg.knowledge.hint_rounds, 4,
            "default hint_rounds must be 4"
        );
        let input = "Help me with morning triage.";
        turn.input_text = input.into();

        let state = turn.run(tid, vec![h.input(input, false)]).await;
        h.drain().await;

        // Round 0 incoming message did not match the procedure.
        let round0_note = state.history.iter().any(|(_, m)| {
            text_of(&m.content).contains("procedures/staging-cutover-checklist")
                && m.role == ChatRole::User
        });
        assert!(
            !round0_note,
            "procedure must be absent from round-0 user/knowledge notes"
        );

        let echo_res = tool_response_for(&state.history, "c0").expect("round-0 echo response");
        assert!(
            !echo_res.contains("procedures/staging-cutover-checklist"),
            "non-trigger tool result must not carry procedure: {echo_res:?}"
        );

        let create_res =
            tool_response_for(&state.history, "c1").expect("round-1 task_create response");
        assert!(
            create_res.contains("procedures/staging-cutover-checklist"),
            "round-1 task_create result must carry matching procedure with hint_rounds=4, got: {create_res:?}"
        );
        assert!(
            create_res.contains("Staging cutover checklist"),
            "round-1 task_create result must carry procedure title, got: {create_res:?}"
        );

        // The model's round-2 request sees the procedure directly in the tool message.
        {
            let reqs = requests.lock().unwrap();
            assert_eq!(reqs.len(), 3, "expected 3 model calls (round 0, 1, 2)");
            let round2_tool_msg = reqs[2]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "tool" && m["tool_call_id"] == "c1")
                .expect("round-2 request must include c1 tool message");
            assert!(
                round2_tool_msg["content"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("procedures/staging-cutover-checklist"),
                "round-2 model request must deliver the procedure in the task_create tool result: {round2_tool_msg}"
            );
        }

        assert!(
            state
                .hinted
                .contains("procedures/staging-cutover-checklist"),
            "shown procedure must be recorded in state.hinted"
        );
        let stats = knowledge
            .stats(&["procedures/staging-cutover-checklist".to_owned()])
            .await
            .unwrap();
        assert_eq!(stats[0].shown, 1, "impression must be recorded once");
    });
}

#[test]
fn trigger_tool_hint_already_shown_is_not_repeated() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("hint-trigger-dedup");
        let knowledge = start_env(scratch.path()).await;
        knowledge
            .put(
                knowledge::Put {
                    id: "procedures/release-freeze-protocol".into(),
                    type_: "procedure".into(),
                    title: "Release freeze protocol".into(),
                    description: Some("Require release manager signoff during release freeze".into()),
                    tags: vec!["release".into(), "freeze".into()],
                    body: "During a release freeze, every deployment task needs release manager signoff."
                        .into(),
                    ..Default::default()
                },
                knowledge::Source::User,
            )
            .await
            .unwrap();
        knowledge
            .put(
                knowledge::Put {
                    id: "procedures/oncall-handoff-notes".into(),
                    type_: "procedure".into(),
                    title: "Oncall handoff notes".into(),
                    description: Some("Include pager rotation summary in oncall handoff".into()),
                    tags: vec!["oncall".into(), "handoff".into()],
                    body: "Every oncall handoff must include the pager rotation summary.".into(),
                    ..Default::default()
                },
                knowledge::Source::User,
            )
            .await
            .unwrap();

        // Scenario A: trigger tool matches a procedure once; a second trigger tool
        // matching the same procedure in the same session does NOT repeat it.
        // Scenario B (same session): a procedure already shown by round-0 input
        // hints is NOT repeated when a trigger tool later matches it.
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let responder = Scripted {
            script: vec![
                // Round 0: task_create matches both procedures — oncall-handoff was
                // already shown at round 0, while release-freeze is new.
                (
                    "c0".into(),
                    "task_create".into(),
                    json!({
                        "title": "Release freeze deployment and oncall handoff",
                        "owner": "agent:ops",
                        "state": "todo",
                        "brief": "Coordinate release freeze protocol and oncall handoff notes",
                    }),
                ),
                // Round 1: task_update again matches release-freeze — must NOT repeat it.
                (
                    "c1".into(),
                    "task_update".into(),
                    json!({
                        "id": "t-1",
                        "title": "Release freeze deployment",
                        "brief": "Follow release freeze protocol for deployment",
                    }),
                ),
            ],
            requests: requests.clone(),
        };

        let mut h = Harness::new(responder).await;
        let (mut turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
        // Incoming message matches `procedures/oncall-handoff-notes` at round 0.
        let input = "Let us prepare the oncall handoff notes for this shift.";
        turn.input_text = input.into();

        let state = turn.run(tid, vec![h.input(input, false)]).await;
        h.drain().await;

        let round0_has_oncall = state.history.iter().any(|(_, m)| {
            m.role == ChatRole::User
                && text_of(&m.content).contains("procedures/oncall-handoff-notes")
        });
        assert!(
            round0_has_oncall,
            "round-0 <knowledge> note must have shown procedures/oncall-handoff-notes"
        );

        let c0_res = tool_response_for(&state.history, "c0").expect("c0 task_create response");
        assert!(
            c0_res.contains("procedures/release-freeze-protocol"),
            "first matching trigger tool must include procedures/release-freeze-protocol, got: {c0_res:?}"
        );
        assert!(
            !c0_res.contains("procedures/oncall-handoff-notes"),
            "hint already shown at round 0 must not be repeated in trigger tool result: {c0_res:?}"
        );

        let c1_res = tool_response_for(&state.history, "c1").expect("c1 task_update response");
        assert!(
            !c1_res.contains("procedures/release-freeze-protocol"),
            "hint already shown by earlier trigger tool must not be repeated: {c1_res:?}"
        );
        assert!(
            !c1_res.contains("procedures/oncall-handoff-notes"),
            "hint already shown at round 0 must still not be repeated: {c1_res:?}"
        );

        let stats = knowledge
            .stats(&[
                "procedures/release-freeze-protocol".to_owned(),
                "procedures/oncall-handoff-notes".to_owned(),
            ])
            .await
            .unwrap();
        assert_eq!(stats[0].shown, 1, "release-freeze shown count must be 1");
        assert_eq!(stats[1].shown, 1, "oncall-handoff shown count must be 1");
    });
}
