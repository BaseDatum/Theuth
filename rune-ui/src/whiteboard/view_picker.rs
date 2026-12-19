//! Embedded View Picker modal (`ViewPicker.tsx` + `view-card.ts`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/ViewPicker.tsx` and
//! `crates/desktop/ui/src/components/whiteboard/view-card.ts`.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::rc::Rc;

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::open::{normalize_view_path, view_title};
use crate::theme::{radius, text_base, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, DialogProps, button, dialog_with};

use super::model::CardKind;
use super::whiteboard_view::{
    ViewPickerStep, editable_field, get_draft, set_draft, spawn_card, with_chrome, with_chrome_mut,
};

struct CatalogView {
    label: &'static str,
    path: &'static str,
    description: &'static str,
}

const VIEW_CATALOG: &[CatalogView] = &[
    CatalogView {
        label: "Task board",
        path: "/tasks",
        description: "Kanban & task list",
    },
    CatalogView {
        label: "Agents",
        path: "/agents",
        description: "Roster & desk activity",
    },
    CatalogView {
        label: "Notes",
        path: "/notes",
        description: "Collaborative notes index",
    },
    CatalogView {
        label: "Decks",
        path: "/decks",
        description: "Live dashboard decks",
    },
    CatalogView {
        label: "Knowledge",
        path: "/knowledge",
        description: "Concept graph & briefs",
    },
    CatalogView {
        label: "Notebooks",
        path: "/notebooks",
        description: "Source notebooks",
    },
    CatalogView {
        label: "Terminals",
        path: "/terminals",
        description: "Live PTY sessions",
    },
    CatalogView {
        label: "Meetings",
        path: "/meetings",
        description: "Transcripts & notes",
    },
    CatalogView {
        label: "Tools & MCP",
        path: "/tools",
        description: "Connected MCP servers",
    },
    CatalogView {
        label: "Skills",
        path: "/skills",
        description: "Reusable agent skills",
    },
    CatalogView {
        label: "Library",
        path: "/library",
        description: "All library surfaces",
    },
];

/// Validate a custom view path (rejects recursive `/whiteboards/...` and `/c/...` chat routes).
fn validate_view_path(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a route path starting with /");
    }
    let norm = normalize_view_path(trimmed);
    if norm == "/whiteboards" || norm.starts_with("/whiteboards/") {
        return Err("Cannot embed a whiteboard inside a whiteboard");
    }
    if norm == "/c" || norm.starts_with("/c/") {
        return Err("Chat sessions cannot be embedded as view cards");
    }
    Ok(norm)
}

fn place_view_card(s: &mut State, doc_id: &str, path: String, custom_title: Option<String>, tx: &mut Tx) {
    let title = custom_title.unwrap_or_else(|| view_title(&path));
    spawn_card(
        s,
        doc_id,
        CardKind::View {
            path,
            tile_kind: None,
        },
        title,
        "",
        480.0,
        340.0,
        None,
        tx,
    );
    if let Some(o) = s.whiteboard.open.get_mut(doc_id) {
        o.view_picker_open = false;
    }
    with_chrome_mut(|c| c.view_step = ViewPickerStep::Views);
    tx.instant();
}

/// Frozen seam: View picker modal (returns `None` when `view_picker_open` is false).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ob = s.whiteboard.open.get(doc_id)?;
    if !ob.view_picker_open {
        return None;
    }

    let t = tok(cx);
    let step = with_chrome(|c| c.view_step);

    let content = match step {
        ViewPickerStep::Views => {
            let mut list = col().w_full().gap(4.0);

            // Task graph (opens Project sub-step)
            list = list.child(
                row()
                    .key(format!("wb/{doc_id}/vp/task-graph"))
                    .role("button")
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .items_center()
                    .gap(10.0)
                    .radius(radius::MD)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(|_s: &mut State, tx: &mut Tx| {
                        with_chrome_mut(|c| c.view_step = ViewPickerStep::Project);
                        tx.instant();
                    })
                    .child(icons::git_compare(15.0, t.wb_violet))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                text("Task graph")
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .single_line(),
                            )
                            .child(
                                text("Dependency graph by project")
                                    .font(text_xs(weight::NORMAL))
                                    .color(t.fg_tertiary)
                                    .single_line(),
                            ),
                    )
                    .child(icons::chevron_right(14.0, t.fg_tertiary)),
            );

            for item in VIEW_CATALOG {
                let d_pick = doc_id.to_string();
                let path_s = item.path.to_string();
                let lbl_s = item.label.to_string();
                list = list.child(
                    row()
                        .key(format!("wb/{doc_id}/vp/cat/{}", item.path))
                        .role("button")
                        .w_full()
                        .px(10.0)
                        .py(7.0)
                        .items_center()
                        .gap(10.0)
                        .radius(radius::MD)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.accent.alpha(0.6))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            place_view_card(s, &d_pick, path_s.clone(), Some(lbl_s.clone()), tx);
                        })
                        .child(icons::layout_dashboard(14.0, t.fg_secondary))
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    text(item.label)
                                        .font(text_sm(weight::MEDIUM))
                                        .color(t.fg_primary)
                                        .single_line(),
                                )
                                .child(
                                    text(item.description)
                                        .font(text_xs(weight::NORMAL))
                                        .color(t.fg_tertiary)
                                        .single_line(),
                                ),
                        ),
                );
            }

            // Other custom path…
            list = list.child(
                row()
                    .key(format!("wb/{doc_id}/vp/other"))
                    .role("button")
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .items_center()
                    .gap(10.0)
                    .radius(radius::MD)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(|_s: &mut State, tx: &mut Tx| {
                        with_chrome_mut(|c| c.view_step = ViewPickerStep::Path);
                        tx.instant();
                    })
                    .child(icons::sliders_horizontal(14.0, t.fg_secondary))
                    .child(
                        text("Other path…")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .single_line(),
                    )
                    .child(icons::chevron_right(14.0, t.fg_tertiary)),
            );

            col()
                .w_full()
                .gap(10.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .child(icons::layout_dashboard(16.0, t.wb_blue))
                        .child(
                            text("Add live view")
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    col()
                        .key(format!("wb/{doc_id}/vp/scroll"))
                        .w_full()
                        .max_h(340.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .child(list),
                )
        }

        ViewPickerStep::Project => {
            // Collect distinct project names across whiteboards, sessions, and cached tasks
            let mut projects: BTreeSet<String> = BTreeSet::new();
            for wb in &s.whiteboard.list {
                if let Some(p) = &wb.project
                    && !p.trim().is_empty()
                {
                    projects.insert(p.trim().to_string());
                }
            }
            for sess in &s.sidebar.store.sessions {
                if let Some(p) = &sess.project
                    && !p.trim().is_empty()
                {
                    projects.insert(p.trim().to_string());
                }
            }
            with_chrome(|c| {
                for tk in &c.tasks {
                    if let Some(p) = &tk.project
                        && !p.trim().is_empty()
                    {
                        projects.insert(p.trim().to_string());
                    }
                }
            });

            let d_all = doc_id.to_string();
            let mut list = col().w_full().gap(4.0).child(
                row()
                    .key(format!("wb/{doc_id}/vp/proj/all"))
                    .role("button")
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::MD)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.6))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        place_view_card(
                            s,
                            &d_all,
                            "/tasks/graph".to_string(),
                            Some("Task graph".to_string()),
                            tx,
                        );
                    })
                    .child(icons::git_compare(14.0, t.wb_violet))
                    .child(
                        text("All projects")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            );

            for proj in projects {
                let d_p = doc_id.to_string();
                let p_name = proj.clone();
                list = list.child(
                    row()
                        .key(format!("wb/{doc_id}/vp/proj/{proj}"))
                        .role("button")
                        .w_full()
                        .px(10.0)
                        .py(7.0)
                        .items_center()
                        .gap(8.0)
                        .radius(radius::MD)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.accent.alpha(0.6))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            place_view_card(
                                s,
                                &d_p,
                                format!("/tasks/graph?project={p_name}"),
                                Some(format!("Task graph — {p_name}")),
                                tx,
                            );
                        })
                        .child(icons::folder(14.0, t.fg_secondary))
                        .child(
                            text(proj)
                                .font(text_sm(weight::NORMAL))
                                .color(t.fg_primary)
                                .single_line()
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            }

            col()
                .w_full()
                .gap(10.0)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(
                            el()
                                .key(format!("wb/{doc_id}/vp/proj/back"))
                                .role("button")
                                .label("Back")
                                .size(26.0, 26.0)
                                .radius(radius::SM)
                                .center()
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Pointer)
                                .hover_fill(t.accent.alpha(0.55))
                                .on_press(|_s: &mut State, tx: &mut Tx| {
                                    with_chrome_mut(|c| c.view_step = ViewPickerStep::Views);
                                    tx.instant();
                                })
                                .child(icons::arrow_left(14.0, t.fg_secondary)),
                        )
                        .child(
                            text("Task graph project")
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    col()
                        .key(format!("wb/{doc_id}/vp/proj/scroll"))
                        .w_full()
                        .max_h(300.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .child(list),
                )
        }

        ViewPickerStep::Path => {
            let dk = format!("wb/{doc_id}/vp/custom-path");
            let val = get_draft(&dk);
            let validation = if val.trim().is_empty() {
                None
            } else {
                validate_view_path(&val).err()
            };
            let d_sub = doc_id.to_string();
            let d_ok = doc_id.to_string();
            let dk_ok = dk.clone();
            let dk_sub = dk.clone();

            let mut box_col = col()
                .w_full()
                .gap(10.0)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(
                            el()
                                .key(format!("wb/{doc_id}/vp/path/back"))
                                .role("button")
                                .label("Back")
                                .size(26.0, 26.0)
                                .radius(radius::SM)
                                .center()
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Pointer)
                                .hover_fill(t.accent.alpha(0.55))
                                .on_press(|_s: &mut State, tx: &mut Tx| {
                                    with_chrome_mut(|c| c.view_step = ViewPickerStep::Views);
                                    tx.instant();
                                })
                                .child(icons::arrow_left(14.0, t.fg_secondary)),
                        )
                        .child(
                            text("Embed custom route")
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary),
                        ),
                )
                .child(editable_field(
                    cx,
                    dk,
                    &val,
                    "/tasks, /knowledge, /decks/…",
                    false,
                    false,
                    None,
                    Some(Rc::new(move |s: &mut State, raw: String, tx: &mut Tx| {
                        if let Ok(norm) = validate_view_path(&raw) {
                            set_draft(&dk_sub, "");
                            place_view_card(s, &d_sub, norm, None, tx);
                        }
                    })),
                    None,
                ));

            if let Some(err) = validation {
                box_col = box_col.child(
                    text(err)
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }

            let valid = validate_view_path(&val).is_ok();
            let mut add_btn = button(cx, "Embed view", ButtonVariant::Default, ButtonSize::Sm);
            if valid {
                add_btn = add_btn.on_press(move |s: &mut State, tx: &mut Tx| {
                    let raw = get_draft(&dk_ok);
                    if let Ok(norm) = validate_view_path(&raw) {
                        set_draft(&dk_ok, "");
                        place_view_card(s, &d_ok, norm, None, tx);
                    }
                });
            } else {
                add_btn = add_btn.opacity(0.45);
            }

            box_col.child(row().w_full().justify_end().child(add_btn))
        }
    };

    let d_close = doc_id.to_string();
    Some(dialog_with(
        cx,
        format!("wb/{doc_id}/view-picker"),
        true,
        content,
        DialogProps::default()
            .max_width(380.0)
            .padding(18.0)
            .on_close(move |s: &mut State, tx: &mut Tx| {
                if let Some(o) = s.whiteboard.open.get_mut(&d_close) {
                    o.view_picker_open = false;
                }
                with_chrome_mut(|c| c.view_step = ViewPickerStep::Views);
                tx.instant();
            }),
    ))
}
