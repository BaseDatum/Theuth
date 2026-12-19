//! Ask Frontpage Q&A RPC helper (`FrontpageAsk`).
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn ask(_s: &mut State, _question: &str, _tx: &mut Tx) {
    todo!("lane deck-runtime: methods::FrontpageAsk")
}
