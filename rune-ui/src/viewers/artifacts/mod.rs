//! Artifact viewer screen (`/artifacts`, `/artifacts/$callId`).
//!
//! Ports `crates/desktop/ui/src/components/artifacts/{Viewer,ArchiveView,MermaidView,sessionLabel}.tsx`.
//! Reuses existing `crate::web`, `crate::three_d`, `crate::typst_doc`, and
//! `crate::session::{artifact_panel, code_cards, media_image, media_player, mermaid_card, surface}`.
//!
//! Owned by lane `viewer-artifacts`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod archive_view;
pub mod session_label;
pub mod viewer;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{Artifact, ArtifactManifest, ArtifactSearchHit};

#[derive(Default)]
pub struct ArtifactsViewerState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub list: Vec<Artifact>,
    pub details: BTreeMap<String, ArtifactManifest>,
    pub loading_detail: Option<String>,
    pub query: String,
    pub search_hits: BTreeMap<String, ArtifactSearchHit>,
    pub show_source: bool,
    pub selected_archive_entry: Option<String>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane viewer-artifacts: methods::ListArtifacts")
}
pub fn ensure_loaded(_s: &mut State, _call_id: &str) {
    todo!("lane viewer-artifacts: methods::GetArtifact")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    viewer::view_list(s, cx, host)
}
pub fn view_detail(s: &State, cx: &mut Cx<State>, call_id: &str, host: &ViewHost) -> El {
    viewer::view_detail(s, cx, call_id, host)
}
