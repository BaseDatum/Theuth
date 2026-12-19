//! Shadcn/Radix UI primitives ported from `crates/desktop/ui/src/components/ui/*.tsx`.
//!
//! # Public API summary
//!
//! - `UiState` (stored on `crate::app::State::ui`, implements `Default`):
//!   - `UiState::is_open(&self, key: &str) -> bool`
//!   - `UiState::open(&mut self, key: impl Into<String>)`
//!   - `UiState::close(&mut self, key: &str)`
//!   - `UiState::set_open(&mut self, key: impl Into<String>, open: bool)`
//!   - `UiState::toggle(&mut self, key: impl Into<String>) -> bool`
//!   - `UiState::open_exclusive(&mut self, key: impl Into<String>, group: &[&str])`
//!   - `UiState::close_all(&mut self)`
//!   - `UiState::highlighted(&self, key: &str) -> Option<&str>`
//!   - `UiState::set_highlighted(&mut self, key: impl Into<String>, item: impl Into<String>)`
//!   - `UiState::clear_highlighted(&mut self, key: &str)`
//!   - `UiState::highlighted_index(&self, key: &str) -> usize`
//!   - `UiState::set_highlighted_index(&mut self, key: impl Into<String>, index: usize)`
//!   - `UiState::open_submenu(&self, menu_key: &str) -> Option<&str>`
//!   - `UiState::set_open_submenu(&mut self, menu_key: impl Into<String>, sub_key: Option<String>)`
//!   - `UiState::is_submenu_open(&self, menu_key: &str, sub_key: &str) -> bool`
//!   - `UiState::clear_submenu(&mut self, menu_key: &str)`
//!   - `UiState::is_tooltip_open(&self, key: &str) -> bool`
//!   - `UiState::set_tooltip_open(&mut self, key: impl Into<String>, open: bool)`
//! - Lane lifecycle hooks:
//!   - `pub fn start(s: &mut crate::app::State)`
//!   - `pub fn on_event(s: &mut crate::app::State, ev: &crate::wire::Event, tx: &mut rune::Tx)`
//! - Overlay targets & window configuration:
//!   - `pub const OVERLAY_MODALS: rune::OverlayTarget`
//!   - `pub const OVERLAY_POPOVERS: rune::OverlayTarget`
//!   - `pub const OVERLAY_TOOLTIPS: rune::OverlayTarget`
//!   - `pub fn overlay_hosts(root: rune::El) -> rune::El`
//!   - `pub fn configure_cx(cx: &mut rune::Cx<crate::app::State>)`
//!
//! # Submodules
//!
//! - [`badge`], [`button`], [`command`], [`dialog`], [`dropdown_menu`], [`input`], [`label`],
//!   [`popover`], [`responsive_popover`], [`select`], [`separator`], [`sheet`], [`switch`],
//!   [`textarea`], [`tooltip`].

#![allow(dead_code, unused_imports)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{
    Color, Cx, El, EscapeBand, OverlayTarget, Shadow, Side, Spring, SpringPair, TextStyle,
    Transition, Tx, el,
};

use crate::app::State;
use crate::theme::{Tok, tok};

pub mod badge;
pub mod button;
pub mod command;
pub mod dialog;
pub mod dropdown_menu;
pub mod input;
pub mod label;
pub mod popover;
pub mod responsive_popover;
pub mod select;
pub mod separator;
pub mod sheet;
pub mod switch;
pub mod textarea;
pub mod tooltip;

pub use badge::{BadgeContent, BadgeProps, BadgeVariant, badge, badge_with};
pub use button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button, button_with};
pub use command::{
    CommandDialogProps, CommandGroupProps, CommandInputProps, CommandItemProps, CommandListProps,
    CommandProps, command, command_dialog, command_empty, command_group, command_input,
    command_item, command_list, command_score, command_separator, command_shortcut,
};
pub use dialog::{
    DialogFooterProps, DialogProps, dialog, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with,
};
pub use dropdown_menu::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    DropdownSubProps, dropdown_menu, dropdown_menu_checkbox_item, dropdown_menu_item,
    dropdown_menu_label, dropdown_menu_radio_item, dropdown_menu_separator,
    dropdown_menu_shortcut, dropdown_menu_sub, dropdown_menu_with,
};
pub use input::{InputProps, input, input_with};
pub use label::{LabelProps, label, label_for, label_with};
pub use popover::{
    PopoverAnchor, PopoverProps, popover, popover_description, popover_header, popover_title,
    popover_with,
};
pub use responsive_popover::{
    ResponsivePopoverProps, responsive_popover, responsive_popover_with,
};
pub use select::{
    SelectEntry, SelectOption, SelectProps, SelectSize, select, select_label, select_separator,
    select_with,
};
pub use separator::{SeparatorOrientation, SeparatorProps, separator, separator_with};
pub use sheet::{
    SheetProps, SheetSide, sheet, sheet_description, sheet_footer, sheet_header, sheet_title,
    sheet_with,
};
pub use switch::{SwitchProps, SwitchSize, switch, switch_with};
pub use textarea::{TextareaProps, textarea, textarea_with};
pub use tooltip::{TooltipOptions, tooltip, tooltip_look, tooltip_rich, tooltip_with};

/// Portal target for modal dialogs and sheets (`EscapeBand::MODAL`).
pub const OVERLAY_MODALS: OverlayTarget = OverlayTarget::new("ui/modals");

/// Portal target for anchored popovers, dropdown menus, selects, and submenus (`EscapeBand::POPOVER`).
pub const OVERLAY_POPOVERS: OverlayTarget = OverlayTarget::new("ui/popovers");

/// Portal target for rich custom tooltips (`EscapeBand::TOOLTIP`).
pub const OVERLAY_TOOLTIPS: OverlayTarget = OverlayTarget::new("ui/tooltips");

/// Transient UI primitive state stored on `crate::app::State::ui`.
///
/// Tracks open/closed state of dialogs, sheets, popovers, dropdown menus, selects, submenus,
/// rich tooltips, and highlighted items — all keyed by stable element key.
#[derive(Clone, Debug, Default)]
pub struct UiState {
    open: BTreeSet<String>,
    highlighted: BTreeMap<String, String>,
    highlighted_index: BTreeMap<String, usize>,
    submenus: BTreeMap<String, String>,
    tooltips: BTreeSet<String>,
    version: u64,
}

impl UiState {
    /// Monotonic counter incremented whenever any overlay, disclosure, highlight, submenu, or
    /// tooltip state in `UiState` actually changes. Suitable for `rune::memo` version hashing.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Hash only `UiState` entries whose keys do NOT start with any prefix in `exclude_prefixes`.
    /// Prevents unrelated sidebar/status tooltips and popovers from busting session-pane memos.
    pub fn hash_excluding<H: std::hash::Hasher>(&self, exclude_prefixes: &[&str], h: &mut H) {
        use std::hash::Hash;
        let keep = |k: &str| !exclude_prefixes.iter().any(|p| k.starts_with(p));
        for k in &self.open {
            if keep(k) {
                1u8.hash(h);
                k.hash(h);
            }
        }
        for (k, v) in &self.highlighted {
            if keep(k) {
                2u8.hash(h);
                k.hash(h);
                v.hash(h);
            }
        }
        for (k, v) in &self.highlighted_index {
            if keep(k) {
                3u8.hash(h);
                k.hash(h);
                v.hash(h);
            }
        }
        for (k, v) in &self.submenus {
            if keep(k) {
                4u8.hash(h);
                k.hash(h);
                v.hash(h);
            }
        }
        for k in &self.tooltips {
            if keep(k) {
                5u8.hash(h);
                k.hash(h);
            }
        }
    }

    #[inline]
    fn bump(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// Returns `true` if the overlay/menu/dialog/popover keyed `key` is open.
    #[inline]
    pub fn is_open(&self, key: &str) -> bool {
        self.open.contains(key)
    }

    /// Marks the overlay keyed `key` open.
    pub fn open(&mut self, key: impl Into<String>) {
        if self.open.insert(key.into()) {
            self.bump();
        }
    }

    /// Closes the overlay keyed `key` and clears its highlighted item and open submenu.
    pub fn close(&mut self, key: &str) {
        let a = self.open.remove(key);
        let b = self.highlighted.remove(key).is_some();
        let c = self.highlighted_index.remove(key).is_some();
        let d = self.submenus.remove(key).is_some();
        if a || b || c || d {
            self.bump();
        }
    }

    /// Sets the open state of `key`, cleaning up highlight/submenu state when closing.
    pub fn set_open(&mut self, key: impl Into<String>, open: bool) {
        let key = key.into();
        if open {
            if self.open.insert(key) {
                self.bump();
            }
        } else {
            self.close(&key);
        }
    }

    /// Toggles `key` open/closed and returns the new open state.
    pub fn toggle(&mut self, key: impl Into<String>) -> bool {
        let key = key.into();
        if self.open.contains(&key) {
            self.close(&key);
            false
        } else {
            self.open.insert(key);
            self.bump();
            true
        }
    }

    /// Closes every key in `group` and opens `key` (useful for mutually exclusive popovers/menus).
    pub fn open_exclusive(&mut self, key: impl Into<String>, group: &[&str]) {
        for &other in group {
            self.close(other);
        }
        self.open(key);
    }

    /// Closes all open overlays, menus, submenus, and rich tooltips.
    pub fn close_all(&mut self) {
        let any = !self.open.is_empty()
            || !self.highlighted.is_empty()
            || !self.highlighted_index.is_empty()
            || !self.submenus.is_empty()
            || !self.tooltips.is_empty();
        self.open.clear();
        self.highlighted.clear();
        self.highlighted_index.clear();
        self.submenus.clear();
        self.tooltips.clear();
        if any {
            self.bump();
        }
    }

    /// Returns the currently highlighted item key/value inside container `key`, if any.
    #[inline]
    pub fn highlighted(&self, key: &str) -> Option<&str> {
        self.highlighted.get(key).map(String::as_str)
    }

    /// Sets the highlighted item key/value for container `key`.
    pub fn set_highlighted(&mut self, key: impl Into<String>, item: impl Into<String>) {
        let key = key.into();
        let item = item.into();
        if self.highlighted.get(&key) != Some(&item) {
            self.highlighted.insert(key, item);
            self.bump();
        }
    }

    /// Clears the highlighted item for container `key`.
    pub fn clear_highlighted(&mut self, key: &str) {
        let a = self.highlighted.remove(key).is_some();
        let b = self.highlighted_index.remove(key).is_some();
        if a || b {
            self.bump();
        }
    }

    /// Returns the currently highlighted item index for container `key` (defaults to `0`).
    #[inline]
    pub fn highlighted_index(&self, key: &str) -> usize {
        self.highlighted_index.get(key).copied().unwrap_or(0)
    }

    /// Sets the highlighted item index for container `key`.
    pub fn set_highlighted_index(&mut self, key: impl Into<String>, index: usize) {
        let key = key.into();
        if self.highlighted_index.get(&key).copied() != Some(index) {
            self.highlighted_index.insert(key, index);
            self.bump();
        }
    }

    /// Returns the currently open submenu key within parent menu `menu_key`.
    #[inline]
    pub fn open_submenu(&self, menu_key: &str) -> Option<&str> {
        self.submenus.get(menu_key).map(String::as_str)
    }

    /// Sets (or clears) the open submenu key within parent menu `menu_key`.
    pub fn set_open_submenu(&mut self, menu_key: impl Into<String>, sub_key: Option<String>) {
        let menu_key = menu_key.into();
        match sub_key {
            Some(sub) => {
                if self.submenus.get(&menu_key) != Some(&sub) {
                    self.submenus.insert(menu_key, sub);
                    self.bump();
                }
            }
            None => {
                if self.submenus.remove(&menu_key).is_some() {
                    self.bump();
                }
            }
        }
    }

    /// Returns `true` if `sub_key` is the currently open submenu of `menu_key`.
    #[inline]
    pub fn is_submenu_open(&self, menu_key: &str, sub_key: &str) -> bool {
        self.submenus.get(menu_key).map(String::as_str) == Some(sub_key)
    }

    /// Closes any open submenu of `menu_key`.
    pub fn clear_submenu(&mut self, menu_key: &str) {
        if self.submenus.remove(menu_key).is_some() {
            self.bump();
        }
    }

    /// Returns `true` if the rich tooltip keyed `key` is currently open.
    #[inline]
    pub fn is_tooltip_open(&self, key: &str) -> bool {
        self.tooltips.contains(key)
    }

    /// Sets the open state of the rich tooltip keyed `key`.
    pub fn set_tooltip_open(&mut self, key: impl Into<String>, open: bool) {
        let key = key.into();
        let changed = if open {
            self.tooltips.insert(key)
        } else {
            self.tooltips.remove(&key)
        };
        if changed {
            self.bump();
        }
    }
}

/// Initial RPC hook required by the lane contract (no-op for UI primitives).
pub fn start(_s: &mut State) {}

/// Event hook required by the lane contract (no-op for UI primitives).
pub fn on_event(_s: &mut State, _ev: &crate::wire::Event, _tx: &mut Tx) {}

/// Attaches the three portaled overlay host layers (`OVERLAY_MODALS`, `OVERLAY_POPOVERS`,
/// `OVERLAY_TOOLTIPS`) to the window root so dialogs, sheets, popovers, dropdown menus, selects,
/// and rich tooltips render above all page content and escape ancestor overflow clips.
///
/// Even if a caller omits `overlay_hosts`, Rune's [`El::portal`] automatically falls back to
/// mounting portals at the window root layer.
pub fn overlay_hosts(root: El) -> El {
    root.child(
        el().key("ui/host/modals")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .overlay_target(OVERLAY_MODALS)
            .escape_band(EscapeBand::MODAL),
    )
    .child(
        el().key("ui/host/popovers")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .overlay_target(OVERLAY_POPOVERS)
            .escape_band(EscapeBand::POPOVER),
    )
    .child(
        el().key("ui/host/tooltips")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .overlay_target(OVERLAY_TOOLTIPS)
            .escape_band(EscapeBand::TOOLTIP),
    )
}

/// Applies the shadcn tooltip look (`HelpLook`) and default keyboard focus ring (`ring-[3px]
/// ring-ring/50`) to `cx` for the current frame. Call once per `view` build in the app shell.
pub fn configure_cx(cx: &mut Cx<State>) {
    let t = tok(cx);
    cx.help_look(tooltip::tooltip_look(cx));
    cx.focus_ring(3.0, 0.0, t.ring.alpha(0.5));
}

// ---------------------------------------------------------------------------
// Internal Tailwind v4 + styles.css metric & animation helpers
// ---------------------------------------------------------------------------

/// Constructs a `TextStyle` in the app's sans font (`crate::theme::font::SANS`).
#[inline]
pub(crate) fn text_style(size: f32, line_height: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
        .lh(line_height)
        .family(crate::theme::font::SANS)
}

/// Tailwind `text-xs` (12px / 16px, weight 400).
#[inline]
pub(crate) fn text_xs() -> TextStyle {
    text_style(12.0, 16.0, 400.0)
}

/// Tailwind `text-xs font-medium` (12px / 16px, weight 500).
#[inline]
pub(crate) fn text_xs_medium() -> TextStyle {
    text_style(12.0, 16.0, 500.0)
}

/// Tailwind `text-sm` (14px / 20px, weight 400).
#[inline]
pub(crate) fn text_sm() -> TextStyle {
    text_style(14.0, 20.0, 400.0)
}

/// Tailwind `text-sm font-medium` (14px / 20px, weight 500).
#[inline]
pub(crate) fn text_sm_medium() -> TextStyle {
    text_style(14.0, 20.0, 500.0)
}

/// Tailwind `text-sm leading-none font-medium` (14px / 14px, weight 500).
#[inline]
pub(crate) fn text_sm_leading_none_medium() -> TextStyle {
    text_style(14.0, 14.0, 500.0)
}

/// Tailwind `text-base font-semibold` (16px / 24px, weight 600).
#[inline]
pub(crate) fn text_base_semibold() -> TextStyle {
    text_style(16.0, 24.0, 600.0)
}

/// Tailwind `text-lg leading-none font-semibold` (18px / 18px, weight 600).
#[inline]
pub(crate) fn text_lg_leading_none_semibold() -> TextStyle {
    text_style(18.0, 18.0, 600.0)
}

/// Tailwind `rounded-xs` = `0.125rem` = 2px.
#[inline]
pub(crate) const fn radius_xs() -> f32 {
    2.0
}

/// Tailwind `rounded-sm` = `calc(var(--radius) - 4px)` (8px at default 12px `--radius`).
#[inline]
pub(crate) fn radius_sm(t: &Tok) -> f32 {
    (t.radius - 4.0).max(0.0)
}

/// Tailwind `rounded-md` = `calc(var(--radius) - 2px)` (10px at default 12px `--radius`).
#[inline]
pub(crate) fn radius_md(t: &Tok) -> f32 {
    (t.radius - 2.0).max(0.0)
}

/// Tailwind `rounded-lg` = `var(--radius)` (12px).
#[inline]
pub(crate) fn radius_lg(t: &Tok) -> f32 {
    t.radius.max(0.0)
}

/// Tailwind `shadow-xs`: `0 1px 2px 0 rgb(0 0 0 / 0.05)`.
#[inline]
pub(crate) fn shadow_xs() -> Shadow {
    Shadow {
        x: 0.0,
        y: 1.0,
        blur: 2.0,
        spread: 0.0,
        color: Color::BLACK.alpha(0.05),
        inset: false,
    }
}

/// Applies Tailwind `shadow-md`:
/// `0 4px 6px -1px rgb(0 0 0 / 0.1), 0 2px 4px -2px rgb(0 0 0 / 0.1)`.
#[inline]
pub(crate) fn apply_shadow_md(el: El) -> El {
    el.box_shadow(Shadow {
        x: 0.0,
        y: 4.0,
        blur: 6.0,
        spread: -1.0,
        color: Color::BLACK.alpha(0.10),
        inset: false,
    })
    .box_shadow(Shadow {
        x: 0.0,
        y: 2.0,
        blur: 4.0,
        spread: -2.0,
        color: Color::BLACK.alpha(0.10),
        inset: false,
    })
}

/// Applies Tailwind `shadow-lg`:
/// `0 10px 15px -3px rgb(0 0 0 / 0.1), 0 4px 6px -4px rgb(0 0 0 / 0.1)`.
#[inline]
pub(crate) fn apply_shadow_lg(el: El) -> El {
    el.box_shadow(Shadow {
        x: 0.0,
        y: 10.0,
        blur: 15.0,
        spread: -3.0,
        color: Color::BLACK.alpha(0.10),
        inset: false,
    })
    .box_shadow(Shadow {
        x: 0.0,
        y: 4.0,
        blur: 6.0,
        spread: -4.0,
        color: Color::BLACK.alpha(0.10),
        inset: false,
    })
}

/// Tailwind `bg-black/50` overlay backdrop scrim.
#[inline]
pub(crate) fn scrim_color() -> Color {
    Color::BLACK.alpha(0.5)
}

/// Focus ring colour for shadcn controls (`ring-ring/50`, or `ring-destructive/20` / `40` when invalid).
#[inline]
pub(crate) fn control_ring_color(t: &Tok, dark: bool, invalid: bool) -> Color {
    if invalid {
        t.destructive.alpha(if dark { 0.4 } else { 0.2 })
    } else {
        t.ring.alpha(0.5)
    }
}

/// Radix popover / menu / select open+close transition:
/// `fade-in-0 zoom-in-95` + `slide-in-from-{opposite}-2` (`8px`), `fade-out-0 zoom-out-95`.
pub(crate) fn popover_transition(side: Side) -> Transition {
    let (dx, dy) = match side {
        Side::Bottom => (0.0, -8.0), // slide-in-from-top-2
        Side::Top => (0.0, 8.0),     // slide-in-from-bottom-2
        Side::Left => (8.0, 0.0),    // slide-in-from-right-2
        Side::Right => (-8.0, 0.0),  // slide-in-from-left-2
    };
    let enter = Transition::scale(0.95).combined(Transition::offset(dx, dy));
    let exit = Transition::scale(0.95);
    Transition::asymmetric(enter, exit).springs(SpringPair::new(
        Spring::new(0.15, 0.0),
        Spring::new(0.11, 0.0),
    ))
}

/// Radix dialog open+close transition: `duration-200 fade-in-0 zoom-in-95` / `fade-out-0 zoom-out-95`.
pub(crate) fn dialog_transition() -> Transition {
    Transition::scale(0.95).springs(SpringPair::new(
        Spring::new(0.20, 0.0),
        Spring::new(0.16, 0.0),
    ))
}

/// Overlay backdrop fade transition (`fade-in-0` / `fade-out-0`).
pub(crate) fn overlay_fade_transition() -> Transition {
    Transition::opacity().springs(SpringPair::new(
        Spring::new(0.20, 0.0),
        Spring::new(0.16, 0.0),
    ))
}
