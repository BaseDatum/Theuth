//! Native Mermaid diagram renderer using `rune_kit::mermaid` + source toggle + fullscreen DiagramTile button.
//! Lane: `session-artifacts`. React source: `crates/desktop/ui/src/components/chat/Mermaid.tsx`, `components/artifacts/MermaidView.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, key: &str, source: &str, session_id: &str) -> El {
    todo!("session-artifacts: render Mermaid diagram via rune_kit::mermaid inside DiagramFrame")
}
