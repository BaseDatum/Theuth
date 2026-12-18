//! Drawing primitives taken from the file's own graphics (or laid out schematically), and the SVG writer.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::model::{EdgeKind, Kind, Model};

#[derive(Clone, Debug)]
pub enum Prim {
    Path {
        pts: Vec<[f64; 2]>,
        closed: bool,
        fill: bool,
    },
    Ellipse {
        c: [f64; 2],
        rx: f64,
        ry: f64,
        rot: f64,
        fill: bool,
    },
    /// Angles in degrees, counter-clockwise in the drawing frame (y up), relative to `rot`.
    Arc {
        c: [f64; 2],
        rx: f64,
        ry: f64,
        rot: f64,
        start: f64,
        end: f64,
    },
    /// `h`: -1 left, 0 centre, 1 right; `v`: -1 bottom, 0 centre, 1 top.
    Text {
        p: [f64; 2],
        s: String,
        size: f64,
        angle: f64,
        h: i8,
        v: i8,
    },
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub prim: Prim,
    pub color: [u8; 3],
    pub width: f64,
    pub dashed: bool,
    /// Model item this shape draws.
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Graphics {
    /// Drawing frame has y pointing up (Proteus); else y down.
    pub y_up: bool,
    /// Sheet extent when the file states one.
    pub page: Option<([f64; 2], [f64; 2])>,
    pub shapes: Vec<Shape>,
    /// Graphics were laid out by us (no layout in the file).
    pub schematic: bool,
}

pub type Bounds = ([f64; 2], [f64; 2]);

impl Graphics {
    pub fn is_empty(&self) -> bool {
        !self
            .shapes
            .iter()
            .any(|s| !matches!(s.prim, Prim::Text { .. }))
    }

    pub fn bounds(&self) -> Option<Bounds> {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        let mut add = |p: [f64; 2]| {
            if p[0].is_finite() && p[1].is_finite() {
                lo = [lo[0].min(p[0]), lo[1].min(p[1])];
                hi = [hi[0].max(p[0]), hi[1].max(p[1])];
            }
        };
        for s in &self.shapes {
            match &s.prim {
                Prim::Path { pts, .. } => pts.iter().for_each(|p| add(*p)),
                Prim::Ellipse { c, rx, ry, .. } | Prim::Arc { c, rx, ry, .. } => {
                    let r = rx.max(*ry);
                    add([c[0] - r, c[1] - r]);
                    add([c[0] + r, c[1] + r]);
                }
                Prim::Text {
                    p, s, size, angle, ..
                } => {
                    let w =
                        s.lines().map(|l| l.chars().count()).max().unwrap_or(0) as f64 * size * 0.6;
                    let (sn, cs) = angle.to_radians().sin_cos();
                    add([p[0] - w * cs, p[1] - w * sn]);
                    add([p[0] + w * cs, p[1] + w * sn]);
                }
            }
        }
        if let Some((a, b)) = self.page {
            add(a);
            add(b);
        }
        (lo[0] <= hi[0] && lo[1] <= hi[1]).then_some((lo, hi))
    }
}

pub fn union(a: Option<Bounds>, b: Option<Bounds>) -> Option<Bounds> {
    match (a, b) {
        (Some(a), Some(b)) => Some((
            [a.0[0].min(b.0[0]), a.0[1].min(b.0[1])],
            [a.1[0].max(b.1[0]), a.1[1].max(b.1[1])],
        )),
        (a, None) => a,
        (None, b) => b,
    }
}

pub struct SvgOpts<'a> {
    /// Item id → highlight colour; children (nozzles, segment items) inherit.
    pub highlight: &'a HashMap<String, [u8; 3]>,
    pub extent: Option<Bounds>,
    /// Add tag labels for tagged items whose tag is not already drawn as text.
    pub label_tags: bool,
    pub title: Option<&'a str>,
    pub width: f64,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn rgb(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Expand highlight ids to everything they contain (nozzles of equipment, items of lines/segments, ...).
fn expand_highlight(model: &Model, hl: &HashMap<String, [u8; 3]>) -> HashMap<String, [u8; 3]> {
    let mut out = hl.clone();
    for _ in 0..4 {
        let mut add = Vec::new();
        for it in &model.items {
            if out.contains_key(&it.id) {
                continue;
            }
            for p in [&it.parent, &it.segment, &it.line].into_iter().flatten() {
                if let Some(c) = out.get(p) {
                    add.push((it.id.clone(), *c));
                    break;
                }
            }
        }
        if add.is_empty() {
            break;
        }
        out.extend(add);
    }
    out
}

pub fn to_svg(model: &Model, g: &Graphics, o: &SvgOpts) -> String {
    let hl = expand_highlight(model, o.highlight);
    let (lo, hi) = o
        .extent
        .or_else(|| g.bounds())
        .unwrap_or(([0.0, 0.0], [100.0, 100.0]));
    let span_x = (hi[0] - lo[0]).max(1e-6);
    let span_y = (hi[1] - lo[1]).max(1e-6);
    let margin = 20.0;
    let title_h = if o.title.is_some() { 34.0 } else { 0.0 };
    let k = (o.width - 2.0 * margin) / span_x;
    let height = span_y * k + 2.0 * margin + title_h;
    let y_up = g.y_up;
    let map = |p: [f64; 2]| -> [f64; 2] {
        let x = (p[0] - lo[0]) * k + margin;
        let y = if y_up {
            (hi[1] - p[1]) * k
        } else {
            (p[1] - lo[1]) * k
        } + margin
            + title_h;
        [x, y]
    };
    // Screen rotation sign for a drawing-frame angle (ccw in y-up frames).
    let rot_sign = if y_up { -1.0 } else { 1.0 };
    let mut s = String::with_capacity(g.shapes.len() * 96);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0}" height="{h:.0}" viewBox="0 0 {w:.1} {h:.1}" font-family="Arial, Helvetica, sans-serif">"#,
        w = o.width,
        h = height
    );
    let _ = writeln!(
        s,
        r#"<rect x="0" y="0" width="{:.1}" height="{:.1}" fill="white"/>"#,
        o.width, height
    );
    if let Some(t) = o.title {
        let _ = writeln!(
            s,
            r##"<text x="{margin}" y="24" font-size="18" font-weight="bold" fill="#222">{}</text>"##,
            esc(t)
        );
    }
    let drawn_text: HashSet<&str> = g
        .shapes
        .iter()
        .filter_map(|sh| {
            if let Prim::Text { s, .. } = &sh.prim {
                Some(s.trim())
            } else {
                None
            }
        })
        .collect();
    let text_owners: HashSet<&str> = g
        .shapes
        .iter()
        .filter(|sh| matches!(sh.prim, Prim::Text { .. }))
        .filter_map(|sh| sh.owner.as_deref())
        .collect();
    // Draw highlighted shapes last so they sit on top.
    let mut order: Vec<&Shape> = g
        .shapes
        .iter()
        .filter(|sh| !sh.owner.as_ref().is_some_and(|w| hl.contains_key(w)))
        .collect();
    order.extend(
        g.shapes
            .iter()
            .filter(|sh| sh.owner.as_ref().is_some_and(|w| hl.contains_key(w))),
    );
    for sh in order {
        let hc = sh.owner.as_ref().and_then(|w| hl.get(w)).copied();
        let color = rgb(hc.unwrap_or(sh.color));
        let mut wpx = if sh.width > 0.0 {
            (sh.width * k).clamp(0.7, 6.0)
        } else {
            1.0
        };
        if hc.is_some() {
            wpx = (wpx * 2.2).max(2.2);
        }
        let dash = if sh.dashed {
            format!(r#" stroke-dasharray="{:.1} {:.1}""#, wpx * 5.0, wpx * 3.0)
        } else {
            String::new()
        };
        match &sh.prim {
            Prim::Path { pts, closed, fill } => {
                if pts.len() < 2 {
                    continue;
                }
                let mut d = String::new();
                for (i, p) in pts.iter().enumerate() {
                    let q = map(*p);
                    let _ = write!(
                        d,
                        "{}{:.2},{:.2}",
                        if i == 0 { "M" } else { " L" },
                        q[0],
                        q[1]
                    );
                }
                if *closed {
                    d.push_str(" Z");
                }
                let fill = if *fill { color.clone() } else { "none".into() };
                let _ = writeln!(
                    s,
                    r#"<path d="{d}" fill="{fill}" stroke="{color}" stroke-width="{wpx:.2}" stroke-linejoin="round" stroke-linecap="round"{dash}/>"#
                );
            }
            Prim::Ellipse {
                c,
                rx,
                ry,
                rot,
                fill,
            } => {
                let q = map(*c);
                let fill = if *fill { color.clone() } else { "none".into() };
                let _ = writeln!(
                    s,
                    r#"<ellipse cx="{:.2}" cy="{:.2}" rx="{:.2}" ry="{:.2}" transform="rotate({:.2} {:.2} {:.2})" fill="{fill}" stroke="{color}" stroke-width="{wpx:.2}"{dash}/>"#,
                    q[0],
                    q[1],
                    rx * k,
                    ry * k,
                    rot * rot_sign,
                    q[0],
                    q[1]
                );
            }
            Prim::Arc {
                c,
                rx,
                ry,
                rot,
                start,
                end,
            } => {
                let mut sweep = end - start;
                while sweep <= 0.0 {
                    sweep += 360.0;
                }
                let n = ((sweep / 6.0).ceil() as usize).clamp(4, 90);
                let (sr, cr) = rot.to_radians().sin_cos();
                let mut d = String::new();
                for i in 0..=n {
                    let a = (start + sweep * i as f64 / n as f64).to_radians();
                    let (x, y) = (rx * a.cos(), ry * a.sin());
                    // Arc angles run counter-clockwise in a y-up frame; mirror for y-down frames.
                    let y = if y_up { y } else { -y };
                    let p = [c[0] + x * cr - y * sr, c[1] + x * sr + y * cr];
                    let q = map(p);
                    let _ = write!(
                        d,
                        "{}{:.2},{:.2}",
                        if i == 0 { "M" } else { " L" },
                        q[0],
                        q[1]
                    );
                }
                let _ = writeln!(
                    s,
                    r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="{wpx:.2}"{dash}/>"#
                );
            }
            Prim::Text {
                p,
                s: txt,
                size,
                angle,
                h,
                v,
            } => {
                if txt.trim().is_empty() {
                    continue;
                }
                let q = map(*p);
                let fs = (size * k).max(5.0);
                let anchor = match h {
                    -1 => "start",
                    1 => "end",
                    _ => "middle",
                };
                let dy = match v {
                    1 => 0.8,
                    -1 => 0.0,
                    _ => 0.35,
                };
                let weight = if hc.is_some() {
                    r#" font-weight="bold""#
                } else {
                    ""
                };
                let tr = if angle.abs() > 0.01 {
                    format!(
                        r#" transform="rotate({:.2} {:.2} {:.2})""#,
                        angle * rot_sign,
                        q[0],
                        q[1]
                    )
                } else {
                    String::new()
                };
                for (li, line) in txt.lines().enumerate() {
                    let _ = writeln!(
                        s,
                        r#"<text x="{:.2}" y="{:.2}" dy="{:.2}em" font-size="{fs:.2}" text-anchor="{anchor}" fill="{color}"{weight}{tr}>{}</text>"#,
                        q[0],
                        q[1] + li as f64 * fs * 1.15,
                        dy,
                        esc(line)
                    );
                }
            }
        }
    }
    if o.label_tags && !g.schematic {
        let fs = (2.5 * k).clamp(9.0, 14.0);
        for it in &model.items {
            if it.tag.is_empty()
                || !matches!(
                    it.kind,
                    Kind::Equipment | Kind::Component | Kind::Instrument
                )
            {
                continue;
            }
            let Some(p) = it.pos else { continue };
            if text_owners.contains(it.id.as_str())
                || drawn_text.iter().any(|t| t.contains(it.tag.as_str()))
            {
                continue;
            }
            let q = map(p);
            let color = hl
                .get(&it.id)
                .map(|c| rgb(*c))
                .unwrap_or_else(|| "#1f4e9c".into());
            let _ = writeln!(
                s,
                r#"<text x="{:.2}" y="{:.2}" font-size="{fs:.1}" text-anchor="middle" fill="{color}" stroke="white" stroke-width="2.5" paint-order="stroke">{}</text>"#,
                q[0],
                q[1] - fs * 0.9,
                esc(&it.tag)
            );
        }
    }
    s.push_str("</svg>\n");
    s
}

/// A connectivity schematic: equipment as boxes, valves as bow-ties, instruments as bubbles, lines as edges.
pub fn schematic(model: &Model) -> Graphics {
    let node_ok = |id: &str| {
        model.get(id).is_some_and(|i| match i.kind {
            Kind::Equipment => i
                .parent
                .as_ref()
                .is_none_or(|p| model.get(p).is_none_or(|pi| pi.kind != Kind::Equipment)),
            Kind::Component | Kind::Instrument => true,
            _ => false,
        })
    };
    let mut nodes: Vec<String> = Vec::new();
    let mut idx: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<(usize, usize, EdgeKind, Option<String>)> = Vec::new();
    let add_node = |id: &str, nodes: &mut Vec<String>, idx: &mut HashMap<String, usize>| -> usize {
        *idx.entry(id.to_string()).or_insert_with(|| {
            nodes.push(id.to_string());
            nodes.len() - 1
        })
    };
    for it in &model.items {
        if node_ok(&it.id) && matches!(it.kind, Kind::Equipment | Kind::Component) {
            add_node(&it.id, &mut nodes, &mut idx);
        }
    }
    for e in &model.edges {
        let (a, b) = (model.owner(&e.from), model.owner(&e.to));
        if a == b || !node_ok(&a) || !node_ok(&b) {
            continue;
        }
        let ia = add_node(&a, &mut nodes, &mut idx);
        let ib = add_node(&b, &mut nodes, &mut idx);
        let via = match e.kind {
            EdgeKind::Piping => e
                .via
                .as_ref()
                .and_then(|v| model.get(v))
                .and_then(|s| s.line.clone())
                .or(e.via.clone()),
            EdgeKind::Signal => e.via.clone(),
        };
        edges.push((ia, ib, e.kind, via));
    }
    for it in &model.items {
        if it.kind == Kind::Instrument && node_ok(&it.id) {
            add_node(&it.id, &mut nodes, &mut idx);
        }
    }
    let n = nodes.len();
    // Longest-path layering over a DFS-acyclic subset of edges.
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    {
        let mut state = vec![0u8; n];
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (a, b, _, _) in &edges {
            adj[*a].push(*b);
        }
        fn dfs(
            u: usize,
            adj: &[Vec<usize>],
            state: &mut [u8],
            out: &mut [Vec<usize>],
            indeg: &mut [usize],
        ) {
            state[u] = 1;
            for &v in &adj[u] {
                if state[v] == 1 {
                    continue; // back edge: skip for layering
                }
                if !out[u].contains(&v) {
                    out[u].push(v);
                    indeg[v] += 1;
                }
                if state[v] == 0 {
                    dfs(v, adj, state, out, indeg);
                }
            }
            state[u] = 2;
        }
        for u in 0..n {
            if state[u] == 0 {
                dfs(u, &adj, &mut state, &mut out, &mut indeg);
            }
        }
    }
    let mut layer = vec![0usize; n];
    let mut q: Vec<usize> = (0..n).filter(|&u| indeg[u] == 0).collect();
    let mut deg = indeg.clone();
    while let Some(u) = q.pop() {
        for &v in &out[u] {
            layer[v] = layer[v].max(layer[u] + 1);
            deg[v] -= 1;
            if deg[v] == 0 {
                q.push(v);
            }
        }
    }
    let nl = layer.iter().copied().max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); nl];
    for u in 0..n {
        layers[layer[u]].push(u);
    }
    let mut row = vec![0f64; n];
    for (l, members) in layers.iter().enumerate() {
        let mut keyed: Vec<(f64, usize)> = members
            .iter()
            .map(|&u| {
                let preds: Vec<f64> = edges
                    .iter()
                    .filter(|e| e.1 == u && layer[e.0] < l)
                    .map(|e| row[e.0])
                    .collect();
                let key = if preds.is_empty() {
                    1e9 + u as f64
                } else {
                    preds.iter().sum::<f64>() / preds.len() as f64
                };
                (key, u)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (i, (_, u)) in keyed.into_iter().enumerate() {
            row[u] = i as f64;
        }
    }
    let (dx, dy) = (190.0, 110.0);
    let pos = |u: usize| [40.0 + layer[u] as f64 * dx, 40.0 + row[u] * dy];
    let mut g = Graphics {
        y_up: false,
        page: None,
        shapes: Vec::new(),
        schematic: true,
    };
    let ink = [30, 30, 30];
    let push = |g: &mut Graphics,
                prim: Prim,
                color: [u8; 3],
                width: f64,
                dashed: bool,
                owner: Option<&str>| {
        g.shapes.push(Shape {
            prim,
            color,
            width,
            dashed,
            owner: owner.map(str::to_string),
        });
    };
    let half_w = |u: usize| match model.get(&nodes[u]).map(|i| i.kind) {
        Some(Kind::Equipment) => 55.0,
        Some(Kind::Instrument) => 18.0,
        _ => 13.0,
    };
    for (a, b, kind, via) in &edges {
        let (pa, pb) = (pos(*a), pos(*b));
        let (sa, sb) = (half_w(*a), half_w(*b));
        let (x0, x1) = if pb[0] >= pa[0] {
            (pa[0] + sa, pb[0] - sb)
        } else {
            (pa[0] - sa, pb[0] + sb)
        };
        let xm = (x0 + x1) / 2.0;
        let pts = vec![[x0, pa[1]], [xm, pa[1]], [xm, pb[1]], [x1, pb[1]]];
        let (color, dashed) = match kind {
            EdgeKind::Piping => ([20, 60, 120], false),
            EdgeKind::Signal => ([120, 120, 120], true),
        };
        push(
            &mut g,
            Prim::Path {
                pts,
                closed: false,
                fill: false,
            },
            color,
            1.4,
            dashed,
            via.as_deref(),
        );
        let dir = if x1 >= xm { -1.0 } else { 1.0 };
        let tip = [x1, pb[1]];
        push(
            &mut g,
            Prim::Path {
                pts: vec![
                    [tip[0] + dir * 7.0, tip[1] - 4.0],
                    tip,
                    [tip[0] + dir * 7.0, tip[1] + 4.0],
                ],
                closed: true,
                fill: true,
            },
            color,
            1.0,
            false,
            via.as_deref(),
        );
        if let (EdgeKind::Piping, Some(v)) = (kind, via) {
            if let Some(line) = model.get(v).filter(|l| !l.tag.is_empty()) {
                push(
                    &mut g,
                    Prim::Text {
                        p: [xm + 3.0, (pa[1] + pb[1]) / 2.0 - 4.0],
                        s: line.tag.clone(),
                        size: 9.0,
                        angle: 0.0,
                        h: -1,
                        v: -1,
                    },
                    [20, 60, 120],
                    1.0,
                    false,
                    Some(v),
                );
            }
        }
    }
    for (u, node) in nodes.iter().enumerate() {
        let p = pos(u);
        let Some(it) = model.get(node) else { continue };
        let id = Some(it.id.as_str());
        let short_class = it.class.rsplit('.').next().unwrap_or("").to_string();
        match it.kind {
            Kind::Equipment => {
                let (w, h) = (110.0, 52.0);
                let pts = vec![
                    [p[0] - w / 2.0, p[1] - h / 2.0],
                    [p[0] + w / 2.0, p[1] - h / 2.0],
                    [p[0] + w / 2.0, p[1] + h / 2.0],
                    [p[0] - w / 2.0, p[1] + h / 2.0],
                ];
                push(
                    &mut g,
                    Prim::Path {
                        pts,
                        closed: true,
                        fill: false,
                    },
                    ink,
                    1.8,
                    false,
                    id,
                );
                push(
                    &mut g,
                    Prim::Text {
                        p: [p[0], p[1] - 7.0],
                        s: it.label().to_string(),
                        size: 13.0,
                        angle: 0.0,
                        h: 0,
                        v: 0,
                    },
                    ink,
                    1.0,
                    false,
                    id,
                );
                push(
                    &mut g,
                    Prim::Text {
                        p: [p[0], p[1] + 12.0],
                        s: short_class,
                        size: 9.0,
                        angle: 0.0,
                        h: 0,
                        v: 0,
                    },
                    [90, 90, 90],
                    1.0,
                    false,
                    id,
                );
            }
            Kind::Instrument => {
                push(
                    &mut g,
                    Prim::Ellipse {
                        c: p,
                        rx: 18.0,
                        ry: 18.0,
                        rot: 0.0,
                        fill: false,
                    },
                    [150, 40, 40],
                    1.4,
                    false,
                    id,
                );
                push(
                    &mut g,
                    Prim::Text {
                        p,
                        s: it.label().to_string(),
                        size: 8.5,
                        angle: 0.0,
                        h: 0,
                        v: 0,
                    },
                    [150, 40, 40],
                    1.0,
                    false,
                    id,
                );
            }
            _ => {
                if it.is_valve() {
                    let (w, h) = (13.0, 8.0);
                    push(
                        &mut g,
                        Prim::Path {
                            pts: vec![
                                [p[0] - w, p[1] - h],
                                [p[0] + w, p[1] + h],
                                [p[0] + w, p[1] - h],
                                [p[0] - w, p[1] + h],
                            ],
                            closed: true,
                            fill: false,
                        },
                        ink,
                        1.5,
                        false,
                        id,
                    );
                } else {
                    push(
                        &mut g,
                        Prim::Ellipse {
                            c: p,
                            rx: 6.0,
                            ry: 6.0,
                            rot: 0.0,
                            fill: true,
                        },
                        [80, 80, 80],
                        1.0,
                        false,
                        id,
                    );
                }
                push(
                    &mut g,
                    Prim::Text {
                        p: [p[0], p[1] + 22.0],
                        s: it.label().to_string(),
                        size: 9.5,
                        angle: 0.0,
                        h: 0,
                        v: 0,
                    },
                    ink,
                    1.0,
                    false,
                    id,
                );
                push(
                    &mut g,
                    Prim::Text {
                        p: [p[0], p[1] + 33.0],
                        s: short_class,
                        size: 8.0,
                        angle: 0.0,
                        h: 0,
                        v: 0,
                    },
                    [110, 110, 110],
                    1.0,
                    false,
                    id,
                );
            }
        }
    }
    if let Some((lo, hi)) = g.bounds() {
        g.page = Some(([lo[0] - 30.0, lo[1] - 30.0], [hi[0] + 30.0, hi[1] + 30.0]));
    }
    g
}
