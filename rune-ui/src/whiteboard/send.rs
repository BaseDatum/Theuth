//! Whiteboard selection -> session dispatch (`WbSendToSession`).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn send_selection_to_session(
    _s: &mut State,
    _doc_id: &str,
    _session_id: Option<&str>,
    _prompt: &str,
    _tx: &mut Tx,
) {
    todo!("lane whiteboard-ink-send: methods::WbSendToSession")
}
