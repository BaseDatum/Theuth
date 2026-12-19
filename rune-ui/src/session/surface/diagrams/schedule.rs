//! Schedule & board diagrams: Gantt, Kanban, and TimelineAxis.
//! Lane: `session-surface-diagrams-graphs`.
//! React source:
//! `crates/desktop/ui/src/components/chat/surface/diagrams/{Gantt,Kanban,TimelineAxis}.tsx`
//! and `crates/desktop/ui/src/lib/diagram/scale.ts`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Align, Color, Cursor, Cx, El, LineCap, Path, Shape, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, text_sm, text_xs, tok, weight};
use crate::ui::{BadgeVariant, badge};

use super::graph::{
    FONT_PX, LABEL_PX, LINE_PX, SUB_PX, TAG_PX, UnitState, active_unit, array_field,
    arrowhead_closed, bool_field, circle_path, dashed_style, diagram_stage, diagram_title,
    empty_state, f32_field, mono_style, pinned_text, rounded_polyline_path, rounded_rect_path,
    sans_style, series_color, str_field, text_width, toggle_unit, unit_hit_target, unit_paint,
};

// ---------------------------------------------------------------------------
// Public frozen seam
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let t = tok(cx);
    match kind {
        "Gantt" => render_gantt(s, t, props, key),
        "Kanban" => render_kanban(s, cx, t, props, key),
        "TimelineAxis" | "Timeline" => render_timeline_axis(s, t, props, key),
        _ => empty_state(&format!("Unsupported schedule diagram kind: {kind}"), t, key),
    }
}

// ---------------------------------------------------------------------------
// Deterministic UTC ISO-8601 date parser & nice UTC time-axis tick generator
// (matches `lib/diagram/scale.ts`, zero external deps, 100% deterministic)
// ---------------------------------------------------------------------------

const MS_HOUR: i64 = 3_600_000;
const MS_DAY: i64 = 86_400_000;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Howard Hinnant's civil-from-days / days-from-civil algorithm (exact proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn utc_ms(y: i64, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> i64 {
    let days = days_from_civil(y, m.clamp(1, 12), d.clamp(1, 31));
    days * MS_DAY + hh as i64 * MS_HOUR + mm as i64 * 60_000 + ss as i64 * 1_000
}

fn ms_to_utc(ms: i64) -> (i64, u32, u32, u32, u32) {
    let days = ms.div_euclid(MS_DAY);
    let rem = ms.rem_euclid(MS_DAY);
    let (y, m, d) = civil_from_days(days);
    let hh = (rem / MS_HOUR) as u32;
    let mm = ((rem % MS_HOUR) / 60_000) as u32;
    (y, m, d, hh, mm)
}

/// Parse ISO-8601 (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM(:SS)?Z?`) or epoch number.
fn parse_time_ms(v: &serde_json::Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        // Heuristic: < 1e11 treated as seconds if > 1e8, else ms
        return Some(if n.abs() > 100_000_000 && n.abs() < 100_000_000_000 {
            n * 1_000
        } else {
            n
        });
    }
    let raw = v.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let (date_part, time_part) = match raw.split_once('T').or_else(|| raw.split_once(' ')) {
        Some((d, t)) => (d, Some(t.trim_end_matches('Z'))),
        None => (raw, None),
    };
    let mut parts = date_part.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let d: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let (hh, mm, ss) = if let Some(tp) = time_part {
        // Strip optional timezone offset like +02:00 / -05:00
        let core = tp.split(['+', '-']).next().unwrap_or(tp);
        let mut tparts = core.split(':');
        let h = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let min = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let sec = tparts
            .next()
            .and_then(|s| s.split('.').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (h, min, sec)
    } else {
        (0, 0, 0)
    };
    Some(utc_ms(y, m, d, hh, mm, ss))
}

fn format_date_short(ms: i64) -> String {
    let (y, m, d, _, _) = ms_to_utc(ms);
    let mon = MONTHS[(m.saturating_sub(1) as usize).min(11)];
    format!("{mon} {d}, {y}")
}

#[derive(Clone, Debug)]
struct TimeTick {
    ms: i64,
    label: String,
}

/// Generate nice UTC ticks across `[t_min, t_max]` matching `timeTicks` in `lib/diagram/scale.ts`.
fn nice_time_ticks(t_min: i64, t_max: i64, max_ticks: usize) -> Vec<TimeTick> {
    let max_ticks = max_ticks.max(2);
    let span = (t_max - t_min).max(1);
    let mut ticks = Vec::new();

    if span <= 3 * MS_DAY {
        // Hourly ticks
        let step_h = [1i64, 2, 3, 6, 12]
            .into_iter()
            .find(|&h| span / (h * MS_HOUR) <= max_ticks as i64)
            .unwrap_or(12);
        let step = step_h * MS_HOUR;
        let first = ((t_min + step - 1) / step) * step;
        let mut cur = first;
        while cur <= t_max && ticks.len() < 32 {
            let (_, m, d, hh, mm) = ms_to_utc(cur);
            let label = if hh == 0 && mm == 0 {
                format!("{} {d}", MONTHS[(m.saturating_sub(1) as usize).min(11)])
            } else {
                format!("{hh:02}:{mm:02}")
            };
            ticks.push(TimeTick { ms: cur, label });
            cur += step;
        }
    } else if span <= 45 * MS_DAY {
        // Daily or multi-day ticks
        let step_d = [1i64, 2, 3, 5, 7, 14]
            .into_iter()
            .find(|&d| span / (d * MS_DAY) <= max_ticks as i64)
            .unwrap_or(7);
        let start_day = t_min.div_euclid(MS_DAY);
        let end_day = t_max.div_euclid(MS_DAY);
        let mut day = start_day + if t_min.rem_euclid(MS_DAY) > 0 { 1 } else { 0 };
        while day <= end_day && ticks.len() < 32 {
            let ms = day * MS_DAY;
            let (_, m, d, _, _) = ms_to_utc(ms);
            ticks.push(TimeTick {
                ms,
                label: format!("{} {d}", MONTHS[(m.saturating_sub(1) as usize).min(11)]),
            });
            day += step_d;
        }
    } else if span <= 540 * MS_DAY {
        // Monthly ticks
        let step_m = [1i64, 2, 3, 6]
            .into_iter()
            .find(|&m| span / (m * 30 * MS_DAY) <= max_ticks as i64)
            .unwrap_or(3);
        let (mut y, mut m, _, _, _) = ms_to_utc(t_min);
        if utc_ms(y, m, 1, 0, 0, 0) < t_min {
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
        while ticks.len() < 32 {
            let ms = utc_ms(y, m, 1, 0, 0, 0);
            if ms > t_max {
                break;
            }
            let mon = MONTHS[(m.saturating_sub(1) as usize).min(11)];
            let label = if m == 1 || ticks.is_empty() {
                format!("{mon} {y}")
            } else {
                mon.to_owned()
            };
            ticks.push(TimeTick { ms, label });
            let next_m = m as i64 + step_m;
            y += (next_m - 1) / 12;
            m = (((next_m - 1) % 12) + 1) as u32;
        }
    } else {
        // Yearly ticks
        let (y0, _, _, _, _) = ms_to_utc(t_min);
        let (y1, _, _, _, _) = ms_to_utc(t_max);
        let yr_span = (y1 - y0).max(1);
        let step_y = [1i64, 2, 5, 10, 20, 50]
            .into_iter()
            .find(|&s| yr_span / s <= max_ticks as i64)
            .unwrap_or(10);
        let mut y = ((y0 + step_y - 1) / step_y) * step_y;
        while y <= y1 && ticks.len() < 32 {
            let ms = utc_ms(y, 1, 1, 0, 0, 0);
            if ms >= t_min && ms <= t_max {
                ticks.push(TimeTick {
                    ms,
                    label: y.to_string(),
                });
            }
            y += step_y;
        }
    }

    if ticks.is_empty() {
        ticks.push(TimeTick {
            ms: t_min,
            label: format_date_short(t_min),
        });
        if t_max > t_min {
            ticks.push(TimeTick {
                ms: t_max,
                label: format_date_short(t_max),
            });
        }
    }
    ticks
}

// ---------------------------------------------------------------------------
// 1. Gantt (`diagrams/Gantt.tsx`)
// ---------------------------------------------------------------------------

const GANTT_ROW: f32 = 40.0;
const GANTT_BAR: f32 = 24.0;
const GANTT_HEAD: f32 = 24.0;
const GANTT_LABEL_MIN: f32 = 96.0;
const GANTT_LABEL_MAX: f32 = 180.0;
const GANTT_CHART_W: f32 = 560.0;
const GANTT_PAD: f32 = 12.0;
const GANTT_AXIS_H: f32 = 26.0;

#[derive(Clone, Debug)]
struct GanttTask {
    id: String,
    label: String,
    start_ms: i64,
    end_ms: i64,
    group: Option<String>,
    progress: Option<f32>, // 0.0..=1.0
    state: UnitState,
    milestone: bool,
    depends_on: Vec<String>,
}

fn render_gantt(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_tasks = array_field(props, "tasks");
    if raw_tasks.is_empty() {
        return empty_state("Empty Gantt chart", t, key);
    }
    let title = str_field(props, "title");
    let today_ms = props.get("today").and_then(parse_time_ms);

    let mut tasks: Vec<GanttTask> = Vec::new();
    let mut seen = BTreeSet::new();
    for (idx, item) in raw_tasks.iter().enumerate() {
        let Some(start_ms) = item.get("start").and_then(parse_time_ms) else {
            continue;
        };
        let end_ms = item
            .get("end")
            .and_then(parse_time_ms)
            .unwrap_or(start_ms)
            .max(start_ms);
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("task-{idx}"));
        if !seen.insert(id.clone()) {
            continue;
        }
        let label = str_field(item, "label")
            .or_else(|| str_field(item, "name"))
            .unwrap_or(&id)
            .to_owned();
        let group = str_field(item, "group").map(str::to_owned);
        let progress = f32_field(item, "progress").map(|p| {
            if p > 1.0 {
                (p / 100.0).clamp(0.0, 1.0)
            } else {
                p.clamp(0.0, 1.0)
            }
        });
        let state = UnitState::parse(str_field(item, "state"));
        let milestone = bool_field(item, "milestone") || start_ms == end_ms;

        let mut depends_on = Vec::new();
        for dep_key in ["depends_on", "dependsOn", "after", "deps"] {
            if let Some(d_str) = str_field(item, dep_key) {
                depends_on.push(d_str.to_owned());
            } else {
                for d in array_field(item, dep_key) {
                    if let Some(ds) = d.as_str() {
                        depends_on.push(ds.to_owned());
                    }
                }
            }
        }
        tasks.push(GanttTask {
            id,
            label,
            start_ms,
            end_ms,
            group,
            progress,
            state,
            milestone,
            depends_on,
        });
    }

    if tasks.is_empty() {
        return empty_state("No dated tasks in Gantt chart", t, key);
    }

    // Group tasks preserving deterministic first-seen group order
    let has_groups = tasks.iter().any(|tk| tk.group.is_some());
    let mut ordered_groups: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    if has_groups {
        let mut g_idx: BTreeMap<Option<String>, usize> = BTreeMap::new();
        for (i, tk) in tasks.iter().enumerate() {
            if let Some(&pos) = g_idx.get(&tk.group) {
                ordered_groups[pos].1.push(i);
            } else {
                let pos = ordered_groups.len();
                g_idx.insert(tk.group.clone(), pos);
                ordered_groups.push((tk.group.clone(), vec![i]));
            }
        }
    } else {
        ordered_groups.push((None, (0..tasks.len()).collect()));
    }

    // Time domain
    let mut t_min = tasks.iter().map(|tk| tk.start_ms).min().unwrap_or(0);
    let mut t_max = tasks.iter().map(|tk| tk.end_ms).max().unwrap_or(t_min + MS_DAY);
    if let Some(td) = today_ms {
        t_min = t_min.min(td);
        t_max = t_max.max(td);
    }
    if t_max <= t_min {
        t_max = t_min + MS_DAY;
    }
    let pad_span = ((t_max - t_min) as f64 * 0.04) as i64;
    let dom_min = t_min - pad_span;
    let dom_max = t_max + pad_span;

    let label_w = tasks
        .iter()
        .map(|tk| text_width(&tk.label, LABEL_PX, false) + 18.0)
        .fold(GANTT_LABEL_MIN, f32::max)
        .clamp(GANTT_LABEL_MIN, GANTT_LABEL_MAX);

    let plot_x0 = GANTT_PAD + label_w;
    let plot_w = GANTT_CHART_W;
    let width = (plot_x0 + plot_w + GANTT_PAD).ceil();

    let x_of = |ms: i64| -> f32 {
        let frac = (ms - dom_min) as f64 / (dom_max - dom_min).max(1) as f64;
        plot_x0 + (frac as f32) * plot_w
    };

    // Vertical layout: groups & rows
    let top_y = GANTT_PAD + if today_ms.is_some() { 16.0 } else { 0.0 };
    let mut y = top_y;
    struct GroupBand {
        label: Option<String>,
        y0: f32,
        y1: f32,
        idx: usize,
    }
    let mut bands = Vec::new();
    let mut row_y_by_task: BTreeMap<String, f32> = BTreeMap::new();
    let mut bar_rect_by_task: BTreeMap<String, [f32; 4]> = BTreeMap::new();

    for (gi, (gname, task_indices)) in ordered_groups.iter().enumerate() {
        let y0 = y;
        if gname.is_some() {
            y += GANTT_HEAD;
        }
        for &ti in task_indices {
            let tk = &tasks[ti];
            row_y_by_task.insert(tk.id.clone(), y);
            let bx0 = x_of(tk.start_ms);
            let bx1 = x_of(tk.end_ms);
            let bw = if tk.milestone { 14.0 } else { (bx1 - bx0).max(4.0) };
            let by = y + (GANTT_ROW - GANTT_BAR) * 0.5;
            bar_rect_by_task.insert(tk.id.clone(), [bx0, by, bw, GANTT_BAR]);
            y += GANTT_ROW;
        }
        bands.push(GroupBand {
            label: gname.clone(),
            y0,
            y1: y,
            idx: gi,
        });
    }

    let axis_y = y;
    let height = (axis_y + GANTT_AXIS_H + GANTT_PAD).ceil();

    // Active highlight neighborhood (upstream & downstream dependencies)
    let active = active_unit(s, key);
    let mut lit_tasks = BTreeSet::new();
    if let Some(sel) = active {
        if tasks.iter().any(|tk| tk.id == sel) {
            lit_tasks.insert(sel.to_owned());
            for tk in &tasks {
                if tk.id == sel {
                    for d in &tk.depends_on {
                        lit_tasks.insert(d.clone());
                    }
                }
                if tk.depends_on.iter().any(|d| d == sel) {
                    lit_tasks.insert(tk.id.clone());
                }
            }
        }
    }
    let has_focus = !lit_tasks.is_empty();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // 1. Group bands
    for b in &bands {
        if b.label.is_some() {
            let fill = if b.idx % 2 == 0 {
                t.muted.alpha(0.25)
            } else {
                t.card
            };
            shape = shape.rect([GANTT_PAD, b.y0, width - GANTT_PAD * 2.0, b.y1 - b.y0], fill);
            shape = shape.line(
                [GANTT_PAD, b.y0],
                [width - GANTT_PAD, b.y0],
                1.0,
                LineCap::Butt,
                t.border_subtle,
            );
            if let Some(gl) = &b.label {
                overlays.push(pinned_text(
                    GANTT_PAD + 6.0,
                    b.y0 + 3.0,
                    width - GANTT_PAD * 2.0 - 12.0,
                    GANTT_HEAD - 6.0,
                    gl.as_str(),
                    sans_style(SUB_PX, 15.0, weight::SEMIBOLD),
                    t.muted_foreground,
                    Align::Start,
                    1.0,
                    format!("{key}-gnt-gh-{}", b.idx),
                ));
            }
        }
    }

    // 2. Vertical UTC gridlines & bottom time axis
    let ticks = nice_time_ticks(dom_min, dom_max, 7);
    for (ti, tk) in ticks.iter().enumerate() {
        let tx = x_of(tk.ms);
        shape = shape.line(
            [tx, top_y],
            [tx, axis_y],
            1.0,
            LineCap::Butt,
            t.border_subtle,
        );
        shape = shape.line(
            [tx, axis_y],
            [tx, axis_y + 4.0],
            1.0,
            LineCap::Butt,
            t.border_strong,
        );
        overlays.push(pinned_text(
            tx - 38.0,
            axis_y + 6.0,
            76.0,
            16.0,
            tk.label.as_str(),
            mono_style(TAG_PX, 14.0, weight::NORMAL),
            t.muted_foreground,
            Align::Center,
            1.0,
            format!("{key}-gnt-tick-{ti}"),
        ));
    }
    shape = shape.line(
        [plot_x0, axis_y],
        [plot_x0 + plot_w, axis_y],
        1.0,
        LineCap::Butt,
        t.border_strong,
    );

    // 3. Orthogonal dependency arrows (avoiding overlapping bars)
    for tk in &tasks {
        let Some(&dst) = bar_rect_by_task.get(&tk.id) else {
            continue;
        };
        for dep_id in &tk.depends_on {
            let Some(&src) = bar_rect_by_task.get(dep_id) else {
                continue;
            };
            let is_lit = !has_focus || (lit_tasks.contains(&tk.id) && lit_tasks.contains(dep_id));
            let op = if is_lit { 1.0 } else { 0.2 };
            let col = if has_focus && is_lit {
                t.fg_accent
            } else {
                t.muted_foreground
            };

            let sx = src[0] + src[2];
            let sy = src[1] + src[3] * 0.5;
            let tx = dst[0];
            let ty = dst[1] + dst[3] * 0.5;

            let pts = if tx >= sx + 12.0 {
                let mx = (sx + tx) * 0.5;
                vec![[sx, sy], [mx, sy], [mx, ty], [tx, ty]]
            } else {
                // Route cleanly around the row boundary between source and target
                let mid_y = if ty >= sy {
                    src[1] + src[3] + 7.0
                } else {
                    src[1] - 7.0
                };
                vec![
                    [sx, sy],
                    [sx + 8.0, sy],
                    [sx + 8.0, mid_y],
                    [tx - 10.0, mid_y],
                    [tx - 10.0, ty],
                    [tx, ty],
                ]
            };
            let path = rounded_polyline_path(&pts, 5.0);
            shape = shape.stroke_path(&path, 1.2, LineCap::Round, col.alpha(col.a * op));
            if pts.len() >= 2 {
                let n = pts.len();
                let ah = arrowhead_closed(pts[n - 1], pts[n - 2], 6.0, 3.4);
                shape = shape.fill_path(&ah, col.alpha(col.a * op));
            }
        }
    }

    // 4. Task rows, labels, bars, progress fills, and milestone diamonds
    for (ti, tk) in tasks.iter().enumerate() {
        let Some(&ry) = row_y_by_task.get(&tk.id) else {
            continue;
        };
        let Some(&rect) = bar_rect_by_task.get(&tk.id) else {
            continue;
        };
        let is_sel = active == Some(tk.id.as_str());
        let is_lit = !has_focus || lit_tasks.contains(&tk.id);
        let op = if is_lit { 1.0 } else { 0.28 };

        // Row label
        overlays.push(pinned_text(
            GANTT_PAD + 4.0,
            ry + (GANTT_ROW - LINE_PX) * 0.5,
            label_w - 12.0,
            LINE_PX,
            tk.label.as_str(),
            sans_style(
                LABEL_PX,
                LINE_PX,
                if is_sel { weight::SEMIBOLD } else { weight::NORMAL },
            ),
            if is_sel { t.fg_accent } else { t.foreground },
            Align::Start,
            op,
            format!("{key}-gnt-lbl-{ti}"),
        ));

        let bar_col = match tk.state {
            UnitState::Default => series_color(t, ti),
            other => unit_paint(other, t, false).stroke,
        };
        let stroke_col = if is_sel { t.fg_accent } else { bar_col };
        let sw = if is_sel { 2.0 } else { 1.25 };

        if tk.milestone {
            let cx = rect[0];
            let cy = rect[1] + rect[3] * 0.5;
            let r = 7.5;
            let dia = Path::new().polygon([
                [cx, cy - r],
                [cx + r, cy],
                [cx, cy + r],
                [cx - r, cy],
            ]);
            shape = shape.fill_path(&dia, bar_col.alpha(op));
            shape = shape.stroke_path(&dia, sw, LineCap::Round, stroke_col.alpha(op));
        } else {
            let bp = rounded_rect_path(rect[0], rect[1], rect[2], rect[3], 4.0);
            shape = shape.fill_path(&bp, bar_col.alpha(0.16 * op));
            if let Some(prog) = tk.progress {
                let pw = (rect[2] * prog).max(0.0);
                if pw > 1.0 {
                    let pp = rounded_rect_path(rect[0], rect[1], pw, rect[3], 4.0);
                    shape = shape.fill_path(&pp, bar_col.alpha(0.35 * op));
                }
            }
            shape = shape.stroke_path(&bp, sw, LineCap::Round, stroke_col.alpha(op));

            // Optional progress percentage text inside wide bars
            if let Some(prog) = tk.progress {
                if rect[2] >= 38.0 {
                    let pct = format!("{}%", (prog * 100.0).round() as i32);
                    overlays.push(pinned_text(
                        rect[0] + 4.0,
                        rect[1] + 4.0,
                        rect[2] - 8.0,
                        rect[3] - 8.0,
                        pct,
                        mono_style(TAG_PX, 14.0, weight::MEDIUM),
                        t.foreground,
                        Align::Center,
                        op,
                        format!("{key}-gnt-pct-{ti}"),
                    ));
                }
            }
        }

        let tip = if tk.milestone {
            format!("{} ({})", tk.label, format_date_short(tk.start_ms))
        } else {
            format!(
                "{}: {} – {}",
                tk.label,
                format_date_short(tk.start_ms),
                format_date_short(tk.end_ms)
            )
        };
        overlays.push(unit_hit_target(
            if tk.milestone { rect[0] - 10.0 } else { rect[0] },
            rect[1],
            if tk.milestone { 20.0 } else { rect[2].max(16.0) },
            rect[3],
            key,
            &tk.id,
            Some(&tip),
            format!("{key}-gnt-hit-{ti}"),
        ));
    }

    // 5. Dashed `today` vertical accent marker
    if let Some(td) = today_ms {
        let tx = x_of(td);
        let tp = Path::new().move_to([tx, top_y - 2.0]).line_to([tx, axis_y]);
        shape = shape.stroke_path_styled(&tp, 1.5, &dashed_style(&[4.0, 4.0]), t.fg_accent);
        overlays.push(pinned_text(
            tx - 24.0,
            GANTT_PAD - 2.0,
            48.0,
            15.0,
            "today",
            mono_style(TAG_PX, 14.0, weight::SEMIBOLD),
            t.fg_accent,
            Align::Center,
            1.0,
            format!("{key}-gnt-today"),
        ));
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "gantt");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 2. Kanban (`diagrams/Kanban.tsx`) — native Rune flex/grid columns, WIP, cards, story-map rows + cut
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct KanbanCard {
    id: String,
    title: String,
    detail: Option<String>,
    tag: Option<String>,
    row: Option<String>,
    state: UnitState,
    blocked: bool,
    done: bool,
}

#[derive(Clone, Debug)]
struct KanbanCol {
    id: String,
    title: String,
    limit: Option<usize>,
    cards: Vec<KanbanCard>,
}

#[derive(Clone, Debug)]
struct KanbanRowDef {
    id: String,
    label: String,
    cut: bool,
}

fn parse_kanban_card(v: &serde_json::Value, fallback_id: String) -> KanbanCard {
    let id = str_field(v, "id").map(str::to_owned).unwrap_or(fallback_id);
    let title = str_field(v, "title")
        .or_else(|| str_field(v, "label"))
        .or_else(|| v.as_str())
        .unwrap_or(&id)
        .to_owned();
    let detail = str_field(v, "detail")
        .or_else(|| str_field(v, "sub"))
        .or_else(|| str_field(v, "description"))
        .map(str::to_owned);
    let tag = str_field(v, "tag")
        .or_else(|| str_field(v, "label_tag"))
        .or_else(|| str_field(v, "assignee"))
        .map(str::to_owned);
    let row = str_field(v, "row").map(str::to_owned);
    let state = UnitState::parse(str_field(v, "state"));
    let blocked = bool_field(v, "blocked") || state == UnitState::Danger;
    let done = bool_field(v, "done") || state == UnitState::Done;
    KanbanCard {
        id,
        title,
        detail,
        tag,
        row,
        state,
        blocked,
        done,
    }
}

fn render_kanban_card(
    cx: &Cx<State>,
    t: &Tok,
    card: &KanbanCard,
    is_sel: bool,
    diagram_key: &str,
    card_key: String,
) -> El {
    let dk = diagram_key.to_owned();
    let cid = card.id.clone();

    let border_col = if is_sel {
        t.fg_accent
    } else if card.blocked {
        t.status_danger_border
    } else {
        t.border_subtle
    };
    let bw = if is_sel { 1.5 } else { 1.0 };

    // Card header line with status glyph (`⊘` blocked, `✓` done with strikethrough)
    let mut title_el = text(card.title.as_str())
        .font(text_xs(weight::MEDIUM))
        .color(if card.done { t.muted_foreground } else { t.foreground })
        .wrap()
        .min_w(0.0);
    if card.done && !card.title.is_empty() {
        title_el = title_el.strike(0, card.title.len(), Some(t.muted_foreground));
    }

    let mut head = row().gap(5.0).items_start();
    if card.blocked {
        head = head.child(
            text("⊘")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.status_danger_fg),
        );
    } else if card.done {
        head = head.child(
            text("✓")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.status_success_fg),
        );
    }
    head = head.child(title_el.grow(1.0));

    let mut box_el = col()
        .key(card_key)
        .padding(8.0)
        .gap(4.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(bw, border_col)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, _tx: &mut rune::Tx| {
            toggle_unit(s, &dk, &cid);
        })
        .child(head);

    if let Some(det) = &card.detail {
        box_el = box_el.child(
            text(det.as_str())
                .font(sans_style(SUB_PX, 15.0, weight::NORMAL))
                .color(t.muted_foreground)
                .wrap()
                .min_w(0.0),
        );
    }

    if let Some(tag_txt) = &card.tag {
        let variant = if card.blocked {
            BadgeVariant::Destructive
        } else {
            BadgeVariant::Secondary
        };
        box_el = box_el.child(
            row()
                .pt(2.0)
                .child(badge(cx, tag_txt.as_str(), variant)),
        );
    }

    if card.done && !is_sel {
        box_el = box_el.dim(0.8);
    }

    box_el
}

fn render_kanban(s: &State, cx: &Cx<State>, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_cols = array_field(props, "columns");
    if raw_cols.is_empty() {
        return empty_state("Empty Kanban board", t, key);
    }
    let title = str_field(props, "title");
    let top_cut = str_field(props, "cut");
    let cut_label = str_field(props, "cut_label").unwrap_or("Release cut");

    let mut columns: Vec<KanbanCol> = Vec::with_capacity(raw_cols.len());
    let mut col_idx_by_id: BTreeMap<String, usize> = BTreeMap::new();
    for (ci, c) in raw_cols.iter().enumerate() {
        let id = str_field(c, "id")
            .or_else(|| str_field(c, "title"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("col-{ci}"));
        let col_title = str_field(c, "title")
            .or_else(|| str_field(c, "label"))
            .unwrap_or(&id)
            .to_owned();
        let limit = c
            .get("limit")
            .or_else(|| c.get("wip"))
            .and_then(|x| x.as_u64())
            .map(|n| n as usize);
        let mut cards = Vec::new();
        for (ki, item) in array_field(c, "cards")
            .iter()
            .chain(array_field(c, "items").iter())
            .enumerate()
        {
            cards.push(parse_kanban_card(item, format!("{id}-card-{ki}")));
        }
        col_idx_by_id.insert(id.clone(), columns.len());
        columns.push(KanbanCol {
            id,
            title: col_title,
            limit,
            cards,
        });
    }

    // Also attach top-level `cards` array if schema supplies flat `{ column, ... }` cards
    for (ki, item) in array_field(props, "cards").iter().enumerate() {
        if let Some(col_ref) = str_field(item, "column").or_else(|| str_field(item, "status")) {
            if let Some(&ci) = col_idx_by_id.get(col_ref) {
                columns[ci]
                    .cards
                    .push(parse_kanban_card(item, format!("card-{ki}")));
            }
        }
    }

    // Optional story-map `rows`
    let mut rows: Vec<KanbanRowDef> = Vec::new();
    for (ri, r) in array_field(props, "rows").iter().enumerate() {
        let (id, label, cut) = if let Some(bare) = r.as_str() {
            (bare.to_owned(), bare.to_owned(), top_cut == Some(bare))
        } else {
            let id = str_field(r, "id")
                .or_else(|| str_field(r, "label"))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("row-{ri}"));
            let label = str_field(r, "label")
                .or_else(|| str_field(r, "title"))
                .unwrap_or(&id)
                .to_owned();
            let cut = bool_field(r, "cut") || top_cut == Some(id.as_str());
            (id, label, cut)
        };
        rows.push(KanbanRowDef { id, label, cut });
    }

    let active = active_unit(s, key);

    let mut root = col().key(format!("{key}-root")).gap(8.0);
    if let Some(ttl) = title {
        root = root.child(
            text(ttl)
                .key(format!("{key}-title"))
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .min_w(0.0),
        );
    }

    if rows.is_empty() {
        // Standard horizontal scrollable columns board (`Kanban.tsx`)
        let mut board_row = row()
            .key(format!("{key}-board"))
            .gap(10.0)
            .items_start()
            .pb(4.0);

        for (ci, col_def) in columns.iter().enumerate() {
            let count = col_def.cards.len();
            let over_wip = col_def.limit.is_some_and(|lim| count > lim);
            let wip_text = match col_def.limit {
                Some(lim) => format!("{count}/{lim}"),
                None => count.to_string(),
            };
            let wip_col = if over_wip {
                t.status_danger_fg
            } else {
                t.muted_foreground
            };

            let mut wip_el = row().gap(4.0).items_center();
            if over_wip {
                wip_el = wip_el.child(icons::triangle_alert(12.0, t.status_danger_fg));
            }
            wip_el = wip_el.child(
                text(wip_text)
                    .font(mono_style(
                        SUB_PX,
                        15.0,
                        if over_wip { weight::SEMIBOLD } else { weight::NORMAL },
                    ))
                    .color(wip_col),
            );

            let header = row()
                .key(format!("{key}-kch-{ci}"))
                .px(4.0)
                .py(2.0)
                .justify_between()
                .items_center()
                .gap(8.0)
                .child(
                    text(col_def.title.as_str())
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.foreground)
                        .truncate()
                        .min_w(0.0),
                )
                .child(wip_el);

            let mut col_el = col()
                .key(format!("{key}-kc-{ci}"))
                .min_w(192.0)
                .w(212.0)
                .padding(8.0)
                .gap(8.0)
                .radius(12.0)
                .fill(t.bg_layer_2)
                .border(
                    1.0,
                    if over_wip {
                        t.status_danger_border.alpha(0.6)
                    } else {
                        t.border_subtle
                    },
                )
                .child(header);

            if col_def.cards.is_empty() {
                col_el = col_el.child(
                    el()
                        .key(format!("{key}-kc-empty-{ci}"))
                        .px(8.0)
                        .py(12.0)
                        .radius(8.0)
                        .border(1.0, t.border_subtle)
                        .center()
                        .child(
                            text("No cards")
                                .font(sans_style(SUB_PX, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                );
            } else {
                for (ki, card) in col_def.cards.iter().enumerate() {
                    let is_sel = active == Some(card.id.as_str());
                    col_el = col_el.child(render_kanban_card(
                        cx,
                        t,
                        card,
                        is_sel,
                        key,
                        format!("{key}-card-{ci}-{ki}"),
                    ));
                }
            }

            board_row = board_row.child(col_el);
        }

        let scroller = el()
            .key(format!("{key}-scroll"))
            .w_full()
            .scroll_x()
            .child(board_row);
        root = root.child(scroller);
    } else {
        // Story-map grid with horizontal swimlane rows + dashed release cut separator
        let mut grid_col = col().key(format!("{key}-sm-grid")).gap(8.0).pb(4.0);

        // Column header strip
        let mut hdr = row().key(format!("{key}-sm-hdr")).gap(10.0).items_center();
        for (ci, col_def) in columns.iter().enumerate() {
            let count = col_def.cards.len();
            let over_wip = col_def.limit.is_some_and(|lim| count > lim);
            let wip_text = match col_def.limit {
                Some(lim) => format!("{count}/{lim}"),
                None => count.to_string(),
            };
            let mut wip_el = row().gap(4.0).items_center();
            if over_wip {
                wip_el = wip_el.child(icons::triangle_alert(12.0, t.status_danger_fg));
            }
            wip_el = wip_el.child(
                text(wip_text)
                    .font(mono_style(SUB_PX, 15.0, weight::MEDIUM))
                    .color(if over_wip {
                        t.status_danger_fg
                    } else {
                        t.muted_foreground
                    }),
            );
            hdr = hdr.child(
                row()
                    .key(format!("{key}-sm-ch-{ci}"))
                    .min_w(192.0)
                    .w(212.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(8.0)
                    .fill(t.bg_layer_2)
                    .justify_between()
                    .items_center()
                    .child(
                        text(col_def.title.as_str())
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.foreground)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(wip_el),
            );
        }
        grid_col = grid_col.child(hdr);

        for (ri, rdef) in rows.iter().enumerate() {
            let mut band = col().key(format!("{key}-sm-row-{ri}")).gap(6.0);
            band = band.child(
                text(rdef.label.as_str())
                    .font(sans_style(SUB_PX, 15.0, weight::SEMIBOLD))
                    .color(t.muted_foreground)
                    .pl(4.0),
            );
            let mut cells = row().gap(10.0).items_stretch();
            for (ci, col_def) in columns.iter().enumerate() {
                let mut cell = col()
                    .key(format!("{key}-sm-cell-{ri}-{ci}"))
                    .min_w(192.0)
                    .w(212.0)
                    .padding(8.0)
                    .gap(6.0)
                    .radius(10.0)
                    .fill(t.bg_layer_2.alpha(0.65));
                for (ki, card) in col_def.cards.iter().enumerate() {
                    let belongs = card.row.as_deref() == Some(rdef.id.as_str())
                        || (ri == 0 && card.row.is_none());
                    if belongs {
                        let is_sel = active == Some(card.id.as_str());
                        cell = cell.child(render_kanban_card(
                            cx,
                            t,
                            card,
                            is_sel,
                            key,
                            format!("{key}-sm-card-{ri}-{ci}-{ki}"),
                        ));
                    }
                }
                cells = cells.child(cell);
            }
            band = band.child(cells);
            grid_col = grid_col.child(band);

            // Dashed release cut separator line below this row
            if rdef.cut {
                let total_line_w = (columns.len() as f32 * 222.0).max(240.0);
                let mut cut_shape = Shape::new();
                let cp = Path::new()
                    .move_to([0.0, 9.0])
                    .line_to([total_line_w, 9.0]);
                cut_shape = cut_shape.stroke_path_styled(
                    &cp,
                    1.5,
                    &dashed_style(&[6.0, 5.0]),
                    t.fg_accent,
                );
                let cut_el = el()
                    .key(format!("{key}-sm-cut-{ri}"))
                    .size(total_line_w, 18.0)
                    .child(
                        rune::canvas(cut_shape.view_box(total_line_w, 18.0))
                            .pin(Some(0.0), Some(0.0), None, None)
                            .size(total_line_w, 18.0),
                    )
                    .child(
                        el()
                            .pin(Some(12.0), Some(1.0), None, None)
                            .px(6.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.card)
                            .child(
                                text(cut_label)
                                    .font(mono_style(TAG_PX, 14.0, weight::SEMIBOLD))
                                    .color(t.fg_accent),
                            ),
                    );
                grid_col = grid_col.child(cut_el);
            }
        }

        let scroller = el()
            .key(format!("{key}-sm-scroll"))
            .w_full()
            .scroll_x()
            .child(grid_col);
        root = root.child(scroller);
    }

    root
}

// ---------------------------------------------------------------------------
// 3. TimelineAxis (`diagrams/TimelineAxis.tsx`) — horizontal / vertical UTC milestone & span axis
// ---------------------------------------------------------------------------

const TL_CHART_W: f32 = 560.0;
const TL_LANE: f32 = 28.0;
const TL_PAD: f32 = 12.0;
const TL_AXIS_H: f32 = 28.0;
const TL_DOT_R: f32 = 5.0;
const TL_BAR_H: f32 = 12.0;

#[derive(Clone, Debug)]
struct TimelineItem {
    id: String,
    label: String,
    detail: Option<String>,
    at_ms: i64,
    until_ms: Option<i64>,
    state: UnitState,
    raw_date: String,
}

fn render_timeline_axis(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_items = array_field(props, "items")
        .iter()
        .chain(array_field(props, "events").iter())
        .chain(array_field(props, "milestones").iter());

    let mut items: Vec<TimelineItem> = Vec::new();
    for (idx, item) in raw_items.enumerate() {
        let date_val = item
            .get("date")
            .or_else(|| item.get("when"))
            .or_else(|| item.get("at"))
            .or_else(|| item.get("start"));
        let Some(at_ms) = date_val.and_then(parse_time_ms) else {
            continue;
        };
        let until_ms = item
            .get("until")
            .or_else(|| item.get("end"))
            .and_then(parse_time_ms)
            .filter(|&u| u > at_ms);
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("tl-{idx}"));
        let label = str_field(item, "label")
            .or_else(|| str_field(item, "title"))
            .unwrap_or(&id)
            .to_owned();
        let detail = str_field(item, "detail")
            .or_else(|| str_field(item, "note"))
            .map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        let raw_date = date_val
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format_date_short(at_ms));
        items.push(TimelineItem {
            id,
            label,
            detail,
            at_ms,
            until_ms,
            state,
            raw_date,
        });
    }

    if items.is_empty() {
        return empty_state("Empty timeline", t, key);
    }

    // Deterministic chronological sort with tie-break by id
    items.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.id.cmp(&b.id)));

    let title = str_field(props, "title");
    let orientation = str_field(props, "orientation")
        .or_else(|| str_field(props, "direction"))
        .unwrap_or("horizontal");
    let active = active_unit(s, key);

    let stage = if orientation == "vertical" || orientation == "TB" {
        render_timeline_vertical(&items, t, active, key)
    } else {
        render_timeline_horizontal(&items, t, active, key)
    };

    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

fn timeline_item_color(state: UnitState, t: &Tok) -> Color {
    match state {
        UnitState::Active => t.fg_accent,
        UnitState::Done => t.status_success_fg,
        UnitState::Danger => t.status_danger_fg,
        UnitState::Muted => t.muted_foreground,
        UnitState::Default => t.foreground,
    }
}

fn render_timeline_horizontal(
    items: &[TimelineItem],
    t: &Tok,
    active: Option<&str>,
    key: &str,
) -> El {
    let t_min = items.iter().map(|it| it.at_ms).min().unwrap_or(0);
    let t_max = items
        .iter()
        .map(|it| it.until_ms.unwrap_or(it.at_ms))
        .max()
        .unwrap_or(t_min + MS_DAY);
    let span = (t_max - t_min).max(MS_DAY);
    let dom_min = t_min - ((span as f64) * 0.05) as i64;
    let dom_max = t_max + ((span as f64) * 0.14) as i64;

    let plot_x0 = TL_PAD + 8.0;
    let plot_w = TL_CHART_W;
    let width = (plot_x0 + plot_w + TL_PAD * 2.0).ceil();

    let x_of = |ms: i64| -> f32 {
        let frac = (ms - dom_min) as f64 / (dom_max - dom_min).max(1) as f64;
        plot_x0 + (frac as f32) * plot_w
    };

    // Greedy non-overlapping lane packing
    let mut lane_ends: Vec<f32> = Vec::new();
    let mut item_lanes: Vec<(usize, f32, f32, bool)> = Vec::with_capacity(items.len()); // (lane, x0, x1, label_left)
    for it in items {
        let x0 = x_of(it.at_ms);
        let x1 = it.until_ms.map(&x_of).unwrap_or(x0);
        let lbl_w = text_width(&it.label, LABEL_PX, false) + 12.0;
        let label_left = x1 + TL_DOT_R + 6.0 + lbl_w > width - TL_PAD;
        let occ_start = if label_left {
            (x0 - TL_DOT_R - 6.0 - lbl_w).max(TL_PAD)
        } else {
            x0 - TL_DOT_R
        };
        let occ_end = if label_left {
            x1 + TL_DOT_R + 6.0
        } else {
            x1 + TL_DOT_R + 6.0 + lbl_w + 8.0
        };

        let lane_idx = lane_ends
            .iter()
            .position(|&end_x| end_x <= occ_start)
            .unwrap_or_else(|| {
                lane_ends.push(0.0);
                lane_ends.len() - 1
            });
        lane_ends[lane_idx] = occ_end;
        item_lanes.push((lane_idx, x0, x1, label_left));
    }

    let lane_count = lane_ends.len().max(1);
    let axis_y = TL_PAD + lane_count as f32 * TL_LANE + 8.0;
    let height = (axis_y + TL_AXIS_H + TL_PAD).ceil();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Vertical gridlines & bottom UTC time axis
    let ticks = nice_time_ticks(dom_min, dom_max, 7);
    for (ti, tk) in ticks.iter().enumerate() {
        let tx = x_of(tk.ms);
        shape = shape.line([tx, TL_PAD], [tx, axis_y], 1.0, LineCap::Butt, t.border_subtle);
        shape = shape.line(
            [tx, axis_y],
            [tx, axis_y + 4.0],
            1.0,
            LineCap::Butt,
            t.border_strong,
        );
        overlays.push(pinned_text(
            tx - 38.0,
            axis_y + 7.0,
            76.0,
            16.0,
            tk.label.as_str(),
            mono_style(TAG_PX, 14.0, weight::NORMAL),
            t.muted_foreground,
            Align::Center,
            1.0,
            format!("{key}-tl-tick-{ti}"),
        ));
    }
    shape = shape.line(
        [plot_x0, axis_y],
        [plot_x0 + plot_w, axis_y],
        1.2,
        LineCap::Butt,
        t.border_strong,
    );

    // Items: duration span bars (`h = 12, rx = 3`) & milestone dots (`r = 5`)
    for (i, it) in items.iter().enumerate() {
        let (lane, x0, x1, label_left) = item_lanes[i];
        let cy = TL_PAD + (lane as f32 + 0.5) * TL_LANE;
        let is_sel = active == Some(it.id.as_str());
        let is_lit = active.is_none() || is_sel;
        let op = if is_lit { 1.0 } else { 0.28 };
        let col = if is_sel {
            t.fg_accent
        } else {
            timeline_item_color(it.state, t)
        };

        // Subtle vertical drop guide from marker down to axis when selected
        if is_sel {
            let gp = Path::new().move_to([x0, cy + TL_DOT_R]).line_to([x0, axis_y]);
            shape = shape.stroke_path_styled(&gp, 1.0, &dashed_style(&[3.0, 3.0]), t.fg_accent);
        }

        if it.until_ms.is_some() {
            let bw = (x1 - x0).max(8.0);
            let bp = rounded_rect_path(x0, cy - TL_BAR_H * 0.5, bw, TL_BAR_H, 3.0);
            shape = shape.fill_path(&bp, col.alpha(0.25 * op));
            shape = shape.stroke_path(&bp, if is_sel { 1.75 } else { 1.25 }, LineCap::Round, col.alpha(op));
        } else {
            let dot = circle_path(x0, cy, if is_sel { TL_DOT_R + 1.0 } else { TL_DOT_R });
            let fill = if it.state == UnitState::Muted {
                t.card.alpha(op)
            } else {
                col.alpha(op)
            };
            shape = shape.fill_path(&dot, fill);
            shape = shape.stroke_path(&dot, 1.5, LineCap::Round, col.alpha(op));
        }

        let lbl_w = (text_width(&it.label, LABEL_PX, false) + 8.0).min(180.0);
        let (lx, align) = if label_left {
            ((x0 - TL_DOT_R - 6.0 - lbl_w).max(TL_PAD), Align::End)
        } else {
            (x1 + TL_DOT_R + 6.0, Align::Start)
        };
        overlays.push(pinned_text(
            lx,
            cy - 9.0,
            lbl_w,
            18.0,
            it.label.as_str(),
            sans_style(
                LABEL_PX,
                16.0,
                if is_sel { weight::SEMIBOLD } else { weight::MEDIUM },
            ),
            if is_sel { t.fg_accent } else { t.foreground },
            align,
            op,
            format!("{key}-tl-l-{i}"),
        ));

        let tip = match (&it.until_ms, &it.detail) {
            (Some(u), Some(d)) => format!(
                "{} ({} – {}): {}",
                it.label,
                format_date_short(it.at_ms),
                format_date_short(*u),
                d
            ),
            (Some(u), None) => format!(
                "{} ({} – {})",
                it.label,
                format_date_short(it.at_ms),
                format_date_short(*u)
            ),
            (None, Some(d)) => format!("{} ({}): {}", it.label, format_date_short(it.at_ms), d),
            (None, None) => format!("{} ({})", it.label, format_date_short(it.at_ms)),
        };

        let hit_x = lx.min(x0 - TL_DOT_R);
        let hit_end = (lx + lbl_w).max(x1 + TL_DOT_R);
        overlays.push(unit_hit_target(
            hit_x,
            cy - TL_LANE * 0.45,
            (hit_end - hit_x).max(20.0),
            TL_LANE * 0.9,
            key,
            &it.id,
            Some(&tip),
            format!("{key}-tl-hit-{i}"),
        ));
    }

    diagram_stage(width, height, shape, overlays, key, "timeline-h")
}

fn render_timeline_vertical(
    items: &[TimelineItem],
    t: &Tok,
    active: Option<&str>,
    key: &str,
) -> El {
    let spine_x = 112.0f32;
    let step_h = 44.0f32;
    let width = 520.0f32;
    let height = (TL_PAD * 2.0 + items.len() as f32 * step_h).ceil();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    if items.len() >= 2 {
        let y0 = TL_PAD + step_h * 0.5;
        let y1 = TL_PAD + (items.len() as f32 - 0.5) * step_h;
        shape = shape.line([spine_x, y0], [spine_x, y1], 1.5, LineCap::Round, t.border_strong);
    }

    for (i, it) in items.iter().enumerate() {
        let cy = TL_PAD + (i as f32 + 0.5) * step_h;
        let is_sel = active == Some(it.id.as_str());
        let is_lit = active.is_none() || is_sel;
        let op = if is_lit { 1.0 } else { 0.3 };
        let col = if is_sel {
            t.fg_accent
        } else {
            timeline_item_color(it.state, t)
        };

        // Date on the left of spine
        let date_str = match it.until_ms {
            Some(u) => format!("{} – {}", format_date_short(it.at_ms), format_date_short(u)),
            None => format_date_short(it.at_ms),
        };
        overlays.push(pinned_text(
            TL_PAD,
            cy - 8.0,
            spine_x - TL_PAD - 14.0,
            16.0,
            date_str,
            mono_style(TAG_PX, 14.0, weight::NORMAL),
            t.muted_foreground,
            Align::End,
            op,
            format!("{key}-tlv-d-{i}"),
        ));

        // Milestone node on spine
        let dot = circle_path(spine_x, cy, if is_sel { TL_DOT_R + 1.5 } else { TL_DOT_R });
        let fill = if it.state == UnitState::Muted {
            t.card.alpha(op)
        } else {
            col.alpha(op)
        };
        shape = shape.fill_path(&dot, fill);
        shape = shape.stroke_path(&dot, 1.5, LineCap::Round, col.alpha(op));

        // Title + optional detail on the right of spine
        let tx = spine_x + 16.0;
        let tw = width - tx - TL_PAD;
        let ty = if it.detail.is_some() { cy - 16.0 } else { cy - 9.0 };
        overlays.push(pinned_text(
            tx,
            ty,
            tw,
            18.0,
            it.label.as_str(),
            sans_style(
                FONT_PX,
                LINE_PX,
                if is_sel { weight::SEMIBOLD } else { weight::MEDIUM },
            ),
            if is_sel { t.fg_accent } else { t.foreground },
            Align::Start,
            op,
            format!("{key}-tlv-l-{i}"),
        ));
        if let Some(det) = &it.detail {
            overlays.push(pinned_text(
                tx,
                cy + 2.0,
                tw,
                15.0,
                det.as_str(),
                sans_style(SUB_PX, 15.0, weight::NORMAL),
                t.muted_foreground,
                Align::Start,
                op,
                format!("{key}-tlv-sub-{i}"),
            ));
        }

        overlays.push(unit_hit_target(
            TL_PAD,
            cy - step_h * 0.45,
            width - TL_PAD * 2.0,
            step_h * 0.9,
            key,
            &it.id,
            Some(&it.label),
            format!("{key}-tlv-hit-{i}"),
        ));
    }

    diagram_stage(width, height, shape, overlays, key, "timeline-v")
}
