//! Two-register Board reader with wide diagrams, anchor excerpts, side pane, TOC, tour, and Ask.
//!
//! Ports `crates/desktop/ui/src/components/board/*` and `lib/board-ask.ts`.
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod anchors;
pub mod ask;
pub mod blocks;
pub mod board_reader;
pub mod live;
pub mod reveal;
pub mod sections;
pub mod side_pane;
pub mod toc;
pub mod tour;
pub mod units;

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::wire;

pub const PANE_MIN: f32 = 360.0;
pub const PANE_MAX: f32 = 920.0;
pub const PANE_DEFAULT: f32 = 560.0;

#[derive(Clone, Debug)]
pub struct BoardViewUi {
    // Frozen public seam fields (keep names & types verbatim).
    pub active_section: Option<String>,
    pub toc_open: bool,
    pub side_pane_open: bool,
    pub side_pane_width: f32,
    pub active_anchor: Option<String>,
    pub tour_step: Option<usize>,
    pub ask_draft: String,
    pub ask_busy: bool,

    // Rich internal BoardReader state (Design 71 M1–M13).
    pub anchors: anchors::AnchorStoreState,
    pub live: live::LiveStoreState,
    pub reveal: reveal::RevealState,
    pub collapsed: BTreeSet<String>,
    pub excerpt_show_current: BTreeSet<String>,
    pub excerpt_expanded: BTreeSet<String>,
    pub selection: Option<ask::Place>,
    pub selection_dragging: bool,
    pub dragging_pane: bool,
    pub tour_pane_width: f32,
    pub dragging_tour_pane: bool,
    pub toc_card_open: bool,
    pub serif: bool,
    pub copied_key: Option<String>,
    pub return_focus_key: Option<String>,
}

impl Default for BoardViewUi {
    fn default() -> Self {
        Self {
            active_section: None,
            toc_open: true,
            side_pane_open: false,
            side_pane_width: PANE_DEFAULT,
            active_anchor: None,
            tour_step: None,
            ask_draft: String::new(),
            ask_busy: false,
            anchors: anchors::AnchorStoreState::default(),
            live: live::LiveStoreState::default(),
            reveal: reveal::RevealState::default(),
            collapsed: BTreeSet::new(),
            excerpt_show_current: BTreeSet::new(),
            excerpt_expanded: BTreeSet::new(),
            selection: None,
            selection_dragging: false,
            dragging_pane: false,
            tour_pane_width: tour::TOUR_PANE_DEFAULT,
            dragging_tour_pane: false,
            toc_card_open: false,
            serif: true,
            copied_key: None,
            return_focus_key: None,
        }
    }
}

impl BoardViewUi {
    /// Whether the SidePane should currently be displayed.
    pub fn is_side_pane_open(&self) -> bool {
        self.side_pane_open || self.anchors.pinned.is_some()
    }

    /// Resolve the active pinned anchor, falling back to `active_anchor` if set directly.
    pub fn effective_pinned(&self) -> Option<anchors::PinnedAnchor> {
        if let Some(ref pin) = self.anchors.pinned {
            return Some(pin.clone());
        }
        let raw = self.active_anchor.as_deref()?;
        let parsed = anchors::parse_anchor_loose(raw)?;
        Some(anchors::PinnedAnchor {
            anchor: parsed,
            by: raw.to_owned(),
            claim: Some(raw.to_owned()),
        })
    }

    /// Resolve the active Tour session, synthesizing a board tour if `tour_step` was set directly.
    pub fn effective_tour(&self, blocks: &[blocks::DocBlock]) -> Option<anchors::TourSession> {
        if let Some(ref tour) = self.anchors.tour {
            return Some(tour.clone());
        }
        let step = self.tour_step?;
        let stops = units::board_stops(blocks);
        if stops.is_empty() {
            return None;
        }
        let idx = step.min(stops.len() - 1);
        Some(anchors::TourSession {
            stops,
            index: idx,
            by: "board-tour".to_owned(),
            block_id: None,
        })
    }
}

#[derive(Default)]
pub struct BoardState {
    pub by_doc: BTreeMap<String, BoardViewUi>,
    pub last_viewed_doc: Option<String>,
}

impl BoardState {
    pub fn ui(&self, doc_id: &str) -> Option<&BoardViewUi> {
        self.by_doc.get(doc_id)
    }

    pub fn ui_mut(&mut self, doc_id: &str) -> &mut BoardViewUi {
        self.last_viewed_doc = Some(doc_id.to_owned());
        self.by_doc.entry(doc_id.to_owned()).or_default()
    }
}

/// Unpin the active anchor, close the SidePane, and return keyboard focus to the originating span.
pub fn unpin_and_restore_focus(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let focus_back = {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.anchors.unpin();
        ui.side_pane_open = false;
        ui.active_anchor = None;
        ui.return_focus_key.take()
    };
    if let Some(key) = focus_back {
        tx.focus(key, false);
    }
}

/// Sync newly arrived blocks for M7 live drawing reveal and trigger M6 `code.locate`
/// verification whenever the Yjs document revision advances.
pub fn ensure_verified(s: &mut State, doc_id: &str) {
    let (blocks, rev) = match s.doc_sync.channels.get(doc_id) {
        Some(ch) => (blocks::memoized_blocks(doc_id, &ch.doc, ch.revision), ch.revision),
        None => return,
    };

    let needs_verify = {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.reveal.sync_blocks(&blocks);
        ui.live.verified_revision != Some(rev) && !ui.live.verifying
    };

    if needs_verify {
        live::verify_all(s, doc_id, &blocks);
    }
    crate::viewers::editor::note_images::prefetch_doc_images(s, doc_id);
}

/// Optional event hook (recommended to wire from `viewers::on_event` / `notes::on_event`)
/// so board live-reveal and `code.locate` staleness verification refresh automatically
/// on `Event::DocumentChanged` or `Event::DocEvent`.
pub fn on_event(s: &mut State, ev: &wire::Event) {
    if let wire::Event::DocumentChanged(changed) = ev {
        if s.viewers.board.by_doc.contains_key(&changed.doc)
            || s.doc_sync
                .channels
                .get(&changed.doc)
                .and_then(|c| c.meta.as_ref())
                .map(|m| m.kind == "board")
                .unwrap_or(false)
        {
            ensure_verified(s, &changed.doc);
        }
    }
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    board_reader::on_key(s, k, tx)
}

/// Primary Board reader entry point called by `viewers::notes::note_page` when `doc.kind == "board"`.
pub fn view_reader(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    board_reader::view(s, cx, doc_id)
}
