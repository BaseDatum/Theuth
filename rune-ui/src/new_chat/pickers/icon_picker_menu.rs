//! Shared compact borderless ghost icon picker menu used across the new-chat options row.
//!
//! Direct port of `IconPickerMenu`, `PickerLabel`, `PickerItem`, `PickerSeparator`, `ICON_PICKER_BTN`,
//! `MENU_HEADER`, and `ROW_SEP` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`.

use rune::{Color, Cursor, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme;
use crate::ui::{self, ButtonSize, ButtonVariant};

/// Vertical 1px × 14px separator between picker groups (`ROW_SEP`: `mx-1.5 h-3.5 w-px shrink-0 bg-border`).
pub fn row_sep(cx: &mut Cx<State>) -> El {
    let t = theme::tok(cx);
    el().a11y_hidden()
        .mx(6.0)
        .w(1.0)
        .h(14.0)
        .fill(t.border)
}

/// Uppercase tracking header inside a picker menu (`MENU_HEADER`:
/// `px-2 py-1.5 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase`).
pub fn picker_label(cx: &mut Cx<State>, label: &str) -> El {
    let t = theme::tok(cx);
    el().px(8.0).py(6.0).child(
        text(label.to_uppercase())
            .font(TextStyle::new(11.0, 600.0).lh(14.0).tracking(0.55))
            .color(t.fg_tertiary),
    )
}

/// Horizontal divider inside a picker menu (`PickerSeparator`: `-mx-1 my-1 h-px bg-border`).
pub fn picker_separator(cx: &mut Cx<State>) -> El {
    let t = theme::tok(cx);
    el().a11y_hidden()
        .w_full()
        .my(4.0)
        .h(1.0)
        .fill(t.border)
}

/// Standard clickable item inside a picker dropdown (`PickerItem` / `DropdownMenuItem`:
/// `flex items-center gap-2 rounded-sm px-2 py-1.5 text-sm select-none focus:bg-accent
///  disabled:opacity-50`).
pub fn picker_item(
    cx: &mut Cx<State>,
    key: impl Into<String>,
    menu_key: &'static str,
    disabled: bool,
    keep_open: bool,
    align_start: bool,
    gap: f32,
    on_select: impl Fn(&mut State, &mut Tx) + 'static,
    children: impl IntoIterator<Item = El>,
) -> El {
    let t = theme::tok(cx);
    let r_sm = (t.radius - 4.0).max(2.0);
    let mut item = row()
        .key(key.into())
        .role("menuitem")
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(gap)
        .radius(r_sm)
        .fill(Color::TRANSPARENT)
        .focusable(!disabled)
        .press_on_return();

    if align_start {
        item = item.items_start();
    } else {
        item = item.items_center();
    }

    if disabled {
        item = item.disabled(true).dim(0.5);
    } else {
        item = item
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent)
            .press_fill(t.bg_layer_3)
            .focus_fill(t.accent)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if !keep_open {
                    s.ui.close(menu_key);
                }
                on_select(s, tx);
            });
    }

    for child in children {
        item = item.child(child);
    }
    item
}

/// Props for [`icon_picker_menu`], mirroring `IconPickerMenu` in `NewChatPane.tsx`.
pub struct IconPickerMenuProps {
    pub key: &'static str,
    pub aria_label: String,
    pub tooltip: String,
    pub active: bool,
    pub disabled: bool,
    pub content_width: f32,
    pub content_padding: f32,
    pub trigger: El,
    pub header: Option<El>,
    pub footer: Option<El>,
    pub items: Vec<El>,
}

/// Borderless ghost icon button with tooltip + anchored dropdown menu for the compact new-chat control row.
///
/// Matches `ICON_PICKER_BTN`:
/// `h-7 gap-1 rounded-md px-1.5 text-fg-secondary hover:text-foreground data-[state=open]:bg-accent
///  data-[state=open]:text-foreground`.
pub fn icon_picker_menu(s: &State, cx: &mut Cx<State>, props: IconPickerMenuProps) -> El {
    let t = theme::tok(cx);
    let dark = cx.system_dark();
    let open = s.ui.is_open(props.key);
    let r_md = (t.radius - 2.0).max(4.0);
    let menu_key = props.key;

    let open_bg = if open {
        if dark {
            t.accent.alpha(0.5)
        } else {
            t.accent
        }
    } else {
        Color::TRANSPARENT
    };
    let hover_bg = if dark {
        t.accent.alpha(0.5)
    } else {
        t.accent
    };
    let fg_color = if props.active || open {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut trigger_inner = row()
        .items_center()
        .gap(4.0)
        .child(props.trigger);

    if props.active {
        // `data-active-dot`: `size-1.5 shrink-0 rounded-full bg-fg-accent`
        trigger_inner = trigger_inner.child(
            el().a11y_hidden()
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.fg_accent),
        );
    }

    // `<ChevronDown className="size-3 shrink-0 opacity-70" />`
    trigger_inner = trigger_inner.child(
        icons::chevron_down(12.0, fg_color.alpha(0.7)).group_color(t.foreground.alpha(0.7)),
    );

    let mut btn = ui::button(cx, trigger_inner, ButtonVariant::Ghost, ButtonSize::Sm)
        .key(format!("{menu_key}/trigger"))
        .label(props.aria_label)
        .h(28.0)
        .px(6.0)
        .gap(4.0)
        .radius(r_md)
        .fill(open_bg)
        .hover_group()
        .focus_ring(2.0, 1.0, t.ring.alpha(0.5))
        .expanded(open);

    if props.disabled {
        btn = btn.disabled(true).dim(0.5);
    } else {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.bg_layer_3)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(menu_key);
            });
    }

    // Tooltip shown only when the menu is closed (`open={!menu && tip}`).
    let trigger_with_tip = if !open {
        ui::tooltip(btn, props.tooltip)
    } else {
        btn
    };

    // Dropdown content: optional header, scrollable items (`max-h-[22rem]` = 352px), optional footer.
    let mut scroll_body = col()
        .key(format!("{menu_key}/inner-scroll"))
        .w_full()
        .max_h(352.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false });
    for item in props.items {
        scroll_body = scroll_body.child(item);
    }

    let extra_pad = (props.content_padding - 4.0).max(0.0);
    let mut content = col()
        .key(format!("{menu_key}/inner"))
        .w_full()
        .padding(extra_pad);
    if let Some(header) = props.header {
        content = content.child(header);
    }
    content = content.child(scroll_body);
    if let Some(footer) = props.footer {
        content = content.child(footer);
    }

    ui::dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger_with_tip,
        vec![ui::DropdownEntry::Custom(content)],
        ui::DropdownMenuProps::default()
            .wire_trigger_toggle(false)
            .width(props.content_width),
    )
}
