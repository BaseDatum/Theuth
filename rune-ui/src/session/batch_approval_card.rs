//! Batched secret approval card (`BatchApprovalCard`) with session-remember option and seal countdown.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/BatchApprovalCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::CardCtx;

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, batch_id: &str) -> El {
    todo!("session-approvals: render BatchApprovalCard")
}
