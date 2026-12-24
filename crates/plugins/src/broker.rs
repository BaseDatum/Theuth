//! Owner: B1 — plugin → host requests that reach other actors: `call` (always in the plugin's
//! own headless session, human-only asks), `input` (`ChannelVia::Plugin`), `ping` (design §6.4,
//! §10.3). Grant and rate checks happen in the actor before these run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use runtime::SessionId;

use crate::host::PipeError;
use crate::types::CallGrant;

/// The plugin's headless session and the risk cap it was created with. Created on the first
/// brokered call and reused while the grant's `max_risk` stays the same; a changed cap (narrowed
/// or approved wider) opens a fresh session, since a session's cap is fixed at creation.
pub(crate) type SessionSlot = Arc<AsyncMutex<Option<(SessionId, tools::Risk)>>>;

fn agents_missing() -> PipeError {
    PipeError {
        code: -32000,
        message: "the agent supervisor is not running".into(),
        data: None,
    }
}

/// `plugin: <name>` headless session (no pseudo-project), no model turn ever; capped at the
/// grant's `max_risk` so the registry refuses anything above it. The held session is reused only
/// while its cap equals `cap` (review R13).
pub(crate) async fn headless(
    slot: &SessionSlot,
    plugin: &str,
    cap: tools::Risk,
) -> Result<SessionId, PipeError> {
    let mut held = slot.lock().await;
    if let Some((s, held_cap)) = *held
        && held_cap == cap
    {
        return Ok(s);
    }
    let agents = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(agents_missing)?;
    let open = agents
        .ask(agent::CreateSession {
            options: agent::CreateSessionOptions {
                project: None,
                cap: Some(cap),
                system: true,
                ..Default::default()
            },
            peer: None,
        })
        .await
        .map_err(|e| PipeError {
            code: -32000,
            message: format!("headless session: {e}"),
            data: None,
        })?;
    let _ = agents
        .ask(agent::RenameSession {
            session: open.session,
            title: format!("plugin: {plugin}"),
        })
        .await;
    *held = Some((open.session, cap));
    Ok(open.session)
}

/// Validate `call` params against the grant: `{tool, args}`, no `session` (v1: -32602).
pub(crate) fn check_call(
    params: &Value,
    grant: Option<&CallGrant>,
) -> Result<(String, Value), PipeError> {
    if params.get("session").is_some_and(|s| !s.is_null()) {
        return Err(PipeError::params(
            "/session",
            "call runs in the plugin's own session; `session` is not allowed",
        ));
    }
    let Some(tool) = params.get("tool").and_then(Value::as_str) else {
        return Err(PipeError::params("/tool", "`tool` is required"));
    };
    let Some(grant) = grant else {
        return Err(PipeError::not_granted("capability", "call"));
    };
    if !grant.tools.iter().any(|t| t == tool) {
        return Err(PipeError::not_granted("tool", tool));
    }
    let args = params.get("args").cloned().unwrap_or_else(|| json!({}));
    Ok((tool.to_owned(), args))
}

/// Run a granted `call` through the registry as a human-only invoke in the headless session.
pub(crate) async fn call(
    slot: SessionSlot,
    plugin: String,
    grant: CallGrant,
    tool: String,
    args: Value,
) -> Result<Value, PipeError> {
    let session = headless(&slot, &plugin, grant.max_risk).await?;
    let reg = kameo::actor::ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| PipeError {
            code: -32000,
            message: "the tool registry is not running".into(),
            data: None,
        })?;
    let call = tools::ToolCall {
        id: format!("plugin-{}", uuid::Uuid::now_v7()),
        name: tool,
        args,
        session,
        quiet: false,
    };
    let mut out = reg
        .ask(tools::InvokeHumanOnly {
            call,
            requester: format!("plugin {plugin}"),
        })
        .await
        .map_err(|e| PipeError {
            code: -32000,
            message: e.to_string(),
            data: None,
        })?;
    tools::secrets::redact_output(&mut out);
    Ok(json!({ "content": out.content, "is_error": out.is_error, "structured": out.structured }))
}

/// Validate plugin-supplied attachment paths for `input`: every path must be absolute,
/// canonicalize to an existing regular file strictly inside `data_dir`, and be at most
/// [`agent::user::MAX_FILE`] bytes (design 257 §3.3).
pub(crate) fn validate_input_files(
    data_dir: &Path,
    raw: &[String],
) -> Result<Vec<PathBuf>, PipeError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let canonical_dir = std::fs::canonicalize(data_dir).map_err(|_| {
        PipeError::params(
            "/files",
            "file must reside inside the plugin's data directory",
        )
    })?;
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let p = Path::new(item);
        if !p.is_absolute() {
            return Err(PipeError::params("/files", "file path must be absolute"));
        }
        let canonical = std::fs::canonicalize(p)
            .map_err(|e| PipeError::params("/files", format!("file not accessible: {e}")))?;
        if !canonical.starts_with(&canonical_dir) {
            return Err(PipeError::params(
                "/files",
                "file must reside inside the plugin's data directory",
            ));
        }
        let meta = std::fs::metadata(&canonical)
            .map_err(|e| PipeError::params("/files", format!("file not accessible: {e}")))?;
        if !meta.is_file() {
            return Err(PipeError::params("/files", "file must be a regular file"));
        }
        if meta.len() > agent::user::MAX_FILE {
            return Err(PipeError::params(
                "/files",
                format!(
                    "file exceeds maximum size of {} bytes",
                    agent::user::MAX_FILE
                ),
            ));
        }
        out.push(canonical);
    }
    Ok(out)
}

/// Run a granted, rate-admitted `input`: a `SendInput` stamped `via: plugin`.
pub(crate) async fn input(
    plugin: String,
    data_dir: PathBuf,
    params: Value,
) -> Result<Value, PipeError> {
    let Some(text) = params
        .get("text")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
    else {
        return Err(PipeError::params("/text", "`text` is required"));
    };
    let session = match params.get("session") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value::<SessionId>(v.clone())
                .map_err(|_| PipeError::params("/session", "not a session id"))?,
        ),
    };
    let delivery = match params.get("delivery") {
        None | Some(Value::Null) => agent::Delivery::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|_| PipeError::params("/delivery", "steer or next_turn"))?,
    };
    let chat = match params.get("chat") {
        None | Some(Value::Null) => agent::ChannelChat::Dm,
        Some(Value::String(s)) => match s.as_str() {
            "dm" => agent::ChannelChat::Dm,
            "group" => agent::ChannelChat::Group,
            _ => return Err(PipeError::params("/chat", "expected dm or group")),
        },
        Some(_) => return Err(PipeError::params("/chat", "expected dm or group")),
    };
    let from = match params.get("from") {
        None | Some(Value::Null) => Some(plugin),
        Some(Value::String(s)) if !s.trim().is_empty() => Some(format!("{plugin}: {}", s.trim())),
        Some(Value::String(_)) => Some(plugin),
        Some(_) => return Err(PipeError::params("/from", "`from` must be a string")),
    };
    let title = match params.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(_) => return Err(PipeError::params("/title", "`title` must be a string")),
    };
    let raw_files: Vec<String> = match params.get("files") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|_| PipeError::params("/files", "`files` must be an array of paths"))?,
    };
    let files = validate_input_files(&data_dir, &raw_files)?;
    let agents = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(agents_missing)?;
    let session = agents
        .ask(agent::SendInput {
            session,
            text: text.to_owned(),
            files,
            delivery,
            id: None,
            channel: Some(agent::ChannelOrigin {
                via: agent::ChannelVia::Plugin,
                chat,
                from,
                title,
            }),
            origin: Some(agent::InputOrigin::Harness),
        })
        .await
        .map_err(|e| PipeError {
            code: -32000,
            message: e.to_string(),
            data: None,
        })?;
    Ok(json!({ "session": session }))
}

/// `ping` → `{now_ms}`.
pub(crate) fn ping() -> Value {
    json!({ "now_ms": crate::actor::now_ms() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_checks_session_grant_and_tool() {
        let grant = CallGrant {
            tools: vec!["knowledge_search".into()],
            max_risk: tools::Risk::ReadOnly,
        };
        let e = check_call(
            &json!({"tool": "knowledge_search", "session": "x"}),
            Some(&grant),
        )
        .unwrap_err();
        assert_eq!(e.code, -32602);
        let e = check_call(&json!({"tool": "shell", "args": {}}), Some(&grant)).unwrap_err();
        assert_eq!((e.code, e.data), (-32003, Some(json!({"tool": "shell"}))));
        let e = check_call(&json!({"tool": "shell"}), None).unwrap_err();
        assert_eq!(e.code, -32003);
        let (tool, args) = check_call(
            &json!({"tool": "knowledge_search", "args": {"q": 1}}),
            Some(&grant),
        )
        .unwrap();
        assert_eq!((tool.as_str(), args), ("knowledge_search", json!({"q": 1})));
    }

    #[test]
    fn validate_input_files_enforces_data_dir_containment() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("plugin-data").join("demo");
        let inbox = data_dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let ok_file = inbox.join("photo.png");
        std::fs::write(&ok_file, b"png-bytes").unwrap();

        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();

        let valid = validate_input_files(&data_dir, &[ok_file.display().to_string()]).unwrap();
        assert_eq!(valid, vec![std::fs::canonicalize(&ok_file).unwrap()]);

        assert!(validate_input_files(&data_dir, &[]).unwrap().is_empty());

        let err = validate_input_files(&data_dir, &["inbox/photo.png".into()]).unwrap_err();
        assert_eq!(err.code, -32602);

        let err = validate_input_files(&data_dir, &[outside.display().to_string()]).unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(
            err.message,
            "file must reside inside the plugin's data directory"
        );

        let traversal = inbox.join("..").join("..").join("..").join("outside.txt");
        let err = validate_input_files(&data_dir, &[traversal.display().to_string()]).unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(
            err.message,
            "file must reside inside the plugin's data directory"
        );

        let err = validate_input_files(&data_dir, &[inbox.display().to_string()]).unwrap_err();
        assert_eq!(err.code, -32602);

        let missing = inbox.join("missing.png");
        let err = validate_input_files(&data_dir, &[missing.display().to_string()]).unwrap_err();
        assert_eq!(err.code, -32602);
    }
}
