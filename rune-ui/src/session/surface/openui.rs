//! OpenUI fence parser and renderer (`OpenUIFence`).
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{OpenUIFence,OpenUIFenceImpl,OpenUIFenceShared}.*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_openui_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    streaming: bool,
    session_id: &str,
) -> El {
    todo!("session-surface-core: parse and render OpenUIFence")
}
