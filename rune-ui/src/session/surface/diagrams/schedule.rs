//! Schedule & board diagrams: Gantt, Kanban, and TimelineAxis (`rune_kit::timeline`).
//! Lane: `session-surface-diagrams-graphs`. React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{Gantt,Kanban,TimelineAxis}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    todo!("session-surface-diagrams-graphs: render Gantt/Kanban/TimelineAxis")
}
