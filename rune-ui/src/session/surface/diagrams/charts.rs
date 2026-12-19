//! Statistical charts: BarChart, LineChart (with `rune_kit` integration), ScatterChart, RadarChart, Waterfall, Funnel.
//! Lane: `session-surface-diagrams-charts`.
//! React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{BarChart,LineChart,ScatterChart,RadarChart,Waterfall,Funnel}.tsx`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::PI;
use std::hash::{Hash, Hasher};

use rune::{Align, Cursor, Cx, El, LineCap, LiveText, Path, Shape, Tx, col, el, row, text};
use serde::Deserialize;

use crate::app::State;
use crate::session::surface::parse::{json_value_hash, str_hash};
use crate::theme_kit::kit;

use super::{
    AXIS_FONT_SIZE, AXIS_LH, BandScale, DiagramPalette, LegendItem, LinearScale, Rect, UnitState,
    add_axes_frame, add_horizontal_grid, add_vertical_grid, axis_mono_style, axis_style,
    bottom_category_axis_els, bottom_numeric_tick_els, center_label_el, chart_container,
    circle_path, dashed_style, empty_diagram, extent, is_ordinal_labels, is_series_hidden,
    label_medium_style, label_mono_style, layout_bottom_labels, layout_left_labels,
    left_category_axis_els, left_label_el, left_numeric_tick_els, legend_bar, measure_px,
    nice_domain, num, paint_of, plot_stage, right_label_el, sector_path, selected_unit, signed,
    ticks, toggle_unit, truncate_chars, unit_paint, with_unit, x_axis_title_el, y_axis_title_el,
};

const MAX_LIVE_READOUTS: usize = 256;

thread_local! {
    static CHART_READOUTS: RefCell<HashMap<String, LiveText>> = RefCell::new(HashMap::new());
}

fn chart_readout_live(key: &str) -> LiveText {
    CHART_READOUTS.with(|m| {
        let mut map = m.borrow_mut();
        if let Some(existing) = map.get(key) {
            return existing.clone();
        }
        if map.len() >= MAX_LIVE_READOUTS {
            map.clear();
        }
        let live = LiveText::new("");
        map.insert(key.to_owned(), live.clone());
        live
    })
}

fn hidden_series_mask(s: &State, key: &str, kind: &str, props: &serde_json::Value) -> u64 {
    let mut h = DefaultHasher::new();
    if kind == "ScatterChart" {
        if let Some(groups) = props.get("groups").and_then(|v| v.as_array()) {
            for g in groups {
                let id = g.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let label = g.get("label").and_then(|v| v.as_str()).unwrap_or("");
                let name = if label.trim().is_empty() { id } else { label };
                if !name.is_empty() {
                    name.hash(&mut h);
                    is_series_hidden(s, key, name).hash(&mut h);
                }
            }
        }
        if let Some(points) = props.get("points").and_then(|v| v.as_array()) {
            for p in points {
                if let Some(g) = p.get("group").and_then(|v| v.as_str()).filter(|g| !g.is_empty()) {
                    g.hash(&mut h);
                    is_series_hidden(s, key, g).hash(&mut h);
                }
            }
        }
    } else if let Some(series) = props.get("series").and_then(|v| v.as_array()) {
        for ser in series {
            let name = ser.get("name").and_then(|v| v.as_str()).unwrap_or("");
            name.hash(&mut h);
            is_series_hidden(s, key, name).hash(&mut h);
        }
    }
    h.finish()
}

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);
    let sel_hash = selected_unit(s, key).map(str_hash);
    let hidden_hash = hidden_series_mask(s, key, kind, props);
    rune::memo(
        format!("{key}/memo"),
        (kind, props_hash, dark, sel_hash, hidden_hash),
        || {
            let pal = DiagramPalette::from_cx(cx);
            let inner = match kind {
                "BarChart" => render_bar_chart(s, cx, props, key, &pal),
                "LineChart" => render_line_chart(s, cx, props, key, &pal),
                "ScatterChart" => render_scatter_chart(s, props, key, &pal),
                "RadarChart" => render_radar_chart(s, props, key, &pal),
                "Waterfall" => render_waterfall(s, props, key, &pal),
                "Funnel" => render_funnel(s, props, key, &pal),
                other => empty_diagram(key, None, &format!("Unknown chart kind: {other}"), &pal),
            };
            col().w_full().min_w(0.0).child(inner)
        },
    )
}

// ===========================================================================
// 1. BarChart (`grouped | stacked | dumbbell | horizontal`)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BarChartProps {
    title: Option<String>,
    variant: Option<String>,
    #[serde(alias = "categories")]
    labels: Vec<String>,
    series: Vec<BarSeries>,
    x_label: Option<String>,
    y_label: Option<String>,
    unit: Option<String>,
    stacked: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BarSeries {
    name: String,
    values: Vec<f64>,
    state: Option<String>,
}

fn render_bar_chart(
    s: &State,
    cx: &mut Cx<State>,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: BarChartProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.labels.is_empty() || props.series.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No bar chart data", pal);
    }

    let n_cat = props.labels.len();
    let explicit_variant = props.variant.as_deref();
    let mut variant = match explicit_variant {
        Some("stacked") => "stacked",
        Some("dumbbell") => "dumbbell",
        Some("horizontal") => "horizontal",
        Some("grouped") => "grouped",
        _ if props.stacked == Some(true) => "stacked",
        _ => "grouped",
    };

    // Match React's auto-horizontal heuristic when variant is omitted and long non-ordinal
    // category labels would have to rotate.
    if explicit_variant.is_none() && variant == "grouped" && n_cat <= 30 && !is_ordinal_labels(&props.labels) {
        let probe_w = (560.0 / (n_cat.max(1) as f32)).max(24.0);
        let probe = layout_bottom_labels(&props.labels, probe_w);
        if matches!(probe.mode, super::BottomAxisMode::Rotated) {
            variant = "horizontal";
        }
    }

    let legend_items: Vec<LegendItem> = props
        .series
        .iter()
        .enumerate()
        .map(|(i, ser)| LegendItem {
            name: ser.name.clone(),
            color: pal.series_color(i),
        })
        .collect();

    let visible: Vec<(usize, &BarSeries)> = props
        .series
        .iter()
        .enumerate()
        .filter(|(_, ser)| !is_series_hidden(s, key, &ser.name))
        .collect();

    let legend = (props.series.len() > 1).then(|| legend_bar(s, key, &legend_items, pal));

    if visible.is_empty() {
        return chart_container(
            key,
            props.title.as_deref(),
            empty_diagram(key, None, "All series hidden — click a legend item to restore", pal),
            legend,
            pal,
        );
    }

    // Fast path using `rune_kit::BarChart` styled with `kit(cx)` and `chart_palette(t)` for
    // single-series standard upright or horizontal charts with non-negative values and default styling.
    if visible.len() == 1
        && props.series.len() == 1
        && matches!(variant, "grouped" | "horizontal")
        && props.x_label.is_none()
        && props.y_label.is_none()
        && UnitState::parse(visible[0].1.state.as_deref()) == UnitState::Default
    {
        let (si, ser) = visible[0];
        let vals: Vec<f64> = (0..n_cat)
            .map(|i| ser.values.get(i).copied().unwrap_or(0.0))
            .collect();
        if vals.iter().all(|v| v.is_finite() && *v >= 0.0) {
            let max_v = vals.iter().copied().fold(0.0_f64, f64::max);
            let (_, nice_hi) = nice_domain(0.0, max_v, true, 5);
            let unit_owned = props.unit.clone();
            let k = kit(cx);

            let mut bc = rune_kit::BarChart::new(format!("{key}/kit-bar"))
                .color(pal.series_color(si))
                .range(0.0, nice_hi as f32)
                .format(move |v| with_unit(v as f64, unit_owned.as_deref()));

            if let Some(lbl) = props.title.as_deref().filter(|t| !t.trim().is_empty()) {
                bc = bc.label(lbl);
            }
            if variant == "horizontal" {
                bc = bc.horizontal();
            } else {
                bc = bc.height(210.0);
            }
            for (i, cat) in props.labels.iter().enumerate() {
                let v = vals[i] as f32;
                bc = bc.bar(truncate_chars(cat, 22), v);
            }

            let body = if variant == "horizontal" {
                let mut overlay = col()
                    .key(format!("{key}/hover-rows"))
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .gap(4.0);
                for i in 0..n_cat {
                    overlay = overlay.child(
                        el().key(format!("{key}/hover-band-{i}"))
                            .grow(1.0)
                            .w_full()
                            .radius(3.0)
                            .hover_fill(pal.accent.alpha(0.08)),
                    );
                }
                col().w_full().min_w(0.0).child(bc.build(&k)).child(overlay)
            } else {
                let live = chart_readout_live(key);
                let live_leave = live.clone();
                let readout_h = k.text_size(16.0);
                let readout_font = k.ty.small.lh(readout_h);
                let readout_row = row()
                    .key(format!("{key}/readout"))
                    .w_full()
                    .min_w(0.0)
                    .h(readout_h)
                    .gap(6.0)
                    .center_y()
                    .child(
                        text("")
                            .w_full()
                            .min_w(0.0)
                            .h(readout_h)
                            .font(readout_font)
                            .color(pal.text_muted)
                            .truncate()
                            .live_text(&live),
                    );
                let mut overlay = row()
                    .key(format!("{key}/hover-bands"))
                    .pin(Some(36.0), Some(0.0), Some(0.0), Some(22.0))
                    .on_hover_change(move |_st: &mut State, inside: bool, tx: &mut Tx| {
                        tx.live_only();
                        if !inside {
                            live_leave.set_instant("");
                        }
                    });
                for (i, cat) in props.labels.iter().enumerate() {
                    let readout = format!(
                        "{}  {}",
                        truncate_chars(cat, 22),
                        with_unit(vals[i], props.unit.as_deref()),
                    );
                    let live_i = live.clone();
                    overlay = overlay.child(
                        el().key(format!("{key}/hover-band-{i}"))
                            .grow(1.0)
                            .min_w(0.0)
                            .h_full()
                            .radius(3.0)
                            .hover_fill(pal.accent.alpha(0.08))
                            .on_hover_change(move |_st: &mut State, inside: bool, tx: &mut Tx| {
                                tx.live_only();
                                if inside {
                                    live_i.set_instant(readout.as_str());
                                }
                            }),
                    );
                }
                let plot_wrap = col().w_full().min_w(0.0).child(bc.build(&k)).child(overlay);
                col()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .child(readout_row)
                    .child(plot_wrap)
            };
            return chart_container(key, None, body, legend, pal);
        }
    }

    // Full vector canvas renderer for grouped multi-series, stacked, dumbbell, negative bars,
    // rotated/wrapped category axes, value labels, and category selection.
    let unit = props.unit.as_deref();
    let sel = selected_unit(s, key);

    let stage = if variant == "horizontal" {
        render_bar_horizontal(key, &props, &visible, sel, unit, pal)
    } else {
        render_bar_vertical(key, variant, &props, &visible, sel, unit, pal)
    };

    chart_container(key, props.title.as_deref(), stage, legend, pal)
}

fn render_bar_vertical(
    key: &str,
    variant: &str,
    props: &BarChartProps,
    visible: &[(usize, &BarSeries)],
    sel: Option<&str>,
    unit: Option<&str>,
    pal: &DiagramPalette,
) -> El {
    let n_cat = props.labels.len();
    let n_vis = visible.len();

    // Compute value domain.
    let (raw_lo, raw_hi) = if variant == "stacked" {
        let mut lo = 0.0_f64;
        let mut hi = 0.0_f64;
        for ci in 0..n_cat {
            let mut pos = 0.0;
            let mut neg = 0.0;
            for (_, ser) in visible {
                let v = ser.values.get(ci).copied().unwrap_or(0.0);
                if v.is_finite() {
                    if v >= 0.0 {
                        pos += v;
                    } else {
                        neg += v;
                    }
                }
            }
            lo = lo.min(neg);
            hi = hi.max(pos);
        }
        (lo, hi)
    } else {
        let mut vals = Vec::with_capacity(n_cat * n_vis);
        for (_, ser) in visible {
            for ci in 0..n_cat {
                if let Some(&v) = ser.values.get(ci) {
                    if v.is_finite() {
                        vals.push(v);
                    }
                }
            }
        }
        extent(&vals)
    };

    let include_zero = variant != "dumbbell";
    let (d0, d1) = nice_domain(raw_lo, raw_hi, include_zero, 5);
    let y_ticks = ticks(d0, d1, 5);

    let max_ytick_w = y_ticks
        .iter()
        .map(|&v| measure_px(&with_unit(v, unit), AXIS_FONT_SIZE))
        .fold(32.0_f32, f32::max);
    let left_pad = (max_ytick_w + 18.0 + if props.y_label.is_some() { 18.0 } else { 0.0 }).clamp(52.0, 120.0);
    let right_pad = 16.0_f32;
    let top_pad = 22.0_f32;

    let min_slot = match variant {
        "grouped" => ((n_vis as f32) * 18.0 + 14.0).clamp(38.0, 88.0),
        _ => 42.0,
    };
    let plot_w = ((n_cat as f32) * min_slot).clamp(480.0, 960.0);
    let provisional_band = BandScale::new(n_cat, 0.0, plot_w, 0.25, 0.15);
    let bottom_layout = layout_bottom_labels(&props.labels, provisional_band.step);
    let extra_left = bottom_layout.left_overflow.min(48.0);
    let x_origin = left_pad + extra_left;

    let bottom_pad = bottom_layout.height + if props.x_label.is_some() { 22.0 } else { 8.0 };
    let plot_h = 220.0_f32;
    let stage_w = x_origin + plot_w + right_pad;
    let stage_h = top_pad + plot_h + bottom_pad;

    let plot = Rect {
        x: x_origin,
        y: top_pad,
        w: plot_w,
        h: plot_h,
    };
    let y_scale = LinearScale::new(d0, d1, plot.bottom(), plot.y);
    let band = BandScale::new(n_cat, plot.x, plot.right(), 0.25, 0.15);

    let mut shape = Shape::new();
    let tick_ys: Vec<f32> = y_ticks.iter().map(|&v| y_scale.map(v)).collect();
    shape = add_horizontal_grid(shape, plot, &tick_ys, pal.border);
    shape = add_axes_frame(shape, plot, pal.border);

    // Zero baseline if domain crosses zero.
    let zero_y = y_scale.map(0.0).clamp(plot.y, plot.bottom());
    if d0 < 0.0 && d1 > 0.0 {
        shape = shape.line(
            [plot.x, zero_y],
            [plot.right(), zero_y],
            1.25,
            LineCap::Butt,
            pal.text_muted.alpha(0.6),
        );
    }

    let mut overlays: Vec<El> = Vec::new();
    overlays.extend(left_numeric_tick_els(key, plot, &y_ticks, y_scale, unit, pal));
    overlays.extend(bottom_category_axis_els(
        key,
        plot,
        &props.labels,
        band,
        &bottom_layout,
        pal,
    ));
    if let Some(xl) = props.x_label.as_deref() {
        overlays.push(x_axis_title_el(key, plot, stage_h, xl, pal));
    }
    if let Some(yl) = props.y_label.as_deref() {
        overlays.push(y_axis_title_el(key, plot, yl, pal));
    }

    let drawn_bars = n_cat * n_vis;
    let show_values = drawn_bars <= 12 && variant != "dumbbell";

    match variant {
        "dumbbell" => {
            for ci in 0..n_cat {
                let cat = &props.labels[ci];
                let cx = band.center(ci);
                let cat_id = format!("cat:{ci}");
                let dimmed = sel.is_some() && sel != Some(cat_id.as_str());

                let mut ys: Vec<(usize, &BarSeries, f64, f32)> = Vec::new();
                for &(si, ser) in visible {
                    if let Some(&v) = ser.values.get(ci) {
                        if v.is_finite() {
                            ys.push((si, ser, v, y_scale.map(v)));
                        }
                    }
                }
                if ys.len() >= 2 {
                    let y_min = ys.iter().map(|t| t.3).fold(f32::INFINITY, f32::min);
                    let y_max = ys.iter().map(|t| t.3).fold(f32::NEG_INFINITY, f32::max);
                    shape = shape.line(
                        [cx, y_min],
                        [cx, y_max],
                        2.0,
                        LineCap::Round,
                        pal.border.alpha(if dimmed { 0.35 } else { 1.0 }),
                    );
                }
                for (si, ser, v, py) in ys {
                    let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
                    let op = if dimmed { up.opacity * 0.3 } else { up.opacity };
                    let dot = circle_path(cx, py, 5.0);
                    shape = shape
                        .fill_path(&dot, up.stroke.alpha(op))
                        .stroke_path(&dot, 1.5, LineCap::Round, pal.card);

                    let tip = format!("{cat} · {}: {}", ser.name, with_unit(v, unit));
                    let k_owned = key.to_string();
                    let cid = cat_id.clone();
                    overlays.push(
                        el().key(format!("{key}/db/{ci}/{si}"))
                            .absolute(cx - 8.0, py - 8.0)
                            .size(16.0, 16.0)
                            .radius(8.0)
                            .cursor(Cursor::Pointer)
                            .help(tip)
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                toggle_unit(st, &k_owned, &cid);
                            }),
                    );
                }
            }
        }
        "stacked" => {
            let bw = band.bandwidth.min(54.0);
            let x_off = (band.bandwidth - bw) * 0.5;
            for ci in 0..n_cat {
                let cat = &props.labels[ci];
                let x = band.at(ci) + x_off;
                let cat_id = format!("cat:{ci}");
                let dimmed = sel.is_some() && sel != Some(cat_id.as_str());
                let mut pos_acc = 0.0_f64;
                let mut neg_acc = 0.0_f64;

                for &(si, ser) in visible {
                    let v = ser.values.get(ci).copied().unwrap_or(0.0);
                    if !v.is_finite() || v == 0.0 {
                        continue;
                    }
                    let (v0, v1) = if v >= 0.0 {
                        let start = pos_acc;
                        pos_acc += v;
                        (start, pos_acc)
                    } else {
                        let start = neg_acc;
                        neg_acc += v;
                        (neg_acc, start)
                    };
                    let y_top = y_scale.map(v1);
                    let y_bot = y_scale.map(v0);
                    let h = (y_bot - y_top).abs().max(1.5);
                    let y = y_top.min(y_bot);

                    let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
                    let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
                    shape = shape.rounded_rect([x, y, bw, h], 2.0, up.stroke.alpha(0.78 * op));

                    let tip = format!("{cat} · {}: {}", ser.name, with_unit(v, unit));
                    let k_owned = key.to_string();
                    let cid = cat_id.clone();
                    overlays.push(
                        el().key(format!("{key}/st/{ci}/{si}"))
                            .absolute(x, y)
                            .size(bw, h.max(6.0))
                            .cursor(Cursor::Pointer)
                            .help(tip)
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                toggle_unit(st, &k_owned, &cid);
                            }),
                    );
                }

                if show_values && pos_acc > 0.0 {
                    let top_y = (y_scale.map(pos_acc) - AXIS_LH - 2.0).max(2.0);
                    overlays.push(center_label_el(
                        format!("{key}/stval/{ci}"),
                        x + bw * 0.5,
                        top_y,
                        bw.max(40.0),
                        with_unit(pos_acc, unit),
                        axis_mono_style(),
                        pal.text_muted,
                    ));
                }
            }
        }
        _ => {
            // Grouped vertical bars.
            let sub_gap = 3.0_f32;
            let raw_sub_w = (band.bandwidth - sub_gap * ((n_vis.saturating_sub(1)) as f32))
                / (n_vis.max(1) as f32);
            let sub_w = raw_sub_w.clamp(6.0, 44.0);
            let group_w = sub_w * (n_vis as f32) + sub_gap * ((n_vis.saturating_sub(1)) as f32);
            let group_off = (band.bandwidth - group_w) * 0.5;

            for ci in 0..n_cat {
                let cat = &props.labels[ci];
                let cat_id = format!("cat:{ci}");
                let dimmed = sel.is_some() && sel != Some(cat_id.as_str());

                for (vi, &(si, ser)) in visible.iter().enumerate() {
                    let v = ser.values.get(ci).copied().unwrap_or(0.0);
                    if !v.is_finite() {
                        continue;
                    }
                    let x = band.at(ci) + group_off + (vi as f32) * (sub_w + sub_gap);
                    let vy = y_scale.map(v);
                    let y = vy.min(zero_y);
                    let h = (vy - zero_y).abs().max(1.5);
                    let radii = if v >= 0.0 {
                        [3.0, 3.0, 0.0, 0.0]
                    } else {
                        [0.0, 0.0, 3.0, 3.0]
                    };

                    let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
                    let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
                    shape = shape.rounded_rect_corners([x, y, sub_w, h], radii, up.stroke.alpha(0.82 * op));

                    let tip = if props.series.len() > 1 {
                        format!("{cat} · {}: {}", ser.name, with_unit(v, unit))
                    } else {
                        format!("{cat}: {}", with_unit(v, unit))
                    };
                    let k_owned = key.to_string();
                    let cid = cat_id.clone();
                    overlays.push(
                        el().key(format!("{key}/gb/{ci}/{si}"))
                            .absolute(x, y)
                            .size(sub_w.max(6.0), h.max(6.0))
                            .cursor(Cursor::Pointer)
                            .help(tip)
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                toggle_unit(st, &k_owned, &cid);
                            }),
                    );

                    if show_values {
                        let lbl_y = if v >= 0.0 {
                            (y - AXIS_LH - 2.0).max(2.0)
                        } else {
                            (y + h + 2.0).min(plot.bottom() - AXIS_LH)
                        };
                        overlays.push(center_label_el(
                            format!("{key}/gbval/{ci}/{si}"),
                            x + sub_w * 0.5,
                            lbl_y,
                            sub_w.max(38.0),
                            with_unit(v, unit),
                            axis_mono_style(),
                            pal.text_muted,
                        ));
                    }
                }
            }
        }
    }

    plot_stage(key, stage_w, stage_h, shape, overlays)
}

fn render_bar_horizontal(
    key: &str,
    props: &BarChartProps,
    visible: &[(usize, &BarSeries)],
    sel: Option<&str>,
    unit: Option<&str>,
    pal: &DiagramPalette,
) -> El {
    let n_cat = props.labels.len();
    let n_vis = visible.len();

    let mut vals = Vec::with_capacity(n_cat * n_vis);
    for (_, ser) in visible {
        for ci in 0..n_cat {
            if let Some(&v) = ser.values.get(ci) {
                if v.is_finite() {
                    vals.push(v);
                }
            }
        }
    }
    let (raw_lo, raw_hi) = extent(&vals);
    let (d0, d1) = nice_domain(raw_lo, raw_hi, true, 5);
    let x_ticks = ticks(d0, d1, 5);

    let stage_w = 560.0_f32;
    let left_layout = layout_left_labels(&props.labels, stage_w * 0.36);
    let left_pad = left_layout.width;
    let right_pad = 44.0_f32;
    let top_pad = 14.0_f32;
    let bottom_pad = 30.0_f32 + if props.x_label.is_some() { 18.0 } else { 0.0 };

    let row_h = ((n_vis as f32) * 16.0 + 12.0).clamp(28.0, 56.0);
    let plot_h = ((n_cat as f32) * row_h).clamp(120.0, 560.0);
    let plot_w = (stage_w - left_pad - right_pad).max(180.0);
    let stage_h = top_pad + plot_h + bottom_pad;

    let plot = Rect {
        x: left_pad,
        y: top_pad,
        w: plot_w,
        h: plot_h,
    };
    let x_scale = LinearScale::new(d0, d1, plot.x, plot.right());
    let band = BandScale::new(n_cat, plot.y, plot.bottom(), 0.22, 0.1);
    let zero_x = x_scale.map(0.0).clamp(plot.x, plot.right());

    let mut shape = Shape::new();
    let tick_xs: Vec<f32> = x_ticks.iter().map(|&v| x_scale.map(v)).collect();
    shape = add_vertical_grid(shape, plot, &tick_xs, pal.border);
    shape = add_axes_frame(shape, plot, pal.border);
    if d0 < 0.0 && d1 > 0.0 {
        shape = shape.line(
            [zero_x, plot.y],
            [zero_x, plot.bottom()],
            1.25,
            LineCap::Butt,
            pal.text_muted.alpha(0.6),
        );
    }

    let mut overlays: Vec<El> = Vec::new();
    overlays.extend(bottom_numeric_tick_els(key, plot, &x_ticks, x_scale, unit, pal));
    overlays.extend(left_category_axis_els(
        key,
        plot,
        &props.labels,
        band,
        &left_layout,
        pal,
    ));
    if let Some(xl) = props.x_label.as_deref() {
        overlays.push(x_axis_title_el(key, plot, stage_h, xl, pal));
    }

    let sub_gap = 2.0_f32;
    let sub_h = ((band.bandwidth - sub_gap * ((n_vis.saturating_sub(1)) as f32))
        / (n_vis.max(1) as f32))
        .clamp(6.0, 24.0);
    let group_h = sub_h * (n_vis as f32) + sub_gap * ((n_vis.saturating_sub(1)) as f32);
    let group_off = (band.bandwidth - group_h) * 0.5;
    let show_values = n_cat * n_vis <= 12;

    for ci in 0..n_cat {
        let cat = &props.labels[ci];
        let cat_id = format!("cat:{ci}");
        let dimmed = sel.is_some() && sel != Some(cat_id.as_str());

        for (vi, &(si, ser)) in visible.iter().enumerate() {
            let v = ser.values.get(ci).copied().unwrap_or(0.0);
            if !v.is_finite() {
                continue;
            }
            let y = band.at(ci) + group_off + (vi as f32) * (sub_h + sub_gap);
            let vx = x_scale.map(v);
            let x = vx.min(zero_x);
            let w = (vx - zero_x).abs().max(1.5);
            let radii = if v >= 0.0 {
                [0.0, 3.0, 3.0, 0.0]
            } else {
                [3.0, 0.0, 0.0, 3.0]
            };

            let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
            let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
            shape = shape.rounded_rect_corners([x, y, w, sub_h], radii, up.stroke.alpha(0.82 * op));

            let tip = if props.series.len() > 1 {
                format!("{cat} · {}: {}", ser.name, with_unit(v, unit))
            } else {
                format!("{cat}: {}", with_unit(v, unit))
            };
            let k_owned = key.to_string();
            let cid = cat_id.clone();
            overlays.push(
                el().key(format!("{key}/hb/{ci}/{si}"))
                    .absolute(x, y)
                    .size(w.max(6.0), sub_h.max(6.0))
                    .cursor(Cursor::Pointer)
                    .help(tip)
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        toggle_unit(st, &k_owned, &cid);
                    }),
            );

            if show_values {
                let lbl_x = (x + w + 5.0).min(stage_w - 40.0);
                overlays.push(left_label_el(
                    format!("{key}/hbval/{ci}/{si}"),
                    lbl_x,
                    y + sub_h * 0.5,
                    38.0,
                    with_unit(v, unit),
                    axis_mono_style(),
                    pal.text_muted,
                ));
            }
        }
    }

    plot_stage(key, stage_w, stage_h, shape, overlays)
}

// ===========================================================================
// 2. LineChart (`line | area | slope | bump | step`)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LineChartProps {
    title: Option<String>,
    variant: Option<String>,
    #[serde(alias = "x")]
    labels: Vec<String>,
    series: Vec<LineSeries>,
    x_label: Option<String>,
    y_label: Option<String>,
    unit: Option<String>,
    area: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LineSeries {
    name: String,
    values: Vec<f64>,
    state: Option<String>,
}

fn render_line_chart(
    s: &State,
    cx: &mut Cx<State>,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: LineChartProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.labels.is_empty() || props.series.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No line chart data", pal);
    }

    let variant = match props.variant.as_deref() {
        Some("area") => "area",
        Some("slope") => "slope",
        Some("bump") => "bump",
        Some("step") => "step",
        Some("line") => "line",
        _ if props.area == Some(true) => "area",
        _ => "line",
    };

    let legend_items: Vec<LegendItem> = props
        .series
        .iter()
        .enumerate()
        .map(|(i, ser)| LegendItem {
            name: ser.name.clone(),
            color: pal.series_color(i),
        })
        .collect();
    let visible: Vec<(usize, &LineSeries)> = props
        .series
        .iter()
        .enumerate()
        .filter(|(_, ser)| !is_series_hidden(s, key, &ser.name))
        .collect();
    let legend = (props.series.len() > 1 && !matches!(variant, "slope" | "bump"))
        .then(|| legend_bar(s, key, &legend_items, pal));

    if visible.is_empty() {
        return chart_container(
            key,
            props.title.as_deref(),
            empty_diagram(key, None, "All series hidden — click a legend item to restore", pal),
            legend,
            pal,
        );
    }

    // Fast path using `rune_kit::LineChart` styled with `kit(cx)` and `chart_palette(t)` for
    // standard multi-series `line` charts without custom axis titles or state overrides.
    let no_custom_states = visible
        .iter()
        .all(|(_, ser)| UnitState::parse(ser.state.as_deref()) == UnitState::Default);
    if variant == "line"
        && props.labels.len() >= 2
        && props.x_label.is_none()
        && props.y_label.is_none()
        && no_custom_states
        && selected_unit(s, key).is_none()
    {
        let mut all_vals = Vec::new();
        for (_, ser) in &visible {
            for &v in &ser.values {
                if v.is_finite() {
                    all_vals.push(v);
                }
            }
        }
        let (lo, hi) = extent(&all_vals);
        let (d0, d1) = nice_domain(lo, hi, false, 5);
        let unit_owned = props.unit.clone();
        let k = kit(cx);

        let mut lc = rune_kit::LineChart::new(format!("{key}/kit-line"))
            .labels(props.labels.iter().map(|lbl| truncate_chars(lbl, 16)))
            .max_x_labels(8)
            .range(d0 as f32, d1 as f32)
            .height(210.0)
            .line_width(2.0)
            .format(move |v| with_unit(v as f64, unit_owned.as_deref()));

        if let Some(lbl) = props.title.as_deref().filter(|t| !t.trim().is_empty()) {
            lc = lc.label(lbl);
        }
        for &(si, ser) in &visible {
            let vals: Vec<f32> = (0..props.labels.len())
                .map(|i| ser.values.get(i).copied().unwrap_or(0.0) as f32)
                .collect();
            lc = lc.series_colored(ser.name.clone(), vals, pal.series_color(si));
        }

        let live = chart_readout_live(key);
        let live_leave = live.clone();
        let readout_h = k.text_size(16.0);
        let readout_font = k.ty.small.lh(readout_h);
        let has_kit_header = visible.len() > 1;
        let top_inset = if has_kit_header { readout_h + 6.0 } else { 0.0 };

        let mut overlay = row()
            .key(format!("{key}/hover-bands"))
            .pin(Some(36.0), Some(top_inset), Some(0.0), Some(22.0))
            .on_hover_change(move |_st: &mut State, inside: bool, tx: &mut Tx| {
                tx.live_only();
                if !inside {
                    live_leave.set_instant("");
                }
            });
        for (i, lbl) in props.labels.iter().enumerate() {
            let mut readout = truncate_chars(lbl, 16);
            readout.push_str("  ");
            for (vi, &(_, ser)) in visible.iter().enumerate() {
                if vi > 0 {
                    readout.push_str(" · ");
                }
                if visible.len() > 1 {
                    readout.push_str(&ser.name);
                    readout.push(' ');
                }
                let v = ser.values.get(i).copied().unwrap_or(f64::NAN);
                if v.is_finite() {
                    readout.push_str(&with_unit(v, props.unit.as_deref()));
                } else {
                    readout.push('–');
                }
            }
            let live_i = live.clone();
            overlay = overlay.child(
                el().key(format!("{key}/hover-band-{i}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .h_full()
                    .radius(3.0)
                    .hover_fill(pal.accent.alpha(0.07))
                    .on_hover_change(move |_st: &mut State, inside: bool, tx: &mut Tx| {
                        tx.live_only();
                        if inside {
                            live_i.set_instant(readout.as_str());
                        }
                    }),
            );
        }

        let body = if has_kit_header {
            let readout_overlay = row()
                .key(format!("{key}/readout"))
                .pin(None, Some(0.0), Some(0.0), None)
                .h(readout_h)
                .center_y()
                .child(
                    text("")
                        .w(260.0)
                        .h(readout_h)
                        .font(readout_font)
                        .color(pal.text_muted)
                        .align(Align::End)
                        .truncate()
                        .live_text(&live),
                );
            col()
                .w_full()
                .min_w(0.0)
                .child(lc.build(&k))
                .child(overlay)
                .child(readout_overlay)
        } else {
            let readout_row = row()
                .key(format!("{key}/readout"))
                .w_full()
                .min_w(0.0)
                .h(readout_h)
                .center_y()
                .child(
                    text("")
                        .w_full()
                        .min_w(0.0)
                        .h(readout_h)
                        .font(readout_font)
                        .color(pal.text_muted)
                        .truncate()
                        .live_text(&live),
                );
            let plot_wrap = col().w_full().min_w(0.0).child(lc.build(&k)).child(overlay);
            col()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(readout_row)
                .child(plot_wrap)
        };
        return chart_container(key, None, body, legend, pal);
    }

    // Full vector canvas renderer for `area`, `step`, `slope`, `bump`, custom states, and
    // interactive series selection.
    let sel = selected_unit(s, key);
    let unit = props.unit.as_deref();
    let n_x = props.labels.len();

    let mut all_vals = Vec::new();
    for (_, ser) in &visible {
        for xi in 0..n_x {
            if let Some(&v) = ser.values.get(xi) {
                if v.is_finite() {
                    all_vals.push(v);
                }
            }
        }
    }
    let (raw_lo, raw_hi) = extent(&all_vals);
    let (d0, d1) = if variant == "bump" {
        (1.0, (visible.len().max(2)) as f64)
    } else {
        nice_domain(raw_lo, raw_hi, variant == "area", 5)
    };
    let y_ticks = if variant == "bump" {
        (1..=visible.len().max(1)).map(|r| r as f64).collect()
    } else {
        ticks(d0, d1, 5)
    };

    let right_label_w = if matches!(variant, "slope" | "bump") {
        visible
            .iter()
            .map(|(_, ser)| measure_px(&ser.name, AXIS_FONT_SIZE) + 18.0)
            .fold(64.0_f32, f32::max)
            .min(136.0)
    } else {
        16.0
    };
    let left_pad = if variant == "slope" {
        54.0
    } else if variant == "bump" {
        40.0
    } else {
        let mw = y_ticks
            .iter()
            .map(|&v| measure_px(&with_unit(v, unit), AXIS_FONT_SIZE))
            .fold(32.0_f32, f32::max);
        (mw + 18.0 + if props.y_label.is_some() { 18.0 } else { 0.0 }).clamp(52.0, 120.0)
    };

    let plot_w = ((n_x as f32) * 56.0).clamp(440.0, 880.0);
    let slot_w = if n_x > 1 {
        plot_w / ((n_x - 1) as f32)
    } else {
        plot_w
    };
    let bottom_layout = layout_bottom_labels(&props.labels, slot_w.min(120.0));
    let x_origin = left_pad + bottom_layout.left_overflow.min(44.0);
    let top_pad = 18.0_f32;
    let bottom_pad = bottom_layout.height + if props.x_label.is_some() { 22.0 } else { 8.0 };
    let plot_h = 220.0_f32;
    let stage_w = x_origin + plot_w + right_label_w;
    let stage_h = top_pad + plot_h + bottom_pad;

    let plot = Rect {
        x: x_origin,
        y: top_pad,
        w: plot_w,
        h: plot_h,
    };

    // Bump charts invert Y so rank #1 is at top.
    let y_scale = if variant == "bump" {
        LinearScale::new(d0, d1, plot.y + 8.0, plot.bottom() - 8.0)
    } else {
        LinearScale::new(d0, d1, plot.bottom(), plot.y)
    };
    let x_at = |i: usize| -> f32 {
        if n_x <= 1 {
            plot.x + plot.w * 0.5
        } else {
            plot.x + (i as f32) * (plot.w / ((n_x - 1) as f32))
        }
    };

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    if variant != "slope" {
        let tick_ys: Vec<f32> = y_ticks.iter().map(|&v| y_scale.map(v)).collect();
        shape = add_horizontal_grid(shape, plot, &tick_ys, pal.border);
        shape = add_axes_frame(shape, plot, pal.border);
        if variant == "bump" {
            for (i, &r) in y_ticks.iter().enumerate() {
                overlays.push(right_label_el(
                    format!("{key}/rank/{i}"),
                    plot.x - 6.0,
                    y_scale.map(r),
                    30.0,
                    format!("#{}", r as i64),
                    axis_mono_style(),
                    pal.text_muted,
                ));
            }
        } else {
            overlays.extend(left_numeric_tick_els(key, plot, &y_ticks, y_scale, unit, pal));
        }
    } else {
        // Slope vertical guides at each x column.
        for xi in 0..n_x {
            let x = x_at(xi);
            shape = shape.line(
                [x, plot.y],
                [x, plot.bottom()],
                1.0,
                LineCap::Butt,
                pal.border.alpha(0.6),
            );
        }
    }

    // Bottom X category labels.
    let pseudo_band = BandScale::new(n_x, plot.x - slot_w * 0.5, plot.right() + slot_w * 0.5, 0.0, 0.0);
    overlays.extend(bottom_category_axis_els(
        key,
        plot,
        &props.labels,
        pseudo_band,
        &bottom_layout,
        pal,
    ));

    if let Some(xl) = props.x_label.as_deref() {
        overlays.push(x_axis_title_el(key, plot, stage_h, xl, pal));
    }
    if let Some(yl) = props.y_label.as_deref() {
        overlays.push(y_axis_title_el(key, plot, yl, pal));
    }

    let show_markers = n_x <= 24;
    let baseline_y = y_scale.map(0.0_f64.clamp(d0, d1));

    for &(si, ser) in &visible {
        let ser_id = format!("ser:{si}");
        let dimmed = sel.is_some() && sel != Some(ser_id.as_str());
        let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
        let op = if dimmed { up.opacity * 0.25 } else { up.opacity };
        let stroke_w = if sel == Some(ser_id.as_str()) { 2.75 } else { 2.0 };

        let pts: Vec<(usize, f64, [f32; 2])> = (0..n_x)
            .filter_map(|xi| {
                let v = ser.values.get(xi).copied()?;
                if !v.is_finite() {
                    return None;
                }
                Some((xi, v, [x_at(xi), y_scale.map(v)]))
            })
            .collect();

        if pts.len() >= 2 {
            let mut path = Path::new().move_to(pts[0].2);
            match variant {
                "step" => {
                    for w in pts.windows(2) {
                        let [_, y0] = w[0].2;
                        let [x1, y1] = w[1].2;
                        path = path.line_to([x1, y0]).line_to([x1, y1]);
                    }
                }
                "bump" => {
                    for w in pts.windows(2) {
                        let [x0, y0] = w[0].2;
                        let [x1, y1] = w[1].2;
                        let mx = (x0 + x1) * 0.5;
                        path = path.cubic_to([mx, y0], [mx, y1], [x1, y1]);
                    }
                }
                _ => {
                    for p in &pts[1..] {
                        path = path.line_to(p.2);
                    }
                }
            }

            if variant == "area" {
                let mut area_path = path.clone();
                let last = pts[pts.len() - 1].2;
                let first = pts[0].2;
                area_path = area_path
                    .line_to([last[0], baseline_y])
                    .line_to([first[0], baseline_y])
                    .close();
                shape = shape.fill_path(&area_path, up.stroke.alpha(0.16 * op));
            }

            shape = shape.stroke_path(&path, stroke_w, LineCap::Round, up.stroke.alpha(op));
        }

        // End labels for `slope` and `bump`.
        if let Some(&(_, last_v, [lx, ly])) = pts.last() {
            if variant == "bump" {
                overlays.push(left_label_el(
                    format!("{key}/bendlbl/{si}"),
                    lx + 8.0,
                    ly,
                    right_label_w - 10.0,
                    ser.name.clone(),
                    axis_style(),
                    up.stroke.alpha(op),
                ));
            } else if variant == "slope" {
                overlays.push(left_label_el(
                    format!("{key}/sendlbl/{si}"),
                    lx + 8.0,
                    ly,
                    right_label_w - 10.0,
                    format!("{} {}", with_unit(last_v, unit), ser.name),
                    axis_style(),
                    up.stroke.alpha(op),
                ));
                if let Some(&(_, first_v, [fx, fy])) = pts.first() {
                    overlays.push(right_label_el(
                        format!("{key}/sstartlbl/{si}"),
                        fx - 8.0,
                        fy,
                        left_pad - 10.0,
                        with_unit(first_v, unit),
                        axis_mono_style(),
                        up.stroke.alpha(op),
                    ));
                }
            }
        }

        // Point markers + hover tooltips.
        for &(xi, v, [px, py]) in &pts {
            if show_markers {
                let r = if variant == "bump" { 4.5 } else { 3.5 };
                let dot = circle_path(px, py, r);
                shape = shape
                    .fill_path(&dot, up.stroke.alpha(op))
                    .stroke_path(&dot, 1.25, LineCap::Round, pal.card);
            }
            let x_lbl = props.labels.get(xi).map(String::as_str).unwrap_or("");
            let formatted = if variant == "bump" {
                format!("#{}", v as i64)
            } else {
                with_unit(v, unit)
            };
            let tip = format!("{} · {x_lbl}: {formatted}", ser.name);
            let k_owned = key.to_string();
            let sid = ser_id.clone();
            overlays.push(
                el().key(format!("{key}/pt/{si}/{xi}"))
                    .absolute(px - 7.0, py - 7.0)
                    .size(14.0, 14.0)
                    .radius(7.0)
                    .cursor(Cursor::Pointer)
                    .help(tip)
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        toggle_unit(st, &k_owned, &sid);
                    }),
            );
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, legend, pal)
}

// ===========================================================================
// 3. ScatterChart (`scatter | bubble | beeswarm`)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ScatterProps {
    title: Option<String>,
    variant: Option<String>,
    points: Vec<ScatterPoint>,
    groups: Vec<ScatterGroup>,
    x_label: Option<String>,
    y_label: Option<String>,
    x_unit: Option<String>,
    y_unit: Option<String>,
    size_unit: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ScatterGroup {
    id: String,
    label: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ScatterPoint {
    id: Option<String>,
    label: Option<String>,
    x: f64,
    y: Option<f64>,
    size: Option<f64>,
    group: Option<String>,
    state: Option<String>,
}

fn render_scatter_chart(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: ScatterProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.points.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No scatter data", pal);
    }

    let variant = match props.variant.as_deref() {
        Some("bubble") => "bubble",
        Some("beeswarm") => "beeswarm",
        _ => {
            if props.points.iter().any(|p| p.size.is_some()) {
                "bubble"
            } else {
                "scatter"
            }
        }
    };

    // Stable group order: honor declared `props.groups` first, then any extra point groups.
    let mut group_labels: Vec<String> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    for g in &props.groups {
        if !g.id.is_empty() && !group_idx.contains_key(&g.id) {
            let idx = group_labels.len();
            let lbl = if g.label.trim().is_empty() {
                g.id.clone()
            } else {
                g.label.clone()
            };
            group_labels.push(lbl);
            group_idx.insert(g.id.clone(), idx);
        }
    }
    for p in &props.points {
        if let Some(g) = p.group.as_deref().filter(|g| !g.is_empty()) {
            if !group_idx.contains_key(g) {
                let idx = group_labels.len();
                group_labels.push(g.to_string());
                group_idx.insert(g.to_string(), idx);
            }
        }
    }

    let legend_items: Vec<LegendItem> = group_labels
        .iter()
        .enumerate()
        .map(|(i, lbl)| LegendItem {
            name: lbl.clone(),
            color: pal.series_color(i),
        })
        .collect();
    let legend = (group_labels.len() > 1).then(|| legend_bar(s, key, &legend_items, pal));

    let visible: Vec<(usize, &ScatterPoint)> = props
        .points
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.x.is_finite()
                && p.group
                    .as_deref()
                    .and_then(|g| group_idx.get(g).copied())
                    .map(|idx| !is_series_hidden(s, key, &group_labels[idx]))
                    .unwrap_or(true)
        })
        .collect();

    if visible.is_empty() {
        return chart_container(
            key,
            props.title.as_deref(),
            empty_diagram(key, None, "All groups hidden — click a legend item to restore", pal),
            legend,
            pal,
        );
    }

    let sel = selected_unit(s, key);
    let x_vals: Vec<f64> = visible.iter().map(|(_, p)| p.x).collect();
    let (rx0, rx1) = extent(&x_vals);
    let (dx0, dx1) = nice_domain(rx0, rx1, false, 5);
    let x_ticks = ticks(dx0, dx1, 5);

    let max_size = visible
        .iter()
        .filter_map(|(_, p)| p.size.filter(|v| v.is_finite() && *v > 0.0))
        .fold(0.0_f64, f64::max);

    let radius_of = |p: &ScatterPoint| -> f32 {
        if variant == "bubble" && max_size > 0.0 {
            let sz = p.size.unwrap_or(0.0).max(0.0);
            let t = (sz / max_size).sqrt() as f32;
            (5.0 + t * 13.0).clamp(5.0, 18.0)
        } else if variant == "beeswarm" {
            5.0
        } else {
            4.5
        }
    };

    let stage_w = 560.0_f32;
    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    if variant == "beeswarm" {
        let left_pad = 24.0_f32;
        let right_pad = 24.0_f32;
        let top_pad = 16.0_f32;
        let bottom_pad = 30.0_f32 + if props.x_label.is_some() { 18.0 } else { 0.0 };
        let plot_h = 160.0_f32;
        let stage_h = top_pad + plot_h + bottom_pad;
        let plot = Rect {
            x: left_pad,
            y: top_pad,
            w: stage_w - left_pad - right_pad,
            h: plot_h,
        };
        let x_scale = LinearScale::new(dx0, dx1, plot.x + 12.0, plot.right() - 12.0);
        let cy = plot.y + plot.h * 0.5;

        let tick_xs: Vec<f32> = x_ticks.iter().map(|&v| x_scale.map(v)).collect();
        shape = add_vertical_grid(shape, plot, &tick_xs, pal.border);
        shape = shape.line(
            [plot.x, cy],
            [plot.right(), cy],
            1.0,
            LineCap::Butt,
            pal.border.alpha(0.75),
        );
        shape = shape.line(
            [plot.x, plot.bottom()],
            [plot.right(), plot.bottom()],
            1.0,
            LineCap::Butt,
            pal.border,
        );

        overlays.extend(bottom_numeric_tick_els(
            key,
            plot,
            &x_ticks,
            x_scale,
            props.x_unit.as_deref(),
            pal,
        ));
        if let Some(xl) = props.x_label.as_deref() {
            overlays.push(x_axis_title_el(key, plot, stage_h, xl, pal));
        }

        // Deterministic 1D beeswarm dodge sweep matching React `beeswarm`.
        let mut sorted: Vec<(usize, &ScatterPoint, f32, f32)> = visible
            .iter()
            .map(|&(idx, p)| (idx, p, x_scale.map(p.x), radius_of(p)))
            .collect();
        sorted.sort_by(|a, b| a.2.total_cmp(&b.2));

        let mut placed: Vec<(f32, f32, f32)> = Vec::with_capacity(sorted.len());
        let mut coords: Vec<(usize, &ScatterPoint, f32, f32, f32)> = Vec::with_capacity(sorted.len());

        for (idx, p, px, r) in sorted {
            let mut best_y = cy;
            let mut found = false;
            let overlaps = |cand_y: f32, placed: &[(f32, f32, f32)]| -> bool {
                placed.iter().any(|&(ox, oy, or)| {
                    let dx = px - ox;
                    let dy = cand_y - oy;
                    let min_d = r + or + 2.0;
                    dx * dx + dy * dy < min_d * min_d
                })
            };
            if !overlaps(cy, &placed) {
                found = true;
            } else {
                for step in 1..40 {
                    let d = (step as f32) * 3.0;
                    for sign in [-1.0_f32, 1.0_f32] {
                        let cand = cy + sign * d;
                        if cand >= plot.y + r && cand <= plot.bottom() - r && !overlaps(cand, &placed)
                        {
                            best_y = cand;
                            found = true;
                            break;
                        }
                    }
                    if found {
                        break;
                    }
                }
            }
            best_y = best_y.clamp(plot.y + r, plot.bottom() - r);
            placed.push((px, best_y, r));
            coords.push((idx, p, px, best_y, r));
        }

        let show_labels = coords.len() <= 20;
        for (idx, p, px, py, r) in coords {
            let pid = p.id.clone().unwrap_or_else(|| format!("pt:{idx}"));
            let gi = p
                .group
                .as_deref()
                .and_then(|g| group_idx.get(g).copied())
                .unwrap_or(0);
            let up = paint_of(pal, UnitState::parse(p.state.as_deref()), gi);
            let dimmed = sel.is_some() && sel != Some(pid.as_str());
            let op = if dimmed { up.opacity * 0.25 } else { up.opacity };

            let dot = circle_path(px, py, r);
            shape = shape
                .fill_path(&dot, up.stroke.alpha(0.75 * op))
                .stroke_path(&dot, 1.25, LineCap::Round, up.stroke.alpha(op));

            let name = p.label.as_deref().unwrap_or(pid.as_str());
            let tip = format!("{name}: {}", with_unit(p.x, props.x_unit.as_deref()));
            let k_owned = key.to_string();
            let pid_c = pid.clone();
            overlays.push(
                el().key(format!("{key}/bs/{idx}"))
                    .absolute(px - r - 2.0, py - r - 2.0)
                    .size((r + 2.0) * 2.0, (r + 2.0) * 2.0)
                    .radius(r + 2.0)
                    .cursor(Cursor::Pointer)
                    .help(tip)
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        toggle_unit(st, &k_owned, &pid_c);
                    }),
            );

            if (show_labels || sel == Some(pid.as_str())) && p.label.is_some() {
                if let Some(lbl) = p.label.as_deref() {
                    overlays.push(center_label_el(
                        format!("{key}/bslbl/{idx}"),
                        px,
                        (py - r - AXIS_LH - 1.0).max(2.0),
                        84.0,
                        truncate_chars(lbl, 14),
                        axis_style(),
                        pal.text_muted.alpha(op),
                    ));
                }
            }
        }

        let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
        return chart_container(key, props.title.as_deref(), stage, legend, pal);
    }

    // Standard 2D scatter / bubble plot.
    let y_vals: Vec<f64> = visible.iter().map(|(_, p)| p.y.unwrap_or(0.0)).collect();
    let (ry0, ry1) = extent(&y_vals);
    let (dy0, dy1) = nice_domain(ry0, ry1, false, 5);
    let y_ticks = ticks(dy0, dy1, 5);

    let max_ytick_w = y_ticks
        .iter()
        .map(|&v| measure_px(&with_unit(v, props.y_unit.as_deref()), AXIS_FONT_SIZE))
        .fold(32.0_f32, f32::max);
    let left_pad = (max_ytick_w + 18.0 + if props.y_label.is_some() { 18.0 } else { 0.0 }).clamp(52.0, 120.0);
    let right_pad = if variant == "bubble" && max_size > 0.0 { 74.0 } else { 20.0 };
    let top_pad = 16.0_f32;
    let bottom_pad = 30.0_f32 + if props.x_label.is_some() { 18.0 } else { 0.0 };
    let plot_h = 240.0_f32;
    let plot_w = (stage_w - left_pad - right_pad).max(220.0);
    let stage_h = top_pad + plot_h + bottom_pad;

    let plot = Rect {
        x: left_pad,
        y: top_pad,
        w: plot_w,
        h: plot_h,
    };
    let x_scale = LinearScale::new(dx0, dx1, plot.x + 12.0, plot.right() - 12.0);
    let y_scale = LinearScale::new(dy0, dy1, plot.bottom() - 12.0, plot.y + 12.0);

    let tick_xs: Vec<f32> = x_ticks.iter().map(|&v| x_scale.map(v)).collect();
    let tick_ys: Vec<f32> = y_ticks.iter().map(|&v| y_scale.map(v)).collect();
    shape = add_horizontal_grid(shape, plot, &tick_ys, pal.border);
    shape = add_vertical_grid(shape, plot, &tick_xs, pal.border);
    shape = add_axes_frame(shape, plot, pal.border);

    overlays.extend(left_numeric_tick_els(
        key,
        plot,
        &y_ticks,
        y_scale,
        props.y_unit.as_deref(),
        pal,
    ));
    overlays.extend(bottom_numeric_tick_els(
        key,
        plot,
        &x_ticks,
        x_scale,
        props.x_unit.as_deref(),
        pal,
    ));
    if let Some(xl) = props.x_label.as_deref() {
        overlays.push(x_axis_title_el(key, plot, stage_h, xl, pal));
    }
    if let Some(yl) = props.y_label.as_deref() {
        overlays.push(y_axis_title_el(key, plot, yl, pal));
    }

    // Concentric dashed bubble size legend at top-right when `variant == "bubble"`.
    if variant == "bubble" && max_size > 0.0 {
        let lx = plot.right() + 36.0;
        let base_y = plot.y + 44.0;
        let r_big = 18.0_f32;
        let r_mid = 5.0 + (0.5_f32).sqrt() * 13.0;
        let dash = dashed_style(2.5, 2.0);
        let c_big = circle_path(lx, base_y - r_big, r_big);
        let c_mid = circle_path(lx, base_y - r_mid, r_mid);
        shape = shape
            .stroke_path_styled(&c_big, 1.0, &dash, pal.text_muted.alpha(0.65))
            .stroke_path_styled(&c_mid, 1.0, &dash, pal.text_muted.alpha(0.65));
        overlays.push(center_label_el(
            format!("{key}/szmax"),
            lx,
            base_y + 4.0,
            64.0,
            with_unit(max_size, props.size_unit.as_deref()),
            axis_mono_style(),
            pal.text_muted,
        ));
        overlays.push(center_label_el(
            format!("{key}/szmid"),
            lx,
            base_y + 4.0 + AXIS_LH,
            64.0,
            format!("½ {}", with_unit(max_size * 0.5, props.size_unit.as_deref())),
            axis_mono_style(),
            pal.text_faint,
        ));
    }

    let show_labels = visible.len() <= 20;
    for &(idx, p) in &visible {
        let py_val = p.y.unwrap_or(0.0);
        let px = x_scale.map(p.x);
        let py = y_scale.map(py_val);
        let r = radius_of(p);
        let pid = p.id.clone().unwrap_or_else(|| format!("pt:{idx}"));
        let gi = p
            .group
            .as_deref()
            .and_then(|g| group_idx.get(g).copied())
            .unwrap_or(0);
        let up = paint_of(pal, UnitState::parse(p.state.as_deref()), gi);
        let dimmed = sel.is_some() && sel != Some(pid.as_str());
        let op = if dimmed { up.opacity * 0.22 } else { up.opacity };

        let dot = circle_path(px, py, r);
        let fill_alpha = if variant == "bubble" { 0.34 } else { 0.72 };
        shape = shape
            .fill_path(&dot, up.stroke.alpha(fill_alpha * op))
            .stroke_path(&dot, 1.5, LineCap::Round, up.stroke.alpha(op));

        let name = p.label.as_deref().unwrap_or(pid.as_str());
        let mut tip = format!(
            "{name} ({}, {})",
            with_unit(p.x, props.x_unit.as_deref()),
            with_unit(py_val, props.y_unit.as_deref()),
        );
        if let Some(sz) = p.size {
            tip.push_str(&format!(" · {}", with_unit(sz, props.size_unit.as_deref())));
        }
        let k_owned = key.to_string();
        let pid_c = pid.clone();
        overlays.push(
            el().key(format!("{key}/sc/{idx}"))
                .absolute(px - r - 2.0, py - r - 2.0)
                .size((r + 2.0) * 2.0, (r + 2.0) * 2.0)
                .radius(r + 2.0)
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &pid_c);
                }),
        );

        if (show_labels || sel == Some(pid.as_str())) && p.label.is_some() {
            if let Some(lbl) = p.label.as_deref() {
                let place_left = px > plot.x + plot.w * 0.72;
                if place_left {
                    overlays.push(right_label_el(
                        format!("{key}/sclbl/{idx}"),
                        px - r - 4.0,
                        py,
                        92.0,
                        truncate_chars(lbl, 16),
                        axis_style(),
                        pal.text_muted.alpha(op),
                    ));
                } else {
                    overlays.push(left_label_el(
                        format!("{key}/sclbl/{idx}"),
                        px + r + 4.0,
                        py,
                        (plot.right() - (px + r + 4.0)).clamp(36.0, 100.0),
                        truncate_chars(lbl, 16),
                        axis_style(),
                        pal.text_muted.alpha(op),
                    ));
                }
            }
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, legend, pal)
}

// ===========================================================================
// 4. RadarChart (`radar | polar`)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RadarProps {
    title: Option<String>,
    variant: Option<String>,
    axes: Vec<String>,
    series: Vec<RadarSeries>,
    max: Option<f64>,
    unit: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RadarSeries {
    name: String,
    values: Vec<f64>,
    state: Option<String>,
}

fn render_radar_chart(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: RadarProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.axes.len() < 3 || props.series.is_empty() {
        return empty_diagram(
            key,
            props.title.as_deref(),
            "Radar chart requires at least 3 axes and 1 series",
            pal,
        );
    }

    let variant = if props.variant.as_deref() == Some("polar") {
        "polar"
    } else {
        "radar"
    };

    let legend_items: Vec<LegendItem> = props
        .series
        .iter()
        .enumerate()
        .map(|(i, ser)| LegendItem {
            name: ser.name.clone(),
            color: pal.series_color(i),
        })
        .collect();
    let visible: Vec<(usize, &RadarSeries)> = props
        .series
        .iter()
        .enumerate()
        .filter(|(_, ser)| !is_series_hidden(s, key, &ser.name))
        .collect();
    let legend = (props.series.len() > 1).then(|| legend_bar(s, key, &legend_items, pal));

    if visible.is_empty() {
        return chart_container(
            key,
            props.title.as_deref(),
            empty_diagram(key, None, "All series hidden — click a legend item to restore", pal),
            legend,
            pal,
        );
    }

    let n = props.axes.len();
    let max_data = visible
        .iter()
        .flat_map(|(_, ser)| ser.values.iter().copied())
        .filter(|v| v.is_finite())
        .fold(0.0_f64, f64::max);
    let max_val = props
        .max
        .filter(|m| m.is_finite() && *m > 0.0)
        .unwrap_or_else(|| nice_domain(0.0, max_data.max(1.0), true, 4).1);

    let stage_w = 460.0_f32;
    let stage_h = 320.0_f32;
    let cx = stage_w * 0.5;
    let cy = stage_h * 0.5;
    let radius = 108.0_f32;
    let angle_of = |i: usize| -> f32 { -PI * 0.5 + (i as f32) * (2.0 * PI / (n as f32)) };
    let sel = selected_unit(s, key);
    let unit = props.unit.as_deref();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // 4 concentric polygonal rings (inner 0.4 alpha, outer 1.0).
    for ring in 1..=4 {
        let frac = (ring as f32) / 4.0;
        let rr = radius * frac;
        let alpha = if ring == 4 { 0.9 } else { 0.4 };
        if variant == "polar" {
            let c = circle_path(cx, cy, rr);
            shape = shape.stroke_path(&c, 1.0, LineCap::Butt, pal.border.alpha(alpha));
        } else {
            let pts: Vec<[f32; 2]> = (0..n)
                .map(|i| {
                    let a = angle_of(i);
                    [cx + rr * a.cos(), cy + rr * a.sin()]
                })
                .collect();
            shape = shape.stroke_with(pts, true, 1.0, LineCap::Butt, pal.border.alpha(alpha));
        }
    }

    // Spokes and axis labels.
    for (i, ax) in props.axes.iter().enumerate() {
        let a = angle_of(i);
        let ex = cx + radius * a.cos();
        let ey = cy + radius * a.sin();
        shape = shape.line([cx, cy], [ex, ey], 1.0, LineCap::Butt, pal.border.alpha(0.55));

        let lr = radius + 16.0;
        let lx = cx + lr * a.cos();
        let ly = cy + lr * a.sin();
        let cos_a = a.cos();
        let text_lbl = truncate_chars(ax, 18);
        if cos_a.abs() < 0.25 {
            overlays.push(center_label_el(
                format!("{key}/rax/{i}"),
                lx,
                (ly - AXIS_LH * 0.5).clamp(2.0, stage_h - AXIS_LH - 2.0),
                110.0,
                text_lbl,
                axis_style(),
                pal.text_muted,
            ));
        } else if cos_a > 0.0 {
            overlays.push(left_label_el(
                format!("{key}/rax/{i}"),
                lx,
                ly.clamp(AXIS_LH, stage_h - AXIS_LH),
                (stage_w - lx - 4.0).clamp(40.0, 110.0),
                text_lbl,
                axis_style(),
                pal.text_muted,
            ));
        } else {
            overlays.push(right_label_el(
                format!("{key}/rax/{i}"),
                lx,
                ly.clamp(AXIS_LH, stage_h - AXIS_LH),
                (lx - 4.0).clamp(40.0, 110.0),
                text_lbl,
                axis_style(),
                pal.text_muted,
            ));
        }
    }

    // Max scale tick at top spoke.
    overlays.push(left_label_el(
        format!("{key}/rmax"),
        cx + 5.0,
        cy - radius + 7.0,
        56.0,
        with_unit(max_val, unit),
        axis_mono_style(),
        pal.text_faint,
    ));

    // Series geometry.
    if variant == "polar" {
        let step_rad = 2.0 * PI / (n as f32);
        for &(si, ser) in &visible {
            let ser_id = format!("ser:{si}");
            let dimmed = sel.is_some() && sel != Some(ser_id.as_str());
            let base_up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);

            for i in 0..n {
                let v = ser.values.get(i).copied().unwrap_or(0.0).max(0.0);
                let frac = (v / max_val).clamp(0.0, 1.0) as f32;
                let rr = (radius * frac).max(2.0);
                let a0 = angle_of(i) - step_rad * 0.5;
                let a1 = a0 + step_rad;
                let col_c = if visible.len() == 1 {
                    pal.series_color(i)
                } else {
                    base_up.stroke
                };
                let op = if dimmed { 0.22 } else { 1.0 };
                let sec = sector_path(cx, cy, rr, a0, a1);
                shape = shape
                    .fill_path(&sec, col_c.alpha(0.30 * op))
                    .stroke_path(&sec, 1.5, LineCap::Round, col_c.alpha(op));

                let am = angle_of(i);
                let hx = cx + (rr * 0.65) * am.cos();
                let hy = cy + (rr * 0.65) * am.sin();
                let tip = format!("{} · {}: {}", ser.name, props.axes[i], with_unit(v, unit));
                let k_owned = key.to_string();
                let sid = ser_id.clone();
                overlays.push(
                    el().key(format!("{key}/pol/{si}/{i}"))
                        .absolute(hx - 10.0, hy - 10.0)
                        .size(20.0, 20.0)
                        .radius(10.0)
                        .cursor(Cursor::Pointer)
                        .help(tip)
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            toggle_unit(st, &k_owned, &sid);
                        }),
                );
            }
        }
    } else {
        for &(si, ser) in &visible {
            let ser_id = format!("ser:{si}");
            let dimmed = sel.is_some() && sel != Some(ser_id.as_str());
            let up = paint_of(pal, UnitState::parse(ser.state.as_deref()), si);
            let op = if dimmed { up.opacity * 0.22 } else { up.opacity };
            let stroke_w = if sel == Some(ser_id.as_str()) { 2.5 } else { 2.0 };

            let pts: Vec<[f32; 2]> = (0..n)
                .map(|i| {
                    let v = ser.values.get(i).copied().unwrap_or(0.0).max(0.0);
                    let frac = (v / max_val).clamp(0.0, 1.0) as f32;
                    let a = angle_of(i);
                    [cx + radius * frac * a.cos(), cy + radius * frac * a.sin()]
                })
                .collect();

            let poly = Path::new().polygon(pts.clone()).close();
            shape = shape
                .fill_path(&poly, up.stroke.alpha(0.14 * op))
                .stroke_path(&poly, stroke_w, LineCap::Round, up.stroke.alpha(op));

            for (i, &[px, py]) in pts.iter().enumerate() {
                let v = ser.values.get(i).copied().unwrap_or(0.0);
                let dot = circle_path(px, py, 3.5);
                shape = shape
                    .fill_path(&dot, up.stroke.alpha(op))
                    .stroke_path(&dot, 1.25, LineCap::Round, pal.card);

                let tip = format!("{} · {}: {}", ser.name, props.axes[i], with_unit(v, unit));
                let k_owned = key.to_string();
                let sid = ser_id.clone();
                overlays.push(
                    el().key(format!("{key}/rpt/{si}/{i}"))
                        .absolute(px - 7.0, py - 7.0)
                        .size(14.0, 14.0)
                        .radius(7.0)
                        .cursor(Cursor::Pointer)
                        .help(tip)
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            toggle_unit(st, &k_owned, &sid);
                        }),
                );
            }
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, legend, pal)
}

// ===========================================================================
// 5. Waterfall (`delta | total | subtotal` + dashed connectors)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WaterfallProps {
    title: Option<String>,
    steps: Vec<WaterfallStep>,
    unit: Option<String>,
    y_label: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WaterfallStep {
    id: Option<String>,
    label: String,
    value: Option<f64>,
    kind: Option<String>,
    state: Option<String>,
}

struct ComputedStep {
    id: String,
    label: String,
    is_total: bool,
    display_val: f64,
    from: f64,
    to: f64,
    state: UnitState,
}

fn render_waterfall(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: WaterfallProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.steps.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No waterfall steps", pal);
    }

    let mut running = 0.0_f64;
    let mut computed: Vec<ComputedStep> = Vec::with_capacity(props.steps.len());
    let mut bounds: Vec<f64> = vec![0.0];

    for (i, st) in props.steps.iter().enumerate() {
        let is_total = matches!(st.kind.as_deref(), Some("total" | "subtotal"));
        let id = st.id.clone().unwrap_or_else(|| format!("step:{i}"));
        let state = UnitState::parse(st.state.as_deref());
        if is_total {
            let val = st.value.filter(|v| v.is_finite()).unwrap_or(running);
            running = val;
            bounds.push(val);
            computed.push(ComputedStep {
                id,
                label: st.label.clone(),
                is_total: true,
                display_val: val,
                from: 0.0,
                to: val,
                state,
            });
        } else {
            let delta = st.value.filter(|v| v.is_finite()).unwrap_or(0.0);
            let from = running;
            running += delta;
            bounds.push(from);
            bounds.push(running);
            computed.push(ComputedStep {
                id,
                label: st.label.clone(),
                is_total: false,
                display_val: delta,
                from,
                to: running,
                state,
            });
        }
    }

    let (raw_lo, raw_hi) = extent(&bounds);
    let (d0, d1) = nice_domain(raw_lo, raw_hi, true, 5);
    let y_ticks = ticks(d0, d1, 5);
    let unit = props.unit.as_deref();
    let sel = selected_unit(s, key);

    let max_ytick_w = y_ticks
        .iter()
        .map(|&v| measure_px(&with_unit(v, unit), AXIS_FONT_SIZE))
        .fold(32.0_f32, f32::max);
    let left_pad = (max_ytick_w + 18.0 + if props.y_label.is_some() { 18.0 } else { 0.0 }).clamp(52.0, 120.0);
    let right_pad = 16.0_f32;
    let top_pad = 22.0_f32;

    let labels: Vec<String> = computed.iter().map(|c| c.label.clone()).collect();
    let n = computed.len();
    let plot_w = ((n as f32) * 58.0).clamp(460.0, 920.0);
    let prov_band = BandScale::new(n, 0.0, plot_w, 0.28, 0.14);
    let bottom_layout = layout_bottom_labels(&labels, prov_band.step);
    let x_origin = left_pad + bottom_layout.left_overflow.min(48.0);
    let bottom_pad = bottom_layout.height + 8.0;
    let plot_h = 220.0_f32;
    let stage_w = x_origin + plot_w + right_pad;
    let stage_h = top_pad + plot_h + bottom_pad;

    let plot = Rect {
        x: x_origin,
        y: top_pad,
        w: plot_w,
        h: plot_h,
    };
    let y_scale = LinearScale::new(d0, d1, plot.bottom(), plot.y);
    let band = BandScale::new(n, plot.x, plot.right(), 0.28, 0.14);
    let zero_y = y_scale.map(0.0).clamp(plot.y, plot.bottom());

    let mut shape = Shape::new();
    let tick_ys: Vec<f32> = y_ticks.iter().map(|&v| y_scale.map(v)).collect();
    shape = add_horizontal_grid(shape, plot, &tick_ys, pal.border);
    shape = add_axes_frame(shape, plot, pal.border);
    if d0 < 0.0 && d1 > 0.0 {
        shape = shape.line(
            [plot.x, zero_y],
            [plot.right(), zero_y],
            1.25,
            LineCap::Butt,
            pal.text_muted.alpha(0.6),
        );
    }

    let mut overlays: Vec<El> = Vec::new();
    overlays.extend(left_numeric_tick_els(key, plot, &y_ticks, y_scale, unit, pal));
    overlays.extend(bottom_category_axis_els(
        key,
        plot,
        &labels,
        band,
        &bottom_layout,
        pal,
    ));
    if let Some(yl) = props.y_label.as_deref() {
        overlays.push(y_axis_title_el(key, plot, yl, pal));
    }

    let bw = band.bandwidth.min(54.0);
    let bx_off = (band.bandwidth - bw) * 0.5;
    let show_values = n <= 12;
    let conn_style = dashed_style(3.0, 2.0);

    for (i, step) in computed.iter().enumerate() {
        let x = band.at(i) + bx_off;
        let y0 = y_scale.map(step.from);
        let y1 = y_scale.map(step.to);
        let y_top = y0.min(y1);
        let h = (y0 - y1).abs().max(2.0);
        let dimmed = sel.is_some() && sel != Some(step.id.as_str());

        // Base colour: total = foreground, positive delta = success, negative delta = danger.
        let default_base = if step.is_total {
            pal.text
        } else if step.display_val >= 0.0 {
            pal.success
        } else {
            pal.danger
        };
        let up = unit_paint(pal, step.state, default_base);
        let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
        let fill_alpha = if step.is_total { 0.22 } else { 0.28 };
        let stroke_w = if sel == Some(step.id.as_str()) {
            2.25
        } else {
            1.5
        };

        let rect_path = Path::new()
            .move_to([x, y_top])
            .line_to([x + bw, y_top])
            .line_to([x + bw, y_top + h])
            .line_to([x, y_top + h])
            .close();
        shape = shape
            .rounded_rect([x, y_top, bw, h], 2.5, up.stroke.alpha(fill_alpha * op))
            .stroke_path(&rect_path, stroke_w, LineCap::Butt, up.stroke.alpha(op));

        // Dashed connector to next bar.
        if i + 1 < n {
            let next_x = band.at(i + 1) + bx_off;
            let cy = y_scale.map(step.to);
            let conn = Path::new().move_to([x + bw, cy]).line_to([next_x, cy]);
            shape = shape.stroke_path_styled(&conn, 1.0, &conn_style, pal.text_faint.alpha(0.75));
        }

        let val_str = if step.is_total {
            with_unit(step.display_val, unit)
        } else {
            signed(step.display_val, unit)
        };
        let tip = if step.is_total {
            format!("{} (total): {val_str}", step.label)
        } else {
            format!(
                "{}: {val_str} (running {})",
                step.label,
                with_unit(step.to, unit)
            )
        };

        let k_owned = key.to_string();
        let sid = step.id.clone();
        overlays.push(
            el().key(format!("{key}/wf/{i}"))
                .absolute(x, y_top)
                .size(bw, h.max(8.0))
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &sid);
                }),
        );

        if show_values {
            let lbl_y = if step.to >= step.from {
                (y_top - AXIS_LH - 2.0).max(2.0)
            } else {
                (y_top + h + 2.0).min(plot.bottom() - AXIS_LH)
            };
            overlays.push(center_label_el(
                format!("{key}/wfval/{i}"),
                x + bw * 0.5,
                lbl_y,
                bw.max(46.0),
                val_str,
                axis_mono_style(),
                if step.is_total { pal.text } else { up.stroke }.alpha(op),
            ));
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}

// ===========================================================================
// 6. Funnel (`funnel | pyramid` + conversion percentages)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct FunnelProps {
    title: Option<String>,
    variant: Option<String>,
    stages: Vec<FunnelStage>,
    unit: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct FunnelStage {
    id: Option<String>,
    label: String,
    value: Option<f64>,
    note: Option<String>,
    state: Option<String>,
}

fn render_funnel(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: FunnelProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.stages.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No funnel stages", pal);
    }

    let pyramid = props.variant.as_deref() == Some("pyramid");
    let n = props.stages.len();
    let has_values = props
        .stages
        .iter()
        .any(|st| st.value.is_some_and(|v| v.is_finite() && v > 0.0));
    let max_val = props
        .stages
        .iter()
        .filter_map(|st| st.value.filter(|v| v.is_finite()))
        .map(f64::abs)
        .fold(0.0_f64, f64::max)
        .max(1.0);

    const ROW_H: f32 = 40.0;
    const BAND_H: f32 = 32.0;
    const LABEL_W: f32 = 132.0;
    const STAGE_W: f32 = 290.0;
    const VALUE_W: f32 = 132.0;
    const PAD: f32 = 10.0;

    let stage_w = PAD + LABEL_W + 12.0 + STAGE_W + 12.0 + VALUE_W + PAD;
    let stage_h = PAD * 2.0 + (n as f32) * ROW_H;
    let center_x = PAD + LABEL_W + 12.0 + STAGE_W * 0.5;
    let sel = selected_unit(s, key);
    let unit = props.unit.as_deref();

    let widths: Vec<f32> = props
        .stages
        .iter()
        .enumerate()
        .map(|(i, st)| {
            if has_values {
                let v = st.value.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
                ((v / max_val) as f32 * STAGE_W).max(18.0)
            } else {
                // Conceptual funnel/pyramid without numeric values: linear taper.
                let frac = if pyramid {
                    ((i + 1) as f32) / (n.max(1) as f32)
                } else {
                    ((n - i) as f32) / (n.max(1) as f32)
                };
                (frac * STAGE_W).max(36.0)
            }
        })
        .collect();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    for (i, st) in props.stages.iter().enumerate() {
        let sid = st.id.clone().unwrap_or_else(|| format!("stage:{i}"));
        let dimmed = sel.is_some() && sel != Some(sid.as_str());
        let up = paint_of(pal, UnitState::parse(st.state.as_deref()), i);
        let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
        let stroke_w = if sel == Some(sid.as_str()) { 2.0 } else { 1.25 };

        let y_top = PAD + (i as f32) * ROW_H + (ROW_H - BAND_H) * 0.5;
        let y_bot = y_top + BAND_H;
        let w_top = widths[i];
        let w_bot = if pyramid {
            w_top
        } else if i + 1 < n {
            (w_top + widths[i + 1]) * 0.5
        } else {
            (w_top * 0.86).max(16.0)
        };

        let trap = Path::new()
            .move_to([center_x - w_top * 0.5, y_top])
            .line_to([center_x + w_top * 0.5, y_top])
            .line_to([center_x + w_bot * 0.5, y_bot])
            .line_to([center_x - w_bot * 0.5, y_bot])
            .close();
        shape = shape
            .fill_path(&trap, up.stroke.alpha(0.24 * op))
            .stroke_path(&trap, stroke_w, LineCap::Round, up.stroke.alpha(op));

        let mid_y = (y_top + y_bot) * 0.5;

        // Left stage label.
        overlays.push(right_label_el(
            format!("{key}/fnlbl/{i}"),
            PAD + LABEL_W,
            mid_y,
            LABEL_W,
            st.label.clone(),
            label_medium_style(),
            pal.text.alpha(op),
        ));

        // Right value + conversion % + note.
        let val_opt = st.value.filter(|v| v.is_finite());
        let conv = if i > 0 {
            match (props.stages[i - 1].value, val_opt) {
                (Some(prev), Some(cur)) if prev.is_finite() && prev > 0.0 => {
                    Some((cur / prev) * 100.0)
                }
                _ => None,
            }
        } else {
            None
        };
        let val_text = match (val_opt, conv) {
            (Some(v), Some(pct)) => format!("{}  ({}%)", with_unit(v, unit), num(pct.round())),
            (Some(v), None) => with_unit(v, unit),
            (None, _) => String::new(),
        };
        let right_x = PAD + LABEL_W + 12.0 + STAGE_W + 12.0;
        let note_opt = st.note.as_deref().filter(|n| !n.trim().is_empty());
        if !val_text.is_empty() && note_opt.is_some() {
            let note = note_opt.unwrap();
            overlays.push(
                col()
                    .key(format!("{key}/fnval/{i}"))
                    .absolute(right_x, y_top + 1.0)
                    .w(VALUE_W)
                    .h(BAND_H)
                    .justify_center()
                    .clip_soft(0.0)
                    .inert()
                    .child(
                        text(val_text.clone())
                            .font(label_mono_style())
                            .color(pal.text.alpha(op))
                            .single_line()
                            .truncate(),
                    )
                    .child(
                        text(note.to_string())
                            .font(axis_style())
                            .color(pal.text_muted.alpha(op))
                            .single_line()
                            .truncate(),
                    ),
            );
        } else if !val_text.is_empty() {
            overlays.push(left_label_el(
                format!("{key}/fnval/{i}"),
                right_x,
                mid_y,
                VALUE_W,
                val_text.clone(),
                label_mono_style(),
                pal.text.alpha(op),
            ));
        } else if let Some(note) = note_opt {
            overlays.push(left_label_el(
                format!("{key}/fnval/{i}"),
                right_x,
                mid_y,
                VALUE_W,
                note.to_string(),
                axis_style(),
                pal.text_muted.alpha(op),
            ));
        }

        // Interactive hit band + rich hover tooltip.
        let mut tip = match val_opt {
            Some(v) => format!("{}: {}", st.label, with_unit(v, unit)),
            None => st.label.clone(),
        };
        if let Some(pct) = conv {
            tip.push_str(&format!(" ({}% of prev)", num(pct.round())));
        }
        if let (Some(first_v), Some(cur_v)) = (props.stages.first().and_then(|f| f.value), val_opt) {
            if i > 0 && first_v.is_finite() && first_v > 0.0 {
                let overall = (cur_v / first_v) * 100.0;
                tip.push_str(&format!(" · {}% overall", num(overall.round())));
            }
        }
        if let Some(note) = note_opt {
            tip.push_str(&format!(" — {note}"));
        }

        let hit_w = w_top.max(w_bot);
        let k_owned = key.to_string();
        let sid_c = sid.clone();
        overlays.push(
            el().key(format!("{key}/fnhit/{i}"))
                .absolute(center_x - hit_w * 0.5, y_top)
                .size(hit_w, BAND_H)
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &sid_c);
                }),
        );
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}
