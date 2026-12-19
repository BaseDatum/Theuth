//! Tool call dispatcher across all 22+ specialized tool families + PlainTool + ReminderCard.
//! Lane: `session-tools-core`. React source: `crates/desktop/ui/src/components/chat/{MessageTool.tsx,tool-card.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry, PromptRef};

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    todo!("session-tools-core: dispatch tool Entry to specialized card or PlainTool")
}
