//! `messages.body` → `events` rows (235 §5.3). Lane A.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

/// Ceiling (in characters) for individual string values inside `ToolCall.fn_arguments`.
const TOOL_ARG_VALUE_CAP_CHARS: usize = 4_000;

/// Role code for `user` messages (`events.role`).
pub const ROLE_USER: i64 = 0;
/// Role code for `assistant` messages (`events.role`).
pub const ROLE_ASSISTANT: i64 = 1;
/// Role code for `tool` messages (`events.role`).
pub const ROLE_TOOL: i64 = 2;
/// Role code for `system` messages (`events.role`).
pub const ROLE_SYSTEM: i64 = 3;

/// One extracted row ready to insert into `events`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedEvent {
    /// Zero-based index into `ChatMessage.content`.
    pub part: i64,
    /// Encoded role (`0` user, `1` assistant, `2` tool, `3` system).
    pub role: i64,
    /// Event kind (`text`, `call`, `result`, `thinking`, or `binary`).
    pub kind: &'static str,
    /// Tool name on `call` and resolved `result` parts.
    pub tool: Option<String>,
    /// Tool call identifier on `call` and `result` parts.
    pub call_id: Option<String>,
    /// Error flag (`0`/`1`) on `result` parts when known from `tool_calls`.
    pub is_error: Option<i64>,
    /// Original byte size of the part in `messages.body`.
    pub bytes: i64,
    /// Extracted plain text indexed into `events` and FTS5.
    pub text: String,
}

/// Metadata resolved for a `ToolResponse` part (contract B2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolResultMeta {
    /// Tool name resolved from `tool_calls` or a prior `ToolCall` part.
    pub tool: Option<String>,
    /// Whether the tool call errored (`tool_calls.is_error`), if known.
    pub is_error: Option<bool>,
}

/// Parse an RFC 3339 timestamp string (or integer unix ms fallback) into unix milliseconds.
pub fn parse_timestamp_ms(at: Option<&str>) -> Option<i64> {
    let raw = at?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp_millis());
    }
    raw.parse::<i64>().ok()
}

/// Extract `events` rows from a `messages.body` JSON payload.
///
/// `resolve_result` is called for each `ToolResponse` part with its `call_id` so the
/// caller can attach `tool` and `is_error` from `tool_calls` or an earlier `ToolCall`.
pub fn extract_message<F>(
    body: &str,
    seq: i64,
    cap_chars: usize,
    mut resolve_result: F,
) -> Result<Vec<ExtractedEvent>>
where
    F: FnMut(&str) -> ToolResultMeta,
{
    try_extract_message(body, seq, cap_chars, |call_id| Ok(resolve_result(call_id)))
}

/// Fallible variant of [`extract_message`] so transient database errors (such as
/// `SQLITE_BUSY`) during `ToolResponse` metadata resolution propagate to the caller
/// instead of being silently replaced with `NULL` metadata.
pub fn try_extract_message<F>(
    body: &str,
    seq: i64,
    cap_chars: usize,
    mut resolve_result: F,
) -> Result<Vec<ExtractedEvent>>
where
    F: FnMut(&str) -> Result<ToolResultMeta>,
{
    let val: Value = serde_json::from_str(body).context("parse messages.body JSON")?;
    let role = parse_role(val.get("role").and_then(Value::as_str));

    let Some(content) = val.get("content") else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    match content {
        Value::String(text) => {
            if !text.is_empty() {
                let bytes = text.len() as i64;
                let text = cut_head_tail(text, cap_chars, seq);
                out.push(ExtractedEvent {
                    part: 0,
                    role,
                    kind: "text",
                    tool: None,
                    call_id: None,
                    is_error: None,
                    bytes,
                    text,
                });
            }
        }
        Value::Array(parts) => {
            for (idx, part) in parts.iter().enumerate() {
                if let Some(ev) =
                    extract_part(part, idx as i64, role, seq, cap_chars, &mut resolve_result)?
                {
                    out.push(ev);
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

fn parse_role(role: Option<&str>) -> i64 {
    match role.unwrap_or("") {
        "User" | "user" => ROLE_USER,
        "Assistant" | "assistant" => ROLE_ASSISTANT,
        "Tool" | "tool" => ROLE_TOOL,
        "System" | "system" => ROLE_SYSTEM,
        _ => ROLE_SYSTEM,
    }
}

fn extract_part<F>(
    part: &Value,
    part_idx: i64,
    role: i64,
    seq: i64,
    cap_chars: usize,
    resolve_result: &mut F,
) -> Result<Option<ExtractedEvent>>
where
    F: FnMut(&str) -> Result<ToolResultMeta>,
{
    let Some(obj) = part.as_object() else {
        return Ok(None);
    };

    if let Some(text) = obj.get("Text").and_then(Value::as_str) {
        if text.is_empty() {
            return Ok(None);
        }
        let bytes = text.len() as i64;
        return Ok(Some(ExtractedEvent {
            part: part_idx,
            role,
            kind: "text",
            tool: None,
            call_id: None,
            is_error: None,
            bytes,
            text: cut_head_tail(text, cap_chars, seq),
        }));
    }

    if let Some(tc) = obj.get("ToolCall").and_then(Value::as_object) {
        let call_id = tc
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let fn_name = tc
            .get("fn_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let fn_args = tc.get("fn_arguments").unwrap_or(&Value::Null);
        let raw_args_len = serde_json::to_string(fn_args).map_or(0, |s| s.len());
        let bytes = (fn_name.len() + raw_args_len) as i64;
        let formatted = format_tool_call(&fn_name, fn_args, seq);
        let text = cut_head_tail(&formatted, cap_chars, seq);
        return Ok(Some(ExtractedEvent {
            part: part_idx,
            role,
            kind: "call",
            tool: if fn_name.is_empty() {
                None
            } else {
                Some(fn_name)
            },
            call_id: if call_id.is_empty() {
                None
            } else {
                Some(call_id)
            },
            is_error: None,
            bytes,
            text,
        }));
    }

    if let Some(tr) = obj.get("ToolResponse").and_then(Value::as_object) {
        let call_id = tr
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let content = tr.get("content").and_then(Value::as_str).unwrap_or("");
        let bytes = content.len() as i64;
        let meta = if call_id.is_empty() {
            ToolResultMeta::default()
        } else {
            resolve_result(&call_id)?
        };
        return Ok(Some(ExtractedEvent {
            part: part_idx,
            role,
            kind: "result",
            tool: meta.tool,
            call_id: if call_id.is_empty() {
                None
            } else {
                Some(call_id)
            },
            is_error: meta.is_error.map(i64::from),
            bytes,
            text: cut_head_tail(content, cap_chars, seq),
        }));
    }

    if let Some(thinking) = obj.get("ReasoningContent").and_then(Value::as_str) {
        if thinking.is_empty() {
            return Ok(None);
        }
        let bytes = thinking.len() as i64;
        return Ok(Some(ExtractedEvent {
            part: part_idx,
            role,
            kind: "thinking",
            tool: None,
            call_id: None,
            is_error: None,
            bytes,
            text: cut_head_tail(thinking, cap_chars, seq),
        }));
    }

    if let Some(bin) = obj.get("Binary").and_then(Value::as_object) {
        let content_type = bin
            .get("content_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let raw_name = bin
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(content_type);
        let display_name = Path::new(raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(raw_name);
        let label = if content_type.eq_ignore_ascii_case("application/pdf") {
            "document"
        } else {
            "image"
        };
        let (body_bytes, decoded_bytes) = binary_sizes(bin.get("source"));
        let text = format!("[{label}: {display_name}, {decoded_bytes} bytes]");
        return Ok(Some(ExtractedEvent {
            part: part_idx,
            role,
            kind: "binary",
            tool: None,
            call_id: None,
            is_error: None,
            bytes: body_bytes as i64,
            text,
        }));
    }

    // ThoughtSignature (and any unknown/custom part): intentionally not indexed.
    Ok(None)
}

fn binary_sizes(source: Option<&Value>) -> (usize, usize) {
    let Some(obj) = source.and_then(Value::as_object) else {
        return (0, 0);
    };
    if let Some(b64) = obj.get("Base64").and_then(Value::as_str) {
        let len = b64.len();
        let padding = b64
            .as_bytes()
            .iter()
            .rev()
            .take(2)
            .filter(|&&b| b == b'=')
            .count();
        let decoded = (len / 4).saturating_mul(3).saturating_sub(padding);
        return (len, decoded);
    }
    if let Some(url) = obj.get("Url").and_then(Value::as_str) {
        return (url.len(), url.len());
    }
    (0, 0)
}

/// Format `ToolCall` as `fn_name` + newline + `fn_arguments` pretty-printed one level,
/// with long string values cut at 4,000 chars head ⅔ / tail ⅓ (235 §5.3).
fn format_tool_call(fn_name: &str, args: &Value, seq: i64) -> String {
    let mut out = String::from(fn_name);
    match args {
        Value::Object(map) => {
            for (k, v) in map {
                out.push('\n');
                out.push_str(k);
                out.push_str(": ");
                match v {
                    Value::String(s) => {
                        out.push_str(&cut_head_tail(s, TOOL_ARG_VALUE_CAP_CHARS, seq));
                    }
                    other => {
                        let compact = serde_json::to_string(other).unwrap_or_default();
                        out.push_str(&cut_head_tail(&compact, TOOL_ARG_VALUE_CAP_CHARS, seq));
                    }
                }
            }
        }
        Value::Null => {}
        Value::String(s) => {
            if !s.is_empty() {
                out.push('\n');
                out.push_str(&cut_head_tail(s, TOOL_ARG_VALUE_CAP_CHARS, seq));
            }
        }
        other => {
            let compact = serde_json::to_string(other).unwrap_or_default();
            if !compact.is_empty() {
                out.push('\n');
                out.push_str(&cut_head_tail(&compact, TOOL_ARG_VALUE_CAP_CHARS, seq));
            }
        }
    }
    out
}

/// Cut `s` to at most `cap_chars` characters, preserving head ⅔ and tail ⅓ with the
/// standard `[… N chars cut — log_read seq S for all]` marker (235 §5.3).
pub fn cut_head_tail(s: &str, cap_chars: usize, seq: i64) -> String {
    if cap_chars == 0 {
        let total = s.chars().count();
        return if total == 0 {
            String::new()
        } else {
            format!("[… {total} chars cut — log_read seq {seq} for all]")
        };
    }
    // Fast path: UTF-8 byte length is always >= char count.
    if s.len() <= cap_chars {
        return s.to_owned();
    }
    let total = s.chars().count();
    if total <= cap_chars {
        return s.to_owned();
    }
    let head_chars = (cap_chars * 2) / 3;
    let tail_chars = cap_chars.saturating_sub(head_chars);
    let cut = total.saturating_sub(head_chars + tail_chars);

    let head_end = if head_chars == 0 {
        0
    } else {
        s.char_indices()
            .nth(head_chars)
            .map_or(s.len(), |(idx, _)| idx)
    };
    let tail_start = if tail_chars == 0 {
        s.len()
    } else {
        s.char_indices()
            .rev()
            .nth(tail_chars - 1)
            .map_or(0, |(idx, _)| idx)
    };

    let head = &s[..head_end];
    let tail = &s[tail_start..];
    format!("{head}\n[… {cut} chars cut — log_read seq {seq} for all]\n{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_text_tool_call_reasoning_and_skips_thought_signature() {
        let body = r#"{
            "role": "Assistant",
            "content": [
                {"ThoughtSignature": "CAQS3wUKEAgSGAI4AUIIdGhpbmtpbmc"},
                {"ReasoningContent": "Let me inspect the note first."},
                {"Text": "I'll read the note now."},
                {"ToolCall": {
                    "call_id": "call-1",
                    "fn_name": "read_file",
                    "fn_arguments": {"path": "crates/agent/src/store.rs", "start": 10}
                }}
            ],
            "options": null
        }"#;

        let events = extract_message(body, 42, 65_536, |_| ToolResultMeta::default())
            .expect("extract assistant");
        assert_eq!(events.len(), 3);

        // Part 0 was ThoughtSignature (skipped), so parts are 1, 2, 3.
        assert_eq!(events[0].part, 1);
        assert_eq!(events[0].role, ROLE_ASSISTANT);
        assert_eq!(events[0].kind, "thinking");
        assert_eq!(events[0].text, "Let me inspect the note first.");

        assert_eq!(events[1].part, 2);
        assert_eq!(events[1].kind, "text");
        assert_eq!(events[1].text, "I'll read the note now.");

        assert_eq!(events[2].part, 3);
        assert_eq!(events[2].kind, "call");
        assert_eq!(events[2].tool.as_deref(), Some("read_file"));
        assert_eq!(events[2].call_id.as_deref(), Some("call-1"));
        assert!(events[2].text.starts_with("read_file\n"));
        assert!(events[2].text.contains("path: crates/agent/src/store.rs"));
        assert!(events[2].text.contains("start: 10"));
    }

    #[test]
    fn extracts_tool_response_with_metadata_and_head_tail_cap() {
        let long_content = format!("{}{}", "A".repeat(200), "Z".repeat(200));
        let body = serde_json::json!({
            "role": "Tool",
            "content": [{
                "ToolResponse": {
                    "call_id": "call-9",
                    "content": long_content
                }
            }]
        })
        .to_string();

        let events = extract_message(&body, 77, 90, |cid| {
            assert_eq!(cid, "call-9");
            ToolResultMeta {
                tool: Some("shell".to_owned()),
                is_error: Some(true),
            }
        })
        .expect("extract tool response");

        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.role, ROLE_TOOL);
        assert_eq!(ev.kind, "result");
        assert_eq!(ev.tool.as_deref(), Some("shell"));
        assert_eq!(ev.call_id.as_deref(), Some("call-9"));
        assert_eq!(ev.is_error, Some(1));
        assert_eq!(ev.bytes, 400);
        // 90 chars cap -> 60 head ('A') + 30 tail ('Z') = 310 chars cut
        assert!(ev.text.starts_with(&"A".repeat(60)));
        assert!(
            ev.text
                .contains("[… 310 chars cut — log_read seq 77 for all]")
        );
        assert!(ev.text.ends_with(&"Z".repeat(30)));
    }

    #[test]
    fn extracts_binary_image_and_pdf_with_decoded_bytes() {
        // 12 base64 chars with 1 '=' padding => (12/4)*3 - 1 = 8 bytes
        let body = r#"{
            "role": "User",
            "content": [
                {"Binary": {"content_type": "image/png", "name": "/tmp/shot.png", "source": {"Base64": "YWJjZGVmZ2g="}}},
                {"Binary": {"content_type": "application/pdf", "name": "spec.pdf", "source": {"Base64": "JVBERi0xLjQK"}}}
            ]
        }"#;

        let events = extract_message(body, 5, 65_536, |_| ToolResultMeta::default())
            .expect("extract binary");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].role, ROLE_USER);
        assert_eq!(events[0].kind, "binary");
        assert_eq!(events[0].text, "[image: shot.png, 8 bytes]");
        assert_eq!(events[1].kind, "binary");
        assert_eq!(events[1].text, "[document: spec.pdf, 9 bytes]");
    }

    #[test]
    fn tool_call_cuts_long_string_argument_at_4000_chars() {
        let big = format!("{}MIDDLE{}", "H".repeat(3_000), "T".repeat(3_000));
        let body = serde_json::json!({
            "role": "Assistant",
            "content": [{
                "ToolCall": {
                    "call_id": "c-big",
                    "fn_name": "write_file",
                    "fn_arguments": {"content": big}
                }
            }]
        })
        .to_string();

        let events = extract_message(&body, 12, 65_536, |_| ToolResultMeta::default())
            .expect("extract big call");
        assert_eq!(events.len(), 1);
        assert!(
            events[0]
                .text
                .contains("chars cut — log_read seq 12 for all")
        );
        assert!(events[0].text.contains("HHHH"));
        assert!(events[0].text.contains("TTTT"));
    }

    #[test]
    fn cut_head_tail_handles_multibyte_utf8() {
        let s = "𐍈".repeat(50);
        let cut = cut_head_tail(&s, 15, 3);
        assert!(cut.starts_with(&"𐍈".repeat(10)));
        assert!(cut.contains("[… 35 chars cut — log_read seq 3 for all]"));
        assert!(cut.ends_with(&"𐍈".repeat(5)));
    }

    #[test]
    fn parses_rfc3339_timestamp_to_unix_ms() {
        let ms = parse_timestamp_ms(Some("2026-09-29T08:13:40.021808+00:00"));
        assert!(ms.is_some());
        assert_eq!(parse_timestamp_ms(None), None);
        assert_eq!(parse_timestamp_ms(Some("")), None);
    }
}
