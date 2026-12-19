//! Specialized non-tool/agent cards: BoardCard, BoardQuoteCard, InvokeCard, SkillCard.
//! Lane: `session-peers-harness`. React source: `crates/desktop/ui/src/components/chat/{BoardCard,BoardQuoteCard,InvokeCard,SkillCard}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_board(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render BoardCard / BoardQuoteCard")
}

pub fn view_invoke(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render InvokeCard")
}

pub fn view_skill(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render SkillCard")
}
