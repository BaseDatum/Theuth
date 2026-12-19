//! Whiteboard RPC store, lifecycle, and Yjs revision sync.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire;

pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane whiteboard-model: methods::DocList kind=whiteboard")
}

pub fn ensure_loaded(_s: &mut State, _doc_id: &str, _tx: &mut Tx) {
    todo!("lane whiteboard-model: doc_sync::ensure_open + WbSessions")
}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
