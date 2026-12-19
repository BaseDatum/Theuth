//! Multi-item grouped approval card (`ApprovalGroupCard`) with bulk actions, per-item overrides, and collapseAfter.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/ApprovalGroupCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::CardCtx;

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, group_id: &str) -> El {
    todo!("session-approvals: render ApprovalGroupCard")
}
