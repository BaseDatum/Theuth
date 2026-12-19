//! Context View & System Prompt Inspector — ports `components/context-view/*`:
//! - `model.ts` (segments, filtering, pagination, formatting, raw prompt parsing)
//! - `WindowBar.tsx` (stacked proportional token bar + cache/bill pills + legend)
//! - `BlockCard.tsx` (accent-railed block card with raw switch, pagination, copy, remove)
//! - `ContextViewBody.tsx` (`view_context`)
//! - `PromptViewBody.tsx` (`view_prompt`)
//!
//! Lane: `session-header`. Frozen seams: [`view_context`], [`view_prompt`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::session::{EntryKind, SessionSlice};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, SwitchProps, SwitchSize, badge,
    button_with, switch_with,
};
use crate::wire::methods::{GetPrompt, RemoveContext, SessionContextBreakdown, SessionContextView};
use crate::wire::types::{
    AgentContextTargetInput, ContextBlock, ContextBlockKind, ContextBlockMark, ContextBreakdown,
    ContextCacheState, ContextView,
};

// ---------------------------------------------------------------------------
// Constants & filter model (`context-view/model.ts`)
// ---------------------------------------------------------------------------

pub const PAGE_CHARS: usize = 12_000;
pub const COLLAPSE_CHARS: usize = 420;
pub const COLLAPSE_LINES: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContextFilter {
    #[default]
    All,
    System,
    Tools,
    Memory,
    Messages,
    ToolIo,
    Media,
    Marked,
}

impl ContextFilter {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::System,
        Self::Tools,
        Self::Memory,
        Self::Messages,
        Self::ToolIo,
        Self::Media,
        Self::Marked,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::System => "System",
            Self::Tools => "Tools",
            Self::Memory => "Memory",
            Self::Messages => "History",
            Self::ToolIo => "Tool I/O",
            Self::Media => "Attachments",
            Self::Marked => "Marked",
        }
    }

    pub fn matches(self, block: &ContextBlock) -> bool {
        match self {
            Self::All => true,
            Self::System => matches!(block.kind, ContextBlockKind::SystemSection),
            Self::Tools => matches!(block.kind, ContextBlockKind::Tools),
            Self::Memory => matches!(
                block.kind,
                ContextBlockKind::Summary
                    | ContextBlockKind::MemoryView
                    | ContextBlockKind::LogMarker
                    | ContextBlockKind::Ledger
                    | ContextBlockKind::Knowledge
            ),
            Self::Messages => matches!(
                block.kind,
                ContextBlockKind::User | ContextBlockKind::Assistant | ContextBlockKind::Note
            ),
            Self::ToolIo => matches!(
                block.kind,
                ContextBlockKind::ToolCall | ContextBlockKind::ToolResult
            ),
            Self::Media => matches!(block.kind, ContextBlockKind::Attachment),
            Self::Marked => block.mark.is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowSegment {
    pub filter: ContextFilter,
    pub label: &'static str,
    pub tokens: u64,
    pub share: f64,
}

/// Groups block token totals into proportional `WindowBar` segments (system, memory, tools, history,
/// tool I/O, attachments) matching `buildWindowSegments` in `context-view/model.ts`.
pub fn build_window_segments(view: &ContextView) -> Vec<WindowSegment> {
    let denom = (view.window_tokens.max(view.estimated_tokens).max(1)) as f64;
    let buckets = [
        (ContextFilter::System, "System"),
        (ContextFilter::Memory, "Memory"),
        (ContextFilter::Tools, "Tools"),
        (ContextFilter::Messages, "History"),
        (ContextFilter::ToolIo, "Tool I/O"),
        (ContextFilter::Media, "Attachments"),
    ];
    let mut out = Vec::with_capacity(buckets.len());
    for (filter, label) in buckets {
        let tokens: u64 = view
            .blocks
            .iter()
            .filter(|b| filter.matches(b))
            .map(|b| b.tokens)
            .sum();
        if tokens > 0 {
            out.push(WindowSegment {
                filter,
                label,
                tokens,
                share: (tokens as f64) / denom,
            });
        }
    }
    out
}

pub fn filter_blocks<'a>(
    blocks: &'a [ContextBlock],
    filter: ContextFilter,
    query: &str,
) -> Vec<&'a ContextBlock> {
    let q = query.trim().to_ascii_lowercase();
    blocks
        .iter()
        .filter(|b| filter.matches(b))
        .filter(|b| {
            if q.is_empty() {
                return true;
            }
            b.label.to_ascii_lowercase().contains(&q)
                || b.content.to_ascii_lowercase().contains(&q)
                || b.subtitle
                    .as_deref()
                    .map(|s| s.to_ascii_lowercase().contains(&q))
                    .unwrap_or(false)
                || b.section_id
                    .as_deref()
                    .map(|s| s.to_ascii_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .collect()
}

pub fn is_collapsible(text_body: &str) -> bool {
    text_body.chars().count() > COLLAPSE_CHARS || text_body.lines().count() > COLLAPSE_LINES
}

pub fn preview_text(text_body: &str) -> String {
    let lines: Vec<&str> = text_body.lines().take(5).collect();
    let joined = lines.join("\n");
    if joined.chars().count() > 360 {
        let truncated: String = joined.chars().take(360).collect();
        format!("{truncated}…")
    } else if text_body.lines().count() > 5 {
        format!("{joined}\n…")
    } else {
        joined
    }
}

/// Paginate long text cleanly along char boundaries.
pub fn paginate_text(body: &str, page: usize, show_all: bool) -> (String, usize, usize) {
    if show_all || body.chars().count() <= PAGE_CHARS {
        return (body.to_owned(), 0, 1);
    }
    let chars: Vec<char> = body.chars().collect();
    let total_pages = chars.len().div_ceil(PAGE_CHARS).max(1);
    let clamped = page.min(total_pages - 1);
    let start = clamped * PAGE_CHARS;
    let end = (start + PAGE_CHARS).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    (slice, clamped, total_pages)
}

pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", (n as f64) / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1}k", (n as f64) / 1_000.0)
    } else if n >= 1_000 {
        format!("{:.2}k", (n as f64) / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn format_bytes(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", (b as f64) / 1_048_576.0)
    } else if b >= 1_024 {
        format!("{:.1} KB", (b as f64) / 1_024.0)
    } else {
        format!("{b} B")
    }
}

pub fn format_share(share: f64) -> String {
    let pct = (share * 100.0).clamp(0.0, 999.0);
    if pct > 0.0 && pct < 0.1 {
        String::from("<0.1%")
    } else if pct < 10.0 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

pub fn format_entered_at(iso: Option<&str>) -> Option<String> {
    let raw = iso?.trim();
    if raw.is_empty() {
        return None;
    }
    // Extract concise HH:MM:SS or YYYY-MM-DD HH:MM from RFC3339 timestamp
    if let Some((date, rest)) = raw.split_once('T') {
        let time = rest
            .split(['.', 'Z', '+'])
            .next()
            .unwrap_or(rest);
        Some(format!("{date} {time}"))
    } else {
        Some(raw.to_owned())
    }
}

pub fn prompt_section_chip(section_id: Option<&str>) -> String {
    match section_id {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => String::from("system"),
    }
}

/// Parses a plain system prompt string into synthetic `ContextBlock` sections when `GetPrompt`
/// is used as fallback (mirrors `parseRawPromptToBlocks` in `context-view/model.ts`).
pub fn parse_raw_prompt_to_blocks(raw: &str, window_tokens: u64) -> Vec<ContextBlock> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let denom = window_tokens.max(1) as f64;
    let mut blocks = Vec::new();
    let mut current_title = String::from("System prompt");
    let mut current_lines: Vec<&str> = Vec::new();
    let mut idx = 0usize;

    let push_section = |blocks: &mut Vec<ContextBlock>, idx: &mut usize, title: &str, lines: &[&str]| {
        let body = lines.join("\n").trim().to_owned();
        if body.is_empty() {
            return;
        }
        let bytes = body.len() as u64;
        let tokens = (bytes / 4).max(1);
        blocks.push(ContextBlock {
            id: format!("prompt-sec-{}", *idx),
            kind: ContextBlockKind::SystemSection,
            label: title.to_owned(),
            subtitle: Some(format!("section #{}", *idx + 1)),
            section_id: Some(format!("section.{}", *idx)),
            group: None,
            seq: None,
            entered_at: None,
            bytes,
            tokens,
            flat_tokens: 0,
            window_share: (tokens as f64) / denom,
            cache: ContextCacheState::Cached,
            cache_note: Some(String::from("prompt prefix")),
            mark: None,
            mark_applied: false,
            mark_reason: None,
            content: body.clone(),
            raw: body,
            raw_is_json: false,
        });
        *idx += 1;
    };

    for line in raw.lines() {
        if let Some(heading) = line.strip_prefix("# ").or_else(|| line.strip_prefix("## ")) {
            push_section(&mut blocks, &mut idx, &current_title, &current_lines);
            current_title = heading.trim().to_owned();
            current_lines.clear();
        } else {
            current_lines.push(line);
        }
    }
    push_section(&mut blocks, &mut idx, &current_title, &current_lines);
    blocks
}

pub fn format_global_raw_context(view: &ContextView) -> String {
    let mut out = String::new();
    for (i, b) in view.blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&format!(
            "=== [{}] {} ({} tok, {}) ===\n",
            kind_label(b.kind),
            b.label,
            format_tokens(b.tokens),
            format_bytes(b.bytes)
        ));
        out.push_str(&b.raw);
    }
    out
}

// ---------------------------------------------------------------------------
// Local cache & RPC helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct ContextPanelState {
    filter: ContextFilter,
    global_raw: bool,
    prompt_raw: bool,
    expanded: BTreeSet<String>,
    raw_cards: BTreeSet<String>,
    pages: BTreeMap<String, usize>,
    show_all_cards: BTreeSet<String>,
    removing_seq: BTreeSet<i64>,
    selected_prompt_section: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct ContextCache {
    views: BTreeMap<String, ContextView>,
    breakdowns: BTreeMap<String, ContextBreakdown>,
    prompts: BTreeMap<String, String>,
    loading: BTreeSet<String>,
    fetched: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    ui: BTreeMap<String, ContextPanelState>,
}

fn cache() -> &'static Mutex<ContextCache> {
    static CACHE: OnceLock<Mutex<ContextCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ContextCache::default()))
}

fn with_cache<R>(f: impl FnOnce(&mut ContextCache) -> R) -> R {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn bump_ui(s: &mut State, tag: &str) {
    s.ui.toggle(format!("session-context/rev/{tag}"));
}

/// Fetch `session_context_view`, `session_context_breakdown`, and fallback `get_prompt`.
pub fn fetch_context(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.loading.contains(session_id) {
            return false;
        }
        if !force && c.fetched.contains(session_id) {
            return false;
        }
        c.loading.insert(session_id.to_owned());
        c.errors.remove(session_id);
        true
    });
    if !should_run {
        return;
    }

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc
        .call::<SessionContextView>((sid.clone(),), move |s, res, _tx| {
            with_cache(|c| {
                c.loading.remove(&sid_cb);
                c.fetched.insert(sid_cb.clone());
                match res {
                    Ok(view) => {
                        c.errors.remove(&sid_cb);
                        if !view.raw_system_prompt.is_empty() {
                            c.prompts
                                .insert(sid_cb.clone(), view.raw_system_prompt.clone());
                        }
                        c.views.insert(sid_cb.clone(), view);
                    }
                    Err(e) => {
                        c.errors.insert(sid_cb.clone(), e.message);
                    }
                }
            });
            bump_ui(s, "context-view");
        });

    let sid_bd = sid.clone();
    s.rpc
        .call::<SessionContextBreakdown>((sid.clone(),), move |s, res, _tx| {
            if let Ok(bd) = res {
                with_cache(|c| {
                    c.breakdowns.insert(sid_bd.clone(), bd);
                });
                bump_ui(s, "context-bd");
            }
        });

    let sid_p = sid.clone();
    s.rpc
        .call::<GetPrompt>((Some(sid),), move |s, res, _tx| {
            if let Ok(prompt) = res {
                if !prompt.is_empty() {
                    with_cache(|c| {
                        c.prompts.insert(sid_p.clone(), prompt);
                    });
                    bump_ui(s, "prompt");
                }
            }
        });
}

/// Seed a `ContextView` snapshot directly (used by headless scenes / tests).
pub fn seed_context(session_id: &str, view: ContextView) {
    with_cache(|c| {
        if !view.raw_system_prompt.is_empty() {
            c.prompts
                .insert(session_id.to_owned(), view.raw_system_prompt.clone());
        }
        c.views.insert(session_id.to_owned(), view);
        c.fetched.insert(session_id.to_owned());
        c.errors.remove(session_id);
    });
}

/// Build a faithful fallback `ContextView` from `SessionSlice` entries when RPC has not yet
/// populated live context data (e.g. headless scenes or offline preview).
fn synthesize_context_from_slice(session_id: &str, slice: Option<&SessionSlice>) -> ContextView {
    let window_tokens = 200_000u64;
    let model = slice
        .and_then(|sl| sl.model.clone())
        .unwrap_or_else(|| String::from("claude-sonnet-4-5"));
    let memory_mode = slice
        .and_then(|sl| sl.mode.clone())
        .unwrap_or_else(|| String::from("epochs"));

    let mut blocks = Vec::new();
    let sys_text = format!(
        "# Core System Prompt\nYou are Theuth, a calm and precise engineering assistant.\n\n## Runtime\nSession: {session_id}\nModel: {model}\nMemory mode: {memory_mode}"
    );
    let sys_bytes = sys_text.len() as u64;
    let sys_tokens = (sys_bytes / 4).max(120);
    blocks.push(ContextBlock {
        id: String::from("sys-core"),
        kind: ContextBlockKind::SystemSection,
        label: String::from("core.header"),
        subtitle: Some(String::from("System prompt prefix")),
        section_id: Some(String::from("core.header")),
        group: None,
        seq: None,
        entered_at: None,
        bytes: sys_bytes,
        tokens: sys_tokens,
        flat_tokens: 0,
        window_share: (sys_tokens as f64) / (window_tokens as f64),
        cache: ContextCacheState::Cached,
        cache_note: Some(String::from("cached prefix")),
        mark: Some(ContextBlockMark::Pin),
        mark_applied: false,
        mark_reason: Some(String::from("system prefix")),
        content: sys_text.clone(),
        raw: sys_text.clone(),
        raw_is_json: false,
    });

    if let Some(sl) = slice {
        for (idx, entry) in sl.entries.iter().enumerate() {
            if entry.removed {
                continue;
            }
            let (kind, label, body) = match &entry.kind {
                EntryKind::User { text: t, .. } => {
                    (ContextBlockKind::User, String::from("User"), t.clone())
                }
                EntryKind::Assistant { text: t, .. } => (
                    ContextBlockKind::Assistant,
                    String::from("Assistant"),
                    t.clone(),
                ),
                EntryKind::Tool {
                    name,
                    input,
                    output,
                    ..
                } => {
                    let body = match output {
                        Some(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
                        None => serde_json::to_string_pretty(input).unwrap_or_default(),
                    };
                    (ContextBlockKind::ToolResult, format!("Tool · {name}"), body)
                }
                EntryKind::Compacted { summary, .. } => (
                    ContextBlockKind::Summary,
                    String::from("Epoch summary"),
                    summary.clone().unwrap_or_else(|| String::from("Compacted context head")),
                ),
                _ => continue,
            };
            let bytes = body.len() as u64;
            let tokens = (bytes / 4).max(16);
            blocks.push(ContextBlock {
                id: format!("entry-{idx}"),
                kind,
                label,
                subtitle: entry.seq.map(|sq| format!("seq {sq}")),
                section_id: None,
                group: None,
                seq: entry.seq,
                entered_at: None,
                bytes,
                tokens,
                flat_tokens: 0,
                window_share: (tokens as f64) / (window_tokens as f64),
                cache: if idx + 2 < sl.entries.len() {
                    ContextCacheState::Cached
                } else {
                    ContextCacheState::Fresh
                },
                cache_note: None,
                mark: None,
                mark_applied: false,
                mark_reason: None,
                content: body.clone(),
                raw: body,
                raw_is_json: matches!(kind, ContextBlockKind::ToolCall | ContextBlockKind::ToolResult),
            });
        }
    }

    let estimated_tokens: u64 = blocks.iter().map(|b| b.tokens).sum();
    let cached_tokens: u64 = blocks
        .iter()
        .filter(|b| b.cache == ContextCacheState::Cached)
        .map(|b| b.tokens)
        .sum();
    let fresh_tokens = estimated_tokens.saturating_sub(cached_tokens);
    let total_bytes: u64 = blocks.iter().map(|b| b.bytes).sum();

    ContextView {
        blocks,
        bytes_per_token: 4.0,
        cache_warm: cached_tokens > 0,
        cached_tokens,
        estimated_tokens,
        external_harness: None,
        fresh_tokens,
        last_cache_read_tokens: None,
        last_input_tokens: None,
        live: slice.is_some(),
        memory_mode,
        model,
        raw_system_prompt: sys_text,
        session: session_id.to_owned(),
        total_bytes,
        transport: String::from("anthropic"),
        window_tokens,
    }
}

// ---------------------------------------------------------------------------
// Color & label helpers
// ---------------------------------------------------------------------------

fn kind_label(kind: ContextBlockKind) -> &'static str {
    match kind {
        ContextBlockKind::SystemSection => "System",
        ContextBlockKind::Tools => "Tools",
        ContextBlockKind::Summary => "Summary",
        ContextBlockKind::MemoryView => "Memory",
        ContextBlockKind::LogMarker => "Log",
        ContextBlockKind::Ledger => "Ledger",
        ContextBlockKind::Knowledge => "Knowledge",
        ContextBlockKind::User => "User",
        ContextBlockKind::Assistant => "Assistant",
        ContextBlockKind::ToolCall => "Tool call",
        ContextBlockKind::ToolResult => "Tool result",
        ContextBlockKind::Attachment => "Attachment",
        ContextBlockKind::Note => "Note",
    }
}

fn kind_color(t: &Tok, kind: ContextBlockKind) -> Color {
    match kind {
        ContextBlockKind::SystemSection => t.chart_3,
        ContextBlockKind::Tools => t.chart_2,
        ContextBlockKind::Summary
        | ContextBlockKind::MemoryView
        | ContextBlockKind::LogMarker
        | ContextBlockKind::Ledger
        | ContextBlockKind::Knowledge => t.chart_1,
        ContextBlockKind::User => t.chart_4,
        ContextBlockKind::Assistant => t.chart_5,
        ContextBlockKind::ToolCall | ContextBlockKind::ToolResult => t.chart_7,
        ContextBlockKind::Attachment => t.chart_8,
        ContextBlockKind::Note => t.chart_6,
    }
}

fn segment_color(t: &Tok, filter: ContextFilter) -> Color {
    match filter {
        ContextFilter::System => t.chart_3,
        ContextFilter::Memory => t.chart_1,
        ContextFilter::Tools => t.chart_2,
        ContextFilter::Messages => t.chart_4,
        ContextFilter::ToolIo => t.chart_7,
        ContextFilter::Media => t.chart_8,
        ContextFilter::Marked => t.status_warning_fg,
        ContextFilter::All => t.chart_6,
    }
}

// ---------------------------------------------------------------------------
// WindowBar (`components/context-view/WindowBar.tsx`)
// ---------------------------------------------------------------------------

pub fn view_window_bar(
    cx: &Cx<State>,
    session_id: &str,
    view: &ContextView,
    breakdown: Option<&ContextBreakdown>,
    active_filter: ContextFilter,
) -> El {
    let t = tok(cx);
    let segments = build_window_segments(view);
    let window = view.window_tokens.max(1);
    let used_share = (view.estimated_tokens as f64) / (window as f64);
    let free_tokens = view.window_tokens.saturating_sub(view.estimated_tokens);

    // Stacked proportional bar
    let mut bar = row()
        .key(format!("ctx-winbar/{session_id}/bar"))
        .w_full()
        .h(10.0)
        .radius(radius::FULL)
        .clip_rounded(radius::FULL)
        .fill(t.muted)
        .gap(1.0);

    for seg in &segments {
        let color = segment_color(t, seg.filter);
        let weight_f = (seg.tokens.max(1)) as f32;
        let dimmed = active_filter != ContextFilter::All && active_filter != seg.filter;
        let seg_fill = if dimmed { color.alpha(0.3) } else { color };
        bar = bar.child(
            el()
                .key(format!("ctx-winbar/{session_id}/seg/{}", seg.label))
                .grow(weight_f)
                .h_full()
                .fill(seg_fill),
        );
    }
    if free_tokens > 0 {
        bar = bar.child(
            el()
                .key(format!("ctx-winbar/{session_id}/seg/free"))
                .grow(free_tokens as f32)
                .h_full()
                .fill(t.muted),
        );
    }

    // Header metric row
    let mut meta_pills = row().flex_wrap().items_center().gap(6.0);
    meta_pills = meta_pills.child(
        text(format!(
            "{} / {} tok ({})",
            format_tokens(view.estimated_tokens),
            format_tokens(view.window_tokens),
            format_share(used_share)
        ))
        .font(text_xs_mono(weight::MEDIUM))
        .color(t.foreground),
    );
    meta_pills = meta_pills.child(
        text(format!("· {}", format_bytes(view.total_bytes)))
            .font(text_xs_mono(weight::NORMAL))
            .color(t.muted_foreground),
    );
    if view.cached_tokens > 0 {
        meta_pills = meta_pills.child(pill_chip(
            format!("{} cached", format_tokens(view.cached_tokens)),
            t.status_success_bg,
            t.status_success_fg,
        ));
    }
    if view.fresh_tokens > 0 {
        meta_pills = meta_pills.child(pill_chip(
            format!("{} fresh", format_tokens(view.fresh_tokens)),
            t.status_info_bg,
            t.status_info_fg,
        ));
    }
    if let Some(billed) = view.last_input_tokens {
        let label = match view.last_cache_read_tokens {
            Some(cr) if cr > 0 => format!(
                "Last bill: {} ({} cache)",
                format_tokens(billed as u64),
                format_tokens(cr as u64)
            ),
            _ => format!("Last bill: {}", format_tokens(billed as u64)),
        };
        meta_pills = meta_pills.child(pill_chip(label, t.muted, t.muted_foreground));
    } else if let Some(bd) = breakdown {
        if let Some(cal) = bd.calibration {
            meta_pills = meta_pills.child(pill_chip(
                format!("×{cal:.2} cal"),
                t.muted,
                t.muted_foreground,
            ));
        }
    }

    // Interactive legend
    let mut legend = row().flex_wrap().items_center().gap(10.0);
    for seg in &segments {
        let color = segment_color(t, seg.filter);
        let selected = active_filter == seg.filter;
        let sid = session_id.to_owned();
        let target_filter = if selected {
            ContextFilter::All
        } else {
            seg.filter
        };
        legend = legend.child(
            row()
                .key(format!("ctx-winbar/{session_id}/legend/{}", seg.label))
                .role("button")
                .items_center()
                .gap(5.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(if selected {
                    color.alpha(0.16)
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.accent.alpha(0.6))
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.ui.entry(sid.clone()).or_default().filter = target_filter;
                    });
                    bump_ui(s, "filter");
                })
                .child(el().size(8.0, 8.0).radius(999.0).fill(color))
                .child(
                    text(seg.label)
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    text(format!(
                        "{} ({})",
                        format_tokens(seg.tokens),
                        format_share(seg.share)
                    ))
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.muted_foreground),
                ),
        );
    }
    if free_tokens > 0 {
        legend = legend.child(
            row()
                .key(format!("ctx-winbar/{session_id}/legend/free"))
                .items_center()
                .gap(5.0)
                .px(4.0)
                .py(2.0)
                .child(
                    el().size(8.0, 8.0)
                        .radius(999.0)
                        .fill(t.muted_foreground.alpha(0.35)),
                )
                .child(
                    text(format!("Free {}", format_tokens(free_tokens)))
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    }

    col()
        .key(format!("ctx-winbar/{session_id}"))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(t.radius_lg)
        .fill(t.card)
        .border(1.0, t.border)
        .child(meta_pills)
        .child(bar)
        .child(legend)
}

// ---------------------------------------------------------------------------
// BlockCard (`components/context-view/BlockCard.tsx`)
// ---------------------------------------------------------------------------

pub fn view_block_card(
    cx: &Cx<State>,
    session_id: &str,
    block: &ContextBlock,
    global_raw: bool,
    allow_remove: bool,
) -> El {
    let t = tok(cx);
    let accent = kind_color(t, block.kind);
    let (expanded, card_raw, page, show_all, removing) = with_cache(|c| {
        let ui = c.ui.get(session_id);
        let expanded = ui
            .map(|u| u.expanded.contains(&block.id))
            .unwrap_or(false);
        let card_raw = global_raw
            || ui
                .map(|u| u.raw_cards.contains(&block.id))
                .unwrap_or(false);
        let page = ui
            .and_then(|u| u.pages.get(&block.id).copied())
            .unwrap_or(0);
        let show_all = ui
            .map(|u| u.show_all_cards.contains(&block.id))
            .unwrap_or(false);
        let removing = block
            .seq
            .and_then(|sq| ui.map(|u| u.removing_seq.contains(&sq)))
            .unwrap_or(false);
        (expanded, card_raw, page, show_all, removing)
    });

    let body_source = if card_raw { &block.raw } else { &block.content };
    let collapsible = is_collapsible(body_source);
    let is_open = expanded || !collapsible;

    // Header bar
    let sid_toggle = session_id.to_owned();
    let bid_toggle = block.id.clone();
    let mut header_left = row()
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .cursor(if collapsible {
            Cursor::Pointer
        } else {
            Cursor::Default
        });

    if collapsible {
        header_left = header_left
            .role("button")
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                with_cache(|c| {
                    let ui = c.ui.entry(sid_toggle.clone()).or_default();
                    if !ui.expanded.remove(&bid_toggle) {
                        ui.expanded.insert(bid_toggle.clone());
                    }
                });
                bump_ui(s, "card-toggle");
            })
            .child(if expanded {
                icons::chevron_down(14.0, t.muted_foreground)
            } else {
                icons::chevron_right(14.0, t.muted_foreground)
            });
    }

    header_left = header_left
        .child(pill_chip(
            kind_label(block.kind).to_owned(),
            accent.alpha(0.16),
            accent,
        ))
        .child(
            text(&block.label)
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(mark) = block.mark {
        let (mlabel, mbg, mfg) = match mark {
            ContextBlockMark::Pin => ("Pinned", t.status_info_bg, t.status_info_fg),
            ContextBlockMark::Trim => (
                if block.mark_applied {
                    "Trimmed"
                } else {
                    "Trim queued"
                },
                t.status_warning_bg,
                t.status_warning_fg,
            ),
        };
        header_left = header_left.child(pill_chip(mlabel.to_owned(), mbg, mfg));
    }

    let (cache_label, cache_bg, cache_fg) = match block.cache {
        ContextCacheState::Cached => ("cached", t.status_success_bg, t.status_success_fg),
        ContextCacheState::Fresh => ("fresh", t.status_info_bg, t.status_info_fg),
    };

    let sid_raw = session_id.to_owned();
    let bid_raw = block.id.clone();
    let raw_switch = row()
        .items_center()
        .gap(4.0)
        .child(
            text("Raw")
                .font(text_px(10.0, 14.0, weight::MEDIUM))
                .color(t.muted_foreground),
        )
        .child(
            switch_with(
                cx,
                format!("ctx-card/{session_id}/{}/raw", block.id),
                card_raw,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .a11y_label("Toggle raw block view"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                with_cache(|c| {
                    let ui = c.ui.entry(sid_raw.clone()).or_default();
                    if !ui.raw_cards.remove(&bid_raw) {
                        ui.raw_cards.insert(bid_raw.clone());
                    }
                });
                bump_ui(s, "card-raw");
            }),
        );

    let copy_payload = body_source.to_owned();
    let copy_btn = button_with(
        cx,
        icons::copy(12.0, t.muted_foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("ctx-card/{session_id}/{}/copy", block.id))
            .a11y_label("Copy block text"),
    )
    .on_press(move |_s: &mut State, tx: &mut Tx| {
        tx.copy(copy_payload.clone());
    });

    let mut header_right = row()
        .items_center()
        .gap(6.0)
        .child(pill_chip(cache_label.to_owned(), cache_bg, cache_fg))
        .child(
            text(format!(
                "{} tok · {}",
                format_tokens(block.tokens),
                format_share(block.window_share)
            ))
            .font(text_px(11.0, 15.0, weight::NORMAL))
            .color(t.muted_foreground),
        )
        .child(raw_switch)
        .child(copy_btn);

    // Remove-from-context button for persisted conversation rows (`seq: Some(...)`)
    if allow_remove {
        if let Some(seq) = block.seq {
            let sid_rm = session_id.to_owned();
            header_right = header_right.child(
                button_with(
                    cx,
                    icons::trash_2(12.0, t.destructive),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("ctx-card/{session_id}/{}/remove", block.id))
                        .disabled(removing)
                        .a11y_label("Remove block from context"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.ui.entry(sid_rm.clone())
                            .or_default()
                            .removing_seq
                            .insert(seq);
                    });
                    let sid_cb = sid_rm.clone();
                    s.rpc.call::<RemoveContext>(
                        (
                            sid_rm.clone(),
                            String::new(),
                            vec![AgentContextTargetInput::Message { seq }],
                        ),
                        move |s, res, _tx| {
                            with_cache(|c| {
                                if let Some(ui) = c.ui.get_mut(&sid_cb) {
                                    ui.removing_seq.remove(&seq);
                                }
                                if res.is_ok() {
                                    if let Some(v) = c.views.get_mut(&sid_cb) {
                                        v.blocks.retain(|b| b.seq != Some(seq));
                                    }
                                }
                            });
                            if res.is_ok() {
                                fetch_context(s, &sid_cb, true);
                            }
                            bump_ui(s, "remove-ctx");
                        },
                    );
                }),
            );
        }
    }

    // Secondary metadata line
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(sub) = block.subtitle.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(sub.to_owned());
    }
    if let Some(sec) = block.section_id.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(format!("section:{sec}"));
    }
    if let Some(grp) = block.group.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(format!("group:{grp}"));
    }
    meta_parts.push(format_bytes(block.bytes));
    if block.flat_tokens > 0 {
        meta_parts.push(format!("+{} media tok", format_tokens(block.flat_tokens)));
    }
    if let Some(at) = format_entered_at(block.entered_at.as_deref()) {
        meta_parts.push(at);
    }
    if let Some(note) = block.cache_note.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(note.to_owned());
    }

    // Body content (preview vs paginated)
    let mut card_body = col().w_full().min_w(0.0).gap(6.0);
    let use_mono = card_raw || block.raw_is_json;
    let body_font = if use_mono {
        text_xs_mono(weight::NORMAL)
    } else {
        text_xs(weight::NORMAL)
    };

    if !is_open {
        card_body = card_body.child(
            text(preview_text(body_source))
                .font(body_font)
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
    } else {
        let (page_text, cur_page, total_pages) = paginate_text(body_source, page, show_all);
        card_body = card_body.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .radius(t.radius_sm)
                .fill(t.muted.alpha(0.35))
                .child(
                    text(page_text)
                        .font(body_font)
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                ),
        );

        if total_pages > 1 || show_all {
            let sid_prev = session_id.to_owned();
            let bid_prev = block.id.clone();
            let sid_next = session_id.to_owned();
            let bid_next = block.id.clone();
            let sid_all = session_id.to_owned();
            let bid_all = block.id.clone();

            let mut pager = row().items_center().justify_between().w_full().gap(8.0);
            if !show_all {
                pager = pager.child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .child(
                            button_with(
                                cx,
                                "Prev",
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                    .key(format!("ctx-card/{session_id}/{}/prev", block.id))
                                    .disabled(cur_page == 0),
                            )
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                with_cache(|c| {
                                    let entry = c
                                        .ui
                                        .entry(sid_prev.clone())
                                        .or_default()
                                        .pages
                                        .entry(bid_prev.clone())
                                        .or_insert(0);
                                    *entry = entry.saturating_sub(1);
                                });
                                bump_ui(s, "page");
                            }),
                        )
                        .child(
                            text(format!("Page {} / {total_pages}", cur_page + 1))
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.muted_foreground),
                        )
                        .child(
                            button_with(
                                cx,
                                "Next",
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                    .key(format!("ctx-card/{session_id}/{}/next", block.id))
                                    .disabled(cur_page + 1 >= total_pages),
                            )
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                with_cache(|c| {
                                    let entry = c
                                        .ui
                                        .entry(sid_next.clone())
                                        .or_default()
                                        .pages
                                        .entry(bid_next.clone())
                                        .or_insert(0);
                                    *entry = (*entry + 1).min(total_pages.saturating_sub(1));
                                });
                                bump_ui(s, "page");
                            }),
                        ),
                );
            } else {
                pager = pager.child(
                    text("Showing full block")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground),
                );
            }

            pager = pager.child(
                button_with(
                    cx,
                    if show_all { "Paginate" } else { "Show all" },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("ctx-card/{session_id}/{}/all", block.id)),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        let ui = c.ui.entry(sid_all.clone()).or_default();
                        if !ui.show_all_cards.remove(&bid_all) {
                            ui.show_all_cards.insert(bid_all.clone());
                        }
                    });
                    bump_ui(s, "page-all");
                }),
            );
            card_body = card_body.child(pager);
        }
    }

    // Card frame with 3 px left accent rail
    row()
        .key(format!("ctx-card/{session_id}/{}", block.id))
        .w_full()
        .min_w(0.0)
        .radius(t.radius_md)
        .clip_rounded(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(el().w(3.0).h_full().fill(accent))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .padding(10.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .child(header_left)
                        .child(header_right),
                )
                .child(
                    text(meta_parts.join(" · "))
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground)
                        .w_full()
                        .truncate(),
                )
                .child(card_body),
        )
}

// ---------------------------------------------------------------------------
// Frozen seam 1: `view_context` (`ContextViewBody.tsx`)
// ---------------------------------------------------------------------------

pub fn view_context(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let slice = s.session.slices.get(session_id);
    let (cached_view, breakdown, loading, err, panel_state) = with_cache(|c| {
        (
            c.views.get(session_id).cloned(),
            c.breakdowns.get(session_id).cloned(),
            c.loading.contains(session_id),
            c.errors.get(session_id).cloned(),
            c.ui.get(session_id).cloned().unwrap_or_default(),
        )
    });

    let view = cached_view.unwrap_or_else(|| synthesize_context_from_slice(session_id, slice));
    let filtered = filter_blocks(&view.blocks, panel_state.filter, "");

    // Top controls bar: Refresh, Raw switch, Expand/Collapse all, Copy all
    let sid_ref = session_id.to_owned();
    let refresh_btn = button_with(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(icons::refresh_cw(12.0, t.foreground))
            .child(text(if loading { "Loading…" } else { "Refresh" }).font(text_xs(weight::MEDIUM))),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("ctx-view/{session_id}/refresh"))
            .disabled(loading),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_context(s, &sid_ref, true);
    });

    let sid_expand = session_id.to_owned();
    let all_ids: Vec<String> = filtered.iter().map(|b| b.id.clone()).collect();
    let any_collapsed = all_ids
        .iter()
        .any(|id| !panel_state.expanded.contains(id));
    let expand_btn = button_with(
        cx,
        if any_collapsed {
            "Expand all"
        } else {
            "Collapse all"
        },
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("ctx-view/{session_id}/expand-all")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            let ui = c.ui.entry(sid_expand.clone()).or_default();
            if any_collapsed {
                for id in &all_ids {
                    ui.expanded.insert(id.clone());
                }
            } else {
                ui.expanded.clear();
            }
        });
        bump_ui(s, "expand-all");
    });

    let sid_raw = session_id.to_owned();
    let global_raw_toggle = row()
        .items_center()
        .gap(5.0)
        .child(
            text("Raw")
                .font(text_xs(weight::MEDIUM))
                .color(t.muted_foreground),
        )
        .child(
            switch_with(
                cx,
                format!("ctx-view/{session_id}/global-raw"),
                panel_state.global_raw,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .a11y_label("Show all blocks raw"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                with_cache(|c| {
                    let ui = c.ui.entry(sid_raw.clone()).or_default();
                    ui.global_raw = !ui.global_raw;
                });
                bump_ui(s, "global-raw");
            }),
        );

    let copy_all_str = format_global_raw_context(&view);
    let copy_all_btn = button_with(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(icons::copy(12.0, t.foreground))
            .child(text("Copy all").font(text_xs(weight::MEDIUM))),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("ctx-view/{session_id}/copy-all")),
    )
    .on_press(move |_s: &mut State, tx: &mut Tx| {
        tx.copy(copy_all_str.clone());
    });

    let toolbar = row()
        .key(format!("ctx-view/{session_id}/toolbar"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(badge(cx, view.model.clone(), BadgeVariant::Secondary))
                .child(badge(cx, view.memory_mode.clone(), BadgeVariant::Outline))
                .child(
                    text(format!("{} blocks", filtered.len()))
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(global_raw_toggle)
                .child(expand_btn)
                .child(copy_all_btn)
                .child(refresh_btn),
        );

    // Filter pill bar
    let mut filter_bar = row()
        .key(format!("ctx-view/{session_id}/filters"))
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(4.0);
    for f in ContextFilter::ALL {
        let count = view.blocks.iter().filter(|b| f.matches(b)).count();
        if f != ContextFilter::All && count == 0 {
            continue;
        }
        let active = panel_state.filter == f;
        let sid_f = session_id.to_owned();
        filter_bar = filter_bar.child(
            row()
                .key(format!("ctx-view/{session_id}/filter/{}", f.label()))
                .role("button")
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::FULL)
                .fill(if active { t.primary } else { t.muted.alpha(0.6) })
                .hover(if active {
                    t.primary.alpha(0.9)
                } else {
                    t.accent
                })
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.ui.entry(sid_f.clone()).or_default().filter = f;
                    });
                    bump_ui(s, "filter");
                })
                .child(
                    text(format!("{} ({count})", f.label()))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(if active {
                            t.primary_foreground
                        } else {
                            t.foreground
                        }),
                ),
        );
    }

    // Main scroll list
    let mut list = col()
        .key(format!("ctx-view/{session_id}/list"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if let Some(harness) = view.external_harness.as_deref() {
        list = list.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(t.radius_md)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .child(icons::info(14.0, t.status_info_fg))
                .child(
                    text(format!(
                        "Context window is managed externally by {harness}. Shown blocks reflect stored history."
                    ))
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_info_fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
                ),
        );
    }

    if let Some(e) = err {
        list = list.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(t.radius_md)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::triangle_alert(14.0, t.status_danger_fg))
                .child(
                    text(e)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if filtered.is_empty() {
        list = list.child(
            col()
                .w_full()
                .py(24.0)
                .items_center()
                .gap(6.0)
                .child(
                    text("No context blocks match the current filter.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    } else {
        for block in filtered {
            list = list.child(view_block_card(
                cx,
                session_id,
                block,
                panel_state.global_raw,
                true,
            ));
        }
    }

    col()
        .key(format!("ctx-view/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(toolbar)
        .child(view_window_bar(
            cx,
            session_id,
            &view,
            breakdown.as_ref(),
            panel_state.filter,
        ))
        .child(filter_bar)
        .child(list)
}

// ---------------------------------------------------------------------------
// Frozen seam 2: `view_prompt` (`PromptViewBody.tsx`)
// ---------------------------------------------------------------------------

pub fn view_prompt(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let slice = s.session.slices.get(session_id);
    let (cached_view, cached_prompt, loading, panel_state) = with_cache(|c| {
        (
            c.views.get(session_id).cloned(),
            c.prompts.get(session_id).cloned(),
            c.loading.contains(session_id),
            c.ui.get(session_id).cloned().unwrap_or_default(),
        )
    });

    let view = cached_view.unwrap_or_else(|| synthesize_context_from_slice(session_id, slice));
    let raw_prompt = cached_prompt
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| view.raw_system_prompt.clone());

    let mut system_blocks: Vec<ContextBlock> = view
        .blocks
        .iter()
        .filter(|b| b.kind == ContextBlockKind::SystemSection)
        .cloned()
        .collect();
    if system_blocks.is_empty() && !raw_prompt.is_empty() {
        system_blocks = parse_raw_prompt_to_blocks(&raw_prompt, view.window_tokens);
    }

    let total_tokens: u64 = system_blocks.iter().map(|b| b.tokens).sum();
    let total_bytes: u64 = raw_prompt.len() as u64;

    // Toolbar
    let sid_raw = session_id.to_owned();
    let raw_toggle = row()
        .items_center()
        .gap(5.0)
        .child(
            text("Raw prompt")
                .font(text_xs(weight::MEDIUM))
                .color(t.muted_foreground),
        )
        .child(
            switch_with(
                cx,
                format!("prompt-view/{session_id}/raw"),
                panel_state.prompt_raw,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .a11y_label("Toggle raw system prompt"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                with_cache(|c| {
                    let ui = c.ui.entry(sid_raw.clone()).or_default();
                    ui.prompt_raw = !ui.prompt_raw;
                });
                bump_ui(s, "prompt-raw");
            }),
        );

    let copy_str = raw_prompt.clone();
    let copy_btn = button_with(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(icons::copy(12.0, t.foreground))
            .child(text("Copy prompt").font(text_xs(weight::MEDIUM))),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("prompt-view/{session_id}/copy")),
    )
    .on_press(move |_s: &mut State, tx: &mut Tx| {
        tx.copy(copy_str.clone());
    });

    let sid_ref = session_id.to_owned();
    let refresh_btn = button_with(
        cx,
        icons::refresh_cw(12.0, t.muted_foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("prompt-view/{session_id}/refresh"))
            .disabled(loading)
            .a11y_label("Refresh system prompt"),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_context(s, &sid_ref, true);
    });

    let header = row()
        .key(format!("prompt-view/{session_id}/header"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::scroll_text(14.0, t.chart_3))
                .child(
                    text("System prompt")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(pill_chip(
                    format!("{} tok · {}", format_tokens(total_tokens), format_bytes(total_bytes)),
                    t.muted,
                    t.muted_foreground,
                )),
        )
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(raw_toggle)
                .child(copy_btn)
                .child(refresh_btn),
        );

    // Section filter chips when in structured mode
    let mut chips = row()
        .key(format!("prompt-view/{session_id}/chips"))
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(4.0);
    if !panel_state.prompt_raw && system_blocks.len() > 1 {
        let all_active = panel_state.selected_prompt_section.is_none();
        let sid_all = session_id.to_owned();
        chips = chips.child(section_pill(
            format!("prompt-view/{session_id}/sec/all"),
            format!("All sections ({})", system_blocks.len()),
            all_active,
            t,
            move |s, _tx| {
                with_cache(|c| {
                    c.ui.entry(sid_all.clone())
                        .or_default()
                        .selected_prompt_section = None;
                });
                bump_ui(s, "prompt-sec");
            },
        ));
        for blk in &system_blocks {
            let chip = prompt_section_chip(blk.section_id.as_deref());
            let active = panel_state.selected_prompt_section.as_deref() == Some(blk.id.as_str());
            let sid_s = session_id.to_owned();
            let bid = blk.id.clone();
            chips = chips.child(section_pill(
                format!("prompt-view/{session_id}/sec/{}", blk.id),
                format!("{chip} ({})", format_tokens(blk.tokens)),
                active,
                t,
                move |s, _tx| {
                    with_cache(|c| {
                        c.ui.entry(sid_s.clone())
                            .or_default()
                            .selected_prompt_section = Some(bid.clone());
                    });
                    bump_ui(s, "prompt-sec");
                },
            ));
        }
    }

    // Body: syntax-highlighted raw prompt OR structured section cards
    let mut body = col()
        .key(format!("prompt-view/{session_id}/body"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if panel_state.prompt_raw || system_blocks.is_empty() {
        body = body.child(view_highlighted_prompt(cx, session_id, &raw_prompt));
    } else {
        for blk in &system_blocks {
            if let Some(sel) = panel_state.selected_prompt_section.as_deref() {
                if blk.id != sel {
                    continue;
                }
            }
            body = body.child(view_block_card(cx, session_id, blk, false, false));
        }
    }

    col()
        .key(format!("prompt-view/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(header)
        .child(chips)
        .child(body)
}

/// Line-numbered monospace system prompt view with lightweight markdown/XML syntax coloring
/// using theuth's `Tok` chart & accent tokens.
fn view_highlighted_prompt(cx: &Cx<State>, session_id: &str, prompt: &str) -> El {
    let t = tok(cx);
    if prompt.trim().is_empty() {
        return col()
            .w_full()
            .py(24.0)
            .items_center()
            .child(
                text("System prompt is empty or has not loaded yet.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground),
            );
    }

    let mut code = col()
        .key(format!("prompt-code/{session_id}"))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(2.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border);

    // Cap line rows for responsiveness on huge prompts while keeping full content via final chunk
    let lines: Vec<&str> = prompt.lines().collect();
    let max_lines = 400usize;
    for (idx, line) in lines.iter().take(max_lines).enumerate() {
        let trimmed = line.trim_start();
        let line_color = if trimmed.starts_with('#') {
            t.chart_3
        } else if trimmed.starts_with('<') && trimmed.ends_with('>') {
            t.chart_1
        } else if trimmed.starts_with("```") {
            t.chart_2
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            t.chart_4
        } else {
            t.foreground
        };
        let line_weight = if trimmed.starts_with('#') {
            weight::SEMIBOLD
        } else {
            weight::NORMAL
        };

        code = code.child(
            row()
                .key(format!("prompt-code/{session_id}/l/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(10.0)
                .child(
                    text(format!("{:>4}", idx + 1))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.muted_foreground.alpha(0.55)),
                )
                .child(
                    text(if line.is_empty() { " " } else { *line })
                        .font(text_xs_mono(line_weight))
                        .color(line_color)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if lines.len() > max_lines {
        code = code.child(
            text(format!(
                "… {} more lines (use Copy prompt to copy full text)",
                lines.len() - max_lines
            ))
            .font(text_px(11.0, 15.0, weight::NORMAL))
            .color(t.muted_foreground)
            .pt(6.0),
        );
    }

    code
}

// ---------------------------------------------------------------------------
// Small UI helpers
// ---------------------------------------------------------------------------

fn pill_chip(label: String, bg: Color, fg: Color) -> El {
    row()
        .items_center()
        .px(6.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(bg)
        .child(text(label).font(text_px(10.0, 14.0, weight::MEDIUM)).color(fg))
}

fn section_pill(
    key: String,
    label: String,
    active: bool,
    t: &Tok,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .items_center()
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(if active { t.primary } else { t.muted.alpha(0.6) })
        .hover(if active {
            t.primary.alpha(0.9)
        } else {
            t.accent
        })
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(
            text(label)
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(if active {
                    t.primary_foreground
                } else {
                    t.foreground
                }),
        )
}
