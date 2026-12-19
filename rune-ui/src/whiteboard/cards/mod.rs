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

pub use bodies::{STICKY_MAX, commit_edit, enter_edit, frame_colour, info_chip, kind_icon, kind_name};
pub use page_card::{CARD_HEADER, DevicePreset, PageViewport, page_point, page_viewport};
pub use task_card::{TaskMoveAction, TaskMoveIcon, open_blockers_count, owner_label, short_id, task_moves, task_tools};
pub use view_card::{LeaveTarget, leaves_card, view_card_path, view_card_title};
pub use web_card::{view_sheet_body, web_favicon};
pub use web_live::{
    FollowAction, FollowState, MIN_SIDE, PREVIEW_WIDTH, SETTLE_MS, WebRect,
    auto_demote_if_needed, host_of, is_loopback, set_live, step_follow, valid_web_url, web_id,
    web_slot_key,
};

pub fn view_card_body(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    lod: LodLevel,
) -> El {
    bodies::view(s, cx, doc_id, card, lod)
}
