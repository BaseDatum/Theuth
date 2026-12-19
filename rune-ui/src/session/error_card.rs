//! ErrorCard (rate limit, auth, context overflow, `<message_file>` attachment, retry/switch model).
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/{ErrorCard.tsx,error-card.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-messages: render ErrorCard with code badge, details, and retry controls")
}
