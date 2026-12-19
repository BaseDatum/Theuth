//! Scroll anchoring, stick-to-bottom state machine, jump-to-message flash, and row entrance tracker.
//! Lane: `session-store`. React source: `crates/desktop/ui/src/components/chat/{scroll-anchor,follow,viewport-follow,jump,entrance,lookahead}.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn request_jump(s: &mut State, session_id: &str, entry_id: String, tx: &mut Tx) {
    todo!("session-store: request transcript scroll + flash on target entry")
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = (s, now, tx);
    false
}
