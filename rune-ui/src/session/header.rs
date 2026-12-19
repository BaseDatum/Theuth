//! 52 px session header: sidebar toggle, traffic-light inset, title, inline rename, mode/project chips, StreamHeaderPills, PopoutButton, HeaderMenu trigger, Close pane.
//! Lane: `session-header`. React source: `crates/desktop/ui/src/components/chat/Header.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    pane_leaf: &str,
    first: bool,
    read_only: bool,
) -> El {
    todo!("session-header: render 52 px session Header")
}
