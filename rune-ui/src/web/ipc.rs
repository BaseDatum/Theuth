//! IPC message decoding between the embedded web view JS bootstrap and Rust host.
//!
//! Mirrors `crates/desktop/ui/src/lib/page-bootstrap.ts` (`readSizeChanged`, `readOpenLink`,
//! `readConsole`) plus the structured envelope emitted by [`super::theme::init_script`].

use serde_json::{Value, json};

use super::theme::CONSOLE_CHARS;
use super::{WebEvent, WebSandbox};

/// Maximum plausible content height accepted from a page (CSS px).
pub const MAX_CONTENT_HEIGHT: f32 = 50_000.0;

/// Decoded action from a single `window.ipc.postMessage(...)` string body.
#[derive(Debug)]
pub enum DecodedIpc {
    /// Deliver one or more [`WebEvent`]s (and optional JSON-RPC reply to post back to the page).
    Events {
        events: Vec<WebEvent>,
        reply: Option<Value>,
    },
    /// Snapshot probe signaled that load + fonts + layout have settled at `height` CSS px.
    SnapshotReady { height: f32 },
    /// Unrecognized or invalid payload; ignore safely.
    Ignore,
}

/// Returns `true` if `url` is a valid `http://` or `https://` URL (case-insensitive).
pub fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Parse one raw IPC body string from `wry`'s `with_ipc_handler`.
pub fn decode_ipc(body: &str, sandbox: WebSandbox) -> DecodedIpc {
    let Ok(val) = serde_json::from_str::<Value>(body) else {
        return DecodedIpc::Ignore;
    };
    let Some(obj) = val.as_object() else {
        return DecodedIpc::Ignore;
    };

    if obj.get("__theuth").and_then(Value::as_str) != Some("ipc") {
        // Direct raw JSON message fallback (e.g. page called `window.ipc.postMessage` directly).
        return DecodedIpc::Events {
            events: vec![WebEvent::Message(val)],
            reply: None,
        };
    }

    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "height" => {
            if let Some(h) = parse_height(obj.get("height")) {
                DecodedIpc::Events {
                    events: vec![WebEvent::ContentHeight(h)],
                    reply: None,
                }
            } else {
                DecodedIpc::Ignore
            }
        }
        "console" => {
            let level = normalize_console_level(obj.get("level").and_then(Value::as_str));
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .map(truncate_console)
                .unwrap_or_default();
            if text.is_empty() {
                DecodedIpc::Ignore
            } else {
                DecodedIpc::Events {
                    events: vec![WebEvent::Console { level, text }],
                    reply: None,
                }
            }
        }
        "link" => {
            let url = obj.get("url").and_then(Value::as_str).unwrap_or("").trim();
            if is_http_url(url) {
                DecodedIpc::Events {
                    events: vec![WebEvent::LinkClicked(url.to_owned())],
                    reply: None,
                }
            } else {
                DecodedIpc::Ignore
            }
        }
        "snapshot_ready" => {
            let height = parse_height(obj.get("height")).unwrap_or(240.0);
            DecodedIpc::SnapshotReady { height }
        }
        "message" => {
            let Some(data) = obj.get("data").cloned() else {
                return DecodedIpc::Ignore;
            };
            decode_post_message(data, sandbox)
        }
        _ => DecodedIpc::Ignore,
    }
}

/// Interpret a `window.parent.postMessage(data, '*')` payload according to `sandbox`.
fn decode_post_message(data: Value, sandbox: WebSandbox) -> DecodedIpc {
    match sandbox {
        WebSandbox::McpApp => {
            // MCP App consumers need every raw JSON-RPC message on `WebEvent::Message`, AND we
            // also mirror `ui/notifications/size-changed` into `WebEvent::ContentHeight` so
            // `WebHeight::Content` auto-sizes seamlessly.
            let mut events = Vec::with_capacity(2);
            if let Some(h) = read_rpc_size_changed(&data) {
                events.push(WebEvent::ContentHeight(h));
            }
            events.push(WebEvent::Message(data));
            DecodedIpc::Events {
                events,
                reply: None,
            }
        }
        WebSandbox::Artifact => {
            if let Some(h) = read_rpc_size_changed(&data) {
                return DecodedIpc::Events {
                    events: vec![WebEvent::ContentHeight(h)],
                    reply: None,
                };
            }
            if let Some((id, url)) = read_rpc_open_link(&data) {
                return DecodedIpc::Events {
                    events: vec![WebEvent::LinkClicked(url)],
                    reply: Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                };
            }
            if let Some((level, text)) = read_rpc_console(&data) {
                return DecodedIpc::Events {
                    events: vec![WebEvent::Console { level, text }],
                    reply: None,
                };
            }
            DecodedIpc::Events {
                events: vec![WebEvent::Message(data)],
                reply: None,
            }
        }
        WebSandbox::Browser => DecodedIpc::Events {
            events: vec![WebEvent::Message(data)],
            reply: None,
        },
    }
}

fn parse_height(val: Option<&Value>) -> Option<f32> {
    let h = val?.as_f64()? as f32;
    if h.is_finite() && h > 0.0 {
        Some(h.ceil().clamp(1.0, MAX_CONTENT_HEIGHT))
    } else {
        None
    }
}

fn normalize_console_level(raw: Option<&str>) -> String {
    match raw.unwrap_or("log") {
        "info" => "info".to_owned(),
        "warn" | "warning" => "warning".to_owned(),
        "error" => "error".to_owned(),
        _ => "log".to_owned(),
    }
}

fn truncate_console(s: &str) -> String {
    if s.chars().count() <= CONSOLE_CHARS {
        s.to_owned()
    } else {
        s.chars().take(CONSOLE_CHARS).collect()
    }
}

fn read_rpc_size_changed(data: &Value) -> Option<f32> {
    let obj = data.as_object()?;
    if obj.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    if obj.get("method")?.as_str()? != "ui/notifications/size-changed" {
        return None;
    }
    parse_height(obj.get("params")?.as_object()?.get("height"))
}

fn read_rpc_open_link(data: &Value) -> Option<(Value, String)> {
    let obj = data.as_object()?;
    if obj.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    if obj.get("method")?.as_str()? != "ui/open-link" {
        return None;
    }
    let id = obj.get("id")?.clone();
    if !(id.is_string() || id.is_number()) {
        return None;
    }
    let url = obj
        .get("params")?
        .as_object()?
        .get("url")?
        .as_str()?
        .trim();
    if is_http_url(url) {
        Some((id, url.to_owned()))
    } else {
        None
    }
}

fn read_rpc_console(data: &Value) -> Option<(String, String)> {
    let obj = data.as_object()?;
    if obj.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    if obj.get("method")?.as_str()? != "theuth/notifications/console" {
        return None;
    }
    let params = obj.get("params")?.as_object()?;
    let level = normalize_console_level(params.get("level").and_then(Value::as_str));
    let text = truncate_console(params.get("text")?.as_str()?);
    Some((level, text))
}
