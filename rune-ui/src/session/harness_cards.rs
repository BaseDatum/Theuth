//! All 13 harness cards: Autoresearch, Broadcast, ChildLost, ChildState, ContactInbox, ContactMessage, Desk, Engine, EngineRestart, Moved, ParentView, Resume, StreamStart, Wake.
//! Lane: `session-peers-harness`. React source: `crates/desktop/ui/src/components/chat/HarnessCards.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render all 13 HarnessCards variants")
}
