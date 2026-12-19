//! Shared `DiagramFrame` (zoom/pan via `rune_kit::zoom_pan`, copy/export SVG, fullscreen DiagramTile) and `FenceSnapshot` responder.
//! Lane: `session-artifacts`. React source: `crates/desktop/ui/src/components/chat/{DiagramFrame,FenceSnapshot}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_frame(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    label: &str,
    session_id: &str,
    body: El,
) -> El {
    todo!("session-artifacts: wrap diagram body in zoom/pan DiagramFrame with export/fullscreen controls")
}
