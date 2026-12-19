//! Shared-notebook guest surface (`NotebookGuest.tsx`).
//!
//! Shown when the local user is viewing a shared notebook as a guest (`guest_mode` contains
//! `notebook_id`):
//! - Header with optional `← Back` (when viewing an item) and `you are a guest · {role}` badge
//! - Opened note (`document_page::view`) or read-only source preview
//! - Or 3-column guest view: `Sources · N` | `Answers the owner promoted` (+ no-composer notice) |
//!   `Notes · N` (`live · you may edit` or `live · view only`)
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{radius, text_base, text_px, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::viewers::editor::document_page;
use crate::viewers::notebooks::{GuestOpenItem, store};
use crate::wire::types::{ItemKind, Role};

/// Frozen contract signature: renders the guest surface if `notebook_id` is in guest mode.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> Option<El> {
    view_with_host(s, cx, notebook_id, &ViewHost::FullWindow)
}

/// Renders the guest surface with explicit `ViewHost`.
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    host: &ViewHost,
) -> Option<El> {
    let nb = &s.viewers.notebooks;
    let guest = nb.guest_mode.get(notebook_id)?;
    let t = tok(cx);
    let nb_id = notebook_id.to_owned();

    let title = store::notebook_row(s, notebook_id)
        .map(|n| n.doc.title.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Shared notebook".to_owned());

    let role_label = match guest.role {
        Role::Editor => "editor",
        Role::Viewer => "viewer",
    };
    let can_edit = matches!(guest.role, Role::Editor);

    // ---- Top header ----
    let mut header = row()
        .key(format!("notebooks/{notebook_id}/guest/header"))
        .w_full()
        .h(44.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if guest.open_item.is_some() {
        let nb_back = nb_id.clone();
        header = header.child(
            button_with(
                cx,
                ButtonContent::Children(vec![
                    icons::arrow_left(14.0, t.fg_secondary),
                    text("Back").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
                ]),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("notebooks/{notebook_id}/guest/back"))
                    .a11y_label("Back to shared notebook"),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                if let Some(g) = st.viewers.notebooks.guest_mode.get_mut(&nb_back) {
                    g.open_item = None;
                }
            }),
        );
    }

    let role_chip = row()
        .items_center()
        .gap(5.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.project_malachite.alpha(0.14))
        .border(1.0, t.project_malachite.alpha(0.3))
        .child(icons::users(12.0, t.project_malachite))
        .child(
            text(format!("you are a guest · {role_label}"))
                .font(text_px(11.0, 15.4, weight::MEDIUM))
                .color(t.project_malachite),
        );

    header = header
        .child(
            text(title)
                .font(text_base(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(role_chip);

    // ---- Opened item view (note or source) ----
    if let Some(ref open) = guest.open_item {
        let body = match open {
            GuestOpenItem::Note(doc_id) => col()
                .key(format!("notebooks/{notebook_id}/guest/note/{doc_id}"))
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(document_page::view(s, cx, doc_id, host)),
            GuestOpenItem::Source(src_id) => {
                let src = guest
                    .sources
                    .get(src_id)
                    .or_else(|| nb.sources_all.iter().find(|x| &x.doc.id == src_id));
                let src_title = src
                    .map(|x| x.doc.title.clone())
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| "Source".to_owned());
                let meta_line = src.map(|x| {
                    let mut parts = Vec::new();
                    if let Some(w) = x.words {
                        parts.push(format!("{w} words"));
                    }
                    if let Some(p) = x.pages {
                        parts.push(format!("{p} pages"));
                    }
                    parts.join(" · ")
                });
                let err_line = src.and_then(|x| x.error.clone());

                let mut preview = col()
                    .key(format!("notebooks/{notebook_id}/guest/source/{src_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .padding(20.0)
                    .gap(10.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        text(src_title)
                            .font(text_base(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .wrap(),
                    );
                if let Some(ml) = meta_line.filter(|s| !s.is_empty()) {
                    preview = preview.child(text(ml).font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_tertiary));
                }
                if let Some(err) = err_line.filter(|s| !s.is_empty()) {
                    preview = preview.child(text(err).font(text_xs(crate::theme::weight::NORMAL)).color(t.danger).wrap());
                } else {
                    preview = preview.child(
                        text("Read-only source preview.")
                            .font(text_sm(crate::theme::weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    );
                }
                preview
            }
        };

        return Some(
            col()
                .key(format!("notebooks/{notebook_id}/guest/root"))
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(header)
                .child(body),
        );
    }

    // ---- 3-column read-only guest view ----
    let items = store::notebook_items(s, notebook_id);
    let source_items: Vec<_> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Source && i.removed_ms.is_none())
        .collect();
    let note_items: Vec<_> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Note && i.removed_ms.is_none())
        .collect();

    let mut promoted_notes = Vec::new();
    let mut regular_notes = Vec::new();
    for item in &note_items {
        let info = guest.promoted_info.get(&item.item).copied();
        let summary = store::find_note_summary(s, &item.item);
        let cached_md = nb.descriptions.get(&item.item).map(String::as_str);
        let is_promoted = info
            .map(|(p, _)| p)
            .unwrap_or_else(|| cached_md.and_then(store::provenance_of).is_some());
        let cites = info
            .map(|(_, c)| c)
            .unwrap_or_else(|| cached_md.map(store::citation_count).unwrap_or(0));
        if is_promoted {
            promoted_notes.push((item, summary, cites));
        } else {
            regular_notes.push((item, summary));
        }
    }

    // Column 1: Sources
    let mut sources_list = col().w_full().padding(8.0).gap(6.0);
    if source_items.is_empty() {
        sources_list = sources_list.child(
            text("No sources shared yet.")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary)
                .padding(8.0),
        );
    } else {
        for item in &source_items {
            let sid = item.item.clone();
            let src = guest
                .sources
                .get(&sid)
                .or_else(|| nb.sources_all.iter().find(|x| x.doc.id == sid));
            let label = src
                .map(|x| x.doc.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| sid.clone());
            let nb_open = nb_id.clone();
            let sid_open = sid.clone();
            sources_list = sources_list.child(
                row()
                    .key(format!("notebooks/{notebook_id}/guest/src/{sid}"))
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(radius::MD)
                    .border(1.0, t.border_subtle)
                    .fill(t.layer_1)
                    .hover_fill(t.layer_2)
                    .cursor(Cursor::Pointer)
                    .child(icons::file_text(14.0, t.fg_secondary))
                    .child(
                        text(label)
                            .font(text_sm(crate::theme::weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if let Some(g) = st.viewers.notebooks.guest_mode.get_mut(&nb_open) {
                            g.open_item = Some(GuestOpenItem::Source(sid_open.clone()));
                        }
                    }),
            );
        }
    }

    let sources_col = col()
        .w(280.0)
        .shrink_by(0.0)
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
        .child(
            row()
                .w_full()
                .h(40.0)
                .px(12.0)
                .items_center()
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(format!("Sources · {}", source_items.len()))
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(sources_list),
        );

    // Column 2: Answers the owner promoted
    let mut promoted_list = col().w_full().padding(12.0).gap(8.0);
    if promoted_notes.is_empty() {
        promoted_list = promoted_list.child(
            text("No promoted answers yet.")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else {
        for (item, summary, cites) in promoted_notes {
            let doc_id = item.item.clone();
            let title = summary
                .map(|d| d.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Promoted answer".to_owned());
            let nb_open = nb_id.clone();
            let doc_open = doc_id.clone();
            let mut card = col()
                .key(format!("notebooks/{notebook_id}/guest/promoted/{doc_id}"))
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(4.0)
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.layer_1)
                .hover_fill(t.layer_2)
                .cursor(Cursor::Pointer)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(6.0)
                        .child(
                            row()
                                .px(5.0)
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
                            text(title)
                                .font(text_sm(weight::MEDIUM))
                                .color(t.fg_primary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            if cites > 0 {
                card = card.child(
                    text(format!(
                        "{cites} {} kept",
                        if cites == 1 { "citation" } else { "citations" }
                    ))
                    .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary),
                );
            }
            card = card.on_press(move |st: &mut State, _tx: &mut Tx| {
                if let Some(g) = st.viewers.notebooks.guest_mode.get_mut(&nb_open) {
                    g.open_item = Some(GuestOpenItem::Note(doc_open.clone()));
                }
            });
            promoted_list = promoted_list.child(card);
        }
    }

    let center_col = col()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(
            row()
                .w_full()
                .h(40.0)
                .px(12.0)
                .items_center()
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text("Answers the owner promoted")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(promoted_list),
        )
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .shrink_by(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .fill(t.layer_1)
                .child(
                    text("No composer here — ask the owner, or edit the notes.")
                        .font(text_xs(crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );

    // Column 3: Notes
    let mut notes_list = col().w_full().padding(8.0).gap(6.0);
    if regular_notes.is_empty() {
        notes_list = notes_list.child(
            text("No notes yet.")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary)
                .padding(8.0),
        );
    } else {
        for (item, summary) in regular_notes {
            let doc_id = item.item.clone();
            let title = summary
                .map(|d| d.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Untitled note".to_owned());
            let nb_open = nb_id.clone();
            let doc_open = doc_id.clone();
            notes_list = notes_list.child(
                row()
                    .key(format!("notebooks/{notebook_id}/guest/note-row/{doc_id}"))
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(radius::MD)
                    .border(1.0, t.border_subtle)
                    .fill(t.layer_1)
                    .hover_fill(t.layer_2)
                    .cursor(Cursor::Pointer)
                    .child(icons::file_text(14.0, t.fg_secondary))
                    .child(
                        text(title)
                            .font(text_sm(crate::theme::weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if let Some(g) = st.viewers.notebooks.guest_mode.get_mut(&nb_open) {
                            g.open_item = Some(GuestOpenItem::Note(doc_open.clone()));
                        }
                    }),
            );
        }
    }

    let notes_col = col()
        .w(300.0)
        .shrink_by(0.0)
        .min_h(0.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .child(
            row()
                .w_full()
                .h(40.0)
                .px(12.0)
                .items_center()
                .justify_between()
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(format!("Notes · {}", note_items.len()))
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(
                    text(if can_edit {
                        "live · you may edit"
                    } else {
                        "live · view only"
                    })
                    .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(notes_list),
        );

    let grid = row()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(sources_col)
        .child(center_col)
        .child(notes_col);

    Some(
        col()
            .key(format!("notebooks/{notebook_id}/guest/root"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(header)
            .child(grid),
    )
}
