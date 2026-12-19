//! Headless/agent `Event::DeckRenderRequested` -> `methods::DeckRenderAnswer` client.
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire;

pub fn start(_s: &mut State) {}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
