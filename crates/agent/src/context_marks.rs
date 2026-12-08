//! Model-directed context trimming and pinning (`trim` / `pin` loop-local tools).
//!
//! Marks record the model's intent in session state without mutating the next
//! request, so the provider's prompt cache stays intact. Marks apply only at the
//! next planned compaction/trim boundary (classic compaction, endless generation
//! trim/fold, or log trim), or earlier ONLY when [`trim_pays_back`] computes
//! that the per-call cache-read savings exceed the one-time cache-write penalty.
//!
//! Every cut is reversible: it leaves a one-line stub pointing to `log_read`
//! while leaving the raw `messages` table completely untouched.

use std::collections::{BTreeMap, HashSet};

use genai::chat::{Binary, ChatMessage, ContentPart, MessageContent};
use serde::{Deserialize, Serialize};
use tools::{Risk, ToolSpec};

use crate::compact;

/// Tool name for marking items to drop at the next boundary.
pub const TRIM: &str = "trim";
/// Tool name for pinning items so they survive trim and compaction verbatim.
pub const PIN: &str = "pin";

/// Maximum Unicode scalar values (chars) in a stub's `<what it was>` preview.
pub const STUB_PREVIEW_MAX_CHARS: usize = 80;

/// Maximum expected remaining model calls assumed by [`estimate_remaining_calls`].
pub const EXPECTED_REMAINING_CALLS_CAP: u32 = 128;

/// Minimum expected remaining model calls assumed by [`estimate_remaining_calls`].
pub const EXPECTED_REMAINING_CALLS_FLOOR: u32 = 4;

/// Short prompt section placed under the context-mode section of the system prompt.
pub const PROMPT: &str = "Context trimming (`trim` / `pin`):\n\
- Use `trim(items, why)` to mark bulky items you have already extracted what you need from: huge tool outputs already used, dead ends, and superseded file reads. Items may be tool call ids, turn/message seq ranges (`seq:120-140`), or attachment ids.\n\
- Use `pin(items, why)` to protect critical items that must survive any trim or compaction verbatim (pin always overrides trim).\n\
- Never mark the user's words or open decisions for trimming.\n\
- Marks change nothing in the next request (preserving the prompt cache); they apply at the next planned compaction boundary (or earlier only when the engine computes that re-reading pays back), leaving a one-line stub pointing to `log_read` for the full text.";

/// Whether `name` is one of the context-mark loop-local tools.
pub fn is_local(name: &str) -> bool {
    matches!(name, TRIM | PIN)
}

/// Arguments of `trim` and `pin`.
#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct MarkArgs {
    /// Items to mark: tool results by call id (e.g. `"call_123"`), turn/message ranges by
    /// seq (e.g. `"seq:120-140"` or `"seq:120"`), or attachments by id (e.g. `"att:report.png"`
    /// or attachment name/id).
    pub items: Vec<String>,
    /// Short reason for trimming or pinning these items.
    pub why: String,
}

/// Specs for `trim` and `pin` (`Risk::ReadOnly`, `direct: true`).
pub fn specs() -> Vec<ToolSpec> {
    let schema = serde_json::to_value(schemars::schema_for!(MarkArgs)).unwrap_or_default();
    vec![
        ToolSpec {
            name: TRIM.into(),
            description: "Mark context items (tool call ids, `seq:from-to` ranges, or attachment ids) to be dropped into reversible one-line stubs at the next planned compaction/trim boundary. Does not alter the next request (preserves prompt cache).".into(),
            schema: schema.clone(),
            risk: Risk::ReadOnly,
            direct: true,
            returns: "str".to_owned(),
        },
        ToolSpec {
            name: PIN.into(),
            description: "Pin context items (tool call ids, `seq:from-to` ranges, or attachment ids) so they survive any trim or compaction verbatim. Pin always overrides trim.".into(),
            schema,
            risk: Risk::ReadOnly,
            direct: true,
            returns: "str".to_owned(),
        },
    ]
}

/// Whether a mark requests trimming or pinning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// Drop the targeted item into a reversible stub at the next boundary (or early payback).
    Trim,
    /// Protect the targeted item so it survives any trim or compaction verbatim.
    Pin,
}

impl MarkKind {
    /// Canonical lowercase storage name (`"trim"` or `"pin"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trim => "trim",
            Self::Pin => "pin",
        }
    }

    /// Parse a stored kind string.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "trim" => Some(Self::Trim),
            "pin" => Some(Self::Pin),
            _ => None,
        }
    }
}

/// What a mark targets in session history.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarkTarget {
    /// A tool call / tool response by `call_id`.
    CallId(String),
    /// An inclusive range of `messages.seq` values.
    SeqRange {
        /// First `messages.seq` in the range (inclusive).
        from: i64,
        /// Last `messages.seq` in the range (inclusive).
        to: i64,
    },
    /// A binary/attachment by id or filename (or `<seq>:<part>`).
    Attachment(String),
}

impl MarkTarget {
    /// Storage discriminator (`"call"`, `"seq_range"`, or `"attachment"`).
    pub fn target_kind(&self) -> &'static str {
        match self {
            Self::CallId(_) => "call",
            Self::SeqRange { .. } => "seq_range",
            Self::Attachment(_) => "attachment",
        }
    }

    /// Storage key identifying the target within its kind.
    pub fn target_key(&self) -> String {
        match self {
            Self::CallId(id) => id.clone(),
            Self::SeqRange { from, to } => format!("{from}-{to}"),
            Self::Attachment(id) => id.clone(),
        }
    }

    /// Inclusive `(seq_from, seq_to)` bounds for a `SeqRange` target, else `(None, None)`.
    pub fn seq_bounds(&self) -> (Option<i64>, Option<i64>) {
        match self {
            Self::SeqRange { from, to } => (Some(*from), Some(*to)),
            _ => (None, None),
        }
    }

    /// Reconstruct a [`MarkTarget`] from persisted SQLite columns.
    pub fn from_db(
        target_kind: &str,
        target_key: &str,
        seq_from: Option<i64>,
        seq_to: Option<i64>,
    ) -> Option<Self> {
        match target_kind {
            "call" => Some(Self::CallId(target_key.to_owned())),
            "seq_range" => {
                if let (Some(from), Some(to)) = (seq_from, seq_to) {
                    Some(Self::SeqRange { from, to })
                } else {
                    let (a, b) = target_key.split_once('-')?;
                    Some(Self::SeqRange {
                        from: a.parse().ok()?,
                        to: b.parse().ok()?,
                    })
                }
            }
            "attachment" => Some(Self::Attachment(target_key.to_owned())),
            _ => None,
        }
    }

    /// Human-readable canonical item address (e.g. `seq:120-140`, `call:c1`, `att:img.png`).
    pub fn display(&self) -> String {
        match self {
            Self::CallId(id) => format!("call:{id}"),
            Self::SeqRange { from, to } => format!("seq:{from}-{to}"),
            Self::Attachment(id) => format!("att:{id}"),
        }
    }
}

/// One persisted trim or pin mark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMark {
    /// Row id in `session_context_marks`.
    pub id: i64,
    /// Whether this is a `Trim` or `Pin` mark.
    pub kind: MarkKind,
    /// Targeted call id, seq range, or attachment.
    pub target: MarkTarget,
    /// Model-supplied reason for the mark.
    pub why: String,
    /// `true` once a `Trim` mark has been applied at a boundary or early trim.
    /// `Pin` marks remain active (`applied == false`) across compactions.
    pub applied: bool,
}

/// How trim marks were applied (for per-call instrumentation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrimMode {
    /// No trim ran before this call.
    #[default]
    None,
    /// Trim ran early because [`trim_pays_back`] evaluated true.
    EarlyPayback,
    /// Trim ran at a planned compaction/generation/log boundary.
    Boundary,
}

impl TrimMode {
    /// Canonical lowercase storage name (`"none"`, `"early_payback"`, or `"boundary"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EarlyPayback => "early_payback",
            Self::Boundary => "boundary",
        }
    }

    /// Parse a stored trim mode string (defaulting to [`TrimMode::None`]).
    pub fn parse(s: &str) -> Self {
        match s {
            "early_payback" => Self::EarlyPayback,
            "boundary" => Self::Boundary,
            _ => Self::None,
        }
    }
}

/// A seq range that was trimmed into a stub (used to detect regret `log_read` calls).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimmedRange {
    /// First trimmed `messages.seq` (inclusive).
    pub seq_from: i64,
    /// Last trimmed `messages.seq` (inclusive).
    pub seq_to: i64,
    /// Reason recorded when this range was trimmed.
    pub why: String,
    /// Whether this range was trimmed early (payback) or at a boundary.
    pub mode: TrimMode,
}

impl TrimmedRange {
    /// True when a `log_read` covering `[from, to]` overlaps this trimmed range.
    pub fn overlaps(&self, from: i64, to: i64) -> bool {
        self.seq_from <= to && from <= self.seq_to
    }
}

/// Per-call instrumentation row persisted next to `model_calls`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTrimMetric {
    /// `model_calls.call_id` this instrumentation row belongs to.
    pub call_id: String,
    /// Owning session id string.
    pub session_id: String,
    /// Actual prompt tokens sent with active trim marks applied.
    pub tokens_with_marks: u32,
    /// Estimated prompt tokens that would have been sent without active trim marks.
    pub tokens_without_marks: u32,
    /// Estimated USD nanos for the prompt with marks (`None` when model rates are unknown).
    pub cost_with_marks_nanos: Option<u64>,
    /// Estimated USD nanos for the prompt without marks (`None` when model rates are unknown).
    pub cost_without_marks_nanos: Option<u64>,
    /// Whether a trim ran early (payback), at a boundary, or not before this call.
    pub trim_mode: TrimMode,
    /// Number of regret `log_read` calls targeting an already-trimmed range.
    pub regret_reads: u32,
}

/// Per-session live state for context marks, loaded on resume and persisted on change.
#[derive(Clone, Debug, Default)]
pub struct ContextMarks {
    /// All persisted trim and pin marks for this session.
    pub marks: Vec<ContextMark>,
    /// Historical seq ranges trimmed into stubs (for regret detection).
    pub trimmed_ranges: Vec<TrimmedRange>,
    /// Number of main model calls completed so far in this session (for remaining-calls estimate).
    pub calls_so_far: u32,
    /// Pending trim mode from a trim that just ran before the upcoming call.
    pub pending_trim_mode: TrimMode,
    /// Regret `log_read` hits since the last call metric row was written.
    pub pending_regret_reads: u32,
    /// Cumulative tokens currently saved by applied trim marks in the active frame.
    pub active_saved_tokens: u32,
    /// Last settled call id, so a regret `log_read` in the tool batch can also attribute back.
    pub last_call_id: Option<String>,
    /// Whether state has been hydrated from sqlite for this session actor.
    pub loaded: bool,
}

impl ContextMarks {
    /// Record newly persisted `trim` / `pin` marks into session state without
    /// modifying `history` (preserving the prompt cache for the next request).
    pub fn record_pending_marks(
        &mut self,
        inserted: Vec<ContextMark>,
        _history: &mut Vec<(i64, ChatMessage)>,
    ) {
        self.marks.extend(inserted);
    }

    /// True if there is at least one unapplied `Trim` mark.
    pub fn has_pending_trims(&self) -> bool {
        self.marks
            .iter()
            .any(|m| m.kind == MarkKind::Trim && !m.applied)
    }

    /// Record a `log_read(seq_from, seq_to)` and return true if it overlapped any trimmed range (regret).
    pub fn record_log_read(&mut self, seq_from: i64, seq_to: Option<i64>) -> bool {
        let to = seq_to.unwrap_or(i64::MAX);
        if self.trimmed_ranges.iter().any(|r| r.overlaps(seq_from, to)) {
            self.pending_regret_reads = self.pending_regret_reads.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Collect all seqs in `history` that are protected by an active `Pin` mark.
    pub fn pinned_seqs(&self, history: &[(i64, ChatMessage)]) -> HashSet<i64> {
        let mut pinned = HashSet::new();
        for (seq, msg) in history {
            if is_message_pinned(*seq, msg, &self.marks) {
                pinned.insert(*seq);
            }
        }
        // Close over tool-call / tool-result pairs so API protocol alternation never breaks.
        close_tool_pairs(history, &mut pinned);
        pinned
    }

    /// Collect all seqs in `history` that are marked for trim (and NOT pinned).
    pub fn pending_trimmed_seqs(&self, history: &[(i64, ChatMessage)]) -> HashSet<i64> {
        let pinned = self.pinned_seqs(history);
        let mut trimmed = HashSet::new();
        for (seq, msg) in history {
            if pinned.contains(seq) {
                continue;
            }
            if pending_trim_reason_for_message(*seq, msg, &self.marks).is_some()
                || msg_has_pending_part_trim(*seq, msg, &self.marks)
            {
                trimmed.insert(*seq);
            }
        }
        trimmed
    }
}

/// Estimated impact of applying pending trim marks right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkImpact {
    /// Tokens that would be saved per subsequent call (original minus stub).
    pub saved_tokens: u64,
    /// Tokens from the earliest cut onward that must be re-written to prompt cache.
    pub reread_tokens: u64,
    /// Total tokens currently occupied by pending marked items (before stubbing).
    pub marked_tokens: u64,
    /// Index of the earliest modified message in `history`, if any.
    pub first_cut_index: Option<usize>,
}

/// Estimate remaining model calls in the session from calls made so far.
///
/// Heuristic: linear continuation (`calls_so_far`), clamped to
/// `[EXPECTED_REMAINING_CALLS_FLOOR, EXPECTED_REMAINING_CALLS_CAP]` (`4..=128`).
/// A session that has already made `N` calls is expected to make roughly `N`
/// more calls (capped at 128 to avoid over-triggering early cache invalidations
/// in runaway sessions, floored at 4 so early sessions have a sane nonzero baseline).
pub fn estimate_remaining_calls(calls_so_far: u32) -> u32 {
    calls_so_far.clamp(EXPECTED_REMAINING_CALLS_FLOOR, EXPECTED_REMAINING_CALLS_CAP)
}

/// Pure engine payback rule for applying trim marks EARLY (before a planned
/// compaction/trim boundary).
///
/// - Early trim one-time cost:
///   `cost = reread_tokens * (eff_cache_write_price - eff_cache_read_price).max(0.0)`
/// - Saving per subsequent call:
///   `saving_per_call = saved_tokens * eff_cache_read_price`
/// - Returns `true` iff `saving_per_call * expected_remaining_calls > cost`.
///
/// Prices are in USD per million tokens (from `models::Cost`). The 1e6 scale
/// cancels on both sides of the inequality.
/// Reference: on Anthropic Opus (`input=15`, `cache_read=1.5`, `cache_write=18.75`),
/// `(18.75 - 1.5) / 1.5 = 11.5`, so with `reread / saved` in `3..5`, payback is
/// `35..58` calls (matching the 36–60 call empirical benchmark).
pub fn trim_pays_back(
    saved_tokens: u64,
    reread_tokens: u64,
    cache_read_price: f64,
    cache_write_price: f64,
    input_price: f64,
    expected_remaining_calls: u32,
) -> bool {
    if saved_tokens == 0 || expected_remaining_calls == 0 {
        return false;
    }
    if !cache_read_price.is_finite() || !cache_write_price.is_finite() || !input_price.is_finite() {
        return false;
    }
    let eff_read = if cache_read_price > 0.0 {
        cache_read_price
    } else if input_price > 0.0 {
        input_price
    } else {
        return false;
    };
    let eff_write = if cache_write_price > 0.0 {
        cache_write_price
    } else if input_price > 0.0 {
        input_price
    } else {
        eff_read
    };
    let unit_penalty = (eff_write - eff_read).max(0.0);
    let cost = (reread_tokens as f64) * unit_penalty;
    let total_saving = (saved_tokens as f64) * eff_read * f64::from(expected_remaining_calls);
    total_saving > cost
}

/// Resolve `(cache_read, cache_write, input)` prices (USD / 1M tokens) from catalog cost.
pub fn prices_from_cost(cost: Option<models::Cost>) -> Option<(f64, f64, f64)> {
    let c = cost?;
    if !c.input.is_finite() || c.input <= 0.0 {
        return None;
    }
    let read = c.cache_read.unwrap_or(c.input);
    let write = c.cache_write.unwrap_or(c.input);
    Some((read, write, c.input))
}

/// Estimate USD nanos for `tokens` billed at `price_per_million` USD / 1M tokens.
pub fn estimate_cost_nanos(tokens: u64, price_per_million: f64) -> Option<u64> {
    if !price_per_million.is_finite() || price_per_million < 0.0 {
        return None;
    }
    // 1 USD = 1e9 nanos; price is per 1e6 tokens -> nanos per token = price * 1_000.0
    let nanos = (tokens as f64 * price_per_million * 1_000.0).round();
    if !nanos.is_finite() || nanos < 0.0 || nanos >= i64::MAX as f64 {
        return None;
    }
    Some(nanos as u64)
}

/// UTF-8-safe single-line preview of `text`, truncated to at most `max_chars`
/// Unicode scalar values (never slicing mid-UTF-8 codepoint).
pub fn truncate_utf8_preview(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    // Collapse whitespace/newlines into single spaces so the stub stays one line.
    let mut normalized = String::new();
    let mut prev_ws = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                normalized.push(' ');
                prev_ws = true;
            }
        } else {
            normalized.push(ch);
            prev_ws = false;
        }
    }
    let char_count = normalized.chars().count();
    if char_count <= max_chars {
        return normalized;
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out: String = normalized.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Format a reversible one-line stub for a trimmed seq range.
pub fn format_seq_stub(seq_from: i64, seq_to: i64, what: &str, why: &str) -> String {
    let preview = truncate_utf8_preview(what, STUB_PREVIEW_MAX_CHARS);
    let preview = if preview.is_empty() {
        "trimmed context".to_owned()
    } else {
        preview
    };
    let why_clean = truncate_utf8_preview(why, 120);
    format!(
        "[trimmed seq {seq_from}-{seq_to}: {preview} — why: {why_clean}; log_read seq_from={seq_from} seq_to={seq_to} for full text]"
    )
}

/// Format a reversible one-line stub for a trimmed tool result.
pub fn format_call_stub(call_id: &str, seq: i64, what: &str, why: &str) -> String {
    let preview = truncate_utf8_preview(what, STUB_PREVIEW_MAX_CHARS);
    let preview = if preview.is_empty() {
        "tool output".to_owned()
    } else {
        preview
    };
    let why_clean = truncate_utf8_preview(why, 120);
    format!(
        "[trimmed call {call_id} seq {seq}-{seq}: {preview} — why: {why_clean}; log_read seq_from={seq} seq_to={seq} for full text]"
    )
}

/// Format a reversible one-line stub for a trimmed attachment.
pub fn format_attachment_stub(att_id: &str, seq: i64, what: &str, why: &str) -> String {
    let preview = truncate_utf8_preview(what, STUB_PREVIEW_MAX_CHARS);
    let preview = if preview.is_empty() {
        "attachment".to_owned()
    } else {
        preview
    };
    let why_clean = truncate_utf8_preview(why, 120);
    format!(
        "[trimmed attachment {att_id} seq {seq}-{seq}: {preview} — why: {why_clean}; log_read seq_from={seq} seq_to={seq} for full text]"
    )
}

/// Format token count compactly for the meter (e.g. `84k`, `1.2k`, `450`).
fn format_tokens_short(tokens: u64) -> String {
    if tokens >= 10_000 {
        format!("{}k", (tokens + 500) / 1_000)
    } else if tokens >= 1_000 {
        let tenths = (tokens + 50) / 100;
        if tenths.is_multiple_of(10) {
            format!("{}k", tenths / 10)
        } else {
            format!("{}.{}k", tenths / 10, tenths % 10)
        }
    } else {
        tokens.to_string()
    }
}

/// Next trim schedule descriptor for the per-turn meter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextTrimDue {
    /// Classic epochs threshold (tokens).
    AtTokens(u64),
    /// Endless/log tail high mark (tokens) + next batch/generation.
    NextBatch {
        /// Optional high-water token threshold before the next tail trim.
        high_tokens: Option<u64>,
    },
}

/// Render the concise per-turn context meter line.
///
/// Example: `"ctx 84k · marked 12% · next trim at ~120k"`
/// or `"ctx 84k · marked 12% · next trim at ~120k / next batch"`.
pub fn format_meter(ctx_tokens: u64, marked_tokens: u64, next_trim: &NextTrimDue) -> String {
    let ctx_str = format_tokens_short(ctx_tokens);
    let pct = marked_tokens
        .saturating_mul(100)
        .saturating_add(ctx_tokens / 2)
        .checked_div(ctx_tokens)
        .unwrap_or(0)
        .min(100);
    let next_str = match next_trim {
        NextTrimDue::AtTokens(t) => format!("next trim at ~{}", format_tokens_short(*t)),
        NextTrimDue::NextBatch {
            high_tokens: Some(t),
        } => format!("next trim at ~{} / next batch", format_tokens_short(*t)),
        NextTrimDue::NextBatch { high_tokens: None } => "next trim at next batch".to_owned(),
    };
    format!("ctx {ctx_str} · marked {pct}% · {next_str}")
}

/// Extract exact `<id>` tokens from `[attached <kind> <id> ...]` lines injected by `attach.rs`.
pub(crate) fn text_attachment_ids(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[attached ")
            && let Some(inner) = rest.strip_suffix(']')
        {
            let mut toks = inner.split_whitespace();
            let _kind = toks.next();
            if let Some(id) = toks.next() {
                out.push(id.to_owned());
            }
        }
    }
    out
}

/// Extract attachment identifiers present in a message `(seq, msg)`.
pub fn attachment_ids_in_message(seq: i64, msg: &ChatMessage) -> Vec<(usize, String, String)> {
    let mut out = Vec::new();
    for (idx, part) in msg.content.iter().enumerate() {
        match part {
            ContentPart::Binary(b) => {
                let id = binary_id(seq, idx, b);
                let label = b
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&b.content_type)
                    .to_owned();
                out.push((idx, id, label));
            }
            ContentPart::ToolResponse(r) => {
                for (img_i, b) in r.images.iter().enumerate() {
                    let id = b
                        .name
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{seq}:{idx}:{img_i}"));
                    out.push((idx, id, b.content_type.clone()));
                }
            }
            ContentPart::Text(t) => {
                // Match `[attached <kind> <id> ...]` lines injected by `attach.rs`.
                for line in t.lines() {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix("[attached ")
                        && let Some(inner) = rest.strip_suffix(']')
                    {
                        let mut toks = inner.split_whitespace();
                        let _kind = toks.next();
                        if let Some(id) = toks.next() {
                            out.push((idx, id.to_owned(), trimmed.to_owned()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn binary_id(seq: i64, part_idx: usize, b: &Binary) -> String {
    b.name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{seq}:{part_idx}"))
}

fn matches_attachment(seq: i64, part_idx: usize, part: &ContentPart, target: &str) -> bool {
    match part {
        ContentPart::Binary(b) => {
            if b.name.as_deref() == Some(target) {
                return true;
            }
            if target == format!("{seq}:{part_idx}")
                || target == format!("seq:{seq}:part:{part_idx}")
            {
                return true;
            }
            false
        }
        ContentPart::ToolResponse(r) => r.images.iter().enumerate().any(|(img_i, b)| {
            b.name.as_deref() == Some(target) || target == format!("{seq}:{part_idx}:{img_i}")
        }),
        ContentPart::Text(t) => t.lines().any(|line| {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("[attached ")
                && let Some(inner) = rest.strip_suffix(']')
            {
                let mut toks = inner.split_whitespace();
                let _kind = toks.next();
                return toks.next() == Some(target);
            }
            false
        }),
        _ => false,
    }
}

/// Parse and validate `items` for `trim` or `pin` against session `history` (and optional
/// persisted `known_seqs` set from sqlite so historical seqs outside the current tail can also
/// be validated cleanly).
///
/// Rejects empty `items`, empty `why`, malformed syntax, or any unknown id with a clear error
/// naming the bad id (never a silent no-op).
pub fn parse_and_validate(
    tool: &str,
    args: &MarkArgs,
    history: &[(i64, ChatMessage)],
    known_seqs: Option<&HashSet<i64>>,
) -> Result<Vec<MarkTarget>, String> {
    if args.items.is_empty() {
        return Err(format!("{tool}: `items` must not be empty"));
    }
    if args.why.trim().is_empty() {
        return Err(format!("{tool}: `why` must not be empty"));
    }

    // Build lookup indexes over history.
    let mut seqs: HashSet<i64> = history.iter().map(|(s, _)| *s).collect();
    if let Some(extra) = known_seqs {
        seqs.extend(extra.iter().copied());
    }
    let mut call_ids: HashSet<String> = HashSet::new();
    let mut att_ids: HashSet<String> = HashSet::new();
    for (seq, msg) in history {
        for part in msg.content.iter() {
            match part {
                ContentPart::ToolCall(c) => {
                    call_ids.insert(c.call_id.clone());
                }
                ContentPart::ToolResponse(r) => {
                    call_ids.insert(r.call_id.clone());
                }
                _ => {}
            }
        }
        for (idx, id, _) in attachment_ids_in_message(*seq, msg) {
            att_ids.insert(id);
            att_ids.insert(format!("{seq}:{idx}"));
            att_ids.insert(format!("seq:{seq}:part:{idx}"));
        }
    }

    let mut targets = Vec::with_capacity(args.items.len());
    for raw in &args.items {
        let item = raw.trim();
        if item.is_empty() {
            return Err(format!("{tool}: invalid empty item id `{raw}`"));
        }
        if let Some(rest) = item.strip_prefix("seq:") {
            let (from, to) = parse_seq_range(tool, raw, rest)?;
            let exists = seqs.iter().any(|&s| s >= from && s <= to);
            if !exists {
                return Err(format!(
                    "{tool}: unknown item id `{raw}` (no session messages in seq range {from}..={to})"
                ));
            }
            targets.push(MarkTarget::SeqRange { from, to });
        } else if let Some(rest) = item.strip_prefix("call:") {
            if rest.is_empty() || !call_ids.contains(rest) {
                return Err(format!(
                    "{tool}: unknown tool call id `{raw}` (not found in session history)"
                ));
            }
            targets.push(MarkTarget::CallId(rest.to_owned()));
        } else if let Some(rest) = item
            .strip_prefix("att:")
            .or_else(|| item.strip_prefix("attachment:"))
        {
            if rest.is_empty() || !att_ids.contains(rest) {
                return Err(format!(
                    "{tool}: unknown attachment id `{raw}` (not found in session history)"
                ));
            }
            targets.push(MarkTarget::Attachment(rest.to_owned()));
        } else if call_ids.contains(item) {
            targets.push(MarkTarget::CallId(item.to_owned()));
        } else if att_ids.contains(item) {
            targets.push(MarkTarget::Attachment(item.to_owned()));
        } else {
            return Err(format!(
                "{tool}: unknown item id `{raw}` (not a known tool call id, `seq:from-to` range, or attachment id in session history)"
            ));
        }
    }
    Ok(targets)
}

fn parse_seq_range(tool: &str, raw: &str, rest: &str) -> Result<(i64, i64), String> {
    if let Some((a, b)) = rest.split_once('-') {
        let from: i64 = a
            .trim()
            .parse()
            .map_err(|_| format!("{tool}: invalid seq range `{raw}` (expected `seq:from-to`)"))?;
        let to: i64 = b
            .trim()
            .parse()
            .map_err(|_| format!("{tool}: invalid seq range `{raw}` (expected `seq:from-to`)"))?;
        if from < 0 || to < 0 || from > to {
            return Err(format!(
                "{tool}: invalid seq range `{raw}` (start must be >= 0 and <= end)"
            ));
        }
        Ok((from, to))
    } else {
        let n: i64 = rest.trim().parse().map_err(|_| {
            format!("{tool}: invalid seq id `{raw}` (expected `seq:N` or `seq:from-to`)")
        })?;
        if n < 0 {
            return Err(format!("{tool}: invalid seq id `{raw}` (must be >= 0)"));
        }
        Ok((n, n))
    }
}

/// True if `(seq, msg)` as a whole or any of its parts is protected by a `Pin` mark.
pub fn is_message_pinned(seq: i64, msg: &ChatMessage, marks: &[ContextMark]) -> bool {
    marks.iter().any(|m| {
        if m.kind != MarkKind::Pin {
            return false;
        }
        match &m.target {
            MarkTarget::SeqRange { from, to } => seq >= *from && seq <= *to,
            MarkTarget::CallId(id) => msg.content.iter().any(|p| match p {
                ContentPart::ToolCall(c) => c.call_id == *id,
                ContentPart::ToolResponse(r) => r.call_id == *id,
                _ => false,
            }),
            MarkTarget::Attachment(att) => msg
                .content
                .iter()
                .enumerate()
                .any(|(idx, p)| matches_attachment(seq, idx, p, att)),
        }
    })
}

/// True if a specific part `(seq, part_idx, part)` is pinned (either directly or via whole-message pin).
pub fn is_part_pinned(
    seq: i64,
    part_idx: usize,
    part: &ContentPart,
    marks: &[ContextMark],
) -> bool {
    marks.iter().any(|m| {
        if m.kind != MarkKind::Pin {
            return false;
        }
        match &m.target {
            MarkTarget::SeqRange { from, to } => seq >= *from && seq <= *to,
            MarkTarget::CallId(id) => match part {
                ContentPart::ToolCall(c) => c.call_id == *id,
                ContentPart::ToolResponse(r) => r.call_id == *id,
                _ => false,
            },
            MarkTarget::Attachment(att) => matches_attachment(seq, part_idx, part, att),
        }
    })
}

/// Reason to trim the whole message `(seq, msg)` for `Trim` marks matching `match_applied`
/// (`false` = pending, `true` = already applied), and `None` if pinned!
fn trim_reason_for_message<'a>(
    seq: i64,
    msg: &ChatMessage,
    marks: &'a [ContextMark],
    match_applied: bool,
) -> Option<&'a str> {
    if is_message_pinned(seq, msg, marks) {
        return None;
    }
    marks.iter().rev().find_map(|m| {
        if m.kind != MarkKind::Trim || m.applied != match_applied {
            return None;
        }
        match &m.target {
            MarkTarget::SeqRange { from, to } if seq >= *from && seq <= *to => Some(m.why.as_str()),
            _ => None,
        }
    })
}

/// Reason to trim the whole message `(seq, msg)` (only for pending `Trim` marks, and `None` if pinned!).
fn pending_trim_reason_for_message<'a>(
    seq: i64,
    msg: &ChatMessage,
    marks: &'a [ContextMark],
) -> Option<&'a str> {
    trim_reason_for_message(seq, msg, marks, false)
}

/// Reason to trim a specific part (`ToolResponse` by `CallId` or `Binary`/attachment by `Attachment`)
/// for `Trim` marks matching `match_applied`. Pin ALWAYS overrides trim.
fn trim_reason_for_part<'a>(
    seq: i64,
    part_idx: usize,
    part: &ContentPart,
    marks: &'a [ContextMark],
    match_applied: bool,
) -> Option<(&'a MarkTarget, &'a str)> {
    if is_part_pinned(seq, part_idx, part, marks) {
        return None;
    }
    marks.iter().rev().find_map(|m| {
        if m.kind != MarkKind::Trim || m.applied != match_applied {
            return None;
        }
        match (&m.target, part) {
            (MarkTarget::CallId(id), ContentPart::ToolResponse(r)) if r.call_id == *id => {
                Some((&m.target, m.why.as_str()))
            }
            (MarkTarget::Attachment(att), p) if matches_attachment(seq, part_idx, p, att) => {
                Some((&m.target, m.why.as_str()))
            }
            _ => None,
        }
    })
}

/// Reason to trim a specific part (`ToolResponse` by `CallId` or `Binary`/attachment by `Attachment`).
/// Pin ALWAYS overrides trim.
fn pending_trim_reason_for_part<'a>(
    seq: i64,
    part_idx: usize,
    part: &ContentPart,
    marks: &'a [ContextMark],
) -> Option<(&'a MarkTarget, &'a str)> {
    trim_reason_for_part(seq, part_idx, part, marks, false)
}

fn msg_has_pending_part_trim(seq: i64, msg: &ChatMessage, marks: &[ContextMark]) -> bool {
    msg.content
        .iter()
        .enumerate()
        .any(|(idx, part)| pending_trim_reason_for_part(seq, idx, part, marks).is_some())
}

/// Extract concise human-readable text describing a message for stub previews.
pub fn preview_of_message(msg: &ChatMessage) -> String {
    let mut parts = Vec::new();
    for p in msg.content.iter() {
        match p {
            ContentPart::Text(t) if !t.trim().is_empty() => parts.push(t.trim().to_owned()),
            ContentPart::ToolCall(c) => parts.push(format!("call {}", c.fn_name)),
            ContentPart::ToolResponse(r) if !r.content.trim().is_empty() => {
                parts.push(r.content.trim().to_owned())
            }
            ContentPart::Binary(b) => {
                let name = b.name.as_deref().unwrap_or(&b.content_type);
                parts.push(format!("attachment {name}"));
            }
            _ => {}
        }
    }
    parts.join(" ")
}

/// Close a set of kept `seqs` over tool-call / tool-result pairing:
/// if a tool response's seq is kept, its paired assistant tool-call seq is kept too,
/// and vice versa.
pub fn close_tool_pairs(history: &[(i64, ChatMessage)], kept_seqs: &mut HashSet<i64>) {
    let mut call_to_asst: BTreeMap<String, i64> = BTreeMap::new();
    let mut call_to_tool: BTreeMap<String, i64> = BTreeMap::new();
    for (seq, msg) in history {
        for p in msg.content.iter() {
            match p {
                ContentPart::ToolCall(c) => {
                    call_to_asst.insert(c.call_id.clone(), *seq);
                }
                ContentPart::ToolResponse(r) => {
                    call_to_tool.insert(r.call_id.clone(), *seq);
                }
                _ => {}
            }
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (cid, asst_seq) in &call_to_asst {
            if let Some(tool_seq) = call_to_tool.get(cid) {
                if kept_seqs.contains(asst_seq) && kept_seqs.insert(*tool_seq) {
                    changed = true;
                }
                if kept_seqs.contains(tool_seq) && kept_seqs.insert(*asst_seq) {
                    changed = true;
                }
            }
        }
    }
}

/// Result of applying pending trim marks to a message history.
#[derive(Clone, Debug)]
pub struct ApplyResult {
    /// New history with marked items replaced by reversible one-line stubs.
    pub history: Vec<(i64, ChatMessage)>,
    /// Tokens saved (`before_tokens - after_tokens`, saturating).
    pub saved_tokens: u32,
    /// Ranges that were trimmed (for regret tracking).
    pub trimmed_ranges: Vec<TrimmedRange>,
    /// Ids of `Trim` marks that were applied.
    pub applied_mark_ids: Vec<i64>,
}

/// Apply all pending (unapplied) `Trim` marks to `history` (respecting `Pin` overrides),
/// producing reversible one-line stubs while never breaking tool-call/result pairs.
pub fn apply_pending_marks(
    history: &[(i64, ChatMessage)],
    marks: &[ContextMark],
    mode: TrimMode,
) -> ApplyResult {
    apply_marks_filtered(history, marks, mode, false)
}

/// Re-derive in-memory stubs on reload for `Trim` marks already persisted with `applied = 1`
/// (e.g., after a mid-epoch restart when `Store::frame` reloads raw untouched `messages` rows).
/// Leaves pending (`applied = 0`) marks untouched so prompt cache stability is preserved, and
/// still honors all `Pin` marks and tool-call/result pairing.
pub fn reapply_applied_marks(history: &[(i64, ChatMessage)], marks: &[ContextMark]) -> ApplyResult {
    apply_marks_filtered(history, marks, TrimMode::None, true)
}

fn apply_marks_filtered(
    history: &[(i64, ChatMessage)],
    marks: &[ContextMark],
    mode: TrimMode,
    match_applied: bool,
) -> ApplyResult {
    let before_tokens: u32 = history
        .iter()
        .map(|(_, m)| compact::est(m))
        .fold(0u32, u32::saturating_add);

    // Determine which messages are whole-message trimmed vs kept.
    let mut pinned_seqs = HashSet::new();
    for (seq, msg) in history {
        if is_message_pinned(*seq, msg, marks) {
            pinned_seqs.insert(*seq);
        }
    }
    close_tool_pairs(history, &mut pinned_seqs);

    // Map tool_call_id -> (assistant_seq, tool_seq) so we never orphan a tool result when
    // trimming a seq range that cuts only half of a tool exchange.
    let mut whole_trim: HashSet<i64> = HashSet::new();
    let mut whole_why: BTreeMap<i64, String> = BTreeMap::new();
    for (seq, msg) in history {
        if pinned_seqs.contains(seq) {
            continue;
        }
        if let Some(why) = trim_reason_for_message(*seq, msg, marks, match_applied) {
            whole_trim.insert(*seq);
            whole_why.insert(*seq, why.to_owned());
        }
    }
    // If an assistant message is NOT whole-trimmed, its ToolResponse cannot be whole-dropped
    // (it can still have its ToolResponse content stubbed!); if a ToolResponse is NOT whole-trimmed,
    // its assistant ToolCall cannot be whole-dropped.
    let mut keep_whole: HashSet<i64> = history
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| !whole_trim.contains(s))
        .collect();
    close_tool_pairs(history, &mut keep_whole);
    // Any message pulled back into `keep_whole` by a live tool pair is downgraded from whole-drop
    // to in-place content stubbing (if it's a tool response) or kept intact.
    let mut downgraded_to_stub: HashSet<i64> = HashSet::new();
    for seq in whole_trim.clone() {
        if keep_whole.contains(&seq) {
            whole_trim.remove(&seq);
            downgraded_to_stub.insert(seq);
        }
    }

    let mut out: Vec<(i64, ChatMessage)> = Vec::with_capacity(history.len());
    let mut trimmed_ranges: Vec<TrimmedRange> = Vec::new();
    let mut idx = 0usize;

    while idx < history.len() {
        let (seq, msg) = &history[idx];
        if whole_trim.contains(seq) {
            // Coalesce contiguous whole-trimmed messages with the same reason into one stub.
            let start_seq = *seq;
            let mut end_seq = *seq;
            let why = whole_why
                .get(seq)
                .cloned()
                .unwrap_or_else(|| "trimmed".to_owned());
            let mut preview_src = preview_of_message(msg);
            idx += 1;
            while idx < history.len() {
                let (next_seq, next_msg) = &history[idx];
                if whole_trim.contains(next_seq)
                    && whole_why.get(next_seq).map(String::as_str) == Some(why.as_str())
                {
                    end_seq = *next_seq;
                    if preview_src.chars().count() < STUB_PREVIEW_MAX_CHARS {
                        let extra = preview_of_message(next_msg);
                        if !extra.is_empty() {
                            if !preview_src.is_empty() {
                                preview_src.push(' ');
                            }
                            preview_src.push_str(&extra);
                        }
                    }
                    idx += 1;
                } else {
                    break;
                }
            }
            let stub = format_seq_stub(start_seq, end_seq, &preview_src, &why);
            out.push((start_seq, ChatMessage::user(stub)));
            trimmed_ranges.push(TrimmedRange {
                seq_from: start_seq,
                seq_to: end_seq,
                why,
                mode,
            });
            continue;
        }

        // Not whole-trimmed: check part-level trims (tool responses by call_id, attachments by id,
        // or a tool response downgraded from a whole-message seq trim to preserve tool pairing).
        let mut modified = false;
        let mut new_parts: Vec<ContentPart> = Vec::with_capacity(msg.content.len());
        let mut part_why_logged: Option<String> = None;

        for (p_idx, part) in msg.content.iter().enumerate() {
            if let Some((target, why)) =
                trim_reason_for_part(*seq, p_idx, part, marks, match_applied)
            {
                modified = true;
                part_why_logged = Some(why.to_owned());
                match (target, part) {
                    (MarkTarget::CallId(cid), ContentPart::ToolResponse(r)) => {
                        let mut stub_r = r.clone();
                        let preview_src = if r.content.trim().is_empty() {
                            format!("{} image(s)", r.images.len())
                        } else {
                            r.content.clone()
                        };
                        stub_r.content = format_call_stub(cid, *seq, &preview_src, why);
                        stub_r.images.clear();
                        new_parts.push(ContentPart::ToolResponse(stub_r));
                    }
                    (MarkTarget::Attachment(att), ContentPart::Binary(b)) => {
                        let label = b.name.as_deref().unwrap_or(&b.content_type);
                        new_parts.push(ContentPart::Text(format_attachment_stub(
                            att, *seq, label, why,
                        )));
                    }
                    (MarkTarget::Attachment(att), ContentPart::ToolResponse(r)) => {
                        let mut stub_r = r.clone();
                        stub_r.images.clear();
                        let note = format_attachment_stub(att, *seq, "tool image", why);
                        if stub_r.content.is_empty() {
                            stub_r.content = note;
                        } else {
                            stub_r.content.push('\n');
                            stub_r.content.push_str(&note);
                        }
                        new_parts.push(ContentPart::ToolResponse(stub_r));
                    }
                    (MarkTarget::Attachment(att), ContentPart::Text(t)) => {
                        new_parts
                            .push(ContentPart::Text(format_attachment_stub(att, *seq, t, why)));
                    }
                    _ => new_parts.push(part.clone()),
                }
            } else if downgraded_to_stub.contains(seq)
                && !is_part_pinned(*seq, p_idx, part, marks)
                && let ContentPart::ToolResponse(r) = part
            {
                let why = whole_why.get(seq).map(String::as_str).unwrap_or("trimmed");
                modified = true;
                part_why_logged = Some(why.to_owned());
                let mut stub_r = r.clone();
                stub_r.content = format_call_stub(&r.call_id, *seq, &r.content, why);
                stub_r.images.clear();
                new_parts.push(ContentPart::ToolResponse(stub_r));
            } else {
                new_parts.push(part.clone());
            }
        }

        if modified {
            let mut m = msg.clone();
            m.content = MessageContent::from_parts(new_parts);
            out.push((*seq, m));
            if let Some(why) = part_why_logged {
                trimmed_ranges.push(TrimmedRange {
                    seq_from: *seq,
                    seq_to: *seq,
                    why,
                    mode,
                });
            }
        } else {
            out.push((*seq, msg.clone()));
        }
        idx += 1;
    }

    let after_tokens: u32 = out
        .iter()
        .map(|(_, m)| compact::est(m))
        .fold(0u32, u32::saturating_add);
    let saved_tokens = before_tokens.saturating_sub(after_tokens);
    let applied_mark_ids: Vec<i64> = if match_applied {
        Vec::new()
    } else {
        marks
            .iter()
            .filter(|m| m.kind == MarkKind::Trim && !m.applied)
            .map(|m| m.id)
            .collect()
    };

    ApplyResult {
        history: out,
        saved_tokens,
        trimmed_ranges,
        applied_mark_ids,
    }
}

/// Compute [`MarkImpact`] for pending trim marks without mutating `history`.
pub fn estimate_mark_impact(history: &[(i64, ChatMessage)], marks: &[ContextMark]) -> MarkImpact {
    if !marks.iter().any(|m| m.kind == MarkKind::Trim && !m.applied) {
        return MarkImpact::default();
    }
    let mut marked_tokens: u64 = 0;
    let mut first_cut_index: Option<usize> = None;

    for (idx, (seq, msg)) in history.iter().enumerate() {
        if pending_trim_reason_for_message(*seq, msg, marks).is_some() {
            marked_tokens = marked_tokens.saturating_add(u64::from(compact::est(msg)));
            first_cut_index.get_or_insert(idx);
        } else {
            let mut msg_marked = false;
            for (p_idx, part) in msg.content.iter().enumerate() {
                if pending_trim_reason_for_part(*seq, p_idx, part, marks).is_some() {
                    marked_tokens =
                        marked_tokens.saturating_add(u64::from(compact::est_part(part)));
                    msg_marked = true;
                }
            }
            if msg_marked {
                first_cut_index.get_or_insert(idx);
            }
        }
    }

    let Some(first_cut) = first_cut_index else {
        return MarkImpact::default();
    };

    let applied = apply_pending_marks(history, marks, TrimMode::EarlyPayback);
    let saved_tokens = u64::from(applied.saved_tokens);
    let suffix_tokens: u64 = history[first_cut..]
        .iter()
        .map(|(_, m)| u64::from(compact::est(m)))
        .sum();
    let reread_tokens = suffix_tokens.saturating_sub(saved_tokens);

    MarkImpact {
        saved_tokens,
        reread_tokens,
        marked_tokens,
        first_cut_index: Some(first_cut),
    }
}

/// Extract pinned messages from `history[..keep_from]` (closed over tool-call/result pairs)
/// so classic compaction preserves them verbatim instead of summarizing them away.
pub fn pinned_survivors(
    history: &[(i64, ChatMessage)],
    keep_from: usize,
    marks: &[ContextMark],
) -> Vec<(i64, ChatMessage)> {
    let prefix = &history[..keep_from.min(history.len())];
    let mut pinned = HashSet::new();
    for (seq, msg) in prefix {
        if is_message_pinned(*seq, msg, marks) {
            pinned.insert(*seq);
        }
    }
    if pinned.is_empty() {
        return Vec::new();
    }
    close_tool_pairs(prefix, &mut pinned);
    prefix
        .iter()
        .filter(|(seq, _)| pinned.contains(seq))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endless::compactor::{BatchUnit, Compactor, apply_marks_to_batch};
    use crate::endless::fold::{Fold, FoldCfg, Part, render as render_fold};
    use crate::endless::tree::{Kind, Node, Tree, Unit};
    use crate::frame::{Frame, Transport};
    use crate::log_index::read::read as read_range;
    use crate::store::Store;
    use genai::chat::{Binary, ToolCall, ToolResponse};
    use runtime::SessionId;

    fn user_msg(text: &str) -> ChatMessage {
        ChatMessage::user(text.to_owned())
    }

    fn asst_msg(text: &str) -> ChatMessage {
        ChatMessage::assistant(text.to_owned())
    }

    fn tool_call_msg(call_id: &str, name: &str) -> ChatMessage {
        ChatMessage::from(vec![ToolCall {
            call_id: call_id.to_owned(),
            fn_name: name.to_owned(),
            fn_arguments: serde_json::json!({"path": "big.log"}),
            thought_signatures: None,
        }])
    }

    fn tool_resp_msg(call_id: &str, content: &str) -> ChatMessage {
        ChatMessage::from(vec![ToolResponse::new(call_id, content)])
    }

    fn attachment_msg(name: &str, text: &str) -> ChatMessage {
        ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text(text.to_owned()),
            ContentPart::Binary(Binary::from_base64(
                "image/png",
                "iVBORw0KGgo=",
                Some(name.to_owned()),
            )),
        ]))
    }

    /// (a) A `trim` call leaves the next request byte-identical (serializing request messages
    /// before and after recording the mark). Also verifies persistence across reload.
    #[tokio::test]
    async fn group_a_trim_call_leaves_next_request_byte_identical() {
        let dir = crate::test_dir("context-marks-a");
        let store = Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let sid = SessionId::new();
        store
            .create_session(sid, "anthropic/claude-opus-4-6", None, None, None)
            .await
            .unwrap();

        let big_output = "log line ".repeat(600);
        let mut history = vec![
            (1, user_msg("inspect the failure")),
            (2, tool_call_msg("call_big", "read_file")),
            (3, tool_resp_msg("call_big", &big_output)),
            (4, asst_msg("found the root cause in line 42")),
        ];
        for (_, m) in &history {
            store.append(sid, m).await.unwrap();
        }
        let mut marks_state = ContextMarks::default();

        let msgs_before: Vec<ChatMessage> = history.iter().map(|(_, m)| m.clone()).collect();
        let (req_before_ant, _) = Frame {
            tools: &[],
            system: "sys prompt",
            head: None,
            history: &msgs_before,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        }
        .request(Transport::Anthropic, sid, None);
        let (req_before_oai, _) = Frame {
            tools: &[],
            system: "sys prompt",
            head: None,
            history: &msgs_before,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        }
        .request(Transport::OpenAiLike, sid, None);

        let bytes_before_ant = serde_json::to_vec(&req_before_ant.messages).unwrap();
        let bytes_before_oai = serde_json::to_vec(&req_before_oai.messages).unwrap();

        // Record a trim mark (simulating the `trim` tool call): validates and persists only.
        let args = MarkArgs {
            items: vec!["call_big".into(), "seq:2-3".into()],
            why: "already extracted line 42".into(),
        };
        let targets = parse_and_validate(TRIM, &args, &history, None).unwrap();
        let inserted = store
            .add_context_marks(sid, MarkKind::Trim, &targets, &args.why)
            .await
            .unwrap();
        assert_eq!(inserted.len(), 2);
        marks_state.record_pending_marks(inserted, &mut history);

        // Reload from sqlite to verify persistence across restarts.
        let reloaded = store.load_context_marks(sid).await.unwrap();
        assert_eq!(reloaded.marks.len(), 2);
        assert!(reloaded.has_pending_trims());

        // Next request before any planned boundary: history is untouched -> byte-identical!
        let msgs_after: Vec<ChatMessage> = history.iter().map(|(_, m)| m.clone()).collect();
        let (req_after_ant, _) = Frame {
            tools: &[],
            system: "sys prompt",
            head: None,
            history: &msgs_after,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        }
        .request(Transport::Anthropic, sid, None);
        let (req_after_oai, _) = Frame {
            tools: &[],
            system: "sys prompt",
            head: None,
            history: &msgs_after,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        }
        .request(Transport::OpenAiLike, sid, None);

        let bytes_after_ant = serde_json::to_vec(&req_after_ant.messages).unwrap();
        let bytes_after_oai = serde_json::to_vec(&req_after_oai.messages).unwrap();
        assert_eq!(
            bytes_before_ant, bytes_after_ant,
            "Anthropic request messages must be byte-identical after trim mark"
        );
        assert_eq!(
            bytes_before_oai, bytes_after_oai,
            "OpenAI-like request messages must be byte-identical after trim mark"
        );
    }

    /// (b) Classic boundary: marked items are dropped into reversible stubs, pinned items
    /// survive compaction verbatim, and `log_read` (`log_index::read::read_range`) still
    /// returns the full unmodified text from `sessions.sqlite`.
    #[tokio::test]
    async fn group_b_classic_boundary_drops_marked_keeps_pinned_leaves_stub_and_log_read_full() {
        let dir = crate::test_dir("context-marks-b-classic");
        let db_path = dir.path().join("sessions.sqlite");
        let store = Store::open(&db_path, None).await.unwrap();
        let sid = SessionId::new();
        store
            .create_session(sid, "anthropic/claude-opus-4-6", None, None, None)
            .await
            .unwrap();

        let verbatim_dead_end = format!("DEAD_END_FULL_PAYLOAD {}", "z".repeat(1200));
        let verbatim_tool_out = format!("HUGE_TOOL_OUTPUT_FULL {}", "q".repeat(1600));
        let verbatim_pinned = "PINNED_INVARIANT: never drop port 8443 requirement";

        let raw_msgs = vec![
            user_msg(verbatim_pinned),
            asst_msg("acknowledged port 8443"),
            user_msg(&verbatim_dead_end),
            asst_msg("dead end hypothesis rejected"),
            tool_call_msg("call_dump", "shell"),
            tool_resp_msg("call_dump", &verbatim_tool_out),
            attachment_msg("stale.png", "old screenshot"),
            user_msg("recent turn kept in tail"),
        ];
        let mut history = Vec::new();
        for m in raw_msgs {
            let seq = store.append(sid, &m).await.unwrap();
            history.push((seq, m));
        }

        // Pin seq 0, trim seq 2-3 (dead end), trim call_dump, trim att:stale.png.
        let pin_targets = parse_and_validate(
            PIN,
            &MarkArgs {
                items: vec![format!("seq:{}", history[0].0)],
                why: "critical invariant".into(),
            },
            &history,
            None,
        )
        .unwrap();
        let trim_targets = parse_and_validate(
            TRIM,
            &MarkArgs {
                items: vec![
                    format!("seq:{}-{}", history[2].0, history[3].0),
                    "call_dump".into(),
                    "att:stale.png".into(),
                ],
                why: "superseded dead end and parsed dump".into(),
            },
            &history,
            None,
        )
        .unwrap();

        let mut marks = Vec::new();
        marks.extend(
            store
                .add_context_marks(sid, MarkKind::Pin, &pin_targets, "critical invariant")
                .await
                .unwrap(),
        );
        marks.extend(
            store
                .add_context_marks(
                    sid,
                    MarkKind::Trim,
                    &trim_targets,
                    "superseded dead end and parsed dump",
                )
                .await
                .unwrap(),
        );

        // Apply at classic boundary.
        let applied = apply_pending_marks(&history, &marks, TrimMode::Boundary);
        assert!(applied.saved_tokens > 0, "must save tokens");
        assert_eq!(applied.trimmed_ranges.len(), 3);

        let rendered_all: String = applied
            .history
            .iter()
            .map(|(_, m)| preview_of_message(m))
            .collect::<Vec<_>>()
            .join("\n");
        // Marked payloads are gone from context and replaced by reversible stubs.
        assert!(!rendered_all.contains(&verbatim_dead_end));
        assert!(!rendered_all.contains(&verbatim_tool_out));
        assert!(rendered_all.contains(&format!("[trimmed seq {}-{}:", history[2].0, history[3].0)));
        assert!(rendered_all.contains(&format!(
            "log_read seq_from={} seq_to={} for full text]",
            history[2].0, history[3].0
        )));
        assert!(rendered_all.contains("[trimmed call call_dump"));
        assert!(rendered_all.contains("[trimmed attachment stale.png"));

        // Classic epoch cut (`keep_from` drops prefix): pinned item survives verbatim!
        let keep_from = applied.history.len() - 1;
        let survivors = pinned_survivors(&applied.history, keep_from, &marks);
        assert_eq!(survivors.len(), 1);
        assert_eq!(survivors[0].0, history[0].0);
        assert!(preview_of_message(&survivors[0].1).contains(verbatim_pinned));

        // Verify raw event log via `log_read`'s own reader (`log_index::read::read_range`):
        // full verbatim text is STILL returned from sessions.sqlite!
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let read_dead =
            read_range(&conn, sid, history[2].0, Some(history[3].0), 64 * 1024, 0).unwrap();
        assert!(
            read_dead.text.contains(&verbatim_dead_end),
            "log_read must return full verbatim dead-end text"
        );
        let read_tool =
            read_range(&conn, sid, history[5].0, Some(history[5].0), 64 * 1024, 0).unwrap();
        assert!(
            read_tool.text.contains(&verbatim_tool_out),
            "log_read must return full verbatim tool output"
        );
    }

    /// (b) Endless boundary: compactor batch drops marked items into reversible stubs,
    /// pinned units survive fold unmerged verbatim, and `log_read` still returns full text.
    #[tokio::test]
    async fn group_b_endless_boundary_drops_marked_keeps_pinned_leaves_stub_and_log_read_full() {
        let dir = crate::test_dir("context-marks-b-endless");
        let db_path = dir.path().join("sessions.sqlite");
        let store = Store::open(&db_path, None).await.unwrap();
        let sid = SessionId::new();
        store
            .create_session(sid, "anthropic/claude-opus-4-6", None, None, None)
            .await
            .unwrap();

        let pinned_text = "PINNED_ENDLESS_FACT: deploy key is ed25519";
        let trimmed_text = format!("BULKY_ENDLESS_OUTPUT {}", "w".repeat(1500));
        let normal_text = "regular intermediate discussion";

        let s0 = store.append(sid, &user_msg(pinned_text)).await.unwrap();
        let s1 = store.append(sid, &asst_msg(normal_text)).await.unwrap();
        let s2 = store.append(sid, &user_msg(&trimmed_text)).await.unwrap();
        let s3 = store
            .append(sid, &asst_msg("summary wrapup"))
            .await
            .unwrap();

        let marks = vec![
            ContextMark {
                id: 1,
                kind: MarkKind::Pin,
                target: MarkTarget::SeqRange { from: s0, to: s0 },
                why: "deploy key".into(),
                applied: false,
            },
            ContextMark {
                id: 2,
                kind: MarkKind::Trim,
                target: MarkTarget::SeqRange { from: s2, to: s2 },
                why: "already parsed".into(),
                applied: false,
            },
        ];

        // 1) Compactor batch filter drops s2 into stub, keeps s0 pinned, sends s1 & s3 to compress.
        let batch_units = vec![
            BatchUnit {
                seq: s0,
                kind: Kind::User,
                text: pinned_text.to_owned(),
                call_id: None,
                attachments: Vec::new(),
            },
            BatchUnit {
                seq: s1,
                kind: Kind::Talk,
                text: normal_text.to_owned(),
                call_id: None,
                attachments: Vec::new(),
            },
            BatchUnit {
                seq: s2,
                kind: Kind::Tool,
                text: trimmed_text.clone(),
                call_id: None,
                attachments: Vec::new(),
            },
            BatchUnit {
                seq: s3,
                kind: Kind::Talk,
                text: "summary wrapup".to_owned(),
                call_id: None,
                attachments: Vec::new(),
            },
        ];
        let plan = apply_marks_to_batch(&batch_units, &marks);
        assert_eq!(plan.pinned_indices, vec![0]);
        assert_eq!(plan.compress_indices, vec![1, 3]);
        assert_eq!(plan.trimmed_stubs.len(), 1);
        assert_eq!(plan.trimmed_stubs[0].0, 2);
        assert_eq!(plan.trimmed_stubs[0].1, s2);
        assert!(plan.trimmed_stubs[0].2.contains(&format!(
            "log_read seq_from={s2} seq_to={s2} for full text]"
        )));

        // 2) Endless Fold with tight budget: pinned unit 0 stays unmerged (level 0, n=1),
        //    trimmed unit 2 renders its stub!
        let units: Vec<Unit> = batch_units
            .iter()
            .enumerate()
            .map(|(idx, u)| Unit {
                i: idx as u64,
                seq: u.seq,
                part: 0,
                kind: u.kind,
                text: u.text.clone(),
                size: u.text.len() as u32,
                at: None,
                call_id: u.call_id.clone(),
                attachments: u.attachments.clone(),
            })
            .collect();
        let mut tree = Tree::default();
        for u in &units {
            tree.insert(Node {
                l: 0,
                i: u.i,
                text: u.tagged(),
                size: u.tagged().len() as u32,
                free: false,
                model: None,
                tries: 0,
                mechanical: false,
            });
        }
        // Build level-1 merges for both pairs (0,1) and (2,3).
        tree.insert(Node {
            l: 1,
            i: 0,
            text: "merged 0+1".into(),
            size: 10,
            free: false,
            model: None,
            tries: 0,
            mechanical: false,
        });
        tree.insert(Node {
            l: 1,
            i: 1,
            text: "merged 2+3".into(),
            size: 10,
            free: false,
            model: None,
            tries: 0,
            mechanical: false,
        });

        let mut trimmed_stubs = std::collections::HashMap::new();
        trimmed_stubs.insert(2u64, plan.trimmed_stubs[0].2.clone());
        let pinned_parts = vec![Part { l: 0, i: 0 }];

        // Tight budget forces folding, yet pinned part (0,0) must NEVER be merged away,
        // and trimmed pair (2,3) folds first!
        let tight_cfg = FoldCfg {
            view_bytes: 200,
            slack: 0.0,
            raw_bytes: 0,
        };
        let fold = Fold::rebuild_with_marks(
            &tree,
            0,
            4,
            tight_cfg,
            &units,
            &pinned_parts,
            &trimmed_stubs,
        );
        assert!(
            fold.parts.contains(&Part { l: 0, i: 0 }),
            "pinned unit must survive endless fold unmerged: {:?}",
            fold.parts
        );
        assert!(
            fold.parts.contains(&Part { l: 1, i: 1 }),
            "pair with trimmed unit must fold first: {:?}",
            fold.parts
        );

        // With generous budget, trimmed unit 2 renders as its reversible stub in `<chat>`.
        let wide_cfg = FoldCfg {
            view_bytes: 16_000,
            slack: 0.1,
            raw_bytes: 0,
        };
        let wide_fold =
            Fold::rebuild_with_marks(&tree, 0, 4, wide_cfg, &units, &pinned_parts, &trimmed_stubs);
        let rendered = render_fold(&tree, &wide_fold, &units).text();
        assert!(rendered.contains(pinned_text));
        assert!(!rendered.contains(&trimmed_text));
        assert!(rendered.contains(&format!("[trimmed seq {s2}-{s2}:")));

        // 3) Verify raw event log via `log_read` still returns full unmodified text!
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let read_out = read_range(&conn, sid, s2, Some(s2), 64 * 1024, 0).unwrap();
        assert!(
            read_out.text.contains(&trimmed_text),
            "log_read must return full verbatim text after endless trim"
        );

        // Also ensure default trait method `Compactor::filter_batch_marks` delegates identically.
        struct DummyCompactor(models::Resolved);
        impl Compactor for DummyCompactor {
            fn compress<'a>(
                &'a self,
                _: &'a str,
                _: &'a [ChatMessage],
            ) -> futures::future::BoxFuture<'a, Result<crate::endless::compactor::Reply, String>>
            {
                Box::pin(async { Err("unused".into()) })
            }
            fn model(&self) -> &models::Resolved {
                &self.0
            }
        }
        let dummy = DummyCompactor(models::Resolved {
            id: "test/m".into(),
            genai: "test::m".into(),
            provider: None,
            model: None,
        });
        assert_eq!(dummy.filter_batch_marks(&batch_units, &marks), plan);
    }

    /// (c) Payback rule at both edges: just below payback -> no early trim; just above -> early trim.
    #[test]
    fn group_c_payback_rule_both_edges() {
        // Opus rates (USD per 1M tokens): input=15.0, cache_read=1.5, cache_write=18.75.
        // unit_penalty = 18.75 - 1.5 = 17.25.
        // saved = 10_000, reread = 40_000 -> cost = 690_000, saving/call = 15_000.
        // Exact breakeven = 46.0 calls (matches 36-60 call Opus research reference).
        let saved = 10_000;
        let reread = 40_000;
        let cache_read = 1.5;
        let cache_write = 18.75;
        let input = 15.0;

        assert!(
            !trim_pays_back(saved, reread, cache_read, cache_write, input, 45),
            "45 calls is below payback -> no early trim"
        );
        assert!(
            !trim_pays_back(saved, reread, cache_read, cache_write, input, 46),
            "46 calls is exact tie (not strictly profitable) -> no early trim"
        );
        assert!(
            trim_pays_back(saved, reread, cache_read, cache_write, input, 47),
            "47 calls is just above payback -> early trim"
        );

        // Edge cases: zero saved, zero remaining calls, non-finite prices -> false.
        assert!(!trim_pays_back(
            0,
            reread,
            cache_read,
            cache_write,
            input,
            100
        ));
        assert!(!trim_pays_back(
            saved,
            reread,
            cache_read,
            cache_write,
            input,
            0
        ));
        assert!(!trim_pays_back(
            saved,
            reread,
            f64::NAN,
            cache_write,
            input,
            100
        ));

        // Remaining calls estimate clamps cleanly to [FLOOR, CAP].
        assert_eq!(estimate_remaining_calls(0), EXPECTED_REMAINING_CALLS_FLOOR);
        assert_eq!(estimate_remaining_calls(2), EXPECTED_REMAINING_CALLS_FLOOR);
        assert_eq!(estimate_remaining_calls(50), 50);
        assert_eq!(estimate_remaining_calls(500), EXPECTED_REMAINING_CALLS_CAP);
    }

    /// (d) Pin beats trim regardless of order or target kind, and pinned items survive compaction.
    #[test]
    fn group_d_pin_beats_trim_and_survives_compaction() {
        let big = "IMPORTANT_PINNED_DATA ".repeat(200);
        let history = vec![
            (10, user_msg("start")),
            (11, tool_call_msg("c_important", "read_file")),
            (12, tool_resp_msg("c_important", &big)),
            (13, user_msg("also pinned range")),
            (14, user_msg("latest tail")),
        ];

        // Case 1: trim FIRST, then pin AFTER on the same call id + overlapping seq range.
        let marks_trim_then_pin = vec![
            ContextMark {
                id: 1,
                kind: MarkKind::Trim,
                target: MarkTarget::CallId("c_important".into()),
                why: "mistaken trim".into(),
                applied: false,
            },
            ContextMark {
                id: 2,
                kind: MarkKind::Trim,
                target: MarkTarget::SeqRange { from: 11, to: 13 },
                why: "broad range trim".into(),
                applied: false,
            },
            ContextMark {
                id: 3,
                kind: MarkKind::Pin,
                target: MarkTarget::CallId("c_important".into()),
                why: "must keep".into(),
                applied: false,
            },
            ContextMark {
                id: 4,
                kind: MarkKind::Pin,
                target: MarkTarget::SeqRange { from: 13, to: 13 },
                why: "user constraint".into(),
                applied: false,
            },
        ];
        let res1 = apply_pending_marks(&history, &marks_trim_then_pin, TrimMode::Boundary);
        let joined1: String = res1
            .history
            .iter()
            .map(|(_, m)| preview_of_message(m))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined1.contains("IMPORTANT_PINNED_DATA"));
        assert!(joined1.contains("also pinned range"));
        assert!(!joined1.contains("[trimmed"));

        // Case 2: pin FIRST, then trim AFTER — pin STILL beats trim!
        let marks_pin_then_trim = vec![
            ContextMark {
                id: 1,
                kind: MarkKind::Pin,
                target: MarkTarget::CallId("c_important".into()),
                why: "must keep".into(),
                applied: false,
            },
            ContextMark {
                id: 2,
                kind: MarkKind::Trim,
                target: MarkTarget::CallId("c_important".into()),
                why: "later trim attempt".into(),
                applied: false,
            },
        ];
        let res2 = apply_pending_marks(&history, &marks_pin_then_trim, TrimMode::Boundary);
        let joined2: String = res2
            .history
            .iter()
            .map(|(_, m)| preview_of_message(m))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined2.contains("IMPORTANT_PINNED_DATA"));
        assert!(!joined2.contains("[trimmed"));

        // Compaction survival: `pinned_survivors` keeps seq 11 (paired ToolCall) + seq 12 (pinned ToolResponse).
        let survivors = pinned_survivors(&res2.history, 4, &marks_pin_then_trim);
        let survivor_seqs: Vec<i64> = survivors.iter().map(|(s, _)| *s).collect();
        assert_eq!(survivor_seqs, vec![11, 12]);
    }

    /// (e) The meter renders context size, marked share, and next trim due.
    #[test]
    fn group_e_meter_renders_size_marked_share_and_next_trim() {
        let classic = format_meter(84_000, 10_080, &NextTrimDue::AtTokens(120_000));
        assert_eq!(classic, "ctx 84k · marked 12% · next trim at ~120k");

        let endless = format_meter(
            84_000,
            10_080,
            &NextTrimDue::NextBatch {
                high_tokens: Some(120_000),
            },
        );
        assert_eq!(
            endless,
            "ctx 84k · marked 12% · next trim at ~120k / next batch"
        );

        let batch_only = format_meter(2_400, 0, &NextTrimDue::NextBatch { high_tokens: None });
        assert_eq!(batch_only, "ctx 2.4k · marked 0% · next trim at next batch");
    }

    /// (f) Unknown or invalid ids return a clear error naming the bad id (never a silent no-op).
    #[test]
    fn group_f_unknown_and_invalid_ids_return_clear_error() {
        let history = vec![
            (10, user_msg("hello")),
            (11, tool_call_msg("call_ok", "shell")),
            (12, tool_resp_msg("call_ok", "ok")),
        ];

        for bad in [
            "call_does_not_exist",
            "call:missing_call",
            "seq:999-1000",
            "seq:20-10",
            "seq:notanumber",
            "att:nope.png",
        ] {
            let err = parse_and_validate(
                TRIM,
                &MarkArgs {
                    items: vec![bad.into()],
                    why: "cleanup".into(),
                },
                &history,
                None,
            )
            .expect_err("must reject bad id");
            assert!(
                err.contains(bad),
                "error `{err}` must name the bad id `{bad}`"
            );
        }

        let empty_err = parse_and_validate(
            PIN,
            &MarkArgs {
                items: vec![],
                why: "keep".into(),
            },
            &history,
            None,
        )
        .expect_err("empty items must fail");
        assert!(empty_err.contains("items"));

        let no_why = parse_and_validate(
            TRIM,
            &MarkArgs {
                items: vec!["call_ok".into()],
                why: "   ".into(),
            },
            &history,
            None,
        )
        .expect_err("empty why must fail");
        assert!(no_why.contains("why"));
    }

    /// Instrumentation records early vs boundary trim mode, with-marks vs without-marks tokens
    /// & cost, and increments regret when a subsequent `log_read` overlaps a trimmed range.
    #[tokio::test]
    async fn instrumentation_records_early_vs_boundary_and_regret_reread() {
        let dir = crate::test_dir("context-marks-instr");
        let store = Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let sid = SessionId::new();
        store
            .create_session(sid, "anthropic/claude-opus-4-6", None, None, None)
            .await
            .unwrap();

        let boundary_metric = CallTrimMetric {
            call_id: "call_boundary_1".into(),
            session_id: sid.to_string(),
            tokens_with_marks: 40_000,
            tokens_without_marks: 55_000,
            cost_with_marks_nanos: estimate_cost_nanos(40_000, 1.5),
            cost_without_marks_nanos: estimate_cost_nanos(55_000, 1.5),
            trim_mode: TrimMode::Boundary,
            regret_reads: 0,
        };
        let early_metric = CallTrimMetric {
            call_id: "call_early_2".into(),
            session_id: sid.to_string(),
            tokens_with_marks: 30_000,
            tokens_without_marks: 70_000,
            cost_with_marks_nanos: estimate_cost_nanos(30_000, 1.5),
            cost_without_marks_nanos: estimate_cost_nanos(70_000, 1.5),
            trim_mode: TrimMode::EarlyPayback,
            regret_reads: 0,
        };
        store
            .record_call_trim_metric(&boundary_metric)
            .await
            .unwrap();
        store.record_call_trim_metric(&early_metric).await.unwrap();

        // Simulate a trimmed range [120, 140], then check non-overlapping vs overlapping log_read.
        let mut cm = ContextMarks::default();
        cm.trimmed_ranges.push(TrimmedRange {
            seq_from: 120,
            seq_to: 140,
            why: "old log".into(),
            mode: TrimMode::EarlyPayback,
        });
        assert!(
            !cm.record_log_read(10, Some(20)),
            "unrelated seq read is not regret"
        );
        assert!(
            cm.record_log_read(130, Some(135)),
            "reading inside trimmed range is regret"
        );
        assert_eq!(cm.pending_regret_reads, 1);

        store
            .increment_call_trim_regret("call_early_2")
            .await
            .unwrap();

        let rows = store.call_trim_metrics(sid).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].trim_mode, TrimMode::Boundary);
        assert!(rows[0].tokens_with_marks < rows[0].tokens_without_marks);
        assert!(rows[0].cost_with_marks_nanos < rows[0].cost_without_marks_nanos);
        assert_eq!(rows[0].regret_reads, 0);

        assert_eq!(rows[1].trim_mode, TrimMode::EarlyPayback);
        assert!(rows[1].tokens_with_marks < rows[1].tokens_without_marks);
        assert!(rows[1].cost_with_marks_nanos < rows[1].cost_without_marks_nanos);
        assert_eq!(rows[1].regret_reads, 1);
    }

    /// UTF-8 safety: stub truncation cuts multibyte emoji and CJK cleanly at the 80-char
    /// boundary without panicking or producing invalid UTF-8.
    #[test]
    fn utf8_multibyte_stub_truncation_emoji_and_cjk() {
        // 78 ASCII chars + 4-byte UTF-8 scalars straddling char 79/80/81.
        let emoji_edge = format!("{}𐍈𐌰𐌱𐌲", "a".repeat(78));
        let p1 = truncate_utf8_preview(&emoji_edge, STUB_PREVIEW_MAX_CHARS);
        assert_eq!(p1.chars().count(), STUB_PREVIEW_MAX_CHARS);
        assert!(p1.ends_with('…'));
        assert!(p1.contains('𐍈'));

        // Pure CJK string > 80 chars.
        let cjk = "日本語テスト漢字データ確認".repeat(10);
        let p2 = truncate_utf8_preview(&cjk, STUB_PREVIEW_MAX_CHARS);
        assert_eq!(p2.chars().count(), STUB_PREVIEW_MAX_CHARS);
        assert!(p2.ends_with('…'));

        // Full stub formatting with multibyte text + multibyte why.
        let stub = format_seq_stub(120, 140, &cjk, "古いログ𐌱確認済み");
        assert!(stub.starts_with("[trimmed seq 120-140: "));
        assert!(stub.contains("— why: 古いログ𐌱確認済み;"));
        assert!(stub.ends_with("log_read seq_from=120 seq_to=140 for full text]"));
        assert!(!stub.contains('\n'));

        let call_stub = format_call_stub("call_utf8", 55, &emoji_edge, "parsed 𐌰");
        assert!(call_stub.contains("log_read seq_from=55 seq_to=55 for full text]"));
        assert!(!call_stub.contains('\n'));
    }
}
