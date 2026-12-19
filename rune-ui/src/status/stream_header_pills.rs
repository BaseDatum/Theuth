//! Compact pill strip in the session Header showing active and completed parallel
//! streams (`s0`, `s1`, `s2`, …) with mineral status dots and unread badges.
//! Clicking any stream pill toggles `StreamDrawer` for that stream.
//!
//! Ported from `crates/desktop/ui/src/components/chat/StreamHeaderPills.tsx`.

use rune::{Cursor, Cx, El, LoopSpec, Tx, el, row, text};

use crate::app::State;
use crate::status::StreamSummary;
use crate::status::streams_store::{
    close_stream, is_stream_running, stream_color, stream_task_label, toggle_stream,
};
use crate::theme::{font, text_px, tok, weight};

/// Display density matching `StreamHeaderPills.tsx` (`full` | `bar` | `row`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamPillsMode {
    #[default]
    Full,
    Bar,
    Row,
}

fn stream_status_dot(
    color: rune::Color,
    running: bool,
) -> El {
    if running {
        el().size(7.0, 7.0)
            .radius(999.0)
            .fill(color)
            
            .a11y_hidden()
            .looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0).essential(true))
    } else {
        el().size(7.0, 7.0)
            .radius(999.0)
            .border(1.5, color)
            
            .a11y_hidden()
    }
}

fn view_stream_pill(
    s: &State,
    cx: &Cx<State>,
    desk_id: &str,
    st: &StreamSummary,
    selected: bool,
    mode: StreamPillsMode,
) -> El {
    let t = tok(cx);
    let color = stream_color(&t, &st.label);
    let running = is_stream_running(st);
    let label = if st.label.is_empty() {
        st.stream_id.clone()
    } else {
        st.label.clone()
    };
    let slice_title = s
        .session
        .slices
        .get(&st.stream_id)
        .map(|sl| sl.title.as_str());
    let task_label = stream_task_label(st, slice_title);
    let show_subtitle = !matches!(mode, StreamPillsMode::Bar) && task_label != format!("Stream {label}");

    let desk_c = desk_id.to_string();
    let stream_c = st.stream_id.clone();

    let mut pill = row()
        .key(format!("status/stream-pill/{desk_id}/{}", st.stream_id))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(7.0)
        .max_w(if show_subtitle { 164.0 } else { 88.0 })
        .min_w(0.0)
        .clip_x()
        .radius(999.0)
        .fill(if selected {
            color.alpha(0.16)
        } else {
            t.bg_layer_2
        })
        .hover_fill(t.bg_layer_3)
        .border(
            1.0,
            if selected {
                color.alpha(0.65)
            } else {
                t.border_subtle
            },
        )
        .role("button")
        .label(format!(
            "Stream {label} ({})",
            if running { "live" } else { &st.status }
        ))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(stream_status_dot(color, running))
        .child(
            text(label)
                .font(text_px(11.0, 15.0, weight::SEMIBOLD).family(font::MONO))
                .color(if selected { color } else { t.fg_primary })
                .min_w(0.0)
                .truncate(),
        );

    if show_subtitle {
        pill = pill.child(
            text(task_label)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .min_w(0.0)
                .truncate(),
        );
    }

    if st.unread > 0 {
        pill = pill.child(
            el().px(4.5)
                .py(0.5)
                .radius(999.0)
                .fill(color)
                
                .child(
                    text(st.unread.to_string())
                        .font(text_px(9.5, 13.5, weight::SEMIBOLD).family(font::MONO))
                        .color(t.bg_page),
                ),
        );
    }

    pill.on_press(move |s: &mut State, _tx: &mut Tx| {
        toggle_stream(s, &desk_c, &stream_c);
    })
}

/// Render parallel stream pills in a specific density mode (`Full`, `Bar`, or `Row`).
pub fn view_mode(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    mode: StreamPillsMode,
) -> El {
    let Some(streams_state) = s.status.streams.get(session_id) else {
        return el();
    };
    if streams_state.streams.is_empty() {
        return el();
    }

    let t = tok(cx);
    let open_id = streams_state.open_stream_id.as_deref();
    let desk_running = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.running);
    let trunk_selected = open_id.is_none();
    let desk_close = session_id.to_string();

    let s0_pill = row()
        .key(format!("status/stream-pill/{session_id}/s0"))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(7.0)
        .radius(999.0)
        .fill(if trunk_selected {
            t.fg_accent.alpha(0.14)
        } else {
            t.bg_layer_2
        })
        .hover_fill(t.bg_layer_3)
        .border(
            1.0,
            if trunk_selected {
                t.fg_accent.alpha(0.5)
            } else {
                t.border_subtle
            },
        )
        
        .role("button")
        .label("Main stream s0")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(stream_status_dot(t.fg_accent, desk_running))
        .child(
            text("s0")
                .font(text_px(11.0, 15.0, weight::SEMIBOLD).family(font::MONO))
                .color(if trunk_selected {
                    t.fg_accent
                } else {
                    t.fg_secondary
                }),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            close_stream(s, &desk_close);
        });

    let mut strip = row()
        .key(format!("status/stream-header-pills/{session_id}"))
        .items_center()
        .gap(5.0)
        .min_w(0.0)
        .child(s0_pill);

    for st in &streams_state.streams {
        let selected = open_id == Some(st.stream_id.as_str());
        strip = strip.child(view_stream_pill(s, cx, session_id, st, selected, mode));
    }

    strip
}

/// Frozen entrypoint: compact parallel stream pill strip in the session Header.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    view_mode(s, cx, session_id, StreamPillsMode::Full)
}
