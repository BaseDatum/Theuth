//! Collapsible thinking / reasoning block with streaming pulse, elapsed duration, and chevron toggle.
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/MessageReasoning.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-messages: render collapsible MessageReasoning block")
}
