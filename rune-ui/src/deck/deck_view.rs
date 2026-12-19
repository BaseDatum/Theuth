//! Primary Deck detail view (`/decks/:id`) and Frontpage view (`/frontpage`).
//!
//! Owned by lane `deck-view`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _deck_id: &str,
    _anchor: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane deck-view: DeckView")
}

pub fn view_frontpage(
    _s: &State,
    _cx: &mut Cx<State>,
    _anchor: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane deck-view: FrontpageView")
}
