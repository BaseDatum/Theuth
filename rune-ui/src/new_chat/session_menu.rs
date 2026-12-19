//! Port of `SessionMenu` (`crates/desktop/ui/src/components/chat/SessionMenu.tsx`) as rendered
//! on the new-chat route (`session = ""`).

use rune::{
    Align, Color, Cursor, Cx, El, HasPopup, Side, TextStyle, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::{refresh_approvals, refresh_communication, refresh_mesh};
use crate::theme::tok;

/// Header `⋯` button (`variant="ghost" size-9 rounded-lg text-fg-secondary`) that opens the
/// new-chat draft settings menu.
pub fn session_menu_trigger(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let open = s.new_chat.session_menu_open;

    el().key("new-chat/session-menu-trigger")
        .role("button")
        .label("Session menu")
        .has_popup(HasPopup::Menu)
        .expanded(open)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(36.0, 36.0)
        .center()
        .radius(t.radius)
        .fill(if open { hover_bg } else { Color::TRANSPARENT })
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            let next = !s.new_chat.session_menu_open;
            s.new_chat.session_menu_open = next;
            if next {
                s.new_chat.header_menu_open = false;
                s.new_chat.session_menu_approvals_sub_open = false;
                refresh_mesh(s);
                refresh_approvals(s);
                refresh_communication(s);
            } else {
                s.new_chat.session_menu_approvals_sub_open = false;
            }
        })
        .child(
            icons::more_horizontal(20.0, if open { t.foreground } else { t.fg_secondary })
                .group_color(t.foreground),
        )
}

fn close_session_menu(s: &mut State, _tx: &mut Tx) {
    s.new_chat.session_menu_open = false;
    s.new_chat.session_menu_approvals_sub_open = false;
}

fn menu_separator(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().w_full().h(1.0).my(4.0).fill(t.border).a11y_hidden()
}

fn menu_item_row(
    key: &'static str,
    label: impl Into<String>,
    disabled: bool,
    help: Option<&'static str>,
    cx: &Cx<State>,
) -> El {
    let t = tok(cx);
    let label_s = label.into();
    let mut item = row()
        .key(key)
        .role("menuitem")
        .label(label_s.clone())
        .w_full()
        .min_h(32.0)
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(t.radius - 4.0)
        .fill(Color::TRANSPARENT);

    if let Some(tip) = help {
        item = item.help(tip);
    }

    if disabled {
        item.disabled(true).opacity(0.5)
    } else {
        item.focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent)
            .press_fill(t.accent)
    }
}

/// Anchored dropdown content for `SessionMenu` in new-chat draft mode (`w-72 max-w-[calc(100vw-1rem)]`).
/// Mounted at the new-chat root so it escapes the 52px header bounds.
pub fn session_menu_popover(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if !s.new_chat.session_menu_open {
        return None;
    }

    let t = tok(cx);
    let width = (cx.window_width() - 16.0).clamp(200.0, 288.0);
    let sel = s.pickers.selection();
    let harness = sel
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty());
    let is_harness = harness.is_some();

    let approvals_value = s.new_chat.effective_approvals_label();
    let approvals_disabled = s.new_chat.approvals.is_none();
    let comm_effective = s.new_chat.effective_communication();
    let comm_checked = comm_effective.unwrap_or(false);
    let comm_disabled = comm_effective.is_none();

    let model_name = if is_harness {
        s.meta
            .selected_model()
            .unwrap_or_else(|| "harness default".to_owned())
    } else {
        s.meta
            .selected_model()
            .unwrap_or_else(|| "default".to_owned())
    };
    let model_label = match s.meta.selected_effort() {
        Some(effort) if !effort.is_empty() => format!("Model: {model_name} · {effort}"),
        _ => format!("Model: {model_name}"),
    };

    let mut content = col()
        .key("new-chat/session-menu-content")
        .role("menu")
        .label("Session menu")
        .anchored("new-chat/session-menu-trigger", Side::Bottom, Align::End, 4.0)
        .w(width)
        .padding(4.0)
        .gap(1.0)
        .radius(t.radius - 2.0)
        .fill(t.popover)
        .border(1.0, t.border)
        .shadow(4.0, 16.0, t.foreground.alpha(0.12))
        .modal_tx(true, close_session_menu)
        .on_escape(close_session_menu)
        .focus_return("new-chat/session-menu-trigger");

    // 1. Approvals: Ask before risky tools (expandable inline radio choices matching DropdownMenuSub)
    let mut approvals_row = menu_item_row(
        "new-chat/session-menu-approvals",
        "Approvals: Ask before risky tools",
        approvals_disabled,
        None,
        cx,
    )
    .expanded(s.new_chat.session_menu_approvals_sub_open)
    .child(
        text("Approvals: Ask before risky tools")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.foreground)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    )
    .child(
        text(approvals_value)
            .font(TextStyle::new(12.0, 400.0).lh(16.0))
            .color(t.fg_tertiary),
    )
    .child(icons::chevron_right(14.0, t.fg_tertiary));

    if !approvals_disabled {
        approvals_row = approvals_row.on_press(|s: &mut State, _tx: &mut Tx| {
            s.new_chat.session_menu_approvals_sub_open =
                !s.new_chat.session_menu_approvals_sub_open;
        });
    }
    content = content.child(approvals_row);

    if s.new_chat.session_menu_approvals_sub_open {
        let global_on = s.new_chat.approvals.as_ref().is_some_and(|a| a.global);
        let default_label = if global_on {
            "Default (On)"
        } else {
            "Default (Off)"
        };
        let choices: [(&'static str, &str, Option<bool>); 3] = [
            ("new-chat/session-menu-approvals-default", default_label, None),
            ("new-chat/session-menu-approvals-on", "On", Some(true)),
            ("new-chat/session-menu-approvals-off", "Off", Some(false)),
        ];
        let mut sub = col()
            .key("new-chat/session-menu-approvals-sub")
            .w_full()
            .pl(12.0)
            .py(2.0)
            .gap(1.0);
        for (key, label, val) in choices {
            let selected = s.new_chat.draft_approvals == val;
            sub = sub.child(
                row()
                    .key(key)
                    .role("menuitemradio")
                    .label(label)
                    .checked(selected)
                    .focusable(true)
                    .focus_on_press()
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .h(30.0)
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .radius(t.radius - 4.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.accent)
                    .press_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.new_chat.draft_approvals = val;
                        s.new_chat.session_menu_approvals_sub_open = false;
                        s.new_chat.session_menu_open = false;
                    })
                    .child(if selected {
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(t.foreground)
                            .a11y_hidden()
                    } else {
                        el().size(6.0, 6.0).a11y_hidden()
                    })
                    .child(
                        text(label)
                            .font(TextStyle::new(13.0, 400.0).lh(18.0))
                            .color(t.foreground),
                    ),
            );
        }
        content = content.child(sub);
    }

    // 2. Agent messaging checkbox item
    let mut comm_row = menu_item_row(
        "new-chat/session-menu-messaging-toggle",
        "Agent messaging",
        comm_disabled,
        None,
        cx,
    )
    .role("menuitemcheckbox")
    .checked(comm_checked)
    .child(if comm_checked {
        icons::check(14.0, t.foreground)
    } else {
        el().size(14.0, 14.0).a11y_hidden()
    })
    .child(
        text("Agent messaging")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.foreground)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if !comm_disabled {
        comm_row = comm_row.on_press(move |s: &mut State, _tx: &mut Tx| {
            s.new_chat.draft_communication = Some(!comm_checked);
        });
    }
    content = content.child(comm_row);

    // 3. Model row
    let model_tip = is_harness
        .then_some("Harness default — model and effort options load once the session opens");
    let mut model_row = menu_item_row(
        "new-chat/session-menu-model",
        model_label.clone(),
        is_harness,
        model_tip,
        cx,
    )
    .child(
        text(model_label)
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.foreground)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    )
    .child(icons::chevron_right(14.0, t.fg_tertiary));
    if !is_harness {
        model_row = model_row.on_press(|s: &mut State, _tx: &mut Tx| {
            s.new_chat.session_menu_open = false;
            s.new_chat.status_notice =
                Some("Use the model picker in the composer toolbar to change models.".to_owned());
        });
    }
    content = content.child(model_row);

    // Separator
    content = content.child(menu_separator(cx));

    // 4. Memory… (native theuth only, matching `caps.can('sessionMemory')`)
    if !is_harness {
        content = content.child(
            menu_item_row("new-chat/session-menu-memory", "Memory…", false, None, cx)
                .child(
                    text("Memory…")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.foreground),
                )
                .child(spacer())
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.session_menu_open = false;
                    s.new_chat.status_notice =
                        Some("Draft memory dialog is not ported in this surface yet.".to_owned());
                }),
        );
    }

    // 5. Messaging…
    content = content.child(
        menu_item_row(
            "new-chat/session-menu-messaging-sheet",
            "Messaging…",
            false,
            None,
            cx,
        )
        .child(
            text("Messaging…")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.foreground),
        )
        .child(spacer())
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.new_chat.session_menu_open = false;
            s.new_chat.status_notice =
                Some("Messaging sheet is not ported in this surface yet.".to_owned());
        }),
    );

    // 6. Tools…
    content = content.child(
        menu_item_row("new-chat/session-menu-tools-sheet", "Tools…", false, None, cx)
            .child(
                text("Tools…")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.foreground),
            )
            .child(spacer())
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.new_chat.session_menu_open = false;
                s.new_chat.status_notice =
                    Some("Tools sheet is not ported in this surface yet.".to_owned());
            }),
    );

    Some(content)
}
