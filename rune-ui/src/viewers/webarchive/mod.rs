//! Web Archive viewer (`/archives/$id` and `TileKind::Archive`).
//!
//! Ports `crates/desktop/ui/src/components/webarchive/{WebArchiveViewer.tsx, types.ts}`.
//! Reuses `crate::web` for live archived HTML `Page` tab and `rune_kit::Markdown` for `Reader` tab.
//!
//! Owned by lane `viewer-webarchive`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod types;
pub mod viewer;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{WebArchiveDetail, WebArchiveFormatPayload};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveViewerTab {
    #[default]
    Reader,
    Page,
    Shot,
    Text,
    Links,
    Meta,
}

#[derive(Default)]
pub struct ArchiveOpenRecord {
    pub detail: Option<WebArchiveDetail>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected_snapshot_id: Option<String>,
    pub active_tab: ArchiveViewerTab,
    pub formats: BTreeMap<String, WebArchiveFormatPayload>,
    pub recapturing: bool,
    pub tag_draft: String,
    pub show_meta_drawer: bool,
}

#[derive(Default)]
pub struct WebArchiveViewerState {
    pub by_id: BTreeMap<String, ArchiveOpenRecord>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_loaded(_s: &mut State, _archive_id: &str, _snapshot_id: Option<&str>) {
    todo!("lane viewer-webarchive: methods::WebArchiveGet + WebArchiveReadFormat")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
    host: &ViewHost,
) -> El {
    viewer::view(s, cx, archive_id, snapshot_id, host)
}
