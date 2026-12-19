//! Roster agent desks tile grid + active `DeskTree` + `methods::DeskOpen` RPC.
//!
//! Ports `components/sidebar/Desks.tsx` and `lib/desks.ts`.
//! Owned by the `sidebar-desks` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::wire::Event;
use crate::wire::types::{AgentSummary, DeckSummary};

/// State owned by the `sidebar-desks` lane (`State::sidebar.desks`).
#[derive(Default)]
pub struct DesksState {
    pub agents: Vec<AgentSummary>,
    pub decks: Vec<DeckSummary>,
    pub loading: bool,
    pub opening_agent: Option<String>,
    pub active_desk_agent: Option<String>,
    pub deck_menu_id: Option<String>,
}

/// Kick off initial `agents_list` and `deck_list` RPC fetches.
pub fn start(s: &mut State) {
    todo!("sidebar-desks: start")
}

/// Refresh roster agents via `methods::AgentsList`.
pub fn refresh_agents(s: &mut State) {
    todo!("sidebar-desks: refresh_agents")
}

/// Refresh decks via `methods::DeckList` (shared by `PinnedDecks` and `LibraryPopover`).
pub fn refresh_decks(s: &mut State) {
    todo!("sidebar-desks: refresh_decks")
}

/// React to `DecksChanged`, `AgentGraph`, `TasksChanged`, and `RosterAttention` events.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("sidebar-desks: on_event")
}

/// Open (or focus) an agent's desk session via `methods::DeskOpen` and navigate to `Route::Session`.
pub fn open_desk(s: &mut State, agent_name: String, tx: &mut Tx) {
    todo!("sidebar-desks: open_desk")
}

/// Render the expanded sidebar "Agents" tile grid and active `DeskTree` (returns `None` when empty).
pub fn desks_section(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("sidebar-desks: desks_section")
}
