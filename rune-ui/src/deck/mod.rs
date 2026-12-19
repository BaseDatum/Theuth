//! Deck Editor & Live Runtime (`/decks`, `/decks/$id`, `/decks/$id/$`, `/frontpage`, `TileKind::Deck`).
//!
//! Ports `crates/desktop/ui/src/components/decks/*` and `components/apps/*` across 3 lanes:
//! - `deck-runtime`: live stream (`deck_subscribe`), `(run_epoch, seq)` monotonicity, `deck_bind`,
//!   `DecksRenderRequested` -> `AnswerDeckRender`, frontpage RPC & OPML import/export
//! - `deck-sections`: Surface (reusing `crate::session::surface`), HTML (reusing `crate::web` +
//!   bridge/snapshot), OpenUI, Markdown, `DeckCardBody`, `AppHost`
//! - `deck-view`: `DeckView`, `DecksList`, `DeckBindBadge`, `DeckIntervalPicker`, `DeckPinDialog`,
//!   `FrontPageSettingsPanel`

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `deck-runtime`
pub mod bind;
pub mod format;
pub mod frontpage_ask;
pub mod frontpage_opml;
pub mod frontpage_rpc;
pub mod render_client;
pub mod rpc;
pub mod store;
pub mod types;

// Owned by lane `deck-sections`
pub mod app_host;
pub mod card_body;
pub mod deck_markdown;
pub mod html_bridge;
pub mod html_section;
pub mod html_snapshot;
pub mod openui_library;
pub mod openui_provider;
pub mod openui_section;
pub mod surface_section;

// Owned by lane `deck-view`
pub mod bind_badge;
pub mod deck_view;
pub mod decks_list;
pub mod frontpage_settings;
pub mod interval_picker;
pub mod pin_dialog;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{DeckDetail, DeckSummary, FrontpageGetResult};

/// Live runtime stream state for one open Deck (`useDeckLive.ts`).
#[derive(Default)]
pub struct DeckLiveEntry {
    pub deck_id: String,
    pub detail: Option<DeckDetail>,
    pub loading: bool,
    pub error: Option<String>,
    pub stream_handle: Option<u64>,
    pub run_epoch: u64,
    pub last_seq: u64,
    pub live_data: Option<serde_json::Value>,
    pub selected_snapshot_id: Option<String>,
    pub script_drawer_open: bool,
    pub script_draft: String,
    pub script_check_output: Option<String>,
    pub history_section_id: Option<String>,
    pub archive_drawer_open: bool,
    pub settings_open: bool,
    pub pin_dialog_open: bool,
    pub add_section_open: bool,
    pub edit_mode: bool,
}

#[derive(Default)]
pub struct DeckState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list: Vec<DeckSummary>,
    pub open: BTreeMap<String, DeckLiveEntry>,
    pub frontpage: Option<FrontpageGetResult>,
    pub frontpage_loading: bool,
    pub frontpage_settings_open: bool,
    pub frontpage_query: String,
    pub view: deck_view::DeckViewUiState,
}

pub fn start(s: &mut State) {
    render_client::start(s);
}
pub fn ensure_list_loaded(s: &mut State) {
    store::ensure_list_loaded(s);
}
pub fn ensure_loaded(s: &mut State, deck_id: &str, tx: &mut Tx) {
    store::ensure_loaded(s, deck_id, tx);
}
pub fn ensure_frontpage_loaded(s: &mut State, tx: &mut Tx) {
    frontpage_rpc::ensure_loaded(s, tx);
}
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
    render_client::on_event(s, ev, tx);
}
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    store::poll(s, now, tx) | render_client::poll(s, now, tx)
}
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    deck_view::on_key(s, k, tx)
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    decks_list::view(s, cx, host)
}
pub fn view_detail(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    anchor: Option<&str>,
    host: &ViewHost,
) -> El {
    deck_view::view(s, cx, deck_id, anchor, host)
}
pub fn view_frontpage(s: &State, cx: &mut Cx<State>, anchor: Option<&str>, host: &ViewHost) -> El {
    deck_view::view_frontpage(s, cx, anchor, host)
}
