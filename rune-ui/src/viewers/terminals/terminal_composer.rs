//! Multiline command composer bar for live terminals.
//!
//! Owned by lane `viewer-terminals`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _pty_id: &str) -> El {
    todo!("lane viewer-terminals: TerminalComposer")
}
