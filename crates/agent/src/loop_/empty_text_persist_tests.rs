//! v2.42.2 follow-up: the `Turn::round` persistence path strips empty text
//! parts before the assistant row reaches the store, driven through a real
//! [`Turn`] against the fake OpenAI-compatible provider of
//! [`super::vision_fallback_tests`]. Round 1 streams a `"\n\n"` text delta
//! beside a tool call (the interstitial whitespace Claude-style streams emit);
//! round 2, after the tool result, streams a whitespace-only final reply. The
//! stored rows must carry no empty text, and the next request's wire body
//! (built by `frame::sanitize_for_wire`) must carry no blank content either.
//! One tokio test: the tool registry is a process-global actor.

use serde_json::{Value, json};
use wiremock::{Request, Respond, ResponseTemplate};

use super::vision_fallback_tests::{Harness, body};
use super::*;

/// Blank content the streams below emit.
const BLANK: &str = "\n\n";
const WHITESPACE_REPLY: &str = "  \n\t ";

/// One OpenAI SSE reply: optional text delta, optional tool call, the finish chunk, usage, `[DONE]`.
fn stream(text: Option<&str>, tool: Option<(&str, &str)>, finish: &str) -> ResponseTemplate {
    let chunk = |choices: Value| json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices});
    let mut body = String::new();
    if let Some(t) = text {
        body += &format!(
            "data: {}\n\n",
            chunk(
                json!([{"index": 0, "delta": {"role": "assistant", "content": t}, "finish_reason": null}])
            )
        );
    }
    if let Some((id, name)) = tool {
        body += &format!(
            "data: {}\n\n",
            chunk(
                json!([{"index": 0, "delta": {"role": "assistant", "tool_calls": [
                {"index": 0, "id": id, "type": "function",
                 "function": {"name": name, "arguments": "{}"}}
            ]}, "finish_reason": null}])
            )
        );
    }
    body += &format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        chunk(json!([{"index": 0, "delta": {}, "finish_reason": finish}])),
        json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
               "usage": {"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14}}),
    );
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Round 1 (no `tool` message yet): `"\n\n"` + a tool call. Round 2: a
/// whitespace-only `stop`. A request carrying `"after"` (the next turn): `ok`.
struct Script;

impl Respond for Script {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = body(req);
        let messages = b["messages"].as_array().cloned().unwrap_or_default();
        let last_user = messages
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .map(|m| m["content"].to_string())
            .unwrap_or_default();
        if last_user.contains("after") {
            return stream(Some("ok"), None, "stop");
        }
        if !messages.iter().any(|m| m["role"] == "tool") {
            return stream(
                Some(BLANK),
                Some(("call_blank_1", "nope_tool")),
                "tool_calls",
            );
        }
        stream(Some(WHITESPACE_REPLY), None, "stop")
    }
}

/// Every text part of `content` that is empty or whitespace-only.
fn blank_texts(content: &MessageContent) -> Vec<String> {
    content
        .parts()
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text(t) if t.trim().is_empty() => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn round_persists_assistant_rows_without_empty_text() {
    crate::with_test_registry(scenario());
}

async fn scenario() {
    let scratch = crate::test_dir("empty-text-persist-reg");
    let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    tools::registry::start(&reg_rt).await.unwrap();

    let mut h = Harness::new(Script).await;
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    turn.run(tid, vec![h.input("go", false)]).await;
    let events = h.drain().await;
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Error { message, .. } if message.contains("model returned an empty reply")
        )),
        "a whitespace-only final reply is an empty reply: {events:#?}"
    );

    let rows = h.store.messages(h.id).await.unwrap();
    let assistants: Vec<&ChatMessage> = rows
        .iter()
        .map(|(_, m)| m)
        .filter(|m| m.role == ChatRole::Assistant)
        .collect();
    // Only the tool-use row: the whitespace-only reply is not recorded.
    assert_eq!(assistants.len(), 1, "{rows:#?}");
    let tool_use = assistants[0];
    assert_eq!(
        tool_use.content.tool_calls().len(),
        1,
        "the tool call survives the strip: {tool_use:?}"
    );
    for (_, m) in &rows {
        assert!(
            blank_texts(&m.content).is_empty(),
            "no stored row carries empty text: {m:?}"
        );
    }

    // The next turn replays the stored rows; its wire body carries no blank
    // content (an empty assistant message would get `EMPTY_PLACEHOLDER`).
    // The OpenAI wire writes a tool-call-only assistant turn as `content: ""`
    // beside `tool_calls`: that is the adapter's shape, not a stored text.
    let (turn, tid) = h.turn("openai/textonly", CancellationToken::new()).await;
    turn.run(tid, vec![h.input("after", false)]).await;
    h.drain().await;
    let reqs = h.requests().await;
    let last = reqs.last().expect("the next turn's request");
    for m in last["messages"].as_array().expect("messages") {
        if let Some(s) = m["content"].as_str()
            && m.get("tool_calls").is_none()
        {
            assert!(
                !s.trim().is_empty(),
                "no blank string content on the wire: {m}"
            );
            assert_ne!(
                s,
                crate::frame::EMPTY_PLACEHOLDER,
                "nothing was emptied: {m}"
            );
        }
        if let Some(parts) = m["content"].as_array() {
            for p in parts {
                if let Some(t) = p["text"].as_str() {
                    assert!(!t.trim().is_empty(), "no blank text part on the wire: {m}");
                }
            }
        }
    }
}
