//! Unified Deck section card chrome & `SectionKind` body dispatcher.
//!
//! Owned by lane `deck-sections`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire::types::DeckSection;

pub fn view_section(
    _s: &State,
    _cx: &mut Cx<State>,
    _deck_id: &str,
    _section: &DeckSection,
    _host: &ViewHost,
) -> El {
    todo!("lane deck-sections: CardBody section dispatcher")
}
