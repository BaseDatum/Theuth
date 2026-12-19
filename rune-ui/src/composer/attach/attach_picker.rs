//! `AttachPicker` — tabbed, searchable, multi-select attachment and `@`-mention picker popover
//! with preview pane, task/item mention ranking, and full keyboard navigation.
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/AttachPicker.tsx`
//! - `crates/desktop/ui/src/lib/attach-picker.ts`
//! - `crates/desktop/ui/src/lib/task-keys.ts`
//! - `crates/desktop/ui/src/components/search/parts.tsx`

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, Pixels, ScrollSpec, Side, SurfaceFit, Tx, col, el,
    row, spacer, text, text_input,
};

use crate::app::State;
use crate::composer::attach::attach_chip::{kind_icon, open_ref};
use crate::composer::attach::{
    AttachKind, AttachRef, decode_local_image, load_browse_sources, run_search, style_10,
    style_11, style_sm, style_xs, style_xs_mono,
};
use crate::icons;
use crate::theme::tok;

const ARTIFACT_PREVIEW_CACHE_CAP: usize = 32;

thread_local! {
    static ARTIFACT_PREVIEW_CACHE: RefCell<HashMap<String, Option<Pixels>>> =
        RefCell::new(HashMap::new());
}

fn cached_artifact_preview(preview_path: &str) -> Option<Pixels> {
    if rune::is_headless() {
        return decode_local_image(Path::new(preview_path), 512).map(|(_, _, px)| px);
    }
    let hit = ARTIFACT_PREVIEW_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(entry) = map.get(preview_path) {
            return Some(entry.clone());
        }
        if map.len() >= ARTIFACT_PREVIEW_CACHE_CAP {
            map.clear();
        }
        map.insert(preview_path.to_string(), None);
        None
    });
    if let Some(cached) = hit {
        return cached;
    }
    let path_for_bg = preview_path.to_string();
    let path_for_ui = preview_path.to_string();
    crate::bg::spawn_then_if(
        "theuth-attach-preview",
        move || decode_local_image(Path::new(&path_for_bg), 512).map(|(_, _, px)| px),
        move |s, px, tx| {
            let decoded = px.is_some();
            ARTIFACT_PREVIEW_CACHE.with(|cache| {
                cache.borrow_mut().insert(path_for_ui, px);
            });
            if decoded && s.attach.picker.open {
                tx.instant();
                true
            } else {
                false
            }
        },
    );
    None
}

/// Picker tabs (`TABS` in `lib/attach-picker.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttachPickerTab {
    #[default]
    All,
    Note,
    Knowledge,
    Artifact,
    Session,
    Meeting,
}

impl AttachPickerTab {
    pub const ALL: &'static [AttachPickerTab] = &[
        Self::All,
        Self::Note,
        Self::Knowledge,
        Self::Artifact,
        Self::Session,
        Self::Meeting,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Note => "Notes",
            Self::Knowledge => "Knowledge",
            Self::Artifact => "Artifacts",
            Self::Session => "Chats",
            Self::Meeting => "Meetings",
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Note => "note",
            Self::Knowledge => "knowledge",
            Self::Artifact => "artifact",
            Self::Session => "session",
            Self::Meeting => "meeting",
        }
    }

    /// Cycle tab forward (`dir = 1`) or backward (`dir = -1`), wrapping (`nextTab`).
    pub fn step(self, dir: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as isize;
        let next = ((idx + dir) % len + len) % len;
        Self::ALL[next as usize]
    }

    /// Browse row cap per kind (`cap` in `lib/attach-picker.ts`): 5 under `All`, 30 under own tab.
    pub const fn cap(self, kind: AttachKind) -> usize {
        let own = matches!(
            (self, kind),
            (Self::Note, AttachKind::Note)
                | (Self::Knowledge, AttachKind::Knowledge)
                | (Self::Artifact, AttachKind::Artifact)
                | (Self::Session, AttachKind::Session)
                | (Self::Meeting, AttachKind::Meeting)
        );
        if own { 30 } else { 5 }
    }
}

/// How the picker was opened (`picking` in `Composer.tsx`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PickerMode {
    /// Opened from `+` → `Attach…` or shortcut: shows search input and preview pane.
    #[default]
    Menu,
    /// Quiet `@` trigger mode: composer textarea keeps focus and supplies the query word.
    At { start: usize, word: String },
}

/// One task or item offered in `@`-mention mode (`TaskMentionEntry` in `lib/task-keys.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskMentionEntry {
    /// `"task"` or `"item"`.
    pub kind: &'static str,
    pub id: String,
    pub key: String,
    pub title: String,
    pub project: Option<String>,
    pub status: String,
    pub updated_ms: i64,
    pub open: bool,
}

/// One picker list row (`Row` in `AttachPicker.tsx`).
#[derive(Clone, Debug)]
pub struct PickerRowData {
    pub key: String,
    pub attach_ref: AttachRef,
    /// Artifact sub-kind for refined `GLYPH` icon (`"markdown"`, `"image"`, `"csv"`, etc.).
    pub artifact_kind: Option<String>,
    /// Optional local preview path for the right-hand preview pane.
    pub artifact_preview_path: Option<String>,
    pub badges: Vec<String>,
    pub archived: bool,
    pub mention: Option<TaskMentionEntry>,
}

impl PickerRowData {
    pub fn from_ref(r: AttachRef) -> Self {
        Self {
            key: r.key(),
            attach_ref: r,
            artifact_kind: None,
            artifact_preview_path: None,
            badges: Vec::new(),
            archived: false,
            mention: None,
        }
    }

    pub fn from_mention(entry: TaskMentionEntry) -> Self {
        let mut parts: Vec<&str> = vec![entry.kind];
        if !entry.status.is_empty() {
            parts.push(&entry.status);
        }
        if let Some(p) = &entry.project
            && !p.is_empty()
        {
            parts.push(p);
        }
        let meta = parts.join(" · ");
        Self {
            key: format!("mention:{}:{}", entry.kind, entry.id),
            attach_ref: AttachRef {
                kind: AttachKind::Note,
                id: entry.key.clone(),
                title: entry.title.clone(),
                meta,
            },
            artifact_kind: None,
            artifact_preview_path: None,
            badges: Vec::new(),
            archived: false,
            mention: Some(entry),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchNoticeData {
    pub message: String,
    pub affected: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchGroupState {
    Ready { has_more: bool, partial: bool },
    Indexing,
    Unavailable,
    Error(String),
}

/// One search category group returned by the `search` RPC.
#[derive(Clone, Debug)]
pub struct SearchGroupData {
    pub category: String,
    pub label: String,
    pub state: SearchGroupState,
    pub notices: Vec<SearchNoticeData>,
    pub rows: Vec<PickerRowData>,
}

/// Resolved group ready for rendering.
struct BuiltGroup {
    id: String,
    heading: String,
    rows: Vec<PickerRowData>,
    non_ready: Option<(SearchGroupState, Vec<SearchNoticeData>)>,
    has_more: bool,
    show_archived_footer: bool,
}

// ---- `@` trigger & task-mention ranking (`lib/attach.ts`, `lib/attach-picker.ts`, `lib/task-keys.ts`)

/// Detect `@word` at caret when `@` starts a word (start of text or after whitespace).
/// Returns `(byte_index_of_at, word_without_at)`.
pub fn at_trigger(text: &str, caret: usize) -> Option<(usize, &str)> {
    let clamped = caret.min(text.len());
    if !text.is_char_boundary(clamped) {
        return None;
    }
    let before = &text[..clamped];
    let at_pos = before.rfind('@')?;
    if at_pos > 0 {
        let prev = before[..at_pos].chars().next_back()?;
        if !prev.is_whitespace() {
            return None;
        }
    }
    let word = &before[at_pos + 1..];
    if word.chars().any(char::is_whitespace) {
        return None;
    }
    Some((at_pos, word))
}

/// Remove `@word` (and one following space if present) once a ref is picked (`stripAt`).
pub fn strip_at(text: &str, start: usize, word: &str) -> String {
    let end = (start + 1 + word.len()).min(text.len());
    let after_start = if text.get(end..).is_some_and(|s| s.starts_with(' ')) {
        end + 1
    } else {
        end
    };
    let mut out = String::with_capacity(text.len());
    if start <= text.len() {
        out.push_str(&text[..start]);
    }
    if after_start <= text.len() {
        out.push_str(&text[after_start..]);
    }
    out
}

/// Replace `@word` with `insertion` (e.g. `T-412`), ensuring one trailing space (`replaceAtWithText`).
pub fn replace_at_with_text(
    text: &str,
    start: usize,
    word: &str,
    insertion: &str,
) -> (String, usize) {
    let end = (start + 1 + word.len()).min(text.len());
    let before = text.get(..start).unwrap_or("");
    let after = text.get(end..).unwrap_or("");
    let has_space = after.starts_with(' ');
    let mut next = String::with_capacity(before.len() + insertion.len() + 1 + after.len());
    next.push_str(before);
    next.push_str(insertion);
    if !has_space {
        next.push(' ');
    }
    next.push_str(after);
    let caret = before.len() + insertion.len() + 1;
    (next, caret)
}

/// True when `query` looks like a task/item key prefix (`^[A-Za-z][A-Za-z0-9]{0,5}-\d*$`).
pub fn is_key_like_query(query: &str) -> bool {
    let q = query.trim();
    let Some((prefix, digits)) = q.split_once('-') else {
        return false;
    };
    if prefix.is_empty() || prefix.len() > 6 {
        return false;
    }
    let mut chars = prefix.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric())
        && digits.chars().all(|c| c.is_ascii_digit())
}

fn score_mention(entry: &TaskMentionEntry, q: &str) -> i32 {
    let k = entry.key.to_ascii_lowercase();
    let t = entry.title.to_ascii_lowercase();
    let p = entry
        .project
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if k == q {
        return 1000;
    }
    if k.starts_with(q) {
        return 800 - (k.len().saturating_sub(q.len())).min(50) as i32;
    }
    if k.contains(q) {
        return 600;
    }
    if t.starts_with(q) {
        return 450;
    }
    if let Some(idx) = t.find(q) {
        let prev = if idx > 0 {
            t[..idx].chars().next_back().unwrap_or(' ')
        } else {
            ' '
        };
        let word_start = matches!(prev, ' ' | '-' | '_' | '/' | ':');
        return if word_start { 400 } else { 250 };
    }
    if !p.is_empty() && p.contains(q) {
        return 100;
    }
    -1
}

/// Exact port of `rankTaskMentions` from `lib/task-keys.ts`.
pub fn rank_task_mentions(
    entries: &[TaskMentionEntry],
    query: &str,
    limit: usize,
) -> Vec<TaskMentionEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        let mut sorted: Vec<TaskMentionEntry> = entries.to_vec();
        sorted.sort_by(|a, b| {
            b.open
                .cmp(&a.open)
                .then_with(|| b.updated_ms.cmp(&a.updated_ms))
                .then_with(|| a.key.cmp(&b.key))
        });
        sorted.truncate(limit);
        return sorted;
    }
    let mut scored: Vec<(i32, TaskMentionEntry)> = entries
        .iter()
        .filter_map(|e| {
            let sc = score_mention(e, &q);
            (sc >= 0).then(|| (sc, e.clone()))
        })
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| b.open.cmp(&a.open))
            .then_with(|| b.updated_ms.cmp(&a.updated_ms))
            .then_with(|| a.key.cmp(&b.key))
    });
    scored.into_iter().take(limit).map(|(_, e)| e).collect()
}

// ---- Row icon helper (`GLYPH` in `ArtifactCard.tsx` + `KIND_ICON`) ------------------------------

fn row_icon(r: &PickerRowData, size: f32, color: Color) -> El {
    if let Some(m) = &r.mention {
        return if m.kind == "item" {
            icons::folder_kanban(size, color)
        } else {
            icons::check_square(size, color)
        };
    }
    if let Some(art_kind) = r.artifact_kind.as_deref() {
        return match art_kind {
            "markdown" | "text" | "pdf" | "typst" => icons::file_text(size, color),
            "csv" => icons::table(size, color),
            "image" | "svg" => icons::image(size, color),
            "video" => icons::film(size, color),
            "audio" => icons::music(size, color),
            "html" => icons::file_code(size, color),
            "archive" => icons::file_archive(size, color),
            "app" => icons::layout_grid(size, color),
            "mermaid" => icons::workflow(size, color),
            _ => icons::file(size, color),
        };
    }
    kind_icon(r.attach_ref.kind, size, color)
}

// ---- Group construction -------------------------------------------------------------------------

fn current_query(s: &State) -> String {
    match &s.attach.picker.mode {
        PickerMode::At { word, .. } => word.trim().to_string(),
        PickerMode::Menu => s.attach.picker.search.text.trim().to_string(),
    }
}

fn build_groups(s: &State) -> Vec<BuiltGroup> {
    let p = &s.attach.picker;
    let query = current_query(s);
    let browsing = query.is_empty();
    let quiet = matches!(p.mode, PickerMode::At { .. });
    let tab = p.tab;
    let mut groups: Vec<BuiltGroup> = Vec::new();

    if browsing {
        if tab == AttachPickerTab::All {
            if !p.recents.is_empty() {
                let rows: Vec<PickerRowData> = p
                    .recents
                    .iter()
                    .take(8)
                    .cloned()
                    .map(PickerRowData::from_ref)
                    .collect();
                groups.push(BuiltGroup {
                    id: "recent".into(),
                    heading: "Recent".into(),
                    rows,
                    non_ready: None,
                    has_more: false,
                    show_archived_footer: false,
                });
            }
            if s.attach.session.is_some() && !p.in_this_chat.is_empty() {
                let rows: Vec<PickerRowData> = p
                    .in_this_chat
                    .iter()
                    .take(6)
                    .cloned()
                    .map(PickerRowData::from_ref)
                    .collect();
                groups.push(BuiltGroup {
                    id: "chat".into(),
                    heading: "In this chat".into(),
                    rows,
                    non_ready: None,
                    has_more: false,
                    show_archived_footer: false,
                });
            }
        }

        const ORDER: &[AttachKind] = &[
            AttachKind::Note,
            AttachKind::Knowledge,
            AttachKind::Artifact,
            AttachKind::Session,
            AttachKind::Meeting,
        ];

        let scoped = p.active_lens_name.is_some() && !p.everywhere;
        for &kind in ORDER {
            let tab_matches = match (tab, kind) {
                (AttachPickerTab::All, _) => true,
                (AttachPickerTab::Note, AttachKind::Note) => true,
                (AttachPickerTab::Knowledge, AttachKind::Knowledge) => true,
                (AttachPickerTab::Artifact, AttachKind::Artifact) => true,
                (AttachPickerTab::Session, AttachKind::Session) => true,
                (AttachPickerTab::Meeting, AttachKind::Meeting) => true,
                _ => false,
            };
            if !tab_matches {
                continue;
            }
            let cap = tab.cap(kind);
            match kind {
                AttachKind::Note => {
                    groups.push(BuiltGroup {
                        id: "note".into(),
                        heading: "Notes".into(),
                        rows: p.notes.iter().take(cap).cloned().collect(),
                        non_ready: None,
                        has_more: false,
                        show_archived_footer: false,
                    });
                }
                AttachKind::Knowledge => {
                    groups.push(BuiltGroup {
                        id: "knowledge".into(),
                        heading: if scoped {
                            "Knowledge · Global".into()
                        } else {
                            "Knowledge".into()
                        },
                        rows: p.knowledge.iter().take(cap).cloned().collect(),
                        non_ready: None,
                        has_more: false,
                        show_archived_footer: false,
                    });
                }
                AttachKind::Artifact => {
                    groups.push(BuiltGroup {
                        id: "artifact".into(),
                        heading: "Artifacts".into(),
                        rows: p.artifacts.iter().take(cap).cloned().collect(),
                        non_ready: None,
                        has_more: false,
                        show_archived_footer: false,
                    });
                }
                AttachKind::Session => {
                    let rows: Vec<PickerRowData> = p
                        .sessions
                        .iter()
                        .filter(|r| {
                            s.attach.session.as_deref() != Some(r.attach_ref.id.as_str())
                                && (p.show_archived || !r.archived)
                        })
                        .take(cap)
                        .cloned()
                        .collect();
                    groups.push(BuiltGroup {
                        id: "session".into(),
                        heading: "Chats".into(),
                        rows,
                        non_ready: None,
                        has_more: false,
                        show_archived_footer: tab == AttachPickerTab::Session,
                    });
                }
                AttachKind::Meeting => {
                    groups.push(BuiltGroup {
                        id: "meeting".into(),
                        heading: "Meetings".into(),
                        rows: p.meetings.iter().take(cap).cloned().collect(),
                        non_ready: None,
                        has_more: false,
                        show_archived_footer: false,
                    });
                }
                _ => {}
            }
        }

        if tab == AttachPickerTab::All && !p.terminals.is_empty() {
            groups.push(BuiltGroup {
                id: "terminal".into(),
                heading: AttachKind::Terminal.label().into(),
                rows: p.terminals.clone(),
                non_ready: None,
                has_more: false,
                show_archived_footer: false,
            });
        }
    } else if !p.search_groups.is_empty() {
        for g in &p.search_groups {
            let status_word = match &g.state {
                SearchGroupState::Ready { has_more, .. } => {
                    if g.rows.is_empty() {
                        "no matches".to_string()
                    } else if *has_more {
                        format!("{}+ matches", g.rows.len())
                    } else {
                        format!("{} shown", g.rows.len())
                    }
                }
                SearchGroupState::Indexing => "indexing…".to_string(),
                SearchGroupState::Unavailable => "unavailable".to_string(),
                SearchGroupState::Error(_) => "error".to_string(),
            };
            match &g.state {
                SearchGroupState::Ready { has_more, partial } => {
                    let heading = format!(
                        "{} · {}{}",
                        g.label,
                        status_word,
                        if *partial {
                            " · some content not searched"
                        } else {
                            ""
                        }
                    );
                    groups.push(BuiltGroup {
                        id: g.category.clone(),
                        heading,
                        rows: g.rows.clone(),
                        non_ready: None,
                        has_more: *has_more,
                        show_archived_footer: false,
                    });
                }
                other => {
                    groups.push(BuiltGroup {
                        id: g.category.clone(),
                        heading: format!("{} · {}", g.label, status_word),
                        rows: Vec::new(),
                        non_ready: Some((other.clone(), g.notices.clone())),
                        has_more: false,
                        show_archived_footer: false,
                    });
                }
            }
        }
    } else {
        // Client-side filter over loaded browse sources while RPC search settles (or in offline scenes).
        let needle = query.to_ascii_lowercase();
        let filter_rows = |src: &[PickerRowData]| -> Vec<PickerRowData> {
            src.iter()
                .filter(|r| {
                    r.attach_ref.title.to_ascii_lowercase().contains(&needle)
                        || r.attach_ref.meta.to_ascii_lowercase().contains(&needle)
                        || r.attach_ref.id.to_ascii_lowercase().contains(&needle)
                })
                .cloned()
                .collect()
        };
        let sources: &[(AttachPickerTab, &str, &str, &[PickerRowData])] = &[
            (AttachPickerTab::Note, "notes", "Notes", &p.notes),
            (AttachPickerTab::Knowledge, "knowledge", "Knowledge", &p.knowledge),
            (AttachPickerTab::Artifact, "artifacts", "Artifacts", &p.artifacts),
            (AttachPickerTab::Session, "sessions", "Chats", &p.sessions),
            (AttachPickerTab::Meeting, "meetings", "Meetings", &p.meetings),
        ];
        for (kind_tab, id, label, list) in sources {
            if tab != AttachPickerTab::All && tab != *kind_tab {
                continue;
            }
            let rows = filter_rows(list);
            if !rows.is_empty() {
                let heading = format!("{label} · {} shown", rows.len());
                groups.push(BuiltGroup {
                    id: (*id).to_string(),
                    heading,
                    rows,
                    non_ready: None,
                    has_more: false,
                    show_archived_footer: false,
                });
            }
        }
        if tab == AttachPickerTab::All {
            let term_rows = filter_rows(&p.terminals);
            if !term_rows.is_empty() {
                groups.push(BuiltGroup {
                    id: "terminal".into(),
                    heading: AttachKind::Terminal.label().into(),
                    rows: term_rows,
                    non_ready: None,
                    has_more: false,
                    show_archived_footer: false,
                });
            }
        }
    }

    // Quiet `@` mode: Task & Item mentions (`AttachPicker.tsx` lines 490–513).
    if quiet && tab == AttachPickerTab::All && !p.tasks_and_items.is_empty() {
        let limit = if query.is_empty() { 6 } else { 8 };
        let mention_rows: Vec<PickerRowData> = rank_task_mentions(&p.tasks_and_items, &query, limit)
            .into_iter()
            .map(PickerRowData::from_mention)
            .collect();
        if !mention_rows.is_empty() {
            let q_lower = query.to_ascii_lowercase();
            let prioritize = !query.is_empty()
                && (is_key_like_query(&query)
                    || mention_rows.iter().any(|r| {
                        r.mention
                            .as_ref()
                            .is_some_and(|m| m.key.to_ascii_lowercase().contains(&q_lower))
                    }));
            let task_group = BuiltGroup {
                id: "tasks-items".into(),
                heading: "Tasks & Items".into(),
                rows: mention_rows,
                non_ready: None,
                has_more: false,
                show_archived_footer: false,
            };
            if prioritize || !query.is_empty() {
                groups.insert(0, task_group);
            } else {
                let recent_count = groups
                    .iter()
                    .filter(|g| g.id == "recent" || g.id == "chat")
                    .count();
                groups.insert(recent_count, task_group);
            }
        }
    }

    groups
        .into_iter()
        .filter(|g| {
            !g.rows.is_empty()
                || g.non_ready.is_some()
                || (browsing && tab != AttachPickerTab::All)
        })
        .collect()
}

fn flat_rows(groups: &[BuiltGroup]) -> Vec<PickerRowData> {
    groups.iter().flat_map(|g| g.rows.iter().cloned()).collect()
}

fn current_highlighted<'a>(s: &State, flat: &'a [PickerRowData]) -> Option<&'a PickerRowData> {
    flat.iter()
        .find(|r| r.key == s.attach.picker.highlighted_key)
        .or_else(|| flat.first())
}

// ---- Actions & keyboard navigation (`keyAction` in `lib/attach-picker.ts`) ----------------------

fn toggle_selected(s: &mut State, row_data: &PickerRowData) {
    let target = row_data.attach_ref.key();
    if let Some(pos) = s
        .attach
        .picker
        .selected
        .iter()
        .position(|r| r.key() == target)
    {
        s.attach.picker.selected.remove(pos);
    } else {
        s.attach.picker.selected.push(row_data.attach_ref.clone());
    }
}

fn commit_attach(s: &mut State, row_opt: Option<&PickerRowData>, tx: &mut Tx) {
    // Quiet `@` task/item mention inserts human key (e.g. `T-412 `) into composer input.
    if let Some(r) = row_opt
        && let Some(mention) = &r.mention
        && let PickerMode::At { start, word } = s.attach.picker.mode.clone()
    {
        let (next_text, next_caret) =
            replace_at_with_text(&s.composer.editor.text, start, &word, &mention.key);
        s.composer.editor.replace_text(next_text);
        s.composer.editor.set_caret(next_caret);
        s.attach.close_picker();
        tx.focus("composer/editor", false);
        return;
    }

    let mut refs = s.attach.picker.selected.clone();
    if let Some(r) = row_opt {
        let k = r.attach_ref.key();
        if !refs.iter().any(|x| x.key() == k) {
            refs.push(r.attach_ref.clone());
        }
    }

    if !refs.is_empty() {
        s.attach.add_refs(&refs);
        if let PickerMode::At { start, word } = s.attach.picker.mode.clone() {
            let stripped = strip_at(&s.composer.editor.text, start, &word);
            s.composer.editor.replace_text(stripped);
            s.composer.editor.set_caret(start.min(s.composer.editor.text.len()));
        }
        s.attach.close_picker();
        tx.focus("composer/editor", false);
    }
}

fn dismiss_picker(s: &mut State, tx: &mut Tx) {
    if let PickerMode::At { start, .. } = s.attach.picker.mode {
        s.attach.picker.at_dismissed_start = Some(start);
    }
    s.attach.close_picker();
    tx.focus("composer/editor", false);
}

/// Handle keyboard navigation for `AttachPicker` (both menu mode and quiet `@` mode).
/// Returns `true` when the key was consumed.
pub fn attach_picker_handle_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.attach.picker.open {
        return false;
    }
    let quiet = matches!(s.attach.picker.mode, PickerMode::At { .. });
    let query_empty = current_query(s).is_empty();
    let groups = build_groups(s);
    let flat = flat_rows(&groups);
    let mod_held = ev.mods.cmd || ev.mods.ctrl;

    if quiet {
        match &ev.key {
            Key::Down => {
                move_highlight(s, &flat, 1, tx);
                return true;
            }
            Key::Up => {
                move_highlight(s, &flat, -1, tx);
                return true;
            }
            Key::Enter if !ev.mods.shift => {
                let cur = current_highlighted(s, &flat).cloned();
                commit_attach(s, cur.as_ref(), tx);
                return true;
            }
            Key::Tab => {
                let cur = current_highlighted(s, &flat).cloned();
                commit_attach(s, cur.as_ref(), tx);
                return true;
            }
            Key::Escape => {
                dismiss_picker(s, tx);
                return true;
            }
            _ => return false,
        }
    }

    match &ev.key {
        Key::Escape => {
            dismiss_picker(s, tx);
            true
        }
        Key::Down => {
            move_highlight(s, &flat, 1, tx);
            true
        }
        Key::Up => {
            move_highlight(s, &flat, -1, tx);
            true
        }
        Key::Enter => {
            let cur = current_highlighted(s, &flat).cloned();
            if mod_held {
                if let Some(r) = cur {
                    toggle_selected(s, &r);
                }
            } else {
                commit_attach(s, cur.as_ref(), tx);
            }
            true
        }
        Key::Tab => {
            let dir = if ev.mods.shift { -1 } else { 1 };
            s.attach.picker.tab = s.attach.picker.tab.step(dir);
            s.attach.picker.highlighted_key.clear();
            true
        }
        Key::Command(ch @ '1'..='6') => {
            let idx = (*ch as usize) - ('1' as usize);
            s.attach.picker.tab = AttachPickerTab::ALL
                .get(idx)
                .copied()
                .unwrap_or(AttachPickerTab::All);
            s.attach.picker.highlighted_key.clear();
            true
        }
        Key::Right if query_empty => {
            s.attach.picker.preview_open = true;
            true
        }
        Key::Left if query_empty => {
            s.attach.picker.preview_open = false;
            true
        }
        Key::Backspace if query_empty && s.attach.picker.tab != AttachPickerTab::All => {
            s.attach.picker.tab = AttachPickerTab::All;
            s.attach.picker.highlighted_key.clear();
            true
        }
        _ => false,
    }
}

fn move_highlight(s: &mut State, flat: &[PickerRowData], dir: isize, tx: &mut Tx) {
    if flat.is_empty() {
        return;
    }
    let len = flat.len() as isize;
    let cur_idx = flat
        .iter()
        .position(|r| r.key == s.attach.picker.highlighted_key)
        .unwrap_or(0) as isize;
    let next_idx = ((cur_idx + dir) % len + len) % len;
    let next_key = flat[next_idx as usize].key.clone();
    s.attach.picker.highlighted_key = next_key.clone();
    tx.scroll_into_view(format!("composer/attach-row/{next_key}"));
}

// ---- Main view (`AttachPicker` in `AttachPicker.tsx`) -------------------------------------------

/// Composer seam (`CONTRACT.md`): `crate::composer::attach::attach_picker(s, cx)`.
///
/// Renders the anchored attach picker popover (search bar, tab bar, optional scope toggle,
/// grouped list with multi-select checkboxes and task mentions, selected chips footer, and
/// right-hand preview pane when window width >= 960 pt).
pub fn attach_picker(s: &State, cx: &mut Cx<State>) -> El {
    if !s.attach.picker.open {
        return el()
            .key("composer/attach-picker")
            .absolute(0.0, 0.0)
            .hidden(true);
    }

    let t = tok(cx);
    let p = &s.attach.picker;
    let quiet = matches!(p.mode, PickerMode::At { .. });
    let (win_w, win_h) = cx.window_size();
    let wide = win_w >= 960.0;
    let show_preview = wide && p.preview_open && !quiet;

    let desired_w: f32 = if show_preview { 840.0 } else { 560.0 };
    let pop_w = desired_w.min((win_w - 32.0).max(280.0));
    let pop_h = 440.0_f32.min((win_h - 96.0).max(240.0));

    let query = current_query(s);
    let browsing = query.is_empty();
    let groups = build_groups(s);
    let flat = flat_rows(&groups);
    let current = current_highlighted(s, &flat);

    let mut left_col = col()
        .key("composer/attach-picker-main")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full();

    // Search bar (hidden in quiet `@` mode)
    if !quiet {
        let search_row = row()
            .key("composer/attach-picker-search-bar")
            .w_full()
            .h(44.0)
            .px(12.0)
            .gap(8.0)
            .items_center()
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
            .child(icons::search(16.0, t.fg_primary.alpha(0.5)))
            .child(
                text_input(&p.search, style_sm(400.0))
                    .key("composer/attach-picker-search")
                    .label("Search things to attach")
                    .placeholder(
                        "Search notes, knowledge, artifacts, chats, meetings…",
                        t.muted_foreground,
                    )
                    .color(t.fg_primary)
                    .single_line()
                    .autofocus()
                    .align_y(Align::Center)
                    .grow(1.0)
                    .min_w(0.0)
                    .h(40.0)
                    .on_edit(|s: &mut State| &mut s.attach.picker.search)
                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                        let q = s.attach.picker.search.text.clone();
                        s.attach.picker.highlighted_key.clear();
                        run_search(s, q);
                    }),
            );
        left_col = left_col.child(search_row);
    }

    // Tabs + optional Space/Everywhere scope toggle
    let mut tab_strip = row()
        .key("composer/attach-picker-tabs")
        .role("tablist")
        .label("Attach from")
        .items_center()
        .gap(4.0)
        .px(8.0)
        .py(6.0);

    for &tab in AttachPickerTab::ALL {
        let active = p.tab == tab;
        tab_strip = tab_strip.child(
            el().key(format!("composer/attach-tab/{}", tab.as_key()))
                .role("tab")
                .label(tab.label())
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(28.0)
                .px(12.0)
                .center()
                .radius(9999.0)
                .fill(if active { t.accent } else { Color::TRANSPARENT })
                .hover_fill(if active { t.accent } else { t.accent.alpha(0.5) })
                .press_fill(t.bg_layer_3)
                .border(
                    1.0,
                    if active {
                        t.fg_accent
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.attach.picker.tab = tab;
                    s.attach.picker.highlighted_key.clear();
                })
                .child(
                    text(tab.label())
                        .font(style_xs(if active { 500.0 } else { 400.0 }))
                        .color(if active {
                            t.foreground
                        } else {
                            t.fg_secondary
                        }),
                ),
        );
    }

    let mut tab_bar = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .scroll_x()
                .child(tab_strip),
        );

    if let Some(lens_name) = &p.active_lens_name {
        let scope_toggle = row()
            .key("composer/attach-scope")
            .items_center()
            .mr(8.0)
            .padding(2.0)
            .radius(9999.0)
            .border(1.0, t.border_subtle)
            .child(scope_pill(
                "composer/attach-scope-space",
                lens_name,
                !p.everywhere,
                t,
                |s: &mut State, _tx: &mut Tx| {
                    s.attach.picker.everywhere = false;
                    s.attach.picker.search_limits.clear();
                },
            ))
            .child(scope_pill(
                "composer/attach-scope-everywhere",
                "Everywhere",
                p.everywhere,
                t,
                |s: &mut State, _tx: &mut Tx| {
                    s.attach.picker.everywhere = true;
                    s.attach.picker.search_limits.clear();
                },
            ));
        tab_bar = tab_bar.child(scope_toggle);
    }

    left_col = left_col.child(tab_bar);

    // Scrollable grouped results list
    let mut list_body = col()
        .key("composer/attach-picker-list-inner")
        .role("listbox")
        .label("Attachable items")
        .w_full()
        .padding(4.0)
        .gap(2.0);

    if let Some(err) = &p.search_error {
        let retry_q = query.clone();
        list_body = list_body.child(
            col()
                .w_full()
                .center()
                .gap(8.0)
                .px(12.0)
                .py(24.0)
                .child(
                    text(err.clone())
                        .font(style_sm(400.0))
                        .color(t.destructive)
                        .w_full()
                        .wrap(),
                )
                .child(
                    outline_btn("composer/attach-search-retry", "Retry", t).on_press(
                        move |s: &mut State, _tx: &mut Tx| {
                            run_search(s, retry_q.clone());
                        },
                    ),
                ),
        );
    } else if groups.is_empty() {
        let msg = if !browsing && p.loading_search {
            "Searching…"
        } else if !query.is_empty() {
            "No matches."
        } else if browsing && p.loading_browse {
            "Loading…"
        } else {
            "Nothing to attach yet."
        };
        list_body = list_body.child(
            col()
                .key("composer/attach-empty-notice")
                .w_full()
                .center()
                .px(12.0)
                .py(24.0)
                .child(text(msg).font(style_sm(400.0)).color(t.fg_secondary)),
        );
    } else {
        for g in &groups {
            let mut group_el = col()
                .key(format!("composer/attach-group/{}", g.id))
                .w_full()
                .pt(4.0)
                .gap(1.0)
                .child(
                    text(g.heading.clone())
                        .font(style_xs(500.0))
                        .color(t.muted_foreground)
                        .px(8.0)
                        .py(6.0),
                );

            if let Some((ref state, ref notices)) = g.non_ready {
                for (ni, notice) in notices.iter().enumerate() {
                    let line = match notice.affected {
                        Some(n) => format!("{} ({n})", notice.message),
                        None => notice.message.clone(),
                    };
                    group_el = group_el.child(
                        text(line)
                            .key(format!("composer/attach-notice/{}/{ni}", g.id))
                            .font(style_xs(400.0))
                            .color(t.fg_tertiary)
                            .px(8.0)
                            .pb(4.0)
                            .w_full()
                            .wrap(),
                    );
                }
                if let SearchGroupState::Error(msg) = state {
                    let cat_retry = g.id.clone();
                    let retry_q = query.clone();
                    group_el = group_el.child(
                        row()
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .px(8.0)
                            .pb(8.0)
                            .child(
                                text(msg.clone())
                                    .font(style_xs(400.0))
                                    .color(t.destructive)
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            )
                            .child(
                                outline_btn(
                                    format!("composer/attach-retry/{cat_retry}"),
                                    "Retry",
                                    t,
                                )
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    run_search(s, retry_q.clone());
                                }),
                            ),
                    );
                }
            } else {
                if g.rows.is_empty() {
                    group_el = group_el.child(
                        text("Nothing here yet.")
                            .font(style_xs(400.0))
                            .color(t.fg_tertiary)
                            .px(8.0)
                            .py(8.0),
                    );
                }
                for r in &g.rows {
                    let is_highlighted = current.is_some_and(|c| c.key == r.key);
                    let is_checked = p
                        .selected
                        .iter()
                        .any(|sel| sel.key() == r.attach_ref.key());
                    group_el = group_el.child(picker_row(r, is_highlighted, is_checked, t));
                }

                if g.has_more {
                    let cur_limit = p.search_limits.get(&g.id).copied().unwrap_or(10);
                    let next_limit = match cur_limit {
                        10 => Some(30),
                        30 => Some(50),
                        _ => None,
                    };
                    let footer = match next_limit {
                        Some(next_n) => {
                            let cat_key = g.id.clone();
                            let q_clone = query.clone();
                            row()
                                .px(8.0)
                                .pt(4.0)
                                .pb(8.0)
                                .child(
                                    outline_btn(
                                        format!("composer/attach-more/{}", g.id),
                                        "Show more",
                                        t,
                                    )
                                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                                        s.attach.picker.search_limits.insert(cat_key.clone(), next_n);
                                        run_search(s, q_clone.clone());
                                    }),
                                )
                        }
                        None => row().px(8.0).pt(4.0).pb(8.0).child(
                            text("More matches; refine your query.")
                                .font(style_xs(400.0))
                                .color(t.fg_tertiary),
                        ),
                    };
                    group_el = group_el.child(footer);
                }

                if g.show_archived_footer {
                    let checked = p.show_archived;
                    group_el = group_el.child(
                        row()
                            .key("composer/attach-show-archived")
                            .role("checkbox")
                            .label("Show archived")
                            .checked(checked)
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Pointer)
                            .items_center()
                            .gap(8.0)
                            .px(8.0)
                            .pb(8.0)
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.attach.picker.show_archived = !s.attach.picker.show_archived;
                            })
                            .child(checkbox_box(checked, true, t))
                            .child(
                                text("Show archived")
                                    .font(style_xs(400.0))
                                    .color(t.fg_tertiary),
                            ),
                    );
                }
            }

            list_body = list_body.child(group_el);
        }
    }

    let scroll_list = col()
        .key("composer/attach-picker-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list_body);

    left_col = left_col.child(scroll_list);

    // Desktop footer bar (`selected` chips + `Done` button)
    let mut footer_row = row()
        .key("composer/attach-picker-footer")
        .w_full()
        .min_h(40.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border);

    if p.selected.is_empty() {
        footer_row = footer_row.child(spacer());
    } else {
        let mut chips = row()
            .grow(1.0)
            .min_w(0.0)
            .flex_wrap()
            .items_center()
            .gap(4.0)
            .child(
                text(format!("{} selected", p.selected.len()))
                    .font(style_xs(400.0))
                    .color(t.fg_secondary),
            );
        for sel in &p.selected {
            let sel_key = sel.key();
            let sel_title = sel.title.clone();
            chips = chips.child(
                row()
                    .key(format!("composer/attach-sel/{sel_key}"))
                    .max_w(160.0)
                    .items_center()
                    .gap(4.0)
                    .px(8.0)
                    .py(2.0)
                    .radius(9999.0)
                    .fill(t.bg_layer_2)
                    .child(
                        text(sel_title.clone())
                            .font(style_xs(400.0))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        el().key(format!("composer/attach-desel/{sel_key}"))
                            .role("button")
                            .label(format!("Deselect {sel_title}"))
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Pointer)
                            .size(16.0, 16.0)
                            .center()
                            .radius(9999.0)
                            .hover_fill(t.bg_layer_3)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                s.attach.picker.selected.retain(|r| r.key() != sel_key);
                            })
                            .child(icons::x(10.0, t.fg_secondary)),
                    ),
            );
        }
        footer_row = footer_row.child(chips);
    }

    let can_done = !p.selected.is_empty();
    let done_btn = el()
        .key("composer/attach-picker-done")
        .role("button")
        .label("Done")
        .focusable(can_done)
        .disabled(!can_done)
        .press_on_return()
        .cursor(if can_done {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .h(32.0)
        .px(12.0)
        .center()
        .radius(t.radius - 2.0)
        .fill(t.primary)
        .opacity(if can_done { 1.0 } else { 0.45 })
        .hover_brightness(if can_done { 1.08 } else { 1.0 })
        .on_press(|s: &mut State, tx: &mut Tx| {
            commit_attach(s, None, tx);
        })
        .child(text("Done").font(style_xs(500.0)).color(t.primary_foreground));

    left_col = left_col.child(footer_row.child(done_btn));

    let mut content = row()
        .key("composer/attach-picker")
        .role("dialog")
        .label("Attach")
        .w(pop_w)
        .h(pop_h)
        .min_h(0.0)
        .radius(t.radius)
        .clip_rounded(t.radius)
        .fill(t.popover)
        .border(1.0, t.border)
        .shadow(8.0, 24.0, t.fg_primary.alpha(0.16))
        .anchored_fit("composer/box", Side::Top, Align::Start, 8.0)
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            attach_picker_handle_key(s, ev, tx)
        })
        .on_escape(|s: &mut State, tx: &mut Tx| {
            dismiss_picker(s, tx);
        })
        .child(left_col);

    // Only trap clicks outside in Menu mode; in quiet `@` mode the user keeps typing in composer.
    if !quiet {
        content = content.modal_tx(true, |s: &mut State, tx: &mut Tx| {
            dismiss_picker(s, tx);
        });
    }

    if show_preview {
        content = content.child(preview_aside(current, t));
    }

    content
}

// ---- Picker row & preview pane helpers ----------------------------------------------------------

fn picker_row(
    r: &PickerRowData,
    highlighted: bool,
    checked: bool,
    t: &crate::theme::Tok,
) -> El {
    let row_clone_click = r.clone();
    let row_clone_toggle = r.clone();
    let row_key = format!("composer/attach-row/{}", r.key);

    let mut title_line = row().w_full().min_w(0.0).items_center().gap(6.0);
    if let Some(m) = &r.mention {
        title_line = title_line.child(
            el().px(6.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .child(
                    text(m.key.clone())
                        .font(style_xs_mono(500.0))
                        .color(t.fg_accent),
                ),
        );
    }
    title_line = title_line.child(
        text(r.attach_ref.title.clone())
            .font(style_sm(400.0))
            .color(t.fg_primary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if r.archived {
        title_line = title_line.child(
            text("Archived")
                .font(style_xs(400.0))
                .color(t.fg_tertiary),
        );
    }

    let text_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(title_line)
        .child(
            text(r.attach_ref.meta.clone())
                .font(style_xs(400.0))
                .color(t.fg_tertiary)
                .truncate()
                .w_full(),
        );

    let mut row_el = row()
        .key(row_key)
        .role("option")
        .label(r.attach_ref.title.clone())
        .focus_selected(highlighted)
        .hover_group()
        .cursor(Cursor::Pointer)
        .w_full()
        .min_h(44.0)
        .items_center()
        .gap(12.0)
        .px(8.0)
        .py(6.0)
        .radius(t.radius - 2.0)
        .fill(if highlighted {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            commit_attach(s, Some(&row_clone_click), tx);
        })
        .child(row_icon(r, 16.0, t.fg_secondary))
        .child(text_col);

    for badge in &r.badges {
        row_el = row_el.child(
            el().px(6.0)
                .py(2.0)
                .radius(9999.0)
                .fill(t.bg_layer_2)
                .child(
                    text(badge.clone())
                        .font(style_10(400.0))
                        .color(t.fg_secondary),
                ),
        );
    }

    // Desktop multi-select checkbox (omitted for task mentions, matching `AttachPicker.tsx:715`)
    if r.mention.is_none() {
        let cb_label = if checked {
            format!("Deselect {}", r.attach_ref.title)
        } else {
            format!("Select {}", r.attach_ref.title)
        };
        let mut cb = el()
            .key(format!("composer/attach-check/{}", r.key))
            .role("button")
            .label(cb_label)
            .checked(checked)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                toggle_selected(s, &row_clone_toggle);
            })
            .child(checkbox_box(checked, highlighted, t));
        if !checked && !highlighted {
            cb = cb.group_opacity(0.0, 1.0);
        }
        row_el = row_el.child(cb);
    }

    row_el
}

fn checkbox_box(checked: bool, visible: bool, t: &crate::theme::Tok) -> El {
    let mut bx = el()
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .fill(if checked {
            t.fg_accent
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if checked {
                t.fg_accent
            } else if visible {
                t.border
            } else {
                t.border
            },
        );
    if checked {
        bx = bx.child(icons::check(12.0, t.primary_foreground));
    }
    bx
}

fn preview_aside(current: Option<&PickerRowData>, t: &crate::theme::Tok) -> El {
    let mut aside = col()
        .key("composer/attach-picker-preview")
        .role("region")
        .label("Preview")
        .w(280.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border)
        .scroll(ScrollSpec { stick_bottom: false });

    let Some(r) = current else {
        return aside.center().child(
            text("Highlight a row to preview it.")
                .font(style_xs(400.0))
                .color(t.fg_tertiary),
        );
    };

    aside = aside.child(
        row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(row_icon(r, 16.0, t.fg_secondary))
            .child(
                text(r.attach_ref.title.clone())
                    .font(style_sm(500.0))
                    .color(t.fg_primary)
                    .w(232.0)
                    .wrap(),
            ),
    );

    if let Some(preview_path) = &r.artifact_preview_path
        && let Some(px) = cached_artifact_preview(preview_path)
    {
        aside = aside.child(artifact_preview_thumb(&px, t));
    }

    if !r.attach_ref.meta.is_empty() {
        aside = aside.child(
            text(r.attach_ref.meta.clone())
                .font(style_xs(400.0))
                .color(t.fg_secondary)
                .w(256.0)
                .wrap(),
        );
    }

    aside = aside.child(
        text(r.attach_ref.kind.label())
            .font(style_xs(400.0))
            .color(t.fg_tertiary),
    );

    if !r.badges.is_empty() {
        aside = aside.child(
            text(r.badges.join(" · "))
                .font(style_xs(400.0))
                .color(t.fg_tertiary),
        );
    }

    let open_target = r.attach_ref.clone();
    aside
        .child(spacer())
        .child(
            outline_btn("composer/attach-preview-open", "Open", t)
                .w_full()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.attach.close_picker();
                    open_ref(s, &open_target, tx);
                }),
        )
}

fn artifact_preview_thumb(px: &Pixels, t: &crate::theme::Tok) -> El {
    el().w_full()
        .h(160.0)
        .radius(t.radius - 2.0)
        .clip_rounded(t.radius - 2.0)
        .fill(t.bg_layer_2)
        .pixels_fit(px, SurfaceFit::Fit)
        .surface_anchor(Align::Center, Align::Start)
}

fn scope_pill(
    key: &'static str,
    label: &str,
    active: bool,
    t: &crate::theme::Tok,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("radio")
        .label(label)
        .checked(active)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(24.0)
        .px(8.0)
        .center()
        .radius(9999.0)
        .fill(if active { t.accent } else { Color::TRANSPARENT })
        .hover_fill(if active { t.accent } else { t.accent.alpha(0.5) })
        .on_press(on_press)
        .child(
            text(label)
                .font(style_11(if active { 500.0 } else { 400.0 }))
                .color(if active {
                    t.foreground
                } else {
                    t.fg_secondary
                }),
        )
}

fn outline_btn(key: impl Into<String>, label: &str, t: &crate::theme::Tok) -> El {
    el().key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(32.0)
        .px(12.0)
        .center()
        .radius(t.radius - 2.0)
        .fill(Color::TRANSPARENT)
        .border(1.0, t.border)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .child(text(label).font(style_xs(500.0)).color(t.fg_primary))
}

/// Convenience helper for opening the picker from `+` → `Attach…` and triggering browse fetches.
pub fn open_menu_and_load(s: &mut State, tx: &mut Tx) {
    s.attach.open_picker_menu(tx);
    load_browse_sources(s);
}
