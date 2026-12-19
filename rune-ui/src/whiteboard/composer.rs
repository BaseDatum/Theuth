//! Floating Whiteboard Composer bar (`WhiteboardComposer.tsx` + `FloatingComposerDock.tsx`).
//!
//! Ports session binding (`SessionChip`), selection & `SendBudget` indicator, prompt input,
//! and `Send to agent` dispatch (`send::send_selection_to_session`).

#![allow(dead_code)]

use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{PopoverProps, popover_with};
use crate::wire::methods::{WhiteboardBind, WhiteboardUnbind};

use super::model::Board;
use super::send_budget::SendBudget;
use super::whiteboard_view::{
    board_chrome, editable_field, get_draft, notify, refresh_bound_sessions, set_draft,
    swallow_pointer, wb_glass, with_board_chrome_mut,
};
use super::{OpenBoardState, cluster, send};

const DEFAULT_MAX_TOKENS: usize = 12_000;

/// Compute a live `SendBudget` estimate from the current selection (or visible board if none selected).
fn compute_send_budget(ob: &OpenBoardState, include_offscreen_marks: bool) -> SendBudget {
    let board: &Board = &ob.board;
    let cards: Vec<_> = if !ob.selected_cards.is_empty() {
        ob.selected_cards
            .iter()
            .filter_map(|id| board.cards.get(id))
            .collect()
    } else {
        board.cards.values().collect()
    };

    let mut total_tokens = 0usize;
    let mut skipped_count = 0usize;
    for card in &cards {
        let chars = card.title.len() + card.body.len() + 48;
        let tok_est = (chars / 4).max(16);
        if total_tokens + tok_est > DEFAULT_MAX_TOKENS {
            skipped_count += 1;
        } else {
            total_tokens += tok_est;
        }
    }
    total_tokens += ob.selected_frames.len() * 20;
    total_tokens += board.ink.len().min(32) * 12;
    if include_offscreen_marks {
        total_tokens += board.marks.len() * 35;
    }

    SendBudget {
        estimated_tokens: total_tokens,
        max_tokens: DEFAULT_MAX_TOKENS,
        skipped_count,
    }
}

fn dispatch_prompt(s: &mut State, doc_id: &str, raw_prompt: String, tx: &mut Tx) {
    let prompt = raw_prompt.trim().to_string();
    if prompt.is_empty() {
        return;
    }
    let target_session = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|o| o.active_session.clone());
    send::send_selection_to_session(s, doc_id, target_session.as_deref(), &prompt, tx);
    if let Some(o) = s.whiteboard.open.get_mut(doc_id) {
        o.composer_draft.clear();
    }
    set_draft(&format!("wb/{doc_id}/composer-prompt"), "");
    with_board_chrome_mut(doc_id, |c| {
        c.reply_dismissed = false;
        c.reply_session_id = target_session.clone();
        c.reply_text = Some(format!("Sent to agent: \"{prompt}\""));
    });
    refresh_bound_sessions(s, doc_id);
    notify(s, NoticeKind::Info, "Sent whiteboard context to agent", None);
    tx.instant();
}

fn session_picker_content(s: &State, cx: &Cx<State>, doc_id: &str, pop_key: &str) -> El {
    let t = tok(cx);
    let ob = s.whiteboard.open.get(doc_id);
    let active_sid = ob.and_then(|o| o.active_session.as_deref());
    let bound = ob.map(|o| o.bound_sessions.as_slice()).unwrap_or(&[]);

    let mut list = col().w(248.0).gap(4.0);

    // "New chat" option
    let d_new = doc_id.to_string();
    let pk_new = pop_key.to_string();
    let is_new = active_sid.is_none();
    list = list.child(
        row()
            .key(format!("wb/{doc_id}/sess/new"))
            .role("button")
            .w_full()
            .h(30.0)
            .px(8.0)
            .items_center()
            .gap(8.0)
            .radius(radius::SM)
            .fill(if is_new {
                t.primary.alpha(0.14)
            } else {
                Color::TRANSPARENT
            })
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.6))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.close(&pk_new);
                if let Some(o) = s.whiteboard.open.get_mut(&d_new) {
                    o.active_session = None;
                }
                tx.instant();
            })
            .child(icons::plus(13.0, t.fg_accent))
            .child(
                text("New chat")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .single_line(),
            )
            .child(if is_new {
                icons::check(12.0, t.fg_accent)
            } else {
                el().size(0.0, 0.0)
            }),
    );

    // Bound sessions on this whiteboard
    if !bound.is_empty() {
        list = list.child(
            text("On this whiteboard")
                .font(text_px(10.0, 13.0, weight::SEMIBOLD))
                .color(t.fg_tertiary)
                .px(8.0)
                .pt(4.0),
        );
        for bs in bound {
            let sid = bs.session.clone();
            let sid_on = active_sid == Some(sid.as_str());
            let title = if bs.title.trim().is_empty() {
                format!("Session {}", &sid[..sid.len().min(8)])
            } else {
                bs.title.clone()
            };
            let d_pick = doc_id.to_string();
            let pk_pick = pop_key.to_string();
            let s_pick = sid.clone();
            list = list.child(
                row()
                    .key(format!("wb/{doc_id}/sess/bound/{sid}"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .fill(if sid_on {
                        t.primary.alpha(0.14)
                    } else {
                        Color::TRANSPARENT
                    })
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_pick);
                        if let Some(o) = s.whiteboard.open.get_mut(&d_pick) {
                            o.active_session = Some(s_pick.clone());
                        }
                        tx.instant();
                    })
                    .child(icons::message_square(12.5, t.fg_secondary))
                    .child(
                        text(title)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_primary)
                            .single_line()
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(if sid_on {
                        icons::check(12.0, t.fg_accent)
                    } else {
                        el().size(0.0, 0.0)
                    }),
            );
        }
    }

    // Other recent sessions from sidebar store (click binds via WhiteboardBind)
    let other_sessions: Vec<_> = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|sess| {
            !sess.archived
                && sess.desk.is_none()
                && !bound.iter().any(|b| b.session == sess.id)
        })
        .take(6)
        .collect();
    if !other_sessions.is_empty() {
        list = list.child(
            text("Attach another chat")
                .font(text_px(10.0, 13.0, weight::SEMIBOLD))
                .color(t.fg_tertiary)
                .px(8.0)
                .pt(4.0),
        );
        for sess in other_sessions {
            let sid = sess.id.clone();
            let title = if sess.title.trim().is_empty() {
                "Untitled chat".to_string()
            } else {
                sess.title.clone()
            };
            let d_bind = doc_id.to_string();
            let pk_bind = pop_key.to_string();
            let s_bind = sid.clone();
            list = list.child(
                row()
                    .key(format!("wb/{doc_id}/sess/other/{sid}"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_bind);
                        if let Some(o) = s.whiteboard.open.get_mut(&d_bind) {
                            o.active_session = Some(s_bind.clone());
                        }
                        let d_cb = d_bind.clone();
                        s.rpc.call::<WhiteboardBind>(
                            (s_bind.clone(), d_bind.clone()),
                            move |s, res, tx| {
                                if let Err(err) = res {
                                    notify(
                                        s,
                                        NoticeKind::Error,
                                        "Could not bind session",
                                        Some(err.message),
                                    );
                                } else {
                                    refresh_bound_sessions(s, &d_cb);
                                }
                                tx.instant();
                            },
                        );
                        tx.instant();
                    })
                    .child(icons::link(12.0, t.fg_tertiary))
                    .child(
                        text(title)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .single_line()
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
    }

    // Active session actions (Open in chat / Detach)
    if let Some(sid) = active_sid {
        let s_open = sid.to_string();
        let s_unb = sid.to_string();
        let d_unb = doc_id.to_string();
        let pk_o = pop_key.to_string();
        let pk_u = pop_key.to_string();
        list = list
            .child(el().w_full().h(1.0).my(2.0).fill(t.border_subtle))
            .child(
                row()
                    .key(format!("wb/{doc_id}/sess/open-chat"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_o);
                        navigate(s, Route::Session(s_open.clone()), tx);
                    })
                    .child(icons::external_link(12.5, t.fg_secondary))
                    .child(
                        text("Open in chat")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            )
            .child(
                row()
                    .key(format!("wb/{doc_id}/sess/detach"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.danger_bg)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_u);
                        if let Some(o) = s.whiteboard.open.get_mut(&d_unb) {
                            o.active_session = None;
                        }
                        let d_cb = d_unb.clone();
                        s.rpc.call::<WhiteboardUnbind>(
                            (s_unb.clone(), d_unb.clone()),
                            move |s, res, tx| {
                                if let Err(err) = res {
                                    notify(
                                        s,
                                        NoticeKind::Error,
                                        "Could not detach session",
                                        Some(err.message),
                                    );
                                } else {
                                    refresh_bound_sessions(s, &d_cb);
                                }
                                tx.instant();
                            },
                        );
                        tx.instant();
                    })
                    .child(icons::unlink(12.5, t.danger))
                    .child(
                        text("Detach from whiteboard")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.danger),
                    ),
            );
    }

    swallow_pointer(
        col()
            .max_h(300.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    )
}

/// Frozen seam: floating bottom-right Composer bar.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let ob = s.whiteboard.open.get(doc_id);

    // Collapsed compact launcher pill
    if ch.composer_collapsed {
        let d_exp = doc_id.to_string();
        let pill = row()
            .key(format!("wb/{doc_id}/composer-collapsed"))
            .role("button")
            .label("Open whiteboard composer")
            .h(40.0)
            .px(14.0)
            .items_center()
            .gap(8.0)
            .radius(radius::FULL)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.5))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                with_board_chrome_mut(&d_exp, |c| c.composer_collapsed = false);
                tx.instant();
            })
            .child(icons::sparkles(14.0, t.fg_accent))
            .child(
                text("Ask agent…")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .single_line(),
            )
            .child(icons::chevron_up(13.0, t.fg_tertiary));
        return swallow_pointer(wb_glass(cx, pill)).pin(None, None, Some(14.0), Some(14.0));
    }

    // Active session label
    let session_label = ob
        .and_then(|o| o.active_session.as_ref())
        .map(|sid| {
            ob.and_then(|o| o.bound_sessions.iter().find(|b| &b.session == sid))
                .filter(|b| !b.title.trim().is_empty())
                .map(|b| b.title.clone())
                .or_else(|| {
                    s.sidebar
                        .store
                        .sessions
                        .iter()
                        .find(|ss| &ss.id == sid)
                        .filter(|ss| !ss.title.trim().is_empty())
                        .map(|ss| ss.title.clone())
                })
                .unwrap_or_else(|| format!("Session {}", &sid[..sid.len().min(8)]))
        })
        .unwrap_or_else(|| "New chat".to_string());

    let sess_key = format!("wb/{doc_id}/composer-session");
    let sess_open = s.ui.is_open(&sess_key);
    let sk_t = sess_key.clone();
    let sess_trigger = row()
        .key(format!("{sess_key}/trig"))
        .role("button")
        .label("Choose target session")
        .h(24.0)
        .px(8.0)
        .max_w(210.0)
        .items_center()
        .gap(5.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2.alpha(0.65))
        .border(1.0, t.border_subtle)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.55))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&sk_t);
            tx.instant();
        })
        .child(icons::message_square(11.5, t.fg_accent))
        .child(
            text(session_label)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .single_line()
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(icons::chevron_down(11.0, t.fg_tertiary));

    let sess_pop = popover_with(
        cx,
        sess_key.clone(),
        sess_open,
        sess_trigger,
        session_picker_content(s, cx, doc_id, &sess_key),
        PopoverProps::default()
            .side(Side::Top)
            .side_offset(8.0)
            .padding(6.0)
            .wire_trigger_toggle(false),
    );

    // Selection count & SendBudget bar
    let (sel_cards_n, sel_frames_n, ink_n, marks_n, budget) = match ob {
        Some(o) => (
            o.selected_cards.len(),
            o.selected_frames.len(),
            o.board.ink.len(),
            o.board.marks.len(),
            compute_send_budget(o, ch.include_offscreen_marks),
        ),
        None => (
            0,
            0,
            0,
            0,
            SendBudget {
                estimated_tokens: 0,
                max_tokens: DEFAULT_MAX_TOKENS,
                skipped_count: 0,
            },
        ),
    };

    let scope_text = if sel_cards_n > 0 || sel_frames_n > 0 {
        let mut parts = Vec::new();
        if sel_cards_n > 0 {
            parts.push(format!("{sel_cards_n} card{}", if sel_cards_n == 1 { "" } else { "s" }));
        }
        if sel_frames_n > 0 {
            parts.push(format!("{sel_frames_n} frame{}", if sel_frames_n == 1 { "" } else { "s" }));
        }
        parts.join(", ")
    } else if let Some(o) = ob
        && !o.board.cards.is_empty()
    {
        format!("Board ({} cards)", o.board.cards.len())
    } else {
        "Whole board".to_string()
    };

    let ratio = if budget.max_tokens > 0 {
        (budget.estimated_tokens as f32 / budget.max_tokens as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_col = if budget.skipped_count > 0 || ratio > 0.9 {
        t.status_danger_fg
    } else if ratio > 0.7 {
        t.status_warning_fg
    } else {
        t.fg_accent
    };

    let d_col_btn = doc_id.to_string();
    let top_row = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(sess_pop)
        .child(
            el()
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2.alpha(0.5))
                .child(
                    text(scope_text)
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .single_line(),
                ),
        )
        .child(el().grow(1.0))
        .child(
            el()
                .key(format!("wb/{doc_id}/composer/collapse"))
                .role("button")
                .label("Collapse composer")
                .size(22.0, 22.0)
                .radius(radius::FULL)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.5))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&d_col_btn, |c| c.composer_collapsed = true);
                    tx.instant();
                })
                .child(icons::chevron_down(12.5, t.fg_tertiary)),
        );

    // Budget bar + optional offscreen marks toggle
    let mut budget_row = row().w_full().items_center().gap(8.0).child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(3.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text(format!(
                            "~{} / {} tok",
                            budget.estimated_tokens, budget.max_tokens
                        ))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .single_line(),
                    )
                    .child(if budget.skipped_count > 0 {
                        text(format!("({} skipped)", budget.skipped_count))
                            .font(text_px(10.5, 13.0, weight::MEDIUM))
                            .color(t.status_warning_fg)
                            .single_line()
                    } else if ink_n > 0 {
                        text(format!("{ink_n} ink"))
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .single_line()
                    } else {
                        el().size(0.0, 0.0)
                    }),
            )
            .child(
                el()
                    .w_full()
                    .h(3.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_3)
                    .clip_rounded(0.0)
                    .child(
                        el()
                            .w(ratio * 220.0)
                            .h_full()
                            .radius(radius::FULL)
                            .fill(bar_col),
                    ),
            ),
    );

    if marks_n > 0 {
        let d_mk = doc_id.to_string();
        let on = ch.include_offscreen_marks;
        budget_row = budget_row.child(
            row()
                .key(format!("wb/{doc_id}/composer/marks-opt"))
                .role("button")
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.45))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&d_mk, |c| {
                        c.include_offscreen_marks = !c.include_offscreen_marks;
                    });
                    tx.instant();
                })
                .child(if on {
                    icons::check_square(12.0, t.fg_accent)
                } else {
                    icons::square(12.0, t.fg_tertiary)
                })
                .child(
                    text("Off-screen marks")
                        .font(text_px(10.5, 13.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .single_line(),
                ),
        );
    }

    // Prompt input row
    let prompt_key = format!("wb/{doc_id}/composer-prompt");
    let prompt_val = {
        let from_ob = ob.map(|o| o.composer_draft.as_str()).unwrap_or("");
        let from_draft = get_draft(&prompt_key);
        if !from_ob.is_empty() && from_draft.is_empty() {
            set_draft(&prompt_key, from_ob);
            from_ob.to_string()
        } else {
            from_draft
        }
    };
    let can_send = !prompt_val.trim().is_empty();

    let d_chg = doc_id.to_string();
    let d_sub = doc_id.to_string();
    let d_send = doc_id.to_string();
    let pk_send = prompt_key.clone();

    let prompt_input = editable_field(
        cx,
        prompt_key,
        &prompt_val,
        "Ask agent about this whiteboard…",
        true,
        false,
        Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&d_chg) {
                o.composer_draft = val;
            }
            tx.instant();
        })),
        Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
            dispatch_prompt(s, &d_sub, val, tx);
        })),
        None,
    );

    let send_btn = el()
        .key(format!("wb/{doc_id}/composer/send"))
        .role("button")
        .label("Send to agent")
        .size(32.0, 32.0)
        .radius(radius::FULL)
        .center()
        .fill(if can_send { t.primary } else { t.bg_layer_2 })
        .opacity(if can_send { 1.0 } else { 0.45 })
        .focusable(can_send)
        .press_on_return()
        .cursor(if can_send {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let val = get_draft(&pk_send);
            dispatch_prompt(s, &d_send, val, tx);
        })
        .child(icons::send(
            14.0,
            if can_send {
                t.primary_foreground
            } else {
                t.fg_tertiary
            },
        ));

    let input_row = row()
        .w_full()
        .items_end()
        .gap(6.0)
        .child(cluster::view_tools_menu(s, cx, doc_id))
        .child(col().grow(1.0).min_w(0.0).child(prompt_input))
        .child(send_btn);

    let mut dock = col()
        .key(format!("wb/{doc_id}/composer"))
        .w(396.0)
        .padding(10.0)
        .gap(8.0)
        .radius(20.0)
        .child(top_row)
        .child(budget_row);
    if let Some(marks_tray) = super::send::marks_tray_view(s, cx, doc_id) {
        dock = dock.child(marks_tray);
    }
    dock = dock.child(input_row);

    swallow_pointer(wb_glass(cx, dock)).pin(None, None, Some(14.0), Some(14.0))
}
