//! Shadcn `DropdownMenu` primitive ported from `crates/desktop/ui/src/components/ui/dropdown-menu.tsx`.
//!
//! # Public API
//!
//! - `pub enum DropdownItemVariant { Default, Destructive }`
//! - `pub enum DropdownEntry { Item(El), Label(String, bool), Separator, Group(Vec<DropdownEntry>), Custom(El) }`
//!   (implements `From<El>`)
//! - `pub struct DropdownMenuProps` (builder with `.side`, `.align`, `.side_offset`,
//!   `.collision_padding`, `.min_width`, `.width`, `.max_height`, `.a11y_label`,
//!   `.wire_trigger_toggle`, `.on_close`)
//! - `pub struct DropdownMenuItemProps` (builder with `.variant`, `.inset`, `.disabled`,
//!   `.keep_open`, `.icon`, `.shortcut`, `.trailing`)
//! - `pub struct DropdownSubProps` (builder with `.inset`, `.disabled`, `.icon`, `.min_width`)
//! - `pub fn dropdown_menu(s: &State, cx: &Cx<State>, key: impl Into<String>, trigger: El, entries: Vec<DropdownEntry>) -> El`
//! - `pub fn dropdown_menu_with(cx: &Cx<State>, key: impl Into<String>, open: bool, trigger: El, entries: Vec<DropdownEntry>, props: DropdownMenuProps) -> El`
//! - `pub fn dropdown_menu_item(cx: &Cx<State>, menu_key: &str, item_key: impl Into<String>, label: impl Into<String>, props: DropdownMenuItemProps, on_select: impl Fn(&mut State, &mut Tx) + 'static) -> El`
//! - `pub fn dropdown_menu_checkbox_item(cx: &Cx<State>, menu_key: &str, item_key: impl Into<String>, label: impl Into<String>, checked: bool, disabled: bool, on_toggle: impl Fn(&mut State, &mut Tx) + 'static) -> El`
//! - `pub fn dropdown_menu_radio_item(cx: &Cx<State>, menu_key: &str, item_key: impl Into<String>, label: impl Into<String>, selected: bool, disabled: bool, on_select: impl Fn(&mut State, &mut Tx) + 'static) -> El`
//! - `pub fn dropdown_menu_label(cx: &Cx<State>, title: impl Into<String>, inset: bool) -> El`
//! - `pub fn dropdown_menu_separator(cx: &Cx<State>) -> El`
//! - `pub fn dropdown_menu_shortcut(cx: &Cx<State>, keys: impl Into<String>) -> El`
//! - `pub fn dropdown_menu_sub(s: &State, cx: &Cx<State>, parent_menu_key: &str, sub_key: impl Into<String>, label: impl Into<String>, entries: Vec<DropdownEntry>, props: DropdownSubProps) -> El`

use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, FocusGroupAxis, FocusGroupMove, HasPopup, Key,
    KeyEvent, Orientation, ScrollSpec, Side, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::{
    OVERLAY_POPOVERS, apply_shadow_lg, apply_shadow_md, popover_transition, radius_md, radius_sm,
    text_sm, text_sm_medium, text_xs,
};

/// Visual tone for [`dropdown_menu_item`] (`variant = "default" | "destructive"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DropdownItemVariant {
    #[default]
    Default,
    Destructive,
}

/// Entry inside a `DropdownMenuContent` or `DropdownMenuSubContent`.
pub enum DropdownEntry {
    /// Pre-built menu item (`dropdown_menu_item`, checkbox/radio item, or submenu).
    Item(El),
    /// Section label (`title`, `inset`).
    Label(String, bool),
    /// Horizontal 1px divider (`DropdownMenuSeparator`).
    Separator,
    /// Logical group of entries (`DropdownMenuGroup`).
    Group(Vec<DropdownEntry>),
    /// Arbitrary custom element mounted inside the menu list.
    Custom(El),
}

impl From<El> for DropdownEntry {
    fn from(e: El) -> Self {
        Self::Item(e)
    }
}

/// Full configuration for [`dropdown_menu_with`].
pub struct DropdownMenuProps {
    pub side: Side,
    pub align: Align,
    pub side_offset: f32,
    pub collision_padding: f32,
    /// Minimum width (`128.0` = Tailwind `min-w-[8rem]` by default).
    pub min_width: f32,
    /// Optional fixed width override.
    pub width: Option<f32>,
    /// Optional explicit max height (also clamped automatically by `El::anchored_fit`).
    pub max_height: Option<f32>,
    pub a11y_label: Option<String>,
    /// When `true` (default), chains `s.ui.toggle(&key)` onto the trigger's press handler.
    pub wire_trigger_toggle: bool,
    /// Optional callback run when the menu dismisses, in addition to `s.ui.close(&key)`.
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for DropdownMenuProps {
    fn default() -> Self {
        Self {
            side: Side::Bottom,
            align: Align::Start,
            side_offset: 4.0,
            collision_padding: 8.0,
            min_width: 128.0, // min-w-[8rem]
            width: None,
            max_height: None,
            a11y_label: None,
            wire_trigger_toggle: true,
            on_close: None,
        }
    }
}

impl DropdownMenuProps {
    pub fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.side_offset = offset;
        self
    }

    pub fn collision_padding(mut self, pad: f32) -> Self {
        self.collision_padding = pad;
        self
    }

    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn wire_trigger_toggle(mut self, wire: bool) -> Self {
        self.wire_trigger_toggle = wire;
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Configuration for [`dropdown_menu_item`].
#[derive(Default)]
pub struct DropdownMenuItemProps {
    pub variant: DropdownItemVariant,
    /// Adds `pl-8` (32 px) leading inset to align with checkbox/radio items.
    pub inset: bool,
    pub disabled: bool,
    /// When `true`, selecting the item leaves the menu open (Radix `e.preventDefault()`).
    pub keep_open: bool,
    /// Optional leading icon element (`size-4`).
    pub icon: Option<El>,
    /// Optional right-aligned shortcut hint (`DropdownMenuShortcut`).
    pub shortcut: Option<String>,
    /// Optional custom trailing element (e.g. a badge or check mark).
    pub trailing: Option<El>,
}

impl DropdownMenuItemProps {
    pub fn variant(mut self, variant: DropdownItemVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn destructive(mut self) -> Self {
        self.variant = DropdownItemVariant::Destructive;
        self
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn keep_open(mut self, keep: bool) -> Self {
        self.keep_open = keep;
        self
    }

    pub fn icon(mut self, icon: El) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }

    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }
}

/// Configuration for [`dropdown_menu_sub`].
pub struct DropdownSubProps {
    pub inset: bool,
    pub disabled: bool,
    pub icon: Option<El>,
    pub min_width: f32,
}

impl Default for DropdownSubProps {
    fn default() -> Self {
        Self {
            inset: false,
            disabled: false,
            icon: None,
            min_width: 128.0,
        }
    }
}

impl DropdownSubProps {
    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn icon(mut self, icon: El) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }
}

/// Renders a shadcn `DropdownMenu` reading open state from `s.ui.is_open(&key)`.
///
/// Includes full Radix keyboard semantics via Rune's `focus_group()` + `modal_tx`:
/// - Up/Down wrapping arrow navigation, Home/End, PageUp/PageDown
/// - Built-in typeahead (type-select) across item labels
/// - Shared pointer + keyboard roving highlight (`El::focus_highlight`)
/// - Escape and outside-click dismissal, focus trap, and focus return to the trigger
/// - Portaled to `OVERLAY_POPOVERS` with automatic collision flip and scroll clamping
pub fn dropdown_menu(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    trigger: El,
    entries: Vec<DropdownEntry>,
) -> El {
    let key = key.into();
    let open = s.ui.is_open(&key);
    dropdown_menu_with(cx, key, open, trigger, entries, DropdownMenuProps::default())
}

/// Renders a shadcn `DropdownMenu` with explicit `open` state and [`DropdownMenuProps`].
pub fn dropdown_menu_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    trigger: El,
    entries: Vec<DropdownEntry>,
    props: DropdownMenuProps,
) -> El {
    let key = key.into();
    let trigger_key = trigger
        .key_ref()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{key}/trigger"));
    let content_key = format!("{key}/content");

    let mut trig = trigger
        .key(trigger_key.clone())
        .has_popup(HasPopup::Menu)
        .expanded(open)
        .controls(content_key.clone());

    if props.wire_trigger_toggle {
        let toggle_key = key.clone();
        trig = trig.chain_on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(toggle_key.clone());
        });

        let open_key = key.clone();
        trig = trig.chain_on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if !s.ui.is_open(&open_key) && ev.key == Key::Down {
                s.ui.open(open_key.clone());
                true
            } else {
                false
            }
        });
    }

    if !open {
        return trig;
    }

    let t = tok(cx);
    let (win_w, _) = cx.window_size();
    let max_w = (win_w - 16.0).max(128.0); // max-w-[calc(100vw-1rem)]

    let close_key = key.clone();
    let on_close = props.on_close.clone();
    let make_close = move || {
        let k = close_key.clone();
        let cb = on_close.clone();
        move |s: &mut State, tx: &mut Tx| {
            s.ui.close(&k);
            if let Some(cb) = &cb {
                cb(s, tx);
            }
        }
    };

    let move_key = key.clone();
    let items_col = col()
        .key(format!("{key}/items"))
        .w_full()
        .padding(4.0) // p-1
        .children(flatten_entries(cx, entries));

    let scroll = col()
        .key(format!("{key}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(items_col);

    // z-50 min-w-[8rem] max-w-[calc(100vw-1rem)] overflow-x-hidden overflow-y-auto rounded-md
    // border bg-popover p-1 text-popover-foreground shadow-md
    let mut surface = col()
        .key(content_key)
        .role("menu")
        .orientation(Orientation::Vertical)
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Vertical)
        .focus_group_wrap(true)
        .no_focus_follows()
        .on_focus_group_move(move |s: &mut State, mv: FocusGroupMove, _tx: &mut Tx| {
            s.ui.set_highlighted_index(move_key.clone(), mv.index);
            if let Some(k) = mv.key {
                s.ui.set_highlighted(move_key.clone(), k);
            }
        })
        .min_w(props.min_width)
        .max_w(max_w)
        .min_h(0.0)
        .radius(radius_md(t))
        .fill(t.popover)
        .border(1.0, t.border)
        .no_focus_ring()
        .anchored_fit(
            trigger_key.clone(),
            props.side,
            props.align,
            props.side_offset,
        )
        .anchored_margin(props.collision_padding)
        .anchored_round()
        .escape_band(EscapeBand::POPOVER)
        .modal_tx(true, make_close())
        .modal_wheel_outside(true)
        .on_escape(make_close())
        .focus_return(trigger_key)
        .transition(popover_transition(props.side))
        .child(scroll);

    if let Some(w) = props.width {
        surface = surface.w(w.min(max_w));
    }
    if let Some(mh) = props.max_height {
        surface = surface.max_h(mh);
    }
    if let Some(lbl) = props.a11y_label {
        surface = surface.label(lbl);
    }
    surface = apply_shadow_md(surface);

    trig.portal(OVERLAY_POPOVERS, surface)
}

fn flatten_entries(cx: &Cx<State>, entries: Vec<DropdownEntry>) -> Vec<El> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            DropdownEntry::Item(e) | DropdownEntry::Custom(e) => out.push(e),
            DropdownEntry::Label(title, inset) => out.push(dropdown_menu_label(cx, title, inset)),
            DropdownEntry::Separator => out.push(dropdown_menu_separator(cx)),
            DropdownEntry::Group(group) => {
                out.push(
                    col()
                        .role("group")
                        .w_full()
                        .children(flatten_entries(cx, group)),
                );
            }
        }
    }
    out
}

/// Renders a `DropdownMenuItem`.
///
/// Exact classes from `dropdown-menu.tsx`:
/// `relative flex cursor-default items-center gap-2 rounded-sm px-2 py-1.5 text-sm outline-hidden
/// select-none focus:bg-accent focus:text-accent-foreground data-[inset]:pl-8
/// data-[variant=destructive]:text-destructive data-[variant=destructive]:focus:bg-destructive/10
/// dark:data-[variant=destructive]:focus:bg-destructive/20`.
pub fn dropdown_menu_item(
    cx: &Cx<State>,
    menu_key: &str,
    item_key: impl Into<String>,
    label: impl Into<String>,
    props: DropdownMenuItemProps,
    on_select: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let label_str = label.into();
    let is_destructive = props.variant == DropdownItemVariant::Destructive;

    let ink = if is_destructive {
        t.destructive
    } else {
        t.popover_foreground
    };
    let highlight = if is_destructive {
        t.destructive.alpha(if dark { 0.2 } else { 0.1 })
    } else {
        t.accent
    };

    let pl = if props.inset { 32.0 } else { 8.0 };
    let mut item = row()
        .key(item_key.into())
        .role("menuitem")
        .label(label_str.clone())
        .w_full()
        .items_center()
        .gap(8.0)
        .pl(pl)
        .pr(8.0)
        .py(6.0)
        .radius(radius_sm(t))
        .no_focus_ring()
        .unselectable();

    if let Some(icon) = props.icon {
        item = item.child(icon);
    }

    item = item.child(
        text(label_str)
            .font(text_sm())
            .color(ink)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if let Some(trailing) = props.trailing {
        item = item.child(trailing);
    }
    if let Some(shortcut) = props.shortcut {
        item = item.child(dropdown_menu_shortcut(cx, shortcut));
    }

    if props.disabled {
        item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
    } else {
        let mk = menu_key.to_owned();
        let keep_open = props.keep_open;
        item = item
            .focusable(true)
            .focus_highlight(highlight)
            .press_on_return()
            .cursor(Cursor::Default)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                on_select(s, tx);
                if !keep_open {
                    s.ui.close(&mk);
                }
            });
    }

    item
}

/// Renders a `DropdownMenuCheckboxItem` (`py-1.5 pr-2 pl-8`, leading check indicator at `left-2`).
pub fn dropdown_menu_checkbox_item(
    cx: &Cx<State>,
    menu_key: &str,
    item_key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let label_str = label.into();

    let indicator = el()
        .pin(Some(8.0), None, None, None)
        .self_center()
        .size(14.0, 14.0)
        .center()
        .a11y_hidden();
    let indicator = if checked {
        indicator.child(icons::check(16.0, t.popover_foreground))
    } else {
        indicator
    };

    let mut item = row()
        .key(item_key.into())
        .role("menuitemcheckbox")
        .label(label_str.clone())
        .checked(checked)
        .w_full()
        .items_center()
        .gap(8.0)
        .pl(32.0)
        .pr(8.0)
        .py(6.0)
        .radius(radius_sm(t))
        .no_focus_ring()
        .unselectable()
        .child(indicator)
        .child(
            text(label_str)
                .font(text_sm())
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if disabled {
        item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
    } else {
        let mk = menu_key.to_owned();
        item = item
            .focusable(true)
            .focus_highlight(t.accent)
            .press_on_return()
            .cursor(Cursor::Default)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                on_toggle(s, tx);
                s.ui.close(&mk);
            });
    }

    item
}

/// Renders a `DropdownMenuRadioItem` (`py-1.5 pr-2 pl-8`, leading circle indicator at `left-2`).
pub fn dropdown_menu_radio_item(
    cx: &Cx<State>,
    menu_key: &str,
    item_key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
    disabled: bool,
    on_select: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let label_str = label.into();

    let indicator = el()
        .pin(Some(8.0), None, None, None)
        .self_center()
        .size(14.0, 14.0)
        .center()
        .a11y_hidden();
    let indicator = if selected {
        indicator.child(icons::circle(8.0, t.popover_foreground))
    } else {
        indicator
    };

    let mut item = row()
        .key(item_key.into())
        .role("menuitemradio")
        .label(label_str.clone())
        .checked(selected)
        .w_full()
        .items_center()
        .gap(8.0)
        .pl(32.0)
        .pr(8.0)
        .py(6.0)
        .radius(radius_sm(t))
        .no_focus_ring()
        .unselectable()
        .child(indicator)
        .child(
            text(label_str)
                .font(text_sm())
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if disabled {
        item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
    } else {
        let mk = menu_key.to_owned();
        item = item
            .focusable(true)
            .focus_highlight(t.accent)
            .press_on_return()
            .cursor(Cursor::Default)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                on_select(s, tx);
                s.ui.close(&mk);
            });
    }

    item
}

/// Renders a `DropdownMenuLabel` (`px-2 py-1.5 text-sm font-medium data-[inset]:pl-8`).
pub fn dropdown_menu_label(cx: &Cx<State>, title: impl Into<String>, inset: bool) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .pl(if inset { 32.0 } else { 8.0 })
        .pr(8.0)
        .py(6.0)
        .child(
            text(title.into())
                .font(text_sm_medium())
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

/// Renders a `DropdownMenuSeparator` (`my-1 h-px bg-border`).
pub fn dropdown_menu_separator(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().w_full().my(4.0).h(1.0).fill(t.border).a11y_hidden()
}

/// Renders a `DropdownMenuShortcut` (`ml-auto text-xs tracking-widest text-muted-foreground`).
pub fn dropdown_menu_shortcut(cx: &Cx<State>, keys: impl Into<String>) -> El {
    let t = tok(cx);
    text(keys.into())
        .font(text_xs().tracking(1.2))
        .color(t.muted_foreground)
        .ml(8.0)
        .a11y_hidden()
}

/// Renders a `DropdownMenuSub` (`DropdownMenuSubTrigger` + portaled `DropdownMenuSubContent`).
///
/// Opens on click or `Right` arrow; closes on `Left` arrow or `Escape` and returns focus to the
/// sub-trigger. Open submenu state lives in `s.ui.is_submenu_open(parent_menu_key, sub_key)`.
pub fn dropdown_menu_sub(
    s: &State,
    cx: &Cx<State>,
    parent_menu_key: &str,
    sub_key: impl Into<String>,
    label: impl Into<String>,
    entries: Vec<DropdownEntry>,
    props: DropdownSubProps,
) -> El {
    let t = tok(cx);
    let sub_key = sub_key.into();
    let label_str = label.into();
    let trigger_key = format!("{parent_menu_key}/sub/{sub_key}/trigger");
    let content_key = format!("{parent_menu_key}/sub/{sub_key}/content");
    let open = !props.disabled && s.ui.is_submenu_open(parent_menu_key, &sub_key);

    let mut trigger = row()
        .key(trigger_key.clone())
        .role("menuitem")
        .label(label_str.clone())
        .has_popup(HasPopup::Menu)
        .expanded(open)
        .controls(content_key.clone())
        .w_full()
        .items_center()
        .gap(8.0)
        .pl(if props.inset { 32.0 } else { 8.0 })
        .pr(8.0)
        .py(6.0)
        .radius(radius_sm(t))
        .fill(if open { t.accent } else { Color::TRANSPARENT })
        .no_focus_ring()
        .unselectable();

    if let Some(icon) = props.icon {
        trigger = trigger.child(icon);
    }

    trigger = trigger
        .child(
            text(label_str)
                .font(text_sm())
                .color(if open {
                    t.accent_foreground
                } else {
                    t.popover_foreground
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(spacer())
        .child(icons::chevron_right(16.0, t.muted_foreground));

    if props.disabled {
        return trigger.disabled(true).cursor(Cursor::Default).dim(0.5);
    }

    let p_press = parent_menu_key.to_owned();
    let sk_press = sub_key.clone();
    let ck_press = content_key.clone();
    let p_key = parent_menu_key.to_owned();
    let sk_key = sub_key.clone();
    let ck_key = content_key.clone();

    trigger = trigger
        .focusable(true)
        .focus_highlight(t.accent)
        .press_on_return()
        .cursor(Cursor::Default)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let next = !s.ui.is_submenu_open(&p_press, &sk_press);
            s.ui.set_open_submenu(p_press.clone(), next.then(|| sk_press.clone()));
            if next {
                tx.focus_when_shown(ck_press.clone(), true);
            }
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Right {
                s.ui.set_open_submenu(p_key.clone(), Some(sk_key.clone()));
                tx.focus_when_shown(ck_key.clone(), true);
                true
            } else {
                false
            }
        });

    if !open {
        return trigger;
    }

    let (win_w, _) = cx.window_size();
    let max_w = (win_w - 16.0).max(128.0);
    let p_esc = parent_menu_key.to_owned();
    let p_left = parent_menu_key.to_owned();
    let tk_left = trigger_key.clone();

    let sub_items = col()
        .w_full()
        .padding(4.0)
        .children(flatten_entries(cx, entries));

    let sub_scroll = col()
        .key(format!("{content_key}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(sub_items);

    let sub_surface = apply_shadow_lg(
        col()
            .key(content_key)
            .role("menu")
            .orientation(Orientation::Vertical)
            .focus_group()
            .focus_group_axis(FocusGroupAxis::Vertical)
            .focus_group_wrap(true)
            .no_focus_follows()
            .min_w(props.min_width)
            .max_w(max_w)
            .min_h(0.0)
            .radius(radius_md(t))
            .fill(t.popover)
            .border(1.0, t.border)
            .no_focus_ring()
            .anchored_fit(trigger_key.clone(), Side::Right, Align::Start, 2.0)
            .anchored_margin(8.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER)
            .on_escape(move |s: &mut State, _tx: &mut Tx| {
                s.ui.clear_submenu(&p_esc);
            })
            .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Left {
                    s.ui.clear_submenu(&p_left);
                    tx.focus(tk_left.clone(), true);
                    true
                } else {
                    false
                }
            })
            .focus_return(trigger_key)
            .transition(popover_transition(Side::Right))
            .child(sub_scroll),
    );

    trigger.portal(OVERLAY_POPOVERS, sub_surface)
}
