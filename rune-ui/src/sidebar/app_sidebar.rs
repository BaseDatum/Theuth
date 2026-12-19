//! Desktop left sidebar frame (expanded + 56 pt icon rail), drag-resize handle, and shortcuts.
//!
//! Ports `components/ui/sidebar.tsx`, `components/ui/resize-handle.tsx`, and
//! `components/sidebar/AppSidebar.tsx`.
//! Owned by the `sidebar-shell` lane.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, Drag, El, Key, KeyEvent, Orientation, Phase, ScrollSpec, Side, Tx,
    col, el, row, text,
};

use crate::app::{Route, State};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::new_chat::sidebar_toggle::sidebar_toggle_icon;
use crate::sidebar::attention_badge::attention_badge;
use crate::sidebar::chrome::{
    has_new_chat_on_machines, is_glass, mod_key_prefix, new_chat_on_menu, sidebar_nav_item,
    sidebar_nav_row, sidebar_row_actions, sidebar_row_actions_at, sidebar_search_trigger,
};
use crate::sidebar::engine_switcher::{engine_switcher, has_multiple_engines};
use crate::theme::{text_xs, tok, weight};
use crate::ui::{
    OVERLAY_POPOVERS, TooltipOptions, apply_shadow_md, popover_transition, tooltip_with,
};

pub const SIDEBAR_WIDTH_DEFAULT: f32 = 256.0;
pub const SIDEBAR_WIDTH_MIN: f32 = 192.0;
pub const SIDEBAR_WIDTH_MAX: f32 = 448.0;
pub const SIDEBAR_WIDTH_ICON: f32 = 56.0;

const RESIZE_STEP_KEY: f32 = 16.0;

/// State owned by the `sidebar-shell` lane (`State::sidebar.shell`).
pub struct ShellState {
    pub open: bool,
    pub rail_enabled: bool,
    pub width: f32,
    pub dragging: bool,
    pub new_chat_on_open: bool,
    pub engine_menu_open: bool,
    pub update_ready: bool,
    pub app_version: String,
    pub active_nav_stub: Option<String>,
    // Private animation & rich RailTip hover card state (allowed by CONTRACT.md).
    pub(crate) display_width: f32,
    last_anim_s: f64,
    rail_tip_key: Option<String>,
    rail_tip_in_trigger: bool,
    rail_tip_in_card: bool,
    rail_tip_close_ms: Option<u64>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            open: true,
            rail_enabled: true,
            width: SIDEBAR_WIDTH_DEFAULT,
            dragging: false,
            new_chat_on_open: false,
            engine_menu_open: false,
            update_ready: false,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            active_nav_stub: None,
            display_width: SIDEBAR_WIDTH_DEFAULT,
            last_anim_s: 0.0,
            rail_tip_key: None,
            rail_tip_in_trigger: false,
            rail_tip_in_card: false,
            rail_tip_close_ms: None,
        }
    }
}

impl ShellState {
    /// Snap the animated display width immediately (used on initial hydration and drag-resize).
    pub(crate) fn set_display_width_immediate(&mut self, w: f32) {
        self.display_width = w;
        self.last_anim_s = 0.0;
    }

    pub(crate) fn target_width(&self) -> f32 {
        if self.open {
            self.width.clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)
        } else if self.rail_enabled {
            SIDEBAR_WIDTH_ICON
        } else {
            0.0
        }
    }

    fn effective_width(&self) -> f32 {
        let target = self.target_width();
        if rune::is_headless() || self.dragging {
            target
        } else {
            self.display_width
        }
    }
}

/// Tick sidebar collapse/expand width animation and rich `RailTip` hover grace.
pub(crate) fn poll(s: &mut State, now: f64, now_ms: u64) -> bool {
    let mut changed = false;

    // 1. Rich RailTip hover card grace timer (150 ms after leaving trigger + card).
    if s.sidebar.shell.open
        || s.sidebar.rail.open_popover.is_some()
        || s.sidebar.library.open
        || s.sidebar.spaces.popover_open
    {
        s.sidebar.shell.rail_tip_in_trigger = false;
        s.sidebar.shell.rail_tip_in_card = false;
        s.sidebar.shell.rail_tip_close_ms = None;
        if s.sidebar.shell.rail_tip_key.take().is_some() {
            changed = true;
        }
    } else if let Some(since) = s.sidebar.shell.rail_tip_close_ms {
        if s.sidebar.shell.rail_tip_in_trigger || s.sidebar.shell.rail_tip_in_card {
            s.sidebar.shell.rail_tip_close_ms = None;
        } else if now_ms.saturating_sub(since) >= crate::sidebar::rail::CLOSE_DELAY_MS {
            s.sidebar.shell.rail_tip_close_ms = None;
            if s.sidebar.shell.rail_tip_key.take().is_some() {
                changed = true;
            }
        }
    }

    // 2. Smooth width transition on collapse/expand (skipped in headless snapshots and while dragging).
    let target = s.sidebar.shell.target_width();
    if rune::is_headless() || s.sidebar.shell.dragging {
        s.sidebar.shell.display_width = target;
        s.sidebar.shell.last_anim_s = now;
        return changed;
    }

    let diff = target - s.sidebar.shell.display_width;
    if diff.abs() < 0.5 {
        if (s.sidebar.shell.display_width - target).abs() > f32::EPSILON {
            s.sidebar.shell.display_width = target;
            changed = true;
        }
        s.sidebar.shell.last_anim_s = now;
    } else {
        let dt = if s.sidebar.shell.last_anim_s > 0.0 {
            (now - s.sidebar.shell.last_anim_s).clamp(0.004, 0.05) as f32
        } else {
            1.0 / 60.0
        };
        s.sidebar.shell.last_anim_s = now;
        let alpha = 1.0 - (-18.0 * dt).exp();
        s.sidebar.shell.display_width += diff * alpha;
        if (target - s.sidebar.shell.display_width).abs() < 0.5 {
            s.sidebar.shell.display_width = target;
        }
        changed = true;
    }

    changed
}

/// Earliest millisecond delta until sidebar width animation or RailTip close grace ticks,
/// or `None` when idle.
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if !rune::is_headless()
        && !s.sidebar.shell.dragging
        && (s.sidebar.shell.target_width() - s.sidebar.shell.display_width).abs() >= 0.5
    {
        return Some(16);
    }
    if !s.sidebar.shell.open
        && s.sidebar.rail.open_popover.is_none()
        && !s.sidebar.library.open
        && !s.sidebar.spaces.popover_open
        && let Some(since) = s.sidebar.shell.rail_tip_close_ms
    {
        let rem = crate::sidebar::rail::CLOSE_DELAY_MS
            .saturating_sub(now_ms.saturating_sub(since))
            .max(1);
        return Some(rem);
    }
    None
}

/// Close transient sidebar menus and popovers (used on toggle, navigation, and Escape).
fn close_transient_menus(s: &mut State) {
    s.sidebar.shell.engine_menu_open = false;
    s.sidebar.shell.new_chat_on_open = false;
    s.sidebar.shell.rail_tip_key = None;
    s.sidebar.shell.rail_tip_in_trigger = false;
    s.sidebar.shell.rail_tip_in_card = false;
    s.sidebar.shell.rail_tip_close_ms = None;
    crate::sidebar::session_menu::close_session_menu(s);
    s.sidebar.list.project_menu_target = None;
    s.sidebar.list.elsewhere_menu_open = false;
    crate::sidebar::rail::close_popover(s);
    crate::sidebar::workspaces::close_popover(s);
    s.sidebar.library.close_reset();
    s.sidebar.desks.deck_menu_id = None;
}

fn cancel_sidebar_hover_wakes(tx: &mut Tx) {
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
}

/// Toggle expanded <-> collapsed icon rail (and sync `s.new_chat` header flags).
pub fn toggle(s: &mut State, tx: &mut Tx) {
    let next = !s.sidebar.shell.open;
    close_transient_menus(s);
    cancel_sidebar_hover_wakes(tx);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
    set_open(s, next);
}

/// Explicitly set open/collapsed state, sync `s.new_chat` header flags, and persist device state.
pub fn set_open(s: &mut State, open: bool) {
    s.sidebar.shell.open = open;
    let target = s.sidebar.shell.target_width();
    s.sidebar.shell.set_display_width_immediate(target);
    s.panes.ws.first_panel_start_inset = crate::panes::lib_tile_shell::corner_tab_inset(s);
    crate::sidebar::sync_header_flags(s);
    crate::sidebar::prefs::save_state(s);
}

/// Window-level key preview handler:
/// - `⌘B` / `Ctrl+B` or `⇧⌘S` / `Ctrl+Shift+S`: toggle sidebar expanded/collapsed
/// - `⌘N` / `Ctrl+N`: navigate to `Route::NewChat`
/// - `⌘K` / `Ctrl+K`: stubbed search dialog notice
/// - `⌘\`` / `Ctrl+\``: toggle `WorkspaceSwitcherDialog`
/// - `⌘1`..=`⌘9` (when no text input is focused): switch Space by index
/// - `Escape`: dismiss open sidebar popovers/menus/inline rename and clear multi-selection
///   (returns `false` so Rune's `EscapeBand` and composer still run)
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if (ev.is_command('b') && !ev.mods.shift && !ev.mods.alt)
        || (ev.is_command('s') && ev.mods.shift && !ev.mods.alt)
    {
        toggle(s, tx);
        return true;
    }

    if ev.is_command('n') && !ev.mods.shift && !ev.mods.alt {
        s.sidebar.shell.active_nav_stub = None;
        crate::app::navigate(s, Route::NewChat, tx);
        return true;
    }

    if ev.is_command('k') && !ev.mods.shift && !ev.mods.alt {
        s.new_chat.status_notice = Some("TODO: search dialog not yet ported".to_owned());
        return true;
    }

    if ev.is_command('`') && !ev.mods.shift && !ev.mods.alt {
        if s.sidebar.spaces.switcher_open {
            crate::sidebar::workspaces::close_switcher(s);
        } else {
            crate::sidebar::workspaces::open_switcher(s);
        }
        return true;
    }

    if let Key::Command(ch @ '1'..='9') = ev.key {
        if !tx.text_focused() && !ev.mods.shift && !ev.mods.alt {
            let idx = (ch as u8 - b'1') as usize;
            return crate::sidebar::workspaces::switch_space_by_index(s, idx, tx);
        }
    }

    if ev.key == Key::Escape {
        if s.sidebar.item.editing_id.is_some() {
            crate::sidebar::session_item::cancel_rename(s);
        }
        if !s.sidebar.list.selected_ids.is_empty() && !s.sidebar.list.bulk_delete_open {
            crate::sidebar::select_bar::clear_selection(s);
        }
        close_transient_menus(s);
        cancel_sidebar_hover_wakes(tx);
        return false;
    }

    false
}

/// Render the desktop sidebar (expanded or collapsed 56 pt rail) plus shared sidebar portals.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    if s.sidebar.shell.open {
        expanded_sidebar(s, cx)
    } else if s.sidebar.shell.rail_enabled {
        collapsed_rail(s, cx)
    } else {
        el().key("sidebar/closed")
            .w(0.0)
            .h_full()
            .inert()
            .a11y_hidden()
    }
}

/// Utility ghost icon button (`32×32` in expanded header, `36×36` on collapsed rail).
#[allow(clippy::too_many_arguments)]
fn header_icon_button(
    cx: &Cx<State>,
    key: &str,
    size: f32,
    label: String,
    tip: String,
    tip_side: Side,
    icon: El,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(size, size)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(on_press)
        .child(icon);

    tooltip_with(btn, tip, TooltipOptions::default().side(tip_side))
}

/// `36×36` navigation icon button used inside the collapsed 56 pt icon rail (`RAIL_ITEM` + rich
/// `RailTip` hover card with split-pane & new-window mini-actions from `AppSidebar.tsx:140-168`).
#[allow(clippy::too_many_arguments)]
fn rail_nav_button(
    s: &State,
    cx: &Cx<State>,
    key: &str,
    label: &str,
    tip: String,
    active: bool,
    icon: El,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let pill = if glass { t.lg_pill } else { t.sidebar_accent };
    let radius = if glass { 8.0 } else { 10.0 };

    let key_enter = key.to_owned();
    let key_leave = key.to_owned();
    let other_popover_open = s.sidebar.rail.open_popover.is_some()
        || s.sidebar.library.open
        || s.sidebar.spaces.popover_open;
    let tip_open =
        !other_popover_open && s.sidebar.shell.rail_tip_key.as_deref() == Some(key);

    let btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(36.0, 36.0)
        .center()
        .radius(radius)
        .fill(if active { pill } else { Color::TRANSPARENT })
        .hover_fill(pill)
        .press_fill(pill)
        .hover_delays(
            Duration::from_millis(120),
            Duration::from_millis(crate::sidebar::rail::CLOSE_DELAY_MS),
        )
        .on_hover_change(move |st: &mut State, inside: bool, tx: &mut Tx| {
            if inside {
                st.sidebar.shell.rail_tip_in_trigger = true;
                st.sidebar.shell.rail_tip_close_ms = None;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
                if st.sidebar.rail.open_popover.is_none()
                    && !st.sidebar.library.open
                    && !st.sidebar.spaces.popover_open
                {
                    if st.sidebar.shell.rail_tip_key.as_deref() != Some(key_enter.as_str()) {
                        st.sidebar.shell.rail_tip_key = Some(key_enter.clone());
                    } else {
                        tx.live_only();
                    }
                } else {
                    tx.live_only();
                }
            } else if st.sidebar.shell.rail_tip_key.as_deref() == Some(key_leave.as_str()) {
                st.sidebar.shell.rail_tip_in_trigger = false;
                if !st.sidebar.shell.rail_tip_in_card {
                    st.sidebar.shell.rail_tip_key = None;
                    st.sidebar.shell.rail_tip_close_ms = None;
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
                } else {
                    tx.live_only();
                }
            } else {
                tx.live_only();
            }
        })
        .on_press(move |st: &mut State, tx: &mut Tx| {
            st.sidebar.shell.rail_tip_key = None;
            st.sidebar.shell.rail_tip_in_trigger = false;
            st.sidebar.shell.rail_tip_in_card = false;
            st.sidebar.shell.rail_tip_close_ms = None;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
            on_press(st, tx);
        })
        .child(icon);

    if !tip_open {
        return btn;
    }

    // Rich `RailTip` hover card (`px-2.5 py-1 text-xs font-medium shadow-md`, label + split/window actions).
    let name_pane = label.to_owned();
    let name_win = label.to_owned();
    let dark = cx.system_dark();
    let mini_hover = if dark { t.accent.alpha(0.5) } else { t.accent };

    let split_btn = el()
        .key(format!("{key}/tip/pane"))
        .role("button")
        .label(format!("Open {label} in split pane"))
        .size(22.0, 22.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(mini_hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help("Open in split pane")
        .on_press(move |st: &mut State, tx: &mut Tx| {
            st.sidebar.shell.rail_tip_key = None;
            st.sidebar.shell.rail_tip_in_trigger = false;
            st.sidebar.shell.rail_tip_in_card = false;
            st.sidebar.shell.rail_tip_close_ms = None;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
            st.new_chat.status_notice = Some(format!(
                "TODO: open {name_pane} in split pane (split panes not yet ported)"
            ));
        })
        .child(icons::columns_2(12.0, t.fg_secondary));

    let win_btn = el()
        .key(format!("{key}/tip/window"))
        .role("button")
        .label(format!("Open {label} in new window"))
        .size(22.0, 22.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(mini_hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help("Open in new window")
        .on_press(move |st: &mut State, tx: &mut Tx| {
            st.sidebar.shell.rail_tip_key = None;
            st.sidebar.shell.rail_tip_in_trigger = false;
            st.sidebar.shell.rail_tip_in_card = false;
            st.sidebar.shell.rail_tip_close_ms = None;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
            st.new_chat.status_notice = Some(format!(
                "TODO: open {name_win} in new window (pop-out windows not yet ported)"
            ));
        })
        .child(icons::external_link(12.0, t.fg_secondary));

    let card = apply_shadow_md(
        row()
            .key(format!("{key}/tip/card"))
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(4.0)
            .radius(8.0)
            .fill(t.popover)
            .border(1.0, t.border)
            .on_hover_change(|st: &mut State, inside: bool, tx: &mut Tx| {
                st.sidebar.shell.rail_tip_in_card = inside;
                if inside {
                    st.sidebar.shell.rail_tip_close_ms = None;
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_TIP);
                } else if !st.sidebar.shell.rail_tip_in_trigger {
                    st.sidebar.shell.rail_tip_close_ms = Some(now_ms());
                    tx.wake_after_key(
                        crate::bg::wake_keys::SIDEBAR_RAIL_TIP,
                        Duration::from_millis(crate::sidebar::rail::CLOSE_DELAY_MS),
                    );
                }
                tx.live_only();
            })
            .child(
                text(tip)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.popover_foreground),
            )
            .child(row().items_center().gap(2.0).child(split_btn).child(win_btn)),
    )
    .transition(popover_transition(Side::Right))
    .anchored_fit(key.to_owned(), Side::Right, Align::Center, 8.0)
    .anchored_margin(8.0)
    .anchored_round();

    btn.portal(OVERLAY_POPOVERS, card)
}

/// Right-edge drag-resize handle overlapping the sidebar's right border.
///
/// Ports `components/ui/resize-handle.tsx`:
/// - `8 pt` hit target overlapping the border (`right: -4.0`)
/// - `Cursor::ResizeColumn`
/// - Drag tracks initial width in `drag.data`, clamps to `SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX`
/// - Double-click resets to `SIDEBAR_WIDTH_DEFAULT` (`256.0`)
/// - Keyboard `Left`/`Right` adjusts by `±16 pt`
fn resize_handle(s: &State, cx: &Cx<State>) -> El {
    let t = tok(cx);
    let dragging = s.sidebar.shell.dragging;

    let mut hairline = el()
        .key("sidebar/resize-handle/bar")
        .w(2.0)
        .h_full()
        .radius(1.0)
        .fill(if dragging {
            t.sidebar_ring.alpha(0.65)
        } else {
            t.sidebar_ring.alpha(0.45)
        })
        .inert()
        .a11y_hidden();

    if !dragging {
        hairline = hairline.group_opacity(0.0, 1.0);
    }

    el().key("sidebar/resize-handle")
        .role("separator")
        .orientation(Orientation::Vertical)
        .label("Resize sidebar")
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(6.0)
        .center()
        .focusable(true)
        .hover_group()
        .cursor(Cursor::ResizeColumn)
        .on_drag(|st: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
            Phase::Down => {
                drag.data = st.sidebar.shell.width;
                st.sidebar.shell.dragging = true;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
            }
            Phase::Move => {
                let next = (drag.data + drag.dx).clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                if (next - st.sidebar.shell.width).abs() < f32::EPSILON
                    && (next - st.sidebar.shell.display_width).abs() < f32::EPSILON
                {
                    tx.live_only();
                } else {
                    st.sidebar.shell.width = next;
                    st.sidebar.shell.display_width = next;
                }
            }
            Phase::Up => {
                st.sidebar.shell.dragging = false;
                st.sidebar.shell.display_width = st.sidebar.shell.width;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
                crate::sidebar::prefs::save_state(st);
            }
        })
        .on_double_press(|st: &mut State, tx: &mut Tx| {
            st.sidebar.shell.width = SIDEBAR_WIDTH_DEFAULT;
            st.sidebar.shell.display_width = SIDEBAR_WIDTH_DEFAULT;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
            crate::sidebar::prefs::save_state(st);
        })
        .on_key(|st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
            Key::Left => {
                let next = (st.sidebar.shell.width - RESIZE_STEP_KEY)
                    .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                st.sidebar.shell.width = next;
                st.sidebar.shell.display_width = next;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
                crate::sidebar::prefs::save_state(st);
                true
            }
            Key::Right => {
                let next = (st.sidebar.shell.width + RESIZE_STEP_KEY)
                    .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                st.sidebar.shell.width = next;
                st.sidebar.shell.display_width = next;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_WIDTH);
                crate::sidebar::prefs::save_state(st);
                true
            }
            _ => false,
        })
        .child(hairline)
}

static SIDEBAR_MEMO_NONCE: AtomicU64 = AtomicU64::new(1);

/// Exhaustive cache version for [`expanded_sidebar`].
///
/// Any transient sidebar menu, dialog, inline rename, drag-resize, bulk-selection, or width
/// animation bypasses the cache via a monotonic nonce so interactive overlays never go stale.
fn expanded_sidebar_memo_version(s: &State, cx: &Cx<State>) -> u64 {
    let width = s
        .sidebar
        .shell
        .width
        .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
    let anim_w = s.sidebar.shell.effective_width();
    let any_transient = rune::is_headless()
        || s.sidebar.shell.dragging
        || s.sidebar.shell.new_chat_on_open
        || s.sidebar.shell.engine_menu_open
        || (anim_w - width).abs() >= 0.5
        || s.sidebar.item.editing_id.is_some()
        || s.sidebar.menu.open_target.is_some()
        || s.sidebar.menu.delete_confirm_id.is_some()
        || s.sidebar.menu.busy
        || s.sidebar.list.project_menu_target.is_some()
        || s.sidebar.list.elsewhere_menu_open
        || s.sidebar.list.bulk_delete_open
        || s.sidebar.list.bulk_busy
        || !s.sidebar.list.selected_ids.is_empty()
        || s.sidebar.desks.deck_menu_id.is_some()
        || s.sidebar.desks.opening_agent.is_some()
        || s.sidebar.spaces.popover_open
        || s.sidebar.spaces.switcher_open
        || s.sidebar.spaces.editor_open
        || s.sidebar.spaces.archive_confirm_id.is_some()
        || s.sidebar.spaces.delete_confirm_id.is_some()
        || s.sidebar.library.open
        || s.panes.sidebar_drag.is_some()
        || s.pickers.style_dialog_project.is_some();
    if any_transient {
        return SIDEBAR_MEMO_NONCE.fetch_add(1, Ordering::Relaxed);
    }

    let mut h = DefaultHasher::new();
    0x51DE_BA21u64.hash(&mut h);
    cx.system_dark().hash(&mut h);
    cx.system_reduced_transparency().hash(&mut h);
    cx.system_reduced_motion().hash(&mut h);

    // Shell + route + connection + global metadata read by sidebar.
    width.to_bits().hash(&mut h);
    s.sidebar.shell.active_nav_stub.hash(&mut h);
    s.sidebar.shell.update_ready.hash(&mut h);
    s.sidebar.shell.app_version.hash(&mut h);
    match &s.route {
        Route::NewChat => 0u8.hash(&mut h),
        Route::Session(id) => {
            1u8.hash(&mut h);
            id.hash(&mut h);
        }
        Route::View(path) => {
            2u8.hash(&mut h);
            path.hash(&mut h);
        }
    }
    std::mem::discriminant(&s.conn).hash(&mut h);
    s.new_chat.can_popout.hash(&mut h);
    s.meta.default_model.hash(&mut h);

    // Sidebar session store (O(active), never scans all sessions).
    // NOTE: Do NOT hash `st.now_ms` (updated on every poll() tick); relative-time updates bump
    // `st.last_tick_ms` and `st.rows_version` once per minute instead.
    let st = &s.sidebar.store;
    st.rows_version.hash(&mut h);
    st.sessions.len().hash(&mut h);
    st.loading.hash(&mut h);
    st.error.hash(&mut h);
    st.running_elsewhere.hash(&mut h);
    st.attention.len().hash(&mut h);
    s.panes.focused.hash(&mut h);
    st.activities.len().hash(&mut h);
    for (id, act) in &st.activities {
        id.hash(&mut h);
        std::mem::discriminant(act).hash(&mut h);
    }
    st.pending.len().hash(&mut h);
    for (id, p) in &st.pending {
        id.hash(&mut h);
        (p.approvals, p.asks, p.jobs, p.ptys, p.reminders).hash(&mut h);
    }
    st.unread.len().hash(&mut h);
    for id in &st.unread {
        id.hash(&mut h);
    }
    st.active_roots.len().hash(&mut h);
    for id in &st.active_roots {
        id.hash(&mut h);
    }

    // List + agent tree flags.
    s.sidebar.list.archived_open.hash(&mut h);
    s.sidebar.list.collapsed_projects.len().hash(&mut h);
    for p in &s.sidebar.list.collapsed_projects {
        p.hash(&mut h);
    }
    s.sidebar.tree.expanded_roots.len().hash(&mut h);
    for id in &s.sidebar.tree.expanded_roots {
        id.hash(&mut h);
        if let Some(agents) = s.sidebar.tree.agents_by_root.get(id) {
            agents.len().hash(&mut h);
            for a in agents {
                a.id.hash(&mut h);
                std::mem::discriminant(&a.state).hash(&mut h);
                a.last.hash(&mut h);
            }
        }
        if let Some(cost) = s.sidebar.tree.costs_by_root.get(id) {
            cost.children.len().hash(&mut h);
            cost.direct.calls.hash(&mut h);
            cost.descendants.calls.hash(&mut h);
            cost.direct.returned.len().hash(&mut h);
            cost.descendants.returned.len().hash(&mut h);
        }
    }
    s.sidebar.tree.show_all_roots.len().hash(&mut h);
    s.sidebar.tree.loading_roots.len().hash(&mut h);
    s.sidebar.tree.agents_by_root.len().hash(&mut h);
    s.sidebar.tree.costs_by_root.len().hash(&mut h);

    // Desks & pinned decks.
    s.sidebar.desks.loading.hash(&mut h);
    s.sidebar.desks.active_desk_agent.hash(&mut h);
    s.sidebar.desks.agents.len().hash(&mut h);
    for a in &s.sidebar.desks.agents {
        a.file.name.hash(&mut h);
        a.desk.hash(&mut h);
        a.open_tasks.hash(&mut h);
        a.held_wakes.hash(&mut h);
        std::mem::discriminant(&a.status).hash(&mut h);
    }
    s.sidebar.desks.decks.len().hash(&mut h);
    for d in &s.sidebar.desks.decks {
        d.id.hash(&mut h);
        d.title.hash(&mut h);
        d.project.hash(&mut h);
        d.stale.hash(&mut h);
        d.updated_ms.hash(&mut h);
        d.pin.is_some().hash(&mut h);
        std::mem::discriminant(&d.state).hash(&mut h);
    }

    // Spaces + library summary.
    s.sidebar.spaces.sync_epoch.hash(&mut h);
    s.sidebar.spaces.remote_archived_banner.hash(&mut h);
    s.sidebar.spaces.remote_notice.hash(&mut h);
    s.sidebar.library.user_terminals.len().hash(&mut h);

    // Pickers state read by sidebar (lenses, projects, styles, mesh).
    s.pickers.active_lens_id.hash(&mut h);
    s.pickers.lenses.len().hash(&mut h);
    for l in &s.pickers.lenses {
        l.id.hash(&mut h);
        l.name.hash(&mut h);
        l.icon.hash(&mut h);
        l.color.hash(&mut h);
        l.archived.hash(&mut h);
        l.projects.as_ref().map(Vec::len).hash(&mut h);
    }
    s.pickers.projects.len().hash(&mut h);
    for p in &s.pickers.projects {
        p.name.hash(&mut h);
        p.status.hash(&mut h);
        p.icon.hash(&mut h);
        p.color.hash(&mut h);
    }
    s.pickers.project_styles.len().hash(&mut h);
    for (k, v) in &s.pickers.project_styles {
        k.hash(&mut h);
        v.color.hash(&mut h);
        v.icon.hash(&mut h);
    }
    has_multiple_engines(s).hash(&mut h);
    has_new_chat_on_machines(s).hash(&mut h);
    if let Some(m) = s.pickers.mesh.as_ref() {
        1u8.hash(&mut h);
        m.self_name.hash(&mut h);
        m.peers.len().hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    s.pickers.peer_sync.len().hash(&mut h);

    // Keep cached hashes strictly disjoint from low `SIDEBAR_MEMO_NONCE` bypass values.
    h.finish() | (1u64 << 63)
}

/// Expanded desktop sidebar (`SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX`, default `256.0`).
fn expanded_sidebar(s: &State, cx: &mut Cx<State>) -> El {
    let version = expanded_sidebar_memo_version(s, cx);
    rune::memo("sidebar/root", version, || expanded_sidebar_body(s, cx))
}

fn expanded_sidebar_body(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let bg = if glass {
        t.lg_base.alpha(t.lg_alpha_sidebar)
    } else {
        t.sidebar
    };
    let border_col = if glass {
        t.lg_hairline
    } else {
        t.sidebar_border
    };
    let width = s
        .sidebar
        .shell
        .width
        .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);

    let active_stub = s.sidebar.shell.active_nav_stub.as_deref();
    let chat_active = s.route == Route::NewChat && active_stub.is_none();

    // ── Header (`h-[52px]`, `pl-[82px]` on macOS for clean traffic-light clearance while fitting host names) ──
    let header_pl = if cfg!(target_os = "macos") { 82.0 } else { 8.0 };
    let mut left_slot = row()
        .key("sidebar/header/left")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .items_center()
        .clip_x();

    if has_multiple_engines(s) {
        left_slot = left_slot.child(engine_switcher(s, cx, false));
    }

    // Window drag region ONLY on the empty flex spacer — never on buttons!
    left_slot = left_slot.child(
        el().key("sidebar/header/drag")
            .grow(1.0)
            .shrink()
            .h_full()
            .min_w(0.0)
            .window_drag(),
    );

    // Exact match for React `<div className="ml-auto flex shrink-0 items-center">` (0 gap).
    let actions_cluster = row()
        .key("sidebar/header/actions")
        .items_center()
        .child(sidebar_search_trigger(s, cx, "sidebar/search", false))
        .child(header_icon_button(
            cx,
            "sidebar/broadcast",
            32.0,
            "Broadcast".to_owned(),
            "Broadcast…".to_owned(),
            Side::Bottom,
            icons::rss(18.0, t.fg_secondary).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.new_chat.status_notice =
                    Some("TODO: broadcast dialog not yet ported".to_owned());
            },
        ))
        .child(header_icon_button(
            cx,
            "sidebar/collapse",
            32.0,
            "Collapse sidebar".to_owned(),
            format!("Collapse sidebar ({}B)", mod_key_prefix()),
            Side::Bottom,
            sidebar_toggle_icon(false, 20.0, t.fg_secondary).group_color(t.foreground),
            |st: &mut State, tx: &mut Tx| {
                toggle(st, tx);
            },
        ));

    let header = row()
        .key("sidebar/header")
        .w_full()
        .min_w(0.0)
        .h(52.0)
        .items_center()
        .pl(header_pl)
        .pr(6.0)
        .py(8.0)
        .clip_x()
        .child(left_slot)
        .child(actions_cluster);

    // ── Top Navigation Menu (`px-1.5 gap-1`) ──
    let nav_icon_col = |active: bool| {
        if active {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        }
    };

    let inbox_active = active_stub == Some("inbox");
    let inbox_badge = attention_badge(s, cx, false);
    let inbox_row = sidebar_nav_item(
        "sidebar/nav/inbox",
        sidebar_nav_row(
            cx,
            "sidebar/nav/inbox",
            icons::bird(16.0, nav_icon_col(inbox_active)),
            "Inbox",
            inbox_active,
            inbox_badge,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("inbox".to_owned());
                st.new_chat.status_notice = Some("TODO: Inbox view not yet ported".to_owned());
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/inbox/actions",
            "/inbox",
            "Inbox",
        )),
        None,
    );

    let has_machines = has_new_chat_on_machines(s);
    let chat_shortcut = text(format!("{}N", mod_key_prefix()))
        .font(text_xs(weight::NORMAL))
        .color(t.fg_tertiary)
        .a11y_hidden();
    let chat_row = sidebar_nav_item(
        "sidebar/nav/chat",
        sidebar_nav_row(
            cx,
            "sidebar/nav/chat",
            icons::message_circle(16.0, nav_icon_col(chat_active)),
            "Chat",
            chat_active,
            Some(chat_shortcut),
            |st: &mut State, tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = None;
                crate::app::navigate(st, Route::NewChat, tx);
            },
        ),
        Some(sidebar_row_actions_at(
            cx,
            "sidebar/nav/chat/actions",
            "/new",
            "Chat",
            if has_machines { 28.0 } else { 4.0 },
        )),
        if has_machines {
            Some(new_chat_on_menu(s, cx))
        } else {
            None
        },
    );

    let task_active = active_stub == Some("task");
    let task_row = sidebar_nav_item(
        "sidebar/nav/task",
        sidebar_nav_row(
            cx,
            "sidebar/nav/task",
            icons::hourglass(16.0, nav_icon_col(task_active)),
            "Task",
            task_active,
            None,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("task".to_owned());
                st.new_chat.status_notice = Some("TODO: Tasks view not yet ported".to_owned());
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/task/actions",
            "/tasks",
            "Tasks",
        )),
        None,
    );

    let agents_active = active_stub == Some("agents");
    let agents_row = sidebar_nav_item(
        "sidebar/nav/agents",
        sidebar_nav_row(
            cx,
            "sidebar/nav/agents",
            icons::feather(16.0, nav_icon_col(agents_active)),
            "Agents",
            agents_active,
            None,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("agents".to_owned());
                st.new_chat.status_notice = Some("TODO: Agents view not yet ported".to_owned());
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/agents/actions",
            "/agents",
            "Agents",
        )),
        None,
    );

    let projects_active = active_stub == Some("projects");
    let projects_row = sidebar_nav_item(
        "sidebar/nav/projects",
        sidebar_nav_row(
            cx,
            "sidebar/nav/projects",
            icons::pyramid(16.0, nav_icon_col(projects_active)),
            "Projects",
            projects_active,
            None,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("projects".to_owned());
                st.new_chat.status_notice = Some("TODO: Projects view not yet ported".to_owned());
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/projects/actions",
            "/projects",
            "Projects",
        )),
        None,
    );

    let vault_active = matches!(
        &s.route,
        Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/")
    );
    let vault_row = sidebar_nav_item(
        "sidebar/nav/vault",
        sidebar_nav_row(
            cx,
            "sidebar/nav/vault",
            icons::vault(16.0, nav_icon_col(vault_active)),
            "Vault",
            vault_active,
            None,
            |st: &mut State, tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = None;
                crate::app::navigate_view(st, "/secrets", tx);
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/vault/actions",
            "/vault",
            "Vault",
        )),
        None,
    );

    let mut top_nav = col()
        .key("sidebar/nav")
        .w_full()
        .px(6.0)
        .pb(4.0)
        .gap(4.0)
        .child(inbox_row)
        .child(crate::sidebar::workspaces::workspace_row(s, cx))
        .child(chat_row)
        .child(task_row)
        .child(agents_row)
        .child(projects_row)
        .child(crate::sidebar::library_popover::library_row(s, cx))
        .child(vault_row);

    if let Some(pinned_decks_el) = crate::sidebar::pinned_decks::pinned_decks_rows(s, cx) {
        top_nav = top_nav.child(pinned_decks_el);
    }

    if let Some(desks_el) = crate::sidebar::desks::desks_section(s, cx) {
        top_nav = top_nav.child(desks_el);
    }

    // ── Flexible Scrollable Middle (`SidebarContent`: nav + decks + desks + virtualized chats) ──
    let sessions_wrap = col()
        .key("sidebar/sessions-wrap")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(crate::sidebar::session_list::session_list_with_header(
            s,
            cx,
            Some(top_nav),
        ));

    // ── Pinned Bottom Footer (Settings + version + update dot) ──
    let settings_active = active_stub == Some("settings");
    let mut settings_trailing = row().items_center().gap(6.0).child(
        text(format!("v{}", s.sidebar.shell.app_version))
            .font(text_xs(weight::NORMAL))
            .color(t.fg_tertiary),
    );
    if s.sidebar.shell.update_ready {
        settings_trailing = settings_trailing.child(
            el().key("sidebar/settings/update-dot")
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.status_info_fg)
                .a11y_hidden(),
        );
    }

    let settings_row = sidebar_nav_item(
        "sidebar/nav/settings",
        sidebar_nav_row(
            cx,
            "sidebar/nav/settings",
            icons::settings_2(16.0, nav_icon_col(settings_active)),
            "Settings",
            settings_active,
            Some(settings_trailing),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("settings".to_owned());
                st.new_chat.status_notice = Some("TODO: Settings view not yet ported".to_owned());
            },
        ),
        Some(sidebar_row_actions(
            cx,
            "sidebar/nav/settings/actions",
            "/settings",
            "Settings",
        )),
        None,
    );

    let footer = col()
        .key("sidebar/footer")
        .w_full()
        .px(6.0)
        .py(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], border_col)
        .child(settings_row);

    let anim_w = s.sidebar.shell.effective_width();
    let animating_w = (anim_w - width).abs() >= 0.5;
    let mut inner = col()
        .key("sidebar/inner")
        .h_full()
        .min_h(0.0);
    inner = if animating_w {
        inner.w((width - 1.0).max(0.0))
    } else {
        inner.w_full()
    };
    inner = inner
        .child(header)
        .child(sessions_wrap);

    if let Some(bar) = crate::sidebar::select_bar::select_bar(s, cx) {
        inner = inner.child(bar);
    }

    inner = inner.child(footer);

    // Mount outer sidebar shell + right-edge ResizeHandle + shared sidebar portals once at root.
    // Note: `rune::memo("sidebar/root", ...)` assigns the `"sidebar/root"` key to this root.
    let mut shell = el()
        .w(anim_w)
        .h_full()
        .min_h(0.0)
        .fill(bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], border_col);
    if animating_w {
        shell = shell.clip_x();
    }
    shell
        .child(inner)
        .child(resize_handle(s, cx))
        .child(crate::sidebar::session_menu::session_menu_portal(s, cx))
        .child(crate::sidebar::session_menu::delete_session_dialog(s, cx))
        .child(crate::sidebar::project_header::project_menu_portal(s, cx))
        .child(crate::sidebar::select_bar::bulk_delete_dialog(s, cx))
        .child(crate::sidebar::workspace_switcher::workspace_switcher_dialog(s, cx))
        .child(crate::sidebar::workspace_switcher::space_editor_dialog(s, cx))
        .child(crate::new_chat::pickers::project_style::project_style_dialog(s, cx))
}

fn collapsed_rail_memo_version(s: &State, cx: &Cx<State>) -> u64 {
    let anim_w = s.sidebar.shell.effective_width();
    let any_transient = rune::is_headless()
        || s.sidebar.shell.dragging
        || s.sidebar.shell.engine_menu_open
        || s.sidebar.shell.rail_tip_key.is_some()
        || (anim_w - SIDEBAR_WIDTH_ICON).abs() >= 0.5
        || s.sidebar.rail.open_popover.is_some()
        || s.sidebar.library.open
        || s.sidebar.spaces.popover_open
        || s.sidebar.spaces.switcher_open
        || s.sidebar.spaces.editor_open
        || s.sidebar.spaces.archive_confirm_id.is_some()
        || s.sidebar.spaces.delete_confirm_id.is_some()
        || s.sidebar.menu.open_target.is_some()
        || s.sidebar.menu.delete_confirm_id.is_some()
        || s.sidebar.list.project_menu_target.is_some()
        || s.panes.sidebar_drag.is_some()
        || s.pickers.style_dialog_project.is_some();
    if any_transient {
        return SIDEBAR_MEMO_NONCE.fetch_add(1, Ordering::Relaxed);
    }

    let mut h = DefaultHasher::new();
    0x51DE_8A11u64.hash(&mut h);
    cx.system_dark().hash(&mut h);
    cx.system_reduced_transparency().hash(&mut h);
    cx.system_reduced_motion().hash(&mut h);
    s.sidebar.shell.active_nav_stub.hash(&mut h);
    s.sidebar.shell.update_ready.hash(&mut h);
    s.sidebar.shell.app_version.hash(&mut h);
    match &s.route {
        Route::NewChat => 0u8.hash(&mut h),
        Route::Session(id) => {
            1u8.hash(&mut h);
            id.hash(&mut h);
        }
        Route::View(path) => {
            2u8.hash(&mut h);
            path.hash(&mut h);
        }
    }
    std::mem::discriminant(&s.conn).hash(&mut h);
    s.sidebar.rail.show_all_projects.hash(&mut h);

    let st = &s.sidebar.store;
    st.rows_version.hash(&mut h);
    st.sessions.len().hash(&mut h);
    st.running_elsewhere.hash(&mut h);
    st.rail_elsewhere.hash(&mut h);
    st.attention.len().hash(&mut h);
    st.active_roots.len().hash(&mut h);
    for id in &st.active_roots {
        id.hash(&mut h);
    }
    s.sidebar.desks.active_desk_agent.hash(&mut h);
    s.sidebar.desks.agents.len().hash(&mut h);
    for a in &s.sidebar.desks.agents {
        a.file.name.hash(&mut h);
        a.desk.hash(&mut h);
        a.open_tasks.hash(&mut h);
        a.held_wakes.hash(&mut h);
        std::mem::discriminant(&a.status).hash(&mut h);
    }
    s.sidebar.desks.decks.len().hash(&mut h);
    for d in &s.sidebar.desks.decks {
        d.id.hash(&mut h);
        d.title.hash(&mut h);
        d.project.hash(&mut h);
        d.stale.hash(&mut h);
        d.pin.is_some().hash(&mut h);
        std::mem::discriminant(&d.state).hash(&mut h);
    }
    s.pickers.active_lens_id.hash(&mut h);
    s.pickers.lenses.len().hash(&mut h);
    for l in &s.pickers.lenses {
        l.id.hash(&mut h);
        l.name.hash(&mut h);
        l.icon.hash(&mut h);
        l.color.hash(&mut h);
        l.archived.hash(&mut h);
        l.projects.as_ref().map(Vec::len).hash(&mut h);
    }
    s.pickers.projects.len().hash(&mut h);
    for p in &s.pickers.projects {
        p.name.hash(&mut h);
        p.status.hash(&mut h);
        p.icon.hash(&mut h);
        p.color.hash(&mut h);
    }
    s.pickers.project_styles.len().hash(&mut h);
    for (k, v) in &s.pickers.project_styles {
        k.hash(&mut h);
        v.color.hash(&mut h);
        v.icon.hash(&mut h);
    }
    has_multiple_engines(s).hash(&mut h);
    h.finish() | (1u64 << 63)
}

/// Collapsed 56 pt icon rail (`!s.sidebar.shell.open && s.sidebar.shell.rail_enabled`).
fn collapsed_rail(s: &State, cx: &mut Cx<State>) -> El {
    let version = collapsed_rail_memo_version(s, cx);
    rune::memo("sidebar/rail/root", version, || collapsed_rail_body(s, cx))
}

fn collapsed_rail_body(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let bg = if glass {
        t.lg_base.alpha(t.lg_alpha_sidebar)
    } else {
        t.sidebar
    };
    let border_col = if glass {
        t.lg_hairline
    } else {
        t.sidebar_border
    };

    let active_stub = s.sidebar.shell.active_nav_stub.as_deref();
    let chat_active = s.route == Route::NewChat && active_stub.is_none();

    let icon_col = |active: bool| {
        if active {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        }
    };

    // Top 52 pt empty drag band clearing macOS traffic lights (`8 pt` spacer off macOS).
    let top_band = if cfg!(target_os = "macos") {
        el().key("sidebar/rail/drag")
            .w_full()
            .h(52.0)
            .window_drag()
    } else {
        el().key("sidebar/rail/drag").w_full().h(8.0)
    };

    // Top utility icon column (`36×36` buttons).
    let mut utils = col()
        .key("sidebar/rail/utils")
        .w_full()
        .items_center()
        .gap(4.0)
        .pb(4.0)
        .child(header_icon_button(
            cx,
            "sidebar/rail/expand",
            36.0,
            "Expand sidebar".to_owned(),
            format!("Expand sidebar ({}B)", mod_key_prefix()),
            Side::Right,
            sidebar_toggle_icon(true, 18.0, t.fg_secondary).group_color(t.foreground),
            |st: &mut State, tx: &mut Tx| {
                toggle(st, tx);
            },
        ));

    if has_multiple_engines(s) {
        utils = utils.child(engine_switcher(s, cx, true));
    }

    utils = utils
        .child(sidebar_search_trigger(s, cx, "sidebar/rail/search", true))
        .child(header_icon_button(
            cx,
            "sidebar/rail/broadcast",
            36.0,
            "Broadcast".to_owned(),
            "Broadcast…".to_owned(),
            Side::Right,
            icons::rss(18.0, t.fg_secondary).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.new_chat.status_notice =
                    Some("TODO: broadcast dialog not yet ported".to_owned());
            },
        ));

    // Inbox icon wrapper carrying the compact top-right AttentionBadge pill.
    let inbox_active = active_stub == Some("inbox");
    let mut inbox_icon = el()
        .key("sidebar/rail/inbox/icon")
        .size(36.0, 36.0)
        .center()
        .child(icons::bird(18.0, icon_col(inbox_active)).group_color(t.foreground));
    if let Some(badge) = attention_badge(s, cx, true) {
        inbox_icon = inbox_icon.child(badge);
    }

    let task_active = active_stub == Some("task");
    let agents_active = active_stub == Some("agents");
    let projects_active = active_stub == Some("projects");
    let vault_active = matches!(
        &s.route,
        Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/")
    );

    // Scrollable icon navigation stack (`grow(1.0).min_h(0.0).scroll(...)`).
    let mut nav = col()
        .key("sidebar/rail/nav")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .gap(4.0)
        .py(4.0)
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/inbox",
            "Inbox",
            "Inbox".to_owned(),
            inbox_active,
            inbox_icon,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("inbox".to_owned());
                st.new_chat.status_notice = Some("TODO: Inbox view not yet ported".to_owned());
            },
        ))
        .child(crate::sidebar::workspaces::workspace_rail(s, cx))
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/chat",
            "Chat",
            format!("New chat ({}N)", mod_key_prefix()),
            chat_active,
            icons::message_circle(18.0, icon_col(chat_active)).group_color(t.foreground),
            |st: &mut State, tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = None;
                crate::app::navigate(st, Route::NewChat, tx);
            },
        ))
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/task",
            "Tasks",
            "Tasks".to_owned(),
            task_active,
            icons::hourglass(18.0, icon_col(task_active)).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("task".to_owned());
                st.new_chat.status_notice = Some("TODO: Tasks view not yet ported".to_owned());
            },
        ))
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/agents",
            "Agents",
            "Agents".to_owned(),
            agents_active,
            icons::feather(18.0, icon_col(agents_active)).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("agents".to_owned());
                st.new_chat.status_notice = Some("TODO: Agents view not yet ported".to_owned());
            },
        ))
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/projects",
            "Projects",
            "Projects".to_owned(),
            projects_active,
            icons::pyramid(18.0, icon_col(projects_active)).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("projects".to_owned());
                st.new_chat.status_notice = Some("TODO: Projects view not yet ported".to_owned());
            },
        ))
        .child(crate::sidebar::library_popover::library_rail(s, cx))
        .child(rail_nav_button(
            s,
            cx,
            "sidebar/rail/vault",
            "Vault",
            "Vault".to_owned(),
            vault_active,
            icons::vault(18.0, icon_col(vault_active)).group_color(t.foreground),
            |st: &mut State, tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = None;
                crate::app::navigate_view(st, "/secrets", tx);
            },
        ));

    if let Some(decks_rail) = crate::sidebar::pinned_decks::pinned_decks_rail(s, cx) {
        nav = nav.child(decks_rail);
    }

    // `1px × 32px` hairline divider separating primary nav from dynamic session/project sections.
    nav = nav
        .child(
            el().key("sidebar/rail/divider")
                .my(6.0)
                .h(1.0)
                .w(32.0)
                .fill(border_col)
                .a11y_hidden(),
        )
        .child(crate::sidebar::rail::rail_sections(s, cx));

    if let Some(desks_rail) = crate::sidebar::rail::rail_desks(s, cx) {
        nav = nav.child(desks_rail);
    }

    // Pinned bottom Settings icon button + optional update dot.
    let settings_active = active_stub == Some("settings");
    let settings_tip = if s.sidebar.shell.update_ready {
        format!("Settings · v{} (update ready)", s.sidebar.shell.app_version)
    } else {
        format!("Settings · v{}", s.sidebar.shell.app_version)
    };
    let mut settings_btn = rail_nav_button(
        s,
        cx,
        "sidebar/rail/settings",
        "Settings",
        settings_tip,
        settings_active,
        icons::settings_2(18.0, icon_col(settings_active)).group_color(t.foreground),
        |st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.active_nav_stub = Some("settings".to_owned());
            st.new_chat.status_notice = Some("TODO: Settings view not yet ported".to_owned());
        },
    );
    if s.sidebar.shell.update_ready {
        settings_btn = settings_btn.child(
            el().key("sidebar/rail/settings/update-dot")
                .pin(None, Some(6.0), Some(6.0), None)
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.status_info_fg)
                .inert()
                .a11y_hidden(),
        );
    }

    let footer = col()
        .key("sidebar/rail/footer")
        .w_full()
        .items_center()
        .py(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], border_col)
        .child(settings_btn);

    let inner = col()
        .key("sidebar/rail/inner")
        .w_full()
        .h_full()
        .min_h(0.0)
        .items_center()
        .child(top_band)
        .child(utils)
        .child(nav)
        .child(footer);

    let anim_w = s.sidebar.shell.effective_width();
    // Note: `rune::memo("sidebar/rail/root", ...)` assigns the `"sidebar/rail/root"` key to this root.
    let mut rail_root = el()
        .w(anim_w)
        .h_full()
        .min_h(0.0)
        .fill(bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], border_col);
    if (anim_w - SIDEBAR_WIDTH_ICON).abs() >= 0.5 {
        rail_root = rail_root.clip_x();
    }
    rail_root
        .child(inner)
        .child(crate::sidebar::rail_popover::rail_popover_portal(s, cx))
        .child(crate::sidebar::project_header::project_menu_portal(s, cx))
        .child(crate::sidebar::workspace_switcher::workspace_switcher_dialog(s, cx))
        .child(crate::sidebar::workspace_switcher::space_editor_dialog(s, cx))
        .child(crate::sidebar::session_menu::session_menu_portal(s, cx))
        .child(crate::sidebar::session_menu::delete_session_dialog(s, cx))
        .child(crate::new_chat::pickers::project_style::project_style_dialog(s, cx))
}
