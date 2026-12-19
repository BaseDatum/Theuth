//! Statistical charts: BarChart, LineChart (`rune_kit::chart`), ScatterChart, RadarChart, Waterfall, Funnel.
//! Lane: `session-surface-diagrams-charts`. React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{BarChart,LineChart,ScatterChart,RadarChart,Waterfall,Funnel}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    todo!("session-surface-diagrams-charts: render BarChart/LineChart/ScatterChart/RadarChart/Waterfall/Funnel")
}
