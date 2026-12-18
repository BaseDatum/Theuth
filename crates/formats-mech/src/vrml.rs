//! VRML97 / X3D classic encoding (`.wrl`, `.wrz`, `.x3dv`, `.x3dvz`), VRML 1.0, and X3D XML (`.x3d`, `.x3dz`).
//!
//! Both encodings parse into one node arena (type, DEF name, fields), so one walker handles the geometry
//! subset: grouping nodes (Transform, Group, Switch, LOD, Anchor, Billboard, Collision, CAD*), Shape with
//! Appearance/Material colour, IndexedFaceSet, IndexedTriangleSet, TriangleSet, IndexedTriangleFanSet,
//! IndexedTriangleStripSet and the Box/Sphere/Cylinder/Cone primitives. PROTO bodies, scripts, routes,
//! Inline URLs (never fetched), sensors and interpolators are ignored and counted. VRML is Y-up in metres.

use std::collections::HashMap;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::import::{
    IDENTITY, Mat4, Up, apply, det3, fan, mul, num, read_maybe_gz, rotate, scale, text_head,
    translate,
};
use crate::model::{Part, Scene};

// ---------------- sniffing ----------------

pub fn sniff_classic(_path: &Path, head: &[u8]) -> u8 {
    let h = text_head(head);
    let h = h.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&h);
    if h.starts_with(b"#VRML V2.0") || h.starts_with(b"#X3D V3") || h.starts_with(b"#X3D V4") {
        100
    } else if h.starts_with(b"#VRML V1.0") {
        90
    } else {
        0
    }
}

pub fn sniff_xml(_path: &Path, head: &[u8]) -> u8 {
    let h = text_head(head);
    let t = String::from_utf8_lossy(&h[..h.len().min(4096)]);
    let s = t.trim_start_matches('\u{feff}').trim_start();
    if (s.starts_with("<?xml") || s.starts_with("<!DOCTYPE") || s.starts_with("<X3D"))
        && t.contains("<X3D")
    {
        95
    } else {
        0
    }
}

// ---------------- node arena ----------------

#[derive(Debug, Clone)]
enum Val {
    /// Numbers (classic encoding); TRUE/FALSE become 1/0.
    Nums(Vec<f64>),
    /// Unparsed attribute text (XML encoding), parsed on demand.
    Text(String),
    Strs(Vec<String>),
    Nodes(Vec<usize>),
}

#[derive(Debug, Default)]
struct Node {
    ty: String,
    def: Option<String>,
    fields: Vec<(String, Val)>,
}

#[derive(Default)]
struct Arena {
    nodes: Vec<Node>,
    defs: HashMap<String, usize>,
    /// Ignored top-level constructs (PROTO, ROUTE, Script, ...) by name.
    skipped: HashMap<String, usize>,
    roots: Vec<usize>,
}

/// Arena cap: files declaring more nodes than this are refused.
const MAX_NODES: usize = 5_000_000;
const MAX_DEPTH: usize = 256;

impl Arena {
    fn push(&mut self, n: Node) -> Result<usize, FmtError> {
        if self.nodes.len() >= MAX_NODES {
            return Err(FmtError::TooLarge(format!("more than {MAX_NODES} nodes")));
        }
        if let Some(d) = &n.def {
            self.defs.insert(d.clone(), self.nodes.len());
        }
        self.nodes.push(n);
        Ok(self.nodes.len() - 1)
    }

    fn field(&self, n: usize, name: &str) -> Option<&Val> {
        self.nodes[n]
            .fields
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }

    fn nums(&self, n: usize, name: &str) -> Option<Vec<f64>> {
        match self.field(n, name)? {
            Val::Nums(v) => Some(v.clone()),
            Val::Text(t) => Some(
                t.split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| match s {
                        "true" | "TRUE" => Some(1.0),
                        "false" | "FALSE" => Some(0.0),
                        _ => num(s),
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    fn vec<const N: usize>(&self, n: usize, name: &str) -> Option<[f64; N]> {
        let v = self.nums(n, name)?;
        (v.len() >= N).then(|| std::array::from_fn(|i| v[i]))
    }

    fn scalar(&self, n: usize, name: &str, default: f64) -> f64 {
        self.nums(n, name)
            .and_then(|v| v.first().copied())
            .unwrap_or(default)
    }

    fn flag(&self, n: usize, name: &str, default: bool) -> bool {
        self.nums(n, name)
            .and_then(|v| v.first().copied())
            .map(|v| v != 0.0)
            .unwrap_or(default)
    }

    fn kids(&self, n: usize, name: &str) -> Vec<usize> {
        match self.field(n, name) {
            Some(Val::Nodes(v)) => v.clone(),
            _ => Vec::new(),
        }
    }

    fn kid(&self, n: usize, name: &str) -> Option<usize> {
        self.kids(n, name).into_iter().next()
    }
}

// ---------------- classic tokenizer + parser ----------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    LBrack,
    RBrack,
    Str(String),
    Word(String),
}

fn tokenize(src: &str, ctx: &Ctx) -> Result<Vec<Tok>, FmtError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if out.len().is_multiple_of(1_000_000) {
            ctx.check_deadline()?;
        }
        let c = b[i];
        match c {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => {
                out.push(Tok::Open);
                i += 1;
            }
            b'}' => {
                out.push(Tok::Close);
                i += 1;
            }
            b'[' => {
                out.push(Tok::LBrack);
                i += 1;
            }
            b']' => {
                out.push(Tok::RBrack);
                i += 1;
            }
            b'"' => {
                let mut s = Vec::new();
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 1;
                    }
                    s.push(b[i]);
                    i += 1;
                }
                i += 1;
                out.push(Tok::Str(String::from_utf8_lossy(&s).into_owned()));
            }
            _ if c.is_ascii_whitespace() || c == b',' => i += 1,
            _ => {
                let start = i;
                while i < b.len()
                    && !b[i].is_ascii_whitespace()
                    && !matches!(b[i], b'{' | b'}' | b'[' | b']' | b'"' | b'#' | b',')
                {
                    i += 1;
                }
                out.push(Tok::Word(src[start..i].to_string()));
            }
        }
    }
    Ok(out)
}

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
    a: Arena,
    ctx: &'a Ctx,
}

fn is_node_type(w: &str) -> bool {
    w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && !matches!(w, "TRUE" | "FALSE" | "NULL")
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn peek2(&self) -> Option<&Tok> {
        self.t.get(self.i + 1)
    }
    fn word(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Word(w)) => Some(w),
            _ => None,
        }
    }

    /// Skip one balanced `{...}` or `[...]` group, or one token.
    fn skip_group(&mut self) {
        let mut depth = 0i64;
        loop {
            let Some(t) = self.peek() else { return };
            match t {
                Tok::Open | Tok::LBrack => depth += 1,
                Tok::Close | Tok::RBrack => depth -= 1,
                _ => {}
            }
            self.i += 1;
            if depth <= 0 {
                return;
            }
        }
    }

    fn skip_note(&mut self, what: &str) {
        *self.a.skipped.entry(what.to_string()).or_default() += 1;
    }

    /// Top-level statements until the end (or a closing brace at `depth` > 0).
    fn statements(&mut self, depth: usize) -> Result<Vec<usize>, FmtError> {
        let mut out = Vec::new();
        while let Some(t) = self.peek().cloned() {
            self.ctx.check_deadline()?;
            match t {
                Tok::Close | Tok::RBrack if depth > 0 => return Ok(out),
                Tok::Word(w) => match w.as_str() {
                    "PROTO" => {
                        // PROTO name [ interface ] { body }
                        self.i += 2;
                        self.skip_group();
                        self.skip_group();
                        self.skip_note("PROTO");
                    }
                    "EXTERNPROTO" => {
                        self.i += 2;
                        self.skip_group();
                        if matches!(self.peek(), Some(Tok::LBrack)) {
                            self.skip_group();
                        } else {
                            self.i += 1;
                        }
                        self.skip_note("EXTERNPROTO");
                    }
                    "ROUTE" => {
                        // ROUTE a.b TO c.d
                        self.i += 4;
                        self.skip_note("ROUTE");
                    }
                    "PROFILE" | "IMPORT" | "EXPORT" => {
                        self.i += 2;
                        if matches!(self.word(), Some("AS")) {
                            self.i += 2;
                        }
                    }
                    "COMPONENT" => self.i += 2,
                    "META" => self.i += 3,
                    "UNIT" => self.i += 4,
                    _ => {
                        let before = self.i;
                        match self.node(0)? {
                            Some(n) => out.push(n),
                            None if self.i == before => self.i += 1,
                            None => {}
                        }
                    }
                },
                _ => self.i += 1,
            }
        }
        Ok(out)
    }

    /// `[DEF name] Type { fields }` | `USE name` | `NULL`; `None` when the tokens are not a node.
    fn node(&mut self, depth: usize) -> Result<Option<usize>, FmtError> {
        if depth > MAX_DEPTH {
            return Err(FmtError::Parse(format!(
                "node nesting deeper than {MAX_DEPTH}"
            )));
        }
        let mut def = None;
        match self.word() {
            Some("USE") => {
                self.i += 1;
                let name = self.word().unwrap_or("").to_string();
                self.i += 1;
                return Ok(self.a.defs.get(&name).copied());
            }
            Some("NULL") => {
                self.i += 1;
                return Ok(None);
            }
            Some("DEF") => {
                self.i += 1;
                def = self.word().map(str::to_string);
                self.i += 1;
            }
            _ => {}
        }
        let Some(ty) = self.word().map(str::to_string) else {
            return Ok(None);
        };
        if self.peek2() != Some(&Tok::Open) {
            return Ok(None);
        }
        self.i += 2;
        if matches!(ty.as_str(), "Script" | "ProtoInstance") {
            // Skip the body: back up to the brace and skip it whole.
            self.i -= 1;
            self.skip_group();
            self.skip_note(&ty);
            return Ok(None);
        }
        let mut node = Node {
            ty,
            def: def.clone(),
            fields: Vec::new(),
        };
        // Register DEF before the body so self-references (rare) resolve to the node being built.
        let idx = self.a.push(Node {
            ty: node.ty.clone(),
            def,
            fields: Vec::new(),
        })?;
        loop {
            match self.peek().cloned() {
                None => break,
                Some(Tok::Close) => {
                    self.i += 1;
                    break;
                }
                Some(Tok::Word(f)) => {
                    self.i += 1;
                    // VRML 1.0 nests nodes directly in a Separator body: treat them as `children`.
                    if is_node_type(&f) && self.peek() == Some(&Tok::Open)
                        || f == "DEF"
                        || f == "USE"
                    {
                        self.i -= 1;
                        let before = self.i;
                        if let Some(k) = self.node(depth + 1)? {
                            push_child(&mut node.fields, "children", k);
                        } else if self.i == before {
                            self.i += 1;
                        }
                        continue;
                    }
                    if matches!(
                        f.as_str(),
                        "eventIn"
                            | "eventOut"
                            | "field"
                            | "exposedField"
                            | "inputOnly"
                            | "outputOnly"
                            | "initializeOnly"
                            | "inputOutput"
                    ) {
                        // Script/PROTO interface declarations outside skipped bodies: type name [value]
                        self.i += 2;
                        continue;
                    }
                    if matches!(self.word(), Some("IS")) {
                        self.i += 2;
                        continue;
                    }
                    let v = self.value(depth)?;
                    node.fields.push((f, v));
                }
                Some(_) => self.skip_group(),
            }
        }
        node.def = self.a.nodes[idx].def.take();
        self.a.nodes[idx] = node;
        Ok(Some(idx))
    }

    fn value(&mut self, depth: usize) -> Result<Val, FmtError> {
        match self.peek().cloned() {
            Some(Tok::LBrack) => {
                self.i += 1;
                let mut nums = Vec::new();
                let mut strs = Vec::new();
                let mut nodes = Vec::new();
                loop {
                    match self.peek().cloned() {
                        None => break,
                        Some(Tok::RBrack) => {
                            self.i += 1;
                            break;
                        }
                        Some(Tok::Str(s)) => {
                            strs.push(s);
                            self.i += 1;
                        }
                        Some(Tok::Word(w)) => {
                            if let Some(v) = word_num(&w) {
                                nums.push(v);
                                self.i += 1;
                            } else {
                                let before = self.i;
                                if let Some(n) = self.node(depth + 1)? {
                                    nodes.push(n);
                                } else if self.i == before {
                                    self.i += 1;
                                }
                            }
                            if nums.len() % 1_000_000 == 999_999 {
                                self.ctx.check_deadline()?;
                            }
                        }
                        Some(_) => self.skip_group(),
                    }
                }
                Ok(if !nodes.is_empty() {
                    Val::Nodes(nodes)
                } else if !strs.is_empty() {
                    Val::Strs(strs)
                } else {
                    Val::Nums(nums)
                })
            }
            Some(Tok::Str(s)) => {
                self.i += 1;
                Ok(Val::Strs(vec![s]))
            }
            Some(Tok::Word(w)) if word_num(&w).is_some() => {
                let mut nums = Vec::new();
                while let Some(v) = self.word().and_then(word_num) {
                    nums.push(v);
                    self.i += 1;
                }
                Ok(Val::Nums(nums))
            }
            Some(Tok::Word(_)) => Ok(match self.node(depth + 1)? {
                Some(n) => Val::Nodes(vec![n]),
                None => Val::Nodes(Vec::new()),
            }),
            _ => {
                self.skip_group();
                Ok(Val::Nums(Vec::new()))
            }
        }
    }
}

fn push_child(fields: &mut Vec<(String, Val)>, name: &str, k: usize) {
    if let Some((_, Val::Nodes(v))) = fields.iter_mut().find(|(n, _)| n == name) {
        v.push(k);
    } else {
        fields.push((name.to_string(), Val::Nodes(vec![k])));
    }
}

fn word_num(w: &str) -> Option<f64> {
    match w {
        "TRUE" => Some(1.0),
        "FALSE" => Some(0.0),
        _ if w.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) => num(w)
            .or_else(|| {
                w.strip_prefix("0x")
                    .and_then(|h| i64::from_str_radix(h, 16).ok())
                    .map(|v| v as f64)
            }),
        _ => None,
    }
}

// ---------------- X3D XML → arena ----------------

/// The field an XML child fills when it has no `containerField`.
fn default_container(ty: &str) -> &'static str {
    match ty {
        "Appearance" => "appearance",
        "Material" | "PhysicalMaterial" | "UnlitMaterial" | "TwoSidedMaterial" => "material",
        "Coordinate" | "CoordinateDouble" => "coord",
        "Color" | "ColorRGBA" => "color",
        "Normal" => "normal",
        "TextureCoordinate" => "texCoord",
        "ImageTexture" | "PixelTexture" | "MovieTexture" => "texture",
        "IndexedFaceSet"
        | "IndexedTriangleSet"
        | "TriangleSet"
        | "IndexedTriangleFanSet"
        | "IndexedTriangleStripSet"
        | "TriangleFanSet"
        | "TriangleStripSet"
        | "Box"
        | "Sphere"
        | "Cylinder"
        | "Cone"
        | "ElevationGrid"
        | "Extrusion"
        | "IndexedLineSet"
        | "LineSet"
        | "PointSet"
        | "Text" => "geometry",
        _ => "children",
    }
}

fn xml_node(
    a: &mut Arena,
    e: roxmltree::Node,
    depth: usize,
    ctx: &Ctx,
) -> Result<Option<usize>, FmtError> {
    if depth > MAX_DEPTH {
        return Err(FmtError::Parse(format!(
            "element nesting deeper than {MAX_DEPTH}"
        )));
    }
    let ty = e.tag_name().name();
    if let Some(u) = e.attribute("USE") {
        return Ok(a.defs.get(u).copied());
    }
    match ty {
        "Script" | "ProtoDeclare" | "ExternProtoDeclare" | "ProtoInstance" | "ROUTE" | "IMPORT"
        | "EXPORT" => {
            *a.skipped.entry(ty.to_string()).or_default() += 1;
            return Ok(None);
        }
        _ => {}
    }
    let def = e.attribute("DEF").map(str::to_string);
    let idx = a.push(Node {
        ty: ty.to_string(),
        def: def.clone(),
        fields: Vec::new(),
    })?;
    let mut fields: Vec<(String, Val)> = e
        .attributes()
        .filter(|at| !matches!(at.name(), "DEF" | "USE" | "containerField"))
        .map(|at| (at.name().to_string(), Val::Text(at.value().to_string())))
        .collect();
    for c in e.children().filter(roxmltree::Node::is_element) {
        ctx.check_deadline()?;
        let cty = c.tag_name().name();
        if matches!(
            cty,
            "IS" | "field"
                | "fieldValue"
                | "metadata"
                | "MetadataString"
                | "MetadataFloat"
                | "MetadataSet"
        ) {
            continue;
        }
        let container = c
            .attribute("containerField")
            .unwrap_or_else(|| default_container(cty))
            .to_string();
        if let Some(k) = xml_node(a, c, depth + 1, ctx)? {
            push_child(&mut fields, &container, k);
        }
    }
    a.nodes[idx] = Node {
        ty: ty.to_string(),
        def,
        fields,
    };
    Ok(Some(idx))
}

// ---------------- walking ----------------

struct Walk<'a> {
    a: &'a Arena,
    parts: Vec<Part>,
    hierarchy: Vec<Value>,
    counts: HashMap<String, usize>,
    notes: HashMap<String, usize>,
    max_rows: usize,
    ctx: &'a Ctx,
    visits: usize,
}

/// Visits of shared (USE) subtrees are bounded so a DAG of instances cannot explode.
const MAX_VISITS: usize = 2_000_000;

fn transform_of(a: &Arena, n: usize) -> Mat4 {
    let t = a.vec::<3>(n, "translation").unwrap_or([0.0; 3]);
    let c = a.vec::<3>(n, "center").unwrap_or([0.0; 3]);
    let r = a.vec::<4>(n, "rotation").unwrap_or([0.0, 0.0, 1.0, 0.0]);
    let s = a.vec::<3>(n, "scale").unwrap_or([1.0; 3]);
    let so = a
        .vec::<4>(n, "scaleOrientation")
        .unwrap_or([0.0, 0.0, 1.0, 0.0]);
    let neg = |v: [f64; 3]| [-v[0], -v[1], -v[2]];
    // T × C × R × SR × S × −SR × −C
    let sr = rotate([so[0], so[1], so[2]], so[3]);
    let sr_inv = rotate([so[0], so[1], so[2]], -so[3]);
    let m = mul(&translate(t), &translate(c));
    let m = mul(&m, &rotate([r[0], r[1], r[2]], r[3]));
    let m = mul(&m, &sr);
    let m = mul(&m, &scale(s));
    let m = mul(&m, &sr_inv);
    mul(&m, &translate(neg(c)))
}

impl Walk<'_> {
    fn name_of(&self, n: usize, fallback: &str) -> String {
        self.a.nodes[n]
            .def
            .clone()
            .unwrap_or_else(|| fallback.to_string())
    }

    fn node(&mut self, n: usize, m: &Mat4, parent: &str, depth: usize) -> Result<(), FmtError> {
        self.visits += 1;
        if depth > MAX_DEPTH || self.visits > MAX_VISITS {
            *self
                .notes
                .entry("instance graph truncated (depth or visit cap)".into())
                .or_default() += 1;
            return Ok(());
        }
        if self.visits.is_multiple_of(4096) {
            self.ctx.check_deadline()?;
        }
        let a = self.a;
        let ty = a.nodes[n].ty.as_str();
        *self.counts.entry(ty.to_string()).or_default() += 1;
        match ty {
            "Transform" | "Group" | "StaticGroup" | "Anchor" | "Billboard" | "Collision"
            | "CADAssembly" | "CADPart" | "CADLayer" | "CADFace" | "LOD" | "Switch"
            | "HAnimHumanoid" | "HAnimJoint" | "HAnimSegment" | "Scene" | "X3D" | "Separator"
            | "TransformSeparator" | "Viewpoint" => {
                let me = self.name_of(n, ty);
                if self.hierarchy.len() < self.max_rows && ty != "Scene" && ty != "X3D" {
                    self.hierarchy
                        .push(json!({"name": me, "type": ty, "parent": parent}));
                }
                let mm = if matches!(ty, "Transform" | "CADPart") {
                    mul(m, &transform_of(a, n))
                } else {
                    *m
                };
                let kids: Vec<usize> = match ty {
                    "LOD" => {
                        // The finest level only.
                        let l = a.kids(n, "level");
                        let c = a.kids(n, "children");
                        l.into_iter().chain(c).take(1).collect()
                    }
                    "Switch" => {
                        let w = a.scalar(n, "whichChoice", -1.0);
                        let ch = {
                            let c = a.kids(n, "choice");
                            if c.is_empty() {
                                a.kids(n, "children")
                            } else {
                                c
                            }
                        };
                        if w >= 0.0 {
                            ch.get(w as usize).copied().into_iter().collect()
                        } else {
                            Vec::new()
                        }
                    }
                    "CADFace" => a
                        .kids(n, "shape")
                        .into_iter()
                        .chain(a.kids(n, "children"))
                        .collect(),
                    _ => a.kids(n, "children"),
                };
                if ty == "Separator" || ty == "TransformSeparator" {
                    return self.vrml1(n, m, &me, depth);
                }
                for k in kids {
                    self.node(k, &mm, &me, depth + 1)?;
                }
            }
            "Shape" => {
                let name = self.name_of(n, parent);
                if self.hierarchy.len() < self.max_rows {
                    self.hierarchy
                        .push(json!({"name": name, "type": "Shape", "parent": parent}));
                }
                let (color, material) =
                    match a.kid(n, "appearance").and_then(|ap| a.kid(ap, "material")) {
                        Some(mat) => {
                            let d = a
                                .vec::<3>(mat, "diffuseColor")
                                .or_else(|| a.vec::<3>(mat, "baseColor"))
                                .or_else(|| a.vec::<3>(mat, "emissiveColor"));
                            let tr = a.scalar(mat, "transparency", 0.0);
                            (
                                Some(
                                    d.map(|c| {
                                        [c[0] as f32, c[1] as f32, c[2] as f32, (1.0 - tr) as f32]
                                    })
                                    .unwrap_or([0.8, 0.8, 0.8, 1.0]),
                                ),
                                Some(
                                    a.nodes[mat]
                                        .def
                                        .clone()
                                        .unwrap_or_else(|| a.nodes[mat].ty.clone()),
                                ),
                            )
                        }
                        None => (None, None),
                    };
                if let Some(g) = a.kid(n, "geometry") {
                    self.geometry(g, m, &name, color, material)?;
                }
            }
            "Inline" => {
                *self
                    .notes
                    .entry("Inline (external URLs are not fetched)".into())
                    .or_default() += 1;
                let url = match a.field(n, "url") {
                    Some(Val::Strs(u)) => u.first().cloned(),
                    Some(Val::Text(t)) => Some(
                        t.trim()
                            .trim_matches('"')
                            .split('"')
                            .next()
                            .unwrap_or("")
                            .to_string(),
                    ),
                    _ => None,
                };
                if self.hierarchy.len() < self.max_rows {
                    self.hierarchy.push(json!({"name": self.name_of(n, "Inline"), "type": "Inline", "parent": parent, "url": url}));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn geometry(
        &mut self,
        g: usize,
        m: &Mat4,
        name: &str,
        color: Option<[f32; 4]>,
        material: Option<String>,
    ) -> Result<(), FmtError> {
        let a = self.a;
        let ty = a.nodes[g].ty.clone();
        *self.counts.entry(ty.clone()).or_default() += 1;
        let coords = |a: &Arena| -> Vec<[f64; 3]> {
            a.kid(g, "coord")
                .and_then(|c| a.nums(c, "point"))
                .map(|v| v.as_chunks::<3>().0.to_vec())
                .unwrap_or_default()
        };
        let idx = |a: &Arena, f: &str| -> Vec<i64> {
            a.nums(g, f)
                .unwrap_or_default()
                .into_iter()
                .map(|v| v as i64)
                .collect()
        };
        let (positions, mut tris) = match ty.as_str() {
            "IndexedFaceSet" => {
                let p = coords(a);
                let mut t = Vec::new();
                for face in idx(a, "coordIndex").split(|&i| i < 0) {
                    let f: Vec<u32> = face
                        .iter()
                        .map(|&i| u32::try_from(i).unwrap_or(u32::MAX))
                        .collect();
                    fan(&f, p.len(), &mut t);
                }
                (p, t)
            }
            "IndexedTriangleSet" => {
                let p = coords(a);
                let t = idx(a, "index")
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| c.map(|i| u32::try_from(i).unwrap_or(u32::MAX)))
                    .filter(|t| t.iter().all(|&i| (i as usize) < p.len()))
                    .collect();
                (p, t)
            }
            "TriangleSet" => {
                let p = coords(a);
                let t = (0..p.len() as u32 / 3)
                    .map(|k| [3 * k, 3 * k + 1, 3 * k + 2])
                    .collect();
                (p, t)
            }
            "IndexedTriangleFanSet" | "IndexedTriangleStripSet" => {
                let p = coords(a);
                let mut t = Vec::new();
                for run in idx(a, "index").split(|&i| i < 0) {
                    let r: Vec<u32> = run
                        .iter()
                        .map(|&i| u32::try_from(i).unwrap_or(u32::MAX))
                        .collect();
                    if ty == "IndexedTriangleFanSet" {
                        fan(&r, p.len(), &mut t);
                    } else {
                        for k in 2..r.len() {
                            let tri = if k.is_multiple_of(2) {
                                [r[k - 2], r[k - 1], r[k]]
                            } else {
                                [r[k - 1], r[k - 2], r[k]]
                            };
                            if tri.iter().all(|&i| (i as usize) < p.len()) {
                                t.push(tri);
                            }
                        }
                    }
                }
                (p, t)
            }
            "Box" | "Cube" => {
                let s = a.vec::<3>(g, "size").unwrap_or_else(|| {
                    // VRML 1.0 Cube.
                    [
                        a.scalar(g, "width", 2.0),
                        a.scalar(g, "height", 2.0),
                        a.scalar(g, "depth", 2.0),
                    ]
                });
                prim_box(s)
            }
            "Sphere" => prim_sphere(a.scalar(g, "radius", 1.0)),
            "Cylinder" => prim_cone(
                a.scalar(g, "radius", 1.0),
                a.scalar(g, "radius", 1.0),
                a.scalar(g, "height", 2.0),
            ),
            "Cone" => prim_cone(
                a.scalar(g, "bottomRadius", 1.0),
                0.0,
                a.scalar(g, "height", 2.0),
            ),
            other => {
                *self
                    .notes
                    .entry(format!("{other} geometry skipped"))
                    .or_default() += 1;
                return Ok(());
            }
        };
        if !a.flag(g, "ccw", true) {
            tris.iter_mut().for_each(|t| t.swap(1, 2));
        }
        if det3(m) < 0.0 {
            tris.iter_mut().for_each(|t| t.swap(1, 2));
        }
        // Without a material, a Color node's average stands in.
        let color = color.or_else(|| {
            let c = a.kid(g, "color").and_then(|c| a.nums(c, "color"))?;
            let rgb = c.as_chunks::<3>().0;
            (!rgb.is_empty()).then(|| {
                let k = rgb.len() as f64;
                let s = rgb
                    .iter()
                    .fold([0.0; 3], |s, c| [s[0] + c[0], s[1] + c[1], s[2] + c[2]]);
                [(s[0] / k) as f32, (s[1] / k) as f32, (s[2] / k) as f32, 1.0]
            })
        });
        let positions = positions
            .iter()
            .map(|p| Up::Y.to_z_up(apply(m, *p)))
            .collect();
        self.parts.push(Part {
            name: name.to_string(),
            positions,
            triangles: tris,
            color,
            material,
        });
        Ok(())
    }

    /// VRML 1.0 Separator: a state machine over its children (Coordinate3, Material, transforms, shapes).
    fn vrml1(&mut self, n: usize, m: &Mat4, name: &str, depth: usize) -> Result<(), FmtError> {
        if depth > MAX_DEPTH {
            return Ok(());
        }
        let a = self.a;
        let mut cur = *m;
        let mut coords: Vec<[f64; 3]> = Vec::new();
        let mut color: Option<[f32; 4]> = None;
        let mut mat_name = None;
        for k in a.kids(n, "children") {
            let ty = a.nodes[k].ty.as_str();
            match ty {
                "Separator" | "TransformSeparator" => {
                    let me = self.name_of(k, ty);
                    self.vrml1(k, &cur, &me, depth + 1)?
                }
                "Coordinate3" => {
                    coords = a
                        .nums(k, "point")
                        .map(|v| v.as_chunks::<3>().0.to_vec())
                        .unwrap_or_default()
                }
                "Material" => {
                    color = a
                        .vec::<3>(k, "diffuseColor")
                        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, 1.0]);
                    mat_name = a.nodes[k].def.clone().or(Some("Material".into()));
                }
                "Translation" => {
                    cur = mul(
                        &cur,
                        &translate(a.vec::<3>(k, "translation").unwrap_or([0.0; 3])),
                    )
                }
                "Rotation" => {
                    let r = a.vec::<4>(k, "rotation").unwrap_or([0.0, 0.0, 1.0, 0.0]);
                    cur = mul(&cur, &rotate([r[0], r[1], r[2]], r[3]));
                }
                "Scale" => {
                    cur = mul(
                        &cur,
                        &scale(a.vec::<3>(k, "scaleFactor").unwrap_or([1.0; 3])),
                    )
                }
                "Transform" => cur = mul(&cur, &transform_of(a, k)),
                "MatrixTransform" => {
                    if let Some(v) = a.vec::<16>(k, "matrix") {
                        // VRML 1.0 matrices are row vectors (translation in the last row): column-major as written.
                        cur = mul(
                            &cur,
                            &[
                                [v[0], v[1], v[2], v[3]],
                                [v[4], v[5], v[6], v[7]],
                                [v[8], v[9], v[10], v[11]],
                                [v[12], v[13], v[14], v[15]],
                            ],
                        );
                    }
                }
                "IndexedFaceSet" => {
                    let mut t = Vec::new();
                    let ci: Vec<i64> = a
                        .nums(k, "coordIndex")
                        .unwrap_or_default()
                        .into_iter()
                        .map(|v| v as i64)
                        .collect();
                    for face in ci.split(|&i| i < 0) {
                        let f: Vec<u32> = face
                            .iter()
                            .map(|&i| u32::try_from(i).unwrap_or(u32::MAX))
                            .collect();
                        fan(&f, coords.len(), &mut t);
                    }
                    if det3(&cur) < 0.0 {
                        t.iter_mut().for_each(|x| x.swap(1, 2));
                    }
                    *self.counts.entry("IndexedFaceSet".into()).or_default() += 1;
                    let positions = coords
                        .iter()
                        .map(|p| Up::Y.to_z_up(apply(&cur, *p)))
                        .collect();
                    let nm = a.nodes[k].def.clone().unwrap_or_else(|| name.to_string());
                    self.parts.push(Part {
                        name: nm,
                        positions,
                        triangles: t,
                        color,
                        material: mat_name.clone(),
                    });
                }
                "Cube" | "Sphere" | "Cylinder" | "Cone" => {
                    let nm = a.nodes[k].def.clone().unwrap_or_else(|| name.to_string());
                    self.geometry(k, &cur, &nm, color, mat_name.clone())?;
                }
                other => *self.counts.entry(other.to_string()).or_default() += 1,
            }
        }
        Ok(())
    }
}

// ---------------- primitives (VRML local frame: Y-up, centred) ----------------

fn prim_box(s: [f64; 3]) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let h = s.map(|v| v / 2.0);
    let p = (0..8)
        .map(|i| {
            [
                if i & 1 == 0 { -h[0] } else { h[0] },
                if i & 2 == 0 { -h[1] } else { h[1] },
                if i & 4 == 0 { -h[2] } else { h[2] },
            ]
        })
        .collect();
    let t = vec![
        [0, 2, 3],
        [0, 3, 1],
        [4, 5, 7],
        [4, 7, 6],
        [0, 1, 5],
        [0, 5, 4],
        [2, 6, 7],
        [2, 7, 3],
        [0, 4, 6],
        [0, 6, 2],
        [1, 3, 7],
        [1, 7, 5],
    ];
    (p, t)
}

const SEG: u32 = 32;

fn prim_sphere(r: f64) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let rings = SEG / 2;
    let mut p = vec![[0.0, r, 0.0]];
    for i in 1..rings {
        let phi = std::f64::consts::PI * i as f64 / rings as f64;
        for j in 0..SEG {
            let th = 2.0 * std::f64::consts::PI * j as f64 / SEG as f64;
            p.push([
                r * phi.sin() * th.sin(),
                r * phi.cos(),
                r * phi.sin() * th.cos(),
            ]);
        }
    }
    p.push([0.0, -r, 0.0]);
    let bottom = p.len() as u32 - 1;
    let at = |i: u32, j: u32| 1 + (i - 1) * SEG + j % SEG;
    let mut t = Vec::new();
    for j in 0..SEG {
        t.push([0, at(1, j), at(1, j + 1)]);
        t.push([bottom, at(rings - 1, j + 1), at(rings - 1, j)]);
    }
    for i in 1..rings - 1 {
        for j in 0..SEG {
            t.push([at(i, j), at(i + 1, j), at(i + 1, j + 1)]);
            t.push([at(i, j), at(i + 1, j + 1), at(i, j + 1)]);
        }
    }
    (p, t)
}

/// A capped frustum along Y (cylinder: equal radii; cone: top radius 0).
fn prim_cone(r0: f64, r1: f64, h: f64) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let mut p = vec![[0.0, -h / 2.0, 0.0], [0.0, h / 2.0, 0.0]];
    for j in 0..SEG {
        let th = 2.0 * std::f64::consts::PI * j as f64 / SEG as f64;
        p.push([r0 * th.sin(), -h / 2.0, r0 * th.cos()]);
        p.push([r1 * th.sin(), h / 2.0, r1 * th.cos()]);
    }
    let lo = |j: u32| 2 + 2 * (j % SEG);
    let hi = |j: u32| 3 + 2 * (j % SEG);
    let mut t = Vec::new();
    for j in 0..SEG {
        t.push([0, lo(j + 1), lo(j)]);
        t.push([lo(j), lo(j + 1), hi(j + 1)]);
        t.push([lo(j), hi(j + 1), hi(j)]);
        if r1 > 0.0 {
            t.push([1, hi(j), hi(j + 1)]);
        }
    }
    (p, t)
}

// ---------------- entry points ----------------

fn finish(
    a: &Arena,
    roots: &[usize],
    ctx: &Ctx,
    encoding: &str,
    header: Option<String>,
) -> Result<(Scene, Map<String, Value>), FmtError> {
    let mut w = Walk {
        a,
        parts: Vec::new(),
        hierarchy: Vec::new(),
        counts: HashMap::new(),
        notes: HashMap::new(),
        max_rows: ctx.max_rows,
        ctx,
        visits: 0,
    };
    for &r in roots {
        w.node(r, &IDENTITY, "", 0)?;
    }
    let mut meta = Map::new();
    meta.insert("encoding".into(), json!(encoding));
    if let Some(h) = header {
        meta.insert("header".into(), json!(h));
    }
    let mut counts: Vec<(String, usize)> = w.counts.into_iter().collect();
    counts.sort();
    meta.insert(
        "counts".into(),
        Value::Object(counts.into_iter().map(|(k, v)| (k, json!(v))).collect()),
    );
    meta.insert("defs".into(), json!(a.defs.len()));
    meta.insert("hierarchy".into(), Value::Array(w.hierarchy));
    let mut notes: Vec<String> = w
        .notes
        .into_iter()
        .map(|(k, v)| format!("{k} ×{v}"))
        .collect();
    notes.extend(a.skipped.iter().map(|(k, v)| format!("{k} ignored ×{v}")));
    notes.sort();
    meta.insert("notes".into(), json!(notes));
    meta.insert(
        "up_axis".into(),
        json!("Y (VRML/X3D convention; converted to Z-up)"),
    );
    meta.insert("unit".into(), json!("metre (VRML/X3D convention)"));
    Ok((
        Scene {
            parts: w.parts,
            units: "m",
        },
        meta,
    ))
}

fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).into_owned()
}

pub fn load_classic(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let bytes = read_maybe_gz(path)?;
    let text = decode(&bytes);
    let header = text
        .lines()
        .next()
        .filter(|l| l.starts_with('#'))
        .map(|l| l.trim().chars().take(80).collect::<String>());
    let toks = tokenize(&text, ctx)?;
    drop(text);
    let mut p = Parser {
        t: &toks,
        i: 0,
        a: Arena::default(),
        ctx,
    };
    let roots = p.statements(0)?;
    let mut a = p.a;
    a.roots = roots;
    let roots = a.roots.clone();
    let enc = if header.as_deref().is_some_and(|h| h.starts_with("#X3D")) {
        "X3D classic VRML"
    } else {
        "VRML"
    };
    finish(&a, &roots, ctx, enc, header)
}

pub fn load_xml(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let bytes = read_maybe_gz(path)?;
    let text = decode(&bytes);
    let opts = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(&text, opts)
        .map_err(|e| FmtError::Parse(format!("X3D XML: {e}")))?;
    let root = doc.root_element();
    if !root.has_tag_name("X3D") {
        return Err(FmtError::Parse(format!(
            "root element <{}> is not <X3D>",
            root.tag_name().name()
        )));
    }
    let mut a = Arena::default();
    let scene = root
        .children()
        .find(|c| c.has_tag_name("Scene"))
        .ok_or_else(|| FmtError::Parse("X3D has no <Scene>".into()))?;
    let mut roots = Vec::new();
    for c in scene.children().filter(roxmltree::Node::is_element) {
        if let Some(k) = xml_node(&mut a, c, 1, ctx)? {
            roots.push(k);
        }
    }
    let header = root.attribute("profile").map(|p| {
        format!(
            "X3D {} profile {p}",
            root.attribute("version").unwrap_or("?")
        )
    });
    finish(&a, &roots, ctx, "X3D XML", header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs() {
        assert_eq!(sniff_classic(Path::new("a"), b"#VRML V2.0 utf8\n"), 100);
        assert_eq!(sniff_classic(Path::new("a"), b"#X3D V3.3 utf8\n"), 100);
        assert_eq!(sniff_classic(Path::new("a"), b"<X3D>"), 0);
        assert_eq!(
            sniff_xml(
                Path::new("a"),
                b"<?xml version='1.0'?>\n<X3D profile='Interchange'>"
            ),
            95
        );
        assert_eq!(
            sniff_xml(Path::new("a"), b"<?xml version='1.0'?>\n<COLLADA>"),
            0
        );
    }

    #[test]
    fn primitives_close() {
        for (p, t) in [
            prim_box([1.0, 2.0, 3.0]),
            prim_sphere(1.0),
            prim_cone(1.0, 1.0, 2.0),
            prim_cone(1.0, 0.0, 2.0),
        ] {
            let part = Part {
                name: "p".into(),
                positions: p,
                triangles: t,
                ..Default::default()
            };
            let s = crate::model::stats(&[&part]);
            assert!(s.topology.oriented(), "{:?}", s.topology);
            assert!(s.volume.unwrap() > 0.0);
        }
    }
}
