//! KiCad board (`.kicad_pcb`, KiCad 6+; KiCad 5 `module` footprints are read too): layers, outline, footprints,
//! pads, tracks, vias, zones, design rules; queries; KiCad-coloured SVG/PNG render; pick-and-place/JSON export; diff.

use crate::sexpr::{self, Node};
use crate::{
    arc3_len, arc3_svg, arg_bool, arg_list, arg_str, arg_u32, f, file_stem, natural_cmp, r4,
    read_text, rows_json, write_csv, write_json, write_svg_png, xml,
};
use formats::{Ctx, FmtError, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

pub struct KicadPcbFormat;

static INFO: FormatInfo = FormatInfo {
    id: "kicad_pcb",
    name: "KiCad PCB",
    family: "electronics",
    extensions: &["kicad_pcb"],
    used_for: "KiCad boards: layers, outline, footprints/pads, tracks, vias, zones, rules; per-net length; layer render; pick-and-place; diff",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv", "json", "svg", "png"],
};

// ---------------------------------------------------------------------------------------------------------------
// Model

#[derive(Clone, Copy, Debug)]
pub(crate) struct BBox {
    pub min: (f64, f64),
    pub max: (f64, f64),
}

impl BBox {
    pub fn empty() -> Self {
        Self {
            min: (f64::INFINITY, f64::INFINITY),
            max: (f64::NEG_INFINITY, f64::NEG_INFINITY),
        }
    }
    pub fn add(&mut self, p: (f64, f64)) {
        if p.0.is_finite() && p.1.is_finite() {
            self.min = (self.min.0.min(p.0), self.min.1.min(p.1));
            self.max = (self.max.0.max(p.0), self.max.1.max(p.1));
        }
    }
    pub fn add_r(&mut self, p: (f64, f64), r: f64) {
        self.add((p.0 - r, p.1 - r));
        self.add((p.0 + r, p.1 + r));
    }
    pub fn union(&mut self, o: &BBox) {
        if o.valid() {
            self.add(o.min);
            self.add(o.max);
        }
    }
    pub fn valid(&self) -> bool {
        self.min.0 <= self.max.0 && self.min.1 <= self.max.1
    }
    pub fn w(&self) -> f64 {
        self.max.0 - self.min.0
    }
    pub fn h(&self) -> f64 {
        self.max.1 - self.min.1
    }
}

/// A drawable primitive in board coordinates.
#[derive(Clone, Debug)]
enum Shape {
    Line {
        a: (f64, f64),
        b: (f64, f64),
        w: f64,
    },
    Arc {
        a: (f64, f64),
        m: (f64, f64),
        b: (f64, f64),
        w: f64,
    },
    Circle {
        c: (f64, f64),
        r: f64,
        w: f64,
        fill: bool,
    },
    Poly {
        pts: Vec<(f64, f64)>,
        w: f64,
        fill: bool,
    },
    Text {
        at: (f64, f64),
        rot: f64,
        size: f64,
        text: String,
    },
}

#[derive(Clone, Debug)]
struct Graphic {
    layer: String,
    shape: Shape,
}

#[derive(Clone, Debug)]
struct Pad {
    number: String,
    kind: String,
    shape: String,
    pos: (f64, f64),
    angle: f64,
    size: (f64, f64),
    drill: Option<(f64, f64)>,
    layers: Vec<String>,
    net: String,
    rratio: f64,
    /// Custom-pad primitives in pad-local coordinates.
    prims: Vec<Shape>,
}

#[derive(Clone, Debug)]
struct Footprint {
    reference: String,
    value: String,
    lib: String,
    layer: String,
    pos: (f64, f64),
    rot: f64,
    attr: Vec<String>,
    pads: Vec<Pad>,
    graphics: Vec<Graphic>,
    bbox: BBox,
}

#[derive(Clone, Debug)]
struct Track {
    a: (f64, f64),
    m: Option<(f64, f64)>,
    b: (f64, f64),
    width: f64,
    layer: String,
    net: String,
}

#[derive(Clone, Debug)]
struct Via {
    at: (f64, f64),
    size: f64,
    drill: f64,
    layers: Vec<String>,
    net: String,
    kind: String,
}

#[derive(Clone, Debug)]
struct Zone {
    net: String,
    name: String,
    layers: Vec<String>,
    outline: Vec<(f64, f64)>,
    fills: Vec<(String, Vec<(f64, f64)>)>,
    priority: i64,
    keepout: bool,
}

/// Per-net routing totals: (track length mm, segments, arcs, vias, pads, copper layers used).
type NetStats = (f64, usize, usize, usize, usize, BTreeSet<String>);

struct Board {
    root: Node,
    layers: Vec<(String, String)>,
    nets: BTreeMap<i64, String>,
    footprints: Vec<Footprint>,
    tracks: Vec<Track>,
    vias: Vec<Via>,
    zones: Vec<Zone>,
    graphics: Vec<Graphic>,
}

fn pts_of(n: &Node) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    if let Some(p) = n.get("pts") {
        for it in p.items().iter().skip(1) {
            if it.is("xy") {
                if let (Some(x), Some(y)) = (it.f64_at(1), it.f64_at(2)) {
                    v.push((x, y));
                }
            } else if it.is("arc") {
                if let (Some(a), Some(m), Some(b)) = (it.xy("start"), it.xy("mid"), it.xy("end")) {
                    // Flatten arcs in outlines to 16 segments.
                    v.extend(sample_arc(a, m, b, 16));
                }
            }
        }
    }
    v
}

fn sample_arc(a: (f64, f64), m: (f64, f64), b: (f64, f64), n: usize) -> Vec<(f64, f64)> {
    let Some((c, r)) = crate::circle3(a, m, b) else {
        return vec![a, b];
    };
    let ang = |p: (f64, f64)| (p.1 - c.1).atan2(p.0 - c.0);
    let tau = std::f64::consts::TAU;
    let norm = |x: f64| ((x % tau) + tau) % tau;
    let (a0, am, a1) = (ang(a), ang(m), ang(b));
    let pos = norm(am - a0) < norm(a1 - a0);
    let span = if pos { norm(a1 - a0) } else { -norm(a0 - a1) };
    (0..=n)
        .map(|i| {
            let t = a0 + span * i as f64 / n as f64;
            (c.0 + r * t.cos(), c.1 + r * t.sin())
        })
        .collect()
}

fn net_of(n: &Node, nets: &BTreeMap<i64, String>) -> String {
    if let Some(name) = n.val("net_name") {
        return name.to_string();
    }
    match n.get("net") {
        Some(nn) => match (nn.str_at(1), nn.str_at(2)) {
            (_, Some(name)) => name.to_string(),
            (Some(id), None) => match id.parse::<i64>() {
                Ok(i) => nets.get(&i).cloned().unwrap_or_default(),
                Err(_) => id.to_string(),
            },
            _ => String::new(),
        },
        None => String::new(),
    }
}

fn layers_of(n: &Node) -> Vec<String> {
    if let Some(l) = n.get("layers") {
        return l
            .items()
            .iter()
            .skip(1)
            .filter_map(|x| x.atom().map(str::to_string))
            .collect();
    }
    n.val("layer")
        .map(|l| vec![l.to_string()])
        .unwrap_or_default()
}

fn stroke_w(n: &Node) -> f64 {
    n.val_f64("width")
        .or_else(|| n.get("stroke").and_then(|s| s.val_f64("width")))
        .unwrap_or(0.1)
}

fn is_filled(n: &Node) -> bool {
    match n.get("fill") {
        Some(fl) => matches!(fl.str_at(1), Some("solid" | "yes")),
        None => false,
    }
}

fn hidden(n: &Node) -> bool {
    n.flag("hide") || n.get("effects").is_some_and(|e| e.flag("hide"))
}

/// Parse a graphic item (gr_* or fp_*) in the coordinates it is written in.
fn graphic(n: &Node) -> Option<Graphic> {
    let head = n.head()?;
    let kind = head
        .strip_prefix("gr_")
        .or_else(|| head.strip_prefix("fp_"))?;
    let layer = n.val("layer").unwrap_or("").to_string();
    let w = stroke_w(n);
    let shape = match kind {
        "line" => Shape::Line {
            a: n.xy("start")?,
            b: n.xy("end")?,
            w,
        },
        "arc" => match (n.xy("start"), n.xy("mid"), n.xy("end")) {
            (Some(a), Some(m), Some(b)) => Shape::Arc { a, m, b, w },
            _ => {
                // KiCad 5: (start center) (end point) (angle deg).
                let c = n.xy("start")?;
                let p = n.xy("end")?;
                let ang = n.val_f64("angle")?.to_radians();
                let r = ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt();
                let a0 = (p.1 - c.1).atan2(p.0 - c.0);
                let pm = (
                    c.0 + r * (a0 + ang / 2.0).cos(),
                    c.1 + r * (a0 + ang / 2.0).sin(),
                );
                let pb = (c.0 + r * (a0 + ang).cos(), c.1 + r * (a0 + ang).sin());
                Shape::Arc {
                    a: p,
                    m: pm,
                    b: pb,
                    w,
                }
            }
        },
        "circle" => {
            let c = n.xy("center")?;
            let e = n.xy("end")?;
            Shape::Circle {
                c,
                r: ((e.0 - c.0).powi(2) + (e.1 - c.1).powi(2)).sqrt(),
                w,
                fill: is_filled(n),
            }
        }
        "rect" => {
            let a = n.xy("start")?;
            let b = n.xy("end")?;
            Shape::Poly {
                pts: vec![a, (b.0, a.1), b, (a.0, b.1)],
                w,
                fill: is_filled(n),
            }
        }
        "poly" => Shape::Poly {
            pts: pts_of(n),
            w,
            fill: n.get("fill").is_none_or(|_| is_filled(n)),
        },
        "curve" => {
            let p = pts_of(n);
            if p.len() != 4 {
                return None;
            }
            let pts = (0..=16)
                .map(|i| {
                    let t = i as f64 / 16.0;
                    let u = 1.0 - t;
                    let b = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                    (
                        b[0] * p[0].0 + b[1] * p[1].0 + b[2] * p[2].0 + b[3] * p[3].0,
                        b[0] * p[0].1 + b[1] * p[1].1 + b[2] * p[2].1 + b[3] * p[3].1,
                    )
                })
                .collect();
            Shape::Poly {
                pts,
                w,
                fill: false,
            }
        }
        "text" => {
            if hidden(n) {
                return None;
            }
            let (x, y, rot) = n.at()?;
            let size = n
                .get("effects")
                .and_then(|e| e.get("font"))
                .and_then(|f| f.get("size"))
                .and_then(|s| s.f64_at(1))
                .unwrap_or(1.0);
            let text = if head == "fp_text" {
                n.str_at(2)
            } else {
                n.str_at(1)
            }?
            .to_string();
            Shape::Text {
                at: (x, y),
                rot,
                size,
                text,
            }
        }
        _ => return None,
    };
    Some(Graphic { layer, shape })
}

/// Footprint-local → board.
fn xf(p: (f64, f64), at: (f64, f64), rot: f64) -> (f64, f64) {
    let t = rot.to_radians();
    let (s, c) = (t.sin(), t.cos());
    (at.0 + p.0 * c + p.1 * s, at.1 - p.0 * s + p.1 * c)
}

fn xf_shape(s: &Shape, at: (f64, f64), rot: f64) -> Shape {
    let t = |p: (f64, f64)| xf(p, at, rot);
    match s {
        Shape::Line { a, b, w } => Shape::Line {
            a: t(*a),
            b: t(*b),
            w: *w,
        },
        Shape::Arc { a, m, b, w } => Shape::Arc {
            a: t(*a),
            m: t(*m),
            b: t(*b),
            w: *w,
        },
        Shape::Circle { c, r, w, fill } => Shape::Circle {
            c: t(*c),
            r: *r,
            w: *w,
            fill: *fill,
        },
        Shape::Poly { pts, w, fill } => Shape::Poly {
            pts: pts.iter().map(|p| t(*p)).collect(),
            w: *w,
            fill: *fill,
        },
        Shape::Text {
            at: p,
            rot: r,
            size,
            text,
        } => Shape::Text {
            at: t(*p),
            rot: *r,
            size: *size,
            text: text.clone(),
        },
    }
}

fn shape_bbox(s: &Shape, bb: &mut BBox) {
    match s {
        Shape::Line { a, b, w } => {
            bb.add_r(*a, w / 2.0);
            bb.add_r(*b, w / 2.0);
        }
        Shape::Arc { a, m, b, w } => {
            for p in sample_arc(*a, *m, *b, 16) {
                bb.add_r(p, w / 2.0);
            }
        }
        Shape::Circle { c, r, w, .. } => bb.add_r(*c, r + w / 2.0),
        Shape::Poly { pts, .. } => pts.iter().for_each(|p| bb.add(*p)),
        Shape::Text { at, .. } => bb.add(*at),
    }
}

impl Board {
    fn load(path: &Path) -> Result<Self, FmtError> {
        let src = read_text(path)?;
        let root = sexpr::parse(&src)?;
        if !root.is("kicad_pcb") {
            return Err(FmtError::Parse(
                "not a KiCad board (no (kicad_pcb ...) root)".into(),
            ));
        }
        let mut b = Board {
            layers: vec![],
            nets: BTreeMap::new(),
            footprints: vec![],
            tracks: vec![],
            vias: vec![],
            zones: vec![],
            graphics: vec![],
            root: Node::List {
                items: vec![],
                span: (0, 0),
            },
        };
        if let Some(l) = root.get("layers") {
            for e in l.items().iter().skip(1) {
                if let (Some(name), Some(kind)) = (e.str_at(1), e.str_at(2)) {
                    b.layers.push((name.to_string(), kind.to_string()));
                }
            }
        }
        for n in root.all("net") {
            if let (Some(id), Some(name)) = (n.str_at(1).and_then(|s| s.parse().ok()), n.str_at(2))
            {
                b.nets.insert(id, name.to_string());
            }
        }
        for item in root.items().iter().skip(1) {
            match item.head() {
                Some("footprint" | "module") => {
                    if let Some(fp) = b.footprint(item) {
                        b.footprints.push(fp);
                    }
                }
                Some("segment") => {
                    if let (Some(a), Some(e)) = (item.xy("start"), item.xy("end")) {
                        b.tracks.push(Track {
                            a,
                            m: None,
                            b: e,
                            width: item.val_f64("width").unwrap_or(0.2),
                            layer: item.val("layer").unwrap_or("").into(),
                            net: net_of(item, &b.nets),
                        });
                    }
                }
                Some("arc") => {
                    if let (Some(a), Some(m), Some(e)) =
                        (item.xy("start"), item.xy("mid"), item.xy("end"))
                    {
                        b.tracks.push(Track {
                            a,
                            m: Some(m),
                            b: e,
                            width: item.val_f64("width").unwrap_or(0.2),
                            layer: item.val("layer").unwrap_or("").into(),
                            net: net_of(item, &b.nets),
                        });
                    }
                }
                Some("via") => {
                    if let Some((x, y, _)) = item.at() {
                        let kind = item
                            .items()
                            .iter()
                            .skip(1)
                            .find_map(|n| n.atom().filter(|a| matches!(*a, "blind" | "micro")))
                            .unwrap_or("through");
                        b.vias.push(Via {
                            at: (x, y),
                            size: item.val_f64("size").unwrap_or(0.6),
                            drill: item.val_f64("drill").unwrap_or(0.3),
                            layers: layers_of(item),
                            net: net_of(item, &b.nets),
                            kind: kind.into(),
                        });
                    }
                }
                Some("zone") => {
                    let fills = item
                        .all("filled_polygon")
                        .map(|fp| (fp.val("layer").unwrap_or("").to_string(), pts_of(fp)))
                        .collect();
                    let outline = item.get("polygon").map(pts_of).unwrap_or_default();
                    b.zones.push(Zone {
                        net: net_of(item, &b.nets),
                        name: item.val("name").unwrap_or("").into(),
                        layers: layers_of(item),
                        outline,
                        fills,
                        priority: item
                            .val("priority")
                            .and_then(|p| p.parse().ok())
                            .unwrap_or(0),
                        keepout: item.get("keepout").is_some(),
                    });
                }
                Some(h) if h.starts_with("gr_") => {
                    if let Some(g) = graphic(item) {
                        b.graphics.push(g);
                    }
                }
                _ => {}
            }
        }
        b.root = root;
        Ok(b)
    }

    fn footprint(&self, n: &Node) -> Option<Footprint> {
        let (x, y, rot) = n.at()?;
        let mut reference = n.property("Reference").unwrap_or("").to_string();
        let mut value = n.property("Value").unwrap_or("").to_string();
        for t in n.all("fp_text") {
            match t.str_at(1) {
                Some("reference") if reference.is_empty() => {
                    reference = t.str_at(2).unwrap_or("").into()
                }
                Some("value") if value.is_empty() => value = t.str_at(2).unwrap_or("").into(),
                _ => {}
            }
        }
        let mut fp = Footprint {
            reference,
            value,
            lib: n.str_at(1).unwrap_or("").into(),
            layer: n.val("layer").unwrap_or("F.Cu").into(),
            pos: (x, y),
            rot,
            attr: n
                .get("attr")
                .map(|a| {
                    a.items()
                        .iter()
                        .skip(1)
                        .filter_map(|x| x.atom().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            pads: vec![],
            graphics: vec![],
            bbox: BBox::empty(),
        };
        for item in n.items().iter().skip(1) {
            if item.is("pad") {
                let Some((px, py, pa)) = item.at() else {
                    continue;
                };
                let size = item
                    .get("size")
                    .map(|s| (s.f64_at(1).unwrap_or(0.0), s.f64_at(2).unwrap_or(0.0)))
                    .unwrap_or((0.0, 0.0));
                let drill = item.get("drill").and_then(|d| {
                    if d.str_at(1) == Some("oval") {
                        Some((d.f64_at(2)?, d.f64_at(3).or(d.f64_at(2))?))
                    } else {
                        let v = d.f64_at(1)?;
                        Some((v, d.f64_at(2).unwrap_or(v)))
                    }
                });
                let prims = item
                    .get("primitives")
                    .map(|p| {
                        p.items()
                            .iter()
                            .skip(1)
                            .filter_map(graphic)
                            .map(|g| g.shape)
                            .collect()
                    })
                    .unwrap_or_default();
                // KiCad 5 pad angles are relative to the footprint; 6+ store absolute angles.
                let abs = if n.is("module") { pa + rot } else { pa };
                fp.pads.push(Pad {
                    number: item.str_at(1).unwrap_or("").into(),
                    kind: item.str_at(2).unwrap_or("").into(),
                    shape: item.str_at(3).unwrap_or("").into(),
                    pos: xf((px, py), (x, y), rot),
                    angle: abs,
                    size,
                    drill,
                    layers: layers_of(item),
                    net: net_of(item, &self.nets),
                    rratio: item.val_f64("roundrect_rratio").unwrap_or(0.25),
                    prims,
                });
            } else if item.is("property") {
                // KiCad 8+ visible reference/value text lives in properties.
                if item.str_at(1) == Some("Reference")
                    && !hidden(item)
                    && item.val("layer").is_some_and(|l| l.contains("Silk"))
                {
                    if let Some((tx, ty, tr)) = item.at() {
                        let size = item
                            .get("effects")
                            .and_then(|e| e.get("font"))
                            .and_then(|f| f.get("size"))
                            .and_then(|s| s.f64_at(1))
                            .unwrap_or(1.0);
                        fp.graphics.push(Graphic {
                            layer: item.val("layer").unwrap_or("").into(),
                            shape: Shape::Text {
                                at: xf((tx, ty), (x, y), rot),
                                rot: tr,
                                size,
                                text: fp.reference.clone(),
                            },
                        });
                    }
                }
            } else if item.head().is_some_and(|h| h.starts_with("fp_")) {
                if let Some(g) = graphic(item) {
                    let shape = match g.shape {
                        Shape::Text {
                            at,
                            rot: tr,
                            size,
                            text,
                        } => {
                            let text = text
                                .replace("${REFERENCE}", &fp.reference)
                                .replace("%R", &fp.reference);
                            Shape::Text {
                                at: xf(at, (x, y), rot),
                                rot: tr,
                                size,
                                text,
                            }
                        }
                        s => xf_shape(&s, (x, y), rot),
                    };
                    fp.graphics.push(Graphic {
                        layer: g.layer,
                        shape,
                    });
                }
            }
        }
        for p in &fp.pads {
            fp.bbox.add_r(p.pos, p.size.0.max(p.size.1) / 2.0);
        }
        for g in fp.graphics.iter().filter(|g| {
            g.layer.contains("CrtYd") || g.layer.contains("Fab") || g.layer.contains("Silk")
        }) {
            if !matches!(g.shape, Shape::Text { .. }) {
                shape_bbox(&g.shape, &mut fp.bbox);
            }
        }
        if !fp.bbox.valid() {
            fp.bbox.add_r(fp.pos, 0.5);
        }
        Some(fp)
    }

    fn copper_layers(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .layers
            .iter()
            .filter(|(n, _)| n.ends_with(".Cu"))
            .map(|(n, _)| n.clone())
            .collect();
        if v.is_empty() {
            v = vec!["F.Cu".into(), "B.Cu".into()];
        }
        v
    }

    fn outline(&self) -> BBox {
        let mut bb = BBox::empty();
        for g in self
            .graphics
            .iter()
            .chain(self.footprints.iter().flat_map(|f| f.graphics.iter()))
        {
            if g.layer == "Edge.Cuts" {
                shape_bbox(&g.shape, &mut bb);
            }
        }
        bb
    }

    fn extent(&self) -> BBox {
        let mut bb = self.outline();
        if !bb.valid() {
            for fp in &self.footprints {
                bb.union(&fp.bbox);
            }
            for t in &self.tracks {
                bb.add(t.a);
                bb.add(t.b);
            }
            for g in &self.graphics {
                shape_bbox(&g.shape, &mut bb);
            }
        }
        if !bb.valid() {
            bb.add((0.0, 0.0));
            bb.add((10.0, 10.0));
        }
        bb
    }

    fn side(fp: &Footprint) -> &'static str {
        if fp.layer.starts_with("B.") {
            "bottom"
        } else {
            "top"
        }
    }

    fn fp_type(fp: &Footprint) -> &'static str {
        if fp.attr.iter().any(|a| a == "smd") {
            "smd"
        } else if fp.attr.iter().any(|a| a == "through_hole")
            || fp.pads.iter().any(|p| p.kind == "thru_hole")
        {
            "through_hole"
        } else if fp.pads.iter().any(|p| p.kind == "smd") {
            "smd"
        } else {
            "other"
        }
    }

    /// Per net: (track length, segments, arcs, vias, pads, layers).
    fn net_lengths(&self) -> BTreeMap<String, NetStats> {
        let mut m: BTreeMap<String, NetStats> = BTreeMap::new();
        for name in self.nets.values().filter(|n| !n.is_empty()) {
            m.entry(name.clone()).or_default();
        }
        for t in &self.tracks {
            let e = m.entry(t.net.clone()).or_default();
            match t.m {
                Some(mid) => {
                    e.0 += arc3_len(t.a, mid, t.b);
                    e.2 += 1;
                }
                None => {
                    e.0 += ((t.b.0 - t.a.0).powi(2) + (t.b.1 - t.a.1).powi(2)).sqrt();
                    e.1 += 1;
                }
            }
            e.5.insert(t.layer.clone());
        }
        for v in &self.vias {
            m.entry(v.net.clone()).or_default().3 += 1;
        }
        for p in self.footprints.iter().flat_map(|f| f.pads.iter()) {
            if !p.net.is_empty() {
                m.entry(p.net.clone()).or_default().4 += 1;
            }
        }
        m.remove("");
        m
    }

    fn design_rules(&self, path: &Path) -> Value {
        let mut v = json!({});
        if let Some(setup) = self.root.get("setup") {
            for k in [
                "pad_to_mask_clearance",
                "solder_mask_min_width",
                "pad_to_paste_clearance",
                "pad_to_paste_clearance_ratio",
            ] {
                if let Some(x) = setup.val_f64(k) {
                    v["setup"][k] = json!(x);
                }
            }
            if let Some(o) = setup.xy("aux_axis_origin") {
                v["setup"]["aux_axis_origin"] = json!([o.0, o.1]);
            }
        }
        let pro = path.with_extension("kicad_pro");
        if let Ok(s) = std::fs::read_to_string(&pro) {
            if let Ok(j) = serde_json::from_str::<Value>(&s) {
                if let Some(r) = j.pointer("/board/design_settings/rules") {
                    v["rules"] = r.clone();
                }
                if let Some(c) = j.pointer("/net_settings/classes") {
                    let classes: Vec<Value> = c
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|c| json!({"name": c.get("name"), "clearance": c.get("clearance"), "track_width": c.get("track_width"), "via_diameter": c.get("via_diameter"), "via_drill": c.get("via_drill"), "diff_pair_width": c.get("diff_pair_width"), "diff_pair_gap": c.get("diff_pair_gap")}))
                        .collect();
                    v["net_classes"] = json!(classes);
                }
                v["source"] = json!(pro.file_name().and_then(|n| n.to_str()));
            }
        }
        if v.get("rules").is_none() {
            // Older boards keep a few rules in setup.
            if let Some(setup) = self.root.get("setup") {
                for k in [
                    "trace_min",
                    "via_min_size",
                    "via_min_drill",
                    "uvia_min_size",
                    "edge_clearance",
                    "last_trace_width",
                    "trace_clearance",
                ] {
                    if let Some(x) = setup.val_f64(k) {
                        v["rules"][k] = json!(x);
                    }
                }
            }
        }
        v
    }

    fn origin(&self) -> (f64, f64) {
        self.root
            .get("setup")
            .and_then(|s| s.xy("aux_axis_origin"))
            .unwrap_or((0.0, 0.0))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Render

fn layer_color(l: &str) -> &'static str {
    match l {
        "F.Cu" => "#C83434",
        "B.Cu" => "#4D7FC4",
        "In1.Cu" => "#7FC87F",
        "In2.Cu" => "#CE7D2C",
        "In3.Cu" => "#4FCBCB",
        "In4.Cu" => "#DB628B",
        "In5.Cu" => "#7B76C6",
        "In6.Cu" => "#CCBD5C",
        "F.SilkS" | "F.Silkscreen" => "#F2EDA1",
        "B.SilkS" | "B.Silkscreen" => "#E8B2A7",
        "F.Mask" => "#D864FF",
        "B.Mask" => "#02FFEE",
        "F.Paste" => "#B5A69A",
        "B.Paste" => "#00C2C2",
        "Edge.Cuts" => "#D0D2CD",
        "F.Fab" => "#AFAFAF",
        "B.Fab" => "#585D84",
        "F.CrtYd" | "F.Courtyard" => "#FF26E2",
        "B.CrtYd" | "B.Courtyard" => "#26E9FF",
        "Dwgs.User" | "User.Drawings" => "#C2C2C2",
        "Cmts.User" | "User.Comments" => "#5994DC",
        "Margin" => "#FF26E2",
        _ if l.ends_with(".Cu") => "#C2C200",
        _ => "#A0A0A0",
    }
}

const BG: &str = "#001023";

fn expand_layer(spec: &str, copper: &[String]) -> Vec<String> {
    match spec {
        "*.Cu" => copper.to_vec(),
        "F&B.Cu" => vec!["F.Cu".into(), "B.Cu".into()],
        "*.Mask" => vec!["F.Mask".into(), "B.Mask".into()],
        "*.Paste" => vec!["F.Paste".into(), "B.Paste".into()],
        "*.SilkS" => vec!["F.SilkS".into(), "B.SilkS".into()],
        s => vec![s.to_string()],
    }
}

fn same_layer(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.replace("Silkscreen", "SilkS")
            .replace("Courtyard", "CrtYd")
    };
    norm(a) == norm(b)
}

fn shape_svg(s: &Shape, color: &str, o: &mut String) {
    match s {
        Shape::Line { a, b, w } => {
            let _ = write!(
                o,
                r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{color}" stroke-width="{}" stroke-linecap="round"/>"#,
                f(a.0),
                f(a.1),
                f(b.0),
                f(b.1),
                f(w.max(0.02))
            );
        }
        Shape::Arc { a, m, b, w } => {
            let seg = arc3_svg(*a, *m, *b).unwrap_or_else(|| format!("L {} {}", f(b.0), f(b.1)));
            let _ = write!(
                o,
                r#"<path d="M {} {} {seg}" fill="none" stroke="{color}" stroke-width="{}" stroke-linecap="round"/>"#,
                f(a.0),
                f(a.1),
                f(w.max(0.02))
            );
        }
        Shape::Circle { c, r, w, fill } => {
            let fl = if *fill { color } else { "none" };
            let _ = write!(
                o,
                r#"<circle cx="{}" cy="{}" r="{}" fill="{fl}" stroke="{color}" stroke-width="{}"/>"#,
                f(c.0),
                f(c.1),
                f(*r),
                f(w.max(0.02))
            );
        }
        Shape::Poly { pts, w, fill } => {
            if pts.len() < 2 {
                return;
            }
            let d: Vec<String> = pts
                .iter()
                .map(|p| format!("{},{}", f(p.0), f(p.1)))
                .collect();
            let fl = if *fill { color } else { "none" };
            let tag = if *fill || pts.first() == pts.last() {
                "polygon"
            } else {
                "polyline"
            };
            let _ = write!(
                o,
                r#"<{tag} points="{}" fill="{fl}" stroke="{color}" stroke-width="{}" stroke-linejoin="round"/>"#,
                d.join(" "),
                f(w.max(0.0))
            );
        }
        Shape::Text {
            at,
            rot,
            size,
            text,
        } => {
            let mut r = -rot % 360.0;
            if r <= -90.0 {
                r += 180.0;
            } else if r > 90.0 {
                r -= 180.0;
            }
            let _ = write!(
                o,
                r#"<text x="{}" y="{}" font-family="DejaVu Sans, Arial, sans-serif" font-size="{}" fill="{color}" text-anchor="middle" dominant-baseline="central" transform="rotate({} {} {})">{}</text>"#,
                f(at.0),
                f(at.1),
                f(size * 1.25),
                f(r),
                f(at.0),
                f(at.1),
                xml(text)
            );
        }
    }
}

fn pad_svg(p: &Pad, color: &str, o: &mut String) {
    let (w, h) = p.size;
    let tr = format!(
        "translate({} {}) rotate({})",
        f(p.pos.0),
        f(p.pos.1),
        f(-p.angle)
    );
    match p.shape.as_str() {
        "circle" => {
            let _ = write!(
                o,
                r#"<circle cx="{}" cy="{}" r="{}" fill="{color}"/>"#,
                f(p.pos.0),
                f(p.pos.1),
                f(w / 2.0)
            );
        }
        "custom" => {
            let _ = write!(o, r#"<g transform="{tr}">"#);
            let anchor = w.min(h).max(0.01);
            let _ = write!(
                o,
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{color}"/>"#,
                f(-anchor / 2.0),
                f(-anchor / 2.0),
                f(anchor),
                f(anchor)
            );
            for s in &p.prims {
                shape_svg(s, color, o);
            }
            o.push_str("</g>");
        }
        shape => {
            let rx = match shape {
                "oval" => w.min(h) / 2.0,
                "roundrect" => p.rratio * w.min(h),
                _ => 0.0,
            };
            let _ = write!(
                o,
                r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" fill="{color}" transform="{tr}"/>"#,
                f(-w / 2.0),
                f(-h / 2.0),
                f(w),
                f(h),
                f(rx)
            );
        }
    }
}

pub(crate) struct RenderOpts {
    pub layers: Vec<String>,
    pub back: bool,
    pub text: bool,
    pub zones: bool,
}

/// Highlight box (board coords) with a colour and label.
pub(crate) struct Mark {
    pub bb: BBox,
    pub color: &'static str,
    pub label: String,
}

fn render_svg(b: &Board, opts: &RenderOpts, frame: Option<BBox>, marks: &[Mark]) -> String {
    let copper = b.copper_layers();
    let mut bb = frame.unwrap_or_else(|| b.extent());
    let m = (bb.w().max(bb.h()) * 0.04).max(1.0);
    bb.min = (bb.min.0 - m, bb.min.1 - m);
    bb.max = (bb.max.0 + m, bb.max.1 + m);
    let mut o = String::new();
    let _ = write!(
        o,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}mm" height="{}mm"><rect x="{}" y="{}" width="{}" height="{}" fill="{BG}"/>"#,
        f(bb.min.0),
        f(bb.min.1),
        f(bb.w()),
        f(bb.h()),
        f(bb.w()),
        f(bb.h()),
        f(bb.min.0),
        f(bb.min.1),
        f(bb.w()),
        f(bb.h())
    );
    if opts.back {
        let _ = write!(
            o,
            r#"<g transform="translate({} 0) scale(-1 1)">"#,
            f(bb.min.0 + bb.max.0)
        );
    } else {
        o.push_str("<g>");
    }
    // Draw order: far side first.
    let mut order: Vec<String> = opts.layers.clone();
    let rank = |l: &str| -> i32 {
        let back_first = !opts.back;
        let side = if l.starts_with("B.") {
            0
        } else if l.starts_with("In") {
            1
        } else if l.starts_with("F.") {
            2
        } else {
            3
        };
        let side = if back_first || side == 3 {
            side
        } else {
            2 - side
        };
        let kind = if l.ends_with(".Cu") {
            0
        } else if l.contains("Mask") {
            1
        } else if l.contains("Paste") {
            2
        } else if l.contains("Silk") {
            3
        } else {
            4
        };
        let inner = l
            .strip_prefix("In")
            .map(|r| r.trim_end_matches(".Cu").parse::<i32>().unwrap_or(0))
            .unwrap_or(0);
        let inner = if back_first { -inner } else { inner };
        side * 1000 + kind * 100 + inner
    };
    order.sort_by_key(|l| rank(l));
    let mut holes = String::new();
    for layer in &order {
        let color = layer_color(layer);
        let is_cu = layer.ends_with(".Cu");
        let opacity = if is_cu {
            0.85
        } else if layer.contains("Mask") {
            0.35
        } else {
            0.95
        };
        let _ = write!(o, r#"<g id="{}" opacity="{}">"#, xml(layer), opacity);
        if is_cu && opts.zones {
            for z in b.zones.iter().filter(|z| !z.keepout) {
                let mut any = false;
                for (l, pts) in &z.fills {
                    if l == layer && pts.len() > 2 {
                        any = true;
                        let d: Vec<String> = pts
                            .iter()
                            .map(|p| format!("{},{}", f(p.0), f(p.1)))
                            .collect();
                        let _ = write!(
                            o,
                            r#"<polygon points="{}" fill="{color}" fill-opacity="0.6"/>"#,
                            d.join(" ")
                        );
                    }
                }
                if !any
                    && z.layers
                        .iter()
                        .any(|l| expand_layer(l, &copper).contains(layer))
                    && z.outline.len() > 2
                {
                    let d: Vec<String> = z
                        .outline
                        .iter()
                        .map(|p| format!("{},{}", f(p.0), f(p.1)))
                        .collect();
                    let _ = write!(
                        o,
                        r#"<polygon points="{}" fill="none" stroke="{color}" stroke-width="0.15" stroke-dasharray="0.6 0.4"/>"#,
                        d.join(" ")
                    );
                }
            }
        }
        if is_cu {
            // Tracks grouped by width into one path each.
            let mut by_w: BTreeMap<String, String> = BTreeMap::new();
            for t in b.tracks.iter().filter(|t| &t.layer == layer) {
                let d = by_w.entry(f(t.width)).or_default();
                let _ = write!(d, "M {} {} ", f(t.a.0), f(t.a.1));
                match t.m.and_then(|m| arc3_svg(t.a, m, t.b)) {
                    Some(a) => d.push_str(&a),
                    None => {
                        let _ = write!(d, "L {} {}", f(t.b.0), f(t.b.1));
                    }
                }
                d.push(' ');
            }
            for (w, d) in by_w {
                let _ = write!(
                    o,
                    r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="{w}" stroke-linecap="round" stroke-linejoin="round"/>"#
                );
            }
        }
        for g in b.graphics.iter().filter(|g| same_layer(&g.layer, layer)) {
            if opts.text || !matches!(g.shape, Shape::Text { .. }) {
                shape_svg(&g.shape, color, &mut o);
            }
        }
        for fp in &b.footprints {
            for g in fp.graphics.iter().filter(|g| same_layer(&g.layer, layer)) {
                if opts.text || !matches!(g.shape, Shape::Text { .. }) {
                    shape_svg(&g.shape, color, &mut o);
                }
            }
            for p in &fp.pads {
                if p.layers.iter().any(|l| {
                    expand_layer(l, &copper)
                        .iter()
                        .any(|x| same_layer(x, layer))
                }) {
                    let c = if is_cu && p.kind == "thru_hole" {
                        "#C2A23A"
                    } else {
                        color
                    };
                    pad_svg(p, c, &mut o);
                }
            }
        }
        if is_cu {
            for v in &b.vias {
                let on = v.layers.len() < 2 || {
                    let i0 = copper.iter().position(|c| c == &v.layers[0]).unwrap_or(0);
                    let i1 = copper
                        .iter()
                        .position(|c| c == &v.layers[1])
                        .unwrap_or(copper.len().saturating_sub(1));
                    copper
                        .iter()
                        .position(|c| c == layer)
                        .is_some_and(|i| i >= i0.min(i1) && i <= i0.max(i1))
                };
                if on {
                    let _ = write!(
                        o,
                        r##"<circle cx="{}" cy="{}" r="{}" fill="#ECECEC"/>"##,
                        f(v.at.0),
                        f(v.at.1),
                        f(v.size / 2.0)
                    );
                }
            }
        }
        o.push_str("</g>");
    }
    if opts.layers.iter().any(|l| l.ends_with(".Cu")) {
        for v in &b.vias {
            let _ = write!(
                holes,
                r#"<circle cx="{}" cy="{}" r="{}"/>"#,
                f(v.at.0),
                f(v.at.1),
                f(v.drill / 2.0)
            );
        }
        for p in b.footprints.iter().flat_map(|fp| fp.pads.iter()) {
            if let Some((dw, dh)) = p.drill {
                if (dw - dh).abs() < 1e-6 {
                    let _ = write!(
                        holes,
                        r#"<circle cx="{}" cy="{}" r="{}"/>"#,
                        f(p.pos.0),
                        f(p.pos.1),
                        f(dw / 2.0)
                    );
                } else {
                    let _ = write!(
                        holes,
                        r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" transform="translate({} {}) rotate({})"/>"#,
                        f(-dw / 2.0),
                        f(-dh / 2.0),
                        f(dw),
                        f(dh),
                        f(dw.min(dh) / 2.0),
                        f(p.pos.0),
                        f(p.pos.1),
                        f(-p.angle)
                    );
                }
            }
        }
        let _ = write!(o, r#"<g fill="{BG}">{holes}</g>"#);
    }
    if !marks.is_empty() {
        let sw = (bb.w().max(bb.h()) / 400.0).max(0.05);
        for mk in marks {
            let pad = sw * 3.0;
            let _ = write!(
                o,
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="{}" stroke-width="{}"/>"#,
                f(mk.bb.min.0 - pad),
                f(mk.bb.min.1 - pad),
                f(mk.bb.w() + 2.0 * pad),
                f(mk.bb.h() + 2.0 * pad),
                mk.color,
                f(sw)
            );
        }
    }
    o.push_str("</g>");
    // Labels for marks drawn unmirrored, on top.
    if !marks.is_empty() {
        let fs = (bb.w().max(bb.h()) / 70.0).max(0.6);
        for mk in marks {
            let x = if opts.back {
                bb.min.0 + bb.max.0 - mk.bb.max.0
            } else {
                mk.bb.min.0
            };
            let _ = write!(
                o,
                r#"<text x="{}" y="{}" font-family="DejaVu Sans, Arial, sans-serif" font-size="{}" fill="{}" font-weight="bold">{}</text>"#,
                f(x),
                f(mk.bb.min.1 - fs * 0.4),
                f(fs),
                mk.color,
                xml(&mk.label)
            );
        }
    }
    o.push_str("</svg>");
    o
}

fn render_opts(b: &Board, args: &Value) -> RenderOpts {
    let back = arg_str(args, "side") == Some("back") || arg_str(args, "side") == Some("bottom");
    let layers = arg_list(args, "layers").unwrap_or_else(|| {
        let mut l = b.copper_layers();
        let silk_names: Vec<String> = b
            .layers
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| n.contains("Silk"))
            .collect();
        if silk_names.is_empty() {
            l.extend(["F.SilkS".to_string(), "B.SilkS".to_string()]);
        } else {
            l.extend(silk_names);
        }
        l.push("Edge.Cuts".into());
        l
    });
    RenderOpts {
        layers,
        back,
        text: arg_bool(args, "text", true),
        zones: arg_bool(args, "zones", true),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ops

impl formats::Format for KicadPcbFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(&head[..head.len().min(256)]);
        if s.trim_start().starts_with("(kicad_pcb") {
            100
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let render_props = json!({
            "layers": {"type": "array", "items": {"type": "string"}, "description": "KiCad layer names to draw, e.g. [\"F.Cu\",\"F.SilkS\",\"Edge.Cuts\"]. Default: every copper layer, both silkscreens and Edge.Cuts. Others: F.Mask, B.Mask, F.Paste, F.Fab, F.CrtYd, Dwgs.User ..."},
            "per_layer": {"type": "boolean", "default": false, "description": "Also write one image per listed layer (role = layer name)"},
            "side": {"type": "string", "enum": ["front", "back"], "default": "front", "description": "back = view from below (mirrored, bottom layers on top)"},
            "text": {"type": "boolean", "default": true, "description": "Draw silkscreen/board text"},
            "zones": {"type": "boolean", "default": true, "description": "Draw filled zones (copper pours)"},
            "width": {"type": "integer", "default": 1600, "minimum": 64, "maximum": 8192, "description": "PNG width in pixels"}
        });
        match op {
            Op::Inspect => {
                json!({"type": "object", "properties": {}, "description": "No arguments. Reads <name>.kicad_pro next to the board for design rules and net classes when present."})
            }
            Op::Query => json!({"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["footprints", "pads", "net_length", "nets"], "default": "footprints",
                         "description": "footprints: placed parts; pads: pads with nets and positions; net_length: routed track length, segment/arc/via/pad counts and layers per net; nets: net names with pad counts"},
                "ref": {"type": "string", "description": "Reference filter, e.g. \"U1\" (substring unless exact)"},
                "value": {"type": "string", "description": "Value filter"},
                "footprint": {"type": "string", "description": "Footprint library id filter, e.g. \"Resistor_SMD\""},
                "net": {"type": "string", "description": "Net filter for pads/net_length/nets/footprints (footprints touching the net)"},
                "side": {"type": "string", "enum": ["top", "bottom"], "description": "Footprint side filter"},
                "exact": {"type": "boolean", "default": false, "description": "Exact match instead of case-insensitive substring"},
                "csv": {"type": "boolean", "default": false, "description": "Always write a CSV (written anyway above 50 rows)"}
            }}),
            Op::Render => json!({"type": "object", "properties": render_props}),
            Op::Convert => json!({"type": "object", "properties": {
                "table": {"type": "string", "enum": ["pos", "footprints", "net_lengths"], "default": "pos",
                          "description": "For to=csv. pos = pick-and-place (Ref,Val,Package,PosX,PosY,Rot,Side,Type) in mm, Y up, relative to the aux origin when set; footprints = every footprint; net_lengths = routed length per net"},
                "smd_only": {"type": "boolean", "default": false, "description": "pos: only SMD footprints"},
                "use_aux_origin": {"type": "boolean", "default": true, "description": "pos: positions relative to the board's aux (drill/place) origin when set"},
                "layers": render_props["layers"], "side": render_props["side"], "width": render_props["width"]
            }, "description": "to=csv (see table), json (footprints with pads, nets, tracks summary), svg/png (same as render)"}),
            Op::Diff => json!({"type": "object", "properties": {
                "tolerance_mm": {"type": "number", "default": 0.001, "description": "Movement below this is ignored"},
                "layers": render_props["layers"], "width": render_props["width"]
            }, "description": "Compares footprints by reference (added/removed/moved/rotated/flipped/value/footprint changes), pad-net assignments, nets, and track/via totals. Writes before/after renders on one shared extent with changed parts boxed (green added, red removed, yellow changed)."}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let b = Board::load(path)?;
        let root = &b.root;
        let outline = b.outline();
        let mut used: HashMap<&str, usize> = HashMap::new();
        for t in &b.tracks {
            *used.entry(t.layer.as_str()).or_default() += 1;
        }
        for g in b
            .graphics
            .iter()
            .chain(b.footprints.iter().flat_map(|fp| fp.graphics.iter()))
        {
            *used.entry(g.layer.as_str()).or_default() += 1;
        }
        let layers: Vec<Value> = b.layers.iter().map(|(n, k)| json!({"name": n, "type": k, "items": used.get(n.as_str()).copied().unwrap_or(0)})).collect();
        let mut widths: BTreeMap<String, (usize, f64)> = BTreeMap::new();
        for t in &b.tracks {
            let e = widths.entry(format!("{:.4}", t.width)).or_default();
            e.0 += 1;
            e.1 += match t.m {
                Some(m) => arc3_len(t.a, m, t.b),
                None => ((t.b.0 - t.a.0).powi(2) + (t.b.1 - t.a.1).powi(2)).sqrt(),
            };
        }
        let track_widths: Vec<Value> = widths.iter().map(|(w, (n, l))| json!({"width_mm": w.parse::<f64>().unwrap_or(0.0), "count": n, "length_mm": r4(*l)})).collect();
        let mut vsz: BTreeMap<(String, String, String), usize> = BTreeMap::new();
        for v in &b.vias {
            *vsz.entry((
                format!("{:.4}", v.size),
                format!("{:.4}", v.drill),
                v.kind.clone(),
            ))
            .or_default() += 1;
        }
        let vias: Vec<Value> = vsz.iter().map(|((s, d, k), n)| json!({"size_mm": s.parse::<f64>().unwrap_or(0.0), "drill_mm": d.parse::<f64>().unwrap_or(0.0), "type": k, "count": n})).collect();
        let zones: Vec<Value> = b
            .zones
            .iter()
            .take(ctx.max_rows)
            .map(|z| json!({"net": z.net, "name": z.name, "layers": z.layers, "priority": z.priority, "keepout": z.keepout, "filled": !z.fills.is_empty(), "fill_polygons": z.fills.len()}))
            .collect();
        let mut libs: BTreeMap<&str, usize> = BTreeMap::new();
        for fp in &b.footprints {
            *libs.entry(fp.lib.as_str()).or_default() += 1;
        }
        let mut libs: Vec<(&str, usize)> = libs.into_iter().collect();
        libs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let lens = b.net_lengths();
        let mut longest: Vec<(&String, f64)> = lens.iter().map(|(n, v)| (n, v.0)).collect();
        longest.sort_by(|a, b| b.1.total_cmp(&a.1));
        let pads = b.footprints.iter().map(|f| f.pads.len()).sum::<usize>();
        let title: serde_json::Map<String, Value> = root
            .get("title_block")
            .map(|tb| {
                tb.items()
                    .iter()
                    .skip(1)
                    .filter_map(|n| {
                        Some((
                            n.head()?.to_string(),
                            json!(n
                                .items()
                                .iter()
                                .skip(1)
                                .filter_map(Node::atom)
                                .collect::<Vec<_>>()
                                .join(" ")),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let summary = json!({
            "format": "kicad_pcb",
            "file": path.file_name().and_then(|n| n.to_str()),
            "version": root.val("version"),
            "generator": root.val("generator"),
            "generator_version": root.val("generator_version"),
            "units": "mm",
            "thickness_mm": root.get("general").and_then(|g| g.val_f64("thickness")),
            "paper": root.val("paper"),
            "title_block": title,
            "board": if outline.valid() { json!({"width_mm": r4(outline.w()), "height_mm": r4(outline.h()), "bbox": [r4(outline.min.0), r4(outline.min.1), r4(outline.max.0), r4(outline.max.1)]}) } else { json!({"note": "no Edge.Cuts outline"}) },
            "layers": layers,
            "copper_layers": b.copper_layers().len(),
            "counts": {
                "footprints": b.footprints.len(),
                "footprints_top": b.footprints.iter().filter(|f| Board::side(f) == "top").count(),
                "footprints_bottom": b.footprints.iter().filter(|f| Board::side(f) == "bottom").count(),
                "smd": b.footprints.iter().filter(|f| Board::fp_type(f) == "smd").count(),
                "through_hole": b.footprints.iter().filter(|f| Board::fp_type(f) == "through_hole").count(),
                "pads": pads,
                "nets": b.nets.values().filter(|n| !n.is_empty()).count(),
                "track_segments": b.tracks.iter().filter(|t| t.m.is_none()).count(),
                "track_arcs": b.tracks.iter().filter(|t| t.m.is_some()).count(),
                "vias": b.vias.len(),
                "zones": b.zones.len(),
                "board_graphics": b.graphics.len(),
            },
            "track_widths": track_widths,
            "total_track_length_mm": r4(lens.values().map(|v| v.0).sum()),
            "via_sizes": vias,
            "zones": zones,
            "footprint_libraries": libs.iter().take(ctx.max_rows).map(|(l, n)| json!({"footprint": l, "count": n})).collect::<Vec<_>>(),
            "longest_nets": longest.iter().take(15).map(|(n, l)| json!({"net": n, "length_mm": r4(*l)})).collect::<Vec<_>>(),
            "unrouted_nets_with_2plus_pads": lens.iter().filter(|(_, v)| v.4 >= 2 && v.1 + v.2 == 0 && v.3 == 0).count(),
            "design_rules": b.design_rules(path),
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated: b.zones.len() > ctx.max_rows || libs.len() > ctx.max_rows,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let b = Board::load(path)?;
        let exact = arg_bool(args, "exact", false);
        let m = |hay: &str, needle: Option<&str>| match needle {
            None => true,
            Some(n) if exact => hay == n,
            Some(n) => hay.to_lowercase().contains(&n.to_lowercase()),
        };
        let kind = arg_str(args, "kind").unwrap_or("footprints");
        let net = arg_str(args, "net");
        let fp_ok = |fp: &Footprint| {
            m(&fp.reference, arg_str(args, "ref"))
                && m(&fp.value, arg_str(args, "value"))
                && m(&fp.lib, arg_str(args, "footprint"))
                && arg_str(args, "side").is_none_or(|s| s == Board::side(fp))
        };
        let mut fps: Vec<&Footprint> = b.footprints.iter().filter(|fp| fp_ok(fp)).collect();
        fps.sort_by(|a, b| natural_cmp(&a.reference, &b.reference));
        let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match kind {
            "footprints" => {
                let rows = fps
                    .iter()
                    .filter(|fp| net.is_none() || fp.pads.iter().any(|p| m(&p.net, net)))
                    .map(|fp| {
                        vec![
                            fp.reference.clone(),
                            fp.value.clone(),
                            fp.lib.clone(),
                            f(fp.pos.0),
                            f(fp.pos.1),
                            f(fp.rot),
                            Board::side(fp).into(),
                            Board::fp_type(fp).into(),
                            fp.pads.len().to_string(),
                            {
                                let nets: BTreeSet<&str> = fp
                                    .pads
                                    .iter()
                                    .map(|p| p.net.as_str())
                                    .filter(|n| !n.is_empty())
                                    .collect();
                                nets.into_iter().collect::<Vec<_>>().join(" ")
                            },
                        ]
                    })
                    .collect();
                (
                    vec![
                        "ref",
                        "value",
                        "footprint",
                        "x_mm",
                        "y_mm",
                        "rot_deg",
                        "side",
                        "type",
                        "pads",
                        "nets",
                    ],
                    rows,
                )
            }
            "pads" => {
                let mut rows = Vec::new();
                for fp in &fps {
                    let mut pads: Vec<&Pad> = fp.pads.iter().filter(|p| m(&p.net, net)).collect();
                    pads.sort_by(|a, b| natural_cmp(&a.number, &b.number));
                    for p in pads {
                        rows.push(vec![
                            fp.reference.clone(),
                            p.number.clone(),
                            p.net.clone(),
                            f(p.pos.0),
                            f(p.pos.1),
                            p.kind.clone(),
                            p.shape.clone(),
                            format!("{}x{}", f(p.size.0), f(p.size.1)),
                            p.drill
                                .map(|d| {
                                    if (d.0 - d.1).abs() < 1e-9 {
                                        f(d.0)
                                    } else {
                                        format!("{}x{}", f(d.0), f(d.1))
                                    }
                                })
                                .unwrap_or_default(),
                            p.layers.join(" "),
                        ]);
                    }
                }
                (
                    vec![
                        "ref", "pad", "net", "x_mm", "y_mm", "type", "shape", "size_mm",
                        "drill_mm", "layers",
                    ],
                    rows,
                )
            }
            "net_length" | "nets" => {
                let rows = b
                    .net_lengths()
                    .into_iter()
                    .filter(|(n, _)| m(n, net))
                    .map(|(n, v)| {
                        if kind == "nets" {
                            vec![n, v.4.to_string()]
                        } else {
                            vec![
                                n,
                                f(v.0),
                                v.1.to_string(),
                                v.2.to_string(),
                                v.3.to_string(),
                                v.4.to_string(),
                                v.5.into_iter().collect::<Vec<_>>().join(" "),
                            ]
                        }
                    })
                    .collect();
                if kind == "nets" {
                    (vec!["net", "pads"], rows)
                } else {
                    (
                        vec![
                            "net",
                            "track_length_mm",
                            "segments",
                            "arcs",
                            "vias",
                            "pads",
                            "layers",
                        ],
                        rows,
                    )
                }
            }
            k => {
                return Err(FmtError::Args(format!(
                    "unknown kind {k:?}; use footprints, pads, net_length or nets"
                )))
            }
        };
        let (out_rows, truncated) = rows_json(ctx, &headers, &rows);
        let mut outputs = Vec::new();
        if rows.len() > 50 || arg_bool(args, "csv", false) {
            outputs.push(write_csv(
                ctx,
                &format!("{}-{kind}", file_stem(path)),
                &headers,
                &rows,
            )?);
        }
        Ok(OpResult {
            summary: json!({"kind": kind, "count": rows.len(), "rows": out_rows}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let b = Board::load(path)?;
        let opts = render_opts(&b, args);
        let width = arg_u32(args, "width", 1600);
        let stem = file_stem(path);
        let svg = render_svg(&b, &opts, None, &[]);
        let mut outputs = write_svg_png(ctx, &stem, &svg, width, None)?;
        if arg_bool(args, "per_layer", false) {
            for l in &opts.layers {
                ctx.check_deadline()?;
                let o = RenderOpts {
                    layers: vec![l.clone(), "Edge.Cuts".into()],
                    back: opts.back,
                    text: opts.text,
                    zones: opts.zones,
                };
                let svg = render_svg(&b, &o, None, &[]);
                let p = ctx.out_path(&format!("{stem}-{}", l.replace('.', "_")), "png");
                formats::render::svg_to_png(&svg, &p, width)?;
                outputs.push(Output::file(p).with_role(l.clone()));
            }
        }
        let bb = b.extent();
        Ok(OpResult {
            summary: json!({"layers": opts.layers, "side": if opts.back { "back" } else { "front" }, "extent_mm": [r4(bb.min.0), r4(bb.min.1), r4(bb.max.0), r4(bb.max.1)], "width_px": width}),
            outputs,
            truncated: false,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let stem = file_stem(path);
        match to {
            "svg" | "png" => {
                let r = self.render(ctx, path, args)?;
                let outputs = r
                    .outputs
                    .into_iter()
                    .filter(|o| o.path.extension().and_then(|e| e.to_str()) == Some(to))
                    .collect();
                Ok(OpResult {
                    summary: r.summary,
                    outputs,
                    truncated: false,
                })
            }
            "csv" => {
                let b = Board::load(path)?;
                let table = arg_str(args, "table").unwrap_or("pos");
                match table {
                    "pos" => {
                        let origin = if arg_bool(args, "use_aux_origin", true) {
                            b.origin()
                        } else {
                            (0.0, 0.0)
                        };
                        let smd_only = arg_bool(args, "smd_only", false);
                        let mut fps: Vec<&Footprint> = b
                            .footprints
                            .iter()
                            .filter(|fp| {
                                !fp.attr
                                    .iter()
                                    .any(|a| a == "exclude_from_pos_files" || a == "virtual")
                            })
                            .filter(|fp| !smd_only || Board::fp_type(fp) == "smd")
                            .collect();
                        fps.sort_by(|a, b| natural_cmp(&a.reference, &b.reference));
                        let rows: Vec<Vec<String>> = fps
                            .iter()
                            .map(|fp| {
                                let pkg = fp.lib.split_once(':').map(|(_, n)| n).unwrap_or(&fp.lib);
                                let rot = ((fp.rot % 360.0) + 360.0) % 360.0;
                                vec![
                                    fp.reference.clone(),
                                    fp.value.clone(),
                                    pkg.to_string(),
                                    format!("{:.4}", fp.pos.0 - origin.0),
                                    format!("{:.4}", -(fp.pos.1 - origin.1)),
                                    format!("{:.4}", rot),
                                    Board::side(fp).into(),
                                    Board::fp_type(fp).into(),
                                ]
                            })
                            .collect();
                        let out = write_csv(
                            ctx,
                            &format!("{stem}-pos"),
                            &[
                                "Ref", "Val", "Package", "PosX", "PosY", "Rot", "Side", "Type",
                            ],
                            &rows,
                        )?;
                        Ok(OpResult {
                            summary: json!({"table": "pos", "rows": rows.len(), "units": "mm", "origin": [origin.0, origin.1], "y_axis": "up (KiCad .pos convention)"}),
                            outputs: vec![out],
                            truncated: false,
                        })
                    }
                    "footprints" | "net_lengths" => {
                        let kind = if table == "footprints" {
                            "footprints"
                        } else {
                            "net_length"
                        };
                        let mut a = args.clone();
                        a["kind"] = json!(kind);
                        a["csv"] = json!(true);
                        let r = self.query(ctx, path, &a)?;
                        Ok(OpResult {
                            summary: json!({"table": table, "rows": r.summary["count"]}),
                            outputs: r.outputs,
                            truncated: false,
                        })
                    }
                    t => Err(FmtError::Args(format!(
                        "unknown table {t:?}; use pos, footprints or net_lengths"
                    ))),
                }
            }
            "json" => {
                let b = Board::load(path)?;
                let fps: Vec<Value> = b
                    .footprints
                    .iter()
                    .map(|fp| {
                        json!({"ref": fp.reference, "value": fp.value, "footprint": fp.lib, "x": r4(fp.pos.0), "y": r4(fp.pos.1), "rot": fp.rot, "side": Board::side(fp), "type": Board::fp_type(fp),
                               "pads": fp.pads.iter().map(|p| json!({"pad": p.number, "net": p.net, "x": r4(p.pos.0), "y": r4(p.pos.1), "shape": p.shape, "type": p.kind, "size": [p.size.0, p.size.1], "drill": p.drill.map(|d| vec![d.0, d.1])})).collect::<Vec<_>>()})
                    })
                    .collect();
                let nets: Vec<Value> = b.net_lengths().into_iter().map(|(n, v)| json!({"net": n, "track_length_mm": r4(v.0), "segments": v.1, "arcs": v.2, "vias": v.3, "pads": v.4})).collect();
                let outline = b.outline();
                let v = json!({"source": path.file_name().and_then(|n| n.to_str()), "layers": b.layers.iter().map(|(n, k)| json!({"name": n, "type": k})).collect::<Vec<_>>(),
                               "board_bbox": if outline.valid() { json!([outline.min.0, outline.min.1, outline.max.0, outline.max.1]) } else { Value::Null },
                               "footprints": fps, "nets": nets, "vias": b.vias.len(), "tracks": b.tracks.len(), "zones": b.zones.len()});
                let out = write_json(ctx, &stem, &v)?;
                Ok(OpResult {
                    summary: json!({"footprints": b.footprints.len(), "nets": b.nets.len()}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            t => Err(FmtError::Unsupported(format!(
                "convert kicad_pcb to {t:?}; use csv, json, svg or png"
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, bpath: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ba = Board::load(a)?;
        let bb = Board::load(bpath)?;
        let tol = args
            .get("tolerance_mm")
            .and_then(Value::as_f64)
            .unwrap_or(0.001);
        let fa: BTreeMap<&str, &Footprint> = ba
            .footprints
            .iter()
            .map(|f| (f.reference.as_str(), f))
            .collect();
        let fb: BTreeMap<&str, &Footprint> = bb
            .footprints
            .iter()
            .map(|f| (f.reference.as_str(), f))
            .collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let mut marks_a = Vec::new();
        let mut marks_b = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut pad_net_changes = Vec::new();
        for (r, f2) in &fb {
            if !fa.contains_key(r) {
                added.push(json!({"ref": r, "value": f2.value, "footprint": f2.lib, "x": r4(f2.pos.0), "y": r4(f2.pos.1)}));
                marks_b.push(Mark {
                    bb: f2.bbox,
                    color: "#30E030",
                    label: format!("+{r}"),
                });
                rows.push(vec![
                    "added".into(),
                    r.to_string(),
                    String::new(),
                    String::new(),
                    format!("{} @ {},{}", f2.lib, f(f2.pos.0), f(f2.pos.1)),
                ]);
            }
        }
        for (r, f1) in &fa {
            let Some(f2) = fb.get(r) else {
                removed.push(json!({"ref": r, "value": f1.value, "footprint": f1.lib, "x": r4(f1.pos.0), "y": r4(f1.pos.1)}));
                marks_a.push(Mark {
                    bb: f1.bbox,
                    color: "#FF4040",
                    label: format!("-{r}"),
                });
                rows.push(vec![
                    "removed".into(),
                    r.to_string(),
                    String::new(),
                    format!("{} @ {},{}", f1.lib, f(f1.pos.0), f(f1.pos.1)),
                    String::new(),
                ]);
                continue;
            };
            let mut ch = serde_json::Map::new();
            let d = ((f2.pos.0 - f1.pos.0).powi(2) + (f2.pos.1 - f1.pos.1).powi(2)).sqrt();
            if d > tol {
                ch.insert("moved".into(), json!({"from": [r4(f1.pos.0), r4(f1.pos.1)], "to": [r4(f2.pos.0), r4(f2.pos.1)], "distance_mm": r4(d)}));
                rows.push(vec![
                    "moved".into(),
                    r.to_string(),
                    format!("{} mm", f(d)),
                    format!("{},{}", f(f1.pos.0), f(f1.pos.1)),
                    format!("{},{}", f(f2.pos.0), f(f2.pos.1)),
                ]);
            }
            let rd = (((f2.rot - f1.rot) % 360.0) + 360.0) % 360.0;
            if rd > 1e-6 && (360.0 - rd) > 1e-6 {
                ch.insert("rotated".into(), json!({"from": f1.rot, "to": f2.rot}));
                rows.push(vec![
                    "rotated".into(),
                    r.to_string(),
                    String::new(),
                    f(f1.rot),
                    f(f2.rot),
                ]);
            }
            if Board::side(f1) != Board::side(f2) {
                ch.insert(
                    "side".into(),
                    json!({"from": Board::side(f1), "to": Board::side(f2)}),
                );
                rows.push(vec![
                    "flipped".into(),
                    r.to_string(),
                    String::new(),
                    Board::side(f1).into(),
                    Board::side(f2).into(),
                ]);
            }
            for (k, x, y) in [
                ("value", &f1.value, &f2.value),
                ("footprint", &f1.lib, &f2.lib),
            ] {
                if x != y {
                    ch.insert(k.into(), json!({"from": x, "to": y}));
                    rows.push(vec![
                        k.into(),
                        r.to_string(),
                        String::new(),
                        x.clone(),
                        y.clone(),
                    ]);
                }
            }
            let pn1: BTreeMap<&str, &str> = f1
                .pads
                .iter()
                .map(|p| (p.number.as_str(), p.net.as_str()))
                .collect();
            let pn2: BTreeMap<&str, &str> = f2
                .pads
                .iter()
                .map(|p| (p.number.as_str(), p.net.as_str()))
                .collect();
            for (pad, n1) in &pn1 {
                if let Some(n2) = pn2.get(pad) {
                    if n1 != n2 {
                        pad_net_changes.push(json!({"ref": r, "pad": pad, "from": n1, "to": n2}));
                        rows.push(vec![
                            "pad_net".into(),
                            format!("{r}.{pad}"),
                            String::new(),
                            n1.to_string(),
                            n2.to_string(),
                        ]);
                    }
                }
            }
            if !ch.is_empty() {
                marks_a.push(Mark {
                    bb: f1.bbox,
                    color: "#FFD030",
                    label: r.to_string(),
                });
                marks_b.push(Mark {
                    bb: f2.bbox,
                    color: "#FFD030",
                    label: r.to_string(),
                });
                changed.push(json!({"ref": r, "changes": ch}));
            }
        }
        let na: BTreeSet<&String> = ba.nets.values().filter(|n| !n.is_empty()).collect();
        let nb: BTreeSet<&String> = bb.nets.values().filter(|n| !n.is_empty()).collect();
        let nets_added: Vec<&&String> = nb.difference(&na).collect();
        let nets_removed: Vec<&&String> = na.difference(&nb).collect();
        let la = ba.net_lengths();
        let lb = bb.net_lengths();
        let mut length_changes = Vec::new();
        for (n, v) in &lb {
            let old = la.get(n).map(|x| x.0).unwrap_or(0.0);
            if (v.0 - old).abs() > 0.01 {
                length_changes.push(json!({"net": n, "before_mm": r4(old), "after_mm": r4(v.0)}));
            }
        }
        let tot = |b: &Board| b.tracks.len();
        // Shared extent.
        let mut frame = ba.extent();
        frame.union(&bb.extent());
        let opts = render_opts(&ba, args);
        let width = arg_u32(args, "width", 1600);
        let sa = render_svg(&ba, &opts, Some(frame), &marks_a);
        let sb = render_svg(&bb, &opts, Some(frame), &marks_b);
        let mut outputs = write_svg_png(
            ctx,
            &format!("{}-before", file_stem(a)),
            &sa,
            width,
            Some("before"),
        )?;
        outputs.extend(write_svg_png(
            ctx,
            &format!("{}-after", file_stem(bpath)),
            &sb,
            width,
            Some("after"),
        )?);
        outputs.retain(|o| {
            o.role.as_deref().is_some_and(|r| !r.ends_with("-svg"))
                || o.kind != formats::OutputKind::Svg
        });
        if !rows.is_empty() {
            outputs.push(write_csv(
                ctx,
                &format!("{}-vs-{}", file_stem(a), file_stem(bpath)),
                &["change", "item", "detail", "before", "after"],
                &rows,
            )?);
        }
        let cap = ctx.max_rows;
        let truncated =
            changed.len() > cap || pad_net_changes.len() > cap || length_changes.len() > cap;
        length_changes.truncate(cap);
        changed.truncate(cap);
        pad_net_changes.truncate(cap);
        Ok(OpResult {
            summary: json!({
                "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && pad_net_changes.is_empty() && nets_added.is_empty() && nets_removed.is_empty() && length_changes.is_empty(),
                "footprints": {"before": fa.len(), "after": fb.len(), "added": added, "removed": removed, "changed": changed},
                "pad_net_changes": pad_net_changes,
                "nets": {"before": na.len(), "after": nb.len(), "added": nets_added, "removed": nets_removed},
                "routing": {"tracks_before": tot(&ba), "tracks_after": tot(&bb), "vias_before": ba.vias.len(), "vias_after": bb.vias.len(), "net_length_changes": length_changes},
                "images": "before/after share one extent; boxes: green added, red removed, yellow changed",
            }),
            outputs,
            truncated,
        })
    }
}
