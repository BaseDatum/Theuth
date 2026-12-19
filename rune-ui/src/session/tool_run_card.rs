//! Folded consecutive tool calls (`ToolRunCard`): collapsed row keeps chevron, summary, chips, spinner; expanded renders real nested tool cards.
//! Lane: `session-tools-core`. React source: `crates/desktop/ui/src/components/chat/ToolRunCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, PromptRef};

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    entry_indices: &[usize],
    prompts: &[PromptRef],
) -> El {
    todo!("session-tools-core: render ToolRunCard collapsed header and expanded real nested cards")
}
