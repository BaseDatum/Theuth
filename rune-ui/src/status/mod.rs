//! Part C — Global 22 px StatusBar, session composer strips/pills, Folded Horizon drawer, and StreamRail/StreamDrawer.
//!
//! Frozen seams shared across `status-bar`, `status-tray`, `status-streams`, and `s3-scenes`.
//! Do not change public types or signatures here without updating `CONTRACT.md`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::wire::Event;

pub mod background_area;
pub mod bar;
pub mod composer_pills;
pub mod held_strip;
pub mod model;
pub mod notice_history;
pub mod parts;
pub mod pause_all;
pub mod scenes;
pub mod session_composer;
pub mod store;
pub mod stream_drawer;
pub mod stream_header_pills;
pub mod stream_rail;
pub mod streams_store;
pub mod subagent_strip;
pub mod tray_items;
pub mod workspace_chip;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Done,
    Warn,
    Error,
    Progress,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NoticeItem {
    pub id: String,
    pub kind: NoticeKind,
    pub text: String,
    pub detail: Option<String>,
    pub created_ms: u64,
    pub expires_ms: Option<u64>,
    pub action_label: Option<String>,
    pub cancel_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopViewingInfo {
    pub session_id: String,
    pub label: String,
    pub interactive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusPopover {
    NoticeHistory,
    WorkspaceSwitcher,
    PauseAll,
    Advisor,
    Web,
    Double,
    ToolEnv,
    StopHold,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeldMessage {
    pub input_id: String,
    pub preview: String,
    pub deadline_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubagentPill {
    pub session_id: String,
    pub title: String,
    pub running: bool,
    pub unread: bool,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrayPillItem {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub badge: Option<String>,
    pub running: bool,
    pub tile_kind: Option<crate::panes::TileKind>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionTrayState {
    pub horizon_open: bool,
    pub horizon_anim: f32,
    pub tray_items: Vec<TrayPillItem>,
    pub subagents: Vec<SubagentPill>,
    pub docs: Vec<(String, String)>,
    pub links: Vec<(String, String)>,
    pub held: Vec<HeldMessage>,
    pub advisor_enabled: bool,
    pub advisor_model: Option<String>,
    pub web_enabled: bool,
    pub web_provider: Option<String>,
    pub double_active: bool,
    pub tool_envs: Vec<(String, String)>,
    pub contact_allow_pending: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamSummary {
    pub stream_id: String,
    pub label: String,
    pub status: String,
    pub anchor_entry_id: Option<String>,
    pub unread: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SessionStreamsState {
    pub streams: Vec<StreamSummary>,
    pub open_stream_id: Option<String>,
    pub docked: bool,
    pub row_y_offsets: BTreeMap<String, f32>,
}

#[derive(Clone, Debug)]
pub struct StatusState {
    /// Set `true` in Surface 1 & 2 scenes so existing regression snapshots stay pixel-identical.
    pub bar_hidden: bool,
    pub notices: Vec<NoticeItem>,
    pub current_notice: Option<NoticeItem>,
    pub held_notice: Option<NoticeItem>,
    pub held_notice_until_ms: u64,
    pub pause_all: bool,
    pub buckets: Vec<u32>,
    pub spark_snap_dir: i8,
    pub spark_snap_age_s: f32,
    pub last_rx_ms: u64,
    pub last_roll_ms: u64,
    pub desktop_viewing: Option<DesktopViewingInfo>,
    pub active_public_shares: usize,
    pub events_blip_until_ms: u64,
    pub active_popover: Option<StatusPopover>,
    pub trays: BTreeMap<String, SessionTrayState>,
    pub streams: BTreeMap<String, SessionStreamsState>,
    /// Persisted set of collapsed Folded Horizon tray card categories (e.g. `"todos"`, `"jobs"`).
    pub collapsed_tray_cards: std::collections::BTreeSet<String>,
}

impl Default for StatusState {
    fn default() -> Self {
        Self {
            bar_hidden: false,
            notices: Vec::new(),
            current_notice: None,
            held_notice: None,
            held_notice_until_ms: 0,
            pause_all: false,
            buckets: vec![0; 60],
            spark_snap_dir: 0,
            spark_snap_age_s: 0.0,
            last_rx_ms: 0,
            last_roll_ms: 0,
            desktop_viewing: None,
            active_public_shares: 0,
            events_blip_until_ms: 0,
            active_popover: None,
            trays: BTreeMap::new(),
            streams: BTreeMap::new(),
            collapsed_tray_cards: std::collections::BTreeSet::new(),
        }
    }
}

pub fn start(s: &mut State) {
    store::start(s);
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
    streams_store::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let a = store::poll(s, now, tx);
    let b = background_area::poll(s, now, tx);
    a || b
}

pub fn view_status_bar(s: &State, cx: &mut Cx<State>) -> El {
    bar::view(s, cx)
}

pub fn view_background_area(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    background_area::view(s, cx, session_id)
}

pub fn view_session_composer(s: &State, cx: &mut Cx<State>, session_id: &str, wide: bool) -> El {
    session_composer::view(s, cx, session_id, wide)
}

pub fn view_stream_rail(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    stream_rail::view(s, cx, session_id)
}

pub fn view_stream_header_pills(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    stream_header_pills::view(s, cx, session_id)
}

pub fn view_stream_drawer(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    stream_drawer::view(s, cx, session_id)
}
