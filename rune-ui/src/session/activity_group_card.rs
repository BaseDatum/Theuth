//! Folded non-prose activity group (`ActivityGroupCard`): collapsed summary + chips + spinner; expanded renders real nested rows/runs.
//! Lane: `session-tools-core`. React source: `crates/desktop/ui/src/components/chat/ActivityGroupCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{ActivityItem, CardCtx, PromptRef};

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    items: &[ActivityItem],
    prompts: &[PromptRef],
) -> El {
    todo!("session-tools-core: render ActivityGroupCard collapsed and expanded")
}
