//! Port of `EngineSwitcher` (`crates/desktop/ui/src/components/link/EngineSwitcher.tsx`).
//!
//! Hidden on desktop when only the local engine is configured; shows a switcher dropdown when
//! multiple engines/peers are available on the mesh.
//! Owned by the `sidebar-shell` lane.

use rune::{Align, Color, Cursor, Cx, El, Key, KeyEvent, Side, Tx, el, row, text};

use crate::app::State;
use crate::icons;
use crate::rpc::ConnState;
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, TooltipOptions, dropdown_menu_item,
    dropdown_menu_with, tooltip_with,
};
use crate::wire::types::PeerPath;

const MENU_KEY_EXPANDED: &str = "sidebar/engine-switcher";
const MENU_KEY_RAIL: &str = "sidebar/rail/engine-switcher";

/// Returns `true` when at least one mesh peer besides this machine is known.
///
/// Mirrors `desktop && engines.length <= 1` hiding rule in `EngineSwitcher.tsx`.
pub fn has_multiple_engines(s: &State) -> bool {
    s.pickers
        .mesh
        .as_ref()
        .is_some_and(|m| m.peers.iter().any(|p| p.id != m.self_id))
}

fn local_dot_color(conn: ConnState, t: crate::theme::Tok) -> Color {
    match conn {
        ConnState::Open => t.success,
        ConnState::Connecting | ConnState::Reconnecting => t.warning,
        ConnState::Closed => t.danger,
    }
}

fn dot_el(size: f32, color: Color) -> El {
    el().size(size, size)
        .radius(size * 0.5)
        .fill(color)
        .a11y_hidden()
}

/// Expanded or compact (rail) engine switcher control.
pub fn engine_switcher(s: &State, cx: &mut Cx<State>, compact: bool) -> El {
    let menu_key = if compact {
        MENU_KEY_RAIL
    } else {
        MENU_KEY_EXPANDED
    };

    if !has_multiple_engines(s) {
        return el()
            .key(format!("{menu_key}/empty"))
            .size(0.0, 0.0)
            .inert()
            .a11y_hidden();
    }

    let Some(mesh) = s.pickers.mesh.as_ref() else {
        return el()
            .key(format!("{menu_key}/empty"))
            .size(0.0, 0.0)
            .inert()
            .a11y_hidden();
    };

    let t = tok(cx);
    let dark = cx.system_dark();
    let open = s.sidebar.shell.engine_menu_open;
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let active_name = if mesh.self_name.is_empty() {
        "This machine".to_owned()
    } else {
        mesh.self_name.clone()
    };
    let active_dot = local_dot_color(s.conn, *t);

    let trigger_base = if compact {
        // Compact 36×36 rail icon button (`Server` icon + top-right presence dot with sidebar ring).
        let btn = el()
            .key(format!("{menu_key}/trigger"))
            .role("button")
            .label(format!("Engine: {active_name}"))
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(36.0, 36.0)
            .center()
            .radius(t.radius)
            .fill(if open { hover_bg } else { Color::TRANSPARENT })
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .child(icons::server(18.0, t.fg_secondary).group_color(t.foreground))
            .child(
                // `absolute top-1.5 right-1.5 size-2 rounded-full ring-2 ring-sidebar`
                el().pin(None, Some(4.0), Some(4.0), None)
                    .size(12.0, 12.0)
                    .radius(6.0)
                    .fill(active_dot)
                    .border(2.0, t.sidebar)
                    .inert()
                    .a11y_hidden(),
            );
        tooltip_with(
            btn,
            format!("Engine: {active_name}"),
            TooltipOptions::default().side(Side::Right),
        )
    } else {
        // Expanded header ghost button (`h-9 min-w-0 rounded-lg font-medium text-fg-secondary`).
        row()
            .key(format!("{menu_key}/trigger"))
            .role("button")
            .label(format!("Switch engine ({active_name})"))
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .h(36.0)
            .shrink()
            .min_w(0.0)
            .max_w(160.0)
            .px(4.0)
            .gap(4.0)
            .items_center()
            .clip_x()
            .radius(t.radius)
            .fill(if open { hover_bg } else { Color::TRANSPARENT })
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .child(dot_el(8.0, active_dot))
            .child(
                text(active_name.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary)
                    .group_color(t.foreground)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                icons::chevron_down(14.0, t.fg_secondary.alpha(0.7))
                    .group_color(t.foreground),
            )
    };

    let trigger = trigger_base
        .on_press(|st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.engine_menu_open = !st.sidebar.shell.engine_menu_open;
        })
        .on_key(|st: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if !st.sidebar.shell.engine_menu_open && ev.key == Key::Down {
                st.sidebar.shell.engine_menu_open = true;
                true
            } else {
                false
            }
        });

    let mut entries: Vec<DropdownEntry> = Vec::with_capacity(mesh.peers.len() + 5);
    entries.push(DropdownEntry::Label("Engines".to_owned(), false));

    // Active local engine row
    let local_trailing = row()
        .items_center()
        .gap(6.0)
        .child(
            text("local")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(icons::check(16.0, t.fg_accent));

    entries.push(
        dropdown_menu_item(
            cx,
            menu_key,
            format!("{menu_key}/local"),
            active_name,
            DropdownMenuItemProps::default()
                .icon(dot_el(8.0, active_dot))
                .trailing(local_trailing),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.engine_menu_open = false;
            },
        )
        .into(),
    );

    // Paired mesh peers
    for peer in mesh.peers.iter().filter(|p| p.id != mesh.self_id) {
        let peer_name = if peer.name.is_empty() {
            peer.id.chars().take(8).collect::<String>()
        } else {
            peer.name.clone()
        };
        let peer_dot = if peer.reachable {
            t.success
        } else {
            t.fg_tertiary.alpha(0.4)
        };
        let status_label = if !peer.reachable {
            "offline"
        } else {
            match peer.path {
                PeerPath::Lan => "LAN",
                PeerPath::Relay => "relay",
                PeerPath::Offline => "offline",
            }
        };
        let notice_name = peer_name.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                menu_key,
                format!("{menu_key}/peer/{}", peer.id),
                peer_name,
                DropdownMenuItemProps::default()
                    .icon(dot_el(8.0, peer_dot))
                    .trailing(
                        text(status_label)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
                move |st: &mut State, _tx: &mut Tx| {
                    st.sidebar.shell.engine_menu_open = false;
                    st.new_chat.status_notice = Some(format!(
                        "TODO: switching active engine to {notice_name} not yet ported"
                    ));
                },
            )
            .into(),
        );
    }

    entries.push(DropdownEntry::Separator);

    entries.push(
        dropdown_menu_item(
            cx,
            menu_key,
            format!("{menu_key}/pair"),
            "Pair with a mesh…",
            DropdownMenuItemProps::default().icon(icons::plus(16.0, t.fg_secondary)),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.engine_menu_open = false;
                st.new_chat.status_notice = Some("TODO: mesh pairing not yet ported".to_owned());
            },
        )
        .into(),
    );

    entries.push(
        dropdown_menu_item(
            cx,
            menu_key,
            format!("{menu_key}/manage"),
            "Manage…",
            DropdownMenuItemProps::default().icon(icons::settings_2(16.0, t.fg_secondary)),
            |st: &mut State, _tx: &mut Tx| {
                st.sidebar.shell.engine_menu_open = false;
                st.new_chat.status_notice =
                    Some("TODO: engine management not yet ported".to_owned());
            },
        )
        .into(),
    );

    let props = DropdownMenuProps::default()
        .side(if compact { Side::Right } else { Side::Bottom })
        .align(Align::Start)
        .width(256.0) // w-64
        .a11y_label("Switch engine")
        .wire_trigger_toggle(false)
        .on_close(|st: &mut State, _tx: &mut Tx| {
            st.sidebar.shell.engine_menu_open = false;
        });

    dropdown_menu_with(cx, menu_key, open, trigger, entries, props)
}
