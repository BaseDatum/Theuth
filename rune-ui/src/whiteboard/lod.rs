//! Level-of-detail (LOD) thresholds, live-card budget, and viewport culling for Whiteboard.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/lod.ts` while preserving the frozen
//! [`LodLevel`] and [`lod_for_zoom`] seam used by sibling canvas/card lanes.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use super::geom::{card_box, intersects, pad};
use super::model::{BoxRect, Card, CardKind, WbCardKind};

// ============================================================================
// Frozen zoom-threshold LOD seam
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LodLevel {
    Full,
    Compact,
    Schematic,
}

pub fn lod_for_zoom(zoom: f64) -> LodLevel {
    if zoom >= 0.55 {
        LodLevel::Full
    } else if zoom >= 0.25 {
        LodLevel::Compact
    } else {
        LodLevel::Schematic
    }
}

// ============================================================================
// Per-card LOD & live-mount budget (`canvas/lod.ts`)
// ============================================================================

/// Screen-space width (px) at or above which a budgeted card qualifies for live rendering.
pub const LIVE_PX: f64 = 240.0;
/// Screen-space width (px) below which any card collapses to a compact schematic chip.
pub const CHIP_PX: f64 = 60.0;
/// Idle timeout (ms) after which an unfocused live heavy card may be demoted to snapshot.
pub const IDLE_MS: f64 = 30_000.0;
/// Default simultaneous live heavy-card budget (webviews, terminals, sessions, decks, 3D).
pub const DEFAULT_LIVE_BUDGET: usize = 6;
/// Default off-screen culling margin in world units.
pub const DEFAULT_CULL_MARGIN: f64 = 160.0;

/// Rendering tier for an individual card (`canvas/lod.ts` `Lod`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CardLod {
    /// Tiny colour/title schematic chip (`screen_w < CHIP_PX`).
    Chip,
    /// Static snapshot or lightweight summary preview (`CHIP_PX <= screen_w < LIVE_PX` or over budget).
    #[default]
    Snap,
    /// Full interactive live mount (`screen_w >= LIVE_PX` and within live budget).
    Live,
}

impl CardLod {
    /// Convert a per-card [`CardLod`] into the coarse [`LodLevel`].
    pub fn to_lod_level(self) -> LodLevel {
        match self {
            Self::Live => LodLevel::Full,
            Self::Snap => LodLevel::Compact,
            Self::Chip => LodLevel::Schematic,
        }
    }
}

/// Whether a `WB_SCHEMA = 1` card kind counts against the live-mount budget (`canvas/lod.ts`).
pub fn is_budgeted_kind(kind: WbCardKind) -> bool {
    matches!(
        kind,
        WbCardKind::Page
            | WbCardKind::Web
            | WbCardKind::Terminal
            | WbCardKind::Session
            | WbCardKind::View
            | WbCardKind::Deck
            | WbCardKind::Model
    )
}

/// Whether a `WB_SCHEMA = 1` card kind is cheap enough to skip live-mount budgeting.
pub fn is_cheap_kind(kind: WbCardKind) -> bool {
    !is_budgeted_kind(kind)
}

/// Whether a Rune [`CardKind`] counts against the live-mount budget (`canvas/lod.ts`).
pub fn is_budgeted_card_kind(kind: &CardKind) -> bool {
    matches!(
        kind,
        CardKind::Page { .. }
            | CardKind::Web { .. }
            | CardKind::Terminal { .. }
            | CardKind::Session { .. }
            | CardKind::View { .. }
            | CardKind::Deck { .. }
            | CardKind::Model { .. }
    )
}

/// Distance from the viewport center to the card center in world coordinates (`canvas/lod.ts` `reach`).
pub fn reach(view: BoxRect, card: BoxRect) -> f64 {
    let vcx = view[0] + view[2] * 0.5;
    let vcy = view[1] + view[3] * 0.5;
    let ccx = card[0] + card[2] * 0.5;
    let ccy = card[1] + card[3] * 0.5;
    (ccx - vcx).hypot(ccy - vcy)
}

/// Natural per-card LOD before budget enforcement, purely from screen width (`card_w * zoom`).
pub fn natural_lod(card_w: f64, zoom: f64) -> CardLod {
    let screen_w = card_w * zoom.max(0.0);
    if screen_w < CHIP_PX {
        CardLod::Chip
    } else if screen_w >= LIVE_PX {
        CardLod::Live
    } else {
        CardLod::Snap
    }
}

/// Per-board live-card budget tracker (`canvas/lod.ts`).
#[derive(Clone, Debug)]
pub struct LodBudgetState {
    pub budget: usize,
    /// Last interaction/focus timestamp (unix ms) per card id.
    pub last_active_ms: BTreeMap<String, f64>,
    /// Currently live card ids from the previous frame (hysteresis).
    pub live_ids: BTreeSet<String>,
}

impl Default for LodBudgetState {
    fn default() -> Self {
        Self {
            budget: DEFAULT_LIVE_BUDGET,
            last_active_ms: BTreeMap::new(),
            live_ids: BTreeSet::new(),
        }
    }
}

impl LodBudgetState {
    /// Mark a card as interacted with at `now_ms` so it keeps priority in the live budget.
    pub fn touch(&mut self, card_id: &str, now_ms: f64) {
        self.last_active_ms.insert(card_id.to_owned(), now_ms);
    }

    /// Remove state for cards that no longer exist on the board.
    pub fn prune(&mut self, existing: &BTreeMap<String, Card>) {
        self.last_active_ms.retain(|id, _| existing.contains_key(id));
        self.live_ids.retain(|id| existing.contains_key(id));
    }
}

/// Assign a [`CardLod`] to every card in `cards`, matching `canvas/lod.ts` `assignLod`:
/// - Off-screen cards drop to `Chip` (cheap) or `Snap` (budgeted) unless focused.
/// - Cheap cards take their [`natural_lod`] directly.
/// - Budgeted cards compete for at most `budget_state.budget` `Live` slots ranked by:
///   1. Focused / selected cards
///   2. Recently interacted (within `IDLE_MS`)
///   3. Distance from viewport center (`reach`)
pub fn assign_lod(
    cards: &BTreeMap<String, Card>,
    view: BoxRect,
    zoom: f64,
    selected: &BTreeSet<String>,
    focused: Option<&str>,
    budget_state: &mut LodBudgetState,
    now_ms: f64,
) -> BTreeMap<String, CardLod> {
    let mut out = BTreeMap::new();
    let padded_view = pad(view, DEFAULT_CULL_MARGIN);

    // Touch focused/selected cards so they stay warm.
    if let Some(fid) = focused {
        budget_state.touch(fid, now_ms);
    }
    for sid in selected {
        budget_state.touch(sid, now_ms);
    }

    let mut candidates: Vec<(&Card, u8, f64)> = Vec::new();

    for card in cards.values() {
        let rect = card_box(card);
        let visible = intersects(padded_view, rect);
        let nat = natural_lod(card.w, zoom);

        if !is_budgeted_card_kind(&card.kind) {
            out.insert(
                card.id.clone(),
                if visible { nat } else { CardLod::Chip },
            );
            continue;
        }

        let is_focused = focused == Some(card.id.as_str());
        let is_selected = selected.contains(&card.id);

        if !visible && !is_focused {
            out.insert(card.id.clone(), CardLod::Chip);
            continue;
        }

        if nat != CardLod::Live && !is_focused {
            out.insert(card.id.clone(), nat);
            continue;
        }

        // Default to Snap; winners below get promoted to Live.
        out.insert(card.id.clone(), CardLod::Snap);

        let last_act = budget_state.last_active_ms.get(&card.id).copied().unwrap_or(0.0);
        let recently_active = now_ms - last_act <= IDLE_MS;
        let tier = if is_focused {
            0
        } else if is_selected {
            1
        } else if recently_active {
            2
        } else {
            3
        };
        let dist = reach(view, rect);
        candidates.push((card, tier, dist));
    }

    candidates.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });

    budget_state.live_ids.clear();
    for (card, _tier, _dist) in candidates.into_iter().take(budget_state.budget) {
        out.insert(card.id.clone(), CardLod::Live);
        budget_state.live_ids.insert(card.id.clone());
    }

    out
}

// ============================================================================
// Viewport Culling (`canvas/lod.ts`)
// ============================================================================

/// Flags controlling whether an item should be culled from rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CullFlags {
    pub selected: bool,
    pub dragging: bool,
    pub focused: bool,
}

/// Returns `true` when `rect` lies completely outside `view` expanded by `margin` world units
/// and is neither selected, dragging, nor focused.
pub fn is_culled(view: BoxRect, rect: BoxRect, margin: f64, flags: CullFlags) -> bool {
    if flags.selected || flags.dragging || flags.focused {
        return false;
    }
    !intersects(pad(view, margin), rect)
}

/// Batch-cull cards against `view`, returning visible card IDs in z-order.
pub fn visible_cards_in_order<'a>(
    cards: impl IntoIterator<Item = &'a Card>,
    view: BoxRect,
    margin: f64,
    selected: &BTreeSet<String>,
    focused: Option<&str>,
) -> Vec<&'a Card> {
    let mut visible: Vec<&'a Card> = cards
        .into_iter()
        .filter(|c| {
            !is_culled(
                view,
                card_box(c),
                margin,
                CullFlags {
                    selected: selected.contains(&c.id),
                    dragging: false,
                    focused: focused == Some(c.id.as_str()),
                },
            )
        })
        .collect();
    visible.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
    visible
}
