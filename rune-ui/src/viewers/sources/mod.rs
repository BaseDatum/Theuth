//! Notebook Sources column, Source cards, Add Source menu, and `/sources/$id` reader.
//!
//! Ports `crates/desktop/ui/src/components/sources/*` and `components/notebooks/SourcesColumn.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod add_source_menu;
pub mod origin;
pub mod source_card;
pub mod source_page;
pub mod sources_column;

use std::collections::BTreeMap;

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::RpcComposeSource;

#[derive(Default)]
pub struct SourcesState {
    pub details: BTreeMap<String, RpcComposeSource>,
    pub list_by_notebook: BTreeMap<String, Vec<RpcComposeSource>>,
    pub add_menu_open: bool,
    pub url_draft: String,
    pub text_title_draft: String,
    pub text_body_draft: String,
    pub adding: bool,
    pub error: Option<String>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_loaded(_s: &mut State, _source_id: &str) {
    todo!("lane viewer-sources: methods::SourceGet")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn view_detail(s: &State, cx: &mut Cx<State>, source_id: &str, host: &ViewHost) -> El {
    source_page::view(s, cx, source_id, host)
}

/// Embedded sources column called by `viewers::notebooks::notebook_page`.
pub fn view_column(s: &State, cx: &mut Cx<State>, notebook_id: &str, host: &ViewHost) -> El {
    sources_column::view(s, cx, notebook_id, host)
}
