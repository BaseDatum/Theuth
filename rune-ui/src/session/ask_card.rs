//! Interactive multi-question AskCard (pending form + draft persistence) and AnsweredAskCard summary.
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/{AskCard.tsx,ask-drafts.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry, PendingAsk};

pub fn view_pending(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, ask: &PendingAsk, from: Option<&str>) -> El {
    todo!("session-approvals: render pending AskCard form")
}

pub fn view_answered(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-approvals: render AnsweredAskCard")
}
