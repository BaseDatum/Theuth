//! `LibraryPopover` (search, quick-create Note/Board/Whiteboard/Deck/Terminal, section links +
//! isolated Secrets Vault, Recent items across library sources, `OpenModeMenu`, drag-to-pane),
//! expanded Library row, and collapsed rail Library icon trigger.
//!
//! Ports `components/sidebar/LibraryPopover.tsx` + Surface 4 Library parity (`CONTRACT.md` §L.8).
//! Owned by the `sidebar-library-parity` lane.

#![allow(dead_code)]

use std::collections::HashSet;
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, Drag, El, Key, KeyEvent, LoopSpec, Mods, Phase, ScrollSpec, Side,
    TextEdit, Tx, col, el, row, text, text_input,
};
use serde_json::{Map, Value, json};

use crate::app::{Route, State};
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::library::sources_registry::{LibraryItemType, LibraryRow};
use crate::new_chat::pickers::{active_space_default_project, archived_project_names};
use crate::panes::{DragPayload, DropEdge, PopoutTarget, TileKind, TileRecord};
use crate::sidebar::{chrome, create_terminal, decks, whiteboards, workspaces};
use crate::theme::{self, radius, tok, weight};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item,
    dropdown_menu_with,
};
use crate::ui::popover::{PopoverProps, popover_with};
use crate::wire::Event;
use crate::wire::methods;
use crate::wire::types::{DocKind, DocSummary};

/// Maximum number of recent items shown in the popover when the search query is empty.
const RECENT_CAP: usize = 6;

/// Maximum number of search matches rendered inside the popover scroll list.
const SEARCH_CAP: usize = 20;

/// Drag slop threshold in window points before committing a sidebar-to-pane drag gesture.
const DRAG_SLOP_PT: f32 = 6.0;

/// Active view inside `LibraryPopover`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibrarySubView {
    #[default]
    Main,
    CreateTerminal,
}

/// User-created terminal session remembered by the Library popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTerminalItem {
    pub shell: String,
    pub engine: String,
    pub name: String,
    pub created_ms: u64,
}

/// Logical kind of a quick-create / recent entry inside `LibraryPopover`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LibraryItemKind {
    Note,
    Board,
    Whiteboard,
    Deck,
    Terminal,
}

impl LibraryItemKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Board => "board",
            Self::Whiteboard => "whiteboard",
            Self::Deck => "deck",
            Self::Terminal => "terminal",
        }
    }

    pub fn type_badge(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Board => "Board",
            Self::Whiteboard => "Whiteboard",
            Self::Deck => "Deck",
            Self::Terminal => "Terminal",
        }
    }

    pub fn new_label(self) -> &'static str {
        match self {
            Self::Note => "New note",
            Self::Board => "New board",
            Self::Whiteboard => "New whiteboard",
            Self::Deck => "New deck",
            Self::Terminal => "New terminal",
        }
    }

    pub fn new_search_haystack(self) -> &'static str {
        match self {
            Self::Note => "new note document markdown",
            Self::Board => "new board code excerpt markdown",
            Self::Whiteboard => "new whiteboard canvas drawing",
            Self::Deck => "new deck dashboard live",
            Self::Terminal => "new terminal shell pty console",
        }
    }
}

/// Target opening surface resolved from pointer/keyboard modifiers (`LibraryPopover.tsx` +
/// `CONTRACT.md` §L.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenMode {
    #[default]
    Tab,
    Replace,
    Pane,
    Window,
}

impl OpenMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tab => "tab",
            Self::Replace => "replace",
            Self::Pane => "pane",
            Self::Window => "window",
        }
    }
}

/// Resolve an [`OpenMode`] from keyboard/pointer modifier keys:
/// - `Shift` -> popout new window
/// - `Cmd` / `Ctrl` / `Alt` -> open in split pane
/// - none -> open in active pane / route
pub fn resolve_open_mode(mods: Mods) -> OpenMode {
    if mods.shift {
        OpenMode::Window
    } else if mods.cmd || mods.ctrl || mods.alt {
        OpenMode::Pane
    } else {
        OpenMode::Tab
    }
}

/// Explicit Trellis drop placement produced by pointer drag-and-drop onto a pane edge/tabbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropPlacement {
    pub target: String,
    pub edge: DropEdge,
}

/// Normalized opening target shared by `LibraryPopover`, `CreateTerminal`, `Decks`, and `Whiteboards`.
#[derive(Clone, Debug)]
pub struct LibraryTarget {
    pub path: String,
    pub title: String,
    pub payload: DragPayload,
    pub popout_kind: TileKind,
    pub popout_key: String,
    pub popout_props: Value,
}

/// Build a [`LibraryTarget`] for a Library section or view route (e.g. `/library`, `/decks/<id>`).
pub fn view_target(path: impl Into<String>, title: impl Into<String>) -> LibraryTarget {
    let path = path.into();
    let title = title.into();
    let mut props = Map::new();
    props.insert("path".to_owned(), Value::String(path.clone()));
    if !title.trim().is_empty() {
        props.insert("title".to_owned(), Value::String(title.clone()));
    }
    LibraryTarget {
        payload: DragPayload::View {
            path: path.clone(),
            title: title.clone(),
        },
        popout_kind: TileKind::View,
        popout_key: path.clone(),
        popout_props: Value::Object(props),
        path,
        title,
    }
}

/// Build a [`LibraryTarget`] for a Note or markdown Board (`/notes/<id>`).
pub fn note_target(doc_id: &str, title: &str, edit: bool) -> LibraryTarget {
    let label = if title.trim().is_empty() {
        "Untitled"
    } else {
        title.trim()
    };
    let path = if edit {
        format!("/notes/{doc_id}?edit=1")
    } else {
        format!("/notes/{doc_id}")
    };
    let props = json!({
        "docId": doc_id,
        "id": doc_id,
        "path": path,
        "edit": edit,
    });
    LibraryTarget {
        path,
        title: label.to_owned(),
        payload: DragPayload::Tile {
            kind: TileKind::Note,
            props: props.clone(),
            key: Some(doc_id.to_owned()),
            title: label.to_owned(),
        },
        popout_kind: TileKind::Note,
        popout_key: doc_id.to_owned(),
        popout_props: props,
    }
}

/// Build a [`LibraryTarget`] for a Whiteboard canvas (`/whiteboards/<id>`).
pub fn whiteboard_target(doc_id: &str, title: &str) -> LibraryTarget {
    let label = if title.trim().is_empty() {
        "Untitled whiteboard"
    } else {
        title.trim()
    };
    let path = format!("/whiteboards/{doc_id}");
    let props = json!({
        "boardId": doc_id,
        "docId": doc_id,
        "id": doc_id,
        "path": path,
    });
    LibraryTarget {
        path,
        title: label.to_owned(),
        payload: DragPayload::Tile {
            kind: TileKind::Whiteboard,
            props: props.clone(),
            key: Some(doc_id.to_owned()),
            title: label.to_owned(),
        },
        popout_kind: TileKind::Whiteboard,
        popout_key: doc_id.to_owned(),
        popout_props: props,
    }
}

/// Build a [`LibraryTarget`] for a Deck (`/decks/<id>`).
pub fn deck_target(deck_id: &str, title: &str) -> LibraryTarget {
    let label = if title.trim().is_empty() {
        "Untitled deck"
    } else {
        title.trim()
    };
    let path = format!("/decks/{deck_id}");
    let props = json!({
        "path": path,
        "title": label,
        "deckId": deck_id,
    });
    LibraryTarget {
        path: path.clone(),
        title: label.to_owned(),
        payload: DragPayload::View {
            path: path.clone(),
            title: label.to_owned(),
        },
        popout_kind: TileKind::View,
        popout_key: path,
        popout_props: props,
    }
}

/// Percent-encode a single path segment or query value for terminal route URLs.
pub(crate) fn encode_url_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Build a [`LibraryTarget`] for an interactive user terminal (`TileKind::Terminals` +
/// `/terminal/<engine>/<shell>`).
pub fn terminal_target(
    engine: &str,
    shell: &str,
    name: &str,
    cwd: Option<&str>,
    project: Option<&str>,
    shell_program: Option<&str>,
) -> LibraryTarget {
    let label = if name.trim().is_empty() {
        "Terminal"
    } else {
        name.trim()
    };
    let eng_seg = if engine.trim().is_empty() {
        "local"
    } else {
        engine.trim()
    };
    let key = format!("{eng_seg}/{shell}");
    let mut path = format!(
        "/terminal/{}/{}?name={}",
        encode_url_component(eng_seg),
        encode_url_component(shell),
        encode_url_component(label),
    );
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("&cwd=");
        path.push_str(&encode_url_component(dir));
    }
    if let Some(proj) = project.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("&project=");
        path.push_str(&encode_url_component(proj));
    }
    if let Some(sh) = shell_program.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("&shell=");
        path.push_str(&encode_url_component(sh));
    }
    let mut props = Map::new();
    props.insert("id".to_owned(), Value::String(key.clone()));
    props.insert("ptyId".to_owned(), Value::String(shell.to_owned()));
    props.insert("shell".to_owned(), Value::String(shell.to_owned()));
    props.insert("engine".to_owned(), Value::String(eng_seg.to_owned()));
    props.insert("name".to_owned(), Value::String(label.to_owned()));
    props.insert("path".to_owned(), Value::String(path.clone()));
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        props.insert("cwd".to_owned(), Value::String(dir.to_owned()));
    }
    if let Some(proj) = project.map(str::trim).filter(|s| !s.is_empty()) {
        props.insert("project".to_owned(), Value::String(proj.to_owned()));
    }
    if let Some(sh) = shell_program.map(str::trim).filter(|s| !s.is_empty()) {
        props.insert("shellProgram".to_owned(), Value::String(sh.to_owned()));
    }
    let props_val = Value::Object(props);
    LibraryTarget {
        path,
        title: label.to_owned(),
        payload: DragPayload::Tile {
            kind: TileKind::Terminals,
            props: props_val.clone(),
            key: Some(key.clone()),
            title: label.to_owned(),
        },
        popout_kind: TileKind::Terminals,
        popout_key: key,
        popout_props: props_val,
    }
}

/// Build a [`LibraryTarget`] from a unified [`LibraryRow`] (from `crate::library::items`).
fn library_row_target(row: &LibraryRow) -> LibraryTarget {
    let title = if row.title.trim().is_empty() {
        row.item_type.singular().to_owned()
    } else {
        row.title.clone()
    };
    let path = if row.route_path.trim().is_empty() {
        "/library".to_owned()
    } else {
        row.route_path.clone()
    };
    let popout_kind = row.tile_kind.unwrap_or(TileKind::View);
    let (popout_key, popout_props) = if popout_kind == TileKind::View {
        let props = if row.tile_props.is_object() {
            row.tile_props.clone()
        } else {
            json!({ "path": path, "title": title })
        };
        (path.clone(), props)
    } else {
        let props = if row.tile_props.is_object() {
            row.tile_props.clone()
        } else {
            json!({ "id": row.id, "path": path })
        };
        (row.id.clone(), props)
    };
    let payload = row.drag_payload.clone().unwrap_or_else(|| {
        if popout_kind == TileKind::View {
            DragPayload::View {
                path: path.clone(),
                title: title.clone(),
            }
        } else {
            DragPayload::Tile {
                kind: popout_kind,
                props: popout_props.clone(),
                key: Some(popout_key.clone()),
                title: title.clone(),
            }
        }
    });
    LibraryTarget {
        path,
        title,
        payload,
        popout_kind,
        popout_key,
        popout_props,
    }
}

fn ensure_tile_record_for_target(s: &mut State, target: &LibraryTarget, tile_id: &str) {
    s.panes.tiles.insert(
        tile_id.to_owned(),
        TileRecord {
            id: tile_id.to_owned(),
            kind: target.popout_kind,
            host_session: String::new(),
            key: target.popout_key.clone(),
            title: target.title.clone(),
            subtitle: None,
            props: target.popout_props.clone(),
            arrived_at_ms: now_ms() as f64,
        },
    );
}

fn switch_to_workspace_route_if_present(s: &mut State) {
    if matches!(s.route, Route::NewChat | Route::View(_)) && !s.panes.leaves.is_empty() {
        let host = s
            .panes
            .focused
            .clone()
            .or_else(|| s.panes.first.clone())
            .unwrap_or_default();
        s.route = Route::Session(host);
    }
}

/// Open any [`LibraryTarget`] according to `mode` / `placement`, dismissing the Library popover
/// cleanly and routing to Trellis panes, secondary popout windows, or full-window `Route::View`.
pub fn open_library_target(
    s: &mut State,
    target: LibraryTarget,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    tx: &mut Tx,
) {
    s.sidebar.library.close_reset();
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);

    if let Some(drop_at) = placement {
        crate::panes::lib_panes::place_payload(
            s,
            &drop_at.target,
            target.payload,
            drop_at.edge,
            tx,
        );
        switch_to_workspace_route_if_present(s);
        tx.instant();
        return;
    }

    match mode {
        OpenMode::Window => {
            if crate::panes::lib_popout::can_popout() || s.new_chat.can_popout {
                let tile_id = crate::panes::lib_tiles::tile_id(
                    target.popout_kind,
                    "",
                    Some(&target.popout_key),
                );
                ensure_tile_record_for_target(s, &target, &tile_id);
                crate::panes::lib_popout::open_popout(s, PopoutTarget::Tile(tile_id), tx);
                tx.instant();
                return;
            }
            // Fallback when popout windows are unavailable.
            if crate::panes::lib_panes::open_tab_in_active_pane(s, target.payload, tx).is_some() {
                switch_to_workspace_route_if_present(s);
                tx.instant();
            } else {
                crate::app::navigate_view(s, target.path, tx);
            }
        }
        OpenMode::Pane => {
            if let Some(anchor) = crate::panes::lib_panes::active_pane_leaf(s) {
                crate::panes::lib_panes::place_payload(
                    s,
                    &anchor,
                    target.payload,
                    DropEdge::Right,
                    tx,
                );
                switch_to_workspace_route_if_present(s);
                tx.instant();
            } else if let Route::Session(host) = s.route.clone() {
                crate::panes::open_tile(
                    s,
                    target.popout_kind,
                    host,
                    Some(target.popout_key),
                    target.title,
                    target.popout_props,
                    Some(DropEdge::Right),
                    tx,
                );
                tx.instant();
            } else {
                crate::app::navigate_view(s, target.path, tx);
            }
        }
        OpenMode::Replace => {
            if let Some(anchor) = crate::panes::lib_panes::active_pane_leaf(s) {
                let (leaf, view_type, params, title) =
                    crate::panes::lib_panes::payload_leaf_and_spec(&target.payload);
                if let Some(tid) = crate::panes::lib_panes::tile_of(&leaf) {
                    ensure_tile_record_for_target(s, &target, tid);
                }
                crate::panes::lib_panes::replace_view_in_place(
                    s, &anchor, leaf, &view_type, params, title,
                );
                switch_to_workspace_route_if_present(s);
                tx.instant();
            } else {
                crate::app::navigate_view(s, target.path, tx);
            }
        }
        OpenMode::Tab => {
            if crate::panes::lib_panes::open_tab_in_active_pane(s, target.payload, tx).is_some() {
                switch_to_workspace_route_if_present(s);
                tx.instant();
            } else {
                crate::app::navigate_view(s, target.path, tx);
            }
        }
    }
}

/// Convert a Rune [`Drag`]'s window pointer coordinates into Trellis workspace coordinates.
pub(crate) fn workspace_pointer(s: &State, drag: &Drag) -> (f64, f64) {
    let sidebar_w = if s.panes.is_mobile {
        0.0
    } else {
        f64::from(s.sidebar.shell.display_width)
    };
    (
        (f64::from(drag.window[0]) - sidebar_w).max(0.0),
        f64::from(drag.window[1]).max(0.0),
    )
}

/// Attach sidebar-to-pane drag-and-drop for an existing [`DragPayload`] (tab/split drop on Trellis).
pub(crate) fn attach_payload_drag(el: El, payload: DragPayload, label: String) -> El {
    el.on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
        Phase::Down => {
            drag.data = 0.0;
        }
        Phase::Move => {
            if drag.data < 0.5 && drag.dx.hypot(drag.dy) >= DRAG_SLOP_PT {
                drag.data = 1.0;
                let (wx, wy) = workspace_pointer(s, drag);
                crate::panes::begin_drag(s, payload.clone(), label.clone(), wx, wy);
            } else if drag.data >= 0.5 {
                let (wx, wy) = workspace_pointer(s, drag);
                crate::panes::lib_panes::move_drag(s, wx, wy);
            }
        }
        Phase::Up => {
            if drag.data >= 0.5 {
                drag.data = 0.0;
                let commit = !drag.cancelled();
                let placed = crate::panes::lib_panes::end_drag(s, commit, tx);
                if placed.is_some() {
                    switch_to_workspace_route_if_present(s);
                    s.sidebar.library.close_reset();
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                    tx.instant();
                }
            }
        }
    })
}

/// Attach deferred drag-to-create on a `"New …"` / template / machine row: displays the Trellis
/// drop overlay during drag and triggers `on_drop(s, placement, tx)` upon drop.
pub(crate) fn attach_deferred_create_drag<F>(el: El, label: String, on_drop: F) -> El
where
    F: Fn(&mut State, DropPlacement, &mut Tx) + 'static,
{
    el.on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
        Phase::Down => {
            drag.data = 0.0;
        }
        Phase::Move => {
            if drag.data < 0.5 && drag.dx.hypot(drag.dy) >= DRAG_SLOP_PT {
                drag.data = 1.0;
                let (wx, wy) = workspace_pointer(s, drag);
                crate::panes::begin_drag(
                    s,
                    DragPayload::Deferred {
                        title: label.clone(),
                    },
                    label.clone(),
                    wx,
                    wy,
                );
            } else if drag.data >= 0.5 {
                let (wx, wy) = workspace_pointer(s, drag);
                crate::panes::lib_panes::move_drag(s, wx, wy);
            }
        }
        Phase::Up => {
            if drag.data >= 0.5 {
                drag.data = 0.0;
                let commit = !drag.cancelled();
                let target = s
                    .panes
                    .sidebar_drag
                    .take()
                    .and_then(|d| if commit { d.target } else { None });
                if let Some(t) = target {
                    on_drop(
                        s,
                        DropPlacement {
                            target: t.leaf,
                            edge: t.edge,
                        },
                        tx,
                    );
                    tx.instant();
                }
            }
        }
    })
}

/// State owned by the `sidebar-library-parity` lane (`State::sidebar.library`).
#[derive(Default)]
pub struct LibraryState {
    pub open: bool,
    pub query: TextEdit,
    pub subview: LibrarySubView,
    pub docs: Vec<DocSummary>,
    pub loading_docs: bool,
    pub user_terminals: Vec<UserTerminalItem>,
    pub creating: bool,
    pub error: Option<String>,
    // Private helper fields (allowed by CONTRACT.md).
    docs_loaded: bool,
    highlighted_index: usize,
    open_row_menu: Option<String>,
    pending_new: Option<LibraryItemKind>,
    pending_terminal_node: Option<String>,
    rail_pinned: bool,
    rail_hover_since_ms: Option<u64>,
    rail_close_since_ms: Option<u64>,
    rail_pointer_in_trigger: bool,
    rail_pointer_in_popover: bool,
    // Inline rename, delete confirmation, and pin state for Decks / Whiteboards menus.
    renaming_doc_id: Option<String>,
    rename_input: TextEdit,
    rename_original: String,
    confirm_delete_doc_id: Option<String>,
    pinned_whiteboards: HashSet<String>,
    // Inline CreateTerminal launcher options (working directory, project, shell).
    terminal_cwd: TextEdit,
    terminal_project: Option<String>,
    terminal_shell: Option<String>,
    available_shells: Vec<String>,
    shells_loaded: bool,
}

impl LibraryState {
    /// Close the popover and reset transient search, subview, menu, inline edit, and error state.
    pub fn close_reset(&mut self) {
        self.open = false;
        self.subview = LibrarySubView::Main;
        self.query.clear();
        self.highlighted_index = 0;
        self.open_row_menu = None;
        self.error = None;
        self.rail_pinned = false;
        self.rail_hover_since_ms = None;
        self.rail_close_since_ms = None;
        self.rail_pointer_in_trigger = false;
        self.rail_pointer_in_popover = false;
        self.renaming_doc_id = None;
        self.rename_input.clear();
        self.rename_original.clear();
        self.confirm_delete_doc_id = None;
    }

    pub fn pending_new(&self) -> Option<LibraryItemKind> {
        self.pending_new
    }

    pub fn set_pending_new(&mut self, kind: Option<LibraryItemKind>) {
        self.pending_new = kind;
    }

    pub fn pending_terminal_node(&self) -> Option<&str> {
        self.pending_terminal_node.as_deref()
    }

    pub fn set_pending_terminal_node(&mut self, node: Option<String>) {
        self.pending_terminal_node = node;
    }

    pub(crate) fn open_row_menu(&self) -> Option<&str> {
        self.open_row_menu.as_deref()
    }

    pub(crate) fn set_open_row_menu(&mut self, id: Option<String>) {
        self.open_row_menu = id;
    }

    pub(crate) fn renaming_doc_id(&self) -> Option<&str> {
        self.renaming_doc_id.as_deref()
    }

    pub(crate) fn rename_input(&self) -> &TextEdit {
        &self.rename_input
    }

    pub(crate) fn rename_input_mut(&mut self) -> &mut TextEdit {
        &mut self.rename_input
    }

    pub(crate) fn rename_original(&self) -> &str {
        &self.rename_original
    }

    pub(crate) fn begin_doc_rename(&mut self, doc_id: &str, current_title: &str) {
        let initial = current_title.trim();
        self.open_row_menu = None;
        self.confirm_delete_doc_id = None;
        self.renaming_doc_id = Some(doc_id.to_owned());
        self.rename_original = initial.to_owned();
        self.rename_input.replace_text(initial);
        self.rename_input.set_selection(0, initial.len());
    }

    pub(crate) fn finish_doc_rename(&mut self) -> Option<(String, String, String)> {
        let id = self.renaming_doc_id.take()?;
        let next = self.rename_input.text.trim().to_owned();
        let orig = std::mem::take(&mut self.rename_original);
        self.rename_input.clear();
        Some((id, next, orig))
    }

    pub(crate) fn cancel_doc_rename(&mut self) {
        self.renaming_doc_id = None;
        self.rename_input.clear();
        self.rename_original.clear();
    }

    pub(crate) fn confirm_delete_doc_id(&self) -> Option<&str> {
        self.confirm_delete_doc_id.as_deref()
    }

    pub(crate) fn set_confirm_delete_doc_id(&mut self, doc_id: Option<String>) {
        self.confirm_delete_doc_id = doc_id;
    }

    pub(crate) fn is_whiteboard_pinned(&self, doc_id: &str) -> bool {
        self.pinned_whiteboards.contains(doc_id)
    }

    pub(crate) fn toggle_whiteboard_pin(&mut self, doc_id: &str) -> bool {
        if self.pinned_whiteboards.contains(doc_id) {
            self.pinned_whiteboards.remove(doc_id);
            false
        } else {
            self.pinned_whiteboards.insert(doc_id.to_owned());
            true
        }
    }

    pub(crate) fn terminal_cwd(&self) -> &TextEdit {
        &self.terminal_cwd
    }

    pub(crate) fn terminal_cwd_mut(&mut self) -> &mut TextEdit {
        &mut self.terminal_cwd
    }

    pub(crate) fn terminal_project(&self) -> Option<&str> {
        self.terminal_project.as_deref()
    }

    pub(crate) fn set_terminal_project(&mut self, project: Option<String>) {
        self.terminal_project = project;
    }

    pub(crate) fn terminal_shell(&self) -> Option<&str> {
        self.terminal_shell.as_deref()
    }

    pub(crate) fn set_terminal_shell(&mut self, shell: Option<String>) {
        self.terminal_shell = shell;
    }

    pub(crate) fn available_shells(&self) -> &[String] {
        &self.available_shells
    }

    pub(crate) fn set_available_shells(&mut self, shells: Vec<String>) {
        self.available_shells = shells;
        self.shells_loaded = true;
    }

    pub(crate) fn shells_loaded(&self) -> bool {
        self.shells_loaded
    }
}

/// Static section navigation entry rendered inside `LibraryPopover`.
#[derive(Clone, Copy, Debug)]
struct SectionLink {
    id: &'static str,
    label: &'static str,
    path: &'static str,
    keywords: &'static str,
}

/// All Library navigation sections (strictly excluding Secrets Vault, which lives below a divider).
const LIBRARY_SECTIONS: &[SectionLink] = &[
    SectionLink {
        id: "all-library",
        label: "All Library",
        path: "/library",
        keywords: "all library browse search everything",
    },
    SectionLink {
        id: "notes",
        label: "Notes",
        path: "/notes",
        keywords: "notes docs documents markdown",
    },
    SectionLink {
        id: "boards",
        label: "Boards",
        path: "/library?q=type:board",
        keywords: "boards code excerpt docs",
    },
    SectionLink {
        id: "whiteboards",
        label: "Whiteboards",
        path: "/whiteboards",
        keywords: "whiteboards canvas diagrams drawing",
    },
    SectionLink {
        id: "decks",
        label: "Decks",
        path: "/decks",
        keywords: "decks dashboards live widgets",
    },
    SectionLink {
        id: "notebooks",
        label: "Notebooks",
        path: "/notebooks",
        keywords: "notebooks sources research collections",
    },
    SectionLink {
        id: "knowledge",
        label: "Knowledge",
        path: "/knowledge",
        keywords: "knowledge wiki memory concepts",
    },
    SectionLink {
        id: "artifacts",
        label: "Artifacts",
        path: "/artifacts",
        keywords: "artifacts files outputs web archives",
    },
    SectionLink {
        id: "terminals",
        label: "Terminals",
        path: "/terminals",
        keywords: "terminals shells pty console history",
    },
    SectionLink {
        id: "meetings",
        label: "Meetings",
        path: "/meetings",
        keywords: "meetings transcripts briefs recordings",
    },
    SectionLink {
        id: "tools",
        label: "Tools & MCP",
        path: "/tools",
        keywords: "tools mcp servers connectors",
    },
    SectionLink {
        id: "skills",
        label: "Skills",
        path: "/skills",
        keywords: "skills workflows prompts",
    },
];

/// Render the 14 px icon for a Library section link.
fn section_icon(id: &str, color: Color) -> El {
    match id {
        "all-library" => icons::landmark(14.0, color),
        "notes" => icons::sticky_note(14.0, color),
        "boards" => icons::layout_grid(14.0, color),
        "whiteboards" => icons::presentation(14.0, color),
        "decks" => icons::layers(14.0, color),
        "notebooks" => icons::book_open(14.0, color),
        "knowledge" => icons::brain(14.0, color),
        "artifacts" => icons::package(14.0, color),
        "terminals" => icons::terminal(14.0, color),
        "meetings" => icons::calendar(14.0, color),
        "tools" => icons::wrench(14.0, color),
        "skills" => icons::sparkles(14.0, color),
        "secrets" => icons::lock(14.0, color),
        _ => icons::file_text(14.0, color),
    }
}

/// Render the 14 px icon for a unified [`LibraryItemType`].
fn library_item_type_icon(item_type: LibraryItemType, color: Color) -> El {
    match item_type {
        LibraryItemType::Artifact | LibraryItemType::Archive => icons::package(14.0, color),
        LibraryItemType::Knowledge => icons::brain(14.0, color),
        LibraryItemType::Skill => icons::sparkles(14.0, color),
        LibraryItemType::Note => icons::sticky_note(14.0, color),
        LibraryItemType::Board => icons::layout_grid(14.0, color),
        LibraryItemType::Whiteboard => icons::presentation(14.0, color),
        LibraryItemType::Deck => icons::layers(14.0, color),
        LibraryItemType::Terminal => icons::terminal(14.0, color),
        LibraryItemType::Notebook => icons::book_open(14.0, color),
        LibraryItemType::Ask => icons::file_text(14.0, color),
        LibraryItemType::Meeting | LibraryItemType::Brief => icons::calendar(14.0, color),
    }
}

/// Unified recent item rendered in the `"Recent"` section of `LibraryPopover` (strictly non-secret).
#[derive(Clone, Debug)]
struct RecentItem {
    dedup_key: String,
    row_id: String,
    badge: &'static str,
    item_type: LibraryItemType,
    title: String,
    updated_ms: u64,
    project: Option<String>,
    deck_dot: Option<(Color, &'static str)>,
    target: LibraryTarget,
}

/// Keyboard-activatable row inside the Main view of `LibraryPopover`.
#[derive(Clone, Debug)]
enum PopoverAction {
    New(LibraryItemKind),
    OpenSection {
        path: &'static str,
        label: &'static str,
    },
    OpenSecrets,
    OpenRecent {
        target: LibraryTarget,
    },
}

/// Resolve the default project for newly created notes, boards, decks, and whiteboards in the active space.
pub fn default_project_for_new(s: &State) -> Option<String> {
    let archived = archived_project_names(&s.pickers.projects);
    active_space_default_project(
        &s.pickers.lenses,
        &s.pickers.active_lens_id,
        &s.pickers.last_project_by_lens,
        None,
        &archived,
    )
}

/// Fetch notes, boards, and whiteboards via `methods::DocList`.
pub fn refresh_docs(s: &mut State) {
    s.sidebar.library.loading_docs = true;
    s.rpc
        .call::<methods::DocList>((None, Some(100)), |s, res, _tx| {
            s.sidebar.library.loading_docs = false;
            if let Ok(mut docs) = res {
                docs.retain(|d| {
                    matches!(d.kind, DocKind::Note | DocKind::Board | DocKind::Whiteboard)
                });
                docs.sort_by(|a, b| {
                    b.updated_ms
                        .cmp(&a.updated_ms)
                        .then_with(|| a.id.cmp(&b.id))
                });
                s.sidebar.library.docs = docs;
                s.sidebar.library.docs_loaded = true;
            }
        });
}

/// Kick off initial `doc_list` and `terminals_list` fetches for Library recent items.
pub fn start(s: &mut State) {
    refresh_docs(s);
    s.rpc
        .call::<methods::TerminalsList>((None,), |s, res, _tx| {
            if let Ok(terminals) = res {
                let now = now_ms();
                for term in terminals {
                    if term.id.trim().is_empty() || term.state != "running" {
                        continue;
                    }
                    let exists = s
                        .sidebar
                        .library
                        .user_terminals
                        .iter()
                        .any(|u| u.shell == term.id && u.engine == term.engine);
                    if !exists {
                        let name = term
                            .name
                            .as_deref()
                            .map(str::trim)
                            .filter(|n| !n.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                if !term.command.trim().is_empty() {
                                    term.command.clone()
                                } else {
                                    format!("Terminal · {}", term.id)
                                }
                            });
                        let created_ms = now.saturating_sub(term.secs.saturating_mul(1000));
                        s.sidebar.library.user_terminals.push(UserTerminalItem {
                            shell: term.id,
                            engine: term.engine,
                            name,
                            created_ms,
                        });
                    }
                }
            }
        });
}

/// Refresh `docs` on `Event::DocumentChanged`.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    if let Event::DocumentChanged(changed) = ev
        && matches!(
            changed.kind,
            DocKind::Note | DocKind::Board | DocKind::Whiteboard
        )
    {
        refresh_docs(s);
    }
}

/// Create a free-standing note via `methods::DocCreate` and open it in the active pane / route.
pub fn create_note(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_note_with_placement(s, project, OpenMode::Tab, None, tx);
}

/// Create a free-standing note with an explicit target [`OpenMode`].
pub fn create_note_with_mode(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    tx: &mut Tx,
) {
    create_note_with_placement(s, project, mode, None, tx);
}

/// Create a free-standing note with an explicit [`OpenMode`] or drag [`DropPlacement`].
pub fn create_note_with_placement(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar.library.pending_new = Some(LibraryItemKind::Note);

    s.rpc.call::<methods::DocCreate>(
        ("Untitled".to_owned(), None, resolved_project),
        move |s, res, tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.pending_new = None;
            match res {
                Ok(doc) => {
                    s.sidebar.library.error = None;
                    refresh_docs(s);
                    let label = if doc.title.trim().is_empty() {
                        "Untitled"
                    } else {
                        doc.title.as_str()
                    };
                    let target = note_target(&doc.id, label, true);
                    open_library_target(s, target, mode, placement.clone(), tx);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(if err.message.is_empty() {
                        "Failed to create note".to_owned()
                    } else {
                        err.message
                    });
                }
            }
        },
    );
}

/// Create a markdown board document via `methods::DocCreate` and open it in the active pane / route.
pub fn create_board(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_board_with_placement(s, project, OpenMode::Tab, None, tx);
}

/// Create a markdown board document with an explicit target [`OpenMode`].
pub fn create_board_with_mode(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    tx: &mut Tx,
) {
    create_board_with_placement(s, project, mode, None, tx);
}

/// Create a markdown board document with an explicit [`OpenMode`] or drag [`DropPlacement`].
pub fn create_board_with_placement(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    let root_path = resolved_project
        .as_deref()
        .and_then(|proj_name| {
            s.pickers
                .projects
                .iter()
                .find(|p| p.name == proj_name)
                .and_then(|p| {
                    p.metadata
                        .get("cwd")
                        .or_else(|| p.metadata.get("root"))
                        .or_else(|| p.metadata.get("path"))
                        .cloned()
                })
        })
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "/".to_owned());
    let markdown = format!("---\nroot: {root_path}\n---\n\n# Untitled board\n");

    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar.library.pending_new = Some(LibraryItemKind::Board);

    s.rpc.call::<methods::DocCreate>(
        ("Untitled board".to_owned(), Some(markdown), resolved_project),
        move |s, res, tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.pending_new = None;
            match res {
                Ok(doc) => {
                    s.sidebar.library.error = None;
                    refresh_docs(s);
                    let label = if doc.title.trim().is_empty() {
                        "Untitled board"
                    } else {
                        doc.title.as_str()
                    };
                    let target = note_target(&doc.id, label, true);
                    open_library_target(s, target, mode, placement.clone(), tx);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(if err.message.is_empty() {
                        "Failed to create board".to_owned()
                    } else {
                        err.message
                    });
                }
            }
        },
    );
}

/// Open `s.sidebar.library` resetting transient state and kicking off `DocList` if not yet loaded.
fn open_library_popover(s: &mut State, pinned: bool) {
    crate::sidebar::rail::close_popover(s);
    s.sidebar.library.open = true;
    s.sidebar.library.rail_pinned = pinned;
    s.sidebar.library.rail_hover_since_ms = None;
    s.sidebar.library.rail_close_since_ms = None;
    s.sidebar.library.subview = LibrarySubView::Main;
    s.sidebar.library.highlighted_index = 0;
    s.sidebar.library.open_row_menu = None;
    s.sidebar.library.error = None;
    if !s.sidebar.library.docs_loaded && !s.sidebar.library.loading_docs {
        refresh_docs(s);
    }
}

/// Toggle `s.sidebar.library.open`, resetting subview to `Main` and kicking off `DocList` if not
/// yet loaded.
fn toggle_library_popover(s: &mut State, tx: &mut Tx) {
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
    if s.sidebar.library.open && (s.sidebar.shell.open || s.sidebar.library.rail_pinned) {
        s.sidebar.library.close_reset();
    } else {
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
        open_library_popover(s, true);
    }
}

/// Close a hover-opened collapsed-rail Library popover (e.g. when another rail section opens).
pub(crate) fn close_if_rail_hover(s: &mut State) {
    if s.sidebar.library.open && !s.sidebar.shell.open && !s.sidebar.library.rail_pinned {
        s.sidebar.library.close_reset();
    } else {
        s.sidebar.library.rail_hover_since_ms = None;
        s.sidebar.library.rail_close_since_ms = None;
    }
}

/// Tick the collapsed-rail Library hover-dwell (120 ms open / 150 ms grace) matching `rail::poll`.
pub(crate) fn poll_rail_hover(s: &mut State, now_ms: u64) -> bool {
    if s.sidebar.shell.open {
        s.sidebar.library.rail_hover_since_ms = None;
        s.sidebar.library.rail_close_since_ms = None;
        return false;
    }

    let mut changed = false;

    if !s.sidebar.library.open {
        s.sidebar.library.rail_close_since_ms = None;
        if s.sidebar.library.rail_pointer_in_trigger
            && let Some(since) = s.sidebar.library.rail_hover_since_ms
            && now_ms.saturating_sub(since) >= crate::sidebar::rail::HOVER_DWELL_MS
        {
            open_library_popover(s, false);
            changed = true;
        }
    }

    if s.sidebar.library.open && !s.sidebar.library.rail_pinned {
        let busy_inside = s.sidebar.library.open_row_menu.is_some()
            || !s.sidebar.library.query.text.is_empty()
            || s.sidebar.library.subview != LibrarySubView::Main
            || s.sidebar.library.creating
            || s.panes.sidebar_drag.is_some();
        if busy_inside {
            s.sidebar.library.rail_pinned = true;
            s.sidebar.library.rail_close_since_ms = None;
        } else if s.sidebar.library.rail_pointer_in_trigger
            || s.sidebar.library.rail_pointer_in_popover
        {
            s.sidebar.library.rail_close_since_ms = None;
        } else if let Some(since) = s.sidebar.library.rail_close_since_ms
            && now_ms.saturating_sub(since) >= crate::sidebar::rail::CLOSE_DELAY_MS
        {
            s.sidebar.library.close_reset();
            changed = true;
        }
    }

    changed
}

/// Earliest millisecond delta until a pending collapsed-rail Library hover/close timer fires,
/// or `None` when idle.
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if s.sidebar.shell.open {
        return None;
    }
    let mut soonest: Option<u64> = None;
    if !s.sidebar.library.open
        && s.sidebar.library.rail_pointer_in_trigger
        && let Some(since) = s.sidebar.library.rail_hover_since_ms
    {
        let rem = crate::sidebar::rail::HOVER_DWELL_MS
            .saturating_sub(now_ms.saturating_sub(since))
            .max(1);
        soonest = Some(soonest.map_or(rem, |cur| cur.min(rem)));
    }
    if s.sidebar.library.open
        && !s.sidebar.library.rail_pinned
        && let Some(since) = s.sidebar.library.rail_close_since_ms
    {
        let rem = crate::sidebar::rail::CLOSE_DELAY_MS
            .saturating_sub(now_ms.saturating_sub(since))
            .max(1);
        soonest = Some(soonest.map_or(rem, |cur| cur.min(rem)));
    }
    soonest
}

/// Return `true` when paired mesh peers exist beyond this machine.
fn has_multiple_nodes(s: &State) -> bool {
    s.pickers
        .mesh
        .as_ref()
        .is_some_and(|m| !m.peers.is_empty())
}

/// Return `true` when the active route is a Library route (excluding Secrets Vault and pinned decks).
fn is_library_route_active(s: &State) -> bool {
    let Route::View(ref path) = s.route else {
        return false;
    };
    let bare = path.split(['?', '#']).next().unwrap_or(path.as_str());
    if bare == "/secrets" || bare == "/vault" || bare.starts_with("/vault/") {
        return false;
    }
    if let Some(deck_id) = decks::deck_id_from_path(bare)
        && s.sidebar
            .desks
            .decks
            .iter()
            .any(|d| d.id == deck_id && d.pin.is_some())
    {
        return false;
    }
    bare == "/library"
        || bare == "/notes"
        || bare.starts_with("/notes/")
        || bare == "/docs"
        || bare.starts_with("/docs/")
        || bare == "/whiteboards"
        || bare.starts_with("/whiteboards/")
        || bare == "/whiteboard"
        || bare.starts_with("/whiteboard/")
        || bare == "/decks"
        || bare.starts_with("/decks/")
        || bare == "/notebooks"
        || bare.starts_with("/notebooks/")
        || bare == "/knowledge"
        || bare.starts_with("/knowledge/")
        || bare == "/artifacts"
        || bare.starts_with("/artifacts/")
        || bare.starts_with("/archives/")
        || bare == "/terminals"
        || bare.starts_with("/terminals/")
        || bare.starts_with("/terminal/")
        || bare == "/meetings"
        || bare.starts_with("/meetings/")
        || bare == "/tools"
        || bare.starts_with("/tools/")
        || bare == "/skills"
        || bare.starts_with("/skills/")
        || bare.starts_with("/sources/")
        || bare.starts_with("/ask/")
}

/// Return `true` when a section link path matches the active `Route::View`.
fn is_section_active(s: &State, section_path: &str) -> bool {
    let Route::View(ref cur) = s.route else {
        return false;
    };
    if section_path.contains('?') {
        cur == section_path
    } else if section_path == "/library" {
        cur == "/library"
    } else {
        let bare = cur.split(['?', '#']).next().unwrap_or(cur.as_str());
        bare == section_path || bare.starts_with(&format!("{section_path}/"))
    }
}

/// Execute one `"New <kind>"` creation action (or switch to `CreateTerminal` when spawning a
/// terminal on a multi-node mesh with plain click / Enter).
fn run_new_action(
    s: &mut State,
    kind: LibraryItemKind,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    force_local: bool,
    tx: &mut Tx,
) {
    match kind {
        LibraryItemKind::Note => create_note_with_placement(s, None, mode, placement, tx),
        LibraryItemKind::Board => create_board_with_placement(s, None, mode, placement, tx),
        LibraryItemKind::Whiteboard => {
            whiteboards::create_whiteboard_with_placement(s, None, mode, placement, tx)
        }
        LibraryItemKind::Deck => {
            decks::create_deck_with_placement(s, None, None, None, mode, placement, tx)
        }
        LibraryItemKind::Terminal => {
            if placement.is_none() && !force_local && has_multiple_nodes(s) && mode == OpenMode::Tab
            {
                create_terminal::open_terminal_launcher(s);
            } else {
                let local_name = s
                    .pickers
                    .mesh
                    .as_ref()
                    .map(|m| m.self_name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| "This machine".to_owned());
                create_terminal::create_user_terminal_with_placement(
                    s,
                    None,
                    "local".to_owned(),
                    local_name,
                    true,
                    mode,
                    placement,
                    tx,
                );
            }
        }
    }
}

/// Execute one [`PopoverAction`] (from keyboard `Enter` or pointer activation).
fn run_popover_action(s: &mut State, action: &PopoverAction, mode: OpenMode, tx: &mut Tx) {
    match action {
        PopoverAction::New(kind) => run_new_action(s, *kind, mode, None, false, tx),
        PopoverAction::OpenSection { path, label } => {
            open_library_target(s, view_target(*path, *label), mode, None, tx);
        }
        PopoverAction::OpenSecrets => {
            open_library_target(s, view_target("/secrets", "Secrets Vault"), mode, None, tx);
        }
        PopoverAction::OpenRecent { target } => {
            open_library_target(s, target.clone(), mode, None, tx);
        }
    }
}

/// Render the 14 px icon for a [`LibraryItemKind`].
fn kind_icon(kind: LibraryItemKind, color: Color) -> El {
    match kind {
        LibraryItemKind::Note => icons::sticky_note(14.0, color),
        LibraryItemKind::Board => icons::layout_grid(14.0, color),
        LibraryItemKind::Whiteboard => icons::presentation(14.0, color),
        LibraryItemKind::Deck => icons::layers(14.0, color),
        LibraryItemKind::Terminal => icons::terminal(14.0, color),
    }
}

/// Collect unified, non-secret, lens-filtered, query-filtered, deduplicated, recency-sorted items
/// for the `"Recent"` section (`LibraryPopover.tsx` + `crate::library::items::all_rows`).
fn collect_recent_items(s: &State, cx: &Cx<State>, q: &str) -> Vec<RecentItem> {
    let t = tok(cx);
    let lens = workspaces::active_lens(s);
    let in_lens = |project: Option<&str>| -> bool {
        match &lens.projects {
            None => true,
            Some(allowed) => project.is_some_and(|p| allowed.iter().any(|a| a == p)),
        }
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut items: Vec<RecentItem> = Vec::new();

    // 1. Unified library rows from `s.library.items` (excludes secrets by construction).
    for row in crate::library::items::all_rows(s) {
        if row.project.is_some() && !in_lens(row.project.as_deref()) {
            continue;
        }
        let target = library_row_target(row);
        let bare_route = target
            .path
            .split(['?', '#'])
            .next()
            .unwrap_or(target.path.as_str())
            .to_owned();
        if bare_route == "/secrets" || bare_route.starts_with("/vault") {
            continue;
        }
        if !seen.insert(bare_route.clone()) {
            continue;
        }
        let deck_dot = if row.item_type == LibraryItemType::Deck {
            s.sidebar
                .desks
                .decks
                .iter()
                .find(|d| d.id == row.id)
                .and_then(|d| decks::deck_live_dot(*t, d))
        } else {
            None
        };
        items.push(RecentItem {
            dedup_key: bare_route,
            row_id: format!("recent-{}-{}", row.item_type.token(), row.id),
            badge: row.item_type.singular(),
            item_type: row.item_type,
            title: target.title.clone(),
            updated_ms: row.updated_ms,
            project: row.project.clone(),
            deck_dot,
            target,
        });
    }

    // 2. Sidebar-cached notes, boards, and whiteboards (available immediately on startup).
    for doc in &s.sidebar.library.docs {
        let (item_type, target) = match doc.kind {
            DocKind::Note => (LibraryItemType::Note, note_target(&doc.id, &doc.title, false)),
            DocKind::Board => (
                LibraryItemType::Board,
                note_target(&doc.id, &doc.title, false),
            ),
            DocKind::Whiteboard => (
                LibraryItemType::Whiteboard,
                whiteboard_target(&doc.id, &doc.title),
            ),
            _ => continue,
        };
        if !in_lens(doc.project.as_deref()) {
            continue;
        }
        let bare_route = target
            .path
            .split(['?', '#'])
            .next()
            .unwrap_or(target.path.as_str())
            .to_owned();
        if !seen.insert(bare_route.clone()) {
            continue;
        }
        items.push(RecentItem {
            dedup_key: bare_route,
            row_id: format!("recent-{}-{}", item_type.token(), doc.id),
            badge: item_type.singular(),
            item_type,
            title: target.title.clone(),
            updated_ms: u64::try_from(doc.updated_ms).unwrap_or(0),
            project: doc.project.clone(),
            deck_dot: None,
            target,
        });
    }

    // 3. Sidebar-cached decks (with live status dot).
    for deck in &s.sidebar.desks.decks {
        if !in_lens(deck.project.as_deref()) {
            continue;
        }
        let target = deck_target(&deck.id, &deck.title);
        let bare_route = target.path.clone();
        if !seen.insert(bare_route.clone()) {
            continue;
        }
        items.push(RecentItem {
            dedup_key: bare_route,
            row_id: format!("recent-deck-{}", deck.id),
            badge: "Deck",
            item_type: LibraryItemType::Deck,
            title: target.title.clone(),
            updated_ms: u64::try_from(deck.updated_ms).unwrap_or(0),
            project: deck.project.clone(),
            deck_dot: decks::deck_live_dot(*t, deck),
            target,
        });
    }

    // 4. Live user terminals spawned in this session or returned by `terminals_list`.
    for term in &s.sidebar.library.user_terminals {
        let target = terminal_target(&term.engine, &term.shell, &term.name, None, None, None);
        let bare_route = target
            .path
            .split(['?', '#'])
            .next()
            .unwrap_or(target.path.as_str())
            .to_owned();
        if !seen.insert(bare_route.clone()) {
            continue;
        }
        items.push(RecentItem {
            dedup_key: bare_route,
            row_id: format!("recent-terminal-{}", term.shell),
            badge: "Terminal",
            item_type: LibraryItemType::Terminal,
            title: target.title.clone(),
            updated_ms: term.created_ms,
            project: None,
            deck_dot: None,
            target,
        });
    }

    if !q.is_empty() {
        items.retain(|item| {
            item.title.to_lowercase().contains(q)
                || item.badge.to_lowercase().contains(q)
                || item.item_type.token().contains(q)
                || item
                    .project
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(q))
        });
    }

    items.sort_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| a.dedup_key.cmp(&b.dedup_key))
    });

    let cap = if q.is_empty() { RECENT_CAP } else { SEARCH_CAP };
    items.truncate(cap);
    items
}

/// Hover-revealed split-pane (`columns_2`) and pop-out window (`app_window`) buttons on a Library
/// row (`RowHoverButtons` in `LibraryPopover.tsx`). Uses `group_opacity` (never mutates state on hover).
fn row_hover_buttons(
    s: &State,
    cx: &Cx<State>,
    key_prefix: &str,
    action: PopoverAction,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;
    let pane_action = action.clone();
    let win_action = action;

    let mut actions = row()
        .key(format!("{key_prefix}/hover-btns"))
        .items_center()
        .gap(2.0)
        .group_opacity(0.0, 1.0);

    let pane_btn = el()
        .key(format!("{key_prefix}/pane-btn"))
        .role("button")
        .label("Open in split pane")
        .help("Open in split pane (⌘ click)")
        .size(20.0, 20.0)
        .center()
        .radius(5.0)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(disabled)
        .focusable(!disabled)
        .press_on_return()
        .hover_fill(t.sidebar_accent)
        .child(icons::columns_2(12.0, t.fg_secondary))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            run_popover_action(s, &pane_action, OpenMode::Pane, tx);
        });
    actions = actions.child(pane_btn);

    if can_popout {
        let win_btn = el()
            .key(format!("{key_prefix}/win-btn"))
            .role("button")
            .label("Open in new window")
            .help("Open in new window (⇧ click)")
            .size(20.0, 20.0)
            .center()
            .radius(5.0)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .disabled(disabled)
            .focusable(!disabled)
            .press_on_return()
            .hover_fill(t.sidebar_accent)
            .child(icons::app_window(12.0, t.fg_secondary))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                run_popover_action(s, &win_action, OpenMode::Window, tx);
            });
        actions = actions.child(win_btn);
    }

    actions
}

/// Per-row `⋯` `OpenModeMenu` dropdown (`Open in active pane` / `Replace current tab` /
/// `Open in split pane` / `Open in new window`), matching `OpenModeMenu` in `LibraryPopover.tsx`.
fn open_mode_menu(
    s: &State,
    cx: &Cx<State>,
    row_id: &str,
    action: PopoverAction,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let menu_key = format!("sidebar/lib/open-menu/{row_id}");
    let open = s.sidebar.library.open_row_menu.as_deref() == Some(row_id);
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;

    let row_id_toggle = row_id.to_owned();
    let trigger = el()
        .key(format!("{menu_key}/trigger"))
        .role("button")
        .label("Open options")
        .help("Open options")
        .size(20.0, 20.0)
        .center()
        .radius(5.0)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(disabled)
        .focusable(!disabled)
        .press_on_return()
        .fill(if open {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent)
        .group_opacity(if open { 1.0 } else { 0.0 }, 1.0)
        .child(icons::more_horizontal(12.0, t.fg_secondary))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if s.sidebar.library.open_row_menu.as_deref() == Some(row_id_toggle.as_str()) {
                s.sidebar.library.open_row_menu = None;
            } else {
                s.sidebar.library.open_row_menu = Some(row_id_toggle.clone());
            }
        });

    let act_tab = action.clone();
    let act_replace = action.clone();
    let act_pane = action.clone();
    let act_win = action;

    let mut entries: Vec<DropdownEntry> = vec![
        dropdown_menu_item(
            cx,
            &menu_key,
            "tab",
            "Open in tab",
            DropdownMenuItemProps::default().shortcut("↵"),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.open_row_menu = None;
                run_popover_action(s, &act_tab, OpenMode::Tab, tx);
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            &menu_key,
            "pane",
            "Open in split pane",
            DropdownMenuItemProps::default()
                .icon(icons::columns_2(14.0, t.fg_secondary))
                .shortcut("⌘↵"),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.open_row_menu = None;
                run_popover_action(s, &act_pane, OpenMode::Pane, tx);
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            &menu_key,
            "replace",
            "Replace current tab",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.open_row_menu = None;
                run_popover_action(s, &act_replace, OpenMode::Replace, tx);
            },
        )
        .into(),
    ];

    if can_popout {
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "window",
                "Open in new window",
                DropdownMenuItemProps::default()
                    .icon(icons::app_window(14.0, t.fg_secondary))
                    .shortcut("⇧↵"),
                move |s: &mut State, tx: &mut Tx| {
                    s.sidebar.library.open_row_menu = None;
                    run_popover_action(s, &act_win, OpenMode::Window, tx);
                },
            )
            .into(),
        );
    }

    let row_id_close = row_id.to_owned();
    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Right)
            .align(Align::End)
            .side_offset(6.0)
            .collision_padding(8.0)
            .min_width(184.0)
            .a11y_label("Open mode")
            .wire_trigger_toggle(false)
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                if s.sidebar.library.open_row_menu.as_deref() == Some(row_id_close.as_str()) {
                    s.sidebar.library.open_row_menu = None;
                }
            }),
    )
}

/// Render the `"Main"` subview inside `LibraryPopover`.
fn library_main_view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let now = if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        now_ms()
    };
    let q_raw = s.sidebar.library.query.text.trim();
    let q = q_raw.to_lowercase();
    let creating = s.sidebar.library.creating;
    let pending_new = s.sidebar.library.pending_new;
    let dragging = s.panes.sidebar_drag.is_some();

    let all_new_kinds = [
        LibraryItemKind::Note,
        LibraryItemKind::Board,
        LibraryItemKind::Whiteboard,
        LibraryItemKind::Deck,
        LibraryItemKind::Terminal,
    ];
    let visible_new: Vec<LibraryItemKind> = all_new_kinds
        .into_iter()
        .filter(|k| q.is_empty() || k.new_search_haystack().contains(&q))
        .collect();

    let visible_sections: Vec<&SectionLink> = LIBRARY_SECTIONS
        .iter()
        .filter(|sec| {
            q.is_empty()
                || sec.label.to_lowercase().contains(&q)
                || sec.keywords.contains(&q)
        })
        .collect();

    let recent_items = collect_recent_items(s, cx, &q);

    // Build flat keyboard action list: Quick-create -> Sections -> Secrets Vault (when not searching) -> Recent.
    let show_secrets = q.is_empty();
    let mut actions: Vec<PopoverAction> = Vec::with_capacity(
        visible_new.len()
            + visible_sections.len()
            + usize::from(show_secrets)
            + recent_items.len(),
    );
    for &kind in &visible_new {
        actions.push(PopoverAction::New(kind));
    }
    let sections_start_idx = actions.len();
    for sec in &visible_sections {
        actions.push(PopoverAction::OpenSection {
            path: sec.path,
            label: sec.label,
        });
    }
    let secrets_action_idx = if show_secrets {
        let idx = actions.len();
        actions.push(PopoverAction::OpenSecrets);
        Some(idx)
    } else {
        None
    };
    let recent_start_idx = actions.len();
    for item in &recent_items {
        actions.push(PopoverAction::OpenRecent {
            target: item.target.clone(),
        });
    }

    let highlighted = s
        .sidebar
        .library
        .highlighted_index
        .min(actions.len().saturating_sub(1));

    // Search header bar with keyboard navigation (`Up`, `Down`, `Enter`, `Right`, `Escape`).
    let actions_for_keys = actions.clone();
    let has_query = !s.sidebar.library.query.text.is_empty();

    let mut search_bar = row()
        .key("sidebar/lib/search-bar")
        .w_full()
        .h(32.0)
        .items_center()
        .gap(6.0)
        .px(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::search(14.0, t.fg_tertiary))
        .child(
            text_input(
                &s.sidebar.library.query,
                theme::text_px(12.5, 18.0, weight::NORMAL),
            )
            .key("sidebar/lib/search-input")
            .single_line()
            .label("Search library or create")
            .placeholder("Search library or create…", t.fg_tertiary)
            .color(t.fg_primary)
            .autofocus()
            .grow(1.0)
            .min_w(0.0)
            .on_edit(|s: &mut State| -> &mut TextEdit { &mut s.sidebar.library.query })
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.highlighted_index = 0;
            })
            .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| -> bool {
                if ev.key == Key::Escape {
                    s.sidebar.library.close_reset();
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                    return true;
                }
                let count = actions_for_keys.len();
                if count == 0 {
                    return false;
                }
                match ev.key {
                    Key::Down => {
                        s.sidebar.library.highlighted_index =
                            (s.sidebar.library.highlighted_index + 1) % count;
                        true
                    }
                    Key::Up => {
                        let cur = s.sidebar.library.highlighted_index.min(count - 1);
                        s.sidebar.library.highlighted_index =
                            if cur == 0 { count - 1 } else { cur - 1 };
                        true
                    }
                    Key::Enter => {
                        if s.sidebar.library.creating {
                            return true;
                        }
                        let cur = s.sidebar.library.highlighted_index.min(count - 1);
                        let mode = resolve_open_mode(ev.mods);
                        run_popover_action(s, &actions_for_keys[cur], mode, tx);
                        true
                    }
                    Key::Right if ev.mods.is_empty() && s.sidebar.library.query.text.is_empty() => {
                        let cur = s.sidebar.library.highlighted_index.min(count - 1);
                        if matches!(
                            actions_for_keys[cur],
                            PopoverAction::New(LibraryItemKind::Terminal)
                        ) {
                            create_terminal::open_terminal_launcher(s);
                            return true;
                        }
                        false
                    }
                    _ => false,
                }
            }),
        );

    if has_query {
        search_bar = search_bar.child(
            el().key("sidebar/lib/search-clear")
                .role("button")
                .label("Clear search")
                .help("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(6.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent)
                .child(icons::x(12.0, t.fg_tertiary))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.library.query.clear();
                    s.sidebar.library.highlighted_index = 0;
                }),
        );
    }

    // Scrollable body containing Error banner, Quick-Create ("New"), Sections + Secrets Vault, and Recent.
    let mut body = col()
        .key("sidebar/lib/scroll-body")
        .w_full()
        .max_h(444.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(1.0);

    if let Some(err) = s.sidebar.library.error.as_ref() {
        body = body.child(
            el().key("sidebar/lib/error")
                .role("alert")
                .w_full()
                .mt(4.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.4))
                .child(
                    text(err.clone())
                        .font(theme::text_xs_mono(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                ),
        );
    }

    // 1. Quick-create ("New") section.
    if !visible_new.is_empty() {
        body = body.child(
            text("New")
                .key("sidebar/lib/heading-new")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .px(8.0)
                .pt(6.0)
                .pb(2.0),
        );

        for (i, &kind) in visible_new.iter().enumerate() {
            let is_hl = highlighted == i && !actions.is_empty();
            let is_pending = pending_new == Some(kind);
            let row_id = format!("new-{}", kind.label());
            let key_prefix = format!("sidebar/lib/{row_id}");
            let action = PopoverAction::New(kind);

            let leading_icon = if is_pending {
                icons::loader_2(14.0, t.fg_tertiary)
                    .looping(LoopSpec::rotation(1.0).essential(true))
            } else {
                kind_icon(kind, t.fg_secondary)
            };

            let mut main_btn = row()
                .key(format!("{key_prefix}/main"))
                .role("button")
                .label(kind.new_label())
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .cursor(if creating {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .disabled(creating)
                .focusable(!creating)
                .press_on_return()
                .child(leading_icon)
                .child(
                    text(kind.new_label())
                        .key(format!("{key_prefix}/label"))
                        .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );

            if !creating {
                let row_id_ctx = row_id.clone();
                main_btn = main_btn
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Tab, None, false, tx);
                    })
                    .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Pane, None, true, tx);
                    })
                    .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Pane, None, true, tx);
                    })
                    .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Pane, None, true, tx);
                    })
                    .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Window, None, true, tx);
                    })
                    .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Pane, None, true, tx);
                    })
                    .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                        s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                    });
                main_btn = attach_deferred_create_drag(
                    main_btn,
                    kind.new_label().to_owned(),
                    move |s, placement, tx| {
                        run_new_action(s, kind, OpenMode::Tab, Some(placement), true, tx);
                    },
                );
            }

            let mut new_row = row()
                .key(key_prefix.clone())
                .hover_group()
                .w_full()
                .min_h(30.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(if is_hl {
                    t.sidebar_accent.alpha(0.65)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .dim(if creating && !is_pending { 0.55 } else { 1.0 })
                .child(main_btn);

            if kind == LibraryItemKind::Terminal {
                new_row = new_row
                    .child(row_hover_buttons(s, cx, &key_prefix, action, creating))
                    .child(
                        el().key(format!("{key_prefix}/choose-node"))
                            .role("button")
                            .label("Terminal options & machines")
                            .help("Choose working directory, shell, or machine…")
                            .size(20.0, 20.0)
                            .center()
                            .radius(5.0)
                            .cursor(if creating {
                                Cursor::Default
                            } else {
                                Cursor::Pointer
                            })
                            .disabled(creating)
                            .focusable(!creating)
                            .press_on_return()
                            .hover_fill(t.sidebar_accent)
                            .child(icons::chevron_right(13.0, t.fg_tertiary))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                create_terminal::open_terminal_launcher(s);
                            }),
                    );
            } else {
                new_row = new_row
                    .child(row_hover_buttons(s, cx, &key_prefix, action.clone(), creating))
                    .child(open_mode_menu(s, cx, &row_id, action, creating));
            }

            body = body.child(new_row);
        }
    }

    // 2. Section navigation links (All Library, Notes, Boards, Whiteboards, Decks, Notebooks,
    //    Knowledge, Artifacts, Terminals, Meetings, Tools & MCP, Skills).
    if !visible_sections.is_empty() {
        if !visible_new.is_empty() {
            body = body.child(
                el().key("sidebar/lib/sep-sections")
                    .w_full()
                    .h(1.0)
                    .my(3.0)
                    .fill(t.border_subtle),
            );
        }

        body = body.child(
            text("Browse")
                .key("sidebar/lib/heading-sections")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .px(8.0)
                .pt(2.0)
                .pb(2.0),
        );

        for (i, &sec) in visible_sections.iter().enumerate() {
            let action_idx = sections_start_idx + i;
            let is_hl = highlighted == action_idx;
            let is_active = is_section_active(s, sec.path);
            let row_id = format!("sec-{}", sec.id);
            let key_prefix = format!("sidebar/lib/{row_id}");
            let action = PopoverAction::OpenSection {
                path: sec.path,
                label: sec.label,
            };
            let drag_payload = DragPayload::View {
                path: sec.path.to_owned(),
                title: sec.label.to_owned(),
            };
            let row_id_ctx = row_id.clone();

            let icon_color = if is_active {
                t.sidebar_accent_foreground
            } else {
                t.fg_tertiary
            };

            let main_btn = attach_payload_drag(
                row()
                    .key(format!("{key_prefix}/main"))
                    .role("button")
                    .label(sec.label)
                    .grow(1.0)
                    .min_w(0.0)
                    .items_center()
                    .gap(8.0)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(section_icon(sec.id, icon_color))
                    .child(
                        text(sec.label)
                            .key(format!("{key_prefix}/label"))
                            .font(theme::text_px(
                                12.5,
                                18.0,
                                if is_active {
                                    weight::MEDIUM
                                } else {
                                    weight::NORMAL
                                },
                            ))
                            .color(if is_active {
                                t.sidebar_accent_foreground
                            } else {
                                t.fg_primary
                            })
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Tab,
                            None,
                            tx,
                        );
                    })
                    .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Pane,
                            None,
                            tx,
                        );
                    })
                    .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Pane,
                            None,
                            tx,
                        );
                    })
                    .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Pane,
                            None,
                            tx,
                        );
                    })
                    .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Window,
                            None,
                            tx,
                        );
                    })
                    .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                        open_library_target(
                            s,
                            view_target(sec.path, sec.label),
                            OpenMode::Pane,
                            None,
                            tx,
                        );
                    })
                    .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                        s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                    }),
                drag_payload,
                sec.label.to_owned(),
            );

            let sec_row = row()
                .key(key_prefix.clone())
                .hover_group()
                .w_full()
                .min_h(28.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(if is_active {
                    t.sidebar_accent
                } else if is_hl {
                    t.sidebar_accent.alpha(0.65)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .child(main_btn)
                .child(row_hover_buttons(s, cx, &key_prefix, action.clone(), false))
                .child(open_mode_menu(s, cx, &row_id, action, false));

            body = body.child(sec_row);
        }
    }

    // 3. Isolated Secrets Vault link strictly below a horizontal divider (never mixed into search
    //    or Recent items — preserves Secrets isolation invariant).
    if let Some(sec_idx) = secrets_action_idx {
        let is_hl = highlighted == sec_idx;
        let is_active = matches!(
            &s.route,
            Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/")
        );
        let row_id = "sec-secrets".to_owned();
        let key_prefix = "sidebar/lib/sec-secrets";
        let action = PopoverAction::OpenSecrets;
        let drag_payload = DragPayload::View {
            path: "/secrets".to_owned(),
            title: "Secrets Vault".to_owned(),
        };
        let row_id_ctx = row_id.clone();

        body = body.child(
            el().key("sidebar/lib/sep-secrets")
                .w_full()
                .h(1.0)
                .my(3.0)
                .fill(t.border_subtle),
        );

        let secrets_main = attach_payload_drag(
            row()
                .key("sidebar/lib/sec-secrets/main")
                .role("button")
                .label("Secrets Vault")
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::lock(
                    14.0,
                    if is_active {
                        t.sidebar_accent_foreground
                    } else {
                        t.fg_tertiary
                    },
                ))
                .child(
                    text("Secrets Vault")
                        .key("sidebar/lib/sec-secrets/label")
                        .font(theme::text_px(
                            12.5,
                            18.0,
                            if is_active {
                                weight::MEDIUM
                            } else {
                                weight::NORMAL
                            },
                        ))
                        .color(if is_active {
                            t.sidebar_accent_foreground
                        } else {
                            t.fg_primary
                        })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Tab,
                        None,
                        tx,
                    );
                })
                .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Pane,
                        None,
                        tx,
                    );
                })
                .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Pane,
                        None,
                        tx,
                    );
                })
                .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Pane,
                        None,
                        tx,
                    );
                })
                .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Window,
                        None,
                        tx,
                    );
                })
                .on_middle_press(|s: &mut State, tx: &mut Tx| {
                    open_library_target(
                        s,
                        view_target("/secrets", "Secrets Vault"),
                        OpenMode::Pane,
                        None,
                        tx,
                    );
                })
                .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                    s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                }),
            drag_payload,
            "Secrets Vault".to_owned(),
        );

        body = body.child(
            row()
                .key(key_prefix)
                .hover_group()
                .w_full()
                .min_h(28.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(if is_active {
                    t.sidebar_accent
                } else if is_hl {
                    t.sidebar_accent.alpha(0.65)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .child(secrets_main)
                .child(row_hover_buttons(s, cx, key_prefix, action.clone(), false))
                .child(open_mode_menu(s, cx, &row_id, action, false)),
        );
    }

    // Divider before "Recent" section.
    body = body.child(
        el().key("sidebar/lib/sep-recent")
            .w_full()
            .h(1.0)
            .my(3.0)
            .fill(t.border_subtle),
    );

    // 4. "Recent" unified non-secret list section (up to 6 items when idle, 20 when searching).
    body = body.child(
        text("Recent")
            .key("sidebar/lib/heading-recent")
            .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
            .color(t.fg_tertiary)
            .px(8.0)
            .pt(2.0)
            .pb(2.0),
    );

    if s.sidebar.library.loading_docs
        && s.sidebar.library.docs.is_empty()
        && recent_items.is_empty()
    {
        body = body.child(
            row()
                .key("sidebar/lib/loading")
                .w_full()
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(8.0)
                .child(
                    icons::loader_2(13.0, t.fg_tertiary)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Loading library…")
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else if recent_items.is_empty() {
        let empty_copy = if !q.is_empty() {
            "No matches"
        } else {
            "Nothing in Library yet"
        };
        body = body.child(
            text(empty_copy)
                .key("sidebar/lib/empty")
                .font(theme::text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(8.0),
        );
    } else {
        for (idx, item) in recent_items.iter().enumerate() {
            let action_idx = recent_start_idx + idx;
            let is_hl = highlighted == action_idx;
            let key_prefix = format!(
                "sidebar/lib/recent/{idx}/{}/{}",
                item.item_type.token(),
                item.row_id
            );
            let action = PopoverAction::OpenRecent {
                target: item.target.clone(),
            };
            let rel_time = if item.updated_ms > 0 {
                ago(item.updated_ms, now)
            } else {
                String::new()
            };

            let mut main_btn = row()
                .key(format!("{key_prefix}/main"))
                .role("button")
                .label(format!("{}: {}", item.badge, item.title))
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(library_item_type_icon(item.item_type, t.fg_tertiary));

            if let Some((dot_color, dot_tip)) = item.deck_dot {
                main_btn = main_btn.child(
                    el().key(format!("{key_prefix}/dot"))
                        .size(6.0, 6.0)
                        .radius(radius::FULL)
                        .fill(dot_color)
                        .help(dot_tip),
                );
            }

            main_btn = main_btn.child(
                text(item.title.clone())
                    .key(format!("{key_prefix}/title"))
                    .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .help_when_truncated(item.title.clone()),
            );

            let act_tab = action.clone();
            let act_cmd = action.clone();
            let act_ctrl = action.clone();
            let act_alt = action.clone();
            let act_shift = action.clone();
            let act_mid = action.clone();
            let row_id_ctx = item.row_id.clone();

            main_btn = main_btn
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_tab, OpenMode::Tab, tx);
                })
                .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_cmd, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_ctrl, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_alt, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_shift, OpenMode::Window, tx);
                })
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_mid, OpenMode::Pane, tx);
                })
                .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                    s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                });

            main_btn = attach_payload_drag(
                main_btn,
                item.target.payload.clone(),
                item.title.clone(),
            );

            let mut item_row = row()
                .key(key_prefix.clone())
                .hover_group()
                .w_full()
                .min_h(30.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(if is_hl {
                    t.sidebar_accent.alpha(0.65)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .child(main_btn);

            if !rel_time.is_empty() {
                item_row = item_row.child(
                    text(rel_time)
                        .key(format!("{key_prefix}/ago"))
                        .font(theme::text_px(11.0, 14.0, weight::NORMAL).features("'tnum' 1"))
                        .color(t.fg_tertiary)
                        .group_opacity(1.0, 0.0),
                );
            }

            item_row = item_row
                .child(row_hover_buttons(s, cx, &key_prefix, action.clone(), false))
                .child(open_mode_menu(s, cx, &item.row_id, action, false));

            body = body.child(item_row);
        }
    }

    let shortcut_hint = text("↵ open · ⌘↵ split · ⇧↵ window · drag to pane")
        .key("sidebar/lib/shortcut-hint")
        .font(theme::text_px(10.5, 14.0, weight::NORMAL))
        .color(t.fg_tertiary)
        .px(8.0)
        .pt(4.0)
        .pb(2.0)
        .truncate();

    col()
        .key("sidebar/lib/main")
        .w_full()
        .gap(2.0)
        .dim(if dragging { 0.0 } else { 1.0 })
        .child(search_bar)
        .child(body)
        .child(
            el().key("sidebar/lib/sep-footer")
                .w_full()
                .h(1.0)
                .mt(2.0)
                .fill(t.border_subtle),
        )
        .child(shortcut_hint)
}

/// Dispatch between `LibrarySubView::Main` and `LibrarySubView::CreateTerminal`.
fn library_popover_body(s: &State, cx: &mut Cx<State>) -> El {
    match s.sidebar.library.subview {
        LibrarySubView::Main => library_main_view(s, cx),
        LibrarySubView::CreateTerminal => create_terminal::create_terminal_view(s, cx),
    }
}

/// Shared `PopoverProps` for the Library popover (`w(260.0)` matching `CONTRACT.md` §L.8 item 2,
/// `padding(6.0)` = `p-1.5`, `max_h(540.0)`, `Side::Right`).
fn library_popover_props(side_offset: f32) -> PopoverProps {
    PopoverProps::default()
        .side(Side::Right)
        .align(Align::Start)
        .side_offset(side_offset)
        .collision_padding(8.0)
        .width(Some(260.0))
        .max_height(540.0)
        .padding(6.0)
        .a11y_label("Library")
        .wire_trigger_toggle(false)
        .on_close(|s: &mut State, tx: &mut Tx| {
            s.sidebar.library.close_reset();
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
        })
}

/// Expanded sidebar `Library` nav row + anchored `LibraryPopover`.
pub fn library_row(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let open = s.sidebar.library.open;
    let active = open || is_library_route_active(s);
    let icon_color = if active {
        t.sidebar_accent_foreground
    } else {
        t.fg_secondary
    };

    let trigger = attach_payload_drag(
        chrome::sidebar_nav_row(
            cx,
            "sidebar/lib/nav-row",
            icons::landmark(16.0, icon_color),
            "Library",
            active,
            Some(chrome::sidebar_row_actions(
                cx,
                "sidebar/lib/nav-actions",
                "/library",
                "Library",
            )),
            |s: &mut State, tx: &mut Tx| {
                toggle_library_popover(s, tx);
            },
        ),
        DragPayload::View {
            path: "/library".to_owned(),
            title: "Library".to_owned(),
        },
        "Library".to_owned(),
    );

    let content = if open {
        library_popover_body(s, cx)
    } else {
        el().key("sidebar/lib/row-closed")
    };

    popover_with(
        cx,
        "sidebar/lib/popover-row",
        open,
        trigger,
        content,
        library_popover_props(8.0),
    )
}

/// Collapsed 56 pt rail `Library` icon button + anchored `LibraryPopover`.
pub fn library_rail(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let open = s.sidebar.library.open;
    let active = open || is_library_route_active(s);
    let any_open = open || s.sidebar.rail.open_popover.is_some();

    let mut trigger = el()
        .key("sidebar/lib/rail-btn")
        .role("button")
        .label("Library")
        .size(36.0, 36.0)
        .center()
        .radius(radius::MD)
        .fill(if active {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::landmark(
            18.0,
            if active {
                t.sidebar_accent_foreground
            } else {
                t.fg_secondary
            },
        ))
        .hover_delays(Duration::from_millis(120), Duration::from_millis(150))
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            let prev_open = s.sidebar.library.open;
            let prev_rail = s.sidebar.rail.open_popover.is_some();

            s.sidebar.library.rail_pointer_in_trigger = inside;
            if inside {
                s.sidebar.library.rail_hover_since_ms = None;
                s.sidebar.library.rail_close_since_ms = None;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                if !s.sidebar.shell.open && !s.sidebar.library.open {
                    open_library_popover(s, false);
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                }
            } else {
                s.sidebar.library.rail_hover_since_ms = None;
                if s.sidebar.library.open && !s.sidebar.library.rail_pinned {
                    let busy_inside = s.sidebar.library.open_row_menu.is_some()
                        || !s.sidebar.library.query.text.is_empty()
                        || s.sidebar.library.subview != LibrarySubView::Main
                        || s.sidebar.library.creating
                        || s.panes.sidebar_drag.is_some();
                    if busy_inside {
                        s.sidebar.library.rail_pinned = true;
                        s.sidebar.library.rail_close_since_ms = None;
                        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                    } else if !s.sidebar.library.rail_pointer_in_popover {
                        s.sidebar.library.close_reset();
                        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                    }
                }
            }

            if s.sidebar.library.open == prev_open
                && s.sidebar.rail.open_popover.is_some() == prev_rail
            {
                tx.live_only();
            }
        })
        .on_press(|s: &mut State, tx: &mut Tx| {
            toggle_library_popover(s, tx);
        });
    trigger = attach_payload_drag(
        trigger,
        DragPayload::View {
            path: "/library".to_owned(),
            title: "Library".to_owned(),
        },
        "Library".to_owned(),
    );
    if !any_open {
        trigger = trigger.help("Library").help_side(Side::Right);
    }

    let content = if open {
        col()
            .key("sidebar/lib/rail-hover-surface")
            .w_full()
            .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
                s.sidebar.library.rail_pointer_in_popover = inside;
                if inside {
                    s.sidebar.library.rail_close_since_ms = None;
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                } else if s.sidebar.library.open
                    && !s.sidebar.library.rail_pinned
                    && !s.sidebar.library.rail_pointer_in_trigger
                    && s.panes.sidebar_drag.is_none()
                {
                    s.sidebar.library.rail_close_since_ms = Some(now_ms());
                    tx.wake_after_key(
                        crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER,
                        Duration::from_millis(crate::sidebar::rail::CLOSE_DELAY_MS),
                    );
                }
                tx.live_only();
            })
            .child(library_popover_body(s, cx))
    } else {
        el().key("sidebar/lib/rail-closed")
    };

    popover_with(
        cx,
        "sidebar/lib/popover-rail",
        open,
        trigger,
        content,
        library_popover_props(10.0),
    )
}
