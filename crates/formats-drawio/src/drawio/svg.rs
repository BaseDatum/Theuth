//! Our own SVG renderer for draw.io pages: basic shapes, containers/swimlanes,
//! labels (HTML stripped), orthogonal/straight edges with waypoints, arrowheads
//! and edge labels. Stencils we don't know draw as labelled rectangles.

use super::dom::escape;
use super::model::{Cell, Kind, Page, Rect};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

const FONT: &str =
    "Helvetica, Arial, &apos;Liberation Sans&apos;, &apos;DejaVu Sans&apos;, sans-serif";
const MARGIN: f64 = 20.0;

#[derive(Default)]
pub struct Options {
    /// Cell id -> highlight colour (diff overlays).
    pub highlight: HashMap<String, String>,
    /// Text drawn in the top-left corner (e.g. "before" / "after").
    pub caption: Option<String>,
    /// Force the view to include this extent (shared framing for before/after diff images).
    pub extent: Option<Rect>,
}

fn color(v: Option<&str>, default: &str) -> String {
    let v = v.unwrap_or(default).trim();
    let v = if let Some(inner) = v
        .strip_prefix("light-dark(")
        .and_then(|s| s.strip_suffix(')'))
    {
        inner.split(',').next().unwrap_or("").trim()
    } else {
        v
    };
    match v {
        "" | "default" | "inherit" => default.to_string(),
        "none" => "none".into(),
        _ => escape(v),
    }
}

fn num(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r == r.trunc() {
        format!("{}", r as i64)
    } else {
        format!("{r}")
    }
}

struct Ctx<'a> {
    page: &'a Page,
    out: String,
    hidden: HashSet<String>,
    bounds: Option<Rect>,
}

/// Estimated text width in px (no font metrics available at SVG time).
fn text_width(s: &str, size: f64, bold: bool) -> f64 {
    let mut w = 0.0;
    for ch in s.chars() {
        w += if ch.is_ascii_uppercase() || ch == 'm' || ch == 'w' {
            0.68
        } else if matches!(
            ch,
            'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | ' '
        ) {
            0.3
        } else if ch.is_ascii() {
            0.53
        } else {
            0.9
        };
    }
    w * size * if bold { 1.07 } else { 1.0 }
}

fn wrap(text: &str, width: f64, size: f64, bold: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ') {
            let cand = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if !cur.is_empty() && text_width(&cand, size, bold) > width {
                lines.push(std::mem::take(&mut cur));
                cur = word.to_string();
            } else {
                cur = cand;
            }
        }
        lines.push(cur);
    }
    lines
}

fn dash(c: &Cell, sw: f64) -> String {
    if !c.flag("dashed") {
        return String::new();
    }
    let pat = c.st("dashPattern").map(|p| {
        p.split_whitespace()
            .filter_map(|x| x.parse::<f64>().ok())
            .map(|x| num(x * sw))
            .collect::<Vec<_>>()
            .join(" ")
    });
    let pat = pat
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| format!("{} {}", num(3.0 * sw), num(3.0 * sw)));
    format!(" stroke-dasharray=\"{pat}\"")
}

fn paint(c: &Cell, default_fill: &str, default_stroke: &str) -> String {
    let fill = color(c.st("fillColor"), default_fill);
    let stroke = color(c.st("strokeColor"), default_stroke);
    let sw = c.num("strokeWidth", 1.0);
    let mut s = format!(
        " fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"",
        num(sw)
    );
    s.push_str(&dash(c, sw));
    let op = c.num("opacity", 100.0);
    if op < 100.0 {
        let _ = write!(s, " opacity=\"{}\"", num(op / 100.0));
    }
    let fo = c.num("fillOpacity", 100.0);
    if fo < 100.0 {
        let _ = write!(s, " fill-opacity=\"{}\"", num(fo / 100.0));
    }
    let so = c.num("strokeOpacity", 100.0);
    if so < 100.0 {
        let _ = write!(s, " stroke-opacity=\"{}\"", num(so / 100.0));
    }
    s
}

fn poly(points: &[(f64, f64)]) -> String {
    points
        .iter()
        .map(|(x, y)| format!("{},{}", num(*x), num(*y)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Ray from the centre of `r` towards `toward`, clipped at the shape perimeter.
fn perimeter(r: &Rect, shape: &str, toward: (f64, f64)) -> (f64, f64) {
    let (cx, cy) = (r.cx(), r.cy());
    let (dx, dy) = (toward.0 - cx, toward.1 - cy);
    if dx.abs() < 1e-9 && dy.abs() < 1e-9 || r.w <= 0.0 || r.h <= 0.0 {
        return (cx, cy);
    }
    let (a, b) = (r.w / 2.0, r.h / 2.0);
    let t = match shape {
        "ellipse" | "doubleEllipse" | "umlActor" | "actor" => {
            1.0 / ((dx / a).powi(2) + (dy / b).powi(2)).sqrt()
        }
        "rhombus" => 1.0 / (dx.abs() / a + dy.abs() / b),
        _ => (a / dx.abs()).min(b / dy.abs()),
    };
    (cx + dx * t, cy + dy * t)
}

fn orthogonal(style: &str) -> bool {
    matches!(
        style,
        "orthogonalEdgeStyle" | "elbowEdgeStyle" | "entityRelationEdgeStyle" | "segmentEdgeStyle"
    )
}

impl<'a> Ctx<'a> {
    fn terminal(&self, id: Option<&str>) -> Option<(&'a Cell, Rect)> {
        let c = self.page.get(id?)?;
        Some((c, c.abs?))
    }

    /// Absolute polyline of an edge.
    fn edge_points(&self, e: &Cell) -> Vec<(f64, f64)> {
        let g = e.geom.clone().unwrap_or_default();
        let o = e.origin;
        let way: Vec<(f64, f64)> = g.points.iter().map(|p| (p.0 + o.0, p.1 + o.1)).collect();
        let src = self.terminal(e.source.as_deref());
        let dst = self.terminal(e.target.as_deref());
        let port = |c: &Cell, r: &Rect, px: &str, py: &str| -> Option<(f64, f64)> {
            let x = c.st(px).and_then(|v| v.parse::<f64>().ok());
            let y = c.st(py).and_then(|v| v.parse::<f64>().ok());
            match (x, y) {
                (Some(x), Some(y)) => Some((r.x + r.w * x, r.y + r.h * y)),
                _ => None,
            }
        };
        let sport = src.and_then(|(_, r)| port(e, &r, "exitX", "exitY"));
        let tport = dst.and_then(|(_, r)| port(e, &r, "entryX", "entryY"));
        let sfree = g.source_point.map(|p| (p.0 + o.0, p.1 + o.1));
        let tfree = g.target_point.map(|p| (p.0 + o.0, p.1 + o.1));
        let es = e.st("edgeStyle").unwrap_or("");
        let ortho = orthogonal(es);

        let scenter = src.map(|(_, r)| (r.cx(), r.cy())).or(sfree);
        let tcenter = dst.map(|(_, r)| (r.cx(), r.cy())).or(tfree);
        let (Some(sc), Some(tc)) = (sport.or(scenter), tport.or(tcenter)) else {
            return way;
        };

        if ortho && way.is_empty() {
            if let (Some((sc_, sr)), Some((tc_, tr))) = (src, dst)
                && sport.is_none()
                && tport.is_none()
            {
                return ortho_route(&sr, &tr, &sc_.shape(), &tc_.shape());
            }
            // Ports or free ends: elbow between the two points.
            let (s, t) = (sport.or(sfree).unwrap_or(sc), tport.or(tfree).unwrap_or(tc));
            let s = if sport.is_none() {
                src.map(|(c, r)| side_point(&r, &c.shape(), t)).unwrap_or(s)
            } else {
                s
            };
            let t = if tport.is_none() {
                dst.map(|(c, r)| side_point(&r, &c.shape(), s)).unwrap_or(t)
            } else {
                t
            };
            let horizontal_exit = e
                .st("exitX")
                .map(|x| x == "0" || x == "1")
                .unwrap_or((t.0 - s.0).abs() >= (t.1 - s.1).abs());
            let horizontal_entry = e
                .st("entryX")
                .map(|x| x == "0" || x == "1")
                .unwrap_or(horizontal_exit);
            let mut pts = vec![s];
            match (horizontal_exit, horizontal_entry) {
                (true, true) => {
                    let mx = (s.0 + t.0) / 2.0;
                    pts.extend([(mx, s.1), (mx, t.1)]);
                }
                (false, false) => {
                    let my = (s.1 + t.1) / 2.0;
                    pts.extend([(s.0, my), (t.0, my)]);
                }
                (true, false) => pts.push((t.0, s.1)),
                (false, true) => pts.push((s.0, t.1)),
            }
            pts.push(t);
            return dedup(pts);
        }

        let first_toward = way.first().copied().unwrap_or(tport.unwrap_or(tc));
        let last_from = way.last().copied().unwrap_or(sport.unwrap_or(sc));
        let start = sport
            .or_else(|| src.map(|(c, r)| perimeter(&r, &c.shape(), first_toward)))
            .or(sfree)
            .unwrap_or(sc);
        let end = tport
            .or_else(|| dst.map(|(c, r)| perimeter(&r, &c.shape(), last_from)))
            .or(tfree)
            .unwrap_or(tc);
        let mut pts = vec![start];
        if ortho {
            // Route orthogonally through the waypoints.
            let mut prev = start;
            for p in way.iter().copied().chain(std::iter::once(end)) {
                if (p.0 - prev.0).abs() > 0.5 && (p.1 - prev.1).abs() > 0.5 {
                    pts.push((p.0, prev.1));
                }
                pts.push(p);
                prev = p;
            }
            return dedup(pts);
        }
        pts.extend(way);
        pts.push(end);
        dedup(pts)
    }

    fn render(&mut self, opts: &Options) -> String {
        let page = self.page;
        // Invisible layers hide their subtree.
        for c in &page.cells {
            if !c.visible {
                self.hidden.insert(c.id.clone());
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for c in &page.cells {
                if !self.hidden.contains(&c.id)
                    && c.parent.as_ref().is_some_and(|p| self.hidden.contains(p))
                {
                    self.hidden.insert(c.id.clone());
                    changed = true;
                }
            }
        }
        // Edge polylines first: they feed the content bounds and edge-label positions.
        let mut paths: HashMap<&str, Vec<(f64, f64)>> = HashMap::new();
        for e in page.edges() {
            paths.insert(e.id.as_str(), self.edge_points(e));
        }
        let mut bounds: Option<Rect> = None;
        let mut grow = |r: Rect| bounds = Some(bounds.map_or(r, |b| b.union(&r)));
        for c in page.vertices().filter(|c| !self.hidden.contains(&c.id)) {
            if let Some(r) = c.abs {
                grow(label_box(c, &r).union(&r));
            }
        }
        for (id, pts) in &paths {
            if self.hidden.contains(*id) {
                continue;
            }
            for p in pts {
                grow(Rect {
                    x: p.0,
                    y: p.1,
                    w: 0.0,
                    h: 0.0,
                });
            }
        }
        // Edge-label children (relative geometry on an edge).
        let mut edge_labels: HashMap<&str, Rect> = HashMap::new();
        for c in page.vertices() {
            if c.is_edge_label(page)
                && let Some(pts) = c.parent.as_deref().and_then(|p| paths.get(p))
            {
                let g = c.geom.clone().unwrap_or_default();
                let (mx, my) = label_anchor(pts, &g);
                let fs = c.num("fontSize", 11.0);
                let w = c
                    .label
                    .lines()
                    .map(|l| text_width(l, fs, false))
                    .fold(0.0, f64::max)
                    + 4.0;
                let h = c.label.lines().count().max(1) as f64 * fs * 1.2;
                let r = Rect {
                    x: mx - w / 2.0,
                    y: my - h / 2.0,
                    w,
                    h,
                };
                edge_labels.insert(c.id.as_str(), r);
                grow(r);
            }
        }
        let b = match (bounds, opts.extent) {
            (Some(a), Some(e)) => a.union(&e),
            (a, e) => a.or(e).unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                w: 200.0,
                h: 80.0,
            }),
        };
        self.bounds = Some(b);
        let (vx, vy) = (
            b.x - MARGIN,
            b.y - MARGIN - if opts.caption.is_some() { 24.0 } else { 0.0 },
        );
        let (vw, vh) = (
            b.w + 2.0 * MARGIN,
            b.h + 2.0 * MARGIN + if opts.caption.is_some() { 24.0 } else { 0.0 },
        );
        let bg = page
            .background
            .as_deref()
            .map(|c| color(Some(c), "#ffffff"))
            .unwrap_or_else(|| "#ffffff".into());
        let mut out = String::new();
        let _ = write!(
            out,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" width=\"{w}\" height=\"{h}\" viewBox=\"{x} {y} {w} {h}\" font-family=\"{FONT}\">\n<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{bg}\"/>\n",
            x = num(vx),
            y = num(vy),
            w = num(vw),
            h = num(vh)
        );
        if let Some(cap) = &opts.caption {
            let _ = writeln!(
                out,
                "<text x=\"{}\" y=\"{}\" font-size=\"16\" font-weight=\"bold\" fill=\"#444\">{}</text>",
                num(vx + 8.0),
                num(vy + 20.0),
                escape(cap)
            );
        }
        if page.vertices().next().is_none() && page.edges().next().is_none() {
            let _ = writeln!(
                out,
                "<text x=\"{}\" y=\"{}\" font-size=\"14\" fill=\"#888\" text-anchor=\"middle\">(empty page)</text>",
                num(b.cx()),
                num(b.cy())
            );
        }
        self.out = out;
        // Paint in model order (parents before children), edges after their own layer's vertices
        // would differ from draw.io; draw.io paints in model order, so do the same.
        for c in &page.cells {
            if self.hidden.contains(&c.id) {
                continue;
            }
            match c.kind {
                Kind::Vertex => {
                    if let Some(r) = edge_labels.get(c.id.as_str()) {
                        self.label(c, r, true);
                    } else if let Some(r) = c.abs {
                        self.vertex(c, &r);
                    }
                }
                Kind::Edge => {
                    if let Some(pts) = paths.get(c.id.as_str()) {
                        self.edge(c, pts);
                    }
                }
                _ => {}
            }
        }
        for (id, col) in &opts.highlight {
            if let Some(c) = page.get(id) {
                if let Some(r) = edge_labels.get(id.as_str()).copied().or(c.abs) {
                    let _ = writeln!(
                        self.out,
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{col}\" fill-opacity=\"0.12\" stroke=\"{col}\" stroke-width=\"3\" rx=\"3\"/>",
                        num(r.x - 4.0),
                        num(r.y - 4.0),
                        num(r.w + 8.0),
                        num(r.h + 8.0)
                    );
                } else if let Some(pts) = paths.get(id.as_str()) {
                    let _ = writeln!(
                        self.out,
                        "<polyline points=\"{}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"6\" stroke-opacity=\"0.45\"/>",
                        poly(pts)
                    );
                }
            }
        }
        self.out.push_str("</svg>\n");
        std::mem::take(&mut self.out)
    }

    fn vertex(&mut self, c: &Cell, r: &Rect) {
        let shape = c.shape();
        let rot = c.num("rotation", 0.0);
        if rot != 0.0 {
            let _ = writeln!(
                self.out,
                "<g transform=\"rotate({} {} {})\">",
                num(rot),
                num(r.cx()),
                num(r.cy())
            );
        }
        let (x, y, w, h) = (r.x, r.y, r.w, r.h);
        let o = &mut self.out;
        let rounded = c.flag("rounded") || shape == "rounded";
        let arc = || {
            if c.flag("absoluteArcSize") {
                c.num("arcSize", 10.0) / 2.0
            } else {
                w.min(h) * c.num("arcSize", 15.0) / 100.0
            }
        };
        let rect = |o: &mut String, p: &str, rx: f64| {
            let _ = writeln!(
                o,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"{}{p}/>",
                num(x),
                num(y),
                num(w),
                num(h),
                if rx > 0.0 {
                    format!(" rx=\"{}\"", num(rx))
                } else {
                    String::new()
                }
            );
        };
        let mut label_rect = *r;
        let mut stencil_hint: Option<String> = None;
        match shape.as_str() {
            "text" | "edgeLabel" => {
                let p = paint(c, "none", "none");
                if c.st("fillColor").is_some() || c.st("strokeColor").is_some_and(|s| s != "none") {
                    rect(o, &p, 0.0);
                }
            }
            "group" => {
                if c.st("strokeColor").is_some_and(|s| s != "none")
                    || c.st("fillColor").is_some_and(|s| s != "none")
                {
                    rect(o, &paint(c, "none", "none"), 0.0);
                }
            }
            "ellipse" => {
                let _ = writeln!(
                    o,
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\"{}/>",
                    num(r.cx()),
                    num(r.cy()),
                    num(w / 2.0),
                    num(h / 2.0),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "doubleEllipse" => {
                let p = paint(c, "#ffffff", "#000000");
                let _ = writeln!(
                    o,
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\"{p}/>",
                    num(r.cx()),
                    num(r.cy()),
                    num(w / 2.0),
                    num(h / 2.0)
                );
                let i = (w.min(h) * 0.1).clamp(2.0, 8.0);
                let _ = writeln!(
                    o,
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"none\" stroke=\"{}\"/>",
                    num(r.cx()),
                    num(r.cy()),
                    num(w / 2.0 - i),
                    num(h / 2.0 - i),
                    color(c.st("strokeColor"), "#000000")
                );
            }
            "rhombus" => {
                let pts = [
                    (x + w / 2.0, y),
                    (x + w, y + h / 2.0),
                    (x + w / 2.0, y + h),
                    (x, y + h / 2.0),
                ];
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "triangle" => {
                let pts = match c.st("direction").unwrap_or("east") {
                    "north" => [(x, y + h), (x + w / 2.0, y), (x + w, y + h)],
                    "south" => [(x, y), (x + w, y), (x + w / 2.0, y + h)],
                    "west" => [(x + w, y), (x, y + h / 2.0), (x + w, y + h)],
                    _ => [(x, y), (x + w, y + h / 2.0), (x, y + h)],
                };
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "hexagon" => {
                let s = w * c.num("size", 0.25).min(0.5);
                let s = if c.flag("fixedSize") {
                    c.num("size", 20.0)
                } else {
                    s
                };
                let pts = [
                    (x + s, y),
                    (x + w - s, y),
                    (x + w, y + h / 2.0),
                    (x + w - s, y + h),
                    (x + s, y + h),
                    (x, y + h / 2.0),
                ];
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "parallelogram" | "trapezoid" => {
                let s = if c.flag("fixedSize") {
                    c.num("size", 20.0)
                } else {
                    w * c.num("size", 0.2).min(0.5)
                };
                let pts = if shape == "trapezoid" {
                    vec![(x + s, y), (x + w - s, y), (x + w, y + h), (x, y + h)]
                } else {
                    vec![(x + s, y), (x + w, y), (x + w - s, y + h), (x, y + h)]
                };
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "cylinder" | "cylinder3" | "datastore" | "mxgraph.flowchart.database" => {
                let dy = if c.st("size").is_some() {
                    c.num("size", 15.0)
                } else {
                    (h * 0.15).min(15.0)
                };
                let p = paint(c, "#ffffff", "#000000");
                let rx = w / 2.0;
                let _ = writeln!(
                    o,
                    "<path d=\"M{x0} {y1} A{rx} {dy} 0 0 1 {x1} {y1} L{x1} {y2} A{rx} {dy} 0 0 1 {x0} {y2} Z\"{p}/>",
                    x0 = num(x),
                    x1 = num(x + w),
                    y1 = num(y + dy),
                    y2 = num(y + h - dy),
                    rx = num(rx),
                    dy = num(dy)
                );
                let _ = writeln!(
                    o,
                    "<path d=\"M{} {} A{} {} 0 0 0 {} {}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    num(x),
                    num(y + dy),
                    num(rx),
                    num(dy),
                    num(x + w),
                    num(y + dy),
                    color(c.st("strokeColor"), "#000000"),
                    num(c.num("strokeWidth", 1.0))
                );
                label_rect = Rect {
                    x,
                    y: y + 2.0 * dy,
                    w,
                    h: h - 2.0 * dy,
                };
            }
            "cloud" => {
                let p = paint(c, "#ffffff", "#000000");
                let px = |f: f64| num(x + w * f);
                let py = |f: f64| num(y + h * f);
                let _ = writeln!(
                    o,
                    "<path d=\"M{} {} C{} {} {} {} {} {} C{} {} {} {} {} {} C{} {} {} {} {} {} C{} {} {} {} {} {} C{} {} {} {} {} {} C{} {} {} {} {} {} Z\"{p}/>",
                    px(0.25),
                    py(0.25),
                    px(0.05),
                    py(0.25),
                    px(0.0),
                    py(0.5),
                    px(0.16),
                    py(0.55),
                    px(0.0),
                    py(0.6),
                    px(0.04),
                    py(0.9),
                    px(0.2),
                    py(0.8),
                    px(0.3),
                    py(1.0),
                    px(0.6),
                    py(1.0),
                    px(0.7),
                    py(0.8),
                    px(0.9),
                    py(0.8),
                    px(0.9),
                    py(0.66),
                    px(0.8),
                    py(0.55),
                    px(1.0),
                    py(0.45),
                    px(0.9),
                    py(0.25),
                    px(0.75),
                    py(0.3),
                    px(0.75),
                    py(0.07),
                    px(0.4),
                    py(0.0),
                    px(0.25),
                    py(0.25)
                );
                label_rect = Rect {
                    x: x + w * 0.1,
                    y: y + h * 0.15,
                    w: w * 0.8,
                    h: h * 0.7,
                };
            }
            "document" => {
                let s = h * c.num("size", 0.3).min(0.5);
                let p = paint(c, "#ffffff", "#000000");
                let _ = writeln!(
                    o,
                    "<path d=\"M{x0} {y0} L{x1} {y0} L{x1} {yb} Q{q1x} {q1y} {mx} {yb} Q{q2x} {q2y} {x0} {yb} Z\"{p}/>",
                    x0 = num(x),
                    y0 = num(y),
                    x1 = num(x + w),
                    yb = num(y + h - s / 2.0),
                    q1x = num(x + w * 0.75),
                    q1y = num(y + h - s * 1.2),
                    mx = num(x + w / 2.0),
                    q2x = num(x + w * 0.25),
                    q2y = num(y + h + s * 0.2)
                );
                label_rect = Rect {
                    x,
                    y,
                    w,
                    h: h - s / 2.0,
                };
            }
            "note" | "card" => {
                let s = c
                    .num("size", if shape == "note" { 30.0 } else { 15.0 })
                    .min(w / 2.0)
                    .min(h / 2.0);
                let pts = if shape == "note" {
                    vec![
                        (x, y),
                        (x + w - s, y),
                        (x + w, y + s),
                        (x + w, y + h),
                        (x, y + h),
                    ]
                } else {
                    vec![
                        (x + s, y),
                        (x + w, y),
                        (x + w, y + h),
                        (x, y + h),
                        (x, y + s),
                    ]
                };
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
                if shape == "note" {
                    let _ = writeln!(
                        o,
                        "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\"/>",
                        poly(&[(x + w - s, y), (x + w - s, y + s), (x + w, y + s)]),
                        color(c.st("strokeColor"), "#000000")
                    );
                }
            }
            "process" => {
                let p = paint(c, "#ffffff", "#000000");
                rect(o, &p, 0.0);
                let s = w * c.num("size", 0.1).min(0.5);
                let st = color(c.st("strokeColor"), "#000000");
                let _ = writeln!(
                    o,
                    "<path d=\"M{} {} V{} M{} {} V{}\" stroke=\"{st}\" fill=\"none\"/>",
                    num(x + s),
                    num(y),
                    num(y + h),
                    num(x + w - s),
                    num(y),
                    num(y + h)
                );
            }
            "step" => {
                let s = w * c.num("size", 0.2).min(0.5);
                let pts = [
                    (x, y),
                    (x + w - s, y),
                    (x + w, y + h / 2.0),
                    (x + w - s, y + h),
                    (x, y + h),
                    (x + s, y + h / 2.0),
                ];
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
            }
            "callout" => {
                let s = c.num("size", 30.0).min(h * 0.5);
                let pos = c.num("position", 0.5);
                let bx = x + w * pos;
                let pts = [
                    (x, y),
                    (x + w, y),
                    (x + w, y + h - s),
                    (bx + s * 0.5, y + h - s),
                    (bx, y + h),
                    (bx - s * 0.2, y + h - s),
                    (x, y + h - s),
                ];
                let _ = writeln!(
                    o,
                    "<polygon points=\"{}\"{}/>",
                    poly(&pts),
                    paint(c, "#ffffff", "#000000")
                );
                label_rect = Rect { x, y, w, h: h - s };
            }
            "umlActor" => {
                let st = color(c.st("strokeColor"), "#000000");
                let fill = color(c.st("fillColor"), "#ffffff");
                let sw = num(c.num("strokeWidth", 1.0));
                let hr = (w / 4.0).min(h / 8.0);
                let cx = r.cx();
                let _ = writeln!(
                    o,
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{fill}\" stroke=\"{st}\" stroke-width=\"{sw}\"/>",
                    num(cx),
                    num(y + hr),
                    num(hr)
                );
                let _ = writeln!(
                    o,
                    "<path d=\"M{cx} {a} V{b} M{x0} {c} H{x1} M{cx} {b} L{x0} {yb} M{cx} {b} L{x1} {yb}\" fill=\"none\" stroke=\"{st}\" stroke-width=\"{sw}\"/>",
                    cx = num(cx),
                    a = num(y + 2.0 * hr),
                    b = num(y + h * 2.0 / 3.0),
                    c = num(y + h / 3.0),
                    x0 = num(x),
                    x1 = num(x + w),
                    yb = num(y + h)
                );
            }
            "actor" => {
                let p = paint(c, "#ffffff", "#000000");
                let hr = (w / 4.0).min(h / 4.0);
                let _ = writeln!(
                    o,
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\"{p}/>",
                    num(r.cx()),
                    num(y + hr),
                    num(hr)
                );
                let _ = writeln!(
                    o,
                    "<path d=\"M{} {} C{} {} {} {} {} {} L{} {} L{} {} C{} {} {} {} {} {} Z\"{p}/>",
                    num(x),
                    num(y + h),
                    num(x),
                    num(y + h * 0.5),
                    num(x + w * 0.2),
                    num(y + 2.2 * hr),
                    num(r.cx()),
                    num(y + 2.2 * hr),
                    num(r.cx()),
                    num(y + 2.2 * hr),
                    num(r.cx()),
                    num(y + 2.2 * hr),
                    num(x + w * 0.8),
                    num(y + 2.2 * hr),
                    num(x + w),
                    num(y + h * 0.5),
                    num(x + w),
                    num(y + h)
                );
            }
            "image" => {
                let _ = writeln!(
                    o,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#f3f3f3\" stroke=\"#999999\" stroke-dasharray=\"4 3\"/>",
                    num(x),
                    num(y),
                    num(w),
                    num(h)
                );
                let name = c
                    .st("image")
                    .map(image_name)
                    .unwrap_or_else(|| "image".into());
                stencil_hint = Some(name);
            }
            "line" => {
                let _ = writeln!(
                    o,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/>",
                    num(x),
                    num(r.cy()),
                    num(x + w),
                    num(r.cy()),
                    color(c.st("strokeColor"), "#000000"),
                    num(c.num("strokeWidth", 1.0)),
                    dash(c, c.num("strokeWidth", 1.0))
                );
            }
            "swimlane" | "table" => {
                let start = c.num("startSize", 23.0);
                let horizontal = c.st("horizontal") != Some("0");
                let p = paint(c, "#ffffff", "#000000");
                let rx = if rounded { arc() } else { 0.0 };
                let st = color(c.st("strokeColor"), "#000000");
                let fill = color(c.st("fillColor"), "#ffffff");
                let body = color(c.st("swimlaneFillColor"), "none");
                // Header filled with fillColor, body with swimlaneFillColor (default none, so
                // edges and shapes painted earlier stay visible), then the outline on top.
                let (hx, hy, hw, hh) = if horizontal {
                    (x, y, w, start.min(h))
                } else {
                    (x, y, start.min(w), h)
                };
                if fill != "none" {
                    let _ = writeln!(
                        o,
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{fill}\" stroke=\"none\"{}/>",
                        num(hx),
                        num(hy),
                        num(hw),
                        num(hh),
                        if rx > 0.0 {
                            format!(" rx=\"{}\"", num(rx))
                        } else {
                            String::new()
                        }
                    );
                }
                if body != "none" {
                    let (bx, by, bw, bh) = if horizontal {
                        (x, y + start, w, h - start)
                    } else {
                        (x + start, y, w - start, h)
                    };
                    let _ = writeln!(
                        o,
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{body}\" stroke=\"none\"/>",
                        num(bx),
                        num(by),
                        num(bw),
                        num(bh)
                    );
                }
                rect(
                    o,
                    &p.replacen(&format!(" fill=\"{fill}\""), " fill=\"none\"", 1),
                    rx,
                );
                if c.st("swimlaneLine") != Some("0") {
                    if horizontal {
                        let _ = writeln!(
                            o,
                            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{st}\"/>",
                            num(x),
                            num(y + start),
                            num(x + w),
                            num(y + start)
                        );
                    } else {
                        let _ = writeln!(
                            o,
                            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{st}\"/>",
                            num(x + start),
                            num(y),
                            num(x + start),
                            num(y + h)
                        );
                    }
                }
                if horizontal {
                    label_rect = Rect { x, y, w, h: start };
                } else {
                    // Vertical header: rotated label.
                    let fs = c.num("fontSize", 11.0);
                    let bold =
                        (c.num("fontStyle", 0.0) as i64) & 1 == 1 || c.st("fontStyle").is_none();
                    let _ = writeln!(
                        o,
                        "<text x=\"{cx}\" y=\"{cy}\" transform=\"rotate(-90 {cx} {cy})\" text-anchor=\"middle\" dominant-baseline=\"central\" font-size=\"{fs}\" fill=\"{fc}\"{fw}>{t}</text>",
                        cx = num(x + start / 2.0),
                        cy = num(r.cy()),
                        fs = num(fs),
                        fc = color(c.st("fontColor"), "#000000"),
                        fw = if bold { " font-weight=\"bold\"" } else { "" },
                        t = escape(&c.label.replace('\n', " "))
                    );
                    if rot != 0.0 {
                        o.push_str("</g>\n");
                    }
                    return;
                }
            }
            "rectangle" | "rounded" | "label" => {
                rect(
                    o,
                    &paint(c, "#ffffff", "#000000"),
                    if rounded { arc() } else { 0.0 },
                );
            }
            other => {
                // Unknown / stencil shape: labelled rectangle, plus the stencil name when unlabelled.
                rect(
                    o,
                    &paint(c, "#ffffff", "#000000"),
                    if rounded { arc() } else { 0.0 },
                );
                if c.label.trim().is_empty() {
                    stencil_hint =
                        Some(other.rsplit('.').next().unwrap_or(other).replace('_', " "));
                }
            }
        }
        if let Some(hint) = stencil_hint
            && c.label.trim().is_empty()
        {
            let fs = (h / 4.0)
                .min(w * 0.95 / (hint.chars().count().max(1) as f64 * 0.55))
                .clamp(4.0, 11.0);
            let _ = writeln!(
                o,
                "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" dominant-baseline=\"central\" font-size=\"{}\" font-style=\"italic\" fill=\"#777777\">{}</text>",
                num(r.cx()),
                num(r.cy()),
                num(fs),
                escape(&hint)
            );
        }
        let lr = if shape == "swimlane" || shape == "table" {
            label_rect
        } else {
            label_box(c, &label_rect)
        };
        self.label(c, &lr, false);
        if rot != 0.0 {
            self.out.push_str("</g>\n");
        }
    }

    fn label(&mut self, c: &Cell, r: &Rect, edge_label: bool) {
        if c.label.trim().is_empty() || c.st("noLabel") == Some("1") {
            return;
        }
        let fs = c.num("fontSize", 11.0);
        let fstyle = c.num(
            "fontStyle",
            if c.shape() == "swimlane" && c.st("fontStyle").is_none() {
                1.0
            } else {
                0.0
            },
        ) as i64;
        let bold = fstyle & 1 != 0;
        let spacing = c.num("spacing", 2.0);
        let sl = spacing + c.num("spacingLeft", 0.0);
        let sr = spacing + c.num("spacingRight", 0.0);
        let stp = spacing + c.num("spacingTop", 0.0);
        let sb = spacing + c.num("spacingBottom", 0.0);
        let inner_w = (r.w - sl - sr).max(1.0);
        let lines = if c.st("whiteSpace") == Some("wrap") && !edge_label && r.w > 0.0 {
            wrap(&c.label, inner_w, fs, bold)
        } else {
            c.label.split('\n').map(String::from).collect()
        };
        let lh = fs * 1.2;
        let total = lh * lines.len() as f64;
        let align = c.st("align").unwrap_or("center");
        let valign = c.st("verticalAlign").unwrap_or("middle");
        let (x, anchor) = match align {
            "left" => (r.x + sl, "start"),
            "right" => (r.x + r.w - sr, "end"),
            _ => (r.x + (sl - sr) / 2.0 + r.w / 2.0, "middle"),
        };
        let top = match valign {
            "top" => r.y + stp,
            "bottom" => r.y + r.h - sb - total,
            _ => r.y + (r.h - total) / 2.0 + (stp - sb) / 2.0,
        };
        let bg = c
            .st("labelBackgroundColor")
            .map(|b| color(Some(b), "#ffffff"))
            .or(if edge_label || c.shape() == "edgeLabel" {
                Some("#ffffff".into())
            } else {
                None
            });
        if let Some(bg) = bg.filter(|b| b != "none") {
            let tw = lines
                .iter()
                .map(|l| text_width(l, fs, bold))
                .fold(0.0, f64::max);
            let bx = match anchor {
                "start" => x,
                "end" => x - tw,
                _ => x - tw / 2.0,
            };
            let _ = writeln!(
                self.out,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{bg}\"/>",
                num(bx - 2.0),
                num(top),
                num(tw + 4.0),
                num(total)
            );
        }
        let mut attrs = format!(
            " font-size=\"{}\" fill=\"{}\" text-anchor=\"{anchor}\"",
            num(fs),
            color(c.st("fontColor"), "#000000")
        );
        if bold {
            attrs.push_str(" font-weight=\"bold\"");
        }
        if fstyle & 2 != 0 {
            attrs.push_str(" font-style=\"italic\"");
        }
        if fstyle & 4 != 0 {
            attrs.push_str(" text-decoration=\"underline\"");
        }
        if let Some(ff) = c.st("fontFamily") {
            let _ = write!(attrs, " font-family=\"{}, {FONT}\"", escape(ff));
        }
        let op = c.num("textOpacity", 100.0) * c.num("opacity", 100.0) / 100.0;
        if op < 100.0 {
            let _ = write!(attrs, " opacity=\"{}\"", num(op / 100.0));
        }
        let _ = write!(self.out, "<text{attrs}>");
        for (i, l) in lines.iter().enumerate() {
            let baseline = top + lh * i as f64 + fs * 0.95;
            let _ = write!(
                self.out,
                "<tspan x=\"{}\" y=\"{}\">{}</tspan>",
                num(x),
                num(baseline),
                escape(l)
            );
        }
        self.out.push_str("</text>\n");
    }

    fn edge(&mut self, e: &Cell, pts: &[(f64, f64)]) {
        if pts.len() < 2 {
            return;
        }
        let st = color(e.st("strokeColor"), "#000000");
        if st == "none" {
            return;
        }
        let sw = e.num("strokeWidth", 1.0);
        let mut attrs = format!(
            " fill=\"none\" stroke=\"{st}\" stroke-width=\"{}\"",
            num(sw)
        );
        attrs.push_str(&dash(e, sw));
        let op = e.num("opacity", 100.0);
        if op < 100.0 {
            let _ = write!(attrs, " opacity=\"{}\"", num(op / 100.0));
        }
        let rounded = e.flag("rounded");
        let d = if rounded && pts.len() > 2 {
            rounded_path(pts, 10.0)
        } else {
            format!("M{}", poly(pts).replace(' ', " L"))
        };
        let _ = writeln!(self.out, "<path d=\"{d}\"{attrs}/>");
        let end = e.st("endArrow").unwrap_or("classic");
        let start = e.st("startArrow").unwrap_or("none");
        let n = pts.len();
        self.arrow(
            end,
            pts[n - 2],
            pts[n - 1],
            e.num("endSize", 6.0),
            e.st("endFill") != Some("0"),
            &st,
            sw,
        );
        self.arrow(
            start,
            pts[1],
            pts[0],
            e.num("startSize", 6.0),
            e.st("startFill") != Some("0"),
            &st,
            sw,
        );
        if !e.label.trim().is_empty() {
            let (mx, my) = label_anchor(pts, &e.geom.clone().unwrap_or_default());
            let fs = e.num("fontSize", 11.0);
            let w = e
                .label
                .lines()
                .map(|l| text_width(l, fs, false))
                .fold(0.0, f64::max)
                + 4.0;
            let h = e.label.lines().count().max(1) as f64 * fs * 1.2;
            let r = Rect {
                x: mx - w / 2.0,
                y: my - h / 2.0,
                w,
                h,
            };
            self.label(e, &r, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn arrow(
        &mut self,
        kind: &str,
        from: (f64, f64),
        tip: (f64, f64),
        size: f64,
        filled: bool,
        stroke: &str,
        sw: f64,
    ) {
        if kind == "none" || kind.is_empty() {
            return;
        }
        let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-6 {
            return;
        }
        let (ux, uy) = (dx / len, dy / len);
        let (nx, ny) = (-uy, ux);
        let l = size + sw;
        let hw = l / 2.0;
        let p = |a: f64, b: f64| (tip.0 - ux * a + nx * b, tip.1 - uy * a + ny * b);
        let fill = if filled {
            stroke.to_string()
        } else {
            "#ffffff".into()
        };
        let base = format!(" stroke=\"{stroke}\" stroke-width=\"{}\"", num(sw));
        match kind {
            "open" | "openThin" => {
                let _ = writeln!(
                    self.out,
                    "<polyline points=\"{}\" fill=\"none\"{base}/>",
                    poly(&[p(l, hw), tip, p(l, -hw)])
                );
            }
            "oval" | "circle" | "circlePlus" => {
                let r = size * 0.5 + sw;
                let _ = writeln!(
                    self.out,
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{fill}\"{base}/>",
                    num(tip.0 - ux * r),
                    num(tip.1 - uy * r),
                    num(r)
                );
            }
            "diamond" | "diamondThin" => {
                let w = if kind == "diamondThin" { hw * 0.6 } else { hw };
                let _ = writeln!(
                    self.out,
                    "<polygon points=\"{}\" fill=\"{fill}\"{base}/>",
                    poly(&[tip, p(l, w), p(2.0 * l, 0.0), p(l, -w)])
                );
            }
            "dash" => {
                let _ = writeln!(
                    self.out,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"{base}/>",
                    num(p(0.0, hw).0),
                    num(p(0.0, hw).1),
                    num(p(0.0, -hw).0),
                    num(p(0.0, -hw).1)
                );
            }
            "ERmandOne" | "ERone" | "ERmany" | "ERoneToMany" | "ERzeroToMany" | "ERzeroToOne" => {
                let a = p(l * 0.8, hw * 1.2);
                let b = p(l * 0.8, -hw * 1.2);
                let _ = writeln!(
                    self.out,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"{base}/>",
                    num(a.0),
                    num(a.1),
                    num(b.0),
                    num(b.1)
                );
                if kind.contains("Many") || kind == "ERmany" {
                    let _ = writeln!(
                        self.out,
                        "<polyline points=\"{}\" fill=\"none\"{base}/>",
                        poly(&[p(0.0, hw * 1.2), p(l, 0.0), p(0.0, -hw * 1.2)])
                    );
                }
            }
            "classicThin" | "blockThin" => {
                let _ = writeln!(
                    self.out,
                    "<polygon points=\"{}\" fill=\"{fill}\"{base}/>",
                    poly(&[tip, p(l, hw * 0.7), p(l * 0.8, 0.0), p(l, -hw * 0.7)])
                );
            }
            "block" => {
                let _ = writeln!(
                    self.out,
                    "<polygon points=\"{}\" fill=\"{fill}\"{base}/>",
                    poly(&[tip, p(l, hw), p(l, -hw)])
                );
            }
            _ => {
                // classic (and unknown markers)
                let _ = writeln!(
                    self.out,
                    "<polygon points=\"{}\" fill=\"{fill}\"{base}/>",
                    poly(&[tip, p(l, hw), p(l * 0.75, 0.0), p(l, -hw)])
                );
            }
        }
    }
}

fn image_name(src: &str) -> String {
    if let Some(data) = src.strip_prefix("data:") {
        let mime = data.split([';', ',']).next().unwrap_or("image");
        return format!("embedded {mime}");
    }
    let file = src.rsplit('/').next().unwrap_or(src);
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    // Drop size suffixes like "_128x128" that stencil libraries append.
    let stem = match stem.rsplit_once('_') {
        Some((s, size))
            if size.split('x').count() == 2
                && size
                    .split('x')
                    .all(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty()) =>
        {
            s
        }
        _ => stem,
    };
    stem.replace('_', " ").chars().take(40).collect()
}

/// Box the label is laid out in: the shape box, or beside it per labelPosition / verticalLabelPosition.
fn label_box(c: &Cell, r: &Rect) -> Rect {
    let mut b = *r;
    match c.st("labelPosition") {
        Some("left") => b.x -= r.w,
        Some("right") => b.x += r.w,
        _ => {}
    }
    match c.st("verticalLabelPosition") {
        Some("top") => b.y -= r.h,
        Some("bottom") => b.y += r.h,
        _ => {}
    }
    if b != *r && !c.label.trim().is_empty() {
        // Outside labels: give them a height that fits the text.
        let fs = c.num("fontSize", 11.0);
        let lines = c.label.lines().count().max(1) as f64;
        if c.st("verticalLabelPosition") == Some("bottom") {
            b.h = b.h.min(lines * fs * 1.2 + 6.0).max(lines * fs * 1.2 + 4.0);
        }
        let tw = c
            .label
            .lines()
            .map(|l| text_width(l, fs, false))
            .fold(0.0, f64::max);
        if tw > b.w {
            b.x -= (tw - b.w) / 2.0;
            b.w = tw;
        }
    }
    b
}

fn side_point(r: &Rect, shape: &str, toward: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (toward.0 - r.cx(), toward.1 - r.cy());
    let _ = shape;
    if dx.abs() * r.h >= dy.abs() * r.w {
        (if dx > 0.0 { r.x + r.w } else { r.x }, r.cy())
    } else {
        (r.cx(), if dy > 0.0 { r.y + r.h } else { r.y })
    }
}

fn ortho_route(s: &Rect, t: &Rect, _ss: &str, _ts: &str) -> Vec<(f64, f64)> {
    // Overlapping in x: straight vertical segment.
    let ox0 = s.x.max(t.x);
    let ox1 = (s.x + s.w).min(t.x + t.w);
    if ox1 - ox0 > 4.0 && (t.y >= s.y + s.h || s.y >= t.y + t.h) {
        let x = (ox0 + ox1) / 2.0;
        let x = if (s.cx() - t.cx()).abs() < 1.0 {
            s.cx()
        } else {
            x
        };
        return if t.y >= s.y + s.h {
            vec![(x, s.y + s.h), (x, t.y)]
        } else {
            vec![(x, s.y), (x, t.y + t.h)]
        };
    }
    let oy0 = s.y.max(t.y);
    let oy1 = (s.y + s.h).min(t.y + t.h);
    if oy1 - oy0 > 4.0 && (t.x >= s.x + s.w || s.x >= t.x + t.w) {
        let y = (oy0 + oy1) / 2.0;
        let y = if (s.cy() - t.cy()).abs() < 1.0 {
            s.cy()
        } else {
            y
        };
        return if t.x >= s.x + s.w {
            vec![(s.x + s.w, y), (t.x, y)]
        } else {
            vec![(s.x, y), (t.x + t.w, y)]
        };
    }
    let (dx, dy) = (t.cx() - s.cx(), t.cy() - s.cy());
    if dx.abs() >= dy.abs() {
        let sx = if dx > 0.0 { s.x + s.w } else { s.x };
        let tx = if dx > 0.0 { t.x } else { t.x + t.w };
        let mx = (sx + tx) / 2.0;
        dedup(vec![(sx, s.cy()), (mx, s.cy()), (mx, t.cy()), (tx, t.cy())])
    } else {
        let sy = if dy > 0.0 { s.y + s.h } else { s.y };
        let ty = if dy > 0.0 { t.y } else { t.y + t.h };
        let my = (sy + ty) / 2.0;
        dedup(vec![(s.cx(), sy), (s.cx(), my), (t.cx(), my), (t.cx(), ty)])
    }
}

fn dedup(pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for p in pts {
        if out
            .last()
            .is_none_or(|q| (q.0 - p.0).abs() > 0.01 || (q.1 - p.1).abs() > 0.01)
        {
            out.push(p);
        }
    }
    out
}

/// Edge label anchor: geometry x in -1..1 along the path, y perpendicular, plus the offset point.
fn label_anchor(pts: &[(f64, f64)], g: &super::model::Geom) -> (f64, f64) {
    let t = ((g.x + 1.0) / 2.0).clamp(0.0, 1.0);
    let (x, y) = along(pts, t);
    // Direction of the segment holding the anchor.
    let total: f64 = pts
        .windows(2)
        .map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt())
        .sum();
    let mut want = total * t;
    let (mut nx, mut ny) = (1.0, 0.0);
    for w in pts.windows(2) {
        let l = ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        if l > 0.0 {
            nx = (w[1].0 - w[0].0) / l;
            ny = (w[1].1 - w[0].1) / l;
            if want <= l {
                break;
            }
        }
        want -= l;
    }
    let off = g.offset.unwrap_or((0.0, 0.0));
    (x + ny * g.y + off.0, y - nx * g.y + off.1)
}

/// Point at fraction `t` (0..1) of the polyline length.
pub fn along(pts: &[(f64, f64)], t: f64) -> (f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0);
    }
    let total: f64 = pts
        .windows(2)
        .map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt())
        .sum();
    let mut want = total * t.clamp(0.0, 1.0);
    for w in pts.windows(2) {
        let l = ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        if want <= l && l > 0.0 {
            let f = want / l;
            return (
                w[0].0 + (w[1].0 - w[0].0) * f,
                w[0].1 + (w[1].1 - w[0].1) * f,
            );
        }
        want -= l;
    }
    *pts.last().unwrap()
}

fn rounded_path(pts: &[(f64, f64)], radius: f64) -> String {
    let mut d = format!("M{} {}", num(pts[0].0), num(pts[0].1));
    for i in 1..pts.len() - 1 {
        let (p0, p1, p2) = (pts[i - 1], pts[i], pts[i + 1]);
        let l1 = ((p1.0 - p0.0).powi(2) + (p1.1 - p0.1).powi(2)).sqrt();
        let l2 = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
        let r = radius.min(l1 / 2.0).min(l2 / 2.0);
        if r <= 0.0 {
            let _ = write!(d, " L{} {}", num(p1.0), num(p1.1));
            continue;
        }
        let a = (p1.0 - (p1.0 - p0.0) / l1 * r, p1.1 - (p1.1 - p0.1) / l1 * r);
        let b = (p1.0 + (p2.0 - p1.0) / l2 * r, p1.1 + (p2.1 - p1.1) / l2 * r);
        let _ = write!(
            d,
            " L{} {} Q{} {} {} {}",
            num(a.0),
            num(a.1),
            num(p1.0),
            num(p1.1),
            num(b.0),
            num(b.1)
        );
    }
    let l = pts[pts.len() - 1];
    let _ = write!(d, " L{} {}", num(l.0), num(l.1));
    d
}

pub fn page_svg(page: &Page, opts: &Options) -> String {
    let mut ctx = Ctx {
        page,
        out: String::new(),
        hidden: HashSet::new(),
        bounds: None,
    };
    ctx.render(opts)
}

/// Drawn content extent of a page (shapes, outside labels, edges, edge labels), before margins.
pub fn content_bounds(page: &Page) -> Option<Rect> {
    let mut ctx = Ctx {
        page,
        out: String::new(),
        hidden: HashSet::new(),
        bounds: None,
    };
    ctx.render(&Options::default());
    ctx.bounds
}

/// Absolute edge polylines (used by query/inspect for geometry summaries).
pub fn edge_path(page: &Page, edge: &Cell) -> Vec<(f64, f64)> {
    let ctx = Ctx {
        page,
        out: String::new(),
        hidden: HashSet::new(),
        bounds: None,
    };
    ctx.edge_points(edge)
}
