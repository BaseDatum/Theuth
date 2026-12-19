//! Offscreen HTML section snapshot capture for `DeckRenderRequested`.
//!
//! Owned by lane `deck-sections`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn request_snapshot(_s: &mut State, _deck_id: &str, _section_id: &str, _tx: &mut Tx) {
    todo!("lane deck-sections: html_snapshot::request_snapshot")
}
