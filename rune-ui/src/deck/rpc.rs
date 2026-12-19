//! Deck CRUD, section mutations, script check/run, and `DeckInteract` RPC helpers.
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn interact(_s: &mut State, _deck_id: &str, _section_id: &str, _action: serde_json::Value, _tx: &mut Tx) {
    todo!("lane deck-runtime: methods::DeckInteract")
}
