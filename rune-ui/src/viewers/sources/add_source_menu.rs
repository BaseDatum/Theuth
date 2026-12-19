//! Add Source dropdown menu and modal dialogs (File, URL, Meeting, Paste, Chat, Confluence, Jira).
//!
//! Ports `crates/desktop/ui/src/components/sources/AddSourceMenu.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

use rune::{Align, Cursor, Cx, El, FileDialogOptions, ScrollSpec, col, el, row, text};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::describe::format_at;
use crate::sidebar::session_tree::is_root_chat;
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item, dropdown_menu_with,
};
use crate::ui::input::{InputProps, input_with};
use crate::ui::textarea::{TextareaProps, textarea_scroll_box, textarea_with};
use crate::viewers::sources::origin::detect_url;
use crate::viewers::sources::{
    AddDialogKind, add_file_from_path, add_source, close_add_dialog, open_add_dialog,
};
use crate::wire::types::{McpRef, SourceAddArgs};

/// Render the `+ Add ▾` dropdown button and any active Add-Source modal dialog for `notebook_id`.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> Option<El> {
    let t = tok(cx);
    let menu_key = format!("sources/add-menu/{notebook_id}");
    let open = s.ui.is_open(&menu_key);
    let busy = s.viewers.sources.adding;

    let trigger = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::plus(13.0, t.fg_primary),
            text("Add")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
            icons::chevron_down(12.0, t.fg_tertiary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{menu_key}/trigger"))
            .disabled(busy)
            .has_svg(true)
            .a11y_label("Add source"),
    );

    let nb_file = notebook_id.to_owned();
    let nb_url = notebook_id.to_owned();
    let nb_mtg = notebook_id.to_owned();
    let nb_paste = notebook_id.to_owned();
    let nb_chat = notebook_id.to_owned();
    let nb_conf = notebook_id.to_owned();
    let nb_jira = notebook_id.to_owned();

    let entries = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "file",
            "File\u{2026}",
            DropdownMenuItemProps::default(),
            move |_s, tx| {
                let nb = nb_file.clone();
                let opts = FileDialogOptions {
                    title: "Add file source".into(),
                    ..Default::default()
                };
                tx.open_files(opts, move |s: &mut State, result, _tx| {
                    if let Ok(Some(paths)) = result {
                        for p in paths {
                            add_file_from_path(s, &nb, p);
                        }
                    }
                });
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "url",
            "URL",
            DropdownMenuItemProps::default(),
            move |s, tx| {
                open_add_dialog(s, &nb_url, AddDialogKind::Url);
                tx.focus("sources/add-url-input", false);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "meeting",
            "Meeting\u{2026}",
            DropdownMenuItemProps::default(),
            move |s, _tx| {
                open_add_dialog(s, &nb_mtg, AddDialogKind::Meeting);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "paste",
            "Paste",
            DropdownMenuItemProps::default(),
            move |s, tx| {
                open_add_dialog(s, &nb_paste, AddDialogKind::Paste);
                tx.focus("sources/add-paste-body", false);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "chat",
            "Chat\u{2026}",
            DropdownMenuItemProps::default(),
            move |s, _tx| {
                open_add_dialog(s, &nb_chat, AddDialogKind::Chat);
            },
        )),
        DropdownEntry::Separator,
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "confluence",
            "Confluence",
            DropdownMenuItemProps::default(),
            move |s, tx| {
                open_add_dialog(s, &nb_conf, AddDialogKind::Confluence);
                tx.focus("sources/add-mcp-input", false);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "jira",
            "Jira",
            DropdownMenuItemProps::default(),
            move |s, tx| {
                open_add_dialog(s, &nb_jira, AddDialogKind::Jira);
                tx.focus("sources/add-mcp-input", false);
            },
        )),
    ];

    let menu = dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .align(Align::End)
            .min_width(168.0)
            .a11y_label("Add source menu"),
    );

    let dialog_el = match &s.viewers.sources.add_dialog {
        Some((dlg_nb, kind)) if dlg_nb == notebook_id => match kind {
            AddDialogKind::Url => view_url_dialog(s, cx, notebook_id),
            AddDialogKind::Paste => view_paste_dialog(s, cx, notebook_id),
            AddDialogKind::Confluence => view_mcp_dialog(s, cx, notebook_id, true),
            AddDialogKind::Jira => view_mcp_dialog(s, cx, notebook_id, false),
            AddDialogKind::Meeting => view_meeting_dialog(s, cx, notebook_id),
            AddDialogKind::Chat => view_chat_dialog(s, cx, notebook_id),
        },
        _ => el().key(format!("sources/add-dlg-none/{notebook_id}")).size(0.0, 0.0),
    };

    Some(
        row()
            .key(format!("sources/add-wrap/{notebook_id}"))
            .items_center()
            .child(menu)
            .child(dialog_el),
    )
}

fn submit_url(s: &mut State, notebook_id: &str) {
    let raw = s.viewers.sources.url_input.text.trim().to_string();
    if raw.is_empty() || s.viewers.sources.adding {
        return;
    }
    let is_yt = detect_url(&raw) == "youtube";
    let lead = if is_yt {
        "Adding YouTube video\u{2026}"
    } else {
        "Adding web page\u{2026}"
    };
    let as_kind = if is_yt { "YouTube" } else { "web page" };
    let args = SourceAddArgs {
        notebook: notebook_id.to_owned(),
        url: Some(raw),
        ..Default::default()
    };
    close_add_dialog(s);
    add_source(s, notebook_id, args, lead, as_kind);
}

fn view_url_dialog(s: &State, cx: &Cx<State>, notebook_id: &str) -> El {
    let can_submit = !s.viewers.sources.url_input.text.trim().is_empty() && !s.viewers.sources.adding;
    let nb_sub = notebook_id.to_owned();
    let nb_btn = notebook_id.to_owned();

    let url_field = input_with(
        cx,
        "sources/add-url-input",
        &s.viewers.sources.url_input,
        InputProps::default()
            .placeholder("https://\u{2026}")
            .autofocus(true)
            .a11y_label("URL"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.sources.url_input)
    .on_submit(move |s: &mut State, _tx| {
        submit_url(s, &nb_sub);
    });

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).key("sources/url-cancel"),
    )
    .on_press(|s: &mut State, _tx| close_add_dialog(s));

    let add_btn = button_with(
        cx,
        "Add",
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("sources/url-submit")
            .disabled(!can_submit)
            .default_button(true),
    )
    .on_press(move |s: &mut State, _tx| submit_url(s, &nb_btn));

    let content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("sources/url-title"), "Add a URL"),
            dialog_description(
                cx,
                Some("sources/url-desc"),
                "A web page, or a YouTube link (its transcript is fetched).",
            ),
        ]))
        .child(url_field)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, add_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "sources/add-url-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .title_key("sources/url-title")
            .description_key("sources/url-desc")
            .on_close(|s, _tx| close_add_dialog(s)),
    )
}

fn submit_paste(s: &mut State, notebook_id: &str) {
    let body = s.viewers.sources.paste_body_input.text.trim().to_string();
    if body.is_empty() || s.viewers.sources.adding {
        return;
    }
    let title_raw = s.viewers.sources.paste_title_input.text.trim().to_string();
    let title = if title_raw.is_empty() {
        None
    } else {
        Some(title_raw)
    };
    let args = SourceAddArgs {
        notebook: notebook_id.to_owned(),
        text: Some(body),
        title,
        ..Default::default()
    };
    close_add_dialog(s);
    add_source(s, notebook_id, args, "Adding pasted text\u{2026}", "pasted text");
}

fn view_paste_dialog(s: &State, cx: &Cx<State>, notebook_id: &str) -> El {
    let can_submit =
        !s.viewers.sources.paste_body_input.text.trim().is_empty() && !s.viewers.sources.adding;
    let nb_btn = notebook_id.to_owned();
    let nb_sub = notebook_id.to_owned();

    let title_field = input_with(
        cx,
        "sources/add-paste-title",
        &s.viewers.sources.paste_title_input,
        InputProps::default()
            .placeholder("Title (optional)")
            .a11y_label("Title (optional)"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.sources.paste_title_input);

    let ta_props = TextareaProps::default()
        .placeholder("Paste here")
        .min_height(200.0)
        .max_height(320.0)
        .return_inserts_newline(true)
        .autofocus(true)
        .a11y_label("Pasted text");

    let body_input = textarea_with(
        cx,
        "sources/add-paste-body",
        &s.viewers.sources.paste_body_input,
        ta_props.clone(),
    )
    .on_edit(|s: &mut State| &mut s.viewers.sources.paste_body_input)
    .on_submit(move |s: &mut State, _tx| submit_paste(s, &nb_sub));

    let body_box = textarea_scroll_box(cx, "sources/add-paste-body-scroll", body_input, &ta_props);

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).key("sources/paste-cancel"),
    )
    .on_press(|s: &mut State, _tx| close_add_dialog(s));

    let add_btn = button_with(
        cx,
        "Add",
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("sources/paste-submit")
            .disabled(!can_submit)
            .default_button(true),
    )
    .on_press(move |s: &mut State, _tx| submit_paste(s, &nb_btn));

    let content = col()
        .w_full()
        .gap(12.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("sources/paste-title"), "Paste text"),
            dialog_description(
                cx,
                Some("sources/paste-desc"),
                "Kept as a source; the title is optional.",
            ),
        ]))
        .child(title_field)
        .child(body_box)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, add_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "sources/add-paste-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .title_key("sources/paste-title")
            .description_key("sources/paste-desc")
            .on_close(|s, _tx| close_add_dialog(s)),
    )
}

fn submit_mcp(s: &mut State, notebook_id: &str, is_confluence: bool) {
    let val = s.viewers.sources.mcp_input.text.trim().to_string();
    if val.is_empty() || s.viewers.sources.adding {
        return;
    }
    let (server, tool, lead, as_kind) = if is_confluence {
        (
            "confluence",
            "get_page",
            "Adding Confluence page\u{2026}",
            "Confluence page",
        )
    } else {
        ("jira", "get_issue", "Adding Jira issue\u{2026}", "Jira issue")
    };
    let args = SourceAddArgs {
        notebook: notebook_id.to_owned(),
        mcp: Some(McpRef {
            server: server.to_string(),
            tool: tool.to_string(),
            args: serde_json::json!({ "id": val }),
        }),
        ..Default::default()
    };
    close_add_dialog(s);
    add_source(s, notebook_id, args, lead, as_kind);
}

fn view_mcp_dialog(s: &State, cx: &Cx<State>, notebook_id: &str, is_confluence: bool) -> El {
    let can_submit = !s.viewers.sources.mcp_input.text.trim().is_empty() && !s.viewers.sources.adding;
    let (title_text, desc_text, placeholder) = if is_confluence {
        (
            "Add a Confluence page",
            "Fetched via the Confluence MCP server.",
            "Page URL or id",
        )
    } else {
        (
            "Add a Jira issue",
            "Fetched via the Jira MCP server.",
            "DR-412",
        )
    };

    let nb_sub = notebook_id.to_owned();
    let nb_btn = notebook_id.to_owned();
    let field = input_with(
        cx,
        "sources/add-mcp-input",
        &s.viewers.sources.mcp_input,
        InputProps::default()
            .placeholder(placeholder)
            .autofocus(true)
            .a11y_label(placeholder),
    )
    .on_edit(|s: &mut State| &mut s.viewers.sources.mcp_input)
    .on_submit(move |s: &mut State, _tx| submit_mcp(s, &nb_sub, is_confluence));

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).key("sources/mcp-cancel"),
    )
    .on_press(|s: &mut State, _tx| close_add_dialog(s));

    let add_btn = button_with(
        cx,
        "Add",
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("sources/mcp-submit")
            .disabled(!can_submit)
            .default_button(true),
    )
    .on_press(move |s: &mut State, _tx| submit_mcp(s, &nb_btn, is_confluence));

    let content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("sources/mcp-title"), title_text),
            dialog_description(cx, Some("sources/mcp-desc"), desc_text),
        ]))
        .child(field)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, add_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        if is_confluence {
            "sources/add-confluence-dialog"
        } else {
            "sources/add-jira-dialog"
        },
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .title_key("sources/mcp-title")
            .description_key("sources/mcp-desc")
            .on_close(|s, _tx| close_add_dialog(s)),
    )
}

fn view_meeting_dialog(s: &State, cx: &Cx<State>, notebook_id: &str) -> El {
    let t = tok(cx);
    let now = now_ms();

    let body = match &s.viewers.sources.meetings {
        None => el().py(16.0).child(
            text("Loading\u{2026}")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        ),
        Some(list) if list.is_empty() => el().py(16.0).child(
            text("Nothing to add.")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        ),
        Some(list) => {
            let mut items_col = col()
                .w_full()
                .min_w(0.0)
                .max_h(320.0)
                .scroll(ScrollSpec::default())
                .gap(2.0);
            for m in list {
                let row_title = m
                    .title
                    .as_deref()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or(&m.process_name)
                    .to_string();
                let when = format_at(&m.started_at, now);
                let mid = m.id.clone();
                let nb = notebook_id.to_owned();
                let picked_title = row_title.clone();

                let item_row = row()
                    .key(format!("sources/pick-mtg/{mid}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(radius::SM)
                    .hover_fill(t.bg_layer_1)
                    .press_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .role("button")
                    .label(format!("Add meeting {row_title}"))
                    .on_press(move |s: &mut State, _tx| {
                        let args = SourceAddArgs {
                            notebook: nb.clone(),
                            meeting: Some(mid.clone()),
                            title: Some(picked_title.clone()),
                            ..Default::default()
                        };
                        close_add_dialog(s);
                        add_source(s, &nb, args, "Adding meeting\u{2026}", "meeting");
                    })
                    .child(
                        text(&row_title)
                            .text_style(text_sm(weight::NORMAL))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(when)
                            .text_style(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    );
                items_col = items_col.child(item_row);
            }
            items_col
        }
    };

    let content = col()
        .w_full()
        .gap(12.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("sources/mtg-title"), "Add a meeting"),
            dialog_description(
                cx,
                Some("sources/mtg-desc"),
                "Its transcript and summary become one source.",
            ),
        ]))
        .child(body);

    dialog_with(
        cx,
        "sources/add-meeting-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .title_key("sources/mtg-title")
            .description_key("sources/mtg-desc")
            .on_close(|s, _tx| close_add_dialog(s)),
    )
}

fn view_chat_dialog(s: &State, cx: &Cx<State>, notebook_id: &str) -> El {
    let t = tok(cx);
    let now = now_ms();

    let body = match &s.viewers.sources.sessions {
        None => el().py(16.0).child(
            text("Loading\u{2026}")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        ),
        Some(all) => {
            let mut roots: Vec<_> = all
                .iter()
                .filter(|sess| sess.desk.is_none() && is_root_chat(sess, all))
                .collect();
            roots.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            roots.truncate(50);

            if roots.is_empty() {
                el().py(16.0).child(
                    text("Nothing to add.")
                        .text_style(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
            } else {
                let mut items_col = col()
                    .w_full()
                    .min_w(0.0)
                    .max_h(320.0)
                    .scroll(ScrollSpec::default())
                    .gap(2.0);
                for sess in roots {
                    let row_title = if sess.title.trim().is_empty() {
                        "Untitled chat".to_string()
                    } else {
                        sess.title.clone()
                    };
                    let when = format_at(&sess.updated_at, now);
                    let sid = sess.id.clone();
                    let nb = notebook_id.to_owned();
                    let picked_title = row_title.clone();

                    let item_row = row()
                        .key(format!("sources/pick-chat/{sid}"))
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(radius::SM)
                        .hover_fill(t.bg_layer_1)
                        .press_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .role("button")
                        .label(format!("Add chat {row_title}"))
                        .on_press(move |s: &mut State, _tx| {
                            let args = SourceAddArgs {
                                notebook: nb.clone(),
                                session: Some(sid.clone()),
                                title: Some(picked_title.clone()),
                                ..Default::default()
                            };
                            close_add_dialog(s);
                            add_source(s, &nb, args, "Adding chat\u{2026}", "chat");
                        })
                        .child(
                            text(&row_title)
                                .text_style(text_sm(weight::NORMAL))
                                .color(t.fg_primary)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(when)
                                .text_style(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary),
                        );
                    items_col = items_col.child(item_row);
                }
                items_col
            }
        }
    };

    let content = col()
        .w_full()
        .gap(12.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("sources/chat-title"), "Add a past chat"),
            dialog_description(
                cx,
                Some("sources/chat-desc"),
                "The newest 50 chats; the transcript becomes one source.",
            ),
        ]))
        .child(body);

    dialog_with(
        cx,
        "sources/add-chat-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .title_key("sources/chat-title")
            .description_key("sources/chat-desc")
            .on_close(|s, _tx| close_add_dialog(s)),
    )
}
