//! Deck status dot, row helpers, and `methods::DeckCreate` action for `LibraryPopover` & `PinnedDecks`.
//!
//! Ports `components/sidebar/Decks.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Tx};

use crate::app::State;
use crate::theme::Tok;
use crate::wire::types::DecksRuntimeState;

/// Map `DecksRuntimeState` to its semantic sidebar status dot colour.
pub fn deck_status_dot(t: Tok, state: DecksRuntimeState) -> Color {
    todo!("sidebar-library: deck_status_dot")
}

/// Create a new deck via `methods::DeckCreate` and record a status notice (Decks view is unported).
pub fn create_deck(s: &mut State, project: Option<String>, tx: &mut Tx) {
    todo!("sidebar-library: create_deck")
}
