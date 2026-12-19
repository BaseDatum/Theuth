//! Desktop left sidebar frame (expanded + 56 pt icon rail), drag-resize handle, and shortcuts.
//!
//! Ports `components/ui/sidebar.tsx`, `components/ui/resize-handle.tsx`, and
//! `components/sidebar/AppSidebar.tsx`.
//! Owned by the `sidebar-shell` lane.

use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, Orientation, Phase, ScrollSpec, Side, Tx, col, el,
    row, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::sidebar_toggle::sidebar_toggle_icon;
use crate::sidebar::attention_badge::attention_badge;
use crate::sidebar::chrome::{
    has_new_chat_on_machines, is_glass, mod_key_prefix, new_chat_on_menu, sidebar_nav_item,
    sidebar_nav_row, sidebar_row_actions, sidebar_row_actions_at, sidebar_search_trigger,
};
use crate::sidebar::engine_switcher::{engine_switcher, has_multiple_engines};
use crate::theme::{text_xs, tok, weight};
use crate::ui::{TooltipOptions, tooltip_with};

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
        }
    }
}

/// Close transient sidebar menus and popovers (used on toggle, navigation, and Escape).
fn close_transient_menus(s: &mut State) {
    s.sidebar.shell.engine_menu_open = false;
    s.sidebar.shell.new_chat_on_open = false;
    crate::sidebar::session_menu::close_session_menu(s);
    s.sidebar.list.project_menu_target = None;
    crate::sidebar::rail::close_popover(s);
    s.sidebar.spaces.popover_open = false;
    s.sidebar.library.open = false;
    s.sidebar.desks.deck_menu_id = None;
}

/// Toggle expanded <-> collapsed icon rail (and sync `s.new_chat` header flags).
pub fn toggle(s: &mut State, _tx: &mut Tx) {
    let next = !s.sidebar.shell.open;
    close_transient_menus(s);
    set_open(s, next);
}

/// Explicitly set open/collapsed state and sync `s.new_chat` header flags.
pub fn set_open(s: &mut State, open: bool) {
    s.sidebar.shell.open = open;
    crate::sidebar::sync_header_flags(s);
}

/// Window-level key preview handler:
/// - `⌘B` / `Ctrl+B` or `⇧⌘S` / `Ctrl+Shift+S`: toggle sidebar expanded/collapsed
/// - `⌘N` / `Ctrl+N`: navigate to `Route::NewChat`
/// - `⌘K` / `Ctrl+K`: stubbed search dialog notice
/// - `⌘1`..=`⌘9` (when no text input is focused): switch Space by index
/// - `Escape`: dismiss open sidebar popovers/menus/inline rename (returns `false` so Rune's
///   `EscapeBand` and composer still run)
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
        close_transient_menus(s);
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

/// Utility ghost icon button (`36×36`, `rounded-lg`) used in the expanded header and collapsed rail.
fn header_icon_button(
    cx: &Cx<State>,
    key: &str,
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
        .size(36.0, 36.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(on_press)
        .child(icon);

    tooltip_with(btn, tip, TooltipOptions::default().side(tip_side))
}

/// `36×36` navigation icon button used inside the collapsed 56 pt icon rail (`RAIL_ITEM` in `Rail.tsx`).
fn rail_nav_button(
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
        .on_press(on_press)
        .child(icon);

    tooltip_with(btn, tip, TooltipOptions::default().side(Side::Right))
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
        .pin(None, Some(0.0), Some(-4.0), Some(0.0))
        .w(8.0)
        .center()
        .focusable(true)
        .hover_group()
        .cursor(Cursor::ResizeColumn)
        .on_drag(|st: &mut State, drag: &mut Drag, _tx: &mut Tx| match drag.phase {
            Phase::Down => {
                drag.data = st.sidebar.shell.width;
                st.sidebar.shell.dragging = true;
            }
            Phase::Move => {
                st.sidebar.shell.width =
                    (drag.data + drag.dx).clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
            }
            Phase::Up => {
                st.sidebar.shell.dragging = false;
            }
        })
        .on_double_press(|st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.width = SIDEBAR_WIDTH_DEFAULT;
        })
        .on_key(|st: &mut State, ev: &KeyEvent, _tx: &mut Tx| match ev.key {
            Key::Left => {
                st.sidebar.shell.width =
                    (st.sidebar.shell.width - RESIZE_STEP_KEY).clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                true
            }
            Key::Right => {
                st.sidebar.shell.width =
                    (st.sidebar.shell.width + RESIZE_STEP_KEY).clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                true
            }
            _ => false,
        })
        .child(hairline)
}

/// Expanded desktop sidebar (`SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX`, default `256.0`).
fn expanded_sidebar(s: &State, cx: &mut Cx<State>) -> El {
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

    // ── Header (`h-[52px]`, `pl-20` on macOS to clear traffic lights) ──
    let header_pl = if cfg!(target_os = "macos") { 80.0 } else { 8.0 };
    let mut header = row()
        .key("sidebar/header")
        .w_full()
        .h(52.0)
        .items_center()
        .gap(4.0)
        .pl(header_pl)
        .pr(8.0)
        .py(8.0);

    if has_multiple_engines(s) {
        header = header.child(engine_switcher(s, cx, false));
    }

    // Window drag region ONLY on the empty flex spacer — never on buttons!
    header = header
        .child(
            el().key("sidebar/header/drag")
                .grow(1.0)
                .h_full()
                .min_w(0.0)
                .window_drag(),
        )
        .child(sidebar_search_trigger(s, cx, "sidebar/search", false))
        .child(header_icon_button(
            cx,
            "sidebar/broadcast",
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
            "Collapse sidebar".to_owned(),
            format!("Collapse sidebar ({}B)", mod_key_prefix()),
            Side::Bottom,
            sidebar_toggle_icon(false, 20.0, t.fg_secondary).group_color(t.foreground),
            |st: &mut State, tx: &mut Tx| {
                toggle(st, tx);
            },
        ));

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

    let vault_active = active_stub == Some("vault");
    let vault_row = sidebar_nav_item(
        "sidebar/nav/vault",
        sidebar_nav_row(
            cx,
            "sidebar/nav/vault",
            icons::vault(16.0, nav_icon_col(vault_active)),
            "Vault",
            vault_active,
            None,
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("vault".to_owned());
                st.new_chat.status_notice = Some("TODO: Vault view not yet ported".to_owned());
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

    // ── Flexible Scrollable Middle (`grow(1.0).min_h(0.0)`) ──
    let sessions_wrap = col()
        .key("sidebar/sessions-wrap")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(crate::sidebar::session_list::session_list(s, cx));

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

    let mut inner = col()
        .key("sidebar/inner")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(header)
        .child(top_nav)
        .child(sessions_wrap);

    if let Some(bar) = crate::sidebar::select_bar::select_bar(s, cx) {
        inner = inner.child(bar);
    }

    inner = inner.child(footer);

    // Mount outer sidebar shell + right-edge ResizeHandle + shared sidebar portals once at root.
    el().key("sidebar/root")
        .w(width)
        .h_full()
        .min_h(0.0)
        .fill(bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], border_col)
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

/// Collapsed 56 pt icon rail (`!s.sidebar.shell.open && s.sidebar.shell.rail_enabled`).
fn collapsed_rail(s: &State, cx: &mut Cx<State>) -> El {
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
        .size(18.0, 18.0)
        .center()
        .child(icons::bird(18.0, icon_col(inbox_active)).group_color(t.foreground));
    if let Some(badge) = attention_badge(s, cx, true) {
        inbox_icon = inbox_icon.child(badge);
    }

    let task_active = active_stub == Some("task");
    let agents_active = active_stub == Some("agents");
    let projects_active = active_stub == Some("projects");
    let vault_active = active_stub == Some("vault");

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
            cx,
            "sidebar/rail/vault",
            "Vault",
            "Vault".to_owned(),
            vault_active,
            icons::vault(18.0, icon_col(vault_active)).group_color(t.foreground),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.active_nav_stub = Some("vault".to_owned());
                st.new_chat.status_notice = Some("TODO: Vault view not yet ported".to_owned());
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

    el().key("sidebar/rail/root")
        .w(SIDEBAR_WIDTH_ICON)
        .h_full()
        .min_h(0.0)
        .fill(bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], border_col)
        .child(inner)
        .child(crate::sidebar::rail_popover::rail_popover_portal(s, cx))
        .child(crate::sidebar::workspace_switcher::workspace_switcher_dialog(s, cx))
        .child(crate::sidebar::workspace_switcher::space_editor_dialog(s, cx))
        .child(crate::sidebar::session_menu::session_menu_portal(s, cx))
        .child(crate::sidebar::session_menu::delete_session_dialog(s, cx))
        .child(crate::new_chat::pickers::project_style::project_style_dialog(s, cx))
}
