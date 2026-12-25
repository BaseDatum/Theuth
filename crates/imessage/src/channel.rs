//! Inbound routing, chat commands, `agent.events` reply streaming,
//! `message_user via=imessage` delivery, and courier supervision.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent::{AgentEvent, ChannelChat, ChannelOrigin, ChannelVia, PeerScope};
use kameo::Actor;
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::{Runtime, SessionId};
use secrets::{SECRETS_ACTOR, SecretRequestField, SecretsActor, SecretsEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tools::ApprovalRequested;

use crate::IMessageEvent;
use crate::auth::AuthFlow;
use crate::contract::{
    CHANNEL_NAME, ChannelDeliverParams, ChannelDeliverResult, ChannelState, HostBridge,
    IMessageConfig, IMessageConfigPatch, IMessageStatus, IMessageTransport, InboundMsg,
    MAX_CHUNK_CHARS, SECRET_APPLE_ID, strings,
};
use crate::state::{IMessageState, mask_apple_id, normalize_handle};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Detect Apple activation block codes (`6005` or `6009`) where retries must halt.
///
/// Matches only our explicit [`strings::APPLE_BLOCKED_HINT`] or an anchored status/code
/// field (`status=6005`, `status 6009`, `status=Some(6005)`, `code 6009`, `error_code: 6005`,
/// etc.) so incidental digits in byte counts, ports, or GUIDs never halt reconnects.
#[must_use]
pub fn is_apple_blocked(msg: &str) -> bool {
    if msg.contains(strings::APPLE_BLOCKED_HINT) {
        return true;
    }
    const LABELS: &[&[u8]] = &[
        b"status_code",
        b"statuscode",
        b"error_code",
        b"errorcode",
        b"mm_status",
        b"status",
        b"code",
    ];
    let lower = msg.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let at_word_start =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_word_start {
            for &label in LABELS {
                if bytes[i..].starts_with(label) {
                    let mut p = i + label.len();
                    // Require at least one separator (`=`, `:`, or whitespace) after the label.
                    let mut saw_sep = false;
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        saw_sep = true;
                        p += 1;
                    }
                    if p < bytes.len() && matches!(bytes[p], b'=' | b':') {
                        saw_sep = true;
                        p += 1;
                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                    }
                    if !saw_sep {
                        continue;
                    }
                    if bytes[p..].starts_with(b"some(") {
                        p += 5;
                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                    }
                    if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
                        p += 1;
                    }
                    let rest = &bytes[p..];
                    if (rest.starts_with(b"6005") || rest.starts_with(b"6009"))
                        && !rest.get(4).is_some_and(u8::is_ascii_digit)
                    {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Short snake_case phase label for [`ChannelState`].
#[must_use]
pub fn phase_name(state: &ChannelState) -> &'static str {
    match state {
        ChannelState::Unconfigured => "unconfigured",
        ChannelState::AwaitingTwoFactor { .. } => "awaiting_two_factor",
        ChannelState::NeedsRegistration { .. } => "needs_registration",
        ChannelState::Connecting => "connecting",
        ChannelState::Connected { .. } => "connected",
        ChannelState::Disconnected { .. } => "disconnected",
        ChannelState::Blocked { .. } => "blocked",
        ChannelState::Error { .. } => "error",
        ChannelState::DaemonOnly => "daemon_only",
    }
}

/// One-line status summary used by `/status` and `imessage_status`.
#[must_use]
pub fn format_status_line(status: &IMessageStatus) -> String {
    format!(
        "iMessage: {} · handle={} · owner={} · threads={}",
        phase_name(&status.state),
        status.self_handle.as_deref().unwrap_or("none"),
        status.owner.as_deref().unwrap_or("none"),
        status.threads.len(),
    )
}

fn strip_heading_prefix(line: &str) -> &str {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.is_empty() {
            return "";
        }
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return rest.trim_start_matches([' ', '\t']);
        }
    }
    line
}

fn find_closing_backticks(bytes: &[u8], start: usize, tick_count: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'`' {
            let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if run == tick_count {
                return Some(j);
            }
            j += run;
        } else {
            j += 1;
        }
    }
    None
}

fn parse_markdown_link(s: &str, start: usize) -> Option<(&str, &str, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }

    let mut depth = 0usize;
    let mut close_bracket = None;
    let mut j = start + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'[' => depth += 1,
            b']' => {
                if depth == 0 {
                    close_bracket = Some(j);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
        j += 1;
    }
    let cb = close_bracket?;
    if bytes.get(cb + 1) != Some(&b'(') {
        return None;
    }

    let url_start = cb + 2;
    let mut paren_depth = 0usize;
    let mut close_paren = None;
    let mut k = url_start;
    while k < bytes.len() {
        match bytes[k] {
            b'(' => paren_depth += 1,
            b')' => {
                if paren_depth == 0 {
                    close_paren = Some(k);
                    break;
                }
                paren_depth -= 1;
            }
            _ => {}
        }
        k += 1;
    }
    let cp = close_paren?;
    let label = &s[start + 1..cb];
    let url = s[url_start..cp].trim();
    if url.is_empty() {
        return None;
    }
    Some((label, url, cp + 1))
}

fn find_closing_single_star(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut j = 0;
    while j < bytes.len() {
        if bytes[j] == b'*' {
            let run = bytes[j..].iter().take_while(|&&b| b == b'*').count();
            if run == 1 {
                if j > 0 && !s[..j].ends_with(char::is_whitespace) {
                    return Some(j);
                }
                j += 1;
            } else if run == 2 {
                j += 2;
            } else {
                let end = j + run - 1;
                if end > 0 && !s[..end].ends_with(char::is_whitespace) {
                    return Some(end);
                }
                j += run;
            }
        } else {
            j += 1;
        }
    }
    None
}

fn strip_inline_markdown(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;

    while i < bytes.len() {
        // Inline code spans: `code` (preserved verbatim without stripping inner markers).
        if bytes[i] == b'`' {
            let tick_count = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if let Some(close_start) = find_closing_backticks(bytes, i + tick_count, tick_count) {
                out.push_str(&s[i + tick_count..close_start]);
                i = close_start + tick_count;
                continue;
            }
            out.push_str(&s[i..i + tick_count]);
            i += tick_count;
            continue;
        }

        // Markdown links: [label](url) -> label (url), or url when label == url.
        if bytes[i] == b'['
            && let Some((label, url, next_i)) = parse_markdown_link(s, i)
        {
            let clean_label = strip_inline_markdown(label);
            let clean_label = clean_label.trim();
            if clean_label.is_empty() || clean_label == url {
                out.push_str(url);
            } else {
                out.push_str(clean_label);
                out.push_str(" (");
                out.push_str(url);
                out.push(')');
            }
            i = next_i;
            continue;
        }

        // Bold + italic: ***x*** -> x
        if s[i..].starts_with("***")
            && let Some(rel) = s[i + 3..].find("***")
        {
            let inner = &s[i + 3..i + 3 + rel];
            if !inner.is_empty()
                && !inner.starts_with(char::is_whitespace)
                && !inner.ends_with(char::is_whitespace)
            {
                out.push_str(&strip_inline_markdown(inner));
                i = i + 3 + rel + 3;
                continue;
            }
        }

        // Bold: **x** -> x
        if s[i..].starts_with("**")
            && let Some(rel) = s[i + 2..].find("**")
        {
            let inner = &s[i + 2..i + 2 + rel];
            if !inner.is_empty()
                && !inner.starts_with(char::is_whitespace)
                && !inner.ends_with(char::is_whitespace)
            {
                out.push_str(&strip_inline_markdown(inner));
                i = i + 2 + rel + 2;
                continue;
            }
        }

        // Bold: __x__ -> x (avoiding identifier-internal double underscores).
        if s[i..].starts_with("__") {
            let prev_alnum = s[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
            if !prev_alnum && let Some(rel) = s[i + 2..].find("__") {
                let inner = &s[i + 2..i + 2 + rel];
                let after = i + 2 + rel + 2;
                let next_alnum = s[after..].chars().next().is_some_and(char::is_alphanumeric);
                if !inner.is_empty()
                    && !next_alnum
                    && !inner.starts_with(char::is_whitespace)
                    && !inner.ends_with(char::is_whitespace)
                {
                    out.push_str(&strip_inline_markdown(inner));
                    i = after;
                    continue;
                }
            }
        }

        // Italic: *x* -> x
        if bytes[i] == b'*' {
            let rest = &s[i + 1..];
            if let Some(first_ch) = rest.chars().next()
                && first_ch != '*'
                && !first_ch.is_whitespace()
                && let Some(rel) = find_closing_single_star(rest)
            {
                let inner = &rest[..rel];
                if !inner.is_empty() && !inner.ends_with(char::is_whitespace) {
                    out.push_str(&strip_inline_markdown(inner));
                    i = i + 1 + rel + 1;
                    continue;
                }
            }
        }

        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn strip_markdown(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n");
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_code_block = false;

    for line in normalized.split('\n') {
        let trimmed = line.trim_start();
        if !in_code_block {
            if trimmed.starts_with("```") && !trimmed[3..].contains('`') {
                in_code_block = true;
                continue;
            }
            let without_heading = strip_heading_prefix(line);
            out_lines.push(strip_inline_markdown(without_heading));
        } else if trimmed.starts_with("```") && trimmed.trim_end().chars().all(|c| c == '`') {
            in_code_block = false;
        } else {
            out_lines.push(line.to_string());
        }
    }

    let Some(start) = out_lines.iter().position(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let end = out_lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .unwrap();
    out_lines[start..=end].join("\n")
}

/// Strip markdown formatting into clean plain text and split into chunks of at most `max_chars`.
#[must_use]
pub fn markdown_to_plain_chunks(markdown: &str, max_chars: usize) -> Vec<String> {
    let cleaned = strip_markdown(markdown);
    if cleaned.is_empty() {
        return Vec::new();
    }

    let limit = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut remaining = cleaned.as_str();

    while !remaining.is_empty() {
        if remaining.chars().count() <= limit {
            chunks.push(remaining.to_string());
            break;
        }

        let hard_byte = remaining
            .char_indices()
            .nth(limit)
            .map(|(idx, _)| idx)
            .unwrap_or(remaining.len());
        let window = &remaining[..hard_byte];

        // 1. Prefer paragraph boundary (`\n\n`).
        let split = if remaining[hard_byte..].starts_with("\n\n") && !window.trim().is_empty() {
            Some((hard_byte, hard_byte + 2))
        } else if hard_byte > 1
            && window.ends_with('\n')
            && remaining[hard_byte..].starts_with('\n')
            && !remaining[..hard_byte - 1].trim().is_empty()
        {
            Some((hard_byte - 1, hard_byte + 1))
        } else if let Some(pos) = window
            .rfind("\n\n")
            .filter(|&p| p > 0 && !remaining[..p].trim().is_empty())
        {
            Some((pos, pos + 2))
        }
        // 2. Then single line break (`\n`).
        else if remaining[hard_byte..].starts_with('\n') && !window.trim().is_empty() {
            Some((hard_byte, hard_byte + 1))
        } else if let Some(pos) = window
            .rfind('\n')
            .filter(|&p| p > 0 && !remaining[..p].trim().is_empty())
        {
            Some((pos, pos + 1))
        }
        // 3. Then whitespace boundary.
        else if let Some(ch) = remaining[hard_byte..]
            .chars()
            .next()
            .filter(|c| c.is_whitespace())
        {
            if !window.trim().is_empty() {
                Some((hard_byte, hard_byte + ch.len_utf8()))
            } else {
                None
            }
        } else {
            window
                .char_indices()
                .rev()
                .find(|&(idx, c)| {
                    idx > 0 && c.is_whitespace() && !remaining[..idx].trim().is_empty()
                })
                .map(|(idx, c)| (idx, idx + c.len_utf8()))
        };

        // 4. Hard Unicode scalar char boundary fallback.
        let (chunk_end, next_start) = split.unwrap_or((hard_byte, hard_byte));
        chunks.push(remaining[..chunk_end].to_string());
        remaining = &remaining[next_start..];
        if split.is_some() && remaining.trim().is_empty() {
            break;
        }
    }

    chunks
}

/// Core channel coordinator shared between the actor, event worker, and courier poll thread.
pub struct ChannelRouter {
    /// Persistent config, allowlist, thread bindings, and echo window.
    pub state: Arc<Mutex<IMessageState>>,
    /// Live authentication and APNs courier lifecycle phase.
    pub channel_state: Arc<Mutex<ChannelState>>,
    /// Backend-neutral iMessage transport (`ImsgTransport` or `MockTransport`).
    pub transport: Arc<dyn IMessageTransport>,
    /// In-process runtime bridge (or fake in unit/integration tests).
    pub host: Arc<dyn HostBridge>,
    turns: Mutex<HashMap<String, String>>,
}

impl ChannelRouter {
    /// Create a router sharing `state`, `channel_state`, `transport`, and `host`.
    #[must_use]
    pub fn new(
        state: Arc<Mutex<IMessageState>>,
        channel_state: Arc<Mutex<ChannelState>>,
        transport: Arc<dyn IMessageTransport>,
        host: Arc<dyn HostBridge>,
    ) -> Self {
        Self {
            state,
            channel_state,
            transport,
            host,
            turns: Mutex::new(HashMap::new()),
        }
    }

    fn send_text_recorded(&self, target: &str, text: &str) -> Result<(), String> {
        let receipt = self.transport.send_text(target, text)?;
        let mut st = lock(&self.state);
        st.sent_ids.insert(receipt.guid);
        st.sent_count += 1;
        Ok(())
    }

    fn send_plain_chunks(&self, target: &str, markdown: &str) -> Result<(), String> {
        for chunk in markdown_to_plain_chunks(markdown, MAX_CHUNK_CHARS) {
            self.send_text_recorded(target, &chunk)?;
        }
        Ok(())
    }

    /// Build the [`IMessageStatus`] snapshot (used by `imessage_status`, `/status`, and Settings UI).
    #[must_use]
    pub fn status_snapshot(&self) -> IMessageStatus {
        let doctor = self.transport.doctor();
        let apple_id_masked = self
            .host
            .secret_get(SECRET_APPLE_ID)
            .ok()
            .flatten()
            .filter(|(s, _)| !s.trim().is_empty())
            .map(|(s, _)| mask_apple_id(&s));
        let state = lock(&self.channel_state).clone();

        let st = lock(&self.state);
        let cfg = &st.config;
        let baa_signer = cfg
            .baa_signer_cmd
            .clone()
            .or_else(|| cfg.baa_signer_url.clone());
        let self_handle = cfg
            .self_handle
            .clone()
            .or_else(|| match &state {
                ChannelState::Connected { handle } => Some(handle.clone()),
                _ => None,
            })
            .or_else(|| doctor.default_handle.clone());
        let owner = (!cfg.owner.is_empty()).then(|| cfg.owner.clone());

        IMessageStatus {
            state,
            apple_id_masked,
            self_handle,
            owner,
            allowed: cfg.allowed.clone(),
            threads: st.threads.values().cloned().collect(),
            doctor,
            baa_signer,
            sent_count: st.sent_count,
            received_count: st.received_count,
        }
    }

    /// Process one inbound iMessage: echo check, auth check, slash commands, or `input_with` + thread bind.
    pub fn handle_inbound(&self, msg: InboundMsg, now_ms: u64) -> Result<(), String> {
        if msg.from_self {
            return Ok(());
        }

        let sender = normalize_handle(&msg.sender).unwrap_or_else(|_| msg.sender.clone());
        let chat_id = if msg.is_group {
            msg.chat_id.clone()
        } else {
            normalize_handle(&msg.chat_id).unwrap_or_else(|_| sender.clone())
        };

        {
            let st = lock(&self.state);
            if st.sent_ids.contains(&msg.guid) {
                return Ok(());
            }
            if !st.is_authorized(&sender) {
                drop(st);
                self.host
                    .log("debug", "ignoring message from unauthorized handle");
                return Ok(());
            }
        }

        // Slash commands (only when text starts with `/` and there are no attachments).
        let trimmed = msg.text.trim();
        if msg.attachments.is_empty() && trimmed.starts_with('/') {
            let reply_target = if msg.is_group {
                chat_id.as_str()
            } else {
                sender.as_str()
            };
            let cmd = trimmed.split_whitespace().next().unwrap_or("");
            match cmd {
                "/new" => {
                    let old_session = {
                        let mut st = lock(&self.state);
                        let old = st.session_for_chat(&chat_id).map(str::to_owned);
                        st.unbind_thread(&chat_id)?;
                        old
                    };
                    if let Some(sid) = old_session {
                        lock(&self.turns).remove(&sid);
                    }
                    self.send_text_recorded(reply_target, strings::CMD_NEW_REPLY)?;
                    return Ok(());
                }
                "/status" => {
                    if lock(&self.state).is_owner(&sender) {
                        let status = self.status_snapshot();
                        let line = format_status_line(&status);
                        self.send_text_recorded(reply_target, &line)?;
                    } else {
                        self.send_text_recorded(reply_target, strings::CMD_STATUS_OWNER_ONLY)?;
                    }
                    return Ok(());
                }
                "/help" => {
                    self.send_text_recorded(reply_target, strings::CMD_HELP_REPLY)?;
                    return Ok(());
                }
                _ => {}
            }
        }

        if trimmed.is_empty() && msg.attachments.is_empty() {
            return Ok(());
        }

        let existing_session = {
            let mut st = lock(&self.state);
            let existing = st.session_for_chat(&chat_id).map(str::to_owned);
            st.received_count += 1;
            existing
        };

        let body = if trimmed.is_empty() && !msg.attachments.is_empty() {
            "[attachment]".to_string()
        } else {
            msg.text.clone()
        };
        let chat_kind = if msg.is_group { "group" } else { "dm" };
        let files: Vec<String> = msg
            .attachments
            .iter()
            .map(|a| a.path.to_string_lossy().into_owned())
            .collect();

        let params = json!({
            "text": body,
            "session": existing_session,
            "chat": chat_kind,
            "from": sender,
            "title": msg.group_title,
            "files": files,
        });

        let reply = self.host.input_with(params)?;
        let returned_session = reply.get("session").and_then(Value::as_str);

        if let Some(sid) = returned_session {
            lock(&self.state).bind_thread(
                &chat_id,
                sid,
                chat_kind,
                msg.group_title.clone(),
                now_ms,
            )?;
        }

        self.host.emit(
            "message_received",
            json!({
                "from": sender,
                "chat_id": chat_id,
                "guid": msg.guid,
            }),
            returned_session,
        );

        let typing_target = if msg.is_group {
            chat_id.as_str()
        } else {
            sender.as_str()
        };
        let _ = self.transport.send_typing(typing_target, true);
        Ok(())
    }

    /// Handle one `agent.events` notification (`TurnStarted`, `TextDelta`, `TurnFinished`, `Error`).
    pub fn handle_agent_event(&self, event_type: &str, session: Option<&str>, data: &Value) {
        let Some(sid) = session else {
            return;
        };
        let Some(binding) = lock(&self.state).chat_for_session(sid).cloned() else {
            return;
        };

        match event_type {
            "TurnStarted" => {
                lock(&self.turns).insert(sid.to_string(), String::new());
                let _ = self.transport.send_typing(&binding.chat_id, true);
            }
            "TextDelta" => {
                if let Some(delta) = data
                    .get("text")
                    .or_else(|| data.get("delta"))
                    .and_then(Value::as_str)
                {
                    lock(&self.turns)
                        .entry(sid.to_string())
                        .or_default()
                        .push_str(delta);
                }
            }
            "TurnFinished" => {
                let buf = lock(&self.turns).remove(sid).unwrap_or_default();
                let _ = self.transport.send_typing(&binding.chat_id, false);
                if !buf.is_empty()
                    && let Err(e) = self.send_plain_chunks(&binding.chat_id, &buf)
                {
                    self.host
                        .log("warn", &format!("failed to send iMessage reply: {e}"));
                }
            }
            "Error" => {
                lock(&self.turns).remove(sid);
                let _ = self.transport.send_typing(&binding.chat_id, false);
                let message = data
                    .get("message")
                    .or_else(|| data.get("error"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("unknown error");
                let text = format!("Error: {message}");
                if let Err(e) = self.send_plain_chunks(&binding.chat_id, &text) {
                    self.host
                        .log("warn", &format!("failed to send iMessage error reply: {e}"));
                }
            }
            _ => {}
        }
    }

    /// Handle `secrets.events#SecretRequested` or `tools.approval-requested` notices on bound sessions.
    pub fn handle_prompt_notice(&self, topic: &str, session: Option<&str>, data: &Value) {
        let Some(sid) = session else {
            return;
        };
        let Some(binding) = lock(&self.state).chat_for_session(sid).cloned() else {
            return;
        };

        let notice = match topic {
            "secrets.events" => {
                let name = data
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("a secret");
                format!(
                    "{} {} — {}",
                    strings::SECRET_NOTICE_PREFIX,
                    name,
                    strings::SECRET_NOTICE_SUFFIX
                )
            }
            "tools.approval-requested" => {
                let tool = data
                    .get("tool")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("a tool");
                format!(
                    "theuth needs approval for {} — {}",
                    tool,
                    strings::APPROVAL_NOTICE_SUFFIX
                )
            }
            _ => return,
        };

        if let Err(e) = self.send_text_recorded(&binding.chat_id, &notice) {
            self.host.log(
                "warn",
                &format!("failed to send iMessage prompt notice: {e}"),
            );
        }
    }

    /// Deliver an out-of-band `message_user via=imessage` message (bound session or owner fallback).
    pub fn handle_channel_deliver(&self, params: ChannelDeliverParams) -> ChannelDeliverResult {
        let is_connected = matches!(*lock(&self.channel_state), ChannelState::Connected { .. });

        let (target, body) = if !params.fallback {
            let bound_chat = {
                let st = lock(&self.state);
                params
                    .sessions
                    .iter()
                    .find_map(|sid| st.chat_for_session(sid).map(|b| b.chat_id.clone()))
            };
            let Some(chat_id) = bound_chat else {
                return ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: None,
                };
            };
            if !is_connected {
                return ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: Some(strings::ERR_NOT_CONNECTED.into()),
                };
            }
            (chat_id, params.text)
        } else {
            if !is_connected {
                return ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: Some(strings::ERR_NOT_CONNECTED.into()),
                };
            }
            let owner = lock(&self.state).config.owner.clone();
            if owner.is_empty() {
                return ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: Some(strings::ERR_NO_OWNER.into()),
                };
            }
            (owner, format!("{}\n{}", params.origin, params.text))
        };

        let chunks = markdown_to_plain_chunks(&body, MAX_CHUNK_CHARS);
        let total_parts = chunks.len() + params.files.len();
        let mut delivered_parts = 0usize;

        for chunk in chunks {
            if let Err(e) = self.send_text_recorded(&target, &chunk) {
                if delivered_parts > 0 {
                    let msg = format!("delivered {delivered_parts} of {total_parts} parts: {e}");
                    return ChannelDeliverResult {
                        delivered: true,
                        destination: Some(format!("{CHANNEL_NAME}: {target} (partial: {msg})")),
                        error: Some(format!("imessage: {msg}")),
                    };
                }
                return ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: Some(format!("imessage: {e}")),
                };
            }
            delivered_parts += 1;
        }

        for f in &params.files {
            match self
                .transport
                .send_file(&target, Path::new(&f.path), &f.name, &f.mime, None)
            {
                Ok(receipt) => {
                    let mut st = lock(&self.state);
                    st.sent_ids.insert(receipt.guid);
                    st.sent_count += 1;
                    delivered_parts += 1;
                }
                Err(e) => {
                    if delivered_parts > 0 {
                        let msg = format!(
                            "delivered {delivered_parts} of {total_parts} parts; attachment {} failed: {e}",
                            f.name
                        );
                        return ChannelDeliverResult {
                            delivered: true,
                            destination: Some(format!("{CHANNEL_NAME}: {target} (partial: {msg})")),
                            error: Some(format!("imessage: {msg}")),
                        };
                    }
                    return ChannelDeliverResult {
                        delivered: false,
                        destination: None,
                        error: Some(format!("imessage: attachment {} failed: {e}", f.name)),
                    };
                }
            }
        }

        ChannelDeliverResult {
            delivered: true,
            destination: Some(format!("{CHANNEL_NAME}: {target}")),
            error: None,
        }
    }

    /// Tool helper: `imessage_status`.
    #[must_use]
    pub fn tool_status(&self) -> Value {
        let status = self.status_snapshot();
        let summary = format_status_line(&status);
        let status_json = serde_json::to_value(&status).unwrap_or_else(|_| json!({}));
        json!({
            "content": [{"type": "text", "text": summary}],
            "structuredContent": status_json,
            "isError": false,
        })
    }

    /// Tool helper: `imessage_owner_set`.
    pub fn tool_owner_set(&self, owner: &str) -> Result<Value, String> {
        let norm = lock(&self.state).set_owner(owner)?;
        Ok(json!({
            "owner": norm,
            "message": format!("iMessage owner set to {norm}"),
        }))
    }

    /// Tool helper: `imessage_allow`.
    pub fn tool_allow(&self, handle: &str) -> Result<Value, String> {
        let norm = lock(&self.state).allow(handle)?;
        Ok(json!({
            "allowed": norm,
            "message": format!("Allowed iMessage handle {norm}"),
        }))
    }

    /// Tool helper: `imessage_remove_allowed`.
    pub fn tool_remove_allowed(&self, handle: &str) -> Result<Value, String> {
        let norm = lock(&self.state).remove_allowed(handle)?;
        Ok(json!({
            "removed": norm,
            "message": format!("Removed iMessage handle {norm}"),
        }))
    }
}

// ---------------------------------------------------------------------------------------------
// In-process HostBridge backed by theuth's native runtime, agent supervisor, and vault.

#[derive(Deserialize)]
struct FieldSpec {
    name: String,
    label: String,
    #[serde(default = "default_true")]
    masked: bool,
    #[serde(default)]
    note: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Native in-process [`HostBridge`] using `chat_common::port`, `agent::Agents`, and `secrets`.
pub struct RuntimeHostBridge {
    rt: Runtime,
    tokio: tokio::runtime::Handle,
    state: Arc<Mutex<IMessageState>>,
    setup_session: AsyncMutex<Option<SessionId>>,
}

impl RuntimeHostBridge {
    /// Build a runtime-backed bridge bound to `rt`, `tokio`, and shared `state`.
    #[must_use]
    pub fn new(
        rt: Runtime,
        tokio: tokio::runtime::Handle,
        state: Arc<Mutex<IMessageState>>,
    ) -> Self {
        Self {
            rt,
            tokio,
            state,
            setup_session: AsyncMutex::new(None),
        }
    }

    async fn headless_setup_session(&self) -> Result<SessionId, String> {
        let mut held = self.setup_session.lock().await;
        if let Some(sid) = *held {
            return Ok(sid);
        }
        let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "the agent supervisor is not running".to_owned())?;
        let open = agents
            .ask(agent::CreateSession {
                options: agent::CreateSessionOptions {
                    project: None,
                    cap: Some(tools::Risk::ReadOnly),
                    system: true,
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .map_err(|e| format!("create iMessage setup session: {e}"))?;
        let _ = agents
            .ask(agent::RenameSession {
                session: open.session,
                title: "imessage: setup".into(),
            })
            .await;
        *held = Some(open.session);
        Ok(open.session)
    }
}

fn lookup_secrets_actor() -> Result<ActorRef<SecretsActor>, String> {
    ActorRef::<SecretsActor>::lookup(SECRETS_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| "the secrets vault is not available".to_owned())
}

impl HostBridge for RuntimeHostBridge {
    fn input_with(&self, params: Value) -> Result<Value, String> {
        let text = params
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let existing_session = params
            .get("session")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<SessionId>().ok());
        let chat = match params.get("chat").and_then(Value::as_str) {
            Some("group") => ChannelChat::Group,
            _ => ChannelChat::Dm,
        };
        let from = params
            .get("from")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let files: Vec<PathBuf> = params
            .get("files")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();

        let is_owner = from.as_deref().is_some_and(|sender| {
            let owner = &lock(&self.state).config.owner;
            !owner.is_empty() && owner == sender
        });
        let scope = if is_owner {
            PeerScope::Owner
        } else {
            PeerScope::Isolated
        };

        let origin = ChannelOrigin {
            via: ChannelVia::IMessage,
            chat,
            from,
            title,
        };

        self.tokio.block_on(async move {
            let target = match existing_session {
                Some(sid) => sid,
                None => chat_common::port::new_root(scope).await?,
            };
            let sid = chat_common::port::send_input(Some(target), text, files, origin).await?;
            Ok(json!({ "session": sid.to_string() }))
        })
    }

    fn secret_request(
        &self,
        title: &str,
        fields: Value,
        expires: Option<&str>,
    ) -> Result<Value, String> {
        let specs: Vec<FieldSpec> =
            serde_json::from_value(fields).map_err(|e| format!("invalid secret fields: {e}"))?;
        let expires = expires
            .map(|e| secrets::expiry::normalize(e, now_ms()))
            .transpose()?;
        let fields: Vec<SecretRequestField> = specs
            .into_iter()
            .map(|f| SecretRequestField {
                name: f.name,
                label: f.label,
                masked: f.masked,
                current: None,
                note: f.note,
            })
            .collect();
        let title = title.to_owned();

        self.tokio.block_on(async move {
            let session = self.headless_setup_session().await?;
            let actor = lookup_secrets_actor()?;
            let out = actor
                .ask(secrets::Request {
                    session,
                    title: Some(title),
                    fields,
                    id: None,
                    expires,
                })
                .await
                .map_err(|e| match e {
                    kameo::error::SendError::HandlerError(msg) => msg,
                    other => other.to_string(),
                })?;
            let status = if !out.stored.is_empty() {
                "stored"
            } else if out.waived {
                "waived"
            } else if out.timed_out {
                "timed_out"
            } else {
                "declined"
            };
            let stored: Vec<Value> = out
                .stored
                .into_iter()
                .map(|(name, version)| json!({ "name": name, "version": version }))
                .collect();
            Ok(json!({
                "status": status,
                "stored": stored,
                "expires_ms": out.expires_ms,
            }))
        })
    }

    fn secret_get(&self, name: &str) -> Result<Option<(String, u32)>, String> {
        let name = name.to_owned();
        let rt = self.rt.clone();
        self.tokio.block_on(async move {
            let Some(vault) = secrets::handle(&rt).await else {
                return Ok(None);
            };
            Ok(vault
                .get_versioned(&name)
                .map(|(ver, val)| (val.as_str().to_owned(), ver)))
        })
    }

    fn secret_set(&self, name: &str, value: &str, note: Option<&str>) -> Result<u32, String> {
        let req = secrets::Set {
            name: name.to_owned(),
            value: value.to_owned(),
            note: note.map(str::to_owned),
            source: CHANNEL_NAME.to_owned(),
        };
        self.tokio.block_on(async move {
            let actor = lookup_secrets_actor()?;
            let info = actor.ask(req).await.map_err(|e| match e {
                kameo::error::SendError::HandlerError(msg) => msg,
                other => other.to_string(),
            })?;
            Ok(info.current)
        })
    }

    fn secret_delete(&self, name: &str) -> Result<bool, String> {
        let name = name.to_owned();
        self.tokio.block_on(async move {
            let actor = lookup_secrets_actor()?;
            match actor.ask(secrets::Delete { name }).await {
                Ok(()) => Ok(true),
                Err(kameo::error::SendError::HandlerError(msg))
                    if msg.contains("unknown") || msg.contains("not found") =>
                {
                    Ok(false)
                }
                Err(kameo::error::SendError::HandlerError(msg)) => Err(msg),
                Err(other) => Err(other.to_string()),
            }
        })
    }

    fn emit(&self, event: &str, data: Value, session: Option<&str>) {
        let redacted = redact_event_data(&data);
        tracing::debug!(
            event = event,
            session = session.unwrap_or(""),
            data = %redacted,
            "imessage channel event"
        );
    }

    fn log(&self, level: &str, message: &str) {
        match level {
            "error" => tracing::error!("imessage: {message}"),
            "warn" => tracing::warn!("imessage: {message}"),
            "info" => tracing::info!("imessage: {message}"),
            _ => tracing::debug!("imessage: {message}"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Bus subscriber and channel supervisor.

enum BusEvent {
    Agent(Box<AgentEvent>),
    Secret(Box<SecretsEvent>),
    Approval(Box<ApprovalRequested>),
}

#[derive(Actor)]
struct Bus {
    tx: mpsc::UnboundedSender<BusEvent>,
}

impl Message<AgentEvent> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: AgentEvent, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(BusEvent::Agent(Box::new(m)));
    }
}

impl Message<SecretsEvent> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: SecretsEvent, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(BusEvent::Secret(Box::new(m)));
    }
}

impl Message<ApprovalRequested> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: ApprovalRequested, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(BusEvent::Approval(Box::new(m)));
    }
}

struct Inner {
    router: Arc<ChannelRouter>,
    rt: Runtime,
}

/// Control handle shared by the `"imessage"` actor and `agent::UserSink`. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}

impl Handle {
    /// Underlying [`ChannelRouter`].
    #[must_use]
    pub fn router(&self) -> Arc<ChannelRouter> {
        Arc::clone(&self.inner.router)
    }

    /// Update the live [`ChannelState`] and publish [`IMessageEvent`] on the bus.
    pub fn set_state(&self, next: ChannelState) {
        let ev = IMessageEvent::from_state(&next);
        *lock(&self.inner.router.channel_state) = next;
        let rt = self.inner.rt.clone();
        tokio::spawn(async move {
            rt.publish(ev).await;
        });
    }

    /// Current [`IMessageStatus`] snapshot.
    pub async fn status(&self) -> IMessageStatus {
        let router = self.router();
        tokio::task::spawn_blocking(move || router.status_snapshot())
            .await
            .unwrap_or_else(|_| self.inner.router.status_snapshot())
    }

    /// Trigger native masked Apple ID sign-in card and run SRP-6a + GrandSlam login.
    pub async fn sign_in(&self) -> Result<(), String> {
        if matches!(
            *lock(&self.inner.router.channel_state),
            ChannelState::Blocked { .. }
        ) {
            return Err(strings::APPLE_BLOCKED_HINT.into());
        }
        let handle = self.clone();
        tokio::task::spawn_blocking(move || {
            let runtime_dir = lock(&handle.inner.router.state).runtime_dir();
            let next = AuthFlow::start_sign_in(
                handle.inner.router.host.as_ref(),
                handle.inner.router.transport.as_ref(),
                &runtime_dir,
            )?;
            handle.set_state(next);
            Ok(())
        })
        .await
        .map_err(|e| format!("imessage sign_in task failed: {e}"))?
    }

    /// Trigger native masked 2FA card and complete login.
    pub async fn submit_twofa(&self) -> Result<(), String> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || {
            let runtime_dir = lock(&handle.inner.router.state).runtime_dir();
            let next = AuthFlow::submit_twofa(
                handle.inner.router.host.as_ref(),
                handle.inner.router.transport.as_ref(),
                &runtime_dir,
            )?;
            handle.set_state(next);
            Ok(())
        })
        .await
        .map_err(|e| format!("imessage submit_twofa task failed: {e}"))?
    }

    /// Complete one-time SEP BAA registration and connect to APNs.
    pub async fn register(&self, requested_handle: Option<String>) -> Result<(), String> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || {
            let (runtime_dir, target, baa_cmd, baa_url) = {
                let st = lock(&handle.inner.router.state);
                let cs = lock(&handle.inner.router.channel_state).clone();
                let candidate = requested_handle
                    .filter(|h| !h.trim().is_empty())
                    .or_else(|| st.config.self_handle.clone())
                    .or_else(|| match cs {
                        ChannelState::NeedsRegistration {
                            handles, apple_id, ..
                        } => handles.into_iter().next().or(Some(apple_id)),
                        _ => None,
                    });
                let Some(raw) = candidate else {
                    return Err("no handle specified for iMessage registration".into());
                };
                let norm = normalize_handle(&raw)?;
                (
                    st.runtime_dir(),
                    norm,
                    st.config.baa_signer_cmd.clone(),
                    st.config.baa_signer_url.clone(),
                )
            };

            let next = AuthFlow::register_and_connect(
                handle.inner.router.host.as_ref(),
                handle.inner.router.transport.as_ref(),
                &runtime_dir,
                &target,
                baa_cmd.as_deref(),
                baa_url.as_deref(),
            )?;
            if let ChannelState::Connected { handle: ref active } = next {
                let mut st = lock(&handle.inner.router.state);
                st.config.self_handle = Some(active.clone());
                let _ = st.save_config();
            }
            handle.set_state(next);
            Ok(())
        })
        .await
        .map_err(|e| format!("imessage register task failed: {e}"))?
    }

    /// Verify live IDS registration without loopback.
    pub async fn verify(&self) -> Result<String, String> {
        let router = self.router();
        tokio::task::spawn_blocking(move || router.transport.verify_registration(false))
            .await
            .map_err(|e| format!("imessage verify task failed: {e}"))?
    }

    /// Sign out: disconnect transport, wipe runtime files, delete all `imessage.*` vault keys.
    pub async fn sign_out(&self) -> Result<(), String> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || {
            let runtime_dir = lock(&handle.inner.router.state).runtime_dir();
            let next = AuthFlow::sign_out(
                handle.inner.router.host.as_ref(),
                handle.inner.router.transport.as_ref(),
                &runtime_dir,
            )?;
            {
                let mut st = lock(&handle.inner.router.state);
                st.config.self_handle = None;
                let _ = st.save_config();
            }
            handle.set_state(next);
            Ok(())
        })
        .await
        .map_err(|e| format!("imessage sign_out task failed: {e}"))?
    }

    /// Update live owner handle in state.
    pub fn set_owner(&self, owner: &str) -> Result<String, String> {
        lock(&self.inner.router.state).set_owner(owner)
    }

    /// Add an allowed sender handle in live state.
    pub fn allow(&self, handle: &str) -> Result<String, String> {
        lock(&self.inner.router.state).allow(handle)
    }

    /// Remove an allowed sender handle in live state.
    pub fn remove_allowed(&self, handle: &str) -> Result<String, String> {
        lock(&self.inner.router.state).remove_allowed(handle)
    }

    /// Configure or clear the BAA signer URL or local command.
    pub fn set_baa_signer(&self, signer: &str) -> Result<(), String> {
        lock(&self.inner.router.state).set_baa_signer(signer)
    }
}

/// Redact an identifier (handle or message GUID) to at most its last 4 characters.
fn redact_tail(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 4 {
        "***".to_owned()
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("***{tail}")
    }
}

/// Redact handle and GUID fields in emitted channel telemetry payloads before logging.
fn redact_event_data(data: &Value) -> Value {
    const SENSITIVE_KEYS: &[&str] = &["from", "chat_id", "guid", "handle", "owner"];
    match data {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if SENSITIVE_KEYS.contains(&k.as_str())
                    && let Some(s) = v.as_str()
                {
                    out.insert(k.clone(), Value::String(redact_tail(s)));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Spawn the built-in iMessage channel supervisor (bus subscriber + courier poll thread).
pub fn spawn(transport: Arc<dyn IMessageTransport>, cfg: IMessageConfig, rt: Runtime) -> Handle {
    spawn_with_patch(transport, IMessageConfigPatch::from_config(&cfg), rt)
}

/// Spawn the built-in iMessage channel supervisor with an authoritative `config.yaml` patch.
pub fn spawn_with_patch(
    transport: Arc<dyn IMessageTransport>,
    patch: IMessageConfigPatch,
    rt: Runtime,
) -> Handle {
    let imessage_dir = rt.data_dir.join(CHANNEL_NAME);
    let state = Arc::new(Mutex::new(IMessageState::load_with_patch(
        &imessage_dir,
        &patch,
    )));
    let channel_state = Arc::new(Mutex::new(ChannelState::Unconfigured));
    let tokio_handle = tokio::runtime::Handle::current();
    let host: Arc<dyn HostBridge> = Arc::new(RuntimeHostBridge::new(
        rt.clone(),
        tokio_handle.clone(),
        Arc::clone(&state),
    ));
    let router = Arc::new(ChannelRouter::new(state, channel_state, transport, host));
    let handle = Handle {
        inner: Arc::new(Inner {
            router: Arc::clone(&router),
            rt: rt.clone(),
        }),
    };

    // 1. Ordered bus event worker (agent replies, secret request notices, approval notices).
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<BusEvent>();
    let bus_rt = rt.clone();
    let bus_router = Arc::clone(&router);
    tokio::spawn(async move {
        let bus = Bus::spawn_with_mailbox(Bus { tx: ev_tx }, runtime::subscriber_mailbox());
        bus_rt.subscribe::<Bus, AgentEvent>(&bus).await;
        bus_rt.subscribe::<Bus, SecretsEvent>(&bus).await;
        bus_rt.subscribe::<Bus, ApprovalRequested>(&bus).await;

        loop {
            let ev = tokio::select! {
                () = bus_rt.shutdown.cancelled() => break,
                ev = ev_rx.recv() => match ev {
                    Some(ev) => ev,
                    None => break,
                },
            };
            let router = Arc::clone(&bus_router);
            let _ = tokio::task::spawn_blocking(move || dispatch_bus_event(&router, ev)).await;
        }
    });

    // 2. Blocking startup hydration + APNs courier poll/reconnect thread.
    let courier_handle = handle.clone();
    let courier_rt = rt.clone();
    let _ = thread::Builder::new()
        .name("imessage-courier".into())
        .spawn(move || courier_loop(courier_handle, courier_rt, tokio_handle));

    handle
}

fn dispatch_bus_event(router: &ChannelRouter, ev: BusEvent) {
    match ev {
        BusEvent::Agent(ae) => match *ae {
            AgentEvent::TurnStarted { session, .. } => {
                router.handle_agent_event("TurnStarted", Some(&session.to_string()), &json!({}));
            }
            AgentEvent::TextDelta { session, text, .. } => {
                router.handle_agent_event(
                    "TextDelta",
                    Some(&session.to_string()),
                    &json!({ "text": text }),
                );
            }
            AgentEvent::TurnFinished { session, .. } => {
                router.handle_agent_event("TurnFinished", Some(&session.to_string()), &json!({}));
            }
            AgentEvent::Error {
                session, message, ..
            } => {
                router.handle_agent_event(
                    "Error",
                    Some(&session.to_string()),
                    &json!({ "message": message }),
                );
            }
            _ => {}
        },
        BusEvent::Secret(se) => {
            if let SecretsEvent::Requested { session, name, .. } = *se {
                router.handle_prompt_notice(
                    "secrets.events",
                    Some(&session.to_string()),
                    &json!({ "name": name }),
                );
            }
        }
        BusEvent::Approval(req) => {
            router.handle_prompt_notice(
                "tools.approval-requested",
                Some(&req.session.to_string()),
                &json!({ "tool": req.tool }),
            );
        }
    }
}

fn courier_loop(handle: Handle, rt: Runtime, tokio_handle: tokio::runtime::Handle) {
    courier_loop_with_timing(handle, rt, tokio_handle, 500, Duration::from_millis(500), 2);
}

fn courier_loop_with_timing(
    handle: Handle,
    rt: Runtime,
    tokio_handle: tokio::runtime::Handle,
    poll_timeout_ms: u64,
    sleep_step: Duration,
    steps_per_backoff_sec: u64,
) {
    let publish_sync = |next: ChannelState| {
        let ev = IMessageEvent::from_state(&next);
        *lock(&handle.inner.router.channel_state) = next;
        let rt_pub = rt.clone();
        tokio_handle.spawn(async move {
            rt_pub.publish(ev).await;
        });
    };

    let (runtime_dir, inbox_dir, is_mock) = {
        let st = lock(&handle.inner.router.state);
        (st.runtime_dir(), st.inbox_dir(), st.config.mock)
    };

    // Hydrate runtime state from vault if present.
    if let Err(e) = AuthFlow::hydrate_from_vault(handle.inner.router.host.as_ref(), &runtime_dir) {
        tracing::warn!(error = %e, "imessage: failed to hydrate state bundle from vault");
    }

    // Attempt initial connect if local state is ready or mock transport is active.
    let doc = handle.inner.router.transport.doctor();
    if doc.ok || is_mock {
        publish_sync(ChannelState::Connecting);
        match handle.inner.router.transport.connect() {
            Ok(active_handle) => {
                {
                    let mut st = lock(&handle.inner.router.state);
                    if st.config.self_handle.is_none() && !active_handle.is_empty() {
                        st.config.self_handle = Some(active_handle.clone());
                        let _ = st.save_config();
                    }
                }
                publish_sync(ChannelState::Connected {
                    handle: active_handle,
                });
            }
            Err(e) if is_apple_blocked(&e) => {
                tracing::debug!(error = %e, "imessage: initial connect blocked by Apple (raw error)");
                tracing::error!("imessage: Apple activation block detected; halting retries");
                publish_sync(ChannelState::Blocked {
                    reason: strings::APPLE_BLOCKED_HINT.into(),
                });
            }
            Err(e) => {
                let category = crate::classify_error_reason(&e);
                tracing::debug!(error = %e, category, "imessage: initial connect failed (raw error)");
                tracing::warn!(
                    category,
                    retry_in_secs = 5,
                    "imessage: initial connect failed"
                );
                publish_sync(ChannelState::Disconnected {
                    retry_in_secs: 5,
                    reason: category.to_owned(),
                });
            }
        }
    } else if doc.signed_in {
        let apple_id = handle
            .inner
            .router
            .host
            .secret_get(SECRET_APPLE_ID)
            .ok()
            .flatten()
            .map(|(v, _)| v)
            .unwrap_or_default();
        let handles = doc.default_handle.into_iter().collect();
        publish_sync(ChannelState::NeedsRegistration { apple_id, handles });
    } else {
        publish_sync(ChannelState::Unconfigured);
    }

    let mut backoff_secs: u64 = 2;
    while !rt.shutdown.is_cancelled() {
        let current = lock(&handle.inner.router.channel_state).clone();
        match current {
            ChannelState::Connected { .. } => {
                match handle
                    .inner
                    .router
                    .transport
                    .poll(poll_timeout_ms, &inbox_dir)
                {
                    Ok(msgs) => {
                        backoff_secs = 2;
                        for msg in msgs {
                            if let Err(e) = handle.inner.router.handle_inbound(msg, now_ms()) {
                                tracing::warn!(error = %e, "imessage: inbound routing failed");
                            }
                        }
                    }
                    Err(e) if is_apple_blocked(&e) => {
                        tracing::debug!(error = %e, "imessage: Apple activation block detail");
                        tracing::error!(
                            "imessage: Apple activation block detected; halting retries"
                        );
                        publish_sync(ChannelState::Blocked {
                            reason: strings::APPLE_BLOCKED_HINT.into(),
                        });
                    }
                    Err(e) => {
                        let category = crate::classify_error_reason(&e);
                        tracing::debug!(error = %e, category, retry_in_secs = backoff_secs, "imessage: courier disconnected (raw error)");
                        tracing::warn!(
                            category,
                            retry_in_secs = backoff_secs,
                            "imessage: courier disconnected"
                        );
                        publish_sync(ChannelState::Disconnected {
                            retry_in_secs: backoff_secs,
                            reason: category.to_owned(),
                        });
                    }
                }
            }
            ChannelState::Disconnected { retry_in_secs, .. } => {
                let wait = retry_in_secs.clamp(1, 300);
                let total_steps = wait.saturating_mul(steps_per_backoff_sec).max(1);
                for _ in 0..total_steps {
                    if rt.shutdown.is_cancelled() {
                        return;
                    }
                    if !matches!(
                        *lock(&handle.inner.router.channel_state),
                        ChannelState::Disconnected { .. }
                    ) {
                        break;
                    }
                    thread::sleep(sleep_step);
                }
                if !matches!(
                    *lock(&handle.inner.router.channel_state),
                    ChannelState::Disconnected { .. }
                ) {
                    continue;
                }
                publish_sync(ChannelState::Connecting);
                match handle.inner.router.transport.connect() {
                    Ok(active_handle) => {
                        backoff_secs = 2;
                        let _ = AuthFlow::sync_to_vault(
                            handle.inner.router.host.as_ref(),
                            &runtime_dir,
                        );
                        publish_sync(ChannelState::Connected {
                            handle: active_handle,
                        });
                    }
                    Err(e) if is_apple_blocked(&e) => {
                        tracing::debug!(error = %e, "imessage: reconnect blocked by Apple (raw error)");
                        tracing::error!(
                            "imessage: Apple activation block detected; halting retries"
                        );
                        publish_sync(ChannelState::Blocked {
                            reason: strings::APPLE_BLOCKED_HINT.into(),
                        });
                    }
                    Err(e) => {
                        let category = crate::classify_error_reason(&e);
                        backoff_secs = (backoff_secs.saturating_mul(2)).min(300);
                        tracing::debug!(error = %e, category, retry_in_secs = backoff_secs, "imessage: courier reconnect failed (raw error)");
                        tracing::warn!(
                            category,
                            retry_in_secs = backoff_secs,
                            "imessage: courier reconnect failed"
                        );
                        publish_sync(ChannelState::Disconnected {
                            retry_in_secs: backoff_secs,
                            reason: category.to_owned(),
                        });
                    }
                }
            }
            _ => {
                thread::sleep(sleep_step);
            }
        }
    }
}

/// An unstarted channel handle over `transport` (no courier thread); for unit tests.
#[cfg(test)]
pub(crate) fn unstarted(
    transport: Arc<dyn IMessageTransport>,
    cfg: IMessageConfig,
    rt: Runtime,
    initial_state: ChannelState,
) -> Handle {
    let imessage_dir = rt.data_dir.join(CHANNEL_NAME);
    let state = Arc::new(Mutex::new(IMessageState::load_with_config(
        &imessage_dir,
        &cfg,
    )));
    let tokio_handle = tokio::runtime::Handle::current();
    let host: Arc<dyn HostBridge> = Arc::new(RuntimeHostBridge::new(
        rt.clone(),
        tokio_handle,
        Arc::clone(&state),
    ));
    unstarted_with_host(transport, state, host, rt, initial_state)
}

#[cfg(test)]
fn unstarted_with_host(
    transport: Arc<dyn IMessageTransport>,
    state: Arc<Mutex<IMessageState>>,
    host: Arc<dyn HostBridge>,
    rt: Runtime,
    initial_state: ChannelState,
) -> Handle {
    let channel_state = Arc::new(Mutex::new(initial_state));
    let router = Arc::new(ChannelRouter::new(state, channel_state, transport, host));
    Handle {
        inner: Arc::new(Inner { router, rt }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::contract::{ChannelDeliverFile, DoctorReport, InboundAttachment};
    use crate::mock_transport::{MockOp, MockTransport};

    #[derive(Default)]
    struct FakeHost {
        inputs: Mutex<Vec<Value>>,
        input_reply_session: Mutex<Option<String>>,
        emits: Mutex<Vec<(String, Value, Option<String>)>>,
        logs: Mutex<Vec<(String, String)>>,
        secrets: Mutex<HashMap<String, String>>,
    }

    impl FakeHost {
        fn new() -> Self {
            Self::default()
        }

        fn set_input_session(&self, sid: &str) {
            *lock(&self.input_reply_session) = Some(sid.to_string());
        }

        fn set_secret(&self, name: &str, value: &str) {
            lock(&self.secrets).insert(name.to_string(), value.to_string());
        }

        fn recorded_inputs(&self) -> Vec<Value> {
            lock(&self.inputs).clone()
        }

        fn recorded_emits(&self) -> Vec<(String, Value, Option<String>)> {
            lock(&self.emits).clone()
        }

        fn recorded_logs(&self) -> Vec<(String, String)> {
            lock(&self.logs).clone()
        }
    }

    impl HostBridge for FakeHost {
        fn input_with(&self, params: Value) -> Result<Value, String> {
            lock(&self.inputs).push(params);
            let sid = lock(&self.input_reply_session)
                .clone()
                .unwrap_or_else(|| "sess-default".to_string());
            Ok(json!({ "session": sid }))
        }

        fn secret_request(
            &self,
            _title: &str,
            _fields: Value,
            _expires: Option<&str>,
        ) -> Result<Value, String> {
            Ok(json!({ "ok": true }))
        }

        fn secret_get(&self, name: &str) -> Result<Option<(String, u32)>, String> {
            Ok(lock(&self.secrets).get(name).cloned().map(|v| (v, 1)))
        }

        fn secret_set(&self, name: &str, value: &str, _note: Option<&str>) -> Result<u32, String> {
            lock(&self.secrets).insert(name.to_string(), value.to_string());
            Ok(1)
        }

        fn secret_delete(&self, name: &str) -> Result<bool, String> {
            Ok(lock(&self.secrets).remove(name).is_some())
        }

        fn emit(&self, event: &str, data: Value, session: Option<&str>) {
            lock(&self.emits).push((event.to_string(), data, session.map(str::to_owned)));
        }

        fn log(&self, level: &str, message: &str) {
            lock(&self.logs).push((level.to_string(), message.to_string()));
        }
    }

    struct TestFixture {
        _tmp: tempfile::TempDir,
        router: ChannelRouter,
        transport: Arc<MockTransport>,
        host: Arc<FakeHost>,
    }

    impl TestFixture {
        fn new(initial_state: ChannelState) -> Self {
            let tmp = tempfile::tempdir().expect("create tempdir");
            let state = Arc::new(Mutex::new(IMessageState::load(tmp.path())));
            let channel_state = Arc::new(Mutex::new(initial_state));
            let transport = Arc::new(MockTransport::new());
            let host = Arc::new(FakeHost::new());
            let router = ChannelRouter::new(state, channel_state, transport.clone(), host.clone());
            Self {
                _tmp: tmp,
                router,
                transport,
                host,
            }
        }
    }

    fn make_inbound(guid: &str, sender: &str, text: &str) -> InboundMsg {
        InboundMsg {
            guid: guid.to_string(),
            sender: sender.to_string(),
            chat_id: sender.to_string(),
            is_group: false,
            group_title: None,
            text: text.to_string(),
            attachments: Vec::new(),
            from_self: false,
        }
    }

    #[test]
    fn apple_blocked_detects_6005_and_6009() {
        // Real structured status/code errors match.
        assert!(is_apple_blocked("Apple IDS status=6005 account blocked"));
        assert!(is_apple_blocked("registration failed (code 6009)"));
        assert!(is_apple_blocked("id-register top status 6005"));
        assert!(is_apple_blocked("IDS response status=Some(6009)"));
        assert!(is_apple_blocked("error_code: 6005"));
        assert!(is_apple_blocked(strings::APPLE_BLOCKED_HINT));

        // Incidental digits in byte counts, ports, GUIDs, or longer codes must NOT match.
        assert!(!is_apple_blocked("status=5032 transient retry"));
        assert!(!is_apple_blocked("courier EOF"));
        assert!(!is_apple_blocked("timeout after reading 6005 bytes"));
        assert!(!is_apple_blocked("connect failed 127.0.0.1:6009"));
        assert!(!is_apple_blocked("guid=AB6005CD-1234-6009-FFFF"));
        assert!(!is_apple_blocked("status=60051 unexpected"));
        assert!(!is_apple_blocked("status=60090 unexpected"));
    }

    #[tokio::test]
    async fn courier_loop_halts_on_real_6005_and_retries_on_incidental_digits() {
        use std::sync::atomic::Ordering;

        // Case 1: Real `status=6005` halts reconnect permanently.
        {
            let dir = tempfile::tempdir().unwrap();
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let transport = Arc::new(MockTransport::ready("mailto:bot@example.com", None));
            transport
                .poll_errors
                .lock()
                .unwrap()
                .push_back("Apple IDS status=6005 account blocked".into());
            let state = Arc::new(Mutex::new(IMessageState::load_with_config(
                &dir.path().join(CHANNEL_NAME),
                &IMessageConfig {
                    mock: true,
                    ..IMessageConfig::default()
                },
            )));
            let handle = unstarted_with_host(
                transport.clone(),
                state,
                Arc::new(FakeHost::new()),
                rt.clone(),
                ChannelState::Unconfigured,
            );

            let h = handle.clone();
            let rt_loop = rt.clone();
            let tokio_h = tokio::runtime::Handle::current();
            let jh = thread::spawn(move || {
                courier_loop_with_timing(h, rt_loop, tokio_h, 1, Duration::from_millis(5), 1);
            });

            // Wait until the loop observes the 6005 poll error and enters Blocked.
            for _ in 0..100 {
                if matches!(
                    *lock(&handle.router().channel_state),
                    ChannelState::Blocked { .. }
                ) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Give a few more loop iterations to prove it stays Blocked and never reconnects.
            tokio::time::sleep(Duration::from_millis(40)).await;
            let state_snapshot = lock(&handle.router().channel_state).clone();
            let attempts = transport.connect_attempts.load(Ordering::SeqCst);
            rt.shutdown.cancel();
            jh.join().unwrap();

            assert!(
                matches!(state_snapshot, ChannelState::Blocked { .. }),
                "expected Blocked, got {state_snapshot:?}"
            );
            assert_eq!(attempts, 1, "must not retry connect after real 6005 block");
        }

        // Case 2: Error that merely contains 6005/6009 as byte count/port keeps retrying and recovers.
        {
            let dir = tempfile::tempdir().unwrap();
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let transport = Arc::new(MockTransport::ready("mailto:bot@example.com", None));
            transport
                .poll_errors
                .lock()
                .unwrap()
                .push_back("read timeout after 6005 bytes from 127.0.0.1:6009 (guid-6005)".into());
            let state = Arc::new(Mutex::new(IMessageState::load_with_config(
                &dir.path().join(CHANNEL_NAME),
                &IMessageConfig {
                    mock: true,
                    ..IMessageConfig::default()
                },
            )));
            let handle = unstarted_with_host(
                transport.clone(),
                state,
                Arc::new(FakeHost::new()),
                rt.clone(),
                ChannelState::Unconfigured,
            );

            let h = handle.clone();
            let rt_loop = rt.clone();
            let tokio_h = tokio::runtime::Handle::current();
            let jh = thread::spawn(move || {
                courier_loop_with_timing(h, rt_loop, tokio_h, 1, Duration::from_millis(5), 1);
            });

            // Wait until the loop reconnects (connect_attempts >= 2) and is Connected again.
            for _ in 0..150 {
                if transport.connect_attempts.load(Ordering::SeqCst) >= 2
                    && matches!(
                        *lock(&handle.router().channel_state),
                        ChannelState::Connected { .. }
                    )
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let state_snapshot = lock(&handle.router().channel_state).clone();
            let attempts = transport.connect_attempts.load(Ordering::SeqCst);
            rt.shutdown.cancel();
            jh.join().unwrap();

            assert!(
                matches!(state_snapshot, ChannelState::Connected { .. }),
                "expected loop to reconnect, got {state_snapshot:?}"
            );
            assert!(
                attempts >= 2,
                "expected reconnect attempt after incidental digits error, got {attempts}"
            );
        }
    }

    #[test]
    fn markdown_to_plain_chunks_strips_formatting_and_splits_long_text() {
        assert!(markdown_to_plain_chunks("   \n\n  \t \n", 100).is_empty());

        let md = "\n\n### Daily Summary\n\nHello **world**, __team__, and *friends*! Use `imessage_status`.\nSee [Docs](https://example.com/docs) and [https://a.test](https://a.test).\n```rust\nlet x = **ptr;\n```\n\n";
        let chunks = markdown_to_plain_chunks(md, 4000);
        assert_eq!(chunks.len(), 1);
        let expected = "Daily Summary\n\nHello world, team, and friends! Use imessage_status.\nSee Docs (https://example.com/docs) and https://a.test.\nlet x = **ptr;";
        assert_eq!(chunks[0], expected);

        let long = "Paragraph one has several words.\n\nParagraph two also has words.\nLine three here.\nSupercalifragilisticexpialidocious";
        let split = markdown_to_plain_chunks(long, 20);
        assert!(split.len() >= 5);
        for chunk in &split {
            assert!(
                chunk.chars().count() <= 20,
                "chunk exceeded limit: {chunk:?}"
            );
        }
        let joined = split.join(" ");
        assert!(joined.contains("Paragraph one"));
        assert!(joined.contains("Paragraph two"));
        assert!(joined.contains("Line three"));
        assert!(
            split
                .concat()
                .contains("Supercalifragilisticexpialidocious")
        );

        let emojis = "🎉🎊🎈🎁🎂";
        let emoji_chunks = markdown_to_plain_chunks(emojis, 2);
        assert_eq!(emoji_chunks, vec!["🎉🎊", "🎈🎁", "🎂"]);
    }

    #[test]
    fn unauthorized_inbound_message_is_ignored() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .set_owner("mailto:owner@example.com")
            .unwrap();

        let msg = make_inbound("guid-unauth-1", "mailto:stranger@example.com", "hello?");
        fx.router.handle_inbound(msg, 1_000).unwrap();

        assert!(fx.host.recorded_inputs().is_empty());
        assert!(fx.host.recorded_emits().is_empty());
        assert!(fx.transport.recorded_ops().is_empty());
        assert_eq!(lock(&fx.router.state).received_count, 0);
        assert!(
            fx.host
                .recorded_logs()
                .iter()
                .any(|(lvl, m)| lvl == "debug" && m == "ignoring message from unauthorized handle")
        );
    }

    #[test]
    fn authorized_inbound_routes_to_input_and_binds_thread() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .set_owner("mailto:owner@example.com")
            .unwrap();
        fx.host.set_input_session("sess-42");

        let msg = InboundMsg {
            guid: "guid-auth-1".into(),
            sender: "mailto:owner@example.com".into(),
            chat_id: "mailto:owner@example.com".into(),
            is_group: false,
            group_title: None,
            text: "   ".into(),
            attachments: vec![InboundAttachment {
                path: PathBuf::from("/tmp/inbox/photo.jpg"),
                filename: "photo.jpg".into(),
                mime: "image/jpeg".into(),
            }],
            from_self: false,
        };
        fx.router.handle_inbound(msg, 2_000).unwrap();

        let inputs = fx.host.recorded_inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0]["text"], "[attachment]");
        assert_eq!(inputs[0]["session"], Value::Null);
        assert_eq!(inputs[0]["chat"], "dm");
        assert_eq!(inputs[0]["from"], "mailto:owner@example.com");
        assert_eq!(inputs[0]["files"], json!(["/tmp/inbox/photo.jpg"]));

        {
            let st = lock(&fx.router.state);
            assert_eq!(st.received_count, 1);
            assert_eq!(
                st.session_for_chat("mailto:owner@example.com"),
                Some("sess-42")
            );
        }

        let emits = fx.host.recorded_emits();
        assert_eq!(emits.len(), 1);
        assert_eq!(emits[0].0, "message_received");
        assert_eq!(emits[0].1["from"], "mailto:owner@example.com");
        assert_eq!(emits[0].1["chat_id"], "mailto:owner@example.com");
        assert_eq!(emits[0].1["guid"], "guid-auth-1");
        assert_eq!(emits[0].2.as_deref(), Some("sess-42"));

        assert!(fx.transport.recorded_ops().contains(&MockOp::SendTyping {
            recipient: "mailto:owner@example.com".into(),
            typing: true,
        }));

        let msg2 = make_inbound("guid-auth-2", "mailto:owner@example.com", "follow up");
        fx.router.handle_inbound(msg2, 3_000).unwrap();
        let inputs = fx.host.recorded_inputs();
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[1]["text"], "follow up");
        assert_eq!(inputs[1]["session"], "sess-42");
        assert_eq!(lock(&fx.router.state).received_count, 2);
    }

    #[test]
    fn self_echo_and_sent_guid_are_suppressed() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        {
            let mut st = lock(&fx.router.state);
            st.set_owner("mailto:owner@example.com").unwrap();
            st.sent_ids.insert("guid-already-sent".into());
        }

        let mut self_msg = make_inbound("guid-self-1", "mailto:owner@example.com", "my own echo");
        self_msg.from_self = true;
        fx.router.handle_inbound(self_msg, 1_000).unwrap();

        let sent_echo = make_inbound("guid-already-sent", "mailto:owner@example.com", "echoed");
        fx.router.handle_inbound(sent_echo, 1_100).unwrap();

        assert!(fx.host.recorded_inputs().is_empty());
        assert!(fx.host.recorded_emits().is_empty());
        assert!(fx.transport.recorded_ops().is_empty());
        assert_eq!(lock(&fx.router.state).received_count, 0);
    }

    #[test]
    fn slash_new_unbinds_thread_and_replies_with_exact_string() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        {
            let mut st = lock(&fx.router.state);
            st.set_owner("mailto:owner@example.com").unwrap();
            st.bind_thread("mailto:owner@example.com", "sess-old", "dm", None, 1_000)
                .unwrap();
        }

        let new_cmd = make_inbound("guid-cmd-new", "mailto:owner@example.com", " /new ");
        fx.router.handle_inbound(new_cmd, 2_000).unwrap();

        assert!(fx.host.recorded_inputs().is_empty());
        assert_eq!(
            lock(&fx.router.state).session_for_chat("mailto:owner@example.com"),
            None
        );

        let help_cmd = make_inbound("guid-cmd-help", "mailto:owner@example.com", "/help");
        fx.router.handle_inbound(help_cmd, 2_100).unwrap();

        let status_cmd = make_inbound("guid-cmd-status", "mailto:owner@example.com", "/status");
        fx.router.handle_inbound(status_cmd, 2_200).unwrap();

        let ops = fx.transport.recorded_ops();
        assert_eq!(
            ops[0],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: strings::CMD_NEW_REPLY.into(),
            }
        );
        assert_eq!(
            ops[1],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: strings::CMD_HELP_REPLY.into(),
            }
        );
        assert_eq!(
            ops[2],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: "iMessage: connected · handle=mailto:bot@example.com · owner=mailto:owner@example.com · threads=0".into(),
            }
        );
        assert_eq!(lock(&fx.router.state).sent_count, 3);
    }

    #[test]
    fn agent_events_accumulate_deltas_and_send_on_turn_finished() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .bind_thread("mailto:owner@example.com", "sess-turn-1", "dm", None, 1_000)
            .unwrap();

        fx.router
            .handle_agent_event("TextDelta", Some("sess-other"), &json!({"text": "ignored"}));
        fx.router
            .handle_agent_event("TurnFinished", Some("sess-other"), &json!({}));

        fx.router
            .handle_agent_event("TurnStarted", Some("sess-turn-1"), &json!({}));
        fx.router.handle_agent_event(
            "TextDelta",
            Some("sess-turn-1"),
            &json!({"text": "Hello **bold** "}),
        );
        fx.router.handle_agent_event(
            "TextDelta",
            Some("sess-turn-1"),
            &json!({"delta": "`world`!"}),
        );
        fx.router
            .handle_agent_event("TurnFinished", Some("sess-turn-1"), &json!({}));

        fx.router.handle_agent_event(
            "Error",
            Some("sess-turn-1"),
            &json!({"message": "rate limit exceeded"}),
        );

        let ops = fx.transport.recorded_ops();
        assert_eq!(
            ops,
            vec![
                MockOp::SendTyping {
                    recipient: "mailto:owner@example.com".into(),
                    typing: true,
                },
                MockOp::SendTyping {
                    recipient: "mailto:owner@example.com".into(),
                    typing: false,
                },
                MockOp::SendText {
                    recipient: "mailto:owner@example.com".into(),
                    text: "Hello bold world!".into(),
                },
                MockOp::SendTyping {
                    recipient: "mailto:owner@example.com".into(),
                    typing: false,
                },
                MockOp::SendText {
                    recipient: "mailto:owner@example.com".into(),
                    text: "Error: rate limit exceeded".into(),
                },
            ]
        );
        assert_eq!(lock(&fx.router.state).sent_count, 2);
    }

    #[test]
    fn channel_deliver_bound_pass_and_owner_fallback_with_attachments() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        {
            let mut st = lock(&fx.router.state);
            st.set_owner("mailto:owner@example.com").unwrap();
            st.bind_thread("mailto:friend@example.com", "sess-bound", "dm", None, 1_000)
                .unwrap();
        }

        let res1 = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: false,
            sessions: vec!["sess-missing".into(), "sess-bound".into()],
            origin: "Agent".into(),
            text: "Build **passed**".into(),
            files: vec![ChannelDeliverFile {
                path: "/tmp/report.pdf".into(),
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: 512,
            }],
        });
        assert_eq!(
            res1,
            ChannelDeliverResult {
                delivered: true,
                destination: Some("imessage: mailto:friend@example.com".into()),
                error: None,
            }
        );

        let res2 = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: true,
            sessions: vec!["sess-unbound".into()],
            origin: "Routine: morning".into(),
            text: "All *green*".into(),
            files: vec![ChannelDeliverFile {
                path: "/tmp/chart.png".into(),
                name: "chart.png".into(),
                mime: "image/png".into(),
                bytes: 1024,
            }],
        });
        assert_eq!(
            res2,
            ChannelDeliverResult {
                delivered: true,
                destination: Some("imessage: mailto:owner@example.com".into()),
                error: None,
            }
        );

        let ops = fx.transport.recorded_ops();
        assert_eq!(
            ops,
            vec![
                MockOp::SendText {
                    recipient: "mailto:friend@example.com".into(),
                    text: "Build passed".into(),
                },
                MockOp::SendFile {
                    recipient: "mailto:friend@example.com".into(),
                    filename: "report.pdf".into(),
                    mime: "application/pdf".into(),
                },
                MockOp::SendText {
                    recipient: "mailto:owner@example.com".into(),
                    text: "Routine: morning\nAll green".into(),
                },
                MockOp::SendFile {
                    recipient: "mailto:owner@example.com".into(),
                    filename: "chart.png".into(),
                    mime: "image/png".into(),
                },
            ]
        );
        assert_eq!(lock(&fx.router.state).sent_count, 4);
    }

    #[test]
    fn channel_deliver_returns_not_bound_when_unmatched_and_error_when_no_owner() {
        let fx = TestFixture::new(ChannelState::Disconnected {
            retry_in_secs: 5,
            reason: "offline".into(),
        });

        let unmatched = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: false,
            sessions: vec!["sess-unknown".into()],
            origin: "Agent".into(),
            text: "hi".into(),
            files: Vec::new(),
        });
        assert_eq!(
            unmatched,
            ChannelDeliverResult {
                delivered: false,
                destination: None,
                error: None,
            }
        );

        lock(&fx.router.state)
            .bind_thread(
                "mailto:friend@example.com",
                "sess-bound-offline",
                "dm",
                None,
                1_000,
            )
            .unwrap();
        let bound_offline = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: false,
            sessions: vec!["sess-bound-offline".into()],
            origin: "Agent".into(),
            text: "hi".into(),
            files: Vec::new(),
        });
        assert_eq!(
            bound_offline,
            ChannelDeliverResult {
                delivered: false,
                destination: None,
                error: Some(strings::ERR_NOT_CONNECTED.into()),
            }
        );

        let not_conn = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: true,
            sessions: Vec::new(),
            origin: "Agent".into(),
            text: "hi".into(),
            files: Vec::new(),
        });
        assert_eq!(
            not_conn,
            ChannelDeliverResult {
                delivered: false,
                destination: None,
                error: Some(strings::ERR_NOT_CONNECTED.into()),
            }
        );

        *lock(&fx.router.channel_state) = ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        };
        let no_owner = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: true,
            sessions: Vec::new(),
            origin: "Agent".into(),
            text: "hi".into(),
            files: Vec::new(),
        });
        assert_eq!(
            no_owner,
            ChannelDeliverResult {
                delivered: false,
                destination: None,
                error: Some(strings::ERR_NO_OWNER.into()),
            }
        );
    }

    #[test]
    fn prompt_notice_sends_secret_and_approval_warnings_without_values() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .bind_thread("mailto:owner@example.com", "sess-prompt", "dm", None, 1_000)
            .unwrap();

        fx.router.handle_prompt_notice(
            "secrets.events",
            Some("sess-unbound"),
            &json!({"name": "ignored_key", "value": "top-secret"}),
        );

        fx.router.handle_prompt_notice(
            "secrets.events",
            Some("sess-prompt"),
            &json!({"name": "openai_api_key", "value": "sk-never-leak-this"}),
        );
        fx.router.handle_prompt_notice(
            "tools.approval-requested",
            Some("sess-prompt"),
            &json!({"tool": "shell_exec"}),
        );

        let ops = fx.transport.recorded_ops();
        assert_eq!(ops.len(), 2);
        let expected_secret = format!(
            "{} openai_api_key — {}",
            strings::SECRET_NOTICE_PREFIX,
            strings::SECRET_NOTICE_SUFFIX
        );
        let expected_approval = format!(
            "theuth needs approval for shell_exec — {}",
            strings::APPROVAL_NOTICE_SUFFIX
        );
        assert_eq!(
            ops[0],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: expected_secret.clone(),
            }
        );
        assert!(!expected_secret.contains("sk-never-leak-this"));
        assert_eq!(
            ops[1],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: expected_approval,
            }
        );
    }

    #[test]
    fn tools_manage_owner_and_allowlist_and_report_status() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        fx.host.set_secret(SECRET_APPLE_ID, "alice@example.com");
        *lock(&fx.transport.doctor_report) = DoctorReport {
            ok: true,
            adi_provisioned: true,
            signed_in: true,
            ids_auth_cert_days: Some(85),
            push_cert_days: Some(360),
            madrid_cert_days: Some(90),
            default_handle: Some("mailto:bot@example.com".into()),
            summary: "healthy".into(),
        };
        {
            let mut st = lock(&fx.router.state);
            st.config.baa_signer_url = Some("https://baa.internal/sign".into());
        }

        let owner_res = fx.router.tool_owner_set("Owner@Example.com").unwrap();
        assert_eq!(owner_res["owner"], "mailto:owner@example.com");
        assert_eq!(
            owner_res["message"],
            "iMessage owner set to mailto:owner@example.com"
        );

        let allow_res = fx.router.tool_allow("+15551234567").unwrap();
        assert_eq!(allow_res["allowed"], "tel:+15551234567");
        assert_eq!(
            allow_res["message"],
            "Allowed iMessage handle tel:+15551234567"
        );

        let status_val = fx.router.tool_status();
        assert_eq!(status_val["isError"], false);
        assert_eq!(status_val["content"][0]["type"], "text");
        let summary = status_val["content"][0]["text"].as_str().unwrap();
        assert!(summary.contains("connected"));
        assert!(summary.contains("mailto:owner@example.com"));

        let parsed: IMessageStatus =
            serde_json::from_value(status_val["structuredContent"].clone()).unwrap();
        assert_eq!(parsed.owner.as_deref(), Some("mailto:owner@example.com"));
        assert_eq!(parsed.allowed, vec!["tel:+15551234567".to_string()]);
        assert_eq!(
            parsed.self_handle.as_deref(),
            Some("mailto:bot@example.com")
        );
        assert_eq!(
            parsed.baa_signer.as_deref(),
            Some("https://baa.internal/sign")
        );
        assert!(parsed.doctor.ok);
        let masked = parsed.apple_id_masked.as_deref().unwrap();
        assert_ne!(masked, "alice@example.com");
        assert!(masked.contains("@example.com"));

        let remove_res = fx.router.tool_remove_allowed("+15551234567").unwrap();
        assert_eq!(remove_res["removed"], "tel:+15551234567");
        assert_eq!(
            remove_res["message"],
            "Removed iMessage handle tel:+15551234567"
        );
        assert!(fx.router.status_snapshot().allowed.is_empty());
    }

    #[test]
    fn slash_status_is_owner_only_and_hides_details_from_other_peers() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        {
            let mut st = lock(&fx.router.state);
            st.set_owner("mailto:owner@example.com").unwrap();
            st.allow("mailto:friend@example.com").unwrap();
            st.bind_thread("mailto:owner@example.com", "sess-1", "dm", None, 1_000)
                .unwrap();
        }

        let peer_cmd = make_inbound("guid-peer-status", "mailto:friend@example.com", "/status");
        fx.router.handle_inbound(peer_cmd, 2_000).unwrap();

        let owner_cmd = make_inbound("guid-owner-status", "mailto:owner@example.com", "/status");
        fx.router.handle_inbound(owner_cmd, 2_100).unwrap();

        let ops = fx.transport.recorded_ops();
        assert_eq!(
            ops[0],
            MockOp::SendText {
                recipient: "mailto:friend@example.com".into(),
                text: strings::CMD_STATUS_OWNER_ONLY.into(),
            }
        );
        if let MockOp::SendText { text, .. } = &ops[0] {
            assert!(!text.contains("owner@example.com"));
            assert!(!text.contains("threads="));
        }
        assert_eq!(
            ops[1],
            MockOp::SendText {
                recipient: "mailto:owner@example.com".into(),
                text: "iMessage: connected · handle=mailto:bot@example.com · owner=mailto:owner@example.com · threads=1".into(),
            }
        );
    }

    #[test]
    fn group_inbound_sends_typing_indicator_to_chat_id_not_sender() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .set_owner("mailto:owner@example.com")
            .unwrap();
        fx.host.set_input_session("sess-group-1");

        let msg = InboundMsg {
            guid: "guid-grp-1".into(),
            sender: "mailto:owner@example.com".into(),
            chat_id: "chat-group-uuid-99".into(),
            is_group: true,
            group_title: Some("Design Team".into()),
            text: "hello team".into(),
            attachments: Vec::new(),
            from_self: false,
        };
        fx.router.handle_inbound(msg, 5_000).unwrap();

        let ops = fx.transport.recorded_ops();
        assert!(ops.contains(&MockOp::SendTyping {
            recipient: "chat-group-uuid-99".into(),
            typing: true,
        }));
        assert!(!ops.contains(&MockOp::SendTyping {
            recipient: "mailto:owner@example.com".into(),
            typing: true,
        }));
    }

    #[test]
    fn channel_deliver_reports_partial_delivery_when_later_chunk_fails() {
        let fx = TestFixture::new(ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        lock(&fx.router.state)
            .set_owner("mailto:owner@example.com")
            .unwrap();

        // Build a 3-chunk message (> 2 * MAX_CHUNK_CHARS) and fail on chunk #2.
        let part = "a".repeat(MAX_CHUNK_CHARS - 10);
        let body = format!("{part}\n\n{part}\n\n{part}");
        assert_eq!(markdown_to_plain_chunks(&body, MAX_CHUNK_CHARS).len(), 3);

        *lock(&fx.transport.fail_send_after) = Some((1, "apns stream reset".into()));
        let res = fx.router.handle_channel_deliver(ChannelDeliverParams {
            channel: CHANNEL_NAME.into(),
            fallback: true,
            sessions: Vec::new(),
            origin: "Agent".into(),
            text: body,
            files: Vec::new(),
        });

        assert!(
            res.delivered,
            "partial delivery should not trigger fallback resend"
        );
        let dest = res.destination.expect("partial destination");
        assert!(
            dest.contains("delivered 1 of 3 parts"),
            "unexpected destination: {dest}"
        );
        let err = res.error.expect("partial error note");
        assert!(
            err.contains("delivered 1 of 3 parts"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn redact_event_data_masks_handles_and_guids_to_last_four() {
        let raw = json!({
            "from": "tel:+15551234567",
            "chat_id": "mailto:alice@example.com",
            "guid": "ABCDEF-9876",
            "count": 3
        });
        let redacted = redact_event_data(&raw);
        assert_eq!(redacted["from"], "***4567");
        assert_eq!(redacted["chat_id"], "***.com");
        assert_eq!(redacted["guid"], "***9876");
        assert_eq!(redacted["count"], 3);
        assert_eq!(redact_tail("ab"), "***");
    }
}
