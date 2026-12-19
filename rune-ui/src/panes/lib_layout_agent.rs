//! Port of `crates/desktop/ui/src/lib/layout-agent.ts`: `available_views`,
//! `validate_view_path`, `view_title`, and agent `Event::LayoutCommand` / `show_*` dispatch
//! answering via `Request::AnswerLayoutCommand`.
//! Owned by lane `panes-adapter-core`.

use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::wire;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AvailableView {
    pub path: String,
    pub title: String,
    pub detail_templates: Vec<String>,
}

pub fn available_views() -> Vec<AvailableView> {
    todo!("panes-adapter-core: lib_layout_agent::available_views")
}

pub fn validate_view_path(path: &str) -> Result<String, String> {
    todo!("panes-adapter-core: lib_layout_agent::validate_view_path")
}

pub fn view_title(path: &str, explicit: Option<&str>) -> String {
    todo!("panes-adapter-core: lib_layout_agent::view_title")
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    todo!("panes-adapter-core: lib_layout_agent::on_event")
}
