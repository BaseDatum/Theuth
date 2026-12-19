//! Notebooks index page (`/notebooks`, `NotebooksList.tsx`).
//!
//! Renders:
//! - Top bar with `Notebooks` / `Ask` segmented tabs, `Archived` toggle button, and `+ New notebook`
//!   (or `+ Ask across notebooks`) primary button
//! - `Notebooks` tab: Space-filtered list with loading skeletons, error/empty states, inline rename,
//!   source/note counts, project pill, relative updated time, hover-revealed `MoreHorizontal` menu
//!   (Rename, Archive/Unarchive, Open in new window, Delete)
//! - `Ask` tab: cross-notebook ask history list navigating to `/ask/{session}`
//! - Delete confirmation dialog with `notebook_delete_preview` exclusive-sources choice
//! - `AskDialog` modal overlay
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Side, Tx, col, el, row, text,
    text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout;
use crate::sidebar::workspaces::active_lens;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    dropdown_menu_item, dropdown_menu_with,
};
use crate::viewers::notebooks::{NotebooksListTab, ask_dialog, store};

const RENAME_INPUT_KEY: &str = "notebooks/list/rename-input";
const DELETE_DIALOG_KEY: &str = "notebooks/list/delete-dialog";

/// Frozen contract signature: renders the `/notebooks` index page.
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let lens = active_lens(s);

    // ---- Top bar (`Notebooks | Ask` tabs, Archived toggle, Primary CTA) ----
    let tabs = row()
        .items_center()
        .radius(radius::MD)
        .border(1.0, t.border_subtle)
        .fill(t.layer_1)
        .padding(2.0)
        .gap(2.0)
        .child(tab_btn(
            t,
            "Notebooks",
            nb.list_tab == NotebooksListTab::Notebooks,
            |st: &mut State, _tx: &mut Tx| {
                st.viewers.notebooks.list_tab = NotebooksListTab::Notebooks;
            },
        ))
        .child(tab_btn(
            t,
            "Ask",
            nb.list_tab == NotebooksListTab::Ask,
            |st: &mut State, _tx: &mut Tx| {
                st.viewers.notebooks.list_tab = NotebooksListTab::Ask;
                if !st.viewers.notebooks.asks_loaded && !st.viewers.notebooks.asks_loading {
                    store::fetch_asks_list(st);
                }
            },
        ));

    let mut top_right = row().items_center().gap(8.0).shrink_by(0.0);
    match nb.list_tab {
        NotebooksListTab::Notebooks => {
            let archived_variant = if nb.show_archived {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            };
            let archived_btn = button_with(
                cx,
                ButtonContent::Children(vec![
                    icons::archive(14.0, t.fg_secondary),
                    text("Archived").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
                ]),
                ButtonProps::new(archived_variant, ButtonSize::Sm)
                    .key("notebooks/list/archived-toggle")
                    .a11y_label("Toggle archived notebooks"),
            )
            .on_press(|st: &mut State, _tx: &mut Tx| {
                let next = !st.viewers.notebooks.show_archived;
                st.viewers.notebooks.show_archived = next;
                if next && !st.viewers.notebooks.archived_list_loaded {
                    store::fetch_archived_list(st);
                }
            });

            let host_new = host.clone();
            let new_btn = button_with(
                cx,
                ButtonContent::Children(vec![
                    icons::plus(14.0, t.primary_foreground),
                    text(if nb.creating {
                        "Creating…"
                    } else {
                        "New notebook"
                    })
                    .font(text_xs(weight::MEDIUM))
                    .color(t.primary_foreground),
                ]),
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key("notebooks/list/new-notebook")
                    .disabled(nb.creating)
                    .a11y_label("New notebook"),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                store::create_notebook(st, "Untitled notebook".to_owned(), host_new.clone());
            });

            top_right = top_right.child(archived_btn).child(new_btn);
        }
        NotebooksListTab::Ask => {
            let ask_btn = button_with(
                cx,
                ButtonContent::Children(vec![
                    icons::sparkles(14.0, t.primary_foreground),
                    text("Ask across notebooks")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.primary_foreground),
                ]),
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key("notebooks/list/new-ask")
                    .a11y_label("Ask across notebooks"),
            )
            .on_press(|st: &mut State, tx: &mut Tx| {
                store::open_ask_dialog(st, None, String::new(), tx);
            });

            top_right = top_right.child(ask_btn);
        }
    }

    let top_bar = row()
        .key("notebooks/list/topbar")
        .w_full()
        .h(52.0)
        .px(20.0)
        .items_center()
        .justify_between()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(tabs)
        .child(top_right);

    // ---- Main scrollable list body ----
    let content = match nb.list_tab {
        NotebooksListTab::Notebooks => render_notebooks_tab(s, cx, t, &lens, host),
        NotebooksListTab::Ask => render_ask_tab(s, cx, t, host),
    };

    let body = col()
        .key("notebooks/list/scroll")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .max_w(820.0)
                .px(20.0)
                .py(16.0)
                .gap(8.0)
                .child(content),
        );

    let mut page = col()
        .key("notebooks/list/page")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.background)
        .child(top_bar)
        .child(body);

    // Delete preview confirmation dialog
    if let Some(del_dialog) = render_delete_dialog(s, cx) {
        page = page.child(del_dialog);
    }

    // Ask across notebooks modal
    if let Some(dialog) = ask_dialog::view_with_host(s, cx, None, host) {
        page = page.child(dialog);
    }

    page
}

fn tab_btn(
    t: &Tok,
    label: &str,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    row()
        .key(format!("notebooks/list/tab/{label}"))
        .px(12.0)
        .py(5.0)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { t.layer_3 } else { Color::TRANSPARENT })
        .hover_fill(if active { t.layer_3 } else { t.layer_2 })
        .child(
            text(label)
                .font(text_xs(if active {
                    weight::SEMIBOLD
                } else {
                    weight::MEDIUM
                }))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        )
        .on_press(on_press)
}

fn render_notebooks_tab(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    lens: &crate::new_chat::pickers::defaults::Lens,
    host: &ViewHost,
) -> El {
    let nb = &s.viewers.notebooks;
    let loading = if nb.show_archived {
        !nb.archived_list_loaded && nb.archived_list_loading
    } else {
        !nb.list_loaded && nb.list_loading
    };
    let source_list = if nb.show_archived {
        &nb.archived_list
    } else {
        &nb.list
    };
    let visible: Vec<_> = source_list
        .iter()
        .filter(|n| store::in_lens(lens, n.project.as_deref()))
        .collect();

    if loading && visible.is_empty() {
        return skeleton_rows(t, 3);
    }

    let mut list_col = col().w_full().gap(6.0);

    if let Some(err_msg) = nb.list_error.as_ref() {
        list_col = list_col.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .child(text(err_msg.clone()).font(text_xs(crate::theme::weight::NORMAL)).color(t.danger).wrap()),
        );
    }

    if visible.is_empty() {
        let empty_msg = if nb.show_archived {
            "No archived notebooks."
        } else {
            "No notebooks yet. Create one to group sources, notes, and chats together."
        };
        return list_col.child(
            col()
                .w_full()
                .py(48.0)
                .items_center()
                .gap(8.0)
                .child(icons::notebook(24.0, t.fg_tertiary))
                .child(
                    text(empty_msg)
                        .font(text_sm(crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    }

    for item in visible {
        let id = item.doc.id.clone();
        let title = if item.doc.title.trim().is_empty() {
            "Untitled notebook".to_owned()
        } else {
            item.doc.title.clone()
        };
        let desc = nb
            .descriptions
            .get(&id)
            .filter(|d| !d.trim().is_empty())
            .cloned();
        let counts = format!(
            "{} {} · {} {}",
            item.sources,
            if item.sources == 1 {
                "source"
            } else {
                "sources"
            },
            item.notes,
            if item.notes == 1 { "note" } else { "notes" }
        );
        let ago_str = store::format_ago_ms(item.doc.updated_ms);
        let is_renaming = nb.renaming_row_id.as_deref() == Some(id.as_str());

        let middle = if is_renaming {
            let id_commit = id.clone();
            let id_blur = id.clone();
            let orig = title.clone();
            let orig_blur = title.clone();
            col().grow(1.0).min_w(0.0).child(
                text_input(&nb.renaming_row_edit, text_sm(weight::MEDIUM))
                    .key(RENAME_INPUT_KEY)
                    .single_line()
                    .align_y(Align::Center)
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .radius(radius::SM)
                    .fill(t.background)
                    .border(1.0, t.border_strong)
                    .color(t.fg_primary)
                    .caret(t.fg_primary, t.primary.alpha(0.25))
                    .on_edit(|st: &mut State| &mut st.viewers.notebooks.renaming_row_edit)
                    .on_submit(move |st: &mut State, _tx: &mut Tx| {
                        let next = st
                            .viewers
                            .notebooks
                            .renaming_row_edit
                            .text
                            .trim()
                            .to_owned();
                        st.viewers.notebooks.renaming_row_id = None;
                        if !next.is_empty() && next != orig {
                            store::rename_notebook(st, id_commit.clone(), next);
                        }
                    })
                    .on_focus_change(move |st: &mut State, focused: bool, _tx: &mut Tx| {
                        if !focused
                            && st.viewers.notebooks.renaming_row_id.as_deref() == Some(&id_blur)
                        {
                            let next = st
                                .viewers
                                .notebooks
                                .renaming_row_edit
                                .text
                                .trim()
                                .to_owned();
                            st.viewers.notebooks.renaming_row_id = None;
                            if !next.is_empty() && next != orig_blur {
                                store::rename_notebook(st, id_blur.clone(), next);
                            }
                        }
                    })
                    .on_input_key(|st: &mut State, k: &KeyEvent, _tx: &mut Tx| {
                        if k.key == Key::Escape {
                            st.viewers.notebooks.renaming_row_id = None;
                            return true;
                        }
                        false
                    }),
            )
        } else {
            let mut title_line = row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    text(title.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                );
            if let Some(proj) = item.project.as_ref() {
                title_line = title_line.child(
                    row()
                        .shrink_by(0.0)
                        .px(6.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.project_lapis.alpha(0.14))
                        .child(
                            text(format!("project · {proj}"))
                                .font(text_px(10.5, 14.7, crate::theme::weight::NORMAL))
                                .color(t.project_lapis),
                        ),
                );
            }

            let mut info = col().grow(1.0).min_w(0.0).gap(2.0).child(title_line);
            if let Some(d) = desc {
                info = info.child(
                    text(d)
                        .font(text_xs(crate::theme::weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate(),
                );
            }
            info = info.child(text(counts).font(text_px(11.0, 15.4, crate::theme::weight::NORMAL)).color(t.fg_tertiary));

            let href = format!("/notebooks/{id}");
            let host_open = host.clone();
            col()
                .key(format!("notebooks/list/open/{id}"))
                .grow(1.0)
                .min_w(0.0)
                .cursor(Cursor::Pointer)
                .child(info)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    navigate_in_host(st, &host_open, &href, tx);
                })
        };

        // Row action menu (`MoreHorizontal`)
        let menu_key = format!("notebooks/list/menu/{id}");
        let menu_open = s.ui.is_open(&menu_key);
        let menu_trigger = button_with(
            cx,
            icons::more_horizontal(15.0, t.fg_secondary),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notebooks/list/menu-btn/{id}"))
                .a11y_label("Notebook actions"),
        );

        let id_ren = id.clone();
        let seed_ren = title.clone();
        let id_arch = id.clone();
        let title_arch = title.clone();
        let is_arch = item.archived_ms.is_some();
        let id_del = id.clone();
        let title_del = title.clone();

        let mut entries = vec![
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/rename"),
                "Rename",
                DropdownMenuItemProps::default().icon(icons::pencil(14.0, t.fg_secondary)),
                move |st: &mut State, tx: &mut Tx| {
                    let nb_st = &mut st.viewers.notebooks;
                    nb_st.renaming_row_id = Some(id_ren.clone());
                    nb_st.renaming_row_edit.replace_text(&seed_ren);
                    nb_st.renaming_row_edit.set_selection(0, seed_ren.len());
                    tx.focus_when_shown(RENAME_INPUT_KEY, true);
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/archive"),
                if is_arch { "Unarchive" } else { "Archive" },
                DropdownMenuItemProps::default().icon(if is_arch {
                    icons::archive_restore(14.0, t.fg_secondary)
                } else {
                    icons::archive(14.0, t.fg_secondary)
                }),
                move |st: &mut State, _tx: &mut Tx| {
                    store::set_notebook_archived(st, id_arch.clone(), title_arch.clone(), !is_arch);
                },
            )),
        ];

        if lib_popout::can_popout() {
            let id_pop = id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/popout"),
                "Open in new window",
                DropdownMenuItemProps::default()
                    .icon(icons::app_window(14.0, t.fg_secondary)),
                move |st: &mut State, tx: &mut Tx| {
                    store::popout_notebook(st, &id_pop, tx);
                },
            )));
        }

        entries.push(DropdownEntry::Separator);
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete"),
            "Delete",
            DropdownMenuItemProps::default()
                .variant(DropdownItemVariant::Destructive)
                .icon(icons::trash_2(14.0, t.danger)),
            move |st: &mut State, _tx: &mut Tx| {
                store::request_delete_preview(st, id_del.clone(), title_del.clone());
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
                entries,
                DropdownMenuProps::default()
                    .side(Side::Bottom)
                    .align(Align::End)
                    .min_width(180.0)
                    .a11y_label("Notebook actions"),
            ));

        let row_card = row()
            .key(format!("notebooks/list/row/{id}"))
            .hover_group()
            .w_full()
            .items_center()
            .gap(12.0)
            .px(12.0)
            .py(10.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1)
            .hover_fill(t.layer_2)
            .child(icons::notebook(16.0, t.fg_secondary))
            .child(middle)
            .child(
                text(ago_str)
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            )
            .child(menu_el);

        list_col = list_col.child(row_card);
    }

    list_col
}

fn render_ask_tab(s: &State, _cx: &mut Cx<State>, t: &Tok, host: &ViewHost) -> El {
    let nb = &s.viewers.notebooks;

    if !nb.asks_loaded && nb.asks_loading {
        return skeleton_rows(t, 3);
    }

    let mut list_col = col().w_full().gap(6.0);

    if let Some(err_msg) = nb.asks_error.as_ref() {
        list_col = list_col.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .child(text(err_msg.clone()).font(text_xs(crate::theme::weight::NORMAL)).color(t.danger).wrap()),
        );
    }

    if nb.asks_list.is_empty() {
        return list_col.child(
            col()
                .w_full()
                .py(48.0)
                .items_center()
                .gap(8.0)
                .child(icons::sparkles(24.0, t.fg_tertiary))
                .child(
                    text("No cross-notebook asks yet. Ask a question across multiple notebooks to synthesise an answer with citations.")
                        .font(text_sm(crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    }

    for ask in &nb.asks_list {
        let sid = ask.session.clone();
        let nb_count = ask.scope.len();
        let ago_str = store::format_ago_ms(ask.created_ms);
        let status_label = if ask.done { "done" } else { "running…" };
        let sub = format!(
            "{nb_count} {} · {ago_str} · {status_label}",
            if nb_count == 1 {
                "notebook"
            } else {
                "notebooks"
            }
        );

        let href = format!("/ask/{sid}");
        let host_open = host.clone();
        let card = row()
            .key(format!("notebooks/asks/row/{sid}"))
            .w_full()
            .items_center()
            .gap(12.0)
            .px(12.0)
            .py(10.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1)
            .hover_fill(t.layer_2)
            .cursor(Cursor::Pointer)
            .child(icons::sparkles(15.0, t.fg_accent))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(if ask.question.trim().is_empty() {
                            "Ask across notebooks".to_owned()
                        } else {
                            ask.question.clone()
                        })
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                    )
                    .child(text(sub).font(text_px(11.0, 15.4, crate::theme::weight::NORMAL)).color(t.fg_tertiary)),
            )
            .child(icons::chevron_right(14.0, t.fg_tertiary))
            .on_press(move |st: &mut State, tx: &mut Tx| {
                navigate_in_host(st, &host_open, &href, tx);
            });

        list_col = list_col.child(card);
    }

    list_col
}

fn render_delete_dialog(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let nb = &s.viewers.notebooks;
    let _del_id = nb.delete_preview_id.as_ref()?;
    let title = if nb.delete_preview_title.trim().is_empty() {
        "this notebook".to_owned()
    } else {
        nb.delete_preview_title.clone()
    };
    let preview = nb.delete_preview.as_ref();
    let exclusive = preview.map(|p| p.sources_exclusive).unwrap_or(0);

    let desc = match preview {
        None => "Checking which sources belong only to this notebook…".to_owned(),
        Some(p) if p.sources_exclusive > 0 => format!(
            "Deleting this notebook removes the notebook container. Its notes remain in your library. {} {} only in this notebook.",
            p.sources_exclusive,
            if p.sources_exclusive == 1 {
                "source is"
            } else {
                "sources are"
            }
        ),
        Some(_) => {
            "Deleting this notebook removes the notebook container. Its sources and notes remain in your library."
                .to_owned()
        }
    };

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Default)
            .key("notebooks/list/delete-cancel")
            .disabled(nb.delete_busy),
    )
    .on_press(|st: &mut State, _tx: &mut Tx| {
        st.viewers.notebooks.delete_preview_id = None;
        st.viewers.notebooks.delete_preview = None;
    });

    let keep_btn = button_with(
        cx,
        if exclusive > 0 {
            "Delete, keep sources"
        } else {
            "Delete"
        },
        ButtonProps::new(
            if exclusive > 0 {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Destructive
            },
            ButtonSize::Default,
        )
        .key("notebooks/list/delete-keep")
        .disabled(nb.delete_busy),
    )
    .on_press(|st: &mut State, _tx: &mut Tx| {
        store::confirm_delete_notebook(st, false);
    });

    let mut footer_btns = vec![cancel_btn, keep_btn];

    if exclusive > 0 {
        let label = format!(
            "Delete with its {exclusive} exclusive {}",
            if exclusive == 1 { "source" } else { "sources" }
        );
        footer_btns.push(
            button_with(
                cx,
                label,
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Default)
                    .key("notebooks/list/delete-exclusive")
                    .disabled(nb.delete_busy),
            )
            .on_press(|st: &mut State, _tx: &mut Tx| {
                store::confirm_delete_notebook(st, true);
            }),
        );
    }

    let content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("notebooks/list/delete-title"),
                format!("Delete \"{title}\"?"),
            ),
            dialog_description(cx, Some("notebooks/list/delete-desc"), desc),
        ]))
        .child(dialog_footer(cx, footer_btns, DialogFooterProps::default()));

    Some(dialog_with(
        cx,
        DELETE_DIALOG_KEY,
        true,
        content,
        DialogProps::default()
            .max_width(480.0)
            .title_key("notebooks/list/delete-title")
            .description_key("notebooks/list/delete-desc")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                st.viewers.notebooks.delete_preview_id = None;
                st.viewers.notebooks.delete_preview = None;
            }),
    ))
}

fn skeleton_rows(t: &Tok, count: usize) -> El {
    let mut c = col().w_full().gap(8.0);
    for i in 0..count {
        c = c.child(
            el()
                .key(format!("notebooks/list/skel/{i}"))
                .w_full()
                .h(56.0)
                .radius(radius::MD)
                .fill(t.layer_2.alpha(0.65))
                .border(1.0, t.border_subtle),
        );
    }
    c
}
