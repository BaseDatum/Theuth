//! draw.io / diagrams.net format.

pub mod decode;
pub mod dom;
pub mod edit;
pub mod model;
pub mod svg;

use crate::common::{self, png_width, write_rows_csv};
use decode::{Container, DrawioFile};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use model::{Cell, Diagram, Kind, Page};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

pub struct Drawio;

static INFO: FormatInfo = FormatInfo {
    id: "drawio",
    name: "draw.io / diagrams.net diagram",
    family: "diagram",
    extensions: &["drawio", "dio", "xml"],
    used_for: "Flowcharts, architecture, network, P&ID-style and org diagrams from draw.io/diagrams.net (.drawio, .xml mxfile, .drawio.svg/.drawio.png with an embedded model)",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["svg", "png", "json", "csv", "drawio"],
};

pub fn load(path: &Path) -> Result<(DrawioFile, Diagram), FmtError> {
    let f = decode::load(path)?;
    let d = model::build(&f.mxfile);
    Ok((f, d))
}

/// Select pages by `args.page`: 1-based index or page name; all pages when absent.
fn select_pages<'a>(d: &'a Diagram, args: &Value) -> Result<Vec<&'a Page>, FmtError> {
    match args.get("page") {
        None | Some(Value::Null) => Ok(d.pages.iter().collect()),
        Some(v) => Ok(vec![find_page(d, v)?]),
    }
}

fn find_page<'a>(d: &'a Diagram, v: &Value) -> Result<&'a Page, FmtError> {
    let names = || {
        d.pages
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(i) = v.as_u64().or_else(|| {
        v.as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|_| !d.pages.iter().any(|p| Some(p.name.as_str()) == v.as_str()))
    }) {
        return d.pages.get((i as usize).wrapping_sub(1)).ok_or_else(|| {
            FmtError::Args(format!(
                "page {i} out of range (1..={}); pages: {}",
                d.pages.len(),
                names()
            ))
        });
    }
    let s = v
        .as_str()
        .ok_or_else(|| FmtError::Args("page must be a 1-based index or a page name".into()))?;
    d.pages
        .iter()
        .find(|p| p.name == s || p.id == s)
        .or_else(|| d.pages.iter().find(|p| p.name.eq_ignore_ascii_case(s)))
        .ok_or_else(|| FmtError::Args(format!("no page named {s:?}; pages: {}", names())))
}

fn container_name(c: Container) -> &'static str {
    match c {
        Container::Xml => "xml",
        Container::Svg => "svg",
        Container::Png => "png",
    }
}

/// Resolve a node reference (cell id, else exact label, else unique label substring).
fn resolve<'a>(page: &'a Page, r: &str) -> Result<&'a Cell, FmtError> {
    if let Some(c) = page.get(r) {
        return Ok(c);
    }
    let lower = model::norm(r);
    let exact: Vec<&Cell> = page
        .cells
        .iter()
        .filter(|c| c.kind == Kind::Vertex && model::norm(&c.label) == lower)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    let sub: Vec<&Cell> = page
        .cells
        .iter()
        .filter(|c| c.kind == Kind::Vertex && model::norm(&c.label).contains(&lower))
        .collect();
    match (exact.len(), sub.len()) {
        (0, 1) => Ok(sub[0]),
        (0, 0) => Err(FmtError::Args(format!(
            "no cell with id or label {r:?} on page {:?}",
            page.name
        ))),
        _ => {
            let c: Vec<String> = (if exact.is_empty() { sub } else { exact })
                .iter()
                .take(10)
                .map(|c| format!("{} ({:?})", c.id, c.label))
                .collect();
            Err(FmtError::Args(format!(
                "{r:?} is ambiguous on page {:?}; use an id: {}",
                page.name,
                c.join(", ")
            )))
        }
    }
}

/// Undirected adjacency of vertices via edges: vertex id -> [(neighbour id, edge id, "out"|"in")].
/// Edge ends attached to a child (port, table row) also count for the enclosing top vertex.
fn adjacency(page: &Page) -> HashMap<String, Vec<(String, String, &'static str)>> {
    let mut adj: HashMap<String, Vec<(String, String, &'static str)>> = HashMap::new();
    for e in page.edges() {
        if let (Some(s), Some(t)) = (&e.source, &e.target) {
            adj.entry(s.clone())
                .or_default()
                .push((t.clone(), e.id.clone(), "out"));
            adj.entry(t.clone())
                .or_default()
                .push((s.clone(), e.id.clone(), "in"));
        }
    }
    adj
}

fn label_or_id(page: &Page, id: &str) -> String {
    page.get(id)
        .map(|c| {
            if c.label.is_empty() {
                c.id.clone()
            } else {
                c.label.clone()
            }
        })
        .unwrap_or_else(|| id.to_string())
}

const CSV_HEADERS: [&str; 15] = [
    "page", "id", "kind", "shape", "label", "parent", "source", "target", "x", "y", "width",
    "height", "link", "data", "style",
];

fn csv_row(page: &Page, c: &Cell) -> Vec<String> {
    let r = c.abs;
    let f = |v: Option<f64>| v.map(|v| format!("{v}")).unwrap_or_default();
    vec![
        page.name.clone(),
        c.id.clone(),
        c.kind.as_str().into(),
        c.shape(),
        c.label.clone(),
        c.parent.clone().unwrap_or_default(),
        c.source.clone().unwrap_or_default(),
        c.target.clone().unwrap_or_default(),
        f(r.map(|r| r.x)),
        f(r.map(|r| r.y)),
        f(r.map(|r| r.w)),
        f(r.map(|r| r.h)),
        c.link().unwrap_or("").to_string(),
        if c.data.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&c.data).unwrap_or_default()
        },
        c.style_raw.clone(),
    ]
}

fn render_pages(
    ctx: &Ctx,
    stem: &str,
    pages: &[&Page],
    args: &Value,
    want_svg: bool,
    want_png: bool,
) -> Result<Vec<Output>, FmtError> {
    let mut outs = Vec::new();
    for p in pages {
        ctx.check_deadline()?;
        let svg = svg::page_svg(p, &svg::Options::default());
        let role = format!("page-{}", p.index + 1);
        let name = format!("{stem}-{}", common::slug(&p.name));
        if want_svg {
            let path = ctx.out_path(&name, "svg");
            std::fs::write(&path, &svg)?;
            outs.push(Output::file(path).with_role(role.clone()));
        }
        if want_png {
            let path = ctx.out_path(&name, "png");
            formats::render::svg_to_png(&svg, &path, png_width(&svg, args))?;
            outs.push(Output::file(path).with_role(role));
        }
    }
    Ok(outs)
}

fn page_arg_schema() -> Value {
    json!({"description": "Page to use: 1-based index or page name. Omit for all pages.", "oneOf": [{"type": "integer", "minimum": 1}, {"type": "string"}]})
}

impl Format for Drawio {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let has = |n: &[u8]| head.windows(n.len()).any(|w| w == n);
        if head.starts_with(b"\x89PNG") {
            return if has(b"mxfile") || has(b"mxGraphModel") {
                95
            } else {
                0
            };
        }
        if has(b"<mxfile") || has(b"<mxGraphModel") {
            return 95;
        }
        if has(b"<svg")
            && (has(b"content=\"&lt;mxfile")
                || has(b"content=\"&lt;mxGraphModel")
                || has(b"content=\"<mxfile"))
        {
            return 95;
        }
        0
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "page": page_arg_schema(),
                    "labels": {"type": "boolean", "default": true, "description": "Include every text label (capped by max_rows)."}
                },
                "additionalProperties": false
            }),
            Op::Query => json!({
                "type": "object",
                "description": "Filter cells (all filters AND together), or ask connectivity questions with `neighbors` or `path`.",
                "properties": {
                    "page": page_arg_schema(),
                    "kind": {"type": "string", "enum": ["vertex", "edge", "any"], "default": "any", "description": "Cell kind."},
                    "id": {"type": "string", "description": "Exact cell id."},
                    "label": {"type": "string", "description": "Case-insensitive substring of the plain-text label."},
                    "label_regex": {"type": "string", "description": "Regex over the plain-text label."},
                    "shape": {"type": "string", "description": "Resolved shape name, e.g. ellipse, rhombus, swimlane, mxgraph.aws4.lambda (prefix match)."},
                    "style": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Style key=value pairs that must all match; value \"*\" means the key is present."},
                    "data": {"type": "object", "additionalProperties": {"type": "string"}, "description": "UserObject/object custom attributes that must match (\"*\" = present)."},
                    "neighbors": {"type": "string", "description": "Return the cells connected to this node (id, exact label, or unique label substring) with edge id and direction."},
                    "path": {
                        "type": "object",
                        "description": "Shortest connection path between two nodes (BFS over edges).",
                        "properties": {
                            "from": {"type": "string", "description": "Start node: id or label."},
                            "to": {"type": "string", "description": "End node: id or label."},
                            "directed": {"type": "boolean", "default": false, "description": "Follow edges only source->target."}
                        },
                        "required": ["from", "to"]
                    },
                    "csv": {"type": "boolean", "default": false, "description": "Also write the rows as CSV (always written above 50 rows)."}
                },
                "additionalProperties": false
            }),
            Op::Render => json!({
                "type": "object",
                "properties": {
                    "page": page_arg_schema(),
                    "width": {"type": "integer", "minimum": 64, "maximum": 8000, "description": "PNG width in pixels (default 1600, never upscaled beyond 4x the diagram size)."},
                    "svg": {"type": "boolean", "default": true, "description": "Also write the SVG."}
                },
                "additionalProperties": false
            }),
            Op::Convert => json!({
                "type": "object",
                "description": "to = svg | png (one file per page) | json (full model) | csv (one row per cell) | drawio (uncompressed mxfile, e.g. from .drawio.svg/.drawio.png or compressed files).",
                "properties": {
                    "page": page_arg_schema(),
                    "width": {"type": "integer", "minimum": 64, "maximum": 8000, "description": "PNG width in pixels."}
                },
                "additionalProperties": false
            }),
            Op::Diff => json!({
                "type": "object",
                "description": "Compare two draw.io files page by page (pages matched by name, else position), cells by id. Before/after PNGs highlight removed (red), added (green) and changed (orange) cells.",
                "properties": {
                    "page": page_arg_schema(),
                    "width": {"type": "integer", "minimum": 64, "maximum": 8000, "description": "PNG width in pixels."},
                    "images": {"type": "boolean", "default": true, "description": "Render before/after PNGs of the first changed page."}
                },
                "additionalProperties": false
            }),
            Op::Edit => edit::schema(),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (f, d) = load(path)?;
        let pages = select_pages(&d, args)?;
        let want_labels = args.get("labels").and_then(Value::as_bool).unwrap_or(true);
        let mut truncated = false;
        let mut labels = Vec::new();
        let mut links = Vec::new();
        let mut data_keys: BTreeMap<String, usize> = BTreeMap::new();
        let mut page_json = Vec::new();
        let (mut tv, mut te) = (0, 0);
        for p in &pages {
            ctx.check_deadline()?;
            let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
            let mut edge_styles: BTreeMap<String, usize> = BTreeMap::new();
            let mut containers = Vec::new();
            let (mut nv, mut ne, mut dangling) = (0, 0, 0);
            for c in &p.cells {
                match c.kind {
                    Kind::Vertex => {
                        if c.is_edge_label(p) {
                            continue;
                        }
                        nv += 1;
                        *shapes.entry(c.shape()).or_default() += 1;
                        if p.children(&c.id).any(|ch| ch.kind == Kind::Vertex) {
                            containers.push(json!({"id": c.id, "label": c.label, "shape": c.shape(), "children": p.children(&c.id).count()}));
                        }
                    }
                    Kind::Edge => {
                        ne += 1;
                        *edge_styles
                            .entry(c.st("edgeStyle").unwrap_or("straight").to_string())
                            .or_default() += 1;
                        if c.source.is_none() || c.target.is_none() {
                            dangling += 1;
                        }
                    }
                    _ => {}
                }
                if want_labels
                    && !c.label.trim().is_empty()
                    && matches!(c.kind, Kind::Vertex | Kind::Edge)
                {
                    if labels.len() < ctx.max_rows {
                        labels.push(json!({"page": p.name, "id": c.id, "kind": c.kind.as_str(), "label": c.label}));
                    } else {
                        truncated = true;
                    }
                }
                if let Some(l) = c.link() {
                    links.push(json!({"page": p.name, "id": c.id, "label": c.label, "link": l}));
                }
                for k in c
                    .data
                    .keys()
                    .filter(|k| !matches!(k.as_str(), "link" | "placeholders"))
                {
                    *data_keys.entry(k.clone()).or_default() += 1;
                }
            }
            tv += nv;
            te += ne;
            let layers: Vec<Value> = p.layers().map(|l| json!({"id": l.id, "name": if l.label.is_empty() { "Background".to_string() } else { l.label.clone() }, "visible": l.visible, "cells": p.children(&l.id).count()})).collect();
            let b = p.bounds();
            page_json.push(json!({
                "index": p.index + 1,
                "name": p.name,
                "id": p.id,
                "vertices": nv,
                "edges": ne,
                "dangling_edges": dangling,
                "shapes": shapes,
                "edge_styles": edge_styles,
                "layers": layers,
                "containers": containers,
                "bounds": b.map(|b| json!({"x": b.x, "y": b.y, "w": b.w, "h": b.h})),
                "background": p.background,
            }));
        }
        links.truncate(ctx.max_rows);
        Ok(OpResult {
            summary: json!({
                "format": "drawio",
                "container": container_name(f.container),
                "compressed_pages": f.compressed,
                "host": f.mxfile.attr("host"),
                "agent": f.mxfile.attr("agent"),
                "version": f.mxfile.attr("version"),
                "page_count": d.pages.len(),
                "totals": {"vertices": tv, "edges": te},
                "pages": page_json,
                "labels": labels,
                "links": links,
                "data_fields": data_keys,
                "units": "px (draw.io canvas units, 1px = 1/96 in at 100%)",
            }),
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (_, d) = load(path)?;
        let pages = select_pages(&d, args)?;
        let stem = common::stem(path);
        if let Some(n) = args.get("neighbors").and_then(Value::as_str) {
            let mut rows = Vec::new();
            let mut found = false;
            for p in &pages {
                let Ok(node) = resolve(p, n) else { continue };
                found = true;
                let adj = adjacency(p);
                for (other, edge, dir) in adj.get(&node.id).into_iter().flatten() {
                    let e = p.get(edge);
                    rows.push(json!({
                        "page": p.name, "node": node.id, "node_label": node.label,
                        "neighbor": other, "neighbor_label": label_or_id(p, other),
                        "edge": edge, "edge_label": e.map(|e| e.label.clone()).unwrap_or_default(), "direction": dir,
                    }));
                }
            }
            if !found {
                return Err(FmtError::Args(format!(
                    "no node {n:?} found (by id, exact label or unique label substring)"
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
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args("path.from required".into()))?;
            let to = pq
                .get("to")
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args("path.to required".into()))?;
            let directed = pq.get("directed").and_then(Value::as_bool).unwrap_or(false);
            let mut last_err = None;
            for p in &pages {
                let (a, b) = match (resolve(p, from), resolve(p, to)) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let adj = adjacency(p);
                let mut prev: HashMap<String, (String, String)> = HashMap::new();
                let mut seen = HashSet::from([a.id.clone()]);
                let mut q = VecDeque::from([a.id.clone()]);
                while let Some(cur) = q.pop_front() {
                    if cur == b.id {
                        break;
                    }
                    for (n, e, dir) in adj.get(&cur).into_iter().flatten() {
                        if directed && *dir != "out" {
                            continue;
                        }
                        if seen.insert(n.clone()) {
                            prev.insert(n.clone(), (cur.clone(), e.clone()));
                            q.push_back(n.clone());
                        }
                    }
                }
                if !seen.contains(&b.id) {
                    return Ok(OpResult {
                        summary: json!({"page": p.name, "from": a.id, "to": b.id, "connected": false, "directed": directed}),
                        ..Default::default()
                    });
                }
                let mut steps = vec![];
                let mut cur = b.id.clone();
                while let Some((pr, e)) = prev.get(&cur) {
                    steps.push(json!({"from": pr, "from_label": label_or_id(p, pr), "edge": e, "edge_label": p.get(e).map(|c| c.label.clone()), "to": cur, "to_label": label_or_id(p, &cur)}));
                    cur = pr.clone();
                }
                steps.reverse();
                return Ok(OpResult {
                    summary: json!({"page": p.name, "from": a.id, "to": b.id, "connected": true, "directed": directed, "hops": steps.len(), "steps": steps}),
                    ..Default::default()
                });
            }
            return Err(last_err.unwrap_or_else(|| FmtError::Args("no pages".into())));
        }
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("any");
        let label = args.get("label").and_then(Value::as_str).map(model::norm);
        let re = args
            .get("label_regex")
            .and_then(Value::as_str)
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| FmtError::Args(format!("label_regex: {e}")))?;
        let id = args.get("id").and_then(Value::as_str);
        let shape = args.get("shape").and_then(Value::as_str);
        let style = args.get("style").and_then(Value::as_object);
        let data = args.get("data").and_then(Value::as_object);
        let matches_map = |m: &serde_json::Map<String, Value>,
                           get: &dyn Fn(&str) -> Option<String>| {
            m.iter().all(|(k, v)| {
                let want = v
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                match get(k) {
                    Some(have) => want == "*" || have == want,
                    None => false,
                }
            })
        };
        let mut rows = Vec::new();
        for p in &pages {
            ctx.check_deadline()?;
            for c in &p.cells {
                let ok_kind = match kind {
                    "vertex" => c.kind == Kind::Vertex,
                    "edge" => c.kind == Kind::Edge,
                    _ => matches!(c.kind, Kind::Vertex | Kind::Edge),
                };
                if !ok_kind
                    || id.is_some_and(|i| i != c.id)
                    || label
                        .as_ref()
                        .is_some_and(|l| !model::norm(&c.label).contains(l))
                    || re.as_ref().is_some_and(|r| !r.is_match(&c.label))
                    || shape.is_some_and(|s| !c.shape().starts_with(s))
                    || style.is_some_and(|m| {
                        !matches_map(m, &|k| {
                            c.style.get(k).cloned().or_else(|| {
                                c.style_names
                                    .iter()
                                    .any(|n| n == k)
                                    .then(|| "1".to_string())
                            })
                        })
                    })
                    || data.is_some_and(|m| !matches_map(m, &|k| c.data.get(k).cloned()))
                {
                    continue;
                }
                rows.push(c.to_json(p));
            }
        }
        let csv_rows: Vec<Vec<String>> = pages
            .iter()
            .flat_map(|p| p.cells.iter().map(move |c| (p, c)))
            .filter(|(p, c)| {
                rows.iter()
                    .any(|r| r["id"] == c.id.as_str() && r["page"] == p.name.as_str())
            })
            .map(|(p, c)| csv_row(p, c))
            .collect();
        let mut res = common::rows_result(ctx, &stem, json!({"filters": args}), rows, &json!({}));
        if csv_rows.len() > 50 || args.get("csv").and_then(Value::as_bool) == Some(true) {
            res.outputs.push(write_rows_csv(
                ctx,
                &format!("{stem}-query"),
                &CSV_HEADERS,
                &csv_rows,
            )?);
        }
        Ok(res)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (_, d) = load(path)?;
        let pages = select_pages(&d, args)?;
        let svg = args.get("svg").and_then(Value::as_bool).unwrap_or(true);
        let outputs = render_pages(ctx, &common::stem(path), &pages, args, svg, true)?;
        Ok(OpResult {
            summary: json!({"pages": pages.iter().map(|p| json!({"index": p.index + 1, "name": p.name, "cells": p.cells.len()})).collect::<Vec<_>>()}),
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
        let (f, d) = load(path)?;
        let pages = select_pages(&d, args)?;
        let stem = common::stem(path);
        let outputs = match to {
            "svg" => render_pages(ctx, &stem, &pages, args, true, false)?,
            "png" => render_pages(ctx, &stem, &pages, args, false, true)?,
            "json" => {
                let v = json!({
                    "pages": pages.iter().map(|p| json!({
                        "index": p.index + 1, "name": p.name, "id": p.id,
                        "cells": p.cells.iter().filter(|c| matches!(c.kind, Kind::Vertex | Kind::Edge | Kind::Layer)).map(|c| {
                            let mut j = c.to_json(p);
                            if c.kind == Kind::Edge { j["path"] = json!(svg::edge_path(p, c).iter().map(|q| [q.0, q.1]).collect::<Vec<_>>()); }
                            j["style_map"] = json!(c.style);
                            j
                        }).collect::<Vec<_>>()
                    })).collect::<Vec<_>>()
                });
                let out = ctx.out_path(&stem, "json");
                std::fs::write(
                    &out,
                    serde_json::to_vec_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                vec![Output::file(out)]
            }
            "csv" => {
                let rows: Vec<Vec<String>> = pages
                    .iter()
                    .flat_map(|p| {
                        p.cells
                            .iter()
                            .filter(|c| matches!(c.kind, Kind::Vertex | Kind::Edge))
                            .map(move |c| csv_row(p, c))
                    })
                    .collect();
                vec![write_rows_csv(ctx, &stem, &CSV_HEADERS, &rows)?]
            }
            "drawio" | "xml" => {
                let out = ctx.out_path(&stem, "drawio");
                std::fs::write(&out, decode::to_drawio_xml(&f.mxfile))?;
                vec![Output::file(out)]
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "drawio -> {other}; targets: svg, png, json, csv, drawio"
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"to": to, "pages": pages.len(), "files": outputs.len()}),
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (_, da) = load(a)?;
        let (_, db) = load(b)?;
        let only = args.get("page");
        let mut page_diffs = Vec::new();
        let mut first_changed: Option<(usize, usize, Highlights, Highlights)> = None;
        let (mut na, mut nr, mut nc) = (0, 0, 0);
        let mut pages_added = vec![];
        let mut matched_b = HashSet::new();
        for pa in &da.pages {
            if let Some(v) = only
                && find_page(&da, v).ok().map(|p| p.index) != Some(pa.index)
            {
                continue;
            }
            let pb = db
                .pages
                .iter()
                .find(|p| p.name == pa.name && !matched_b.contains(&p.index))
                .or_else(|| {
                    db.pages
                        .get(pa.index)
                        .filter(|p| !matched_b.contains(&p.index))
                });
            let Some(pb) = pb else {
                page_diffs.push(json!({"page": pa.name, "status": "removed"}));
                continue;
            };
            matched_b.insert(pb.index);
            let cells = |p: &Page| -> BTreeMap<String, Cell> {
                p.cells
                    .iter()
                    .filter(|c| matches!(c.kind, Kind::Vertex | Kind::Edge | Kind::Layer))
                    .map(|c| (c.id.clone(), c.clone()))
                    .collect()
            };
            let (ca, cb) = (cells(pa), cells(pb));
            let mut added = vec![];
            let mut removed = vec![];
            let mut changed = vec![];
            let mut hl_before = HashMap::new();
            let mut hl_after = HashMap::new();
            for (id, c) in &ca {
                match cb.get(id) {
                    None => {
                        removed.push(json!({"id": id, "kind": c.kind.as_str(), "label": c.label, "shape": c.shape()}));
                        hl_before.insert(id.clone(), "#d32f2f".to_string());
                    }
                    Some(d) => {
                        let ch = cell_changes(pa, c, pb, d);
                        if !ch.is_empty() {
                            changed.push(json!({"id": id, "label": d.label, "changes": ch}));
                            hl_before.insert(id.clone(), "#ef6c00".to_string());
                            hl_after.insert(id.clone(), "#ef6c00".to_string());
                        }
                    }
                }
            }
            for (id, c) in &cb {
                if !ca.contains_key(id) {
                    added.push(json!({"id": id, "kind": c.kind.as_str(), "label": c.label, "shape": c.shape()}));
                    hl_after.insert(id.clone(), "#2e7d32".to_string());
                }
            }
            na += added.len();
            nr += removed.len();
            nc += changed.len();
            let any = !(added.is_empty() && removed.is_empty() && changed.is_empty());
            if any && first_changed.is_none() {
                first_changed = Some((pa.index, pb.index, hl_before, hl_after));
            }
            let cap = |v: Vec<Value>| -> Vec<Value> { v.into_iter().take(ctx.max_rows).collect() };
            page_diffs.push(json!({
                "page": pa.name, "status": if any { "changed" } else { "unchanged" },
                "renamed_to": (pb.name != pa.name).then(|| pb.name.clone()),
                "added": cap(added), "removed": cap(removed), "changed": cap(changed),
            }));
        }
        for pb in &db.pages {
            if !matched_b.contains(&pb.index) && only.is_none() {
                pages_added.push(json!({"page": pb.name, "cells": pb.cells.iter().filter(|c| matches!(c.kind, Kind::Vertex | Kind::Edge)).count()}));
            }
        }
        let mut outputs = vec![];
        if args.get("images").and_then(Value::as_bool).unwrap_or(true)
            && let Some((ia, ib, hb, ha)) = first_changed
        {
            let pa = &da.pages[ia];
            let pb = &db.pages[ib];
            // One shared extent so the before/after pair lines up pixel for pixel.
            let extent = match (svg::content_bounds(pa), svg::content_bounds(pb)) {
                (Some(x), Some(y)) => Some(x.union(&y)),
                (x, y) => x.or(y),
            };
            let sa = svg::page_svg(
                pa,
                &svg::Options {
                    highlight: hb,
                    caption: Some(format!("before: {}", pa.name)),
                    extent,
                },
            );
            let sb = svg::page_svg(
                pb,
                &svg::Options {
                    highlight: ha,
                    caption: Some(format!("after: {}", pb.name)),
                    extent,
                },
            );
            let width = png_width(&sa, args).max(png_width(&sb, args));
            let w = &json!({"width": width});
            for (svg, role, stem) in [
                (sa, "before", common::stem(a)),
                (sb, "after", common::stem(b)),
            ] {
                let out = ctx.out_path(&format!("{stem}-{role}"), "png");
                formats::render::svg_to_png(&svg, &out, png_width(&svg, w))?;
                outputs.push(Output::file(out).with_role(role));
            }
        }
        let truncated = page_diffs.iter().any(|p| {
            ["added", "removed", "changed"]
                .iter()
                .any(|k| p[k].as_array().is_some_and(|a| a.len() >= ctx.max_rows))
        });
        Ok(OpResult {
            summary: json!({
                "identical": na + nr + nc == 0 && pages_added.is_empty() && page_diffs.iter().all(|p| p["status"] == "unchanged"),
                "counts": {"added": na, "removed": nr, "changed": nc},
                "pages": page_diffs,
                "pages_added": pages_added,
                "legend": "before image: removed=red, changed=orange; after image: added=green, changed=orange",
            }),
            outputs,
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit::run(path, args)
    }
}

fn cell_changes(pa: &Page, a: &Cell, pb: &Page, b: &Cell) -> Vec<Value> {
    let mut out = vec![];
    let mut cmp = |field: &str, x: Value, y: Value| {
        if x != y {
            out.push(json!({"field": field, "before": x, "after": y}));
        }
    };
    cmp("label", json!(a.label), json!(b.label));
    if a.style != b.style {
        let keys: std::collections::BTreeSet<&String> =
            a.style.keys().chain(b.style.keys()).collect();
        let diffs: BTreeMap<&String, Value> = keys
            .into_iter()
            .filter(|k| a.style.get(*k) != b.style.get(*k))
            .map(|k| {
                (
                    k,
                    json!({"before": a.style.get(k), "after": b.style.get(k)}),
                )
            })
            .collect();
        cmp("style", json!(a.style_raw), json!(b.style_raw));
        if let Some(last) = out.last_mut() {
            last["keys"] = json!(diffs);
        }
    } else if a.style_names != b.style_names {
        out.push(json!({"field": "style", "before": a.style_raw, "after": b.style_raw}));
    }
    let r = |c: &Cell| {
        c.abs
            .map(|r| json!([round(r.x), round(r.y), round(r.w), round(r.h)]))
    };
    let mut cmp2 = |field: &str, x: Value, y: Value| {
        if x != y {
            out.push(json!({"field": field, "before": x, "after": y}));
        }
    };
    cmp2("bounds", json!(r(a)), json!(r(b)));
    cmp2("parent", json!(a.parent), json!(b.parent));
    if a.kind == Kind::Edge {
        cmp2(
            "source",
            json!(a.source.as_ref().map(|s| label_or_id(pa, s))),
            json!(b.source.as_ref().map(|s| label_or_id(pb, s))),
        );
        cmp2(
            "target",
            json!(a.target.as_ref().map(|s| label_or_id(pa, s))),
            json!(b.target.as_ref().map(|s| label_or_id(pb, s))),
        );
        let pts = |c: &Cell| {
            json!(
                c.geom
                    .as_ref()
                    .map(|g| g
                        .points
                        .iter()
                        .map(|p| [round(p.0), round(p.1)])
                        .collect::<Vec<_>>())
                    .unwrap_or_default()
            )
        };
        cmp2("waypoints", pts(a), pts(b));
    }
    cmp2("data", json!(a.data), json!(b.data));
    cmp2("visible", json!(a.visible), json!(b.visible));
    out
}

/// Cell id -> highlight colour.
type Highlights = HashMap<String, String>;

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
