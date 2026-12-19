//! Live node/PTY terminal host reusing `crate::term` (`ghostty-term`).
//!
//! Owned by lane `viewer-terminals`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _engine: &str,
    _shell: &str,
    _host: &ViewHost,
) -> El {
    todo!("lane viewer-terminals: NodeTerminal reusing crate::term")
}

pub fn view_pty(_s: &State, _cx: &mut Cx<State>, _pty_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-terminals: PTY tile reusing crate::term")
}
