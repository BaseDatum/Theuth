//! `LibraryPopover` (search, New Note/Deck/Whiteboard/Terminal, Recent items, `OpenModeMenu`),
//! expanded Library row, and collapsed rail Library icon trigger.
//!
//! Ports `components/sidebar/LibraryPopover.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code)]

use std::collections::HashSet;
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Mods, ScrollSpec, Side, TextEdit, Tx,
    col, el, row, text, text_input,
};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::new_chat::pickers::{active_space_default_project, archived_project_names};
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

/// Maximum number of recent items shown in the popover when the search query is empty
/// (`POPOVER_CAP` in `Rail.tsx` / `LibraryPopover.tsx`).
const POPOVER_CAP: usize = 8;

/// Maximum number of search matches rendered inside the popover scroll list.
const SEARCH_CAP: usize = 20;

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

/// Logical kind of an entry inside `LibraryPopover`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LibraryItemKind {
    Note,
    Deck,
    Whiteboard,
    Terminal,
}

impl LibraryItemKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Deck => "deck",
            Self::Whiteboard => "whiteboard",
            Self::Terminal => "terminal",
        }
    }

    pub fn type_badge(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Deck => "Deck",
            Self::Whiteboard => "Board",
            Self::Terminal => "Terminal",
        }
    }

    pub fn new_label(self) -> &'static str {
        match self {
            Self::Note => "New note",
            Self::Deck => "New deck",
            Self::Whiteboard => "New whiteboard",
            Self::Terminal => "New terminal",
        }
    }

    pub fn new_search_haystack(self) -> &'static str {
        match self {
            Self::Note => "new note document markdown",
            Self::Deck => "new deck dashboard live",
            Self::Whiteboard => "new whiteboard board canvas",
            Self::Terminal => "new terminal shell pty console",
        }
    }
}

/// Target opening surface resolved from pointer/keyboard modifiers (`LibraryPopover.tsx`).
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

/// Resolve an [`OpenMode`] from keyboard/pointer modifier keys (`LibraryPopover.tsx`):
/// - `Shift` -> new window
/// - `Alt` -> split pane
/// - `Cmd` / `Ctrl` -> replace current tab
/// - none -> new tab
pub fn resolve_open_mode(mods: Mods) -> OpenMode {
    if mods.shift {
        OpenMode::Window
    } else if mods.alt {
        OpenMode::Pane
    } else if mods.cmd || mods.ctrl {
        OpenMode::Replace
    } else {
        OpenMode::Tab
    }
}

/// State owned by the `sidebar-library` lane (`State::sidebar.library`).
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
}

impl LibraryState {
    /// Close the popover and reset transient search, subview, menu, and error state.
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
}

/// Unified recent item rendered in the `"Recent"` section of `LibraryPopover`.
#[derive(Clone, Debug)]
struct RecentItem {
    kind: LibraryItemKind,
    id: String,
    title: String,
    updated_ms: u64,
    project: Option<String>,
    deck_dot: Option<(Color, &'static str)>,
}

/// Keyboard-activatable row inside the Main view of `LibraryPopover`.
#[derive(Clone, Debug)]
enum PopoverAction {
    New(LibraryItemKind),
    OpenRecent {
        kind: LibraryItemKind,
        id: String,
        title: String,
    },
    OpenLibrary,
}

/// Resolve the default project for newly created notes, decks, and whiteboards in the active space.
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

/// Record a user-visible notice for an unported Library destination and dismiss the popover.
pub fn open_unported_notice(
    s: &mut State,
    kind: &str,
    id: &str,
    title: Option<&str>,
    mode: OpenMode,
) {
    let mut msg = format!("TODO: open {kind} {id}");
    if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
        msg.push_str(&format!(" ({t})"));
    }
    if mode != OpenMode::Tab {
        msg.push_str(&format!(" [{}]", mode.label()));
    }
    s.new_chat.status_notice = Some(msg);
}

/// Fetch notes and whiteboards via `methods::DocList`.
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

/// Kick off initial `doc_list` fetch for Library recent notes & whiteboards.
pub fn start(s: &mut State) {
    refresh_docs(s);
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

/// Create a free-standing note via `methods::DocCreate` and set status notice (Notes view is unported).
pub fn create_note(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_note_with_mode(s, project, OpenMode::Tab, tx);
}

/// Create a free-standing note with an explicit target [`OpenMode`].
pub fn create_note_with_mode(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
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
        move |s, res, _tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.pending_new = None;
            match res {
                Ok(doc) => {
                    s.sidebar.library.error = None;
                    refresh_docs(s);
                    s.sidebar.library.close_reset();
                    let label = if doc.title.trim().is_empty() {
                        "Untitled".to_owned()
                    } else {
                        doc.title.clone()
                    };
                    open_unported_notice(s, "note", &doc.id, Some(&label), mode);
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
            || s.sidebar.library.creating;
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

/// Execute one `"New <kind>"` creation action (or switch to `CreateTerminal` when spawning a
/// terminal on a multi-node mesh with plain click / Enter).
fn run_new_action(s: &mut State, kind: LibraryItemKind, mode: OpenMode, force_local: bool, tx: &mut Tx) {
    match kind {
        LibraryItemKind::Note => create_note_with_mode(s, None, mode, tx),
        LibraryItemKind::Deck => decks::create_deck_with_options(s, None, None, None, mode, tx),
        LibraryItemKind::Whiteboard => whiteboards::create_whiteboard_with_mode(s, None, mode, tx),
        LibraryItemKind::Terminal => {
            if !force_local && has_multiple_nodes(s) && mode == OpenMode::Tab {
                s.sidebar.library.subview = LibrarySubView::CreateTerminal;
                s.sidebar.library.error = None;
                s.sidebar.library.open_row_menu = None;
            } else {
                let local_name = s
                    .pickers
                    .mesh
                    .as_ref()
                    .map(|m| m.self_name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| "This machine".to_owned());
                create_terminal::create_user_terminal(
                    s,
                    None,
                    "local".to_owned(),
                    local_name,
                    true,
                    mode,
                    tx,
                );
            }
        }
    }
}

/// Execute one [`PopoverAction`] (from keyboard `Enter` or pointer activation).
fn run_popover_action(s: &mut State, action: &PopoverAction, mode: OpenMode, tx: &mut Tx) {
    match action {
        PopoverAction::New(kind) => run_new_action(s, *kind, mode, false, tx),
        PopoverAction::OpenRecent { kind, id, title } => {
            s.sidebar.library.close_reset();
            open_unported_notice(s, kind.label(), id, Some(title), mode);
        }
        PopoverAction::OpenLibrary => {
            s.sidebar.library.close_reset();
            open_unported_notice(s, "library", "/library", None, mode);
        }
    }
}

/// Render the 14 px icon for a [`LibraryItemKind`].
fn kind_icon(kind: LibraryItemKind, color: Color) -> El {
    match kind {
        LibraryItemKind::Note => icons::sticky_note(14.0, color),
        LibraryItemKind::Deck => icons::layers(14.0, color),
        LibraryItemKind::Whiteboard => icons::presentation(14.0, color),
        LibraryItemKind::Terminal => icons::terminal(14.0, color),
    }
}

/// Collect unified, lens-filtered, query-filtered, deduplicated, recency-sorted items for the
/// `"Recent"` section (`LibraryPopover.tsx`).
fn collect_recent_items(s: &State, cx: &Cx<State>, q: &str) -> Vec<RecentItem> {
    let t = tok(cx);
    let lens = workspaces::active_lens(s);
    let in_lens = |project: Option<&str>| -> bool {
        match &lens.projects {
            None => true,
            Some(allowed) => project.is_some_and(|p| allowed.iter().any(|a| a == p)),
        }
    };

    let mut seen: HashSet<(LibraryItemKind, String)> = HashSet::new();
    let mut items: Vec<RecentItem> = Vec::new();

    for doc in &s.sidebar.library.docs {
        let kind = match doc.kind {
            DocKind::Note | DocKind::Board => LibraryItemKind::Note,
            DocKind::Whiteboard => LibraryItemKind::Whiteboard,
            _ => continue,
        };
        if !in_lens(doc.project.as_deref()) {
            continue;
        }
        if !seen.insert((kind, doc.id.clone())) {
            continue;
        }
        let title = if doc.title.trim().is_empty() {
            match kind {
                LibraryItemKind::Whiteboard => "Untitled whiteboard".to_owned(),
                _ => "Untitled".to_owned(),
            }
        } else {
            doc.title.clone()
        };
        items.push(RecentItem {
            kind,
            id: doc.id.clone(),
            title,
            updated_ms: u64::try_from(doc.updated_ms).unwrap_or(0),
            project: doc.project.clone(),
            deck_dot: None,
        });
    }

    for deck in &s.sidebar.desks.decks {
        if !in_lens(deck.project.as_deref()) {
            continue;
        }
        if !seen.insert((LibraryItemKind::Deck, deck.id.clone())) {
            continue;
        }
        let title = if deck.title.trim().is_empty() {
            "Untitled deck".to_owned()
        } else {
            deck.title.clone()
        };
        items.push(RecentItem {
            kind: LibraryItemKind::Deck,
            id: deck.id.clone(),
            title,
            updated_ms: u64::try_from(deck.updated_ms).unwrap_or(0),
            project: deck.project.clone(),
            deck_dot: decks::deck_live_dot(*t, deck),
        });
    }

    for term in &s.sidebar.library.user_terminals {
        let term_id = if term.engine.is_empty() {
            term.shell.clone()
        } else {
            format!("{}/{}", term.engine, term.shell)
        };
        if !seen.insert((LibraryItemKind::Terminal, term_id.clone())) {
            continue;
        }
        let title = if term.name.trim().is_empty() {
            "Terminal".to_owned()
        } else {
            term.name.clone()
        };
        items.push(RecentItem {
            kind: LibraryItemKind::Terminal,
            id: term_id,
            title,
            updated_ms: term.created_ms,
            project: None,
            deck_dot: None,
        });
    }

    if !q.is_empty() {
        items.retain(|item| {
            item.title.to_lowercase().contains(q)
                || item.kind.type_badge().to_lowercase().contains(q)
                || item.kind.label().contains(q)
                || item
                    .project
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(q))
        });
    }

    items.sort_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| a.id.cmp(&b.id))
    });

    let cap = if q.is_empty() { POPOVER_CAP } else { SEARCH_CAP };
    items.truncate(cap);
    items
}

/// Hover-revealed split-pane (`columns_2`) and pop-out window (`app_window`) buttons on a Library
/// row (`RowHoverButtons` in `LibraryPopover.tsx`).
fn row_hover_buttons(
    s: &State,
    cx: &Cx<State>,
    key_prefix: &str,
    action: PopoverAction,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let can_popout = s.new_chat.can_popout;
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
        .help("Open in split pane (⌥ click)")
        .size(22.0, 22.0)
        .center()
        .radius(6.0)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(disabled)
        .hover_fill(t.sidebar_accent)
        .child(icons::columns_2(13.0, t.fg_secondary))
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
            .size(22.0, 22.0)
            .center()
            .radius(6.0)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .disabled(disabled)
            .hover_fill(t.sidebar_accent)
            .child(icons::app_window(13.0, t.fg_secondary))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                run_popover_action(s, &win_action, OpenMode::Window, tx);
            });
        actions = actions.child(win_btn);
    }

    actions
}

/// Per-row `⋯` `OpenModeMenu` dropdown (`Open in tab` / `Replace current tab` / `Open in split pane`
/// / `Open in new window`), matching `OpenModeMenu` in `LibraryPopover.tsx`.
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
    let can_popout = s.new_chat.can_popout;

    let row_id_toggle = row_id.to_owned();
    let trigger = el()
        .key(format!("{menu_key}/trigger"))
        .role("button")
        .label("Open options")
        .help("Open options")
        .size(22.0, 22.0)
        .center()
        .radius(6.0)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(disabled)
        .fill(if open {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent)
        .group_opacity(if open { 1.0 } else { 0.0 }, 1.0)
        .child(icons::more_horizontal(13.0, t.fg_secondary))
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
            "replace",
            "Replace current tab",
            DropdownMenuItemProps::default().shortcut("⌘↵"),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.open_row_menu = None;
                run_popover_action(s, &act_replace, OpenMode::Replace, tx);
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
                .shortcut("⌥↵"),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.open_row_menu = None;
                run_popover_action(s, &act_pane, OpenMode::Pane, tx);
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
    let multi_node = has_multiple_nodes(s);

    let all_new_kinds = [
        LibraryItemKind::Note,
        LibraryItemKind::Deck,
        LibraryItemKind::Whiteboard,
        LibraryItemKind::Terminal,
    ];
    let visible_new: Vec<LibraryItemKind> = all_new_kinds
        .into_iter()
        .filter(|k| q.is_empty() || k.new_search_haystack().contains(&q))
        .collect();

    let recent_items = collect_recent_items(s, cx, &q);

    // Build flat keyboard action index list: New items -> Recent items -> Open Library footer.
    let mut actions: Vec<PopoverAction> =
        Vec::with_capacity(visible_new.len() + recent_items.len() + 1);
    for &kind in &visible_new {
        actions.push(PopoverAction::New(kind));
    }
    for item in &recent_items {
        actions.push(PopoverAction::OpenRecent {
            kind: item.kind,
            id: item.id.clone(),
            title: item.title.clone(),
        });
    }
    let footer_action_idx = actions.len();
    actions.push(PopoverAction::OpenLibrary);

    let highlighted = s
        .sidebar
        .library
        .highlighted_index
        .min(actions.len().saturating_sub(1));

    // Search header bar with keyboard navigation (`Up`, `Down`, `Enter`, `Right`).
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
                theme::text_px(13.0, 18.0, weight::NORMAL),
            )
            .key("sidebar/lib/search-input")
            .single_line()
            .label("Search library")
            .placeholder("Search library…", t.fg_tertiary)
            .color(t.fg_primary)
            .autofocus()
            .grow(1.0)
            .min_w(0.0)
            .on_edit(|s: &mut State| -> &mut TextEdit { &mut s.sidebar.library.query })
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.highlighted_index = 0;
            })
            .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| -> bool {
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
                        ) && has_multiple_nodes(s)
                        {
                            s.sidebar.library.subview = LibrarySubView::CreateTerminal;
                            s.sidebar.library.error = None;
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
                .hover_fill(t.sidebar_accent)
                .child(icons::x(12.0, t.fg_tertiary))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.library.query.clear();
                    s.sidebar.library.highlighted_index = 0;
                }),
        );
    }

    // Scrollable body containing Error banner, "New" section, and "Recent" section.
    let mut body = col()
        .key("sidebar/lib/scroll-body")
        .w_full()
        .max_h(348.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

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

    // "New" quick-create section.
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
            let is_hl = highlighted == i;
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
                        .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );

            if !creating {
                let row_id_ctx = row_id.clone();
                main_btn = main_btn
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Tab, false, tx);
                    })
                    .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Replace, true, tx);
                    })
                    .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Pane, true, tx);
                    })
                    .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Window, true, tx);
                    })
                    .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                        run_new_action(s, kind, OpenMode::Tab, true, tx);
                    })
                    .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                        s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                    });
            }

            let mut new_row = row()
                .key(key_prefix.clone())
                .hover_group()
                .w_full()
                .min_h(32.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .fill(if is_hl {
                    t.sidebar_accent.alpha(0.65)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .dim(if creating && !is_pending { 0.55 } else { 1.0 })
                .child(main_btn);

            if kind == LibraryItemKind::Terminal && multi_node {
                new_row = new_row.child(
                    el().key(format!("{key_prefix}/choose-node"))
                        .role("button")
                        .label("Choose machine")
                        .help("Choose machine…")
                        .size(22.0, 22.0)
                        .center()
                        .radius(6.0)
                        .cursor(if creating {
                            Cursor::Default
                        } else {
                            Cursor::Pointer
                        })
                        .disabled(creating)
                        .hover_fill(t.sidebar_accent)
                        .child(icons::chevron_right(13.0, t.fg_tertiary))
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.sidebar.library.subview = LibrarySubView::CreateTerminal;
                            s.sidebar.library.error = None;
                            s.sidebar.library.open_row_menu = None;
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

    // Divider between "New" and "Recent".
    if !visible_new.is_empty() {
        body = body.child(
            el().key("sidebar/lib/sep-recent")
                .w_full()
                .h(1.0)
                .my(2.0)
                .fill(t.border_subtle),
        );
    }

    // "Recent" unified list section.
    body = body.child(
        text("Recent")
            .key("sidebar/lib/heading-recent")
            .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
            .color(t.fg_tertiary)
            .px(8.0)
            .pt(4.0)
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
                .py(10.0)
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
                .py(10.0),
        );
    } else {
        for (idx, item) in recent_items.iter().enumerate() {
            let action_idx = visible_new.len() + idx;
            let is_hl = highlighted == action_idx;
            let row_id = format!("recent-{}-{}", item.kind.label(), item.id);
            let key_prefix = format!("sidebar/lib/recent/{idx}/{}/{}", item.kind.label(), item.id);
            let action = PopoverAction::OpenRecent {
                kind: item.kind,
                id: item.id.clone(),
                title: item.title.clone(),
            };
            let rel_time = if item.updated_ms > 0 {
                ago(item.updated_ms, now)
            } else {
                String::new()
            };

            let mut main_btn = row()
                .key(format!("{key_prefix}/main"))
                .role("button")
                .label(format!("{}: {}", item.kind.type_badge(), item.title))
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(kind_icon(item.kind, t.fg_tertiary));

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
                    .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .help_when_truncated(item.title.clone()),
            );

            let act_tab = action.clone();
            let act_cmd = action.clone();
            let act_alt = action.clone();
            let act_shift = action.clone();
            let act_mid = action.clone();
            let row_id_ctx = row_id.clone();

            main_btn = main_btn
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_tab, OpenMode::Tab, tx);
                })
                .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_cmd, OpenMode::Replace, tx);
                })
                .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_alt, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_shift, OpenMode::Window, tx);
                })
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &act_mid, OpenMode::Tab, tx);
                })
                .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                    s.sidebar.library.open_row_menu = Some(row_id_ctx.clone());
                });

            let mut item_row = row()
                .key(key_prefix.clone())
                .hover_group()
                .w_full()
                .min_h(32.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(5.0)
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
                .child(open_mode_menu(s, cx, &row_id, action, false));

            body = body.child(item_row);
        }
    }

    // Footer: "Open Library →" + hover pane/window buttons + keyboard hint.
    let footer_hl = highlighted == footer_action_idx;
    let footer_action = PopoverAction::OpenLibrary;
    let footer_row = row()
        .key("sidebar/lib/footer-row")
        .hover_group()
        .w_full()
        .min_h(32.0)
        .items_center()
        .gap(4.0)
        .px(8.0)
        .py(5.0)
        .radius(radius::SM)
        .fill(if footer_hl {
            t.sidebar_accent.alpha(0.65)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(
            row()
                .key("sidebar/lib/footer-open")
                .role("button")
                .label("Open Library")
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::landmark(14.0, t.fg_tertiary))
                .child(
                    text("Open Library →")
                        .font(theme::text_px(13.0, 18.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &PopoverAction::OpenLibrary, OpenMode::Tab, tx);
                })
                .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &PopoverAction::OpenLibrary, OpenMode::Replace, tx);
                })
                .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &PopoverAction::OpenLibrary, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &PopoverAction::OpenLibrary, OpenMode::Window, tx);
                })
                .on_middle_press(|s: &mut State, tx: &mut Tx| {
                    run_popover_action(s, &PopoverAction::OpenLibrary, OpenMode::Tab, tx);
                }),
        )
        .child(row_hover_buttons(
            s,
            cx,
            "sidebar/lib/footer",
            footer_action,
            false,
        ));

    let shortcut_hint = text("↵ tab · ⌘↵ replace · ⌥↵ pane · ⇧↵ window")
        .key("sidebar/lib/shortcut-hint")
        .font(theme::text_px(10.5, 14.0, weight::NORMAL))
        .color(t.fg_tertiary)
        .px(8.0)
        .pt(2.0)
        .pb(2.0)
        .truncate();

    col()
        .key("sidebar/lib/main")
        .w_full()
        .gap(2.0)
        .child(search_bar)
        .child(body)
        .child(
            el().key("sidebar/lib/sep-footer")
                .w_full()
                .h(1.0)
                .mt(2.0)
                .fill(t.border_subtle),
        )
        .child(footer_row)
        .child(shortcut_hint)
}

/// Dispatch between `LibrarySubView::Main` and `LibrarySubView::CreateTerminal`.
fn library_popover_body(s: &State, cx: &mut Cx<State>) -> El {
    match s.sidebar.library.subview {
        LibrarySubView::Main => library_main_view(s, cx),
        LibrarySubView::CreateTerminal => create_terminal::create_terminal_view(s, cx),
    }
}

/// Shared `PopoverProps` for the Library popover (`w(320.0)` matching React `w-80`, `max_h(460.0)`, `Side::Right`).
fn library_popover_props(side_offset: f32) -> PopoverProps {
    PopoverProps::default()
        .side(Side::Right)
        .align(Align::Start)
        .side_offset(side_offset)
        .collision_padding(8.0)
        .width(Some(320.0))
        .max_height(460.0)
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
    let icon_color = if open {
        t.sidebar_accent_foreground
    } else {
        t.fg_secondary
    };

    let trigger = chrome::sidebar_nav_row(
        cx,
        "sidebar/lib/nav-row",
        icons::landmark(16.0, icon_color),
        "Library",
        open,
        Some(chrome::sidebar_row_actions(
            cx,
            "sidebar/lib/nav-actions",
            "/library",
            "Library",
        )),
        |s: &mut State, tx: &mut Tx| {
            toggle_library_popover(s, tx);
        },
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
    let any_open = open || s.sidebar.rail.open_popover.is_some();

    let mut trigger = el()
        .key("sidebar/lib/rail-btn")
        .role("button")
        .label("Library")
        .size(36.0, 36.0)
        .center()
        .radius(radius::MD)
        .fill(if open {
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
            if open {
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
                        || s.sidebar.library.creating;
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
