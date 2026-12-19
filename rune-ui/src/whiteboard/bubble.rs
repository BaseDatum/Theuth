//! Contextual floating selection action bubble & agent ReplyBubble.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/Bubble.tsx` plus the contextual floating
//! selection toolbar (`colour swatches`, `Cluster`, `Frame selection`, `Inspect`, `Duplicate`,
//! `Delete`).

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};
use crate::wire::methods::WhiteboardUndoTurn;

use super::model::{Card, FrameColour};
use super::whiteboard_view::{
    ALL_FRAME_COLOURS, board_chrome, frame_colour_name, frame_colour_swatch, gen_id, notify,
    spawn_frame, swallow_pointer, wb_glass, with_board_chrome_mut,
};
use super::{cluster, geom, ops};

fn selection_bubble(s: &State, cx: &Cx<State>, doc_id: &str) -> Option<El> {
    let ob = s.whiteboard.open.get(doc_id)?;
    if ob.selected_cards.is_empty() {
        return None;
    }

    let sel_cards: Vec<&Card> = ob
        .selected_cards
        .iter()
        .filter_map(|id| ob.board.cards.get(id))
        .collect();
    if sel_cards.is_empty() {
        return None;
    }

    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;

    let min_x = sel_cards.iter().map(|c| c.x).fold(f64::INFINITY, f64::min);
    let min_y = sel_cards.iter().map(|c| c.y).fold(f64::INFINITY, f64::min);
    let max_x = sel_cards
        .iter()
        .map(|c| c.x + c.w)
        .fold(f64::NEG_INFINITY, f64::max);

    let (sx, sy) = geom::world_to_screen(ob.viewport, (min_x + max_x) * 0.5, min_y);
    let est_w = 370.0_f64;
    let left_min = if ob.outline_open {
        f64::from(ch.outline_width) + 16.0
    } else {
        16.0
    };
    let left = (sx - est_w * 0.5).clamp(left_min, (cw - est_w - 72.0).max(left_min));
    let top = (sy - 52.0).clamp(58.0, (ch_h - 140.0).max(58.0));

    let count = sel_cards.len();
    let count_lbl = if count == 1 {
        "1 card".to_string()
    } else {
        format!("{count} cards")
    };
    let first_id = sel_cards[0].id.clone();

    let mut pill = row()
        .key(format!("wb/{doc_id}/selection-bubble"))
        .items_center()
        .gap(4.0)
        .h(38.0)
        .px(8.0)
        .radius(radius::FULL)
        .child(
            text(count_lbl)
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_secondary)
                .px(4.0)
                .single_line(),
        )
        .child(el().w(1.0).h(16.0).fill(t.border_subtle));

    // Colour swatches
    for col_val in ALL_FRAME_COLOURS {
        let active = sel_cards.iter().all(|c| c.colour == Some(col_val));
        let sw = frame_colour_swatch(t, col_val);
        let d_c = doc_id.to_string();
        pill = pill.child(
            el()
                .key(format!(
                    "wb/{doc_id}/sel-bub/col/{}",
                    frame_colour_name(col_val)
                ))
                .role("button")
                .label(format!("Set colour {}", frame_colour_name(col_val)))
                .size(20.0, 20.0)
                .radius(radius::FULL)
                .center()
                .border(
                    if active { 2.0 } else { 1.0 },
                    if active { t.ring } else { t.border_subtle },
                )
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(o) = s.whiteboard.open.get_mut(&d_c) {
                        let ids: Vec<String> = o.selected_cards.iter().cloned().collect();
                        for id in ids {
                            if let Some(card) = o.board.cards.get_mut(&id) {
                                card.colour = Some(col_val);
                            }
                        }
                        o.yjs_revision = o.yjs_revision.wrapping_add(1);
                    }
                    tx.instant();
                })
                .child(el().size(12.0, 12.0).radius(radius::FULL).fill(sw)),
        );
    }

    pill = pill.child(el().w(1.0).h(16.0).mx(2.0).fill(t.border_subtle));

    let action_btn = |key_s: &str,
                      lbl: &str,
                      icon: El,
                      danger: bool,
                      disabled: bool,
                      cb: Box<dyn Fn(&mut State, &mut Tx)>| {
        let mut b = row()
            .key(format!("wb/{doc_id}/sel-bub/{key_s}"))
            .role("button")
            .label(lbl.to_string())
            .h(26.0)
            .px(7.0)
            .items_center()
            .gap(4.0)
            .radius(radius::FULL)
            .opacity(if disabled { 0.38 } else { 1.0 })
            .child(icon)
            .child(
                text(lbl)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(if danger { t.danger } else { t.fg_primary })
                    .single_line(),
            );
        if !disabled {
            b = b
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(if danger {
                    t.danger_bg
                } else {
                    t.accent.alpha(0.55)
                })
                .on_press(move |s: &mut State, tx: &mut Tx| cb(s, tx));
        }
        b
    };

    // Cluster (>= 2 cards)
    let d_cl = doc_id.to_string();
    pill = pill.child(action_btn(
        "cluster",
        "Cluster",
        icons::layout_grid(13.0, t.fg_secondary),
        false,
        count < 2,
        Box::new(move |s, tx| {
            cluster::cluster_selection(s, &d_cl, tx);
        }),
    ));

    // Frame selection
    let d_fr = doc_id.to_string();
    pill = pill.child(action_btn(
        "frame",
        "Frame",
        icons::frame(13.0, t.fg_secondary),
        false,
        false,
        Box::new(move |s, tx| {
            spawn_frame(s, &d_fr, tx);
        }),
    ));

    // Inspect (opens CardSheet)
    let d_in = doc_id.to_string();
    let f_in = first_id;
    pill = pill.child(action_btn(
        "inspect",
        "Inspect",
        icons::panel_right(13.0, t.fg_secondary),
        false,
        false,
        Box::new(move |s, tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&d_in) {
                o.inspector_card = Some(f_in.clone());
            }
            tx.instant();
        }),
    ));

    // Duplicate
    let d_dup = doc_id.to_string();
    pill = pill.child(action_btn(
        "duplicate",
        "Duplicate",
        icons::copy(13.0, t.fg_secondary),
        false,
        false,
        Box::new(move |s, tx| {
            let clones: Vec<Card> = s
                .whiteboard
                .open
                .get(&d_dup)
                .map(|o| {
                    let max_z = o.board.cards.values().map(|c| c.z).max().unwrap_or(0);
                    o.selected_cards
                        .iter()
                        .filter_map(|id| o.board.cards.get(id))
                        .enumerate()
                        .map(|(idx, c)| {
                            let mut dup = c.clone();
                            dup.id = gen_id("card");
                            dup.x += 28.0;
                            dup.y += 28.0;
                            dup.z = max_z + 1 + (idx as i32);
                            dup
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut new_ids = Vec::with_capacity(clones.len());
            for c in clones {
                new_ids.push(c.id.clone());
                ops::add_card(s, &d_dup, c, tx);
            }
            if let Some(o) = s.whiteboard.open.get_mut(&d_dup) {
                o.selected_cards.clear();
                for id in new_ids {
                    o.selected_cards.insert(id);
                }
            }
            tx.instant();
        }),
    ));

    // Delete
    let d_del = doc_id.to_string();
    pill = pill.child(action_btn(
        "delete",
        "Delete",
        icons::trash_2(13.0, t.danger),
        true,
        false,
        Box::new(move |s, tx| {
            ops::delete_selection(s, &d_del, tx);
            tx.instant();
        }),
    ));

    Some(
        swallow_pointer(wb_glass(cx, pill)).pin(Some(left as f32), Some(top as f32), None, None),
    )
}

fn agent_reply_bubble(s: &State, cx: &Cx<State>, doc_id: &str) -> Option<El> {
    let ch = board_chrome(doc_id);
    if ch.reply_dismissed {
        return None;
    }
    let reply = ch.reply_text.as_ref()?;
    if reply.trim().is_empty() {
        return None;
    }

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

/// Frozen seam: renders the contextual selection bubble and/or agent reply bubble.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let sel = selection_bubble(s, cx, doc_id);
    let rep = agent_reply_bubble(s, cx, doc_id);
    match (sel, rep) {
        (None, None) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (Some(a), Some(b)) => Some(
            el().key(format!("wb/{doc_id}/bubbles"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(a)
                .child(b),
        ),
    }
}
