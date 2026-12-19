//! Port of `crates/desktop/ui/src/components/chat/PopoutButton.tsx`:
//! ghost 32×32 icon button (`AppWindow`) with tooltip `"Open in new window"`.

use rune::{Color, Cursor, Cx, El, Tx, el};

use crate::app::State;
use crate::icons;
use crate::panes::lib_popout;
use crate::panes::PopoutTarget;
use crate::theme::tok;
use crate::ui::tooltip;

/// Standard pop-out button (`PopoutButton.tsx`).
/// Opens a secondary native window for `target` without closing any source leaf.
pub fn view(s: &State, cx: &mut Cx<State>, target: PopoutTarget) -> El {
    let key = format!("popout-btn/{}", lib_popout::popout_label(&target));
    view_with_close(s, cx, key, target, None)
}

/// Pop-out button with an explicit scoped element key and optional main-window leaf to close
/// once the secondary window opens (`TileFrame` and `WebFrame` use this).
pub fn view_with_close(
    _s: &State,
    cx: &mut Cx<State>,
    key: impl Into<String>,
    target: PopoutTarget,
    close_leaf: Option<String>,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let key_str = key.into();

    let btn = el()
        .key(key_str)
        .role("button")
        .label("Open in new window")
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(32.0, 32.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ref leaf) = close_leaf {
                lib_popout::pop_out_and_close(s, target.clone(), Some(leaf.clone()), tx);
            } else {
                lib_popout::open_popout(s, target.clone(), tx);
            }
        })
        .child(icons::app_window(16.0, t.fg_secondary).group_color(t.foreground));

    tooltip(btn, "Open in new window")
}
