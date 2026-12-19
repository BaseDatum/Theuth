//! Two-register Board reader with wide diagrams, anchor excerpts, side pane, TOC, tour, and Ask.
//!
//! Ports `crates/desktop/ui/src/components/board/*`.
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

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;

pub const PANE_MIN: f32 = 360.0;
pub const PANE_MAX: f32 = 920.0;
pub const PANE_DEFAULT: f32 = 560.0;

#[derive(Clone, Debug)]
pub struct BoardViewUi {
    pub active_section: Option<String>,
    pub toc_open: bool,
    pub side_pane_open: bool,
    pub side_pane_width: f32,
    pub active_anchor: Option<String>,
    pub tour_step: Option<usize>,
    pub ask_draft: String,
    pub ask_busy: bool,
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
        }
    }
}

#[derive(Default)]
pub struct BoardState {
    pub by_doc: BTreeMap<String, BoardViewUi>,
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    board_reader::on_key(s, k, tx)
}

/// Primary Board reader entry point called by `viewers::notes::note_page` when `doc.kind == "board"`.
pub fn view_reader(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    board_reader::view(s, cx, doc_id)
}
