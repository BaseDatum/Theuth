//! Session HeaderMenu and session-mode SessionMenu (rename, pin, fork, rewind, share, memory, context, prompt, loadout, jobs, tools, messaging, archive, delete).
//! Lane: `session-header`. React source: `crates/desktop/ui/src/components/chat/{HeaderMenu,SessionMenu}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render HeaderMenu popover")
}
