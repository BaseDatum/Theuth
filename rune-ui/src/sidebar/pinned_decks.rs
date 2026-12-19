//! Pinned Decks rows (expanded sidebar), rail icons (collapsed rail), and `DeckPinIcons` lookup.
//!
//! Ports `components/sidebar/PinnedDecks.tsx` and `components/decks/DeckPinIcons.ts`.
//! Owned by the `sidebar-desks` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Cx, El};

use crate::app::State;
use crate::theme::Tok;
use crate::wire::types::DeckSummary;

/// Render pinned deck rows in the expanded sidebar nav list (`None` when no decks are pinned).
pub fn pinned_decks_rows(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("sidebar-desks: pinned_decks_rows")
}

/// Render pinned deck icon buttons in the collapsed 56 pt rail (`None` when no decks are pinned).
pub fn pinned_decks_rail(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("sidebar-desks: pinned_decks_rail")
}

/// Resolve a Deck pin icon key (kebab-case or PascalCase) to a `crate::icons` glyph,
/// falling back to `icons::layout_dashboard`.
pub fn deck_pin_icon(key: Option<&str>, size: f32, color: Color) -> El {
    todo!("sidebar-desks: deck_pin_icon")
}

/// Resolve a Deck pin accent colour key (`project-*` mineral tokens + legacy aliases).
pub fn deck_pin_color(t: Tok, color_key: Option<&str>) -> Option<Color> {
    todo!("sidebar-desks: deck_pin_color")
}

/// Return pinned decks sorted deterministically by `pin.order`, display label, then `id`.
pub fn sort_pinned_decks(decks: &[DeckSummary]) -> Vec<&DeckSummary> {
    todo!("sidebar-desks: sort_pinned_decks")
}
