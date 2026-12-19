//! ToolsSheet, MessagingSheet, and JobsSheet (rendered as side sheets or inside `Jobs` tile).
//! Lane: `session-header`. React source: `crates/desktop/ui/src/components/chat/{ToolsSheet,MessagingSheet,JobsSheet}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_tools_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render ToolsSheet")
}

pub fn view_messaging_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render MessagingSheet")
}

pub fn view_jobs_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render JobsSheet / Jobs tile body")
}
