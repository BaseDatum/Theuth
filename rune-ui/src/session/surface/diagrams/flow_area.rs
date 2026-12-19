//! Proportional & flow diagrams: Treemap, Sankey, Venn.
//! Lane: `session-surface-diagrams-charts`. React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{Treemap,Sankey,Venn}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    todo!("session-surface-diagrams-charts: render Treemap/Sankey/Venn")
}
