//! Regression tests for provider tool-call ID collisions and missing/empty IDs.
//!
//! Providers such as vLLM/SGLang (`chatcmpl-tool-00000310` counter that resets on
//! server restart), Gemini, and OpenAI-compatible gateways can emit duplicate tool
//! call IDs across turns, duplicate IDs within a single parallel batch, or empty /
//! omitted IDs. Theuth must assign session-unique, provider-safe IDs before
//! streaming UI events, journaling to `tool_calls`, or building `ToolResponse`s,
//! while keeping wire `tool_use`/`tool_result` pairing consistent across turns
//! and store reloads for both OpenAI-style and Anthropic-style adapters.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use genai::adapter::AdapterKind;
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::{Client, ServiceTarget};
use kameo::actor::Spawn as _;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tools::{ErasedTool, Risk, ToolCx, ToolOutput, ToolSpec};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::vision_fallback_tests::{Harness, MAIN_USAGE, Sink, body, sse};
use super::*;
use crate::durability::CallState;
use crate::durability::journal::StoreJournal;

const PROBE: &str = "id_probe";

struct IdProbeTool;

impl ErasedTool for IdProbeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: PROBE.into(),
            description: "echo tag".into(),
            schema: json!({
                "type": "object",
                "properties": { "tag": { "type": "string" } },
                "required": ["tag"]
            }),
            risk: Risk::ReadOnly,
            direct: true,
            returns: "str".into(),
        }
    }

    fn call(&self, args: Value, _cx: ToolCx) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        Box::pin(async move {
            let tag = args["tag"].as_str().unwrap_or("missing");
            Ok(ToolOutput::ok(format!("ok:{tag}")))
        })
    }
}

async fn start_registry(dir: &Path, store: &Store) -> ActorRef<ToolRegistry> {
    let cfg = figment::Figment::new().merge(figment::providers::Serialized::defaults(json!({
        "tools": {"policy": {"read_only": "allow", "mutating": "allow", "destructive": "allow"}}
    })));
    let reg_rt = Runtime::new(cfg, dir.to_path_buf());
    let registry = tools::registry::start(&reg_rt).await.unwrap();
    registry
        .ask(tools::registry::RegisterTool(Arc::new(IdProbeTool)))
        .await
        .unwrap();
    registry
        .ask(tools::InstallJournal(Arc::new(StoreJournal(Arc::new(
            store.clone(),
        )))))
        .await
        .unwrap();
    registry
}

fn is_provider_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && !id.contains('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// One scripted OpenAI Chat Completions SSE response.
#[derive(Clone)]
enum OpenAiReply {
    /// Emit one or more tool calls in parallel. `Option<&str>` for `id`:
    /// `Some(s)` emits `"id": s` (including `""` or `"   "`), `None` omits `"id"`.
    ToolCalls(Vec<(Option<String>, String, Value)>),
    Text(String),
}

struct ScriptedOpenAi {
    replies: Vec<OpenAiReply>,
    idx: AtomicUsize,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl ScriptedOpenAi {
    fn new(replies: Vec<OpenAiReply>) -> (Self, Arc<Mutex<Vec<Value>>>) {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                replies,
                idx: AtomicUsize::new(0),
                bodies: bodies.clone(),
            },
            bodies,
        )
    }
}

impl Respond for ScriptedOpenAi {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        self.bodies.lock().push(body(req));
        let i = self.idx.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .get(i)
            .unwrap_or_else(|| panic!("unexpected OpenAI request #{i}"));
        match reply {
            OpenAiReply::Text(text) => sse(text, "stop", MAIN_USAGE),
            OpenAiReply::ToolCalls(calls) => {
                let chunk = |choices: Value| {
                    json!({
                        "id": "c",
                        "object": "chat.completion.chunk",
                        "model": "m",
                        "choices": choices
                    })
                };
                let mut chunks = Vec::new();
                for (slot, (id, name, args)) in calls.iter().enumerate() {
                    let mut tc = json!({
                        "index": slot,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args.to_string(),
                        }
                    });
                    if let Some(id) = id {
                        tc["id"] = json!(id);
                    }
                    chunks.push(chunk(json!([{
                        "index": 0,
                        "delta": { "role": "assistant", "tool_calls": [tc] },
                        "finish_reason": null
                    }])));
                }
                chunks.push(chunk(json!([{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "tool_calls"
                }])));
                chunks.push(json!({
                    "id": "c",
                    "object": "chat.completion.chunk",
                    "model": "m",
                    "choices": [],
                    "usage": {
                        "prompt_tokens": MAIN_USAGE.0,
                        "completion_tokens": MAIN_USAGE.1,
                        "total_tokens": MAIN_USAGE.0 + MAIN_USAGE.1
                    }
                }));
                let body = chunks
                    .iter()
                    .map(|c| format!("data: {c}\n\n"))
                    .collect::<String>()
                    + "data: [DONE]\n\n";
                ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
            }
        }
    }
}

/// One scripted Anthropic Messages API SSE response.
#[derive(Clone)]
enum AnthropicReply {
    ToolUses(Vec<(String, String, Value)>),
    Text(String),
}

struct ScriptedAnthropic {
    replies: Vec<AnthropicReply>,
    idx: AtomicUsize,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl ScriptedAnthropic {
    fn new(replies: Vec<AnthropicReply>) -> (Self, Arc<Mutex<Vec<Value>>>) {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                replies,
                idx: AtomicUsize::new(0),
                bodies: bodies.clone(),
            },
            bodies,
        )
    }
}

impl Respond for ScriptedAnthropic {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        self.bodies.lock().push(body(req));
        let i = self.idx.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .get(i)
            .unwrap_or_else(|| panic!("unexpected Anthropic request #{i}"));
        let ev = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
        let mut out = String::new();
        out.push_str(&ev(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": format!("msg_{i}"),
                    "role": "assistant",
                    "content": [],
                    "usage": {"input_tokens": 20, "output_tokens": 1}
                }
            }),
        ));
        match reply {
            AnthropicReply::Text(text) => {
                out.push_str(&ev(
                    "content_block_start",
                    json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                ));
                out.push_str(&ev(
                    "content_block_delta",
                    json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
                ));
                out.push_str(&ev(
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": 0}),
                ));
                out.push_str(&ev(
                    "message_delta",
                    json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
                ));
            }
            AnthropicReply::ToolUses(calls) => {
                for (slot, (id, name, input)) in calls.iter().enumerate() {
                    out.push_str(&ev(
                        "content_block_start",
                        json!({
                            "type": "content_block_start",
                            "index": slot,
                            "content_block": {
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": {}
                            }
                        }),
                    ));
                    out.push_str(&ev(
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": slot,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": input.to_string()
                            }
                        }),
                    ));
                    out.push_str(&ev(
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": slot}),
                    ));
                }
                out.push_str(&ev(
                    "message_delta",
                    json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 10}}),
                ));
            }
        }
        out.push_str(&ev("message_stop", json!({"type": "message_stop"})));
        ResponseTemplate::new(200).set_body_raw(out, "text/event-stream")
    }
}

/// Assert OpenAI Chat Completions wire invariants for tool calls & tool responses:
/// every tool_call has a non-empty unique `id` across the request, and every assistant
/// tool_call batch is immediately followed by matching `role: "tool"` messages with
/// identical `tool_call_id`s 1-to-1.
fn assert_openai_wire_tool_pairs(label: &str, req: &Value) -> Vec<Vec<String>> {
    let msgs = req["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{label}: missing messages: {req}"));
    let mut all_ids = HashSet::new();
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut pending: Vec<String> = Vec::new();

    for (i, m) in msgs.iter().enumerate() {
        let role = m["role"].as_str().unwrap_or("");
        if role == "assistant" {
            assert!(
                pending.is_empty(),
                "{label}: unanswered tool_calls before msg[{i}]: {pending:?}"
            );
            if let Some(tcs) = m.get("tool_calls").and_then(Value::as_array) {
                let mut batch = Vec::new();
                for tc in tcs {
                    let id = tc["id"].as_str().unwrap_or("").to_owned();
                    assert!(
                        is_provider_safe_id(&id),
                        "{label}: unsafe/empty OpenAI tool_call id {id:?}"
                    );
                    assert!(
                        all_ids.insert(id.clone()),
                        "{label}: duplicate OpenAI tool_call id {id:?} across request"
                    );
                    batch.push(id.clone());
                    pending.push(id);
                }
                batches.push(batch);
            }
        } else if role == "tool" {
            let id = m["tool_call_id"].as_str().unwrap_or("");
            let pos = pending
                .iter()
                .position(|p| p == id)
                .unwrap_or_else(|| panic!("{label}: unmatched tool_call_id {id:?} at msg[{i}]"));
            pending.remove(pos);
        } else if !pending.is_empty() {
            panic!("{label}: non-tool role {role:?} at msg[{i}] while {pending:?} unanswered");
        }
    }
    assert!(
        pending.is_empty(),
        "{label}: trailing unanswered tool_calls: {pending:?}"
    );
    batches
}

/// Assert Anthropic Messages wire invariants:
/// every `tool_use` has a non-empty unique `id` across the request, and the immediately
/// following `user` message carries matching `tool_result.tool_use_id`s 1-to-1.
fn assert_anthropic_wire_tool_pairs(label: &str, req: &Value) -> Vec<Vec<String>> {
    let msgs = req["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{label}: missing messages: {req}"));
    let mut all_ids = HashSet::new();
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut pending: Vec<String> = Vec::new();

    for (i, m) in msgs.iter().enumerate() {
        let role = m["role"].as_str().unwrap_or("");
        let mut uses = Vec::new();
        let mut results = Vec::new();
        if let Some(blocks) = m["content"].as_array() {
            for b in blocks {
                match b["type"].as_str() {
                    Some("tool_use") => {
                        let id = b["id"].as_str().unwrap_or("").to_owned();
                        assert!(
                            is_provider_safe_id(&id),
                            "{label}: unsafe/empty Anthropic tool_use id {id:?}"
                        );
                        assert!(
                            all_ids.insert(id.clone()),
                            "{label}: duplicate Anthropic tool_use id {id:?} across request"
                        );
                        uses.push(id);
                    }
                    Some("tool_result") => {
                        let id = b["tool_use_id"].as_str().unwrap_or("").to_owned();
                        assert!(
                            is_provider_safe_id(&id),
                            "{label}: unsafe/empty Anthropic tool_use_id {id:?}"
                        );
                        results.push(id);
                    }
                    _ => {}
                }
            }
        }
        if !pending.is_empty() {
            assert_eq!(
                role, "user",
                "{label}: expected user tool_result at msg[{i}]"
            );
            let want: BTreeSet<String> = pending.drain(..).collect();
            let got: BTreeSet<String> = results.into_iter().collect();
            assert_eq!(
                got, want,
                "{label}: tool_use/tool_result mismatch at msg[{i}]"
            );
        } else {
            assert!(
                results.is_empty(),
                "{label}: orphan tool_result {results:?} at msg[{i}]"
            );
        }
        if !uses.is_empty() {
            assert_eq!(
                role, "assistant",
                "{label}: tool_use on non-assistant msg[{i}]"
            );
            batches.push(uses.clone());
            pending = uses;
        }
    }
    assert!(
        pending.is_empty(),
        "{label}: trailing unanswered Anthropic tool_uses: {pending:?}"
    );
    batches
}

async fn all_tool_calls(
    store: &Store,
    session: SessionId,
) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT call_id, name, state, output FROM tool_calls WHERE session_id = ? ORDER BY at_seq, rowid",
    )
    .bind(session.to_string())
    .fetch_all(store.pool())
    .await
    .unwrap()
}

async fn run_openai_turn(h: &mut Harness, prompt: &str) -> Vec<AgentEvent> {
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    turn.run(tid, vec![h.input(prompt, false)]).await;
    h.drain().await
}

#[test]
fn same_call_id_across_two_turns_openai_test() {
    crate::with_test_registry(same_call_id_across_two_turns_openai());
}

#[test]
fn parallel_duplicate_call_ids_in_one_turn_openai_test() {
    crate::with_test_registry(parallel_duplicate_call_ids_in_one_turn_openai());
}

#[test]
fn missing_and_empty_call_ids_openai_test() {
    crate::with_test_registry(missing_and_empty_call_ids_openai());
}

#[test]
fn anthropic_round_trip_cross_turn_parallel_and_empty_test() {
    crate::with_test_registry(anthropic_round_trip_cross_turn_parallel_and_empty());
}

#[test]
fn store_preexisting_tool_call_collision_without_history_test() {
    crate::with_test_registry(store_preexisting_tool_call_collision_without_history());
}

async fn same_call_id_across_two_turns_openai() {
    let dup = "chatcmpl-tool-00000310";
    let (fake, bodies) = ScriptedOpenAi::new(vec![
        OpenAiReply::ToolCalls(vec![(
            Some(dup.into()),
            PROBE.into(),
            json!({"tag": "turn1"}),
        )]),
        OpenAiReply::Text("done turn 1".into()),
        OpenAiReply::ToolCalls(vec![(
            Some(dup.into()),
            PROBE.into(),
            json!({"tag": "turn2"}),
        )]),
        OpenAiReply::Text("done turn 2".into()),
        OpenAiReply::Text("done turn 3".into()),
    ]);
    let mut h = Harness::new(fake).await;
    let _reg = start_registry(&h.dir, &h.store).await;

    let ev1 = run_openai_turn(&mut h, "run turn 1").await;
    assert!(
        !ev1.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "turn 1 emitted unexpected error: {ev1:?}"
    );

    let ev2 = run_openai_turn(&mut h, "run turn 2").await;
    assert!(
        !ev2.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "turn 2 emitted unexpected error: {ev2:?}"
    );

    // Reload from store and verify Turn 3 replays consistent history.
    let ev3 = run_openai_turn(&mut h, "run turn 3").await;
    assert!(
        !ev3.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "turn 3 emitted unexpected error: {ev3:?}"
    );

    // No durable error cards recorded.
    let errs = h.store.errors(h.id).await.unwrap();
    assert!(errs.is_empty(), "expected no stored errors, got {errs:?}");

    // Both calls persisted in tool_calls with distinct IDs and their own outputs.
    let rows = all_tool_calls(&h.store, h.id).await;
    assert_eq!(rows.len(), 2, "expected 2 tool_calls rows, got {rows:?}");
    assert_eq!(
        rows[0].0, dup,
        "first turn should preserve non-colliding provider id"
    );
    assert_eq!(rows[0].2, CallState::Finished.as_str());
    assert_eq!(rows[0].3.as_deref(), Some("ok:turn1"));
    assert_ne!(rows[1].0, dup, "second turn colliding id must be rewritten");
    assert!(
        is_provider_safe_id(&rows[1].0),
        "rewritten id must be provider-safe: {}",
        rows[1].0
    );
    assert_eq!(rows[1].2, CallState::Finished.as_str());
    assert_eq!(rows[1].3.as_deref(), Some("ok:turn2"));

    // Turn 2 streaming pending/started/finished events must all use the same rewritten call_id.
    let t2_id = &rows[1].0;
    let pending_ids: Vec<&str> = ev2
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCallPending { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    let started_ids: Vec<&str> = ev2
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCallStarted { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    let finished_ids: Vec<&str> = ev2
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCallFinished { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        pending_ids,
        vec![t2_id.as_str()],
        "ToolCallPending must match rewritten id"
    );
    assert_eq!(
        started_ids,
        vec![t2_id.as_str()],
        "ToolCallStarted must match rewritten id"
    );
    assert_eq!(
        finished_ids,
        vec![t2_id.as_str()],
        "ToolCallFinished must match rewritten id"
    );

    // Store messages must retain BOTH Assistant ToolCall rows paired with their ToolResponse rows.
    let msgs = h.store.messages(h.id).await.unwrap();
    let asst_ids: Vec<String> = msgs
        .iter()
        .flat_map(|(_, m)| {
            m.content
                .tool_calls()
                .into_iter()
                .map(|c| c.call_id.clone())
        })
        .collect();
    let resp_ids: Vec<String> = msgs
        .iter()
        .flat_map(|(_, m)| {
            m.content
                .tool_responses()
                .into_iter()
                .map(|r| r.call_id.clone())
        })
        .collect();
    assert_eq!(asst_ids, vec![dup.to_owned(), t2_id.clone()]);
    assert_eq!(resp_ids, vec![dup.to_owned(), t2_id.clone()]);

    // Captured wire requests on Turn 2 Round 2 (req #3) and Turn 3 (req #4) must pair consistently.
    let captured = bodies.lock().clone();
    assert_eq!(captured.len(), 5);
    let b3 = assert_openai_wire_tool_pairs("turn2-round2", &captured[3]);
    assert_eq!(b3, vec![vec![dup.to_owned()], vec![t2_id.clone()]]);
    let b4 = assert_openai_wire_tool_pairs("turn3-reloaded", &captured[4]);
    assert_eq!(b4, vec![vec![dup.to_owned()], vec![t2_id.clone()]]);
}

async fn parallel_duplicate_call_ids_in_one_turn_openai() {
    let (fake, bodies) = ScriptedOpenAi::new(vec![
        OpenAiReply::ToolCalls(vec![
            (Some("call_0".into()), PROBE.into(), json!({"tag": "first"})),
            (
                Some("call_0".into()),
                PROBE.into(),
                json!({"tag": "second"}),
            ),
        ]),
        OpenAiReply::Text("both done".into()),
    ]);
    let mut h = Harness::new(fake).await;
    let _reg = start_registry(&h.dir, &h.store).await;

    let ev = run_openai_turn(&mut h, "run two parallel with same id").await;
    assert!(
        !ev.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "parallel duplicate turn emitted error: {ev:?}"
    );
    assert!(h.store.errors(h.id).await.unwrap().is_empty());

    let rows = all_tool_calls(&h.store, h.id).await;
    assert_eq!(rows.len(), 2, "expected 2 tool_calls rows, got {rows:?}");
    assert_eq!(rows[0].0, "call_0");
    assert_ne!(rows[1].0, "call_0");
    assert!(is_provider_safe_id(&rows[1].0));
    assert_eq!(rows[0].3.as_deref(), Some("ok:first"));
    assert_eq!(rows[1].3.as_deref(), Some("ok:second"));

    let captured = bodies.lock().clone();
    assert_eq!(captured.len(), 2);
    let batches = assert_openai_wire_tool_pairs("parallel-dup-round2", &captured[1]);
    assert_eq!(batches, vec![vec!["call_0".to_owned(), rows[1].0.clone()]]);
}

async fn missing_and_empty_call_ids_openai() {
    let (fake, bodies) = ScriptedOpenAi::new(vec![
        // Turn 1: empty and whitespace IDs in parallel
        OpenAiReply::ToolCalls(vec![
            (Some(String::new()), PROBE.into(), json!({"tag": "empty"})),
            (Some("   ".into()), PROBE.into(), json!({"tag": "blank"})),
        ]),
        OpenAiReply::Text("t1 done".into()),
        // Turn 2: omitted id field (genai synthesizes "call_0")
        OpenAiReply::ToolCalls(vec![(None, PROBE.into(), json!({"tag": "omitted1"}))]),
        OpenAiReply::Text("t2 done".into()),
        // Turn 3: omitted id field again (genai synthesizes "call_0" again -> collision)
        OpenAiReply::ToolCalls(vec![(None, PROBE.into(), json!({"tag": "omitted2"}))]),
        OpenAiReply::Text("t3 done".into()),
    ]);
    let mut h = Harness::new(fake).await;
    let _reg = start_registry(&h.dir, &h.store).await;

    for prompt in ["t1", "t2", "t3"] {
        let ev = run_openai_turn(&mut h, prompt).await;
        assert!(
            !ev.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
            "missing/empty id turn {prompt} emitted error: {ev:?}"
        );
    }
    assert!(h.store.errors(h.id).await.unwrap().is_empty());

    let rows = all_tool_calls(&h.store, h.id).await;
    assert_eq!(rows.len(), 4, "expected 4 tool_calls rows, got {rows:?}");
    let unique: HashSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(unique.len(), 4, "all 4 call_ids must be distinct: {rows:?}");
    for (id, _, state, _) in &rows {
        assert!(is_provider_safe_id(id), "unsafe id {id:?}");
        assert_eq!(state, CallState::Finished.as_str());
    }
    let outputs: Vec<Option<&str>> = rows.iter().map(|r| r.3.as_deref()).collect();
    assert_eq!(
        outputs,
        vec![
            Some("ok:empty"),
            Some("ok:blank"),
            Some("ok:omitted1"),
            Some("ok:omitted2"),
        ]
    );

    let captured = bodies.lock().clone();
    assert_eq!(captured.len(), 6);
    let batches = assert_openai_wire_tool_pairs("missing-empty-final", &captured[5]);
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0].len(), 2);
    assert_eq!(batches[1].len(), 1);
    assert_eq!(batches[2].len(), 1);
}

async fn anthropic_round_trip_cross_turn_parallel_and_empty() {
    let scratch = crate::test_dir("anthropic-callid");
    let dir = scratch.path().to_path_buf();
    std::fs::write(
        dir.join("models.json"),
        json!({
            "anthropic": {
                "id": "anthropic",
                "name": "Anthropic",
                "models": {
                    "claude-sonnet-4-5": {
                        "id": "claude-sonnet-4-5",
                        "name": "Claude Sonnet 4.5",
                        "limit": {"context": 200_000, "output": 8_192},
                        "tool_call": true,
                        "image": true
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let (fake, bodies) = ScriptedAnthropic::new(vec![
        // Turn 1: single tool_use with id "toolu_dup"
        AnthropicReply::ToolUses(vec![(
            "toolu_dup".into(),
            PROBE.into(),
            json!({"tag": "a1"}),
        )]),
        AnthropicReply::Text("a1 done".into()),
        // Turn 2: two parallel tool_uses BOTH with id "toolu_dup"
        AnthropicReply::ToolUses(vec![
            ("toolu_dup".into(), PROBE.into(), json!({"tag": "a2"})),
            ("toolu_dup".into(), PROBE.into(), json!({"tag": "a3"})),
        ]),
        AnthropicReply::Text("a23 done".into()),
        // Turn 3: empty tool_use id
        AnthropicReply::ToolUses(vec![(String::new(), PROBE.into(), json!({"tag": "a4"}))]),
        AnthropicReply::Text("a4 done".into()),
        // Turn 4: reload from store and replay full history
        AnthropicReply::Text("a5 done".into()),
    ]);

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(fake)
        .mount(&server)
        .await;
    let endpoint = format!("{}/v1/", server.uri());
    let client = Client::builder()
        .with_service_target_resolver(ServiceTargetResolver::from_resolver_fn(
            move |mut t: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                t.model.adapter_kind = AdapterKind::Anthropic;
                t.endpoint = Endpoint::from_owned(endpoint.clone());
                t.auth = AuthData::Key("test-key".into());
                Ok(t)
            },
        ))
        .build()
        .unwrap();

    let store = Store::open(&dir.join("sessions.sqlite"), None)
        .await
        .unwrap();
    let session_id = SessionId::new();
    store
        .create_session(session_id, "anthropic/claude-sonnet-4-5", None, None, None)
        .await
        .unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.clone());
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let sink = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
    rt.subscribe::<Sink, AgentEvent>(&sink).await;
    let catalog = Arc::new(models::Catalog::load(&dir));
    let _reg = start_registry(&dir, &store).await;

    let model = catalog
        .resolve("anthropic/claude-sonnet-4-5", &|_| true)
        .unwrap();

    for prompt in ["turn 1", "turn 2", "turn 3", "turn 4"] {
        let (epoch, head, history) = store.frame(session_id).await.unwrap();
        let cfg = AgentConfig {
            suggestions: false,
            ..AgentConfig::default()
        };
        let mut session = Session::new(
            session_id,
            0,
            (model.clone(), None),
            None,
            SessionState::resume(epoch, head, history),
            Arc::new(cfg),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            store.clone(),
            client.clone(),
            Auth::stub(&dir),
            rt.clone(),
            catalog.clone(),
            None,
            Arc::new(Semaphore::new(1)),
            SessionResources::durable_arc(&dir),
        );
        let tid = TurnId::new();
        let turn = Turn::new(
            session.shared.clone(),
            Some(tid),
            CancellationToken::new(),
            session.state.take().unwrap(),
        );
        let input = Input {
            text: prompt.to_owned(),
            channel: None,
            context: Vec::new(),
            files: Vec::new(),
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
        turn.run(tid, vec![input]).await;
        tokio::task::yield_now().await;
        while let Ok(ev) = events.try_recv() {
            assert!(
                !matches!(ev, AgentEvent::Error { .. }),
                "Anthropic turn {prompt} emitted error: {ev:?}"
            );
        }
    }

    assert!(store.errors(session_id).await.unwrap().is_empty());

    let rows = all_tool_calls(&store, session_id).await;
    assert_eq!(
        rows.len(),
        4,
        "expected 4 Anthropic tool_calls, got {rows:?}"
    );
    assert_eq!(
        rows[0].0, "toolu_dup",
        "first Anthropic turn preserves original provider id"
    );
    let unique: HashSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        unique.len(),
        4,
        "all 4 Anthropic call_ids must be distinct: {rows:?}"
    );
    let outputs: Vec<Option<&str>> = rows.iter().map(|r| r.3.as_deref()).collect();
    assert_eq!(
        outputs,
        vec![Some("ok:a1"), Some("ok:a2"), Some("ok:a3"), Some("ok:a4")]
    );

    let captured = bodies.lock().clone();
    assert_eq!(captured.len(), 7);
    let b_t1_r2 = assert_anthropic_wire_tool_pairs("anthropic-t1-r2", &captured[1]);
    assert_eq!(b_t1_r2, vec![vec!["toolu_dup".to_owned()]]);
    let b_t2_r2 = assert_anthropic_wire_tool_pairs("anthropic-t2-r2", &captured[3]);
    assert_eq!(
        b_t2_r2,
        vec![
            vec!["toolu_dup".to_owned()],
            vec![rows[1].0.clone(), rows[2].0.clone()],
        ]
    );
    let b_t4_reloaded = assert_anthropic_wire_tool_pairs("anthropic-t4-reloaded", &captured[6]);
    assert_eq!(
        b_t4_reloaded,
        vec![
            vec!["toolu_dup".to_owned()],
            vec![rows[1].0.clone(), rows[2].0.clone()],
            vec![rows[3].0.clone()],
        ]
    );
}

async fn store_preexisting_tool_call_collision_without_history() {
    let dup = "chatcmpl-tool-000002fe";
    let (fake, bodies) = ScriptedOpenAi::new(vec![
        OpenAiReply::ToolCalls(vec![(
            Some(dup.into()),
            PROBE.into(),
            json!({"tag": "after_restart"}),
        )]),
        OpenAiReply::Text("done after restart".into()),
    ]);
    let mut h = Harness::new(fake).await;
    let _reg = start_registry(&h.dir, &h.store).await;

    // Seed an older finished tool_calls row in SQLite that is NOT in the active history
    // (as happens after compaction/trimming in a long-lived session like Save List Agent).
    let old_turn = TurnId::new();
    sqlx::query(
        "INSERT INTO tool_calls (session_id, call_id, turn_id, at_seq, name, args, risk, state, finished_at, output, is_error) \
         VALUES (?, ?, ?, 0, 'python', '{}', 'read_only', 'finished', '2026-12-16T20:10:59Z', 'old-2026-12-16-output', 0)",
    )
    .bind(h.id.to_string())
    .bind(dup)
    .bind(old_turn.to_string())
    .execute(h.store.pool())
    .await
    .unwrap();

    let ev = run_openai_turn(&mut h, "new turn after server restart").await;
    assert!(
        !ev.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "preexisting collision emitted error: {ev:?}"
    );
    assert!(h.store.errors(h.id).await.unwrap().is_empty());

    let rows = all_tool_calls(&h.store, h.id).await;
    assert_eq!(
        rows.len(),
        2,
        "expected old + new tool_calls rows, got {rows:?}"
    );
    assert_eq!(rows[0].0, dup);
    assert_eq!(
        rows[0].3.as_deref(),
        Some("old-2026-12-16-output"),
        "historical tool_calls row must never be overwritten"
    );
    assert_ne!(rows[1].0, dup);
    assert!(is_provider_safe_id(&rows[1].0));
    assert_eq!(rows[1].3.as_deref(), Some("ok:after_restart"));

    let captured = bodies.lock().clone();
    assert_eq!(captured.len(), 2);
    let batches = assert_openai_wire_tool_pairs("preexisting-round2", &captured[1]);
    assert_eq!(batches, vec![vec![rows[1].0.clone()]]);
}
