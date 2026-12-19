//! Frontpage RPC loader & search/settings client.
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn ensure_loaded(_s: &mut State, _tx: &mut Tx) {
    todo!("lane deck-runtime: methods::FrontpageGet")
}
