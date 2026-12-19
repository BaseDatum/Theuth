//! Right-side Card Inspector Sheet (`CardSheet.tsx`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/CardSheet.tsx`.

#![allow(dead_code)]

use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, EscapeBand, ScrollSpec, Tx, col, el, row, text};

use crate::app::{State, navigate_view};
use crate::icons;
use crate::panes::tiles::open::open_view_from_card;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};

use super::cards::view_card_body;
use super::lod::LodLevel;
use super::model::{CardKind, CardState};
use super::whiteboard_view::{
    ALL_FRAME_COLOURS, editable_field, focus_box, frame_colour_name, frame_colour_swatch,
    get_draft, notify, set_draft, swallow_pointer, wb_glass,
};
use super::{ops, outline_view};

fn card_state_badge(cx: &Cx<State>, st: CardState) -> El {
    let t = tok(cx);
    let (lbl, col_fg, bg) = match st {
        CardState::Idle => ("Idle", t.fg_tertiary, t.bg_layer_2),
        CardState::Editing => ("Editing", t.status_info_fg, t.status_info_fg.alpha(0.14)),
        CardState::AgentUpdating => (
            "Agent updating…",
            t.status_warning_fg,
            t.status_warning_fg.alpha(0.14),
        ),
        CardState::Error => ("Error", t.status_danger_fg, t.danger_bg),
    };
    el()
        .px(6.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(bg)
        .child(
            text(lbl)
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(col_fg)
                .single_line(),
        )
}

/// Frozen seam: Card inspector drawer (returns `None` when `inspector_card` is unset or missing).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ob = s.whiteboard.open.get(doc_id)?;
    let card_id = ob.inspector_card.as_ref()?;
    let card = ob.board.cards.get(card_id)?;

    let t = tok(cx);
    let cid = card.id.clone();
    let kind_str = outline_view::kind_label(&card.kind);
    let alias = ob.board.aliases.get(&card.id).cloned();
    let frame_title = card
        .frame_id
        .as_ref()
        .and_then(|fid| ob.board.frames.get(fid))
        .map(|f| f.title.clone());

    let title_key = format!("wb/{doc_id}/sheet/{cid}/title");
    let title_val = {
        let d = get_draft(&title_key);
        if d.is_empty() && !card.title.is_empty() {
            card.title.clone()
        } else {
            d
        }
    };

    // Header: editable title + kind badge + Open in pane + Close
    let d_title = doc_id.to_string();
    let c_title = cid.clone();
    let title_input = editable_field(
        cx,
        title_key,
        &title_val,
        &format!("Untitled {}", kind_str.to_lowercase()),
        false,
        true,
        Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
            let updated = s
                .whiteboard
                .open
                .get(&d_title)
                .and_then(|o| o.board.cards.get(&c_title))
                .cloned()
                .map(|mut c| {
                    c.title = val;
                    c
                });
            if let Some(card) = updated {
                ops::update_card(s, &d_title, card, tx);
            }
        })),
        None,
        None,
    );

    let open_pane_btn: Option<El> = match &card.kind {
        CardKind::Page { doc_id: page_id } | CardKind::Note { doc_id: page_id }
            if !page_id.is_empty() =>
        {
            let pid = page_id.clone();
            Some(
                button(cx, "Open note", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        navigate_view(s, format!("/notes/{pid}"), tx);
                    },
                ),
            )
        }
        CardKind::Task { task_id } => {
            let tid = task_id.clone();
            Some(
                button(cx, "Open task", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        navigate_view(s, format!("/tasks/{tid}"), tx);
                    },
                ),
            )
        }
        CardKind::Session { session_id } if !session_id.is_empty() => {
            let sid = session_id.clone();
            Some(
                button(cx, "Open session", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        navigate_view(s, format!("/sessions/{sid}"), tx);
                    },
                ),
            )
        }
        CardKind::Deck { doc_id: deck_id, .. } if !deck_id.is_empty() => {
            let did = deck_id.clone();
            Some(
                button(cx, "Open deck", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        navigate_view(s, format!("/decks/{did}"), tx);
                    },
                ),
            )
        }
        CardKind::View { path, .. } => {
            let p = path.clone();
            let card_title = card.title.clone();
            Some(
                button(cx, "Open in pane", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        let t_opt = (!card_title.trim().is_empty()).then_some(card_title.as_str());
                        open_view_from_card(s, &p, t_opt, "", tx);
                        tx.instant();
                    },
                ),
            )
        }
        CardKind::Web { url, .. } => {
            let u = url.clone();
            Some(
                button(cx, "Copy URL", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        tx.copy(u.clone());
                        notify(s, NoticeKind::Done, "URL copied", None);
                        tx.instant();
                    },
                ),
            )
        }
        _ => None,
    };

    let d_close = doc_id.to_string();
    let close_btn = el()
        .key(format!("wb/{doc_id}/sheet/close"))
        .role("button")
        .label("Close inspector")
        .size(28.0, 28.0)
        .radius(radius::SM)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.55))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&d_close) {
                o.inspector_card = None;
            }
            tx.instant();
        })
        .child(icons::x(14.0, t.fg_secondary));

    let mut header_top = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            el()
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2)
                .child(
                    text(kind_str)
                        .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                        .color(t.fg_secondary)
                        .single_line(),
                ),
        )
        .child(col().grow(1.0).min_w(0.0).child(title_input));

    if let Some(btn) = open_pane_btn {
        header_top = header_top.child(btn);
    }
    header_top = header_top.child(close_btn);

    // Quick FrameColour swatches row
    let mut colour_row = row().w_full().items_center().gap(6.0).child(
        text("Colour")
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_tertiary),
    );
    for col_val in ALL_FRAME_COLOURS {
        let active = card.colour == Some(col_val);
        let sw = frame_colour_swatch(t, col_val);
        let d_col = doc_id.to_string();
        let c_col = cid.clone();
        colour_row = colour_row.child(
            el()
                .key(format!(
                    "wb/{doc_id}/sheet/{cid}/col/{}",
                    frame_colour_name(col_val)
                ))
                .role("button")
                .label(frame_colour_name(col_val))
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
                    let updated = s
                        .whiteboard
                        .open
                        .get(&d_col)
                        .and_then(|o| o.board.cards.get(&c_col))
                        .cloned()
                        .map(|mut c| {
                            c.colour = Some(col_val);
                            c
                        });
                    if let Some(card) = updated {
                        ops::update_card(s, &d_col, card, tx);
                    }
                })
                .child(el().size(12.0, 12.0).radius(radius::FULL).fill(sw)),
        );
    }
    let d_clr = doc_id.to_string();
    let c_clr = cid.clone();
    colour_row = colour_row.child(
        el()
            .key(format!("wb/{doc_id}/sheet/{cid}/col/none"))
            .role("button")
            .label("Clear colour")
            .h(20.0)
            .px(6.0)
            .radius(radius::FULL)
            .center()
            .fill(if card.colour.is_none() {
                t.primary.alpha(0.14)
            } else {
                Color::TRANSPARENT
            })
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.5))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let updated = s
                    .whiteboard
                    .open
                    .get(&d_clr)
                    .and_then(|o| o.board.cards.get(&c_clr))
                    .cloned()
                    .map(|mut c| {
                        c.colour = None;
                        c
                    });
                if let Some(card) = updated {
                    ops::update_card(s, &d_clr, card, tx);
                }
            })
            .child(
                text("None")
                    .font(text_px(10.5, 13.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .single_line(),
            ),
    );

    let header = col()
        .w_full()
        .gap(8.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(header_top)
        .child(colour_row);

    // Body: kind-specific controls + full-LOD card preview
    let mut body_inner = col().w_full().gap(12.0).px(14.0).py(12.0);

    match &card.kind {
        CardKind::Sticky => {
            let body_key = format!("wb/{doc_id}/sheet/{cid}/body");
            let body_val = {
                let d = get_draft(&body_key);
                if d.is_empty() && !card.body.is_empty() {
                    set_draft(&body_key, card.body.clone());
                    card.body.clone()
                } else {
                    d
                }
            };
            let d_b = doc_id.to_string();
            let c_b = cid.clone();
            body_inner = body_inner
                .child(
                    text("Content")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(editable_field(
                    cx,
                    body_key,
                    &body_val,
                    "Write sticky text…",
                    true,
                    false,
                    Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
                        ops::set_sticky(s, &d_b, &c_b, &val, tx);
                    })),
                    None,
                    None,
                ));
        }
        CardKind::Web { url, .. } => {
            body_inner = body_inner.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_2.alpha(0.65))
                    .border(1.0, t.border_subtle)
                    .child(icons::globe(14.0, t.fg_secondary))
                    .child(
                        text(url.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .single_line()
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
        CardKind::Image { caption, url, .. } => {
            let cap_key = format!("wb/{doc_id}/sheet/{cid}/caption");
            let cap_val = {
                let d = get_draft(&cap_key);
                if d.is_empty() && !caption.is_empty() {
                    set_draft(&cap_key, caption.clone());
                    caption.clone()
                } else {
                    d
                }
            };
            let d_cap = doc_id.to_string();
            let c_cap = cid.clone();
            body_inner = body_inner
                .child(
                    text("Caption")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(editable_field(
                    cx,
                    cap_key,
                    &cap_val,
                    "Add an image caption…",
                    false,
                    false,
                    Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
                        let updated = s
                            .whiteboard
                            .open
                            .get(&d_cap)
                            .and_then(|o| o.board.cards.get(&c_cap))
                            .cloned()
                            .map(|mut c| {
                                if let CardKind::Image { caption, .. } = &mut c.kind {
                                    *caption = val;
                                }
                                c
                            });
                        if let Some(card) = updated {
                            ops::update_card(s, &d_cap, card, tx);
                        }
                    })),
                    None,
                    None,
                ));
            if let Some(u) = url {
                body_inner = body_inner.child(
                    text(u.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                );
            }
        }
        CardKind::Page { doc_id: pid } | CardKind::Note { doc_id: pid } => {
            if !pid.is_empty() {
                body_inner = body_inner.child(
                    text(format!("Linked note document: {pid}"))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }
        }
        CardKind::Diagram { lang } => {
            let lbl = if lang.is_empty() {
                "mermaid"
            } else {
                lang.as_str()
            };
            body_inner = body_inner.child(
                text(format!("Diagram ({lbl})"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Excerpt { path, start, end, .. } => {
            body_inner = body_inner.child(
                text(format!("Excerpt: {path}:{start}–{end}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Diff { path, .. } => {
            let diff_label = path
                .as_deref()
                .filter(|p| !p.is_empty())
                .unwrap_or("working tree");
            body_inner = body_inner.child(
                text(format!("Diff: {diff_label}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Terminal { pty_id } => {
            body_inner = body_inner.child(
                text(format!("Terminal job: {pty_id}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Session { session_id } => {
            body_inner = body_inner.child(
                text(format!("Session: {session_id}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Task { task_id } => {
            body_inner = body_inner.child(
                text(format!("Linked task: {task_id}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::View { path, .. } => {
            body_inner = body_inner.child(
                text(format!("Embedded route: {path}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Deck { doc_id: deck_id, section } => {
            let desc = match section {
                Some(sec) if !sec.is_empty() => format!("Deck: {deck_id} #{sec}"),
                _ => format!("Deck: {deck_id}"),
            };
            body_inner = body_inner.child(
                text(desc)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        CardKind::Model { path, artifact_id } => {
            let desc = path
                .as_deref()
                .or(artifact_id.as_deref())
                .unwrap_or("3D model");
            body_inner = body_inner.child(
                text(format!("3D Model: {desc}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
    }

    // Full-LOD preview rendered by `whiteboard-cards`
    body_inner = body_inner
        .child(
            text("Preview")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary),
        )
        .child(
            col()
                .w_full()
                .min_h(180.0)
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .clip_rounded(0.0)
                .child(view_card_body(s, cx, doc_id, card, LodLevel::Full)),
        );

    let scroll_body = col()
        .key(format!("wb/{doc_id}/sheet/{cid}/scroll"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(body_inner);

    // Footer metadata + Focus + Delete
    let (cx_w, cy_w, cw, ch_w) = (card.x, card.y, card.w, card.h);
    let d_foc = doc_id.to_string();
    let d_del = doc_id.to_string();
    let c_del = cid.clone();

    let mut meta_chips = row()
        .items_center()
        .gap(6.0)
        .grow(1.0)
        .min_w(0.0)
        .child(
            text(format!(
                "{}, {} · {}×{}",
                cx_w.round() as i64,
                cy_w.round() as i64,
                cw.round() as i64,
                ch_w.round() as i64
            ))
            .font(text_xs_mono(weight::NORMAL))
            .color(t.fg_tertiary)
            .single_line(),
        )
        .child(card_state_badge(cx, card.state));

    if let Some(al) = alias {
        meta_chips = meta_chips.child(
            text(format!("[{al}]"))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary)
                .single_line(),
        );
    }
    if let Some(ft) = frame_title
        && !ft.trim().is_empty()
    {
        meta_chips = meta_chips.child(
            text(format!("in {ft}"))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .single_line()
                .truncate(),
        );
    }

    let footer = row()
        .w_full()
        .px(14.0)
        .py(10.0)
        .items_center()
        .gap(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(meta_chips)
        .child(
            button(cx, "Focus", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    if let Some(o) = s.whiteboard.open.get_mut(&d_foc) {
                        focus_box(o, &d_foc, cx_w, cy_w, cw, ch_w);
                    }
                    tx.instant();
                },
            ),
        )
        .child(
            button(cx, "Delete", ButtonVariant::Destructive, ButtonSize::Sm).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    if let Some(o) = s.whiteboard.open.get_mut(&d_del) {
                        o.selected_cards.clear();
                        o.selected_frames.clear();
                        o.selected_links.clear();
                        o.selected_cards.insert(c_del.clone());
                        o.inspector_card = None;
                    }
                    ops::delete_selection(s, &d_del, tx);
                    tx.instant();
                },
            ),
        );

    let d_esc = doc_id.to_string();
    let drawer = col()
        .key(format!("wb/{doc_id}/card-sheet"))
        .w(480.0)
        .min_w(360.0)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .escape_band(EscapeBand::MODAL)
        .on_escape(move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&d_esc) {
                o.inspector_card = None;
            }
            tx.instant();
        })
        .child(header)
        .child(scroll_body)
        .child(footer);

    Some(
        swallow_pointer(wb_glass(cx, drawer)).pin(None, Some(0.0), Some(0.0), Some(0.0)),
    )
}
