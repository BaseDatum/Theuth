//! Port of `crates/desktop/ui/src/components/chat/floating/FloatingComposerDock.tsx`:
//! bottom-right floating glass pill/composer dock over non-chat surfaces (whiteboard, notes,
//! decks) with [`super::session_chip`], expandable [`super::reply_bubble`], approval-waiting
//! indicator, and a scoped composer box wired directly to [`crate::composer::send::submit`].

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer::ComposerMode;
use crate::composer::send::{cancel_session, submit};
use crate::icons;
use crate::panes::floating::{open_session, reply_bubble, session_chip};
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::{TextareaProps, textarea_with, tooltip};
use crate::wire::types::{CancelReason, CancelScope};

/// Render the `FloatingComposerDock` overlay when `State::panes.floating_dock.open` is `true`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let dock = &s.panes.floating_dock;
    if !dock.open {
        return None;
    }

    if dock.minimized {
        return Some(view_minimized_pill(s, cx));
    }

    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let active_session = dock.session_id.clone();
    let running = dock.active_turn_running;

    let pending_approvals = active_session
        .as_deref()
        .map(|sid| {
            s.session
                .approvals
                .values()
                .filter(|a| a.session_id == sid)
                .count()
        })
        .unwrap_or(0);

    // Top control strip: SessionChip + optional open-in-pane + collapse chevron
    let mut top_strip = row()
        .key("floating/dock-top")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .child(session_chip::view(s, cx));

    if running {
        top_strip = top_strip.child(
            row()
                .key("floating/dock-running-badge")
                .h(24.0)
                .px(8.0)
                .gap(5.0)
                .items_center()
                .radius(radius::FULL)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border.alpha(0.35))
                .child(
                    text("Running")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_info_fg),
                ),
        );
    }

    if pending_approvals > 0 {
        top_strip = top_strip.child(
            el().key("floating/dock-approvals-badge")
                .role("button")
                .label("Review pending approvals")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(24.0)
                .px(8.0)
                .center()
                .radius(radius::FULL)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.45))
                .on_press(|s: &mut State, tx: &mut Tx| {
                    open_session::open_floating_session_in_pane(s, tx);
                })
                .child(
                    text(format!(
                        "{pending_approvals} waiting"
                    ))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.status_warning_fg),
                ),
        );
    }

    top_strip = top_strip.child(spacer());

    if active_session.is_some() {
        top_strip = top_strip.child(tooltip(
            el().key("floating/dock-open-pane")
                .role("button")
                .label("Open session in pane")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(26.0, 26.0)
                .shrink_by(0.0)
                .center()
                .radius(radius::FULL)
                .fill(t.card.alpha(0.85))
                .hover_fill(hover_bg)
                .border(1.0, t.border)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    open_session::open_floating_session_in_pane(s, tx);
                })
                .child(icons::external_link(13.0, t.fg_secondary)),
            "Open in chat",
        ));
    }

    top_strip = top_strip.child(tooltip(
        el().key("floating/dock-minimize")
            .role("button")
            .label("Minimize chat dock")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(26.0, 26.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::FULL)
            .fill(t.card.alpha(0.85))
            .hover_fill(hover_bg)
            .border(1.0, t.border)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.ui.close("floating/session-chip");
                s.panes.floating_dock.minimized = true;
            })
            .child(icons::chevron_down(14.0, t.fg_secondary)),
        "Minimize",
    ));

    // Scoped composer box (uses `floating/composer/*` keys so it never collides with
    // `composer/editor` when a live session pane is mounted simultaneously).
    let mode = match active_session.clone() {
        Some(sid) => ComposerMode::Session(sid),
        None => ComposerMode::NewChat,
    };
    let submit_mode = mode.clone();
    let send_btn_mode = mode;

    let placeholder = if active_session.is_some() {
        "Message session…"
    } else {
        "Ask about this surface…"
    };

    let editor = textarea_with(
        cx,
        "floating/composer/editor",
        &s.composer.editor,
        TextareaProps::default()
            .plain(true)
            .one_line(true)
            .return_inserts_newline(false)
            .min_height(32.0)
            .max_height(120.0)
            .placeholder(placeholder)
            .a11y_label("Floating chat message"),
    )
    .on_edit(|s: &mut State| &mut s.composer.editor)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        s.panes.floating_dock.draft = s.composer.editor.text.clone();
    })
    .on_submit(move |s: &mut State, tx: &mut Tx| {
        if !s.composer.editor.text.trim().is_empty() {
            submit(s, submit_mode.clone(), false, tx);
            s.panes.floating_dock.draft.clear();
        }
    });

    let can_send = !s.composer.editor.text.trim().is_empty() && !s.composer.busy;

    let action_btn = if running
        && let Some(stop_sid) = active_session
    {
        tooltip(
            el().key("floating/composer/stop")
                .role("button")
                .label("Stop turn")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .shrink_by(0.0)
                .center()
                .radius(radius::FULL)
                .fill(t.status_danger_fg)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    cancel_session(
                        s,
                        stop_sid.clone(),
                        CancelScope::Root,
                        CancelReason::Stop,
                        false,
                        tx,
                    );
                })
                .child(icons::square(11.0, t.fg_inverse)),
            "Stop",
        )
    } else {
        let mut btn = el()
            .key("floating/composer/send")
            .role("button")
            .label("Send message")
            .focusable(can_send)
            .focus_on_press()
            .press_on_return()
            .size(28.0, 28.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::FULL)
            .fill(if can_send {
                t.primary
            } else {
                t.muted
            })
            .child(icons::arrow_right(
                14.0,
                if can_send {
                    t.primary_foreground
                } else {
                    t.fg_tertiary
                },
            ));

        if can_send {
            btn = btn.cursor(Cursor::Pointer).on_press(move |s: &mut State, tx: &mut Tx| {
                submit(s, send_btn_mode.clone(), false, tx);
                s.panes.floating_dock.draft.clear();
            });
        } else {
            btn = btn.opacity(0.6);
        }
        tooltip(btn, "Send")
    };

    let composer_card = row()
        .key("floating/composer/box")
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_end()
        .radius(18.0)
        .fill(t.card.alpha(if dark { 0.92 } else { 0.95 }))
        .border(1.0, t.border)
        .child(
            col()
                .key("floating/composer/editor-wrap")
                .grow(1.0)
                .min_w(0.0)
                .child(editor),
        )
        .child(action_btn);

    let dock_w = (cx.window_width() - 32.0).clamp(260.0, 390.0);

    let mut stack = col()
        .key("floating/dock-root")
        .w(dock_w)
        .max_w_full()
        .gap(8.0)
        .items_end();

    if let Some(bubble) = reply_bubble::view(s, cx) {
        stack = stack.child(bubble);
    }

    stack = stack.child(top_strip).child(composer_card);

    Some(stack)
}

fn view_minimized_pill(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.55) } else { t.accent };
    let running = s.panes.floating_dock.active_turn_running;
    let label = session_chip::short_name(s, s.panes.floating_dock.session_id.as_deref());

    row()
        .key("floating/dock-pill")
        .role("button")
        .label(format!("Expand chat dock ({label})"))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(36.0)
        .max_w(260.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .radius(radius::FULL)
        .fill(t.card.alpha(if dark { 0.90 } else { 0.94 }))
        .hover_fill(hover_bg)
        .border(1.0, t.border)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.panes.floating_dock.minimized = false;
        })
        .child(icons::message_square(
            14.0,
            if running { t.fg_accent } else { t.fg_secondary },
        ))
        .child(
            text(if running {
                format!("{label} · Replying…")
            } else {
                label
            })
            .font(text_xs(weight::MEDIUM))
            .color(t.foreground)
            .truncate()
            .min_w(0.0),
        )
        .child(icons::chevron_up(14.0, t.fg_tertiary).shrink_by(0.0))
}
