//! Meetings & Briefs (`/meetings`, `/meetings/$id`, `/meetings/new`, `/meetings/briefs`).
//!
//! Ports `crates/desktop/ui/src/components/meeting/*` and `components/briefs/*`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod actions;
pub mod bar;
pub mod brief_card;
pub mod brief_column;
pub mod brief_editor;
pub mod brief_search;
pub mod control_center;
pub mod detection_banner;
pub mod enroll_dialog;
pub mod event_switcher;
pub mod meeting_list;
pub mod project_chip;
pub mod review;
pub mod segment_menu;
pub mod start_form;
pub mod store;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{Brief, MeetingManifest, MeetingSummary};

#[derive(Default)]
pub struct MeetingsState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub meetings: Vec<MeetingSummary>,
    pub briefs: Vec<Brief>,
    pub manifests: BTreeMap<String, MeetingManifest>,
    pub start_title: String,
    pub start_project: Option<String>,
    pub request_draft: String,
    pub brief_query: String,
    pub editing_brief_id: Option<String>,
    pub enroll_open: bool,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane viewer-meetings: methods::MeetingList + BriefList")
}
pub fn ensure_loaded(_s: &mut State, _meeting_id: &str) {
    todo!("lane viewer-meetings: methods::MeetingGet")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    meeting_list::view(s, cx, host)
}
pub fn view_detail(s: &State, cx: &mut Cx<State>, meeting_id: &str, host: &ViewHost) -> El {
    control_center::view(s, cx, meeting_id, host)
}
pub fn view_new(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    start_form::view(s, cx, host)
}
pub fn view_briefs(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    brief_search::view(s, cx, host)
}
