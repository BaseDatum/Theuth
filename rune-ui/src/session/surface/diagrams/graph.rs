//! Graph diagrams: Graph (layered DAG), GraphDelta, StateMachine, Entities (ER), and TreeDiagram.
//! Lane: `session-surface-diagrams-graphs`. React source: `crates/desktop/ui/src/components/chat/surface/Graph.tsx`, `surface/diagrams/{GraphDelta,StateMachine,Entities,TreeDiagram}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    todo!("session-surface-diagrams-graphs: render Graph/GraphDelta/StateMachine/Entities/TreeDiagram")
}
