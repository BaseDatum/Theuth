//! IPC-2581 (rev B/C) XML → board model: header, dictionaries, layers, stackup, packages, components, BOM, nets and
//! per-layer geometry flattened to board coordinates.

use formats::{Ctx, FmtError};
use roxmltree::Node;
use std::collections::HashMap;
use std::f64::consts::PI;

pub(crate) type Pt = (f64, f64);

/// 2D affine transform `[a c e; b d f]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Xf {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Xf {
    pub const ID: Xf = Xf {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };
    pub fn apply(&self, p: Pt) -> Pt {
        (
            self.a * p.0 + self.c * p.1 + self.e,
            self.b * p.0 + self.d * p.1 + self.f,
        )
    }
    /// `self ∘ o` (apply `o` first).
    pub fn then_after(&self, o: &Xf) -> Xf {
        Xf {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }
    fn translate(x: f64, y: f64) -> Xf {
        Xf {
            e: x,
            f: y,
            ..Xf::ID
        }
    }
    /// IPC-2581 Xform: mirror (about Y), rotate CCW, scale, then offset.
    fn from_xform(n: Option<Node>) -> Xf {
        let Some(n) = n else { return Xf::ID };
        let rot = attr_f(n, "rotation").unwrap_or(0.0).to_radians();
        let mirror = n.attribute("mirror") == Some("true");
        let s = attr_f(n, "scale").unwrap_or(1.0);
        let (sn, cs) = rot.sin_cos();
        let m = if mirror { -1.0 } else { 1.0 };
        Xf {
            a: cs * s * m,
            b: sn * s * m,
            c: -sn * s,
            d: cs * s,
            e: attr_f(n, "xOffset").unwrap_or(0.0),
            f: attr_f(n, "yOffset").unwrap_or(0.0),
        }
    }
    pub fn scale_factor(&self) -> f64 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Geom {
    /// Open or closed polyline.
    Path {
        pts: Vec<Pt>,
        closed: bool,
    },
    /// Filled region: outer ring then cutouts (even-odd).
    Area {
        rings: Vec<Vec<Pt>>,
    },
    Circle {
        c: Pt,
        r: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeKind {
    Pad,
    Trace,
    Area,
    Hole,
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct Shape {
    pub g: Geom,
    pub fill: bool,
    pub width: f64,
    pub kind: ShapeKind,
    pub net: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Layer {
    pub name: String,
    pub function: String,
    pub side: String,
    pub polarity: String,
}

#[derive(Clone, Debug)]
pub(crate) struct StackLayer {
    pub layer: String,
    pub thickness: Option<f64>,
    pub sequence: Option<i64>,
    pub material: Option<String>,
    pub dielectric_constant: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct Pin {
    pub number: String,
    pub at: Pt,
}

#[derive(Clone, Debug)]
pub(crate) struct Package {
    pub name: String,
    pub ptype: String,
    pub height: Option<f64>,
    pub outline: Vec<Shape>,
    pub pins: Vec<Pin>,
}

#[derive(Clone, Debug)]
pub(crate) struct Component {
    pub refdes: String,
    pub package: String,
    pub part: String,
    pub layer: String,
    pub mount: String,
    pub at: Pt,
    pub rotation: f64,
    pub mirror: bool,
    pub value: Option<String>,
    pub xf: Xf,
}

#[derive(Clone, Debug)]
pub(crate) struct BomRef {
    pub refdes: String,
    pub package: String,
    pub populate: bool,
    pub layer: String,
}

#[derive(Clone, Debug)]
pub(crate) struct BomItem {
    pub oem: String,
    pub quantity: Option<u64>,
    pub category: String,
    pub pin_count: Option<u64>,
    pub refs: Vec<BomRef>,
    pub chars: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub(crate) struct LNet {
    pub name: String,
    pub pins: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LayerFeat {
    pub layer: String,
    pub shapes: Vec<Shape>,
    pub pads: usize,
    pub vias: usize,
    pub holes: usize,
    pub traces: usize,
    pub areas: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Board {
    pub revision: String,
    pub units: String,
    pub function_mode: String,
    pub software: Vec<String>,
    pub history: Option<(String, String)>,
    pub owner: Vec<String>,
    pub step: String,
    pub steps: Vec<String>,
    pub layers: Vec<Layer>,
    pub stackup_name: Option<String>,
    pub stackup_thickness: Option<f64>,
    pub stackup: Vec<StackLayer>,
    pub profile: Vec<Shape>,
    pub datum: Option<Pt>,
    pub padstack_defs: usize,
    pub packages: Vec<Package>,
    pub components: Vec<Component>,
    pub bom_name: Option<String>,
    pub bom: Vec<BomItem>,
    pub nets: Vec<LNet>,
    pub phy_nets: usize,
    pub features: Vec<LayerFeat>,
    pub colors: HashMap<String, String>,
    pub layer_colors: HashMap<String, String>,
    pub drill_sizes: Vec<(f64, usize)>,
    pub warnings: Vec<String>,
}

fn attr_f(n: Node, k: &str) -> Option<f64> {
    n.attribute(k).and_then(|v| v.trim().parse().ok())
}

fn attr_s(n: Node, k: &str) -> String {
    n.attribute(k).unwrap_or("").to_string()
}

fn tag<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && tag(c) == name)
}

fn children<'a, 'i>(n: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children()
        .filter(move |c| c.is_element() && tag(c) == name)
}

/// Arc from `p0` to `p1` around `c`, excluding `p0`.
fn arc_pts(p0: Pt, p1: Pt, c: Pt, cw: bool, out: &mut Vec<Pt>) {
    let r = (p0.0 - c.0).hypot(p0.1 - c.1);
    let a0 = (p0.1 - c.1).atan2(p0.0 - c.0);
    let mut a1 = (p1.1 - c.1).atan2(p1.0 - c.0);
    let full = (p0.0 - p1.0).abs() < 1e-12 && (p0.1 - p1.1).abs() < 1e-12;
    if cw {
        if full || a1 >= a0 {
            a1 -= 2.0 * PI;
        }
    } else if full || a1 <= a0 {
        a1 += 2.0 * PI;
    }
    let sweep = a1 - a0;
    let n = ((sweep.abs() / (PI / 24.0)).ceil() as usize).clamp(2, 96);
    for i in 1..n {
        let a = a0 + sweep * i as f64 / n as f64;
        out.push((c.0 + r * a.cos(), c.1 + r * a.sin()));
    }
    out.push(p1);
}

fn circle_pts(c: Pt, r: f64, n: usize) -> Vec<Pt> {
    (0..n)
        .map(|i| {
            let a = 2.0 * PI * i as f64 / n as f64;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect()
}

/// PolyBegin / PolyStepSegment / PolyStepCurve sequence.
fn poly_steps(n: Node) -> Vec<Pt> {
    let mut pts: Vec<Pt> = Vec::new();
    for c in n.children().filter(Node::is_element) {
        let p = (attr_f(c, "x").unwrap_or(0.0), attr_f(c, "y").unwrap_or(0.0));
        match tag(&c) {
            "PolyBegin" => pts.push(p),
            "PolyStepSegment" => pts.push(p),
            "PolyStepCurve" => {
                let c0 = (
                    attr_f(c, "centerX").unwrap_or(0.0),
                    attr_f(c, "centerY").unwrap_or(0.0),
                );
                let cw = c.attribute("clockwise") == Some("true");
                let from = pts.last().copied().unwrap_or(p);
                arc_pts(from, p, c0, cw, &mut pts);
            }
            _ => {}
        }
    }
    pts
}

/// Dictionaries needed to resolve geometry references.
#[derive(Default)]
struct Dicts<'a, 'i> {
    std: HashMap<String, Node<'a, 'i>>,
    user: HashMap<String, Node<'a, 'i>>,
    line: HashMap<String, f64>,
    fill: HashMap<String, bool>,
}

impl Dicts<'_, '_> {
    fn width_of(&self, n: Node) -> Option<f64> {
        if let Some(ld) = child(n, "LineDesc") {
            return attr_f(ld, "lineWidth");
        }
        child(n, "LineDescRef")
            .and_then(|r| r.attribute("id"))
            .and_then(|id| self.line.get(id).copied())
    }
    /// `Some(false)` for HOLLOW/VOID, `Some(true)` for FILL, `None` when unspecified.
    fn fill_of(&self, n: Node) -> Option<bool> {
        if let Some(fd) = child(n, "FillDesc") {
            return Some(!matches!(
                fd.attribute("fillProperty"),
                Some("HOLLOW") | Some("VOID")
            ));
        }
        child(n, "FillDescRef")
            .and_then(|r| r.attribute("id"))
            .and_then(|id| self.fill.get(id).copied())
    }
}

fn rect(w: f64, h: f64) -> Vec<Pt> {
    vec![
        (-w / 2.0, -h / 2.0),
        (w / 2.0, -h / 2.0),
        (w / 2.0, h / 2.0),
        (-w / 2.0, h / 2.0),
    ]
}

fn rounded_rect(w: f64, h: f64, r: f64) -> Vec<Pt> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    if r <= 0.0 {
        return rect(w, h);
    }
    let mut pts = Vec::new();
    let corners = [
        (w / 2.0 - r, h / 2.0 - r, 0.0),
        (-w / 2.0 + r, h / 2.0 - r, 90.0),
        (-w / 2.0 + r, -h / 2.0 + r, 180.0),
        (w / 2.0 - r, -h / 2.0 + r, 270.0),
    ];
    for (cx, cy, a0) in corners {
        for i in 0..=6 {
            let a = (a0 + 90.0 * i as f64 / 6.0f64).to_radians();
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    pts
}

/// Expand a geometry element (primitive, reference or path) into shapes, transformed by `xf`.
fn geom_of(
    n: Node,
    d: &Dicts,
    xf: &Xf,
    kind: ShapeKind,
    net: &Option<String>,
    out: &mut Vec<Shape>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let width = d.width_of(n).unwrap_or(0.0);
    let fill = d.fill_of(n);
    let sw = width * xf.scale_factor();
    let push = |out: &mut Vec<Shape>, g: Geom, fill: bool, width: f64| {
        out.push(Shape {
            g,
            fill,
            width,
            kind,
            net: net.clone(),
        })
    };
    let tp = |pts: Vec<Pt>| -> Vec<Pt> { pts.into_iter().map(|p| xf.apply(p)).collect() };
    let fill_area = fill.unwrap_or(true);
    match tag(&n) {
        "StandardPrimitiveRef" => {
            if let Some(p) = n.attribute("id").and_then(|id| d.std.get(id)) {
                for c in p.children().filter(Node::is_element) {
                    geom_of(c, d, xf, kind, net, out, depth + 1);
                }
            }
        }
        "UserPrimitiveRef" => {
            if let Some(p) = n.attribute("id").and_then(|id| d.user.get(id)) {
                for c in p
                    .descendants()
                    .filter(|c| c.is_element() && tag(c) == "UserSpecial")
                {
                    for g in c.children().filter(Node::is_element) {
                        geom_of(g, d, xf, kind, net, out, depth + 1);
                    }
                }
                for c in p
                    .children()
                    .filter(|c| c.is_element() && tag(c) != "UserSpecial")
                {
                    geom_of(c, d, xf, kind, net, out, depth + 1);
                }
            }
        }
        "Circle" => {
            let r = attr_f(n, "diameter").unwrap_or(0.0) / 2.0;
            push(
                out,
                Geom::Circle {
                    c: xf.apply((0.0, 0.0)),
                    r: r * xf.scale_factor(),
                },
                fill_area,
                sw,
            );
        }
        "RectCenter" => push(
            out,
            Geom::Path {
                pts: tp(rect(
                    attr_f(n, "width").unwrap_or(0.0),
                    attr_f(n, "height").unwrap_or(0.0),
                )),
                closed: true,
            },
            fill_area,
            sw,
        ),
        "RectRound" => {
            let (w, h) = (
                attr_f(n, "width").unwrap_or(0.0),
                attr_f(n, "height").unwrap_or(0.0),
            );
            push(
                out,
                Geom::Path {
                    pts: tp(rounded_rect(w, h, attr_f(n, "radius").unwrap_or(0.0))),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "RectCham" => {
            let (w, h, c) = (
                attr_f(n, "width").unwrap_or(0.0),
                attr_f(n, "height").unwrap_or(0.0),
                attr_f(n, "chamfer").unwrap_or(0.0),
            );
            let (x, y) = (w / 2.0, h / 2.0);
            let pts = vec![
                (-x + c, -y),
                (x - c, -y),
                (x, -y + c),
                (x, y - c),
                (x - c, y),
                (-x + c, y),
                (-x, y - c),
                (-x, -y + c),
            ];
            push(
                out,
                Geom::Path {
                    pts: tp(pts),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "RectCorner" => {
            let (x0, y0) = (
                attr_f(n, "lowerLeftX").unwrap_or(0.0),
                attr_f(n, "lowerLeftY").unwrap_or(0.0),
            );
            let (x1, y1) = (
                attr_f(n, "upperRightX").unwrap_or(0.0),
                attr_f(n, "upperRightY").unwrap_or(0.0),
            );
            push(
                out,
                Geom::Path {
                    pts: tp(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Oval" => {
            let (w, h) = (
                attr_f(n, "width").unwrap_or(0.0),
                attr_f(n, "height").unwrap_or(0.0),
            );
            push(
                out,
                Geom::Path {
                    pts: tp(rounded_rect(w, h, w.min(h) / 2.0)),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Ellipse" => {
            let (w, h) = (
                attr_f(n, "width").unwrap_or(0.0),
                attr_f(n, "height").unwrap_or(0.0),
            );
            let pts: Vec<Pt> = circle_pts((0.0, 0.0), 1.0, 48)
                .into_iter()
                .map(|(x, y)| (x * w / 2.0, y * h / 2.0))
                .collect();
            push(
                out,
                Geom::Path {
                    pts: tp(pts),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Diamond" => {
            let (w, h) = (
                attr_f(n, "width").unwrap_or(0.0) / 2.0,
                attr_f(n, "height").unwrap_or(0.0) / 2.0,
            );
            push(
                out,
                Geom::Path {
                    pts: tp(vec![(0.0, -h), (w, 0.0), (0.0, h), (-w, 0.0)]),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Hexagon" | "Octagon" => {
            let k = if tag(&n) == "Hexagon" { 6 } else { 8 };
            let r = attr_f(n, "length").unwrap_or(0.0) / 2.0 / (PI / k as f64).cos();
            let pts: Vec<Pt> = (0..k)
                .map(|i| {
                    let a = PI / k as f64 + 2.0 * PI * i as f64 / k as f64;
                    (r * a.cos(), r * a.sin())
                })
                .collect();
            push(
                out,
                Geom::Path {
                    pts: tp(pts),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Triangle" => {
            let (b, h) = (
                attr_f(n, "base").unwrap_or(0.0),
                attr_f(n, "height").unwrap_or(0.0),
            );
            push(
                out,
                Geom::Path {
                    pts: tp(vec![
                        (-b / 2.0, -h / 2.0),
                        (b / 2.0, -h / 2.0),
                        (0.0, h / 2.0),
                    ]),
                    closed: true,
                },
                fill_area,
                sw,
            )
        }
        "Donut" | "Thermal" => {
            let ro = attr_f(n, "outerDiameter").unwrap_or(0.0) / 2.0;
            let ri = attr_f(n, "innerDiameter").unwrap_or(0.0) / 2.0;
            let shape = n.attribute("shape").unwrap_or("ROUND");
            let ring = |r: f64| -> Vec<Pt> {
                if shape == "SQUARE" {
                    rect(2.0 * r, 2.0 * r)
                } else {
                    circle_pts((0.0, 0.0), r, 48)
                }
            };
            push(
                out,
                Geom::Area {
                    rings: vec![tp(ring(ro)), tp(ring(ri))],
                },
                true,
                sw,
            )
        }
        "Butterfly" | "Moire" => {
            let r = attr_f(n, "diameter")
                .or_else(|| attr_f(n, "outerDiameter"))
                .or_else(|| attr_f(n, "size"))
                .unwrap_or(0.0)
                / 2.0;
            push(
                out,
                Geom::Circle {
                    c: xf.apply((0.0, 0.0)),
                    r: r * xf.scale_factor(),
                },
                fill_area,
                sw,
            )
        }
        "Contour" => {
            let mut rings = Vec::new();
            if let Some(p) = child(n, "Polygon") {
                rings.push(tp(poly_steps(p)));
            }
            for c in children(n, "Cutout") {
                rings.push(tp(poly_steps(c)));
            }
            if !rings.is_empty() {
                push(out, Geom::Area { rings }, true, sw);
            }
        }
        "Polygon" => {
            let f = d.fill_of(n).unwrap_or(true);
            push(
                out,
                Geom::Path {
                    pts: tp(poly_steps(n)),
                    closed: true,
                },
                f,
                sw,
            );
        }
        "Outline" => {
            if let Some(p) = child(n, "Polygon") {
                push(
                    out,
                    Geom::Path {
                        pts: tp(poly_steps(p)),
                        closed: true,
                    },
                    false,
                    sw.max(1e-9),
                );
            }
        }
        "Polyline" => push(
            out,
            Geom::Path {
                pts: tp(poly_steps(n)),
                closed: false,
            },
            false,
            sw,
        ),
        "Line" => {
            let a = (
                attr_f(n, "startX").unwrap_or(0.0),
                attr_f(n, "startY").unwrap_or(0.0),
            );
            let b = (
                attr_f(n, "endX").unwrap_or(0.0),
                attr_f(n, "endY").unwrap_or(0.0),
            );
            push(
                out,
                Geom::Path {
                    pts: tp(vec![a, b]),
                    closed: false,
                },
                false,
                sw,
            )
        }
        "Arc" => {
            let a = (
                attr_f(n, "startX").unwrap_or(0.0),
                attr_f(n, "startY").unwrap_or(0.0),
            );
            let b = (
                attr_f(n, "endX").unwrap_or(0.0),
                attr_f(n, "endY").unwrap_or(0.0),
            );
            let c = (
                attr_f(n, "centerX").unwrap_or(0.0),
                attr_f(n, "centerY").unwrap_or(0.0),
            );
            let mut pts = vec![a];
            arc_pts(a, b, c, n.attribute("clockwise") == Some("true"), &mut pts);
            push(
                out,
                Geom::Path {
                    pts: tp(pts),
                    closed: false,
                },
                false,
                sw,
            )
        }
        _ => {}
    }
}

/// Location + Xform of an element carrying them as children.
fn placed(n: Node, base: &Xf) -> Xf {
    let loc = child(n, "Location")
        .map(|l| (attr_f(l, "x").unwrap_or(0.0), attr_f(l, "y").unwrap_or(0.0)))
        .unwrap_or((0.0, 0.0));
    let x = Xf::from_xform(child(n, "Xform"));
    base.then_after(&Xf::translate(loc.0, loc.1)).then_after(&x)
}

const GEOM_TAGS: &[&str] = &[
    "StandardPrimitiveRef",
    "UserPrimitiveRef",
    "Circle",
    "RectCenter",
    "RectRound",
    "RectCham",
    "RectCorner",
    "Oval",
    "Ellipse",
    "Diamond",
    "Hexagon",
    "Octagon",
    "Triangle",
    "Donut",
    "Thermal",
    "Butterfly",
    "Moire",
    "Contour",
    "Polygon",
    "Outline",
    "Polyline",
    "Line",
    "Arc",
];

fn shapes_in(
    n: Node,
    d: &Dicts,
    xf: &Xf,
    kind: ShapeKind,
    net: &Option<String>,
    out: &mut Vec<Shape>,
) {
    for c in n
        .children()
        .filter(|c| c.is_element() && GEOM_TAGS.contains(&tag(c)))
    {
        let k = match (kind, tag(&c)) {
            (ShapeKind::Other, "Polyline" | "Line" | "Arc") => ShapeKind::Trace,
            (ShapeKind::Other, "Contour") => ShapeKind::Area,
            (k, _) => k,
        };
        geom_of(c, d, xf, k, net, out, 0);
    }
}

/// Parse an IPC-2581 document.
pub(crate) fn parse(text: &str, ctx: &Ctx) -> Result<Board, FmtError> {
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            nodes_limit: u32::MAX,
            ..Default::default()
        },
    )
    .map_err(|e| FmtError::Parse(format!("xml: {e}")))?;
    let root = doc.root_element();
    if tag(&root) != "IPC-2581" {
        return Err(FmtError::Parse(format!(
            "root element is <{}>, not <IPC-2581>",
            tag(&root)
        )));
    }
    let mut b = Board {
        revision: attr_s(root, "revision"),
        ..Default::default()
    };
    let mut d = Dicts::default();
    if let Some(content) = child(root, "Content") {
        b.function_mode = child(content, "FunctionMode")
            .map(|f| attr_s(f, "mode"))
            .unwrap_or_default();
        for dc in content.children().filter(Node::is_element) {
            match tag(&dc) {
                "DictionaryStandard" => {
                    for e in children(dc, "EntryStandard") {
                        d.std.insert(attr_s(e, "id"), e);
                    }
                }
                "DictionaryUser" => {
                    for e in children(dc, "EntryUser") {
                        d.user.insert(attr_s(e, "id"), e);
                    }
                }
                "DictionaryLineDesc" => {
                    for e in children(dc, "EntryLineDesc") {
                        if let Some(w) = child(e, "LineDesc").and_then(|l| attr_f(l, "lineWidth")) {
                            d.line.insert(attr_s(e, "id"), w);
                        }
                    }
                }
                "DictionaryFillDesc" => {
                    for e in children(dc, "EntryFillDesc") {
                        if let Some(fd) = child(e, "FillDesc") {
                            d.fill.insert(
                                attr_s(e, "id"),
                                !matches!(
                                    fd.attribute("fillProperty"),
                                    Some("HOLLOW") | Some("VOID")
                                ),
                            );
                        }
                    }
                }
                "DictionaryColor" => {
                    for e in children(dc, "EntryColor") {
                        if let Some(c) = child(e, "Color") {
                            let g = |k| attr_f(c, k).unwrap_or(0.0).clamp(0.0, 255.0) as u8;
                            b.colors.insert(
                                attr_s(e, "id"),
                                format!("#{:02X}{:02X}{:02X}", g("r"), g("g"), g("b")),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(lh) = child(root, "LogisticHeader") {
        for p in children(lh, "Person") {
            b.owner.push(attr_s(p, "name"));
        }
        for e in children(lh, "Enterprise") {
            let id = attr_s(e, "id");
            if !id.is_empty() && id != "UNKNOWN" {
                b.owner.push(id);
            }
        }
    }
    if let Some(h) = child(root, "HistoryRecord") {
        b.history = Some((attr_s(h, "origination"), attr_s(h, "lastChange")));
        for sp in h
            .descendants()
            .filter(|n| n.is_element() && tag(n) == "SoftwarePackage")
        {
            b.software.push(
                format!(
                    "{} {} ({})",
                    attr_s(sp, "name"),
                    attr_s(sp, "revision"),
                    attr_s(sp, "vendor")
                )
                .trim()
                .to_string(),
            );
        }
    }
    if let Some(bom) = child(root, "Bom") {
        b.bom_name = bom.attribute("name").map(str::to_string);
        for it in children(bom, "BomItem") {
            let refs = children(it, "RefDes")
                .map(|r| BomRef {
                    refdes: attr_s(r, "name"),
                    package: attr_s(r, "packageRef"),
                    populate: r.attribute("populate") != Some("false"),
                    layer: attr_s(r, "layerRef"),
                })
                .collect();
            let chars = it
                .descendants()
                .filter(|n| n.is_element() && tag(n) == "Textual")
                .map(|t| {
                    (
                        attr_s(t, "textualCharacteristicName"),
                        attr_s(t, "textualCharacteristicValue"),
                    )
                })
                .chain(
                    it.descendants()
                        .filter(|n| n.is_element() && tag(n) == "Measured")
                        .map(|t| {
                            (
                                attr_s(t, "measuredCharacteristicName"),
                                format!(
                                    "{}{}",
                                    attr_s(t, "measuredCharacteristicValue"),
                                    attr_s(t, "engineeringUnitOfMeasure")
                                ),
                            )
                        }),
                )
                .collect();
            b.bom.push(BomItem {
                oem: attr_s(it, "OEMDesignNumberRef"),
                quantity: it.attribute("quantity").and_then(|q| q.parse().ok()),
                category: attr_s(it, "category"),
                pin_count: it.attribute("pinCount").and_then(|q| q.parse().ok()),
                refs,
                chars,
            });
        }
    }
    let Some(ecad) = child(root, "Ecad") else {
        b.warnings
            .push("no <Ecad> section (BOM-only or logistic file)".into());
        return Ok(b);
    };
    let Some(cad) = child(ecad, "CadData") else {
        b.warnings.push("no <CadData>".into());
        return Ok(b);
    };
    b.units = child(ecad, "CadHeader")
        .map(|h| attr_s(h, "units"))
        .unwrap_or_default();
    let mut spec_material: HashMap<String, (Option<String>, Option<f64>)> = HashMap::new();
    if let Some(h) = child(ecad, "CadHeader") {
        for sp in children(h, "Spec") {
            let mut mat = None;
            let mut dk = None;
            for g in sp.children().filter(Node::is_element) {
                let ty = attr_s(g, "type");
                if tag(&g) == "General" && ty == "MATERIAL" {
                    mat = child(g, "Property")
                        .map(|p| attr_s(p, "text"))
                        .filter(|s| !s.is_empty());
                }
                if tag(&g) == "Dielectric" && ty == "DIELECTRIC_CONSTANT" {
                    dk = child(g, "Property").and_then(|p| attr_f(p, "value"));
                }
            }
            spec_material.insert(attr_s(sp, "name"), (mat, dk));
        }
    }
    for l in children(cad, "Layer") {
        b.layers.push(Layer {
            name: attr_s(l, "name"),
            function: attr_s(l, "layerFunction"),
            side: attr_s(l, "side"),
            polarity: attr_s(l, "polarity"),
        });
    }
    if let Some(st) = child(cad, "Stackup") {
        b.stackup_name = st.attribute("name").map(str::to_string);
        b.stackup_thickness = attr_f(st, "overallThickness");
        for g in children(st, "StackupGroup") {
            if b.stackup_thickness.is_none() {
                b.stackup_thickness = attr_f(g, "thickness");
            }
            for sl in children(g, "StackupLayer") {
                let spec = child(sl, "SpecRef").map(|s| attr_s(s, "id"));
                let (material, dk) = spec
                    .and_then(|s| spec_material.get(&s).cloned())
                    .unwrap_or((None, None));
                b.stackup.push(StackLayer {
                    layer: attr_s(sl, "layerOrGroupRef"),
                    thickness: attr_f(sl, "thickness"),
                    sequence: sl.attribute("sequence").and_then(|s| s.parse().ok()),
                    material,
                    dielectric_constant: dk,
                });
            }
        }
        b.stackup.sort_by_key(|s| s.sequence.unwrap_or(i64::MAX));
    }
    let steps: Vec<Node> = children(cad, "Step").collect();
    b.steps = steps.iter().map(|s| attr_s(*s, "name")).collect();
    let Some(step) = steps.first().copied() else {
        b.warnings.push("no <Step> in CadData".into());
        return Ok(b);
    };
    b.step = attr_s(step, "name");
    b.datum = child(step, "Datum")
        .map(|n| (attr_f(n, "x").unwrap_or(0.0), attr_f(n, "y").unwrap_or(0.0)));
    for c in step.children().filter(Node::is_element) {
        ctx.check_deadline()?;
        match tag(&c) {
            "Profile" => {
                for p in children(c, "Polygon") {
                    b.profile.push(Shape {
                        g: Geom::Path {
                            pts: poly_steps(p),
                            closed: true,
                        },
                        fill: false,
                        width: 0.0,
                        kind: ShapeKind::Other,
                        net: None,
                    });
                }
                for p in children(c, "Cutout") {
                    b.profile.push(Shape {
                        g: Geom::Path {
                            pts: poly_steps(p),
                            closed: true,
                        },
                        fill: false,
                        width: 0.0,
                        kind: ShapeKind::Other,
                        net: None,
                    });
                }
            }
            "PadStackDef" => b.padstack_defs += 1,
            "Package" => {
                let mut outline = Vec::new();
                for o in children(c, "Outline") {
                    geom_of(o, &d, &Xf::ID, ShapeKind::Other, &None, &mut outline, 0);
                }
                if outline.is_empty() {
                    for ad in children(c, "AssemblyDrawing") {
                        for o in children(ad, "Outline") {
                            geom_of(o, &d, &Xf::ID, ShapeKind::Other, &None, &mut outline, 0);
                        }
                    }
                }
                let pins = children(c, "Pin")
                    .map(|p| {
                        let at = child(p, "Location")
                            .map(|l| (attr_f(l, "x").unwrap_or(0.0), attr_f(l, "y").unwrap_or(0.0)))
                            .unwrap_or((0.0, 0.0));
                        Pin {
                            number: attr_s(p, "number"),
                            at,
                        }
                    })
                    .collect();
                b.packages.push(Package {
                    name: attr_s(c, "name"),
                    ptype: attr_s(c, "type"),
                    height: attr_f(c, "height"),
                    outline,
                    pins,
                });
            }
            "Component" => {
                let loc = child(c, "Location")
                    .map(|l| (attr_f(l, "x").unwrap_or(0.0), attr_f(l, "y").unwrap_or(0.0)))
                    .unwrap_or((0.0, 0.0));
                let xform = child(c, "Xform");
                let value = children(c, "NonstandardAttribute")
                    .find(|a| {
                        a.attribute("name")
                            .is_some_and(|n| n.eq_ignore_ascii_case("VALUE"))
                    })
                    .map(|a| attr_s(a, "value"));
                b.components.push(Component {
                    refdes: attr_s(c, "refDes"),
                    package: attr_s(c, "packageRef"),
                    part: attr_s(c, "part"),
                    layer: attr_s(c, "layerRef"),
                    mount: attr_s(c, "mountType"),
                    at: loc,
                    rotation: xform.and_then(|x| attr_f(x, "rotation")).unwrap_or(0.0),
                    mirror: xform.and_then(|x| x.attribute("mirror")) == Some("true"),
                    value,
                    xf: placed(c, &Xf::ID),
                });
            }
            "LogicalNet" => {
                let pins = children(c, "PinRef")
                    .map(|p| (attr_s(p, "componentRef"), attr_s(p, "pin")))
                    .collect();
                b.nets.push(LNet {
                    name: attr_s(c, "name"),
                    pins,
                });
            }
            "PhyNetGroup" => b.phy_nets += children(c, "PhyNet").count(),
            "LayerFeature" => {
                let layer = attr_s(c, "layerRef");
                let mut lf = LayerFeat {
                    layer: layer.clone(),
                    ..Default::default()
                };
                for set in children(c, "Set") {
                    let net = set.attribute("net").map(str::to_string);
                    if let Some(cr) = child(set, "ColorRef").and_then(|r| r.attribute("id"))
                        && let Some(col) = b.colors.get(cr)
                    {
                        b.layer_colors
                            .entry(layer.clone())
                            .or_insert_with(|| col.clone());
                    }
                    let is_via = set.attribute("padUsage") == Some("VIA")
                        || set.attribute("geometry") == Some("VIA");
                    for item in set.children().filter(Node::is_element) {
                        match tag(&item) {
                            "Features" => {
                                let xf = placed(item, &Xf::ID);
                                let before = lf.shapes.len();
                                shapes_in(item, &d, &xf, ShapeKind::Other, &net, &mut lf.shapes);
                                for s in &lf.shapes[before..] {
                                    match s.kind {
                                        ShapeKind::Trace => lf.traces += 1,
                                        ShapeKind::Area => lf.areas += 1,
                                        _ => {}
                                    }
                                }
                            }
                            "Pad" => {
                                let xf = placed(item, &Xf::ID);
                                shapes_in(item, &d, &xf, ShapeKind::Pad, &net, &mut lf.shapes);
                                if is_via {
                                    lf.vias += 1;
                                } else {
                                    lf.pads += 1;
                                }
                            }
                            "Hole" => {
                                let r = attr_f(item, "diameter").unwrap_or(0.0) / 2.0;
                                let at = (
                                    attr_f(item, "x").unwrap_or(0.0),
                                    attr_f(item, "y").unwrap_or(0.0),
                                );
                                lf.shapes.push(Shape {
                                    g: Geom::Circle { c: at, r },
                                    fill: true,
                                    width: 0.0,
                                    kind: ShapeKind::Hole,
                                    net: net.clone(),
                                });
                                lf.holes += 1;
                                let dia = (r * 2.0 * 1e6).round() / 1e6;
                                match b
                                    .drill_sizes
                                    .iter_mut()
                                    .find(|(d0, _)| (*d0 - dia).abs() < 1e-9)
                                {
                                    Some(e) => e.1 += 1,
                                    None => b.drill_sizes.push((dia, 1)),
                                }
                            }
                            "SlotCavity" => {
                                let xf = placed(item, &Xf::ID);
                                shapes_in(item, &d, &xf, ShapeKind::Hole, &net, &mut lf.shapes);
                                lf.holes += 1;
                            }
                            _ => {}
                        }
                    }
                }
                b.features.push(lf);
            }
            _ => {}
        }
    }
    b.drill_sizes.sort_by(|a, c| a.0.total_cmp(&c.0));
    Ok(b)
}

impl Board {
    pub fn layer(&self, name: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.name == name)
    }
    pub fn package(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.name == name)
    }
    /// "TOP" / "BOTTOM" for a component.
    pub fn comp_side(&self, c: &Component) -> &'static str {
        match self.layer(&c.layer).map(|l| l.side.as_str()) {
            Some("BOTTOM") => "BOTTOM",
            Some("TOP") => "TOP",
            _ => {
                let u = c.layer.to_ascii_uppercase();
                if u.contains("BOT") || c.mirror {
                    "BOTTOM"
                } else {
                    "TOP"
                }
            }
        }
    }
    /// Layer side, from the attribute or the name.
    pub fn side_of(&self, l: &Layer) -> &'static str {
        match l.side.as_str() {
            "TOP" => "TOP",
            "BOTTOM" => "BOTTOM",
            "INTERNAL" => "INTERNAL",
            _ => {
                let u = l.name.to_ascii_uppercase();
                if u.contains("BOT") || u.ends_with("_B") || u.starts_with("B.") {
                    "BOTTOM"
                } else if u.contains("TOP") || u.ends_with("_T") || u.starts_with("F.") {
                    "TOP"
                } else {
                    "BOTH"
                }
            }
        }
    }
    /// Bounds of the board profile, else of all geometry.
    pub fn bounds(&self) -> Option<(Pt, Pt)> {
        let mut bb = Bbox::default();
        for s in &self.profile {
            bb.shape(s);
        }
        if bb.empty() {
            for lf in &self.features {
                for s in &lf.shapes {
                    bb.shape(s);
                }
            }
            for c in &self.components {
                bb.add(c.at);
            }
        }
        if bb.empty() {
            None
        } else {
            Some((bb.lo, bb.hi))
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Bbox {
    pub lo: Pt,
    pub hi: Pt,
}

impl Default for Bbox {
    fn default() -> Self {
        Bbox {
            lo: (f64::INFINITY, f64::INFINITY),
            hi: (f64::NEG_INFINITY, f64::NEG_INFINITY),
        }
    }
}

impl Bbox {
    pub fn empty(&self) -> bool {
        !self.lo.0.is_finite() || self.hi.0 < self.lo.0
    }
    pub fn add(&mut self, p: Pt) {
        if p.0.is_finite() && p.1.is_finite() {
            self.lo = (self.lo.0.min(p.0), self.lo.1.min(p.1));
            self.hi = (self.hi.0.max(p.0), self.hi.1.max(p.1));
        }
    }
    pub fn shape(&mut self, s: &Shape) {
        match &s.g {
            Geom::Path { pts, .. } => pts.iter().for_each(|p| self.add(*p)),
            Geom::Area { rings } => rings.iter().flatten().for_each(|p| self.add(*p)),
            Geom::Circle { c, r } => {
                self.add((c.0 - r, c.1 - r));
                self.add((c.0 + r, c.1 + r));
            }
        }
    }
}
