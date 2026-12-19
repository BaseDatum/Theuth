//! `json-render` + `openui` + `widgets` generative surface system (`SurfaceSpec`, `SurfaceNode`, `JsonRenderFence`).
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/*`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;

use rune::{Cx, El};
use serde::{Deserialize, Serialize};

use crate::app::State;

pub mod catalog;
pub mod diagrams;
pub mod openui;
pub mod parse;
pub mod registry;
pub mod widgets;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceElement {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub props: serde_json::Value,
    #[serde(default)]
    pub children: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    pub root: String,
    pub elements: BTreeMap<String, SurfaceElement>,
}

pub fn view_json_render_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    streaming: bool,
    session_id: &str,
) -> El {
    todo!("session-surface-core: parse incremental json-render spec and render via registry")
}
