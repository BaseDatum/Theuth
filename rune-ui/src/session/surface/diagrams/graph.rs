//! Graph diagrams: Graph (layered DAG), GraphDelta, StateMachine, Entities (ER), and TreeDiagram.
//! Lane: `session-surface-diagrams-graphs`.
//! React source:
//! - `crates/desktop/ui/src/components/chat/surface/Graph.tsx`
//! - `crates/desktop/ui/src/components/chat/surface/diagrams/{GraphDelta,StateMachine,Entities,TreeDiagram}.tsx`
//! - `crates/desktop/ui/src/lib/diagram/{elk,path}.ts`, `crates/desktop/ui/src/lib/diagram-theme.ts`

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::TAU;

use rune::{
    Align, Color, Cursor, Cx, El, LineCap, LineJoin, Path, Shape, StrokeStyle, TextStyle, canvas,
    col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::session::surface::parse::{json_value_hash, str_hash};
use crate::theme::{Tok, font, text_px, text_xs, tok, weight};
use crate::theme_kit::chart_palette;

// ---------------------------------------------------------------------------
// Public frozen seam
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);
    let active_hash = active_unit(s, key).map(str_hash);
    rune::memo(
        format!("{key}/memo"),
        (kind, props_hash, dark, active_hash),
        || {
            let t = tok(cx);
            let inner = match kind {
                "Graph" => render_graph(s, t, props, key),
                "GraphDelta" => render_graph_delta(s, t, props, key),
                "StateMachine" => render_state_machine(s, t, props, key),
                "Entities" => render_entities(s, t, props, key),
                "TreeDiagram" | "Tree" => render_tree_diagram(s, t, props, key),
                _ => empty_state(&format!("Unsupported graph diagram kind: {kind}"), t, key),
            };
            col().child(inner)
        },
    )
}

// ---------------------------------------------------------------------------
// Shared diagram tokens, typography, geometry, and interaction helpers
// (pub(crate) so sequence.rs, process.rs, schedule.rs share one consistent engine)
// ---------------------------------------------------------------------------

pub(crate) const FONT_PX: f32 = 13.0;
pub(crate) const LINE_PX: f32 = 17.0;
pub(crate) const SUB_PX: f32 = 11.0;
pub(crate) const TAG_PX: f32 = 10.0;
pub(crate) const LABEL_PX: f32 = 12.0;
pub(crate) const WRAP: usize = 24;
pub(crate) const PAD_X: f32 = 12.0;
pub(crate) const PAD_Y: f32 = 8.0;
pub(crate) const MIN_W: f32 = 64.0;
pub(crate) const MIN_H: f32 = 32.0;
pub(crate) const ICON_W: f32 = 22.0;
pub(crate) const MARGIN: f32 = 12.0;
pub(crate) const TITLE_H: f32 = 24.0;
pub(crate) const NODE_NODE: f32 = 24.0;
pub(crate) const BETWEEN_LAYERS: f32 = 40.0;
pub(crate) const GROUP_PAD_TOP: f32 = 28.0;
pub(crate) const GROUP_PAD_SIDE: f32 = 12.0;
pub(crate) const CORNER_R: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UnitState {
    #[default]
    Default,
    Active,
    Done,
    Danger,
    Muted,
}

impl UnitState {
    pub(crate) fn parse(s: Option<&str>) -> Self {
        match s {
            Some("active") | Some("in_progress") | Some("current") => Self::Active,
            Some("done") | Some("complete") | Some("completed") | Some("success") => Self::Done,
            Some("danger") | Some("error") | Some("blocked") | Some("failed") => Self::Danger,
            Some("muted") | Some("pending") | Some("inactive") => Self::Muted,
            _ => Self::Default,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct UnitPaint {
    pub stroke: Color,
    pub fill: Color,
    pub width: f32,
    pub opacity: f32,
}

/// Exact translation of `paint(state, t)` from `lib/diagram-theme.ts`.
pub(crate) fn unit_paint(state: UnitState, t: &Tok, border_default: bool) -> UnitPaint {
    match state {
        UnitState::Active => UnitPaint {
            stroke: t.fg_accent,
            fill: t.fg_accent.alpha(0.10),
            width: 2.0,
            opacity: 1.0,
        },
        UnitState::Done => UnitPaint {
            stroke: t.status_success_fg,
            fill: t.status_success_fg.alpha(0.12),
            width: 1.25,
            opacity: 1.0,
        },
        UnitState::Danger => UnitPaint {
            stroke: t.status_danger_fg,
            fill: t.status_danger_fg.alpha(0.12),
            width: 1.5,
            opacity: 1.0,
        },
        UnitState::Muted => UnitPaint {
            stroke: t.muted_foreground,
            fill: t.card,
            width: 1.0,
            opacity: 0.5,
        },
        UnitState::Default => UnitPaint {
            stroke: if border_default { t.border } else { t.foreground },
            fill: t.card,
            width: 1.0,
            opacity: 1.0,
        },
    }
}

pub(crate) fn series_palette(t: &Tok) -> [Color; 8] {
    chart_palette(t)
}

pub(crate) fn series_color(t: &Tok, idx: usize) -> Color {
    let p = chart_palette(t);
    p[idx % p.len()]
}

/// Deterministic FNV-1a 64-bit hash for stable keys / fallback ordering.
pub(crate) fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Proportional / monospace character width estimator matching `char-width` in `lib/diagram/chart/text.ts`.
pub(crate) fn text_width(s: &str, font_px: f32, mono: bool) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    if mono {
        return s.chars().count() as f32 * font_px * 0.61;
    }
    let mut units = 0.0f32;
    for ch in s.chars() {
        units += match ch {
            'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 0.30,
            'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '/' | '\\' | '-' => 0.38,
            ' ' => 0.28,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.86,
            'A'..='Z' => 0.66,
            '0'..='9' => 0.58,
            _ if ch.is_ascii() => 0.54,
            _ => 0.90,
        };
    }
    units * font_px
}

/// Word-wrap matching `wrap(text, max = 24)` in `lib/diagram/elk.ts`.
pub(crate) fn wrap_lines(s: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(4);
    let mut out = Vec::new();
    for raw_line in s.split('\n') {
        let mut cur = String::new();
        for word in raw_line.split_whitespace() {
            let cur_len = cur.chars().count();
            let word_len = word.chars().count();
            if cur.is_empty() {
                if word_len <= max_chars {
                    cur.push_str(word);
                } else {
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        chunk.push(ch);
                        if chunk.chars().count() >= max_chars {
                            out.push(std::mem::take(&mut chunk));
                        }
                    }
                    cur = chunk;
                }
            } else if cur_len + 1 + word_len <= max_chars {
                cur.push(' ');
                cur.push_str(word);
            } else {
                out.push(std::mem::take(&mut cur));
                cur.push_str(word);
            }
        }
        if !cur.is_empty() || raw_line.is_empty() {
            out.push(cur);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else if max_chars <= 1 {
        "…".to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

pub(crate) fn mono_style(size: f32, line_height: f32, w: f32) -> TextStyle {
    TextStyle::new(size, w).lh(line_height).family(font::MONO)
}

pub(crate) fn sans_style(size: f32, line_height: f32, w: f32) -> TextStyle {
    text_px(size, line_height, w)
}

// ---------------------------------------------------------------------------
// Interactive unit selection (backed by `State::ui.highlighted`)
// ---------------------------------------------------------------------------

pub(crate) fn sel_state_key(diagram_key: &str) -> String {
    format!("diagram:{diagram_key}")
}

pub(crate) fn active_unit<'a>(s: &'a State, diagram_key: &str) -> Option<&'a str> {
    let k = sel_state_key(diagram_key);
    s.ui.highlighted(&k)
}

pub(crate) fn toggle_unit(s: &mut State, diagram_key: &str, unit_id: &str) {
    let k = sel_state_key(diagram_key);
    if s.ui.highlighted(&k) == Some(unit_id) {
        s.ui.clear_highlighted(&k);
    } else {
        s.ui.set_highlighted(k, unit_id.to_owned());
    }
}

pub(crate) fn clear_unit(s: &mut State, diagram_key: &str) {
    let k = sel_state_key(diagram_key);
    s.ui.clear_highlighted(&k);
}

// ---------------------------------------------------------------------------
// JSON value extraction helpers
// ---------------------------------------------------------------------------

pub(crate) fn str_field<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str()).filter(|s| !s.is_empty())
}

pub(crate) fn f32_field(v: &serde_json::Value, key: &str) -> Option<f32> {
    v.get(key).and_then(|x| x.as_f64()).map(|n| n as f32).filter(|n| n.is_finite())
}

pub(crate) fn bool_field(v: &serde_json::Value, key: &str) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
}

pub(crate) fn array_field<'a>(v: &'a serde_json::Value, key: &str) -> &'a [serde_json::Value] {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

// ---------------------------------------------------------------------------
// Path & Shape geometry helpers
// ---------------------------------------------------------------------------

pub(crate) fn dashed_style(dashes: &[f32]) -> StrokeStyle {
    StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_dash_array(dashes)
}

pub(crate) fn solid_style() -> StrokeStyle {
    StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
}

pub(crate) fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.max(0.0).min(w * 0.5).min(h * 0.5);
    if r <= 0.01 {
        return Path::new()
            .move_to([x, y])
            .line_to([x + w, y])
            .line_to([x + w, y + h])
            .line_to([x, y + h])
            .close();
    }
    Path::new()
        .move_to([x + r, y])
        .line_to([x + w - r, y])
        .quad_to([x + w, y], [x + w, y + r])
        .line_to([x + w, y + h - r])
        .quad_to([x + w, y + h], [x + w - r, y + h])
        .line_to([x + r, y + h])
        .quad_to([x, y + h], [x, y + h - r])
        .line_to([x, y + r])
        .quad_to([x, y], [x + r, y])
        .close()
}

pub(crate) fn circle_path(cx: f32, cy: f32, r: f32) -> Path {
    ellipse_path(cx, cy, r, r)
}

pub(crate) fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
    let steps = 28usize;
    let mut pts = Vec::with_capacity(steps);
    for i in 0..steps {
        let a = (i as f32 / steps as f32) * TAU;
        pts.push([cx + rx * a.cos(), cy + ry * a.sin()]);
    }
    Path::new().polygon(pts)
}

/// Exact port of `roundedPath(pts, r = 8)` in `lib/diagram/path.ts`.
pub(crate) fn rounded_polyline_path(pts: &[[f32; 2]], r: f32) -> Path {
    if pts.is_empty() {
        return Path::new();
    }
    if pts.len() == 1 {
        return Path::new().move_to(pts[0]);
    }
    // Remove consecutive duplicate points
    let mut clean: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if let Some(&last) = clean.last() {
            if (p[0] - last[0]).hypot(p[1] - last[1]) < 0.25 {
                continue;
            }
        }
        clean.push(p);
    }
    if clean.len() < 2 {
        return Path::new().move_to(pts[0]);
    }
    let mut path = Path::new().move_to(clean[0]);
    for i in 1..clean.len() - 1 {
        let prev = clean[i - 1];
        let curr = clean[i];
        let next = clean[i + 1];
        let v1 = [prev[0] - curr[0], prev[1] - curr[1]];
        let v2 = [next[0] - curr[0], next[1] - curr[1]];
        let l1 = v1[0].hypot(v1[1]);
        let l2 = v2[0].hypot(v2[1]);
        if l1 < 0.01 || l2 < 0.01 {
            path = path.line_to(curr);
            continue;
        }
        let rad = r.min(l1 * 0.5).min(l2 * 0.5);
        let p_in = [curr[0] + v1[0] / l1 * rad, curr[1] + v1[1] / l1 * rad];
        let p_out = [curr[0] + v2[0] / l2 * rad, curr[1] + v2[1] / l2 * rad];
        path = path.line_to(p_in).quad_to(curr, p_out);
    }
    path.line_to(*clean.last().unwrap())
}

/// Filled closed triangular arrowhead pointing to `tip` arriving from `from`.
pub(crate) fn arrowhead_closed(tip: [f32; 2], from: [f32; 2], len: f32, half_w: f32) -> Path {
    let dx = tip[0] - from[0];
    let dy = tip[1] - from[1];
    let d = dx.hypot(dy).max(0.001);
    let ux = dx / d;
    let uy = dy / d;
    let bx = tip[0] - ux * len;
    let by = tip[1] - uy * len;
    let px = -uy * half_w;
    let py = ux * half_w;
    Path::new().polygon([[tip[0], tip[1]], [bx + px, by + py], [bx - px, by - py]])
}

/// Open V-chevron arrowhead pointing to `tip` arriving from `from`.
pub(crate) fn arrowhead_open(tip: [f32; 2], from: [f32; 2], len: f32, half_w: f32) -> Path {
    let dx = tip[0] - from[0];
    let dy = tip[1] - from[1];
    let d = dx.hypot(dy).max(0.001);
    let ux = dx / d;
    let uy = dy / d;
    let bx = tip[0] - ux * len;
    let by = tip[1] - uy * len;
    let px = -uy * half_w;
    let py = ux * half_w;
    Path::new()
        .move_to([bx + px, by + py])
        .line_to(tip)
        .line_to([bx - px, by - py])
}

/// Compute polyline midpoint and unit normal (for label placement 8px off stroke).
pub(crate) fn polyline_midpoint(pts: &[[f32; 2]]) -> ([f32; 2], [f32; 2]) {
    if pts.is_empty() {
        return ([0.0, 0.0], [0.0, -1.0]);
    }
    if pts.len() == 1 {
        return (pts[0], [0.0, -1.0]);
    }
    let mut total = 0.0f32;
    let mut segs = Vec::with_capacity(pts.len() - 1);
    for w in pts.windows(2) {
        let l = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        segs.push(l);
        total += l;
    }
    if total < 0.001 {
        return (pts[0], [0.0, -1.0]);
    }
    let target = total * 0.5;
    let mut acc = 0.0f32;
    for (i, &l) in segs.iter().enumerate() {
        if acc + l >= target && l > 0.001 {
            let t = (target - acc) / l;
            let a = pts[i];
            let b = pts[i + 1];
            let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            let dx = (b[0] - a[0]) / l;
            let dy = (b[1] - a[1]) / l;
            // Prefer upward / leftward normal for readability
            let nx = -dy;
            let ny = dx;
            let n = if ny > 0.1 { [-nx, -ny] } else { [nx, ny] };
            return (p, n);
        }
        acc += l;
    }
    let last = *pts.last().unwrap();
    (last, [0.0, -1.0])
}

/// Draw any of the 10 Graph node shapes (`box`, `rounded`, `pill`, `diamond`, `hexagon`, `circle`,
/// `note`, `parallelogram`, `cylinder`, `actor`) into `shape`.
pub(crate) fn draw_node_shape(
    mut shape: Shape,
    kind: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: Color,
    stroke: Color,
    sw: f32,
    opacity: f32,
) -> Shape {
    let fill = fill.alpha(fill.a * opacity);
    let stroke = stroke.alpha(stroke.a * opacity);
    match kind {
        "box" | "rect" => {
            let p = rounded_rect_path(x, y, w, h, 0.0);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Square, stroke)
        }
        "pill" | "stadium" | "start" | "end" => {
            let p = rounded_rect_path(x, y, w, h, h * 0.5);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
        "diamond" | "decision" => {
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            let p = Path::new().polygon([
                [cx, y - 6.0],
                [x + w + 10.0, cy],
                [cx, y + h + 6.0],
                [x - 10.0, cy],
            ]);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
        "hexagon" => {
            let k = 12.0f32.min(h * 0.5);
            let cy = y + h * 0.5;
            let p = Path::new().polygon([
                [x + k, y],
                [x + w - k, y],
                [x + w, cy],
                [x + w - k, y + h],
                [x + k, y + h],
                [x, cy],
            ]);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
        "circle" => {
            let r = w.max(h) * 0.5;
            let p = circle_path(x + w * 0.5, y + h * 0.5, r);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
        "note" => {
            let f = 10.0f32.min(w * 0.35).min(h * 0.35);
            let body = Path::new().polygon([
                [x, y],
                [x + w - f, y],
                [x + w, y + f],
                [x + w, y + h],
                [x, y + h],
            ]);
            let fold = Path::new()
                .move_to([x + w - f, y])
                .line_to([x + w - f, y + f])
                .line_to([x + w, y + f]);
            shape = shape.fill_path(&body, fill);
            shape = shape.stroke_path(&body, sw, LineCap::Round, stroke);
            shape.stroke_path(&fold, sw, LineCap::Round, stroke)
        }
        "parallelogram" | "data" => {
            let k = 10.0f32.min(w * 0.25);
            let p = Path::new().polygon([
                [x + k, y],
                [x + w, y],
                [x + w - k, y + h],
                [x, y + h],
            ]);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
        "cylinder" | "database" => {
            let ry = 5.0f32;
            let rx = w * 0.5;
            let cx = x + rx;
            let body = Path::new()
                .move_to([x, y + ry])
                .line_to([x, y + h - ry])
                .quad_to([cx, y + h + ry], [x + w, y + h - ry])
                .line_to([x + w, y + ry])
                .close();
            let top = ellipse_path(cx, y + ry, rx, ry);
            shape = shape.fill_path(&body, fill);
            shape = shape.stroke_path(&body, sw, LineCap::Round, stroke);
            shape = shape.fill_path(&top, fill);
            shape.stroke_path(&top, sw, LineCap::Round, stroke)
        }
        "actor" => {
            let cx = x + w * 0.5;
            let head = circle_path(cx, y - 6.0, 5.0);
            let body = rounded_rect_path(x, y, w, h, 8.0);
            shape = shape.fill_path(&body, fill);
            shape = shape.stroke_path(&body, sw, LineCap::Round, stroke);
            shape = shape.fill_path(&head, fill);
            shape.stroke_path(&head, sw, LineCap::Round, stroke)
        }
        // Default: "rounded" / "step" / "state"
        _ => {
            let p = rounded_rect_path(x, y, w, h, CORNER_R);
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, sw, LineCap::Round, stroke)
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Rune overlay & chrome helpers
// ---------------------------------------------------------------------------

pub(crate) fn diagram_title(title: &str, t: &Tok, key: &str) -> El {
    text(title)
        .key(format!("{key}-title"))
        .font(sans_style(FONT_PX, LINE_PX, weight::SEMIBOLD))
        .color(t.foreground)
        .truncate()
        .min_w(0.0)
        .pb(4.0)
}

pub(crate) fn diagram_legend(items: &[(String, Color)], t: &Tok, key: &str) -> El {
    if items.is_empty() {
        return el().key(format!("{key}-legend-empty")).size(0.0, 0.0);
    }
    let mut r = row()
        .key(format!("{key}-legend"))
        .flex_wrap()
        .gap(12.0)
        .items_center()
        .pt(6.0);
    for (i, (label, color)) in items.iter().enumerate() {
        let dot = el()
            .key(format!("{key}-leg-dot-{i}"))
            .size(8.0, 8.0)
            .radius(4.0)
            .fill(*color);
        let lbl = text(label.as_str())
            .key(format!("{key}-leg-lbl-{i}"))
            .font(sans_style(SUB_PX, 14.0, weight::NORMAL))
            .color(t.muted_foreground);
        r = r.child(
            row()
                .key(format!("{key}-leg-{i}"))
                .gap(5.0)
                .items_center()
                .child(dot)
                .child(lbl),
        );
    }
    r
}

pub(crate) fn empty_state(msg: &str, t: &Tok, key: &str) -> El {
    el()
        .key(format!("{key}-empty"))
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(t.card)
        .border(1.0, t.border_subtle)
        .child(
            text(msg)
                .key(format!("{key}-empty-txt"))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        )
}

pub(crate) fn pinned_text(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    content: impl Into<String>,
    style: TextStyle,
    color: Color,
    align: Align,
    opacity: f32,
    key: String,
) -> El {
    let mut e = row()
        .key(key)
        .pin(Some(x), Some(y), None, None)
        .size(w.max(1.0), h.max(1.0))
        .center_y();
    let justify = match align {
        Align::Center => e.justify_center(),
        Align::End => e.justify_end(),
        Align::Start => e.justify_start(),
    };
    e = justify.child(
        text(content.into())
            .font(style)
            .color(color.alpha(color.a * opacity))
            .align(align)
            .truncate()
            .min_w(0.0),
    );
    e
}

/// Port of `MaskedLabel` from `lib/diagram/label.tsx`: centered pill with `card` fill mask.
pub(crate) fn masked_label_el(
    cx: f32,
    cy: f32,
    label: &str,
    fg: Color,
    bg: Color,
    font_px: f32,
    mono: bool,
    opacity: f32,
    key: String,
) -> El {
    let tw = text_width(label, font_px, mono) + 10.0;
    let th = font_px + 6.0;
    let style = if mono {
        mono_style(font_px, font_px + 2.0, weight::NORMAL)
    } else {
        sans_style(font_px, font_px + 2.0, weight::NORMAL)
    };
    el()
        .key(key)
        .pin(Some(cx - tw * 0.5), Some(cy - th * 0.5), None, None)
        .size(tw, th)
        .radius(3.0)
        .fill(bg.alpha(bg.a * opacity))
        .center()
        .child(
            text(label)
                .font(style)
                .color(fg.alpha(fg.a * opacity))
                .align(Align::Center)
                .truncate()
                .min_w(0.0),
        )
}

/// Transparent hit target for clicking a diagram unit to highlight its neighborhood.
pub(crate) fn unit_hit_target(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    diagram_key: &str,
    unit_id: &str,
    tooltip: Option<&str>,
    key: String,
) -> El {
    let dk = diagram_key.to_owned();
    let uid = unit_id.to_owned();
    let mut e = el()
        .key(key)
        .pin(Some(x), Some(y), None, None)
        .size(w.max(4.0), h.max(4.0))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, _tx: &mut rune::Tx| {
            toggle_unit(s, &dk, &uid);
        });
    if let Some(tip) = tooltip {
        e = e.help(tip);
    }
    e
}

/// All 25 `GraphIcon` icons from `Graph.tsx`, resolved strictly from `crate::icons`.
pub(crate) fn graph_icon(name: &str, size: f32, color: Color) -> Option<El> {
    let e = match name {
        "server" => icons::server(size, color),
        "database" => icons::database(size, color),
        "cloud" => icons::cloud(size, color),
        "user" => icons::user(size, color),
        "users" => icons::users(size, color),
        "globe" => icons::globe(size, color),
        "lock" => icons::lock(size, color),
        "shield" => icons::shield(size, color),
        "key" => icons::key(size, color),
        "queue" => icons::list_ordered(size, color),
        "cpu" => icons::cpu(size, color),
        "box" => icons::box_icon(size, color),
        "package" => icons::package(size, color),
        "file" => icons::file(size, color),
        "folder" => icons::folder(size, color),
        "terminal" => icons::terminal(size, color),
        "laptop" => icons::laptop(size, color),
        "phone" => icons::phone(size, color),
        "mail" => icons::mail(size, color),
        "clock" => icons::clock(size, color),
        "settings" => icons::settings(size, color),
        "code" => icons::code(size, color),
        "git-branch" | "git_branch" => icons::git_branch(size, color),
        "bot" => icons::bot(size, color),
        "browser" => icons::app_window(size, color),
        _ => return None,
    };
    Some(e)
}

/// Wrap a rendered canvas `Shape` + positioned overlay children in a fixed-size stage
/// whose background click clears active diagram selection.
pub(crate) fn diagram_stage(
    w: f32,
    h: f32,
    shape: Shape,
    overlays: Vec<El>,
    diagram_key: &str,
    key_suffix: &str,
) -> El {
    let dk = diagram_key.to_owned();
    let mut stage = el()
        .key(format!("{diagram_key}-{key_suffix}"))
        .size(w.max(1.0), h.max(1.0))
        .on_press(move |s: &mut State, _tx: &mut rune::Tx| {
            clear_unit(s, &dk);
        })
        .child(
            canvas(shape.view_box(w.max(1.0), h.max(1.0)))
                .key(format!("{diagram_key}-{key_suffix}-canvas"))
                .pin(Some(0.0), Some(0.0), None, None)
                .size(w.max(1.0), h.max(1.0)),
        );
    for ov in overlays {
        stage = stage.child(ov);
    }
    stage
}

// ---------------------------------------------------------------------------
// Deterministic Sugiyama Layered DAG Layout Engine (pure Rust, BTreeMap only)
// Also exposed `pub(crate)` for `process.rs` (`Swimlane`).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Lr,
    Tb,
}

impl Direction {
    pub(crate) fn parse(s: Option<&str>, default: Self) -> Self {
        match s {
            Some("LR") | Some("lr") | Some("RIGHT") | Some("horizontal") => Self::Lr,
            Some("TB") | Some("tb") | Some("DOWN") | Some("vertical") => Self::Tb,
            _ => default,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LayoutPort {
    pub id: String,
    /// Offset from node top-left `(dx, dy)` on left or right side.
    pub left_xy: [f32; 2],
    pub right_xy: [f32; 2],
}

#[derive(Clone, Debug)]
pub(crate) struct LayoutNodeIn {
    pub id: String,
    pub w: f32,
    pub h: f32,
    pub group: Option<String>,
    pub partition: Option<usize>,
    pub ports: Vec<LayoutPort>,
}

#[derive(Clone, Debug)]
pub(crate) struct LayoutGroupIn {
    pub id: String,
    pub label: String,
    pub parent: Option<String>,
    pub style: String, // "zone" | "boundary"
}

#[derive(Clone, Debug)]
pub(crate) struct LayoutEdgeIn {
    pub id: String,
    pub from: String,
    pub to: String,
    pub from_port: Option<String>,
    pub to_port: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlacedNode {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub layer: usize,
    pub partition: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlacedGroup {
    pub id: String,
    pub label: String,
    pub style: String,
    pub depth: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct RoutedEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub points: Vec<[f32; 2]>,
    pub is_self_loop: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PartitionBand {
    pub partition: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct LayoutResult {
    pub width: f32,
    pub height: f32,
    pub nodes: BTreeMap<String, PlacedNode>,
    pub groups: Vec<PlacedGroup>,
    pub edges: Vec<RoutedEdge>,
    pub partitions: Vec<PartitionBand>,
}

/// Run deterministic Sugiyama layered layout.
/// Guarantees identical coordinates on every run (no `HashMap`, no `rand`).
pub(crate) fn layout_sugiyama(
    nodes_in: &[LayoutNodeIn],
    groups_in: &[LayoutGroupIn],
    edges_in: &[LayoutEdgeIn],
    dir: Direction,
    between_layers: f32,
    node_node: f32,
    partition_count: Option<usize>,
    partition_head: f32,
    partition_pad: f32,
) -> LayoutResult {
    if nodes_in.is_empty() {
        return LayoutResult {
            width: MARGIN * 2.0,
            height: MARGIN * 2.0,
            nodes: BTreeMap::new(),
            groups: Vec::new(),
            edges: Vec::new(),
            partitions: Vec::new(),
        };
    }

    // Index nodes deterministically in authored order
    let mut id_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (i, n) in nodes_in.iter().enumerate() {
        id_to_idx.entry(n.id.clone()).or_insert(i);
    }
    let n_count = nodes_in.len();

    // Filter valid edges (tolerate dangling refs like React `Graph.tsx`)
    let mut valid_edges: Vec<(usize, usize, usize)> = Vec::new(); // (edge_idx, u, v)
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); n_count];
    for (ei, e) in edges_in.iter().enumerate() {
        if let (Some(&u), Some(&v)) = (id_to_idx.get(&e.from), id_to_idx.get(&e.to)) {
            if u != v {
                valid_edges.push((ei, u, v));
                out_adj[u].push(v);
            }
        }
    }

    // 1. Deterministic DFS cycle-breaking (mark back-edges as reversed for ranking)
    let mut color = vec![0u8; n_count]; // 0=unvisited, 1=visiting, 2=done
    let mut back_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    fn dfs_cycle(
        u: usize,
        out_adj: &[Vec<usize>],
        color: &mut [u8],
        back_edges: &mut BTreeSet<(usize, usize)>,
    ) {
        color[u] = 1;
        for &v in &out_adj[u] {
            if color[v] == 1 {
                back_edges.insert((u, v));
            } else if color[v] == 0 {
                dfs_cycle(v, out_adj, color, back_edges);
            }
        }
        color[u] = 2;
    }
    for i in 0..n_count {
        if color[i] == 0 {
            dfs_cycle(i, &out_adj, &mut color, &mut back_edges);
        }
    }

    // Build DAG adjacency (reversing back-edges)
    let mut dag_out: Vec<Vec<usize>> = vec![Vec::new(); n_count];
    let mut dag_in: Vec<Vec<usize>> = vec![Vec::new(); n_count];
    let mut indeg = vec![0usize; n_count];
    for &(_, u, v) in &valid_edges {
        let (a, b) = if back_edges.contains(&(u, v)) { (v, u) } else { (u, v) };
        if a != b && !dag_out[a].contains(&b) {
            dag_out[a].push(b);
            dag_in[b].push(a);
            indeg[b] += 1;
        }
    }

    // 2. Longest-path layering via deterministic Kahn topological sort
    let mut layer = vec![0usize; n_count];
    let mut queue: BTreeSet<usize> = BTreeSet::new();
    for i in 0..n_count {
        if indeg[i] == 0 {
            queue.insert(i);
        }
    }
    let mut topo = Vec::with_capacity(n_count);
    while let Some(&u) = queue.iter().next() {
        queue.remove(&u);
        topo.push(u);
        for &v in &dag_out[u] {
            if layer[v] < layer[u] + 1 {
                layer[v] = layer[u] + 1;
            }
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 {
                queue.insert(v);
            }
        }
    }
    // Any nodes left (defensive)
    for i in 0..n_count {
        if !topo.contains(&i) {
            topo.push(i);
        }
    }

    let max_layer = layer.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for i in 0..n_count {
        layers[layer[i]].push(i);
    }

    // 3. Crossing minimization: 6 deterministic barycenter sweeps
    // Keep same-group nodes biased together by adding a small group-index tie-breaker.
    let mut group_order: BTreeMap<String, usize> = BTreeMap::new();
    for (gi, g) in groups_in.iter().enumerate() {
        group_order.insert(g.id.clone(), gi);
    }

    let mut pos_in_layer = vec![0usize; n_count];
    let update_pos = |layers: &[Vec<usize>], pos: &mut [usize]| {
        for l in layers {
            for (p, &u) in l.iter().enumerate() {
                pos[u] = p;
            }
        }
    };
    update_pos(&layers, &mut pos_in_layer);

    for pass in 0..6 {
        let forward = pass % 2 == 0;
        let range: Vec<usize> = if forward {
            (1..=max_layer).collect()
        } else {
            (0..max_layer).rev().collect()
        };
        for l_idx in range {
            let mut scored: Vec<(usize, f32, usize, usize)> = layers[l_idx]
                .iter()
                .map(|&u| {
                    let nbrs = if forward { &dag_in[u] } else { &dag_out[u] };
                    let bary = if nbrs.is_empty() {
                        pos_in_layer[u] as f32
                    } else {
                        let sum: usize = nbrs.iter().map(|&n| pos_in_layer[n]).sum();
                        sum as f32 / nbrs.len() as f32
                    };
                    let grp = nodes_in[u]
                        .group
                        .as_deref()
                        .and_then(|g| group_order.get(g).copied())
                        .unwrap_or(usize::MAX);
                    let part = nodes_in[u].partition.unwrap_or(0);
                    (u, bary, grp, part)
                })
                .collect();
            scored.sort_by(|a, b| {
                a.3.cmp(&b.3)
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            layers[l_idx] = scored.into_iter().map(|x| x.0).collect();
            update_pos(&layers, &mut pos_in_layer);
        }
    }

    // 4. Coordinate assignment
    let mut coords = vec![[0.0f32; 2]; n_count];
    let mut partitions_out: Vec<PartitionBand> = Vec::new();
    let mut total_w;
    let mut total_h;

    if let Some(p_count) = partition_count.filter(|&c| c > 0) {
        // Partitioned swimlane layout:
        // - Direction::Lr => vertical lane columns (x = partition band), steps flow top-to-bottom by layer
        // - Direction::Tb => horizontal lane rows (y = partition band), steps flow left-to-right by layer
        // Wait: match Swimlane.tsx exactly!
        // In Swimlane.tsx:
        //   LR = vertical columns side-by-side (`HEAD` top header, band x/w per lane, ELK RIGHT/DOWN? Wait:
        //        Swimlane.tsx sets `layoutPartitions: true` with `dir = LR` => partitions along X (columns) or Y (rows)?
        //        In Swimlane.tsx: when `dir === "LR"`, each lane is a horizontal band (left header `HEAD`, y/h per lane)
        //        and steps flow left-to-right! When `dir === "TB"`, each lane is a vertical column (top header `HEAD`, x/w per lane)
        //        and steps flow top-to-bottom!
        //        Let's support that exact correspondence: flow axis = main axis (X for LR, Y for TB), lane axis = cross axis!
        let mut layer_main = vec![0.0f32; max_layer + 1];
        for (l_idx, l_nodes) in layers.iter().enumerate() {
            let mut max_m = 48.0f32;
            for &u in l_nodes {
                let m = match dir {
                    Direction::Lr => nodes_in[u].w,
                    Direction::Tb => nodes_in[u].h,
                };
                if m > max_m {
                    max_m = m;
                }
            }
            layer_main[l_idx] = max_m;
        }
        let mut layer_offset = vec![0.0f32; max_layer + 1];
        let mut cursor_m = MARGIN + partition_head + partition_pad;
        for l_idx in 0..=max_layer {
            layer_offset[l_idx] = cursor_m;
            cursor_m += layer_main[l_idx] + between_layers;
        }
        let main_extent = (cursor_m - between_layers + partition_pad + MARGIN).max(200.0);

        // Compute cross-axis extent per partition (handling multiple nodes in same partition & layer)
        let mut part_slots: Vec<BTreeMap<usize, Vec<usize>>> = vec![BTreeMap::new(); p_count];
        for i in 0..n_count {
            let p = nodes_in[i].partition.unwrap_or(0).min(p_count - 1);
            part_slots[p].entry(layer[i]).or_default().push(i);
        }

        let mut part_cross = vec![0.0f32; p_count];
        for p in 0..p_count {
            let mut max_c = 72.0f32;
            for nodes_in_cell in part_slots[p].values() {
                let sum_c: f32 = nodes_in_cell
                    .iter()
                    .map(|&u| match dir {
                        Direction::Lr => nodes_in[u].h,
                        Direction::Tb => nodes_in[u].w,
                    })
                    .sum::<f32>()
                    + node_node * (nodes_in_cell.len().saturating_sub(1) as f32);
                if sum_c + partition_pad * 2.0 > max_c {
                    max_c = sum_c + partition_pad * 2.0;
                }
            }
            part_cross[p] = max_c;
        }

        let mut cross_cursor = MARGIN;
        for p in 0..p_count {
            let band_c = part_cross[p];
            match dir {
                Direction::Lr => {
                    partitions_out.push(PartitionBand {
                        partition: p,
                        x: MARGIN,
                        y: cross_cursor,
                        w: main_extent - MARGIN * 2.0,
                        h: band_c,
                    });
                }
                Direction::Tb => {
                    partitions_out.push(PartitionBand {
                        partition: p,
                        x: cross_cursor,
                        y: MARGIN,
                        w: band_c,
                        h: main_extent - MARGIN * 2.0,
                    });
                }
            }
            for (&l_idx, cell_nodes) in &part_slots[p] {
                let total_cell: f32 = cell_nodes
                    .iter()
                    .map(|&u| match dir {
                        Direction::Lr => nodes_in[u].h,
                        Direction::Tb => nodes_in[u].w,
                    })
                    .sum::<f32>()
                    + node_node * (cell_nodes.len().saturating_sub(1) as f32);
                let mut c_pos = cross_cursor + (band_c - total_cell) * 0.5;
                for &u in cell_nodes {
                    let nw = nodes_in[u].w;
                    let nh = nodes_in[u].h;
                    match dir {
                        Direction::Lr => {
                            let x = layer_offset[l_idx] + (layer_main[l_idx] - nw) * 0.5;
                            coords[u] = [x, c_pos];
                            c_pos += nh + node_node;
                        }
                        Direction::Tb => {
                            let y = layer_offset[l_idx] + (layer_main[l_idx] - nh) * 0.5;
                            coords[u] = [c_pos, y];
                            c_pos += nw + node_node;
                        }
                    }
                }
            }
            cross_cursor += band_c;
        }
        match dir {
            Direction::Lr => {
                total_w = main_extent;
                total_h = cross_cursor + MARGIN;
            }
            Direction::Tb => {
                total_w = cross_cursor + MARGIN;
                total_h = main_extent;
            }
        }
    } else {
        // Standard Sugiyama coordinate assignment
        // Extra spacing if nodes belong to different groups so group padding boxes don't collide
        let has_groups = !groups_in.is_empty();
        let group_extra = if has_groups { GROUP_PAD_TOP + GROUP_PAD_SIDE } else { 0.0 };

        let mut layer_main = vec![0.0f32; max_layer + 1];
        let mut layer_cross = vec![0.0f32; max_layer + 1];
        for (l_idx, l_nodes) in layers.iter().enumerate() {
            let mut max_m = 0.0f32;
            let mut sum_c = 0.0f32;
            let mut prev_grp: Option<&str> = None;
            for (k, &u) in l_nodes.iter().enumerate() {
                let (m, c) = match dir {
                    Direction::Lr => (nodes_in[u].w, nodes_in[u].h),
                    Direction::Tb => (nodes_in[u].h, nodes_in[u].w),
                };
                if m > max_m {
                    max_m = m;
                }
                if k > 0 {
                    let cur_grp = nodes_in[u].group.as_deref();
                    let gap = if cur_grp != prev_grp && (cur_grp.is_some() || prev_grp.is_some()) {
                        node_node + group_extra
                    } else {
                        node_node
                    };
                    sum_c += gap;
                }
                sum_c += c;
                prev_grp = nodes_in[u].group.as_deref();
            }
            layer_main[l_idx] = max_m;
            layer_cross[l_idx] = sum_c;
        }

        let max_cross = layer_cross.iter().copied().fold(0.0f32, f32::max);
        let pad_origin_x = MARGIN + if has_groups { GROUP_PAD_SIDE } else { 0.0 };
        let pad_origin_y = MARGIN + if has_groups { GROUP_PAD_TOP } else { 0.0 };

        let mut main_cursor = match dir {
            Direction::Lr => pad_origin_x,
            Direction::Tb => pad_origin_y,
        };
        let layer_gap = between_layers + if has_groups { GROUP_PAD_SIDE * 1.5 } else { 0.0 };

        for (l_idx, l_nodes) in layers.iter().enumerate() {
            let cross_start = match dir {
                Direction::Lr => pad_origin_y + (max_cross - layer_cross[l_idx]) * 0.5,
                Direction::Tb => pad_origin_x + (max_cross - layer_cross[l_idx]) * 0.5,
            };
            let mut c_cursor = cross_start;
            let mut prev_grp: Option<&str> = None;
            for (k, &u) in l_nodes.iter().enumerate() {
                if k > 0 {
                    let cur_grp = nodes_in[u].group.as_deref();
                    let gap = if cur_grp != prev_grp && (cur_grp.is_some() || prev_grp.is_some()) {
                        node_node + group_extra
                    } else {
                        node_node
                    };
                    c_cursor += gap;
                }
                let nw = nodes_in[u].w;
                let nh = nodes_in[u].h;
                match dir {
                    Direction::Lr => {
                        let x = main_cursor + (layer_main[l_idx] - nw) * 0.5;
                        coords[u] = [x, c_cursor];
                        c_cursor += nh;
                    }
                    Direction::Tb => {
                        let y = main_cursor + (layer_main[l_idx] - nh) * 0.5;
                        coords[u] = [c_cursor, y];
                        c_cursor += nw;
                    }
                }
                prev_grp = nodes_in[u].group.as_deref();
            }
            main_cursor += layer_main[l_idx] + layer_gap;
        }

        let main_end = main_cursor - layer_gap + MARGIN + if has_groups { GROUP_PAD_SIDE } else { 0.0 };
        match dir {
            Direction::Lr => {
                total_w = main_end;
                total_h = pad_origin_y + max_cross + MARGIN + if has_groups { GROUP_PAD_SIDE } else { 0.0 };
            }
            Direction::Tb => {
                total_w = pad_origin_x + max_cross + MARGIN + if has_groups { GROUP_PAD_SIDE } else { 0.0 };
                total_h = main_end;
            }
        }
    }

    // Assemble PlacedNode map
    let mut placed_nodes: BTreeMap<String, PlacedNode> = BTreeMap::new();
    for (i, n) in nodes_in.iter().enumerate() {
        placed_nodes.insert(
            n.id.clone(),
            PlacedNode {
                id: n.id.clone(),
                x: coords[i][0],
                y: coords[i][1],
                w: n.w,
                h: n.h,
                layer: layer[i],
                partition: n.partition,
            },
        );
    }

    // 5. Compute compound group bounding boxes bottom-up (supporting nested parent groups)
    let mut group_depth: BTreeMap<String, usize> = BTreeMap::new();
    let group_map: BTreeMap<String, &LayoutGroupIn> =
        groups_in.iter().map(|g| (g.id.clone(), g)).collect();
    for g in groups_in {
        let mut d = 0usize;
        let mut cur = g.parent.as_deref();
        while let Some(pid) = cur {
            d += 1;
            if d > 8 {
                break;
            }
            cur = group_map.get(pid).and_then(|pg| pg.parent.as_deref());
        }
        group_depth.insert(g.id.clone(), d);
    }

    // Sort deepest groups first so parents enclose their child groups
    let mut group_ids_by_depth: Vec<(usize, usize, String)> = groups_in
        .iter()
        .enumerate()
        .map(|(idx, g)| (group_depth.get(&g.id).copied().unwrap_or(0), idx, g.id.clone()))
        .collect();
    group_ids_by_depth.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut group_boxes: BTreeMap<String, [f32; 4]> = BTreeMap::new(); // [x0, y0, x1, y1]
    for (_, _, gid) in &group_ids_by_depth {
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for (i, n) in nodes_in.iter().enumerate() {
            if n.group.as_deref() == Some(gid.as_str()) {
                x0 = x0.min(coords[i][0]);
                y0 = y0.min(coords[i][1]);
                x1 = x1.max(coords[i][0] + n.w);
                y1 = y1.max(coords[i][1] + n.h);
            }
        }
        for child_g in groups_in {
            if child_g.parent.as_deref() == Some(gid.as_str()) {
                if let Some(&cb) = group_boxes.get(&child_g.id) {
                    x0 = x0.min(cb[0]);
                    y0 = y0.min(cb[1]);
                    x1 = x1.max(cb[2]);
                    y1 = y1.max(cb[3]);
                }
            }
        }
        if x0.is_finite() {
            let bx0 = x0 - GROUP_PAD_SIDE;
            let by0 = y0 - GROUP_PAD_TOP;
            let bx1 = x1 + GROUP_PAD_SIDE;
            let by1 = y1 + GROUP_PAD_SIDE;
            group_boxes.insert(gid.clone(), [bx0, by0, bx1, by1]);
        }
    }

    // Normalize coordinates so min x/y >= MARGIN
    let mut min_x = MARGIN;
    let mut min_y = MARGIN;
    for pn in placed_nodes.values() {
        min_x = min_x.min(pn.x);
        min_y = min_y.min(pn.y);
    }
    for b in group_boxes.values() {
        min_x = min_x.min(b[0]);
        min_y = min_y.min(b[1]);
    }
    let shift_x = if min_x < MARGIN { MARGIN - min_x } else { 0.0 };
    let shift_y = if min_y < MARGIN { MARGIN - min_y } else { 0.0 };
    if shift_x > 0.0 || shift_y > 0.0 {
        for pn in placed_nodes.values_mut() {
            pn.x += shift_x;
            pn.y += shift_y;
        }
        for b in group_boxes.values_mut() {
            b[0] += shift_x;
            b[1] += shift_y;
            b[2] += shift_x;
            b[3] += shift_y;
        }
        for pb in &mut partitions_out {
            pb.x += shift_x;
            pb.y += shift_y;
        }
        total_w += shift_x;
        total_h += shift_y;
    }

    let mut placed_groups: Vec<PlacedGroup> = Vec::new();
    for g in groups_in {
        if let Some(&b) = group_boxes.get(&g.id) {
            total_w = total_w.max(b[2] + MARGIN);
            total_h = total_h.max(b[3] + MARGIN);
            placed_groups.push(PlacedGroup {
                id: g.id.clone(),
                label: g.label.clone(),
                style: g.style.clone(),
                depth: group_depth.get(&g.id).copied().unwrap_or(0),
                x: b[0],
                y: b[1],
                w: (b[2] - b[0]).max(40.0),
                h: (b[3] - b[1]).max(40.0),
            });
        }
    }
    // Paint outer groups before inner groups
    placed_groups.sort_by(|a, b| a.depth.cmp(&b.depth));

    // Build port lookup map
    let mut node_ports: BTreeMap<(String, String), ([f32; 2], [f32; 2])> = BTreeMap::new();
    for n in nodes_in {
        for p in &n.ports {
            node_ports.insert((n.id.clone(), p.id.clone()), (p.left_xy, p.right_xy));
        }
    }

    // 6. Orthogonal edge routing with self-loops, back-edge detours, and multi-edge spread
    let mut pair_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut pair_seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for e in edges_in {
        let k = if e.from <= e.to {
            (e.from.clone(), e.to.clone())
        } else {
            (e.to.clone(), e.from.clone())
        };
        *pair_counts.entry(k).or_insert(0) += 1;
    }

    let mut routed_edges = Vec::with_capacity(edges_in.len());
    for e in edges_in {
        let (Some(sn), Some(tn)) = (placed_nodes.get(&e.from), placed_nodes.get(&e.to)) else {
            continue;
        };

        let pk = if e.from <= e.to {
            (e.from.clone(), e.to.clone())
        } else {
            (e.to.clone(), e.from.clone())
        };
        let total_pair = pair_counts.get(&pk).copied().unwrap_or(1);
        let seen_idx = *pair_seen.entry(pk).and_modify(|c| *c += 1).or_insert(0);
        let spread = if total_pair > 1 {
            (seen_idx as f32 - (total_pair as f32 - 1.0) * 0.5) * 14.0
        } else {
            0.0
        };

        if e.from == e.to {
            // Self-loop above top-right corner of the node
            let loop_h = 22.0 + seen_idx as f32 * 14.0;
            let sx = sn.x + sn.w * 0.35;
            let tx = sn.x + sn.w * 0.65;
            let sy = sn.y;
            let pts = vec![
                [sx, sy],
                [sx, sy - loop_h],
                [tx, sy - loop_h],
                [tx, sy],
            ];
            routed_edges.push(RoutedEdge {
                id: e.id.clone(),
                from: e.from.clone(),
                to: e.to.clone(),
                points: pts,
                is_self_loop: true,
            });
            continue;
        }

        // Field-level ports (used by Entities)
        let s_port = e
            .from_port
            .as_ref()
            .and_then(|pid| node_ports.get(&(e.from.clone(), pid.clone())).copied());
        let t_port = e
            .to_port
            .as_ref()
            .and_then(|pid| node_ports.get(&(e.to.clone(), pid.clone())).copied());

        let pts = match dir {
            Direction::Lr => {
                let forward = tn.x >= sn.x + sn.w * 0.5;
                if forward {
                    let p0 = if let Some((_, rxy)) = s_port {
                        [sn.x + rxy[0], sn.y + rxy[1]]
                    } else {
                        [sn.x + sn.w, sn.y + sn.h * 0.5 + spread * 0.5]
                    };
                    let p1 = if let Some((lxy, _)) = t_port {
                        [tn.x + lxy[0], tn.y + lxy[1]]
                    } else {
                        [tn.x, tn.y + tn.h * 0.5 + spread * 0.5]
                    };
                    if (p0[1] - p1[1]).abs() < 1.5 {
                        vec![p0, p1]
                    } else {
                        let mid_x = (p0[0] + p1[0]) * 0.5 + spread * 0.6;
                        vec![p0, [mid_x, p0[1]], [mid_x, p1[1]], p1]
                    }
                } else {
                    // Back-edge: route below both nodes cleanly
                    let p0 = if let Some((lxy, _)) = s_port {
                        [sn.x + lxy[0], sn.y + lxy[1]]
                    } else {
                        [sn.x + sn.w * 0.5 + spread * 0.5, sn.y + sn.h]
                    };
                    let p1 = if let Some((_, rxy)) = t_port {
                        [tn.x + rxy[0], tn.y + rxy[1]]
                    } else {
                        [tn.x + tn.w * 0.5 + spread * 0.5, tn.y + tn.h]
                    };
                    let detour_y = (sn.y + sn.h).max(tn.y + tn.h) + 20.0 + spread.abs();
                    total_h = total_h.max(detour_y + MARGIN);
                    if s_port.is_some() || t_port.is_some() {
                        let out_x = p0[0] - 16.0;
                        let in_x = p1[0] + 16.0;
                        vec![p0, [out_x, p0[1]], [out_x, detour_y], [in_x, detour_y], [in_x, p1[1]], p1]
                    } else {
                        vec![p0, [p0[0], detour_y], [p1[0], detour_y], p1]
                    }
                }
            }
            Direction::Tb => {
                let forward = tn.y >= sn.y + sn.h * 0.5;
                if forward {
                    let p0 = [sn.x + sn.w * 0.5 + spread * 0.5, sn.y + sn.h];
                    let p1 = [tn.x + tn.w * 0.5 + spread * 0.5, tn.y];
                    if (p0[0] - p1[0]).abs() < 1.5 {
                        vec![p0, p1]
                    } else {
                        let mid_y = (p0[1] + p1[1]) * 0.5 + spread * 0.6;
                        vec![p0, [p0[0], mid_y], [p1[0], mid_y], p1]
                    }
                } else {
                    // Back-edge: route to the right of both nodes
                    let p0 = [sn.x + sn.w, sn.y + sn.h * 0.5 + spread * 0.5];
                    let p1 = [tn.x + tn.w, tn.y + tn.h * 0.5 + spread * 0.5];
                    let detour_x = (sn.x + sn.w).max(tn.x + tn.w) + 22.0 + spread.abs();
                    total_w = total_w.max(detour_x + MARGIN);
                    vec![p0, [detour_x, p0[1]], [detour_x, p1[1]], p1]
                }
            }
        };

        routed_edges.push(RoutedEdge {
            id: e.id.clone(),
            from: e.from.clone(),
            to: e.to.clone(),
            points: pts,
            is_self_loop: false,
        });
    }

    // Ensure self-loops above top edge are inside viewport by shifting down if needed
    let mut min_edge_y = MARGIN;
    for re in &routed_edges {
        for p in &re.points {
            min_edge_y = min_edge_y.min(p[1]);
        }
    }
    if min_edge_y < MARGIN {
        let dy = MARGIN - min_edge_y;
        for pn in placed_nodes.values_mut() {
            pn.y += dy;
        }
        for pg in &mut placed_groups {
            pg.y += dy;
        }
        for pb in &mut partitions_out {
            pb.y += dy;
        }
        for re in &mut routed_edges {
            for p in &mut re.points {
                p[1] += dy;
            }
        }
        total_h += dy;
    }

    LayoutResult {
        width: total_w.ceil(),
        height: total_h.ceil(),
        nodes: placed_nodes,
        groups: placed_groups,
        edges: routed_edges,
        partitions: partitions_out,
    }
}

// ---------------------------------------------------------------------------
// 1. Graph (`Graph.tsx`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct GraphNode {
    id: String,
    label: String,
    sub: Option<String>,
    kind: String,
    icon: Option<String>,
    group: Option<String>,
    state: UnitState,
    w: f32,
    h: f32,
    lines: Vec<String>,
}

#[derive(Clone, Debug)]
struct GraphEdge {
    id: String,
    from: String,
    to: String,
    label: Option<String>,
    style: String,  // "solid" | "dashed" | "dotted"
    arrows: String, // "end" | "both" | "none"
    state: UnitState,
}

fn measure_graph_node(label: &str, sub: Option<&str>, kind: &str, has_icon: bool) -> (f32, f32, Vec<String>) {
    let lines = wrap_lines(label, WRAP);
    let max_line_w = lines
        .iter()
        .map(|l| text_width(l, FONT_PX, false))
        .fold(0.0f32, f32::max);
    let sub_w = sub.map(|s| text_width(s, SUB_PX, true)).unwrap_or(0.0);
    let icon_pad = if has_icon { ICON_W } else { 0.0 };
    let mut w = (max_line_w.max(sub_w) + icon_pad + PAD_X * 2.0).max(MIN_W);
    let mut h = (lines.len() as f32 * LINE_PX
        + if sub.is_some() { SUB_PX + 4.0 } else { 0.0 }
        + PAD_Y * 2.0)
        .max(MIN_H);
    if kind == "circle" {
        let d = w.max(h);
        w = d;
        h = d;
    } else if kind == "cylinder" {
        h += 8.0;
    } else if kind == "diamond" {
        w += 12.0;
        h += 6.0;
    } else if kind == "hexagon" {
        w += 16.0;
    }
    (w.ceil(), h.ceil(), lines)
}

fn parse_graph_nodes(v: &serde_json::Value) -> Vec<GraphNode> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (idx, item) in array_field(v, "nodes").iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("n{idx}"));
        if !seen.insert(id.clone()) {
            continue;
        }
        let label = str_field(item, "label").unwrap_or(&id).to_owned();
        let sub = str_field(item, "sub")
            .or_else(|| str_field(item, "detail"))
            .map(str::to_owned);
        let kind = str_field(item, "kind")
            .or_else(|| str_field(item, "shape"))
            .unwrap_or("rounded")
            .to_owned();
        let icon = str_field(item, "icon").map(str::to_owned);
        let group = str_field(item, "group").map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        let (w, h, lines) = measure_graph_node(&label, sub.as_deref(), &kind, icon.is_some());
        out.push(GraphNode {
            id,
            label,
            sub,
            kind,
            icon,
            group,
            state,
            w,
            h,
            lines,
        });
    }
    out
}

fn parse_graph_groups(v: &serde_json::Value) -> Vec<LayoutGroupIn> {
    let mut out = Vec::new();
    for (idx, item) in array_field(v, "groups").iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("g{idx}"));
        let label = str_field(item, "label").unwrap_or(&id).to_owned();
        let parent = str_field(item, "parent").map(str::to_owned);
        let style = str_field(item, "style").unwrap_or("zone").to_owned();
        out.push(LayoutGroupIn {
            id,
            label,
            parent,
            style,
        });
    }
    out
}

fn parse_graph_edges(v: &serde_json::Value) -> Vec<GraphEdge> {
    let mut out = Vec::new();
    for (idx, item) in array_field(v, "edges").iter().enumerate() {
        let (Some(from), Some(to)) = (str_field(item, "from"), str_field(item, "to")) else {
            continue;
        };
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("e{idx}:{from}->{to}"));
        let label = str_field(item, "label").map(str::to_owned);
        let style = str_field(item, "style").unwrap_or("solid").to_owned();
        let arrows = str_field(item, "arrows").unwrap_or("end").to_owned();
        let state = UnitState::parse(str_field(item, "state"));
        out.push(GraphEdge {
            id,
            from: from.to_owned(),
            to: to.to_owned(),
            label,
            style,
            arrows,
            state,
        });
    }
    out
}

fn edge_stroke_style(style: &str) -> StrokeStyle {
    match style {
        "dashed" => dashed_style(&[6.0, 4.0]),
        "dotted" => dashed_style(&[2.0, 4.0]),
        _ => solid_style(),
    }
}

fn edge_color(state: UnitState, t: &Tok) -> Color {
    match state {
        UnitState::Active => t.fg_accent,
        UnitState::Done => t.status_success_fg,
        UnitState::Danger => t.status_danger_fg,
        UnitState::Muted => t.muted_foreground,
        UnitState::Default => t.muted_foreground,
    }
}

fn render_graph_scene(
    nodes: &[GraphNode],
    groups: &[LayoutGroupIn],
    edges: &[GraphEdge],
    layout: &LayoutResult,
    t: &Tok,
    active: Option<&str>,
    diagram_key: &str,
    suffix: &str,
    node_state_override: Option<&BTreeMap<String, UnitState>>,
    edge_state_override: Option<&BTreeMap<String, UnitState>>,
    panel_border: Option<&str>,
) -> El {
    // Compute highlighted neighborhood when a node or edge is selected
    let mut lit_nodes: BTreeSet<String> = BTreeSet::new();
    let mut lit_edges: BTreeSet<String> = BTreeSet::new();
    if let Some(sel) = active {
        if nodes.iter().any(|n| n.id == sel) {
            lit_nodes.insert(sel.to_owned());
            for e in edges {
                if e.from == sel || e.to == sel {
                    lit_edges.insert(e.id.clone());
                    lit_nodes.insert(e.from.clone());
                    lit_nodes.insert(e.to.clone());
                }
            }
        } else if let Some(e) = edges.iter().find(|e| e.id == sel) {
            lit_edges.insert(e.id.clone());
            lit_nodes.insert(e.from.clone());
            lit_nodes.insert(e.to.clone());
        }
    }
    let has_focus = !lit_nodes.is_empty() || !lit_edges.is_empty();

    let pad_top = if panel_border.is_some() { 24.0 } else { 0.0 };
    let w = layout.width;
    let h = layout.height + pad_top;

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    if let Some(panel_title) = panel_border {
        let frame = rounded_rect_path(1.0, 1.0, w - 2.0, h - 2.0, 8.0);
        shape = shape.fill_path(&frame, t.card.alpha(0.35));
        shape = shape.stroke_path_styled(&frame, 1.0, &dashed_style(&[2.0, 4.0]), t.border);
        overlays.push(pinned_text(
            12.0,
            4.0,
            w - 24.0,
            18.0,
            panel_title,
            sans_style(SUB_PX, 15.0, weight::SEMIBOLD),
            t.muted_foreground,
            Align::Start,
            1.0,
            format!("{diagram_key}-{suffix}-ptitle"),
        ));
    }

    // 1. Groups
    for (gi, g) in layout.groups.iter().enumerate() {
        let gp = rounded_rect_path(g.x, g.y + pad_top, g.w, g.h, 8.0);
        if g.style == "boundary" {
            shape = shape.stroke_path_styled(&gp, 1.0, &dashed_style(&[4.0, 4.0]), t.border_strong);
        } else {
            shape = shape.fill_path(&gp, t.muted.alpha(0.28));
            shape = shape.stroke_path(&gp, 1.0, LineCap::Round, t.border);
        }
        overlays.push(pinned_text(
            g.x + 10.0,
            g.y + pad_top + 6.0,
            (g.w - 20.0).max(20.0),
            16.0,
            g.label.as_str(),
            sans_style(SUB_PX, 14.0, weight::MEDIUM),
            t.muted_foreground,
            Align::Start,
            1.0,
            format!("{diagram_key}-{suffix}-grp-{gi}"),
        ));
    }

    // Map edges by id for fast lookup
    let edge_meta: BTreeMap<&str, &GraphEdge> = edges.iter().map(|e| (e.id.as_str(), e)).collect();

    // 2. Edges
    for (ei, re) in layout.edges.iter().enumerate() {
        let Some(em) = edge_meta.get(re.id.as_str()) else {
            continue;
        };
        let eff_state = edge_state_override
            .and_then(|m| m.get(&re.id).copied())
            .unwrap_or(em.state);
        let is_lit = !has_focus || lit_edges.contains(&re.id);
        let op = if is_lit { 1.0 } else { 0.22 };
        let col = if active.is_some() && lit_edges.contains(&re.id) && eff_state == UnitState::Default {
            t.fg_accent
        } else {
            edge_color(eff_state, t)
        };
        let sw = if eff_state == UnitState::Active || (active.is_some() && lit_edges.contains(&re.id)) {
            1.75
        } else {
            1.25
        };

        let pts: Vec<[f32; 2]> = re.points.iter().map(|p| [p[0], p[1] + pad_top]).collect();
        let path = rounded_polyline_path(&pts, CORNER_R);
        let st = edge_stroke_style(&em.style);
        shape = shape.stroke_path_styled(&path, sw, &st, col.alpha(col.a * op));

        if pts.len() >= 2 {
            let n = pts.len();
            if em.arrows == "end" || em.arrows == "both" {
                let ah = arrowhead_closed(pts[n - 1], pts[n - 2], 7.0, 3.8);
                shape = shape.fill_path(&ah, col.alpha(col.a * op));
            }
            if em.arrows == "both" {
                let ah = arrowhead_closed(pts[0], pts[1], 7.0, 3.8);
                shape = shape.fill_path(&ah, col.alpha(col.a * op));
            }
            if let Some(lbl) = &em.label {
                let (mid, norm) = polyline_midpoint(&pts);
                let lx = mid[0] + norm[0] * 8.0;
                let ly = mid[1] + norm[1] * 8.0;
                overlays.push(masked_label_el(
                    lx,
                    ly,
                    lbl,
                    if is_lit { t.foreground } else { t.muted_foreground },
                    t.card,
                    SUB_PX,
                    false,
                    op,
                    format!("{diagram_key}-{suffix}-elbl-{ei}"),
                ));
            }
        }
    }

    // 3. Nodes
    for (ni, n) in nodes.iter().enumerate() {
        let Some(pn) = layout.nodes.get(&n.id) else {
            continue;
        };
        let eff_state = node_state_override
            .and_then(|m| m.get(&n.id).copied())
            .unwrap_or(n.state);
        let is_selected = active == Some(n.id.as_str());
        let is_lit = !has_focus || lit_nodes.contains(&n.id);
        let mut p = unit_paint(eff_state, t, false);
        if is_selected {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };
        let nx = pn.x;
        let ny = pn.y + pad_top;
        shape = draw_node_shape(shape, &n.kind, nx, ny, pn.w, pn.h, p.fill, p.stroke, p.width, op);

        // Node content (icon + wrapped label + optional mono sublabel)
        let content_x = nx + PAD_X + if n.icon.is_some() { ICON_W } else { 0.0 };
        let content_w = (pn.w - PAD_X * 2.0 - if n.icon.is_some() { ICON_W } else { 0.0 }).max(16.0);
        let text_block_h = n.lines.len() as f32 * LINE_PX + if n.sub.is_some() { SUB_PX + 3.0 } else { 0.0 };
        let y_top = ny + (pn.h - text_block_h) * 0.5 + if n.kind == "cylinder" { 3.0 } else { 0.0 };

        if let Some(icon_name) = &n.icon {
            if let Some(ic) = graph_icon(icon_name, 14.0, p.stroke.alpha(p.stroke.a * op)) {
                overlays.push(
                    el()
                        .key(format!("{diagram_key}-{suffix}-nic-{ni}"))
                        .pin(Some(nx + PAD_X), Some(ny + (pn.h - 14.0) * 0.5), None, None)
                        .size(14.0, 14.0)
                        .center()
                        .child(ic),
                );
            }
        }

        let align = if n.icon.is_some() { Align::Start } else { Align::Center };
        for (li, line) in n.lines.iter().enumerate() {
            overlays.push(pinned_text(
                content_x,
                y_top + li as f32 * LINE_PX,
                content_w,
                LINE_PX,
                line.as_str(),
                sans_style(FONT_PX, LINE_PX, weight::MEDIUM),
                t.foreground,
                align,
                op,
                format!("{diagram_key}-{suffix}-nl-{ni}-{li}"),
            ));
        }

        if let Some(sub) = &n.sub {
            overlays.push(pinned_text(
                content_x,
                y_top + n.lines.len() as f32 * LINE_PX + 2.0,
                content_w,
                SUB_PX + 2.0,
                sub.as_str(),
                mono_style(SUB_PX, SUB_PX + 2.0, weight::NORMAL),
                t.muted_foreground,
                align,
                op,
                format!("{diagram_key}-{suffix}-nsub-{ni}"),
            ));
        }

        let tip = match &n.sub {
            Some(s) => format!("{} — {}", n.label, s),
            None => n.label.clone(),
        };
        overlays.push(unit_hit_target(
            nx,
            ny,
            pn.w,
            pn.h,
            diagram_key,
            &n.id,
            Some(&tip),
            format!("{diagram_key}-{suffix}-nhit-{ni}"),
        ));
    }

    let _ = groups;
    diagram_stage(w, h, shape, overlays, diagram_key, suffix)
}

fn render_graph(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let nodes = parse_graph_nodes(props);
    if nodes.is_empty() {
        return empty_state("Empty graph", t, key);
    }
    let groups = parse_graph_groups(props);
    let edges = parse_graph_edges(props);
    let dir = Direction::parse(str_field(props, "direction"), Direction::Lr);
    let title = str_field(props, "title");

    let nodes_in: Vec<LayoutNodeIn> = nodes
        .iter()
        .map(|n| LayoutNodeIn {
            id: n.id.clone(),
            w: n.w,
            h: n.h,
            group: n.group.clone(),
            partition: None,
            ports: Vec::new(),
        })
        .collect();
    let edges_in: Vec<LayoutEdgeIn> = edges
        .iter()
        .map(|e| LayoutEdgeIn {
            id: e.id.clone(),
            from: e.from.clone(),
            to: e.to.clone(),
            from_port: None,
            to_port: None,
        })
        .collect();

    let layout = layout_sugiyama(
        &nodes_in,
        &groups,
        &edges_in,
        dir,
        BETWEEN_LAYERS,
        NODE_NODE,
        None,
        0.0,
        0.0,
    );

    let active = active_unit(s, key);
    let stage = render_graph_scene(
        &nodes, &groups, &edges, &layout, t, active, key, "graph", None, None, None,
    );

    // Optional legend if any state accents are present
    let mut legend_items: Vec<(String, Color)> = Vec::new();
    if nodes.iter().any(|n| n.state == UnitState::Active) || edges.iter().any(|e| e.state == UnitState::Active) {
        legend_items.push(("Active".to_owned(), t.fg_accent));
    }
    if nodes.iter().any(|n| n.state == UnitState::Done) || edges.iter().any(|e| e.state == UnitState::Done) {
        legend_items.push(("Done".to_owned(), t.status_success_fg));
    }
    if nodes.iter().any(|n| n.state == UnitState::Danger) || edges.iter().any(|e| e.state == UnitState::Danger) {
        legend_items.push(("Issue".to_owned(), t.status_danger_fg));
    }

    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root = root.child(stage);
    if !legend_items.is_empty() {
        root = root.child(diagram_legend(&legend_items, t, key));
    }
    root
}

// ---------------------------------------------------------------------------
// 2. GraphDelta (`diagrams/GraphDelta.tsx`)
// ---------------------------------------------------------------------------

fn render_graph_delta(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let before_val = props.get("before").unwrap_or(&serde_json::Value::Null);
    let after_val = props.get("after").unwrap_or(&serde_json::Value::Null);
    let before_nodes = parse_graph_nodes(before_val);
    let after_nodes = parse_graph_nodes(after_val);
    let before_edges = parse_graph_edges(before_val);
    let after_edges = parse_graph_edges(after_val);
    let before_groups = parse_graph_groups(before_val);
    let after_groups = parse_graph_groups(after_val);

    if before_nodes.is_empty() && after_nodes.is_empty() {
        return empty_state("Empty graph delta", t, key);
    }

    let dir = Direction::parse(str_field(props, "direction"), Direction::Lr);
    let title = str_field(props, "title");

    // Union nodes, groups, edges once so surviving nodes keep identical coordinates on both panels
    let b_node_map: BTreeMap<String, &GraphNode> =
        before_nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let a_node_map: BTreeMap<String, &GraphNode> =
        after_nodes.iter().map(|n| (n.id.clone(), n)).collect();

    let mut union_nodes: Vec<LayoutNodeIn> = Vec::new();
    let mut seen_n = BTreeSet::new();
    for n in before_nodes.iter().chain(after_nodes.iter()) {
        if seen_n.insert(n.id.clone()) {
            let bw = b_node_map.get(&n.id).map(|x| x.w).unwrap_or(0.0);
            let bh = b_node_map.get(&n.id).map(|x| x.h).unwrap_or(0.0);
            let aw = a_node_map.get(&n.id).map(|x| x.w).unwrap_or(0.0);
            let ah = a_node_map.get(&n.id).map(|x| x.h).unwrap_or(0.0);
            let grp = a_node_map
                .get(&n.id)
                .and_then(|x| x.group.clone())
                .or_else(|| b_node_map.get(&n.id).and_then(|x| x.group.clone()));
            union_nodes.push(LayoutNodeIn {
                id: n.id.clone(),
                w: bw.max(aw),
                h: bh.max(ah),
                group: grp,
                partition: None,
                ports: Vec::new(),
            });
        }
    }

    let mut union_groups: Vec<LayoutGroupIn> = Vec::new();
    let mut seen_g = BTreeSet::new();
    for g in before_groups.iter().chain(after_groups.iter()) {
        if seen_g.insert(g.id.clone()) {
            union_groups.push(g.clone());
        }
    }

    let edge_sig = |e: &GraphEdge| format!("{}->{}::{}", e.from, e.to, e.label.as_deref().unwrap_or(""));
    let b_edge_sigs: BTreeSet<String> = before_edges.iter().map(edge_sig).collect();
    let a_edge_sigs: BTreeSet<String> = after_edges.iter().map(edge_sig).collect();

    let mut union_edges: Vec<LayoutEdgeIn> = Vec::new();
    let mut seen_e = BTreeSet::new();
    for e in before_edges.iter().chain(after_edges.iter()) {
        if seen_e.insert(e.id.clone()) {
            union_edges.push(LayoutEdgeIn {
                id: e.id.clone(),
                from: e.from.clone(),
                to: e.to.clone(),
                from_port: None,
                to_port: None,
            });
        }
    }

    let union_layout = layout_sugiyama(
        &union_nodes,
        &union_groups,
        &union_edges,
        dir,
        BETWEEN_LAYERS,
        NODE_NODE,
        None,
        0.0,
        0.0,
    );

    // Diff classification: added (done/green), removed (danger/red), modified (active/accent)
    let mut before_n_override: BTreeMap<String, UnitState> = BTreeMap::new();
    let mut after_n_override: BTreeMap<String, UnitState> = BTreeMap::new();
    let mut ledger: Vec<(&'static str, String, Color)> = Vec::new();

    for n in &after_nodes {
        if let Some(bn) = b_node_map.get(&n.id) {
            let mut changed = Vec::new();
            if bn.label != n.label {
                changed.push("label");
            }
            if bn.kind != n.kind {
                changed.push("kind");
            }
            if bn.group != n.group {
                changed.push("group");
            }
            if bn.sub != n.sub {
                changed.push("sub");
            }
            if !changed.is_empty() {
                before_n_override.insert(n.id.clone(), UnitState::Active);
                after_n_override.insert(n.id.clone(), UnitState::Active);
                ledger.push((
                    "~",
                    format!("{} ({})", n.label, changed.join(", ")),
                    t.fg_accent,
                ));
            }
        } else {
            after_n_override.insert(n.id.clone(), UnitState::Done);
            ledger.push(("+", n.label.clone(), t.status_success_fg));
        }
    }
    for bn in &before_nodes {
        if !a_node_map.contains_key(&bn.id) {
            before_n_override.insert(bn.id.clone(), UnitState::Danger);
            ledger.push(("−", bn.label.clone(), t.status_danger_fg));
        }
    }

    let mut before_e_override: BTreeMap<String, UnitState> = BTreeMap::new();
    let mut after_e_override: BTreeMap<String, UnitState> = BTreeMap::new();
    for e in &before_edges {
        if !a_edge_sigs.contains(&edge_sig(e)) {
            before_e_override.insert(e.id.clone(), UnitState::Danger);
        }
    }
    for e in &after_edges {
        if !b_edge_sigs.contains(&edge_sig(e)) {
            after_e_override.insert(e.id.clone(), UnitState::Done);
        }
    }

    let active = active_unit(s, key);
    let before_panel = render_graph_scene(
        &before_nodes,
        &before_groups,
        &before_edges,
        &union_layout,
        t,
        active,
        key,
        "before",
        Some(&before_n_override),
        Some(&before_e_override),
        Some("Before"),
    );
    let after_panel = render_graph_scene(
        &after_nodes,
        &after_groups,
        &after_edges,
        &union_layout,
        t,
        active,
        key,
        "after",
        Some(&after_n_override),
        Some(&after_e_override),
        Some("After"),
    );

    let panels = row()
        .key(format!("{key}-panels"))
        .gap(24.0)
        .items_start()
        .child(before_panel)
        .child(after_panel);

    let mut root = col().key(format!("{key}-root")).gap(8.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root = root.child(panels);

    if !ledger.is_empty() {
        let mut led = row()
            .key(format!("{key}-ledger"))
            .flex_wrap()
            .gap(12.0)
            .items_center()
            .pt(2.0);
        for (i, (sym, desc, color)) in ledger.iter().enumerate() {
            led = led.child(
                row()
                    .key(format!("{key}-led-{i}"))
                    .gap(4.0)
                    .items_center()
                    .child(
                        text(*sym)
                            .font(mono_style(SUB_PX, 16.0, weight::BOLD))
                            .color(*color),
                    )
                    .child(
                        text(desc.as_str())
                            .font(sans_style(SUB_PX, 16.0, weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            );
        }
        root = root.child(led);
    }

    root
}

// ---------------------------------------------------------------------------
// 3. StateMachine (`diagrams/StateMachine.tsx`)
// ---------------------------------------------------------------------------

const SM_DOT: f32 = 16.0;
const SM_FINAL: f32 = 20.0;

#[derive(Clone, Debug)]
struct SmState {
    id: String,
    label: String,
    sub: Option<String>,
    kind: String, // "state" | "initial" | "final" | "choice"
    state: UnitState,
    w: f32,
    h: f32,
    lines: Vec<String>,
}

#[derive(Clone, Debug)]
struct SmTransition {
    id: String,
    from: String,
    to: String,
    label: Option<String>,
    state: UnitState,
}

fn render_state_machine(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_states = array_field(props, "states");
    if raw_states.is_empty() {
        return empty_state("Empty state machine", t, key);
    }
    let dir = Direction::parse(str_field(props, "direction"), Direction::Lr);
    let title = str_field(props, "title");

    let mut states: Vec<SmState> = Vec::new();
    let mut seen = BTreeSet::new();
    for (idx, item) in raw_states.iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("s{idx}"));
        if !seen.insert(id.clone()) {
            continue;
        }
        let kind = str_field(item, "kind").unwrap_or("state").to_owned();
        let label = str_field(item, "label").unwrap_or(&id).to_owned();
        let sub = str_field(item, "sub").map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        let (w, h, lines) = match kind.as_str() {
            "initial" => (SM_DOT, SM_DOT, Vec::new()),
            "final" => (SM_FINAL, SM_FINAL, Vec::new()),
            "choice" => (32.0, 32.0, Vec::new()),
            _ => measure_graph_node(&label, sub.as_deref(), "rounded", false),
        };
        states.push(SmState {
            id,
            label,
            sub,
            kind,
            state,
            w,
            h,
            lines,
        });
    }

    let mut transitions: Vec<SmTransition> = Vec::new();
    for (idx, item) in array_field(props, "transitions").iter().enumerate() {
        let (Some(from), Some(to)) = (str_field(item, "from"), str_field(item, "to")) else {
            continue;
        };
        let event = str_field(item, "event").or_else(|| str_field(item, "label"));
        let guard = str_field(item, "guard");
        let label = match (event, guard) {
            (Some(ev), Some(g)) => Some(format!("{ev} [{g}]")),
            (Some(ev), None) => Some(ev.to_owned()),
            (None, Some(g)) => Some(format!("[{g}]")),
            (None, None) => None,
        };
        let state = UnitState::parse(str_field(item, "state"));
        transitions.push(SmTransition {
            id: format!("tr{idx}:{from}->{to}"),
            from: from.to_owned(),
            to: to.to_owned(),
            label,
            state,
        });
    }

    let nodes_in: Vec<LayoutNodeIn> = states
        .iter()
        .map(|st| LayoutNodeIn {
            id: st.id.clone(),
            w: st.w,
            h: st.h,
            group: None,
            partition: None,
            ports: Vec::new(),
        })
        .collect();
    let edges_in: Vec<LayoutEdgeIn> = transitions
        .iter()
        .map(|tr| LayoutEdgeIn {
            id: tr.id.clone(),
            from: tr.from.clone(),
            to: tr.to.clone(),
            from_port: None,
            to_port: None,
        })
        .collect();

    let layout = layout_sugiyama(
        &nodes_in,
        &[],
        &edges_in,
        dir,
        BETWEEN_LAYERS + 12.0,
        NODE_NODE + 6.0,
        None,
        0.0,
        0.0,
    );

    let active = active_unit(s, key);
    let mut lit_states = BTreeSet::new();
    let mut lit_trs = BTreeSet::new();
    if let Some(sel) = active {
        if states.iter().any(|x| x.id == sel) {
            lit_states.insert(sel.to_owned());
            for tr in &transitions {
                if tr.from == sel || tr.to == sel {
                    lit_trs.insert(tr.id.clone());
                    lit_states.insert(tr.from.clone());
                    lit_states.insert(tr.to.clone());
                }
            }
        }
    }
    let has_focus = !lit_states.is_empty();

    let tr_map: BTreeMap<&str, &SmTransition> =
        transitions.iter().map(|tr| (tr.id.as_str(), tr)).collect();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Transitions
    for (ei, re) in layout.edges.iter().enumerate() {
        let Some(tr) = tr_map.get(re.id.as_str()) else {
            continue;
        };
        let is_lit = !has_focus || lit_trs.contains(&re.id);
        let op = if is_lit { 1.0 } else { 0.22 };
        let col = if active.is_some() && lit_trs.contains(&re.id) && tr.state == UnitState::Default {
            t.fg_accent
        } else {
            edge_color(tr.state, t)
        };
        let sw = if tr.state == UnitState::Active || (active.is_some() && lit_trs.contains(&re.id)) {
            1.75
        } else {
            1.25
        };
        let path = rounded_polyline_path(&re.points, CORNER_R);
        shape = shape.stroke_path(&path, sw, LineCap::Round, col.alpha(col.a * op));
        if re.points.len() >= 2 {
            let n = re.points.len();
            let ah = arrowhead_closed(re.points[n - 1], re.points[n - 2], 7.0, 3.8);
            shape = shape.fill_path(&ah, col.alpha(col.a * op));
            if let Some(lbl) = &tr.label {
                let (mid, norm) = polyline_midpoint(&re.points);
                let lx = mid[0] + norm[0] * 10.0;
                let ly = mid[1] + norm[1] * 10.0;
                overlays.push(masked_label_el(
                    lx,
                    ly,
                    lbl,
                    if is_lit { t.foreground } else { t.muted_foreground },
                    t.card,
                    SUB_PX,
                    true,
                    op,
                    format!("{key}-sm-trlbl-{ei}"),
                ));
            }
        }
    }

    // States
    for (si, st) in states.iter().enumerate() {
        let Some(pn) = layout.nodes.get(&st.id) else {
            continue;
        };
        let is_sel = active == Some(st.id.as_str());
        let is_lit = !has_focus || lit_states.contains(&st.id);
        let mut p = unit_paint(st.state, t, false);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };

        match st.kind.as_str() {
            "initial" => {
                let dot = circle_path(pn.x + pn.w * 0.5, pn.y + pn.h * 0.5, SM_DOT * 0.5);
                shape = shape.fill_path(&dot, p.stroke.alpha(p.stroke.a * op));
            }
            "final" => {
                let cx = pn.x + pn.w * 0.5;
                let cy = pn.y + pn.h * 0.5;
                let outer = circle_path(cx, cy, SM_FINAL * 0.5);
                let inner = circle_path(cx, cy, SM_FINAL * 0.5 - 4.0);
                shape = shape.fill_path(&outer, t.card.alpha(op));
                shape = shape.stroke_path(&outer, 1.5, LineCap::Round, p.stroke.alpha(p.stroke.a * op));
                shape = shape.fill_path(&inner, p.stroke.alpha(p.stroke.a * op));
            }
            "choice" => {
                let cx = pn.x + pn.w * 0.5;
                let cy = pn.y + pn.h * 0.5;
                let dia = Path::new().polygon([
                    [cx, pn.y],
                    [pn.x + pn.w, cy],
                    [cx, pn.y + pn.h],
                    [pn.x, cy],
                ]);
                shape = shape.fill_path(&dia, p.fill.alpha(p.fill.a * op));
                shape = shape.stroke_path(&dia, p.width, LineCap::Round, p.stroke.alpha(p.stroke.a * op));
            }
            _ => {
                shape = draw_node_shape(shape, "rounded", pn.x, pn.y, pn.w, pn.h, p.fill, p.stroke, p.width, op);
                let text_h = st.lines.len() as f32 * LINE_PX + if st.sub.is_some() { SUB_PX + 3.0 } else { 0.0 };
                let y0 = pn.y + (pn.h - text_h) * 0.5;
                for (li, line) in st.lines.iter().enumerate() {
                    overlays.push(pinned_text(
                        pn.x + PAD_X,
                        y0 + li as f32 * LINE_PX,
                        (pn.w - PAD_X * 2.0).max(16.0),
                        LINE_PX,
                        line.as_str(),
                        sans_style(FONT_PX, LINE_PX, weight::MEDIUM),
                        t.foreground,
                        Align::Center,
                        op,
                        format!("{key}-sm-l-{si}-{li}"),
                    ));
                }
                if let Some(sub) = &st.sub {
                    overlays.push(pinned_text(
                        pn.x + PAD_X,
                        y0 + st.lines.len() as f32 * LINE_PX + 2.0,
                        (pn.w - PAD_X * 2.0).max(16.0),
                        SUB_PX + 2.0,
                        sub.as_str(),
                        mono_style(SUB_PX, SUB_PX + 2.0, weight::NORMAL),
                        t.muted_foreground,
                        Align::Center,
                        op,
                        format!("{key}-sm-sub-{si}"),
                    ));
                }
            }
        }

        overlays.push(unit_hit_target(
            pn.x,
            pn.y,
            pn.w,
            pn.h,
            key,
            &st.id,
            Some(&st.label),
            format!("{key}-sm-hit-{si}"),
        ));
    }

    let stage = diagram_stage(layout.width, layout.height, shape, overlays, key, "sm");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 4. Entities (`diagrams/Entities.tsx`)
// ---------------------------------------------------------------------------

const ENT_SHOWN_FIELDS: usize = 12;
const ENT_HEAD_H: f32 = 26.0;
const ENT_ROW_H: f32 = 18.0;
const ENT_PAD_X: f32 = 10.0;
const ENT_GAP_COL: f32 = 10.0;

#[derive(Clone, Debug)]
struct EntityField {
    name: String,
    ty: Option<String>,
    key_badge: Option<String>, // "PK" | "FK" | "UK"
    nullable: bool,
}

#[derive(Clone, Debug)]
struct EntityDef {
    id: String,
    label: String,
    fields: Vec<EntityField>,
    methods: Vec<String>,
    state: UnitState,
    w: f32,
    h: f32,
    col_name_w: f32,
    col_type_w: f32,
    col_flag_w: f32,
    shown_fields: usize,
    overflow_fields: usize,
}

#[derive(Clone, Debug)]
struct EntityRel {
    id: String,
    from: String,
    to: String,
    from_field: Option<String>,
    to_field: Option<String>,
    kind: String,
    label: Option<String>,
}

fn draw_er_marker(
    mut shape: Shape,
    kind: &str,
    tip: [f32; 2],
    from: [f32; 2],
    color: Color,
    card: Color,
) -> Shape {
    let dx = tip[0] - from[0];
    let dy = tip[1] - from[1];
    let d = dx.hypot(dy).max(0.001);
    let ux = dx / d;
    let uy = dy / d;
    let px = -uy;
    let py = ux;

    match kind {
        "bar" => {
            // Single perpendicular bar 5px back from tip
            let c = [tip[0] - ux * 5.0, tip[1] - uy * 5.0];
            shape = shape.line(
                [c[0] + px * 5.0, c[1] + py * 5.0],
                [c[0] - px * 5.0, c[1] - py * 5.0],
                1.4,
                LineCap::Round,
                color,
            );
            shape
        }
        "crow" => {
            // Crow's-foot three-prong fork fanning toward tip
            let base = [tip[0] - ux * 10.0, tip[1] - uy * 10.0];
            shape = shape.line(base, [tip[0] + px * 5.5, tip[1] + py * 5.5], 1.25, LineCap::Round, color);
            shape = shape.line(base, tip, 1.25, LineCap::Round, color);
            shape = shape.line(base, [tip[0] - px * 5.5, tip[1] - py * 5.5], 1.25, LineCap::Round, color);
            shape
        }
        "tri" => {
            // Hollow UML inheritance triangle
            let p = arrowhead_closed(tip, from, 10.0, 5.5);
            shape = shape.fill_path(&p, card);
            shape.stroke_path(&p, 1.25, LineCap::Round, color)
        }
        "dia" | "diaf" => {
            // UML aggregation (hollow) / composition (filled) diamond at endpoint
            let mid = [tip[0] - ux * 6.0, tip[1] - uy * 6.0];
            let back = [tip[0] - ux * 12.0, tip[1] - uy * 12.0];
            let p = Path::new().polygon([
                tip,
                [mid[0] + px * 4.5, mid[1] + py * 4.5],
                back,
                [mid[0] - px * 4.5, mid[1] - py * 4.5],
            ]);
            let fill = if kind == "diaf" { color } else { card };
            shape = shape.fill_path(&p, fill);
            shape.stroke_path(&p, 1.25, LineCap::Round, color)
        }
        "open" => {
            let p = arrowhead_open(tip, from, 8.0, 4.5);
            shape.stroke_path(&p, 1.25, LineCap::Round, color)
        }
        _ => shape,
    }
}

/// Endpoint marker pair + dashed flag for each of the 9 relation kinds in `Entities.tsx`.
fn relation_spec(kind: &str) -> (&'static str, &'static str, bool) {
    match kind {
        "one-one" => ("bar", "bar", false),
        "one-many" => ("bar", "crow", false),
        "many-many" => ("crow", "crow", false),
        "inherits" => ("none", "tri", false),
        "implements" => ("none", "tri", true),
        "composes" => ("diaf", "none", false),
        "aggregates" => ("dia", "none", false),
        "depends" => ("none", "open", true),
        "references" => ("none", "open", false),
        _ => ("none", "open", false),
    }
}

fn render_entities(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_entities = array_field(props, "entities");
    if raw_entities.is_empty() {
        return empty_state("No entities", t, key);
    }
    let detail = str_field(props, "detail").unwrap_or("schema");
    let title = str_field(props, "title");
    let dir = Direction::parse(str_field(props, "direction"), Direction::Lr);

    let mut entities: Vec<EntityDef> = Vec::new();
    let mut seen = BTreeSet::new();
    for (idx, item) in raw_entities.iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ent{idx}"));
        if !seen.insert(id.clone()) {
            continue;
        }
        let label = str_field(item, "label")
            .or_else(|| str_field(item, "name"))
            .unwrap_or(&id)
            .to_owned();
        let state = UnitState::parse(str_field(item, "state"));

        let mut fields = Vec::new();
        for f in array_field(item, "fields") {
            let fname = str_field(f, "name")
                .or_else(|| f.as_str())
                .unwrap_or("")
                .to_owned();
            if fname.is_empty() {
                continue;
            }
            let ty = str_field(f, "type").map(str::to_owned);
            let key_badge = if bool_field(f, "pk") || str_field(f, "key") == Some("pk") || str_field(f, "key") == Some("PK") {
                Some("PK".to_owned())
            } else if bool_field(f, "fk") || str_field(f, "key") == Some("fk") || str_field(f, "key") == Some("FK") {
                Some("FK".to_owned())
            } else if bool_field(f, "uk") || bool_field(f, "unique") || str_field(f, "key") == Some("uk") {
                Some("UK".to_owned())
            } else {
                None
            };
            let nullable = bool_field(f, "nullable");
            fields.push(EntityField {
                name: fname,
                ty,
                key_badge,
                nullable,
            });
        }

        let methods: Vec<String> = if detail == "class" {
            array_field(item, "methods")
                .iter()
                .filter_map(|m| m.as_str().or_else(|| str_field(m, "name")).map(str::to_owned))
                .collect()
        } else {
            Vec::new()
        };

        let shown_fields = fields.len().min(ENT_SHOWN_FIELDS);
        let overflow_fields = fields.len().saturating_sub(shown_fields);

        let mut col_name_w = 0.0f32;
        let mut col_type_w = 0.0f32;
        let mut col_flag_w = 0.0f32;
        for f in &fields[..shown_fields] {
            col_name_w = col_name_w.max(text_width(&f.name, SUB_PX, true));
            if detail != "model" {
                if let Some(ty) = &f.ty {
                    col_type_w = col_type_w.max(text_width(ty, TAG_PX, true));
                }
                let mut flag_s = String::new();
                if let Some(kb) = &f.key_badge {
                    flag_s.push_str(kb);
                }
                if f.nullable {
                    if !flag_s.is_empty() {
                        flag_s.push(' ');
                    }
                    flag_s.push('?');
                }
                if !flag_s.is_empty() {
                    col_flag_w = col_flag_w.max(text_width(&flag_s, TAG_PX, true) + 6.0);
                }
            }
        }
        let method_w = methods
            .iter()
            .map(|m| text_width(m, SUB_PX, true))
            .fold(0.0f32, f32::max);
        let head_w = text_width(&label, FONT_PX, false) + ENT_PAD_X * 2.0;
        let body_w = (col_name_w
            + if col_type_w > 0.0 { ENT_GAP_COL + col_type_w } else { 0.0 }
            + if col_flag_w > 0.0 { ENT_GAP_COL + col_flag_w } else { 0.0 })
        .max(method_w)
            + ENT_PAD_X * 2.0;
        let w = head_w.max(body_w).max(128.0).ceil();

        let field_rows = shown_fields + usize::from(overflow_fields > 0);
        let fields_h = if field_rows > 0 {
            field_rows as f32 * ENT_ROW_H + 8.0
        } else {
            8.0
        };
        let methods_h = if !methods.is_empty() {
            methods.len() as f32 * ENT_ROW_H + 8.0
        } else {
            0.0
        };
        let h = (ENT_HEAD_H + fields_h + methods_h).ceil();

        entities.push(EntityDef {
            id,
            label,
            fields,
            methods,
            state,
            w,
            h,
            col_name_w,
            col_type_w,
            col_flag_w,
            shown_fields,
            overflow_fields,
        });
    }

    let mut relations: Vec<EntityRel> = Vec::new();
    for (idx, item) in array_field(props, "relations").iter().enumerate() {
        let (Some(from), Some(to)) = (str_field(item, "from"), str_field(item, "to")) else {
            continue;
        };
        relations.push(EntityRel {
            id: format!("rel{idx}:{from}->{to}"),
            from: from.to_owned(),
            to: to.to_owned(),
            from_field: str_field(item, "from_field").map(str::to_owned),
            to_field: str_field(item, "to_field").map(str::to_owned),
            kind: str_field(item, "kind").unwrap_or("one-many").to_owned(),
            label: str_field(item, "label").map(str::to_owned),
        });
    }

    // Build layout inputs with field-level ports
    let nodes_in: Vec<LayoutNodeIn> = entities
        .iter()
        .map(|ent| {
            let ports: Vec<LayoutPort> = ent.fields[..ent.shown_fields]
                .iter()
                .enumerate()
                .map(|(fi, f)| {
                    let py = ENT_HEAD_H + 4.0 + (fi as f32 + 0.5) * ENT_ROW_H;
                    LayoutPort {
                        id: f.name.clone(),
                        left_xy: [0.0, py],
                        right_xy: [ent.w, py],
                    }
                })
                .collect();
            LayoutNodeIn {
                id: ent.id.clone(),
                w: ent.w,
                h: ent.h,
                group: None,
                partition: None,
                ports,
            }
        })
        .collect();
    let edges_in: Vec<LayoutEdgeIn> = relations
        .iter()
        .map(|r| LayoutEdgeIn {
            id: r.id.clone(),
            from: r.from.clone(),
            to: r.to.clone(),
            from_port: r.from_field.clone(),
            to_port: r.to_field.clone(),
        })
        .collect();

    let layout = layout_sugiyama(
        &nodes_in,
        &[],
        &edges_in,
        dir,
        64.0,
        NODE_NODE + 4.0,
        None,
        0.0,
        0.0,
    );

    let active = active_unit(s, key);
    let mut lit_ents = BTreeSet::new();
    let mut lit_rels = BTreeSet::new();
    if let Some(sel) = active {
        if entities.iter().any(|e| e.id == sel) {
            lit_ents.insert(sel.to_owned());
            for r in &relations {
                if r.from == sel || r.to == sel {
                    lit_rels.insert(r.id.clone());
                    lit_ents.insert(r.from.clone());
                    lit_ents.insert(r.to.clone());
                }
            }
        }
    }
    let has_focus = !lit_ents.is_empty();

    let rel_map: BTreeMap<&str, &EntityRel> = relations.iter().map(|r| (r.id.as_str(), r)).collect();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Relations
    for (ri, re) in layout.edges.iter().enumerate() {
        let Some(rel) = rel_map.get(re.id.as_str()) else {
            continue;
        };
        let is_lit = !has_focus || lit_rels.contains(&re.id);
        let op = if is_lit { 1.0 } else { 0.22 };
        let col = if active.is_some() && lit_rels.contains(&re.id) {
            t.fg_accent
        } else {
            t.muted_foreground
        };
        let (start_m, end_m, is_dashed) = relation_spec(&rel.kind);
        let st = if is_dashed {
            dashed_style(&[5.0, 4.0])
        } else {
            solid_style()
        };
        let path = rounded_polyline_path(&re.points, CORNER_R);
        shape = shape.stroke_path_styled(&path, 1.25, &st, col.alpha(col.a * op));

        if re.points.len() >= 2 {
            let n = re.points.len();
            if start_m != "none" {
                shape = draw_er_marker(shape, start_m, re.points[0], re.points[1], col.alpha(col.a * op), t.card);
            }
            if end_m != "none" {
                shape = draw_er_marker(shape, end_m, re.points[n - 1], re.points[n - 2], col.alpha(col.a * op), t.card);
            }
            if let Some(lbl) = &rel.label {
                let (mid, norm) = polyline_midpoint(&re.points);
                overlays.push(masked_label_el(
                    mid[0] + norm[0] * 9.0,
                    mid[1] + norm[1] * 9.0,
                    lbl,
                    if is_lit { t.foreground } else { t.muted_foreground },
                    t.card,
                    TAG_PX,
                    false,
                    op,
                    format!("{key}-ent-rlbl-{ri}"),
                ));
            }
        }
    }

    // Entity boxes
    for (ei, ent) in entities.iter().enumerate() {
        let Some(pn) = layout.nodes.get(&ent.id) else {
            continue;
        };
        let is_sel = active == Some(ent.id.as_str());
        let is_lit = !has_focus || lit_ents.contains(&ent.id);
        let mut p = unit_paint(ent.state, t, true);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };

        let outer = rounded_rect_path(pn.x, pn.y, pn.w, pn.h, 6.0);
        shape = shape.fill_path(&outer, p.fill.alpha(p.fill.a * op));
        // Header tint band
        shape = shape.rounded_rect_corners(
            [pn.x, pn.y, pn.w, ENT_HEAD_H],
            [6.0, 6.0, 0.0, 0.0],
            t.muted.alpha(0.45 * op),
        );
        // Header divider
        shape = shape.line(
            [pn.x, pn.y + ENT_HEAD_H],
            [pn.x + pn.w, pn.y + ENT_HEAD_H],
            1.0,
            LineCap::Butt,
            t.border.alpha(op),
        );
        shape = shape.stroke_path(&outer, p.width, LineCap::Round, p.stroke.alpha(p.stroke.a * op));

        // Entity header label
        overlays.push(pinned_text(
            pn.x + ENT_PAD_X,
            pn.y + 4.0,
            pn.w - ENT_PAD_X * 2.0,
            ENT_HEAD_H - 8.0,
            ent.label.as_str(),
            sans_style(FONT_PX, 16.0, weight::SEMIBOLD),
            t.foreground,
            Align::Start,
            op,
            format!("{key}-ent-h-{ei}"),
        ));

        // Fields
        let mut y = pn.y + ENT_HEAD_H + 4.0;
        for (fi, f) in ent.fields[..ent.shown_fields].iter().enumerate() {
            let name_color = if f.key_badge.as_deref() == Some("PK") {
                t.foreground
            } else {
                t.foreground.alpha(0.92)
            };
            let name_w = if detail == "model" {
                pn.w - ENT_PAD_X * 2.0
            } else {
                ent.col_name_w + 4.0
            };
            overlays.push(pinned_text(
                pn.x + ENT_PAD_X,
                y,
                name_w,
                ENT_ROW_H,
                f.name.as_str(),
                mono_style(
                    SUB_PX,
                    ENT_ROW_H,
                    if f.key_badge.as_deref() == Some("PK") {
                        weight::SEMIBOLD
                    } else {
                        weight::NORMAL
                    },
                ),
                name_color,
                Align::Start,
                op,
                format!("{key}-ent-fn-{ei}-{fi}"),
            ));

            if detail != "model" {
                if let Some(ty) = &f.ty {
                    let tx = pn.x + ENT_PAD_X + ent.col_name_w + ENT_GAP_COL;
                    overlays.push(pinned_text(
                        tx,
                        y,
                        ent.col_type_w + 4.0,
                        ENT_ROW_H,
                        ty.as_str(),
                        mono_style(TAG_PX, ENT_ROW_H, weight::NORMAL),
                        t.muted_foreground,
                        Align::Start,
                        op,
                        format!("{key}-ent-ft-{ei}-{fi}"),
                    ));
                }
                if f.key_badge.is_some() || f.nullable {
                    let badge_txt = match (&f.key_badge, f.nullable) {
                        (Some(kb), true) => format!("{kb}?"),
                        (Some(kb), false) => kb.clone(),
                        (None, true) => "null".to_owned(),
                        (None, false) => String::new(),
                    };
                    let badge_col = match f.key_badge.as_deref() {
                        Some("PK") => t.fg_accent,
                        Some("FK") => t.status_info_fg,
                        Some("UK") => t.status_success_fg,
                        _ => t.fg_tertiary,
                    };
                    let fx = pn.x + pn.w - ENT_PAD_X - ent.col_flag_w.max(24.0);
                    overlays.push(pinned_text(
                        fx,
                        y,
                        ent.col_flag_w.max(24.0),
                        ENT_ROW_H,
                        badge_txt,
                        mono_style(TAG_PX, ENT_ROW_H, weight::SEMIBOLD),
                        badge_col,
                        Align::End,
                        op,
                        format!("{key}-ent-fk-{ei}-{fi}"),
                    ));
                }
            }
            y += ENT_ROW_H;
        }

        if ent.overflow_fields > 0 {
            overlays.push(pinned_text(
                pn.x + ENT_PAD_X,
                y,
                pn.w - ENT_PAD_X * 2.0,
                ENT_ROW_H,
                format!("+{} more", ent.overflow_fields),
                sans_style(TAG_PX, ENT_ROW_H, weight::NORMAL),
                t.muted_foreground,
                Align::Start,
                op,
                format!("{key}-ent-ov-{ei}"),
            ));
            y += ENT_ROW_H;
        }

        // Class methods compartment
        if !ent.methods.is_empty() {
            y += 4.0;
            shape = shape.line(
                [pn.x, y],
                [pn.x + pn.w, y],
                1.0,
                LineCap::Butt,
                t.border.alpha(op),
            );
            y += 4.0;
            for (mi, m) in ent.methods.iter().enumerate() {
                overlays.push(pinned_text(
                    pn.x + ENT_PAD_X,
                    y,
                    pn.w - ENT_PAD_X * 2.0,
                    ENT_ROW_H,
                    m.as_str(),
                    mono_style(SUB_PX, ENT_ROW_H, weight::NORMAL),
                    t.muted_foreground,
                    Align::Start,
                    op,
                    format!("{key}-ent-m-{ei}-{mi}"),
                ));
                y += ENT_ROW_H;
            }
        }

        overlays.push(unit_hit_target(
            pn.x,
            pn.y,
            pn.w,
            ENT_HEAD_H,
            key,
            &ent.id,
            Some(&ent.label),
            format!("{key}-ent-hit-{ei}"),
        ));
    }

    let stage = diagram_stage(layout.width, layout.height, shape, overlays, key, "entities");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 5. TreeDiagram (`diagrams/TreeDiagram.tsx`)
// ---------------------------------------------------------------------------

const ORG_W: f32 = 144.0;
const NESTED_PAD: f32 = 8.0;
const NESTED_HEAD: f32 = 22.0;
const NESTED_GAP: f32 = 6.0;

#[derive(Clone, Debug)]
struct TreeNode {
    id: String,
    label: String,
    detail: Option<String>,
    state: UnitState,
    children: Vec<TreeNode>,
}

fn parse_tree_node(v: &serde_json::Value, path: &str) -> Option<TreeNode> {
    if !v.is_object() {
        return None;
    }
    let label = str_field(v, "label")
        .or_else(|| str_field(v, "name"))
        .or_else(|| str_field(v, "id"))
        .unwrap_or("node")
        .to_owned();
    let id = str_field(v, "id")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{path}:{label}"));
    let detail = str_field(v, "detail")
        .or_else(|| str_field(v, "sub"))
        .or_else(|| str_field(v, "role"))
        .map(str::to_owned);
    let state = UnitState::parse(str_field(v, "state"));
    let children: Vec<TreeNode> = array_field(v, "children")
        .iter()
        .enumerate()
        .filter_map(|(i, c)| parse_tree_node(c, &format!("{path}.{i}")))
        .collect();
    Some(TreeNode {
        id,
        label,
        detail,
        state,
        children,
    })
}

fn collect_tree_ancestors_descendants(
    node: &TreeNode,
    target: &str,
    lit: &mut BTreeSet<String>,
) -> bool {
    if node.id == target {
        fn add_all(n: &TreeNode, lit: &mut BTreeSet<String>) {
            lit.insert(n.id.clone());
            for c in &n.children {
                add_all(c, lit);
            }
        }
        add_all(node, lit);
        return true;
    }
    let mut found = false;
    for c in &node.children {
        if collect_tree_ancestors_descendants(c, target, lit) {
            found = true;
        }
    }
    if found {
        lit.insert(node.id.clone());
    }
    found
}

fn parse_flat_tree_items(items: &[serde_json::Value]) -> Option<TreeNode> {
    if items.is_empty() {
        return None;
    }
    let mut stack: Vec<(usize, TreeNode)> = Vec::new();
    let mut roots: Vec<TreeNode> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        let depth = item
            .get("depth")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let label = str_field(item, "label")
            .or_else(|| str_field(item, "name"))
            .or_else(|| str_field(item, "id"))
            .unwrap_or("node")
            .to_owned();
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("t-{idx}"));
        let detail = str_field(item, "detail").map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        let node = TreeNode {
            id,
            label,
            detail,
            state,
            children: Vec::new(),
        };

        while stack.last().is_some_and(|(d, _)| *d >= depth) {
            let (_, finished) = stack.pop().unwrap();
            if let Some((_, parent)) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                roots.push(finished);
            }
        }
        stack.push((depth, node));
    }
    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }
    if roots.len() == 1 {
        roots.into_iter().next()
    } else if !roots.is_empty() {
        Some(TreeNode {
            id: "root".into(),
            label: "Root".into(),
            detail: None,
            state: UnitState::Default,
            children: roots,
        })
    } else {
        None
    }
}

fn render_tree_diagram(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let parsed = if let Some(root_val) = props.get("root") {
        parse_tree_node(root_val, "r")
    } else if let Some(items) = props.get("items").and_then(|v| v.as_array()) {
        parse_flat_tree_items(items)
    } else {
        parse_tree_node(props, "r")
    };
    let Some(root_node) = parsed else {
        return empty_state("Empty tree", t, key);
    };
    let layout_mode = str_field(props, "layout").unwrap_or("nodes");
    let dir = Direction::parse(str_field(props, "direction"), Direction::Tb);
    let title = str_field(props, "title");
    let active = active_unit(s, key);

    let mut lit = BTreeSet::new();
    if let Some(sel) = active {
        collect_tree_ancestors_descendants(&root_node, sel, &mut lit);
    }
    let has_focus = !lit.is_empty();

    let body = match layout_mode {
        "nested" => render_tree_nested(&root_node, t, active, &lit, has_focus, key),
        "list" => render_tree_list(&root_node, t, active, &lit, has_focus, key),
        "org" => render_tree_tidy(&root_node, true, dir, t, active, &lit, has_focus, key),
        _ => render_tree_tidy(&root_node, false, dir, t, active, &lit, has_focus, key),
    };

    let mut wrap = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        wrap = wrap.child(diagram_title(ttl, t, key));
    }
    wrap.child(body)
}

/// Tidy deterministic tree layout supporting both `TB` (top-down) and `LR` (left-right),
/// for both `nodes` and `org` card layouts.
fn render_tree_tidy(
    root: &TreeNode,
    is_org: bool,
    dir: Direction,
    t: &Tok,
    active: Option<&str>,
    lit: &BTreeSet<String>,
    has_focus: bool,
    key: &str,
) -> El {
    struct PlacedTree {
        id: String,
        label: String,
        detail: Option<String>,
        state: UnitState,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        parent: Option<usize>,
    }

    fn node_box(n: &TreeNode, is_org: bool) -> (f32, f32) {
        if is_org {
            let h = if n.detail.is_some() { 48.0 } else { 36.0 };
            (ORG_W, h)
        } else {
            let (w, h, _) = measure_graph_node(&n.label, n.detail.as_deref(), "rounded", false);
            (w, h)
        }
    }

    // Measure subtree span along cross axis (X for TB, Y for LR)
    let sib_gap = 20.0f32;
    let level_gap = 36.0f32;

    fn subtree_span(n: &TreeNode, is_org: bool, dir: Direction, sib_gap: f32) -> f32 {
        let (nw, nh) = node_box(n, is_org);
        let own = match dir {
            Direction::Tb => nw,
            Direction::Lr => nh,
        };
        if n.children.is_empty() {
            return own;
        }
        let child_sum: f32 = n
            .children
            .iter()
            .map(|c| subtree_span(c, is_org, dir, sib_gap))
            .sum::<f32>()
            + sib_gap * (n.children.len().saturating_sub(1) as f32);
        own.max(child_sum)
    }

    // Track max depth size along main axis per depth level
    fn collect_depth_sizes(n: &TreeNode, depth: usize, is_org: bool, dir: Direction, out: &mut Vec<f32>) {
        let (nw, nh) = node_box(n, is_org);
        let m = match dir {
            Direction::Tb => nh,
            Direction::Lr => nw,
        };
        if out.len() <= depth {
            out.resize(depth + 1, 0.0);
        }
        if m > out[depth] {
            out[depth] = m;
        }
        for c in &n.children {
            collect_depth_sizes(c, depth + 1, is_org, dir, out);
        }
    }

    let mut depth_sizes = Vec::new();
    collect_depth_sizes(root, 0, is_org, dir, &mut depth_sizes);
    let mut depth_offsets = vec![MARGIN; depth_sizes.len()];
    for d in 1..depth_sizes.len() {
        depth_offsets[d] = depth_offsets[d - 1] + depth_sizes[d - 1] + level_gap;
    }

    let mut placed: Vec<PlacedTree> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn place_rec(
        n: &TreeNode,
        depth: usize,
        cross_start: f32,
        parent: Option<usize>,
        is_org: bool,
        dir: Direction,
        sib_gap: f32,
        depth_offsets: &[f32],
        depth_sizes: &[f32],
        placed: &mut Vec<PlacedTree>,
    ) {
        let (nw, nh) = node_box(n, is_org);
        let span = subtree_span(n, is_org, dir, sib_gap);
        let my_idx = placed.len();
        let (x, y) = match dir {
            Direction::Tb => (
                cross_start + (span - nw) * 0.5,
                depth_offsets[depth] + (depth_sizes[depth] - nh) * 0.5,
            ),
            Direction::Lr => (
                depth_offsets[depth] + (depth_sizes[depth] - nw) * 0.5,
                cross_start + (span - nh) * 0.5,
            ),
        };
        placed.push(PlacedTree {
            id: n.id.clone(),
            label: n.label.clone(),
            detail: n.detail.clone(),
            state: n.state,
            x,
            y,
            w: nw,
            h: nh,
            parent,
        });

        let children_sum: f32 = n
            .children
            .iter()
            .map(|c| subtree_span(c, is_org, dir, sib_gap))
            .sum::<f32>()
            + sib_gap * (n.children.len().saturating_sub(1) as f32);
        let mut cursor = cross_start + (span - children_sum).max(0.0) * 0.5;
        for c in &n.children {
            let cs = subtree_span(c, is_org, dir, sib_gap);
            place_rec(
                c,
                depth + 1,
                cursor,
                Some(my_idx),
                is_org,
                dir,
                sib_gap,
                depth_offsets,
                depth_sizes,
                placed,
            );
            cursor += cs + sib_gap;
        }
    }

    place_rec(
        root,
        0,
        MARGIN,
        None,
        is_org,
        dir,
        sib_gap,
        &depth_offsets,
        &depth_sizes,
        &mut placed,
    );

    let w = placed
        .iter()
        .map(|p| p.x + p.w)
        .fold(0.0f32, f32::max)
        + MARGIN;
    let h = placed
        .iter()
        .map(|p| p.y + p.h)
        .fold(0.0f32, f32::max)
        + MARGIN;

    let mut shape = Shape::new();
    let mut overlays = Vec::new();

    // Orthogonal parent→child elbows (r = 8)
    for node in &placed {
        if let Some(pi) = node.parent {
            let par = &placed[pi];
            let is_lit = !has_focus || (lit.contains(&node.id) && lit.contains(&par.id));
            let op = if is_lit { 1.0 } else { 0.22 };
            let col = if has_focus && is_lit {
                t.fg_accent
            } else {
                t.muted_foreground
            };
            let pts = match dir {
                Direction::Tb => {
                    let p0 = [par.x + par.w * 0.5, par.y + par.h];
                    let p1 = [node.x + node.w * 0.5, node.y];
                    let my = (p0[1] + p1[1]) * 0.5;
                    vec![p0, [p0[0], my], [p1[0], my], p1]
                }
                Direction::Lr => {
                    let p0 = [par.x + par.w, par.y + par.h * 0.5];
                    let p1 = [node.x, node.y + node.h * 0.5];
                    let mx = (p0[0] + p1[0]) * 0.5;
                    vec![p0, [mx, p0[1]], [mx, p1[1]], p1]
                }
            };
            let path = rounded_polyline_path(&pts, CORNER_R);
            shape = shape.stroke_path(&path, 1.25, LineCap::Round, col.alpha(col.a * op));
        }
    }

    // Tree nodes
    for (i, node) in placed.iter().enumerate() {
        let is_sel = active == Some(node.id.as_str());
        let is_lit = !has_focus || lit.contains(&node.id);
        let mut p = unit_paint(node.state, t, is_org);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };
        shape = draw_node_shape(shape, "rounded", node.x, node.y, node.w, node.h, p.fill, p.stroke, p.width, op);

        if is_org && node.state != UnitState::Default {
            // Subtle top accent bar on org cards with explicit state
            shape = shape.rounded_rect_corners(
                [node.x + 1.0, node.y + 1.0, node.w - 2.0, 3.0],
                [6.0, 6.0, 0.0, 0.0],
                p.stroke.alpha(p.stroke.a * op),
            );
        }

        let has_det = node.detail.is_some();
        let text_h = LINE_PX + if has_det { SUB_PX + 3.0 } else { 0.0 };
        let y0 = node.y + (node.h - text_h) * 0.5;
        overlays.push(pinned_text(
            node.x + 8.0,
            y0,
            (node.w - 16.0).max(16.0),
            LINE_PX,
            node.label.as_str(),
            sans_style(FONT_PX, LINE_PX, weight::MEDIUM),
            t.foreground,
            Align::Center,
            op,
            format!("{key}-tr-l-{i}"),
        ));
        if let Some(det) = &node.detail {
            overlays.push(pinned_text(
                node.x + 8.0,
                y0 + LINE_PX + 2.0,
                (node.w - 16.0).max(16.0),
                SUB_PX + 2.0,
                det.as_str(),
                mono_style(SUB_PX, SUB_PX + 2.0, weight::NORMAL),
                t.muted_foreground,
                Align::Center,
                op,
                format!("{key}-tr-d-{i}"),
            ));
        }
        overlays.push(unit_hit_target(
            node.x,
            node.y,
            node.w,
            node.h,
            key,
            &node.id,
            Some(&node.label),
            format!("{key}-tr-hit-{i}"),
        ));
    }

    diagram_stage(w.ceil(), h.ceil(), shape, overlays, key, "tree")
}

/// Nested containment boxes (`layout = "nested"` in `TreeDiagram.tsx`).
fn render_tree_nested(
    root: &TreeNode,
    t: &Tok,
    active: Option<&str>,
    lit: &BTreeSet<String>,
    has_focus: bool,
    key: &str,
) -> El {
    fn build_box(
        node: &TreeNode,
        depth: usize,
        t: &Tok,
        active: Option<&str>,
        lit: &BTreeSet<String>,
        has_focus: bool,
        diagram_key: &str,
        path: &str,
    ) -> El {
        let is_sel = active == Some(node.id.as_str());
        let is_lit = !has_focus || lit.contains(&node.id);
        let p = unit_paint(node.state, t, true);
        let fill = if node.state != UnitState::Default {
            p.fill
        } else if depth % 2 == 0 {
            t.card
        } else {
            t.muted.alpha(0.35)
        };
        let border = if is_sel { t.fg_accent } else { p.stroke };
        let bw = if is_sel { 2.0 } else { p.width };

        let dk = diagram_key.to_owned();
        let uid = node.id.clone();

        let mut head = row()
            .key(format!("{diagram_key}-nh-{path}"))
            .gap(6.0)
            .items_center()
            .h(NESTED_HEAD)
            .child(
                text(node.label.as_str())
                    .font(sans_style(
                        LABEL_PX,
                        16.0,
                        if node.children.is_empty() {
                            weight::NORMAL
                        } else {
                            weight::SEMIBOLD
                        },
                    ))
                    .color(t.foreground)
                    .truncate()
                    .min_w(0.0),
            );
        if let Some(det) = &node.detail {
            head = head.child(
                text(det.as_str())
                    .font(mono_style(TAG_PX, 14.0, weight::NORMAL))
                    .color(t.muted_foreground)
                    .truncate()
                    .min_w(0.0),
            );
        }

        let mut box_el = col()
            .key(format!("{diagram_key}-nb-{path}"))
            .padding(NESTED_PAD)
            .gap(NESTED_GAP)
            .radius(6.0)
            .fill(fill)
            .border(bw, border)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, _tx: &mut rune::Tx| {
                toggle_unit(s, &dk, &uid);
            })
            .child(head);

        if !is_lit {
            box_el = box_el.dim(0.3);
        }

        if !node.children.is_empty() {
            let mut kids = row()
                .key(format!("{diagram_key}-nk-{path}"))
                .flex_wrap()
                .gap(NESTED_GAP)
                .items_start();
            for (ci, child) in node.children.iter().enumerate() {
                kids = kids.child(build_box(
                    child,
                    depth + 1,
                    t,
                    active,
                    lit,
                    has_focus,
                    diagram_key,
                    &format!("{path}_{ci}"),
                ));
            }
            box_el = box_el.child(kids);
        }

        box_el
    }

    build_box(root, 0, t, active, lit, has_focus, key, "0")
}

/// Indented list fallback if `TreeDiagram` receives `layout: "list"`.
fn render_tree_list(
    root: &TreeNode,
    t: &Tok,
    active: Option<&str>,
    lit: &BTreeSet<String>,
    has_focus: bool,
    key: &str,
) -> El {
    fn build_item(
        node: &TreeNode,
        depth: usize,
        t: &Tok,
        active: Option<&str>,
        lit: &BTreeSet<String>,
        has_focus: bool,
        diagram_key: &str,
        path: &str,
    ) -> El {
        let is_sel = active == Some(node.id.as_str());
        let is_lit = !has_focus || lit.contains(&node.id);
        let dk = diagram_key.to_owned();
        let uid = node.id.clone();

        let mut line = row()
            .key(format!("{diagram_key}-tl-{path}"))
            .pl(depth as f32 * 16.0)
            .py(2.0)
            .gap(6.0)
            .items_center()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, _tx: &mut rune::Tx| {
                toggle_unit(s, &dk, &uid);
            })
            .child(
                text(if node.children.is_empty() { "•" } else { "▸" })
                    .font(mono_style(SUB_PX, 16.0, weight::NORMAL))
                    .color(if is_sel { t.fg_accent } else { t.muted_foreground }),
            )
            .child(
                text(node.label.as_str())
                    .font(sans_style(
                        LABEL_PX,
                        16.0,
                        if is_sel { weight::SEMIBOLD } else { weight::NORMAL },
                    ))
                    .color(if is_sel { t.fg_accent } else { t.foreground }),
            );
        if let Some(det) = &node.detail {
            line = line.child(
                text(det.as_str())
                    .font(mono_style(TAG_PX, 14.0, weight::NORMAL))
                    .color(t.muted_foreground),
            );
        }
        if !is_lit {
            line = line.dim(0.35);
        }

        let mut c = col().key(format!("{diagram_key}-tc-{path}")).child(line);
        for (ci, child) in node.children.iter().enumerate() {
            c = c.child(build_item(
                child,
                depth + 1,
                t,
                active,
                lit,
                has_focus,
                diagram_key,
                &format!("{path}_{ci}"),
            ));
        }
        c
    }

    build_item(root, 0, t, active, lit, has_focus, key, "0")
}
