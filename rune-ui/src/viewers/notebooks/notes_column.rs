//! Right-hand Notes column inside a notebook (`NotesColumn.tsx`).
//!
//! Renders:
//! - `Notes · N` header with `+ New note` button
//! - `BulkRow`: bulk context dial for all notes (`off | mention | summary | full`) + token sum
//! - Scrollable list of note cards with miniature ruled-paper icon, title, AI provenance / edited
//!   timestamp, kind & out-of-space badges, truncated/omitted context pills, hover-revealed
//!   `MoreHorizontal` menu (`Open in new window`, `Remove from notebook`), and per-note 4-segment
//!   context `Dial` with pinned dot and reset (`×` or right-click)
//! - `OverviewsSection` underneath the notes list in the same scroll flow
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeMap;

use rune::{Align, Color, Cursor, Cx, El, PointerPress, ScrollSpec, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::panes::lib_popout;
use crate::sidebar::workspaces::active_lens;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    dropdown_menu_item, dropdown_menu_with,
};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::{overviews_section, store};
use crate::wire::types::{ContextItem2, ContextLevel, ContextStatus, DocKind, ItemKind};

/// Frozen contract signature: renders the Notes column for `notebook_id`.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> El {
    view_with_host(s, cx, notebook_id, &ViewHost::FullWindow)
}

/// Renders the Notes column with explicit `ViewHost` (forwarded to `OverviewsSection`).
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let lens = active_lens(s);
    let nb_id = notebook_id.to_owned();

    let note_items: Vec<_> = store::notebook_items(s, notebook_id)
        .iter()
        .filter(|it| it.kind == ItemKind::Note && it.removed_ms.is_none())
        .cloned()
        .collect();
    let all_note_ids: Vec<String> = note_items.iter().map(|it| it.item.clone()).collect();

    let estimate = nb.estimate_by_notebook.get(notebook_id);
    let est_map: BTreeMap<&str, &ContextItem2> = estimate
        .map(|e| {
            e.items
                .iter()
                .filter(|ci| ci.kind == ItemKind::Note)
                .map(|ci| (ci.id.as_str(), ci))
                .collect()
        })
        .unwrap_or_default();

    let total_note_tokens: u32 = est_map
        .values()
        .fold(0u32, |acc, ci| acc.saturating_add(ci.tokens));

    // Determine whether all notes share the same effective context level for BulkRow highlight.
    let mut uniform_level: Option<ContextLevel> = None;
    let mut first = true;
    for item in &note_items {
        let lvl = est_map
            .get(item.item.as_str())
            .map(|e| e.level)
            .or_else(|| {
                nb.context_defaults
                    .get(notebook_id)
                    .and_then(|m| m.get(&item.item))
                    .map(|r| r.level)
            })
            .unwrap_or(ContextLevel::Summary);
        if first {
            uniform_level = Some(lvl);
            first = false;
        } else if uniform_level != Some(lvl) {
            uniform_level = None;
            break;
        }
    }

    // ---- Header (`Notes · N` + `+ New note`) ----
    let nb_id_new = nb_id.clone();
    let host_new = host.clone();
    let new_note_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::plus(13.0, t.fg_secondary),
            text("New note").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("notebooks/{notebook_id}/notes/new"))
            .disabled(nb.creating_note)
            .a11y_label("New note"),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        store::create_and_add_note(st, nb_id_new.clone(), true, host_new.clone());
    });

    let header = row()
        .key(format!("notebooks/{notebook_id}/notes/header"))
        .w_full()
        .h(40.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text(format!("Notes · {}", note_items.len()))
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary),
        )
        .child(new_note_btn);

    let mut column = col()
        .key(format!("notebooks/{notebook_id}/notes-col"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(header);

    // ---- BulkRow (`all notes: [off|mention|summary|full] ~tokens`) ----
    if !note_items.is_empty() {
        let mut segs = row()
            .items_center()
            .radius(radius::SM)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1)
            .padding(1.5)
            .gap(1.0);

        for level in store::CONTEXT_LEVELS {
            let active = uniform_level == Some(level);
            let nb_id_bulk = nb_id.clone();
            let ids_bulk = all_note_ids.clone();
            segs = segs.child(
                row()
                    .key(format!("notebooks/{notebook_id}/notes/bulk/{level:?}"))
                    .px(5.0)
                    .py(2.0)
                    .radius(3.0)
                    .cursor(Cursor::Pointer)
                    .fill(if active { t.layer_3 } else { Color::TRANSPARENT })
                    .hover_fill(if active { t.layer_3 } else { t.layer_2 })
                    .child(
                        text(store::context_level_label(level))
                            .font(text_px(10.5, 14.7, if active {
                                weight::MEDIUM
                            } else {
                                weight::NORMAL
                            }))
                            .color(if active {
                                t.fg_primary
                            } else {
                                t.fg_tertiary
                            }),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        store::set_all_context_level(
                            st,
                            nb_id_bulk.clone(),
                            ids_bulk.clone(),
                            ItemKind::Note,
                            level,
                        );
                    }),
            );
        }

        let mut bulk_row = row()
            .key(format!("notebooks/{notebook_id}/notes/bulk-row"))
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(6.0)
            .items_center()
            .justify_between()
            .shrink_by(0.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text("all notes:")
                            .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                            .color(t.fg_tertiary)
                            .shrink_by(0.0),
                    )
                    .child(segs),
            );
        if total_note_tokens > 0 {
            bulk_row = bulk_row.child(
                text(format!("~{}", store::fmt_tokens(total_note_tokens)))
                    .font(text_xs_mono(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }

        column = column.child(bulk_row);
    }

    // ---- Scrollable notes list + OverviewsSection ----
    let mut scroll_inner = col().w_full().min_w(0.0);

    if let Some(err_msg) = nb.items_error.get(notebook_id) {
        scroll_inner = scroll_inner.child(
            col().w_full().padding(12.0).child(
                text(err_msg.clone())
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            ),
        );
    } else if note_items.is_empty() {
        scroll_inner = scroll_inner.child(
            col().w_full().px(12.0).py(16.0).child(
                text("No notes yet. Create one or save an answer from chat.")
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            ),
        );
    } else {
        let mut cards = col().w_full().padding(8.0).gap(6.0);
        for item in &note_items {
            let doc_id = item.item.clone();
            let summary = store::find_note_summary(s, &doc_id);
            let title = summary
                .map(|d| d.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Untitled note".to_owned());

            let cached_md = nb.descriptions.get(&doc_id).map(String::as_str);
            let provenance = cached_md.and_then(store::provenance_of);
            let cite_count = cached_md.map(store::citation_count).unwrap_or(0);
            let out_of_space =
                summary.is_some_and(|d| !store::in_lens(&lens, d.project.as_deref()));

            let kind_badge = summary.and_then(|d| match d.kind {
                DocKind::MeetingNote => Some("meeting note"),
                DocKind::Board => Some("board"),
                _ => None,
            });

            let est = est_map.get(doc_id.as_str()).copied();
            let effective = est
                .map(|e| e.level)
                .or_else(|| {
                    nb.context_defaults
                        .get(notebook_id)
                        .and_then(|m| m.get(&doc_id))
                        .map(|r| r.level)
                })
                .unwrap_or(ContextLevel::Summary);
            let pinned = est.map(|e| e.pinned).unwrap_or_else(|| {
                nb.context_defaults
                    .get(notebook_id)
                    .is_some_and(|m| m.contains_key(&doc_id))
            });
            let tokens = est.map(|e| e.tokens).unwrap_or(0);
            let status = est.map(|e| e.status);

            // Subtitle / badges row
            let mut meta_row = row().w_full().items_center().flex_wrap().gap(4.0);
            if let Some(saved_from) = provenance {
                let prov_text = if cite_count > 0 {
                    format!(
                        "from {saved_from} · {cite_count} {} kept",
                        if cite_count == 1 {
                            "citation"
                        } else {
                            "citations"
                        }
                    )
                } else {
                    format!("from {saved_from}")
                };
                meta_row = meta_row
                    .child(
                        row()
                            .px(4.0)
                            .py(1.0)
                            .radius(radius::SM)
                            .fill(t.project_malachite.alpha(0.14))
                            .child(
                                text("AI")
                                    .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                                    .color(t.project_malachite),
                            ),
                    )
                    .child(
                        text(prov_text)
                            .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    );
            } else if let Some(d) = summary {
                meta_row = meta_row.child(
                    text(format!("edited {}", store::format_ago_ms(d.updated_ms)))
                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            if let Some(kb) = kind_badge {
                meta_row = meta_row.child(pill(kb, t.layer_2, t.fg_secondary, t.border_subtle));
            }
            if out_of_space {
                meta_row = meta_row.child(pill(
                    "out of space",
                    t.layer_2,
                    t.fg_tertiary,
                    t.border_subtle,
                ));
            }
            match status {
                Some(ContextStatus::Truncated) => {
                    meta_row = meta_row.child(pill(
                        "truncated",
                        t.warning_bg,
                        t.warning,
                        t.warning_border,
                    ));
                }
                Some(ContextStatus::Omitted) => {
                    meta_row = meta_row.child(pill(
                        "omitted",
                        t.danger_bg,
                        t.danger,
                        t.danger_border,
                    ));
                }
                _ => {}
            }

            // Row context menu (`MoreHorizontal`)
            let menu_key = format!("notebooks/{notebook_id}/notes/menu/{doc_id}");
            let menu_open = s.ui.is_open(&menu_key);
            let menu_trigger = button_with(
                cx,
                icons::more_horizontal(14.0, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notebooks/{notebook_id}/notes/menu-btn/{doc_id}"))
                    .a11y_label("Note actions"),
            );

            let mut menu_entries: Vec<DropdownEntry> = Vec::new();
            if lib_popout::can_popout() {
                let doc_pop = doc_id.clone();
                menu_entries.push(DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &menu_key,
                    format!("{menu_key}/popout"),
                    "Open in new window",
                    DropdownMenuItemProps::default()
                        .icon(icons::app_window(14.0, t.fg_secondary)),
                    move |st: &mut State, tx: &mut Tx| {
                        store::popout_note(st, &doc_pop, tx);
                    },
                )));
            }
            let nb_id_rm = nb_id.clone();
            let doc_rm = doc_id.clone();
            menu_entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/remove"),
                "Remove from notebook",
                DropdownMenuItemProps::default()
                    .variant(DropdownItemVariant::Destructive)
                    .icon(icons::trash_2(14.0, t.danger)),
                move |st: &mut State, _tx: &mut Tx| {
                    store::remove_item_from_notebook(
                        st,
                        nb_id_rm.clone(),
                        ItemKind::Note,
                        doc_rm.clone(),
                    );
                },
            )));

            let menu_el = el()
                .shrink_by(0.0)
                .group_opacity(if menu_open { 1.0 } else { 0.0 }, 1.0)
                .child(dropdown_menu_with(
                    cx,
                    menu_key,
                    menu_open,
                    menu_trigger,
                    menu_entries,
                    DropdownMenuProps::default()
                        .side(Side::Bottom)
                        .align(Align::End)
                        .min_width(176.0)
                        .a11y_label("Note actions"),
                ));

            let nb_id_open = nb_id.clone();
            let doc_open = doc_id.clone();
            let top_click = row()
                .key(format!("notebooks/{notebook_id}/notes/open/{doc_id}"))
                .grow(1.0)
                .min_w(0.0)
                .items_start()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .child(paper_icon(t))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(3.0)
                        .child(
                            text(title)
                                .font(text_sm(weight::MEDIUM))
                                .color(t.fg_primary)
                                .truncate(),
                        )
                        .child(meta_row),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    store::open_note_inline(st, &nb_id_open, &doc_open, false, tx);
                });

            let top_row = row()
                .w_full()
                .items_start()
                .gap(4.0)
                .child(top_click)
                .child(menu_el);

            let dial = note_dial(t, &nb_id, &doc_id, effective, pinned, tokens);

            let card = col()
                .key(format!("notebooks/{notebook_id}/notes/card/{doc_id}"))
                .hover_group()
                .w_full()
                .px(8.0)
                .py(7.0)
                .gap(6.0)
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.layer_1)
                .hover_fill(t.layer_2)
                .child(top_row)
                .child(dial);

            cards = cards.child(card);
        }
        scroll_inner = scroll_inner.child(cards);
    }

    // Overviews section sits below the notes list inside the same scroll column.
    scroll_inner = scroll_inner.child(overviews_section::view_with_host(s, cx, notebook_id, host));

    let scroll_body = col()
        .key(format!("notebooks/{notebook_id}/notes/scroll"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(scroll_inner);

    column.child(scroll_body)
}

/// Miniature 22×30 ruled-paper icon (`Paper` in `NotesColumn.tsx`).
fn paper_icon(t: &Tok) -> El {
    col()
        .w(22.0)
        .h(30.0)
        .shrink_by(0.0)
        .padding(4.0)
        .gap(3.0)
        .justify_center()
        .radius(3.0)
        .fill(t.background)
        .border(1.0, t.border_default)
        .child(el().w(12.0).h(1.5).radius(1.0).fill(t.border_strong))
        .child(el().w(10.0).h(1.5).radius(1.0).fill(t.border_default))
        .child(el().w(8.0).h(1.5).radius(1.0).fill(t.border_default))
}

fn pill(label: &str, bg: Color, fg: Color, border: Color) -> El {
    row()
        .px(5.0)
        .py(1.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .child(text(label.to_owned()).font(text_px(10.0, 14.0, crate::theme::weight::NORMAL)).color(fg))
}

/// 4-segment context dial (`off | mention | summary | full`) with pinned dot, reset button,
/// right-click reset, and token estimate.
fn note_dial(
    t: &Tok,
    notebook_id: &str,
    doc_id: &str,
    effective: ContextLevel,
    pinned: bool,
    tokens: u32,
) -> El {
    let mut segs = row()
        .items_center()
        .radius(radius::SM)
        .border(1.0, t.border_subtle)
        .fill(t.background)
        .padding(1.5)
        .gap(1.0);

    for level in store::CONTEXT_LEVELS {
        let active = effective == level;
        let nb_set = notebook_id.to_owned();
        let doc_set = doc_id.to_owned();
        let nb_clear = notebook_id.to_owned();
        let doc_clear = doc_id.to_owned();
        segs = segs.child(
            row()
                .key(format!(
                    "notebooks/{notebook_id}/notes/dial/{doc_id}/{level:?}"
                ))
                .px(5.0)
                .py(1.5)
                .radius(3.0)
                .cursor(Cursor::Pointer)
                .fill(if active { t.layer_3 } else { Color::TRANSPARENT })
                .hover_fill(if active { t.layer_3 } else { t.layer_2 })
                .child(
                    text(store::context_level_label(level))
                        .font(text_px(10.5, 14.7, if active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        }),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    store::set_context_level(
                        st,
                        nb_set.clone(),
                        doc_set.clone(),
                        ItemKind::Note,
                        level,
                    );
                })
                .on_secondary_press(move |st: &mut State, _pt: PointerPress, _tx: &mut Tx| {
                    store::clear_context_level(st, nb_clear.clone(), doc_clear.clone());
                }),
        );
    }

    let mut left = row().items_center().gap(5.0).child(segs);
    if pinned {
        let nb_rst = notebook_id.to_owned();
        let doc_rst = doc_id.to_owned();
        let reset_btn = tooltip_with(
            row()
                .key(format!("notebooks/{notebook_id}/notes/dial-reset/{doc_id}"))
                .items_center()
                .gap(2.0)
                .px(4.0)
                .py(1.5)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.layer_3)
                .child(el().w(5.0).h(5.0).radius(radius::FULL).fill(t.fg_accent))
                .child(icons::x(10.0, t.fg_tertiary))
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    store::clear_context_level(st, nb_rst.clone(), doc_rst.clone());
                }),
            "Pinned — click to reset to automatic default",
            TooltipOptions::default().side(Side::Top),
        );
        left = left.child(reset_btn);
    }

    let mut dial_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(6.0)
        .child(left);
    if tokens > 0 {
        dial_row = dial_row.child(
            text(format!("~{}", store::fmt_tokens(tokens)))
                .font(text_xs_mono(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }
    dial_row
}
