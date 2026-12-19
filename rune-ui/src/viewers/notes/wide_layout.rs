//! Wide vs. standard paper width toggle for notes (`components/notes/WideLayout.tsx`).
//!
//! Frozen seam: `NARROW_WIDTH = 680.0`, `WIDE_WIDTH = 1040.0`.
//! Shortcut: `Shift+Cmd+U` (macOS) / `Shift+Ctrl+U` (other platforms).

use rune::{Cx, El, Key, KeyEvent, Side, Tx};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, TooltipOptions, button_with,
    tooltip_with,
};

/// Standard note reading/editing width (`max-w-[680px]`).
pub const NARROW_WIDTH: f32 = 680.0;
/// Wide note layout width (`max-w-[1040px]`).
pub const WIDE_WIDTH: f32 = 1040.0;

/// Returns `true` when `k` is `Shift+Cmd+U` / `Shift+Ctrl+U`.
pub fn is_wide_key(k: &KeyEvent) -> bool {
    let primary = k.mods.cmd || k.mods.ctrl;
    if !primary || !k.mods.shift || k.mods.alt {
        return false;
    }
    matches!(&k.key, Key::Text(s) if s.eq_ignore_ascii_case("u"))
}

/// Platform shortcut label matching `WideLayout.tsx`.
pub fn wide_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⇧⌘U"
    } else {
        "Ctrl+Shift+U"
    }
}

/// Paper container max width for the current wide-layout state.
#[inline]
pub fn paper_max_width(wide: bool) -> f32 {
    if wide { WIDE_WIDTH } else { NARROW_WIDTH }
}

/// Header toolbar toggle button for Standard vs. Wide layout.
pub fn view_action(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let wide = s
        .viewers
        .notes
        .by_id
        .get(doc_id)
        .map(|u| u.wide_layout)
        .unwrap_or(s.viewers.notes.default_wide_layout);

    let icon_color = if wide { t.fg_accent } else { t.fg_secondary };
    let icon = if wide {
        icons::minimize_2(14.0, icon_color)
    } else {
        icons::maximize_2(14.0, icon_color)
    };
    let tip = if wide {
        "Standard width"
    } else {
        "Wide layout"
    };
    let id = doc_id.to_owned();

    let btn = button_with(
        cx,
        ButtonContent::Icon(icon),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("notes/{doc_id}/wide-toggle"))
            .a11y_label(tip),
    )
    .fill(if wide {
        t.accent.alpha(0.55)
    } else {
        rune::Color::TRANSPARENT
    })
    .press_on_return()
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        let next = {
            let ui = st.viewers.notes.ui_mut(&id);
            ui.wide_layout = !ui.wide_layout;
            ui.wide_layout
        };
        st.viewers.notes.default_wide_layout = next;
    });

    tooltip_with(
        btn,
        tip,
        TooltipOptions::default()
            .side(Side::Bottom)
            .keys([wide_shortcut_label()]),
    )
}
