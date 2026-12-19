//! Vertical slim parallel-stream rail along the right side of the session transcript.
//!
//! Draws the `s0` trunk hairline, smooth cubic-Bezier fork and done-join curves,
//! anchor connector hairlines aligned to `row_y_offsets`, tip/halo markers, and
//! interactive lane buttons with hover tooltips that toggle `StreamDrawer`.
//!
//! Design invariant (`StreamRail.tsx`): zero background fill, zero border, zero tint.
//!
//! Ported from `crates/desktop/ui/src/components/chat/StreamRail.tsx`.

use std::f32::consts::TAU;

use rune::{Cursor, Cx, El, LineCap, Path, Shape, Tx, canvas, col, el, row, text};

use crate::app::State;
use crate::status::streams_store::{
    RAIL_CURVE_DY, build_rail_geometry, close_stream, stream_color, toggle_stream,
};
use crate::theme::{font, text_px, tok, weight};

/// Build a closed circular polygon path around `[cx, cy]` with radius `r`.
fn circle_path(cx: f32, cy: f32, r: f32) -> Path {
    const SEGS: usize = 16;
    let mut p = Path::new();
    for i in 0..SEGS {
        let a = (i as f32 / SEGS as f32) * TAU;
        let pt = [cx + r * a.cos(), cy + r * a.sin()];
        if i == 0 {
            p = p.move_to(pt);
        } else {
            p = p.line_to(pt);
        }
    }
    p.close()
}

/// Render the slim vertical parallel-stream rail on the right side of the transcript.
/// Returns an empty element when the session has no parallel streams.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let Some(streams_state) = s.status.streams.get(session_id) else {
        return el();
    };
    if streams_state.streams.is_empty() {
        return el();
    }

    let t = tok(cx);
    let geom = build_rail_geometry(
        &streams_state.streams,
        &streams_state.row_y_offsets,
        180.0,
    );
    let open_id = streams_state.open_stream_id.as_deref();

    // 1. Top mono column headers (`s0`, `s1`, `s2`, …) aligned over each lane
    let desk_close = session_id.to_string();
    let mut header_row = row()
        .key(format!("status/stream-rail-headers/{session_id}"))
        .w(geom.width)
        .h(18.0)
        .items_center()
        .gap(2.0)
        .pl(4.0);

    header_row = header_row.child(
        row()
            .key(format!("status/stream-rail-hdr/{session_id}/s0"))
            .items_center()
            .justify_center()
            .w(14.0)
            .h(16.0)
            .radius(4.0)
            .hover_fill(t.bg_layer_2.alpha(0.6))
            .role("button")
            .label("Main stream s0")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(
                text("s0")
                    .font(text_px(9.5, 13.5, weight::SEMIBOLD).family(font::MONO))
                    .color(if open_id.is_none() {
                        t.fg_accent
                    } else {
                        t.fg_tertiary
                    }),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                close_stream(s, &desk_close);
            }),
    );

    for (idx, lane) in geom.lanes.iter().enumerate() {
        let color = stream_color(&t, &lane.label);
        let selected = open_id == Some(lane.stream_id.as_str());
        let desk_c = session_id.to_string();
        let stream_c = lane.stream_id.clone();
        let short_tag = if lane.label.chars().count() <= 3 {
            lane.label.clone()
        } else {
            format!("s{}", idx + 1)
        };

        header_row = header_row.child(
            row()
                .key(format!("status/stream-rail-hdr/{session_id}/{}", lane.stream_id))
                .items_center()
                .justify_center()
                .w(14.0)
                .h(16.0)
                .clip_x()
                .radius(4.0)
                .fill(if selected {
                    color.alpha(0.18)
                } else {
                    rune::Color::TRANSPARENT
                })
                .hover_fill(t.bg_layer_2.alpha(0.6))
                .role("button")
                .label(format!(
                    "Stream {} ({})",
                    lane.label,
                    if lane.running { "live" } else { "done" }
                ))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text(short_tag)
                        .font(text_px(9.5, 13.5, weight::SEMIBOLD).family(font::MONO))
                        .color(if selected { color } else { color.alpha(0.85) })
                        .truncate(),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    toggle_stream(s, &desk_c, &stream_c);
                }),
        );
    }

    // 2. Vector rail geometry drawn onto a transparent `Shape` canvas
    let mut shape = Shape::new().segment(
        [geom.trunk_x, 4.0],
        [geom.trunk_x, (geom.height - 8.0).max(16.0)],
        1.5,
        LineCap::Round,
        t.border_strong.alpha(0.75),
    );

    for lane in &geom.lanes {
        let color = stream_color(&t, &lane.label);
        let selected = open_id == Some(lane.stream_id.as_str());
        let stroke_w = if selected { 2.25 } else { 1.65 };

        // Left connector hairline aligning the fork point to the transcript row
        shape = shape.segment(
            [0.0, lane.fork_y],
            [geom.trunk_x, lane.fork_y],
            1.0,
            LineCap::Round,
            color.alpha(if selected { 0.75 } else { 0.35 }),
        );

        // Smooth cubic-Bezier fork curve from trunk out to lane
        let fork_end_y = lane.fork_y + RAIL_CURVE_DY;
        let fork_curve = Path::new()
            .move_to([geom.trunk_x, lane.fork_y])
            .cubic_to(
                [geom.trunk_x, lane.fork_y + RAIL_CURVE_DY * 0.55],
                [lane.x, fork_end_y - RAIL_CURVE_DY * 0.55],
                [lane.x, fork_end_y],
            );
        shape = shape.stroke_path(&fork_curve, stroke_w, LineCap::Round, color);

        // Vertical lane body from fork curve down to tip
        shape = shape.segment(
            [lane.x, fork_end_y],
            [lane.x, lane.tip_y],
            stroke_w,
            LineCap::Round,
            color,
        );

        // Done rejoin curve back to trunk
        if let Some(done_y) = lane.done_y {
            let rejoin_curve = Path::new()
                .move_to([lane.x, lane.tip_y])
                .cubic_to(
                    [lane.x, lane.tip_y + RAIL_CURVE_DY * 0.55],
                    [geom.trunk_x, done_y - RAIL_CURVE_DY * 0.55],
                    [geom.trunk_x, done_y],
                );
            shape = shape.stroke_path(&rejoin_curve, stroke_w, LineCap::Round, color.alpha(0.7));
            shape = shape.fill_path(&circle_path(geom.trunk_x, done_y, 2.5), color.alpha(0.8));
        }

        // Fork origin node on trunk
        shape = shape.fill_path(&circle_path(geom.trunk_x, lane.fork_y, 2.6), color);

        // Selected halo ring around the tip node
        if selected {
            shape = shape.fill_path(&circle_path(lane.x, lane.tip_y, 6.2), color.alpha(0.22));
        }

        // Tip marker node (filled when running/selected, ringed when done)
        if lane.running || selected {
            shape = shape.fill_path(&circle_path(lane.x, lane.tip_y, 3.3), color);
        } else {
            shape = shape.fill_path(&circle_path(lane.x, lane.tip_y, 3.2), t.bg_page);
            shape = shape.stroke_path(
                &circle_path(lane.x, lane.tip_y, 3.2),
                1.5,
                LineCap::Round,
                color,
            );
        }
    }

    // 3. Interactive overlay hit targets over each stream's fork-to-tip span
    let mut track = el()
        .key(format!("status/stream-rail-canvas/{session_id}"))
        .size(geom.width, geom.height)
        .child(canvas(shape).size(geom.width, geom.height).a11y_hidden());

    for lane in &geom.lanes {
        let color = stream_color(&t, &lane.label);
        let desk_c = session_id.to_string();
        let stream_c = lane.stream_id.clone();
        let hit_y = (lane.fork_y - 6.0).max(0.0);
        let hit_h = (lane.done_y.unwrap_or(lane.tip_y) - lane.fork_y + 16.0).max(28.0);
        let hit_x = (lane.x - 7.0).max(0.0);
        let tip = if lane.unread > 0 {
            format!(
                "Stream {} · {} ({} unread)",
                lane.label,
                if lane.running { "live" } else { "done" },
                lane.unread
            )
        } else {
            format!(
                "Stream {} · {}",
                lane.label,
                if lane.running { "live" } else { "done" }
            )
        };

        let mut hit = el()
            .key(format!("status/stream-rail-hit/{session_id}/{}", lane.stream_id))
            .absolute(hit_x, hit_y)
            .size(14.0, hit_h)
            .radius(999.0)
            .hover_fill(color.alpha(0.12))
            .role("button")
            .label(tip)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                toggle_stream(s, &desk_c, &stream_c);
            });

        // Subtle unread badge pip next to the tip node
        if lane.unread > 0 {
            hit = hit.child(
                el().absolute(8.0, (lane.tip_y - hit_y - 4.0).max(0.0))
                    .size(5.0, 5.0)
                    .radius(999.0)
                    .fill(color)
                    .a11y_hidden(),
            );
        }

        track = track.child(hit);
    }

    col()
        .key(format!("status/stream-rail/{session_id}"))
        .w(geom.width)
        .min_h(0.0)
        .gap(4.0)
        .pt(6.0)
        .child(header_row)
        .child(
            col()
                .key(format!("status/stream-rail-scroll/{session_id}"))
                .grow(1.0)
                .min_h(0.0)
                .w(geom.width)
                .scroll(rune::ScrollSpec::default())
                .child(track),
        )
}
