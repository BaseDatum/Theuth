//! Deck / section data freshness & runtime status badge.
//!
//! Owned by lane `deck-view`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::wire::types::BindStatus;

pub fn view(_s: &State, _cx: &mut Cx<State>, _status: &BindStatus) -> El {
    todo!("lane deck-view: BindBadge")
}
