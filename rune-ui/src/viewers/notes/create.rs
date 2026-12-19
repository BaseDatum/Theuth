//! Create-new-note / create-new-board RPC helper.
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn create_doc(_s: &mut State, _kind: &str, _title: Option<&str>, _tx: &mut Tx) {
    todo!("lane viewer-notes: methods::DocCreate")
}
