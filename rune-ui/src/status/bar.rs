//! Global 22 px bottom `StatusBar`.
//!
//! Layout & parity port of:
//! - `crates/desktop/ui/src/components/status/StatusBar.tsx`
//! - `crates/desktop/ui/src/components/window/DesktopViewingPill.tsx`
//! - `crates/desktop/ui/src/components/public-share/PublicSharePill.tsx`
//! - `crates/desktop/ui/src/components/public-share/EventsChip.tsx`
//!
//! Left:   `StatusDot` (7 px, 2.4 s pulse) + engine name + `Sep` + `WorkspaceChip` + `Sep`
//! Center: `NoticeSlot` (350 ms enter / 200 ms fade hold, `KindTag`, detail, sticky action & `×`
//!         dismiss) or `Reconnect` strip (countdown + attempt + `Retry now` + 10 s `Relaunch`),
//!         clicking opens `NoticeHistory`.
//! Right:  `DesktopViewingPill`, `PublicSharePill` (breathing pulse), `EventsChip` (1.8 s blip ring),
//!         `QueuedChip`, `NeedsYou` badge, `PauseAll`, `Sep`, unread error badge, Plucked-Cord
//!         cubic-Bezier sparkline (`184×14` / `46×14`) + `ev/s` mono readout.
//!
//! Lane: `status-bar`.

#![allow(dead_code)]

use rune::{
    Align, Cursor, Cx, El, LoopSpec, ScrollSpec, Side, Spring, SpringPair, TextStyle, Transition,
    Tx, canvas, canvas_live, col, el, row, spacer, text,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::rpc::ConnState;
use crate::status::model::{
    EventsChipTone, SPARK_H, SharePillTone, dot_of, event_rate, events_chip_model,
    format_display_label, format_last_delivery, format_rate, is_active_share, is_awaiting_approval,
    is_down, live_state, pill_time_left, share_host_path, share_pill_model, share_source_kind,
    shorten_endpoint_path, total_rejected,
};
use crate::status::parts::{
    act_notice, close_notice, engine_name, icon_close_button, kind_tag, needs_you_badge,
    needs_you_count, popover_error_banner, popover_meta_row, queued_chip, reconnect_strip, sep,
    status_dot, status_inline_action, status_mono_style, status_text_style,
};
use crate::status::{NoticeItem, NoticeKind, StatusPopover, notice_history, pause_all, store, workspace_chip};
use crate::theme::{font, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::popover::{PopoverProps, popover_with};
use crate::wire::types::{Access, ApprovalStatus, Share, ShareState};

/// Exact bottom status bar height in logical points (`h-[22px]`).
pub const STATUS_BAR_HEIGHT: f32 = 22.0;

/// Render the global 22 px bottom `StatusBar` and its portaled popovers.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};

    static BYPASS_NONCE: AtomicU64 = AtomicU64::new(1);

    let now = now_ms();
    let (win_w, _) = cx.window_size();
    let narrow = win_w < 900.0;
    let eff = live_state(s.conn, s.status.last_rx_ms, now);
    let down = is_down(eff);
    let updating = store::is_updating();
    let paused = pause_all::is_paused_tint(s);
    let rate = event_rate(&s.status.buckets);
    let needs = needs_you_count(s);
    let dot = dot_of(eff, needs, rate);
    let unread_errs = store::unread_error_count(s);
    let blipping = store::is_events_blipping(s);

    // Keep LiveShape / LiveText synced even on memo hits so live rate & sparkline stay fresh.
    if !rune::is_headless() {
        let t = tok(cx);
        let w = store::spark_width(s);
        let spark_color = if down {
            t.danger.alpha(0.75)
        } else if rate > 0.0 {
            t.fg_secondary
        } else {
            t.fg_tertiary.alpha(0.65)
        };
        store::sync_sparkline_live(s, w, spark_color);
        store::sync_rate_live(rate);
    }

    let any_popover_open = s.status.active_popover.is_some()
        || s.ui.is_open(store::POPOVER_DESKTOP_VIEWING)
        || s.ui.is_open(store::POPOVER_PUBLIC_SHARES)
        || s.ui.is_open(store::POPOVER_EVENTS);

    let version: u64 = if rune::is_headless() || down || any_popover_open {
        BYPASS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0u8.hash(&mut h);
        cx.system_dark().hash(&mut h);
        cx.system_reduced_motion().hash(&mut h);
        narrow.hash(&mut h);
        std::mem::discriminant(&eff).hash(&mut h);
        updating.hash(&mut h);
        paused.hash(&mut h);
        s.status.pause_all.hash(&mut h);
        std::mem::discriminant(&dot.tone).hash(&mut h);
        dot.pulse.hash(&mut h);
        (rate > 0.0).hash(&mut h);
        store::spark_width(s).to_bits().hash(&mut h);
        needs.hash(&mut h);
        unread_errs.hash(&mut h);
        blipping.hash(&mut h);
        s.composer.outbox.held.len().hash(&mut h);
        s.sidebar.store.running_elsewhere.hash(&mut h);
        s.sidebar.spaces.popover_open.hash(&mut h);
        s.sidebar.spaces.switcher_open.hash(&mut h);
        s.pickers.mesh.as_ref().map(|m| m.self_name.as_str()).hash(&mut h);
        s.pickers.active_lens_id.hash(&mut h);
        s.pickers.lenses.len().hash(&mut h);
        for l in &s.pickers.lenses {
            l.id.hash(&mut h);
            l.name.hash(&mut h);
            l.color.hash(&mut h);
            l.archived.hash(&mut h);
        }
        if let Some(n) = &s.status.current_notice {
            true.hash(&mut h);
            n.id.hash(&mut h);
            std::mem::discriminant(&n.kind).hash(&mut h);
            n.text.hash(&mut h);
            n.detail.hash(&mut h);
            n.action_label.hash(&mut h);
            n.cancel_label.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        if let Some(n) = &s.status.held_notice {
            true.hash(&mut h);
            n.id.hash(&mut h);
            n.text.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        store::notice_enter_seq().hash(&mut h);
        if let Some(dv) = &s.status.desktop_viewing {
            true.hash(&mut h);
            dv.session_id.hash(&mut h);
            dv.label.hash(&mut h);
            dv.interactive.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        s.status.active_public_shares.hash(&mut h);
        let ps_snap = store::public_shares_snapshot();
        ps_snap.shares.len().hash(&mut h);
        ps_snap.edge_pending.hash(&mut h);
        let ev_snap = store::events_status_snapshot();
        ev_snap.receiver.is_some().hash(&mut h);
        ev_snap.endpoints.len().hash(&mut h);
        // Ensure memo hash is strictly distinct from the low BYPASS_NONCE range.
        h.finish() | (1u64 << 63)
    };

    rune::memo(notice_history::BAR_ANCHOR_KEY, version, || {
        let t = tok(cx);
        let name = engine_name(s);

        // Background tint: 8% danger when down, 18% share_amber when paused, else sidebar surface.
        let bar_bg = if down {
            t.sidebar.mix(t.status_danger_fg, 0.08)
        } else if paused {
            t.sidebar.mix(t.share_amber, 0.18)
        } else {
            t.sidebar
        };

        // --- Left section: StatusDot + engine name + Sep + WorkspaceChip + Sep ---
        let (engine_label, engine_color) = if down {
            (format!("{name} disconnected"), t.danger)
        } else if updating && eff != ConnState::Open {
            (format!("{name} updating"), t.fg_tertiary)
        } else if eff == ConnState::Connecting {
            (format!("{name} connecting…"), t.fg_tertiary)
        } else {
            (name, t.fg_secondary)
        };

        let left = row()
            .key("status/left")
            .items_center()
            .gap(6.0)
            .shrink_by(0.0)
            .child(status_dot(cx, dot, false))
            .child(
                text(engine_label)
                    .font(status_text_style(weight::MEDIUM))
                    .color(engine_color)
                    .max_w(192.0)
                    .truncate()
                    .unselectable(),
            )
            .child(sep(cx))
            .child(workspace_chip::view(s, cx))
            .child(sep(cx));

        // --- Center section: Reconnect strip OR animated NoticeSlot (click opens NoticeHistory) ---
        let center = render_center_slot(s, cx, down);

        // --- Right section: DesktopViewing, PublicShare, Events, Queued, NeedsYou, PauseAll, Sep, Unread, Sparkline + ev/s ---
        let mut right_children: Vec<El> = Vec::with_capacity(11);

        if let Some(dv) = render_desktop_viewing_pill(s, cx) {
            right_children.push(dv);
        }
        if let Some(ps) = render_public_share_pill(s, cx, now) {
            right_children.push(ps);
        }
        if let Some(ev) = render_events_chip(s, cx, now) {
            right_children.push(ev);
        }
        if let Some(q) = queued_chip(s, cx, narrow) {
            right_children.push(q);
        }
        if let Some(ny) = needs_you_badge(s, cx) {
            right_children.push(ny);
        }
        if let Some(pa) = pause_all::view_opt(s, cx, narrow) {
            right_children.push(pa);
        }

        right_children.push(sep(cx));

        if unread_errs > 0 {
            right_children.push(render_unread_errors_badge(cx, unread_errs));
        }

        right_children.push(render_sparkline_and_rate(s, cx, down, rate));

        let right = row()
            .key("status/right")
            .items_center()
            .gap(6.0)
            .shrink_by(0.0)
            .children(right_children);

        row()
            .role("status")
            .label("Status bar")
            .w_full()
            .h(STATUS_BAR_HEIGHT)
            .px(10.0)
            .gap(8.0)
            .items_center()
            .fill(bar_bg)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(left)
            .child(center)
            .child(right)
            .child(notice_history::view(s, cx))
    })
}

// ---------------------------------------------------------------------------
// Center slot: NoticeSlot + Reconnect strip
// ---------------------------------------------------------------------------

fn render_center_slot(s: &State, cx: &Cx<State>, down: bool) -> El {
    let t = tok(cx);

    if down {
        if let Some(rc) = reconnect_strip(s, cx, false) {
            return row()
                .key("status/center")
                .grow(1.0)
                .min_w(0.0)
                .h(STATUS_BAR_HEIGHT)
                .items_center()
                .child(rc);
        }
    }

    let (notice_opt, fading) = match (&s.status.current_notice, &s.status.held_notice) {
        (Some(cur), _) => (Some(cur), false),
        (None, Some(held)) => (Some(held), true),
        (None, None) => (None, false),
    };

    let Some(notice) = notice_opt else {
        // Empty center slot still acts as a subtle click target to open NoticeHistory.
        return row()
            .key("status/center")
            .role("button")
            .label("Open recent notices")
            .grow(1.0)
            .min_w(0.0)
            .h(STATUS_BAR_HEIGHT)
            .items_center()
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                store::toggle_popover(s, StatusPopover::NoticeHistory);
            });
    };

    let notice_el = render_notice_pill(cx, notice, fading);

    row()
        .key("status/center")
        .grow(1.0)
        .min_w(0.0)
        .h(STATUS_BAR_HEIGHT)
        .items_center()
        .gap(6.0)
        .clip_x()
        .child(
            row()
                .key("status/notice-trigger")
                .role("button")
                .label(format!("Notice: {}. Open notice history", notice.text))
                .grow(1.0)
                .min_w(0.0)
                .h(18.0)
                .px(4.0)
                .items_center()
                .radius(3.0)
                .hover_fill(t.accent.alpha(0.55))
                .press_fill(t.accent.alpha(0.75))
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .focus_ring(1.5, 0.0, t.ring)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    store::toggle_popover(s, StatusPopover::NoticeHistory);
                })
                .child(notice_el),
        )
}

fn render_notice_pill(cx: &Cx<State>, notice: &NoticeItem, fading: bool) -> El {
    let t = tok(cx);
    let reduced = cx.system_reduced_motion() || rune::is_headless();
    let seq = store::notice_enter_seq();
    let sticky = notice.kind == NoticeKind::Progress
        || notice.action_label.is_some()
        || notice.cancel_label.is_some();

    let mut children: Vec<El> = Vec::with_capacity(6);
    children.push(kind_tag(cx, notice.kind));
    children.push(
        text(notice.text.clone())
            .font(status_text_style(weight::NORMAL))
            .color(t.fg_secondary)
            .min_w(0.0)
            .truncate()
            .unselectable(),
    );

    if let Some(detail) = notice.detail.as_deref().filter(|d| !d.is_empty()) {
        children.push(
            text(format!("· {detail}"))
                .font(status_text_style(weight::NORMAL))
                .color(t.fg_tertiary)
                .min_w(0.0)
                .truncate()
                .unselectable(),
        );
    }

    if !fading {
        if let Some(act_label) = &notice.action_label {
            let id_act = notice.id.clone();
            children.push(status_inline_action(
                cx,
                format!("status/notice-act/{}", notice.id),
                act_label.clone(),
                t.fg_primary,
                t.fg_primary,
                move |s, tx| {
                    act_notice(s, &id_act, tx);
                },
            ));
        }

        if let Some(cancel_label) = &notice.cancel_label {
            let id_cancel = notice.id.clone();
            children.push(status_inline_action(
                cx,
                format!("status/notice-cancel/{}", notice.id),
                cancel_label.clone(),
                t.fg_tertiary,
                t.fg_secondary,
                move |s, tx| {
                    close_notice(s, &id_cancel, tx);
                },
            ));
        } else if sticky {
            let id_close = notice.id.clone();
            children.push(icon_close_button(
                cx,
                format!("status/notice-dismiss/{}", notice.id),
                "Dismiss notice",
                15.0,
                move |s, tx| {
                    close_notice(s, &id_close, tx);
                },
            ));
        }
    }

    let mut inner = row()
        .key(format!("status/notice-body/{}/{seq}", notice.id))
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .children(children);

    if fading {
        inner = inner.opacity(0.35);
    } else if !reduced {
        // 350 ms enter slide-up + fade, 200 ms exit fade (`StatusBar.tsx` + `styles.css`).
        let trans = Transition::asymmetric(
            Transition::offset(0.0, 6.0).combined(Transition::opacity()),
            Transition::opacity(),
        )
        .springs(SpringPair::new(
            Spring::new(0.35, 0.0),
            Spring::new(0.20, 0.0),
        ));
        inner = inner.transition(trans);
    }

    inner
}

// ---------------------------------------------------------------------------
// Unread error counter badge
// ---------------------------------------------------------------------------

fn render_unread_errors_badge(cx: &Cx<State>, count: usize) -> El {
    let t = tok(cx);
    row()
        .key("status/unread-errors")
        .role("button")
        .label(format!("{count} unread errors. Open notice history"))
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(t.danger_bg)
        .hover_fill(t.danger.alpha(0.22))
        .press_fill(t.danger.alpha(0.28))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::toggle_popover(s, StatusPopover::NoticeHistory);
        })
        .child(
            el().size(5.0, 5.0)
                .radius(2.5)
                .shrink_by(0.0)
                .fill(t.danger)
                .a11y_hidden(),
        )
        .child(
            text(count.to_string())
                .font(status_mono_style(weight::SEMIBOLD))
                .font_features([(*b"tnum", 1)])
                .color(t.danger)
                .unselectable(),
        )
}

// ---------------------------------------------------------------------------
// Plucked-Cord sparkline (`184×14` / `46×14`) + `ev/s` mono readout
// ---------------------------------------------------------------------------

fn render_sparkline_and_rate(s: &State, cx: &Cx<State>, down: bool, rate: f32) -> El {
    let t = tok(cx);
    let w = store::spark_width(s);
    let h = SPARK_H;
    let spark_color = if down {
        t.danger.alpha(0.75)
    } else if rate > 0.0 {
        t.fg_secondary
    } else {
        t.fg_tertiary.alpha(0.65)
    };

    let spark_canvas = if rune::is_headless() {
        canvas(store::build_sparkline_shape(s, w, spark_color))
            .key("status/sparkline")
            .size(w, h)
            .shrink_by(0.0)
            .a11y_hidden()
    } else {
        store::sync_sparkline_live(s, w, spark_color);
        canvas_live(store::sparkline_live_shape())
            .key("status/sparkline")
            .size(w, h)
            .live_width(store::sparkline_live_width())
            .shrink_by(0.0)
            .a11y_hidden()
    };

    let rate_text = format!("{} ev/s", format_rate(rate));
    let mut rate_el = text(rate_text)
        .key("status/rate")
        .font(status_mono_style(weight::NORMAL))
        .font_features([(*b"tnum", 1)])
        .color(t.fg_tertiary)
        .min_w(42.0)
        .shrink_by(0.0)
        .unselectable();
    if !rune::is_headless() {
        store::sync_rate_live(rate);
        rate_el = rate_el.live_text(store::rate_live_text());
    }

    row()
        .key("status/rate-group")
        .items_center()
        .gap(6.0)
        .shrink_by(0.0)
        .child(spark_canvas)
        .child(rate_el)
}

// ---------------------------------------------------------------------------
// DesktopViewingPill (`components/window/DesktopViewingPill.tsx`)
// ---------------------------------------------------------------------------

fn render_desktop_viewing_pill(s: &State, cx: &Cx<State>) -> Option<El> {
    let snap = store::desktop_viewing_snapshot(s);
    if snap.active_viewers == 0 {
        return None;
    }
    let t = tok(cx);
    let open = s.ui.is_open(store::POPOVER_DESKTOP_VIEWING);
    let label = if snap.active_viewers > 1 {
        format!("Viewing · {}", snap.active_viewers)
    } else {
        "Viewing".to_string()
    };

    let mut pulse_dot = el()
        .size(5.0, 5.0)
        .radius(2.5)
        .shrink_by(0.0)
        .fill(t.status_warning_fg)
        .a11y_hidden();
    if !cx.system_reduced_motion() && !rune::is_headless() {
        pulse_dot = pulse_dot.looping(LoopSpec::opacity(2.0, 0.0, 0.4, 1.0));
    }

    let trigger = row()
        .key("status/desktop-viewing-pill")
        .role("button")
        .label(format!("Desktop being viewed ({})", snap.active_viewers))
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(t.warning_bg)
        .border(1.0, t.status_warning_fg.alpha(0.35))
        .hover_fill(t.warning.alpha(0.24))
        .press_fill(t.warning.alpha(0.30))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::toggle_pill_popover(s, store::POPOVER_DESKTOP_VIEWING);
        })
        .child(pulse_dot)
        .child(
            icons::monitor(10.0, t.status_warning_fg)
                .shrink_by(0.0)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(status_text_style(weight::MEDIUM))
                .font_features([(*b"tnum", 1)])
                .color(t.status_warning_fg)
                .unselectable(),
        );

    let content = if open {
        let displays_text = if snap.displays.is_empty() {
            "Primary display".to_string()
        } else {
            snap.displays
                .iter()
                .map(|d| format_display_label(d))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let mut body: Vec<El> = Vec::with_capacity(5);
        body.push(
            text("Desktop is being viewed")
                .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                .color(t.popover_foreground)
                .w_full()
                .wrap(),
        );
        body.push(popover_meta_row(
            cx,
            "Active viewers",
            snap.active_viewers.to_string(),
        ));
        body.push(popover_meta_row(cx, "Displays", displays_text));
        if let Some(err) = &snap.error {
            body.push(popover_error_banner(cx, err));
        }
        body.push(
            row()
                .w_full()
                .pt(4.0)
                .items_center()
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.stopping {
                            "Stopping…".to_string()
                        } else {
                            "Stop viewing".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Xs)
                            .disabled(snap.stopping)
                            .key("status/desktop-viewing-stop"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::desktop_viewing_stop(s);
                    }),
                ),
        );
        col().w_full().gap(6.0).children(body)
    } else {
        el()
    };

    Some(popover_with(
        cx,
        store::POPOVER_DESKTOP_VIEWING,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(272.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Desktop viewing status")
            .on_close(|s, _tx| {
                store::close_all_status_popovers(s);
            }),
    ))
}

// ---------------------------------------------------------------------------
// PublicSharePill (`components/public-share/PublicSharePill.tsx`)
// ---------------------------------------------------------------------------

fn render_public_share_pill(s: &State, cx: &Cx<State>, now: u64) -> Option<El> {
    let snap = store::public_shares_snapshot();
    let model = share_pill_model(
        &snap.shares,
        snap.edge_pending.as_deref(),
        s.status.active_public_shares,
        now,
    )?;

    let t = tok(cx);
    let open = s.ui.is_open(store::POPOVER_PUBLIC_SHARES);

    let (fg, bg, border_c, breathe) = match model.tone {
        SharePillTone::Live => (
            t.status_success_fg,
            t.status_success_fg.alpha(0.11),
            t.status_success_fg.alpha(0.32),
            true,
        ),
        SharePillTone::Pending | SharePillTone::EdgePending => (
            t.status_warning_fg,
            t.share_amber.alpha(0.16),
            t.share_amber.alpha(0.40),
            true,
        ),
        SharePillTone::Offline => (
            t.fg_secondary,
            t.layer_2,
            t.border_subtle,
            false,
        ),
        SharePillTone::Danger => (
            t.danger,
            t.danger_bg,
            t.danger.alpha(0.40),
            true,
        ),
    };

    let mut dot_el = el()
        .size(5.0, 5.0)
        .radius(2.5)
        .shrink_by(0.0)
        .fill(fg)
        .a11y_hidden();
    if breathe && !cx.system_reduced_motion() && !rune::is_headless() {
        dot_el = dot_el.looping(LoopSpec::opacity(2.6, 0.0, 0.35, 1.0));
    }

    let trigger = row()
        .key("status/public-share-pill")
        .role("button")
        .label(format!("Public shares: {}", model.label))
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(bg)
        .border(1.0, border_c)
        .hover_fill(fg.alpha(0.18))
        .press_fill(fg.alpha(0.24))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::toggle_pill_popover(s, store::POPOVER_PUBLIC_SHARES);
        })
        .child(dot_el)
        .child(
            text(model.label.clone())
                .font(status_text_style(weight::MEDIUM))
                .font_features([(*b"tnum", 1)])
                .color(fg)
                .max_w(160.0)
                .truncate()
                .unselectable(),
        );

    let content = if open {
        let active_shares: Vec<&Share> = snap
            .shares
            .iter()
            .filter(|sh| is_active_share(sh))
            .collect();

        let mut body: Vec<El> = Vec::with_capacity(active_shares.len() + 4);

        // Header
        body.push(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    text(if model.count > 0 {
                        format!("Public shares ({})", model.count)
                    } else {
                        "Public shares".to_string()
                    })
                    .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                    .color(t.popover_foreground)
                    .unselectable(),
                )
                .child(spacer())
                .child(if model.count > 0 {
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.stopping_all {
                            "Stopping…".to_string()
                        } else {
                            "Stop all".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Xs)
                            .disabled(snap.stopping_all)
                            .key("status/shares-stop-all"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::share_stop_all(s);
                    })
                } else {
                    el().size(0.0, 0.0).a11y_hidden()
                }),
        );

        if let Some(pending) = snap.edge_pending.as_deref().filter(|p| !p.is_empty()) {
            body.push(
                col()
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .radius(5.0)
                    .fill(t.warning_bg)
                    .border(1.0, t.status_warning_fg.alpha(0.35))
                    .child(
                        text(format!("Edge stop pending: {pending}"))
                            .font(TextStyle::new(11.0, weight::NORMAL).lh(15.0).family(font::SANS))
                            .color(t.status_warning_fg)
                            .w_full()
                            .wrap(),
                    ),
            );
        }

        if let Some(err) = &snap.last_error {
            body.push(popover_error_banner(cx, err));
        }

        if active_shares.is_empty() {
            if model.count > 0 {
                body.push(
                    text(format!(
                        "{} active public {} running on this engine.",
                        model.count,
                        if model.count == 1 { "share" } else { "shares" }
                    ))
                    .font(TextStyle::new(11.5, weight::NORMAL).lh(16.0).family(font::SANS))
                    .color(t.muted_foreground)
                    .w_full()
                    .wrap(),
                );
            }
        } else {
            let mut share_rows: Vec<El> = Vec::with_capacity(active_shares.len());
            for sh in active_shares {
                let counters = snap.traffic.get(&sh.id).copied().unwrap_or_default();
                let stopping = snap.stopping_id.as_deref() == Some(sh.id.as_str()) || snap.stopping_all;
                let url_copy = sh.url.clone();
                let stop_id = sh.id.clone();

                let state_label = match sh.state {
                    ShareState::Live => "live",
                    ShareState::Pending => "pending",
                    ShareState::Offline => "offline",
                    ShareState::Stopped => "stopped",
                };
                let access_label = match sh.access {
                    Access::Password => "password",
                    Access::Public => "public",
                };
                let mut meta = format!(
                    "{} · {} · {}",
                    share_source_kind(&sh.source),
                    access_label,
                    state_label
                );
                if counters.requests > 0 {
                    meta.push_str(&format!(
                        " · {} req / {} vis",
                        counters.requests, counters.visitors
                    ));
                }
                if let Some(exp) = sh.expires_ms {
                    meta.push_str(&format!(" · {}", pill_time_left(exp, now)));
                }

                share_rows.push(
                    row()
                        .key(format!("status/share-row/{}", sh.id))
                        .w_full()
                        .min_w(0.0)
                        .py(6.0)
                        .gap(8.0)
                        .items_center()
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    text(share_host_path(sh))
                                        .font(TextStyle::new(11.5, weight::MEDIUM).lh(15.0).family(font::MONO))
                                        .color(t.popover_foreground)
                                        .truncate(),
                                )
                                .child(
                                    text(meta)
                                        .font(TextStyle::new(10.5, weight::NORMAL).lh(14.0).family(font::SANS))
                                        .font_features([(*b"tnum", 1)])
                                        .color(t.muted_foreground)
                                        .truncate(),
                                ),
                        )
                        .child(
                            button_with(
                                cx,
                                ButtonContent::Text("Copy".to_string()),
                                ButtonProps::default()
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .key(format!("status/share-copy/{}", sh.id)),
                            )
                            .on_press(move |_s: &mut State, tx: &mut Tx| {
                                tx.copy(url_copy.clone());
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                ButtonContent::Text(if stopping { "…" } else { "Stop" }.to_string()),
                                ButtonProps::default()
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Xs)
                                    .disabled(stopping)
                                    .key(format!("status/share-stop/{}", sh.id)),
                            )
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                store::share_stop_one(s, stop_id.clone());
                            }),
                        ),
                );
            }
            body.push(
                col()
                    .w_full()
                    .min_w(0.0)
                    .max_h(220.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children(share_rows),
            );
        }

        // Footer link: "Manage in Settings" (`PublicSharePill.tsx`)
        body.push(
            row()
                .w_full()
                .pt(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .justify_end()
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Manage in Settings".to_string()),
                        ButtonProps::default()
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .key("status/shares-manage-settings"),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        store::close_all_status_popovers(s);
                        // TODO(surface): route directly to Settings > Public share once Surface 4 lands
                        crate::panes::open_tile(
                            s,
                            crate::panes::TileKind::Settings,
                            String::new(),
                            Some("settings:public-share".to_string()),
                            "Settings".to_string(),
                            serde_json::json!({ "section": "public-share", "path": "/settings/public-share" }),
                            None,
                            tx,
                        );
                    }),
                ),
        );

        col().w_full().gap(6.0).children(body)
    } else {
        el()
    };

    Some(popover_with(
        cx,
        store::POPOVER_PUBLIC_SHARES,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(320.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Public shares")
            .on_close(|s, _tx| {
                store::close_all_status_popovers(s);
            }),
    ))
}

// ---------------------------------------------------------------------------
// EventsChip (`components/public-share/EventsChip.tsx`)
// ---------------------------------------------------------------------------

fn render_events_chip(s: &State, cx: &Cx<State>, now: u64) -> Option<El> {
    let snap = store::events_status_snapshot();
    let blipping = store::is_events_blipping(s);
    let model = events_chip_model(snap.receiver.as_ref(), &snap.endpoints).or_else(|| {
        // Honor direct `s.status.events_blip_until_ms` seeding in headless scenes.
        if blipping {
            Some(crate::status::model::EventsChipModel {
                tone: EventsChipTone::Live,
                label: "Events".to_string(),
                awaiting_approval: 0,
                active_count: 1,
                total_accepted: 0,
                total_rejected: 0,
            })
        } else {
            None
        }
    })?;

    let t = tok(cx);
    let open = s.ui.is_open(store::POPOVER_EVENTS);

    let (fg, bg, border_c) = match model.tone {
        EventsChipTone::Live => (
            t.status_success_fg,
            if blipping {
                t.status_success_fg.alpha(0.20)
            } else {
                t.status_success_fg.alpha(0.11)
            },
            if blipping {
                t.status_success_fg.alpha(0.75)
            } else {
                t.status_success_fg.alpha(0.32)
            },
        ),
        EventsChipTone::Pending => (
            t.status_warning_fg,
            t.warning_bg,
            t.status_warning_fg.alpha(0.35),
        ),
        EventsChipTone::Offline => (
            t.danger,
            t.danger_bg,
            t.danger.alpha(0.38),
        ),
    };

    let mut dot_el = el()
        .size(5.0, 5.0)
        .radius(2.5)
        .shrink_by(0.0)
        .fill(fg)
        .a11y_hidden();
    if blipping && !cx.system_reduced_motion() && !rune::is_headless() {
        dot_el = dot_el.looping(LoopSpec::opacity(0.6, 0.0, 0.3, 1.0));
    }

    let mut trigger = row()
        .key("status/events-chip")
        .role("button")
        .label(format!("Webhook receiver: {}", model.label))
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(bg)
        .border(1.0, border_c)
        .hover_fill(fg.alpha(0.18))
        .press_fill(fg.alpha(0.24))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::toggle_pill_popover(s, store::POPOVER_EVENTS);
        })
        .child(dot_el)
        .child(
            text(model.label.clone())
                .font(status_text_style(weight::MEDIUM))
                .font_features([(*b"tnum", 1)])
                .color(fg)
                .unselectable(),
        );

    // 1.8 s blip ring highlight around the EventsChip on burst arrival.
    if blipping {
        trigger = trigger.outline(1.5, 0.5, fg.alpha(0.55));
    }

    let content = if open {
        let mut body: Vec<El> = Vec::with_capacity(snap.endpoints.len() + 6);
        body.push(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    text("Webhook receiver")
                        .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                        .color(t.popover_foreground)
                        .unselectable(),
                )
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.turning_off {
                            "Turning off…".to_string()
                        } else {
                            "Turn off".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Xs)
                            .disabled(snap.turning_off)
                            .key("status/events-disable"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::events_disable_receiver(s);
                    }),
                ),
        );

        if let Some(rx) = &snap.receiver {
            if !rx.url.is_empty() {
                let url_copy = rx.url.clone();
                body.push(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(5.0)
                        .gap(6.0)
                        .items_center()
                        .radius(4.0)
                        .fill(t.layer_2)
                        .child(
                            text(rx.url.clone())
                                .font(TextStyle::new(10.5, weight::NORMAL).lh(14.0).family(font::MONO))
                                .color(t.popover_foreground)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            button_with(
                                cx,
                                ButtonContent::Text("Copy".to_string()),
                                ButtonProps::default()
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .key("status/events-copy-url"),
                            )
                            .on_press(move |_s: &mut State, tx: &mut Tx| {
                                tx.copy(url_copy.clone());
                            }),
                        ),
                );
            }
            body.push(popover_meta_row(cx, "Status", rx.state.clone()));
        }

        body.push(popover_meta_row(
            cx,
            "Accepted",
            model.total_accepted.to_string(),
        ));
        if model.total_rejected > 0 {
            body.push(popover_meta_row(
                cx,
                "Rejected",
                model.total_rejected.to_string(),
            ));
        }

        if let Some(err) = snap.disable_error.as_deref().or(snap.error.as_deref()) {
            body.push(popover_error_banner(cx, err));
        }

        if !snap.endpoints.is_empty() {
            let mut ep_rows: Vec<El> = Vec::with_capacity(snap.endpoints.len());
            for ep in &snap.endpoints {
                let awaiting = is_awaiting_approval(ep);
                let rej = total_rejected(ep);
                let status_txt = match ep.approval {
                    ApprovalStatus::Approved if ep.enabled => "active",
                    ApprovalStatus::Approved => "disabled",
                    ApprovalStatus::Pending => "pending approval",
                    ApprovalStatus::Changed => "changed · re-approve",
                    ApprovalStatus::Invalid => "invalid",
                };
                let mut sub = format!(
                    "{} · {} · last {}",
                    shorten_endpoint_path(ep),
                    status_txt,
                    format_last_delivery(ep.counters.last_ms, now)
                );
                if rej > 0 {
                    sub.push_str(&format!(" · {rej} rejected"));
                }

                ep_rows.push(
                    col()
                        .key(format!("status/ep-row/{}", ep.name))
                        .w_full()
                        .min_w(0.0)
                        .py(5.0)
                        .gap(2.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .child(
                            row()
                                .w_full()
                                .min_w(0.0)
                                .gap(6.0)
                                .items_center()
                                .child(
                                    text(ep.name.clone())
                                        .font(TextStyle::new(11.5, weight::MEDIUM).lh(15.0).family(font::SANS))
                                        .color(if awaiting {
                                            t.status_warning_fg
                                        } else {
                                            t.popover_foreground
                                        })
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .truncate(),
                                )
                                .child(
                                    text(ep.counters.accepted.to_string())
                                        .font(status_mono_style(weight::NORMAL))
                                        .font_features([(*b"tnum", 1)])
                                        .color(t.muted_foreground)
                                        .shrink_by(0.0),
                                ),
                        )
                        .child(
                            text(sub)
                                .font(TextStyle::new(10.5, weight::NORMAL).lh(14.0).family(font::SANS))
                                .color(t.muted_foreground)
                                .truncate(),
                        ),
                );
            }
            body.push(
                col()
                    .w_full()
                    .min_w(0.0)
                    .max_h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children(ep_rows),
            );
        }

        // Footer link: "Manage in Settings" (`EventsChip.tsx`)
        body.push(
            row()
                .w_full()
                .pt(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .justify_end()
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Manage in Settings".to_string()),
                        ButtonProps::default()
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .key("status/events-manage-settings"),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        store::close_all_status_popovers(s);
                        // TODO(surface): route directly to Settings > Events once Surface 4 lands
                        crate::panes::open_tile(
                            s,
                            crate::panes::TileKind::Settings,
                            String::new(),
                            Some("settings:events".to_string()),
                            "Settings".to_string(),
                            serde_json::json!({ "section": "events", "path": "/settings/events" }),
                            None,
                            tx,
                        );
                    }),
                ),
        );

        col().w_full().gap(6.0).children(body)
    } else {
        el()
    };

    Some(popover_with(
        cx,
        store::POPOVER_EVENTS,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(320.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Webhook receiver status")
            .on_close(|s, _tx| {
                store::close_all_status_popovers(s);
            }),
    ))
}
