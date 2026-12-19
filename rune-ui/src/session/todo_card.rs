//! TodoCard checklist with progress count, status icons, and collapse/expand toggle.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/TodoCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-approvals: render TodoCard")
}
