//! Per-tool / per-MCP-server always-ask selector (`AlwaysAskSelect.tsx`).
//! Owned by lane `library-tools`.

use rune::{Cx, El};
use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _name: &str, _session: Option<&str>, _disabled: bool) -> El {
    todo!("lane library-tools: render AlwaysAskSelect (off / this chat / inherited / always)")
}
