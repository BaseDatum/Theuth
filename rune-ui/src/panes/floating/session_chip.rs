//! Port of `crates/desktop/ui/src/components/chat/floating/SessionChip.tsx`:
//! glass pill showing the active floating-dock session (with 7 px connection status dot,
//! truncated session name, and link glyph) opening a top-aligned popover to switch sessions,
//! start a new session, open the active session in a tiled chat pane, or detach it.

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el, hairline, row, text};

use crate::app::State;
use crate::icons;
use crate::panes::floating::open_session;
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::{PopoverProps, popover_with};

const POPOVER_KEY: &str = "floating/session-chip";

/// Short display name for the chip (`shortName` in `SessionChip.tsx`).
pub fn short_name(s: &State, session_id: Option<&str>) -> String {
    let Some(id) = session_id else {
        return "New session".to_string();
    };
    let raw = s
        .session
        .slices
        .get(id)
        .map(|sl| sl.title.as_str())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            s.sidebar
                .store
                .sessions
                .iter()
                .find(|sess| sess.id == id)
                .map(|sess| sess.title.as_str())
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or("Untitled");

    let trimmed = raw.trim();
    if trimmed.chars().count() <= 24 {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(23).collect();
        out.push('…');
        out
    }
}

/// Render the `SessionChip` pill and its session-switcher popover.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark {
        t.accent.alpha(0.55)
    } else {
        t.accent.alpha(0.8)
    };

    let active_id = s.panes.floating_dock.session_id.clone();
    let connected = active_id.is_some();
    let running = s.panes.floating_dock.active_turn_running;
    let label = short_name(s, active_id.as_deref());
    let open = s.ui.is_open(POPOVER_KEY);

    let dot_color = if running {
        t.fg_accent
    } else if connected {
        t.status_success_fg
    } else {
        t.fg_tertiary
    };

    let trigger = row()
        .key("floating/session-chip-trigger")
        .role("button")
        .label(format!("Session: {label}"))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .h(26.0)
        .max_w(196.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(radius::FULL)
        .fill(t.card.alpha(if dark { 0.88 } else { 0.92 }))
        .hover_fill(hover_bg)
        .border(1.0, t.border)
        .child(
            el().size(7.0, 7.0)
                .shrink_by(0.0)
                .radius(radius::FULL)
                .fill(dot_color),
        )
        .child(
            text(label)
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .min_w(0.0),
        )
        .child(
            icons::link_2(12.0, t.fg_tertiary)
                .shrink_by(0.0)
                .group_color(t.foreground),
        );

    let content = session_popover_content(s, cx, active_id.as_deref());

    popover_with(
        cx,
        POPOVER_KEY,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .side_offset(6.0)
            .width(Some(260.0))
            .max_height(Some(320.0))
            .padding(6.0),
    )
}

fn session_popover_content(s: &State, cx: &mut Cx<State>, active_id: Option<&str>) -> El {
    let t = tok(cx);
    let mut list = col()
        .key("floating/session-chip-menu")
        .w_full()
        .min_w(0.0)
        .gap(2.0);

    // 1. "New session" row
    let is_new = active_id.is_none();
    list = list.child(menu_row(
        cx,
        "floating/session-opt/new".to_string(),
        icons::plus(14.0, t.fg_secondary),
        "New session".to_string(),
        is_new,
        |s: &mut State, _tx: &mut Tx| {
            s.panes.floating_dock.session_id = None;
            s.panes.floating_dock.reply_preview = None;
            s.panes.floating_dock.active_turn_running = false;
            s.ui.close(POPOVER_KEY);
        },
    ));

    // 2. Recent unarchived root sessions
    let roots: Vec<_> = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|sess| !sess.archived && sess.parent.is_none() && sess.desk.is_none())
        .take(12)
        .collect();

    if !roots.is_empty() {
        list = list.child(hairline(t.border_subtle).my(4.0));
        list = list.child(
            text("Sessions")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(2.0),
        );

        for sess in roots {
            let sid = sess.id.clone();
            let selected = active_id == Some(sid.as_str());
            let title = if sess.title.trim().is_empty() {
                "Untitled".to_string()
            } else {
                sess.title.clone()
            };
            let dot = el()
                .size(6.0, 6.0)
                .shrink_by(0.0)
                .radius(radius::FULL)
                .fill(if sess.running {
                    t.fg_accent
                } else {
                    t.fg_tertiary.alpha(0.5)
                });
            let pick_id = sid.clone();
            list = list.child(menu_row(
                cx,
                format!("floating/session-opt/{sid}"),
                dot,
                title,
                selected,
                move |s: &mut State, _tx: &mut Tx| {
                    s.panes.floating_dock.session_id = Some(pick_id.clone());
                    crate::session::ensure_loaded(s, &pick_id);
                    crate::panes::floating::use_turn_reply::sync_turn_reply(s);
                    s.ui.close(POPOVER_KEY);
                },
            ));
        }
    }

    // 3. Actions for currently attached session
    if active_id.is_some() {
        list = list.child(hairline(t.border_subtle).my(4.0));
        list = list.child(menu_row(
            cx,
            "floating/session-opt/open-in-chat".to_string(),
            icons::external_link(14.0, t.fg_secondary),
            "Open in chat".to_string(),
            false,
            |s: &mut State, tx: &mut Tx| {
                open_session::open_floating_session_in_pane(s, tx);
            },
        ));
        list = list.child(menu_row(
            cx,
            "floating/session-opt/detach".to_string(),
            icons::unlink(14.0, t.fg_secondary),
            "Detach this session".to_string(),
            false,
            |s: &mut State, _tx: &mut Tx| {
                s.panes.floating_dock.session_id = None;
                s.panes.floating_dock.reply_preview = None;
                s.panes.floating_dock.active_turn_running = false;
                s.ui.close(POPOVER_KEY);
            },
        ));
    }

    list
}

fn menu_row(
    cx: &mut Cx<State>,
    key: String,
    leading: El,
    label: String,
    selected: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let mut r = row()
        .key(key)
        .role("menuitem")
        .label(label.clone())
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(radius::MD)
        .fill(if selected {
            t.accent.alpha(0.45)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(hover_bg)
        .on_press(on_press)
        .child(leading)
        .child(
            text(label)
                .font(text_xs(if selected {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if selected {
        r = r.child(icons::check(13.0, t.fg_accent).shrink_by(0.0));
    }
    r
}
