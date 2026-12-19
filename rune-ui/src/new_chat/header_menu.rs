//! Port of `HeaderMenu` and `MenuRow` from `crates/desktop/ui/src/components/chat/HeaderMenu.tsx`.

use std::f32::consts::PI;

use rune::{
    Align, Color, Cursor, Cx, El, HasPopup, ScrollSpec, Side, TextStyle, Tx, col, el, row, spacer,
    text,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::header::panel_geometry;
use crate::theme::tok;

/// One line of the compact header chevron menu: icon · label · optional right-aligned detail.
/// Mirrors `MenuRow` (`flex h-10 w-full items-center gap-3 rounded-md px-2 text-sm`).
pub fn menu_row(
    key: &'static str,
    icon: Option<El>,
    label: &'static str,
    detail: Option<String>,
    label_color: Option<Color>,
    on_select: Option<Box<dyn Fn(&mut State, &mut Tx) + 'static>>,
    cx: &Cx<State>,
) -> El {
    let t = tok(cx);
    let mut line = row()
        .key(key)
        .w_full()
        .h(40.0)
        .items_center()
        .gap(12.0)
        .radius(t.radius - 2.0)
        .px(8.0)
        .child(icon.unwrap_or_else(|| el().size(16.0, 16.0).a11y_hidden()))
        .child(
            text(label)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(label_color.unwrap_or(t.foreground)),
        );

    if let Some(detail_text) = detail {
        line = line.child(spacer()).child(
            text(detail_text)
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_tertiary)
                .truncate()
                .shrink(),
        );
    }

    if let Some(cb) = on_select {
        line.role("button")
            .label(label)
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.new_chat.header_menu_open = false;
                cb(s, tx);
            })
    } else {
        line
    }
}

/// Compact header chevron button (`variant="ghost" size="icon" rounded-lg`) with optional warning
/// badge dot at `top-1.5 right-1.5`.
pub fn header_menu_trigger(s: &State, cx: &mut Cx<State>, badge: bool) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let open = s.new_chat.header_menu_open;

    let mut btn = el()
        .key("new-chat/header-menu-trigger")
        .role("button")
        .label(if open {
            "Hide header controls"
        } else {
            "More header controls"
        })
        .has_popup(HasPopup::Dialog)
        .expanded(open)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(36.0, 36.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            let next = !s.new_chat.header_menu_open;
            s.new_chat.header_menu_open = next;
            if next {
                s.new_chat.session_menu_open = false;
                s.new_chat.session_menu_approvals_sub_open = false;
            }
        })
        .child(
            icons::chevron_down(20.0, t.fg_secondary)
                .group_color(t.foreground)
                .rotate(if open { PI } else { 0.0 }),
        );

    if badge {
        btn = btn.child(
            el().key("new-chat/header-menu-badge")
                .pin(None, Some(6.0), Some(6.0), None)
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(t.status_warning_fg)
                .a11y_hidden(),
        );
    }

    btn
}

fn close_header_menu(s: &mut State, _tx: &mut Tx) {
    s.new_chat.header_menu_open = false;
}

/// Floating panel anchored beneath the compact header (`panelGeometry` width up to 360px, 8px edge
/// gap, `p-1.5`, `gap-0.5`). Mounted at the new-chat root so it escapes the 52px header bounds.
pub fn header_menu_popover(s: &State, cx: &mut Cx<State>, nav: bool) -> Option<El> {
    if !s.new_chat.header_menu_open {
        return None;
    }

    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let (_, width) = panel_geometry(0.0, win_w, win_w);
    let max_h = (win_h * 0.7).max(160.0);

    let mut rows = col().w_full().gap(2.0);
    let mut any_row = false;

    if nav && s.new_chat.search_supported {
        any_row = true;
        rows = rows.child(menu_row(
            "new-chat/header-menu-search",
            Some(icons::search(16.0, t.fg_secondary)),
            "Search",
            None,
            None,
            Some(Box::new(|s: &mut State, _tx: &mut Tx| {
                s.new_chat.status_notice =
                    Some("Search is not ported in this surface yet.".to_owned());
            })),
            cx,
        ));
    }

    if s.new_chat.pending_approvals_count > 0 && s.new_chat.approvals_supported {
        any_row = true;
        rows = rows.child(menu_row(
            "new-chat/header-menu-pending",
            None,
            "Pending approvals",
            Some(s.new_chat.pending_approvals_count.to_string()),
            Some(t.status_warning_fg),
            Some(Box::new(|s: &mut State, _tx: &mut Tx| {
                s.new_chat.status_notice =
                    Some("Approvals sheet is not ported in this surface yet.".to_owned());
            })),
            cx,
        ));
    }

    if !any_row {
        rows = rows.child(
            row()
                .key("new-chat/header-menu-empty")
                .w_full()
                .h(36.0)
                .items_center()
                .px(8.0)
                .child(
                    text("No additional controls")
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
        );
    }

    Some(
        col()
            .key("new-chat/header-menu-popover")
            .role("dialog")
            .label("Header controls")
            .anchored("new-chat/header", Side::Bottom, Align::Center, 2.0)
            .w(width.max(180.0))
            .max_h(max_h)
            .padding(6.0)
            .radius(t.radius - 2.0)
            .fill(t.popover)
            .border(1.0, t.border)
            .shadow(4.0, 14.0, t.foreground.alpha(0.12))
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .modal_tx(true, close_header_menu)
            .on_escape(close_header_menu)
            .focus_return("new-chat/header-menu-trigger")
            .child(rows),
    )
}
