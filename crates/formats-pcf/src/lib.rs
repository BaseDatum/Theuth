//! PCF (piping component file, Alias/Hexagon ISOGEN) support: lossless parser and writer, inspect,
//! query/BOM, 3D GLB + PNG views, schematic isometric SVG, component-level diff, and attribute edits.

mod bom;
mod crop;
mod diff;
mod geom;
mod iso;
mod model;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, edit_target};
use serde_json::{Value, json};

pub use model::{Document, Pcf};

static INFO: FormatInfo = FormatInfo {
    id: "pcf",
    name: "PCF (ISOGEN piping component file)",
    family: "piping",
    extensions: &["pcf"],
    used_for: "Piping isometric data exported by AutoCAD Plant 3D, SmartPlant/S3D, PDMS/E3D, CADWorx: components, welds, supports, BOM",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["csv", "json", "glb", "svg", "png"],
};

pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(PcfFormat));
}

pub struct PcfFormat;

pub(crate) fn load(path: &Path) -> Result<Pcf, FmtError> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(b"\x01fcp") {
        return Err(FmtError::Parse(
            "this .pcf is an X11 bitmap font, not a piping component file".into(),
        ));
    }
    let pcf = Pcf::parse(&bytes);
    if pcf.components.is_empty() && pcf.pipelines.is_empty() {
        return Err(FmtError::Parse(
            "no PIPELINE-REFERENCE or component records found".into(),
        ));
    }
    Ok(pcf)
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn round3(p: [f64; 3]) -> Vec<f64> {
    p.iter().map(|v| bom::round(*v)).collect()
}

/// Component filter shared by query and edit.
struct Filter {
    types: Vec<String>,
    bore: Option<f64>,
    bore_min: Option<f64>,
    bore_max: Option<f64>,
    item_code: Option<String>,
    skey: Option<String>,
    text: Option<String>,
    identifier: Option<String>,
    record: Option<usize>,
    pipeline: Option<String>,
    attributes: Vec<(String, String)>,
    exact: bool,
}

impl Filter {
    fn from(a: &Value) -> Result<Filter, FmtError> {
        let types = match a.get("type") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(v)) => v
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            None | Some(Value::Null) => vec![],
            Some(_) => {
                return Err(FmtError::Args(
                    "type must be a string or array of strings".into(),
                ));
            }
        };
        let attributes = match a.get("attribute") {
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_ascii_uppercase(),
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect(),
            None | Some(Value::Null) => vec![],
            Some(_) => {
                return Err(FmtError::Args(
                    "attribute must be an object {KEY: value}".into(),
                ));
            }
        };
        Ok(Filter {
            types,
            bore: a.get("bore").and_then(Value::as_f64),
            bore_min: a.get("bore_min").and_then(Value::as_f64),
            bore_max: a.get("bore_max").and_then(Value::as_f64),
            item_code: str_arg(a, "item_code").map(str::to_ascii_lowercase),
            skey: str_arg(a, "skey").map(str::to_ascii_uppercase),
            text: str_arg(a, "text").map(str::to_ascii_lowercase),
            identifier: str_arg(a, "identifier").map(str::to_string),
            record: a.get("record").and_then(Value::as_u64).map(|n| n as usize),
            pipeline: str_arg(a, "pipeline").map(str::to_string),
            attributes,
            exact: a.get("exact").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    fn is_empty(&self) -> bool {
        self.types.is_empty()
            && self.bore.is_none()
            && self.bore_min.is_none()
            && self.bore_max.is_none()
            && self.item_code.is_none()
            && self.skey.is_none()
            && self.text.is_none()
            && self.identifier.is_none()
            && self.record.is_none()
            && self.pipeline.is_none()
            && self.attributes.is_empty()
    }

    fn matches(&self, pcf: &Pcf, c: &model::Component) -> bool {
        // Keywords match case-insensitively; an all-lowercase value also matches a display group ("valve").
        let type_ok = |t: &String| {
            t.eq_ignore_ascii_case(&c.kind)
                || (*t == t.to_ascii_lowercase() && t == geom::group_of(&c.kind))
        };
        if !self.types.is_empty() && !self.types.iter().any(type_ok) {
            return false;
        }
        let bores: Vec<f64> = c.all_points().filter_map(|p| p.bore).collect();
        let text_match = |have: Option<&str>, want: &str| {
            have.is_some_and(|h| {
                if self.exact {
                    h.eq_ignore_ascii_case(want)
                } else {
                    h.to_ascii_lowercase().contains(&want.to_ascii_lowercase())
                }
            })
        };
        let checks = [
            self.bore
                .is_none_or(|b| bores.iter().any(|x| (x - b).abs() < 1e-6)),
            self.bore_min.is_none_or(|b| bores.iter().any(|x| *x >= b)),
            self.bore_max.is_none_or(|b| bores.iter().any(|x| *x <= b)),
            self.item_code
                .as_deref()
                .is_none_or(|code| text_match(c.item_code.as_deref(), code)),
            self.skey.as_deref().is_none_or(|sk| {
                c.skey
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(sk))
            }),
            self.text
                .as_deref()
                .is_none_or(|t| text_match(c.description.as_deref(), t)),
            self.identifier
                .as_deref()
                .is_none_or(|id| c.identifier.as_deref() == Some(id)),
            self.record.is_none_or(|r| c.record + 1 == r),
            self.pipeline.as_deref().is_none_or(|p| {
                c.pipeline
                    .is_some_and(|i| pcf.pipelines[i].reference.eq_ignore_ascii_case(p))
            }),
        ];
        if checks.contains(&false) {
            return false;
        }
        let rec = pcf.record(c);
        self.attributes.iter().all(|(k, want)| {
            rec.get_all(k).any(|v| {
                want.is_empty()
                    || want == "*"
                    || v.to_ascii_lowercase().contains(&want.to_ascii_lowercase())
            })
        })
    }
}

fn filter_schema() -> serde_json::Map<String, Value> {
    let v = json!({
        "type": {"description": "Component keyword(s) (PIPE, ELBOW, BEND, TEE, OLET, FLANGE, VALVE, WELD, SUPPORT, ...) or display group (pipe, elbow, tee, reducer, flange, valve, instrument, gasket, weld, support, bolt, filter, fitting, misc).", "oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
        "bore": {"type": "number", "description": "Exact nominal bore, in the file's UNITS-BORE (e.g. 4 for 4\" or 100 for DN100); matches any end/branch bore."},
        "bore_min": {"type": "number", "description": "Any bore >= this."},
        "bore_max": {"type": "number", "description": "Any bore <= this."},
        "item_code": {"type": "string", "description": "ITEM-CODE substring, case-insensitive (exact with exact=true)."},
        "skey": {"type": "string", "description": "Symbol key, exact (e.g. ELBW, VVFL, FLWN, WW)."},
        "text": {"type": "string", "description": "Substring of ITEM-DESCRIPTION / MATERIALS DESCRIPTION."},
        "identifier": {"type": "string", "description": "COMPONENT-IDENTIFIER / UNIQUE-COMPONENT-IDENTIFIER / UCI, exact."},
        "record": {"type": "integer", "minimum": 1, "description": "1-based record number as reported by inspect/query."},
        "pipeline": {"type": "string", "description": "PIPELINE-REFERENCE the component belongs to."},
        "attribute": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Attribute filters {KEY: substring}; \"*\" or \"\" only requires the attribute to be present. E.g. {\"PIPING-SPEC\": \"CS300\"}."},
        "exact": {"type": "boolean", "default": false, "description": "Exact (case-insensitive) item_code/text matching instead of substring."}
    });
    v.as_object().cloned().unwrap_or_default()
}

fn write_text(path: &Path, s: &str) -> Result<(), FmtError> {
    std::fs::write(path, s).map_err(FmtError::from)
}

/// CSV headers and rows for a query result.
type CsvTable<'a> = (Vec<&'a str>, Vec<Vec<String>>);

fn rows_csv(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: Vec<Vec<String>>,
) -> Result<Output, FmtError> {
    let out = ctx.out_path(stem, "csv");
    let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
    formats::table::write_csv(&h, &rows, &out)?;
    Ok(Output::file(out))
}

fn file_stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pcf")
        .to_string()
}

/// Write a schematic isometric SVG and its PNG.
fn iso_outputs(
    ctx: &Ctx,
    stem: &str,
    svg: &str,
    width: u32,
    role: &str,
) -> Result<Vec<Output>, FmtError> {
    let svg_path = ctx.out_path(&format!("{stem}-iso"), "svg");
    write_text(&svg_path, svg)?;
    let png_path = ctx.out_path(&format!("{stem}-iso"), "png");
    formats::render::svg_to_png(svg, &png_path, width)?;
    Ok(vec![
        Output::file(png_path).with_role(role),
        Output::file(svg_path).with_role(format!("{role}-svg")),
    ])
}

fn json_model(pcf: &Pcf) -> Value {
    json!({
        "units": units_json(pcf),
        "header": header_json(pcf),
        "pipelines": pcf.pipelines.iter().map(|p| json!({"reference": p.reference, "record": p.record + 1, "attributes": pcf.attributes(p.record)})).collect::<Vec<_>>(),
        "components": pcf.components.iter().map(|c| bom::component_row(pcf, c)).collect::<Vec<_>>(),
        "end_connections": end_json(pcf),
        "materials": pcf.materials.iter().map(|m| json!({"record": m.record + 1, "item_code": m.item_code, "material_identifier": m.material_id, "description": m.description, "attributes": pcf.attributes(m.record)})).collect::<Vec<_>>(),
        "bom": bom::bom(pcf).iter().map(|r| r.to_json(pcf)).collect::<Vec<_>>(),
    })
}

fn units_json(pcf: &Pcf) -> Value {
    json!({"bore": pcf.units.bore, "co_ords": pcf.units.coords, "weight": pcf.units.weight, "bolt_dia": pcf.units.bolt_dia, "bolt_length": pcf.units.bolt_length})
}

fn header_json(pcf: &Pcf) -> Value {
    let mut m = serde_json::Map::new();
    for (r, c) in pcf.doc.records.iter().zip(&pcf.classes) {
        if *c == model::Class::Header {
            m.insert(r.keyword().to_string(), Value::String(r.head.value.clone()));
        }
    }
    Value::Object(m)
}

fn end_json(pcf: &Pcf) -> Vec<Value> {
    pcf.end_records()
        .map(|(i, r)| {
            let xyz = r
                .get("CO-ORDS")
                .or(r.get("END-POINT"))
                .and_then(model::parse_num_triple);
            json!({
                "record": i + 1,
                "type": r.keyword(),
                "xyz": xyz.map(round3),
                "reference": r.get("CONNECTION-REFERENCE").or(r.get("PIPELINE-REFERENCE")),
                "continuation": r.has_flag("CONTINUATION"),
            })
        })
        .collect()
}

impl PcfFormat {
    fn render_impl(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let pcf = load(path)?;
        let stem = file_stem(path);
        let width = a
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(200, 8000) as u32;
        let views: Vec<String> = match a.get("views") {
            Some(Value::Array(v)) => v
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => vec!["iso".into(), "top".into()],
        };
        for v in &views {
            if !matches!(v.as_str(), "iso" | "top" | "front" | "right") {
                return Err(FmtError::Args(format!(
                    "unknown view {v:?}; use iso, top, front or right"
                )));
            }
        }
        let want_model = a.get("model").and_then(Value::as_bool).unwrap_or(true);
        let want_schematic = a.get("schematic").and_then(Value::as_bool).unwrap_or(true);
        let mut outputs = Vec::new();
        if want_schematic {
            let svg = iso::draw(&pcf, &HashMap::new(), "", None);
            outputs.extend(iso_outputs(ctx, &stem, &svg, width, "isometric")?);
        }
        if want_model {
            ctx.check_deadline()?;
            let meshes = geom::build_meshes(&pcf, None, &|_| None);
            let glb = ctx.out_path(&stem, "glb");
            formats::mesh::write_glb(&meshes, &glb)?;
            outputs.push(Output::file(&glb).with_role("model"));
            for v in &views {
                ctx.check_deadline()?;
                let png = ctx.out_path(&format!("{stem}-3d-{v}"), "png");
                formats::mesh::render_png(&meshes, &png, v, width)?;
                outputs.push(Output::file(png).with_role(v.as_str()));
            }
        }
        let f = geom::Frame::new(&pcf, None);
        Ok(OpResult {
            summary: json!({
                "components": pcf.components.len(),
                "pipelines": pcf.pipelines.iter().map(|p| &p.reference).collect::<Vec<_>>(),
                "model_frame": {"units": "m", "up": "Z (glTF output rotated to Y-up)", "origin_m": round3(f.origin_m), "scale_file_to_m": f.scale},
                "colors": {"pipe": "grey-blue", "elbow": "blue", "tee": "teal", "reducer": "purple", "flange": "yellow", "valve": "red", "instrument": "pink", "support": "orange", "weld/gasket": "dark"},
            }),
            outputs,
            truncated: false,
        })
    }
}

impl Format for PcfFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"\x01fcp") {
            return 0;
        }
        let text = String::from_utf8_lossy(head);
        let ext = formats::ext_of(path) == "pcf";
        if text.contains("PIPELINE-REFERENCE") || text.contains("ISOGEN-FILES") {
            return 95;
        }
        if text.contains("UNITS-BORE")
            || (text.contains("END-POINT") && text.contains("UNITS-CO-ORDS"))
        {
            return 85;
        }
        if ext && !head.contains(&0) { 30 } else { 0 }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => {
                json!({"type": "object", "properties": {}, "description": "No arguments: returns header, units, pipeline attributes, component counts by type, pipe length, bore sizes, bounds and end connections."})
            }
            Op::Query => {
                let mut props = filter_schema();
                props.insert("select".into(), json!({"type": "string", "enum": ["components", "bom", "welds", "supports", "materials", "end_connections"], "default": "components", "description": "components: one row per matching component; bom: aggregated by item code, size and description (qty, total pipe length, weight); welds / supports: WELD / SUPPORT components; materials: the MATERIALS section; end_connections: END-POSITION-*, END-CONNECTION-* and CONTINUATION records. Filters apply to components, bom, welds and supports."}));
                props.insert("csv".into(), json!({"type": "boolean", "default": false, "description": "Always write a CSV output (written anyway above 50 rows)."}));
                json!({"type": "object", "properties": props})
            }
            Op::Render => json!({"type": "object", "properties": {
                "views": {"type": "array", "items": {"type": "string", "enum": ["iso", "top", "front", "right"]}, "default": ["iso", "top"], "description": "Shaded 3D PNG views of the model."},
                "width": {"type": "integer", "minimum": 200, "maximum": 8000, "default": 1600, "description": "PNG width in pixels."},
                "model": {"type": "boolean", "default": true, "description": "Write the GLB model (pipe cylinders, elbow tori, fitting solids coloured by type) and its PNG views."},
                "schematic": {"type": "boolean", "default": true, "description": "Write the schematic isometric drawing (true 30° iso, symbols, bore labels, BOM balloons and BOM table) as SVG + PNG."}
            }}),
            Op::Convert => json!({"type": "object", "properties": {
                "width": {"type": "integer", "default": 1600, "description": "PNG width for to=png (the schematic isometric)."}
            }, "description": "to: csv (one row per component), json (full model: units, header, pipelines, components, materials, BOM), glb (3D model, Z-up metres rotated to glTF Y-up), svg / png (schematic isometric)."}),
            Op::Diff => json!({"type": "object", "properties": {
                "tolerance": {"type": "number", "default": 1.0, "description": "Coordinate tolerance in millimetres for matching components between the two files."},
                "images": {"type": "boolean", "default": true, "description": "Write before/after isometric PNGs with removed (red), added (green) and changed (amber) components highlighted."}
            }, "description": "Components are matched by type and coordinates (within tolerance), then by type + item code near the same place (reported as moved). Reports added, removed and changed components with record numbers and field-level changes, plus header/pipeline attribute changes."}),
            Op::Edit => {
                let mut props = serde_json::Map::new();
                props.insert("target".into(), json!({"type": "string", "enum": ["component", "pipeline", "header"], "default": "component", "description": "component: attribute lines of components selected by `where`; pipeline: PIPELINE-REFERENCE value (key PIPELINE-REFERENCE) or its attributes; header: top-level keywords such as UNITS-WEIGHT or ISOGEN-FILES."}));
                props.insert("where".into(), json!({"type": "object", "properties": filter_schema(), "description": "Component selector (same filters as query). Required for target=component."}));
                props.insert("pipeline".into(), json!({"type": "string", "description": "For target=pipeline: which PIPELINE-REFERENCE (default: the first)."}));
                props.insert("all".into(), json!({"type": "boolean", "default": false, "description": "Allow `where` to select more than one component."}));
                props.insert("set".into(), json!({"type": "object", "additionalProperties": {"type": "string"}, "description": "Attributes to set, e.g. {\"ITEM-CODE\": \"CS300-1002\", \"COMPONENT-ATTRIBUTE1\": \"X\"}. Existing lines keep their indent and spacing; missing ones are appended."}));
                props.insert("unset".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Attribute keys to remove."}));
                props.insert("out".into(), json!({"type": "string", "description": "Output path (default <stem>.edited.pcf next to the input)."}));
                props.insert("in_place".into(), json!({"type": "boolean", "default": false, "description": "Overwrite the input."}));
                json!({"type": "object", "properties": props, "description": "Untouched records are written byte-for-byte."})
            }
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let pcf = load(path)?;
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
        for c in &pcf.components {
            *counts.entry(c.kind.clone()).or_default() += 1;
        }
        for (r, c) in pcf.doc.records.iter().zip(&pcf.classes) {
            if *c == model::Class::Other {
                *unknown.entry(r.keyword().to_string()).or_default() += 1;
            }
        }
        let mut bores: BTreeMap<String, (f64, usize)> = BTreeMap::new();
        for c in &pcf.components {
            let mut seen = Vec::new();
            for b in c.all_points().filter_map(|p| p.bore).filter(|b| *b > 0.0) {
                if !seen.contains(&b.to_bits()) {
                    seen.push(b.to_bits());
                    bores.entry(format!("{b:012.4}")).or_insert((b, 0)).1 += 1;
                }
            }
        }
        let pipe_len: f64 = pcf
            .components
            .iter()
            .filter(|c| c.kind.starts_with("PIPE"))
            .map(|c| c.length())
            .sum();
        let weight: f64 = pcf.components.iter().filter_map(|c| c.weight).sum();
        let bounds = pcf.bounds().map(|(lo, hi)| json!({"min": round3(lo), "max": round3(hi), "size": round3([hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]]), "units": pcf.units.coords}));
        let max_attrs = ctx.max_rows;
        let mut truncated = false;
        let pipelines: Vec<Value> = pcf
            .pipelines
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut attrs = pcf.attributes(p.record);
                if attrs.len() > max_attrs {
                    truncated = true;
                    attrs = attrs.into_iter().take(max_attrs).collect();
                }
                json!({"reference": p.reference, "record": p.record + 1, "attributes": attrs, "components": pcf.components.iter().filter(|c| c.pipeline == Some(i)).count()})
            })
            .collect();
        let size = std::fs::metadata(path)?.len();
        let mut ends = end_json(&pcf);
        if ends.len() > ctx.max_rows {
            ends.truncate(ctx.max_rows);
            truncated = true;
        }
        Ok(OpResult {
            summary: json!({
                "format": "pcf",
                "size_bytes": size,
                "encoding": match pcf.doc.encoding { model::Encoding::Utf8 => if pcf.doc.bom { "utf-8 (BOM)" } else { "utf-8" }, model::Encoding::Latin1 => "latin-1" },
                "line_ending": if pcf.doc.eol == "\r\n" { "CRLF" } else { "LF" },
                "records": pcf.doc.records.len(),
                "header": header_json(&pcf),
                "units": units_json(&pcf),
                "pipelines": pipelines,
                "components": pcf.components.len(),
                "counts_by_type": counts,
                "unknown_records": unknown,
                "total_pipe_length": {"file_units": bom::round(pipe_len), "units": pcf.units.coords, "m": bom::round(pipe_len * pcf.units.coord_to_mm() / 1000.0)},
                "bore_sizes": bores.values().map(|(b, n)| json!({"bore": b, "label": pcf.bore_label(*b), "components": n})).collect::<Vec<_>>(),
                "bounds": bounds,
                "end_connections": ends,
                "welds": counts.get("WELD").copied().unwrap_or(0),
                "supports": counts.get("SUPPORT").copied().unwrap_or(0),
                "materials": pcf.materials.len(),
                "bom_lines": bom::bom(&pcf).len(),
                "total_weight": if weight > 0.0 { Some(json!({"value": bom::round(weight), "units": pcf.units.weight})) } else { None },
            }),
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let pcf = load(path)?;
        let filter = Filter::from(a)?;
        let select = str_arg(a, "select").unwrap_or("components");
        let force_csv = a.get("csv").and_then(Value::as_bool).unwrap_or(false);
        let stem = format!("{}-{select}", file_stem(path));
        let selected: Vec<&model::Component> = pcf
            .components
            .iter()
            .filter(|c| match select {
                "welds" => c.kind == "WELD",
                "supports" => c.kind == "SUPPORT",
                _ => true,
            })
            .filter(|c| filter.matches(&pcf, c))
            .collect();
        let (rows, csv): (Vec<Value>, Option<CsvTable>) = match select {
            "components" | "welds" | "supports" => (
                selected.iter().map(|c| bom::component_row(&pcf, c)).collect(),
                Some((bom::CSV_HEADERS.to_vec(), selected.iter().map(|c| bom::component_csv_row(&pcf, c)).collect())),
            ),
            "bom" => {
                let keep: Vec<usize> = selected.iter().map(|c| c.record).collect();
                let mut sub = pcf.clone();
                sub.components.retain(|c| keep.contains(&c.record));
                let rows = bom::bom(&sub);
                let csv_rows = rows
                    .iter()
                    .map(|r| vec![r.pt.to_string(), r.qty(&pcf), r.count.to_string(), r.size.clone(), r.item_code.clone(), r.description.clone(), r.kind.clone(), bom::round(r.length).to_string(), bom::round(r.weight).to_string()])
                    .collect();
                (
                    rows.iter().map(|r| r.to_json(&pcf)).collect(),
                    Some((vec!["pt", "qty", "count", "size", "item_code", "description", "type", "length", "weight"], csv_rows)),
                )
            }
            "materials" => (
                pcf.materials
                    .iter()
                    .map(|m| json!({"record": m.record + 1, "item_code": m.item_code, "material_identifier": m.material_id, "description": m.description, "attributes": pcf.attributes(m.record)}))
                    .collect(),
                Some((
                    vec!["record", "item_code", "material_identifier", "description"],
                    pcf.materials
                        .iter()
                        .map(|m| vec![(m.record + 1).to_string(), m.item_code.clone().unwrap_or_default(), m.material_id.clone().unwrap_or_default(), m.description.clone().unwrap_or_default()])
                        .collect(),
                )),
            ),
            "end_connections" => (end_json(&pcf), None),
            other => return Err(FmtError::Args(format!("unknown select {other:?}"))),
        };
        let total = rows.len();
        let mut outputs = Vec::new();
        if let Some((headers, csv_rows)) = csv
            && (force_csv || total > 50)
        {
            outputs.push(rows_csv(ctx, &stem, &headers, csv_rows)?);
        }
        let truncated = total > ctx.max_rows;
        let rows: Vec<Value> = rows.into_iter().take(ctx.max_rows).collect();
        let mut summary =
            json!({"select": select, "total": total, "returned": rows.len(), "rows": rows});
        if select == "bom" {
            summary["units"] = json!({"length": pcf.units.coords, "bore": pcf.units.bore, "weight": pcf.units.weight});
        }
        if !filter.is_empty() && matches!(select, "materials" | "end_connections") {
            summary["note"] = json!("filters apply to components, bom, welds and supports only");
        }
        Ok(OpResult {
            summary,
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        self.render_impl(ctx, path, a)
    }

    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, a: &Value) -> Result<OpResult, FmtError> {
        let pcf = load(path)?;
        let stem = file_stem(path);
        let out = match to {
            "csv" => rows_csv(
                ctx,
                &stem,
                bom::CSV_HEADERS,
                pcf.components
                    .iter()
                    .map(|c| bom::component_csv_row(&pcf, c))
                    .collect(),
            )?,
            "json" => {
                let p = ctx.out_path(&stem, "json");
                let s = serde_json::to_string_pretty(&json_model(&pcf))
                    .map_err(|e| FmtError::Other(e.to_string()))?;
                write_text(&p, &s)?;
                Output::file(p)
            }
            "glb" => {
                let p = ctx.out_path(&stem, "glb");
                formats::mesh::write_glb(&geom::build_meshes(&pcf, None, &|_| None), &p)?;
                Output::file(p)
            }
            "svg" => {
                let p = ctx.out_path(&format!("{stem}-iso"), "svg");
                write_text(&p, &iso::draw(&pcf, &HashMap::new(), "", None))?;
                Output::file(p)
            }
            "png" => {
                let p = ctx.out_path(&format!("{stem}-iso"), "png");
                let width = a
                    .get("width")
                    .and_then(Value::as_u64)
                    .unwrap_or(1600)
                    .clamp(200, 8000) as u32;
                formats::render::svg_to_png(
                    &iso::draw(&pcf, &HashMap::new(), "", None),
                    &p,
                    width,
                )?;
                Output::file(p)
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "pcf → {other}; supported: csv, json, glb, svg, png"
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"to": to, "components": pcf.components.len(), "path": out.path}),
            outputs: vec![out],
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff::diff(ctx, a, b, args)
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let mut pcf = load(path)?;
        let set: Vec<(String, String)> = match a.get("set") {
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect(),
            None | Some(Value::Null) => vec![],
            Some(_) => return Err(FmtError::Args("set must be an object {KEY: value}".into())),
        };
        let unset: Vec<String> = a
            .get("unset")
            .and_then(Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if set.is_empty() && unset.is_empty() {
            return Err(FmtError::Args(
                "nothing to do: give `set` and/or `unset`".into(),
            ));
        }
        for (k, v) in &set {
            if k.trim().is_empty() || k.contains(char::is_whitespace) || v.contains(['\n', '\r']) {
                return Err(FmtError::Args(format!(
                    "invalid attribute {k:?}: keys are single tokens and values single lines"
                )));
            }
        }
        let target = str_arg(a, "target").unwrap_or(if a.get("where").is_some() {
            "component"
        } else {
            ""
        });
        let mut changes = Vec::new();
        match target {
            "component" => {
                let w = a
                    .get("where")
                    .ok_or_else(|| FmtError::Args("target=component needs `where`".into()))?;
                let f = Filter::from(w)?;
                if f.is_empty() {
                    return Err(FmtError::Args(
                        "`where` must contain at least one filter".into(),
                    ));
                }
                let recs: Vec<usize> = pcf
                    .components
                    .iter()
                    .filter(|c| f.matches(&pcf, c))
                    .map(|c| c.record)
                    .collect();
                if recs.is_empty() {
                    return Err(FmtError::Args("`where` matched no component".into()));
                }
                if recs.len() > 1 && !a.get("all").and_then(Value::as_bool).unwrap_or(false) {
                    return Err(FmtError::Args(format!(
                        "`where` matched {} components (records {:?}); pass all=true or narrow it",
                        recs.len(),
                        recs.iter().map(|r| r + 1).collect::<Vec<_>>()
                    )));
                }
                for r in recs {
                    for (k, v) in &set {
                        let old = pcf.doc.set_attr(r, k, v);
                        changes.push(json!({"record": r + 1, "key": k, "old": old, "new": v}));
                    }
                    for k in &unset {
                        let n = pcf.doc.unset_attr(r, k);
                        changes.push(json!({"record": r + 1, "key": k, "removed": n}));
                    }
                }
            }
            "pipeline" => {
                let p = match str_arg(a, "pipeline") {
                    Some(name) => pcf
                        .pipelines
                        .iter()
                        .find(|p| p.reference.eq_ignore_ascii_case(name)),
                    None => pcf.pipelines.first(),
                }
                .ok_or_else(|| FmtError::Args("pipeline not found".into()))?
                .record;
                for (k, v) in &set {
                    if k.eq_ignore_ascii_case("PIPELINE-REFERENCE") {
                        let old = pcf.doc.set_head_value(p, v);
                        changes.push(json!({"record": p + 1, "key": k, "old": old, "new": v}));
                    } else {
                        let old = pcf.doc.set_attr(p, k, v);
                        changes.push(json!({"record": p + 1, "key": k, "old": old, "new": v}));
                    }
                }
                for k in &unset {
                    let n = pcf.doc.unset_attr(p, k);
                    changes.push(json!({"record": p + 1, "key": k, "removed": n}));
                }
            }
            "header" => {
                if !unset.is_empty() {
                    return Err(FmtError::Args(
                        "header keywords cannot be unset; set them instead".into(),
                    ));
                }
                for (k, v) in &set {
                    let k_up = k.to_ascii_uppercase();
                    match pcf
                        .doc
                        .records
                        .iter()
                        .position(|r| r.keyword().eq_ignore_ascii_case(&k_up))
                    {
                        Some(i) => {
                            let old = pcf.doc.set_head_value(i, v);
                            changes
                                .push(json!({"record": i + 1, "key": k_up, "old": old, "new": v}));
                        }
                        None => {
                            // Insert after the last header record, before PIPELINE-REFERENCE.
                            let at = pcf
                                .classes
                                .iter()
                                .rposition(|c| *c == model::Class::Header)
                                .map_or(0, |p| p + 1);
                            let raw = format!("{k_up} {v}{}", pcf.doc.eol);
                            let rec = Document::parse_bytes(raw.as_bytes()).records.remove(0);
                            pcf.doc.records.insert(at, rec);
                            pcf.classes.insert(at, model::Class::Header);
                            changes.push(
                                json!({"record": at + 1, "key": k_up, "old": null, "new": v}),
                            );
                        }
                    }
                }
            }
            "" => {
                return Err(FmtError::Args(
                    "give target (component, pipeline or header)".into(),
                ));
            }
            other => return Err(FmtError::Args(format!("unknown target {other:?}"))),
        }
        let out = edit_target(path, a);
        std::fs::write(&out, pcf.doc.to_bytes())?;
        Ok(OpResult {
            summary: json!({"written": out, "changes": changes}),
            outputs: vec![Output::file(&out).with_role("edited")],
            truncated: false,
        })
    }
}
