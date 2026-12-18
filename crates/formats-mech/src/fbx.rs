//! Autodesk FBX 7.x, binary and ASCII. Both encodings are read by in-house, bounded readers into one generic
//! node tree (`Name: props... { children }`); binary arrays may be zlib-compressed and inflate under the
//! [`import::inflate_capped`] caps. From the tree: `Objects` (Geometry "Mesh", Model, Material), `Connections`
//! (`C: "OO", child, parent`) and `GlobalSettings` (axis system, `UnitScaleFactor` in centimetres per unit).
//! Model transforms follow the FBX SDK order (translation, rotation offset/pivot, pre/post rotation when
//! `RotationActive`, Euler rotation in `RotationOrder`, scaling offset/pivot, scaling) and geometric transforms
//! apply to the mesh only. Skinning, blend shapes, animation, NURBS, cameras and lights are skipped.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::import::{self, IDENTITY, MAX_INFLATED, MAX_RATIO, Mat4, Up};
use crate::model::{Part, Scene};

const MAGIC: &[u8] = b"Kaydara FBX Binary  \x00";
/// Node nesting beyond this is refused (real files nest about 6 deep).
const MAX_DEPTH: usize = 64;
/// Array elements across the whole file (binary inflated or ASCII-parsed).
const MAX_ELEMENTS: u64 = 1 << 28;
/// Vertices emitted across all placed meshes (instancing multiplies them).
const MAX_OUT_VERTICES: usize = 1 << 26;

pub fn sniff(head: &[u8]) -> u8 {
    if head.starts_with(MAGIC) {
        return 100;
    }
    let text = String::from_utf8_lossy(&head[..head.len().min(8192)]);
    let has_header = text
        .lines()
        .any(|l| l.trim_start().starts_with("FBXHeaderExtension:"));
    if has_header
        && text
            .lines()
            .take(8)
            .any(|l| l.trim_start().starts_with("; FBX"))
    {
        95
    } else if has_header {
        60
    } else {
        0
    }
}

// ---------------- generic node tree ----------------

#[derive(Debug, Clone)]
enum Prop {
    Int(i64),
    Float(f64),
    Str(String),
    Raw,
    Ints(Vec<i64>),
    Floats(Vec<f64>),
}

impl Prop {
    fn f64(&self) -> Option<f64> {
        match self {
            Prop::Int(i) => Some(*i as f64),
            Prop::Float(f) => Some(*f),
            _ => None,
        }
    }
    fn i64(&self) -> Option<i64> {
        match self {
            Prop::Int(i) => Some(*i),
            Prop::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e18 => Some(*f as i64),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Prop::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
struct Node {
    name: String,
    props: Vec<Prop>,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    fn prop(&self, i: usize) -> Option<&Prop> {
        self.props.get(i)
    }
    fn floats(&self) -> Option<Cow<'_, [f64]>> {
        match self.props.first()? {
            Prop::Floats(v) => Some(Cow::Borrowed(v)),
            Prop::Ints(v) => Some(Cow::Owned(v.iter().map(|&i| i as f64).collect())),
            _ => None,
        }
    }
    fn ints(&self) -> Option<Cow<'_, [i64]>> {
        match self.props.first()? {
            Prop::Ints(v) => Some(Cow::Borrowed(v)),
            Prop::Floats(v) => Some(Cow::Owned(v.iter().map(|&f| f as i64).collect())),
            _ => None,
        }
    }
}

fn find<'a>(nodes: &'a [Node], name: &str) -> Option<&'a Node> {
    nodes.iter().find(|n| n.name == name)
}

/// Object display name: binary `Name\0\x01Class`, ASCII `Class::Name`.
fn obj_name(s: &str) -> &str {
    if let Some(i) = s.find("\u{0}\u{1}") {
        &s[..i]
    } else if let Some(i) = s.find("::") {
        &s[i + 2..]
    } else {
        s
    }
}

// ---------------- binary reader ----------------

struct Bin<'a> {
    d: &'a [u8],
    wide: bool,
    elements: u64,
}

impl<'a> Bin<'a> {
    fn bad(&self, at: usize, what: &str) -> FmtError {
        FmtError::Parse(format!("FBX binary: {what} at byte {at}"))
    }

    fn uint(&self, at: usize, wide: bool) -> Result<u64, FmtError> {
        let n = if wide { 8 } else { 4 };
        let b = self
            .d
            .get(at..at + n)
            .ok_or_else(|| self.bad(at, "truncated record"))?;
        Ok(if wide {
            u64::from_le_bytes(b.try_into().unwrap_or([0; 8]))
        } else {
            u32::from_le_bytes(b.try_into().unwrap_or([0; 4])) as u64
        })
    }

    fn bytes(&self, at: usize, n: u64, end: usize) -> Result<&'a [u8], FmtError> {
        let e = (at as u64)
            .checked_add(n)
            .filter(|&e| e <= end as u64)
            .ok_or_else(|| self.bad(at, "value runs past its record"))?;
        Ok(&self.d[at..e as usize])
    }

    /// The node records in `pos..end`, up to a null record; returns where reading stopped.
    fn nodes(
        &mut self,
        mut pos: usize,
        end: usize,
        depth: usize,
        out: &mut Vec<Node>,
    ) -> Result<usize, FmtError> {
        if depth > MAX_DEPTH {
            return Err(self.bad(pos, "nodes nested too deeply"));
        }
        let hs = if self.wide { 25 } else { 13 };
        while pos + hs <= end {
            let end_off = self.uint(pos, self.wide)?;
            let nprops = self.uint(pos + hs / 3, self.wide)?;
            let plen = self.uint(pos + 2 * (hs / 3), self.wide)?;
            let nlen = self.d[pos + hs - 1] as u64;
            if end_off == 0 && nprops == 0 && plen == 0 && nlen == 0 {
                return Ok(pos + hs);
            }
            if end_off <= pos as u64 || end_off > end as u64 {
                return Err(self.bad(pos, "node end offset out of range"));
            }
            let end_off = end_off as usize;
            let name = self.bytes(pos + hs, nlen, end_off)?;
            let name = String::from_utf8_lossy(name).into_owned();
            let p0 = pos + hs + nlen as usize;
            let pend = self.bytes(p0, plen, end_off)?.len() + p0;
            if nprops > plen {
                return Err(self.bad(pos, "property count exceeds property bytes"));
            }
            let mut props = Vec::with_capacity(nprops as usize);
            let mut p = p0;
            for _ in 0..nprops {
                p = self.prop(p, pend, &mut props)?;
            }
            let mut children = Vec::new();
            if pend < end_off {
                self.nodes(pend, end_off, depth + 1, &mut children)?;
            }
            out.push(Node {
                name,
                props,
                children,
            });
            pos = end_off;
        }
        Ok(pos)
    }

    fn prop(&mut self, p: usize, end: usize, out: &mut Vec<Prop>) -> Result<usize, FmtError> {
        let t = *self
            .d
            .get(p)
            .filter(|_| p < end)
            .ok_or_else(|| self.bad(p, "missing property"))?;
        let at = p + 1;
        let fixed = |n: u64| self.bytes(at, n, end);
        let (v, next) = match t {
            b'C' => (Prop::Int(fixed(1)?[0] as i64), at + 1),
            b'Y' => (
                Prop::Int(i16::from_le_bytes(fixed(2)?.try_into().unwrap_or([0; 2])) as i64),
                at + 2,
            ),
            b'I' => (
                Prop::Int(i32::from_le_bytes(fixed(4)?.try_into().unwrap_or([0; 4])) as i64),
                at + 4,
            ),
            b'L' => (
                Prop::Int(i64::from_le_bytes(fixed(8)?.try_into().unwrap_or([0; 8]))),
                at + 8,
            ),
            b'F' => (
                Prop::Float(f32::from_le_bytes(fixed(4)?.try_into().unwrap_or([0; 4])) as f64),
                at + 4,
            ),
            b'D' => (
                Prop::Float(f64::from_le_bytes(fixed(8)?.try_into().unwrap_or([0; 8]))),
                at + 8,
            ),
            b'S' | b'R' => {
                let n = self.uint(at, false)?;
                let b = self.bytes(at + 4, n, end)?;
                let v = if t == b'S' {
                    Prop::Str(String::from_utf8_lossy(b).into_owned())
                } else {
                    Prop::Raw
                };
                (v, at + 4 + n as usize)
            }
            b'f' | b'd' | b'l' | b'i' | b'b' => {
                let count = self.uint(at, false)?;
                let enc = self.uint(at + 4, false)?;
                let clen = self.uint(at + 8, false)?;
                let data = self.bytes(at + 12, clen, end)?;
                let size: u64 = match t {
                    b'd' | b'l' => 8,
                    b'f' | b'i' => 4,
                    _ => 1,
                };
                let expected = count * size;
                self.elements += count;
                if self.elements > MAX_ELEMENTS {
                    return Err(FmtError::TooLarge(format!(
                        "FBX arrays hold more than {MAX_ELEMENTS} elements"
                    )));
                }
                let raw: Cow<[u8]> = match enc {
                    0 if clen == expected => Cow::Borrowed(data),
                    0 => return Err(self.bad(at, "array length disagrees with its element count")),
                    1 => {
                        let cap = MAX_INFLATED
                            .min(clen.saturating_mul(MAX_RATIO).saturating_add(1 << 20));
                        if expected > cap {
                            return Err(FmtError::TooLarge(format!(
                                "FBX array of {expected} bytes from {clen} compressed (bomb guard)"
                            )));
                        }
                        let mut buf = Vec::with_capacity(expected as usize);
                        flate2::read::ZlibDecoder::new(data)
                            .take(expected + 1)
                            .read_to_end(&mut buf)
                            .map_err(|e| self.bad(at, &format!("array inflate: {e}")))?;
                        if buf.len() as u64 != expected {
                            return Err(self.bad(
                                at,
                                "inflated array length disagrees with its element count",
                            ));
                        }
                        Cow::Owned(buf)
                    }
                    _ => return Err(self.bad(at, "unknown array encoding")),
                };
                let v = match t {
                    b'd' => Prop::Floats(
                        raw.as_chunks::<8>()
                            .0
                            .iter()
                            .map(|c| f64::from_le_bytes(*c))
                            .collect(),
                    ),
                    b'f' => Prop::Floats(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| f32::from_le_bytes(*c) as f64)
                            .collect(),
                    ),
                    b'l' => Prop::Ints(
                        raw.as_chunks::<8>()
                            .0
                            .iter()
                            .map(|c| i64::from_le_bytes(*c))
                            .collect(),
                    ),
                    b'i' => Prop::Ints(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| i32::from_le_bytes(*c) as i64)
                            .collect(),
                    ),
                    _ => Prop::Ints(raw.iter().map(|&b| b as i64).collect()),
                };
                (v, at + 12 + clen as usize)
            }
            _ => return Err(self.bad(p, &format!("unknown property type {:?}", t as char))),
        };
        out.push(v);
        Ok(next)
    }
}

fn parse_binary(d: &[u8]) -> Result<(u32, Vec<Node>), FmtError> {
    if d.len() < 27 {
        return Err(FmtError::Parse("FBX binary: header truncated".into()));
    }
    let version = u32::from_le_bytes([d[23], d[24], d[25], d[26]]);
    check_version(version)?;
    let mut b = Bin {
        d,
        wide: version >= 7500,
        elements: 0,
    };
    let mut nodes = Vec::new();
    b.nodes(27, d.len(), 0, &mut nodes)?;
    Ok((version, nodes))
}

fn check_version(v: u32) -> Result<(), FmtError> {
    if v < 7000 {
        Err(FmtError::Unsupported(format!(
            "FBX version {v} ({}.{}): only FBX 7.x (FBX 2011 and later) is read; re-export as FBX 7.4 or newer",
            v / 1000,
            v % 1000 / 100
        )))
    } else {
        Ok(())
    }
}

// ---------------- ASCII reader ----------------

#[derive(Debug, PartialEq)]
enum Tok<'a> {
    Key(&'a str),
    Str(&'a str),
    Word(&'a str),
    Comma,
    Open,
    Close,
}

struct Ascii<'a> {
    s: &'a str,
    pos: usize,
    peeked: Option<Option<Tok<'a>>>,
    elements: u64,
}

impl<'a> Ascii<'a> {
    fn bad(&self, what: &str) -> FmtError {
        let line = self.s.as_bytes()[..self.pos.min(self.s.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count()
            + 1;
        FmtError::Parse(format!("FBX ASCII line {line}: {what}"))
    }

    fn lex(&mut self) -> Result<Option<Tok<'a>>, FmtError> {
        let b = self.s.as_bytes();
        loop {
            while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.pos < b.len() && b[self.pos] == b';' {
                while self.pos < b.len() && b[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
        let Some(&c) = b.get(self.pos) else {
            return Ok(None);
        };
        let start = self.pos;
        self.pos += 1;
        Ok(Some(match c {
            b',' => Tok::Comma,
            b'{' => Tok::Open,
            b'}' => Tok::Close,
            b'"' => {
                let len = self.s[self.pos..]
                    .find('"')
                    .ok_or_else(|| self.bad("unterminated string"))?;
                let v = &self.s[self.pos..self.pos + len];
                self.pos += len + 1;
                Tok::Str(v)
            }
            _ => {
                while self.pos < b.len()
                    && !matches!(b[self.pos], b',' | b'{' | b'}' | b'"' | b':' | b';')
                    && !b[self.pos].is_ascii_whitespace()
                {
                    self.pos += 1;
                }
                let w = &self.s[start..self.pos];
                if b.get(self.pos) == Some(&b':') {
                    self.pos += 1;
                    Tok::Key(w)
                } else {
                    Tok::Word(w)
                }
            }
        }))
    }

    fn peek(&mut self) -> Result<Option<&Tok<'a>>, FmtError> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex()?);
        }
        Ok(self.peeked.as_ref().and_then(Option::as_ref))
    }

    fn next(&mut self) -> Result<Option<Tok<'a>>, FmtError> {
        match self.peeked.take() {
            Some(t) => Ok(t),
            None => self.lex(),
        }
    }

    fn nodes(&mut self, depth: usize, nested: bool, ctx: &Ctx) -> Result<Vec<Node>, FmtError> {
        if depth > MAX_DEPTH {
            return Err(self.bad("nodes nested too deeply"));
        }
        let mut out = Vec::new();
        loop {
            match self.next()? {
                None if nested => return Err(self.bad("missing '}'")),
                None => return Ok(out),
                Some(Tok::Close) if nested => return Ok(out),
                Some(Tok::Key(name)) => {
                    if out.len() % 1024 == 1023 {
                        ctx.check_deadline()?;
                    }
                    out.push(self.node(name, depth, ctx)?);
                }
                Some(t) => return Err(self.bad(&format!("unexpected {t:?}"))),
            }
        }
    }

    fn node(&mut self, name: &str, depth: usize, ctx: &Ctx) -> Result<Node, FmtError> {
        let mut props = Vec::new();
        let array = name == "a";
        // Values are comma-separated (possibly across lines; embedded media starts with a bare comma).
        loop {
            let v = match self.peek()? {
                Some(Tok::Comma) => {
                    self.next()?;
                    continue;
                }
                Some(Tok::Str(_) | Tok::Word(_)) => self.next()?,
                _ => break,
            };
            match v {
                Some(Tok::Str(s)) => props.push(Prop::Str(s.to_string())),
                Some(Tok::Word(w)) => props.push(if let Ok(i) = w.parse::<i64>() {
                    Prop::Int(i)
                } else if let Some(f) = import::num(w) {
                    Prop::Float(f)
                } else {
                    Prop::Str(w.to_string())
                }),
                _ => {}
            }
            if array {
                self.elements += 1;
                if self.elements > MAX_ELEMENTS {
                    return Err(FmtError::TooLarge(format!(
                        "FBX arrays hold more than {MAX_ELEMENTS} elements"
                    )));
                }
                if self.elements.is_multiple_of(1 << 20) {
                    ctx.check_deadline()?;
                }
            }
        }
        let mut children = Vec::new();
        if self.peek()? == Some(&Tok::Open) {
            self.next()?;
            children = self.nodes(depth + 1, true, ctx)?;
        }
        // `Name: *N { a: v,v,... }` is an array property.
        if let [Prop::Str(s)] = &props[..]
            && s.starts_with('*')
        {
            let vals = children
                .iter_mut()
                .find(|c| c.name == "a")
                .map(|a| std::mem::take(&mut a.props))
                .unwrap_or_default();
            let arr = if vals.iter().all(|v| matches!(v, Prop::Int(_))) {
                Prop::Ints(vals.iter().filter_map(Prop::i64).collect())
            } else {
                Prop::Floats(vals.iter().filter_map(Prop::f64).collect())
            };
            props = vec![arr];
            children.clear();
        }
        Ok(Node {
            name: name.to_string(),
            props,
            children,
        })
    }
}

fn parse_ascii(d: &[u8], ctx: &Ctx) -> Result<(u32, Vec<Node>), FmtError> {
    let s = String::from_utf8_lossy(d);
    let mut a = Ascii {
        s: &s,
        pos: 0,
        peeked: None,
        elements: 0,
    };
    let nodes = a.nodes(0, false, ctx)?;
    let version = find(&nodes, "FBXHeaderExtension")
        .and_then(|h| h.child("FBXVersion"))
        .and_then(|v| v.prop(0)?.i64())
        .map(|v| v as u32)
        .or_else(|| {
            // `; FBX 7.4.0 project file`
            let l = s.lines().find(|l| l.starts_with("; FBX "))?;
            let mut it = l[6..]
                .split(|c: char| !c.is_ascii_digit())
                .filter(|p| !p.is_empty())
                .map(|p| p.parse::<u32>().ok());
            Some(it.next()?? * 1000 + it.next()?? * 100)
        })
        .ok_or_else(|| FmtError::Parse("FBX ASCII: no FBXHeaderExtension/FBXVersion".into()))?;
    check_version(version)?;
    Ok((version, nodes))
}

// ---------------- scene ----------------

/// `P: "Name", "Type", "Label", "Flags", values...` of a `Properties70` block.
fn props70(n: &Node) -> HashMap<&str, &[Prop]> {
    n.child("Properties70")
        .map(|p| {
            p.children
                .iter()
                .filter(|c| c.name == "P")
                .filter_map(|c| Some((c.prop(0)?.str()?, c.props.get(4..).unwrap_or(&[]))))
                .collect()
        })
        .unwrap_or_default()
}

fn vec3(p: &HashMap<&str, &[Prop]>, k: &str, dflt: [f64; 3]) -> [f64; 3] {
    match p.get(k) {
        Some(v) if v.len() >= 3 => {
            let f = |i: usize| v[i].f64().filter(|x| x.is_finite());
            match (f(0), f(1), f(2)) {
                (Some(a), Some(b), Some(c)) => [a, b, c],
                _ => dflt,
            }
        }
        _ => dflt,
    }
}

fn scalar(p: &HashMap<&str, &[Prop]>, k: &str) -> Option<f64> {
    p.get(k)?.first()?.f64().filter(|x| x.is_finite())
}

fn euler(deg: [f64; 3], order: i64) -> Mat4 {
    let [x, y, z] = deg.map(f64::to_radians);
    let rx = import::rotate([1.0, 0.0, 0.0], x);
    let ry = import::rotate([0.0, 1.0, 0.0], y);
    let rz = import::rotate([0.0, 0.0, 1.0], z);
    // Order names the axis applied first.
    let (a, b, c) = match order {
        1 => (&rx, &rz, &ry),
        2 => (&ry, &rz, &rx),
        3 => (&ry, &rx, &rz),
        4 => (&rz, &rx, &ry),
        5 => (&rz, &ry, &rx),
        _ => (&rx, &ry, &rz),
    };
    import::mul(c, &import::mul(b, a))
}

fn transpose3(m: &Mat4) -> Mat4 {
    let mut o = IDENTITY;
    for (c, col) in o.iter_mut().enumerate().take(3) {
        for (r, v) in col.iter_mut().enumerate().take(3) {
            *v = m[r][c];
        }
    }
    o
}

fn neg(v: [f64; 3]) -> [f64; 3] {
    v.map(|x| -x)
}

/// The FBX SDK local transform: `T · Roff · Rp · Rpre · R · Rpost⁻¹ · Rp⁻¹ · Soff · Sp · S · Sp⁻¹`.
fn local_transform(p: &HashMap<&str, &[Prop]>) -> Mat4 {
    let z = [0.0; 3];
    let active = scalar(p, "RotationActive").unwrap_or(0.0) != 0.0;
    let order = if active {
        scalar(p, "RotationOrder").unwrap_or(0.0) as i64
    } else {
        0
    };
    let (pre, post) = if active {
        (
            euler(vec3(p, "PreRotation", z), 0),
            euler(vec3(p, "PostRotation", z), 0),
        )
    } else {
        (IDENTITY, IDENTITY)
    };
    let rp = vec3(p, "RotationPivot", z);
    let sp = vec3(p, "ScalingPivot", z);
    let chain = [
        import::translate(vec3(p, "Lcl Translation", z)),
        import::translate(vec3(p, "RotationOffset", z)),
        import::translate(rp),
        pre,
        euler(vec3(p, "Lcl Rotation", z), order),
        transpose3(&post),
        import::translate(neg(rp)),
        import::translate(vec3(p, "ScalingOffset", z)),
        import::translate(sp),
        import::scale(vec3(p, "Lcl Scaling", [1.0; 3])),
        import::translate(neg(sp)),
    ];
    chain.iter().fold(IDENTITY, |acc, m| import::mul(&acc, m))
}

fn geometric_transform(p: &HashMap<&str, &[Prop]>) -> Mat4 {
    let z = [0.0; 3];
    let t = import::translate(vec3(p, "GeometricTranslation", z));
    let r = euler(vec3(p, "GeometricRotation", z), 0);
    let s = import::scale(vec3(p, "GeometricScaling", [1.0; 3]));
    import::mul(&t, &import::mul(&r, &s))
}

struct Model {
    name: String,
    kind: String,
    local: Mat4,
    geo: Mat4,
    parent: Option<i64>,
    geoms: Vec<i64>,
    mats: Vec<i64>,
}

struct Material {
    name: String,
    color: Option<[f32; 4]>,
}

fn material_color(p: &HashMap<&str, &[Prop]>) -> Option<[f32; 4]> {
    let c = if p.contains_key("DiffuseColor") {
        vec3(p, "DiffuseColor", [f64::NAN; 3])
    } else {
        vec3(p, "Diffuse", [f64::NAN; 3])
    };
    if c.iter().any(|v| v.is_nan()) {
        return None;
    }
    let k = scalar(p, "DiffuseFactor").unwrap_or(1.0);
    let a = scalar(p, "Opacity").unwrap_or(1.0);
    let f = |v: f64| (v * k).clamp(0.0, 1.0) as f32;
    Some([f(c[0]), f(c[1]), f(c[2]), a.clamp(0.0, 1.0) as f32])
}

/// Axis matrix taking the file frame to Z-up (right → +X, up → +Z, front → −Y), and its description.
fn axis_system(gs: &HashMap<&str, &[Prop]>) -> (Mat4, Up, Value) {
    let get = |k: &str, d: i64| scalar(gs, k).map(|v| v as i64).unwrap_or(d);
    let (up, up_s) = (get("UpAxis", 1), get("UpAxisSign", 1));
    let (front, front_s) = (get("FrontAxis", 2), get("FrontAxisSign", 1));
    let (coord, coord_s) = (get("CoordAxis", 0), get("CoordAxisSign", 1));
    let sign = |s: i64| if s < 0 { -1.0 } else { 1.0 };
    let ok = |a: i64| (0..3).contains(&a);
    let label = |a: i64, s: i64| {
        format!(
            "{}{}",
            if s < 0 { "-" } else { "+" },
            ["X", "Y", "Z"].get(a as usize).unwrap_or(&"?")
        )
    };
    let desc = json!({"up": label(up, up_s), "front": label(front, front_s), "coord": label(coord, coord_s)});
    if !(ok(up) && ok(front) && ok(coord)) || up == front || up == coord || front == coord {
        return (
            axis_matrix(1, 1.0, 2, 1.0, 0, 1.0),
            Up::Y,
            json!({"note": "invalid axis system; Y-up assumed", "given": desc}),
        );
    }
    let m = axis_matrix(up, sign(up_s), front, sign(front_s), coord, sign(coord_s));
    let handed = if import::det3(&m) < 0.0 {
        "left"
    } else {
        "right"
    };
    let upv = [Up::X, Up::Y, Up::Z][up as usize];
    let mut desc = desc;
    desc["handedness"] = json!(handed);
    (m, upv, desc)
}

/// Rows of the matrix: target X = source coord axis, target Y = −source front, target Z = source up.
fn axis_matrix(up: i64, us: f64, front: i64, fs: f64, coord: i64, cs: f64) -> Mat4 {
    let mut m = [[0.0; 4]; 4];
    m[3][3] = 1.0;
    m[coord as usize][0] = cs;
    m[front as usize][1] = -fs;
    m[up as usize][2] = us;
    m
}

fn unit_name(cm_per_unit: f64) -> &'static str {
    let near = |b: f64| (cm_per_unit - b).abs() <= 1e-9 * b;
    if near(1.0) {
        "centimetre"
    } else if near(0.1) {
        "millimetre"
    } else if near(100.0) {
        "metre"
    } else if near(2.54) {
        "inch"
    } else if near(30.48) {
        "foot"
    } else if near(100_000.0) {
        "kilometre"
    } else {
        "custom"
    }
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let data = import::read_maybe_gz(path)?;
    let binary = data.starts_with(MAGIC);
    if !binary && sniff(&data[..data.len().min(8192)]) == 0 {
        return Err(FmtError::Parse(
            "not an FBX file (no binary magic, no FBXHeaderExtension)".into(),
        ));
    }
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if binary {
            parse_binary(&data)
        } else {
            parse_ascii(&data, ctx)
        }
    }))
    .map_err(|_| FmtError::Parse("FBX reader failed on malformed input".into()))?;
    let (version, top) = parsed?;
    drop(data);
    build(version, binary, &top, ctx)
}

fn build(
    version: u32,
    binary: bool,
    top: &[Node],
    ctx: &Ctx,
) -> Result<(Scene, Map<String, Value>), FmtError> {
    let gs_node = find(top, "GlobalSettings");
    let gs = gs_node.map(props70).unwrap_or_default();
    let (axes, up, axis_desc) = axis_system(&gs);
    let cm_per_unit = scalar(&gs, "UnitScaleFactor")
        .filter(|v| *v > 0.0)
        .unwrap_or(1.0);

    let mut models: HashMap<i64, Model> = HashMap::new();
    let mut model_order = Vec::new();
    let mut geoms: HashMap<i64, &Node> = HashMap::new();
    let mut materials: HashMap<i64, Material> = HashMap::new();
    let mut material_order = Vec::new();
    let mut other: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut geometry_classes: BTreeMap<String, usize> = BTreeMap::new();
    let empty = Vec::new();
    let objects = find(top, "Objects").map(|o| &o.children).unwrap_or(&empty);
    for (i, o) in objects.iter().enumerate() {
        if i.is_multiple_of(1024) {
            ctx.check_deadline()?;
        }
        let Some(id) = o.prop(0).and_then(Prop::i64) else {
            continue;
        };
        let name = obj_name(o.prop(1).and_then(Prop::str).unwrap_or("")).to_string();
        let class = o.prop(2).and_then(Prop::str).unwrap_or("").to_string();
        match o.name.as_str() {
            "Geometry" => {
                *geometry_classes.entry(class.clone()).or_default() += 1;
                if class == "Mesh" {
                    geoms.insert(id, o);
                }
            }
            "Model" => {
                let p = props70(o);
                *kinds.entry(class.clone()).or_default() += 1;
                if models
                    .insert(
                        id,
                        Model {
                            name,
                            kind: class,
                            local: local_transform(&p),
                            geo: geometric_transform(&p),
                            parent: None,
                            geoms: Vec::new(),
                            mats: Vec::new(),
                        },
                    )
                    .is_none()
                {
                    model_order.push(id);
                }
            }
            "Material" => {
                let color = material_color(&props70(o));
                if materials.insert(id, Material { name, color }).is_none() {
                    material_order.push(id);
                }
            }
            n => *other.entry(n.to_string()).or_default() += 1,
        }
    }
    let mut connections = 0usize;
    if let Some(c) = find(top, "Connections") {
        for (i, c) in c.children.iter().filter(|c| c.name == "C").enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check_deadline()?;
            }
            connections += 1;
            if c.prop(0).and_then(Prop::str) != Some("OO") {
                continue;
            }
            let (Some(child), Some(parent)) =
                (c.prop(1).and_then(Prop::i64), c.prop(2).and_then(Prop::i64))
            else {
                continue;
            };
            let parent_is_model = models.contains_key(&parent);
            if models.contains_key(&child) {
                if parent_is_model
                    && parent != child
                    && let Some(m) = models.get_mut(&child)
                {
                    m.parent = Some(parent);
                }
            } else if let Some(m) = models.get_mut(&parent) {
                if geoms.contains_key(&child) {
                    m.geoms.push(child);
                } else if materials.contains_key(&child) {
                    m.mats.push(child);
                }
            }
        }
    }

    // World transforms (memoised; parent cycles end the chain).
    let mut world: HashMap<i64, Mat4> = HashMap::new();
    for &id in &model_order {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = Some(id);
        let mut base = IDENTITY;
        while let Some(c) = cur {
            if let Some(m) = world.get(&c) {
                base = *m;
                break;
            }
            if !seen.insert(c) {
                break;
            }
            chain.push(c);
            cur = models.get(&c).and_then(|m| m.parent);
        }
        for c in chain.iter().rev() {
            base = import::mul(&base, &models[c].local);
            world.insert(*c, base);
        }
    }

    let mut parts = Vec::new();
    let mut out_vertices = 0usize;
    let mut placed = 0usize;
    for &id in &model_order {
        let m = &models[&id];
        for gid in &m.geoms {
            let g = geoms[gid];
            ctx.check_deadline()?;
            let full = import::mul(&axes, &import::mul(&world[&id], &m.geo));
            let flip = import::det3(&full) < 0.0;
            let verts = g
                .child("Vertices")
                .and_then(Node::floats)
                .unwrap_or_default();
            let nverts = verts.len() / 3;
            let pos: Vec<[f64; 3]> = verts
                .as_chunks::<3>()
                .0
                .iter()
                .map(|v| import::apply(&full, *v))
                .collect();
            let index = g
                .child("PolygonVertexIndex")
                .and_then(Node::ints)
                .unwrap_or_default();
            // Material slot per polygon.
            let lem = g.child("LayerElementMaterial");
            let by_poly = lem
                .and_then(|l| l.child("MappingInformationType"))
                .and_then(|n| n.prop(0)?.str())
                == Some("ByPolygon");
            let slots = lem
                .and_then(|l| l.child("Materials"))
                .and_then(Node::ints)
                .unwrap_or_default();
            let mut groups: BTreeMap<i64, Vec<[u32; 3]>> = BTreeMap::new();
            let mut face: Vec<u32> = Vec::new();
            let mut poly = 0usize;
            for &v in index.iter() {
                let (i, last) = if v < 0 { (!v, true) } else { (v, false) };
                face.push(u32::try_from(i).unwrap_or(u32::MAX));
                if last {
                    let slot = if by_poly {
                        slots.get(poly).copied().unwrap_or(0)
                    } else {
                        slots.first().copied().unwrap_or(0)
                    };
                    import::fan(&face, nverts, groups.entry(slot).or_default());
                    face.clear();
                    poly += 1;
                    if poly.is_multiple_of(65536) {
                        ctx.check_deadline()?;
                    }
                }
            }
            placed += 1;
            let split = groups.len() > 1;
            let mut remap = vec![u32::MAX; nverts];
            for (slot, mut tris) in groups {
                let mat = usize::try_from(slot)
                    .ok()
                    .and_then(|s| m.mats.get(s))
                    .and_then(|mid| materials.get(mid));
                let mut positions = Vec::new();
                for t in &mut tris {
                    for i in t.iter_mut() {
                        let r = &mut remap[*i as usize];
                        if *r == u32::MAX {
                            *r = positions.len() as u32;
                            positions.push(pos[*i as usize]);
                        }
                        *i = *r;
                    }
                    if flip {
                        t.swap(1, 2);
                    }
                }
                remap.fill(u32::MAX);
                out_vertices += positions.len();
                if out_vertices > MAX_OUT_VERTICES {
                    return Err(FmtError::TooLarge(format!(
                        "placed meshes exceed {MAX_OUT_VERTICES} vertices"
                    )));
                }
                let name = match (split, mat) {
                    (true, Some(mt)) => format!("{}/{}", m.name, mt.name),
                    (true, None) => format!("{}/slot{slot}", m.name),
                    _ => m.name.clone(),
                };
                parts.push(Part {
                    name,
                    positions,
                    triangles: tris,
                    color: mat.and_then(|mt| mt.color),
                    material: mat.map(|mt| mt.name.clone()),
                });
            }
        }
    }

    let mut scene = Scene {
        parts,
        units: "unitless",
    };
    let (units, k) = import::scene_unit(cm_per_unit * 0.01);
    scene.units = units;
    import::scale_scene(&mut scene, k);

    let mut meta = Map::new();
    meta.insert("fbx_version".into(), json!(version));
    meta.insert(
        "encoding".into(),
        json!(if binary { "binary" } else { "ascii" }),
    );
    let header = find(top, "FBXHeaderExtension");
    let creator = find(top, "Creator")
        .or_else(|| header.and_then(|h| h.child("Creator")))
        .and_then(|c| c.prop(0)?.str());
    if let Some(c) = creator {
        meta.insert("creator".into(), json!(c));
    }
    meta.insert(
        "up_axis".into(),
        json!(format!("{} (converted to Z-up)", up.label())),
    );
    meta.insert("axis_system".into(), axis_desc);
    meta.insert(
        "unit".into(),
        json!({"name": unit_name(cm_per_unit), "unit_scale_factor_cm": cm_per_unit, "metres_per_unit": cm_per_unit * 0.01}),
    );
    let mesh_count = geometry_classes.get("Mesh").copied().unwrap_or(0);
    let mut counts = json!({"objects": objects.len(), "models": models.len(), "meshes": mesh_count, "placed_meshes": placed,
        "materials": materials.len(), "connections": connections});
    for (k, v) in &other {
        counts[k.to_lowercase()] = json!(v);
    }
    meta.insert("counts".into(), counts);
    meta.insert("model_types".into(), json!(kinds));
    meta.insert(
        "materials".into(),
        Value::Array(
            material_order
                .iter()
                .take(ctx.max_rows)
                .map(|id| {
                    let m = &materials[id];
                    json!({"name": m.name, "color": m.color})
                })
                .collect(),
        ),
    );
    meta.insert(
        "hierarchy".into(),
        Value::Array(
            model_order
                .iter()
                .take(ctx.max_rows)
                .map(|id| {
                    let m = &models[id];
                    json!({"name": m.name, "parent": m.parent.and_then(|p| models.get(&p)).map(|p| p.name.as_str()),
                        "type": m.kind, "meshes": m.geoms.len()})
                })
                .collect(),
        ),
    );
    let mut skipped = Vec::new();
    for (class, n) in &geometry_classes {
        if class != "Mesh" {
            skipped.push(format!(
                "{n} {} geometry (not a polygon mesh)",
                if class.is_empty() { "untyped" } else { class }
            ));
        }
    }
    for (kind, what) in [
        ("Camera", "cameras"),
        ("Light", "lights"),
        ("LimbNode", "skeleton bones"),
    ] {
        if let Some(n) = kinds.get(kind) {
            skipped.push(format!("{n} {what}"));
        }
    }
    for (obj, what) in [
        ("Deformer", "deformers (skinning / blend shapes)"),
        ("AnimationStack", "animation stacks"),
        ("AnimationCurve", "animation curves"),
        ("Texture", "textures"),
        ("Video", "embedded media"),
    ] {
        if let Some(n) = other.get(obj) {
            skipped.push(format!("{n} {what}"));
        }
    }
    meta.insert("skipped".into(), json!(skipped));
    Ok((scene, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_arrays_and_names() {
        let ctx = Ctx::new(std::env::temp_dir(), std::time::Duration::from_secs(10)).unwrap();
        let src = "; FBX 7.4.0 project file\nA: 1, \"x\" { V: *3 { a: 1,2.5,-3 } ; c\n I: *2 {\n a: 4,-5\n} T: Y }\n";
        let n = Ascii {
            s: src,
            pos: 0,
            peeked: None,
            elements: 0,
        }
        .nodes(0, false, &ctx)
        .unwrap();
        assert_eq!(n[0].props.len(), 2);
        assert_eq!(
            &*n[0].child("V").unwrap().floats().unwrap(),
            &[1.0, 2.5, -3.0]
        );
        assert_eq!(&*n[0].child("I").unwrap().ints().unwrap(), &[4, -5]);
        assert_eq!(n[0].child("T").unwrap().prop(0).unwrap().str(), Some("Y"));
        assert_eq!(obj_name("Geometry::Cube"), "Cube");
        assert_eq!(obj_name("Cube\u{0}\u{1}Model"), "Cube");
    }

    #[test]
    fn euler_order_and_axes() {
        // XYZ: x first then z. (0,1,0) → rot x 90 → (0,0,1) → rot z 90 → (0,0,1).
        let m = euler([90.0, 0.0, 90.0], 0);
        let p = import::apply(&m, [0.0, 1.0, 0.0]);
        assert!((p[2] - 1.0).abs() < 1e-12, "{p:?}");
        let y_up = axis_matrix(1, 1.0, 2, 1.0, 0, 1.0);
        assert_eq!(
            import::apply(&y_up, [1.0, 2.0, 3.0]),
            Up::Y.to_z_up([1.0, 2.0, 3.0])
        );
        let max = axis_matrix(2, 1.0, 1, -1.0, 0, 1.0);
        assert_eq!(import::apply(&max, [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
    }
}
