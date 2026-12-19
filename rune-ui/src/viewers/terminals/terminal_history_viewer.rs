//! Terminal history viewer (`rune_kit::ansi_log` transcript + Commands + Events tabs).
//!
//! Owned by lane `viewer-terminals`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _record_id: &str,
    _hash: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane viewer-terminals: TerminalHistoryViewer")
}
