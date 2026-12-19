//! `theuth://` citation pills, hover previews, TaskKeyText resolution, and inline attachment chips.
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/{Citations,TaskKeyText}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_citation_chip(s: &State, cx: &mut Cx<State>, uri: &str, label: &str) -> El {
    todo!("session-messages: render interactive theuth:// CitationLink chip")
}

pub fn view_task_key_text(s: &State, cx: &mut Cx<State>, text: &str) -> El {
    todo!("session-messages: render text with resolved task-key links")
}
