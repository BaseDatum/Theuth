//! Typed view of a decoded mxfile: pages, cells, styles, geometry, absolute bounds.

/// Label normalised for matching: lowercase, whitespace runs (incl. line breaks) collapsed to one space.
pub fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

use super::dom::Element;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect {
            x,
            y,
            w: (self.x + self.w).max(o.x + o.w) - x,
            h: (self.y + self.h).max(o.y + o.h) - y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Root,
    Layer,
    Vertex,
    Edge,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Root => "root",
            Kind::Layer => "layer",
            Kind::Vertex => "vertex",
            Kind::Edge => "edge",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geom {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub relative: bool,
    pub points: Vec<(f64, f64)>,
    pub source_point: Option<(f64, f64)>,
    pub target_point: Option<(f64, f64)>,
    pub offset: Option<(f64, f64)>,
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub id: String,
    pub parent: Option<String>,
    pub kind: Kind,
    /// Raw `value` / UserObject `label` (may be HTML).
    pub value: String,
    /// Plain text label (HTML stripped, entities decoded, placeholders resolved).
    pub label: String,
    pub style_raw: String,
    pub style_names: Vec<String>,
    pub style: BTreeMap<String, String>,
    pub geom: Option<Geom>,
    pub source: Option<String>,
    pub target: Option<String>,
    /// Extra attributes of a UserObject/object wrapper (link, tooltip, custom data).
    pub data: BTreeMap<String, String>,
    pub visible: bool,
    /// Absolute bounds (vertices only, edge labels resolved later).
    pub abs: Option<Rect>,
    /// Absolute origin of the coordinate system this cell's geometry lives in.
    pub origin: (f64, f64),
}

impl Cell {
    pub fn st(&self, k: &str) -> Option<&str> {
        self.style.get(k).map(|s| s.as_str())
    }
    pub fn num(&self, k: &str, default: f64) -> f64 {
        self.st(k)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }
    pub fn flag(&self, k: &str) -> bool {
        matches!(self.st(k), Some("1") | Some("true"))
    }
    /// Resolved shape name: `shape=` style, else a named base style, else "rectangle".
    pub fn shape(&self) -> String {
        if let Some(s) = self.st("shape") {
            return s.to_string();
        }
        for n in &self.style_names {
            let n = n.as_str();
            if matches!(
                n,
                "ellipse"
                    | "rhombus"
                    | "triangle"
                    | "swimlane"
                    | "text"
                    | "label"
                    | "image"
                    | "group"
                    | "line"
                    | "edgeLabel"
                    | "rounded"
            ) {
                return n.to_string();
            }
        }
        if self.kind == Kind::Edge {
            "connector".into()
        } else {
            "rectangle".into()
        }
    }
    pub fn link(&self) -> Option<&str> {
        self.data
            .get("link")
            .map(|s| s.as_str())
            .or(self.st("link"))
    }
    pub fn is_edge_label(&self, page: &Page) -> bool {
        self.kind == Kind::Vertex
            && self.geom.as_ref().is_some_and(|g| g.relative)
            && self
                .parent
                .as_deref()
                .and_then(|p| page.get(p))
                .is_some_and(|p| p.kind == Kind::Edge)
    }
    pub fn to_json(&self, page: &Page) -> Value {
        let mut v = json!({
            "page": page.name,
            "id": self.id,
            "kind": self.kind.as_str(),
            "label": self.label,
            "shape": self.shape(),
            "style": self.style_raw,
        });
        let o = v.as_object_mut().unwrap();
        if let Some(p) = &self.parent {
            o.insert("parent".into(), json!(p));
        }
        if let Some(r) = self.abs {
            o.insert(
                "bounds".into(),
                json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h}),
            );
        }
        if self.kind == Kind::Edge {
            o.insert("source".into(), json!(self.source));
            o.insert("target".into(), json!(self.target));
            if let Some(g) = &self.geom
                && !g.points.is_empty()
            {
                o.insert(
                    "waypoints".into(),
                    json!(g.points.iter().map(|p| [p.0, p.1]).collect::<Vec<_>>()),
                );
            }
        }
        if !self.data.is_empty() {
            o.insert("data".into(), json!(self.data));
        }
        if !self.visible {
            o.insert("visible".into(), json!(false));
        }
        v
    }
}

#[derive(Debug, Clone)]
pub struct Page {
    pub index: usize,
    pub id: String,
    pub name: String,
    pub cells: Vec<Cell>,
    pub by_id: HashMap<String, usize>,
    pub background: Option<String>,
}

impl Page {
    pub fn get(&self, id: &str) -> Option<&Cell> {
        self.by_id.get(id).map(|i| &self.cells[*i])
    }
    pub fn vertices(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().filter(|c| c.kind == Kind::Vertex)
    }
    pub fn edges(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().filter(|c| c.kind == Kind::Edge)
    }
    pub fn layers(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().filter(|c| c.kind == Kind::Layer)
    }
    pub fn children(&self, id: &str) -> impl Iterator<Item = &Cell> {
        self.cells
            .iter()
            .filter(move |c| c.parent.as_deref() == Some(id))
    }
    /// Bounds of all drawable content (vertices and edge points).
    pub fn bounds(&self) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        let mut add = |x: Rect| r = Some(r.map_or(x, |a| a.union(&x)));
        for c in &self.cells {
            if let Some(a) = c.abs {
                add(a);
            }
            if c.kind == Kind::Edge
                && let Some(g) = &c.geom
            {
                for p in g
                    .points
                    .iter()
                    .chain(g.source_point.iter())
                    .chain(g.target_point.iter())
                {
                    add(Rect {
                        x: p.0 + c.origin.0,
                        y: p.1 + c.origin.1,
                        w: 0.0,
                        h: 0.0,
                    });
                }
            }
        }
        r
    }
}

pub fn parse_style(s: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let mut names = Vec::new();
    let mut map = BTreeMap::new();
    for part in s.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((k, v)) => {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
            None => names.push(part.to_string()),
        }
    }
    (names, map)
}

/// Strip HTML to text: block tags and <br> become newlines, entities decoded.
pub fn html_to_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '<' {
            let end = s[i..].find('>').map(|e| i + e);
            let Some(end) = end else {
                out.push(ch);
                continue;
            };
            let tag = s[i + 1..end]
                .trim()
                .trim_start_matches('/')
                .to_ascii_lowercase();
            let name: String = tag
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let closing = s[i + 1..].starts_with('/');
            if matches!(name.as_str(), "br")
                || (matches!(
                    name.as_str(),
                    "div" | "p" | "li" | "tr" | "h1" | "h2" | "h3" | "h4"
                ) && !closing
                    && !out.is_empty()
                    && !out.ends_with('\n'))
            {
                out.push('\n');
            }
            while let Some((j, _)) = chars.peek() {
                if *j <= end {
                    chars.next();
                } else {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    let decoded = decode_entities(&out);
    decoded
        .lines()
        .map(|l| l.replace('\u{a0}', " ").trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p..];
        let Some(semi) = after.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &after[1..];
            continue;
        };
        let ent = &after[1..semi];
        let rep = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "laquo" => Some('«'),
            "raquo" => Some('»'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "hellip" => Some('…'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "middot" => Some('·'),
            "bull" => Some('•'),
            "times" => Some('×'),
            "divide" => Some('÷'),
            "deg" => Some('°'),
            "plusmn" => Some('±'),
            "micro" => Some('µ'),
            "Omega" => Some('Ω'),
            "ohm" => Some('Ω'),
            "copy" => Some('©'),
            "reg" => Some('®'),
            "trade" => Some('™'),
            "sect" => Some('§'),
            "para" => Some('¶'),
            "euro" => Some('€'),
            "pound" => Some('£'),
            "yen" => Some('¥'),
            "cent" => Some('¢'),
            "larr" => Some('←'),
            "rarr" => Some('→'),
            "uarr" => Some('↑'),
            "darr" => Some('↓'),
            "harr" => Some('↔'),
            "le" => Some('≤'),
            "ge" => Some('≥'),
            "ne" => Some('≠'),
            "frac12" => Some('½'),
            "frac14" => Some('¼'),
            "frac34" => Some('¾'),
            "sup2" => Some('²'),
            "sup3" => Some('³'),
            "check" => Some('✓'),
            "zwnj" | "zwj" | "shy" => Some('\u{200b}'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match rep {
            Some(c) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn f(e: &Element, k: &str) -> f64 {
    e.attr(k)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn point(e: &Element) -> (f64, f64) {
    (f(e, "x"), f(e, "y"))
}

fn parse_geom(g: &Element) -> Geom {
    let mut geom = Geom {
        x: f(g, "x"),
        y: f(g, "y"),
        w: f(g, "width"),
        h: f(g, "height"),
        relative: g.attr("relative") == Some("1"),
        ..Default::default()
    };
    for c in g.elements() {
        match (c.name.as_str(), c.attr("as")) {
            ("mxPoint", Some("sourcePoint")) => geom.source_point = Some(point(c)),
            ("mxPoint", Some("targetPoint")) => geom.target_point = Some(point(c)),
            ("mxPoint", Some("offset")) => geom.offset = Some(point(c)),
            ("Array", Some("points")) => {
                geom.points = c
                    .elements()
                    .filter(|p| p.name == "mxPoint")
                    .map(point)
                    .collect()
            }
            _ => {}
        }
    }
    geom
}

fn parse_cell(wrapper: Option<&Element>, cell: &Element) -> Cell {
    let id = wrapper
        .and_then(|w| w.attr("id"))
        .or(cell.attr("id"))
        .unwrap_or("")
        .to_string();
    let value = match wrapper {
        Some(w) => w.attr("label").unwrap_or(""),
        None => cell.attr("value").unwrap_or(""),
    }
    .to_string();
    let style_raw = cell.attr("style").unwrap_or("").to_string();
    let (style_names, style) = parse_style(&style_raw);
    let mut data = BTreeMap::new();
    if let Some(w) = wrapper {
        for (k, v) in &w.attrs {
            if k != "id" && k != "label" {
                data.insert(k.clone(), v.clone());
            }
        }
    }
    let kind = if cell.attr("vertex") == Some("1") {
        Kind::Vertex
    } else if cell.attr("edge") == Some("1") {
        Kind::Edge
    } else {
        Kind::Other
    };
    let html = style.get("html").map(|v| v == "1").unwrap_or(false);
    let label = if html {
        html_to_text(&value)
    } else {
        value.replace("\r\n", "\n")
    };
    Cell {
        id,
        parent: cell.attr("parent").map(String::from),
        kind,
        value,
        label,
        style_raw,
        style_names,
        style,
        geom: cell.child("mxGeometry").map(parse_geom),
        source: cell.attr("source").map(String::from),
        target: cell.attr("target").map(String::from),
        data,
        visible: cell.attr("visible") != Some("0"),
        abs: None,
        origin: (0.0, 0.0),
    }
}

pub fn parse_page(index: usize, diagram: &Element) -> Page {
    let mut cells = Vec::new();
    let model = diagram.child("mxGraphModel");
    if let Some(root) = model.and_then(|m| m.child("root")) {
        for e in root.elements() {
            match e.name.as_str() {
                "mxCell" => cells.push(parse_cell(None, e)),
                _ => {
                    if let Some(c) = e.child("mxCell") {
                        cells.push(parse_cell(Some(e), c));
                    }
                }
            }
        }
    }
    let by_id: HashMap<String, usize> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.clone(), i))
        .collect();
    // Root / layers.
    for i in 0..cells.len() {
        if cells[i].kind == Kind::Other {
            cells[i].kind = match &cells[i].parent {
                None => Kind::Root,
                Some(p) => match by_id.get(p) {
                    Some(pi) if cells[*pi].parent.is_none() => Kind::Layer,
                    _ => Kind::Other,
                },
            };
        }
    }
    // Placeholders (%key%, or `placeholder=key` for the whole label) resolve against the cell's own
    // data, then its ancestors' (draw.io semantics). `placeholders=1` may sit in the style or the data.
    let lookup = |cells: &[Cell], start: usize, key: &str| -> Option<String> {
        let mut cur = Some(start);
        let mut depth = 0;
        while let Some(ci) = cur {
            if let Some(v) = cells[ci].data.get(key) {
                return Some(v.clone());
            }
            depth += 1;
            cur = cells[ci]
                .parent
                .as_ref()
                .and_then(|p| by_id.get(p))
                .copied()
                .filter(|_| depth < 64);
        }
        None
    };
    for i in 0..cells.len() {
        let on = cells[i]
            .style
            .get("placeholders")
            .or(cells[i].data.get("placeholders"))
            .is_some_and(|v| v == "1");
        if !on {
            continue;
        }
        let mut label = cells[i].label.clone();
        if let Some(key) = cells[i].data.get("placeholder").cloned() {
            if let Some(v) = cells[i]
                .parent
                .as_ref()
                .and_then(|p| by_id.get(p))
                .and_then(|pi| lookup(&cells, *pi, &key))
            {
                label = v;
            }
        } else {
            let mut rest = label.as_str();
            let mut out = String::new();
            while let Some(a) = rest.find('%') {
                let after = &rest[a + 1..];
                match after.find('%') {
                    Some(b)
                        if b > 0
                            && after[..b].chars().all(|c| {
                                c.is_alphanumeric() || c == '_' || c == '-' || c == '.'
                            }) =>
                    {
                        let key = &after[..b];
                        out.push_str(&rest[..a]);
                        match lookup(&cells, i, key) {
                            Some(v) => out.push_str(&v),
                            None => out.push_str(&rest[a..a + b + 2]),
                        }
                        rest = &after[b + 1..];
                    }
                    _ => {
                        out.push_str(&rest[..a + 1]);
                        rest = after;
                    }
                }
            }
            out.push_str(rest);
            label = out;
        }
        cells[i].label = label;
    }
    let mut page = Page {
        index,
        id: diagram.attr("id").unwrap_or("").to_string(),
        name: diagram
            .attr("name")
            .map(String::from)
            .unwrap_or_else(|| format!("Page-{}", index + 1)),
        cells,
        by_id,
        background: model
            .and_then(|m| m.attr("background"))
            .filter(|b| *b != "none")
            .map(String::from),
    };
    resolve_abs(&mut page);
    page
}

fn resolve_abs(page: &mut Page) {
    let n = page.cells.len();
    let mut done = vec![false; n];
    fn go(page: &mut Page, i: usize, done: &mut Vec<bool>, depth: usize) {
        if done[i] || depth > 256 {
            return;
        }
        done[i] = true;
        let parent = page.cells[i]
            .parent
            .clone()
            .and_then(|p| page.by_id.get(&p).copied());
        let (porigin, pabs, pkind) = match parent {
            Some(pi) => {
                go(page, pi, done, depth + 1);
                let p = &page.cells[pi];
                (p.abs.map(|r| (r.x, r.y)).unwrap_or(p.origin), p.abs, p.kind)
            }
            None => ((0.0, 0.0), None, Kind::Root),
        };
        let c = &mut page.cells[i];
        let origin = if pkind == Kind::Vertex {
            porigin
        } else {
            (0.0, 0.0)
        };
        c.origin = origin;
        if c.kind != Kind::Vertex {
            return;
        }
        let Some(g) = &c.geom else { return };
        if g.relative {
            if pkind == Kind::Vertex
                && let Some(p) = pabs
            {
                let off = g.offset.unwrap_or((0.0, 0.0));
                c.abs = Some(Rect {
                    x: p.x + g.x * p.w + off.0,
                    y: p.y + g.y * p.h + off.1,
                    w: g.w,
                    h: g.h,
                });
            }
            // Edge labels are placed by the renderer along the edge path.
            return;
        }
        c.abs = Some(Rect {
            x: origin.0 + g.x,
            y: origin.1 + g.y,
            w: g.w,
            h: g.h,
        });
    }
    for i in 0..n {
        go(page, i, &mut done, 0);
    }
}

#[derive(Debug, Clone)]
pub struct Diagram {
    pub pages: Vec<Page>,
}

pub fn build(mxfile: &Element) -> Diagram {
    Diagram {
        pages: mxfile
            .elements()
            .filter(|e| e.name == "diagram")
            .enumerate()
            .map(|(i, d)| parse_page(i, d))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_labels() {
        assert_eq!(
            html_to_text("<div><b>Hello</b>&nbsp;world</div><div>next&amp;line<br>3</div>"),
            "Hello world\nnext&line\n3"
        );
        assert_eq!(html_to_text("a &lt; b"), "a < b");
    }

    #[test]
    fn style_parsing() {
        let (n, m) = parse_style("ellipse;whiteSpace=wrap;html=1;fillColor=#dae8fc;");
        assert_eq!(n, vec!["ellipse"]);
        assert_eq!(m["fillColor"], "#dae8fc");
    }
}
