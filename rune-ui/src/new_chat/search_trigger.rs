//! Port of `SearchTrigger` from `crates/desktop/ui/src/components/sidebar/SearchTrigger.tsx`.

use rune::{Color, Cursor, Cx, El, Tx, el};

use crate::app::State;
use crate::icons;
use crate::theme::tok;

/// Header ghost icon button (36×36, `rounded-lg`) that triggers unified search.
pub fn search_trigger(_s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let tip = if cfg!(target_os = "macos") {
        "Search (⌘K)"
    } else {
        "Search (Ctrl+K)"
    };

    el().key("new-chat/search-trigger")
        .role("button")
        .label("Search")
        .help(tip)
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
            s.new_chat.status_notice = Some("Search is not ported in this surface yet.".to_owned());
        })
        .child(icons::search(18.0, t.fg_secondary).group_color(t.foreground))
}
