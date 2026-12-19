//! Session-mode composer wrapper composing Surface 1 `crate::composer::composer`
//! and `crate::composer_meta::{context_meter, cost_pill}` alongside Surface 3 strips
//! (`ContactAllowStrip`, `HeldStrip`, `composer_pills::view_strip`, `StopHoldMenu`,
//! and the `wide` width toggle button).
//!
//! Ported from session-mode integration in:
//! - `crates/desktop/ui/src/components/chat/Composer.tsx`
//! - `crates/desktop/ui/src/components/chat/LiveSession.tsx`

use rune::{Cursor, Cx, El, Tx, col, el, row, spacer};

use crate::app::State;
use crate::composer::{ComposerMode, composer};
use crate::composer_meta::{context_meter, cost_pill};
use crate::icons;
use crate::status::{composer_pills, held_strip};
use crate::theme::tok;

/// Standard reading column max-width (`max-w-3xl` = 768 pt).
pub const COMPOSER_STD_MAX_W: f32 = 768.0;
/// Wide mode max-width when the user expands the session transcript/composer.
pub const COMPOSER_WIDE_MAX_W: f32 = 1120.0;

/// Pure predicate matching `LiveSession.tsx`: show the wide-mode circular toggle
/// when the pane is wide enough (`> 800 pt` and at least `48 pt` margin each side).
pub fn can_show_wide_toggle(pane_width: f32) -> bool {
    pane_width > 800.0 && (pane_width - COMPOSER_STD_MAX_W) * 0.5 >= 48.0
}

fn wide_toggle_button(cx: &Cx<State>, session_id: &str, wide: bool) -> El {
    let t = tok(cx);
    let sid = session_id.to_string();
    row()
        .key(format!("status/wide-toggle/{session_id}"))
        .items_center()
        .justify_center()
        .size(28.0, 28.0)
        .radius(999.0)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .role("button")
        .label(if wide {
            "Switch to standard reading width"
        } else {
            "Expand to wide reading width"
        })
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(if wide {
            icons::fold_horizontal(13.0, t.fg_secondary)
        } else {
            icons::unfold_horizontal(13.0, t.fg_secondary)
        })
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let sl = s.session.slices.entry(sid.clone()).or_default();
            sl.wide = !sl.wide;
        })
}

/// Render the full session-mode composer assembly:
/// 1. `ContactAllowStrip` (inline one-click Allow/Deny contact request)
/// 2. `HeldStrip` (held-message queue with countdowns + Release/Discard)
/// 3. Session pills & live metadata strip (`AdvisorPill`, `WebPill`, `DoubleChip`,
///    `ToolEnvChips`, `StopHoldMenu` when running, plus `ContextMeter` & `CostPill`)
/// 4. Surface 1 `crate::composer::composer` in `ComposerMode::Session` (reused directly,
///    never duplicated) beside the optional `wide` toggle button.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str, wide: bool) -> El {
    let max_w = if wide {
        COMPOSER_WIDE_MAX_W
    } else {
        COMPOSER_STD_MAX_W
    };
    let wrap_key = format!("status/session-composer-wrap/{session_id}");
    let pane_w = cx
        .layout_size(&wrap_key)
        .map(|[w, _]| w)
        .filter(|w| *w > 0.0)
        .unwrap_or_else(|| {
            if matches!(s.route, crate::app::Route::Session(_)) {
                cx.window_size().0
            } else {
                420.0
            }
        });
    let show_wide_btn = wide || can_show_wide_toggle(pane_w);

    let running = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.running)
        || s.meta
            .sessions
            .get(session_id)
            .is_some_and(|m| m.running);

    let tray = s.status.trays.get(session_id);
    let has_pills = tray.is_some_and(|tr| {
        tr.advisor_enabled
            || tr.web_enabled
            || tr.web_provider.is_some()
            || tr.double_active
            || !tr.tool_envs.is_empty()
    }) || s
        .meta
        .sessions
        .get(session_id)
        .and_then(|m| m.advisor.as_ref())
        .is_some_and(|a| !matches!(a.state, crate::wire::types::AdvisorState::Off))
        || s.panes
            .web_views
            .values()
            .any(|w| w.session == session_id);

    let has_meta = s
        .meta
        .sessions
        .get(session_id)
        .is_some_and(|m| m.cost.is_some() || m.context_used.is_some());

    let mut stack = col()
        .key(format!("status/session-composer/{session_id}"))
        .w_full()
        .max_w(max_w)
        .min_w(0.0)
        .px(12.0)
        .pb(10.0)
        .gap(4.0);

    // 1. Inline contact allow/deny request banner
    if tray.is_some_and(|tr| tr.contact_allow_pending.is_some()) {
        stack = stack.child(composer_pills::contact_allow_strip(s, cx, session_id));
    }

    // 2. Held-message queue strip with live countdowns + Release / Discard
    if tray.is_some_and(|tr| !tr.held.is_empty()) {
        stack = stack.child(held_strip::view(s, cx, session_id));
    }

    // 3. Session pills + StopHoldMenu row (context meter & cost pill live inside Composer's top meta row)
    if has_pills || running {
        let mut meta_bar = row()
            .key(format!("status/session-composer-pills-row/{session_id}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(4.0)
            .pb(2.0);

        if has_pills {
            meta_bar = meta_bar.child(composer_pills::view_strip(s, cx, session_id));
        }

        meta_bar = meta_bar.child(spacer());

        if running {
            meta_bar = meta_bar.child(composer_pills::stop_hold_menu(s, cx, session_id));
        }

        stack = stack.child(meta_bar);
    }

    // 4. Surface 1 Composer mounted cleanly in Session mode
    let core_composer = composer(s, cx, ComposerMode::Session(session_id.to_string()));

    let composer_row = if show_wide_btn {
        row()
            .key(format!("status/session-composer-row/{session_id}"))
            .w_full()
            .min_w(0.0)
            .items_end()
            .gap(8.0)
            .child(
                col()
                    .pb(10.0)
                    .child(wide_toggle_button(cx, session_id, wide)),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(core_composer),
            )
    } else {
        col().w_full().min_w(0.0).child(core_composer)
    };

    stack = stack.child(composer_row);

    // Center the composer assembly horizontally within the session column
    row()
        .key(format!("status/session-composer-wrap/{session_id}"))
        .w_full()
        .min_w(0.0)
        .justify_center()
        .child(stack)
        .child(el())
}
