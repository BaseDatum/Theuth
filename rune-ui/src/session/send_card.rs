//! `SendCard` & `SentResults` peer-message dispatch cards with jump-to-message link.
//! Lane: `session-peers-harness`. React source: `crates/desktop/ui/src/components/chat/{SendCard,SentResults}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render SendCard and SentResults")
}
