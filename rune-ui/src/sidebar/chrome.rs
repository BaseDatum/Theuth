//! Shared sidebar chrome primitives: nav row, `SidebarRowActions`, `SidebarPopoutButton`,
//! `SearchTrigger` (sidebar/rail), and `NewChatOnMenu`.
//!
//! Ports `SidebarRowActions.tsx`, `SidebarPopoutButton.tsx`, `SearchTrigger.tsx`, and
//! `NewChatOnMenu` from `AppSidebar.tsx` / `NewChatPane.tsx`.
//! Owned by the `sidebar-shell` lane.

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Side, TextStyle, Tx, col, el, row, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::pickers::{BOOTSTRAPPING_HINT, machine_rows, peer_sync_by_id, pick_machine};
use crate::theme::{Tok, text_sm, text_xs, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, TooltipOptions, dropdown_menu_item,
    dropdown_menu_with, tooltip_with,
};

const NEW_CHAT_ON_MENU_KEY: &str = "sidebar/new-chat-on";

/// Whether macOS / window-blur liquid-glass translucency is active for the sidebar surface.
///
/// Mirrors `app.rs` vibrancy detection and `liquid-glass.css` `[data-liquid-glass]` rules:
/// disabled in headless snapshots and when the system requests reduced transparency.
pub(crate) fn is_glass(cx: &Cx<State>) -> bool {
    if rune::is_headless() || cx.system_reduced_transparency() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        matches!(cx.window_backdrop(), rune::WindowBackdrop::Blur)
    }
}

/// Platform modifier label (`"⌘"` on macOS, `"Ctrl+"` elsewhere).
pub(crate) fn mod_key_prefix() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "⌘"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Ctrl+"
    }
}

/// Standard `h-9` (36 pt) expanded sidebar navigation row (`rounded-[10px]`, `px-2.5`, `gap-2`).
///
/// Matches `SidebarMenuButton` (`components/ui/sidebar.tsx`) and liquid-glass overrides
/// (`styles/liquid-glass.css`: `8px` radius and `--lg-pill` hover/active fill).
pub fn sidebar_nav_row(
    cx: &Cx<State>,
    key: &str,
    icon: El,
    label: &str,
    active: bool,
    trailing: Option<El>,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let pill = if glass { t.lg_pill } else { t.sidebar_accent };
    let radius = if glass { 8.0 } else { 10.0 };
    let ink = if active {
        t.sidebar_accent_foreground
    } else {
        t.sidebar_foreground
    };

    let mut r = row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .unselectable()
        .cursor(Cursor::Pointer)
        .w_full()
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(radius)
        .fill(if active { pill } else { Color::TRANSPARENT })
        .hover_fill(pill)
        .press_fill(pill)
        .on_press(on_press)
        .child(icon)
        .child(
            text(label)
                .font(text_sm(if active {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(ink)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if let Some(tr) = trailing {
        r = r.child(tr);
    }

    r
}

/// Wraps a [`sidebar_nav_row`] alongside hover-revealed sibling action controls (`SidebarRowActions`
/// and optional `NewChatOnMenu`) inside a shared `.hover_group()` container so clicking secondary
/// buttons never triggers the row's primary navigation press handler.
pub(crate) fn sidebar_nav_item(
    key: &str,
    row_el: El,
    actions: Option<El>,
    extra: Option<El>,
) -> El {
    let mut item = el()
        .key(format!("{key}/item"))
        .w_full()
        .h(36.0)
        .hover_group()
        .child(row_el);

    if let Some(a) = actions {
        item = item.child(a);
    }
    if let Some(e) = extra {
        item = item.child(e);
    }

    item
}

/// Hover-revealed split-pane (`columns_2`) and pop-out (`app_window`) buttons on nav rows.
///
/// Mirrors `SidebarRowActions.tsx`: `absolute top-1.5 right-1 flex items-center gap-0.5
/// opacity-0 transition-opacity group-hover/menu-item:opacity-100`.
pub fn sidebar_row_actions(
    cx: &Cx<State>,
    key: &str,
    path: &'static str,
    title: &'static str,
) -> El {
    sidebar_row_actions_at(cx, key, path, title, 4.0)
}

/// Variant of [`sidebar_row_actions`] with a custom `right` inset (used on the Chat row when
/// `NewChatOnMenu` sits to its right).
pub(crate) fn sidebar_row_actions_at(
    cx: &Cx<State>,
    key: &str,
    path: &'static str,
    title: &'static str,
    right_inset: f32,
) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let pill = if glass { t.lg_pill } else { t.sidebar_accent };

    let split_btn = el()
        .key(format!("{key}/split"))
        .role("button")
        .label(format!("Open {title} in split"))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.accent)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let host = match &s.route {
                Route::Session(id) => id.clone(),
                Route::NewChat | Route::View(_) => s.panes.focused.clone().unwrap_or_default(),
            };
            crate::panes::open_tile(
                s,
                crate::panes::TileKind::View,
                host.clone(),
                Some(path.to_owned()),
                title.to_owned(),
                serde_json::json!({ "path": path }),
                Some(crate::panes::DropEdge::Right),
                tx,
            );
            if matches!(s.route, Route::NewChat) {
                s.route = Route::Session(host);
            }
            tx.instant();
        })
        .child(icons::columns_2(14.0, t.fg_tertiary).group_color(t.foreground));

    let split_btn = tooltip_with(
        split_btn,
        "Open in split",
        TooltipOptions::default().side(Side::Top),
    );

    let win_btn = el()
        .key(format!("{key}/window"))
        .role("button")
        .label(format!("Open {title} in new window"))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.accent)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let host = match &s.route {
                Route::Session(id) => id.clone(),
                Route::NewChat | Route::View(_) => s.panes.focused.clone().unwrap_or_default(),
            };
            let tile_id = crate::panes::lib_tiles::tile_id(
                crate::panes::TileKind::View,
                &host,
                Some(path),
            );
            s.panes.tiles.insert(
                tile_id.clone(),
                crate::panes::TileRecord {
                    id: tile_id.clone(),
                    kind: crate::panes::TileKind::View,
                    host_session: host,
                    key: path.to_owned(),
                    title: title.to_owned(),
                    subtitle: None,
                    props: serde_json::json!({ "path": path }),
                    arrived_at_ms: crate::composer_meta::money::now_ms() as f64,
                },
            );
            crate::panes::popout::open_popout(s, crate::panes::PopoutTarget::Tile(tile_id), tx);
            tx.instant();
        })
        .child(icons::app_window(14.0, t.fg_tertiary).group_color(t.foreground));

    let win_btn = tooltip_with(
        win_btn,
        "Open in new window",
        TooltipOptions::default().side(Side::Top),
    );

    row()
        .key(key)
        .pin(None, Some(6.0), Some(right_inset), None)
        .items_center()
        .gap(2.0)
        .radius(6.0)
        .fill(pill)
        .group_opacity(0.0, 1.0)
        .child(split_btn)
        .child(win_btn)
}

/// Hover-revealed pop-out button rendered on `SessionItem` rows inside `El::virtual_rows`.
///
/// Mirrors `SidebarPopoutButton.tsx`: `AppWindow` (`14×14`) ghost icon button revealed via
/// `.group_opacity(0.0, 1.0)` from the row's `.hover_group()`.
pub fn sidebar_popout_button(t: Tok, key: &str, session_id: String) -> El {
    let btn = el()
        .key(key)
        .role("button")
        .label("Open in new window")
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent.alpha(0.5))
        .press_fill(t.accent)
        .group_opacity(0.0, 1.0)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::panes::popout::open_popout(
                s,
                crate::panes::PopoutTarget::Session(session_id.clone()),
                tx,
            );
            tx.instant();
        })
        .child(icons::app_window(14.0, t.fg_tertiary).group_color(t.foreground));

    tooltip_with(
        btn,
        "Open in new window",
        TooltipOptions::default().side(Side::Top),
    )
}

/// Search icon button (`36×36` ghost) rendered in the expanded header and collapsed rail.
///
/// Mirrors `SearchTrigger.tsx`: `variant="ghost" size="icon" className="h-9 w-9 shrink-0 rounded-lg
/// text-fg-secondary hover:text-foreground"`, tooltip `"Search (⌘K)"` / `"Search (Ctrl+K)"`.
pub fn sidebar_search_trigger(_s: &State, cx: &mut Cx<State>, key: &str, rail: bool) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let tip = format!("Search ({}K)", mod_key_prefix());
    let side = if rail { Side::Right } else { Side::Bottom };

    let btn_size = if rail { 36.0 } else { 32.0 };
    let btn = el()
        .key(key)
        .role("button")
        .label(tip.clone())
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(btn_size, btn_size)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.new_chat.status_notice = Some("TODO: search dialog not yet ported".to_owned());
        })
        .child(icons::search(18.0, t.fg_secondary).group_color(t.foreground));

    tooltip_with(btn, tip, TooltipOptions::default().side(side))
}

/// Returns `true` when `new_chat_on_menu` will render a visible chevron button on the Chat row.
pub(crate) fn has_new_chat_on_machines(s: &State) -> bool {
    let sync_map = peer_sync_by_id(&s.pickers.peer_sync);
    !machine_rows(s.pickers.mesh.as_ref(), s.pickers.now_ms, &sync_map).is_empty()
}

/// Chevron dropdown on the Chat row allowing "New chat on <machine>" when mesh peers exist.
///
/// Mirrors `NewChatOnMenu` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
/// (lines 1291–1320).
pub fn new_chat_on_menu(s: &State, cx: &mut Cx<State>) -> El {
    let sync_map = peer_sync_by_id(&s.pickers.peer_sync);
    let rows = machine_rows(s.pickers.mesh.as_ref(), s.pickers.now_ms, &sync_map);
    if rows.is_empty() {
        return el()
            .key(format!("{NEW_CHAT_ON_MENU_KEY}/empty"))
            .size(0.0, 0.0)
            .inert()
            .a11y_hidden();
    }

    let t = tok(cx);
    let glass = is_glass(cx);
    let pill = if glass { t.lg_pill } else { t.sidebar_accent };
    let open = s.sidebar.shell.new_chat_on_open;

    let mut trigger_btn = el()
        .key(format!("{NEW_CHAT_ON_MENU_KEY}/trigger"))
        .role("button")
        .label("New chat on…")
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .pin(None, Some(6.0), Some(4.0), None)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(if open { t.accent } else { pill })
        .hover_fill(t.accent)
        .press_fill(t.accent)
        .on_press(|st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.new_chat_on_open = !st.sidebar.shell.new_chat_on_open;
        })
        .on_key(|st: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if !st.sidebar.shell.new_chat_on_open && ev.key == Key::Down {
                st.sidebar.shell.new_chat_on_open = true;
                true
            } else {
                false
            }
        })
        .child(icons::chevron_right(14.0, t.fg_tertiary).group_color(t.foreground));

    if !open {
        trigger_btn = trigger_btn.group_opacity(0.0, 1.0);
    }

    let trigger = tooltip_with(
        trigger_btn,
        "New chat on…",
        TooltipOptions::default().side(Side::Top),
    );

    let mut entries: Vec<DropdownEntry> = Vec::with_capacity(rows.len() + 1);
    entries.push(DropdownEntry::Label("New chat on".to_owned(), false));

    for (idx, r) in rows.into_iter().enumerate() {
        let item_key = format!(
            "{NEW_CHAT_ON_MENU_KEY}/row/{idx}/{}",
            r.id.as_deref().unwrap_or("local")
        );
        let target_id = r.id.clone();

        if r.syncing {
            let spinner = icons::loader_2(14.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true));
            let trailing = row()
                .items_center()
                .gap(4.0)
                .child(spinner)
                .child(
                    text(r.status)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            let item = dropdown_menu_item(
                cx,
                NEW_CHAT_ON_MENU_KEY,
                item_key,
                r.name,
                DropdownMenuItemProps::default()
                    .disabled(true)
                    .trailing(trailing),
                |st: &mut State, _tx: &mut Tx| {
                    st.sidebar.shell.new_chat_on_open = false;
                },
            );
            entries.push(
                tooltip_with(
                    item,
                    BOOTSTRAPPING_HINT,
                    TooltipOptions::default().side(Side::Right),
                )
                .into(),
            );
        } else {
            let trailing_text = if !r.status.is_empty() {
                Some(r.status.clone())
            } else if !r.detail.is_empty() {
                Some(r.detail.clone())
            } else {
                None
            };
            let mut item_props = DropdownMenuItemProps::default().disabled(!r.online);
            if let Some(tr) = trailing_text {
                item_props = item_props.trailing(
                    text(tr)
                        .font(TextStyle::new(11.0, weight::NORMAL).lh(16.0))
                        .color(t.fg_tertiary),
                );
            }
            if !r.detail.is_empty() && !r.status.is_empty() {
                // Show detail subtitle in a compact two-line custom row when both detail & status exist.
                let subtitle = r.detail;
                let status_str = r.status;
                let name_str = r.name;
                let online = r.online;
                let label_col = col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text(name_str.clone())
                            .font(text_sm(weight::NORMAL))
                            .color(t.popover_foreground)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(
                        text(subtitle)
                            .font(TextStyle::new(11.0, weight::NORMAL).lh(14.0))
                            .color(t.fg_tertiary)
                            .truncate()
                            .min_w(0.0),
                    );
                let mut custom = row()
                    .key(item_key)
                    .role("menuitem")
                    .label(name_str)
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius_sm)
                    .no_focus_ring()
                    .unselectable()
                    .child(label_col)
                    .child(
                        text(status_str)
                            .font(TextStyle::new(11.0, weight::NORMAL).lh(16.0))
                            .color(t.fg_tertiary),
                    );
                if online {
                    custom = custom
                        .focusable(true)
                        .focus_highlight(t.accent)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.accent)
                        .press_fill(t.accent)
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            st.sidebar.shell.new_chat_on_open = false;
                            st.ui.close(NEW_CHAT_ON_MENU_KEY);
                            pick_machine(st, target_id.clone());
                            crate::app::navigate(st, Route::NewChat, tx);
                        });
                } else {
                    custom = custom.disabled(true).cursor(Cursor::Default).dim(0.5);
                }
                entries.push(DropdownEntry::Custom(custom));
            } else {
                entries.push(
                    dropdown_menu_item(
                        cx,
                        NEW_CHAT_ON_MENU_KEY,
                        item_key,
                        r.name,
                        item_props,
                        move |st: &mut State, tx: &mut Tx| {
                            st.sidebar.shell.new_chat_on_open = false;
                            pick_machine(st, target_id.clone());
                            crate::app::navigate(st, Route::NewChat, tx);
                        },
                    )
                    .into(),
                );
            }
        }
    }

    let props = DropdownMenuProps::default()
        .side(Side::Right)
        .align(Align::Start)
        .width(288.0) // w-72
        .a11y_label("New chat on")
        .wire_trigger_toggle(false)
        .on_close(|st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.new_chat_on_open = false;
        });

    dropdown_menu_with(cx, NEW_CHAT_ON_MENU_KEY, open, trigger, entries, props)
}
