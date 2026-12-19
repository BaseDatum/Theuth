//! All non-whiteboard, non-deck viewer screens opened from the Library or Trellis panes.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod artifacts;
pub mod board;
pub mod editor;
pub mod knowledge;
pub mod meetings;
pub mod notebooks;
pub mod notes;
pub mod secrets;
pub mod sources;
pub mod terminals;
pub mod webarchive;

use rune::{KeyEvent, Tx};

use crate::app::State;
use crate::wire;

/// Aggregated state for all viewers under `State::viewers`.
#[derive(Default)]
pub struct ViewersState {
    pub secrets: secrets::SecretsVaultState,
    pub artifacts: artifacts::ArtifactsViewerState,
    pub webarchive: webarchive::WebArchiveViewerState,
    pub notes: notes::NotesState,
    pub editor: editor::EditorState,
    pub board: board::BoardState,
    pub knowledge: knowledge::KnowledgeState,
    pub notebooks: notebooks::NotebooksState,
    pub sources: sources::SourcesState,
    pub terminals: terminals::TerminalsState,
    pub meetings: meetings::MeetingsState,
}

pub fn start(s: &mut State) {
    secrets::start(s);
    artifacts::start(s);
    webarchive::start(s);
    notes::start(s);
    knowledge::start(s);
    notebooks::start(s);
    sources::start(s);
    terminals::start(s);
    meetings::start(s);
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    secrets::on_event(s, ev, tx);
    artifacts::on_event(s, ev, tx);
    webarchive::on_event(s, ev, tx);
    notes::on_event(s, ev, tx);
    board::on_event(s, ev);
    knowledge::on_event(s, ev, tx);
    notebooks::on_event(s, ev, tx);
    sources::on_event(s, ev, tx);
    terminals::on_event(s, ev, tx);
    meetings::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    secrets::poll(s, now, tx)
        | webarchive::poll(s, now, tx)
        | notes::poll(s, now, tx)
        | editor::poll(s, now, tx)
        | knowledge::poll(s, now, tx)
        | notebooks::poll(s, now, tx)
        | terminals::poll(s, now, tx)
        | meetings::poll(s, now, tx)
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    secrets::on_key(s, k, tx)
        || artifacts::on_key(s, k, tx)
        || webarchive::on_key(s, k, tx)
        || editor::on_key(s, k, tx)
        || notes::on_key(s, k, tx)
        || board::on_key(s, k, tx)
        || knowledge::on_key(s, k, tx)
        || notebooks::on_key(s, k, tx)
        || terminals::on_key(s, k, tx)
        || meetings::on_key(s, k, tx)
}
