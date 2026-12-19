//! Whiteboard card body renderers across all `CardKind` variants and LOD levels.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod bodies;
pub mod page_card;
pub mod task_card;
pub mod view_card;
pub mod web_card;
pub mod web_live;

use rune::{Cx, El};

use crate::app::State;
use super::lod::LodLevel;
use super::model::Card;

pub fn view_card_body(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    lod: LodLevel,
) -> El {
    bodies::view(s, cx, doc_id, card, lod)
}
