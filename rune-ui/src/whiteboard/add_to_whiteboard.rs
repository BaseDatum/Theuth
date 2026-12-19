//! Reusable "Add to whiteboard" modal dialog (`AddToWhiteboard.tsx`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/AddToWhiteboard.tsx`. Any viewer or
//! library surface can invoke [`open_dialog`] with a display name and prepared [`Card`] to drop
//! an artifact, note, task, or view onto an existing or newly created whiteboard.

#![allow(dead_code)]

use rune::{Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::sidebar::workspaces::active_lens;
use crate::status::NoticeKind;
use crate::theme::{radius, text_base, text_sm, text_xs, tok, weight};
use crate::ui::{DialogProps, dialog_with};
use crate::wire::methods::{DocList, WhiteboardCreate};
use crate::wire::types::{Binding, DocKind, DocSummary};

use super::model::Card;
use super::whiteboard_view::{
    AddDialogState, gen_id, notify, notify_with_open, with_chrome, with_chrome_mut,
};
use super::{ops, store};

/// Open the reusable "Add to whiteboard" dialog for a card payload.
pub fn open_dialog(s: &mut State, name: impl Into<String>, card: Card) {
    with_chrome_mut(|c| {
        c.add_dialog = Some(AddDialogState {
            name: name.into(),
            card,
            creating: false,
            busy_id: None,
        });
    });
    if !s.whiteboard.list_loaded && !s.whiteboard.list_loading {
        store::ensure_list_loaded(s);
    }
}

/// Close the "Add to whiteboard" dialog.
pub fn close_dialog() {
    with_chrome_mut(|c| c.add_dialog = None);
}

fn place_into_board(
    s: &mut State,
    doc_id: &str,
    board_title: &str,
    mut card: Card,
    item_name: &str,
    tx: &mut Tx,
) {
    if card.id.is_empty() {
        card.id = gen_id("card");
    }
    // Position card to the right of existing cards if board is open locally
    if let Some(ob) = s.whiteboard.open.get(doc_id) {
        let right_edge = ob
            .board
            .cards
            .values()
            .map(|c| c.x + c.w)
            .fold(80.0_f64, f64::max);
        let max_z = ob.board.cards.values().map(|c| c.z).max().unwrap_or(0);
        card.x = right_edge + 32.0;
        card.y = 100.0;
        card.z = max_z + 1;
    } else {
        card.x = 120.0;
        card.y = 120.0;
    }

    ops::add_card(s, doc_id, card, tx);
    close_dialog();
    notify_with_open(
        s,
        NoticeKind::Done,
        format!("Added \"{item_name}\" to \"{board_title}\""),
        None,
        format!("/whiteboards/{doc_id}"),
    );
    tx.instant();
}

/// Frozen seam: renders the "Add to whiteboard" modal dialog when open.
pub fn view_dialog(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let state = with_chrome(|c| c.add_dialog.clone())?;
    let t = tok(cx);
    let now = now_ms();

    let mut boards: Vec<&DocSummary> = s.whiteboard.list.iter().collect();
    boards.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));

    let needs_load = !s.whiteboard.list_loaded && !s.whiteboard.list_loading;

    // "+ New whiteboard" button row
    let card_new = state.card.clone();
    let name_new = state.name.clone();
    let creating = state.creating;
    let new_row = row()
        .key("wb/add-dlg/new")
        .role("button")
        .w_full()
        .h(40.0)
        .px(10.0)
        .items_center()
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.primary.alpha(0.1))
        .border(1.0, t.primary.alpha(0.28))
        .focusable(!creating)
        .press_on_return()
        .cursor(if creating {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .hover_fill(t.primary.alpha(0.16))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if with_chrome(|c| c.add_dialog.as_ref().is_some_and(|d| d.creating)) {
                return;
            }
            with_chrome_mut(|c| {
                if let Some(d) = &mut c.add_dialog {
                    d.creating = true;
                }
            });
            let lens = active_lens(s);
            let project = lens
                .projects
                .as_ref()
                .and_then(|ps| (ps.len() == 1).then(|| ps[0].clone()));
            let project_cb = project.clone();
            let card_cb = card_new.clone();
            let name_cb = name_new.clone();
            s.rpc
                .call::<WhiteboardCreate>((None, project), move |s, res, tx| {
                    match res {
                        Ok(created) => {
                            let ts = now_ms() as i64;
                            if !s.whiteboard.list.iter().any(|d| d.id == created.doc) {
                                s.whiteboard.list.insert(
                                    0,
                                    DocSummary {
                                        binding: Binding::Whiteboard,
                                        bytes: 0,
                                        created_ms: ts,
                                        id: created.doc.clone(),
                                        kind: DocKind::Whiteboard,
                                        project: project_cb.clone(),
                                        title: created.title.clone(),
                                        updated_ms: ts,
                                    },
                                );
                            }
                            place_into_board(
                                s,
                                &created.doc,
                                &created.title,
                                card_cb.clone(),
                                &name_cb,
                                tx,
                            );
                        }
                        Err(err) => {
                            with_chrome_mut(|c| {
                                if let Some(d) = &mut c.add_dialog {
                                    d.creating = false;
                                }
                            });
                            notify(
                                s,
                                NoticeKind::Error,
                                "Could not create whiteboard",
                                Some(err.message),
                            );
                            tx.instant();
                        }
                    }
                });
            tx.instant();
        })
        .child(if creating {
            icons::loader_circle(15.0, t.fg_accent)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else {
            icons::plus(15.0, t.fg_accent)
        })
        .child(
            text(if creating {
                "Creating whiteboard…"
            } else {
                "New whiteboard"
            })
            .font(text_sm(weight::MEDIUM))
            .color(t.fg_accent)
            .single_line(),
        );

    let mut existing = col().w_full().gap(4.0);
    if s.whiteboard.list_loading && boards.is_empty() {
        existing = existing.child(
            row()
                .w_full()
                .py(16.0)
                .center()
                .gap(8.0)
                .child(
                    icons::loader_circle(14.0, t.fg_tertiary)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Loading whiteboards…")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    } else if boards.is_empty() {
        existing = existing.child(
            text("No existing whiteboards yet — create one above.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .py(14.0)
                .w_full()
                .wrap(),
        );
    } else {
        for wb in boards {
            let wid = wb.id.clone();
            let title = if wb.title.trim().is_empty() {
                "Untitled whiteboard".to_string()
            } else {
                wb.title.clone()
            };
            let updated = ago(wb.updated_ms.max(0) as u64, now);
            let card_pick = state.card.clone();
            let name_pick = state.name.clone();
            let title_pick = title.clone();
            let wid_pick = wid.clone();
            let is_busy = state.busy_id.as_deref() == Some(wid.as_str());

            existing = existing.child(
                row()
                    .key(format!("wb/add-dlg/item/{wid}"))
                    .role("button")
                    .w_full()
                    .min_h(38.0)
                    .px(10.0)
                    .py(6.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::MD)
                    .focusable(!is_busy)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        place_into_board(
                            s,
                            &wid_pick,
                            &title_pick,
                            card_pick.clone(),
                            &name_pick,
                            tx,
                        );
                    })
                    .child(icons::presentation(14.0, t.fg_secondary))
                    .child(
                        text(title)
                            .font(text_sm(weight::NORMAL))
                            .color(t.fg_primary)
                            .single_line()
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(updated)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .single_line(),
                    ),
            );
        }
    }

    let content = col()
        .w_full()
        .gap(12.0)
        .on_layout_tx(move |s: &mut State, _rect: [f32; 4], tx: &mut Tx| {
            if needs_load {
                s.whiteboard.list_loading = true;
                s.rpc
                    .call::<DocList>((Some(DocKind::Whiteboard), None), move |s, res, tx| {
                        s.whiteboard.list_loading = false;
                        s.whiteboard.list_loaded = true;
                        if let Ok(rows) = res {
                            s.whiteboard.list = rows;
                        }
                        tx.instant();
                    });
                tx.instant();
            }
        })
        .child(
            col()
                .w_full()
                .gap(3.0)
                .child(
                    text("Add to whiteboard")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(format!("Place \"{}\" onto a whiteboard.", state.name))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(new_row)
        .child(
            col()
                .key("wb/add-dlg/scroll")
                .w_full()
                .max_h(260.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(existing),
        );

    Some(dialog_with(
        cx,
        "wb/add-to-whiteboard",
        true,
        content,
        DialogProps::default()
            .max_width(384.0)
            .padding(18.0)
            .on_close(|_s: &mut State, tx: &mut Tx| {
                close_dialog();
                tx.instant();
            }),
    ))
}
