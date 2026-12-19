//! `json-render` diagram dispatcher (all 25 diagram kinds) and shared palette/axis/legend helpers.
//! Lane: `session-surface-diagrams-charts`. React source: `crates/desktop/ui/src/components/chat/surface/diagrams/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub mod charts;
pub mod flow_area;
pub mod graph;
pub mod matrix;
pub mod process;
pub mod schedule;
pub mod sequence;

pub fn render_diagram(
    s: &State,
    cx: &mut Cx<State>,
    kind: &str,
    props: &serde_json::Value,
    key: &str,
    session_id: &str,
) -> El {
    todo!("session-surface-diagrams-charts: dispatch all 25 diagram kinds across charts/flow_area/matrix/graph/sequence/process/schedule")
}
