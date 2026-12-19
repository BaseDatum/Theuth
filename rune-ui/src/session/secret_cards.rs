//! SecretRequestCard (masked input, expiry picker, destination, unlock password) and SecretShowCard (timed reveal/copy).
//! Lane: `session-approvals`. React source: `crates/desktop/ui/src/components/chat/{SecretRequestCard.tsx,SecretShowCard.tsx,secret-expiry.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry, PendingSecret};

pub fn view_request(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, secret: &PendingSecret, from: Option<&str>) -> El {
    todo!("session-approvals: render SecretRequestCard / unlock prompt")
}

pub fn view_show(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-approvals: render SecretShowCard with timed reveal and copy")
}
