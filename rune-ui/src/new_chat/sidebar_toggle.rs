//! Port of `SidebarToggle` (`components/chat/SidebarToggle.tsx`) and `SidebarToggleIcon`
//! (`components/icons/SidebarToggleIcon.tsx`).

use rune::{Color, Cursor, Cx, El, LineCap, Shape, Tx, canvas, el};

use crate::app::State;
use crate::theme::tok;

/// Wall + directional chevrons vector icon (`SidebarToggleIcon.tsx`, 24×24 viewBox, stroke 2).
pub fn sidebar_toggle_icon(collapsed: bool, size: f32, color: Color) -> El {
    let (primary, trailing) = if collapsed {
        ("M9 7l5 5-5 5", "M15 7l5 5-5 5")
    } else {
        ("M14 7l-5 5 5 5", "M20 7l-5 5 5 5")
    };
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg("M4 4v16", 2.0, LineCap::Round, color)
        .stroke_svg(primary, 2.0, LineCap::Round, color)
        .stroke_svg(trailing, 2.0, LineCap::Round, color.alpha(color.a * 0.45));
    canvas(shape).size(size, size).a11y_hidden()
}

/// Top-left pane header button that toggles the sidebar (`variant="ghost" size="icon" rounded-lg`).
pub fn sidebar_toggle(_s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    el().key("new-chat/sidebar-toggle")
        .role("button")
        .label("Open sidebar")
        .help("Expand sidebar")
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
            s.new_chat.sidebar_open = !s.new_chat.sidebar_open;
        })
        .child(sidebar_toggle_icon(true, 20.0, t.fg_secondary).group_color(t.foreground))
}
