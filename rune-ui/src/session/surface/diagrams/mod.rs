//! `json-render` diagram dispatcher (all 25 diagram kinds) and shared palette/scale/axis/legend helpers.
//! Lane: `session-surface-diagrams-charts`.
//! React source: `crates/desktop/ui/src/components/chat/surface/diagrams/*` and `crates/desktop/ui/src/lib/diagram/*`.

#![allow(dead_code)]

use std::f32::consts::PI;

use rune::{
    Color, Cursor, Cx, El, LineCap, LineJoin, Path, Shape, StrokeStyle, TextStyle, Tx, canvas,
    col, el, row, text,
};

use crate::app::State;
use crate::session::diagram_frame;
use crate::theme::{Tok, font, text_px, text_sm, text_xs, tok, weight};
use crate::theme_kit::chart_palette;

pub mod charts;
pub mod flow_area;
pub mod graph;
pub mod matrix;
pub mod process;
pub mod schedule;
pub mod sequence;

/// Dispatch any of the 25 `json-render` diagram kinds to its module renderer and wrap
/// vector/canvas diagrams in the shared [`diagram_frame::view_frame`] zoom/pan/export frame.
pub fn render_diagram(
    s: &State,
    cx: &mut Cx<State>,
    kind: &str,
    props: &serde_json::Value,
    key: &str,
    session_id: &str,
) -> El {
    let title = props
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(kind);

    match kind {
        // Statistical charts (owned by `session-surface-diagrams-charts`).
        "BarChart" | "LineChart" | "ScatterChart" | "RadarChart" | "Waterfall" | "Funnel" => {
            let body = charts::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }

        // Proportional & flow diagrams (owned by `session-surface-diagrams-charts`).
        "Treemap" | "Sankey" | "Venn" => {
            let body = flow_area::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }

        // Matrix diagrams (owned by `session-surface-diagrams-charts`).
        "Quadrant" => {
            let body = matrix::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }
        // In React, Heatmap renders as an HTML scrollable table rather than inside DiagramFrame.
        "Heatmap" => matrix::view(s, cx, kind, props, key),

        // Graph & topology diagrams (owned by `session-surface-diagrams-graphs`).
        "Graph" | "GraphDelta" | "StateMachine" | "Entities" | "TreeDiagram" => {
            let body = graph::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }

        // Sequence diagram (owned by `session-surface-diagrams-graphs`).
        "Sequence" => {
            let body = sequence::view(s, cx, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }

        // Process & conceptual diagrams (owned by `session-surface-diagrams-graphs`).
        "Loop" | "Layers" | "Journey" | "Fishbone" | "Swimlane" => {
            let body = process::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }

        // Schedule & planning diagrams (owned by `session-surface-diagrams-graphs`).
        "Gantt" | "TimelineAxis" => {
            let body = schedule::view(s, cx, kind, props, key);
            diagram_frame::view_frame(s, cx, key, title, session_id, body)
        }
        // In React, Kanban renders as a CSS column grid rather than inside DiagramFrame.
        "Kanban" => schedule::view(s, cx, kind, props, key),

        // Interactive 3D cards opened in a dedicated Diagram pane
        "Model3D" => crate::session::model3d_card::view_surface_model(s, cx, key, props, session_id),
        "Scene3D" => crate::session::model3d_card::view_surface_scene(s, cx, key, props, session_id),

        other => {
            let pal = DiagramPalette::from_cx(cx);
            empty_diagram(
                key,
                Some(title),
                &format!("Unsupported diagram kind: {other}"),
                &pal,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Theme palette & unit states (port of `lib/diagram-theme.ts` & `lib/diagram/units.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct DiagramPalette {
    pub bg: Color,
    pub card: Color,
    pub surface_muted: Color,
    pub border: Color,
    pub border_subtle: Color,
    pub text: Color,
    pub text_muted: Color,
    pub text_faint: Color,
    pub accent: Color,
    pub success: Color,
    pub danger: Color,
    pub muted: Color,
    pub series: [Color; 8],
    pub radius: f32,
}

impl DiagramPalette {
    pub fn from_cx(cx: &Cx<State>) -> Self {
        Self::from_tok(tok(cx))
    }

    pub fn from_tok(t: &Tok) -> Self {
        Self {
            bg: t.background,
            card: t.card,
            surface_muted: t.bg_layer_1,
            border: t.border,
            border_subtle: t.border_subtle,
            text: t.fg_primary,
            text_muted: t.fg_secondary,
            text_faint: t.fg_tertiary,
            accent: t.fg_accent,
            success: t.status_success_fg,
            danger: t.status_danger_fg,
            muted: t.muted_foreground,
            series: chart_palette(t),
            radius: t.radius,
        }
    }

    #[inline]
    pub fn series_color(&self, idx: usize) -> Color {
        self.series[idx % self.series.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnitState {
    Default,
    Active,
    Done,
    Danger,
    Muted,
}

impl UnitState {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("active") => Self::Active,
            Some("done") => Self::Done,
            Some("danger") => Self::Danger,
            Some("muted") => Self::Muted,
            _ => Self::Default,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct UnitPaint {
    pub base: Color,
    pub fill: Color,
    pub stroke: Color,
    pub stroke_width: f32,
    pub opacity: f32,
}

pub(crate) fn unit_paint(pal: &DiagramPalette, state: UnitState, base: Color) -> UnitPaint {
    match state {
        UnitState::Active => UnitPaint {
            base: pal.accent,
            fill: pal.accent.alpha(0.14),
            stroke: pal.accent,
            stroke_width: 2.0,
            opacity: 1.0,
        },
        UnitState::Done => UnitPaint {
            base: pal.success,
            fill: pal.success.alpha(0.12),
            stroke: pal.success,
            stroke_width: 1.25,
            opacity: 1.0,
        },
        UnitState::Danger => UnitPaint {
            base: pal.danger,
            fill: pal.danger.alpha(0.12),
            stroke: pal.danger,
            stroke_width: 1.5,
            opacity: 1.0,
        },
        UnitState::Muted => UnitPaint {
            base: pal.muted,
            fill: pal.muted.alpha(0.12),
            stroke: pal.muted,
            stroke_width: 1.0,
            opacity: 0.5,
        },
        UnitState::Default => UnitPaint {
            base,
            fill: base.alpha(0.12),
            stroke: base,
            stroke_width: 1.25,
            opacity: 1.0,
        },
    }
}

pub(crate) fn paint_of(pal: &DiagramPalette, state: UnitState, series_idx: usize) -> UnitPaint {
    unit_paint(pal, state, pal.series_color(series_idx))
}

// ---------------------------------------------------------------------------
// Per-diagram UI interaction helpers backed by `State::ui`
// ---------------------------------------------------------------------------

fn sel_store_key(key: &str) -> String {
    format!("{key}/__sel")
}

fn leg_store_key(key: &str, name: &str) -> String {
    format!("{key}/__leg/{name}")
}

fn hov_store_key(key: &str) -> String {
    format!("{key}/__hov")
}

pub(crate) fn selected_unit<'a>(s: &'a State, key: &str) -> Option<&'a str> {
    s.ui.highlighted(&sel_store_key(key))
}

pub(crate) fn toggle_unit(s: &mut State, key: &str, id: &str) {
    let k = sel_store_key(key);
    if s.ui.highlighted(&k) == Some(id) {
        s.ui.clear_highlighted(&k);
    } else {
        s.ui.set_highlighted(k, id);
    }
}

pub(crate) fn clear_unit(s: &mut State, key: &str) {
    s.ui.clear_highlighted(&sel_store_key(key));
}

pub(crate) fn is_series_hidden(s: &State, key: &str, name: &str) -> bool {
    s.ui.is_open(&leg_store_key(key, name))
}

pub(crate) fn toggle_series(s: &mut State, key: &str, name: &str) {
    s.ui.toggle(leg_store_key(key, name));
}

pub(crate) fn hovered_band(s: &State, key: &str) -> Option<usize> {
    let idx = s.ui.highlighted_index(&hov_store_key(key));
    idx.checked_sub(1)
}

pub(crate) fn set_hovered_band(s: &mut State, key: &str, idx: Option<usize>) {
    let stored = idx.map(|i| i + 1).unwrap_or(0);
    s.ui.set_highlighted_index(hov_store_key(key), stored);
}

// ---------------------------------------------------------------------------
// Scales & formatting (port of `lib/diagram/scale.ts` & `lib/diagram/types.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub x: f32,
    pub y: f32,
}

/// 1-2-5 nice tick step matching `lib/diagram/scale.ts`.
pub(crate) fn tick_step(lo: f64, hi: f64, count: usize) -> f64 {
    let count = count.max(1) as f64;
    let span = (hi - lo).abs();
    if !span.is_finite() || span == 0.0 {
        return 1.0;
    }
    let raw = span / count;
    let pow = 10_f64.powf(raw.log10().floor());
    let norm = raw / pow;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * pow
}

/// Expand `[lo, hi]` out to nice tick bounds, optionally anchoring zero.
pub(crate) fn nice_domain(lo: f64, hi: f64, include_zero: bool, tick_count: usize) -> (f64, f64) {
    let mut a = if include_zero { lo.min(0.0) } else { lo };
    let mut b = if include_zero { hi.max(0.0) } else { hi };
    if !a.is_finite() {
        a = 0.0;
    }
    if !b.is_finite() {
        b = 1.0;
    }
    if (b - a).abs() < 1e-12 {
        if a == 0.0 {
            return (0.0, 1.0);
        }
        let pad = a.abs() * 0.25;
        a -= pad;
        b += pad;
    }
    let step = tick_step(a, b, tick_count);
    let n_lo = (a / step).floor() * step;
    let n_hi = (b / step).ceil() * step;
    (clean_zero(n_lo), clean_zero(n_hi))
}

#[inline]
fn clean_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 { 0.0 } else { v }
}

/// Generate evenly spaced nice tick values inside `[lo, hi]`.
pub(crate) fn ticks(lo: f64, hi: f64, count: usize) -> Vec<f64> {
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return vec![clean_zero(lo)];
    }
    let step = tick_step(lo, hi, count.max(2));
    let start = (lo / step).ceil() as i64;
    let end = (hi / step).floor() as i64;
    let mut out = Vec::new();
    let max_iters = 32_i64;
    let mut k = start;
    let mut n = 0_i64;
    while k <= end && n < max_iters {
        let v = clean_zero((k as f64) * step);
        if v >= lo - step * 1e-6 && v <= hi + step * 1e-6 {
            out.push(v);
        }
        k += 1;
        n += 1;
    }
    if out.is_empty() {
        out.push(clean_zero(lo));
        out.push(clean_zero(hi));
    }
    out
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LinearScale {
    pub d0: f64,
    pub d1: f64,
    pub r0: f32,
    pub r1: f32,
}

impl LinearScale {
    pub fn new(d0: f64, d1: f64, r0: f32, r1: f32) -> Self {
        Self { d0, d1, r0, r1 }
    }

    pub fn map(&self, v: f64) -> f32 {
        let span = self.d1 - self.d0;
        if !span.is_finite() || span.abs() < 1e-12 {
            return (self.r0 + self.r1) * 0.5;
        }
        let t = ((v - self.d0) / span) as f32;
        self.r0 + t * (self.r1 - self.r0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BandScale {
    pub count: usize,
    pub r0: f32,
    pub r1: f32,
    pub step: f32,
    pub bandwidth: f32,
    pub start: f32,
}

impl BandScale {
    pub fn new(count: usize, r0: f32, r1: f32, padding_inner: f32, padding_outer: f32) -> Self {
        let n = count.max(1) as f32;
        let span = r1 - r0;
        let denom = (n - padding_inner + 2.0 * padding_outer).max(1e-3);
        let step = span / denom;
        let bandwidth = (step * (1.0 - padding_inner)).max(1.0);
        let start = r0 + step * padding_outer;
        Self {
            count,
            r0,
            r1,
            step,
            bandwidth,
            start,
        }
    }

    #[inline]
    pub fn at(&self, i: usize) -> f32 {
        self.start + (i as f32) * self.step
    }

    #[inline]
    pub fn center(&self, i: usize) -> f32 {
        self.at(i) + self.bandwidth * 0.5
    }
}

pub(crate) fn extent(values: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in values {
        if v.is_finite() {
            if v < lo {
                lo = v;
            }
            if v > hi {
                hi = v;
            }
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        (0.0, 1.0)
    } else {
        (lo, hi)
    }
}

/// Compact human-readable numeric formatting matching `lib/diagram/scale.ts::num`.
pub(crate) fn num(v: f64) -> String {
    if !v.is_finite() {
        return "—".to_string();
    }
    let abs = v.abs();
    let sign = if v < 0.0 && abs >= 1e-9 { "−" } else { "" };
    if abs >= 1e9 {
        format!("{sign}{}B", trim_dec(abs / 1e9, 1))
    } else if abs >= 1e6 {
        format!("{sign}{}M", trim_dec(abs / 1e6, 1))
    } else if abs >= 1e4 {
        format!("{sign}{}K", trim_dec(abs / 1e3, 1))
    } else if (abs - abs.round()).abs() < 1e-6 {
        format!("{sign}{}", abs.round() as i64)
    } else if abs >= 100.0 {
        format!("{sign}{}", trim_dec(abs, 1))
    } else {
        format!("{sign}{}", trim_dec(abs, 2))
    }
}

fn trim_dec(v: f64, places: usize) -> String {
    let s = format!("{v:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Attach a prefix (`$`, `€`, `£`) or suffix (`%`, `ms`, etc.) unit matching `lib/diagram/scale.ts`.
pub(crate) fn with_unit(v: f64, unit: Option<&str>) -> String {
    let base = num(v);
    let Some(u) = unit.map(str::trim).filter(|u| !u.is_empty()) else {
        return base;
    };
    if matches!(u, "$" | "€" | "£" | "¥") {
        if let Some(rest) = base.strip_prefix('−') {
            format!("−{u}{rest}")
        } else {
            format!("{u}{base}")
        }
    } else if u == "%" || u.starts_with('°') {
        format!("{base}{u}")
    } else {
        format!("{base} {u}")
    }
}

/// Signed delta formatting (`+12`, `−4`, `0`) matching `lib/diagram/scale.ts::signed`.
pub(crate) fn signed(v: f64, unit: Option<&str>) -> String {
    if !v.is_finite() {
        return "—".to_string();
    }
    if v.abs() < 1e-9 {
        return with_unit(0.0, unit);
    }
    if v > 0.0 {
        format!("+{}", with_unit(v, unit))
    } else {
        with_unit(v, unit)
    }
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Typography & text measurement / wrapping (`lib/diagram/chart/text.ts` & `category-axis.tsx`)
// ---------------------------------------------------------------------------

pub(crate) const AXIS_FONT_SIZE: f32 = 10.5;
pub(crate) const AXIS_LH: f32 = 13.0;
pub(crate) const LABEL_FONT_SIZE: f32 = 11.0;
pub(crate) const LABEL_LH: f32 = 14.0;
pub(crate) const TITLE_FONT_SIZE: f32 = 13.0;
pub(crate) const TITLE_LH: f32 = 18.0;

#[inline]
pub(crate) fn axis_style() -> TextStyle {
    text_px(AXIS_FONT_SIZE, AXIS_LH, weight::NORMAL).family(font::SANS)
}

#[inline]
pub(crate) fn axis_mono_style() -> TextStyle {
    text_px(AXIS_FONT_SIZE, AXIS_LH, weight::NORMAL)
        .family(font::MONO)
        .features("'tnum' 1")
}

#[inline]
pub(crate) fn label_style() -> TextStyle {
    text_px(LABEL_FONT_SIZE, LABEL_LH, weight::NORMAL).family(font::SANS)
}

#[inline]
pub(crate) fn label_medium_style() -> TextStyle {
    text_px(LABEL_FONT_SIZE, LABEL_LH, weight::MEDIUM).family(font::SANS)
}

#[inline]
pub(crate) fn label_mono_style() -> TextStyle {
    text_px(LABEL_FONT_SIZE, LABEL_LH, weight::MEDIUM)
        .family(font::MONO)
        .features("'tnum' 1")
}

#[inline]
pub(crate) fn title_style() -> TextStyle {
    text_px(TITLE_FONT_SIZE, TITLE_LH, weight::SEMIBOLD).family(font::SANS)
}

/// Conservative proportional pixel-width estimate matching `lib/diagram/chart/text.ts`
/// so axis labels never overflow their allocated slot or box.
pub(crate) fn measure_px(s: &str, font_size: f32) -> f32 {
    let mut units = 0.0_f32;
    for ch in s.chars() {
        units += match ch {
            'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | ' ' => 0.34,
            'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '-' | '/' => 0.44,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.86,
            'A'..='Z' => 0.68,
            '0'..='9' => 0.60,
            c if !c.is_ascii() => 0.72,
            _ => 0.58,
        };
    }
    units * font_size
}

pub(crate) fn ellipsize(s: &str, max_w: f32, font_size: f32) -> String {
    if max_w <= font_size {
        return truncate_chars(s, 2);
    }
    if measure_px(s, font_size) <= max_w {
        return s.to_string();
    }
    let ellipsis_w = measure_px("…", font_size);
    let budget = (max_w - ellipsis_w).max(0.0);
    let mut out = String::new();
    let mut acc = 0.0_f32;
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let cw = measure_px(ch.encode_utf8(&mut buf), font_size);
        if acc + cw > budget {
            break;
        }
        out.push(ch);
        acc += cw;
    }
    let trimmed = out.trim_end();
    format!("{trimmed}…")
}

pub(crate) fn wrap_label(s: &str, max_w: f32, max_lines: usize, font_size: f32) -> Vec<String> {
    let max_lines = max_lines.max(1);
    if measure_px(s, font_size) <= max_w || max_lines == 1 {
        return vec![ellipsize(s, max_w, font_size)];
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() <= 1 {
        return vec![ellipsize(s, max_w, font_size)];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut idx = 0;
    while idx < words.len() {
        let w = words[idx];
        let cand = if cur.is_empty() {
            w.to_string()
        } else {
            format!("{cur} {w}")
        };
        if measure_px(&cand, font_size) <= max_w || cur.is_empty() {
            cur = cand;
            idx += 1;
        } else {
            lines.push(cur);
            cur = String::new();
            if lines.len() + 1 == max_lines {
                let rest = words[idx..].join(" ");
                lines.push(ellipsize(&rest, max_w, font_size));
                return lines;
            }
        }
    }
    if !cur.is_empty() {
        lines.push(ellipsize(&cur, max_w, font_size));
    }
    lines
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BottomAxisMode {
    Flat,
    Wrapped,
    Rotated,
}

#[derive(Clone, Debug)]
pub(crate) struct BottomAxisLayout {
    pub mode: BottomAxisMode,
    pub height: f32,
    pub left_overflow: f32,
    pub stride: usize,
    pub lines: Vec<Vec<String>>,
    pub max_rot_w: f32,
}

const ROT_ANGLE_DEG: f32 = 40.0;
const ROT_MAX_W: f32 = 132.0;

/// Compute bottom category axis layout matching `lib/diagram/chart/category-axis.tsx`:
/// flat -> 2-line wrap -> 40° rotated (clamped to `ROT_MAX_W`) with stride thinning.
pub(crate) fn layout_bottom_labels(labels: &[String], slot_w: f32) -> BottomAxisLayout {
    if labels.is_empty() {
        return BottomAxisLayout {
            mode: BottomAxisMode::Flat,
            height: 28.0,
            left_overflow: 0.0,
            stride: 1,
            lines: Vec::new(),
            max_rot_w: 0.0,
        };
    }

    let usable = (slot_w - 6.0).max(16.0);
    let max_single = labels
        .iter()
        .map(|l| measure_px(l, AXIS_FONT_SIZE))
        .fold(0.0_f32, f32::max);

    if max_single <= usable {
        return BottomAxisLayout {
            mode: BottomAxisMode::Flat,
            height: 28.0,
            left_overflow: 0.0,
            stride: 1,
            lines: labels.iter().map(|l| vec![l.clone()]).collect(),
            max_rot_w: 0.0,
        };
    }

    // Try 2-line wrap if every label fits cleanly within 2 lines without ellipsis.
    let wrapped: Vec<Vec<String>> = labels
        .iter()
        .map(|l| wrap_label(l, usable, 2, AXIS_FONT_SIZE))
        .collect();
    let clean_wrap = wrapped
        .iter()
        .all(|ls| ls.iter().all(|line| !line.ends_with('…')));
    if clean_wrap && usable >= 44.0 {
        let two_line = wrapped.iter().any(|ls| ls.len() > 1);
        return BottomAxisLayout {
            mode: BottomAxisMode::Wrapped,
            height: if two_line { 42.0 } else { 28.0 },
            left_overflow: 0.0,
            stride: 1,
            lines: wrapped,
            max_rot_w: 0.0,
        };
    }

    // Fall back to -40° rotation + stride thinning when slots are tight.
    let rad = ROT_ANGLE_DEG.to_radians();
    let sin_a = rad.sin();
    let cos_a = rad.cos();
    let clamped: Vec<Vec<String>> = labels
        .iter()
        .map(|l| vec![ellipsize(l, ROT_MAX_W, AXIS_FONT_SIZE)])
        .collect();
    let max_rot_w = clamped
        .iter()
        .map(|ls| measure_px(&ls[0], AXIS_FONT_SIZE))
        .fold(0.0_f32, f32::max)
        .min(ROT_MAX_W);

    let min_pitch = 16.0_f32;
    let stride = if slot_w < min_pitch {
        ((min_pitch / slot_w.max(1.0)).ceil() as usize).max(1)
    } else {
        1
    };

    let height = (max_rot_w * sin_a + AXIS_LH + 14.0).clamp(44.0, 118.0);
    let first_w = clamped
        .first()
        .map(|ls| measure_px(&ls[0], AXIS_FONT_SIZE))
        .unwrap_or(0.0);
    let left_overflow = (first_w * cos_a - slot_w * 0.5).max(0.0);

    BottomAxisLayout {
        mode: BottomAxisMode::Rotated,
        height,
        left_overflow,
        stride,
        lines: clamped,
        max_rot_w,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LeftAxisLayout {
    pub width: f32,
    pub lines: Vec<Vec<String>>,
}

/// Compute left horizontal-bar category gutter matching `lib/diagram/chart/category-axis.tsx`.
pub(crate) fn layout_left_labels(labels: &[String], max_w: f32) -> LeftAxisLayout {
    let max_w = max_w.max(72.0);
    let longest = labels
        .iter()
        .map(|l| measure_px(l, AXIS_FONT_SIZE))
        .fold(0.0_f32, f32::max);
    let width = (longest + 16.0).clamp(64.0, max_w);
    let text_budget = (width - 12.0).max(40.0);
    let lines = labels
        .iter()
        .map(|l| wrap_label(l, text_budget, 2, AXIS_FONT_SIZE))
        .collect();
    LeftAxisLayout { width, lines }
}

/// Detect whether category labels look ordinal/sequential (years, quarters, months, days, numbers)
/// so BarChart doesn't auto-flip time series to horizontal.
pub(crate) fn is_ordinal_labels(labels: &[String]) -> bool {
    if labels.is_empty() {
        return true;
    }
    labels.iter().all(|raw| {
        let s = raw.trim();
        if s.is_empty() {
            return true;
        }
        let lower = s.to_ascii_lowercase();
        if s.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '/') {
            return true;
        }
        if (lower.starts_with('q') || lower.starts_with('w') || lower.starts_with('p'))
            && lower[1..].chars().take(2).any(|c| c.is_ascii_digit())
        {
            return true;
        }
        matches!(
            lower.as_str(),
            "jan"
                | "feb"
                | "mar"
                | "apr"
                | "may"
                | "jun"
                | "jul"
                | "aug"
                | "sep"
                | "sept"
                | "oct"
                | "nov"
                | "dec"
                | "mon"
                | "tue"
                | "wed"
                | "thu"
                | "fri"
                | "sat"
                | "sun"
        )
    })
}

// ---------------------------------------------------------------------------
// Vector geometry & Shape helpers
// ---------------------------------------------------------------------------

/// Build a closed circle [`Path`] centered at `(cx, cy)` with radius `r` using 4 cubic Beziers.
pub(crate) fn circle_path(cx: f32, cy: f32, r: f32) -> Path {
    let r = r.max(0.5);
    let k = r * 0.552_284_8;
    Path::new()
        .move_to([cx + r, cy])
        .cubic_to([cx + r, cy + k], [cx + k, cy + r], [cx, cy + r])
        .cubic_to([cx - k, cy + r], [cx - r, cy + k], [cx - r, cy])
        .cubic_to([cx - r, cy - k], [cx - k, cy - r], [cx, cy - r])
        .cubic_to([cx + k, cy - r], [cx + r, cy - k], [cx + r, cy])
        .close()
}

/// Build a circular sector (pie wedge) [`Path`] from `start_rad` to `end_rad` around `(cx, cy)`.
pub(crate) fn sector_path(cx: f32, cy: f32, r: f32, start_rad: f32, end_rad: f32) -> Path {
    let r = r.max(0.5);
    let sweep = end_rad - start_rad;
    let steps = ((sweep.abs() / (PI * 0.25)).ceil() as usize).clamp(2, 24);
    let mut path = Path::new().move_to([cx, cy]);
    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let a = start_rad + sweep * t;
        path = path.line_to([cx + r * a.cos(), cy + r * a.sin()]);
    }
    path.close()
}

pub(crate) fn dashed_style(dash: f32, gap: f32) -> StrokeStyle {
    StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Round)
        .with_dash_array([dash, gap])
}

pub(crate) fn add_horizontal_grid(
    mut shape: Shape,
    plot: Rect,
    tick_ys: &[f32],
    color: Color,
) -> Shape {
    let c = color.alpha(0.55);
    for &y in tick_ys {
        shape = shape.line([plot.x, y], [plot.right(), y], 1.0, LineCap::Butt, c);
    }
    shape
}

pub(crate) fn add_vertical_grid(
    mut shape: Shape,
    plot: Rect,
    tick_xs: &[f32],
    color: Color,
) -> Shape {
    let c = color.alpha(0.55);
    for &x in tick_xs {
        shape = shape.line([x, plot.y], [x, plot.bottom()], 1.0, LineCap::Butt, c);
    }
    shape
}

pub(crate) fn add_axes_frame(mut shape: Shape, plot: Rect, color: Color) -> Shape {
    shape = shape.line(
        [plot.x, plot.y],
        [plot.x, plot.bottom()],
        1.0,
        LineCap::Butt,
        color,
    );
    shape = shape.line(
        [plot.x, plot.bottom()],
        [plot.right(), plot.bottom()],
        1.0,
        LineCap::Butt,
        color,
    );
    shape
}

// ---------------------------------------------------------------------------
// Shared overlay text & UI builders (0 overflow, crisp alignment, interactive legend)
// ---------------------------------------------------------------------------

/// Position a right-aligned axis label box ending at `(right_x, center_y)`.
pub(crate) fn right_label_el(
    key: String,
    right_x: f32,
    center_y: f32,
    box_w: f32,
    label: String,
    style: TextStyle,
    color: Color,
) -> El {
    let w = box_w.max(12.0);
    let left = (right_x - w).max(0.0);
    let top = (center_y - AXIS_LH * 0.5).max(0.0);
    row()
        .key(key)
        .absolute(left, top)
        .w(w)
        .h(AXIS_LH)
        .justify_end()
        .center_y()
        .clip_soft(0.0)
        .inert()
        .child(text(label).font(style).color(color).single_line().truncate())
}

/// Position a centered single-line label box at `(center_x, top_y)`.
pub(crate) fn center_label_el(
    key: String,
    center_x: f32,
    top_y: f32,
    box_w: f32,
    label: String,
    style: TextStyle,
    color: Color,
) -> El {
    let w = box_w.max(12.0);
    let left = (center_x - w * 0.5).max(0.0);
    let top = top_y.max(0.0);
    row()
        .key(key)
        .absolute(left, top)
        .w(w)
        .h(AXIS_LH + 1.0)
        .justify_center()
        .center_y()
        .clip_soft(0.0)
        .inert()
        .child(text(label).font(style).color(color).single_line().truncate())
}

/// Position a left-aligned single-line label box at `(left_x, center_y)`.
pub(crate) fn left_label_el(
    key: String,
    left_x: f32,
    center_y: f32,
    box_w: f32,
    label: String,
    style: TextStyle,
    color: Color,
) -> El {
    let w = box_w.max(12.0);
    let top = (center_y - LABEL_LH * 0.5).max(0.0);
    row()
        .key(key)
        .absolute(left_x.max(0.0), top)
        .w(w)
        .h(LABEL_LH + 1.0)
        .justify_start()
        .center_y()
        .clip_soft(0.0)
        .inert()
        .child(text(label).font(style).color(color).single_line().truncate())
}

/// Translucent pill badge masking underlying chart lines (port of `MaskedLabel`).
pub(crate) fn masked_label_el(
    key: String,
    center_x: f32,
    center_y: f32,
    max_w: f32,
    label: String,
    pal: &DiagramPalette,
) -> El {
    let text_w = measure_px(&label, AXIS_FONT_SIZE).min(max_w);
    let w = (text_w + 10.0).min(max_w + 10.0).max(20.0);
    let h = AXIS_LH + 4.0;
    let left = (center_x - w * 0.5).max(0.0);
    let top = (center_y - h * 0.5).max(0.0);
    row()
        .key(key)
        .absolute(left, top)
        .w(w)
        .h(h)
        .px(4.0)
        .center()
        .fill(pal.bg.alpha(0.9))
        .radius(3.0)
        .clip_soft(0.0)
        .inert()
        .child(
            text(label)
                .font(axis_style())
                .color(pal.text_muted)
                .single_line()
                .truncate(),
        )
}

/// Build Y-axis numeric tick label overlays along the left edge of `plot`.
pub(crate) fn left_numeric_tick_els(
    key: &str,
    plot: Rect,
    tick_vals: &[f64],
    scale: LinearScale,
    unit: Option<&str>,
    pal: &DiagramPalette,
) -> Vec<El> {
    let box_w = (plot.x - 8.0).max(24.0);
    tick_vals
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let y = scale.map(v);
            right_label_el(
                format!("{key}/ytick/{i}"),
                plot.x - 6.0,
                y,
                box_w,
                with_unit(v, unit),
                axis_mono_style(),
                pal.text_muted,
            )
        })
        .collect()
}

/// Build X-axis numeric tick label overlays along the bottom edge of `plot`.
pub(crate) fn bottom_numeric_tick_els(
    key: &str,
    plot: Rect,
    tick_vals: &[f64],
    scale: LinearScale,
    unit: Option<&str>,
    pal: &DiagramPalette,
) -> Vec<El> {
    let slot = if tick_vals.len() > 1 {
        (plot.w / (tick_vals.len() as f32)).clamp(36.0, 96.0)
    } else {
        80.0
    };
    tick_vals
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = scale.map(v).clamp(plot.x + slot * 0.25, plot.right() - slot * 0.25);
            center_label_el(
                format!("{key}/xtick/{i}"),
                x,
                plot.bottom() + 6.0,
                slot,
                with_unit(v, unit),
                axis_mono_style(),
                pal.text_muted,
            )
        })
        .collect()
}

/// Build bottom category axis label overlays using `layout_bottom_labels`
/// (flat, 2-line wrap, or -40° rotated with right-center pivot so 0 labels overflow).
pub(crate) fn bottom_category_axis_els(
    key: &str,
    plot: Rect,
    labels: &[String],
    band: BandScale,
    layout: &BottomAxisLayout,
    pal: &DiagramPalette,
) -> Vec<El> {
    let mut out = Vec::new();
    let rad = -ROT_ANGLE_DEG.to_radians();

    for (i, lines) in layout.lines.iter().enumerate() {
        if layout.stride > 1 && i % layout.stride != 0 {
            continue;
        }
        let cx = band.center(i);
        let full = labels.get(i).cloned().unwrap_or_default();

        match layout.mode {
            BottomAxisMode::Flat | BottomAxisMode::Wrapped => {
                let slot_w = (band.step - 4.0).max(20.0);
                let left = (cx - slot_w * 0.5).clamp(0.0, (plot.right() - slot_w).max(0.0));
                let top = plot.bottom() + 6.0;
                let mut stack = col()
                    .key(format!("{key}/xcat/{i}"))
                    .absolute(left, top)
                    .w(slot_w)
                    .items_center()
                    .clip_soft(0.0);
                for (li, line) in lines.iter().enumerate() {
                    stack = stack.child(
                        text(line.clone())
                            .key(format!("{key}/xcat/{i}/{li}"))
                            .font(axis_style())
                            .color(pal.text_muted)
                            .single_line()
                            .truncate()
                            .help_when_truncated(full.clone()),
                    );
                }
                out.push(stack);
            }
            BottomAxisMode::Rotated => {
                let line = lines.first().cloned().unwrap_or_default();
                let w = layout.max_rot_w.max(24.0);
                let left = cx - w;
                let top = plot.bottom() + 6.0;
                let lbl = row()
                    .key(format!("{key}/xcat/{i}"))
                    .absolute(left, top)
                    .w(w)
                    .h(AXIS_LH)
                    .justify_end()
                    .center_y()
                    .origin(1.0, 0.5)
                    .rotate(rad)
                    .clip_soft(0.0)
                    .child(
                        text(line)
                            .font(axis_style())
                            .color(pal.text_muted)
                            .single_line()
                            .truncate()
                            .help_when_truncated(full),
                    );
                out.push(lbl);
            }
        }
    }
    out
}

/// Build left category axis labels for horizontal bar charts.
pub(crate) fn left_category_axis_els(
    key: &str,
    plot: Rect,
    labels: &[String],
    band: BandScale,
    layout: &LeftAxisLayout,
    pal: &DiagramPalette,
) -> Vec<El> {
    let mut out = Vec::new();
    let box_w = (plot.x - 10.0).max(32.0);
    for (i, lines) in layout.lines.iter().enumerate() {
        let cy = band.center(i);
        let full = labels.get(i).cloned().unwrap_or_default();
        let total_h = (lines.len() as f32) * AXIS_LH;
        let top = (cy - total_h * 0.5).max(0.0);
        let mut stack = col()
            .key(format!("{key}/ycat/{i}"))
            .absolute(2.0, top)
            .w(box_w)
            .items_end()
            .clip_soft(0.0);
        for (li, line) in lines.iter().enumerate() {
            stack = stack.child(
                text(line.clone())
                    .key(format!("{key}/ycat/{i}/{li}"))
                    .font(axis_style())
                    .color(pal.text_muted)
                    .single_line()
                    .truncate()
                    .help_when_truncated(full.clone()),
            );
        }
        out.push(stack);
    }
    out
}

/// Build X axis caption centered beneath `plot`.
pub(crate) fn x_axis_title_el(
    key: &str,
    plot: Rect,
    stage_h: f32,
    label: &str,
    pal: &DiagramPalette,
) -> El {
    let top = (stage_h - AXIS_LH - 2.0).max(plot.bottom() + 20.0);
    center_label_el(
        format!("{key}/xtitle"),
        plot.x + plot.w * 0.5,
        top,
        plot.w.max(80.0),
        label.to_string(),
        text_px(AXIS_FONT_SIZE, AXIS_LH, weight::MEDIUM),
        pal.text_muted,
    )
}

/// Build rotated -90° Y axis caption centered along the left edge of `plot`.
pub(crate) fn y_axis_title_el(
    key: &str,
    plot: Rect,
    label: &str,
    pal: &DiagramPalette,
) -> El {
    let w = plot.h.clamp(60.0, 220.0);
    let cy = plot.y + plot.h * 0.5;
    row()
        .key(format!("{key}/ytitle"))
        .absolute(10.0 - w * 0.5, cy - AXIS_LH * 0.5)
        .w(w)
        .h(AXIS_LH)
        .justify_center()
        .center_y()
        .origin(0.5, 0.5)
        .rotate(-PI * 0.5)
        .clip_soft(0.0)
        .inert()
        .child(
            text(label.to_string())
                .font(text_px(AXIS_FONT_SIZE, AXIS_LH, weight::MEDIUM))
                .color(pal.text_muted)
                .single_line()
                .truncate(),
        )
}

#[derive(Clone, Debug)]
pub(crate) struct LegendItem {
    pub name: String,
    pub color: Color,
}

/// Interactive series legend matching `lib/diagram/legend.tsx` (click to toggle series visibility).
pub(crate) fn legend_bar(
    s: &State,
    key: &str,
    items: &[LegendItem],
    pal: &DiagramPalette,
) -> El {
    let mut wrap = row()
        .key(format!("{key}/legend"))
        .w_full()
        .flex_wrap()
        .gap(12.0)
        .pt(8.0)
        .items_center();

    for (i, item) in items.iter().enumerate() {
        let hidden = is_series_hidden(s, key, &item.name);
        let k_owned = key.to_string();
        let name_owned = item.name.clone();
        let tip = if hidden {
            format!("Show {}", item.name)
        } else {
            format!("Hide {}", item.name)
        };

        let chip = row()
            .key(format!("{key}/leg-chip/{i}"))
            .gap(6.0)
            .px(4.0)
            .py(2.0)
            .radius(4.0)
            .center_y()
            .opacity(if hidden { 0.42 } else { 1.0 })
            .hover_fill(pal.surface_muted)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("button")
            .label(tip.clone())
            .help(tip)
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                toggle_series(st, &k_owned, &name_owned);
            })
            .child(
                el().key(format!("{key}/leg-sw/{i}"))
                    .size(10.0, 10.0)
                    .radius(2.5)
                    .fill(if hidden {
                        pal.border
                    } else {
                        item.color
                    })
                    .a11y_hidden(),
            )
            .child(
                text(item.name.clone())
                    .font(text_px(11.5, 15.0, weight::NORMAL))
                    .color(if hidden { pal.text_faint } else { pal.text_muted })
                    .single_line(),
            );
        wrap = wrap.child(chip);
    }

    wrap
}

/// Layered vector canvas + positioned text/interactive overlays clipped cleanly to `[width, height]`.
pub(crate) fn plot_stage(
    key: &str,
    width: f32,
    height: f32,
    shape: Shape,
    overlays: Vec<El>,
) -> El {
    let mut stage = el()
        .key(format!("{key}/stage"))
        .w(width)
        .h(height)
        .clip_soft(0.0)
        .child(
            canvas(shape.view_box(width, height))
                .key(format!("{key}/canvas"))
                .size(width, height)
                .a11y_hidden(),
        );
    for child in overlays {
        stage = stage.child(child);
    }
    stage
}

/// Outer chart container with optional title, Escape-to-clear-selection, horizontal scroll, and legend.
pub(crate) fn chart_container(
    key: &str,
    title: Option<&str>,
    body: El,
    legend: Option<El>,
    pal: &DiagramPalette,
) -> El {
    let k_esc = key.to_string();
    let mut root = col()
        .key(format!("{key}/root"))
        .w_full()
        .gap(6.0)
        .padding(12.0)
        .fill(pal.card)
        .border(1.0, pal.border_subtle)
        .radius(pal.radius.min(10.0))
        .on_escape(move |st: &mut State, _tx: &mut Tx| {
            clear_unit(st, &k_esc);
        });

    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        root = root.child(
            text(t.to_string())
                .key(format!("{key}/title"))
                .font(title_style())
                .color(pal.text)
                .single_line()
                .truncate(),
        );
    }

    root = root.child(
        el().key(format!("{key}/scroll"))
            .w_full()
            .scroll_x()
            .child(body),
    );

    if let Some(leg) = legend {
        root = root.child(leg);
    }

    root
}

/// Graceful empty-data state rendered by any diagram when its dataset is empty or still streaming.
pub(crate) fn empty_diagram(
    key: &str,
    title: Option<&str>,
    message: &str,
    pal: &DiagramPalette,
) -> El {
    let mut box_el = col()
        .key(format!("{key}/empty"))
        .w_full()
        .min_h(96.0)
        .padding(16.0)
        .gap(4.0)
        .center()
        .fill(pal.card)
        .border(1.0, pal.border_subtle)
        .radius(pal.radius.min(10.0));

    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        box_el = box_el.child(
            text(t.to_string())
                .font(text_sm(weight::MEDIUM))
                .color(pal.text)
                .single_line()
                .truncate(),
        );
    }

    box_el.child(
        text(message.to_string())
            .font(text_xs(weight::NORMAL))
            .color(pal.text_muted),
    )
}
