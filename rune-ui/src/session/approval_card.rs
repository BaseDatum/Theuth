//! Single tool approval card (`ApprovalCard`) with allow once/session/always, deny + reason, countdown, and diff preview.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/{ApprovalCard.tsx,approvals-level.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, PendingApproval};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, approval: &PendingApproval, from: Option<&str>) -> El {
    todo!("session-approvals: render ApprovalCard")
}
