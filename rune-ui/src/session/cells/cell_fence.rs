//! Cell, CellFence, CellEditor (`rune_kit::CodeEditor`), CodeTokens, GuestCell, and LineConfirm.
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/{Cell,CellFence,CellEditor,CodeTokens,GuestCell,LineConfirm}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, key: &str, lang: &str, code: &str, session_id: &str) -> El {
    todo!("session-cells: render runnable CellFence with editor, run/stop controls, and outputs")
}
