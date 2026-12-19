//! Port of `Header` (`crates/desktop/ui/src/components/chat/Header.tsx`) as rendered on the
//! new-chat route (`session = null`), together with layout helpers from `lib/header.ts` and
//! `lib/sidebar-corner.ts`.

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::header_menu::header_menu_trigger;
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::session_menu::session_menu_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::theme::tok;

/// Breakpoint matching `MOBILE_BREAKPOINT` in `crates/desktop/ui/src/hooks/use-mobile.ts`.
pub const MOBILE_BREAKPOINT: f32 = 768.0;

/// Header layout constants matching `crates/desktop/ui/src/lib/header.ts`.
pub const TIERS: usize = 3;
pub const HYSTERESIS: f32 = 32.0;
pub const PANEL_MAX: f32 = 360.0;
pub const PANEL_GAP: f32 = 8.0;

/// One step of the header tier decision (`decideTier` in `lib/header.ts`).
pub fn decide_tier(tier: usize, width: f32, need: &[Option<f32>]) -> usize {
    if let Some(Some(cur)) = need.get(tier)
        && width < *cur
        && tier < TIERS - 1
    {
        return tier + 1;
    }
    if tier > 0
        && let Some(Some(wider)) = need.get(tier - 1)
        && width >= *wider + HYSTERESIS
    {
        return tier - 1;
    }
    tier
}

/// Computes `(left, width)` for the compact header popover (`panelGeometry` in `lib/header.ts`).
pub fn panel_geometry(left: f32, right: f32, viewport: f32) -> (f32, f32) {
    let lo = left.max(0.0) + PANEL_GAP;
    let hi = right.min(viewport) - PANEL_GAP;
    let width = (hi - lo).clamp(0.0, PANEL_MAX);
    let centred = (lo + hi) * 0.5 - width * 0.5;
    let clamped_left = centred.clamp(lo, (hi - width).max(lo));
    (clamped_left.round(), width.round())
}

/// Whether the header carries the sidebar toggle and search trigger (`headerToggle` in
/// `lib/sidebar-corner.ts`): on mobile (`< 768px`) or when desktop sidebar is hidden without a rail.
pub fn header_toggle(open: bool, is_mobile: bool, rail: bool) -> bool {
    is_mobile || (!open && !rail)
}

/// Left padding in points for the top-left header (`cornerPad` in `lib/sidebar-corner.ts`).
/// Clears macOS traffic lights (`pl-20` = 80px, `pl-6` = 24px over the rail, else normal px).
pub fn corner_pad_left(
    open: bool,
    is_mobile: bool,
    rail: bool,
    popped: bool,
    compact: bool,
) -> f32 {
    let base = if compact { 8.0 } else { 12.0 };
    if cfg!(target_os = "macos") && !popped {
        if is_mobile {
            80.0
        } else if open {
            base
        } else if rail {
            24.0
        } else {
            80.0
        }
    } else {
        base
    }
}

/// Whether the new-chat header collapses into its compact tier (`tier >= 1`) at the current
/// window width. Mirrors `useTier` natural-width overflow for the controls present on `/new`.
pub fn is_compact(s: &State, cx: &Cx<State>) -> bool {
    let w = cx.window_width();
    let is_mobile = w < MOBILE_BREAKPOINT;
    let nav = header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail)
        && !s.new_chat.is_popout;
    let has_pending = s.new_chat.pending_approvals_count > 0 && s.new_chat.approvals_supported;
    let threshold = match (nav, has_pending) {
        (true, true) => 420.0,
        (true, false) => 360.0,
        (false, true) => 300.0,
        (false, false) => 260.0,
    };
    w < threshold
}

/// Whether the nav controls (SidebarToggle + SearchTrigger) are active on the new-chat header.
pub fn show_nav(s: &State, cx: &Cx<State>) -> bool {
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail)
        && !s.new_chat.is_popout
}

/// 52 px header bar over the new-chat column (`Header.tsx` with `session = null`, `first = true`).
///
/// Only the empty flex-1 spacer carries `.window_drag()`, never the whole header row, so every
/// button receives pointer presses cleanly.
pub fn header(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let popped = s.new_chat.is_popout;
    let nav = header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail) && !popped;
    let compact = is_compact(s, cx);

    let pad_left = corner_pad_left(
        s.new_chat.sidebar_open,
        is_mobile,
        s.new_chat.sidebar_rail,
        popped,
        compact,
    );
    let pad_right = if compact { 8.0 } else { 12.0 };
    let gap = if compact { 4.0 } else { 8.0 };

    let mut bar = row()
        .key("new-chat/header")
        .role("banner")
        .w_full()
        .h(52.0)
        .items_center()
        .pl(pad_left)
        .pr(pad_right)
        .gap(gap);

    // `search` (slot: 'menu' — inline in full bar when `nav`, behind chevron when compact)
    if nav && !compact && s.new_chat.search_supported {
        bar = bar.child(search_trigger(s, cx));
    }

    // `sidebar` (slot: 'bar' — always inline when `nav`)
    if nav {
        bar = bar.child(sidebar_toggle(s, cx));
    }

    // `title` (empty on new-chat): flex-1 window drag spacer (`w-0 min-w-0 flex-1`).
    bar = bar.child(
        row()
            .key("new-chat/header-drag")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .window_drag(),
    );

    // `pending` (slot: 'menu' — inline warning pill in full bar, behind chevron when compact)
    if !compact && s.new_chat.pending_approvals_count > 0 && s.new_chat.approvals_supported {
        let count = s.new_chat.pending_approvals_count;
        bar = bar.child(
            row()
                .key("new-chat/header-pending")
                .role("button")
                .label("Pending approvals")
                .help("Pending approvals")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(28.0)
                .px(8.0)
                .gap(4.0)
                .center()
                .radius(14.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(hover_bg)
                .press_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.status_notice =
                        Some("Approvals sheet is not ported in this surface yet.".to_owned());
                })
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(t.status_warning_fg)
                        .a11y_hidden(),
                )
                .child(
                    text(count.to_string())
                        .font(TextStyle::new(14.0, 500.0).lh(20.0).features("'tnum' 1"))
                        .color(t.status_warning_fg),
                ),
        );
    }

    // `popout` (slot: 'bar' — "Open in new window", hidden when already popped or unsupported)
    if s.new_chat.can_popout && !popped {
        bar = bar.child(
            el().key("new-chat/header-popout")
                .role("button")
                .label("Open in new window")
                .help("Open in new window")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .hover_group()
                .cursor(Cursor::Pointer)
                .size(36.0, 36.0)
                .center()
                .radius(t.radius)
                .fill(Color::TRANSPARENT)
                .hover_fill(hover_bg)
                .press_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.status_notice =
                        Some("Opening a pop-out window is not ported in this surface yet.".to_owned());
                })
                .child(icons::app_window(20.0, t.fg_secondary).group_color(t.foreground)),
        );
    }

    // `more` (slot: 'bar' — compact header chevron menu, shown only when `compact`)
    if compact {
        let has_badge = s.new_chat.pending_approvals_count > 0;
        bar = bar.child(header_menu_trigger(s, cx, has_badge));
    }

    // `menu` (slot: 'bar' — `⋯` SessionMenu in draft mode)
    if s.new_chat.session_menu_supported {
        bar = bar.child(session_menu_trigger(s, cx));
    }

    bar
}
