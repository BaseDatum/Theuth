//! DEXPI 1.x / Proteus XML reader (what AVEVA, SmartPlant, COMOS and AutoCAD Plant 3D export).

use std::collections::HashMap;

use formats::FmtError;
use roxmltree::Node;

use crate::graphics::{Prim, Shape};
use crate::model::{Attr, Drawing, Edge, EdgeKind, Issue, Item, Kind, Model};

pub fn kind_of(element: &str) -> Option<Kind> {
    Some(match element {
        "Equipment" | "Component" => Kind::Equipment,
        "Nozzle" => Kind::Nozzle,
        "PipingNetworkSystem" => Kind::Line,
        "PipingNetworkSegment" => Kind::Segment,
        "PipingComponent"
        | "PipeConnectorSymbol"
        | "PipeOffPageConnector"
        | "PropertyBreak"
        | "PipeTee" => Kind::Component,
        "ProcessInstrument"
        | "ProcessInstrumentationFunction"
        | "ProcessSignalGeneratingFunction"
        | "InstrumentComponent"
        | "ActuatingFunction"
        | "ActuatingSystem"
        | "SensingLocation"
        | "ActuatingSystemComponent"
        | "InstrumentConnection" => Kind::Instrument,
        "InstrumentLoop" | "InstrumentationLoopFunction" => Kind::Loop,
        "InformationFlow"
        | "SignalLine"
        | "MeasuringLineFunction"
        | "SignalConveyingFunction"
        | "SignalLineFunction"
        | "SignalOffPageConnector" => Kind::Signal,
        _ => return None,
    })
}

const GEOMETRY: &[&str] = &[
    "Line",
    "PolyLine",
    "CenterLine",
    "Shape",
    "Circle",
    "Ellipse",
    "TrimmedCurve",
    "BsplineCurve",
    "Text",
];

fn f(n: Node, a: &str) -> f64 {
    n.attribute(a)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(name))
}

/// 2D affine frame: world = o + x*ux + y*uy.
#[derive(Clone, Copy)]
struct Frame {
    o: [f64; 2],
    ux: [f64; 2],
    uy: [f64; 2],
}

impl Frame {
    const ID: Frame = Frame {
        o: [0.0, 0.0],
        ux: [1.0, 0.0],
        uy: [0.0, 1.0],
    };
    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        [
            self.o[0] + p[0] * self.ux[0] + p[1] * self.uy[0],
            self.o[1] + p[0] * self.ux[1] + p[1] * self.uy[1],
        ]
    }
    fn scale(&self) -> f64 {
        (self.ux[0].hypot(self.ux[1]) + self.uy[0].hypot(self.uy[1])) / 2.0
    }
    fn rot_deg(&self) -> f64 {
        self.ux[1].atan2(self.ux[0]).to_degrees()
    }
    fn mirrored(&self) -> bool {
        self.ux[0] * self.uy[1] - self.ux[1] * self.uy[0] < 0.0
    }
    /// Frame of a `Position` (Location / Axis / Reference) with an optional `Scale`.
    fn of(pos: Option<Node>, scale: Option<Node>) -> Frame {
        let (mut o, mut r, mut z) = ([0.0, 0.0], [1.0, 0.0], 1.0);
        if let Some(p) = pos {
            if let Some(l) = child(p, "Location") {
                o = [f(l, "X"), f(l, "Y")];
            }
            if let Some(rf) = child(p, "Reference") {
                let (x, y) = (f(rf, "X"), f(rf, "Y"));
                let len = x.hypot(y);
                if len > 1e-9 {
                    r = [x / len, y / len];
                }
            }
            if let Some(ax) = child(p, "Axis") {
                if f(ax, "Z") < 0.0 {
                    z = -1.0;
                }
            }
        }
        let (sx, sy) = scale
            .map(|s| (f(s, "X"), f(s, "Y")))
            .filter(|(x, y)| *x != 0.0 && *y != 0.0)
            .unwrap_or((1.0, 1.0));
        Frame {
            o,
            ux: [r[0] * sx, r[1] * sx],
            uy: [-r[1] * z * sy, r[0] * z * sy],
        }
    }
    fn then(&self, outer: &Frame) -> Frame {
        let o = outer.apply(self.o);
        let ux = [
            self.ux[0] * outer.ux[0] + self.ux[1] * outer.uy[0],
            self.ux[0] * outer.ux[1] + self.ux[1] * outer.uy[1],
        ];
        let uy = [
            self.uy[0] * outer.ux[0] + self.uy[1] * outer.uy[0],
            self.uy[0] * outer.ux[1] + self.uy[1] * outer.uy[1],
        ];
        Frame { o, ux, uy }
    }
}

fn coords(n: Node) -> Vec<[f64; 2]> {
    n.children()
        .filter(|c| c.has_tag_name("Coordinate"))
        .map(|c| [f(c, "X"), f(c, "Y")])
        .collect()
}

fn style(n: Node) -> ([u8; 3], f64, bool) {
    let Some(p) = child(n, "Presentation") else {
        return ([0, 0, 0], 0.0, false);
    };
    let (r, g, b) = (f(p, "R"), f(p, "G"), f(p, "B"));
    let scale = if r <= 1.0 && g <= 1.0 && b <= 1.0 {
        255.0
    } else {
        1.0
    };
    let mut c = [
        (r * scale).clamp(0.0, 255.0) as u8,
        (g * scale).clamp(0.0, 255.0) as u8,
        (b * scale).clamp(0.0, 255.0) as u8,
    ];
    if c.iter().all(|&v| v > 225) {
        c = [90, 90, 90];
    }
    let w = f(p, "LineWeight");
    let lt = p.attribute("LineType").unwrap_or("").trim();
    let dashed = !(lt.is_empty()
        || lt == "0"
        || lt.eq_ignore_ascii_case("solid")
        || lt.eq_ignore_ascii_case("continuous")
        || lt.eq_ignore_ascii_case("bylayer"));
    // 0 = "default weight" (drawn at 1 px); real weights are in drawing units.
    (c, w.max(0.0), dashed)
}

fn justification(j: &str) -> (i8, i8) {
    let j = j.to_ascii_lowercase();
    let h = if j.starts_with("left") {
        -1
    } else if j.starts_with("right") {
        1
    } else {
        0
    };
    let v = if j.ends_with("top") {
        1
    } else if j.ends_with("bottom") || j.ends_with("baseline") {
        -1
    } else {
        0
    };
    (h, v)
}

/// Convert one geometry element to shapes in world coordinates.
fn geometry(n: Node, fr: &Frame, owner: Option<&str>, force_dash: bool, out: &mut Vec<Shape>) {
    let (color, width, dashed) = style(n);
    let width = width * fr.scale().max(0.2);
    let mk = |prim: Prim| Shape {
        prim,
        color,
        width,
        dashed: dashed || force_dash,
        owner: owner.map(str::to_string),
    };
    let filled = n
        .attribute("Filled")
        .is_some_and(|v| v.eq_ignore_ascii_case("solid"));
    match n.tag_name().name() {
        "Line" | "PolyLine" | "CenterLine" | "BsplineCurve" => {
            let pts: Vec<[f64; 2]> = coords(n).into_iter().map(|p| fr.apply(p)).collect();
            if pts.len() >= 2 {
                out.push(mk(Prim::Path {
                    pts,
                    closed: false,
                    fill: false,
                }));
            }
        }
        "Shape" => {
            let pts: Vec<[f64; 2]> = coords(n).into_iter().map(|p| fr.apply(p)).collect();
            if pts.len() >= 2 {
                out.push(mk(Prim::Path {
                    pts,
                    closed: true,
                    fill: filled,
                }));
            }
        }
        "Circle" | "Ellipse" => {
            let local = Frame::of(child(n, "Position"), None);
            let c = fr.apply(local.o);
            let (rx, ry) = if n.has_tag_name("Circle") {
                (f(n, "Radius"), f(n, "Radius"))
            } else {
                (f(n, "PrimaryAxis"), f(n, "SecondaryAxis"))
            };
            let s = fr.scale();
            out.push(mk(Prim::Ellipse {
                c,
                rx: rx * s,
                ry: ry * s,
                rot: local.rot_deg() + fr.rot_deg(),
                fill: filled,
            }));
        }
        "TrimmedCurve" => {
            let Some(base) = n
                .children()
                .find(|c| c.has_tag_name("Circle") || c.has_tag_name("Ellipse"))
            else {
                return;
            };
            let local = Frame::of(child(base, "Position"), None);
            let c = fr.apply(local.o);
            let (rx, ry) = if base.has_tag_name("Circle") {
                (f(base, "Radius"), f(base, "Radius"))
            } else {
                (f(base, "PrimaryAxis"), f(base, "SecondaryAxis"))
            };
            let s = fr.scale();
            let (mut a0, mut a1) = (f(n, "StartAngle"), f(n, "EndAngle"));
            let mut rot = local.rot_deg();
            if fr.mirrored() {
                (a0, a1) = (-a1, -a0);
                rot = -rot;
            }
            out.push(mk(Prim::Arc {
                c,
                rx: rx * s,
                ry: ry * s,
                rot: rot + fr.rot_deg(),
                start: a0,
                end: a1,
            }));
        }
        "Text" => {
            let s = n.attribute("String").unwrap_or("").to_string();
            if s.trim().is_empty() {
                return;
            }
            let p = child(n, "Position")
                .and_then(|p| child(p, "Location"))
                .map(|l| [f(l, "X"), f(l, "Y")])
                .unwrap_or([0.0, 0.0]);
            let (h, v) = justification(n.attribute("Justification").unwrap_or("CenterCenter"));
            let owner = n.attribute("ItemID").or(owner);
            out.push(Shape {
                prim: Prim::Text {
                    p: fr.apply(p),
                    s,
                    size: f(n, "Height").max(0.0) * fr.scale(),
                    angle: f(n, "TextAngle") + fr.rot_deg(),
                    h,
                    v,
                },
                color,
                width,
                dashed: false,
                owner: owner.map(str::to_string),
            });
        }
        _ => {}
    }
}

fn attrs_of(n: Node) -> Vec<Attr> {
    let mut out = Vec::new();
    for a in n.attributes() {
        if matches!(a.name(), "ID" | "ComponentClassURI") {
            continue;
        }
        out.push(Attr {
            set: "xml".into(),
            name: a.name().to_string(),
            value: a.value().to_string(),
            units: String::new(),
        });
    }
    for ga in n.children().filter(|c| c.has_tag_name("GenericAttributes")) {
        let set = ga.attribute("Set").unwrap_or("").to_string();
        for a in ga.children().filter(|c| c.has_tag_name("GenericAttribute")) {
            out.push(Attr {
                set: set.clone(),
                name: a.attribute("Name").unwrap_or("").to_string(),
                value: a.attribute("Value").unwrap_or("").to_string(),
                units: a.attribute("Units").unwrap_or("").to_string(),
            });
        }
    }
    out
}

fn derive_tag(n: Node, item: &Item) -> String {
    if let Some(t) = n.attribute("TagName").filter(|t| !t.trim().is_empty()) {
        return t.to_string();
    }
    let ga = |names: &[&str]| {
        item.attrs
            .iter()
            .filter(|a| a.set != "xml")
            .find(|a| {
                names.iter().any(|n| a.name.eq_ignore_ascii_case(n)) && !a.value.trim().is_empty()
            })
            .map(|a| a.value.clone())
    };
    if item.kind == Kind::Instrument {
        let num = ga(&[
            "ProcessInstrumentationFunctionNumberAssignmentClass",
            "ProcessInstrumentationFunctionNumber",
        ]);
        if let Some(num) = num {
            let cat = ga(&[
                "ProcessInstrumentationFunctionCategoryAssignmentClass",
                "ProcessInstrumentationFunctionCategory",
            ])
            .unwrap_or_default();
            let fun = ga(&[
                "ProcessInstrumentationFunctionsAssignmentClass",
                "ProcessInstrumentationFunctions",
            ])
            .unwrap_or_default()
            .replace(' ', "");
            let pre = format!("{cat}{fun}");
            return if pre.is_empty() {
                num
            } else {
                format!("{pre}-{num}")
            };
        }
    }
    if item.kind == Kind::Loop {
        if let Some(t) = ga(&[
            "InstrumentationLoopFunctionNumberAssignmentClass",
            "InstrumentationLoopFunctionNumber",
        ]) {
            return t;
        }
    }
    if item.kind == Kind::Line {
        if let Some(t) = ga(&["LineNumberAssignmentClass", "LineNumber"]) {
            return t;
        }
    }
    if item.kind == Kind::Equipment || item.kind == Kind::Nozzle {
        if let (Some(p), Some(s)) = (
            ga(&["TagNamePrefixAssignmentClass"]),
            ga(&["TagNameSequenceNumberAssignmentClass"]),
        ) {
            let suf = ga(&["TagNameSuffixAssignmentClass"]).unwrap_or_default();
            return format!("{p}{s}{suf}");
        }
    }
    ga(&[
        "TagName",
        "ItemTag",
        "Tag",
        "PipingComponentNumberAssignmentClass",
        "SubTagName",
    ])
    .unwrap_or_default()
}

struct Walk<'a, 'i> {
    model: Model,
    catalogue: HashMap<&'a str, Node<'a, 'i>>,
    node_owner: HashMap<String, String>,
    /// (owner item id, FromID, ToID)
    connections: Vec<(String, Option<String>, Option<String>)>,
    /// (owner id, association type, ItemID)
    associations: Vec<(String, String, String)>,
    /// segment id → ordered child item ids
    seg_items: HashMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
struct Scope {
    parent: Option<String>,
    line: Option<String>,
    segment: Option<String>,
    signal: bool,
}

impl<'a, 'i> Walk<'a, 'i> {
    fn walk(&mut self, n: Node<'a, 'i>, sc: &Scope) {
        let name = n.tag_name().name();
        match name {
            "ShapeCatalogue" | "PlantInformation" | "Presentation" | "Extent"
            | "GenericAttributes" | "PersistentID" | "Position" | "Scale" => return,
            "Connection" => {
                if let Some(p) = &sc.parent {
                    self.connections.push((
                        p.clone(),
                        n.attribute("FromID").map(str::to_string),
                        n.attribute("ToID").map(str::to_string),
                    ));
                }
                return;
            }
            "Association" => {
                if let (Some(p), Some(t), Some(id)) =
                    (&sc.parent, n.attribute("Type"), n.attribute("ItemID"))
                {
                    self.associations
                        .push((p.clone(), t.to_string(), id.to_string()));
                }
                return;
            }
            "ConnectionPoints" => {
                if let Some(p) = &sc.parent {
                    for node in n.children().filter(|c| c.has_tag_name("Node")) {
                        if let Some(id) = node.attribute("ID") {
                            self.node_owner.insert(id.to_string(), p.clone());
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        if GEOMETRY.contains(&name) {
            geometry(
                n,
                &Frame::ID,
                sc.parent.as_deref(),
                sc.signal,
                &mut self.model.graphics.shapes,
            );
            return;
        }
        let mut scope = sc.clone();
        if let (Some(kind), Some(id)) = (kind_of(name), n.attribute("ID")) {
            let mut it = Item::new(id, kind, name);
            it.class = n.attribute("ComponentClass").unwrap_or("").to_string();
            it.name = n.attribute("ComponentName").unwrap_or("").to_string();
            it.parent = sc.parent.clone();
            it.line = if kind == Kind::Line {
                None
            } else {
                sc.line.clone()
            };
            it.segment = if kind == Kind::Segment {
                None
            } else {
                sc.segment.clone()
            };
            it.pos = child(n, "Position")
                .and_then(|p| child(p, "Location"))
                .map(|l| [f(l, "X"), f(l, "Y")]);
            it.attrs = attrs_of(n);
            it.tag = derive_tag(n, &it);
            if let Some(seg) = &sc.segment {
                if matches!(kind, Kind::Component | Kind::Instrument)
                    && sc.parent.as_deref() == Some(seg.as_str())
                {
                    self.seg_items
                        .entry(seg.clone())
                        .or_default()
                        .push(id.to_string());
                }
            }
            // Catalogue symbol when the instance carries no geometry of its own.
            let own_geom = n
                .children()
                .any(|c| GEOMETRY.contains(&c.tag_name().name()) && !c.has_tag_name("Text"));
            if !own_geom {
                if let Some(cat) = n
                    .attribute("ComponentName")
                    .and_then(|c| self.catalogue.get(c))
                    .copied()
                {
                    let inst = Frame::of(child(n, "Position"), child(n, "Scale"));
                    let cat_origin = Frame::of(child(cat, "Position"), None).o;
                    let fr = Frame {
                        o: [-cat_origin[0], -cat_origin[1]],
                        ux: [1.0, 0.0],
                        uy: [0.0, 1.0],
                    }
                    .then(&inst);
                    for g in cat
                        .children()
                        .filter(|c| GEOMETRY.contains(&c.tag_name().name()))
                    {
                        geometry(
                            g,
                            &fr,
                            Some(id),
                            kind == Kind::Signal,
                            &mut self.model.graphics.shapes,
                        );
                    }
                }
            }
            scope.parent = Some(id.to_string());
            match kind {
                Kind::Line => scope.line = Some(id.to_string()),
                Kind::Segment => scope.segment = Some(id.to_string()),
                Kind::Signal => scope.signal = true,
                _ => {}
            }
            self.model.items.push(it);
        }
        for c in n.children().filter(|c| c.is_element()) {
            self.walk(c, &scope);
        }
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
    if !root.has_tag_name("PlantModel") {
        return Err(FmtError::Parse(format!(
            "expected <PlantModel> root, found <{}>",
            root.tag_name().name()
        )));
    }
    let mut model = Model {
        format: "proteus".into(),
        ..Default::default()
    };
    if let Some(pi) = child(root, "PlantInformation") {
        model.schema_version = pi.attribute("SchemaVersion").unwrap_or("").to_string();
        model.originating_system = pi.attribute("OriginatingSystem").unwrap_or("").to_string();
        model.units = child(pi, "UnitsOfMeasure")
            .and_then(|u| u.attribute("Distance"))
            .or(pi.attribute("Units"))
            .unwrap_or("")
            .to_string();
    }
    let extent = |n: Node| -> Option<([f64; 2], [f64; 2])> {
        let e = child(n, "Extent")?;
        let (a, b) = (child(e, "Min")?, child(e, "Max")?);
        let (lo, hi) = ([f(a, "X"), f(a, "Y")], [f(b, "X"), f(b, "Y")]);
        (hi[0] - lo[0] > 1e-6 && hi[1] - lo[1] > 1e-6).then_some((lo, hi))
    };
    for d in root.children().filter(|c| c.has_tag_name("Drawing")) {
        let ext = extent(d).or_else(|| extent(root));
        model.drawings.push(Drawing {
            name: d.attribute("Name").unwrap_or("").to_string(),
            title: d.attribute("Title").unwrap_or("").to_string(),
            kind: d.attribute("Type").unwrap_or("").to_string(),
            size: ext.map(|(lo, hi)| [hi[0] - lo[0], hi[1] - lo[1]]),
        });
        if model.graphics.page.is_none() {
            model.graphics.page = ext;
        }
    }
    if model.graphics.page.is_none() {
        model.graphics.page = extent(root);
    }
    model.graphics.y_up = true;
    let mut catalogue = HashMap::new();
    for sc in root.children().filter(|c| c.has_tag_name("ShapeCatalogue")) {
        for e in sc.descendants().filter(|c| c.is_element()) {
            if let Some(cn) = e.attribute("ComponentName") {
                catalogue.entry(cn).or_insert(e);
            }
        }
    }
    let mut w = Walk {
        model,
        catalogue,
        node_owner: HashMap::new(),
        connections: Vec::new(),
        associations: Vec::new(),
        seg_items: HashMap::new(),
    };
    for c in root.children().filter(|c| c.is_element()) {
        w.walk(c, &Scope::default());
    }
    let Walk {
        mut model,
        node_owner,
        connections,
        associations,
        seg_items,
        ..
    } = w;
    let resolve = |id: &str| {
        node_owner
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    };
    let kinds: HashMap<String, Kind> = model.items.iter().map(|i| (i.id.clone(), i.kind)).collect();
    let tag_of = |id: &str, model: &Model| {
        model
            .items
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.label().to_string())
            .unwrap_or_default()
    };
    let mut connected_segments = std::collections::HashSet::new();
    for (owner, from, to) in &connections {
        let from = from.as_deref().filter(|s| !s.is_empty()).map(resolve);
        let to = to.as_deref().filter(|s| !s.is_empty()).map(resolve);
        match kinds.get(owner) {
            Some(Kind::Segment) => {
                connected_segments.insert(owner.clone());
                let mut seq: Vec<String> = Vec::new();
                seq.extend(from.clone());
                seq.extend(seg_items.get(owner).cloned().unwrap_or_default());
                seq.extend(to.clone());
                for p in seq.windows(2) {
                    model.edges.push(Edge {
                        from: p[0].clone(),
                        to: p[1].clone(),
                        kind: EdgeKind::Piping,
                        via: Some(owner.clone()),
                    });
                }
                let line_tag = model
                    .items
                    .iter()
                    .find(|i| &i.id == owner)
                    .and_then(|s| s.line.clone())
                    .map(|l| tag_of(&l, &model))
                    .unwrap_or_default();
                for (end, v) in [("start", &from), ("end", &to)] {
                    if v.is_none() {
                        model.dangling.push(Issue {
                            kind: "dangling_line_end".into(),
                            id: owner.clone(),
                            tag: line_tag.clone(),
                            detail: format!("segment {end} is not connected"),
                        });
                    }
                }
            }
            Some(Kind::Signal) => {
                if let (Some(a), Some(b)) = (&from, &to) {
                    model.edges.push(Edge {
                        from: a.clone(),
                        to: b.clone(),
                        kind: EdgeKind::Signal,
                        via: Some(owner.clone()),
                    });
                } else {
                    model.dangling.push(Issue {
                        kind: "dangling_signal".into(),
                        id: owner.clone(),
                        tag: tag_of(owner, &model),
                        detail: "signal line has an unconnected end".into(),
                    });
                }
            }
            _ => {}
        }
    }
    // Segments with items but no Connection element still chain their items.
    for (seg, items) in &seg_items {
        if !connected_segments.contains(seg) {
            for p in items.windows(2) {
                model.edges.push(Edge {
                    from: p[0].clone(),
                    to: p[1].clone(),
                    kind: EdgeKind::Piping,
                    via: Some(seg.clone()),
                });
            }
        }
    }
    // Logical start/end associations on signal functions, loop membership.
    let mut starts: HashMap<String, String> = HashMap::new();
    let mut ends: HashMap<String, String> = HashMap::new();
    let mut loop_of: Vec<(String, String)> = Vec::new();
    for (owner, ty, item) in &associations {
        let item = resolve(item);
        match ty.as_str() {
            "has logical start" => {
                starts.insert(owner.clone(), item);
            }
            "has logical end" => {
                ends.insert(owner.clone(), item);
            }
            "is a collection including" if kinds.get(owner) == Some(&Kind::Loop) => {
                loop_of.push((item, owner.clone()))
            }
            "is a part of" if kinds.get(&item) == Some(&Kind::Loop) => {
                loop_of.push((owner.clone(), item))
            }
            _ => {}
        }
    }
    for (sig, a) in &starts {
        if let Some(b) = ends.get(sig) {
            if kinds.get(sig) == Some(&Kind::Signal) {
                model.edges.push(Edge {
                    from: a.clone(),
                    to: b.clone(),
                    kind: EdgeKind::Signal,
                    via: Some(sig.clone()),
                });
            }
        }
    }
    for (member, lp) in loop_of {
        if let Some(it) = model.items.iter_mut().find(|i| i.id == member) {
            if it.parent.is_none() {
                it.parent = Some(lp);
            }
        }
    }
    // Comos-style instrument tags carry only the function letters ("LT"); qualify them with the loop number.
    let loop_tags: HashMap<String, String> = model
        .items
        .iter()
        .filter(|i| i.kind == Kind::Loop && !i.tag.is_empty())
        .map(|i| (i.id.clone(), i.tag.clone()))
        .collect();
    for it in model.items.iter_mut().filter(|i| {
        i.kind == Kind::Instrument
            && !i.tag.is_empty()
            && !i.tag.chars().any(|c| c.is_ascii_digit())
    }) {
        if let Some(lt) = it.parent.as_ref().and_then(|p| loop_tags.get(p)) {
            it.tag = format!("{}-{lt}", it.tag);
        }
    }
    model.finish();
    Ok(model)
}
