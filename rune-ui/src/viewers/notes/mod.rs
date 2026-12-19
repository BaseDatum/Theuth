//! Notes & Boards viewer (`routes/notes.tsx`, `routes/notes_.$id.tsx`, `components/notes/*`).
//!
//! Frozen seams (`CONTRACT.md`):
//! - `NoteViewUi` (all 12 frozen `pub` fields preserved verbatim)
//! - `NotesState` (all 6 frozen `pub` fields preserved verbatim)
//! - `start`, `ensure_list_loaded`, `ensure_loaded`, `on_event`, `poll`, `on_key`,
//!   `view_list`, `view_detail`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod chat_picker;
pub mod create;
pub mod export_menu;
pub mod groups;
pub mod move_note;
pub mod note_chat;
pub mod note_outline;
pub mod note_page;
pub mod notes_list;
pub mod server_chip;
pub mod stats;
pub mod wide_layout;

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, Key, KeyEvent, TextEdit, Tx};

use crate::app::{Route, State};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::{NoticeItem, NoticeKind};
use crate::viewers::notes::groups::{NotesGroupBy, NotesKindFilter};
use crate::wire::types::{DocKind, DocSummary, SnapshotInfo};
use crate::wire::{self, methods};

/// Per-note UI state (`CONTRACT.md` frozen seam: first 12 `pub` fields preserved verbatim).
#[derive(Clone, Debug, Default)]
pub struct NoteViewUi {
    // ---- Frozen fields (DO NOT rename or remove) ----
    pub editing_board: bool,
    pub outline_open: bool,
    pub history_open: bool,
    pub chat_open: bool,
    pub wide_layout: bool,
    pub title_draft: Option<String>,
    pub snapshots: Vec<SnapshotInfo>,
    pub preview_snapshot_id: Option<String>,
    pub preview_markdown: Option<String>,
    pub export_menu_open: bool,
    pub move_dialog_open: bool,
    pub delete_confirm: bool,

    // ---- Extended per-note UI state ----
    pub title_edit: TextEdit,
    pub pending_title_focus: bool,
    pub active_heading_id: Option<String>,
    pub highlight_heading_id: Option<String>,
    pub highlight_until_ms: f64,

    // Snapshots drawer state
    pub snapshots_loading: bool,
    pub snapshots_error: Option<String>,
    pub preview_loading: bool,
    pub preview_error: Option<String>,
    pub restore_confirm_name: Option<String>,
    pub restoring: bool,

    // Linked chat panel state
    pub linked_session_id: Option<String>,
    pub linked_session_attached: Option<String>,
    pub chat_draft: TextEdit,
    pub chat_sending: bool,

    // Attach-to-chat picker modal state
    pub chat_picker_open: bool,
    pub chat_picker_query: TextEdit,

    // Move-to-project dialog & mesh home state
    pub move_query: TextEdit,
    pub move_saving: bool,
    pub move_error: Option<String>,
    pub mesh_moving: bool,
    pub home_engine: Option<String>,
    pub server_engine: Option<String>,
    pub dual_engine: Option<String>,

    // Export in-flight guard
    pub exporting: bool,
}

/// Root Notes & Boards state stored on `State::viewers.notes`
/// (`CONTRACT.md` frozen seam: first 6 `pub` fields preserved verbatim).
#[derive(Default)]
pub struct NotesState {
    // ---- Frozen fields (DO NOT rename or remove) ----
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub docs: Vec<DocSummary>,
    pub list_query: String,
    pub by_id: BTreeMap<String, NoteViewUi>,

    // ---- Extended list & global notes UI state ----
    pub list_search_edit: TextEdit,
    pub list_kind_filter: NotesKindFilter,
    pub list_group_by: NotesGroupBy,
    pub pinned_ids: BTreeSet<String>,
    pub collapsed_groups: BTreeSet<String>,
    pub list_renaming_id: Option<String>,
    pub list_rename_edit: TextEdit,
    pub list_move_doc_id: Option<String>,
    pub list_delete_doc_id: Option<String>,
    pub creating: bool,
    pub default_wide_layout: bool,
    pub active_doc_id: Option<String>,
}

impl NotesState {
    /// Get or create per-document UI state, inheriting the user's preferred wide-layout setting.
    pub fn ui_mut(&mut self, doc_id: &str) -> &mut NoteViewUi {
        let default_wide = self.default_wide_layout;
        self.by_id.entry(doc_id.to_owned()).or_insert_with(|| {
            let mut ui = NoteViewUi::default();
            ui.wide_layout = default_wide;
            ui
        })
    }
}

/// Lifecycle startup hook (`CONTRACT.md` frozen seam).
pub fn start(_s: &mut State) {}

/// Ensure the Notes & Boards list has been loaded via `methods::DocList` (`CONTRACT.md` frozen seam).
pub fn ensure_list_loaded(s: &mut State) {
    if s.viewers.notes.list_loaded || s.viewers.notes.list_loading {
        return;
    }
    reload_list(s);
}

/// Force-reload notes and boards from the engine (`doc_list(Note)` + `doc_list(Board)`).
pub fn reload_list(s: &mut State) {
    s.viewers.notes.list_loading = true;
    s.viewers.notes.list_error = None;

    // Fetch notes and boards in two typed calls (matching `useNotes.ts` `doc_list('note', 500)`
    // and `doc_list('board', 500)`) and merge them into `s.viewers.notes.docs`.
    s.rpc.call::<methods::DocList>(
        (Some(DocKind::Note), Some(500)),
        move |st: &mut State, res, _tx: &mut Tx| match res {
            Ok(notes) => {
                merge_kind_docs(st, DocKind::Note, notes);
                st.viewers.notes.list_loaded = true;
                st.viewers.notes.list_loading = false;
                st.viewers.notes.list_error = None;
            }
            Err(err) => {
                st.viewers.notes.list_loading = false;
                if st.viewers.notes.docs.is_empty() {
                    st.viewers.notes.list_error = Some(err.message);
                }
            }
        },
    );

    s.rpc.call::<methods::DocList>(
        (Some(DocKind::Board), Some(500)),
        move |st: &mut State, res, _tx: &mut Tx| {
            if let Ok(boards) = res {
                merge_kind_docs(st, DocKind::Board, boards);
                st.viewers.notes.list_loaded = true;
            }
        },
    );
}

fn merge_kind_docs(s: &mut State, kind: DocKind, incoming: Vec<DocSummary>) {
    s.viewers.notes.docs.retain(|d| d.kind != kind);
    s.viewers.notes.docs.extend(incoming);
    s.viewers
        .notes
        .docs
        .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
}

/// Insert or replace a single `DocSummary` in `NotesState::docs`, maintaining newest-first order.
pub fn upsert_doc_summary(s: &mut State, summary: DocSummary) {
    if let Some(existing) = s.viewers.notes.docs.iter_mut().find(|d| d.id == summary.id) {
        *existing = summary;
    } else {
        s.viewers.notes.docs.push(summary);
    }
    s.viewers
        .notes
        .docs
        .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
}

/// Ensure a specific note/board document is open and hydrated (`CONTRACT.md` frozen seam).
pub fn ensure_loaded(s: &mut State, doc_id: &str, tx: &mut Tx) {
    ensure_list_loaded(s);
    s.viewers.notes.active_doc_id = Some(doc_id.to_owned());
    let _ = s.viewers.notes.ui_mut(doc_id);
    crate::doc_sync::ensure_open(s, doc_id, tx);
    let is_board = s
        .viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .is_some_and(|d| d.kind == DocKind::Board)
        || s.doc_sync
            .channels
            .get(doc_id)
            .and_then(|c| c.meta.as_ref())
            .is_some_and(|m| m.kind == "board");
    if is_board {
        crate::viewers::board::ensure_verified(s, doc_id);
    }

    // Sync home/server/dual metadata from `DocOpen` if not already known.
    let need_meta = s
        .viewers
        .notes
        .by_id
        .get(doc_id)
        .is_some_and(|u| u.server_engine.is_none() && u.home_engine.is_none());
    if need_meta && s.pickers.mesh.is_some() {
        let id = doc_id.to_owned();
        s.rpc.call::<methods::DocOpen>(
            (id.clone(), None),
            move |st: &mut State, res, _tx2: &mut Tx| {
                if let Ok(opened) = res {
                    let ui = st.viewers.notes.ui_mut(&id);
                    ui.home_engine = opened.meta.home;
                    ui.server_engine = opened.server.or(opened.meta.served_by);
                    ui.dual_engine = opened.dual;
                }
            },
        );
    }
}

/// Rename a document via `methods::DocRename`, updating local state & tile titles immediately.
pub fn rename_doc(s: &mut State, doc_id: &str, new_title: String, _tx: &mut Tx) {
    let trimmed = new_title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }

    if let Some(doc) = s.viewers.notes.docs.iter_mut().find(|d| d.id == doc_id) {
        doc.title = trimmed.clone();
    }
    if let Some(ch) = s.doc_sync.channels.get_mut(doc_id)
        && let Some(ref mut meta) = ch.meta
    {
        meta.title = trimmed.clone();
    }
    sync_tile_titles(s, doc_id, &trimmed);

    let id = doc_id.to_owned();
    s.rpc.call::<methods::DocRename>(
        (id.clone(), trimmed),
        move |st: &mut State, res, _tx2: &mut Tx| {
            if let Err(err) = res {
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Error,
                        text: "Could not rename note".to_owned(),
                        detail: Some(err.message),
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
                reload_list(st);
            }
        },
    );
}

fn sync_tile_titles(s: &mut State, doc_id: &str, title: &str) {
    let target_path = format!("/notes/{doc_id}");
    let matching_tiles: Vec<crate::panes::TileId> = s
        .library
        .view_tile_history
        .iter()
        .filter_map(|(tile_id, stack)| {
            let cur = stack.last()?;
            if cur == &target_path || cur.starts_with(&format!("{target_path}?")) {
                Some(tile_id.clone())
            } else {
                None
            }
        })
        .collect();
    for tile_id in matching_tiles {
        crate::library::router::set_tile_title(s, &tile_id, title);
    }
}

/// Delete a document via `methods::DocDelete`, removing it from the list and optionally
/// navigating away when deleted from the detail page.
pub fn delete_doc(
    s: &mut State,
    doc_id: &str,
    navigate_after: Option<(ViewHost, String)>,
    tx: &mut Tx,
) {
    let id = doc_id.to_owned();
    let _ = tx;
    s.rpc.call::<methods::DocDelete>(
        (id.clone(),),
        move |st: &mut State, res, tx2: &mut Tx| match res {
            Ok(()) => {
                st.viewers.notes.docs.retain(|d| d.id != id);
                st.viewers.notes.pinned_ids.remove(&id);
                st.viewers.notes.by_id.remove(&id);
                if st.viewers.notes.active_doc_id.as_deref() == Some(id.as_str()) {
                    st.viewers.notes.active_doc_id = None;
                }
                crate::doc_sync::release(st, &id);
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Done,
                        text: "Moved note to trash".to_owned(),
                        detail: None,
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
                if let Some((host, back_path)) = navigate_after {
                    navigate_in_host(st, &host, &back_path, tx2);
                }
            }
            Err(err) => {
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Error,
                        text: "Could not delete note".to_owned(),
                        detail: Some(err.message),
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
            }
        },
    );
}

/// Undo the last agent edit on `doc_id` via `methods::DocUndoAgent`.
pub fn undo_agent_edit(s: &mut State, doc_id: &str) {
    let id = doc_id.to_owned();
    s.rpc
        .call::<methods::DocUndoAgent>((id,), move |st: &mut State, res, _tx: &mut Tx| match res {
            Ok(()) => {
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Done,
                        text: "Reverted last agent edit".to_owned(),
                        detail: None,
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
            }
            Err(err) => {
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Error,
                        text: "Could not undo agent edit".to_owned(),
                        detail: Some(err.message),
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
            }
        });
}

/// Open the Snapshots history dialog and fetch the snapshot list.
pub fn open_history(s: &mut State, doc_id: &str) {
    {
        let ui = s.viewers.notes.ui_mut(doc_id);
        ui.history_open = true;
        ui.restore_confirm_name = None;
    }
    fetch_snapshots(s, doc_id);
}

/// Fetch snapshot metadata via `methods::DocSnapshots` and automatically preview the newest.
pub fn fetch_snapshots(s: &mut State, doc_id: &str) {
    {
        let ui = s.viewers.notes.ui_mut(doc_id);
        ui.snapshots_loading = true;
        ui.snapshots_error = None;
    }
    let id = doc_id.to_owned();
    s.rpc
        .call::<methods::DocSnapshots>((id.clone(),), move |st: &mut State, res, _tx: &mut Tx| {
            match res {
                Ok(mut list) => {
                    list.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
                    let auto_select = {
                        let ui = st.viewers.notes.ui_mut(&id);
                        ui.snapshots_loading = false;
                        ui.snapshots_error = None;
                        ui.snapshots = list;
                        let current_valid = ui
                            .preview_snapshot_id
                            .as_deref()
                            .is_some_and(|cur| ui.snapshots.iter().any(|s| s.name == cur));
                        if !current_valid {
                            ui.snapshots.first().map(|s| s.name.clone())
                        } else {
                            ui.preview_snapshot_id.clone()
                        }
                    };
                    if let Some(snap_name) = auto_select {
                        select_snapshot(st, &id, &snap_name);
                    }
                }
                Err(err) => {
                    let ui = st.viewers.notes.ui_mut(&id);
                    ui.snapshots_loading = false;
                    ui.snapshots_error = Some(err.message);
                }
            }
        });
}

/// Select a snapshot and fetch its rendered Markdown preview via `methods::DocSnapshotMarkdown`.
pub fn select_snapshot(s: &mut State, doc_id: &str, snap_name: &str) {
    {
        let ui = s.viewers.notes.ui_mut(doc_id);
        ui.preview_snapshot_id = Some(snap_name.to_owned());
        ui.preview_loading = true;
        ui.preview_error = None;
        ui.restore_confirm_name = None;
    }
    let id = doc_id.to_owned();
    let target = snap_name.to_owned();
    s.rpc.call::<methods::DocSnapshotMarkdown>(
        (id.clone(), target.clone()),
        move |st: &mut State, res, _tx: &mut Tx| {
            let ui = st.viewers.notes.ui_mut(&id);
            if ui.preview_snapshot_id.as_deref() != Some(target.as_str()) {
                return;
            }
            ui.preview_loading = false;
            match res {
                Ok(md) => {
                    ui.preview_markdown = Some(md);
                    ui.preview_error = None;
                }
                Err(err) => {
                    ui.preview_markdown = None;
                    ui.preview_error = Some(err.message);
                }
            }
        },
    );
}

/// Restore `snap_name` into `doc_id` via `methods::DocRestore`, re-syncing the open doc channel.
pub fn restore_snapshot(s: &mut State, doc_id: &str, snap_name: &str, _tx: &mut Tx) {
    s.viewers.notes.ui_mut(doc_id).restoring = true;
    let id = doc_id.to_owned();
    let target = snap_name.to_owned();
    s.rpc.call::<methods::DocRestore>(
        (id.clone(), target),
        move |st: &mut State, res, tx2: &mut Tx| {
            let ui = st.viewers.notes.ui_mut(&id);
            ui.restoring = false;
            match res {
                Ok(()) => {
                    ui.restore_confirm_name = None;
                    ui.history_open = false;
                    crate::doc_sync::ensure_open(st, &id, tx2);
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: "Restored snapshot".to_owned(),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: "Could not restore snapshot".to_owned(),
                            detail: Some(err.message),
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
            }
        },
    );
}

/// Handle live engine events (`Event::DocumentChanged`, `Event::DocumentSharing`)
/// (`CONTRACT.md` frozen seam).
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    match ev {
        wire::Event::DocumentChanged(ch) => {
            if !matches!(ch.kind, DocKind::Note | DocKind::Board) {
                return;
            }
            if ch.deleted {
                s.viewers.notes.docs.retain(|d| d.id != ch.doc);
                s.viewers.notes.pinned_ids.remove(&ch.doc);
                return;
            }
            if let Some(existing) = s.viewers.notes.docs.iter_mut().find(|d| d.id == ch.doc) {
                existing.title = ch.title.clone();
                existing.updated_ms = ch.updated_ms;
                existing.kind = ch.kind;
            } else {
                // Unknown newly created doc: fetch the full list to pick up project & byte size.
                reload_list(s);
            }
            s.viewers
                .notes
                .docs
                .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
            sync_tile_titles(s, &ch.doc, &ch.title);
        }
        wire::Event::DocumentSharing(_sh) => {
            // Live sharing metadata updates are reflected through `doc_sync` awareness.
        }
        _ => {}
    }
}

/// Periodic animation/focus poll (`CONTRACT.md` frozen seam).
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let mut focus_doc: Option<String> = None;

    for (doc_id, ui) in &mut s.viewers.notes.by_id {
        if ui.pending_title_focus {
            ui.pending_title_focus = false;
            focus_doc = Some(doc_id.clone());
            changed = true;
        }
        if ui.highlight_heading_id.is_some() && ui.highlight_until_ms > 0.0 && now >= ui.highlight_until_ms {
            ui.highlight_heading_id = None;
            ui.highlight_until_ms = 0.0;
            changed = true;
        }
    }

    if let Some(doc_id) = focus_doc {
        let cur = s
            .viewers
            .notes
            .docs
            .iter()
            .find(|d| d.id == doc_id)
            .map(|d| d.title.clone())
            .unwrap_or_default();
        let ui = s.viewers.notes.ui_mut(&doc_id);
        ui.title_draft = Some(cur.clone());
        ui.title_edit = TextEdit::new(&cur);
        tx.focus_when_shown(format!("notes/{doc_id}/title-input"), true);
    }

    changed
}

fn current_active_note_id(s: &State) -> Option<String> {
    if let Route::View(ref path) = s.route
        && let Some(rest) = path.strip_prefix("/notes/")
    {
        let id = rest.split(['?', '#']).next().unwrap_or("").trim();
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    s.viewers.notes.active_doc_id.clone()
}

/// Global keyboard shortcuts for the active note (`⇧⌘O` outline, `⇧⌘U` wide layout,
/// and ↑/↓/Home/End navigation inside the Snapshots history dialog) (`CONTRACT.md` frozen seam).
pub fn on_key(s: &mut State, k: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(doc_id) = current_active_note_id(s) else {
        return false;
    };

    // Snapshot history keyboard navigation when open
    if let Some(ui) = s.viewers.notes.by_id.get(&doc_id)
        && ui.history_open
        && !ui.snapshots.is_empty()
    {
        let cur_idx = ui
            .preview_snapshot_id
            .as_deref()
            .and_then(|cur| ui.snapshots.iter().position(|sn| sn.name == cur))
            .unwrap_or(0);
        let len = ui.snapshots.len();
        let next_idx = match k.key {
            Key::Down => Some((cur_idx + 1).min(len - 1)),
            Key::Up => Some(cur_idx.saturating_sub(1)),
            Key::Home => Some(0),
            Key::End => Some(len - 1),
            _ => None,
        };
        if let Some(idx) = next_idx
            && idx != cur_idx
            && let Some(target) = ui.snapshots.get(idx).map(|sn| sn.name.clone())
        {
            select_snapshot(s, &doc_id, &target);
            return true;
        }
    }

    if note_outline::is_outline_key(k) {
        let u = s.viewers.notes.ui_mut(&doc_id);
        u.outline_open = !u.outline_open;
        return true;
    }

    if wide_layout::is_wide_key(k) {
        let next = {
            let u = s.viewers.notes.ui_mut(&doc_id);
            u.wide_layout = !u.wide_layout;
            u.wide_layout
        };
        s.viewers.notes.default_wide_layout = next;
        return true;
    }

    false
}

/// Frozen seam (`CONTRACT.md`): render the `/notes` & `/boards` index list view.
pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    notes_list::view(s, cx, host)
}

/// Frozen seam (`CONTRACT.md`): render the `/notes/:id` note/board detail view.
pub fn view_detail(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    edit: bool,
    notebook_id: Option<&str>,
    host: &ViewHost,
) -> El {
    note_page::view(s, cx, doc_id, edit, notebook_id, host)
}
