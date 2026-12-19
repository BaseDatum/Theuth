//! User message bubble, attachments, voice note/spoken formatting, and edit/resend/fork actions.
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/{MessageUser,Attachments,AttachChip}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-messages: render MessageUser bubble with attachments and hover actions")
}
