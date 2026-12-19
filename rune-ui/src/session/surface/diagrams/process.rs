//! Process & architecture diagrams: Loop, Layers, Journey, Fishbone, and Swimlane.
//! Lane: `session-surface-diagrams-graphs`. React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{Loop,Layers,Journey,Fishbone,Swimlane}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    todo!("session-surface-diagrams-graphs: render Loop/Layers/Journey/Fishbone/Swimlane")
}
