//! Dynamic structured ElementFormCard answering `ElementFormRequested` via `AnswerElementForm` RPC.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/ElementFormCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::CardCtx;

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, form_id: &str, from: Option<&str>) -> El {
    todo!("session-approvals: render ElementFormCard")
}
