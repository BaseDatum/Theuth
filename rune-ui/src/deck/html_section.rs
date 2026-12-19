//! Sandboxed HTML Deck section reusing `crate::web::WebSurface`.
//!
//! Owned by lane `deck-sections`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::wire::types::DeckSection;

pub fn view(_s: &State, _cx: &mut Cx<State>, _deck_id: &str, _section: &DeckSection) -> El {
    todo!("lane deck-sections: HtmlSection reusing crate::web")
}
