//! Deck auto-refresh cadence picker (Manual / 1m / 5m / 15m / 1h / Daily).
//!
//! Owned by lane `deck-view`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _deck_id: &str) -> El {
    todo!("lane deck-view: IntervalPicker")
}
