//! Whiteboards index view (`/whiteboards`).
//!
//! Ports `crates/desktop/ui/src/routes/whiteboards.tsx` and
//! `crates/desktop/ui/src/components/whiteboard/WhiteboardsList.tsx`.

#![allow(dead_code)]

use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, Mods, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::PopoutTarget;
use crate::panes::lib_popout::open_popout;
use crate::panes::tiles::open::open_whiteboard_tile;
use crate::sidebar::workspaces::active_lens;
use crate::status::NoticeKind;
use crate::theme::{radius, text_base, text_lg, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, DropdownEntry, DropdownItemVariant, DropdownMenuItemProps,
    DropdownMenuProps, button, dropdown_menu_item, dropdown_menu_separator, dropdown_menu_with,
};
use crate::wire::methods::{DocDelete, DocList, DocRename, WhiteboardCreate};
use crate::wire::types::{Binding, DocKind, DocSummary};

use super::store;
use super::whiteboard_view::{
    editable_field, get_draft, notify, set_draft, with_chrome, with_chrome_mut,
};

const WHITEBOARD_BLURB: &str = "An infinite canvas for sticky notes, pages, tasks, live views, and ink — shared with your agents.";

fn refresh_list(s: &mut State, tx: &mut Tx) {
    s.whiteboard.list_loading = true;
    with_chrome_mut(|c| c.list_error = None);
    s.rpc
        .call::<DocList>((Some(DocKind::Whiteboard), None), move |s, res, tx| {
            s.whiteboard.list_loading = false;
            s.whiteboard.list_loaded = true;
            match res {
                Ok(rows) => {
                    s.whiteboard.list = rows;
                    with_chrome_mut(|c| c.list_error = None);
                }
                Err(err) => {
                    with_chrome_mut(|c| c.list_error = Some(err.message));
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn create_whiteboard(s: &mut State, host: ViewHost, tx: &mut Tx) {
    let busy = with_chrome(|c| c.list_creating);
    if busy {
        return;
    }
    with_chrome_mut(|c| c.list_creating = true);
    let lens = active_lens(s);
    let project = lens
        .projects
        .as_ref()
        .and_then(|ps| (ps.len() == 1).then(|| ps[0].clone()));
    let project_cb = project.clone();
    s.rpc
        .call::<WhiteboardCreate>((None, project), move |s, res, tx| {
            with_chrome_mut(|c| c.list_creating = false);
            match res {
                Ok(created) => {
                    let now = now_ms() as i64;
                    let summary = DocSummary {
                        binding: Binding::Whiteboard,
                        bytes: 0,
                        created_ms: now,
                        id: created.doc.clone(),
                        kind: DocKind::Whiteboard,
                        project: project_cb.clone(),
                        title: created.title.clone(),
                        updated_ms: now,
                    };
                    if !s.whiteboard.list.iter().any(|d| d.id == created.doc) {
                        s.whiteboard.list.insert(0, summary);
                    }
                    navigate_in_host(s, &host, &format!("/whiteboards/{}", created.doc), tx);
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Could not create whiteboard",
                        Some(err.message),
                    );
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn delete_whiteboard(s: &mut State, doc_id: String, title: String, tx: &mut Tx) {
    let id_cb = doc_id.clone();
    s.rpc.call::<DocDelete>((doc_id,), move |s, res, tx| {
        match res {
            Ok(()) => {
                s.whiteboard.list.retain(|d| d.id != id_cb);
                s.whiteboard.open.remove(&id_cb);
                notify(
                    s,
                    NoticeKind::Done,
                    format!("Deleted \"{title}\""),
                    None,
                );
            }
            Err(err) => {
                notify(
                    s,
                    NoticeKind::Error,
                    "Could not delete whiteboard",
                    Some(err.message),
                );
            }
        }
        tx.instant();
    });
    tx.instant();
}

fn commit_list_rename(s: &mut State, doc_id: String, raw: String, tx: &mut Tx) {
    let trimmed = raw.trim();
    with_chrome_mut(|c| c.list_renaming_id = None);
    if trimmed.is_empty() {
        tx.instant();
        return;
    }
    let next = trimmed.to_string();
    if let Some(item) = s.whiteboard.list.iter_mut().find(|d| d.id == doc_id) {
        item.title = next.clone();
    }
    if let Some(ob) = s.whiteboard.open.get_mut(&doc_id) {
        ob.board.title = next.clone();
    }
    s.rpc.call::<DocRename>((doc_id, next), move |s, res, tx| {
        if let Err(err) = res {
            notify(
                s,
                NoticeKind::Error,
                "Could not rename whiteboard",
                Some(err.message),
            );
        }
        tx.instant();
    });
    tx.instant();
}

fn skeleton_row(cx: &Cx<State>, idx: usize) -> El {
    let t = tok(cx);
    row()
        .key(format!("wb/list/skel/{idx}"))
        .w_full()
        .h(52.0)
        .px(12.0)
        .items_center()
        .gap(12.0)
        .radius(radius::MD)
        .border(1.0, t.border_subtle.alpha(0.5))
        .fill(t.bg_layer_1.alpha(0.5))
        .child(el().size(20.0, 20.0).radius(radius::SM).fill(t.bg_layer_2))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .child(el().w(180.0).h(12.0).radius(radius::SM).fill(t.bg_layer_2))
                .child(el().w(100.0).h(9.0).radius(radius::SM).fill(t.bg_layer_2.alpha(0.7))),
        )
}

fn board_row(s: &State, cx: &Cx<State>, doc: &DocSummary, host: &ViewHost, now: u64) -> El {
    let t = tok(cx);
    let id = doc.id.clone();
    let title = if doc.title.trim().is_empty() {
        "Untitled whiteboard".to_string()
    } else {
        doc.title.clone()
    };
    let renaming = with_chrome(|c| c.list_renaming_id.as_deref() == Some(id.as_str()));
    let updated_label = ago(doc.updated_ms.max(0) as u64, now);
    let menu_key = format!("wb/list/menu/{id}");
    let menu_open = s.ui.is_open(&menu_key);

    let host_open = host.clone();
    let id_open = id.clone();
    let id_cmd = id.clone();
    let title_cmd = title.clone();

    let mut left_col = col().grow(1.0).min_w(0.0).gap(2.0);
    if renaming {
        let dk = format!("wb/list/rename/{id}");
        let draft = get_draft(&dk);
        let id_sub = id.clone();
        left_col = left_col.child(editable_field(
            cx,
            dk,
            &draft,
            "Whiteboard title",
            false,
            true,
            None,
            Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
                commit_list_rename(s, id_sub.clone(), val, tx);
            })),
            Some(Rc::new(|_s: &mut State, tx: &mut Tx| {
                with_chrome_mut(|c| c.list_renaming_id = None);
                tx.instant();
            })),
        ));
    } else {
        let mut meta = row().items_center().gap(6.0);
        if let Some(proj) = &doc.project
            && !proj.trim().is_empty()
        {
            meta = meta.child(
                el()
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .child(
                        text(proj.clone())
                            .font(text_px(10.5, 13.0, weight::MEDIUM))
                            .color(t.fg_secondary)
                            .single_line(),
                    ),
            );
        }
        meta = meta.child(
            text(updated_label)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .single_line(),
        );
        left_col = left_col
            .child(
                text(title.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary)
                    .single_line()
                    .truncate()
                    .w_full(),
            )
            .child(meta);
    }

    // Hover-revealed quick actions (Split, Popout, More menu) — zero hover state in State
    let id_split = id.clone();
    let title_split = title.clone();
    let split_btn = el()
        .key(format!("wb/list/split/{id}"))
        .role("button")
        .label("Open in split pane")
        .size(28.0, 28.0)
        .radius(radius::SM)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.7))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_whiteboard_tile(s, "", &id_split, Some(&title_split), None, tx);
            tx.instant();
        })
        .child(icons::columns_2(14.0, t.fg_secondary));

    let id_pop = id.clone();
    let title_pop = title.clone();
    let popout_btn = el()
        .key(format!("wb/list/popout/{id}"))
        .role("button")
        .label("Open in new window")
        .size(28.0, 28.0)
        .radius(radius::SM)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.7))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let tid = open_whiteboard_tile(s, "", &id_pop, Some(&title_pop), None, tx);
            open_popout(s, PopoutTarget::Tile(tid), tx);
            tx.instant();
        })
        .child(icons::external_link(13.5, t.fg_secondary));

    let mk_trig = menu_key.clone();
    let more_trigger = el()
        .key(format!("{menu_key}/trigger"))
        .role("button")
        .label("More actions")
        .size(28.0, 28.0)
        .radius(radius::SM)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.7))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&mk_trig);
            tx.instant();
        })
        .child(icons::more_horizontal(14.0, t.fg_secondary));

    let id_ren = id.clone();
    let title_ren = title.clone();
    let id_sp2 = id.clone();
    let title_sp2 = title.clone();
    let id_po2 = id.clone();
    let title_po2 = title.clone();
    let id_del = id.clone();
    let title_del = title.clone();

    let entries: Vec<DropdownEntry> = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "rename",
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(13.0, t.fg_secondary)),
            move |_s: &mut State, tx: &mut Tx| {
                let dk = format!("wb/list/rename/{id_ren}");
                set_draft(&dk, title_ren.clone());
                with_chrome_mut(|c| c.list_renaming_id = Some(id_ren.clone()));
                tx.focus(dk, true);
                tx.instant();
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "split",
            "Open in split",
            DropdownMenuItemProps::default().icon(icons::columns_2(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                open_whiteboard_tile(s, "", &id_sp2, Some(&title_sp2), None, tx);
                tx.instant();
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "popout",
            "Open in new window",
            DropdownMenuItemProps::default().icon(icons::external_link(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                let tid = open_whiteboard_tile(s, "", &id_po2, Some(&title_po2), None, tx);
                open_popout(s, PopoutTarget::Tile(tid), tx);
                tx.instant();
            },
        )),
        DropdownEntry::Separator,
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "delete",
            "Delete",
            DropdownMenuItemProps::default()
                .variant(DropdownItemVariant::Destructive)
                .icon(icons::trash_2(13.0, t.danger)),
            move |s: &mut State, tx: &mut Tx| {
                delete_whiteboard(s, id_del.clone(), title_del.clone(), tx);
            },
        )),
    ];

    let more_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        more_trigger,
        entries,
        DropdownMenuProps::default()
            .side(rune::Side::Bottom)
            .side_offset(4.0)
            .wire_trigger_toggle(false),
    );

    let actions = row()
        .items_center()
        .gap(2.0)
        .group_opacity(if menu_open { 1.0 } else { 0.0 }, 1.0)
        .child(split_btn)
        .child(popout_btn)
        .child(more_menu);

    let mut card = row()
        .key(format!("wb/list/row/{id}"))
        .w_full()
        .min_h(54.0)
        .px(12.0)
        .py(8.0)
        .items_center()
        .gap(12.0)
        .radius(radius::MD)
        .border(1.0, t.border_subtle.alpha(0.65))
        .fill(t.bg_layer_1.alpha(0.65))
        .hover_fill(t.accent.alpha(0.35))
        .hover_group()
        .cursor(if renaming {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            el()
                .size(32.0, 32.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2)
                .center()
                .child(icons::presentation(16.0, t.fg_accent)),
        )
        .child(left_col)
        .child(actions);

    if !renaming {
        card = card
            .focusable(true)
            .press_on_return()
            .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                open_whiteboard_tile(s, "", &id_cmd, Some(&title_cmd), None, tx);
                tx.instant();
            })
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_open, &format!("/whiteboards/{id_open}"), tx);
            });
    }

    card
}

/// Frozen seam: Whiteboards index list view.
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let now = now_ms();
    let lens = active_lens(s);
    let (search_query, creating, list_error) = with_chrome(|c| {
        (
            c.list_search.clone(),
            c.list_creating,
            c.list_error.clone(),
        )
    });

    // Apply workspace lens filter + search filter, sorted newest updated_ms first
    let q_lower = search_query.trim().to_lowercase();
    let mut visible: Vec<&DocSummary> = s
        .whiteboard
        .list
        .iter()
        .filter(|d| {
            if let Some(allowed) = &lens.projects {
                match &d.project {
                    Some(p) => allowed.iter().any(|a| a == p),
                    None => false,
                }
            } else {
                true
            }
        })
        .filter(|d| {
            if q_lower.is_empty() {
                true
            } else {
                d.title.to_lowercase().contains(&q_lower)
                    || d.project
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(&q_lower))
            }
        })
        .collect();
    visible.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));

    let needs_load = !s.whiteboard.list_loaded && !s.whiteboard.list_loading;

    let mut root = col()
        .key("wb/list/root")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .on_layout_tx(move |s: &mut State, _rect: [f32; 4], tx: &mut Tx| {
            if needs_load {
                store::ensure_list_loaded(s);
                if !s.whiteboard.list_loading && !s.whiteboard.list_loaded {
                    refresh_list(s, tx);
                }
            }
        });

    if let Some(band) = origin_back_band(s, cx, host) {
        root = root.child(band);
    }

    // Header row: title + count + search + New whiteboard button
    let host_new = host.clone();
    let new_btn = button(
        cx,
        if creating {
            "Creating…"
        } else {
            "+ New whiteboard"
        },
        ButtonVariant::Default,
        ButtonSize::Sm,
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        create_whiteboard(s, host_new.clone(), tx);
    });

    let search_key = "wb/list/search".to_string();
    let search_box = row()
        .w(240.0)
        .items_center()
        .gap(6.0)
        .child(icons::search(14.0, t.fg_tertiary))
        .child(
            col().grow(1.0).min_w(0.0).child(editable_field(
                cx,
                search_key.clone(),
                &search_query,
                "Search whiteboards…",
                false,
                true,
                Some(Rc::new(|_s: &mut State, val: String, tx: &mut Tx| {
                    with_chrome_mut(|c| c.list_search = val);
                    tx.instant();
                })),
                None,
                Some(Rc::new(|_s: &mut State, tx: &mut Tx| {
                    set_draft("wb/list/search", "");
                    with_chrome_mut(|c| c.list_search.clear());
                    tx.instant();
                })),
            )),
        );

    let header = row()
        .w_full()
        .items_center()
        .gap(12.0)
        .pb(12.0)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .grow(1.0)
                .min_w(0.0)
                .child(icons::presentation(18.0, t.fg_accent))
                .child(
                    text("Whiteboards")
                        .font(text_lg(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .single_line(),
                )
                .child(
                    el()
                        .px(7.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .child(
                            text(format!("{}", visible.len()))
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary)
                                .single_line(),
                        ),
                ),
        )
        .child(search_box)
        .child(new_btn);

    let mut body_col = col().w_full().max_w(820.0).gap(8.0).child(header);

    if let Some(err) = list_error {
        body_col = body_col.child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .px(12.0)
                .py(10.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .border(1.0, t.danger.alpha(0.35))
                .child(
                    text(format!("Could not load whiteboards: {err}"))
                        .font(text_sm(weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            refresh_list(s, tx);
                        },
                    ),
                ),
        );
    }

    if s.whiteboard.list_loading && !s.whiteboard.list_loaded {
        for idx in 0..4 {
            body_col = body_col.child(skeleton_row(cx, idx));
        }
    } else if visible.is_empty() && !q_lower.is_empty() {
        body_col = body_col.child(
            col()
                .w_full()
                .py(48.0)
                .center()
                .gap(10.0)
                .child(icons::search(22.0, t.fg_tertiary))
                .child(
                    text(format!("No whiteboards matching \"{}\"", search_query.trim()))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    button(cx, "Clear search", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                        |_s: &mut State, tx: &mut Tx| {
                            set_draft("wb/list/search", "");
                            with_chrome_mut(|c| c.list_search.clear());
                            tx.instant();
                        },
                    ),
                ),
        );
    } else if visible.is_empty() {
        let host_empty = host.clone();
        body_col = body_col.child(
            col()
                .w_full()
                .py(56.0)
                .center()
                .gap(12.0)
                .child(
                    el()
                        .size(44.0, 44.0)
                        .radius(radius::LG)
                        .fill(t.bg_layer_2)
                        .center()
                        .child(icons::presentation(22.0, t.fg_accent)),
                )
                .child(
                    text("No whiteboards yet")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(WHITEBOARD_BLURB)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_w(380.0)
                        .wrap(),
                )
                .child(
                    button(cx, "+ New whiteboard", ButtonVariant::Default, ButtonSize::Sm)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            create_whiteboard(s, host_empty.clone(), tx);
                        }),
                ),
        );
    } else {
        for doc in visible {
            body_col = body_col.child(board_row(s, cx, doc, host, now));
        }
    }

    let scroll_area = col()
        .key("wb/list/scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .px(24.0)
        .py(20.0)
        .scroll(ScrollSpec::default())
        .child(body_col);

    root.child(scroll_area)
}
