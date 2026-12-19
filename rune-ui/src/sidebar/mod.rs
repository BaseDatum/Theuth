//! Desktop left sidebar and collapsed icon rail (Surface 2).
//!
//! FROZEN SKELETON (`CONTRACT.md` `# Surface 2: left sidebar`).
//! Individual submodules are owned by disjoint implementation lanes; this file owns only the
//! module declarations, the `SidebarState` container, and the top-level delegation facade.

#![allow(dead_code, unused_imports)]

pub mod agent_tree;
pub mod app_sidebar;
pub mod attention_badge;
pub mod chrome;
pub mod create_terminal;
pub mod decks;
pub mod desks;
pub mod engine_switcher;
pub mod indicators;
pub mod library_popover;
pub mod linger;
pub mod open_in_cli;
pub mod pinned_decks;
pub mod project_header;
pub mod rail;
pub mod rail_popover;
pub mod scenes;
pub mod select_bar;
pub mod selection;
pub mod session_item;
pub mod session_list;
pub mod session_menu;
pub mod session_meta_chips;
pub mod session_tree;
pub mod store;
pub mod subagent_row;
pub mod whiteboards;
pub mod workspace_switcher;
pub mod workspaces;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::wire::Event;

/// Top-level sidebar state stored on `crate::app::State::sidebar`.
///
/// Each lane owns its own sub-struct inside its primary module and may add private helper fields
/// there without editing this file.
#[derive(Default)]
pub struct SidebarState {
    pub shell: app_sidebar::ShellState,
    pub store: store::StoreState,
    pub list: session_list::ListState,
    pub item: session_item::ItemState,
    pub menu: session_menu::MenuState,
    pub tree: agent_tree::TreeState,
    pub desks: desks::DesksState,
    pub rail: rail::RailState,
    pub spaces: workspaces::SpacesState,
    pub library: library_popover::LibraryState,
}

/// Mirror desktop sidebar open/rail state into `s.new_chat` so Surface 1's `new_chat::header`
/// computes macOS traffic-light clearance (`corner_pad_left`) and toggle visibility accurately.
pub fn sync_header_flags(s: &mut State) {
    s.new_chat.sidebar_open = s.sidebar.shell.open;
    s.new_chat.sidebar_rail = !s.sidebar.shell.open && s.sidebar.shell.rail_enabled;
}

/// Kick off initial sidebar RPC queries once after frame 1 (`crate::app::start_lanes`).
pub fn start(s: &mut State) {
    store::start(s);
    desks::start(s);
    workspaces::start(s);
    library_popover::start(s);
}

/// Fan incoming `subscribe_events` notifications to sidebar lanes (`crate::app::on_event`).
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    if matches!(ev, Event::UpdateReady(_)) {
        s.sidebar.shell.update_ready = true;
    }
    store::on_event(s, ev, tx);
    agent_tree::on_event(s, ev, tx);
    desks::on_event(s, ev, tx);
    workspaces::on_event(s, ev, tx);
    library_popover::on_event(s, ev, tx);
}

/// Tick sidebar timers (`linger`, rail hover dwell, subagent relative ages).
/// Returns `true` only when visible state changed.
pub fn poll(s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    let now_ms = crate::composer_meta::money::now_ms();
    let store_changed = store::poll(s, now_ms);
    let tree_changed = agent_tree::poll(s, now_ms);
    let rail_changed = rail::poll(s, now_ms);
    store_changed || tree_changed || rail_changed
}

/// Global window key-preview hook (`⌘B` / `⇧⌘S` toggle sidebar, `⌘1`..`⌘9` switch spaces, `Escape`).
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    app_sidebar::on_key(s, ev, tx)
}

/// Toggle desktop sidebar between expanded and collapsed icon rail.
pub fn toggle(s: &mut State, tx: &mut Tx) {
    app_sidebar::toggle(s, tx);
}

/// Explicitly set sidebar open/collapsed state and sync header flags.
pub fn set_open(s: &mut State, open: bool) {
    app_sidebar::set_open(s, open);
}

/// Render the desktop left sidebar (expanded or 56 pt icon rail) plus sidebar-owned overlay portals.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    app_sidebar::view(s, cx)
}
