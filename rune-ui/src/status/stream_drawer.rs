//! Docked or overlay read-only transcript viewer for a selected parallel stream.
//!
//! Features:
//! - Automatically switches from docked mode to right-edge overlay (`sheet_with`)
//!   whenever docking would shrink the main transcript below `320 pt`.
//! - Strictly read-only: mounts `crate::session::transcript::view` with
//!   `read_only: true, compact: true`.
//! - Header actions: Stop (when live), Dock/Undock toggle, Open in split pane
//!   (`panes::open_chat`), and Close.
//!
//! Ported from `crates/desktop/ui/src/components/chat/StreamDrawer.tsx`.

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::cost_short;
use crate::icons;
use crate::panes;
use crate::session::{CardCtx, transcript};
use crate::status::streams_store::{
    close_stream, is_stream_running, stream_color, stream_task_label, toggle_docked,
};
use crate::theme::{font, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{SheetProps, SheetSide, sheet_with};
use crate::wire::methods;
use crate::wire::types::{CancelReason, CancelScope};

/// Minimum pane width at which docking is allowed (`StreamDrawer.tsx`).
pub const STREAM_DRAWER_DOCK_PX: f32 = 960.0;
/// Main transcript must never be squeezed narrower than `320 pt` when docked.
pub const MIN_TRANSCRIPT_WIDTH_PX: f32 = 320.0;
/// Default drawer width in points.
pub const STREAM_DRAWER_WIDTH_PX: f32 = 380.0;

/// Compute whether the drawer should render docked beside the transcript (`true`)
/// or as a right-edge overlay sheet (`false`). Guarantees the main transcript
/// stays at least `MIN_TRANSCRIPT_WIDTH_PX` (`320 pt`) wide.
pub fn effective_docked(docked_pref: bool, pane_width: f32) -> bool {
    if !docked_pref || pane_width <= 0.0 {
        return false;
    }
    pane_width >= STREAM_DRAWER_DOCK_PX
        && (pane_width - STREAM_DRAWER_WIDTH_PX) >= MIN_TRANSCRIPT_WIDTH_PX
}

fn header_icon_btn(
    cx: &Cx<State>,
    key: String,
    label: &str,
    icon: El,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(key)
        .items_center()
        .justify_center()
        .size(26.0, 26.0)
        .radius(6.0)
        .fill(if active {
            t.bg_layer_3
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(icon)
        .on_press(on_press)
}

fn build_drawer_inner(
    s: &State,
    cx: &mut Cx<State>,
    desk_id: &str,
    stream_id: &str,
    docked: bool,
    can_dock: bool,
) -> El {
    let t = tok(cx);
    let summary = s
        .status
        .streams
        .get(desk_id)
        .and_then(|st| st.streams.iter().find(|x| x.stream_id == stream_id));
    let label = summary
        .map(|x| x.label.as_str())
        .filter(|l| !l.is_empty())
        .unwrap_or("s1");
    let running = summary.is_some_and(is_stream_running);
    let status_word = if running {
        "live"
    } else {
        summary
            .map(|x| x.status.as_str())
            .filter(|st| !st.is_empty())
            .unwrap_or("done")
    };
    let color = stream_color(&t, label);

    let slice = s.session.slices.get(stream_id);
    let title = summary
        .map(|x| stream_task_label(x, slice.map(|sl| sl.title.as_str())))
        .unwrap_or_else(|| format!("Stream {label}"));

    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(fork_seq) = slice.and_then(|sl| sl.fork_seq) {
        meta_parts.push(format!("forked at seq {fork_seq}"));
    } else if let Some(anchor) = summary.and_then(|x| x.anchor_entry_id.as_deref()) {
        meta_parts.push(format!("anchor {anchor}"));
    }
    meta_parts.push("read-only".to_string());
    if let Some(model) = slice
        .and_then(|sl| sl.model.as_deref())
        .or_else(|| s.meta.sessions.get(stream_id).and_then(|m| m.model.as_deref()))
    {
        let short = model.rsplit('/').next().unwrap_or(model);
        meta_parts.push(short.to_string());
    }
    if let Some(cost) = s
        .meta
        .sessions
        .get(stream_id)
        .and_then(|m| m.cost.as_ref())
    {
        meta_parts.push(cost_short(&[&cost.total]));
    }
    let meta_line = meta_parts.join(" · ");

    let mut dot = el()
        .size(8.0, 8.0)
        .radius(999.0)
        .fill(color)
        
        .a11y_hidden();
    if running {
        dot = dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0).essential(true));
    }

    // Header actions
    let desk_dock = desk_id.to_string();
    let desk_close = desk_id.to_string();
    let stream_open_pane = stream_id.to_string();
    let stream_open_footer = stream_id.to_string();
    let stream_stop = stream_id.to_string();

    let mut header_actions = row().items_center().gap(2.0);

    if running {
        header_actions = header_actions.child(
            row()
                .key(format!("status/stream-drawer-stop/{desk_id}/{stream_id}"))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(7.0)
                .radius(6.0)
                .fill(t.danger_bg)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.danger_border)
                
                .role("button")
                .label("Stop parallel stream")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(icons::square(9.0, t.status_danger_fg))
                .child(
                    text("Stop")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.rpc.fire::<methods::Cancel>((
                        stream_stop.clone(),
                        Some(CancelScope::Root),
                        Some(CancelReason::Stop),
                        Some(false),
                    ));
                }),
        );
    }

    if can_dock {
        header_actions = header_actions.child(header_icon_btn(
            cx,
            format!("status/stream-drawer-dock/{desk_id}/{stream_id}"),
            if docked {
                "Undock stream drawer to overlay"
            } else {
                "Dock stream drawer beside transcript"
            },
            if docked {
                icons::pin_off(13.0, t.fg_primary)
            } else {
                icons::pin(13.0, t.fg_secondary)
            },
            docked,
            move |s: &mut State, _tx: &mut Tx| {
                toggle_docked(s, &desk_dock);
            },
        ));
    }

    header_actions = header_actions
        .child(header_icon_btn(
            cx,
            format!("status/stream-drawer-split/{desk_id}/{stream_id}"),
            "Open stream in split pane",
            icons::panel_right(13.0, t.fg_secondary),
            false,
            move |s: &mut State, tx: &mut Tx| {
                panes::open_chat(s, stream_open_pane.clone(), tx);
            },
        ))
        .child(header_icon_btn(
            cx,
            format!("status/stream-drawer-close/{desk_id}/{stream_id}"),
            "Close stream drawer",
            icons::x(13.0, t.fg_secondary),
            false,
            move |s: &mut State, _tx: &mut Tx| {
                close_stream(s, &desk_close);
            },
        ));

    let header = col()
        .key(format!("status/stream-drawer-header/{desk_id}/{stream_id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .px(12.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(dot)
                .child(
                    el().px(5.5)
                        .py(1.0)
                        .max_w(64.0)
                        .min_w(0.0)
                        .clip_x()
                        .radius(999.0)
                        .fill(color.alpha(0.16))
                        .child(
                            text(label.to_string())
                                .font(text_px(10.5, 14.5, weight::SEMIBOLD).family(font::MONO))
                                .color(color)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    el().px(5.5)
                        .py(1.0)
                        .radius(999.0)
                        .fill(if running {
                            t.success_bg
                        } else {
                            t.bg_layer_2
                        })
                        .child(
                            text(status_word.to_string())
                                .font(text_px(10.0, 14.0, weight::MEDIUM))
                                .color(if running {
                                    t.status_success_fg
                                } else {
                                    t.fg_tertiary
                                }),
                        ),
                )
                .child(
                    text(title)
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(header_actions),
        )
        .child(
            text(meta_line)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );

    // Strictly read-only transcript viewer body
    let card_ctx = CardCtx {
        session_id: stream_id,
        pane_leaf: "stream-drawer",
        read_only: true,
        compact: true,
        wide: false,
        pane_width: STREAM_DRAWER_WIDTH_PX,
    };
    let transcript_body = col()
        .key(format!("status/stream-drawer-body/{desk_id}/{stream_id}"))
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(transcript::view(s, cx, &card_ctx));

    // Read-only footer with "Open in split pane" link
    let footer = row()
        .key(format!("status/stream-drawer-footer/{desk_id}/{stream_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            text("Read-only stream preview")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        )
        .child(spacer())
        .child(
            row()
                .key(format!("status/stream-drawer-open-pane/{desk_id}/{stream_id}"))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(8.0)
                .radius(6.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .role("button")
                .label("Open stream in split pane")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(icons::external_link(11.0, t.fg_primary))
                .child(
                    text("Open in split pane")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    panes::open_chat(s, stream_open_footer.clone(), tx);
                }),
        );

    col()
        .key(format!("status/stream-drawer-panel/{desk_id}/{stream_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_layer_1)
        .child(header)
        .child(transcript_body)
        .child(footer)
}

/// Frozen entrypoint: renders `StreamDrawer` (docked when wide enough to keep the
/// main transcript `>= 320 pt`, otherwise automatically as a right-edge overlay sheet).
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let Some(streams_state) = s.status.streams.get(session_id) else {
        return el();
    };
    let Some(open_id) = streams_state.open_stream_id.as_deref() else {
        return el();
    };
    if !streams_state.streams.iter().any(|x| x.stream_id == open_id) {
        return el();
    }

    let t = tok(cx);
    let pane_w = cx.window_size().0;
    let can_dock = effective_docked(true, pane_w);
    let is_docked = effective_docked(streams_state.docked, pane_w);

    let inner = build_drawer_inner(s, cx, session_id, open_id, is_docked, can_dock);

    if is_docked {
        col()
            .key(format!("status/stream-drawer-docked/{session_id}/{open_id}"))
            .w(STREAM_DRAWER_WIDTH_PX)
            .h_full()
            .min_h(0.0)
            .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
            .child(inner)
    } else {
        let desk_close = session_id.to_string();
        sheet_with(
            cx,
            format!("status/stream-drawer-sheet/{session_id}/{open_id}"),
            true,
            inner,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(STREAM_DRAWER_WIDTH_PX)
                .gap(0.0)
                .show_close_button(false)
                .close_on_outside_click(true)
                .a11y_label("Parallel stream transcript")
                .on_close(move |s: &mut State, _tx: &mut Tx| {
                    close_stream(s, &desk_close);
                }),
        )
    }
}
