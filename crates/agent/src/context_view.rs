//! Model's-eye context view: structured decomposition of a session's assembled
//! next (or last) LLM request, in exact request order, with per-block token
//! estimates, byte counts, cache status, entry timestamps, and pin/trim marks.

use std::collections::{BTreeMap, HashMap};

use genai::chat::{BinarySource, ChatMessage, ChatRole, ContentPart, Tool};
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use tools::ToolSource;

use crate::compact;
use crate::context_marks::{ContextMarks, MarkKind, MarkTarget};
use crate::frame::{PromptPart, Transport};

/// Category of one block in the assembled request context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContextBlockKind {
    /// One section of the assembled system prompt (`core.header`, `prompt.md`, skills, plugins, guidance, runtime, log/endless docs).
    SystemSection,
    /// Direct tool definitions grouped by MCP server, plugin, or built-in category.
    Tools,
    /// Epochs-mode `<context_summary>` head message.
    Summary,
    /// Endless-mode rendered memory view band.
    MemoryView,
    /// Log-mode `<log seq="a-b" ...>` marker for trimmed turns.
    LogMarker,
    /// Frozen `<ledger>` snapshot or ledger change note.
    Ledger,
    /// `<knowledge>` hint block injected into the conversation.
    Knowledge,
    /// User message text in the verbatim tail.
    User,
    /// Assistant message text (and reasoning, if carried) in the verbatim tail.
    Assistant,
    /// One assistant `tool_call` in the verbatim tail.
    ToolCall,
    /// One `tool_result` in the verbatim tail.
    ToolResult,
    /// Image, PDF, or binary attachment (in head, user message, or tool response).
    Attachment,
    /// Harness-injected note (`<session_context>` trailer, `<memory>`, `<nudge>`, `<advisory>`, `<recovery>`, `<context_pressure>`, etc.).
    Note,
}

/// Whether a block sits inside the warm prompt cache or will be processed fresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContextCacheState {
    /// Covered by the warm prompt cache prefix.
    Cached,
    /// Uncached (new since last call, uncached trailer, or cache currently cold).
    Fresh,
}

/// Active model-directed trim or pin mark on a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContextBlockMark {
    /// Protected from trim and compaction verbatim.
    Pin,
    /// Marked to drop into a reversible stub at the next boundary (or already stubbed).
    Trim,
}

/// One block in the assembled request context, in exact request order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ContextBlock {
    /// Stable unique id within this snapshot.
    pub id: String,
    /// Block category for color-coded chips and filtering.
    pub kind: ContextBlockKind,
    /// Human-readable card title.
    pub label: String,
    /// Optional secondary metadata line (section id, call id, seq range, MIME info).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub subtitle: Option<String>,
    /// System prompt section id when `kind == SystemSection`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub section_id: Option<String>,
    /// Tool group key when `kind == Tools` (`mcp:<server>`, `plugin:<name>`, `cat:<id>`, `local:<group>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub group: Option<String>,
    /// Persisted `messages.seq` when tied to a conversation row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub seq: Option<i64>,
    /// Estimated tokens for this block (text bytes ÷ `bytes_per_token` + `flat_tokens`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub tokens: u64,
    /// Exact text/JSON bytes contributing to `tokens`.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes: u64,
    /// Flat media tokens (images/PDFs) included in `tokens`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub flat_tokens: u64,
    /// Share of the model's context window (`tokens / window_tokens`).
    pub window_share: f64,
    /// Cached or fresh status.
    pub cache: ContextCacheState,
    /// Short explanation of cache status (e.g. `"1h breakpoint"`, `"cached prefix"`, `"cache cold"`, `"uncached trailer"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cache_note: Option<String>,
    /// RFC 3339 timestamp of when this block entered the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub entered_at: Option<String>,
    /// Active pin/trim mark on this block, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub mark: Option<ContextBlockMark>,
    /// Reason recorded on the pin/trim mark, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub mark_reason: Option<String>,
    /// True when a trim mark has already been applied (replaced with a reversible stub).
    #[serde(default)]
    pub mark_applied: bool,
    /// Formatted readable body for the card view.
    pub content: String,
    /// Exact wire text or serialized JSON for the Raw view.
    pub raw: String,
    /// True when `raw` is JSON.
    #[serde(default)]
    pub raw_is_json: bool,
}

/// Complete model's-eye context snapshot for a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ContextView {
    /// Session id.
    pub session: SessionId,
    /// Effective model id.
    pub model: String,
    /// Active memory mode (`"epochs"`, `"endless"`, or `"log"`).
    pub memory_mode: String,
    /// Transport family (`"anthropic"`, `"openai_like"`, `"openai_resp"`, or `"plain"`).
    pub transport: String,
    /// Context window limit in tokens.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub window_tokens: u64,
    /// Sum of `blocks[*].tokens`.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub estimated_tokens: u64,
    /// Sum of `blocks[*].bytes`.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub total_bytes: u64,
    /// Sum of cached blocks' tokens.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cached_tokens: u64,
    /// Sum of fresh blocks' tokens.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub fresh_tokens: u64,
    /// Effective bytes-per-token ratio used for text/JSON blocks.
    pub bytes_per_token: f64,
    /// Provider's last billed input (prompt) tokens for this session, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u32>,
    /// Provider's last billed cache-read tokens for this session, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cache_read_tokens: Option<u32>,
    /// True when the prompt cache is currently warm for this session.
    pub cache_warm: bool,
    /// True when read from a live session actor; false when reconstructed from the store.
    pub live: bool,
    /// Set when the session runs an external harness (e.g. `"claude-code"`, `"codex"`), whose context is owned externally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub external_harness: Option<String>,
    /// Exact assembled system prompt string (byte-identical to `Frame.system`).
    pub raw_system_prompt: String,
    /// Ordered context blocks in exact request order.
    pub blocks: Vec<ContextBlock>,
}

/// One memory prefix block placed before the verbatim conversation tail.
#[derive(Clone, Debug)]
pub(crate) enum PrefixBlock {
    /// Log-mode deterministic `<log seq="a-b" ...>` marker.
    LogMarker {
        from_seq: i64,
        to_seq: i64,
        turns: u32,
        level: u8,
        text: String,
        entered_at: Option<String>,
        marked: bool,
    },
    /// Frozen `<ledger>` snapshot.
    Ledger {
        text: String,
        entered_at: Option<String>,
        marked: bool,
    },
    /// Endless-mode rendered memory view band.
    MemoryView {
        index: usize,
        text: String,
        entered_at: Option<String>,
        marked: bool,
    },
}

/// Grouping key for a direct tool definition.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ToolGroupKey {
    /// Sort tier: 0 = loop-local core, 1 = built-in categories, 2 = plugins, 3 = MCP servers.
    pub tier: u8,
    /// Machine-stable group key (`local:core`, `cat:output`, `plugin:foo`, `mcp:k8s`).
    pub key: String,
    /// Human-readable group title.
    pub label: String,
}

/// Classify a direct tool by its [`ToolSource`] (when registered) or loop-local role.
pub(crate) fn classify_tool_group(name: &str, source: Option<&ToolSource>) -> ToolGroupKey {
    match source {
        Some(ToolSource::Mcp { server, .. }) => ToolGroupKey {
            tier: 3,
            key: format!("mcp:{server}"),
            label: format!("MCP · {server}"),
        },
        Some(ToolSource::Plugin { name: plugin, .. }) => ToolGroupKey {
            tier: 2,
            key: format!("plugin:{plugin}"),
            label: format!("Plugin · {plugin}"),
        },
        _ => {
            if matches!(
                name,
                "log_describe"
                    | "log_search"
                    | "log_read"
                    | "log_query"
                    | "ledger"
                    | "zoom"
                    | "recall"
                    | "date"
            ) {
                return ToolGroupKey {
                    tier: 0,
                    key: "local:memory".to_owned(),
                    label: "Memory & log tools".to_owned(),
                };
            }
            if matches!(name, "trim" | "pin") {
                return ToolGroupKey {
                    tier: 0,
                    key: "local:context".to_owned(),
                    label: "Context marks".to_owned(),
                };
            }
            if matches!(
                name,
                "python" | "todo" | "set_status" | "load_group" | "advise" | "consult"
            ) {
                return ToolGroupKey {
                    tier: 0,
                    key: "local:runtime".to_owned(),
                    label: "Core runtime".to_owned(),
                };
            }
            let cat_id = tools::builtins::category_of(name);
            let cat_label = tools::builtins::category(cat_id)
                .map(|c| c.label.to_owned())
                .unwrap_or_else(|| cat_id.to_owned());
            ToolGroupKey {
                tier: 1,
                key: format!("cat:{cat_id}"),
                label: cat_label,
            }
        }
    }
}

/// All inputs required to assemble a [`ContextView`] without side effects.
pub(crate) struct AssembleInput {
    pub session: SessionId,
    pub model: String,
    pub memory_mode: String,
    pub transport: Transport,
    pub window_tokens: u64,
    pub bytes_per_token: f64,
    pub last_input_tokens: Option<u32>,
    pub last_cache_read_tokens: Option<u32>,
    pub cache_warm: bool,
    pub live: bool,
    pub external_harness: Option<String>,
    pub session_created_at: Option<String>,
    pub epoch: u32,
    pub system_parts: Vec<PromptPart>,
    pub raw_system_prompt: String,
    pub direct_tools: Vec<(Tool, ToolGroupKey)>,
    pub head: Option<ChatMessage>,
    pub head_at: Option<String>,
    pub prefix_blocks: Vec<PrefixBlock>,
    pub history: Vec<(i64, ChatMessage, Option<String>)>,
    pub trailer: Option<String>,
    pub last_sent_seq: Option<i64>,
    pub context_marks: ContextMarks,
}

/// Canonical transport string for the wire.
pub fn transport_name(t: Transport) -> &'static str {
    match t {
        Transport::Anthropic => "anthropic",
        Transport::OpenAiLike => "openai_like",
        Transport::OpenAiResp => "openai_resp",
        Transport::Plain => "plain",
    }
}

fn estimate_tokens(bytes: u64, flat_tokens: u64, bpt: f64) -> u64 {
    let text_tokens = if bytes == 0 {
        0
    } else {
        ((bytes as f64 / bpt).round() as u64).max(1)
    };
    text_tokens.saturating_add(flat_tokens)
}

fn share(tokens: u64, window: u64) -> f64 {
    if window == 0 {
        0.0
    } else {
        tokens as f64 / window as f64
    }
}

/// Resolve an active mark for a block given its `seq`, optional `call_id`, and optional attachment name.
/// Pin always overrides trim.
fn resolve_mark(
    marks: &ContextMarks,
    seq: Option<i64>,
    call_id: Option<&str>,
    attachment: Option<&str>,
    content_is_stub: bool,
) -> (Option<ContextBlockMark>, Option<String>, bool) {
    let matches_target = |t: &MarkTarget| match t {
        MarkTarget::CallId(id) => call_id.is_some_and(|c| c == id),
        MarkTarget::SeqRange { from, to } => seq.is_some_and(|s| s >= *from && s <= *to),
        MarkTarget::Attachment(name) => attachment.is_some_and(|a| a == name),
    };

    // Pin always overrides trim.
    if let Some(pin) = marks
        .marks
        .iter()
        .find(|m| m.kind == MarkKind::Pin && matches_target(&m.target))
    {
        return (Some(ContextBlockMark::Pin), Some(pin.why.clone()), false);
    }

    if let Some(trim) = marks
        .marks
        .iter()
        .find(|m| m.kind == MarkKind::Trim && matches_target(&m.target))
    {
        return (
            Some(ContextBlockMark::Trim),
            Some(trim.why.clone()),
            trim.applied || content_is_stub,
        );
    }

    if let Some(s) = seq
        && let Some(range) = marks
            .trimmed_ranges
            .iter()
            .find(|r| s >= r.seq_from && s <= r.seq_to)
    {
        return (Some(ContextBlockMark::Trim), Some(range.why.clone()), true);
    }

    if content_is_stub {
        return (Some(ContextBlockMark::Trim), None, true);
    }

    (None, None, false)
}

/// Format a direct tool group into a scannable human-readable list for the card body.
fn format_tool_group(tools: &[Tool]) -> String {
    let mut lines = Vec::with_capacity(tools.len());
    for t in tools {
        let first_desc = t
            .description
            .as_deref()
            .unwrap_or("")
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        let params: Vec<String> = t
            .schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let sig = if params.is_empty() {
            format!("{}()", t.name)
        } else {
            format!("{}({})", t.name, params.join(", "))
        };
        if first_desc.is_empty() {
            lines.push(format!("• {sig}"));
        } else {
            lines.push(format!("• {sig} — {first_desc}"));
        }
    }
    lines.join("\n")
}

/// Split text into plain segments and embedded `<knowledge>...</knowledge>` blocks
/// so knowledge hints always appear as distinct blocks without dropping bytes.
fn split_knowledge_segments(text: &str) -> Vec<(bool, &str)> {
    const OPEN: &str = "<knowledge>";
    const CLOSE: &str = "</knowledge>";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let before = &rest[..start];
        if !before.trim().is_empty() {
            out.push((false, before));
        }
        let after_open = &rest[start..];
        if let Some(end_rel) = after_open.find(CLOSE) {
            let end = end_rel + CLOSE.len();
            out.push((true, &after_open[..end]));
            rest = &after_open[end..];
        } else {
            out.push((true, after_open));
            return out;
        }
    }
    if !rest.trim().is_empty() {
        out.push((false, rest));
    }
    if out.is_empty() && !text.is_empty() {
        out.push((false, text));
    }
    out
}

/// Detect whether a standalone user-role text segment is a harness-injected XML note.
fn classify_user_segment(text: &str) -> (ContextBlockKind, &'static str) {
    let t = text.trim_start();
    if t.starts_with("<knowledge>") || t.starts_with("<knowledge ") {
        (ContextBlockKind::Knowledge, "Knowledge hints")
    } else if t.starts_with("<ledger>") || t.starts_with("<ledger ") {
        (ContextBlockKind::Ledger, "Ledger update")
    } else if t.starts_with("<session_context>") {
        (ContextBlockKind::Note, "Session context")
    } else if t.starts_with("<memory>") || t.starts_with("<memory ") {
        (ContextBlockKind::Note, "Memory note")
    } else if t.starts_with("<nudge>") || t.starts_with("<nudge ") {
        (ContextBlockKind::Note, "Reminder nudge")
    } else if t.starts_with("<advisory>") || t.starts_with("<advisory ") {
        (ContextBlockKind::Note, "Advisory")
    } else if t.starts_with("<recovery>") || t.starts_with("<recovery ") {
        (ContextBlockKind::Note, "Recovery note")
    } else if t.starts_with("<context_pressure>") {
        (ContextBlockKind::Note, "Context pressure")
    } else if t.starts_with("<budget>") {
        (ContextBlockKind::Note, "Budget note")
    } else if t.starts_with("<task_graph>") || t.starts_with("<task_graph ") {
        (ContextBlockKind::Note, "Task graph context")
    } else if t.starts_with("<whiteboard>") || t.starts_with("<whiteboard ") {
        (ContextBlockKind::Note, "Whiteboard context")
    } else if t.starts_with("<notebook_changes>") {
        (ContextBlockKind::Note, "Notebook changes")
    } else if t.starts_with("<notebook ") || t.starts_with("<notebook>") {
        (ContextBlockKind::Note, "Notebook context")
    } else {
        (ContextBlockKind::User, "User")
    }
}

fn describe_binary(part: &ContentPart, fallback_name: &str) -> (String, String, String, String) {
    let ContentPart::Binary(b) = part else {
        return (
            fallback_name.to_owned(),
            "binary".to_owned(),
            fallback_name.to_owned(),
            "{}".to_owned(),
        );
    };
    let name = b
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_name);
    let mime = &b.content_type;
    let (source_desc, source_raw) = match &b.source {
        BinarySource::Base64(s) => {
            let approx_bytes = (s.len() * 3) / 4;
            (
                format!("inline base64 (~{} KB)", (approx_bytes / 1024).max(1)),
                serde_json::json!({
                    "kind": "base64",
                    "base64_chars": s.len(),
                    "approx_bytes": approx_bytes,
                }),
            )
        }
        BinarySource::Url(u) => (
            format!("url: {u}"),
            serde_json::json!({
                "kind": "url",
                "url": u,
            }),
        ),
    };
    let flat = compact::est_part(part);
    let label = if b.is_pdf() {
        format!("PDF · {name}")
    } else if b.is_image() {
        format!("Image · {name}")
    } else {
        format!("Attachment · {name}")
    };
    let subtitle = format!("{mime} · ~{flat} flat tok");
    let content =
        format!("{name}\nMIME: {mime}\nSource: {source_desc}\nToken charge: {flat} flat tokens");
    let raw = serde_json::to_string_pretty(&serde_json::json!({
        "type": "binary",
        "name": b.name,
        "content_type": mime,
        "source": source_raw,
        "flat_tokens": flat,
    }))
    .unwrap_or_default();
    (label, subtitle, content, raw)
}

/// Assemble a [`ContextView`] from the session's exact request components.
pub(crate) fn assemble_context_view(input: AssembleInput) -> ContextView {
    let bpt = if input.bytes_per_token.is_finite() && input.bytes_per_token > 0.0 {
        input.bytes_per_token
    } else {
        crate::tokens::DEFAULT_BPT
    };
    let window = input.window_tokens;
    let transport = input.transport;
    let cache_warm = input.cache_warm;
    let system_cache = if cache_warm {
        ContextCacheState::Cached
    } else {
        ContextCacheState::Fresh
    };
    let system_cache_note = if cache_warm {
        match transport {
            Transport::Anthropic => Some("1h system breakpoint".to_owned()),
            Transport::OpenAiLike | Transport::OpenAiResp => Some("cached prefix".to_owned()),
            Transport::Plain => Some("implicit prefix cache".to_owned()),
        }
    } else if input.last_input_tokens.is_some() {
        Some("cache cold".to_owned())
    } else {
        Some("not yet sent".to_owned())
    };

    let mut blocks: Vec<ContextBlock> = Vec::new();

    // 1. System prompt sections in exact assembly order.
    for (idx, part) in input.system_parts.iter().enumerate() {
        // Account for the 2-byte "\n\n" separator between adjacent sections so
        // the sum of system section bytes equals `raw_system_prompt.len()`.
        let sep_bytes = if idx > 0 { 2u64 } else { 0u64 };
        let bytes = part.content.len() as u64 + sep_bytes;
        let tokens = estimate_tokens(bytes, 0, bpt);
        blocks.push(ContextBlock {
            id: format!("sys:{}", part.id),
            kind: ContextBlockKind::SystemSection,
            label: part.label.clone(),
            subtitle: Some(part.id.clone()),
            section_id: Some(part.id.clone()),
            group: None,
            seq: None,
            tokens,
            bytes,
            flat_tokens: 0,
            window_share: share(tokens, window),
            cache: system_cache,
            cache_note: system_cache_note.clone(),
            entered_at: input.session_created_at.clone(),
            mark: None,
            mark_reason: None,
            mark_applied: false,
            content: part.content.clone(),
            raw: part.content.clone(),
            raw_is_json: false,
        });
    }

    // 2. Direct tool definitions grouped by MCP server / plugin / built-in category.
    let mut grouped_tools: BTreeMap<ToolGroupKey, Vec<Tool>> = BTreeMap::new();
    for (tool, group) in input.direct_tools {
        grouped_tools.entry(group).or_default().push(tool);
    }
    for (group, mut tools) in grouped_tools {
        tools.sort_by_key(|a| a.name.to_string());
        let compact_json = serde_json::to_string(&tools).unwrap_or_default();
        let pretty_json =
            serde_json::to_string_pretty(&tools).unwrap_or_else(|_| compact_json.clone());
        let bytes = compact_json.len() as u64;
        let tokens = estimate_tokens(bytes, 0, bpt);
        let count = tools.len();
        blocks.push(ContextBlock {
            id: format!("tools:{}", group.key),
            kind: ContextBlockKind::Tools,
            label: format!("Tools · {}", group.label),
            subtitle: Some(format!(
                "{count} {} · {}",
                if count == 1 { "tool" } else { "tools" },
                group.key
            )),
            section_id: None,
            group: Some(group.key),
            seq: None,
            tokens,
            bytes,
            flat_tokens: 0,
            window_share: share(tokens, window),
            cache: system_cache,
            cache_note: system_cache_note.clone(),
            entered_at: input.session_created_at.clone(),
            mark: None,
            mark_reason: None,
            mark_applied: false,
            content: format_tool_group(&tools),
            raw: pretty_json,
            raw_is_json: true,
        });
    }

    // 3. Epoch summary head (epochs mode).
    if let Some(head) = input.head {
        let head_cache = if cache_warm && input.last_input_tokens.is_some() {
            ContextCacheState::Cached
        } else {
            ContextCacheState::Fresh
        };
        let head_note = if head_cache == ContextCacheState::Cached {
            Some("cached prefix".to_owned())
        } else {
            system_cache_note.clone()
        };
        let mut text_parts = Vec::new();
        let mut bin_parts = Vec::new();
        for part in head.content.parts() {
            match part {
                ContentPart::Text(t) if !t.trim().is_empty() => text_parts.push(t.as_str()),
                ContentPart::Binary(_) => bin_parts.push(part.clone()),
                _ => {}
            }
        }
        if !text_parts.is_empty() {
            let body = text_parts.join("\n\n");
            let bytes = body.len() as u64;
            let tokens = estimate_tokens(bytes, 0, bpt);
            blocks.push(ContextBlock {
                id: format!("head:epoch-{}", input.epoch),
                kind: ContextBlockKind::Summary,
                label: format!("Epoch {} summary", input.epoch),
                subtitle: Some("compacted head".to_owned()),
                section_id: None,
                group: None,
                seq: None,
                tokens,
                bytes,
                flat_tokens: 0,
                window_share: share(tokens, window),
                cache: head_cache,
                cache_note: head_note.clone(),
                entered_at: input.head_at.clone(),
                mark: None,
                mark_reason: None,
                mark_applied: false,
                content: body.clone(),
                raw: body,
                raw_is_json: false,
            });
        }
        for (i, part) in bin_parts.iter().enumerate() {
            let flat = u64::from(compact::est_part(part));
            let (label, subtitle, content, raw) =
                describe_binary(part, &format!("head-attachment-{}", i + 1));
            blocks.push(ContextBlock {
                id: format!("head:att-{i}"),
                kind: ContextBlockKind::Attachment,
                label,
                subtitle: Some(subtitle),
                section_id: None,
                group: None,
                seq: None,
                tokens: flat,
                bytes: 0,
                flat_tokens: flat,
                window_share: share(flat, window),
                cache: head_cache,
                cache_note: head_note.clone(),
                entered_at: input.head_at.clone(),
                mark: None,
                mark_reason: None,
                mark_applied: false,
                content,
                raw,
                raw_is_json: true,
            });
        }
    }

    // 4. Memory prefix blocks (log markers, endless view bands, frozen ledger snapshot).
    for (idx, pb) in input.prefix_blocks.into_iter().enumerate() {
        match pb {
            PrefixBlock::LogMarker {
                from_seq,
                to_seq,
                turns,
                level,
                text,
                entered_at,
                marked,
            } => {
                let bytes = text.len() as u64;
                let tokens = estimate_tokens(bytes, 0, bpt);
                let cache = if cache_warm && input.last_input_tokens.is_some() {
                    ContextCacheState::Cached
                } else {
                    ContextCacheState::Fresh
                };
                let cache_note = if cache == ContextCacheState::Cached {
                    Some(if marked && transport == Transport::Anthropic {
                        "marker breakpoint".to_owned()
                    } else {
                        "cached prefix".to_owned()
                    })
                } else {
                    system_cache_note.clone()
                };
                blocks.push(ContextBlock {
                    id: format!("log:{from_seq}-{to_seq}:{idx}"),
                    kind: ContextBlockKind::LogMarker,
                    label: format!("Log range · seq {from_seq}–{to_seq}"),
                    subtitle: Some(format!(
                        "{turns} {}{}",
                        if turns == 1 { "turn" } else { "turns" },
                        if level > 0 {
                            format!(" · coarsened L{level}")
                        } else {
                            String::new()
                        }
                    )),
                    section_id: None,
                    group: None,
                    seq: Some(from_seq),
                    tokens,
                    bytes,
                    flat_tokens: 0,
                    window_share: share(tokens, window),
                    cache,
                    cache_note,
                    entered_at,
                    mark: None,
                    mark_reason: None,
                    mark_applied: false,
                    content: text.clone(),
                    raw: text,
                    raw_is_json: false,
                });
            }
            PrefixBlock::Ledger {
                text,
                entered_at,
                marked,
            } => {
                let bytes = text.len() as u64;
                let tokens = estimate_tokens(bytes, 0, bpt);
                let cache = if cache_warm && input.last_input_tokens.is_some() {
                    ContextCacheState::Cached
                } else {
                    ContextCacheState::Fresh
                };
                let cache_note = if cache == ContextCacheState::Cached {
                    Some(if marked && transport == Transport::Anthropic {
                        "view breakpoint".to_owned()
                    } else {
                        "cached prefix".to_owned()
                    })
                } else {
                    system_cache_note.clone()
                };
                blocks.push(ContextBlock {
                    id: format!("ledger:{idx}"),
                    kind: ContextBlockKind::Ledger,
                    label: "Ledger snapshot".to_owned(),
                    subtitle: Some("frozen for generation".to_owned()),
                    section_id: None,
                    group: None,
                    seq: None,
                    tokens,
                    bytes,
                    flat_tokens: 0,
                    window_share: share(tokens, window),
                    cache,
                    cache_note,
                    entered_at,
                    mark: None,
                    mark_reason: None,
                    mark_applied: false,
                    content: text.clone(),
                    raw: text,
                    raw_is_json: false,
                });
            }
            PrefixBlock::MemoryView {
                index,
                text,
                entered_at,
                marked,
            } => {
                let is_ledger = text.trim_start().starts_with("<ledger");
                let bytes = text.len() as u64;
                let tokens = estimate_tokens(bytes, 0, bpt);
                let cache = if cache_warm && input.last_input_tokens.is_some() {
                    ContextCacheState::Cached
                } else {
                    ContextCacheState::Fresh
                };
                let cache_note = if cache == ContextCacheState::Cached {
                    Some(if marked && transport == Transport::Anthropic {
                        "view breakpoint".to_owned()
                    } else {
                        "cached prefix".to_owned()
                    })
                } else {
                    system_cache_note.clone()
                };
                blocks.push(ContextBlock {
                    id: format!("view:{index}"),
                    kind: if is_ledger {
                        ContextBlockKind::Ledger
                    } else {
                        ContextBlockKind::MemoryView
                    },
                    label: if is_ledger {
                        "Ledger snapshot".to_owned()
                    } else {
                        format!("Memory view · band {}", index + 1)
                    },
                    subtitle: Some(if marked {
                        "cache-marked band".to_owned()
                    } else {
                        "endless view".to_owned()
                    }),
                    section_id: None,
                    group: None,
                    seq: None,
                    tokens,
                    bytes,
                    flat_tokens: 0,
                    window_share: share(tokens, window),
                    cache,
                    cache_note,
                    entered_at,
                    mark: None,
                    mark_reason: None,
                    mark_applied: false,
                    content: text.clone(),
                    raw: text,
                    raw_is_json: false,
                });
            }
        }
    }

    // 5. Verbatim conversation tail in exact request order.
    let mut call_names: HashMap<String, String> = HashMap::new();
    for (seq, msg, entered_at) in input.history {
        let is_cached = cache_warm && input.last_sent_seq.is_some_and(|sent| seq <= sent);
        let msg_cache = if is_cached {
            ContextCacheState::Cached
        } else {
            ContextCacheState::Fresh
        };
        let msg_cache_note = if is_cached {
            if transport == Transport::Anthropic && input.last_sent_seq == Some(seq) {
                Some("5m tail breakpoint".to_owned())
            } else {
                Some("cached prefix".to_owned())
            }
        } else if cache_warm {
            Some("new since last call".to_owned())
        } else {
            system_cache_note.clone()
        };

        match msg.role {
            ChatRole::User | ChatRole::System => {
                let mut part_idx = 0usize;
                for part in msg.content.parts() {
                    match part {
                        ContentPart::Text(t) => {
                            for (is_knowledge, seg) in split_knowledge_segments(t) {
                                let (kind, default_label) = if is_knowledge {
                                    (ContextBlockKind::Knowledge, "Knowledge hints")
                                } else if msg.role == ChatRole::System {
                                    (ContextBlockKind::Note, "System note")
                                } else {
                                    classify_user_segment(seg)
                                };
                                let bytes = seg.len() as u64;
                                let tokens = estimate_tokens(bytes, 0, bpt);
                                let is_stub = seg.trim_start().starts_with("[trimmed ");
                                let (mark, mark_reason, mark_applied) = resolve_mark(
                                    &input.context_marks,
                                    Some(seq),
                                    None,
                                    None,
                                    is_stub,
                                );
                                blocks.push(ContextBlock {
                                    id: format!("msg:{seq}:{part_idx}"),
                                    kind,
                                    label: default_label.to_owned(),
                                    subtitle: Some(format!("seq {seq}")),
                                    section_id: None,
                                    group: None,
                                    seq: Some(seq),
                                    tokens,
                                    bytes,
                                    flat_tokens: 0,
                                    window_share: share(tokens, window),
                                    cache: msg_cache,
                                    cache_note: msg_cache_note.clone(),
                                    entered_at: entered_at.clone(),
                                    mark,
                                    mark_reason,
                                    mark_applied,
                                    content: seg.trim().to_owned(),
                                    raw: seg.to_owned(),
                                    raw_is_json: false,
                                });
                                part_idx += 1;
                            }
                        }
                        ContentPart::Binary(b) => {
                            let flat = u64::from(compact::est_part(part));
                            let fallback = format!("attachment-{seq}-{part_idx}");
                            let att_key = b.name.as_deref().unwrap_or(&fallback);
                            let (label, subtitle, content, raw) = describe_binary(part, &fallback);
                            let (mark, mark_reason, mark_applied) = resolve_mark(
                                &input.context_marks,
                                Some(seq),
                                None,
                                Some(att_key),
                                false,
                            );
                            blocks.push(ContextBlock {
                                id: format!("msg:{seq}:att:{part_idx}"),
                                kind: ContextBlockKind::Attachment,
                                label,
                                subtitle: Some(format!("{subtitle} · seq {seq}")),
                                section_id: None,
                                group: None,
                                seq: Some(seq),
                                tokens: flat,
                                bytes: 0,
                                flat_tokens: flat,
                                window_share: share(flat, window),
                                cache: msg_cache,
                                cache_note: msg_cache_note.clone(),
                                entered_at: entered_at.clone(),
                                mark,
                                mark_reason,
                                mark_applied,
                                content,
                                raw,
                                raw_is_json: true,
                            });
                            part_idx += 1;
                        }
                        other => {
                            let raw = serde_json::to_string_pretty(other).unwrap_or_default();
                            let bytes = serde_json::to_string(other).map_or(0, |s| s.len() as u64);
                            let tokens = estimate_tokens(bytes, 0, bpt);
                            let (mark, mark_reason, mark_applied) =
                                resolve_mark(&input.context_marks, Some(seq), None, None, false);
                            blocks.push(ContextBlock {
                                id: format!("msg:{seq}:{part_idx}"),
                                kind: ContextBlockKind::Note,
                                label: "Message part".to_owned(),
                                subtitle: Some(format!("seq {seq}")),
                                section_id: None,
                                group: None,
                                seq: Some(seq),
                                tokens,
                                bytes,
                                flat_tokens: 0,
                                window_share: share(tokens, window),
                                cache: msg_cache,
                                cache_note: msg_cache_note.clone(),
                                entered_at: entered_at.clone(),
                                mark,
                                mark_reason,
                                mark_applied,
                                content: raw.clone(),
                                raw,
                                raw_is_json: true,
                            });
                            part_idx += 1;
                        }
                    }
                }
            }
            ChatRole::Assistant => {
                let mut text_chunks: Vec<String> = Vec::new();
                let mut reasoning_bytes: u64 = 0;
                let mut reasoning_parts: Vec<String> = Vec::new();
                let mut tool_calls = Vec::new();

                for part in msg.content.parts() {
                    match part {
                        ContentPart::Text(t) if !t.is_empty() => text_chunks.push(t.clone()),
                        ContentPart::ToolCall(tc) => {
                            call_names.insert(tc.call_id.clone(), tc.fn_name.clone());
                            tool_calls.push((part.clone(), tc.clone()));
                        }
                        ContentPart::ReasoningContent(r) => {
                            reasoning_bytes +=
                                serde_json::to_string(part).map_or(0, |s| s.len() as u64);
                            if !r.trim().is_empty() {
                                reasoning_parts.push(r.clone());
                            }
                        }
                        ContentPart::ThoughtSignature(_) | ContentPart::Custom(_) => {
                            reasoning_bytes +=
                                serde_json::to_string(part).map_or(0, |s| s.len() as u64);
                        }
                        _ => {}
                    }
                }

                if !text_chunks.is_empty() || reasoning_bytes > 0 {
                    let joined_text = text_chunks.join("\n\n");
                    let text_bytes = text_chunks.iter().map(|s| s.len() as u64).sum::<u64>();
                    let bytes = text_bytes + reasoning_bytes;
                    let tokens = estimate_tokens(bytes, 0, bpt);
                    let is_stub = joined_text.trim_start().starts_with("[trimmed ");
                    let (mark, mark_reason, mark_applied) =
                        resolve_mark(&input.context_marks, Some(seq), None, None, is_stub);
                    let content = if !joined_text.trim().is_empty() {
                        joined_text.clone()
                    } else if !reasoning_parts.is_empty() {
                        format!("[reasoning]\n{}", reasoning_parts.join("\n"))
                    } else {
                        "[reasoning signature]".to_owned()
                    };
                    let raw = if reasoning_parts.is_empty() {
                        joined_text
                    } else if joined_text.is_empty() {
                        format!("<thinking>\n{}\n</thinking>", reasoning_parts.join("\n"))
                    } else {
                        format!(
                            "<thinking>\n{}\n</thinking>\n\n{}",
                            reasoning_parts.join("\n"),
                            joined_text
                        )
                    };
                    let subtitle = if reasoning_bytes > 0 {
                        Some(format!("seq {seq} · includes reasoning"))
                    } else {
                        Some(format!("seq {seq}"))
                    };
                    blocks.push(ContextBlock {
                        id: format!("msg:{seq}:asst"),
                        kind: ContextBlockKind::Assistant,
                        label: "Assistant".to_owned(),
                        subtitle,
                        section_id: None,
                        group: None,
                        seq: Some(seq),
                        tokens,
                        bytes,
                        flat_tokens: 0,
                        window_share: share(tokens, window),
                        cache: msg_cache,
                        cache_note: msg_cache_note.clone(),
                        entered_at: entered_at.clone(),
                        mark,
                        mark_reason,
                        mark_applied,
                        content,
                        raw,
                        raw_is_json: false,
                    });
                }

                for (i, (part, tc)) in tool_calls.into_iter().enumerate() {
                    let compact_json = serde_json::to_string(&part).unwrap_or_default();
                    let bytes = compact_json.len() as u64;
                    let tokens = estimate_tokens(bytes, 0, bpt);
                    let pretty_args = serde_json::to_string_pretty(&tc.fn_arguments)
                        .unwrap_or_else(|_| tc.fn_arguments.to_string());
                    let raw = serde_json::to_string_pretty(&serde_json::json!({
                        "call_id": tc.call_id,
                        "name": tc.fn_name,
                        "arguments": tc.fn_arguments,
                    }))
                    .unwrap_or(compact_json);
                    let (mark, mark_reason, mark_applied) = resolve_mark(
                        &input.context_marks,
                        Some(seq),
                        Some(&tc.call_id),
                        None,
                        false,
                    );
                    blocks.push(ContextBlock {
                        id: format!("msg:{seq}:tc:{i}"),
                        kind: ContextBlockKind::ToolCall,
                        label: format!("Tool call · {}", tc.fn_name),
                        subtitle: Some(format!("{} · seq {seq}", tc.call_id)),
                        section_id: None,
                        group: None,
                        seq: Some(seq),
                        tokens,
                        bytes,
                        flat_tokens: 0,
                        window_share: share(tokens, window),
                        cache: msg_cache,
                        cache_note: msg_cache_note.clone(),
                        entered_at: entered_at.clone(),
                        mark,
                        mark_reason,
                        mark_applied,
                        content: pretty_args,
                        raw,
                        raw_is_json: true,
                    });
                }
            }
            ChatRole::Tool => {
                for (i, part) in msg.content.parts().iter().enumerate() {
                    let ContentPart::ToolResponse(r) = part else {
                        continue;
                    };
                    let tool_name = call_names.get(&r.call_id).map(String::as_str);
                    let bytes = r.content.len() as u64;
                    let tokens = estimate_tokens(bytes, 0, bpt);
                    let is_stub = r.content.trim_start().starts_with("[trimmed ");
                    let (mark, mark_reason, mark_applied) = resolve_mark(
                        &input.context_marks,
                        Some(seq),
                        Some(&r.call_id),
                        None,
                        is_stub,
                    );
                    let label = match tool_name {
                        Some(n) => format!("Tool result · {n}"),
                        None => "Tool result".to_owned(),
                    };
                    blocks.push(ContextBlock {
                        id: format!("msg:{seq}:tr:{i}"),
                        kind: ContextBlockKind::ToolResult,
                        label,
                        subtitle: Some(format!("{} · seq {seq}", r.call_id)),
                        section_id: None,
                        group: None,
                        seq: Some(seq),
                        tokens,
                        bytes,
                        flat_tokens: 0,
                        window_share: share(tokens, window),
                        cache: msg_cache,
                        cache_note: msg_cache_note.clone(),
                        entered_at: entered_at.clone(),
                        mark,
                        mark_reason,
                        mark_applied,
                        content: r.content.clone(),
                        raw: r.content.clone(),
                        raw_is_json: false,
                    });
                    for (img_idx, img) in r.images.iter().enumerate() {
                        let flat = u64::from(compact::IMAGE_TOKENS);
                        let img_part = ContentPart::Binary(img.clone());
                        let fallback =
                            format!("{}-image-{}", tool_name.unwrap_or(&r.call_id), img_idx + 1);
                        let att_key = img.name.as_deref().unwrap_or(&fallback);
                        let (img_label, img_sub, img_content, img_raw) =
                            describe_binary(&img_part, &fallback);
                        let (imark, ireason, iapplied) = resolve_mark(
                            &input.context_marks,
                            Some(seq),
                            Some(&r.call_id),
                            Some(att_key),
                            false,
                        );
                        blocks.push(ContextBlock {
                            id: format!("msg:{seq}:tr:{i}:img:{img_idx}"),
                            kind: ContextBlockKind::Attachment,
                            label: img_label,
                            subtitle: Some(format!("{img_sub} · seq {seq}")),
                            section_id: None,
                            group: None,
                            seq: Some(seq),
                            tokens: flat,
                            bytes: 0,
                            flat_tokens: flat,
                            window_share: share(flat, window),
                            cache: msg_cache,
                            cache_note: msg_cache_note.clone(),
                            entered_at: entered_at.clone(),
                            mark: imark,
                            mark_reason: ireason,
                            mark_applied: iapplied,
                            content: img_content,
                            raw: img_raw,
                            raw_is_json: true,
                        });
                    }
                }
            }
        }
    }

    // 6. Uncached per-turn `<session_context>` trailer (232 §21.4).
    if let Some(ctx_line) = input.trailer {
        let wrapped = format!("<session_context>\n{ctx_line}\n</session_context>");
        let bytes = wrapped.len() as u64;
        let tokens = estimate_tokens(bytes, 0, bpt);
        blocks.push(ContextBlock {
            id: "trailer:session_context".to_owned(),
            kind: ContextBlockKind::Note,
            label: "Session context".to_owned(),
            subtitle: Some("per-turn trailer".to_owned()),
            section_id: None,
            group: None,
            seq: None,
            tokens,
            bytes,
            flat_tokens: 0,
            window_share: share(tokens, window),
            cache: ContextCacheState::Fresh,
            cache_note: Some("uncached trailer".to_owned()),
            entered_at: None,
            mark: None,
            mark_reason: None,
            mark_applied: false,
            content: ctx_line,
            raw: wrapped,
            raw_is_json: false,
        });
    }

    let mut estimated_tokens = 0u64;
    let mut total_bytes = 0u64;
    let mut cached_tokens = 0u64;
    let mut fresh_tokens = 0u64;
    for b in &blocks {
        estimated_tokens = estimated_tokens.saturating_add(b.tokens);
        total_bytes = total_bytes.saturating_add(b.bytes);
        match b.cache {
            ContextCacheState::Cached => cached_tokens = cached_tokens.saturating_add(b.tokens),
            ContextCacheState::Fresh => fresh_tokens = fresh_tokens.saturating_add(b.tokens),
        }
    }

    ContextView {
        session: input.session,
        model: input.model,
        memory_mode: input.memory_mode,
        transport: transport_name(transport).to_owned(),
        window_tokens: window,
        estimated_tokens,
        total_bytes,
        cached_tokens,
        fresh_tokens,
        bytes_per_token: bpt,
        last_input_tokens: input.last_input_tokens,
        last_cache_read_tokens: input.last_cache_read_tokens,
        cache_warm,
        live: input.live,
        external_harness: input.external_harness,
        raw_system_prompt: input.raw_system_prompt,
        blocks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_marks::{ContextMark, TrimMode, TrimmedRange};
    use crate::frame::Frame;
    use genai::chat::{Binary, MessageContent, ToolCall, ToolResponse};
    use serde_json::json;

    fn sample_tool(name: &str, desc: &str) -> Tool {
        Tool::new(name).with_description(desc).with_schema(json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }))
    }

    #[test]
    fn assembles_all_block_kinds_in_request_order_with_marks_and_cache_split() {
        let session = SessionId::new();
        let sys_parts = vec![
            PromptPart {
                id: "core.header".into(),
                label: "Persona & environment".into(),
                content: "You are theuth.\nMachine: test".into(),
            },
            PromptPart {
                id: "core.standing".into(),
                label: "Standing instructions (prompt.md)".into(),
                content: "Be concise and accurate.".into(),
            },
            PromptPart {
                id: "plugin.surface".into(),
                label: "Visual output".into(),
                content: "Show first, then tell.".into(),
            },
        ];
        let raw_system = sys_parts
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");

        let tool_read = sample_tool("read_file", "Read a file from disk");
        let tool_k8s = sample_tool("k8s_pods", "List Kubernetes pods");
        let direct_tools = vec![
            (tool_read.clone(), classify_tool_group("read_file", None)),
            (
                tool_k8s.clone(),
                classify_tool_group(
                    "k8s_pods",
                    Some(&ToolSource::Mcp {
                        server: "kubernetes".into(),
                        entry: tools::McpEntry::Http {
                            url: "https://k8s.example/mcp".into(),
                        },
                    }),
                ),
            ),
        ];

        let mut marks = ContextMarks::default();
        marks.marks.push(ContextMark {
            id: 1,
            kind: MarkKind::Trim,
            target: MarkTarget::CallId("call_1".into()),
            why: "already read".into(),
            applied: false,
        });
        marks.marks.push(ContextMark {
            id: 2,
            kind: MarkKind::Pin,
            target: MarkTarget::SeqRange { from: 10, to: 10 },
            why: "user requirement".into(),
            applied: false,
        });
        // Pin overrides trim on same seq.
        marks.marks.push(ContextMark {
            id: 3,
            kind: MarkKind::Trim,
            target: MarkTarget::SeqRange { from: 10, to: 10 },
            why: "should lose to pin".into(),
            applied: false,
        });
        marks.trimmed_ranges.push(TrimmedRange {
            seq_from: 5,
            seq_to: 8,
            why: "old scratch".into(),
            mode: TrimMode::Boundary,
        });

        let user_with_knowledge = ChatMessage::user(
            "Check the deploy logs.\n\n<knowledge>\nConcepts that may be relevant:\n- ops/k8s: cluster layout\n</knowledge>",
        );
        let asst_call = ChatMessage::assistant(MessageContent::from_parts(vec![
            ContentPart::Text("Let me inspect the pods.".into()),
            ContentPart::ToolCall(ToolCall {
                call_id: "call_1".into(),
                fn_name: "k8s_pods".into(),
                fn_arguments: json!({ "path": "/pods" }),
                thought_signatures: None,
            }),
        ]));
        let mut tr = ToolResponse::new("call_1", "pod/api-1 Running");
        tr.images = vec![Binary::from_base64(
            "image/png",
            "iVBORw0KGgo=",
            Some("cluster.png".into()),
        )];
        let tool_res = ChatMessage::from(vec![tr]);
        let fresh_reply = ChatMessage::assistant("All pods are healthy.");

        let view = assemble_context_view(AssembleInput {
            session,
            model: "anthropic/claude-opus-5-5".into(),
            memory_mode: "log".into(),
            transport: Transport::Anthropic,
            window_tokens: 200_000,
            bytes_per_token: 2.7,
            last_input_tokens: Some(1200),
            last_cache_read_tokens: Some(900),
            cache_warm: true,
            live: true,
            external_harness: None,
            session_created_at: Some("2026-12-16T01:00:00Z".into()),
            epoch: 0,
            system_parts: sys_parts,
            raw_system_prompt: raw_system.clone(),
            direct_tools,
            head: None,
            head_at: None,
            prefix_blocks: vec![
                PrefixBlock::LogMarker {
                    from_seq: 1,
                    to_seq: 9,
                    turns: 3,
                    level: 0,
                    text: "<log seq=\"1-9\" turns=\"3\">checked config</log>".into(),
                    entered_at: Some("2026-12-16T01:05:00Z".into()),
                    marked: true,
                },
                PrefixBlock::Ledger {
                    text: "<ledger>\nDecisions:\n- Keep theme tokens only\n</ledger>".into(),
                    entered_at: Some("2026-12-16T01:06:00Z".into()),
                    marked: false,
                },
            ],
            history: vec![
                (10, user_with_knowledge, Some("2026-12-16T01:10:00Z".into())),
                (11, asst_call, Some("2026-12-16T01:10:05Z".into())),
                (12, tool_res, Some("2026-12-16T01:10:06Z".into())),
                (13, fresh_reply, Some("2026-12-16T01:10:12Z".into())),
            ],
            trailer: Some("project: theuth".into()),
            last_sent_seq: Some(12),
            context_marks: marks,
        });

        // Verify exact request order of block kinds.
        let kinds: Vec<ContextBlockKind> = view.blocks.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ContextBlockKind::SystemSection,
                ContextBlockKind::SystemSection,
                ContextBlockKind::SystemSection,
                ContextBlockKind::Tools, // cat:files
                ContextBlockKind::Tools, // mcp:kubernetes
                ContextBlockKind::LogMarker,
                ContextBlockKind::Ledger,
                ContextBlockKind::User,
                ContextBlockKind::Knowledge,
                ContextBlockKind::Assistant,
                ContextBlockKind::ToolCall,
                ContextBlockKind::ToolResult,
                ContextBlockKind::Attachment,
                ContextBlockKind::Assistant, // seq 13 (fresh)
                ContextBlockKind::Note,      // <session_context> trailer (fresh)
            ]
        );

        // Totals match exact sums.
        assert_eq!(
            view.blocks.iter().map(|b| b.tokens).sum::<u64>(),
            view.estimated_tokens
        );
        assert_eq!(
            view.blocks.iter().map(|b| b.bytes).sum::<u64>(),
            view.total_bytes
        );
        assert_eq!(
            view.cached_tokens + view.fresh_tokens,
            view.estimated_tokens
        );

        // Pin overrides trim on seq 10.
        let user_block = view
            .blocks
            .iter()
            .find(|b| b.kind == ContextBlockKind::User)
            .unwrap();
        assert_eq!(user_block.mark, Some(ContextBlockMark::Pin));
        assert_eq!(user_block.mark_reason.as_deref(), Some("user requirement"));
        assert_eq!(user_block.cache, ContextCacheState::Cached);

        // Trim mark attached to tool call & tool result for call_1.
        let tr = view
            .blocks
            .iter()
            .find(|b| b.kind == ContextBlockKind::ToolResult)
            .unwrap();
        assert_eq!(tr.label, "Tool result · k8s_pods");
        assert_eq!(tr.mark, Some(ContextBlockMark::Trim));
        assert_eq!(tr.cache, ContextCacheState::Cached);

        // Fresh reply (seq 13 > last_sent_seq 12) and trailer are Fresh.
        let last_asst = view
            .blocks
            .iter()
            .rev()
            .find(|b| b.kind == ContextBlockKind::Assistant)
            .unwrap();
        assert_eq!(last_asst.cache, ContextCacheState::Fresh);
        let trailer = view.blocks.last().unwrap();
        assert_eq!(trailer.kind, ContextBlockKind::Note);
        assert_eq!(trailer.cache, ContextCacheState::Fresh);
        assert_eq!(trailer.cache_note.as_deref(), Some("uncached trailer"));

        // System sections sum to exact raw_system_prompt bytes.
        let sys_bytes: u64 = view
            .blocks
            .iter()
            .filter(|b| b.kind == ContextBlockKind::SystemSection)
            .map(|b| b.bytes)
            .sum();
        assert_eq!(sys_bytes, raw_system.len() as u64);
    }

    #[test]
    fn block_token_sum_matches_assembled_request_within_five_percent() {
        let session = SessionId::new();
        let sys_parts = vec![
            PromptPart {
                id: "core.header".into(),
                label: "Persona & environment".into(),
                content: "A".repeat(4_000),
            },
            PromptPart {
                id: "skills.index".into(),
                label: "Skills index".into(),
                content: "B".repeat(16_000),
            },
            PromptPart {
                id: "core.runtime".into(),
                label: "Runtime tools index".into(),
                content: "C".repeat(60_000),
            },
        ];
        let raw_system = sys_parts
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");

        let tools: Vec<Tool> = (0..12)
            .map(|i| sample_tool(&format!("tool_{i}"), &"Describe tool behavior. ".repeat(15)))
            .collect();
        let direct_tools: Vec<(Tool, ToolGroupKey)> = tools
            .iter()
            .cloned()
            .map(|t| {
                let g = classify_tool_group(t.name.as_ref(), None);
                (t, g)
            })
            .collect();

        let history_msgs = vec![
            (
                1,
                ChatMessage::user("Explain the architecture in detail. ".repeat(40)),
                None,
            ),
            (
                2,
                ChatMessage::assistant("Here is how the layers fit together. ".repeat(80)),
                None,
            ),
            (
                3,
                ChatMessage::from(vec![ToolResponse::new("c1", "output line\n".repeat(200))]),
                None,
            ),
        ];
        let frame_msgs: Vec<ChatMessage> = history_msgs.iter().map(|(_, m, _)| m.clone()).collect();
        let (req, _) = Frame {
            tools: &tools,
            system: &raw_system,
            head: None,
            history: &frame_msgs,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        }
        .request(Transport::Anthropic, session, None);

        // Simulate realistic provider input_tokens at 2.72 B/tok.
        let (req_bytes, req_flat) = crate::tokens::request_size(&req);
        let simulated_bpt = 2.72_f64;
        let provider_input_tokens = ((req_bytes as f64 / simulated_bpt).round() as u64) + req_flat;

        let view = assemble_context_view(AssembleInput {
            session,
            model: "anthropic/claude-opus-5-5".into(),
            memory_mode: "log".into(),
            transport: Transport::Anthropic,
            window_tokens: 200_000,
            bytes_per_token: simulated_bpt,
            last_input_tokens: Some(provider_input_tokens as u32),
            last_cache_read_tokens: Some(provider_input_tokens as u32),
            cache_warm: true,
            live: true,
            external_harness: None,
            session_created_at: None,
            epoch: 0,
            system_parts: sys_parts,
            raw_system_prompt: raw_system,
            direct_tools,
            head: None,
            head_at: None,
            prefix_blocks: vec![],
            history: history_msgs,
            trailer: None,
            last_sent_seq: Some(3),
            context_marks: ContextMarks::default(),
        });

        let diff = view.estimated_tokens.abs_diff(provider_input_tokens);
        let rel_err = diff as f64 / provider_input_tokens as f64;
        assert!(
            rel_err < 0.05,
            "block sum {} vs provider input {} (rel_err = {:.4})",
            view.estimated_tokens,
            provider_input_tokens,
            rel_err
        );
    }

    #[test]
    fn baseline_parts_joins_byte_identically_to_baseline_dated_with_skills() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("prompt.md"), "Keep edits minimal.\n").unwrap();
        let plugin_parts = vec![
            PromptPart {
                id: "plugin.alpha".into(),
                label: "Alpha".into(),
                content: "Alpha block body.".into(),
            },
            PromptPart {
                id: "plugin.beta".into(),
                label: "Beta".into(),
                content: "Beta block body.".into(),
            },
        ];
        let joined_plugins = plugin_parts
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");

        let child_defaults = crate::frame::ChildDefaults::from_subagent_pair(
            Some("anthropic/claude-sonnet-5-5"),
            Some("medium"),
        );
        let plain = crate::frame::baseline_dated_with_skills(
            dir.path(),
            None,
            "Peers: none",
            &joined_plugins,
            child_defaults.as_ref(),
            true,
            true,
            true,
            false,
            dir.path(),
            None,
        );
        let parts = crate::frame::baseline_parts(
            dir.path(),
            None,
            "Peers: none",
            &plugin_parts,
            child_defaults.as_ref(),
            true,
            true,
            true,
            false,
            dir.path(),
            None,
        );
        let from_parts = parts
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        assert_eq!(from_parts, plain);
    }
}
