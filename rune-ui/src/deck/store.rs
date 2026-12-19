//! Live Deck store, `(run_epoch, seq)` monotonic stream reducer, and refresh timer.
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire;

pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane deck-runtime: methods::DeckList")
}

pub fn ensure_loaded(_s: &mut State, _deck_id: &str, _tx: &mut Tx) {
    todo!("lane deck-runtime: methods::DeckRead + DeckRuntime")
}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
