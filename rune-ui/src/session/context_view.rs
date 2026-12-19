//! Model's-eye ContextViewBody, PromptViewBody, WindowBar, and BlockCard.
//! Lane: `session-header`. React source: `crates/desktop/ui/src/components/context-view/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_context(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render ContextViewBody with WindowBar and BlockCards")
}

pub fn view_prompt(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render PromptViewBody")
}
