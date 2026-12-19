//! HeldStrip (held messages with countdown deadline, Release now and Discard RPC actions).
//! Lane: `status-tray`. React source: `crates/desktop/ui/src/components/chat/HeldStrip.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("status-tray: render HeldStrip with deadline countdown, Release, and Discard buttons")
}
