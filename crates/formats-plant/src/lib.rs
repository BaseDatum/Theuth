//! Plant P&ID formats: DEXPI 1.x / Proteus XML and DEXPI 2.0, both mapped into one common model
//! (equipment, nozzles, piping lines and segments, components and valves, instruments, loops, signals,
//! connectivity, and the drawing's own graphics).

mod dexpi2;
mod edit;
mod graphics;
mod model;
mod proteus;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use formats::{table, Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{json, Value};

use graphics::{Graphics, SvgOpts};
use model::{EdgeKind, Item, Kind, Model};

pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Plant { v2: false }));
    reg.add(Box::new(Plant { v2: true }));
}

const OPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];
const CONVERT_TO: &[&str] = &["csv", "json", "svg", "png", "graphml"];

static PROTEUS: FormatInfo = FormatInfo {
    id: "proteus",
    name: "DEXPI 1.x / Proteus XML P&ID",
    family: "plant",
    extensions: &["xml"],
    used_for: "P&IDs exported by AutoCAD Plant 3D, AVEVA, SmartPlant, COMOS: equipment, line list, instruments, connectivity, drawing graphics",
    ops: OPS,
    convert_to: CONVERT_TO,
};

static DEXPI2: FormatInfo = FormatInfo {
    id: "dexpi",
    name: "DEXPI 2.0 P&ID",
    family: "plant",
    extensions: &["xml", "dexpi"],
    used_for: "DEXPI 2.0 plant models: equipment, piping network systems, instrumentation, connectivity, diagram graphics",
    ops: OPS,
    convert_to: CONVERT_TO,
};

struct Plant {
    v2: bool,
}

const DEFAULT_WIDTH: u32 = 1600;

fn read_text(path: &Path) -> Result<String, FmtError> {
    let bytes = std::fs::read(path)?;
    String::from_utf8(bytes).map_err(|_| FmtError::Parse("file is not UTF-8 XML".into()))
}

impl Plant {
    fn load(&self, ctx: &Ctx, path: &Path) -> Result<(Model, String), FmtError> {
        let text = read_text(path)?;
        ctx.check_deadline()?;
        let m = if self.v2 {
            dexpi2::parse(&text)?
        } else {
            proteus::parse(&text)?
        };
        ctx.check_deadline()?;
        Ok((m, text))
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pid")
        .to_string()
}

fn cap<T>(v: Vec<T>, ctx: &Ctx, truncated: &mut bool) -> Vec<T> {
    if v.len() > ctx.max_rows {
        *truncated = true;
        v.into_iter().take(ctx.max_rows).collect()
    } else {
        v
    }
}

fn description(it: &Item) -> String {
    it.attr(&[
        "Description",
        "EquipmentDescription",
        "FunctionalObjectDescriptionAssignmentClass",
        "ComponentDescription1",
        "Comment",
    ])
    .unwrap_or("")
    .to_string()
}

fn equipment_rows(m: &Model) -> Vec<Value> {
    m.of_kind(Kind::Equipment)
        .map(|e| {
            let nozzles: Vec<String> = m
                .items
                .iter()
                .filter(|n| n.kind == Kind::Nozzle && n.parent.as_deref() == Some(e.id.as_str()))
                .map(|n| n.label().to_string())
                .collect();
            json!({
                "tag": e.tag, "id": e.id, "class": e.class, "description": description(e),
                "parent": e.parent.as_ref().map(|p| m.describe(p)), "nozzles": nozzles,
            })
        })
        .collect()
}

fn instrument_rows(m: &Model) -> Vec<Value> {
    m.of_kind(Kind::Instrument)
        .map(|i| json!({"tag": i.tag, "id": i.id, "class": i.class, "loop": m.loop_of(i), "description": description(i)}))
        .collect()
}

fn line_rows(m: &Model) -> Vec<model::LineInfo> {
    m.of_kind(Kind::Line).map(|l| m.line_info(l)).collect()
}

fn item_row(m: &Model, it: &Item) -> Value {
    json!({
        "id": it.id, "tag": it.tag, "kind": it.kind.as_str(), "class": it.class,
        "parent": it.parent.as_ref().map(|p| m.describe(p)),
        "line": it.line.as_ref().map(|l| m.describe(l)),
        "description": description(it),
    })
}

fn rows_to_csv(rows: &[Value], out: &Path) -> Result<(), FmtError> {
    let mut headers: Vec<String> = Vec::new();
    for r in rows {
        if let Some(o) = r.as_object() {
            for k in o.keys() {
                if !headers.contains(k) {
                    headers.push(k.clone());
                }
            }
        }
    }
    // JSON objects come back key-sorted; put identifying columns first.
    const FIRST: &[&str] = &[
        "id",
        "tag",
        "line_number",
        "nozzle",
        "kind",
        "class",
        "set",
        "name",
        "value",
        "units",
        "size",
        "spec",
        "fluid",
        "from",
        "to",
    ];
    headers.sort_by_key(|h| FIRST.iter().position(|f| f == h).unwrap_or(FIRST.len()));
    let cell = |v: Option<&Value>| match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect::<Vec<_>>()
            .join("; "),
        Some(v) => v.to_string(),
    };
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|r| headers.iter().map(|h| cell(r.get(h))).collect())
        .collect();
    table::write_csv(&headers, &body, out)
}

/// Rows into a summary list (capped) and a CSV output when large or asked for.
fn emit_rows(
    ctx: &Ctx,
    rows: Vec<Value>,
    stem: &str,
    force_csv: bool,
    outputs: &mut Vec<Output>,
    truncated: &mut bool,
) -> Result<Vec<Value>, FmtError> {
    if force_csv || rows.len() > 50 {
        let p = ctx.out_path(stem, "csv");
        rows_to_csv(&rows, &p)?;
        outputs.push(Output::file(p));
    }
    Ok(cap(rows, ctx, truncated))
}

fn graphics_for(m: &Model, mode: &str) -> Graphics {
    match mode {
        "schematic" => graphics::schematic(m),
        "drawing" => m.graphics.clone(),
        _ if m.graphics.is_empty() => graphics::schematic(m),
        _ => m.graphics.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_visual(
    ctx: &Ctx,
    m: &Model,
    g: &Graphics,
    stem: &str,
    width: u32,
    highlight: &HashMap<String, [u8; 3]>,
    extent: Option<graphics::Bounds>,
    title: Option<&str>,
    role: Option<&str>,
) -> Result<Vec<Output>, FmtError> {
    let svg = graphics::to_svg(
        m,
        g,
        &SvgOpts {
            highlight,
            extent,
            label_tags: true,
            title,
            width: width as f64,
        },
    );
    let svg_path = ctx.out_path(stem, "svg");
    std::fs::write(&svg_path, &svg)?;
    let png_path = ctx.out_path(stem, "png");
    formats::render::svg_to_png(&svg, &png_path, width)?;
    let (mut png, mut svgo) = (Output::file(png_path), Output::file(svg_path));
    if let Some(r) = role {
        png = png.with_role(r);
        svgo = svgo.with_role(format!("{r}-svg"));
    }
    Ok(vec![png, svgo])
}

fn width_arg(args: &Value) -> u32 {
    args.get("width")
        .and_then(Value::as_u64)
        .map(|w| w.clamp(200, 8000) as u32)
        .unwrap_or(DEFAULT_WIDTH)
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn glob_match(pat: &str, s: &str) -> bool {
    if !pat.contains('*') && !pat.contains('?') {
        return pat.eq_ignore_ascii_case(s);
    }
    let re = format!(
        "(?i)^{}$",
        regex::escape(pat).replace(r"\*", ".*").replace(r"\?", ".")
    );
    regex::Regex::new(&re).is_ok_and(|r| r.is_match(s))
}

fn graphml(m: &Model) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\n\
  <key id=\"tag\" for=\"node\" attr.name=\"tag\" attr.type=\"string\"/>\n\
  <key id=\"kind\" for=\"node\" attr.name=\"kind\" attr.type=\"string\"/>\n\
  <key id=\"class\" for=\"node\" attr.name=\"class\" attr.type=\"string\"/>\n\
  <key id=\"parent\" for=\"node\" attr.name=\"parent\" attr.type=\"string\"/>\n\
  <key id=\"ekind\" for=\"edge\" attr.name=\"kind\" attr.type=\"string\"/>\n\
  <key id=\"via\" for=\"edge\" attr.name=\"via\" attr.type=\"string\"/>\n\
  <key id=\"line\" for=\"edge\" attr.name=\"line\" attr.type=\"string\"/>\n\
  <graph id=\"pid\" edgedefault=\"directed\">\n",
    );
    for it in m.items.iter().filter(|i| {
        matches!(
            i.kind,
            Kind::Equipment | Kind::Nozzle | Kind::Component | Kind::Instrument
        )
    }) {
        s.push_str(&format!(
            "    <node id=\"{}\"><data key=\"tag\">{}</data><data key=\"kind\">{}</data><data key=\"class\">{}</data><data key=\"parent\">{}</data></node>\n",
            esc(&it.id),
            esc(&it.tag),
            it.kind.as_str(),
            esc(&it.class),
            esc(it.parent.as_deref().unwrap_or(""))
        ));
    }
    let nodes: BTreeSet<&str> = m
        .items
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                Kind::Equipment | Kind::Nozzle | Kind::Component | Kind::Instrument
            )
        })
        .map(|i| i.id.as_str())
        .collect();
    let mut n = 0;
    for e in m
        .edges
        .iter()
        .filter(|e| nodes.contains(e.from.as_str()) && nodes.contains(e.to.as_str()))
    {
        n += 1;
        let line = e
            .via
            .as_ref()
            .and_then(|v| m.get(v))
            .and_then(|s| s.line.as_ref())
            .map(|l| m.describe(l))
            .unwrap_or_default();
        s.push_str(&format!(
            "    <edge id=\"e{n}\" source=\"{}\" target=\"{}\"><data key=\"ekind\">{}</data><data key=\"via\">{}</data><data key=\"line\">{}</data></edge>\n",
            esc(&e.from),
            esc(&e.to),
            if e.kind == EdgeKind::Piping { "piping" } else { "signal" },
            esc(e.via.as_deref().unwrap_or("")),
            esc(&line)
        ));
    }
    for it in m.items.iter().filter(|i| i.kind == Kind::Nozzle) {
        if let Some(p) = it.parent.as_ref().filter(|p| nodes.contains(p.as_str())) {
            n += 1;
            s.push_str(&format!("    <edge id=\"e{n}\" source=\"{}\" target=\"{}\"><data key=\"ekind\">nozzle</data></edge>\n", esc(p), esc(&it.id)));
        }
    }
    s.push_str("  </graph>\n</graphml>\n");
    s
}

fn filter_schema() -> Value {
    json!({
        "kind": {"type": "string", "enum": ["equipment", "nozzle", "line", "segment", "component", "instrument", "loop", "signal"], "description": "Only items of this kind (lines = piping network systems, components = valves and fittings)."},
        "tag": {"type": "string", "description": "Exact tag (case-insensitive) or glob with * and ?, e.g. \"P-47*\"."},
        "class": {"type": "string", "description": "Case-insensitive substring of the component class, e.g. \"Valve\", \"CentrifugalPump\"."},
        "line_number": {"type": "string", "description": "Items on this line (line number or line tag; glob allowed)."},
        "spec": {"type": "string", "description": "Lines (and items on lines) with this piping class / spec (glob allowed)."},
        "regex": {"type": "string", "description": "Regex matched against tag, id, class and component name."},
        "attr_name": {"type": "string", "description": "Items having this attribute (exact name, case-insensitive)."},
        "attr_value": {"type": "string", "description": "With attr_name: attribute value equals this (glob allowed)."}
    })
}

impl Format for Plant {
    fn info(&self) -> &'static FormatInfo {
        if self.v2 {
            &DEXPI2
        } else {
            &PROTEUS
        }
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let h = String::from_utf8_lossy(head);
        if self.v2 {
            if dexpi2::looks_like(&h) {
                95
            } else {
                0
            }
        } else if h.contains("<PlantModel") {
            if h.contains("<PlantInformation") {
                100
            } else {
                90
            }
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "sections": {"type": "array", "items": {"type": "string", "enum": ["drawings", "counts", "equipment", "lines", "instruments", "loops", "quality"]}, "description": "Limit the overview to these sections (default: all)."}
                }
            }),
            Op::Query => {
                let mut props = filter_schema();
                let p = props.as_object_mut().expect("object");
                p.insert("attributes".into(), json!({"type": "boolean", "description": "Return one row per attribute (GenericAttributes / DEXPI data) of the matched items instead of item rows; always written to CSV."}));
                p.insert("connected_to".into(), json!({"type": "string", "description": "Tag or id: what is connected to it through piping (equipment reached, valves and fittings in between, lines used)."}));
                p.insert("include_signals".into(), json!({"type": "boolean", "description": "With connected_to: also walk instrument signal lines."}));
                p.insert("trace".into(), json!({"type": "object", "properties": {"from": {"type": "string"}, "to": {"type": "string"}}, "required": ["from", "to"], "description": "Shortest connection path between two tags, through lines, valves and fittings."}));
                p.insert("downstream_of".into(), json!({"type": "string", "description": "Tag or id: everything downstream in flow direction (segment from → to)."}));
                p.insert("upstream_of".into(), json!({"type": "string", "description": "Tag or id: everything upstream against flow direction."}));
                p.insert("max_depth".into(), json!({"type": "integer", "minimum": 1, "default": 50, "description": "Hop limit for downstream_of / upstream_of."}));
                p.insert("csv".into(), json!({"type": "boolean", "description": "Always write the rows to a CSV output."}));
                json!({"type": "object", "properties": props, "description": "Without connectivity keys, returns items matching all given filters (no filters = all items)."})
            }
            Op::Render => json!({
                "type": "object",
                "properties": {
                    "width": {"type": "integer", "default": DEFAULT_WIDTH, "minimum": 200, "maximum": 8000, "description": "PNG width in pixels."},
                    "mode": {"type": "string", "enum": ["auto", "drawing", "schematic"], "default": "auto", "description": "drawing = the file's own graphics; schematic = connectivity graph laid out automatically (equipment boxes, valve symbols, instrument bubbles); auto = drawing when the file has graphics."},
                    "highlight": {"type": ["string", "array"], "items": {"type": "string"}, "description": "Tags or ids to draw highlighted (red)."}
                }
            }),
            Op::Convert => json!({
                "type": "object",
                "properties": {
                    "width": {"type": "integer", "default": DEFAULT_WIDTH, "description": "PNG/SVG width for svg/png targets."},
                    "mode": {"type": "string", "enum": ["auto", "drawing", "schematic"], "description": "For svg/png: which picture (see render)."},
                    "lists": {"type": "array", "items": {"type": "string", "enum": ["equipment", "lines", "instruments", "nozzles", "components"]}, "description": "For csv: which lists to write (default equipment, lines, instruments)."}
                },
                "description": "Targets: csv (equipment, line and instrument lists), json (the common model: items, attributes, edges, quality issues), svg/png (the drawing), graphml (connectivity graph)."
            }),
            Op::Diff => json!({
                "type": "object",
                "properties": {
                    "width": {"type": "integer", "default": DEFAULT_WIDTH, "description": "Width of the before/after images."},
                    "render": {"type": "boolean", "default": true, "description": "Write before/after images with changes highlighted (removed red, added green, changed orange)."},
                    "mode": {"type": "string", "enum": ["auto", "drawing", "schematic"], "description": "Picture used for the before/after images."},
                    "ignore_attributes": {"type": "array", "items": {"type": "string"}, "description": "Attribute names to ignore (e.g. timestamps)."}
                },
                "description": "Items are matched by kind + tag (else id)."
            }),
            Op::Edit => json!({
                "type": "object",
                "properties": {
                    "changes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tag": {"type": "string", "description": "Item tag (or use id). For a line, the change also applies to its segments where they carry the attribute."},
                                "id": {"type": "string", "description": "Item id instead of tag."},
                                "attribute": {"type": "string", "description": "Proteus: an XML attribute of the element (TagName, ComponentClass, ...) or a GenericAttribute Name (e.g. PipingClassCodeAssignmentClass, NominalDiameter, Description). DEXPI 2.0: a Data property (e.g. PipingClassCode, NominalDiameterRepresentation, TagNameSequenceNumber)."},
                                "value": {"type": ["string", "number", "boolean"], "description": "New value. For DEXPI 2.0 enumerations, the bare literal keeps the enumeration path."},
                                "set": {"type": "string", "description": "Proteus GenericAttributes Set to restrict to (\"xml\" = element attribute)."},
                                "create": {"type": "boolean", "default": false, "description": "Add the attribute if the item lacks it."}
                            },
                            "required": ["attribute", "value"]
                        }
                    },
                    "out": {"type": "string", "description": "Output path (default <stem>.edited.<ext> next to the input)."},
                    "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input."}
                },
                "required": ["changes"]
            }),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (m, _) = self.load(ctx, path)?;
        let sections = str_list(args.get("sections"));
        let want = |s: &str| sections.is_empty() || sections.iter().any(|x| x == s);
        let mut truncated = false;
        let mut summary = serde_json::Map::new();
        summary.insert(
            "format".into(),
            json!(if self.v2 {
                "DEXPI 2.0"
            } else {
                "DEXPI 1.x / Proteus"
            }),
        );
        summary.insert("schema_version".into(), json!(m.schema_version));
        summary.insert("originating_system".into(), json!(m.originating_system));
        summary.insert("units".into(), json!(m.units));
        if want("drawings") {
            summary.insert("drawings".into(), json!(m.drawings));
            summary.insert(
                "graphics".into(),
                json!({"shapes": m.graphics.shapes.len(), "has_layout": !m.graphics.is_empty(), "extent": m.graphics.bounds().map(|(a, b)| [a, b])}),
            );
        }
        if want("counts") {
            let mut counts = BTreeMap::new();
            for it in &m.items {
                *counts.entry(it.kind.as_str()).or_insert(0usize) += 1;
            }
            counts.insert(
                "piping_connections",
                m.edges
                    .iter()
                    .filter(|e| e.kind == EdgeKind::Piping)
                    .count(),
            );
            counts.insert(
                "signal_connections",
                m.edges
                    .iter()
                    .filter(|e| e.kind == EdgeKind::Signal)
                    .count(),
            );
            summary.insert("counts".into(), json!(counts));
            summary.insert("by_class".into(), json!(m.counts_by_class()));
        }
        if want("equipment") {
            summary.insert(
                "equipment".into(),
                json!(cap(equipment_rows(&m), ctx, &mut truncated)),
            );
        }
        if want("lines") {
            summary.insert(
                "lines".into(),
                json!(cap(line_rows(&m), ctx, &mut truncated)),
            );
        }
        if want("instruments") {
            summary.insert(
                "instruments".into(),
                json!(cap(instrument_rows(&m), ctx, &mut truncated)),
            );
        }
        if want("loops") {
            let loops: Vec<Value> = m
                .of_kind(Kind::Loop)
                .map(|l| {
                    let members: Vec<&str> = m
                        .items
                        .iter()
                        .filter(|i| i.parent.as_deref() == Some(l.id.as_str()))
                        .map(|i| i.label())
                        .collect();
                    json!({"tag": l.tag, "id": l.id, "members": members})
                })
                .collect();
            summary.insert("loops".into(), json!(cap(loops, ctx, &mut truncated)));
        }
        if want("quality") {
            let unconnected: Vec<Value> = m
                .unconnected_nozzles()
                .iter()
                .map(|n| json!({"nozzle": m.describe(&n.id), "id": n.id}))
                .collect();
            summary.insert(
                "quality".into(),
                json!({
                    "unconnected_nozzles": cap(unconnected, ctx, &mut truncated),
                    "dangling": cap(m.dangling.clone(), ctx, &mut truncated),
                }),
            );
        }
        Ok(OpResult {
            summary: Value::Object(summary),
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (m, _) = self.load(ctx, path)?;
        let s = stem(path);
        let mut outputs = Vec::new();
        let mut truncated = false;
        let force_csv = args.get("csv").and_then(Value::as_bool).unwrap_or(false);
        let one = |key: &str| -> Result<Option<Vec<String>>, FmtError> {
            match args.get(key).and_then(Value::as_str) {
                None => Ok(None),
                Some(r) => {
                    let ids = m.resolve(r);
                    if ids.is_empty() {
                        Err(FmtError::Args(format!("no item with tag or id {r:?}")))
                    } else {
                        Ok(Some(ids))
                    }
                }
            }
        };
        if let Some(ids) = one("connected_to")? {
            let sig = args
                .get("include_signals")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (terms, between, vias) = m.connected(&ids[0], sig);
            let mut lines: Vec<String> = Vec::new();
            for v in &vias {
                let l = m
                    .get(v)
                    .and_then(|s| s.line.clone())
                    .map(|l| m.describe(&l))
                    .unwrap_or_else(|| m.describe(v));
                if !lines.contains(&l) {
                    lines.push(l);
                }
            }
            let rows: Vec<Value> = terms
                .iter()
                .filter_map(|t| m.get(t))
                .map(|it| item_row(&m, it))
                .collect();
            let via_rows: Vec<Value> = between
                .iter()
                .filter_map(|t| m.get(t))
                .filter(|i| i.kind != Kind::Nozzle)
                .map(|it| item_row(&m, it))
                .collect();
            return Ok(OpResult {
                summary: json!({"item": m.describe(&ids[0]), "connected_equipment": rows, "through": cap(via_rows, ctx, &mut truncated), "lines": lines}),
                outputs,
                truncated,
            });
        }
        if let Some(t) = args.get("trace") {
            let (a, b) = (
                t.get("from").and_then(Value::as_str),
                t.get("to").and_then(Value::as_str),
            );
            let (Some(a), Some(b)) = (a, b) else {
                return Err(FmtError::Args("trace needs {from, to}".into()));
            };
            let (ia, ib) = (m.resolve(a), m.resolve(b));
            if ia.is_empty() || ib.is_empty() {
                return Err(FmtError::Args(format!(
                    "unknown tag in trace: {}",
                    if ia.is_empty() { a } else { b }
                )));
            }
            let path = m.trace(&ia[0], &ib[0]);
            let Some(path) = path else {
                return Ok(OpResult {
                    summary: json!({"from": a, "to": b, "connected": false, "path": []}),
                    outputs,
                    truncated,
                });
            };
            let rows: Vec<Value> = path
                .iter()
                .filter_map(|id| m.get(id))
                .map(|it| {
                    let mut r = item_row(&m, it);
                    r["describe"] = json!(m.describe(&it.id));
                    r["is_valve"] = json!(it.is_valve());
                    r
                })
                .collect();
            let valves: Vec<String> = path
                .iter()
                .filter_map(|id| m.get(id))
                .filter(|i| i.is_valve())
                .map(|i| i.label().to_string())
                .collect();
            let rows = emit_rows(
                ctx,
                rows,
                &format!("{s}-trace"),
                force_csv,
                &mut outputs,
                &mut truncated,
            )?;
            return Ok(OpResult {
                summary: json!({"from": a, "to": b, "connected": true, "hops": path.len().saturating_sub(1), "valves": valves, "path": rows}),
                outputs,
                truncated,
            });
        }
        for (key, up) in [("downstream_of", false), ("upstream_of", true)] {
            if let Some(ids) = one(key)? {
                let depth = args.get("max_depth").and_then(Value::as_u64).unwrap_or(50) as usize;
                let reach = m.flow_reach(&ids[0], up, depth);
                let rows: Vec<Value> = reach
                    .iter()
                    .filter_map(|(id, d)| m.get(id).map(|it| (it, d)))
                    .map(|(it, d)| {
                        let mut r = item_row(&m, it);
                        r["hops"] = json!(d);
                        r
                    })
                    .collect();
                let n = rows.len();
                let rows = emit_rows(
                    ctx,
                    rows,
                    &format!("{s}-{key}"),
                    force_csv,
                    &mut outputs,
                    &mut truncated,
                )?;
                return Ok(OpResult {
                    summary: json!({key: m.describe(&ids[0]), "count": n, "items": rows}),
                    outputs,
                    truncated,
                });
            }
        }
        // Filtered items.
        let kind = match args.get("kind").and_then(Value::as_str) {
            Some(k) => {
                Some(Kind::parse(k).ok_or_else(|| FmtError::Args(format!("unknown kind {k:?}")))?)
            }
            None => None,
        };
        let re = match args.get("regex").and_then(Value::as_str) {
            Some(r) => {
                Some(regex::Regex::new(r).map_err(|e| FmtError::Args(format!("regex: {e}")))?)
            }
            None => None,
        };
        let tag = args.get("tag").and_then(Value::as_str);
        let class = args
            .get("class")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let attr_name = args.get("attr_name").and_then(Value::as_str);
        let attr_value = args.get("attr_value").and_then(Value::as_str);
        let line_q = args.get("line_number").and_then(Value::as_str);
        let spec_q = args.get("spec").and_then(Value::as_str);
        let infos: HashMap<String, model::LineInfo> = m
            .of_kind(Kind::Line)
            .map(|l| (l.id.clone(), m.line_info(l)))
            .collect();
        let line_ok = |it: &Item, q: &str, f: &dyn Fn(&model::LineInfo) -> Vec<String>| -> bool {
            let lid = if it.kind == Kind::Line {
                Some(&it.id)
            } else {
                it.line.as_ref()
            };
            lid.and_then(|l| infos.get(l))
                .is_some_and(|li| f(li).iter().any(|v| glob_match(q, v)))
        };
        let mut matched: Vec<&Item> = Vec::new();
        for it in &m.items {
            if kind.is_some_and(|k| it.kind != k)
                || tag.is_some_and(|t| !glob_match(t, &it.tag))
                || class
                    .as_ref()
                    .is_some_and(|c| !it.class.to_ascii_lowercase().contains(c.as_str()))
                || re.as_ref().is_some_and(|r| {
                    !(r.is_match(&it.tag)
                        || r.is_match(&it.id)
                        || r.is_match(&it.class)
                        || r.is_match(&it.name))
                })
                || attr_name.is_some_and(|n| {
                    !it.attrs.iter().any(|a| {
                        a.name.eq_ignore_ascii_case(n)
                            && attr_value.is_none_or(|v| glob_match(v, &a.value))
                    })
                })
                || line_q.is_some_and(|q| {
                    !line_ok(it, q, &|li| vec![li.line_number.clone(), li.tag.clone()])
                })
                || spec_q.is_some_and(|q| !line_ok(it, q, &|li| vec![li.spec.clone()]))
            {
                continue;
            }
            matched.push(it);
        }
        let n = matched.len();
        if args
            .get("attributes")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let rows: Vec<Value> = matched
                .iter()
                .flat_map(|it| it.attrs.iter().map(move |a| json!({"id": it.id, "tag": it.tag, "kind": it.kind.as_str(), "class": it.class, "set": a.set, "name": a.name, "value": a.value, "units": a.units})))
                .collect();
            let total = rows.len();
            let rows = emit_rows(
                ctx,
                rows,
                &format!("{s}-attributes"),
                true,
                &mut outputs,
                &mut truncated,
            )?;
            return Ok(OpResult {
                summary: json!({"items": n, "attribute_rows": total, "rows": rows}),
                outputs,
                truncated,
            });
        }
        let rows: Vec<Value> = matched
            .iter()
            .map(|it| {
                let mut r = item_row(&m, it);
                if it.kind == Kind::Line {
                    if let Some(li) = infos.get(&it.id) {
                        r["line_number"] = json!(li.line_number);
                        r["size"] = json!(li.size);
                        r["spec"] = json!(li.spec);
                        r["from"] = json!(li.from);
                        r["to"] = json!(li.to);
                    }
                }
                r
            })
            .collect();
        let rows = emit_rows(
            ctx,
            rows,
            &format!("{s}-query"),
            force_csv,
            &mut outputs,
            &mut truncated,
        )?;
        Ok(OpResult {
            summary: json!({"count": n, "items": rows}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (m, _) = self.load(ctx, path)?;
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("auto");
        let g = graphics_for(&m, mode);
        let mut hl = HashMap::new();
        for t in str_list(args.get("highlight")) {
            let ids = m.resolve(&t);
            if ids.is_empty() {
                return Err(FmtError::Args(format!(
                    "highlight: no item with tag or id {t:?}"
                )));
            }
            for id in ids {
                hl.insert(id, [220, 30, 30]);
            }
        }
        let width = width_arg(args);
        let title = m.drawings.first().map(|d| {
            if d.title.is_empty() {
                d.name.clone()
            } else {
                format!("{} - {}", d.name, d.title)
            }
        });
        let outputs = write_visual(
            ctx,
            &m,
            &g,
            &stem(path),
            width,
            &hl,
            None,
            title.as_deref().filter(|_| g.schematic),
            None,
        )?;
        ctx.check_deadline()?;
        Ok(OpResult {
            summary: json!({"mode": if g.schematic { "schematic" } else { "drawing" }, "shapes": g.shapes.len(), "width": width, "highlighted": hl.len()}),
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
        let (m, _) = self.load(ctx, path)?;
        let s = stem(path);
        match to {
            "svg" | "png" => self.render(ctx, path, args),
            "json" => {
                let p = ctx.out_path(&s, "json");
                let mut v = serde_json::to_value(&m).map_err(|e| FmtError::Other(e.to_string()))?;
                v["lines"] = json!(line_rows(&m));
                v["unconnected_nozzles"] = json!(m
                    .unconnected_nozzles()
                    .iter()
                    .map(|n| m.describe(&n.id))
                    .collect::<Vec<_>>());
                std::fs::write(
                    &p,
                    serde_json::to_vec_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                Ok(OpResult {
                    summary: json!({"items": m.items.len(), "edges": m.edges.len()}),
                    outputs: vec![Output::file(p)],
                    truncated: false,
                })
            }
            "graphml" => {
                let p = ctx.out_path(&s, "graphml");
                std::fs::write(&p, graphml(&m))?;
                let mut o = Output::file(p);
                o.kind = formats::OutputKind::Data;
                o.mime = "application/graphml+xml".into();
                Ok(OpResult {
                    summary: json!({"nodes": m.items.iter().filter(|i| matches!(i.kind, Kind::Equipment | Kind::Nozzle | Kind::Component | Kind::Instrument)).count(), "edges": m.edges.len()}),
                    outputs: vec![o],
                    truncated: false,
                })
            }
            "csv" => {
                let mut lists = str_list(args.get("lists"));
                if lists.is_empty() {
                    lists = vec!["equipment".into(), "lines".into(), "instruments".into()];
                }
                let mut outputs = Vec::new();
                let mut counts = serde_json::Map::new();
                for l in &lists {
                    let rows: Vec<Value> = match l.as_str() {
                        "equipment" => equipment_rows(&m),
                        "lines" => line_rows(&m).into_iter().map(|li| serde_json::to_value(li).unwrap_or_default()).collect(),
                        "instruments" => instrument_rows(&m),
                        "nozzles" => m.of_kind(Kind::Nozzle).map(|n| json!({"nozzle": m.describe(&n.id), "id": n.id, "class": n.class, "equipment": n.parent.as_ref().map(|p| m.describe(p))})).collect(),
                        "components" => m.of_kind(Kind::Component).map(|c| item_row(&m, c)).collect(),
                        other => return Err(FmtError::Args(format!("unknown list {other:?}"))),
                    };
                    counts.insert(l.clone(), json!(rows.len()));
                    let p = ctx.out_path(&format!("{s}-{l}"), "csv");
                    rows_to_csv(&rows, &p)?;
                    outputs.push(Output::file(p).with_role(l.clone()));
                }
                Ok(OpResult {
                    summary: Value::Object(counts),
                    outputs,
                    truncated: false,
                })
            }
            other => Err(FmtError::Unsupported(format!("convert to {other}"))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (ma, _) = self.load(ctx, a)?;
        let (mb, _) = self.load(ctx, b)?;
        let ignore = str_list(args.get("ignore_attributes"));
        let ka: BTreeMap<String, &Item> = ma.items.iter().map(|i| (i.key(), i)).collect();
        let kb: BTreeMap<String, &Item> = mb.items.iter().map(|i| (i.key(), i)).collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let (mut hla, mut hlb) = (HashMap::new(), HashMap::new());
        let (red, green, orange) = ([210, 30, 30], [20, 150, 50], [235, 130, 0]);
        let brief = |m: &Model, i: &Item| json!({"kind": i.kind.as_str(), "tag": i.tag, "id": i.id, "class": i.class, "describe": m.describe(&i.id)});
        for (k, ia) in &ka {
            match kb.get(k) {
                None => {
                    removed.push(brief(&ma, ia));
                    hla.insert(ia.id.clone(), red);
                }
                Some(ib) => {
                    let mut ch = Vec::new();
                    if ia.class != ib.class {
                        ch.push(json!({"field": "class", "before": ia.class, "after": ib.class}));
                    }
                    let pa = ia.parent.as_ref().and_then(|p| ma.get(p)).map(|p| p.key());
                    let pb = ib.parent.as_ref().and_then(|p| mb.get(p)).map(|p| p.key());
                    if pa != pb {
                        ch.push(json!({"field": "parent", "before": pa, "after": pb}));
                    }
                    let la = ia.line.as_ref().and_then(|p| ma.get(p)).map(|p| p.key());
                    let lb = ib.line.as_ref().and_then(|p| mb.get(p)).map(|p| p.key());
                    if la != lb {
                        ch.push(json!({"field": "line", "before": la, "after": lb}));
                    }
                    let attr_map = |i: &Item| -> BTreeMap<(String, String), String> {
                        i.attrs
                            .iter()
                            .filter(|x| !ignore.contains(&x.name))
                            .map(|x| {
                                (
                                    (x.set.clone(), x.name.clone()),
                                    if x.units.is_empty() {
                                        x.value.clone()
                                    } else {
                                        format!("{} {}", x.value, x.units)
                                    },
                                )
                            })
                            .collect()
                    };
                    let (aa, ab) = (attr_map(ia), attr_map(ib));
                    for (key, va) in &aa {
                        match ab.get(key) {
                            Some(vb) if vb == va => {}
                            vb => ch.push(json!({"attribute": key.1, "set": key.0, "before": va, "after": vb})),
                        }
                    }
                    for (key, vb) in &ab {
                        if !aa.contains_key(key) {
                            ch.push(json!({"attribute": key.1, "set": key.0, "before": null, "after": vb}));
                        }
                    }
                    if !ch.is_empty() {
                        changed.push(json!({"kind": ia.kind.as_str(), "tag": ia.tag, "id": ia.id, "changes": ch}));
                        hla.insert(ia.id.clone(), orange);
                        hlb.insert(ib.id.clone(), orange);
                    }
                }
            }
        }
        for (k, ib) in &kb {
            if !ka.contains_key(k) {
                added.push(brief(&mb, ib));
                hlb.insert(ib.id.clone(), green);
            }
        }
        // Connectivity: edges between owning items, keyed by item keys.
        let conn = |m: &Model| -> BTreeSet<(String, String, String)> {
            m.edges
                .iter()
                .filter_map(|e| {
                    let (f, t) = (m.get(&e.from)?, m.get(&e.to)?);
                    Some((
                        m.describe(&f.id),
                        m.describe(&t.id),
                        if e.kind == EdgeKind::Piping {
                            "piping".to_string()
                        } else {
                            "signal".to_string()
                        },
                    ))
                })
                .collect()
        };
        let (ca, cb) = (conn(&ma), conn(&mb));
        let conn_removed: Vec<Value> = ca
            .difference(&cb)
            .map(|(f, t, k)| json!({"from": f, "to": t, "kind": k}))
            .collect();
        let conn_added: Vec<Value> = cb
            .difference(&ca)
            .map(|(f, t, k)| json!({"from": f, "to": t, "kind": k}))
            .collect();
        let by_kind = |v: &[Value]| -> BTreeMap<String, usize> {
            let mut m = BTreeMap::new();
            for x in v {
                *m.entry(x["kind"].as_str().unwrap_or("").to_string())
                    .or_insert(0) += 1;
            }
            m
        };
        let (la, lb) = (line_rows(&ma), line_rows(&mb));
        let mut line_changes = Vec::new();
        for l in &la {
            if let Some(n) = lb
                .iter()
                .find(|x| x.line_number == l.line_number && !l.line_number.is_empty())
            {
                for (f, x, y) in [
                    ("size", &l.size, &n.size),
                    ("spec", &l.spec, &n.spec),
                    ("fluid", &l.fluid, &n.fluid),
                    ("from", &l.from, &n.from),
                    ("to", &l.to, &n.to),
                ] {
                    if x != y {
                        line_changes.push(json!({"line_number": l.line_number, "field": f, "before": x, "after": y}));
                    }
                }
            }
        }
        let mut truncated = false;
        let mut summary = json!({
            "a": a.display().to_string(), "b": b.display().to_string(),
            "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && conn_added.is_empty() && conn_removed.is_empty(),
            "counts": {"added": by_kind(&added), "removed": by_kind(&removed), "changed": by_kind(&changed), "connections_added": conn_added.len(), "connections_removed": conn_removed.len()},
            "line_list_changes": line_changes,
        });
        summary["added"] = json!(cap(added, ctx, &mut truncated));
        summary["removed"] = json!(cap(removed, ctx, &mut truncated));
        summary["changed"] = json!(cap(changed, ctx, &mut truncated));
        summary["connections_added"] = json!(cap(conn_added, ctx, &mut truncated));
        summary["connections_removed"] = json!(cap(conn_removed, ctx, &mut truncated));
        let mut outputs = Vec::new();
        if args.get("render").and_then(Value::as_bool).unwrap_or(true) {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("auto");
            let (ga, gb) = (graphics_for(&ma, mode), graphics_for(&mb, mode));
            let shared = if ga.schematic == gb.schematic {
                graphics::union(ga.bounds(), gb.bounds())
            } else {
                None
            };
            let width = width_arg(args);
            outputs.extend(write_visual(
                ctx,
                &ma,
                &ga,
                &format!("{}-before", stem(a)),
                width,
                &hla,
                shared,
                Some("before"),
                Some("before"),
            )?);
            outputs.extend(write_visual(
                ctx,
                &mb,
                &gb,
                &format!("{}-after", stem(b)),
                width,
                &hlb,
                shared,
                Some("after"),
                Some("after"),
            )?);
        }
        Ok(OpResult {
            summary,
            outputs,
            truncated,
        })
    }

    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (m, text) = self.load(ctx, path)?;
        let changes = edit::parse_changes(args)?;
        let (new_text, log) = if self.v2 {
            edit::edit_dexpi2(&text, &m, &changes)?
        } else {
            edit::edit_proteus(&text, &m, &changes)?
        };
        // Re-parse check: the result must load and carry the new values.
        let re = if self.v2 {
            dexpi2::parse(&new_text)
        } else {
            proteus::parse(&new_text)
        }
        .map_err(|e| FmtError::Other(format!("edited file failed to re-parse: {e}")))?;
        for entry in &log {
            let id = entry["id"].as_str().unwrap_or("");
            let attr = entry["attribute"].as_str().unwrap_or("");
            let want = entry["new"].as_str().unwrap_or("");
            let ok = re
                .get(id)
                .is_some_and(|it| it.attrs.iter().any(|a| a.name == attr && a.value == want));
            if !ok {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: {id}.{attr} is not {want:?} after the edit"
                )));
            }
        }
        let out: PathBuf = if args
            .get("in_place")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            path.to_path_buf()
        } else if let Some(o) = args.get("out").and_then(Value::as_str) {
            PathBuf::from(o)
        } else {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("xml");
            path.with_file_name(format!("{}.edited.{ext}", stem(path)))
        };
        std::fs::write(&out, &new_text)?;
        let changed_bytes = text.len().abs_diff(new_text.len());
        Ok(OpResult {
            summary: json!({"written": out.display().to_string(), "edits": log, "verified": true, "items": re.items.len(), "size_delta_bytes": changed_bytes}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
