//! Port of `AttentionBadge` (`crates/desktop/ui/src/components/hud/AttentionBadge.tsx`),
//! `laneOf` / `lane1Count` (`crates/desktop/ui/src/components/attention/model.ts`), and
//! `ICON_COUNT` rail pill (`crates/desktop/ui/src/components/sidebar/Rail.tsx`).
//!
//! Shows stopped-lane attention count (danger pill in expanded sidebar, compact badge in rail).
//! Owned by the `sidebar-shell` lane.

use rune::{Cx, El, TextStyle, el, text};

use crate::app::State;
use crate::theme::{tok, weight};
use crate::wire::types::{AttentionItem, AttentionKind, AttentionLane};

/// Classify an [`AttentionItem`] into lanes 1 (Stopped), 2 (WhenYouCan), or 3 (Digest).
///
/// Mirrors `laneOf` in `crates/desktop/ui/src/components/attention/model.ts`.
pub fn lane_of(item: &AttentionItem) -> u8 {
    if let Some(lane) = item.lane {
        return match lane {
            AttentionLane::Stopped => 1,
            AttentionLane::WhenYouCan => 2,
            AttentionLane::Digest => 3,
        };
    }

    match item.kind {
        AttentionKind::Approval
        | AttentionKind::Ask
        | AttentionKind::Handoff
        | AttentionKind::Secret
        | AttentionKind::ContactFirst
        | AttentionKind::Decision
        | AttentionKind::Blocked
        | AttentionKind::Home
        | AttentionKind::Plugin => 1,
        AttentionKind::Resume => {
            if item.id.starts_with("resume:boot:") {
                2
            } else {
                1
            }
        }
        AttentionKind::Hire
        | AttentionKind::Review
        | AttentionKind::Budget
        | AttentionKind::Node
        | AttentionKind::ContactMail
        | AttentionKind::Mail => 2,
        AttentionKind::Double => {
            if item.id.starts_with("double:digest:") {
                3
            } else {
                2
            }
        }
        AttentionKind::Show | AttentionKind::WebView => 3,
        AttentionKind::Finished => {
            if item.id.starts_with("autoresearch:pair:")
                || item.id.starts_with("autoresearch:launch:")
            {
                1
            } else {
                3
            }
        }
    }
}

/// Count items in Lane 1 (Stopped — something is waiting on the owner).
///
/// Mirrors `lane1Count` in `crates/desktop/ui/src/components/attention/model.ts` and
/// `badgeCount` in `crates/desktop/ui/src/components/hud/model.ts`.
pub fn lane1_count(items: &[AttentionItem]) -> usize {
    items.iter().filter(|item| lane_of(item) == 1).count()
}

/// Attention badge rendered on the Inbox nav row (`compact = false`) or rail icon (`compact = true`).
///
/// Returns `None` when no stopped-lane items await the owner.
pub fn attention_badge(s: &State, cx: &mut Cx<State>, compact: bool) -> Option<El> {
    let count = lane1_count(&s.sidebar.store.attention);
    if count == 0 {
        return None;
    }

    let t = tok(cx);
    let label = count.to_string();

    if compact {
        // Mirrors `ICON_COUNT` in `Rail.tsx`:
        // `pointer-events-none absolute -top-1.5 -right-1.5 flex h-3 min-w-3 items-center
        //  justify-center rounded-full bg-danger px-0.5 text-[10px] leading-none font-semibold
        //  text-primary-foreground tabular-nums ring-2 ring-sidebar`
        // Rune's `.border(2.0, ...)` draws inside the box, so `h(16.0)`/`min_w(16.0)` with
        // `-8.0` offsets preserves the exact 12 pt inner pill + 2 pt outer ring geometry.
        Some(
            el().key("sidebar/rail/attention-badge")
                .pin(None, Some(-8.0), Some(-8.0), None)
                .h(16.0)
                .min_w(16.0)
                .px(4.0)
                .center()
                .radius(9999.0)
                .fill(t.danger)
                .border(2.0, t.sidebar)
                .inert()
                .a11y_hidden()
                .child(
                    text(label)
                        .font(
                            TextStyle::new(10.0, weight::SEMIBOLD)
                                .lh(10.0)
                                .features("'tnum' 1"),
                        )
                        .color(t.primary_foreground),
                ),
        )
    } else {
        // Mirrors `AttentionBadge.tsx`:
        // `ml-auto rounded-full bg-danger px-1.5 text-[11px] font-semibold tabular-nums text-primary-foreground`
        Some(
            el().key("sidebar/attention-badge")
                .px(6.0)
                .h(16.0)
                .center()
                .radius(9999.0)
                .fill(t.danger)
                .inert()
                .child(
                    text(label)
                        .font(
                            TextStyle::new(11.0, weight::SEMIBOLD)
                                .lh(16.0)
                                .features("'tnum' 1"),
                        )
                        .color(t.primary_foreground),
                ),
        )
    }
}
