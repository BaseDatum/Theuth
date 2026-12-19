//! `SlashMenu` — floating slash-command completion popover anchored above the composer box.
//!
//! Ported from `SlashList` in `crates/desktop/ui/src/components/chat/Composer.tsx` (lines 305–338).

use rune::{Align, Color, Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::composer::attach::{style_10, style_sm, style_sm_mono};
use crate::composer::slash::{SlashItem, pick_item};
use crate::theme::tok;

/// Composer seam (`CONTRACT.md`): `crate::composer::slash::slash_menu(s, cx)`.
///
/// Tailwind parity (`SlashList` in `Composer.tsx`):
/// - Container: `absolute bottom-full left-0 z-40 mb-2 max-h-[min(18rem,calc(var(--visible-band,100dvh)-10rem))] w-full overflow-y-auto overscroll-contain rounded-xl border bg-popover p-1 text-sm shadow-md`
/// - Row: `flex w-full items-baseline gap-2 rounded-lg px-3 py-2 text-left` (+ `bg-accent` when selected)
/// - Name: `shrink-0 font-mono`
/// - Hint: `shrink-0 font-mono text-fg-tertiary`
/// - Desc: `ml-auto min-w-0 truncate text-fg-secondary`
/// - Source badge: `shrink-0 rounded-sm border border-border-subtle px-1 text-[10px] leading-4 text-fg-tertiary`
pub fn slash_menu(s: &State, cx: &mut Cx<State>) -> El {
    if !s.slash.is_open() {
        return el()
            .key("composer/slash-menu")
            .absolute(0.0, 0.0)
            .hidden(true);
    }

    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let box_w = cx
        .layout_size("composer/box")
        .map(|[w, _]| w)
        .filter(|&w| w > 0.0)
        .unwrap_or_else(|| (win_w - 32.0).clamp(260.0, 736.0));
    let max_h = 288.0_f32.min((win_h - 160.0).max(120.0));

    let mut list = col()
        .key("composer/slash-list")
        .role("listbox")
        .label("Slash commands")
        .w_full()
        .gap(1.0);

    for (i, item) in s.slash.items.iter().enumerate() {
        let selected = i == s.slash.selected;
        list = list.child(slash_row(i, item, selected, t));
    }

    col()
        .key("composer/slash-menu")
        .w(box_w)
        .max_h(max_h)
        .min_h(0.0)
        .padding(4.0)
        .radius(t.radius + 4.0)
        .clip_rounded(t.radius + 4.0)
        .fill(t.popover)
        .border(1.0, t.border)
        .shadow(4.0, 12.0, t.fg_primary.alpha(0.14))
        .anchored_fit("composer/box", Side::Top, Align::Start, 8.0)
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.slash.dismiss();
        })
        .child(
            col()
                .key("composer/slash-scroll")
                .w_full()
                .max_h(max_h - 8.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
}

fn slash_row(index: usize, item: &SlashItem, selected: bool, t: &crate::theme::Tok) -> El {
    let mut r = row()
        .key(format!("composer/slash-row-{index}"))
        .role("option")
        .label(format!("{} {}", item.name, item.desc))
        .focus_selected(selected)
        .cursor(Cursor::Pointer)
        .w_full()
        .items_baseline()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .radius(t.radius)
        .fill(if selected {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            pick_item(s, index, tx);
        })
        .child(
            text(item.name.clone())
                .font(style_sm_mono(400.0))
                .color(t.fg_primary),
        );

    if !item.hint.is_empty() {
        r = r.child(
            text(item.hint.clone())
                .font(style_sm_mono(400.0))
                .color(t.fg_tertiary),
        );
    }

    r = r.child(
        text(item.desc.clone())
            .font(style_sm(400.0))
            .color(t.fg_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
            .align(Align::End),
    );

    if let Some(source) = &item.source {
        r = r.child(
            el().px(4.0)
                .radius(t.radius - 4.0)
                .border(1.0, t.border_subtle)
                .child(
                    text(source.clone())
                        .font(style_10(400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
        );
    }

    r
}
