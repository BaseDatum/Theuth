//! Notebook RPC store, event reducer, pure layout/context/citation helpers, and mutations.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/notebooks/useNotebooks.ts`
//! - `crates/desktop/ui/src/components/notebooks/useNotebook.ts`
//! - `crates/desktop/ui/src/components/notebooks/NotebookContext.ts`
//! - `crates/desktop/ui/src/components/notebooks/notebook-pane.ts`
//! - `crates/desktop/ui/src/lib/notebook-columns.ts`
//! - `crates/desktop/ui/src/lib/notebook-context.ts`
//! - `crates/desktop/ui/src/lib/ask-rpc.ts`
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::composer::send::new_client_id;
use crate::composer_meta::money::{ago, now_ms};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::pickers::defaults::{Lens, MAIN_ID, active_space_default_project};
use crate::panes::{PopoutTarget, TileKind, lib_popout, lib_tiles};
use crate::sidebar::workspaces::active_lens;
use crate::status::{NoticeItem, NoticeKind};
use crate::viewers::notebooks::{AskRunState, RememberedContext};
use crate::wire;
use crate::wire::methods::{
    Cancel, CreateSession, DocCreate, DocList, DocMarkdown, DocRename, EndlessSettingsGet,
    GetArtifact, NbSearch, NotebookAsk, NotebookAskList, NotebookChats, NotebookContextClear,
    NotebookContextEstimate, NotebookContextSet, NotebookContextSetAll, NotebookCreate,
    NotebookDelete, NotebookDeletePreview, NotebookGet, NotebookItemAdd, NotebookItemRemove,
    NotebookItemsList, NotebookList, NotebookOverviewRun, NotebookOverviews, NotebookUpdate,
    RenameSession, SendInput, SessionSetNotebook, SourceList, Steer,
};
use crate::wire::types::{
    AgentSource, AskBranch, AskEvent, AskHit, ContextEstimate, ContextItem2, ContextLevel,
    ContextStatus, CreateSessionOptions, DocKind, DocSummary, ItemKind, MemoryMode, NbSearchArgs,
    Notebook, NotebookItem, Overview, OverviewKind, OverviewStatus, Retention, SourceEvent,
    SourceStatus,
};

// ---------------------------------------------------------------------------
// Layout & dial constants (`lib/notebook-columns.ts`, `NotebookPage.tsx`)
// ---------------------------------------------------------------------------

pub const SIDE_PX: f32 = 320.0;
pub const RAIL_PX: f32 = 12.0;
pub const NOTES_MIN_PX: f32 = 280.0;
pub const CHAT_MIN_PX: f32 = 360.0;
pub const NOTES_MAX_RATIO: f32 = 0.6;
/// Widens the notes pane once when a note is opened into a narrow pane (157 D7).
pub const NOTE_OPEN_PX: f32 = 480.0;
pub const PX_STEP: f32 = 16.0;

pub const CONTEXT_LEVELS: [ContextLevel; 4] = [
    ContextLevel::Off,
    ContextLevel::Mention,
    ContextLevel::Summary,
    ContextLevel::Full,
];

pub fn context_level_label(level: ContextLevel) -> &'static str {
    match level {
        ContextLevel::Off => "off",
        ContextLevel::Mention => "mention",
        ContextLevel::Summary => "summary",
        ContextLevel::Full => "full",
    }
}

pub fn overview_label(kind: OverviewKind) -> &'static str {
    match kind {
        OverviewKind::Briefing => "Briefing",
        OverviewKind::Faq => "FAQ",
        OverviewKind::Timeline => "Timeline",
        OverviewKind::MindMap => "Mind map",
        OverviewKind::Audio => "Audio overview",
    }
}

pub const ALL_OVERVIEW_KINDS: [OverviewKind; 5] = [
    OverviewKind::Briefing,
    OverviewKind::Faq,
    OverviewKind::Timeline,
    OverviewKind::MindMap,
    OverviewKind::Audio,
];

/// Script artifact name for audio overviews (listed under the player, not as a row of its own).
pub const OVERVIEW_SCRIPT_NAME: &str = "overview-script.md";

// ---------------------------------------------------------------------------
// Pure helpers (ported verbatim from TS modules)
// ---------------------------------------------------------------------------

/// Clamp notes pane width between `NOTES_MIN_PX` and `min(60% of page_width, page_width - sources_width - CHAT_MIN_PX)`.
pub fn clamp_notes_width(px: f32, page_width: f32, sources_width: f32) -> f32 {
    let max_w = (page_width * NOTES_MAX_RATIO)
        .floor()
        .min(page_width - sources_width - CHAT_MIN_PX);
    px.min(max_w).max(NOTES_MIN_PX).round()
}

/// What the notebook's right-hand column shows (`notebook-pane.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneMode {
    List,
    Note(String),
}

pub fn pane_mode(
    note: Option<&str>,
    members: Option<&[String]>,
    fresh: Option<&str>,
) -> PaneMode {
    let Some(id) = note.filter(|s| !s.is_empty()) else {
        return PaneMode::List;
    };
    if fresh == Some(id) || members.is_none() || members.is_some_and(|m| m.iter().any(|x| x == id))
    {
        PaneMode::Note(id.to_owned())
    } else {
        PaneMode::List
    }
}

/// First non-empty non-heading line of a markdown body (`useNotebook.ts` `firstLine`).
pub fn first_line(markdown: Option<&str>) -> String {
    let Some(md) = markdown else {
        return String::new();
    };
    for raw in md.lines() {
        let trimmed_start = raw.trim_start();
        if trimmed_start.starts_with('#')
            && trimmed_start
                .trim_start_matches('#')
                .starts_with(char::is_whitespace)
        {
            continue;
        }
        let cleaned = raw
            .trim_start_matches(|c| matches!(c, '*' | '_' | '>' | '`'))
            .trim_end_matches(|c| matches!(c, '*' | '_' | '`'))
            .trim();
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    String::new()
}

/// Format token count (`12.4k`, `940`, `40k`) (`lib/notebook-context.ts`).
pub fn fmt_tokens(n: u32) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        let s = format!("{:.1}", f64::from(n) / 1000.0);
        format!("{}k", s.strip_suffix(".0").unwrap_or(&s))
    }
}

/// `4 sources (2 summary · 1 full · 1 mention)` (`lib/notebook-context.ts` `kindWords`).
pub fn kind_words(items: &[ContextItem2], kind: ItemKind, word: &str) -> Option<String> {
    let on: Vec<&ContextItem2> = items
        .iter()
        .filter(|i| i.kind == kind && i.level != ContextLevel::Off)
        .collect();
    if on.is_empty() {
        return None;
    }
    let levels = [
        (ContextLevel::Summary, "summary"),
        (ContextLevel::Full, "full"),
        (ContextLevel::Mention, "mention"),
    ];
    let counts: Vec<(usize, &str)> = levels
        .iter()
        .filter_map(|(lvl, lbl)| {
            let n = on.iter().filter(|i| i.level == *lvl).count();
            (n > 0).then_some((n, *lbl))
        })
        .collect();
    let breakdown = if counts.len() > 1 {
        let joined: Vec<String> = counts.iter().map(|(n, l)| format!("{n} {l}")).collect();
        format!(" ({})", joined.join(" · "))
    } else if counts.len() == 1 && counts[0].1 != "full" {
        format!(" ({})", counts[0].1)
    } else {
        String::new()
    };
    let plural = if on.len() == 1 { "" } else { "s" };
    Some(format!("{} {word}{plural}{breakdown}", on.len()))
}

/// `2 changes go with your next message` (`lib/notebook-context.ts` `pendingWords`).
pub fn pending_words(e: &ContextEstimate) -> Option<String> {
    if e.injected && e.pending_changes > 0 {
        let s = if e.pending_changes == 1 { "" } else { "s" };
        let es = if e.pending_changes == 1 { "es" } else { "" };
        Some(format!(
            "{} change{s} go{es} with your next message",
            e.pending_changes
        ))
    } else {
        None
    }
}

/// Parts of the context line (`lib/notebook-context.ts` `contextLine`).
pub fn context_line(e: &ContextEstimate) -> Vec<String> {
    if e.empty {
        return vec!["nothing in context — the agent sees only the description".to_owned()];
    }
    let mut parts = Vec::new();
    if let Some(w) = kind_words(&e.items, ItemKind::Source, "source") {
        parts.push(w);
    }
    if let Some(w) = kind_words(&e.items, ItemKind::Note, "note") {
        parts.push(w);
    }
    parts.push(format!("~{} tokens", fmt_tokens(e.total_tokens)));
    if e.omitted > 0 {
        parts.push(format!("{} omitted", e.omitted));
    }
    if let Some(p) = pending_words(e) {
        parts.push(p);
    }
    parts
}

/// Pure: scope list for `AskDialog` — `current` first when live, rest in list order.
pub fn scope_order<'a>(notebooks: &'a [Notebook], current: Option<&str>) -> Vec<&'a Notebook> {
    if let Some(cur) = current
        && let Some(pos) = notebooks.iter().position(|n| n.doc.id == cur)
    {
        let mut out = Vec::with_capacity(notebooks.len());
        out.push(&notebooks[pos]);
        for (i, n) in notebooks.iter().enumerate() {
            if i != pos {
                out.push(n);
            }
        }
        return out;
    }
    notebooks.iter().collect()
}

/// Pure: rows of one overview kind, newest version first, excluding audio script rows.
pub fn is_overview_script(o: &Overview) -> bool {
    o.kind == OverviewKind::Audio && o.name == OVERVIEW_SCRIPT_NAME
}

pub fn versions_of(rows: &[Overview], kind: OverviewKind) -> Vec<&Overview> {
    let mut out: Vec<&Overview> = rows
        .iter()
        .filter(|o| o.kind == kind && !is_overview_script(o))
        .collect();
    out.sort_by(|a, b| b.version.cmp(&a.version));
    out
}

/// Pure: provenance of a saved note (`lib/citations.ts` `provenanceOf`).
pub fn provenance_of(markdown: &str) -> Option<&'static str> {
    for line in markdown.lines() {
        if line.contains("](theuth://sessions/") && line.contains("Answer from") {
            return Some("chat");
        }
        if line.contains("](theuth://sources/") && line.contains("*From") {
            return Some("source");
        }
    }
    None
}

/// Count unique `theuth://` citations in markdown excluding `tasks` and `items`.
pub fn citation_count(markdown: &str) -> usize {
    crate::session::citations::collect_citations(markdown).len()
}

/// Pure: `theuth://sources/<id>#<block>` or `theuth://notes/<id>#<block>` (`lib/ask-rpc.ts` `hitHref`).
pub fn hit_href(h: &AskHit, kind: &str) -> String {
    match &h.block {
        Some(b) if !b.is_empty() => format!("theuth://{kind}/{}#{b}", h.id),
        _ => format!("theuth://{kind}/{}", h.id),
    }
}

/// Pure: hits of an ask branch rendered as markdown links (`AskView.tsx` `hitsMarkdown`).
pub fn hits_markdown(hits: &[AskHit], source_ids: &BTreeSet<String>) -> String {
    hits.iter()
        .map(|h| {
            let safe_title = h.title.replace(['[', ']'], " ");
            let label = if safe_title.trim().is_empty() {
                h.id.as_str()
            } else {
                safe_title.as_str()
            };
            let kind = if source_ids.contains(&h.id) {
                "sources"
            } else {
                "notes"
            };
            format!("[{label}]({})", hit_href(h, kind))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Pure: ask plan branches as `(notebooks_title, query)` steps (`AskView.tsx` `planSteps`).
pub fn plan_steps(plan: &[AskBranch], notebooks: &[Notebook]) -> Vec<(String, String)> {
    plan.iter()
        .map(|b| {
            let title = b
                .notebooks
                .iter()
                .map(|id| {
                    notebooks
                        .iter()
                        .find(|n| n.doc.id == *id)
                        .map(|n| {
                            if n.doc.title.is_empty() {
                                "Untitled"
                            } else {
                                n.doc.title.as_str()
                            }
                        })
                        .unwrap_or("Untitled")
                })
                .collect::<Vec<_>>()
                .join(" · ");
            (title, b.query.clone())
        })
        .collect()
}

/// Fold one `AskEvent` into `AskRunState` (`lib/ask-rpc.ts` `applyAskEvent`).
pub fn apply_ask_event(run: &mut AskRunState, ev: &AskEvent) {
    match ev {
        AskEvent::Plan { branches } => {
            run.plan = Some(branches.clone());
        }
        AskEvent::Branch { n, hits } => {
            run.hits.insert(*n, hits.clone());
        }
        AskEvent::Partial { n, answer } => {
            run.partial.insert(*n, answer.clone());
        }
        AskEvent::Answer { markdown } => {
            run.answer = Some(markdown.clone());
        }
        AskEvent::Done { ok, error } => {
            run.done = Some((*ok, error.clone()));
        }
    }
}

/// Apply a `SourceEvent` to a cached `AgentSource` (`useNotebook.ts` `applySourceEvent`).
pub fn apply_source_event(src: &mut AgentSource, ev: &SourceEvent) {
    match ev {
        SourceEvent::Changed { status, .. } => {
            src.status = *status;
            if matches!(status, SourceStatus::Completed | SourceStatus::Failed) {
                src.progress = None;
            }
        }
        SourceEvent::Progress { percent, .. } => {
            src.status = SourceStatus::Running;
            src.progress = Some(*percent);
        }
    }
}

/// Whether `project` belongs to the active Space lens (`lib/lens.ts` `inLens`).
pub fn in_lens(lens: &Lens, project: Option<&str>) -> bool {
    let Some(allowed) = &lens.projects else {
        return true;
    };
    match project {
        Some(p) if !p.is_empty() => allowed.iter().any(|a| a == p),
        _ => false,
    }
}

/// Resolve the default project for newly created notebooks/notes/chats in the active Space.
pub fn resolve_target_project(s: &State, host_project: Option<&str>) -> Option<String> {
    let archived: BTreeSet<String> = s
        .pickers
        .projects
        .iter()
        .filter(|p| p.status == "archived")
        .map(|p| p.name.clone())
        .collect();
    active_space_default_project(
        &s.pickers.lenses,
        &s.pickers.active_lens_id,
        &s.pickers.last_project_by_lens,
        host_project,
        &archived,
    )
}

/// Parse an RFC 3339 timestamp string (`2026-10-09T12:34:56Z`) into unix milliseconds.
pub fn parse_rfc3339_ms(iso: &str) -> Option<u64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    // Howard Hinnant's civil-from-days inverse for UTC unix seconds.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    if secs < 0 {
        return None;
    }
    Some((secs as u64).saturating_mul(1000))
}

/// Format unix ms with relative `ago` using current wall clock.
pub fn format_ago_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    ago(ms as u64, now_ms())
}

/// Format an RFC 3339 timestamp with relative `ago`.
pub fn format_ago_iso(iso: &str) -> String {
    match parse_rfc3339_ms(iso) {
        Some(ms) => ago(ms, now_ms()),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Toast / notice helpers (`status::store::push_notice`)
// ---------------------------------------------------------------------------

pub fn toast_info(s: &mut State, text: impl Into<String>) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Info,
            text: text.into(),
            detail: None,
            created_ms: now_ms(),
            expires_ms: Some(now_ms().saturating_add(4_000)),
            action_label: None,
            cancel_label: None,
        },
    );
}

pub fn toast_error(s: &mut State, text: impl Into<String>) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Error,
            text: text.into(),
            detail: None,
            created_ms: now_ms(),
            expires_ms: Some(now_ms().saturating_add(6_000)),
            action_label: None,
            cancel_label: None,
        },
    );
}

pub fn notify_info(s: &mut State, text: impl Into<String>, tx: &mut Tx) {
    toast_info(s, text);
    tx.instant();
}

pub fn fetch_archived_list(s: &mut State) {
    fetch_list(s, true);
}

pub fn popout_notebook(s: &mut State, notebook_id: &str, tx: &mut Tx) {
    let title = notebook_row(s, notebook_id)
        .map(|n| n.doc.title.clone())
        .unwrap_or_default();
    pop_out_notebook(s, notebook_id, &title, tx);
}

pub fn popout_note(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let title = find_note_summary(s, doc_id)
        .map(|d| d.title.clone())
        .unwrap_or_default();
    pop_out_note(s, doc_id, &title, tx);
}

// ---------------------------------------------------------------------------
// Popout helpers (`NotebookHeaderActions.tsx` `popOutNotebook`, `NotePane.tsx`)
// ---------------------------------------------------------------------------

pub fn pop_out_notebook(s: &mut State, notebook_id: &str, title: &str, tx: &mut Tx) {
    let label = if title.trim().is_empty() {
        "Notebook"
    } else {
        title
    };
    let tile_id = lib_tiles::open_tile(
        s,
        TileKind::View,
        String::new(),
        Some(format!("notebook-{notebook_id}")),
        label.to_owned(),
        json!({ "path": format!("/notebooks/{notebook_id}") }),
        None,
        tx,
    );
    lib_popout::open_popout(s, PopoutTarget::Tile(tile_id), tx);
}

pub fn pop_out_note(s: &mut State, doc_id: &str, title: &str, tx: &mut Tx) {
    let label = if title.trim().is_empty() {
        "Note"
    } else {
        title
    };
    let tile_id = lib_tiles::open_tile(
        s,
        TileKind::Note,
        String::new(),
        Some(doc_id.to_owned()),
        label.to_owned(),
        json!({ "doc": doc_id, "path": format!("/notes/{doc_id}") }),
        None,
        tx,
    );
    lib_popout::open_popout(s, PopoutTarget::Tile(tile_id), tx);
}

// ---------------------------------------------------------------------------
// Open thread & context session derivation (`NotebookContext.ts`)
// ---------------------------------------------------------------------------

/// Current chat session of `notebook_id` (`useNotebookSession`).
pub fn notebook_session(s: &State, notebook_id: &str) -> Option<String> {
    match s.viewers.notebooks.open_thread.get(notebook_id) {
        Some(remembered) => remembered.clone(),
        None => s
            .viewers
            .notebooks
            .chats_by_notebook
            .get(notebook_id)
            .and_then(|chats| chats.first())
            .map(|c| c.id.clone()),
    }
}

/// Set the open thread for `notebook_id` (`None` = New chat) and clear draft memory choice.
pub fn set_open_thread(s: &mut State, notebook_id: &str, session: Option<String>) {
    s.viewers
        .notebooks
        .open_thread
        .insert(notebook_id.to_owned(), session.clone());
    s.viewers.notebooks.draft_memory.remove(notebook_id);
    if let Some(ref sid) = session {
        crate::session::store::ensure_loaded(s, sid);
    }
    fetch_context_estimate(s, notebook_id);
}

/// Active default `MemoryMode` for a new notebook chat (`NotebookContext.ts`).
pub fn default_chat_memory_mode(s: &State) -> MemoryMode {
    if let Some(ref cfg) = s.viewers.notebooks.endless_settings
        && cfg.default_chat
    {
        return MemoryMode::Endless;
    }
    MemoryMode::Epochs
}

pub fn draft_memory_mode(s: &State, notebook_id: &str) -> MemoryMode {
    s.viewers
        .notebooks
        .draft_memory
        .get(notebook_id)
        .copied()
        .unwrap_or_else(|| default_chat_memory_mode(s))
}

/// Resolve the notebook's `Notebook` summary row from either `details` or `list`/`archived_list`.
pub fn notebook_row<'a>(s: &'a State, notebook_id: &str) -> Option<&'a Notebook> {
    s.viewers
        .notebooks
        .details
        .get(notebook_id)
        .map(|d| &d.notebook)
        .or_else(|| {
            s.viewers
                .notebooks
                .list
                .iter()
                .find(|n| n.doc.id == notebook_id)
        })
        .or_else(|| {
            s.viewers
                .notebooks
                .archived_list
                .iter()
                .find(|n| n.doc.id == notebook_id)
        })
}

/// Resolve live items for `notebook_id` (from `items_by_notebook`, falling back to `details[id].items`).
pub fn notebook_items<'a>(s: &'a State, notebook_id: &str) -> &'a [NotebookItem] {
    if let Some(items) = s.viewers.notebooks.items_by_notebook.get(notebook_id) {
        return items.as_slice();
    }
    if let Some(detail) = s.viewers.notebooks.details.get(notebook_id) {
        return detail.items.as_slice();
    }
    &[]
}

/// Look up a `DocSummary` for a note id across `notes_catalog` and `viewers::notes.docs`.
pub fn find_note_summary<'a>(s: &'a State, doc_id: &str) -> Option<&'a DocSummary> {
    s.viewers
        .notebooks
        .notes_catalog
        .iter()
        .find(|d| d.id == doc_id)
        .or_else(|| s.viewers.notes.docs.iter().find(|d| d.id == doc_id))
}

// ---------------------------------------------------------------------------
// Lifecycle & RPC fetches
// ---------------------------------------------------------------------------

pub fn start(_s: &mut State) {}

pub fn ensure_list_loaded(s: &mut State) {
    if !s.viewers.notebooks.list_loaded && !s.viewers.notebooks.list_loading {
        fetch_list(s, false);
    }
    if s.viewers.notebooks.show_archived
        && !s.viewers.notebooks.archived_list_loaded
        && !s.viewers.notebooks.archived_list_loading
    {
        fetch_list(s, true);
    }
    if !s.viewers.notebooks.asks_loaded && !s.viewers.notebooks.asks_loading {
        fetch_asks_list(s);
    }
}

pub fn fetch_list(s: &mut State, archived: bool) {
    if archived {
        s.viewers.notebooks.archived_list_loading = true;
    } else {
        s.viewers.notebooks.list_loading = true;
        s.viewers.notebooks.list_error = None;
    }
    s.rpc
        .call::<NotebookList>((Some(archived),), move |s, res, tx| {
            if archived {
                s.viewers.notebooks.archived_list_loading = false;
                s.viewers.notebooks.archived_list_loaded = true;
            } else {
                s.viewers.notebooks.list_loading = false;
                s.viewers.notebooks.list_loaded = true;
            }
            match res {
                Ok(rows) => {
                    let ids: Vec<String> = rows.iter().map(|n| n.doc.id.clone()).collect();
                    if archived {
                        s.viewers.notebooks.archived_list = rows;
                    } else {
                        s.viewers.notebooks.list = rows;
                        s.viewers.notebooks.list_error = None;
                    }
                    for id in ids {
                        fetch_description_if_needed(s, &id);
                    }
                }
                Err(e) => {
                    if !archived {
                        s.viewers.notebooks.list_error = Some(e.to_string());
                    } else {
                        toast_error(s, e.to_string());
                    }
                }
            }
            tx.instant();
        });
}

pub fn fetch_asks_list(s: &mut State) {
    s.viewers.notebooks.asks_loading = true;
    s.viewers.notebooks.asks_error = None;
    s.rpc.call::<NotebookAskList>((None,), |s, res, tx| {
        s.viewers.notebooks.asks_loading = false;
        s.viewers.notebooks.asks_loaded = true;
        match res {
            Ok(list) => {
                s.viewers.notebooks.asks_list = list;
                s.viewers.notebooks.asks_error = None;
            }
            Err(e) => {
                s.viewers.notebooks.asks_error = Some(e.to_string());
            }
        }
        tx.instant();
    });
}

pub fn fetch_description_if_needed(s: &mut State, doc_id: &str) {
    if s.viewers.notebooks.descriptions.contains_key(doc_id)
        || s.viewers.notebooks.descriptions_inflight.contains(doc_id)
    {
        return;
    }
    fetch_description(s, doc_id);
}

pub fn fetch_description(s: &mut State, doc_id: &str) {
    let id = doc_id.to_owned();
    s.viewers.notebooks.descriptions_inflight.insert(id.clone());
    s.rpc.call::<DocMarkdown>((id.clone(),), move |s, res, tx| {
        s.viewers.notebooks.descriptions_inflight.remove(&id);
        if let Ok(md) = res {
            s.viewers.notebooks.descriptions.insert(id, md);
            tx.instant();
        }
    });
}

pub fn ensure_notes_catalog_loaded(s: &mut State) {
    if s.viewers.notebooks.notes_catalog_loaded || s.viewers.notebooks.notes_catalog_loading {
        return;
    }
    fetch_notes_catalog(s);
}

pub fn fetch_notes_catalog(s: &mut State) {
    s.viewers.notebooks.notes_catalog_loading = true;
    s.rpc.call::<DocList>((None, None), |s, res, tx| {
        s.viewers.notebooks.notes_catalog_loading = false;
        s.viewers.notebooks.notes_catalog_loaded = true;
        if let Ok(docs) = res {
            s.viewers.notebooks.notes_catalog = docs;
            tx.instant();
        }
    });
}

pub fn ensure_sources_all_loaded(s: &mut State) {
    if s.viewers.notebooks.sources_all_loaded || s.viewers.notebooks.sources_all_loading {
        return;
    }
    s.viewers.notebooks.sources_all_loading = true;
    s.rpc.call::<SourceList>((None,), |s, res, tx| {
        s.viewers.notebooks.sources_all_loading = false;
        s.viewers.notebooks.sources_all_loaded = true;
        if let Ok(rows) = res {
            s.viewers.notebooks.sources_all = rows;
            tx.instant();
        }
    });
}

pub fn ensure_endless_settings_loaded(s: &mut State) {
    if s.viewers.notebooks.endless_settings_loaded {
        return;
    }
    s.viewers.notebooks.endless_settings_loaded = true;
    s.rpc.call::<EndlessSettingsGet>((), |s, res, tx| {
        if let Ok(cfg) = res {
            s.viewers.notebooks.endless_settings = Some(cfg);
            tx.instant();
        }
    });
}

/// Frozen seam: refresh all data for one notebook (`notebook_get`, `notebook_items_list`,
/// `notebook_chats`, `notebook_overviews`, `notebook_context_estimate`, `doc_markdown`).
pub fn refresh(s: &mut State, notebook_id: &str) {
    let nb_id = notebook_id.to_owned();
    s.viewers.notebooks.active_notebook_id = Some(nb_id.clone());
    s.viewers.notebooks.details_loading.insert(nb_id.clone());

    let id1 = nb_id.clone();
    s.rpc.call::<NotebookGet>((id1.clone(),), move |s, res, tx| {
        s.viewers.notebooks.details_loading.remove(&id1);
        match res {
            Ok(detail) => {
                let live_items: Vec<NotebookItem> = detail
                    .items
                    .iter()
                    .filter(|i| i.removed_ms.is_none())
                    .cloned()
                    .collect();
                let note_ids: Vec<String> = live_items
                    .iter()
                    .filter(|i| i.kind == ItemKind::Note)
                    .map(|i| i.item.clone())
                    .collect();
                s.viewers
                    .notebooks
                    .items_by_notebook
                    .insert(id1.clone(), live_items);
                s.viewers.notebooks.details.insert(id1.clone(), detail);
                s.viewers.notebooks.details_error.remove(&id1);
                for nid in note_ids {
                    fetch_description_if_needed(s, &nid);
                }
            }
            Err(e) => {
                s.viewers
                    .notebooks
                    .details_error
                    .insert(id1, e.to_string());
            }
        }
        tx.instant();
    });

    fetch_items(s, &nb_id);
    fetch_chats(s, &nb_id);
    fetch_overviews(s, &nb_id);
    fetch_description(s, &nb_id);
    fetch_context_estimate(s, &nb_id);
    ensure_notes_catalog_loaded(s);
    ensure_endless_settings_loaded(s);
}

pub fn ensure_loaded(s: &mut State, notebook_id: &str) {
    s.viewers.notebooks.active_notebook_id = Some(notebook_id.to_owned());
    let has_detail = s.viewers.notebooks.details.contains_key(notebook_id);
    let loading = s.viewers.notebooks.details_loading.contains(notebook_id);
    if !has_detail && !loading {
        refresh(s, notebook_id);
    } else {
        if !s.viewers.notebooks.chats_loaded.contains(notebook_id) {
            fetch_chats(s, notebook_id);
        }
        if !s.viewers.notebooks.overviews_loaded.contains(notebook_id) {
            fetch_overviews(s, notebook_id);
        }
        if !s
            .viewers
            .notebooks
            .estimate_by_notebook
            .contains_key(notebook_id)
        {
            fetch_context_estimate(s, notebook_id);
        }
        fetch_description_if_needed(s, notebook_id);
        ensure_notes_catalog_loaded(s);
        ensure_endless_settings_loaded(s);
    }
    if let Some(sid) = notebook_session(s, notebook_id) {
        crate::session::store::ensure_loaded(s, &sid);
    }
}

pub fn ensure_ask_loaded(s: &mut State, session_id: &str) {
    crate::session::store::ensure_loaded(s, session_id);
    ensure_list_loaded(s);
    ensure_sources_all_loaded(s);
    if !s.viewers.notebooks.asks_loaded && !s.viewers.notebooks.asks_loading {
        fetch_asks_list(s);
    }
}

pub fn fetch_items(s: &mut State, notebook_id: &str) {
    let id = notebook_id.to_owned();
    s.rpc
        .call::<NotebookItemsList>((id.clone(),), move |s, res, tx| {
            match res {
                Ok(items) => {
                    let live: Vec<NotebookItem> = items
                        .into_iter()
                        .filter(|i| i.removed_ms.is_none())
                        .collect();
                    let note_ids: Vec<String> = live
                        .iter()
                        .filter(|i| i.kind == ItemKind::Note)
                        .map(|i| i.item.clone())
                        .collect();
                    s.viewers.notebooks.items_by_notebook.insert(id.clone(), live);
                    s.viewers.notebooks.items_error.remove(&id);
                    for nid in note_ids {
                        fetch_description_if_needed(s, &nid);
                    }
                }
                Err(e) => {
                    s.viewers.notebooks.items_error.insert(id, e.to_string());
                }
            }
            tx.instant();
        });
}

pub fn fetch_chats(s: &mut State, notebook_id: &str) {
    let id = notebook_id.to_owned();
    s.rpc
        .call::<NotebookChats>((id.clone(),), move |s, res, tx| {
            s.viewers.notebooks.chats_loaded.insert(id.clone());
            if let Ok(chats) = res {
                let first_id = chats.first().map(|c| c.id.clone());
                s.viewers
                    .notebooks
                    .chats_by_notebook
                    .insert(id.clone(), chats);
                let active_sid = notebook_session(s, &id).or(first_id);
                if let Some(sid) = active_sid {
                    crate::session::store::ensure_loaded(s, &sid);
                }
                fetch_context_estimate(s, &id);
                tx.instant();
            }
        });
}

pub fn fetch_context_estimate(s: &mut State, notebook_id: &str) {
    let id = notebook_id.to_owned();
    let session = notebook_session(s, notebook_id);
    s.rpc
        .call::<NotebookContextEstimate>((id.clone(), session), move |s, res, tx| {
            match res {
                Ok(est) => {
                    s.viewers
                        .notebooks
                        .estimate_by_notebook
                        .insert(id.clone(), est);
                    s.viewers.notebooks.estimate_error.remove(&id);
                }
                Err(e) => {
                    s.viewers
                        .notebooks
                        .estimate_error
                        .insert(id, e.to_string());
                }
            }
            tx.instant();
        });
}

pub fn fetch_overviews(s: &mut State, notebook_id: &str) {
    let id = notebook_id.to_owned();
    s.rpc
        .call::<NotebookOverviews>((id.clone(),), move |s, res, tx| {
            s.viewers.notebooks.overviews_loaded.insert(id.clone());
            match res {
                Ok(rows) => {
                    let audio_calls: Vec<String> = rows
                        .iter()
                        .filter(|o| {
                            o.kind == OverviewKind::Audio
                                && o.status == OverviewStatus::Ready
                                && !is_overview_script(o)
                        })
                        .filter_map(|o| o.artifact.clone())
                        .collect();
                    s.viewers
                        .notebooks
                        .overviews_by_notebook
                        .insert(id.clone(), rows);
                    s.viewers.notebooks.overviews_error.remove(&id);
                    for call_id in audio_calls {
                        fetch_overview_artifact_if_needed(s, &call_id);
                    }
                }
                Err(e) => {
                    s.viewers
                        .notebooks
                        .overviews_error
                        .insert(id, e.to_string());
                }
            }
            tx.instant();
        });
}

pub fn fetch_overview_artifact_if_needed(s: &mut State, call_id: &str) {
    if s.viewers.notebooks.overview_artifacts.contains_key(call_id)
        || s.viewers
            .notebooks
            .overview_artifacts_inflight
            .contains(call_id)
    {
        return;
    }
    let cid = call_id.to_owned();
    s.viewers
        .notebooks
        .overview_artifacts_inflight
        .insert(cid.clone());
    s.rpc
        .call::<GetArtifact>((cid.clone(), None), move |s, res, tx| {
            s.viewers.notebooks.overview_artifacts_inflight.remove(&cid);
            if let Ok(art) = res {
                s.viewers.notebooks.overview_artifacts.insert(cid, art);
                tx.instant();
            }
        });
}

// ---------------------------------------------------------------------------
// Mutations (Create, Rename, Archive, Delete, Items, Context Dial, Overviews, Ask, Chat)
// ---------------------------------------------------------------------------

pub fn create_notebook(s: &mut State, title: String, host: ViewHost) {
    if s.viewers.notebooks.creating {
        return;
    }
    s.viewers.notebooks.creating = true;
    let project = resolve_target_project(s, None);
    s.rpc
        .call::<NotebookCreate>((title, None, project), move |s, res, tx| {
            s.viewers.notebooks.creating = false;
            match res {
                Ok(nb) => {
                    let id = nb.doc.id.clone();
                    s.viewers.notebooks.fresh_notebook_id = Some(id.clone());
                    fetch_list(s, false);
                    navigate_in_host(s, &host, &format!("/notebooks/{id}"), tx);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

pub fn rename_notebook(s: &mut State, notebook_id: String, new_title: String) {
    let trimmed = new_title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let id_cb = notebook_id.clone();
    let title_cb = trimmed.clone();
    s.rpc.call::<NotebookUpdate>(
        (notebook_id, Some(trimmed), None, None),
        move |s, res, tx| {
            match res {
                Ok(()) => {
                    if let Some(detail) = s.viewers.notebooks.details.get_mut(&id_cb) {
                        detail.notebook.doc.title = title_cb.clone();
                    }
                    for n in &mut s.viewers.notebooks.list {
                        if n.doc.id == id_cb {
                            n.doc.title = title_cb.clone();
                        }
                    }
                    for n in &mut s.viewers.notebooks.archived_list {
                        if n.doc.id == id_cb {
                            n.doc.title = title_cb.clone();
                        }
                    }
                    fetch_list(s, false);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        },
    );
}

pub fn set_notebook_archived(s: &mut State, notebook_id: String, title: String, archive: bool) {
    s.rpc.call::<NotebookUpdate>(
        (notebook_id, None, None, Some(archive)),
        move |s, res, tx| {
            match res {
                Ok(()) => {
                    fetch_list(s, false);
                    if s.viewers.notebooks.show_archived || s.viewers.notebooks.archived_list_loaded
                    {
                        fetch_list(s, true);
                    }
                    toast_info(
                        s,
                        if archive {
                            format!("Archived {title}")
                        } else {
                            format!("Unarchived {title}")
                        },
                    );
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        },
    );
}

pub fn request_delete_preview(s: &mut State, notebook_id: String, title: String) {
    s.viewers.notebooks.delete_preview_id = Some(notebook_id.clone());
    s.viewers.notebooks.delete_preview_title = title;
    s.viewers.notebooks.delete_preview = None;
    s.rpc
        .call::<NotebookDeletePreview>((notebook_id.clone(),), move |s, res, tx| {
            match res {
                Ok(preview) => {
                    if s.viewers.notebooks.delete_preview_id.as_deref() == Some(notebook_id.as_str())
                    {
                        s.viewers.notebooks.delete_preview = Some(preview);
                    }
                }
                Err(e) => {
                    s.viewers.notebooks.delete_preview_id = None;
                    s.viewers.notebooks.delete_preview = None;
                    toast_error(s, e.to_string());
                }
            }
            tx.instant();
        });
}

pub fn confirm_delete_notebook(s: &mut State, exclusive: bool) {
    let Some(id) = s.viewers.notebooks.delete_preview_id.clone() else {
        return;
    };
    let title = s.viewers.notebooks.delete_preview_title.clone();
    s.viewers.notebooks.delete_busy = true;
    s.rpc
        .call::<NotebookDelete>((id.clone(), exclusive), move |s, res, tx| {
            s.viewers.notebooks.delete_busy = false;
            match res {
                Ok(()) => {
                    s.viewers.notebooks.delete_preview_id = None;
                    s.viewers.notebooks.delete_preview = None;
                    s.viewers.notebooks.details.remove(&id);
                    s.viewers.notebooks.list.retain(|n| n.doc.id != id);
                    s.viewers.notebooks.archived_list.retain(|n| n.doc.id != id);
                    fetch_list(s, false);
                    if s.viewers.notebooks.show_archived {
                        fetch_list(s, true);
                    }
                    toast_info(s, format!("Deleted {title}"));
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

pub fn create_and_add_note(s: &mut State, notebook_id: String, open_inline: bool, host: ViewHost) {
    if s.viewers.notebooks.creating_note {
        return;
    }
    s.viewers.notebooks.creating_note = true;
    let host_project = notebook_row(s, &notebook_id)
        .and_then(|n| n.project.as_deref().or(n.doc.project.as_deref()))
        .map(str::to_owned);
    let target_project = resolve_target_project(s, host_project.as_deref());
    // Compute unique "Untitled" title matching `components/notes/create.ts`
    let base = "Untitled";
    let mut candidate = base.to_owned();
    let mut n = 2usize;
    while s
        .viewers
        .notebooks
        .notes_catalog
        .iter()
        .any(|d| d.title == candidate)
    {
        candidate = format!("{base} {n}");
        n += 1;
    }
    s.rpc
        .call::<DocCreate>((candidate, None, target_project), move |s, res, tx| {
            match res {
                Ok(doc) => {
                    let doc_id = doc.id.clone();
                    s.viewers.notebooks.notes_catalog.insert(0, doc);
                    let nb_for_cb = notebook_id.clone();
                    let doc_for_cb = doc_id.clone();
                    let host_for_cb = host.clone();
                    s.rpc.call::<NotebookItemAdd>(
                        (notebook_id, ItemKind::Note, doc_id),
                        move |s, add_res, tx| {
                            s.viewers.notebooks.creating_note = false;
                            match add_res {
                                Ok(_) => {
                                    fetch_items(s, &nb_for_cb);
                                    fetch_context_estimate(s, &nb_for_cb);
                                    if open_inline {
                                        open_note_inline(s, &nb_for_cb, &doc_for_cb, true, tx);
                                    } else {
                                        navigate_in_host(
                                            s,
                                            &host_for_cb,
                                            &format!("/notes/{doc_for_cb}?nb={nb_for_cb}"),
                                            tx,
                                        );
                                    }
                                }
                                Err(e) => toast_error(s, e.to_string()),
                            }
                            tx.instant();
                        },
                    );
                }
                Err(e) => {
                    s.viewers.notebooks.creating_note = false;
                    toast_error(s, e.to_string());
                }
            }
            tx.instant();
        });
}

pub fn remove_item_from_notebook(s: &mut State, notebook_id: String, kind: ItemKind, item: String) {
    let nb_cb = notebook_id.clone();
    let item_cb = item.clone();
    s.rpc
        .call::<NotebookItemRemove>((notebook_id, kind, item), move |s, res, tx| {
            match res {
                Ok(_) => {
                    if s.viewers
                        .notebooks
                        .active_note_by_notebook
                        .get(&nb_cb)
                        .map(String::as_str)
                        == Some(item_cb.as_str())
                    {
                        close_note_inline(s, &nb_cb);
                    }
                    fetch_items(s, &nb_cb);
                    fetch_context_estimate(s, &nb_cb);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

/// Open a note inside the notebook's right-hand `NotePane` (widening to `NOTE_OPEN_PX` once).
pub fn open_note_inline(
    s: &mut State,
    notebook_id: &str,
    doc_id: &str,
    fresh: bool,
    tx: &mut Tx,
) {
    s.viewers.notebooks.collapsed_notes = false;
    if s.viewers.notebooks.notes_width < NOTE_OPEN_PX {
        s.viewers.notebooks.notes_width =
            clamp_notes_width(NOTE_OPEN_PX, 1280.0, if s.viewers.notebooks.collapsed_sources { RAIL_PX } else { SIDE_PX });
    }
    s.viewers
        .notebooks
        .active_note_by_notebook
        .insert(notebook_id.to_owned(), doc_id.to_owned());
    s.viewers.notebooks.active_note_id = Some(doc_id.to_owned());
    s.viewers.notebooks.fresh_note_id = if fresh {
        Some(doc_id.to_owned())
    } else {
        None
    };
    crate::doc_sync::ensure_open(s, doc_id, tx);
}

pub fn close_note_inline(s: &mut State, notebook_id: &str) {
    if let Some(prev) = s
        .viewers
        .notebooks
        .active_note_by_notebook
        .remove(notebook_id)
    {
        if s.viewers.notebooks.active_note_id.as_deref() == Some(prev.as_str()) {
            s.viewers.notebooks.active_note_id = None;
        }
        if s.viewers.notebooks.fresh_note_id.as_deref() == Some(prev.as_str()) {
            s.viewers.notebooks.fresh_note_id = None;
        }
    }
}

pub fn rename_note_doc(s: &mut State, doc_id: String, new_title: String) {
    let trimmed = new_title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let id_cb = doc_id.clone();
    let title_cb = trimmed.clone();
    s.rpc
        .call::<DocRename>((doc_id, trimmed), move |s, res, tx| {
            match res {
                Ok(()) => {
                    for d in &mut s.viewers.notebooks.notes_catalog {
                        if d.id == id_cb {
                            d.title = title_cb.clone();
                        }
                    }
                    for d in &mut s.viewers.notes.docs {
                        if d.id == id_cb {
                            d.title = title_cb.clone();
                        }
                    }
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

// ---------------------------------------------------------------------------
// Context Dial & Ensure Notebook Session (`SourceCard.tsx`, `NotebookContext.ts`)
// ---------------------------------------------------------------------------

fn apply_remembered_defaults(s: &State, session_id: &str, notebook_id: &str) {
    let Some(map) = s.viewers.notebooks.context_defaults.get(notebook_id) else {
        return;
    };
    for (item, rec) in map {
        s.rpc.fire::<NotebookContextSet>((
            session_id.to_owned(),
            item.clone(),
            rec.kind,
            rec.level,
        ));
    }
}

/// Ensure a durable notebook-bound session exists, creating one with draft model/effort/memory if needed.
pub fn with_notebook_session(
    s: &mut State,
    notebook_id: String,
    then: impl FnOnce(&mut State, String, &mut Tx) + Send + 'static,
) {
    if let Some(existing) = notebook_session(s, &notebook_id) {
        let nb_for_cb = notebook_id;
        // Run synchronously via a zero-cost continuation? We have &mut State here without &mut Tx,
        // so use the existing session id directly in callers when possible; this async helper
        // creates the session on demand.
        let _ = nb_for_cb;
        // Note: callers that already have a session can take the fast path below.
        let _ = (existing, then);
        return;
    }
    let host_project = notebook_row(s, &notebook_id)
        .and_then(|n| n.project.as_deref().or(n.doc.project.as_deref()))
        .map(str::to_owned);
    let target_project = resolve_target_project(s, host_project.as_deref());
    let chosen_mode = draft_memory_mode(s, &notebook_id);
    let title = notebook_row(s, &notebook_id)
        .map(|n| n.doc.title.clone())
        .unwrap_or_default();

    let mut opts = CreateSessionOptions::default();
    opts.notebook = Some(notebook_id.clone());
    opts.project = target_project;
    opts.model = s.meta.selected_model();
    opts.effort = s.meta.selected_effort();
    opts.memory = Some(chosen_mode);
    opts.retention = Some(Retention::Durable);

    let nb_cb = notebook_id.clone();
    s.rpc
        .call::<CreateSession>((opts,), move |s, res, tx| match res {
            Ok(open) => {
                let sid = open.session.clone();
                s.viewers
                    .notebooks
                    .open_thread
                    .insert(nb_cb.clone(), Some(sid.clone()));
                s.viewers.notebooks.draft_memory.remove(&nb_cb);
                if !title.is_empty() {
                    s.rpc.fire::<RenameSession>((sid.clone(), title));
                }
                apply_remembered_defaults(s, &sid, &nb_cb);
                fetch_chats(s, &nb_cb);
                then(s, sid, tx);
            }
            Err(e) => {
                toast_error(s, e.to_string());
                tx.instant();
            }
        });
}

pub fn set_context_level(
    s: &mut State,
    notebook_id: String,
    item: String,
    kind: ItemKind,
    level: ContextLevel,
) {
    s.viewers
        .notebooks
        .context_defaults
        .entry(notebook_id.clone())
        .or_default()
        .insert(item.clone(), RememberedContext { kind, level });

    if let Some(sid) = notebook_session(s, &notebook_id) {
        let nb_cb = notebook_id;
        s.rpc
            .call::<NotebookContextSet>((sid, item, kind, level), move |s, res, tx| {
                match res {
                    Ok(()) => fetch_context_estimate(s, &nb_cb),
                    Err(e) => toast_error(s, e.to_string()),
                }
                tx.instant();
            });
    } else {
        let nb_cb = notebook_id.clone();
        with_notebook_session(s, notebook_id, move |s, sid, _tx| {
            let nb2 = nb_cb.clone();
            s.rpc
                .call::<NotebookContextSet>((sid, item, kind, level), move |s, res, tx| {
                    match res {
                        Ok(()) => fetch_context_estimate(s, &nb2),
                        Err(e) => toast_error(s, e.to_string()),
                    }
                    tx.instant();
                });
        });
    }
}

pub fn clear_context_level(s: &mut State, notebook_id: String, item: String) {
    if let Some(map) = s.viewers.notebooks.context_defaults.get_mut(&notebook_id) {
        map.remove(&item);
    }
    if let Some(sid) = notebook_session(s, &notebook_id) {
        let nb_cb = notebook_id;
        s.rpc
            .call::<NotebookContextClear>((sid, item), move |s, res, tx| {
                match res {
                    Ok(()) => fetch_context_estimate(s, &nb_cb),
                    Err(e) => toast_error(s, e.to_string()),
                }
                tx.instant();
            });
    } else {
        let nb_cb = notebook_id.clone();
        with_notebook_session(s, notebook_id, move |s, sid, _tx| {
            let nb2 = nb_cb.clone();
            s.rpc
                .call::<NotebookContextClear>((sid, item), move |s, res, tx| {
                    match res {
                        Ok(()) => fetch_context_estimate(s, &nb2),
                        Err(e) => toast_error(s, e.to_string()),
                    }
                    tx.instant();
                });
        });
    }
}

pub fn set_all_context_level(
    s: &mut State,
    notebook_id: String,
    items: Vec<String>,
    kind: ItemKind,
    level: ContextLevel,
) {
    let entry = s
        .viewers
        .notebooks
        .context_defaults
        .entry(notebook_id.clone())
        .or_default();
    for id in items {
        entry.insert(id, RememberedContext { kind, level });
    }
    if let Some(sid) = notebook_session(s, &notebook_id) {
        let nb_cb = notebook_id.clone();
        s.rpc.call::<NotebookContextSetAll>(
            (sid, notebook_id, Some(kind), level),
            move |s, res, tx| {
                match res {
                    Ok(()) => fetch_context_estimate(s, &nb_cb),
                    Err(e) => toast_error(s, e.to_string()),
                }
                tx.instant();
            },
        );
    } else {
        let nb_cb = notebook_id.clone();
        with_notebook_session(s, notebook_id, move |s, sid, _tx| {
            let nb2 = nb_cb.clone();
            s.rpc.call::<NotebookContextSetAll>(
                (sid, nb_cb, Some(kind), level),
                move |s, res, tx| {
                    match res {
                        Ok(()) => fetch_context_estimate(s, &nb2),
                        Err(e) => toast_error(s, e.to_string()),
                    }
                    tx.instant();
                },
            );
        });
    }
}

// ---------------------------------------------------------------------------
// Overviews & Ask across notebooks mutations
// ---------------------------------------------------------------------------

pub fn run_overview(s: &mut State, notebook_id: String, kind: OverviewKind) {
    s.viewers.notebooks.overviews_running_mut = true;
    let nb_cb = notebook_id.clone();
    s.rpc
        .call::<NotebookOverviewRun>((notebook_id, kind), move |s, res, tx| {
            s.viewers.notebooks.overviews_running_mut = false;
            match res {
                Ok(_) => {
                    toast_info(
                        s,
                        format!("Generating {}…", overview_label(kind).to_lowercase()),
                    );
                    fetch_overviews(s, &nb_cb);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

pub fn open_ask_dialog(
    s: &mut State,
    current_notebook: Option<String>,
    initial_question: String,
    tx: &mut Tx,
) {
    ensure_list_loaded(s);
    s.viewers.notebooks.ask_dialog_open = true;
    s.viewers.notebooks.ask_dialog_current = current_notebook;
    s.viewers.notebooks.ask_dialog_excluded.clear();
    s.viewers.notebooks.ask_dialog_save_into = None;
    s.viewers.notebooks.ask_draft = initial_question.clone();
    s.viewers
        .notebooks
        .ask_draft_edit
        .replace_text(&initial_question);
    tx.focus_when_shown("notebooks/ask-dialog/question", true);
}

pub fn close_ask_dialog(s: &mut State) {
    s.viewers.notebooks.ask_dialog_open = false;
}

pub fn submit_ask_dialog(s: &mut State, host: ViewHost) {
    if s.viewers.notebooks.ask_dialog_busy {
        return;
    }
    let question = s.viewers.notebooks.ask_draft_edit.text.trim().to_owned();
    let ordered = scope_order(
        &s.viewers.notebooks.list,
        s.viewers.notebooks.ask_dialog_current.as_deref(),
    );
    let scope: Vec<String> = ordered
        .into_iter()
        .filter(|n| !s.viewers.notebooks.ask_dialog_excluded.contains(&n.doc.id))
        .map(|n| n.doc.id.clone())
        .collect();
    if question.is_empty() || scope.is_empty() {
        return;
    }
    let save_into = s.viewers.notebooks.ask_dialog_save_into.clone();
    s.viewers.notebooks.ask_dialog_busy = true;
    s.rpc
        .call::<NotebookAsk>((scope, question, save_into), move |s, res, tx| {
            s.viewers.notebooks.ask_dialog_busy = false;
            match res {
                Ok(started) => {
                    close_ask_dialog(s);
                    fetch_asks_list(s);
                    navigate_in_host(s, &host, &format!("/ask/{}", started.session), tx);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

pub fn retry_ask(s: &mut State, scope: Vec<String>, question: String, host: ViewHost) {
    if s.viewers.notebooks.ask_retrying || scope.is_empty() || question.trim().is_empty() {
        return;
    }
    s.viewers.notebooks.ask_retrying = true;
    s.rpc
        .call::<NotebookAsk>((scope, question, None), move |s, res, tx| {
            s.viewers.notebooks.ask_retrying = false;
            match res {
                Ok(started) => {
                    fetch_asks_list(s);
                    navigate_in_host(s, &host, &format!("/ask/{}", started.session), tx);
                }
                Err(e) => toast_error(s, e.to_string()),
            }
            tx.instant();
        });
}

/// Submit a notebook chat message (or `/ask <q>` slash command) from the inline composer.
pub fn submit_notebook_chat(
    s: &mut State,
    notebook_id: String,
    notebook_title: String,
    tx: &mut Tx,
) {
    if s.viewers.notebooks.chat_sending {
        return;
    }
    let raw = s.viewers.notebooks.chat_draft_edit.text.trim().to_owned();
    if raw.is_empty() {
        return;
    }
    // `/ask` or `/ask <question>` opens the Ask across notebooks dialog pre-checked on this notebook.
    if raw == "/ask" || raw.starts_with("/ask ") {
        let q = raw.strip_prefix("/ask").unwrap_or("").trim().to_owned();
        s.viewers.notebooks.chat_draft.clear();
        s.viewers.notebooks.chat_draft_edit.replace_text("");
        open_ask_dialog(s, Some(notebook_id), q, tx);
        return;
    }

    s.viewers.notebooks.chat_draft.clear();
    s.viewers.notebooks.chat_draft_edit.replace_text("");
    s.viewers.notebooks.chat_sending = true;

    let payload = format!("[attached notebook {notebook_id} \"{notebook_title}\"]\n\n{raw}");
    if let Some(sid) = notebook_session(s, &notebook_id) {
        let running = s.composer.running_sessions.contains(&sid);
        send_or_steer_session(s, sid, payload, running);
    } else {
        let nb_cb = notebook_id.clone();
        with_notebook_session(s, notebook_id, move |s, sid, _tx| {
            s.rpc
                .fire::<SessionSetNotebook>((sid.clone(), Some(nb_cb.clone())));
            send_or_steer_session(s, sid, payload, false);
            fetch_context_estimate(s, &nb_cb);
        });
    }
}

/// Submit a follow-up message directly into an existing `/ask/$session` chat.
pub fn submit_session_followup(s: &mut State, session_id: String) {
    if s.viewers.notebooks.chat_sending {
        return;
    }
    let raw = s.viewers.notebooks.chat_draft_edit.text.trim().to_owned();
    if raw.is_empty() {
        return;
    }
    s.viewers.notebooks.chat_draft.clear();
    s.viewers.notebooks.chat_draft_edit.replace_text("");
    s.viewers.notebooks.chat_sending = true;
    let running = s.composer.running_sessions.contains(&session_id);
    send_or_steer_session(s, session_id, raw, running);
}

fn send_or_steer_session(s: &mut State, session_id: String, text: String, running: bool) {
    let client_id = new_client_id();
    if running {
        s.rpc.call::<Steer>(
            (session_id.clone(), text, Some(client_id), Vec::new(), None),
            move |s, res, tx| {
                s.viewers.notebooks.chat_sending = false;
                if let Err(e) = res {
                    toast_error(s, e.to_string());
                } else {
                    crate::session::store::ensure_loaded(s, &session_id);
                }
                tx.instant();
            },
        );
    } else {
        s.rpc.call::<SendInput>(
            (
                Some(session_id.clone()),
                text,
                Vec::new(),
                None,
                Some(client_id),
            ),
            move |s, res, tx| {
                s.viewers.notebooks.chat_sending = false;
                if let Err(e) = res {
                    toast_error(s, e.to_string());
                } else {
                    crate::session::store::ensure_loaded(s, &session_id);
                }
                tx.instant();
            },
        );
    }
}

pub fn cancel_session_turn(s: &mut State, session_id: String) {
    s.rpc.fire::<Cancel>((session_id, None, None, None));
}

/// Run `nb_search` scoped to a notebook (or all notebooks).
pub fn search_notebook(s: &mut State, notebook_id: Option<String>, query: String) {
    let key = notebook_id.clone().unwrap_or_else(|| "*".to_owned());
    let args = NbSearchArgs {
        docs: None,
        kinds: None,
        limit: Some(20),
        notebooks: notebook_id.map(|id| vec![id]),
        query,
    };
    s.rpc.call::<NbSearch>((args,), move |s, res, tx| {
        if let Ok(hits) = res {
            s.viewers.notebooks.nb_search_results.insert(key, hits);
            tx.instant();
        }
    });
}

// ---------------------------------------------------------------------------
// Event reducer & 5s poll while asks / overviews are running
// ---------------------------------------------------------------------------

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::AgentNotebookAsk(nb_ask) => {
            let run = s
                .viewers
                .notebooks
                .ask_runs
                .entry(nb_ask.session.clone())
                .or_default();
            apply_ask_event(run, &nb_ask.event);
            if matches!(nb_ask.event, AskEvent::Done { .. }) {
                fetch_asks_list(s);
            }
            tx.instant();
        }
        wire::Event::DocumentSources(src_ev) => {
            let src_id = match src_ev {
                SourceEvent::Changed { source, .. } | SourceEvent::Progress { source, .. } => {
                    source.clone()
                }
            };
            for src in &mut s.viewers.notebooks.sources_all {
                if src.doc.id == src_id {
                    apply_source_event(src, src_ev);
                }
            }
            for guest in s.viewers.notebooks.guest_mode.values_mut() {
                if let Some(src) = guest.sources.get_mut(&src_id) {
                    apply_source_event(src, src_ev);
                }
            }
            if matches!(src_ev, SourceEvent::Changed { .. }) {
                if let Some(nb_id) = s.viewers.notebooks.active_notebook_id.clone() {
                    fetch_context_estimate(s, &nb_id);
                }
            }
            tx.instant();
        }
        wire::Event::DocumentChanged(dc) => {
            // Patch notebook/note titles and invalidate cached markdown for updated docs.
            if dc.kind == DocKind::Notebook {
                if let Some(detail) = s.viewers.notebooks.details.get_mut(&dc.doc) {
                    detail.notebook.doc.title = dc.title.clone();
                    detail.notebook.doc.updated_ms = dc.updated_ms;
                }
                for nb in &mut s.viewers.notebooks.list {
                    if nb.doc.id == dc.doc {
                        nb.doc.title = dc.title.clone();
                        nb.doc.updated_ms = dc.updated_ms;
                    }
                }
                if s.viewers.notebooks.descriptions.contains_key(&dc.doc) {
                    s.viewers.notebooks.descriptions.remove(&dc.doc);
                    fetch_description_if_needed(s, &dc.doc);
                }
                if dc.deleted {
                    s.viewers.notebooks.list.retain(|n| n.doc.id != dc.doc);
                    s.viewers.notebooks.details.remove(&dc.doc);
                }
            } else if matches!(dc.kind, DocKind::Note | DocKind::Board | DocKind::MeetingNote) {
                for doc in &mut s.viewers.notebooks.notes_catalog {
                    if doc.id == dc.doc {
                        doc.title = dc.title.clone();
                        doc.updated_ms = dc.updated_ms;
                    }
                }
                if s.viewers.notebooks.descriptions.contains_key(&dc.doc) {
                    s.viewers.notebooks.descriptions.remove(&dc.doc);
                    fetch_description_if_needed(s, &dc.doc);
                }
                if let Some(nb_id) = s.viewers.notebooks.active_notebook_id.clone() {
                    fetch_context_estimate(s, &nb_id);
                }
            }
            tx.instant();
        }
        _ => {}
    }
}

/// Poll every 5 seconds ONLY while an ask run or an overview row is in `running` state.
pub fn poll(s: &mut State, now: f64, _tx: &mut Tx) -> bool {
    let any_ask_running = s.viewers.notebooks.asks_list.iter().any(|a| !a.done);
    let active_nb = s.viewers.notebooks.active_notebook_id.clone();
    let any_overview_running = active_nb.as_deref().is_some_and(|nb_id| {
        s.viewers
            .notebooks
            .overviews_by_notebook
            .get(nb_id)
            .is_some_and(|rows| rows.iter().any(|o| o.status == OverviewStatus::Running))
    });
    if !any_ask_running && !any_overview_running {
        return false;
    }
    if now - s.viewers.notebooks.last_poll_ms < 5.0 {
        return false;
    }
    s.viewers.notebooks.last_poll_ms = now;
    if any_ask_running {
        fetch_asks_list(s);
    }
    if any_overview_running
        && let Some(nb_id) = active_nb
    {
        fetch_overviews(s, &nb_id);
    }
    false
}
