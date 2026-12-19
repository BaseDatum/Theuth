//! Port of `crates/desktop/ui/src/components/chat/floating/ReplyBubble.tsx`:
//! compact streaming reply preview glass card (`w = 262 px`, `radius = 16 px`) anchored above
//! the floating composer dock, supporting expand/collapse, open-in-pane, and dismiss.

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::panes::floating::open_session;
use crate::panes::floating::use_turn_reply::one_line;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::tooltip;

const COLLAPSED_KEY: &str = "floating/reply-collapsed";

/// Render the floating `ReplyBubble` when a reply preview or active turn is present.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let dock = &s.panes.floating_dock;
    if !dock.open || dock.minimized {
        return None;
    }

    let preview = dock
        .reply_preview
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());

    if preview.is_none() && !dock.active_turn_running {
        return None;
    }

    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let collapsed = s.ui.is_open(COLLAPSED_KEY) && !dock.active_turn_running;

    let body_text = match preview {
        Some(p) if collapsed => one_line(p),
        Some(p) => p.to_string(),
        None => "Thinking…".to_string(),
    };

    let header_label = if dock.active_turn_running {
        "Replying…"
    } else {
        "Reply"
    };

    let toggle_btn = el()
        .key("floating/reply-toggle")
        .role("button")
        .label(if collapsed { "Expand reply" } else { "Collapse reply" })
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(22.0, 22.0)
        .shrink_by(0.0)
        .center()
        .radius(radius::SM)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(COLLAPSED_KEY);
        })
        .child(if collapsed {
            icons::chevron_up(13.0, t.fg_secondary)
        } else {
            icons::chevron_down(13.0, t.fg_secondary)
        });

    let open_btn = tooltip(
        el().key("floating/reply-open")
            .role("button")
            .label("Open session in pane")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(22.0, 22.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::SM)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .on_press(|s: &mut State, tx: &mut Tx| {
                open_session::open_floating_session_in_pane(s, tx);
            })
            .child(icons::external_link(12.0, t.fg_secondary)),
        "Open in chat",
    );

    let dismiss_btn = tooltip(
        el().key("floating/reply-dismiss")
            .role("button")
            .label("Dismiss reply")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(22.0, 22.0)
            .shrink_by(0.0)
            .center()
            .radius(radius::SM)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.panes.floating_dock.reply_preview = None;
                s.ui.close(COLLAPSED_KEY);
            })
            .child(icons::x(12.0, t.fg_secondary)),
        "Dismiss",
    );

    let mut header = row()
        .key("floating/reply-header")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .child(
            el().size(6.0, 6.0)
                .shrink_by(0.0)
                .radius(radius::FULL)
                .fill(if dock.active_turn_running {
                    t.fg_accent
                } else {
                    t.status_success_fg
                }),
        )
        .child(
            text(header_label)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if dock.session_id.is_some() {
        header = header.child(open_btn);
    }
    header = header.child(toggle_btn).child(dismiss_btn);

    let text_el = if collapsed {
        text(body_text)
            .font(text_sm(weight::NORMAL))
            .color(t.foreground)
            .truncate()
            .w_full()
            .min_w(0.0)
    } else {
        text(body_text)
            .font(text_sm(weight::NORMAL))
            .color(t.foreground)
            .w_full()
            .wrap()
    };

    Some(
        col()
            .key("floating/reply-bubble")
            .w(262.0)
            .max_w_full()
            .max_h(if collapsed { 72.0 } else { 220.0 })
            .padding(12.0)
            .gap(6.0)
            .radius(16.0)
            .fill(t.card.alpha(if dark { 0.92 } else { 0.95 }))
            .border(1.0, t.border)
            .child(header)
            .child(
                col()
                    .key("floating/reply-body")
                    .w_full()
                    .min_w(0.0)
                    .min_h(0.0)
                    .child(text_el),
            ),
    )
}
