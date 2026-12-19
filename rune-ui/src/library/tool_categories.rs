//! Tool categories management panel (`ToolCategories.tsx` + `lib/tool-categories.ts`).
//! Owned by lane `library-tools`.

use std::collections::BTreeMap;

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::tools::{self, HideOp, NoticeTone};
use crate::theme::{text_px, text_sm, text_sm_mono, tok, weight};
use crate::ui::{
    BadgeProps, BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant,
    DialogFooterProps, DialogProps, InputProps, SwitchProps, badge_with, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with, input_with,
    switch_with,
};
use crate::wire::methods;
use crate::wire::types::ToolCategoryInfo;

/// The `set_mcp_hidden` entry naming a high-level tool category (`tcat:<id>`).
pub fn tool_category_key(id: &str) -> String {
    format!("tcat:{id}")
}

/// Whether a category is hidden in a live chat or in the not-yet-created chat's draft
/// (`effectiveCategoryHidden` in `lib/tool-categories.ts`).
pub fn effective_category_hidden(
    cat: &ToolCategoryInfo,
    session: &str,
    draft_hidden: &BTreeMap<String, bool>,
) -> bool {
    if !session.is_empty() {
        return cat.hidden;
    }
    draft_hidden
        .get(&tool_category_key(&cat.id))
        .copied()
        .unwrap_or(!cat.default_enabled)
}

fn submit_create_category(s: &mut State, session: Option<String>) {
    let label = s.library.tools.cat_create_label.text().trim().to_string();
    if label.is_empty() || s.library.tools.categories_busy {
        return;
    }
    let desc_raw = s.library.tools.cat_create_desc.text().trim().to_string();
    let desc = if desc_raw.is_empty() {
        None
    } else {
        Some(desc_raw)
    };
    s.library.tools.categories_busy = true;
    s.rpc.call::<methods::UpsertToolCategory>(
        (None, label, desc),
        move |s, res, _tx| {
            s.library.tools.categories_busy = false;
            match res {
                Ok(_created) => {
                    s.library.tools.cat_create_label.clear();
                    s.library.tools.cat_create_desc.clear();
                    tools::refresh_assigned_views(s, session);
                }
                Err(err) => {
                    tools::set_notice(s, NoticeTone::Error, err.message);
                }
            }
        },
    );
}

fn submit_edit_category(s: &mut State, id: String, session: Option<String>) {
    let label = s.library.tools.cat_edit_label.text().trim().to_string();
    if label.is_empty() || s.library.tools.categories_busy {
        return;
    }
    let desc_raw = s.library.tools.cat_edit_desc.text().trim().to_string();
    let desc = if desc_raw.is_empty() {
        None
    } else {
        Some(desc_raw)
    };
    s.library.tools.categories_busy = true;
    s.rpc.call::<methods::UpsertToolCategory>(
        (Some(id), label, desc),
        move |s, res, _tx| {
            s.library.tools.categories_busy = false;
            match res {
                Ok(_saved) => {
                    s.library.tools.cat_edit_id = None;
                    tools::refresh_assigned_views(s, session);
                }
                Err(err) => {
                    tools::set_notice(s, NoticeTone::Error, err.message);
                }
            }
        },
    );
}

fn confirm_delete_category(s: &mut State, id: String, session: Option<String>) {
    s.library.tools.cat_confirm_delete = None;
    s.library.tools.categories_busy = true;
    s.rpc.call::<methods::DeleteToolCategory>(
        (id,),
        move |s, res, _tx| {
            s.library.tools.categories_busy = false;
            match res {
                Ok(()) => {
                    tools::refresh_assigned_views(s, session);
                }
                Err(err) => {
                    tools::set_notice(s, NoticeTone::Error, err.message);
                }
            }
        },
    );
}

/// Frozen public entry point (`ToolCategories.tsx`), scoped to `ToolsState::active_session`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let sess = s.library.tools.active_session.clone();
    view_for_session(s, cx, sess.as_deref())
}

/// Render the `ToolCategories` panel for an explicit `session` (`None` = harness-wide,
/// `Some("")` = draft chat, `Some(id)` = live chat).
pub fn view_for_session(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let narrow = cx.window_width() < 640.0;

    let disabled_ids: Vec<String> = ts
        .categories
        .iter()
        .filter(|c| !c.default_enabled)
        .map(|c| c.id.clone())
        .collect();

    let query = ts.query.trim().to_lowercase();
    let filtered: Vec<&ToolCategoryInfo> = if query.is_empty() {
        ts.categories.iter().collect()
    } else {
        ts.categories
            .iter()
            .filter(|c| {
                c.label.to_lowercase().contains(&query)
                    || c.id.to_lowercase().contains(&query)
                    || c.description.to_lowercase().contains(&query)
                    || c.mcp_servers
                        .iter()
                        .any(|m| m.to_lowercase().contains(&query))
                    || c.builtin_tools
                        .iter()
                        .any(|b| b.to_lowercase().contains(&query))
            })
            .collect()
    };

    let mut root = col()
        .key("library/tools/categories")
        .w_full()
        .gap(4.0);

    // Section heading.
    root = root.child(
        row()
            .key("library/tools/categories/heading")
            .w_full()
            .items_center()
            .pb(6.0)
            .child(
                text("Tool categories")
                    .font(text_px(15.0, 22.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            ),
    );

    // Create category inline form (`border-b border-border-subtle pb-4`).
    let sess_submit_1 = session.map(str::to_string);
    let sess_submit_2 = session.map(str::to_string);
    let sess_submit_btn = session.map(str::to_string);
    let create_label_nonempty = !ts.cat_create_label.text().trim().is_empty();

    let label_input = input_with(
        cx,
        "library/tools/categories/create-label",
        &ts.cat_create_label,
        InputProps::default()
            .placeholder("Category label")
            .disabled(ts.categories_busy)
            .a11y_label("New category label"),
    )
    .grow(1.0)
    .min_w(0.0)
    .on_edit(|s: &mut State| &mut s.library.tools.cat_create_label)
    .on_submit(move |s: &mut State, _tx: &mut Tx| {
        submit_create_category(s, sess_submit_1.clone());
    });

    let desc_input = input_with(
        cx,
        "library/tools/categories/create-desc",
        &ts.cat_create_desc,
        InputProps::default()
            .placeholder("Description (optional)")
            .disabled(ts.categories_busy)
            .a11y_label("New category description"),
    )
    .grow(1.5)
    .min_w(0.0)
    .on_edit(|s: &mut State| &mut s.library.tools.cat_create_desc)
    .on_submit(move |s: &mut State, _tx: &mut Tx| {
        submit_create_category(s, sess_submit_2.clone());
    });

    let create_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::plus(14.0, t.primary_foreground),
            text: "Create".to_string(),
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("library/tools/categories/create-btn")
            .has_svg(true)
            .disabled(!create_label_nonempty || ts.categories_busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        submit_create_category(s, sess_submit_btn.clone());
    });

    let create_form = if narrow {
        col()
            .key("library/tools/categories/create-form")
            .w_full()
            .gap(8.0)
            .pb(16.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(label_input)
            .child(desc_input)
            .child(row().justify_end().child(create_btn))
    } else {
        row()
            .key("library/tools/categories/create-form")
            .w_full()
            .items_center()
            .gap(8.0)
            .pb(16.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(label_input)
            .child(desc_input)
            .child(create_btn)
    };
    root = root.child(create_form);

    if ts.categories_loading && ts.categories.is_empty() {
        root = root.child(
            text("Loading…")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .py(12.0),
        );
    }

    if let Some(err) = ts.categories_error.as_deref() {
        root = root.child(
            text(err)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.destructive)
                .wrap()
                .py(8.0),
        );
    }

    if !ts.categories_loading && ts.categories_error.is_none() && ts.categories.is_empty() {
        root = root.child(
            text("No tool categories are available.")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else if !ts.categories.is_empty() && filtered.is_empty() {
        root = root.child(
            text(format!("No tool category matches \"{}\".", ts.query.trim()))
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else {
        let total = filtered.len();
        for (idx, cat) in filtered.into_iter().enumerate() {
            root = root.child(render_category_row(
                s,
                cx,
                cat,
                session,
                &disabled_ids,
                idx + 1 == total,
            ));
        }
    }

    // Delete confirmation modal (`AlertDialog` parity).
    if let Some((del_id, del_label)) = ts.cat_confirm_delete.clone() {
        let sess_del = session.map(str::to_string);
        let cancel_btn = button_with(
            cx,
            "Cancel",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key("library/tools/categories/delete-cancel"),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.library.tools.cat_confirm_delete = None;
        });

        let confirm_btn = button_with(
            cx,
            "Delete category",
            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                .key("library/tools/categories/delete-confirm")
                .disabled(ts.categories_busy),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            confirm_delete_category(s, del_id.clone(), sess_del.clone());
        });

        let modal_body = col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(
                    cx,
                    Some("library/tools/categories/delete-title"),
                    format!("Delete {del_label}?"),
                ),
                dialog_description(
                    cx,
                    Some("library/tools/categories/delete-desc"),
                    "Its MCP servers and built-in tool overrides become unassigned. This cannot be undone.",
                ),
            ]))
            .child(dialog_footer(
                cx,
                vec![cancel_btn, confirm_btn],
                DialogFooterProps::default(),
            ));

        root = root.child(dialog_with(
            cx,
            "library/tools/categories/delete-dialog",
            true,
            modal_body,
            DialogProps::default()
                .max_width(440.0)
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    s.library.tools.cat_confirm_delete = None;
                }),
        ));
    }

    root
}

fn render_category_row(
    s: &State,
    cx: &mut Cx<State>,
    c: &ToolCategoryInfo,
    session: Option<&str>,
    disabled_ids: &[String],
    is_last: bool,
) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let is_open = ts.expanded_tool_cats.contains(&c.id);
    let is_editing = c.custom && ts.cat_edit_id.as_deref() == Some(c.id.as_str());
    let narrow = cx.window_width() < 640.0;

    let mut chevron = icons::chevron_right(16.0, t.fg_tertiary)
        .mt(2.0)
        .shrink_by(0.0);
    if is_open {
        chevron = chevron.rotate(std::f32::consts::FRAC_PI_2);
    }

    let count_text = if !c.mcp_servers.is_empty() {
        format!("{} tools, {} MCP", c.builtin_count, c.mcp_servers.len())
    } else {
        format!("{} tools", c.builtin_count)
    };

    let mut title_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gaps(4.0, 8.0)
        .child(
            text(c.label.clone())
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .wrap(),
        )
        .child(
            text(count_text)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    if c.custom {
        title_row = title_row.child(badge_with(
            cx,
            "Custom",
            BadgeProps::new(BadgeVariant::Outline),
        ));
    }

    let mut title_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(title_row);

    if !c.description.is_empty() {
        title_col = title_col.child(
            text(c.description.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );
    }

    let toggle_id = c.id.clone();
    let header_btn = row()
        .key(format!("library/tools/categories/row/{}/trigger", c.id))
        .role("button")
        .label(c.label.clone())
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .fill(Color::TRANSPARENT)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if !s.library.tools.expanded_tool_cats.remove(&toggle_id) {
                s.library
                    .tools
                    .expanded_tool_cats
                    .insert(toggle_id.clone());
            }
        })
        .child(chevron)
        .child(title_col);

    // Controls row: "Default in new chats" switch, optional "This chat" checkbox, Edit/Delete for custom.
    let next_disabled_list: Vec<String> = if c.default_enabled {
        let mut next = disabled_ids.to_vec();
        if !next.iter().any(|x| x == &c.id) {
            next.push(c.id.clone());
        }
        next
    } else {
        disabled_ids
            .iter()
            .filter(|x| x.as_str() != c.id.as_str())
            .cloned()
            .collect()
    };
    let sess_def = session.map(str::to_string);
    let default_switch = switch_with(
        cx,
        format!("library/tools/categories/row/{}/default-switch", c.id),
        c.default_enabled,
        SwitchProps::default()
            .disabled(ts.categories_busy)
            .a11y_label(format!("Default {} in new chats", c.label)),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        if s.library.tools.categories_busy {
            return;
        }
        s.library.tools.categories_busy = true;
        let sess_cb = sess_def.clone();
        s.rpc.call::<methods::SetDefaultToolCategories>(
            (next_disabled_list.clone(),),
            move |s, res, _tx| {
                s.library.tools.categories_busy = false;
                match res {
                    Ok(()) => tools::refresh_categories(s, sess_cb),
                    Err(err) => tools::set_notice(s, NoticeTone::Error, err.message),
                }
            },
        );
    });

    let default_control = row()
        .items_center()
        .gap(8.0)
        .child(default_switch)
        .child(
            text("Default in new chats")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_secondary),
        );

    let mut controls = row()
        .key(format!("library/tools/categories/row/{}/controls", c.id))
        .mt(8.0)
        .ml(24.0)
        .flex_wrap()
        .items_center()
        .gaps(8.0, 16.0)
        .child(default_control);

    if let Some(sess_str) = session {
        let visible = !effective_category_hidden(c, sess_str, &ts.draft_hidden);
        let cat_key = tool_category_key(&c.id);
        let sess_owned = sess_str.to_string();
        let next_hidden = visible; // toggling visible -> hidden, or hidden -> visible

        let box_fill = if visible { t.primary } else { Color::TRANSPARENT };
        let box_border = if visible { t.primary } else { t.border };

        let mut checkbox = row()
            .key(format!("library/tools/categories/row/{}/this-chat", c.id))
            .role("checkbox")
            .label(format!("{} in this chat", c.label))
            .focusable(!ts.categories_busy)
            .focus_on_press()
            .press_on_return()
            .cursor(if ts.categories_busy {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .items_center()
            .gap(8.0)
            .child(
                el()
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .fill(box_fill)
                    .border(1.0, box_border)
                    .center()
                    .child(if visible {
                        icons::check(12.0, t.primary_foreground)
                    } else {
                        el().size(0.0, 0.0)
                    }),
            )
            .child(
                text("This chat")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_secondary),
            );

        if ts.categories_busy {
            checkbox = checkbox.opacity(0.5);
        } else {
            checkbox = checkbox.on_press(move |s: &mut State, _tx: &mut Tx| {
                tools::apply_mcp_hide(
                    s,
                    Some(sess_owned.clone()),
                    vec![HideOp {
                        names: vec![cat_key.clone()],
                        hidden: next_hidden,
                    }],
                    true,
                );
            });
        }
        controls = controls.child(checkbox);
    }

    if c.custom {
        let edit_id = c.id.clone();
        let edit_label = c.label.clone();
        let edit_desc = c.description.clone();
        let edit_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::pencil(14.0, t.fg_secondary),
                text: "Edit".to_string(),
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("library/tools/categories/row/{}/edit", c.id))
                .has_svg(true)
                .a11y_label(format!("Edit {}", c.label))
                .disabled(ts.categories_busy),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.library.tools.cat_edit_id = Some(edit_id.clone());
            s.library.tools.cat_edit_label.replace_text(&edit_label);
            s.library.tools.cat_edit_desc.replace_text(&edit_desc);
        });

        let del_id = c.id.clone();
        let del_label = c.label.clone();
        let del_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::trash_2(14.0, t.fg_secondary),
                text: "Delete".to_string(),
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("library/tools/categories/row/{}/delete", c.id))
                .has_svg(true)
                .a11y_label(format!("Delete {}", c.label))
                .disabled(ts.categories_busy),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.library.tools.cat_confirm_delete = Some((del_id.clone(), del_label.clone()));
        });

        controls = controls.child(row().items_center().gap(4.0).child(edit_btn).child(del_btn));
    }

    let mut container = col()
        .key(format!("library/tools/categories/row/{}", c.id))
        .w_full()
        .py(12.0)
        .child(header_btn)
        .child(controls);

    if !is_last {
        container = container.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }

    // Inline custom category edit form.
    if is_editing {
        let can_save = !ts.cat_edit_label.text().trim().is_empty() && !ts.categories_busy;
        let id_1 = c.id.clone();
        let id_2 = c.id.clone();
        let id_btn = c.id.clone();
        let sess_1 = session.map(str::to_string);
        let sess_2 = session.map(str::to_string);
        let sess_btn = session.map(str::to_string);

        let edit_label_input = input_with(
            cx,
            format!("library/tools/categories/row/{}/edit-label", c.id),
            &ts.cat_edit_label,
            InputProps::default()
                .disabled(ts.categories_busy)
                .a11y_label(format!("Edit {} label", c.label)),
        )
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.library.tools.cat_edit_label)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            submit_edit_category(s, id_1.clone(), sess_1.clone());
        });

        let edit_desc_input = input_with(
            cx,
            format!("library/tools/categories/row/{}/edit-desc", c.id),
            &ts.cat_edit_desc,
            InputProps::default()
                .placeholder("Description (optional)")
                .disabled(ts.categories_busy)
                .a11y_label(format!("Edit {} description", c.label)),
        )
        .grow(1.5)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.library.tools.cat_edit_desc)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            submit_edit_category(s, id_2.clone(), sess_2.clone());
        });

        let save_btn = button_with(
            cx,
            "Save",
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("library/tools/categories/row/{}/edit-save", c.id))
                .disabled(!can_save),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            submit_edit_category(s, id_btn.clone(), sess_btn.clone());
        });

        let cancel_btn = button_with(
            cx,
            "Cancel",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("library/tools/categories/row/{}/edit-cancel", c.id))
                .disabled(ts.categories_busy),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.library.tools.cat_edit_id = None;
        });

        let edit_form = if narrow {
            col()
                .key(format!("library/tools/categories/row/{}/edit-form", c.id))
                .mt(12.0)
                .ml(24.0)
                .gap(8.0)
                .child(edit_label_input)
                .child(edit_desc_input)
                .child(
                    row()
                        .justify_end()
                        .gap(8.0)
                        .child(save_btn)
                        .child(cancel_btn),
                )
        } else {
            row()
                .key(format!("library/tools/categories/row/{}/edit-form", c.id))
                .mt(12.0)
                .ml(24.0)
                .items_center()
                .gap(8.0)
                .child(edit_label_input)
                .child(edit_desc_input)
                .child(save_btn)
                .child(cancel_btn)
        };
        container = container.child(edit_form);
    }

    // Expanded details: assigned MCP servers + built-in tools.
    if is_open {
        let mut mcp_section = col().w_full().gap(4.0).child(
            text("MCP servers")
                .font(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_secondary),
        );

        if c.mcp_servers.is_empty() {
            mcp_section = mcp_section.child(
                text("No MCP servers assigned.")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        } else {
            for srv in &c.mcp_servers {
                let srv_unassign = srv.clone();
                let sess_unassign = session.map(str::to_string);
                let unassign_btn = button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: icons::x(12.0, t.fg_secondary),
                        text: "Unassign".to_string(),
                    },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!(
                            "library/tools/categories/row/{}/unassign/{}",
                            c.id, srv
                        ))
                        .has_svg(true)
                        .a11y_label(format!("Unassign {} from {}", srv, c.label))
                        .disabled(ts.categories_busy),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if s.library.tools.categories_busy {
                        return;
                    }
                    s.library.tools.categories_busy = true;
                    let sess_cb = sess_unassign.clone();
                    s.rpc.call::<methods::SetMcpCategory>(
                        (srv_unassign.clone(), None),
                        move |s, res, _tx| {
                            s.library.tools.categories_busy = false;
                            match res {
                                Ok(()) => tools::refresh_assigned_views(s, sess_cb),
                                Err(err) => tools::set_notice(s, NoticeTone::Error, err.message),
                            }
                        },
                    );
                });

                mcp_section = mcp_section.child(
                    row()
                        .key(format!("library/tools/categories/row/{}/mcp/{}", c.id, srv))
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .gap(8.0)
                        .child(
                            text(srv.clone())
                                .font(text_sm_mono(weight::NORMAL))
                                .color(t.fg_primary)
                                .grow(1.0)
                                .min_w(0.0)
                                .wrap(),
                        )
                        .child(unassign_btn),
                );
            }
        }

        let mut builtins_section = col().w_full().gap(4.0).child(
            text("Built-in tools")
                .font(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_secondary),
        );

        if c.builtin_tools.is_empty() {
            builtins_section = builtins_section.child(
                text("No built-in tools in this category.")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        } else {
            let mut list_row = row().w_full().min_w(0.0).flex_wrap().gaps(4.0, 12.0);
            for tool_name in &c.builtin_tools {
                list_row = list_row.child(
                    text(tool_name.clone())
                        .font(text_sm_mono(weight::NORMAL))
                        .color(t.fg_primary),
                );
            }
            builtins_section = builtins_section.child(list_row);
        }

        container = container.child(
            col()
                .key(format!("library/tools/categories/row/{}/content", c.id))
                .mt(12.0)
                .ml(24.0)
                .gap(12.0)
                .child(mcp_section)
                .child(builtins_section),
        );
    }

    container
}
