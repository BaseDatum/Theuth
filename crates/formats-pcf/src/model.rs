//! Lossless PCF document model.
//!
//! A PCF is a sequence of records: an unindented keyword line followed by indented attribute lines.
//! Every line keeps its raw bytes (terminator included), so writing an unmodified document reproduces
//! the input exactly; edited lines are regenerated from the original line's indent and separator.

use std::collections::BTreeMap;

/// Text encoding detected on read; the writer re-encodes with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// Not valid UTF-8: every byte maps to the same code point (ISO-8859-1).
    Latin1,
}

#[derive(Clone, Debug)]
pub struct Line {
    /// The line as read, terminator included. Regenerated when an edit touches it.
    pub raw: String,
    pub key: String,
    pub value: String,
}

impl Line {
    fn parse(raw: String) -> Self {
        let body = raw.trim_end_matches(['\r', '\n']);
        let t = body.trim_start();
        let (key, value) = match t.find(char::is_whitespace) {
            Some(i) => (t[..i].to_string(), t[i..].trim().to_string()),
            None => (t.to_string(), String::new()),
        };
        Line { raw, key, value }
    }

    fn terminator(&self) -> &str {
        if self.raw.ends_with("\r\n") {
            "\r\n"
        } else if self.raw.ends_with('\n') {
            "\n"
        } else {
            ""
        }
    }

    /// Replace the value, keeping the original indent, key and separator whitespace.
    pub fn set_value(&mut self, value: &str) {
        let term = self.terminator().to_string();
        let body = self.raw.trim_end_matches(['\r', '\n']);
        let indent_len = body.len() - body.trim_start().len();
        let indent = &body[..indent_len];
        let after_key = &body[indent_len + self.key.len()..];
        let sep_len = after_key.len() - after_key.trim_start().len();
        let sep = if sep_len == 0 {
            " "
        } else {
            &after_key[..sep_len]
        };
        self.raw = if value.is_empty() {
            format!("{indent}{}{term}", self.key)
        } else {
            format!("{indent}{}{sep}{value}{term}", self.key)
        };
        self.value = value.to_string();
    }
}

#[derive(Clone, Debug)]
pub struct Record {
    pub head: Line,
    pub attrs: Vec<Line>,
}

impl Record {
    pub fn keyword(&self) -> &str {
        &self.head.key
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|l| l.key.eq_ignore_ascii_case(key))
            .map(|l| l.value.as_str())
    }
    pub fn get_all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.attrs
            .iter()
            .filter(move |l| l.key.eq_ignore_ascii_case(key))
            .map(|l| l.value.as_str())
    }
    pub fn has_flag(&self, key: &str) -> bool {
        self.attrs.iter().any(|l| l.key.eq_ignore_ascii_case(key))
    }
}

#[derive(Clone, Debug)]
pub struct Document {
    /// Bytes before the first line (a UTF-8 BOM) kept verbatim.
    pub bom: bool,
    pub encoding: Encoding,
    /// Lines before the first record (blank lines, comments), verbatim.
    pub preamble: Vec<Line>,
    pub records: Vec<Record>,
    /// Terminator used for lines an edit adds.
    pub eol: &'static str,
}

impl Document {
    pub fn parse_bytes(bytes: &[u8]) -> Document {
        let (bom, body) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
            Some(rest) => (true, rest),
            None => (false, bytes),
        };
        let (encoding, text) = match std::str::from_utf8(body) {
            Ok(s) => (Encoding::Utf8, s.to_string()),
            Err(_) => (Encoding::Latin1, body.iter().map(|&b| b as char).collect()),
        };
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut preamble = Vec::new();
        let mut records: Vec<Record> = Vec::new();
        for raw in text.split_inclusive('\n') {
            let line = Line::parse(raw.to_string());
            let body = raw.trim_end_matches(['\r', '\n']);
            let indented = body.starts_with([' ', '\t']);
            let blank = body.trim().is_empty();
            if !indented && !blank {
                records.push(Record {
                    head: line,
                    attrs: Vec::new(),
                });
            } else if let Some(r) = records.last_mut() {
                r.attrs.push(line);
            } else {
                preamble.push(line);
            }
        }
        Document {
            bom,
            encoding,
            preamble,
            records,
            eol,
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut s = String::new();
        for l in &self.preamble {
            s.push_str(&l.raw);
        }
        for r in &self.records {
            s.push_str(&r.head.raw);
            for l in &r.attrs {
                s.push_str(&l.raw);
            }
        }
        let mut out = Vec::with_capacity(s.len() + 3);
        if self.bom {
            out.extend_from_slice(b"\xEF\xBB\xBF");
        }
        match self.encoding {
            Encoding::Utf8 => out.extend_from_slice(s.as_bytes()),
            Encoding::Latin1 => out.extend(
                s.chars()
                    .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }),
            ),
        }
        out
    }

    /// Set (or add) an indented attribute on record `idx`. Returns the previous value.
    pub fn set_attr(&mut self, idx: usize, key: &str, value: &str) -> Option<String> {
        let eol = self.eol;
        let rec = &mut self.records[idx];
        if let Some(line) = rec
            .attrs
            .iter_mut()
            .find(|l| l.key.eq_ignore_ascii_case(key))
        {
            let old = line.value.clone();
            line.set_value(value);
            return Some(old);
        }
        // New line: copy the indent and separator style of the record's first attribute.
        let (indent, sep) = rec
            .attrs
            .iter()
            .find(|l| !l.key.is_empty())
            .map(|l| {
                let body = l.raw.trim_end_matches(['\r', '\n']);
                let il = body.len() - body.trim_start().len();
                let after = &body[il + l.key.len()..];
                let sl = after.len() - after.trim_start().len();
                (
                    body[..il].to_string(),
                    if sl == 0 {
                        " ".to_string()
                    } else {
                        after[..sl].to_string()
                    },
                )
            })
            .unwrap_or_else(|| ("    ".to_string(), " ".to_string()));
        // The record's last line may lack a terminator (end of file): give it one before appending.
        let last = rec.attrs.last_mut().unwrap_or(&mut rec.head);
        if !last.raw.ends_with('\n') {
            last.raw.push_str(eol);
        }
        let raw = if value.is_empty() {
            format!("{indent}{key}{eol}")
        } else {
            format!("{indent}{key}{sep}{value}{eol}")
        };
        // Insert before trailing blank lines so the attribute stays attached visually.
        let pos = rec
            .attrs
            .iter()
            .rposition(|l| !l.key.is_empty())
            .map_or(0, |p| p + 1);
        rec.attrs.insert(
            pos,
            Line {
                raw,
                key: key.to_string(),
                value: value.to_string(),
            },
        );
        None
    }

    /// Remove every attribute line `key` from record `idx`. Returns how many were removed.
    pub fn unset_attr(&mut self, idx: usize, key: &str) -> usize {
        let rec = &mut self.records[idx];
        let before = rec.attrs.len();
        rec.attrs.retain(|l| !l.key.eq_ignore_ascii_case(key));
        before - rec.attrs.len()
    }

    /// Set the value of a top-level record line (e.g. `UNITS-BORE`, `PIPELINE-REFERENCE`).
    pub fn set_head_value(&mut self, idx: usize, value: &str) -> String {
        let old = self.records[idx].head.value.clone();
        self.records[idx].head.set_value(value);
        old
    }
}

// ---------------------------------------------------------------------------------------------
// Semantic view
// ---------------------------------------------------------------------------------------------

pub type P3 = [f64; 3];

#[derive(Clone, Debug, PartialEq)]
pub struct EndPoint {
    pub pos: P3,
    pub bore: Option<f64>,
    pub end_type: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Header,
    Pipeline,
    Component,
    EndPosition,
    EndConnection,
    Materials,
    Material,
    Other,
}

const HEADER_KEYS: &[&str] = &["ISOGEN-FILES", "END-ISOGEN", "STATUS", "PROJECT-IDENTIFIER"];

/// Component keywords from the ISOGEN PCF reference. Unknown keywords carrying geometry are
/// treated as components as well.
pub const COMPONENT_KEYS: &[&str] = &[
    "PIPE",
    "PIPE-FIXED",
    "ELBOW",
    "ELBOW-REINFORCED",
    "BEND",
    "BEND-TEED",
    "TEE",
    "TEE-SET-ON",
    "TEE-STUB",
    "Y-PIECE-FITTING",
    "CROSS",
    "OLET",
    "REDUCER-CONCENTRIC",
    "REDUCER-ECCENTRIC",
    "FLANGE",
    "FLANGE-BLIND",
    "FLANGE-REDUCING-CONCENTRIC",
    "VALVE",
    "VALVE-ANGLE",
    "VALVE-3WAY",
    "VALVE-MULTIWAY",
    "INSTRUMENT",
    "INSTRUMENT-ANGLE",
    "INSTRUMENT-3WAY",
    "INSTRUMENT-DIAL",
    "GASKET",
    "BOLT",
    "WELD",
    "SUPPORT",
    "CAP",
    "COUPLING",
    "UNION",
    "FILTER",
    "FILTER-ANGLE",
    "FILTER-INLINE",
    "TRAP",
    "TRAP-ANGLE",
    "MISC-COMPONENT",
    "MISC-COMPONENT-ANGLE",
    "LAPJOINT-STUBEND",
    "LAPJOINT-RING",
    "CLOSURE",
    "ADDITIONAL-ITEM",
];

#[derive(Clone, Debug)]
pub struct Component {
    /// Index into `Document::records`.
    pub record: usize,
    pub kind: String,
    pub pipeline: Option<usize>,
    pub end_points: Vec<EndPoint>,
    pub centre: Option<P3>,
    pub branch1: Option<EndPoint>,
    pub branch2: Option<EndPoint>,
    pub co_ords: Option<EndPoint>,
    pub skey: Option<String>,
    pub item_code: Option<String>,
    pub material_id: Option<String>,
    pub description: Option<String>,
    pub identifier: Option<String>,
    pub weight: Option<f64>,
    pub continuation: bool,
}

impl Component {
    /// Largest bore over the component's points.
    pub fn bore(&self) -> Option<f64> {
        self.all_points()
            .filter_map(|p| p.bore)
            .filter(|b| *b > 0.0)
            .reduce(f64::max)
    }
    pub fn main_bore(&self) -> Option<f64> {
        self.end_points
            .iter()
            .filter_map(|p| p.bore)
            .find(|b| *b > 0.0)
            .or_else(|| self.bore())
    }
    pub fn all_points(&self) -> impl Iterator<Item = &EndPoint> {
        self.end_points
            .iter()
            .chain(self.branch1.iter())
            .chain(self.branch2.iter())
            .chain(self.co_ords.iter())
    }
    /// Every coordinate, centre point included.
    pub fn coords(&self) -> Vec<P3> {
        let mut v: Vec<P3> = self.all_points().map(|p| p.pos).collect();
        v.extend(self.centre);
        v
    }
    pub fn centroid(&self) -> Option<P3> {
        let c = self.coords();
        if c.is_empty() {
            return None;
        }
        let n = c.len() as f64;
        Some([
            c.iter().map(|p| p[0]).sum::<f64>() / n,
            c.iter().map(|p| p[1]).sum::<f64>() / n,
            c.iter().map(|p| p[2]).sum::<f64>() / n,
        ])
    }
    pub fn length(&self) -> f64 {
        if self.end_points.len() >= 2 {
            dist(self.end_points[0].pos, self.end_points[1].pos)
        } else {
            0.0
        }
    }
}

pub fn dist(a: P3, b: P3) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[derive(Clone, Debug)]
pub struct Pipeline {
    pub record: usize,
    pub reference: String,
}

#[derive(Clone, Debug)]
pub struct Material {
    pub record: usize,
    pub item_code: Option<String>,
    pub material_id: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Units {
    pub bore: String,
    pub coords: String,
    pub weight: Option<String>,
    pub bolt_dia: Option<String>,
    pub bolt_length: Option<String>,
}

impl Units {
    /// Factor converting coordinates to millimetres.
    pub fn coord_to_mm(&self) -> f64 {
        unit_to_mm(&self.coords)
    }
    pub fn bore_to_mm(&self) -> f64 {
        unit_to_mm(&self.bore)
    }
    pub fn bore_is_inch(&self) -> bool {
        self.bore.to_ascii_uppercase().starts_with("INCH")
    }
}

fn unit_to_mm(u: &str) -> f64 {
    let u = u.trim().to_ascii_uppercase();
    if u.starts_with("INCH") || u == "IN" {
        25.4
    } else if u.starts_with("FEET") || u.starts_with("FOOT") || u == "FT" {
        304.8
    } else if u.starts_with("CM") {
        10.0
    } else if u.starts_with("MET") || u == "M" {
        1000.0
    } else {
        1.0
    }
}

/// Parsed view over a `Document`. Indices point back into the document's records.
#[derive(Clone, Debug)]
pub struct Pcf {
    pub doc: Document,
    pub classes: Vec<Class>,
    pub units: Units,
    pub pipelines: Vec<Pipeline>,
    pub components: Vec<Component>,
    pub materials: Vec<Material>,
}

pub fn parse_num(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Ok(v) = s.parse::<f64>() {
        return v.is_finite().then_some(v);
    }
    // Inch fractions: "1/2", "1-1/2".
    let (whole, frac) = match s.split_once(['-', ' ']) {
        Some((w, f)) if f.contains('/') => (w.parse::<f64>().ok()?, f),
        _ => (0.0, s),
    };
    let (n, d) = frac.split_once('/')?;
    let d: f64 = d.trim_end_matches('"').parse().ok()?;
    let n: f64 = n.parse().ok()?;
    (d != 0.0).then(|| whole + n / d)
}

/// A bore token: a number, an inch fraction, or `NPS2` / `DN50` / `2"`.
fn parse_bore(t: &str) -> Option<f64> {
    let u = t.trim().trim_end_matches('"');
    let u = u
        .strip_prefix("NPS")
        .or_else(|| u.strip_prefix("nps"))
        .or_else(|| u.strip_prefix("DN"))
        .or_else(|| u.strip_prefix("dn"))
        .unwrap_or(u);
    parse_num(u)
}

/// The first three numbers of a coordinate line.
pub fn parse_num_triple(v: &str) -> Option<P3> {
    parse_point(v, false).map(|p| p.pos)
}

fn parse_point(v: &str, want_bore: bool) -> Option<EndPoint> {
    let toks: Vec<&str> = v.split_whitespace().collect();
    if toks.len() < 3 {
        return None;
    }
    let mut pos = [0.0; 3];
    for (i, p) in pos.iter_mut().enumerate() {
        *p = parse_num(toks[i])?;
    }
    let bore = if want_bore {
        toks.get(3).and_then(|t| parse_bore(t))
    } else {
        None
    };
    let end_type = if want_bore {
        toks.get(4).map(|s| s.to_string())
    } else {
        None
    };
    Some(EndPoint {
        pos,
        bore,
        end_type,
    })
}

fn classify(kw: &str, in_materials: bool) -> Class {
    let k = kw.to_ascii_uppercase();
    if k == "MATERIALS" {
        return Class::Materials;
    }
    if in_materials {
        return Class::Material;
    }
    if HEADER_KEYS.contains(&k.as_str()) || k.starts_with("UNITS-") {
        Class::Header
    } else if k == "PIPELINE-REFERENCE" {
        Class::Pipeline
    } else if k.starts_with("END-POSITION") {
        Class::EndPosition
    } else if k.starts_with("END-CONNECTION") {
        Class::EndConnection
    } else if COMPONENT_KEYS.contains(&k.as_str()) {
        Class::Component
    } else {
        Class::Other
    }
}

impl Pcf {
    pub fn parse(bytes: &[u8]) -> Pcf {
        Self::from_doc(Document::parse_bytes(bytes))
    }

    pub fn from_doc(doc: Document) -> Pcf {
        let mut classes = Vec::with_capacity(doc.records.len());
        let mut units = Units {
            bore: "MM".into(),
            coords: "MM".into(),
            weight: None,
            bolt_dia: None,
            bolt_length: None,
        };
        let mut pipelines = Vec::new();
        let mut components = Vec::new();
        let mut materials: Vec<Material> = Vec::new();
        let mut in_materials = false;
        for (i, r) in doc.records.iter().enumerate() {
            let kw = r.keyword().to_ascii_uppercase();
            let mut class = classify(&kw, in_materials);
            match class {
                Class::Materials => {
                    in_materials = true;
                    // Some exporters indent the material list under MATERIALS itself.
                    let mut cur: Option<Material> = None;
                    for l in &r.attrs {
                        match l.key.to_ascii_uppercase().as_str() {
                            k @ ("MATERIAL-IDENTIFIER" | "ITEM-CODE") => {
                                let starts_new = cur.as_ref().is_some_and(|m| {
                                    (k == "MATERIAL-IDENTIFIER" && m.material_id.is_some())
                                        || (k == "ITEM-CODE" && m.item_code.is_some())
                                });
                                if starts_new {
                                    materials.extend(cur.take());
                                }
                                let m = cur.get_or_insert(Material {
                                    record: i,
                                    item_code: None,
                                    material_id: None,
                                    description: None,
                                });
                                if k == "ITEM-CODE" {
                                    m.item_code = Some(l.value.clone());
                                } else {
                                    m.material_id = Some(l.value.clone());
                                }
                            }
                            "DESCRIPTION" | "ITEM-DESCRIPTION" => {
                                if let Some(m) = cur.as_mut() {
                                    m.description = Some(l.value.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                    materials.extend(cur);
                }
                Class::Header => match kw.as_str() {
                    "UNITS-BORE" => units.bore = r.head.value.clone(),
                    "UNITS-CO-ORDS" => units.coords = r.head.value.clone(),
                    "UNITS-WEIGHT" => units.weight = Some(r.head.value.clone()),
                    "UNITS-BOLT-DIA" => units.bolt_dia = Some(r.head.value.clone()),
                    "UNITS-BOLT-LENGTH" => units.bolt_length = Some(r.head.value.clone()),
                    _ => {}
                },
                Class::Pipeline => pipelines.push(Pipeline {
                    record: i,
                    reference: r.head.value.clone(),
                }),
                Class::Material => {
                    let (item_code, material_id) = match kw.as_str() {
                        "ITEM-CODE" => (
                            Some(r.head.value.clone()),
                            r.get("MATERIAL-IDENTIFIER").map(str::to_string),
                        ),
                        "MATERIAL-IDENTIFIER" => (
                            r.get("ITEM-CODE").map(str::to_string),
                            Some(r.head.value.clone()),
                        ),
                        _ => (r.get("ITEM-CODE").map(str::to_string), None),
                    };
                    materials.push(Material {
                        record: i,
                        item_code,
                        material_id,
                        description: r
                            .get("DESCRIPTION")
                            .or(r.get("ITEM-DESCRIPTION"))
                            .map(str::to_string),
                    });
                }
                Class::Component | Class::Other => {
                    let c = Self::component(i, r, pipelines.len().checked_sub(1));
                    // Annotations (messages, equipment, flow arrows, dimensions) carry co-ordinates but are not components.
                    let annotation = [
                        "MESSAGE",
                        "EQUIPMENT",
                        "FLOW-ARROW",
                        "DIMENSION",
                        "INFORMATION",
                        "TEXT",
                    ]
                    .iter()
                    .any(|p| kw.starts_with(p));
                    if class == Class::Component
                        || (!annotation
                            && (!c.end_points.is_empty()
                                || c.co_ords.is_some()
                                || c.branch1.is_some()))
                    {
                        class = Class::Component;
                        components.push(c);
                    }
                }
                _ => {}
            }
            classes.push(class);
        }
        // Fill descriptions from the MATERIALS section.
        for c in &mut components {
            if c.description.is_some() {
                continue;
            }
            c.description = materials
                .iter()
                .find(|m| {
                    (c.item_code.is_some() && m.item_code == c.item_code)
                        || (c.material_id.is_some() && m.material_id == c.material_id)
                })
                .and_then(|m| m.description.clone());
            if c.item_code.is_none() {
                c.item_code = materials
                    .iter()
                    .find(|m| c.material_id.is_some() && m.material_id == c.material_id)
                    .and_then(|m| m.item_code.clone());
            }
        }
        Pcf {
            doc,
            classes,
            units,
            pipelines,
            components,
            materials,
        }
    }

    fn component(i: usize, r: &Record, pipeline: Option<usize>) -> Component {
        let nonempty = |k: &str| r.get(k).filter(|v| !v.is_empty()).map(str::to_string);
        Component {
            record: i,
            kind: r.keyword().to_ascii_uppercase(),
            pipeline,
            end_points: r
                .get_all("END-POINT")
                .filter_map(|v| parse_point(v, true))
                .collect(),
            centre: r
                .get("CENTRE-POINT")
                .and_then(|v| parse_point(v, false))
                .map(|p| p.pos),
            branch1: r.get("BRANCH1-POINT").and_then(|v| parse_point(v, true)),
            branch2: r.get("BRANCH2-POINT").and_then(|v| parse_point(v, true)),
            co_ords: r.get("CO-ORDS").and_then(|v| parse_point(v, true)),
            skey: nonempty("SKEY"),
            item_code: nonempty("ITEM-CODE"),
            material_id: nonempty("MATERIAL-IDENTIFIER"),
            description: nonempty("ITEM-DESCRIPTION").or_else(|| nonempty("DESCRIPTION")),
            identifier: nonempty("COMPONENT-IDENTIFIER")
                .or_else(|| nonempty("UNIQUE-COMPONENT-IDENTIFIER"))
                .or_else(|| nonempty("UCI"))
                .or_else(|| nonempty("COMPONENT-IDENTIFIER-REF")),
            weight: r.get("WEIGHT").and_then(parse_num),
            continuation: r.has_flag("CONTINUATION"),
        }
    }

    pub fn record(&self, c: &Component) -> &Record {
        &self.doc.records[c.record]
    }

    /// Ordered attributes of a record (geometry lines excluded), duplicate keys suffixed `#n`.
    pub fn attributes(&self, record: usize) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for l in &self.doc.records[record].attrs {
            if l.key.is_empty() {
                continue;
            }
            let mut k = l.key.clone();
            let mut n = 2;
            while out.contains_key(&k) {
                k = format!("{}#{n}", l.key);
                n += 1;
            }
            out.insert(k, l.value.clone());
        }
        out
    }

    pub fn header_value(&self, key: &str) -> Option<&str> {
        self.doc
            .records
            .iter()
            .find(|r| r.keyword().eq_ignore_ascii_case(key))
            .map(|r| r.head.value.as_str())
    }

    /// Bounds over every component coordinate, in file units.
    pub fn bounds(&self) -> Option<(P3, P3)> {
        let mut it = self.components.iter().flat_map(|c| c.coords()).chain(
            self.doc
                .records
                .iter()
                .zip(&self.classes)
                .filter(|(_, c)| matches!(c, Class::EndPosition | Class::EndConnection))
                .filter_map(|(r, _)| {
                    r.get("CO-ORDS")
                        .or(r.get("END-POINT"))
                        .and_then(|v| parse_point(v, false))
                        .map(|p| p.pos)
                }),
        );
        let first = it.next()?;
        let (mut lo, mut hi) = (first, first);
        for p in it {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        Some((lo, hi))
    }

    /// Human bore label in file bore units: `4"` / `1-1/2"` for inch, `DN100` for mm.
    pub fn bore_label(&self, b: f64) -> String {
        if self.units.bore_is_inch() {
            let whole = b.trunc();
            let frac = b - whole;
            let frac_s = [
                (0.125, "1/8"),
                (0.25, "1/4"),
                (0.375, "3/8"),
                (0.5, "1/2"),
                (0.625, "5/8"),
                (0.75, "3/4"),
                (0.875, "7/8"),
            ]
            .iter()
            .find(|(v, _)| (frac - v).abs() < 0.01)
            .map(|(_, s)| *s);
            match (whole as i64, frac_s) {
                (0, Some(f)) => format!("{f}\""),
                (w, Some(f)) => format!("{w}-{f}\""),
                (w, None) if frac.abs() < 0.01 => format!("{w}\""),
                _ => format!("{b}\""),
            }
        } else if (b - b.round()).abs() < 0.01 {
            format!("DN{}", b.round() as i64)
        } else {
            format!("{b:.1}mm")
        }
    }

    pub fn end_records(&self) -> impl Iterator<Item = (usize, &Record)> {
        self.doc.records.iter().enumerate().filter(|(i, r)| {
            matches!(self.classes[*i], Class::EndPosition | Class::EndConnection)
                || r.has_flag("CONTINUATION")
        })
    }
}

/// Outside diameter (mm) for a nominal bore, from ASME B36.10 / ISO DN tables.
pub fn outside_diameter_mm(bore: f64, bore_inch: bool) -> f64 {
    // (NPS inch, DN, OD mm)
    const T: &[(f64, f64, f64)] = &[
        (0.125, 6.0, 10.3),
        (0.25, 8.0, 13.7),
        (0.375, 10.0, 17.1),
        (0.5, 15.0, 21.3),
        (0.75, 20.0, 26.7),
        (1.0, 25.0, 33.4),
        (1.25, 32.0, 42.2),
        (1.5, 40.0, 48.3),
        (2.0, 50.0, 60.3),
        (2.5, 65.0, 73.0),
        (3.0, 80.0, 88.9),
        (3.5, 90.0, 101.6),
        (4.0, 100.0, 114.3),
        (5.0, 125.0, 141.3),
        (6.0, 150.0, 168.3),
        (8.0, 200.0, 219.1),
        (10.0, 250.0, 273.0),
        (12.0, 300.0, 323.8),
        (14.0, 350.0, 355.6),
        (16.0, 400.0, 406.4),
        (18.0, 450.0, 457.0),
        (20.0, 500.0, 508.0),
        (24.0, 600.0, 610.0),
        (30.0, 750.0, 762.0),
        (36.0, 900.0, 914.0),
        (42.0, 1050.0, 1067.0),
        (48.0, 1200.0, 1219.0),
    ];
    if bore <= 0.0 {
        return 0.0;
    }
    let key = |t: &(f64, f64, f64)| if bore_inch { t.0 } else { t.1 };
    let best = T
        .iter()
        .min_by(|a, b| (key(a) - bore).abs().total_cmp(&(key(b) - bore).abs()))
        .unwrap();
    let rel = (key(best) - bore).abs() / bore;
    if rel < 0.08 {
        best.2
    } else if bore_inch {
        // A bore in inches that is not nominal (e.g. 203.2 written as mm-of-inches): scale.
        bore * 25.4 * 1.1
    } else {
        // Some exporters write the actual inside diameter in mm (e.g. 203.2 for 8"): match by inch.
        let as_inch = bore / 25.4;
        let b2 = T
            .iter()
            .min_by(|a, b| (a.0 - as_inch).abs().total_cmp(&(b.0 - as_inch).abs()))
            .unwrap();
        if (b2.0 - as_inch).abs() / as_inch < 0.05 {
            b2.2
        } else {
            bore * 1.1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_set_value_keeps_layout() {
        let mut l = Line::parse("    ITEM-CODE  CS300-1001\r\n".into());
        l.set_value("X-1");
        assert_eq!(l.raw, "    ITEM-CODE  X-1\r\n");
    }

    #[test]
    fn fractions() {
        assert_eq!(parse_num("1-1/2"), Some(1.5));
        assert_eq!(parse_num("3/4"), Some(0.75));
        assert_eq!(parse_num("4.0000"), Some(4.0));
    }

    #[test]
    fn od_table() {
        assert_eq!(outside_diameter_mm(4.0, true), 114.3);
        assert_eq!(outside_diameter_mm(100.0, false), 114.3);
        assert_eq!(outside_diameter_mm(203.2, false), 219.1);
    }
}
