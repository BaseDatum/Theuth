//! Field bug (v2.42.2): Anthropic HTTP 400 "messages: text content blocks
//! must be non-empty" caused by empty/whitespace text blocks persisted in
//! session history and replayed verbatim on every subsequent request.
//!
//! Covers:
//! - Source reproduction (`user_message` with attachment + empty/whitespace text,
//!   assistant tool-use / text / thinking turns with empty/whitespace text);
//! - Wire sanitization across Anthropic Messages API, Vertex AI Claude, and
//!   Amazon Bedrock Converse Claude;
//! - Healing a pre-existing stuck SQLite session history on the next send.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{
    Binary, ChatMessage, ChatRequest, ContentPart, MessageContent, ThoughtOrigin, ThoughtSignature,
    Tool, ToolCall, ToolResponse,
};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::{Client, ModelIden, ServiceTarget};
use parking_lot::Mutex;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::backend::Backend;
use crate::frame::{Frame, Transport};
use crate::store::Store;
use crate::supervisor::Auth;

/// Minimal valid 1x1 PNG bytes so `tools::images::sniff` + `for_provider` accept it.
fn tiny_png_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&[255, 0, 0, 255]).unwrap();
    }
    out
}

fn png_binary() -> Binary {
    Binary::from_base64(
        "image/png",
        BASE64.encode(tiny_png_bytes()),
        Some("shot.png".into()),
    )
}

fn tool_call(id: &str) -> ToolCall {
    ToolCall {
        call_id: id.into(),
        fn_name: "echo".into(),
        fn_arguments: json!({"x": 1}),
        thought_signatures: None,
    }
}

fn sig(kind: AdapterKind, connection: &str, s: &str) -> ContentPart {
    ContentPart::ThoughtSignature(ThoughtSignature::new(s).with_origin(ThoughtOrigin::new(
        &ModelIden::new(kind, "claude-sonnet-4-5"),
        Some(connection),
    )))
}

struct Capture {
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Respond for Capture {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        self.bodies
            .lock()
            .push(serde_json::from_slice(&req.body).unwrap());
        ResponseTemplate::new(200).set_body_raw("", "text/event-stream")
    }
}

/// Capture the exact wire JSON body sent by `Frame::request` + `Backend::stream`
/// for a given Claude adapter (`Anthropic`, `Vertex`, or `BedrockApi`).
async fn capture_wire_body(
    kind: AdapterKind,
    transport: Transport,
    resolved: &Resolved,
    history: &[ChatMessage],
) -> Value {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(Capture {
            bodies: bodies.clone(),
        })
        .mount(&server)
        .await;

    let endpoint = match kind {
        AdapterKind::Anthropic => format!("{}/v1/", server.uri()),
        AdapterKind::Vertex => format!("{}/v1/projects/p/locations/global/", server.uri()),
        AdapterKind::BedrockApi | AdapterKind::BedrockSigv4 => format!("{}/", server.uri()),
        other => panic!("unexpected adapter kind {other:?}"),
    };
    let client = Client::builder()
        .with_service_target_resolver(ServiceTargetResolver::from_resolver_fn(
            move |mut t: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                t.model.adapter_kind = kind;
                t.endpoint = Endpoint::from_owned(endpoint.clone());
                t.auth = AuthData::Key("test-key".into());
                Ok(t)
            },
        ))
        .build()
        .unwrap();

    let dir = crate::test_dir("empty-text-wire");
    let backend = Backend::Genai {
        client,
        auth: Auth::stub(dir.path()),
    };
    let tool = Tool::new("echo").with_schema(json!({"type": "object"}));
    let frame = Frame {
        tools: std::slice::from_ref(&tool),
        system: "sys",
        head: None,
        history,
        trailer: None,
        vision: true,
        strip_reasoning: false,
        max_tokens: None,
    };
    let (req, opts) = frame.request(transport, SessionId::new(), None);
    let mut stream = backend
        .stream(resolved, req, &opts, SessionId::new())
        .await
        .unwrap();
    while let Some(ev) = stream.next().await {
        if ev.is_err() {
            break;
        }
    }
    bodies.lock().pop().expect("captured wire request body")
}

/// Assert Anthropic / Vertex Messages API wire invariants:
/// 1. No empty or whitespace-only text content (string or `{"type":"text","text":...}`).
/// 2. No empty `content: []` array on any message.
/// 3. Every `tool_result` has non-empty content and no empty/whitespace text blocks.
/// 4. Roles alternate (`user` / `assistant`).
/// 5. Tool pairs (`tool_use` -> immediately following `tool_result`) are intact.
fn assert_valid_anthropic_wire(label: &str, body: &Value) {
    let msgs = body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{label}: missing messages array: {body}"));
    assert!(!msgs.is_empty(), "{label}: empty messages array: {body}");

    let mut prev_role: Option<&str> = None;
    let mut pending_tool_uses: BTreeSet<String> = BTreeSet::new();

    for (i, msg) in msgs.iter().enumerate() {
        let role = msg["role"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: msg[{i}] missing role: {body}"));
        if let Some(prev) = prev_role {
            assert_ne!(
                prev, role,
                "{label}: roles do not alternate at msg[{i}] ({prev} -> {role}): {body}"
            );
        }
        prev_role = Some(role);

        let content = &msg["content"];
        let mut msg_tool_uses: BTreeSet<String> = BTreeSet::new();
        let mut msg_tool_results: BTreeSet<String> = BTreeSet::new();

        match content {
            Value::String(s) => {
                assert!(
                    !s.trim().is_empty(),
                    "{label}: msg[{i}] has empty/whitespace string content {s:?}: {body}"
                );
            }
            Value::Array(blocks) => {
                assert!(
                    !blocks.is_empty(),
                    "{label}: msg[{i}] has empty content array []: {body}"
                );
                for (j, block) in blocks.iter().enumerate() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default();
                            assert!(
                                !text.trim().is_empty(),
                                "{label}: msg[{i}].content[{j}] has empty/whitespace text block {text:?}: {body}"
                            );
                        }
                        Some("tool_use") => {
                            let id = block["id"].as_str().unwrap_or_default();
                            assert!(!id.is_empty(), "{label}: empty tool_use id: {body}");
                            msg_tool_uses.insert(id.to_owned());
                        }
                        Some("tool_result") => {
                            let id = block["tool_use_id"].as_str().unwrap_or_default();
                            assert!(!id.is_empty(), "{label}: empty tool_use_id: {body}");
                            msg_tool_results.insert(id.to_owned());
                            match &block["content"] {
                                Value::String(s) => {
                                    assert!(
                                        !s.trim().is_empty(),
                                        "{label}: msg[{i}].content[{j}] tool_result has empty/whitespace string content {s:?}: {body}"
                                    );
                                }
                                Value::Array(inner) => {
                                    assert!(
                                        !inner.is_empty(),
                                        "{label}: msg[{i}].content[{j}] tool_result has empty content array: {body}"
                                    );
                                    for (k, sub) in inner.iter().enumerate() {
                                        if sub["type"].as_str() == Some("text") {
                                            let text = sub["text"].as_str().unwrap_or_default();
                                            assert!(
                                                !text.trim().is_empty(),
                                                "{label}: msg[{i}].content[{j}].content[{k}] tool_result has empty/whitespace text {text:?}: {body}"
                                            );
                                        }
                                    }
                                }
                                other => panic!(
                                    "{label}: msg[{i}].content[{j}] unexpected tool_result content {other}: {body}"
                                ),
                            }
                        }
                        _ => {}
                    }
                }
            }
            other => panic!("{label}: msg[{i}] unexpected content {other}: {body}"),
        }

        if !pending_tool_uses.is_empty() {
            assert_eq!(
                role, "user",
                "{label}: tool_use must be followed by user tool_result at msg[{i}]: {body}"
            );
            assert_eq!(
                msg_tool_results, pending_tool_uses,
                "{label}: tool_use/tool_result mismatch at msg[{i}]: {body}"
            );
            pending_tool_uses.clear();
        } else {
            assert!(
                msg_tool_results.is_empty(),
                "{label}: orphan tool_result at msg[{i}]: {body}"
            );
        }
        pending_tool_uses = msg_tool_uses;
    }
    assert!(
        pending_tool_uses.is_empty(),
        "{label}: unmatched trailing tool_use {pending_tool_uses:?}: {body}"
    );
}

/// Assert Bedrock Converse API wire invariants (same rules in Converse schema).
fn assert_valid_bedrock_wire(label: &str, body: &Value) {
    let msgs = body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{label}: missing messages array: {body}"));
    assert!(!msgs.is_empty(), "{label}: empty messages array: {body}");

    let mut prev_role: Option<&str> = None;
    let mut pending_tool_uses: BTreeSet<String> = BTreeSet::new();

    for (i, msg) in msgs.iter().enumerate() {
        let role = msg["role"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: msg[{i}] missing role: {body}"));
        if let Some(prev) = prev_role {
            assert_ne!(
                prev, role,
                "{label}: roles do not alternate at msg[{i}] ({prev} -> {role}): {body}"
            );
        }
        prev_role = Some(role);

        let blocks = msg["content"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: msg[{i}] content is not array: {body}"));
        assert!(
            !blocks.is_empty(),
            "{label}: msg[{i}] has empty content array []: {body}"
        );

        let mut msg_tool_uses: BTreeSet<String> = BTreeSet::new();
        let mut msg_tool_results: BTreeSet<String> = BTreeSet::new();

        for (j, block) in blocks.iter().enumerate() {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                assert!(
                    !text.trim().is_empty(),
                    "{label}: msg[{i}].content[{j}] has empty/whitespace text {text:?}: {body}"
                );
            }
            if let Some(tu) = block.get("toolUse") {
                let id = tu["toolUseId"].as_str().unwrap_or_default();
                assert!(!id.is_empty(), "{label}: empty toolUseId: {body}");
                msg_tool_uses.insert(id.to_owned());
            }
            if let Some(tr) = block.get("toolResult") {
                let id = tr["toolUseId"].as_str().unwrap_or_default();
                assert!(
                    !id.is_empty(),
                    "{label}: empty toolResult toolUseId: {body}"
                );
                msg_tool_results.insert(id.to_owned());
                let inner = tr["content"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{label}: toolResult missing content array: {body}"));
                assert!(
                    !inner.is_empty(),
                    "{label}: empty toolResult content: {body}"
                );
                for (k, sub) in inner.iter().enumerate() {
                    if let Some(text) = sub.get("text").and_then(Value::as_str) {
                        assert!(
                            !text.trim().is_empty(),
                            "{label}: msg[{i}].content[{j}].toolResult.content[{k}] has empty/whitespace text {text:?}: {body}"
                        );
                    }
                }
            }
        }

        if !pending_tool_uses.is_empty() {
            assert_eq!(
                role, "user",
                "{label}: toolUse must be followed by user toolResult at msg[{i}]: {body}"
            );
            assert_eq!(
                msg_tool_results, pending_tool_uses,
                "{label}: toolUse/toolResult mismatch at msg[{i}]: {body}"
            );
            pending_tool_uses.clear();
        } else {
            assert!(
                msg_tool_results.is_empty(),
                "{label}: orphan toolResult at msg[{i}]: {body}"
            );
        }
        pending_tool_uses = msg_tool_uses;
    }
    assert!(
        pending_tool_uses.is_empty(),
        "{label}: unmatched trailing toolUse {pending_tool_uses:?}: {body}"
    );
}

fn anthropic_resolved() -> Resolved {
    Resolved {
        id: "anthropic/claude-sonnet-4-5".into(),
        genai: "anthropic::claude-sonnet-4-5".into(),
        provider: Some("anthropic".into()),
        model: None,
    }
}

fn vertex_resolved() -> Resolved {
    Resolved {
        id: "google-vertex-anthropic/claude-sonnet-4-5".into(),
        genai: "vertex::claude-sonnet-4-5".into(),
        provider: Some("google-vertex-anthropic".into()),
        model: None,
    }
}

fn bedrock_resolved() -> Resolved {
    Resolved {
        id: "amazon-bedrock/anthropic.claude-sonnet-4-5-20250929-v1:0".into(),
        genai: "bedrock_api::anthropic.claude-sonnet-4-5-20250929-v1:0".into(),
        provider: Some("amazon-bedrock".into()),
        model: None,
    }
}

fn empty_input(text: &str, files: Vec<PathBuf>) -> Input {
    Input {
        text: text.to_owned(),
        channel: None,
        context: Vec::new(),
        files,
        replay: None,
        ticket: None,
        scope: None,
        peer: None,
        defer: false,
        advisory: None,
        passive: false,
        persist_when_idle: false,
    }
}

/// Source reproduction: sending an image attachment with empty or whitespace-only
/// text (the common case within 5 minutes of the last `<time>` stamp) persisted
/// `ContentPart::Text("")` / `ContentPart::Text("   \n")` next to the binary part.
#[tokio::test]
async fn source_user_message_omits_empty_text_beside_attachment() {
    let dir = crate::test_dir("empty-text-attach-src");
    let png = dir.path().join("shot.png");
    std::fs::write(&png, tiny_png_bytes()).unwrap();

    for raw in ["", "   ", "\n\t "] {
        let msg = user_message(empty_input(raw, vec![png.clone()])).await;
        for part in msg.content.parts() {
            if let ContentPart::Text(t) = part {
                assert!(
                    !t.trim().is_empty(),
                    "user_message persisted empty/whitespace text part {t:?} for raw={raw:?}: {:?}",
                    msg.content.parts()
                );
            }
        }
        assert!(
            msg.content.iter().any(ContentPart::is_binary),
            "binary attachment must be preserved"
        );
    }

    // Empty/whitespace user input with no files gets the non-empty placeholder, never "".
    for raw in ["", "  \n"] {
        let msg = user_message(empty_input(raw, Vec::new())).await;
        assert_eq!(
            msg.content.first_text(),
            Some(crate::frame::EMPTY_PLACEHOLDER)
        );
    }

    // Empty context entries are filtered out too.
    let mut with_ctx = empty_input("hi", Vec::new());
    with_ctx.context = vec![String::new(), "   ".into(), "parent view".into()];
    let msg = user_message(with_ctx).await;
    assert_eq!(msg.content.texts(), vec!["parent view", "hi"]);
}

/// Source fix for assistant turns: `strip_empty_text_parts` drops empty/whitespace
/// text alongside tool calls or thinking blocks, and reduces whitespace-only replies
/// to empty so `Turn::round` does not persist a bad assistant row.
#[test]
fn source_assistant_turns_strip_empty_text_parts() {
    // 1. Tool-use turn with interstitial "\n\n" text delta from Claude thinking.
    let tool_turn = MessageContent::from_parts(vec![
        sig(AdapterKind::Anthropic, "anthropic", "sig-1"),
        ContentPart::ReasoningContent("plan".into()),
        ContentPart::Text("\n\n".into()),
        ContentPart::ToolCall(tool_call("toolu_src")),
    ]);
    let cleaned = crate::frame::strip_empty_text_parts(tool_turn);
    assert!(
        cleaned.texts().is_empty(),
        "empty text must be stripped: {cleaned:?}"
    );
    assert_eq!(cleaned.tool_calls().len(), 1);
    assert_eq!(cleaned.reasoning_contents(), vec!["plan"]);

    // 2. Whitespace-only final reply becomes empty -> loop treats as empty reply, not persisted.
    let blank_reply = MessageContent::from_parts(vec![ContentPart::Text("  \n\t ".into())]);
    assert!(crate::frame::strip_empty_text_parts(blank_reply).is_empty());

    // 3. Thinking-only turn with trailing empty text keeps thinking and drops "".
    let thinking_turn = MessageContent::from_parts(vec![
        sig(AdapterKind::Anthropic, "anthropic", "sig-2"),
        ContentPart::ReasoningContent("hmm".into()),
        ContentPart::Text(String::new()),
    ]);
    let cleaned = crate::frame::strip_empty_text_parts(thinking_turn);
    assert!(cleaned.texts().is_empty(), "{cleaned:?}");
    assert_eq!(cleaned.reasoning_contents(), vec!["hmm"]);
}

/// Direct `Backend::stream` calls that bypass `Frame::request` (e.g., `ModelCompactor`)
/// still pass through the shared `sanitize_for_wire` filter on Anthropic, Vertex, and Bedrock.
#[tokio::test]
async fn backend_stream_sanitizes_requests_without_frame() {
    for (pname, kind, resolved) in [
        ("anthropic", AdapterKind::Anthropic, anthropic_resolved()),
        ("vertex", AdapterKind::Vertex, vertex_resolved()),
        ("bedrock", AdapterKind::BedrockApi, bedrock_resolved()),
    ] {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Capture {
                bodies: bodies.clone(),
            })
            .mount(&server)
            .await;
        let endpoint = match kind {
            AdapterKind::Anthropic => format!("{}/v1/", server.uri()),
            AdapterKind::Vertex => format!("{}/v1/projects/p/locations/global/", server.uri()),
            AdapterKind::BedrockApi => format!("{}/", server.uri()),
            _ => unreachable!(),
        };
        let client = Client::builder()
            .with_service_target_resolver(ServiceTargetResolver::from_resolver_fn(
                move |mut t: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                    t.model.adapter_kind = kind;
                    t.endpoint = Endpoint::from_owned(endpoint.clone());
                    t.auth = AuthData::Key("test-key".into());
                    Ok(t)
                },
            ))
            .build()
            .unwrap();
        let dir = crate::test_dir("empty-text-direct-stream");
        let backend = Backend::Genai {
            client,
            auth: Auth::stub(dir.path()),
        };
        let req = ChatRequest::new(vec![
            ChatMessage::user(""),
            ChatMessage::assistant(MessageContent::from_parts(vec![
                ContentPart::Text("  ".into()),
                ContentPart::ToolCall(tool_call("c_direct")),
            ])),
            ChatMessage::from(vec![ToolResponse::new("c_direct", "   ")]),
            ChatMessage::assistant(""),
            ChatMessage::user("go"),
        ]);
        let mut s = backend
            .stream(
                &resolved,
                req,
                &genai::chat::ChatOptions::default(),
                SessionId::new(),
            )
            .await
            .unwrap();
        while let Some(ev) = s.next().await {
            if ev.is_err() {
                break;
            }
        }
        let body = bodies.lock().pop().expect("captured body");
        if kind == AdapterKind::BedrockApi {
            assert_valid_bedrock_wire(&format!("{pname}/direct_stream"), &body);
        } else {
            assert_valid_anthropic_wire(&format!("{pname}/direct_stream"), &body);
        }
    }
}

/// Wire tests across Anthropic, Vertex Claude, and Bedrock Claude for every
/// malformed empty/whitespace history shape.
#[tokio::test]
async fn claude_builders_never_send_empty_text_blocks() {
    let providers = [
        (
            "anthropic",
            AdapterKind::Anthropic,
            Transport::Anthropic,
            anthropic_resolved(),
        ),
        (
            "vertex",
            AdapterKind::Vertex,
            Transport::Plain,
            vertex_resolved(),
        ),
        (
            "bedrock",
            AdapterKind::BedrockApi,
            Transport::Plain,
            bedrock_resolved(),
        ),
    ];

    for (pname, kind, transport, resolved) in &providers {
        let conn = resolved.provider.as_deref().unwrap();
        let cases: Vec<(&str, Vec<ChatMessage>)> = vec![
            (
                "empty_assistant_text",
                vec![
                    ChatMessage::user("hi"),
                    ChatMessage::assistant(""),
                    ChatMessage::user("still there?"),
                ],
            ),
            (
                "whitespace_assistant_text",
                vec![
                    ChatMessage::user("hi"),
                    ChatMessage::assistant("  \n\t "),
                    ChatMessage::user("still there?"),
                ],
            ),
            (
                "empty_text_beside_tool_use",
                vec![
                    ChatMessage::user("run echo"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        ContentPart::Text(String::new()),
                        ContentPart::ToolCall(tool_call("toolu_1")),
                    ])),
                    ChatMessage::from(vec![ToolResponse::new("toolu_1", "ok")]),
                    ChatMessage::assistant("done"),
                    ChatMessage::user("thanks"),
                ],
            ),
            (
                "whitespace_text_beside_tool_use",
                vec![
                    ChatMessage::user("run echo"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        ContentPart::Text("  \n\n".into()),
                        ContentPart::ToolCall(tool_call("toolu_2")),
                    ])),
                    ChatMessage::from(vec![ToolResponse::new("toolu_2", "ok")]),
                    ChatMessage::assistant("done"),
                    ChatMessage::user("thanks"),
                ],
            ),
            (
                "empty_user_turn",
                vec![
                    ChatMessage::user(""),
                    ChatMessage::assistant("hello"),
                    ChatMessage::user("   "),
                ],
            ),
            (
                "attachment_only_user_with_empty_text_part",
                vec![
                    ChatMessage::user(MessageContent::from_parts(vec![
                        ContentPart::Text(String::new()),
                        ContentPart::Binary(png_binary()),
                    ])),
                    ChatMessage::assistant("nice picture"),
                    ChatMessage::user("what color?"),
                ],
            ),
            (
                "empty_tool_result_text",
                vec![
                    ChatMessage::user("run quiet"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        ContentPart::ToolCall(tool_call("toolu_3")),
                    ])),
                    ChatMessage::from(vec![ToolResponse::new("toolu_3", "")]),
                    ChatMessage::assistant("ran"),
                    ChatMessage::user("ok"),
                ],
            ),
            (
                "whitespace_tool_result_with_image",
                vec![
                    ChatMessage::user("screenshot"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        ContentPart::ToolCall(tool_call("toolu_4")),
                    ])),
                    ChatMessage::from(vec![
                        ToolResponse::new("toolu_4", "   \n").with_images(vec![png_binary()]),
                    ]),
                    ChatMessage::assistant("saw it"),
                    ChatMessage::user("great"),
                ],
            ),
            (
                "thinking_only_assistant_with_empty_text",
                vec![
                    ChatMessage::user("think"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        sig(*kind, conn, "sig-own"),
                        ContentPart::ReasoningContent("deep thoughts".into()),
                        ContentPart::Text(String::new()),
                    ])),
                    ChatMessage::user("answer?"),
                ],
            ),
            (
                "thinking_only_assistant_with_foreign_signature",
                vec![
                    ChatMessage::user("think"),
                    ChatMessage::assistant(MessageContent::from_parts(vec![
                        sig(AdapterKind::OpenAIResp, "openai", "sig-foreign"),
                        ContentPart::ReasoningContent("foreign thoughts".into()),
                    ])),
                    ChatMessage::user("answer?"),
                ],
            ),
        ];

        for (cname, history) in cases {
            let label = format!("{pname}/{cname}");
            let body = capture_wire_body(*kind, *transport, resolved, &history).await;
            if matches!(kind, AdapterKind::BedrockApi | AdapterKind::BedrockSigv4) {
                assert_valid_bedrock_wire(&label, &body);
            } else {
                assert_valid_anthropic_wire(&label, &body);
            }
        }
    }
}

/// Stored stuck session (persisted in SQLite by v2.42.2) heals automatically on
/// the next send with no user action across Anthropic, Vertex, and Bedrock.
#[tokio::test]
async fn stored_stuck_history_heals_on_next_send() {
    let store = Store::open_memory().await.unwrap();
    let id = SessionId::new();
    store
        .create_session(id, "anthropic/claude-sonnet-4-5", None, None, None)
        .await
        .unwrap();

    // Persist the exact stuck shapes a v2.42.2 session can hold in SQLite.
    let stuck_rows = vec![
        ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text(String::new()),
            ContentPart::Binary(png_binary()),
        ])),
        ChatMessage::assistant(MessageContent::from_parts(vec![
            sig(AdapterKind::Anthropic, "anthropic", "sig-1"),
            ContentPart::ReasoningContent("checking".into()),
            ContentPart::Text("\n\n".into()),
            ContentPart::ToolCall(tool_call("toolu_stuck")),
        ])),
        ChatMessage::from(vec![ToolResponse::new("toolu_stuck", "")]),
        ChatMessage::assistant("   "),
        ChatMessage::user("hello again after update"),
    ];
    for m in &stuck_rows {
        store.append(id, m).await.unwrap();
    }

    let (_, _, rows) = store.frame(id).await.unwrap();
    let history: Vec<ChatMessage> = rows.into_iter().map(|(_, m)| m).collect();

    for (pname, kind, transport, resolved) in [
        (
            "anthropic",
            AdapterKind::Anthropic,
            Transport::Anthropic,
            anthropic_resolved(),
        ),
        (
            "vertex",
            AdapterKind::Vertex,
            Transport::Plain,
            vertex_resolved(),
        ),
        (
            "bedrock",
            AdapterKind::BedrockApi,
            Transport::Plain,
            bedrock_resolved(),
        ),
    ] {
        let body = capture_wire_body(kind, transport, &resolved, &history).await;
        if matches!(kind, AdapterKind::BedrockApi | AdapterKind::BedrockSigv4) {
            assert_valid_bedrock_wire(&format!("{pname}/stuck_history"), &body);
        } else {
            assert_valid_anthropic_wire(&format!("{pname}/stuck_history"), &body);
        }
    }
}
