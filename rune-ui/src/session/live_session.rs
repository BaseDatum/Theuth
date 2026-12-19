//! `LiveSession` container: Header + Banners + Transcript + StreamRail/StreamDrawer + BackgroundArea + ComposerRow.
//! Lane: `session-transcript`. React source: `crates/desktop/ui/src/routes/c.$session.tsx`, `components/chat/LiveSession.tsx`.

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
    todo!("session-transcript: render LiveSession vertical shell")
}
