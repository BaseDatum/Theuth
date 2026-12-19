//! KernelStrip (interpreter picker, kernel status dot, restart/close controls).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/KernelStrip.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, key: &str, lang: &str, session_id: &str) -> El {
    todo!("session-cells: render KernelStrip")
}
