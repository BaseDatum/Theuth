//! Held-message queue strip above the session composer.
//!
//! Displays each held draft preview, live countdown deadline, "Release now"
//! (`methods::QueueReleaseHeld`), and "Discard" (`methods::QueueDiscardHeld`),
//! plus bulk release/discard controls when multiple drafts are held.
//!
//! Ported from `crates/desktop/ui/src/components/chat/HeldStrip.tsx` and the
//! held-queue strip of `QueuedChips.tsx`.

use rune::{Cursor, Cx, El, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::status::HeldMessage;
use crate::theme::{text_px, text_xs, text_xs_mono, tok, weight};
use crate::wire::methods;

/// Format a held-message deadline relative to `now` (e.g. `"14s"`, `"2m 05s"`, `"releasing…"`).
pub fn format_deadline(deadline_ms: u64, now: u64) -> Option<String> {
    if deadline_ms == 0 {
        return None;
    }
    if deadline_ms <= now {
        return Some("ready".to_string());
    }
    let rem_s = (deadline_ms - now).div_ceil(1000);
    if rem_s < 60 {
        Some(format!("{rem_s}s"))
    } else if rem_s < 3600 {
        let m = rem_s / 60;
        let s = rem_s % 60;
        Some(format!("{m}m {s:02}s"))
    } else {
        let h = rem_s / 3600;
        let m = (rem_s % 3600) / 60;
        Some(format!("{h}h {m:02}m"))
    }
}

/// True if any session tray has at least one held message with a future deadline,
/// telling `background_area::poll` to refresh countdown labels once per second.
pub fn has_active_deadlines(s: &State, now: u64) -> bool {
    s.status
        .trays
        .values()
        .any(|tr| tr.held.iter().any(|h| h.deadline_ms > now))
}

fn release_held(s: &mut State, session_id: String, input_ids: Option<Vec<String>>) {
    if let Some(tr) = s.status.trays.get_mut(&session_id) {
        match &input_ids {
            Some(ids) => tr.held.retain(|h| !ids.contains(&h.input_id)),
            None => tr.held.clear(),
        }
    }
    let sid_cb = session_id.clone();
    s.rpc
        .call::<methods::QueueReleaseHeld>((session_id, input_ids), move |s, res, _tx| {
            if let Ok(released) = res
                && let Some(tr) = s.status.trays.get_mut(&sid_cb)
            {
                tr.held.retain(|h| !released.contains(&h.input_id));
            }
        });
}

fn discard_held(s: &mut State, session_id: String, input_ids: Option<Vec<String>>) {
    if let Some(tr) = s.status.trays.get_mut(&session_id) {
        match &input_ids {
            Some(ids) => tr.held.retain(|h| !ids.contains(&h.input_id)),
            None => tr.held.clear(),
        }
    }
    let sid_cb = session_id.clone();
    s.rpc
        .call::<methods::QueueDiscardHeld>((session_id, input_ids), move |s, res, _tx| {
            if let Ok(discarded) = res
                && let Some(tr) = s.status.trays.get_mut(&sid_cb)
            {
                tr.held.retain(|h| !discarded.contains(&h.input_id));
            }
        });
}

fn view_held_row(cx: &Cx<State>, session_id: &str, item: &HeldMessage, now: u64) -> El {
    let t = tok(cx);
    let sid_release = session_id.to_string();
    let sid_discard = session_id.to_string();
    let id_release = item.input_id.clone();
    let id_discard = item.input_id.clone();

    let preview = if item.preview.trim().is_empty() {
        "(held message)".to_string()
    } else {
        item.preview.trim().to_string()
    };

    let mut card = row()
        .key(format!("status/held-item/{session_id}/{}", item.input_id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .radius(10.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.warning_border)
        .child(icons::clock(12.0, t.status_warning_fg))
        .child(
            el().px(5.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.warning_bg)
                
                .child(
                    text("Held")
                        .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                        .color(t.status_warning_fg),
                ),
        )
        .child(
            text(preview)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(cd) = format_deadline(item.deadline_ms, now) {
        card = card.child(
            text(cd)
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.status_warning_fg)
                ,
        );
    }

    // "Release now" button
    let release_btn = row()
        .key(format!("status/held-release/{session_id}/{}", item.input_id))
        .items_center()
        .gap(4.0)
        .h(22.0)
        .px(8.0)
        .radius(6.0)
        .fill(t.bg_elevated)
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_default)
        
        .role("button")
        .label("Release held message now")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(
            text("Release now")
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_primary),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            release_held(s, sid_release.clone(), Some(vec![id_release.clone()]));
        });

    // "Discard" button
    let discard_btn = row()
        .key(format!("status/held-discard/{session_id}/{}", item.input_id))
        .items_center()
        .justify_center()
        .h(22.0)
        .px(6.0)
        .radius(6.0)
        .hover_fill(t.danger_bg)
        
        .role("button")
        .label("Discard held message")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(
            text("Discard")
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.status_danger_fg),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            discard_held(s, sid_discard.clone(), Some(vec![id_discard.clone()]));
        });

    card.child(release_btn).child(discard_btn)
}

/// Render the held-message queue strip above the session composer.
/// Returns an empty element when no messages are held for `session_id`.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let held = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.held.as_slice())
        .unwrap_or(&[]);
    if held.is_empty() {
        return el();
    }

    let t = tok(cx);
    let now = now_ms();
    let mut strip = col()
        .key(format!("status/held-strip/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .pb(6.0);

    if held.len() >= 2 {
        let sid_all_rel = session_id.to_string();
        let sid_all_dis = session_id.to_string();
        let header = row()
            .key(format!("status/held-strip-header/{session_id}"))
            .w_full()
            .items_center()
            .gap(6.0)
            .px(4.0)
            .child(
                text(format!("{} held messages", held.len()))
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(spacer())
            .child(
                row()
                    .key(format!("status/held-release-all/{session_id}"))
                    .items_center()
                    .h(20.0)
                    .px(7.0)
                    .radius(6.0)
                    .hover_fill(t.bg_layer_2)
                    .role("button")
                    .label("Release all held messages")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .child(
                        text("Release all")
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        release_held(s, sid_all_rel.clone(), None);
                    }),
            )
            .child(
                row()
                    .key(format!("status/held-discard-all/{session_id}"))
                    .items_center()
                    .h(20.0)
                    .px(7.0)
                    .radius(6.0)
                    .hover_fill(t.danger_bg)
                    .role("button")
                    .label("Discard all held messages")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .child(
                        text("Discard all")
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.status_danger_fg),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        discard_held(s, sid_all_dis.clone(), None);
                    }),
            );
        strip = strip.child(header);
    }

    for item in held {
        strip = strip.child(view_held_row(cx, session_id, item, now));
    }

    strip
}
