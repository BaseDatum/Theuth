//! Agent ReplyBubble overlay for the whiteboard.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/Bubble.tsx`.

#![allow(dead_code)]

use rune::{Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};
use crate::wire::methods::WhiteboardUndoTurn;

use super::whiteboard_view::{
    board_chrome, notify, swallow_pointer, wb_glass, with_board_chrome_mut,
};

fn agent_reply_bubble(s: &State, cx: &Cx<State>, doc_id: &str) -> Option<El> {
    let ch = board_chrome(doc_id);
    if ch.present_mode || ch.reply_dismissed {
        return None;
    }
    let reply = ch.reply_text.as_ref()?;
    if reply.trim().is_empty() {
        return None;
    }
    let _ = s;

    let t = tok(cx);
    let expanded = ch.reply_expanded;
    let id_tog = doc_id.to_string();
    let id_dis = doc_id.to_string();

    let display_text = if expanded || reply.chars().count() <= 160 {
        reply.clone()
    } else {
        let mut short: String = reply.chars().take(160).collect();
        short.push('…');
        short
    };

    let mut actions = row().w_full().items_center().gap(6.0);
    if let (Some(sess), Some(turn)) = (ch.reply_session_id.clone(), ch.reply_turn) {
        let d_undo = doc_id.to_string();
        let s_undo = sess.clone();
        actions = actions.child(
            button(cx, "Undo this turn", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    let d_cb = d_undo.clone();
                    s.rpc.call::<WhiteboardUndoTurn>(
                        (d_undo.clone(), s_undo.clone(), Some(turn)),
                        move |s, res, tx| {
                            match res {
                                Ok(r) => {
                                    let detail = if r.skipped.is_empty() {
                                        None
                                    } else {
                                        Some(format!("{} owner-edited item(s) kept", r.skipped.len()))
                                    };
                                    notify(
                                        s,
                                        NoticeKind::Done,
                                        format!("Reverted {} change(s)", r.undone),
                                        detail,
                                    );
                                    with_board_chrome_mut(&d_cb, |c| c.reply_dismissed = true);
                                }
                                Err(err) => {
                                    notify(
                                        s,
                                        NoticeKind::Error,
                                        "Could not undo agent turn",
                                        Some(err.message),
                                    );
                                }
                            }
                            tx.instant();
                        },
                    );
                    tx.instant();
                },
            ),
        );
        actions = actions.child(
            button(cx, "Open session", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    navigate(s, Route::Session(sess.clone()), tx);
                },
            ),
        );
    }

    let header = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(icons::sparkles(13.0, t.fg_accent))
        .child(
            text("Agent reply")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .single_line(),
        )
        .child(
            el()
                .key(format!("wb/{doc_id}/reply/dismiss"))
                .role("button")
                .label("Dismiss reply")
                .size(22.0, 22.0)
                .radius(radius::FULL)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.55))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&id_dis, |c| c.reply_dismissed = true);
                    tx.instant();
                })
                .child(icons::x(12.0, t.fg_secondary)),
        );

    let card = col()
        .key(format!("wb/{doc_id}/reply-bubble"))
        .w(396.0)
        .padding(12.0)
        .gap(8.0)
        .radius(18.0)
        .child(header)
        .child(
            col()
                .w_full()
                .cursor(Cursor::Pointer)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&id_tog, |c| c.reply_expanded = !c.reply_expanded);
                    tx.instant();
                })
                .child(
                    text(display_text)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(actions);

    let bottom_y = if ch.composer_collapsed { 64.0 } else { 156.0 };
    Some(swallow_pointer(wb_glass(cx, card)).pin(None, None, Some(14.0), Some(bottom_y)))
}

/// Frozen seam: renders the agent reply bubble (selection-driven actions live in the right cluster).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    agent_reply_bubble(s, cx, doc_id)
}
