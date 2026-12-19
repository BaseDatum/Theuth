//! Virtualized transcript (`El::virtual_rows`), stick-to-bottom, jump-to-latest, load-earlier, fork divider, NextSteps, PendingNoteBubble, live activity bar.
//! Lane: `session-transcript`. React source: `crates/desktop/ui/src/components/chat/Transcript.tsx`, `NextSteps.tsx`, `PendingNote.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::CardCtx;

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>) -> El {
    todo!("session-transcript: render virtualized Transcript with Ruler and Jump-to-Latest")
}
