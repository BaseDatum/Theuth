//! Reusable status bar atoms: `StatusDot`, `KindTag`, `QueuedChip`, `NeedsYou` badge,
//! `Reconnect` countdown + `Relaunch` offer, separator, and compact `PhoneStatusLine`.
//!
//! Lane: `status-bar`.
//! React sources:
//! - `crates/desktop/ui/src/components/status/parts.tsx`
//! - `crates/desktop/ui/src/components/status/PhoneStatusLine.tsx`

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, LoopSpec, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::rpc::ConnState;
use crate::sidebar::attention_badge;
use crate::status::model::{
    Dot, dot_color, dot_of, event_rate, is_down, kind_tag_style, live_state, seconds_until,
};
use crate::status::store;
use crate::status::{NoticeKind, StatusPopover};
use crate::theme::{font, tok, weight};

/// Base 11 px status-bar text style with tabular numerals (`text-[11px] tabular-nums`).
#[inline]
pub fn status_text_style(w: f32) -> TextStyle {
    TextStyle::new(11.0, w).lh(14.0).family(font::SANS)
}

/// Base 10.5 px monospace status-bar text style (`text-[10.5px] font-mono tabular-nums`).
#[inline]
pub fn status_mono_style(w: f32) -> TextStyle {
    TextStyle::new(10.5, w).lh(14.0).family(font::MONO)
}

/// Status-bar vertical divider (`w-px h-3 bg-border-subtle shrink-0`).
pub fn sep(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().w(1.0)
        .h(12.0)
        .shrink_by(0.0)
        .fill(t.border_subtle)
        .a11y_hidden()
}

/// Active engine display name (`parts.tsx` / `engine_switcher.rs:76`).
pub fn engine_name(s: &State) -> String {
    s.pickers
        .mesh
        .as_ref()
        .map(|m| m.self_name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("This machine")
        .to_string()
}

/// Render the engine connection status dot (`parts.tsx:StatusDot`).
///
/// - `small == true`: `5 × 5` px (`w-[5px] h-[5px]`)
/// - `small == false`: `7 × 7` px (`w-[7px] h-[7px]`)
/// - Pulses on a 2.4 s opacity cycle (`1.0 <-> 0.45`) when `dot.pulse` is true and motion is allowed.
pub fn status_dot(cx: &Cx<State>, dot: Dot, small: bool) -> El {
    let t = tok(cx);
    let size = if small { 5.0 } else { 7.0 };
    let color = dot_color(dot.tone, t);
    let mut node = el()
        .size(size, size)
        .radius(size * 0.5)
        .shrink_by(0.0)
        .fill(color)
        .a11y_hidden();

    if dot.pulse && !cx.system_reduced_motion() && !rune::is_headless() {
        node = node.looping(LoopSpec::opacity(2.4, 0.0, 0.45, 1.0));
    }
    node
}

/// Render the 14 px pill tag for a [`NoticeKind`] (`parts.tsx:KindTag`).
pub fn kind_tag(cx: &Cx<State>, kind: NoticeKind) -> El {
    let t = tok(cx);
    let style = kind_tag_style(kind, t);
    let label_style = TextStyle::new(9.5, weight::MEDIUM)
        .lh(11.0)
        .tracking(0.2)
        .family(font::SANS);

    let mut children = Vec::with_capacity(2);
    if kind == NoticeKind::Progress {
        let mut spinner = icons::loader_circle(9.0, style.fg);
        if !cx.system_reduced_motion() && !rune::is_headless() {
            spinner = spinner.looping(LoopSpec::rotation(1.0).essential(true));
        }
        children.push(spinner);
    }
    children.push(
        text(style.label)
            .font(label_style)
            .color(style.fg)
            .unselectable(),
    );

    row()
        .h(14.0)
        .px(5.0)
        .gap(3.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(style.bg)
        .children(children)
}

/// Compute the lane-1 "needs you" count from roster attention items, falling back to
/// pending approvals + asks + secrets (`parts.tsx:useNeedsYou`).
pub fn needs_you_count(s: &State) -> usize {
    if !s.sidebar.store.attention.is_empty() {
        let lane1 = attention_badge::lane1_count(&s.sidebar.store.attention);
        if lane1 > 0 {
            return lane1;
        }
    }
    s.session.approvals.len() + s.session.asks.len() + s.session.secrets.len()
}

/// Find the best session ID to focus when the user clicks the `NeedsYou` badge.
pub fn first_needs_you_session(s: &State) -> Option<String> {
    if let Some(item) = s
        .sidebar
        .store
        .attention
        .iter()
        .find(|it| attention_badge::lane_of(it) == 1 && it.session.is_some())
    {
        if let Some(sid) = item.session.as_ref().filter(|id| !id.is_empty()) {
            return Some(sid.clone());
        }
    }
    if let Some(a) = s.session.approvals.values().next() {
        if !a.session_id.is_empty() {
            return Some(a.session_id.clone());
        }
    }
    if let Some(a) = s.session.asks.values().next() {
        if !a.session_id.is_empty() {
            return Some(a.session_id.clone());
        }
    }
    if let Some(sec) = s.session.secrets.values().next() {
        if !sec.session_id.is_empty() {
            return Some(sec.session_id.clone());
        }
    }
    None
}

/// Outbox queued-messages chip (`parts.tsx:QueuedChip`), visible when held outbox items > 0.
pub fn queued_chip(s: &State, cx: &Cx<State>, compact: bool) -> Option<El> {
    let n = s.composer.outbox.held.len();
    if n == 0 {
        return None;
    }
    let t = tok(cx);
    let label = if compact {
        format!("{n}q")
    } else {
        format!("{n} queued")
    };
    Some(
        row()
            .key("status/queued-chip")
            .h(16.0)
            .px(5.0)
            .items_center()
            .shrink_by(0.0)
            .radius(3.0)
            .fill(t.layer_2)
            .border(1.0, t.border_subtle)
            .child(
                text(label)
                    .font(status_mono_style(weight::MEDIUM))
                    .font_features([(*b"tnum", 1)])
                    .color(t.fg_secondary)
                    .unselectable(),
            ),
    )
}

/// Amber attention badge (`parts.tsx:NeedsYou`), clickable to jump to the next pending
/// approval, ask, or secret request.
pub fn needs_you_badge(s: &State, cx: &Cx<State>) -> Option<El> {
    let n = needs_you_count(s);
    if n == 0 {
        return None;
    }
    let t = tok(cx);
    let label = if n == 1 {
        "1 needs you".to_string()
    } else {
        format!("{n} need you")
    };
    let target_sid = first_needs_you_session(s);

    Some(
        row()
            .key("status/needs-you")
            .role("button")
            .label(label.clone())
            .h(16.0)
            .px(5.0)
            .gap(4.0)
            .items_center()
            .shrink_by(0.0)
            .radius(3.0)
            .fill(t.warning_bg)
            .hover_fill(t.warning.alpha(0.22))
            .press_fill(t.warning.alpha(0.28))
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .focus_ring(1.5, 0.0, t.ring)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::close_all_status_popovers(s);
                if let Some(sid) = target_sid.clone().or_else(|| first_needs_you_session(s)) {
                    navigate(s, Route::Session(sid), tx);
                }
            })
            .child(
                el().size(5.0, 5.0)
                    .radius(2.5)
                    .shrink_by(0.0)
                    .fill(t.warning)
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .font(status_text_style(weight::MEDIUM))
                    .font_features([(*b"tnum", 1)])
                    .color(t.warning)
                    .unselectable(),
            ),
    )
}

/// Reconnect countdown strip with `Retry now` and 10 s `Relaunch` offer (`parts.tsx:Reconnect`).
pub fn reconnect_strip(s: &State, cx: &Cx<State>, compact: bool) -> Option<El> {
    let now = now_ms();
    let eff = live_state(s.conn, s.status.last_rx_ms, now);
    if !is_down(eff) {
        return None;
    }
    let t = tok(cx);
    let retry = s.rpc.retry();
    let secs = seconds_until(retry.at_ms, now);
    let offer_relaunch = store::should_offer_relaunch(s);
    let relaunching = store::is_relaunching();

    let countdown_text = match secs {
        Some(n) if n > 0 => format!("Reconnecting in {n}s"),
        _ => "Reconnecting…".to_string(),
    };

    let mut children: Vec<El> = Vec::with_capacity(5);
    children.push(
        text(countdown_text)
            .font(status_text_style(weight::NORMAL))
            .font_features([(*b"tnum", 1)])
            .color(t.danger)
            .truncate()
            .unselectable(),
    );

    if retry.attempt > 1 && !compact {
        children.push(
            text(format!("· attempt {}", retry.attempt))
                .font(status_text_style(weight::NORMAL))
                .font_features([(*b"tnum", 1)])
                .color(t.fg_tertiary)
                .shrink_by(0.0)
                .unselectable(),
        );
    }

    children.push(
        status_inline_action(
            cx,
            "status/retry-now",
            "Retry now",
            t.fg_secondary,
            t.fg_primary,
            |s, _tx| {
                s.rpc.retry_now();
            },
        ),
    );

    if offer_relaunch {
        let relaunch_label = if relaunching {
            "Relaunching…"
        } else {
            "Relaunch"
        };
        children.push(
            status_inline_action(
                cx,
                "status/relaunch",
                relaunch_label,
                t.danger,
                t.danger,
                |s, _tx| {
                    if !store::is_relaunching() {
                        store::request_relaunch(s);
                    }
                },
            ),
        );
    }

    Some(
        row()
            .key("status/reconnect-strip")
            .items_center()
            .gap(6.0)
            .min_w(0.0)
            .children(children),
    )
}

/// Compact inline action button used inside the status bar (Retry now, Relaunch, notice action).
pub fn status_inline_action(
    cx: &Cx<State>,
    key: impl Into<String>,
    label: impl Into<String>,
    fg: Color,
    hover_fg: Color,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let label_s = label.into();
    let _ = hover_fg;
    row()
        .key(key.into())
        .role("button")
        .label(label_s.clone())
        .h(16.0)
        .px(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .hover_fill(t.accent.alpha(0.65))
        .press_fill(t.accent)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .border_sides([0.0, 0.0, 1.0, 0.0], fg.alpha(0.45))
        .on_press(on_press)
        .child(
            text(label_s)
                .font(status_text_style(weight::MEDIUM))
                .color(fg)
                .unselectable(),
        )
}

/// Execute primary action on a notice and dismiss it (`parts.tsx:act`).
pub fn act_notice(s: &mut State, id: &str, tx: &mut Tx) {
    store::run_notice_action(s, id, tx);
}

/// Cancel or dismiss a notice (`parts.tsx:close`).
pub fn close_notice(s: &mut State, id: &str, tx: &mut Tx) {
    store::run_notice_cancel(s, id, tx);
}

/// Compact narrow-viewport status line (`components/status/PhoneStatusLine.tsx`).
///
/// Displays status dot + engine name + reconnect or active notice pill + needs-you count.
pub fn phone_status_line(s: &State, cx: &Cx<State>) -> El {
    let t = tok(cx);
    let now = now_ms();
    let eff = live_state(s.conn, s.status.last_rx_ms, now);
    let down = is_down(eff);
    let rate = event_rate(&s.status.buckets);
    let needs = needs_you_count(s);
    let dot = dot_of(eff, needs, rate);
    let name = engine_name(s);

    let bg = if down {
        t.sidebar.mix(t.status_danger_fg, 0.08)
    } else if store::pause_all_snapshot(s).paused {
        t.sidebar.mix(t.share_amber, 0.18)
    } else {
        t.sidebar
    };

    let mut left_children: Vec<El> = Vec::with_capacity(4);
    left_children.push(status_dot(cx, dot, true));

    let label = if down {
        format!("{name} disconnected")
    } else if eff == ConnState::Connecting {
        format!("{name} connecting…")
    } else {
        name
    };
    left_children.push(
        text(label)
            .font(status_text_style(weight::MEDIUM))
            .color(if down { t.danger } else { t.fg_secondary })
            .truncate()
            .unselectable(),
    );

    if let Some(rc) = reconnect_strip(s, cx, true) {
        left_children.push(rc);
    } else if let Some(notice) = &s.status.current_notice {
        left_children.push(kind_tag(cx, notice.kind));
        left_children.push(
            text(notice.text.clone())
                .font(status_text_style(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate()
                .unselectable(),
        );
    }

    let mut right_children: Vec<El> = Vec::with_capacity(3);
    if let Some(q) = queued_chip(s, cx, true) {
        right_children.push(q);
    }
    if let Some(ny) = needs_you_badge(s, cx) {
        right_children.push(ny);
    }
    let unread = store::unread_error_count(s);
    if unread > 0 {
        right_children.push(
            row()
                .key("status/phone-unread-errors")
                .role("button")
                .label(format!("{unread} unread errors"))
                .h(16.0)
                .px(4.0)
                .gap(3.0)
                .items_center()
                .radius(3.0)
                .hover_fill(t.danger_bg)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    store::toggle_popover(s, StatusPopover::NoticeHistory);
                })
                .child(el().size(5.0, 5.0).radius(2.5).fill(t.danger).a11y_hidden())
                .child(
                    text(unread.to_string())
                        .font(status_mono_style(weight::MEDIUM))
                        .color(t.danger)
                        .unselectable(),
                ),
        );
    }

    row()
        .key("status/phone-line")
        .w_full()
        .h(22.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .fill(bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .items_center()
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    store::toggle_popover(s, StatusPopover::NoticeHistory);
                })
                .children(left_children),
        )
        .child(
            row()
                .gap(4.0)
                .items_center()
                .shrink_by(0.0)
                .children(right_children),
        )
}

/// Helper to build a muted vertical info row inside status-bar popovers.
pub fn popover_meta_row(cx: &Cx<State>, label: &str, value: impl Into<String>) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(
            text(label)
                .font(TextStyle::new(11.0, weight::NORMAL).lh(15.0).family(font::SANS))
                .color(t.muted_foreground)
                .shrink_by(0.0),
        )
        .child(spacer())
        .child(
            text(value.into())
                .font(TextStyle::new(11.0, weight::MEDIUM).lh(15.0).family(font::MONO))
                .font_features([(*b"tnum", 1)])
                .color(t.popover_foreground)
                .truncate(),
        )
}

/// Helper to build a small dismiss/close icon button (`×`) inside notices and popovers.
pub fn icon_close_button(
    cx: &Cx<State>,
    key: impl Into<String>,
    a11y_label: impl Into<String>,
    size: f32,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(key.into())
        .role("button")
        .label(a11y_label.into())
        .size(size, size)
        .items_center()
        .justify_center()
        .shrink_by(0.0)
        .radius(3.0)
        .hover_fill(t.accent.alpha(0.75))
        .press_fill(t.accent)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(on_press)
        .child(icons::x((size - 4.0).max(9.0), t.fg_tertiary))
}

/// Helper for inline destructive / error alert banner inside status popovers.
pub fn popover_error_banner(cx: &Cx<State>, msg: &str) -> El {
    let t = tok(cx);
    col()
        .w_full()
        .px(8.0)
        .py(6.0)
        .radius(5.0)
        .fill(t.danger_bg)
        .border(1.0, t.danger.alpha(0.35))
        .child(
            text(msg)
                .font(TextStyle::new(11.0, weight::NORMAL).lh(15.0).family(font::SANS))
                .color(t.danger)
                .w_full()
                .wrap(),
        )
}
