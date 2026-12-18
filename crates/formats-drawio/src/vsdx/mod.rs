//! Microsoft Visio (.vsdx / .vsdm) through the MisterDiagram engine (MIT OR Apache-2.0):
//! its model for inspect/query/diff, its renderer for SVG/PNG, its writer for edits.

use crate::common::{self, write_rows_csv};
use crate::drawio::dom::escape;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use misterdiagram_engine::Session;
use misterdiagram_model::{Document, Page, Shape};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

pub struct Vsdx;

static INFO: FormatInfo = FormatInfo {
    id: "vsdx",
    name: "Microsoft Visio drawing (VSDX)",
    family: "diagram",
    extensions: &["vsdx", "vsdm", "vssx", "vstx", "vssm", "vstm"],
    used_for: "Visio flowcharts, network, floor-plan, P&ID and org diagrams: pages, shapes, masters, text, shape data and connectors",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["svg", "png", "pdf", "json", "csv", "drawio"],
};

const PX: f64 = 96.0; // px per inch (draw.io canvas units)

fn engine_err(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("vsdx: {e}"))
}

pub fn open_engine(path: &Path) -> Result<Session, FmtError> {
    let abs = std::path::absolute(path)?;
    let mut s = Session::new();
    s.execute("file.open", &json!({"path": abs.to_string_lossy()}))
        .map_err(engine_err)?;
    Ok(s)
}

/// A Visio drawing opened for reading: OOXML (.vsdx family) through the MisterDiagram engine,
/// legacy binary (.vsd family, OLE compound file) through libvisio-rs. Both map into [`VPage`].
pub enum Src {
    Engine(Box<Session>),
    Legacy(Box<Value>),
}

pub fn open(path: &Path) -> Result<Src, FmtError> {
    if formats::read_head(path)?.starts_with(&crate::vsd::CFB_MAGIC) {
        let doc = crate::vsd::parse(path)?;
        return Ok(Src::Legacy(Box::new(doc)));
    }
    Ok(Src::Engine(Box::new(open_engine(path)?)))
}

impl Src {
    pub fn pages(&self) -> Vec<VPage> {
        match self {
            Src::Engine(s) => pages(s.document()),
            Src::Legacy(doc) => crate::vsd::pages(doc),
        }
    }

    /// Document-level facts for inspect.
    fn extra(&self) -> Value {
        match self {
            Src::Engine(s) => {
                let doc = s.document();
                let masters: Vec<Value> = doc.masters.iter().map(|m| json!({"id": m.id, "name": if m.name_u.is_empty() { &m.name } else { &m.name_u }})).collect();
                json!({"format": "vsdx", "masters": masters, "styles": doc.styles.len(), "macros_removed": doc.macros_removed})
            }
            Src::Legacy(doc) => json!({
                "format": "vsd",
                "binary_version": doc.get("version"),
                "note": "legacy binary Visio: masters and Shape Data are not read; connector glue is inferred from where connector ends land",
            }),
        }
    }

    /// Write one page as svg / png (and pdf for OOXML).
    pub fn export(&mut self, page: &VPage, out: &Path, args: &Value) -> Result<(), FmtError> {
        match self {
            Src::Engine(s) => export(s, page, out, args),
            Src::Legacy(doc) => crate::vsd::export(doc, page, out, args),
        }
    }
}

/// Flattened shape with absolute geometry (inches, y down from page top).
#[derive(Debug, Clone)]
pub struct VShape {
    pub page: usize, // 1-based ordinal
    pub page_name: String,
    pub id: u32,
    pub name: String,
    pub parent: Option<u32>,
    pub master: Option<String>,
    pub kind: String, // shape | group | connector | foreign
    pub text: String,
    pub data: BTreeMap<String, String>,
    /// x, y (top-left, y down), w, h in inches.
    pub bounds: Option<[f64; 4]>,
    /// Connector end points (inches, y down).
    pub line: Option<[f64; 4]>,
    pub fill: Option<String>,
    pub line_color: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VConnection {
    pub page: usize,
    pub connector: u32,
    pub from: Option<u32>,
    pub to: Option<u32>,
}

pub struct VPage {
    pub ordinal: usize,
    pub name: String,
    pub background: bool,
    pub width: f64,
    pub height: f64,
    pub shapes: Vec<VShape>,
    pub connections: Vec<VConnection>,
    /// Page index in the source document (engine: ordinal; libvisio: its page index).
    pub source_index: usize,
}

fn cell_f(shape: &Shape, master: Option<&Shape>, name: &str) -> Option<f64> {
    let v = shape
        .sheet
        .cell(name)
        .and_then(|c| c.value.as_deref())
        .or_else(|| {
            master
                .and_then(|m| m.sheet.cell(name))
                .and_then(|c| c.value.as_deref())
        })?;
    v.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn cell_s<'a>(shape: &'a Shape, master: Option<&'a Shape>, name: &str) -> Option<&'a str> {
    shape
        .sheet
        .cell(name)
        .and_then(|c| c.value.as_deref())
        .or_else(|| {
            master
                .and_then(|m| m.sheet.cell(name))
                .and_then(|c| c.value.as_deref())
        })
}

fn clean_text(s: &str) -> String {
    s.replace(['\u{2028}', '\u{2029}', '\r'], "\n")
        .replace('\u{fffc}', "")
        .trim()
        .to_string()
}

fn shape_data(shape: &Shape, master: Option<&Shape>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for sh in master.into_iter().chain(std::iter::once(shape)) {
        for sec in sh
            .sheet
            .sections
            .iter()
            .filter(|s| s.name == "Property" && !s.deleted)
        {
            for row in sec.rows.iter().filter(|r| !r.deleted) {
                let key = row
                    .cells
                    .iter()
                    .find(|c| c.name == "Label")
                    .and_then(|c| c.value.clone())
                    .filter(|l| !l.is_empty())
                    .or_else(|| row.name.clone())
                    .unwrap_or_default();
                let val = row
                    .cells
                    .iter()
                    .find(|c| c.name == "Value")
                    .and_then(|c| c.value.clone())
                    .unwrap_or_default();
                if !key.is_empty() {
                    out.insert(key, val);
                }
            }
        }
    }
    out
}

struct Walk<'a> {
    doc: &'a Document,
    masters: HashMap<u32, &'a misterdiagram_model::Master>,
}

impl<'a> Walk<'a> {
    fn master_shape(
        &self,
        shape: &Shape,
        inherited: Option<&'a misterdiagram_model::Master>,
    ) -> (Option<&'a misterdiagram_model::Master>, Option<&'a Shape>) {
        let m = shape
            .master
            .and_then(|id| self.masters.get(&id).copied())
            .or(inherited);
        let Some(m) = m else { return (None, None) };
        let ms = match shape.master_shape {
            Some(msid) => find_shape(&m.shapes, msid),
            None if shape.master.is_some() => m.shapes.first(),
            None => None,
        };
        (Some(m), ms)
    }

    /// `origin`: absolute top-left of the parent's local frame (inches), `parent_h`: parent height (for y flip).
    #[allow(clippy::too_many_arguments)]
    fn shape(
        &self,
        out: &mut Vec<VShape>,
        page: (usize, &str),
        shape: &'a Shape,
        parent: Option<u32>,
        origin: (f64, f64),
        parent_h: f64,
        inherited: Option<&'a misterdiagram_model::Master>,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let (m, ms) = self.master_shape(shape, inherited);
        let text = shape
            .text
            .as_ref()
            .or(ms.and_then(|s| s.text.as_ref()))
            .map(|t| clean_text(&t.text()))
            .unwrap_or_default();
        let w = cell_f(shape, ms, "Width").unwrap_or(0.0);
        let h = cell_f(shape, ms, "Height").unwrap_or(0.0);
        let pin = (cell_f(shape, ms, "PinX"), cell_f(shape, ms, "PinY"));
        let loc = (
            cell_f(shape, ms, "LocPinX").unwrap_or(w / 2.0),
            cell_f(shape, ms, "LocPinY").unwrap_or(h / 2.0),
        );
        let bounds = match pin {
            (Some(px), Some(py)) => {
                let left = origin.0 + px - loc.0;
                let top = origin.1 + (parent_h - (py - loc.1) - h);
                Some([left, top, w, h])
            }
            _ => None,
        };
        let begin = (
            cell_f(shape, ms, "BeginX"),
            cell_f(shape, ms, "BeginY"),
            cell_f(shape, ms, "EndX"),
            cell_f(shape, ms, "EndY"),
        );
        let line = match begin {
            (Some(bx), Some(by), Some(ex), Some(ey)) => Some([
                origin.0 + bx,
                origin.1 + parent_h - by,
                origin.0 + ex,
                origin.1 + parent_h - ey,
            ]),
            _ => None,
        };
        let kind = if line.is_some() || cell_s(shape, ms, "ObjType") == Some("2") {
            "connector"
        } else if shape.shape_type.as_deref() == Some("Group") {
            "group"
        } else if shape.shape_type.as_deref() == Some("Foreign") {
            "foreign"
        } else {
            "shape"
        };
        let color = |n: &str| {
            cell_s(shape, ms, n)
                .filter(|v| v.starts_with('#'))
                .map(String::from)
        };
        out.push(VShape {
            page: page.0,
            page_name: page.1.to_string(),
            id: shape.id,
            name: if shape.name_u.is_empty() {
                shape.name.clone()
            } else {
                shape.name_u.clone()
            },
            parent,
            // Only instances name their master; sub-shapes inherit geometry but are not counted as one.
            master: m.filter(|_| shape.master.is_some()).map(|m| {
                if m.name_u.is_empty() {
                    m.name.clone()
                } else {
                    m.name_u.clone()
                }
            }),
            kind: kind.into(),
            text,
            data: shape_data(shape, ms),
            bounds,
            line,
            fill: color("FillForegnd"),
            line_color: color("LineColor"),
        });
        if let Some(b) = bounds {
            for child in shape.shapes.iter() {
                self.shape(
                    out,
                    page,
                    child,
                    Some(shape.id),
                    (b[0], b[1]),
                    h,
                    m,
                    depth + 1,
                );
            }
        }
    }
}

fn find_shape(shapes: &[Shape], id: u32) -> Option<&Shape> {
    for s in shapes {
        if s.id == id {
            return Some(s);
        }
        if let Some(f) = find_shape(&s.shapes, id) {
            return Some(f);
        }
    }
    None
}

fn page_cell(page: &Page, name: &str) -> Option<f64> {
    page.sheet
        .cell(name)
        .and_then(|c| c.value.as_deref())
        .and_then(|v| v.parse::<f64>().ok())
}

pub fn pages(doc: &Document) -> Vec<VPage> {
    let walk = Walk {
        doc,
        masters: doc.masters.iter().map(|m| (m.id, m)).collect(),
    };
    let _ = walk.doc;
    let mut out = vec![];
    for (ordinal0, (_, page)) in doc.page_order().enumerate() {
        let ordinal = ordinal0 + 1;
        let width = page_cell(page, "PageWidth").unwrap_or(8.5);
        let height = page_cell(page, "PageHeight").unwrap_or(11.0);
        let mut shapes = vec![];
        for s in page.shapes.iter() {
            walk.shape(
                &mut shapes,
                (ordinal, &page.name),
                s,
                None,
                (0.0, 0.0),
                height,
                None,
                0,
            );
        }
        let mut conns: BTreeMap<u32, VConnection> = BTreeMap::new();
        for c in page.connects.iter() {
            let e = conns.entry(c.from_sheet).or_insert(VConnection {
                page: ordinal,
                connector: c.from_sheet,
                from: None,
                to: None,
            });
            match c.from_cell.as_deref() {
                Some("BeginX") | Some("BeginY") => e.from = Some(c.to_sheet),
                Some("EndX") | Some("EndY") => e.to = Some(c.to_sheet),
                _ => {
                    if e.from.is_none() {
                        e.from = Some(c.to_sheet)
                    } else if e.to.is_none() && e.from != Some(c.to_sheet) {
                        e.to = Some(c.to_sheet)
                    }
                }
            }
        }
        out.push(VPage {
            ordinal,
            name: page.name.clone(),
            background: page.is_background(),
            width,
            height,
            shapes,
            connections: conns.into_values().collect(),
            source_index: ordinal,
        });
    }
    out
}

fn shape_json(s: &VShape) -> Value {
    let mut v = json!({"page": s.page_name, "page_index": s.page, "id": s.id, "name": s.name, "kind": s.kind, "text": s.text});
    let o = v.as_object_mut().unwrap();
    if let Some(m) = &s.master {
        o.insert("master".into(), json!(m));
    }
    if let Some(p) = s.parent {
        o.insert("parent".into(), json!(p));
    }
    if let Some(b) = s.bounds {
        o.insert("bounds_in".into(), json!(b.map(r3)));
    }
    if let Some(l) = s.line {
        o.insert("line_in".into(), json!(l.map(r3)));
    }
    if !s.data.is_empty() {
        o.insert("data".into(), json!(s.data));
    }
    v
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn select<'a>(pages: &'a [VPage], args: &Value) -> Result<Vec<&'a VPage>, FmtError> {
    match args.get("page") {
        None | Some(Value::Null) => Ok(pages.iter().collect()),
        Some(v) => Ok(vec![find_page(pages, v)?]),
    }
}

fn find_page<'a>(pages: &'a [VPage], v: &Value) -> Result<&'a VPage, FmtError> {
    let names = || {
        pages
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(i) = v.as_u64() {
        return pages.get((i as usize).wrapping_sub(1)).ok_or_else(|| {
            FmtError::Args(format!(
                "page {i} out of range (1..={}); pages: {}",
                pages.len(),
                names()
            ))
        });
    }
    let s = v
        .as_str()
        .ok_or_else(|| FmtError::Args("page must be a 1-based index or a page name".into()))?;
    pages
        .iter()
        .find(|p| p.name == s)
        .or_else(|| pages.iter().find(|p| p.name.eq_ignore_ascii_case(s)))
        .or_else(|| {
            s.parse::<usize>()
                .ok()
                .and_then(|i| pages.get(i.wrapping_sub(1)))
        })
        .ok_or_else(|| FmtError::Args(format!("no page named {s:?}; pages: {}", names())))
}

fn label(p: &VPage, id: u32) -> String {
    p.shapes
        .iter()
        .find(|s| s.id == id)
        .map(|s| {
            if s.text.is_empty() {
                s.name.clone()
            } else {
                s.text.clone()
            }
        })
        .unwrap_or_else(|| id.to_string())
}

fn resolve(p: &VPage, r: &str) -> Result<u32, FmtError> {
    if let Ok(id) = r.parse::<u32>()
        && p.shapes.iter().any(|s| s.id == id)
    {
        return Ok(id);
    }
    let l = r.to_lowercase();
    let exact: Vec<&VShape> = p
        .shapes
        .iter()
        .filter(|s| {
            s.kind != "connector" && (s.text.to_lowercase() == l || s.name.to_lowercase() == l)
        })
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0].id);
    }
    let sub: Vec<&VShape> = p
        .shapes
        .iter()
        .filter(|s| s.kind != "connector" && s.text.to_lowercase().contains(&l))
        .collect();
    match (exact.len(), sub.len()) {
        (0, 1) => Ok(sub[0].id),
        (0, 0) => Err(FmtError::Args(format!(
            "no shape with id, text or name {r:?} on page {:?}",
            p.name
        ))),
        _ => Err(FmtError::Args(format!(
            "{r:?} is ambiguous on page {:?}; use an id: {}",
            p.name,
            (if exact.is_empty() { sub } else { exact })
                .iter()
                .take(10)
                .map(|s| format!("{} ({:?})", s.id, s.text))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn adjacency(p: &VPage) -> HashMap<u32, Vec<(u32, u32, &'static str)>> {
    let mut adj: HashMap<u32, Vec<(u32, u32, &'static str)>> = HashMap::new();
    for c in &p.connections {
        if let (Some(a), Some(b)) = (c.from, c.to) {
            adj.entry(a).or_default().push((b, c.connector, "out"));
            adj.entry(b).or_default().push((a, c.connector, "in"));
        }
    }
    adj
}

/// Export one page with the engine renderer (svg, png or pdf).
fn export(s: &mut Session, page: &VPage, out: &Path, args: &Value) -> Result<(), FmtError> {
    let ext = formats::ext_of(out);
    let mut p = json!({"path": out.to_string_lossy(), "page": page.ordinal});
    if ext == "png" {
        // PNG exports crop to the drawing extent, so measure at scale 1 first, then hit the target width.
        let target = args
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(64, 8000) as f64;
        p["scale"] = json!(1.0);
        s.execute("file.export", &p)
            .map_err(|e| FmtError::Other(format!("vsdx render page {}: {e}", page.ordinal)))?;
        let natural = png_width(out)?.max(1) as f64;
        if (natural - target).abs() < 1.0 {
            return Ok(());
        }
        p["scale"] = json!((target / natural).clamp(0.01, 100.0));
    }
    s.execute("file.export", &p)
        .map_err(|e| FmtError::Other(format!("vsdx render page {}: {e}", page.ordinal)))?;
    Ok(())
}

fn png_width(p: &Path) -> Result<u32, FmtError> {
    let mut head = [0u8; 24];
    std::io::Read::read_exact(&mut std::fs::File::open(p)?, &mut head)?;
    Ok(u32::from_be_bytes([head[16], head[17], head[18], head[19]]))
}

const CSV_HEADERS: [&str; 13] = [
    "page",
    "id",
    "kind",
    "name",
    "master",
    "text",
    "parent",
    "x_in",
    "y_in",
    "width_in",
    "height_in",
    "connects",
    "data",
];

fn csv_rows(pages: &[&VPage]) -> Vec<Vec<String>> {
    let mut rows = vec![];
    for p in pages {
        let conn: HashMap<u32, &VConnection> =
            p.connections.iter().map(|c| (c.connector, c)).collect();
        for s in &p.shapes {
            let b = s
                .bounds
                .map(|b| b.map(|v| format!("{}", r3(v))))
                .unwrap_or_default();
            let c = conn
                .get(&s.id)
                .map(|c| {
                    format!(
                        "{} -> {}",
                        c.from.map(|x| x.to_string()).unwrap_or_default(),
                        c.to.map(|x| x.to_string()).unwrap_or_default()
                    )
                })
                .unwrap_or_default();
            rows.push(vec![
                p.name.clone(),
                s.id.to_string(),
                s.kind.clone(),
                s.name.clone(),
                s.master.clone().unwrap_or_default(),
                s.text.clone(),
                s.parent.map(|x| x.to_string()).unwrap_or_default(),
                b.first().cloned().unwrap_or_default(),
                b.get(1).cloned().unwrap_or_default(),
                b.get(2).cloned().unwrap_or_default(),
                b.get(3).cloned().unwrap_or_default(),
                c,
                if s.data.is_empty() {
                    String::new()
                } else {
                    serde_json::to_string(&s.data).unwrap_or_default()
                },
            ]);
        }
    }
    rows
}

/// Visio page -> uncompressed draw.io mxGraphModel diagram element (as XML text).
fn drawio_diagram(p: &VPage) -> String {
    let mut x = format!(
        "<diagram id=\"vsdx-page-{}\" name=\"{}\"><mxGraphModel dx=\"0\" dy=\"0\" grid=\"1\" gridSize=\"10\" pageWidth=\"{}\" pageHeight=\"{}\"><root><mxCell id=\"0\"/><mxCell id=\"1\" parent=\"0\"/>",
        p.ordinal,
        escape(&p.name),
        (p.width * PX).round(),
        (p.height * PX).round()
    );
    let conn: HashMap<u32, &VConnection> = p.connections.iter().map(|c| (c.connector, c)).collect();
    let ids: HashSet<u32> = p.shapes.iter().map(|s| s.id).collect();
    for s in &p.shapes {
        let cid = format!("v{}", s.id);
        let parent = s
            .parent
            .filter(|pid| p.shapes.iter().any(|q| q.id == *pid && q.kind == "group"))
            .map(|pid| format!("v{pid}"))
            .unwrap_or_else(|| "1".into());
        let mut style = String::new();
        if let Some(f) = &s.fill {
            style.push_str(&format!("fillColor={f};"));
        }
        if let Some(l) = &s.line_color {
            style.push_str(&format!("strokeColor={l};"));
        }
        let value = escape(&s.text).replace("&#10;", "&lt;br&gt;");
        if s.kind == "connector" {
            let c = conn.get(&s.id);
            let src = c.and_then(|c| c.from).filter(|i| ids.contains(i));
            let dst = c.and_then(|c| c.to).filter(|i| ids.contains(i));
            let mut e = format!(
                "<mxCell id=\"{cid}\" value=\"{value}\" style=\"edgeStyle=orthogonalEdgeStyle;rounded=0;html=1;endArrow=classic;{style}\" edge=\"1\" parent=\"1\""
            );
            if let Some(a) = src {
                e.push_str(&format!(" source=\"v{a}\""));
            }
            if let Some(b) = dst {
                e.push_str(&format!(" target=\"v{b}\""));
            }
            e.push_str("><mxGeometry relative=\"1\" as=\"geometry\">");
            if let Some(l) = s.line {
                e.push_str(&format!(
                    "<mxPoint x=\"{}\" y=\"{}\" as=\"sourcePoint\"/><mxPoint x=\"{}\" y=\"{}\" as=\"targetPoint\"/>",
                    r3(l[0] * PX),
                    r3(l[1] * PX),
                    r3(l[2] * PX),
                    r3(l[3] * PX)
                ));
            }
            e.push_str("</mxGeometry></mxCell>");
            x.push_str(&e);
            continue;
        }
        let Some(b) = s.bounds else { continue };
        let m = s.master.as_deref().unwrap_or("").to_lowercase();
        let base = if s.kind == "group" {
            "group;".to_string()
        } else if m.contains("ellipse")
            || m.contains("circle")
            || m.contains("connector") && m.contains("on-page")
        {
            "ellipse;whiteSpace=wrap;html=1;".into()
        } else if m.contains("decision") || m.contains("diamond") {
            "rhombus;whiteSpace=wrap;html=1;".into()
        } else if m.contains("start/end") || m.contains("terminator") {
            "rounded=1;arcSize=50;whiteSpace=wrap;html=1;".into()
        } else if m == "data" || m.contains("parallelogram") {
            "shape=parallelogram;whiteSpace=wrap;html=1;".into()
        } else if m.contains("document") {
            "shape=document;whiteSpace=wrap;html=1;".into()
        } else if m.contains("database") || m.contains("cylinder") {
            "shape=cylinder3;whiteSpace=wrap;html=1;".into()
        } else if m.contains("rounded") {
            "rounded=1;whiteSpace=wrap;html=1;".into()
        } else {
            "rounded=0;whiteSpace=wrap;html=1;".into()
        };
        // Children of groups use group-relative coordinates.
        let (ox, oy) = s
            .parent
            .and_then(|pid| p.shapes.iter().find(|q| q.id == pid && q.kind == "group"))
            .and_then(|g| g.bounds)
            .map(|g| (g[0], g[1]))
            .unwrap_or((0.0, 0.0));
        let mut data_attrs = String::new();
        for (k, v) in &s.data {
            let key: String = k
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !key.is_empty()
                && key.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && !matches!(key.as_str(), "id" | "label" | "placeholders")
            {
                data_attrs.push_str(&format!(" {key}=\"{}\"", escape(v)));
            }
        }
        let geom = format!(
            "<mxGeometry x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" as=\"geometry\"/>",
            r3((b[0] - ox) * PX),
            r3((b[1] - oy) * PX),
            r3(b[2] * PX),
            r3(b[3] * PX)
        );
        if data_attrs.is_empty() {
            x.push_str(&format!("<mxCell id=\"{cid}\" value=\"{value}\" style=\"{base}{style}\" vertex=\"1\" parent=\"{parent}\">{geom}</mxCell>"));
        } else {
            x.push_str(&format!(
                "<UserObject label=\"{value}\" id=\"{cid}\"{data_attrs}><mxCell style=\"{base}{style}\" vertex=\"1\" parent=\"{parent}\">{geom}</mxCell></UserObject>"
            ));
        }
    }
    x.push_str("</root></mxGraphModel></diagram>");
    x
}

fn page_arg_schema() -> Value {
    json!({"description": "Page: 1-based index (foreground pages first, then backgrounds) or page name. Omit for all pages.", "oneOf": [{"type": "integer", "minimum": 1}, {"type": "string"}]})
}

fn shape_sig(s: &VShape) -> Value {
    json!({
        "text": s.text, "master": s.master, "name": s.name, "kind": s.kind,
        "bounds_in": s.bounds.map(|b| b.map(r3)), "line_in": s.line.map(|b| b.map(r3)),
        "data": s.data, "fill": s.fill, "line_color": s.line_color, "parent": s.parent,
    })
}

impl Format for Vsdx {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(b"PK\x03\x04") {
            return 0;
        }
        let has = |n: &[u8]| head.windows(n.len()).any(|w| w == n);
        if has(b"visio/") {
            return 90;
        }
        if INFO.extensions.contains(&formats::ext_of(path).as_str()) {
            60
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "page": page_arg_schema(),
                "text": {"type": "boolean", "default": true, "description": "List every shape text (capped by max_rows)."}
            }, "additionalProperties": false}),
            Op::Query => {
                json!({"type": "object", "description": "Filter shapes (filters AND together), or ask connectivity with `neighbors` / `path`.", "properties": {
                "page": page_arg_schema(),
                "id": {"type": "integer", "description": "Page-scoped shape id."},
                "kind": {"type": "string", "enum": ["shape", "group", "connector", "foreign", "any"], "default": "any"},
                "text": {"type": "string", "description": "Case-insensitive substring of the shape text."},
                "text_regex": {"type": "string", "description": "Regex over the shape text."},
                "master": {"type": "string", "description": "Case-insensitive substring of the master (stencil) name, e.g. \"Process\", \"Decision\"."},
                "data": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Shape Data label -> value that must match (\"*\" = present, values compared case-insensitively)."},
                "neighbors": {"type": "string", "description": "Shapes glued by connectors to this shape (id, exact text/name, or unique text substring)."},
                "path": {"type": "object", "description": "Shortest connector path between two shapes.", "properties": {
                    "from": {"type": "string"}, "to": {"type": "string"}, "directed": {"type": "boolean", "default": false}
                }, "required": ["from", "to"]},
                "csv": {"type": "boolean", "default": false, "description": "Also write the rows as CSV (always above 50 rows)."}
            }, "additionalProperties": false})
            }
            Op::Render => json!({"type": "object", "properties": {
                "page": page_arg_schema(),
                "width": {"type": "integer", "minimum": 64, "maximum": 8000, "default": 1600, "description": "PNG width in pixels."},
                "svg": {"type": "boolean", "default": true, "description": "Also write the SVG."}
            }, "additionalProperties": false}),
            Op::Convert => {
                json!({"type": "object", "description": "to = svg | png | pdf (per page, engine renderer) | json (pages, shapes, connections) | csv (one row per shape) | drawio (pages as draw.io diagrams: shapes as vertices with text, colours and shape data, connectors as edges).", "properties": {
                "page": page_arg_schema(),
                "width": {"type": "integer", "minimum": 64, "maximum": 8000, "description": "PNG width in pixels."}
            }, "additionalProperties": false})
            }
            Op::Diff => {
                json!({"type": "object", "description": "Compare two Visio files: pages matched by name (else position), shapes by page-scoped id: text, master, geometry, shape data, colours, connections. Before/after PNGs of the first changed page.", "properties": {
                "page": page_arg_schema(),
                "width": {"type": "integer", "minimum": 64, "maximum": 8000, "description": "PNG width."},
                "images": {"type": "boolean", "default": true}
            }, "additionalProperties": false})
            }
            Op::Edit => {
                json!({"type": "object", "description": "Apply ops in order with the MisterDiagram engine and save a copy as .vsdx (macros of .vsdm are not kept).", "properties": {
                    "ops": {"type": "array", "items": {"oneOf": [
                        {"type": "object", "description": "Replace a shape's text.", "properties": {
                            "op": {"const": "set_text"}, "page": {"description": "1-based page or name (default: page holding the match)."},
                            "id": {"type": "integer", "description": "Page-scoped shape id."}, "match": {"type": "string", "description": "Case-insensitive text substring identifying one shape."},
                            "text": {"type": "string"}}, "required": ["op", "text"]},
                        {"type": "object", "description": "Set a Shape Data value (row name without the Prop. prefix, or its label). Creates a string row when absent.", "properties": {
                            "op": {"const": "set_data"}, "page": {}, "id": {"type": "integer"}, "match": {"type": "string"},
                            "name": {"type": "string"}, "value": {"description": "String or number."}}, "required": ["op", "name", "value"]},
                        {"type": "object", "description": "Set fill colour.", "properties": {
                            "op": {"const": "set_fill"}, "page": {}, "id": {"type": "integer"}, "match": {"type": "string"}, "color": {"type": "string", "pattern": "^#[0-9A-Fa-f]{6}$"}}, "required": ["op", "color"]},
                        {"type": "object", "description": "Delete a shape.", "properties": {"op": {"const": "delete"}, "page": {}, "id": {"type": "integer"}, "match": {"type": "string"}}, "required": ["op"]}
                    ]}},
                    "out": {"type": "string", "description": "Output path (default <stem>.edited.vsdx next to the input)."},
                    "in_place": {"type": "boolean", "default": false}
                }})
            }
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let s = open(path)?;
        let all = s.pages();
        let sel = select(&all, args)?;
        let want_text = args.get("text").and_then(Value::as_bool).unwrap_or(true);
        let mut truncated = false;
        let mut texts = vec![];
        let mut data_fields: BTreeMap<String, usize> = BTreeMap::new();
        let mut page_json = vec![];
        for p in &sel {
            ctx.check_deadline()?;
            let mut by_master: BTreeMap<String, usize> = BTreeMap::new();
            let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
            for sh in &p.shapes {
                *kinds.entry(sh.kind.as_str()).or_default() += 1;
                if sh.master.is_some() || sh.parent.is_none() {
                    *by_master
                        .entry(sh.master.clone().unwrap_or_else(|| "(no master)".into()))
                        .or_default() += 1;
                }
                for k in sh.data.keys() {
                    *data_fields.entry(k.clone()).or_default() += 1;
                }
                if want_text && !sh.text.is_empty() {
                    if texts.len() < ctx.max_rows {
                        texts.push(json!({"page": p.name, "id": sh.id, "master": sh.master, "text": sh.text}));
                    } else {
                        truncated = true;
                    }
                }
            }
            let conns: Vec<Value> = p
                .connections
                .iter()
                .take(ctx.max_rows)
                .map(|c| json!({"connector": c.connector, "from": c.from, "from_label": c.from.map(|i| label(p, i)), "to": c.to, "to_label": c.to.map(|i| label(p, i))}))
                .collect();
            truncated |= p.connections.len() > ctx.max_rows;
            page_json.push(json!({
                "index": p.ordinal, "name": p.name, "background": p.background,
                "size_in": [r3(p.width), r3(p.height)],
                "shapes": p.shapes.len(), "top_level_shapes": p.shapes.iter().filter(|s| s.parent.is_none()).count(),
                "kinds": kinds, "by_master": by_master, "connections": conns,
            }));
        }
        let mut summary = json!({
            "page_count": all.len(),
            "pages": page_json,
            "texts": texts,
            "data_fields": data_fields,
            "units": "inches; bounds are [x, y, width, height] from the page's top-left, y down",
        });
        if let (Some(o), Value::Object(e)) = (summary.as_object_mut(), s.extra()) {
            o.extend(e);
        }
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let s = open(path)?;
        let all = s.pages();
        let sel = select(&all, args)?;
        let stem = common::stem(path);
        if let Some(n) = args.get("neighbors").and_then(Value::as_str) {
            let mut rows = vec![];
            let mut found = false;
            for p in &sel {
                let Ok(id) = resolve(p, n) else { continue };
                found = true;
                for (o, c, dir) in adjacency(p).get(&id).into_iter().flatten() {
                    rows.push(json!({"page": p.name, "shape": id, "shape_label": label(p, id), "neighbor": o, "neighbor_label": label(p, *o), "connector": c, "connector_text": label(p, *c), "direction": dir}));
                }
            }
            if !found {
                return Err(FmtError::Args(format!(
                    "no shape {n:?} found (by id, text or name)"
                )));
            }
            return Ok(common::rows_result(
                ctx,
                &stem,
                json!({"neighbors_of": n}),
                rows,
                args,
            ));
        }
        if let Some(pq) = args.get("path") {
            let from = pq
                .get("from")
                .and_then(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| v.as_u64().map(|x| x.to_string()))
                })
                .ok_or_else(|| FmtError::Args("path.from required".into()))?;
            let to = pq
                .get("to")
                .and_then(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| v.as_u64().map(|x| x.to_string()))
                })
                .ok_or_else(|| FmtError::Args("path.to required".into()))?;
            let directed = pq.get("directed").and_then(Value::as_bool).unwrap_or(false);
            let mut err = None;
            for p in &sel {
                let (a, b) = match (resolve(p, &from), resolve(p, &to)) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => {
                        err = Some(e);
                        continue;
                    }
                };
                let adj = adjacency(p);
                let mut prev: HashMap<u32, (u32, u32)> = HashMap::new();
                let mut seen = HashSet::from([a]);
                let mut q = VecDeque::from([a]);
                while let Some(cur) = q.pop_front() {
                    if cur == b {
                        break;
                    }
                    for (n, c, dir) in adj.get(&cur).into_iter().flatten() {
                        if directed && *dir != "out" {
                            continue;
                        }
                        if seen.insert(*n) {
                            prev.insert(*n, (cur, *c));
                            q.push_back(*n);
                        }
                    }
                }
                if !seen.contains(&b) {
                    return Ok(OpResult {
                        summary: json!({"page": p.name, "from": a, "to": b, "connected": false}),
                        ..Default::default()
                    });
                }
                let mut steps = vec![];
                let mut cur = b;
                while let Some((pr, c)) = prev.get(&cur) {
                    steps.push(json!({"from": pr, "from_label": label(p, *pr), "connector": c, "to": cur, "to_label": label(p, cur)}));
                    cur = *pr;
                }
                steps.reverse();
                return Ok(OpResult {
                    summary: json!({"page": p.name, "from": a, "to": b, "connected": true, "hops": steps.len(), "steps": steps}),
                    ..Default::default()
                });
            }
            return Err(err.unwrap_or_else(|| FmtError::Args("no pages".into())));
        }
        let id = args.get("id").and_then(Value::as_u64);
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("any");
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let re = args
            .get("text_regex")
            .and_then(Value::as_str)
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| FmtError::Args(format!("text_regex: {e}")))?;
        let master = args
            .get("master")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let data = args.get("data").and_then(Value::as_object);
        let mut rows = vec![];
        let mut hits: Vec<(&VPage, &VShape)> = vec![];
        for p in &sel {
            for sh in &p.shapes {
                if id.is_some_and(|i| i != sh.id as u64)
                    || (kind != "any" && kind != sh.kind)
                    || text
                        .as_ref()
                        .is_some_and(|t| !sh.text.to_lowercase().contains(t))
                    || re.as_ref().is_some_and(|r| !r.is_match(&sh.text))
                    || master.as_ref().is_some_and(|m| {
                        !sh.master
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(m)
                    })
                    || data.is_some_and(|d| {
                        !d.iter().all(|(k, v)| {
                            let want = v
                                .as_str()
                                .map(String::from)
                                .unwrap_or_else(|| v.to_string());
                            sh.data
                                .iter()
                                .find(|(dk, _)| dk.eq_ignore_ascii_case(k))
                                .is_some_and(|(_, have)| {
                                    want == "*" || have.eq_ignore_ascii_case(&want)
                                })
                        })
                    })
                {
                    continue;
                }
                rows.push(shape_json(sh));
                hits.push((p, sh));
            }
        }
        let n = hits.len();
        let mut res = common::rows_result(ctx, &stem, json!({"filters": args}), rows, args);
        if n > 50 || args.get("csv").and_then(Value::as_bool) == Some(true) {
            let all_rows = csv_rows(&sel);
            let keep: HashSet<(usize, u32)> = hits.iter().map(|(p, s)| (p.ordinal, s.id)).collect();
            let rows: Vec<Vec<String>> = sel
                .iter()
                .flat_map(|p| p.shapes.iter().map(move |s| (p.ordinal, s.id)))
                .zip(all_rows)
                .filter(|(k, _)| keep.contains(k))
                .map(|(_, r)| r)
                .collect();
            res.outputs.push(write_rows_csv(
                ctx,
                &format!("{stem}-query"),
                &CSV_HEADERS,
                &rows,
            )?);
        }
        Ok(res)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut s = open(path)?;
        let all = s.pages();
        let sel = select(&all, args)?;
        let stem = common::stem(path);
        let want_svg = args.get("svg").and_then(Value::as_bool).unwrap_or(true);
        let mut outputs = vec![];
        for p in &sel {
            ctx.check_deadline()?;
            let base = format!("{stem}-{}", common::slug(&p.name));
            let role = format!("page-{}", p.ordinal);
            if want_svg {
                let out = ctx.out_path(&base, "svg");
                s.export(p, &out, args)?;
                outputs.push(Output::file(out).with_role(role.clone()));
            }
            let out = ctx.out_path(&base, "png");
            s.export(p, &out, args)?;
            outputs.push(Output::file(out).with_role(role));
        }
        Ok(OpResult {
            summary: json!({"pages": sel.iter().map(|p| json!({"index": p.ordinal, "name": p.name, "shapes": p.shapes.len()})).collect::<Vec<_>>()}),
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
        let mut warnings: Vec<String> = vec![];
        let mut s = open(path)?;
        let all = s.pages();
        let sel = select(&all, args)?;
        let stem = common::stem(path);
        let mut outputs = vec![];
        match to {
            "svg" | "png" | "pdf" => {
                for p in &sel {
                    ctx.check_deadline()?;
                    let out = ctx.out_path(&format!("{stem}-{}", common::slug(&p.name)), to);
                    s.export(p, &out, args)?;
                    outputs.push(Output::file(out).with_role(format!("page-{}", p.ordinal)));
                }
            }
            "json" => {
                let v = json!({"pages": sel.iter().map(|p| json!({
                    "index": p.ordinal, "name": p.name, "background": p.background, "size_in": [p.width, p.height],
                    "shapes": p.shapes.iter().map(shape_json).collect::<Vec<_>>(),
                    "connections": p.connections.iter().map(|c| json!({"connector": c.connector, "from": c.from, "to": c.to})).collect::<Vec<_>>(),
                })).collect::<Vec<_>>()});
                let out = ctx.out_path(&stem, "json");
                std::fs::write(
                    &out,
                    serde_json::to_vec_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                outputs.push(Output::file(out));
            }
            "csv" => outputs.push(write_rows_csv(ctx, &stem, &CSV_HEADERS, &csv_rows(&sel))?),
            "drawio" => {
                let mut x = String::from(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<mxfile host=\"theuth\" compressed=\"false\">",
                );
                for p in sel.iter().filter(|p| !p.background) {
                    x.push_str(&drawio_diagram(p));
                }
                x.push_str("</mxfile>\n");
                crate::drawio::decode::load_bytes(x.as_bytes())?;
                let out = ctx.out_path(&stem, "drawio");
                std::fs::write(&out, x)?;
                outputs.push(Output::file(out));
            }
            "vsdx" => {
                let (o, w) = to_vsdx(ctx, &stem, &sel)?;
                warnings = w;
                outputs.push(o);
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "visio -> {other}; targets: svg, png, pdf (vsdx only), json, csv, drawio, vsdx"
                )));
            }
        }
        Ok(OpResult {
            summary: json!({"to": to, "pages": sel.len(), "files": outputs.len(), "warnings": warnings}),
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut sa = open(a)?;
        let mut sb = open(b)?;
        let pa_all = sa.pages();
        let pb_all = sb.pages();
        let only = args
            .get("page")
            .map(|v| find_page(&pa_all, v))
            .transpose()?
            .map(|p| p.ordinal);
        let mut page_diffs = vec![];
        let mut first: Option<(usize, usize)> = None;
        let (mut na, mut nr, mut nc) = (0, 0, 0);
        let mut matched = HashSet::new();
        for pa in &pa_all {
            if only.is_some_and(|o| o != pa.ordinal) {
                continue;
            }
            let Some(pb) = pb_all
                .iter()
                .find(|p| p.name == pa.name && !matched.contains(&p.ordinal))
                .or_else(|| {
                    pb_all
                        .get(pa.ordinal - 1)
                        .filter(|p| !matched.contains(&p.ordinal))
                })
            else {
                page_diffs.push(json!({"page": pa.name, "status": "removed"}));
                continue;
            };
            matched.insert(pb.ordinal);
            let ma: BTreeMap<u32, &VShape> = pa.shapes.iter().map(|s| (s.id, s)).collect();
            let mb: BTreeMap<u32, &VShape> = pb.shapes.iter().map(|s| (s.id, s)).collect();
            let ca: HashMap<u32, (Option<u32>, Option<u32>)> = pa
                .connections
                .iter()
                .map(|c| (c.connector, (c.from, c.to)))
                .collect();
            let cb: HashMap<u32, (Option<u32>, Option<u32>)> = pb
                .connections
                .iter()
                .map(|c| (c.connector, (c.from, c.to)))
                .collect();
            let (mut added, mut removed, mut changed) = (vec![], vec![], vec![]);
            for (id, s) in &ma {
                match mb.get(id) {
                    None => removed.push(
                        json!({"id": id, "kind": s.kind, "master": s.master, "text": s.text}),
                    ),
                    Some(t) => {
                        let (x, y) = (shape_sig(s), shape_sig(t));
                        let mut ch = vec![];
                        for (k, v) in x.as_object().unwrap() {
                            if y[k] != *v {
                                ch.push(json!({"field": k, "before": v, "after": y[k]}));
                            }
                        }
                        if ca.get(id) != cb.get(id) {
                            ch.push(json!({"field": "connects", "before": ca.get(id).map(|c| [c.0, c.1]), "after": cb.get(id).map(|c| [c.0, c.1])}));
                        }
                        if !ch.is_empty() {
                            changed.push(json!({"id": id, "text": t.text, "changes": ch}));
                        }
                    }
                }
            }
            for (id, s) in &mb {
                if !ma.contains_key(id) {
                    added.push(
                        json!({"id": id, "kind": s.kind, "master": s.master, "text": s.text}),
                    );
                }
            }
            let any = !(added.is_empty() && removed.is_empty() && changed.is_empty());
            if any && first.is_none() {
                first = Some((pa.ordinal, pb.ordinal));
            }
            na += added.len();
            nr += removed.len();
            nc += changed.len();
            let cap = |v: Vec<Value>| v.into_iter().take(ctx.max_rows).collect::<Vec<_>>();
            page_diffs.push(json!({"page": pa.name, "status": if any { "changed" } else { "unchanged" }, "renamed_to": (pa.name != pb.name).then(|| pb.name.clone()), "added": cap(added), "removed": cap(removed), "changed": cap(changed)}));
        }
        let pages_added: Vec<Value> = pb_all
            .iter()
            .filter(|p| !matched.contains(&p.ordinal) && only.is_none())
            .map(|p| json!({"page": p.name, "shapes": p.shapes.len()}))
            .collect();
        let mut outputs = vec![];
        if args.get("images").and_then(Value::as_bool).unwrap_or(true)
            && let Some((ia, ib)) = first
        {
            // Render both through the page canvas (SVG) so the pair shares one frame, outline the
            // removed (red), added (green) and changed (amber) shapes, then rasterise.
            let width = args
                .get("width")
                .and_then(Value::as_u64)
                .unwrap_or(1600)
                .clamp(64, 8000) as u32;
            let (pa, pb) = (&pa_all[ia - 1], &pb_all[ib - 1]);
            let (marks_a, marks_b) = diff_marks(pa, pb);
            for (src, page, path, role, marks) in [
                (&mut sa, pa, a, "before", marks_a),
                (&mut sb, pb, b, "after", marks_b),
            ] {
                let svg: PathBuf = ctx.out_path(&format!("{}-{role}", common::stem(path)), "svg");
                src.export(page, &svg, args)?;
                let marked = overlay(&std::fs::read_to_string(&svg)?, page, &marks);
                std::fs::write(&svg, &marked)?;
                let png = svg.with_extension("png");
                formats::render::svg_to_png(&marked, &png, width)?;
                outputs.push(Output::file(png).with_role(role));
            }
        }
        Ok(OpResult {
            summary: json!({
                "identical": na + nr + nc == 0 && pages_added.is_empty() && page_diffs.iter().all(|p| p["status"] == "unchanged"),
                "counts": {"added": na, "removed": nr, "changed": nc},
                "pages": page_diffs, "pages_added": pages_added,
            }),
            outputs,
            truncated: false,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ops: Vec<Value> = match args.get("ops") {
            Some(Value::Array(a)) if !a.is_empty() => a.clone(),
            Some(_) => return Err(FmtError::Args("ops must be a non-empty array".into())),
            None if args.get("op").is_some() => vec![args.clone()],
            None => {
                return Err(FmtError::Args(
                    "give `ops` (array) or a single op with \"op\"".into(),
                ));
            }
        };
        let mut s = open_engine(path)?;
        let mut applied = vec![];
        for op in &ops {
            let kind = op
                .get("op")
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args("each op needs \"op\"".into()))?;
            let all = pages(s.document());
            let (page, id) = target(&all, op)?;
            let p = json!({"page": page, "id": id});
            let (cmd, params) = match kind {
                "set_text" => (
                    "shape.text",
                    merge(
                        p,
                        json!({"text": op.get("text").and_then(Value::as_str).ok_or_else(|| FmtError::Args("set_text needs text".into()))?}),
                    ),
                ),
                "set_fill" => (
                    "format.fill",
                    merge(
                        p,
                        json!({"color": op.get("color").and_then(Value::as_str).ok_or_else(|| FmtError::Args("set_fill needs color".into()))?}),
                    ),
                ),
                "delete" => ("shape.delete", p),
                "set_data" => {
                    let name = op
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| FmtError::Args("set_data needs name".into()))?;
                    let value = op
                        .get("value")
                        .cloned()
                        .ok_or_else(|| FmtError::Args("set_data needs value".into()))?;
                    let row = data_row(s.document(), page, id, name);
                    if row.is_none() {
                        s.execute(
                            "shape.data.define",
                            &merge(
                                p.clone(),
                                json!({"name": data_row_name(name), "label": name, "type": 0}),
                            ),
                        )
                        .map_err(|e| FmtError::Other(format!("define data row {name:?}: {e}")))?;
                    }
                    let value = match (&value, row.as_ref().map(|r| r.1)) {
                        (Value::Number(n), Some(0) | None) => json!(n.to_string()),
                        _ => value,
                    };
                    (
                        "shape.data.set",
                        merge(
                            p,
                            json!({"name": row.map(|r| r.0).unwrap_or_else(|| data_row_name(name)), "value": value}),
                        ),
                    )
                }
                other => {
                    return Err(FmtError::Args(format!(
                        "unknown op {other:?}; ops: set_text, set_data, set_fill, delete"
                    )));
                }
            };
            let r = s
                .execute(cmd, &params)
                .map_err(|e| FmtError::Other(format!("{kind} on shape {id} (page {page}): {e}")))?;
            applied.push(json!({"op": kind, "page": page, "id": id, "result": r}));
        }
        let mut out = formats::edit_target(path, args);
        if formats::ext_of(&out) != "vsdx" {
            if args.get("in_place").and_then(Value::as_bool) == Some(true)
                && args.get("out").is_none()
            {
                return Err(FmtError::Args(
                    "in_place is only supported for .vsdx (the engine writes .vsdx)".into(),
                ));
            }
            out = out.with_extension("vsdx");
        }
        let abs = std::path::absolute(&out)?;
        let saved = s
            .execute("file.save", &json!({"path": abs.to_string_lossy()}))
            .map_err(|e| FmtError::Other(format!("save: {e}")))?;
        Ok(OpResult {
            summary: json!({"written": abs, "applied": applied, "save": saved}),
            outputs: vec![Output::file(abs)],
            truncated: false,
        })
    }
}

fn merge(mut a: Value, b: Value) -> Value {
    if let (Some(x), Value::Object(y)) = (a.as_object_mut(), b) {
        x.extend(y);
    }
    a
}

fn data_row_name(label: &str) -> String {
    let s: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if s.is_empty() { "Data".into() } else { s }
}

/// Existing Shape Data row (row name, type) matching `name` by row name or label.
fn data_row(doc: &Document, page: usize, id: u32, name: &str) -> Option<(String, u32)> {
    let (_, pg) = doc.page_order().nth(page - 1)?;
    let shape = find_shape(&pg.shapes, id)?;
    let masters: HashMap<u32, &misterdiagram_model::Master> =
        doc.masters.iter().map(|m| (m.id, m)).collect();
    let ms = shape
        .master
        .and_then(|m| masters.get(&m))
        .and_then(|m| match shape.master_shape {
            Some(x) => find_shape(&m.shapes, x),
            None => m.shapes.first(),
        });
    for sh in std::iter::once(shape).chain(ms) {
        for sec in sh.sheet.sections.iter().filter(|s| s.name == "Property") {
            for row in &sec.rows {
                let rn = row.name.clone().unwrap_or_default();
                let lab = row
                    .cells
                    .iter()
                    .find(|c| c.name == "Label")
                    .and_then(|c| c.value.clone())
                    .unwrap_or_default();
                if rn.eq_ignore_ascii_case(name) || lab.eq_ignore_ascii_case(name) {
                    let ty = row
                        .cells
                        .iter()
                        .find(|c| c.name == "Type")
                        .and_then(|c| c.value.as_deref())
                        .and_then(|v| v.parse::<f64>().ok())
                        .unwrap_or(0.0) as u32;
                    return Some((rn, ty));
                }
            }
        }
    }
    None
}

/// (1-based page ordinal, shape id) for an edit op's id/match/page.
fn target(all: &[VPage], op: &Value) -> Result<(usize, u32), FmtError> {
    let pages: Vec<&VPage> = match op.get("page") {
        None | Some(Value::Null) => all.iter().collect(),
        Some(v) => vec![find_page(all, v)?],
    };
    if let Some(id) = op.get("id").and_then(Value::as_u64) {
        let hits: Vec<usize> = pages
            .iter()
            .filter(|p| p.shapes.iter().any(|s| s.id as u64 == id))
            .map(|p| p.ordinal)
            .collect();
        return match hits.as_slice() {
            [p] => Ok((*p, id as u32)),
            [] => Err(FmtError::Args(format!("no shape id {id}"))),
            _ => Err(FmtError::Args(format!(
                "shape id {id} exists on pages {hits:?}; pass page"
            ))),
        };
    }
    let m = op
        .get("match")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("op needs id or match".into()))?;
    let mut hits = vec![];
    let mut err = None;
    for p in &pages {
        match resolve(p, m) {
            Ok(id) => hits.push((p.ordinal, id)),
            Err(e) => err = Some(e),
        }
    }
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err(err.unwrap_or_else(|| FmtError::Args(format!("no shape matches {m:?}")))),
        _ => Err(FmtError::Args(format!(
            "{m:?} matches shapes on several pages {:?}; pass page",
            hits.iter().map(|h| h.0).collect::<Vec<_>>()
        ))),
    }
}

const RED: &str = "#d32f2f";
const GREEN: &str = "#2e7d32";
const AMBER: &str = "#ef8f00";

/// Box of a shape (or connector line) in page inches, y down.
fn mark_box(s: &VShape) -> Option<[f64; 4]> {
    if let Some(l) = s.line {
        return Some([
            l[0].min(l[2]),
            l[1].min(l[3]),
            (l[2] - l[0]).abs(),
            (l[3] - l[1]).abs(),
        ]);
    }
    s.bounds.filter(|b| b[2] > 0.0 || b[3] > 0.0)
}

/// Highlight box (page inches, y down) and its colour.
type Mark = ([f64; 4], &'static str);

/// Highlight boxes for the before (removed red, changed amber) and after (added green, changed amber) pages.
fn diff_marks(pa: &VPage, pb: &VPage) -> (Vec<Mark>, Vec<Mark>) {
    let ma: HashMap<u32, &VShape> = pa.shapes.iter().map(|s| (s.id, s)).collect();
    let mb: HashMap<u32, &VShape> = pb.shapes.iter().map(|s| (s.id, s)).collect();
    let mut before = vec![];
    let mut after = vec![];
    for s in &pa.shapes {
        match mb.get(&s.id) {
            None => before.extend(mark_box(s).map(|b| (b, RED))),
            Some(t) if shape_sig(s) != shape_sig(t) => {
                before.extend(mark_box(s).map(|b| (b, AMBER)))
            }
            _ => {}
        }
    }
    for s in &pb.shapes {
        match ma.get(&s.id) {
            None => after.extend(mark_box(s).map(|b| (b, GREEN))),
            Some(t) if shape_sig(s) != shape_sig(t) => {
                after.extend(mark_box(s).map(|b| (b, AMBER)))
            }
            _ => {}
        }
    }
    (before, after)
}

fn svg_root_attr<'a>(svg: &'a str, name: &str) -> Option<&'a str> {
    let start = svg.find("<svg")?;
    let end = start + svg[start..].find('>')?;
    let tag = &svg[start..end];
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    tag[i..].split('"').next()
}

fn svg_len(v: &str) -> Option<f64> {
    let num: String = v
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    let n = num.parse::<f64>().ok()?;
    Some(match &v[num.len()..] {
        "in" => n * 96.0,
        "mm" => n * 96.0 / 25.4,
        "cm" => n * 96.0 / 2.54,
        "pt" => n * 96.0 / 72.0,
        _ => n,
    })
}

/// Draw highlight outlines (page inches, y down) on a page-canvas SVG, mapping the page onto its viewBox.
pub(crate) fn overlay(svg: &str, page: &VPage, marks: &[([f64; 4], &str)]) -> String {
    if marks.is_empty() {
        return svg.to_string();
    }
    let vb: Vec<f64> = svg_root_attr(svg, "viewBox")
        .map(|v| {
            v.split([' ', ','])
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse().ok())
                .collect()
        })
        .filter(|v: &Vec<f64>| v.len() == 4)
        .unwrap_or_else(|| {
            let w = svg_root_attr(svg, "width")
                .and_then(svg_len)
                .unwrap_or(page.width * 96.0);
            let h = svg_root_attr(svg, "height")
                .and_then(svg_len)
                .unwrap_or(page.height * 96.0);
            vec![0.0, 0.0, w, h]
        });
    let sx = vb[2] / page.width.max(1e-6);
    let sy = vb[3] / page.height.max(1e-6);
    let pad = 0.06 * sx;
    let sw = (0.03 * sx).max(1.0);
    let mut g = String::from("<g fill-opacity=\"0.12\" stroke-width=\"");
    g.push_str(&format!("{sw:.2}\">"));
    for (b, col) in marks {
        g.push_str(&format!(
            "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" rx=\"{:.2}\" fill=\"{col}\" stroke=\"{col}\"/>",
            vb[0] + b[0] * sx - pad,
            vb[1] + b[1] * sy - pad,
            b[2] * sx + 2.0 * pad,
            b[3] * sy + 2.0 * pad,
            pad
        ));
    }
    g.push_str("</g>");
    match svg.rfind("</svg>") {
        Some(i) => format!("{}{g}{}", &svg[..i], &svg[i..]),
        None => svg.to_string(),
    }
}

/// Re-draw pages as a new .vsdx with the MisterDiagram engine: shapes become rectangles/ellipses with
/// their text and fill, connectors become lines glued to the shapes they connect.
fn to_vsdx(ctx: &Ctx, stem: &str, sel: &[&VPage]) -> Result<(Output, Vec<String>), FmtError> {
    let mut s = Session::new();
    let run = |s: &mut Session, cmd: &str, p: Value| {
        s.execute(cmd, &p)
            .map_err(|e| FmtError::Other(format!("vsdx write: {cmd}: {e}")))
    };
    run(&mut s, "file.new", json!({}))?;
    let mut warnings = vec![];
    for (i, p) in sel.iter().filter(|p| !p.background).enumerate() {
        let ord = i + 1;
        let name = if p.name.is_empty() {
            format!("Page-{ord}")
        } else {
            p.name.clone()
        };
        if i == 0 {
            run(&mut s, "page.rename", json!({"page": 1, "name": name}))?;
        } else {
            run(&mut s, "page.add", json!({"name": name}))?;
        }
        run(
            &mut s,
            "page.size",
            json!({"page": ord, "width": p.width.max(0.1), "height": p.height.max(0.1)}),
        )?;
        let mut ids: HashMap<u32, u64> = HashMap::new();
        for sh in &p.shapes {
            if sh.kind == "group" {
                continue;
            }
            let r = if let Some(l) = sh.line.filter(|_| sh.kind == "connector") {
                run(
                    &mut s,
                    "shape.draw.line",
                    json!({"page": ord, "x1": l[0], "y1": p.height - l[1], "x2": l[2], "y2": p.height - l[3]}),
                )?
            } else if let Some(b) = sh.bounds.filter(|b| b[2] > 0.0 && b[3] > 0.0) {
                let hint =
                    format!("{} {}", sh.master.as_deref().unwrap_or(""), sh.name).to_lowercase();
                let cmd = if hint.contains("ellipse") || hint.contains("circle") {
                    "shape.draw.ellipse"
                } else {
                    "shape.draw.rect"
                };
                run(
                    &mut s,
                    cmd,
                    json!({"page": ord, "x": b[0], "y": p.height - b[1] - b[3], "width": b[2], "height": b[3]}),
                )?
            } else {
                continue;
            };
            let Some(id) = r.get("id").and_then(Value::as_u64) else {
                continue;
            };
            ids.insert(sh.id, id);
            if !sh.text.is_empty() {
                run(
                    &mut s,
                    "shape.text",
                    json!({"page": ord, "id": id, "text": sh.text}),
                )?;
            }
            if let Some(f) = sh.fill.as_deref().filter(|f| f.len() == 7)
                && let Err(e) = run(
                    &mut s,
                    "format.fill",
                    json!({"page": ord, "id": id, "color": f}),
                )
            {
                warnings.push(e.to_string());
            }
        }
        for c in &p.connections {
            let Some(line) = ids.get(&c.connector) else {
                continue;
            };
            for (end, target) in [("begin", c.from), ("end", c.to)] {
                if let Some(t) = target.and_then(|t| ids.get(&t))
                    && let Err(e) = run(
                        &mut s,
                        "connect.dynamic",
                        json!({"page": ord, "id": line, "target": t, "end": end}),
                    )
                {
                    warnings.push(e.to_string());
                }
            }
        }
    }
    let out = std::path::absolute(ctx.out_path(stem, "vsdx"))?;
    run(&mut s, "file.save", json!({"path": out.to_string_lossy()}))?;
    Ok((Output::file(out), warnings))
}
