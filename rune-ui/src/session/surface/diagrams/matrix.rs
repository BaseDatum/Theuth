//! Matrix diagrams: Heatmap and Quadrant.
//! Lane: `session-surface-diagrams-charts`.
//! React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{Heatmap,Quadrant}.tsx`.

#![allow(dead_code)]

use std::f32::consts::PI;

use rune::{Cursor, Cx, El, LineCap, Path, Shape, Tx, col, el, row, text};
use serde::Deserialize;

use crate::app::State;
use crate::session::surface::parse::{json_value_hash, str_hash};
use crate::theme::{text_px, weight};

use super::{
    AXIS_FONT_SIZE, AXIS_LH, DiagramPalette, LABEL_LH, Rect, UnitState, axis_mono_style,
    axis_style, center_label_el, chart_container, circle_path, clear_unit, empty_diagram,
    label_medium_style, left_label_el, num, plot_stage, right_label_el, selected_unit, title_style,
    toggle_unit, truncate_chars, unit_paint,
};

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);
    let sel_hash = selected_unit(s, key).map(str_hash);
    rune::memo(
        format!("{key}/memo"),
        (kind, props_hash, dark, sel_hash),
        || {
            let pal = DiagramPalette::from_cx(cx);
            let inner = match kind {
                "Heatmap" => render_heatmap(s, props, key, &pal),
                "Quadrant" => render_quadrant(s, props, key, &pal),
                other => empty_diagram(key, None, &format!("Unknown matrix diagram: {other}"), &pal),
            };
            col().w_full().min_w(0.0).child(inner)
        },
    )
}

// ===========================================================================
// 1. Heatmap (sequential & diverging intensity ramp, HTML-table parity)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct HeatmapProps {
    title: Option<String>,
    rows: Vec<String>,
    cols: Vec<String>,
    #[serde(alias = "values")]
    cells: Vec<Vec<f64>>,
    max: Option<f64>,
    palette: Option<String>,
}

fn render_heatmap(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: HeatmapProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.rows.is_empty() || props.cols.is_empty() || props.cells.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No heatmap data", pal);
    }

    let diverging = props.palette.as_deref() == Some("diverging");
    let max_val = props
        .max
        .filter(|m| m.is_finite() && *m > 0.0)
        .unwrap_or_else(|| {
            props
                .cells
                .iter()
                .flat_map(|r| r.iter().copied())
                .filter(|v| v.is_finite())
                .map(|v| if diverging { v.abs() } else { v })
                .fold(0.0_f64, f64::max)
        });

    // React uses `--chart-3` for negative diverging values and `--color-fg-accent` for positive.
    let neg_hue = pal.series_color(2);
    let pos_hue = pal.accent;
    let sel = selected_unit(s, key);

    const CELL_SIZE: f32 = 34.0;
    const CELL_GAP: f32 = 2.0;
    let row_header_w: f32 = props
        .rows
        .iter()
        .map(|r| super::measure_px(r, 11.5) + 12.0)
        .fold(64.0_f32, f32::max)
        .clamp(64.0, 148.0);

    let mut grid = col().key(format!("{key}/hm-grid")).gap(CELL_GAP);

    // Header row: empty corner + column headers.
    let mut head = row().key(format!("{key}/hm-head")).gap(CELL_GAP).items_end();
    head = head.child(el().w(row_header_w).h(22.0));
    for (j, c) in props.cols.iter().enumerate() {
        head = head.child(
            row()
                .key(format!("{key}/hm-col/{j}"))
                .w(CELL_SIZE)
                .pb(3.0)
                .justify_center()
                .clip_soft(0.0)
                .child(
                    text(truncate_chars(c, 7))
                        .font(axis_style())
                        .color(pal.text_muted)
                        .single_line()
                        .truncate()
                        .help_when_truncated(c.clone()),
                ),
        );
    }
    grid = grid.child(head);

    // Data rows.
    for (i, r_lbl) in props.rows.iter().enumerate() {
        let mut tr = row()
            .key(format!("{key}/hm-row/{i}"))
            .gap(CELL_GAP)
            .center_y();

        tr = tr.child(
            row()
                .key(format!("{key}/hm-rlbl/{i}"))
                .w(row_header_w)
                .pr(8.0)
                .justify_start()
                .center_y()
                .clip_soft(0.0)
                .child(
                    text(r_lbl.clone())
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(pal.text_muted)
                        .single_line()
                        .truncate()
                        .help_when_truncated(r_lbl.clone()),
                ),
        );

        let row_vals = props.cells.get(i);
        for (j, c_lbl) in props.cols.iter().enumerate() {
            let v = row_vals.and_then(|rv| rv.get(j).copied()).unwrap_or(0.0);
            let cell_id = format!("{i}:{j}");
            let is_selected = sel == Some(cell_id.as_str());
            let dimmed = sel.is_some() && !is_selected;

            let mag = if diverging { v.abs() } else { v };
            let frac = if max_val > 0.0 && mag.is_finite() {
                (mag / max_val).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };

            let hue = if diverging && v < 0.0 { neg_hue } else { pos_hue };
            // Mix over card background using alpha so light & dark themes stay balanced.
            let cell_bg = if frac <= 0.005 {
                pal.surface_muted.alpha(0.55)
            } else {
                hue.alpha(0.10 + frac * 0.72)
            };
            let fg = if frac > 0.58 { pal.bg } else { pal.text };
            let tip = format!("{r_lbl} · {c_lbl}: {}", num(v));

            let k_owned = key.to_string();
            let cid = cell_id.clone();
            let mut cell = row()
                .key(format!("{key}/hm-c/{i}/{j}"))
                .size(CELL_SIZE, CELL_SIZE)
                .center()
                .fill(cell_bg)
                .radius(4.0)
                .opacity(if dimmed { 0.45 } else { 1.0 })
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .role("button")
                .label(tip.clone())
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &cid);
                })
                .child(
                    text(num(v))
                        .font(axis_mono_style())
                        .color(fg)
                        .single_line()
                        .truncate(),
                );

            if is_selected {
                cell = cell.border(2.0, pal.accent);
            } else {
                cell = cell.hover_border(pal.accent.alpha(0.65));
            }
            tr = tr.child(cell);
        }

        grid = grid.child(tr);
    }

    // Diverging `−max 0 +max` legend footer (matches React Heatmap.tsx).
    let legend = if diverging && max_val > 0.0 {
        let mut ramp = row()
            .key(format!("{key}/hm-div-leg"))
            .gap(6.0)
            .pt(6.0)
            .center_y();
        ramp = ramp.child(
            text(format!("−{}", num(max_val)))
                .font(axis_mono_style())
                .color(pal.text_muted),
        );
        let stops: [(f32, rune::Color); 7] = [
            (0.82, neg_hue),
            (0.55, neg_hue),
            (0.28, neg_hue),
            (0.0, pal.surface_muted),
            (0.28, pos_hue),
            (0.55, pos_hue),
            (0.82, pos_hue),
        ];
        for (si, (alpha, c)) in stops.into_iter().enumerate() {
            let sw = if alpha <= 0.01 {
                c
            } else {
                c.alpha(alpha)
            };
            ramp = ramp.child(
                el().key(format!("{key}/hm-sw/{si}"))
                    .size(14.0, 10.0)
                    .radius(2.0)
                    .fill(sw)
                    .border(0.5, pal.border_subtle)
                    .a11y_hidden(),
            );
        }
        ramp = ramp.child(
            text(format!("+{}", num(max_val)))
                .font(axis_mono_style())
                .color(pal.text_muted),
        );
        Some(ramp)
    } else if max_val > 0.0 {
        // Sequential scale readout bar.
        let mut ramp = row()
            .key(format!("{key}/hm-seq-leg"))
            .gap(6.0)
            .pt(6.0)
            .center_y();
        ramp = ramp.child(
            text("0".to_string())
                .font(axis_mono_style())
                .color(pal.text_muted),
        );
        for si in 0..5 {
            let frac = (si as f32) / 4.0;
            let sw = if si == 0 {
                pal.surface_muted
            } else {
                pos_hue.alpha(0.14 + frac * 0.68)
            };
            ramp = ramp.child(
                el().key(format!("{key}/hm-sq/{si}"))
                    .size(14.0, 10.0)
                    .radius(2.0)
                    .fill(sw)
                    .border(0.5, pal.border_subtle)
                    .a11y_hidden(),
            );
        }
        ramp = ramp.child(
            text(num(max_val))
                .font(axis_mono_style())
                .color(pal.text_muted),
        );
        Some(ramp)
    } else {
        None
    };

    let k_esc = key.to_string();
    let mut root = col()
        .key(format!("{key}/hm-root"))
        .w_full()
        .gap(6.0)
        .padding(12.0)
        .fill(pal.card)
        .border(1.0, pal.border_subtle)
        .radius(pal.radius.min(10.0))
        .on_escape(move |st: &mut State, _tx: &mut Tx| {
            clear_unit(st, &k_esc);
        });

    if let Some(t) = props.title.as_deref().filter(|t| !t.trim().is_empty()) {
        root = root.child(
            text(t.to_string())
                .key(format!("{key}/hm-title"))
                .font(title_style())
                .color(pal.text)
                .single_line()
                .truncate(),
        );
    }

    root = root.child(
        el().key(format!("{key}/hm-scroll"))
            .w_full()
            .scroll_x()
            .child(grid),
    );

    if let Some(leg) = legend {
        root = root.child(leg);
    }

    root
}

// ===========================================================================
// 2. Quadrant (2×2 labelled plane with crosshairs + bubble-sized items)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct QuadrantProps {
    title: Option<String>,
    x_label: String,
    y_label: String,
    items: Vec<QuadrantItem>,
    quadrants: Option<Vec<String>>,
    x_ticks: Option<Vec<String>>,
    y_ticks: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct QuadrantItem {
    id: Option<String>,
    label: String,
    x: f64,
    y: f64,
    size: Option<f64>,
    state: Option<String>,
}

fn quadrant_of(x: f64, y: f64) -> usize {
    // 0: top-left, 1: top-right, 2: bottom-left, 3: bottom-right
    match (x >= 0.5, y >= 0.5) {
        (false, true) => 0,
        (true, true) => 1,
        (false, false) => 2,
        (true, false) => 3,
    }
}

fn render_quadrant(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: QuadrantProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.items.is_empty() && props.quadrants.as_ref().map_or(true, Vec::is_empty) {
        return empty_diagram(key, props.title.as_deref(), "No quadrant items", pal);
    }

    // Exact React Quadrant geometry constants.
    const PLOT_W: f32 = 360.0;
    const PLOT_H: f32 = 320.0;
    const LEFT: f32 = 56.0;
    const RIGHT: f32 = 18.0;
    const TOP: f32 = 14.0;
    const BOTTOM: f32 = 44.0;
    const DOT_R: f32 = 5.0;
    const MAX_R: f32 = 14.0;

    let stage_w = LEFT + PLOT_W + RIGHT;
    let stage_h = TOP + PLOT_H + BOTTOM;
    let plot = Rect {
        x: LEFT,
        y: TOP,
        w: PLOT_W,
        h: PLOT_H,
    };
    let mid_x = plot.x + plot.w * 0.5;
    let mid_y = plot.y + plot.h * 0.5;
    let sel = selected_unit(s, key);

    let max_size = props
        .items
        .iter()
        .filter_map(|it| it.size.filter(|v| v.is_finite() && *v > 0.0))
        .fold(0.0_f64, f64::max);

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Outer 2×2 card frame + faint quadrant tinting + center crosshairs.
    shape = shape.rounded_rect([plot.x, plot.y, plot.w, plot.h], 8.0, pal.surface_muted.alpha(0.35));
    // Subtle highlight on top-right quadrant (index 1).
    shape = shape.rect([mid_x, plot.y, plot.w * 0.5, plot.h * 0.5], pal.accent.alpha(0.05));

    let border_path = Path::new()
        .move_to([plot.x, plot.y])
        .line_to([plot.right(), plot.y])
        .line_to([plot.right(), plot.bottom()])
        .line_to([plot.x, plot.bottom()])
        .close();
    shape = shape.stroke_path(&border_path, 1.0, LineCap::Butt, pal.border);

    // Crosshairs at center.
    shape = shape
        .line([mid_x, plot.y], [mid_x, plot.bottom()], 1.0, LineCap::Butt, pal.border.alpha(0.85))
        .line([plot.x, mid_y], [plot.right(), mid_y], 1.0, LineCap::Butt, pal.border.alpha(0.85));

    // Quadrant captions: [tl, tr, bl, br].
    if let Some(quads) = props.quadrants.as_ref() {
        let cap_positions: [(f32, f32, bool); 4] = [
            (plot.x + 10.0, plot.y + 12.0, false),        // tl: left-aligned
            (plot.right() - 10.0, plot.y + 12.0, true),   // tr: right-aligned
            (plot.x + 10.0, plot.bottom() - 14.0, false), // bl: left-aligned
            (plot.right() - 10.0, plot.bottom() - 14.0, true), // br: right-aligned
        ];
        let cap_style = text_px(AXIS_FONT_SIZE, AXIS_LH, weight::MEDIUM);
        for (qi, caption) in quads.iter().take(4).enumerate() {
            if caption.trim().is_empty() {
                continue;
            }
            let (cx, cy, right_align) = cap_positions[qi];
            let cap_w = (plot.w * 0.45).max(80.0);
            if right_align {
                overlays.push(right_label_el(
                    format!("{key}/qcap/{qi}"),
                    cx,
                    cy,
                    cap_w,
                    caption.clone(),
                    cap_style,
                    pal.text_faint,
                ));
            } else {
                overlays.push(left_label_el(
                    format!("{key}/qcap/{qi}"),
                    cx,
                    cy,
                    cap_w,
                    caption.clone(),
                    cap_style,
                    pal.text_faint,
                ));
            }
        }
    }

    // X ticks (low/high words at bottom-left and bottom-right).
    if let Some(xt) = props.x_ticks.as_ref() {
        if let Some(lo) = xt.first().filter(|t| !t.trim().is_empty()) {
            overlays.push(left_label_el(
                format!("{key}/qxt0"),
                plot.x,
                plot.bottom() + 12.0,
                plot.w * 0.4,
                lo.clone(),
                axis_style(),
                pal.text_faint,
            ));
        }
        if let Some(hi) = xt.get(1).filter(|t| !t.trim().is_empty()) {
            overlays.push(right_label_el(
                format!("{key}/qxt1"),
                plot.right(),
                plot.bottom() + 12.0,
                plot.w * 0.4,
                hi.clone(),
                axis_style(),
                pal.text_faint,
            ));
        }
    }

    // Y ticks (low at bottom, high at top along left edge).
    if let Some(yt) = props.y_ticks.as_ref() {
        if let Some(lo) = yt.first().filter(|t| !t.trim().is_empty()) {
            overlays.push(right_label_el(
                format!("{key}/qyt0"),
                plot.x - 6.0,
                plot.bottom() - 8.0,
                LEFT - 20.0,
                lo.clone(),
                axis_style(),
                pal.text_faint,
            ));
        }
        if let Some(hi) = yt.get(1).filter(|t| !t.trim().is_empty()) {
            overlays.push(right_label_el(
                format!("{key}/qyt1"),
                plot.x - 6.0,
                plot.y + 8.0,
                LEFT - 20.0,
                hi.clone(),
                axis_style(),
                pal.text_faint,
            ));
        }
    }

    // X axis title centered below plot.
    if !props.x_label.trim().is_empty() {
        overlays.push(center_label_el(
            format!("{key}/qxlbl"),
            mid_x,
            stage_h - AXIS_LH - 4.0,
            plot.w,
            props.x_label.clone(),
            text_px(AXIS_FONT_SIZE, AXIS_LH, weight::MEDIUM),
            pal.text_muted,
        ));
    }

    // Y axis title rotated -90° along left edge.
    if !props.y_label.trim().is_empty() {
        let w = plot.h.clamp(80.0, 220.0);
        overlays.push(
            row()
                .key(format!("{key}/qylbl"))
                .absolute(10.0 - w * 0.5, mid_y - AXIS_LH * 0.5)
                .w(w)
                .h(AXIS_LH)
                .justify_center()
                .center_y()
                .origin(0.5, 0.5)
                .rotate(-PI * 0.5)
                .clip_soft(0.0)
                .inert()
                .child(
                    text(props.y_label.clone())
                        .font(text_px(AXIS_FONT_SIZE, AXIS_LH, weight::MEDIUM))
                        .color(pal.text_muted)
                        .single_line()
                        .truncate(),
                ),
        );
    }

    // Plotted items clamped to [0, 1] inside inner margin so dots stay inside the frame.
    let inner_pad = 18.0_f32;
    let ix0 = plot.x + inner_pad;
    let ix1 = plot.right() - inner_pad;
    let iy0 = plot.bottom() - inner_pad;
    let iy1 = plot.y + inner_pad;

    for (i, item) in props.items.iter().enumerate() {
        let nx = if item.x.is_finite() {
            item.x.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let ny = if item.y.is_finite() {
            item.y.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let px = ix0 + (nx as f32) * (ix1 - ix0);
        let py = iy0 + (ny as f32) * (iy1 - iy0);
        let r = if max_size > 0.0 {
            if let Some(sz) = item.size.filter(|v| v.is_finite() && *v > 0.0) {
                let t = (sz / max_size).sqrt() as f32;
                (DOT_R + t * (MAX_R - DOT_R)).clamp(DOT_R, MAX_R)
            } else {
                DOT_R
            }
        } else {
            DOT_R
        };

        let cell = quadrant_of(nx, ny);
        let iid = item
            .id
            .clone()
            .unwrap_or_else(|| item.label.clone());
        let dimmed = sel.is_some() && sel != Some(iid.as_str());
        let up = unit_paint(
            pal,
            UnitState::parse(item.state.as_deref()),
            pal.series_color(cell),
        );
        let op = if dimmed { up.opacity * 0.25 } else { up.opacity };
        let stroke_w = if sel == Some(iid.as_str()) { 2.25 } else { 1.5 };

        let dot = circle_path(px, py, r);
        shape = shape
            .fill_path(&dot, up.stroke.alpha(0.32 * op))
            .stroke_path(&dot, stroke_w, LineCap::Round, up.stroke.alpha(op));

        let quad_name = props
            .quadrants
            .as_ref()
            .and_then(|qs| qs.get(cell))
            .map(String::as_str);
        let mut tip = format!(
            "{} ({}: {}, {}: {})",
            item.label,
            props.x_label,
            num((nx * 100.0).round()),
            props.y_label,
            num((ny * 100.0).round()),
        );
        if let Some(sz) = item.size.filter(|v| v.is_finite()) {
            tip.push_str(&format!(" · size {}", num(sz)));
        }
        if let Some(qn) = quad_name {
            tip.push_str(&format!(" · {qn}"));
        }

        let k_owned = key.to_string();
        let iid_c = iid.clone();
        overlays.push(
            el().key(format!("{key}/qhit/{i}"))
                .absolute(px - r - 3.0, py - r - 3.0)
                .size((r + 3.0) * 2.0, (r + 3.0) * 2.0)
                .radius(r + 3.0)
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &iid_c);
                }),
        );

        // Place item label to the right when left of center, else to the left (truncated at 18 chars).
        let short = truncate_chars(&item.label, 18);
        if px < mid_x {
            let max_w = (plot.right() - (px + r + 5.0)).clamp(36.0, 128.0);
            overlays.push(left_label_el(
                format!("{key}/qilbl/{i}"),
                px + r + 5.0,
                py.clamp(plot.y + LABEL_LH * 0.5, plot.bottom() - LABEL_LH * 0.5),
                max_w,
                short,
                label_medium_style(),
                pal.text.alpha(op),
            ));
        } else {
            let max_w = ((px - r - 5.0) - plot.x).clamp(36.0, 128.0);
            overlays.push(right_label_el(
                format!("{key}/qilbl/{i}"),
                px - r - 5.0,
                py.clamp(plot.y + LABEL_LH * 0.5, plot.bottom() - LABEL_LH * 0.5),
                max_w,
                short,
                label_medium_style(),
                pal.text.alpha(op),
            ));
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}
