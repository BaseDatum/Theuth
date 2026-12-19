//! Floating Whiteboard Composer dock (`WhiteboardComposer.tsx` over `FloatingComposerDock`).
//!
//! Adapter over Surface 3's shared floating composer primitives (native `s.composer.editor`
//! `textarea_with`, drag-drop `attach_drop_handlers`, held `attachments` strip, `+` `add_menu`,
//! `composer_model` model/effort picker, `voice_hold` dictation & voice notes, and `cancel_session`
//! stop control), docked bottom-right at iPhone width with whiteboard session binding,
//! `send::marks_tray_view`, and `cluster::view_tools_menu`.

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::{Route, State, navigate};
use crate::composer::add_menu::add_menu;
use crate::composer::attach::{attach_drop_handlers, attachments};
use crate::composer::send::cancel_session;
use crate::composer::voice_hold::{dictation_bar, mic_button, voice_layer};
use crate::composer_meta::{ComposerModelProps, composer_model};
use crate::icons;
use crate::panes::floating::session_chip;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_xs, tok, weight};
use crate::ui::{PopoverProps, TextareaProps, popover_with, textarea_with, tooltip};
use crate::wire::methods::{WhiteboardBind, WhiteboardUnbind};
use crate::wire::types::{CancelReason, CancelScope};

use super::whiteboard_view::{
    board_chrome, notify, refresh_bound_sessions, swallow_pointer, wb_glass, with_board_chrome_mut,
};
use super::{cluster, send};

fn dispatch_prompt(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let raw_prompt = s.composer.editor.text.clone();
    let prompt = raw_prompt.trim().to_string();
    let has_marks = s
        .whiteboard
        .open
        .get(doc_id)
        .is_some_and(|o| !o.board.marks.is_empty());
    if prompt.is_empty() && !has_marks {
        return;
    }
    let target_session = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|o| o.active_session.clone());
    send::send_selection_to_session(s, doc_id, target_session.as_deref(), &prompt, tx);
    s.composer.editor.replace_text("");
    if let Some(o) = s.whiteboard.open.get_mut(doc_id) {
        o.composer_draft.clear();
    }
    with_board_chrome_mut(doc_id, |c| {
        c.reply_dismissed = false;
        c.reply_session_id = target_session.clone();
        c.reply_text = Some(if prompt.is_empty() {
            "Sent whiteboard marks to agent".to_string()
        } else {
            format!("Sent to agent: \"{prompt}\"")
        });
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

    // "New session" option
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
                s.panes.floating_dock.session_id = None;
                tx.instant();
            })
            .child(icons::plus(13.0, t.fg_accent))
            .child(
                text("New session")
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
                session_chip::short_name(s, Some(&sid))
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
                        s.panes.floating_dock.session_id = Some(s_pick.clone());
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
                        s.panes.floating_dock.session_id = Some(s_bind.clone());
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
                        if s.panes.floating_dock.session_id.as_deref() == Some(&s_unb) {
                            s.panes.floating_dock.session_id = None;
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

/// Frozen seam: floating bottom-right Whiteboard Composer dock reusing Surface 3 primitives.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let ch = board_chrome(doc_id);
    let ob = s.whiteboard.open.get(doc_id);

    let active_session = ob.and_then(|o| o.active_session.clone());
    let running = active_session
        .as_deref()
        .is_some_and(|sid| s.composer.running_sessions.contains(sid));
    let session_label = active_session
        .as_deref()
        .and_then(|sid| {
            ob.and_then(|o| o.bound_sessions.iter().find(|b| b.session == sid))
                .filter(|b| !b.title.trim().is_empty())
                .map(|b| b.title.clone())
        })
        .unwrap_or_else(|| session_chip::short_name(s, active_session.as_deref()));

    // Collapsed compact launcher pill (matches FloatingComposerDock minimized pill)
    if ch.composer_collapsed {
        let d_exp = doc_id.to_string();
        let pill = row()
            .key(format!("wb/{doc_id}/composer-collapsed"))
            .role("button")
            .label(format!("Expand chat dock ({session_label})"))
            .h(36.0)
            .max_w(260.0)
            .px(12.0)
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
            .child(icons::message_square(
                14.0,
                if running { t.fg_accent } else { t.fg_secondary },
            ))
            .child(
                text(if running {
                    format!("{session_label} · Replying…")
                } else {
                    session_label
                })
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .min_w(0.0),
            )
            .child(icons::chevron_up(14.0, t.fg_tertiary).shrink_by(0.0));
        return swallow_pointer(wb_glass(cx, pill)).pin(None, None, Some(14.0), Some(14.0));
    }

    // Top control strip: SessionChip + optional running/open-in-chat + collapse chevron
    let dot_color = if running {
        t.fg_accent
    } else if active_session.is_some() {
        t.status_success_fg
    } else {
        t.fg_tertiary
    };
    let sess_key = format!("wb/{doc_id}/composer-session");
    let sess_open = s.ui.is_open(&sess_key);
    let sk_t = sess_key.clone();
    let sess_trigger = row()
        .key(format!("{sess_key}/trig"))
        .role("button")
        .label(format!("Session: {session_label}"))
        .h(26.0)
        .max_w(210.0)
        .px(10.0)
        .items_center()
        .gap(6.0)
        .radius(radius::FULL)
        .fill(t.card.alpha(if dark { 0.88 } else { 0.92 }))
        .border(1.0, t.border)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.55))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&sk_t);
            tx.instant();
        })
        .child(
            el()
                .size(7.0, 7.0)
                .shrink_by(0.0)
                .radius(radius::FULL)
                .fill(dot_color),
        )
        .child(
            text(session_label)
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .single_line()
                .truncate()
                .min_w(0.0),
        )
        .child(icons::link_2(12.0, t.fg_tertiary).shrink_by(0.0));

    let sess_pop = popover_with(
        cx,
        sess_key.clone(),
        sess_open,
        sess_trigger,
        session_picker_content(s, cx, doc_id, &sess_key),
        PopoverProps::default()
            .side(Side::Top)
            .side_offset(6.0)
            .padding(6.0)
            .wire_trigger_toggle(false),
    );

    let d_col_btn = doc_id.to_string();
    let mut top_strip = row()
        .key(format!("wb/{doc_id}/composer-top"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .child(sess_pop);

    if running {
        top_strip = top_strip.child(
            row()
                .h(24.0)
                .px(8.0)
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

    top_strip = top_strip.child(spacer());

    if let Some(open_sid) = active_session.clone() {
        top_strip = top_strip.child(tooltip(
            el()
                .key(format!("wb/{doc_id}/composer/open-chat"))
                .role("button")
                .label("Open session in chat")
                .size(26.0, 26.0)
                .shrink_by(0.0)
                .center()
                .radius(radius::FULL)
                .fill(t.card.alpha(0.85))
                .border(1.0, t.border)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.55))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    navigate(s, Route::Session(open_sid.clone()), tx);
                })
                .child(icons::external_link(13.0, t.fg_secondary)),
            "Open in chat",
        ));
    }

    top_strip = top_strip.child(tooltip(
        el()
            .key(format!("wb/{doc_id}/composer/collapse"))
            .role("button")
            .label("Minimize chat dock")
            .size(26.0, 26.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::FULL)
            .fill(t.card.alpha(0.85))
            .border(1.0, t.border)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.55))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                with_board_chrome_mut(&d_col_btn, |c| c.composer_collapsed = true);
                tx.instant();
            })
            .child(icons::chevron_down(14.0, t.fg_secondary)),
        "Minimize",
    ));

    // Shared Surface 3 native multi-line editor over `s.composer.editor`
    let has_marks = ob.is_some_and(|o| !o.board.marks.is_empty());
    let can_send = (!s.composer.editor.text.trim().is_empty() || has_marks) && !s.composer.busy;
    let placeholder = if active_session.is_some() {
        "Message session…"
    } else {
        "Ask about this whiteboard…"
    };

    let d_chg = doc_id.to_string();
    let d_sub = doc_id.to_string();
    let editor = textarea_with(
        cx,
        format!("wb/{doc_id}/composer/editor"),
        &s.composer.editor,
        TextareaProps::default()
            .plain(true)
            .one_line(true)
            .return_inserts_newline(false)
            .min_height(32.0)
            .max_height(120.0)
            .placeholder(placeholder)
            .a11y_label("Whiteboard message"),
    )
    .on_edit(|s: &mut State| &mut s.composer.editor)
    .on_input_change(move |s: &mut State, _tx: &mut Tx| {
        let txt = s.composer.editor.text.clone();
        if let Some(o) = s.whiteboard.open.get_mut(&d_chg) {
            o.composer_draft = txt;
        }
    })
    .on_submit(move |s: &mut State, tx: &mut Tx| {
        dispatch_prompt(s, &d_sub, tx);
    });

    // Send / Stop tail button (reuses Surface 3 cancel_session + send flow)
    let action_btn = if running
        && let Some(stop_sid) = active_session.clone()
    {
        tooltip(
            el()
                .key(format!("wb/{doc_id}/composer/stop"))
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
        let d_send = doc_id.to_string();
        let mut btn = el()
            .key(format!("wb/{doc_id}/composer/send"))
            .role("button")
            .label("Send to agent")
            .focusable(can_send)
            .focus_on_press()
            .press_on_return()
            .size(28.0, 28.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::FULL)
            .fill(if can_send { t.primary } else { t.muted })
            .child(icons::arrow_right(
                14.0,
                if can_send {
                    t.primary_foreground
                } else {
                    t.fg_tertiary
                },
            ));
        if can_send {
            btn = btn
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    dispatch_prompt(s, &d_send, tx);
                });
        } else {
            btn = btn.opacity(0.6);
        }
        tooltip(btn, "Send")
    };

    // Shared Surface 3 action row: lead ToolsMenu + AddMenu (attachments/skills) + Model/Effort + Mic (dictation/voice) + Send/Stop
    let model_slot = row()
        .key("composer-meta/model-slot")
        .grow(1.0)
        .min_w(0.0)
        .justify_end()
        .items_center()
        .child(composer_model(
            s,
            cx,
            ComposerModelProps {
                session: active_session,
                room: Some(150.0),
            },
        ));

    let bar_row = row()
        .key(format!("wb/{doc_id}/composer/bar"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(4.0)
        .child(cluster::view_tools_menu(s, cx, doc_id))
        .child(add_menu(s, cx, true))
        .child(model_slot)
        .child(mic_button(s, cx, s.composer.busy, true))
        .child(action_btn);

    // Floating composer glass card (reuses Surface 3 attachments strip + dictation bar + drop handler)
    let mut composer_box = col()
        .key(format!("wb/{doc_id}/composer/box"))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(18.0)
        .child(attachments(s, cx))
        .child(editor);
    if s.composer.voice.dictating {
        composer_box = composer_box.child(dictation_bar(cx));
    }
    composer_box = composer_box.child(bar_row);
    let composer_card = wb_glass(cx, attach_drop_handlers(composer_box));

    // iPhone-width dock matching FloatingComposerDock (`260..=390px`)
    let dock_w = (cx.window_width() - 32.0).clamp(260.0, 390.0);
    let mut stack = col()
        .key(format!("wb/{doc_id}/composer"))
        .w(dock_w)
        .max_w_full()
        .gap(8.0)
        .items_end();

    if let Some(vl) = voice_layer(s, cx) {
        stack = stack.child(vl);
    }
    if let Some(marks_tray) = super::send::marks_tray_view(s, cx, doc_id) {
        stack = stack.child(marks_tray);
    }
    stack = stack.child(top_strip).child(composer_card);

    swallow_pointer(stack).pin(None, None, Some(14.0), Some(14.0))
}
