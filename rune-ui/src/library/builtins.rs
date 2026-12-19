//! Built-in tools enable/disable & always-ask list (`Builtins.tsx`).
//! Owned by lane `library-tools`.

use rune::{Cx, El};
use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _session: Option<&str>) -> El {
    todo!("lane library-tools: render Builtin tools list with switch + AlwaysAskSelect")
}
