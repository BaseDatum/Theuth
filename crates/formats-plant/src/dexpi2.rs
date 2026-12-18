//! DEXPI 2.0 reader: the generic Object / Data / Components / References encoding mapped into the common model,
//! plus the Core/Diagram graphics when the file carries a diagram.

use std::collections::HashMap;

use formats::FmtError;
use roxmltree::Node;

use crate::graphics::{Prim, Shape};
use crate::model::{Attr, Drawing, Edge, EdgeKind, Issue, Item, Kind, Model};

/// Does the text look like DEXPI 2.0 (`<Model>` root importing the DEXPI models, or `<Object type="Plant/...">`)?
pub fn looks_like(head: &str) -> bool {
    (head.contains("<Model")
        && (head.contains("dexpi.org/models") || head.contains("Core/EngineeringModel")))
        || head.contains("type=\"Plant/")
}

fn split_type(t: &str) -> (&str, &str) {
    // "Plant/ProcessEquipment.Tank" → ("ProcessEquipment", "Tank")
    let t = t.split_once('/').map(|x| x.1).unwrap_or(t);
    t.rsplit_once('.').unwrap_or(("", t))
}

pub fn kind_of(ty: &str) -> Option<Kind> {
    if !ty.starts_with("Plant/") || ty.starts_with("Plant/Diagram.") {
        return None;
    }
    let (pkg, class) = split_type(ty);
    Some(match (pkg, class) {
        (_, "PlantModel") => return None,
        ("ProcessEquipment", "Nozzle") => Kind::Nozzle,
        ("ProcessEquipment", _) => Kind::Equipment,
        ("Piping", "PipingNetworkSystem") => Kind::Line,
        ("Piping", "PipingNetworkSegment") => Kind::Segment,
        ("Piping", "Pipe" | "PipingNode" | "DirectPipingConnection" | "PipingConnection") => {
            return None
        }
        ("Piping", _) => Kind::Component,
        ("Instrumentation", "InstrumentationLoopFunction") => Kind::Loop,
        (
            "Instrumentation",
            "SignalConveyingFunction"
            | "MeasuringLineFunction"
            | "SignalLineFunction"
            | "InformationFlow",
        ) => Kind::Signal,
        (
            "Instrumentation",
            "OperatedValveReference"
            | "SignalConveyingFunctionSource"
            | "SignalConveyingFunctionTarget",
        ) => return None,
        ("Instrumentation", _) => Kind::Instrument,
        _ => return None,
    })
}

fn prop<'a, 'i>(n: Node<'a, 'i>, el: &str, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.has_tag_name(el) && c.attribute("property") == Some(name))
}

fn leaf_text(n: Node) -> String {
    n.descendants()
        .filter(|d| d.is_text())
        .map(|d| d.text().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Flatten a `<Data>` element into (value, units).
pub fn data_value(d: Node) -> (String, String) {
    let Some(v) = d.children().find(|c| c.is_element()) else {
        return (String::new(), String::new());
    };
    match v.tag_name().name() {
        "DataReference" => (
            v.attribute("data")
                .unwrap_or("")
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_string(),
            String::new(),
        ),
        "AggregatedDataValue" => {
            if let Some(val) = prop(v, "Data", "Value") {
                let units = prop(v, "Data", "Unit")
                    .map(|u| data_value(u).0)
                    .unwrap_or_default();
                (data_value(val).0, units)
            } else {
                (leaf_text(v), String::new())
            }
        }
        _ => (leaf_text(v), String::new()),
    }
}

fn num(n: Node, name: &str) -> Option<f64> {
    prop(n, "Data", name).and_then(|d| data_value(d).0.parse().ok())
}

fn point(n: Node) -> Option<[f64; 2]> {
    Some([num(n, "X")?, num(n, "Y")?])
}

fn points(d: Node) -> Vec<[f64; 2]> {
    d.children()
        .filter(|c| c.has_tag_name("AggregatedDataValue"))
        .filter_map(point)
        .collect()
}

fn refs(n: Node, name: &str) -> Vec<String> {
    n.children()
        .filter(|c| c.has_tag_name("References") && c.attribute("property") == Some(name))
        .flat_map(|c| {
            c.attribute("objects")
                .unwrap_or("")
                .split_whitespace()
                .map(|s| s.trim_start_matches('#').to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Object id, or a stable synthetic one for model objects the file leaves unnamed.
fn oid(n: Node) -> Option<String> {
    if let Some(id) = n.attribute("id") {
        return Some(id.to_string());
    }
    let ty = n.attribute("type")?;
    kind_of(ty)?;
    Some(format!("{}@{}", split_type(ty).1, n.range().start))
}

/// Nearest ancestor-or-self Object.
fn object_of<'a, 'i>(n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    n.ancestors().find(|a| a.has_tag_name("Object"))
}

fn tag_for(it: &Item, line_tag: Option<&str>) -> String {
    let a = |n: &[&str]| it.attr(n).map(str::to_string);
    if let Some(t) = a(&["TagName"]) {
        return t;
    }
    if let (Some(p), Some(s)) = (a(&["TagNamePrefix"]), a(&["TagNameSequenceNumber"])) {
        return format!("{p}{s}{}", a(&["TagNameSuffix"]).unwrap_or_default());
    }
    match it.kind {
        Kind::Line => a(&["LineNumber"]).unwrap_or_default(),
        Kind::Segment => a(&["SegmentNumber"])
            .map(|s| match line_tag {
                Some(l) if !l.is_empty() => format!("{l}/{s}"),
                _ => s,
            })
            .unwrap_or_default(),
        Kind::Instrument => {
            if let Some(n) = a(&["ProcessInstrumentationFunctionNumber"]) {
                let pre = format!(
                    "{}{}",
                    a(&["ProcessInstrumentationFunctionCategory"]).unwrap_or_default(),
                    a(&["ProcessInstrumentationFunctions"]).unwrap_or_default()
                );
                if pre.is_empty() {
                    n
                } else {
                    format!("{pre}-{n}")
                }
            } else {
                a(&[
                    "ActuatingSystemNumber",
                    "ProcessSignalGeneratingFunctionNumber",
                    "ActuatingFunctionNumber",
                    "SubTagName",
                ])
                .unwrap_or_default()
            }
        }
        Kind::Loop => a(&["InstrumentationLoopFunctionNumber"]).unwrap_or_default(),
        Kind::Signal => a(&["SignalConveyingFunctionNumber", "SubTagName"]).unwrap_or_default(),
        _ => a(&[
            "PipingComponentNumber",
            "SubTagName",
            "PipingComponentName",
            "NozzleNumber",
        ])
        .unwrap_or_default(),
    }
}

/// Stroke → (colour, width, dashed).
fn stroke(n: Node) -> ([u8; 3], f64, bool) {
    let Some(s) = prop(n, "Data", "Stroke").and_then(|d| d.children().find(|c| c.is_element()))
    else {
        return ([0, 0, 0], 0.25, false);
    };
    let color = prop(s, "Data", "Color")
        .and_then(|c| c.children().find(|c| c.is_element()))
        .map(color_of)
        .unwrap_or([0, 0, 0]);
    let width = num(s, "Width").unwrap_or(0.25);
    let dashed = prop(s, "Data", "DashStyle")
        .map(|d| data_value(d).0)
        .is_some_and(|v| v != "Solid");
    (color, width, dashed)
}

fn color_of(c: Node) -> [u8; 3] {
    let g = |k| num(c, k).unwrap_or(0.0).clamp(0.0, 255.0) as u8;
    let col = [g("R"), g("G"), g("B")];
    if col.iter().all(|&v| v > 225) {
        [90, 90, 90]
    } else {
        col
    }
}

#[derive(Clone, Copy)]
struct Xf {
    o: [f64; 2],
    rot: f64,
    sx: f64,
    sy: f64,
}

impl Xf {
    const ID: Xf = Xf {
        o: [0.0, 0.0],
        rot: 0.0,
        sx: 1.0,
        sy: 1.0,
    };
    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        let (s, c) = self.rot.to_radians().sin_cos();
        let (x, y) = (p[0] * self.sx, p[1] * self.sy);
        [self.o[0] + x * c - y * s, self.o[1] + x * s + y * c]
    }
}

/// Draw a Core/Diagram primitive object.
fn primitive(o: Node, xf: &Xf, owner: Option<&str>, out: &mut Vec<Shape>) {
    let ty = o.attribute("type").unwrap_or("");
    let (color, width, dashed) = stroke(o);
    let scale = (xf.sx.abs() + xf.sy.abs()) / 2.0;
    let fill = prop(o, "Data", "FillStyle")
        .map(|d| data_value(d).0)
        .is_some_and(|v| v == "Solid");
    let mk = |prim| Shape {
        prim,
        color,
        width: width * scale,
        dashed,
        owner: owner.map(str::to_string),
    };
    match ty {
        "Core/Diagram.PolyLine" | "Core/Diagram.Polygon" => {
            let pts: Vec<[f64; 2]> = prop(o, "Data", "Points")
                .map(points)
                .unwrap_or_default()
                .into_iter()
                .map(|p| xf.apply(p))
                .collect();
            if pts.len() >= 2 {
                out.push(mk(Prim::Path {
                    pts,
                    closed: ty.ends_with("Polygon"),
                    fill,
                }));
            }
        }
        "Core/Diagram.Ellipse" | "Core/Diagram.EllipseArc" | "Core/Diagram.Circle" => {
            let Some(c) = prop(o, "Data", "Center")
                .and_then(|d| d.children().find(|c| c.is_element()))
                .and_then(point)
            else {
                return;
            };
            let rx = num(o, "HorizontalSemiAxis")
                .or(num(o, "Radius"))
                .unwrap_or(1.0)
                * xf.sx.abs();
            let ry = num(o, "VerticalSemiAxis")
                .or(num(o, "Radius"))
                .unwrap_or(1.0)
                * xf.sy.abs();
            let rot = num(o, "Rotation").unwrap_or(0.0) + xf.rot;
            let c = xf.apply(c);
            if ty.ends_with("Arc") {
                let (mut a0, mut a1) = (
                    num(o, "StartAngle").unwrap_or(0.0),
                    num(o, "EndAngle").unwrap_or(360.0),
                );
                if xf.sx < 0.0 {
                    (a0, a1) = (180.0 - a1, 180.0 - a0);
                }
                out.push(mk(Prim::Arc {
                    c,
                    rx,
                    ry,
                    rot,
                    start: a0,
                    end: a1,
                }));
            } else {
                out.push(mk(Prim::Ellipse {
                    c,
                    rx,
                    ry,
                    rot,
                    fill,
                }));
            }
        }
        "Core/Diagram.Text" => {
            let s = prop(o, "Data", "Text")
                .map(|d| data_value(d).0)
                .unwrap_or_default();
            let Some(p) = prop(o, "Data", "Position")
                .and_then(|d| d.children().find(|c| c.is_element()))
                .and_then(point)
            else {
                return;
            };
            let align = prop(o, "Data", "Alignment")
                .map(|d| data_value(d).0)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let h = if align.starts_with("left") {
                -1
            } else if align.starts_with("right") {
                1
            } else {
                0
            };
            let v = if align.ends_with("top") {
                1
            } else if align.ends_with("bottom") {
                -1
            } else {
                0
            };
            let color = prop(o, "Data", "Color")
                .and_then(|c| c.children().find(|c| c.is_element()))
                .map(color_of)
                .unwrap_or([0, 0, 0]);
            out.push(Shape {
                prim: Prim::Text {
                    p: xf.apply(p),
                    s,
                    size: num(o, "Size").unwrap_or(2.5) * scale * 0.75,
                    angle: num(o, "Rotation").unwrap_or(0.0) + xf.rot,
                    h,
                    v,
                },
                color,
                width: 0.2,
                dashed: false,
                owner: owner.map(str::to_string),
            });
        }
        _ => {}
    }
}

pub fn parse(text: &str) -> Result<Model, FmtError> {
    let text = text.trim_start_matches('\u{feff}');
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .map_err(|e| FmtError::Parse(format!("XML: {e}")))?;
    let root = doc.root_element();
    let mut model = Model {
        format: "dexpi2".into(),
        schema_version: "2.0".into(),
        ..Default::default()
    };
    model.originating_system = root.attribute("name").unwrap_or("").to_string();
    let objects: HashMap<&str, Node> = root
        .descendants()
        .filter(|n| n.has_tag_name("Object"))
        .filter_map(|n| n.attribute("id").map(|id| (id, n)))
        .collect();
    // Items.
    for o in root.descendants().filter(|n| n.has_tag_name("Object")) {
        let Some(ty) = o.attribute("type") else {
            continue;
        };
        let Some(kind) = kind_of(ty) else { continue };
        let Some(id) = oid(o) else { continue };
        let mut it = Item::new(&id, kind, ty);
        it.class = split_type(ty).1.to_string();
        for d in o.children().filter(|c| c.has_tag_name("Data")) {
            let (value, units) = data_value(d);
            it.attrs.push(Attr {
                set: "data".into(),
                name: d.attribute("property").unwrap_or("").to_string(),
                value,
                units,
            });
        }
        let mut anc = o.ancestors().skip(1).filter(|a| a.has_tag_name("Object"));
        it.parent = anc
            .find(|a| a.attribute("type").and_then(kind_of).is_some())
            .and_then(oid);
        for a in o.ancestors().skip(1).filter(|a| a.has_tag_name("Object")) {
            match a.attribute("type").and_then(kind_of) {
                Some(Kind::Line) if it.line.is_none() => it.line = oid(a),
                Some(Kind::Segment) if it.segment.is_none() => it.segment = oid(a),
                _ => {}
            }
        }
        let line_tag = it
            .parent
            .as_ref()
            .and_then(|p| objects.get(p.as_str()))
            .and_then(|p| prop(*p, "Data", "LineNumber"))
            .map(|d| data_value(d).0);
        it.tag = tag_for(&it, line_tag.as_deref());
        model.items.push(it);
    }
    // Map piping nodes to their owning item.
    let mut node_owner: HashMap<String, String> = HashMap::new();
    for o in root.descendants().filter(|n| {
        n.has_tag_name("Object")
            && n.attribute("type")
                .is_some_and(|t| t.ends_with("Piping.PipingNode") || t.ends_with("ConnectionPoint"))
    }) {
        if let (Some(id), Some(owner)) = (
            o.attribute("id"),
            o.ancestors()
                .skip(1)
                .filter(|a| a.has_tag_name("Object"))
                .find(|a| a.attribute("type").and_then(kind_of).is_some()),
        ) {
            node_owner.insert(id.to_string(), oid(owner).unwrap_or_default());
        }
    }
    let resolve = |id: &str| {
        node_owner
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    };
    // Piping connections.
    for seg in root.descendants().filter(|n| {
        n.has_tag_name("Object") && n.attribute("type") == Some("Plant/Piping.PipingNetworkSegment")
    }) {
        let seg_id = oid(seg).unwrap_or_default();
        let line_tag = model
            .items
            .iter()
            .find(|i| i.id == seg_id)
            .and_then(|s| s.line.clone())
            .and_then(|l| model.items.iter().find(|i| i.id == l))
            .map(|l| l.label().to_string())
            .unwrap_or_default();
        let mut any = false;
        if let Some(conns) = prop(seg, "Components", "Connections") {
            for p in conns.children().filter(|c| c.has_tag_name("Object")) {
                let (s, t) = (refs(p, "SourceItem"), refs(p, "TargetItem"));
                if let (Some(s), Some(t)) = (s.first(), t.first()) {
                    model.edges.push(Edge {
                        from: resolve(s),
                        to: resolve(t),
                        kind: EdgeKind::Piping,
                        via: Some(seg_id.clone()),
                    });
                    any = true;
                }
            }
        }
        let (s, t) = (refs(seg, "SourceItem"), refs(seg, "TargetItem"));
        if !any {
            if let (Some(s), Some(t)) = (s.first(), t.first()) {
                model.edges.push(Edge {
                    from: resolve(s),
                    to: resolve(t),
                    kind: EdgeKind::Piping,
                    via: Some(seg_id.clone()),
                });
            }
        }
        for (end, v) in [("start", &s), ("end", &t)] {
            if v.is_empty() {
                model.dangling.push(Issue {
                    kind: "dangling_line_end".into(),
                    id: seg_id.clone(),
                    tag: line_tag.clone(),
                    detail: format!("segment {end} is not connected"),
                });
            }
        }
    }
    // Signals, loops, actuated valves.
    for o in root.descendants().filter(|n| n.has_tag_name("Object")) {
        let Some(ty) = o.attribute("type") else {
            continue;
        };
        match kind_of(ty) {
            Some(Kind::Signal) => {
                let id = oid(o).unwrap_or_default();
                let (s, t) = (refs(o, "Source"), refs(o, "Target"));
                // Sources/targets may point at connection-point helper objects; climb to the owning item.
                let up = |r: &String| -> String {
                    let mut cur = r.clone();
                    if let Some(n) = objects.get(r.as_str()) {
                        if n.attribute("type").and_then(kind_of).is_none() {
                            if let Some(a) = n
                                .ancestors()
                                .skip(1)
                                .filter(|a| a.has_tag_name("Object"))
                                .find(|a| a.attribute("type").and_then(kind_of).is_some())
                            {
                                cur = oid(a).unwrap_or_default();
                            }
                        }
                    }
                    resolve(&cur)
                };
                match (s.first(), t.first()) {
                    (Some(a), Some(b)) => model.edges.push(Edge {
                        from: up(a),
                        to: up(b),
                        kind: EdgeKind::Signal,
                        via: Some(id),
                    }),
                    _ => model.dangling.push(Issue {
                        kind: "dangling_signal".into(),
                        id: id.clone(),
                        tag: String::new(),
                        detail: "signal has an unconnected end".into(),
                    }),
                }
            }
            Some(Kind::Loop) => {
                let lp = oid(o).unwrap_or_default();
                for m in [
                    "ProcessInstrumentationFunctions",
                    "SignalConveyingFunctions",
                    "ActuatingSystems",
                    "Items",
                ]
                .iter()
                .flat_map(|p| refs(o, p))
                {
                    if let Some(it) = model.items.iter_mut().find(|i| i.id == m) {
                        if it.parent.is_none() {
                            it.parent = Some(lp.clone());
                        }
                    }
                }
            }
            _ => {}
        }
        for v in refs(o, "Valve") {
            if let Some(owner) = object_of(o)
                .and_then(|n| {
                    n.ancestors()
                        .filter(|a| a.has_tag_name("Object"))
                        .find(|a| a.attribute("type").and_then(kind_of).is_some())
                })
                .and_then(oid)
            {
                model.edges.push(Edge {
                    from: owner,
                    to: v,
                    kind: EdgeKind::Signal,
                    via: None,
                });
            }
        }
    }
    // Diagram graphics.
    let shapes_def: HashMap<&str, Node> = root
        .descendants()
        .filter(|n| n.has_tag_name("Object") && n.attribute("type") == Some("Core/Diagram.Shape"))
        .filter_map(|n| n.attribute("id").map(|id| (id, n)))
        .collect();
    let node_pos: HashMap<&str, [f64; 2]> = root
        .descendants()
        .filter(|n| {
            n.has_tag_name("Object")
                && n.attribute("type")
                    .is_some_and(|t| t.ends_with("NodePosition"))
        })
        .filter_map(|n| {
            Some((
                n.attribute("id")?,
                prop(n, "Data", "Position")?
                    .children()
                    .find(|c| c.is_element())
                    .and_then(point)?,
            ))
        })
        .collect();
    let mut item_pos: HashMap<String, [f64; 2]> = HashMap::new();
    for diagram in root
        .descendants()
        .filter(|n| n.has_tag_name("Object") && n.attribute("type") == Some("Core/Diagram.Diagram"))
    {
        model.drawings.push(Drawing {
            name: prop(diagram, "Data", "Name")
                .map(|d| data_value(d).0)
                .unwrap_or_else(|| "Diagram".into()),
            title: String::new(),
            kind: "PID".into(),
            size: None,
        });
        for o in diagram.descendants().filter(|n| n.has_tag_name("Object")) {
            let ty = o.attribute("type").unwrap_or("");
            if o.ancestors()
                .any(|a| a.attribute("type") == Some("Core/Diagram.ShapeCatalogue"))
            {
                continue;
            }
            // Owner: nearest Represents reference up the tree.
            let owner = o
                .ancestors()
                .filter(|a| a.has_tag_name("Object"))
                .find_map(|a| refs(a, "Represents").into_iter().next());
            let owner = owner.as_deref();
            match ty {
                "Core/Diagram.ShapeUsage" => {
                    let Some(p) = prop(o, "Data", "Position")
                        .and_then(|d| d.children().find(|c| c.is_element()))
                        .and_then(point)
                    else {
                        continue;
                    };
                    let mirrored = prop(o, "Data", "IsMirrored")
                        .map(|d| data_value(d).0)
                        .is_some_and(|v| v == "true");
                    let xf = Xf {
                        o: p,
                        rot: num(o, "Rotation").unwrap_or(0.0),
                        sx: num(o, "ScaleX").unwrap_or(1.0) * if mirrored { -1.0 } else { 1.0 },
                        sy: num(o, "ScaleY").unwrap_or(1.0),
                    };
                    if let Some(ow) = owner {
                        item_pos.entry(ow.to_string()).or_insert(p);
                    }
                    for sid in refs(o, "Shape") {
                        if let Some(def) = shapes_def.get(sid.as_str()) {
                            if let Some(prims) = prop(*def, "Components", "Primitives") {
                                for pr in prims.children().filter(|c| c.has_tag_name("Object")) {
                                    primitive(pr, &xf, owner, &mut model.graphics.shapes);
                                }
                            }
                        }
                    }
                }
                "Core/Diagram.ConnectorLine" => {
                    let mut pts = Vec::new();
                    pts.extend(
                        refs(o, "Source")
                            .first()
                            .and_then(|s| node_pos.get(s.as_str()))
                            .copied(),
                    );
                    pts.extend(
                        prop(o, "Data", "InnerPoints")
                            .map(points)
                            .unwrap_or_default(),
                    );
                    pts.extend(
                        refs(o, "Target")
                            .first()
                            .and_then(|s| node_pos.get(s.as_str()))
                            .copied(),
                    );
                    let (color, width, dashed) = stroke(o);
                    if pts.len() >= 2 {
                        model.graphics.shapes.push(Shape {
                            prim: Prim::Path {
                                pts,
                                closed: false,
                                fill: false,
                            },
                            color,
                            width,
                            dashed,
                            owner: owner.map(str::to_string),
                        });
                    }
                }
                "Core/Diagram.PolyLine"
                | "Core/Diagram.Polygon"
                | "Core/Diagram.Ellipse"
                | "Core/Diagram.EllipseArc"
                | "Core/Diagram.Circle"
                | "Core/Diagram.Text" => {
                    primitive(o, &Xf::ID, owner, &mut model.graphics.shapes);
                }
                _ => {}
            }
        }
    }
    for it in &mut model.items {
        if it.pos.is_none() {
            it.pos = item_pos.get(&it.id).copied();
        }
    }
    model.graphics.y_up = false;
    model.finish();
    Ok(model)
}
