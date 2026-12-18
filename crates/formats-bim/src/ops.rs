//! The IFC operations.

use crate::geom::{self, Bbox, Geometry, class_color, hex, round3};
use crate::model::{Element, Model, is_spatial_container, lookup_schema};
use formats::mesh::{Mesh, render_png, render_png_framed, write_glb};
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

const CSV_AUTO_ROWS: usize = 50;
const DEFAULT_WIDTH: u32 = 1600;
const VIEWS: [&str; 4] = ["iso", "top", "front", "right"];

// ------------------------------------------------------------------ args

fn strs(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn flag(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn width(args: &Value) -> Result<u32, FmtError> {
    match args.get("width") {
        None | Some(Value::Null) => Ok(DEFAULT_WIDTH),
        Some(v) => v
            .as_u64()
            .filter(|w| (64..=8192).contains(w))
            .map(|w| w as u32)
            .ok_or_else(|| FmtError::Args("width must be an integer in 64..=8192".into())),
    }
}

fn check_view(v: &str) -> Result<(), FmtError> {
    if VIEWS.contains(&v) {
        Ok(())
    } else {
        Err(FmtError::Args(format!(
            "unknown view {v:?}; use one of {VIEWS:?}"
        )))
    }
}

/// Element selection shared by query, render, convert.
struct Filter {
    classes: Vec<String>,
    exclude: Vec<String>,
    storeys: Vec<String>,
    gids: HashSet<String>,
    name: Option<String>,
    conds: Vec<Cond>,
    include_spatial: bool,
    include_spaces: bool,
    include_openings: bool,
}

struct Cond {
    set: String,
    prop: String,
    op: String,
    value: Option<Value>,
}

impl Filter {
    fn from_args(args: &Value, visual: bool) -> Result<Self, FmtError> {
        let mut storeys = strs(args, "storeys");
        if let Some(s) = args.get("storey").and_then(Value::as_str) {
            storeys.push(s.to_string());
        }
        let mut conds = Vec::new();
        if let Some(w) = args.get("where") {
            let list = w.as_array().ok_or_else(|| {
                FmtError::Args("where must be an array of {key, op, value}".into())
            })?;
            for c in list {
                let key = c
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FmtError::Args("where[].key is required".into()))?;
                let (set, prop) = key.split_once('.').ok_or_else(|| {
                    FmtError::Args(format!(
                        "where key {key:?} must be \"SetName.PropName\" (or \"*.PropName\")"
                    ))
                })?;
                let op = c
                    .get("op")
                    .and_then(Value::as_str)
                    .unwrap_or("eq")
                    .to_string();
                if ![
                    "eq", "ne", "contains", "gt", "gte", "lt", "lte", "exists", "missing",
                ]
                .contains(&op.as_str())
                {
                    return Err(FmtError::Args(format!("unknown where op {op:?}")));
                }
                let value = c.get("value").cloned();
                if value.is_none() && !matches!(op.as_str(), "exists" | "missing") {
                    return Err(FmtError::Args(format!(
                        "where {key:?} op {op:?} needs a value"
                    )));
                }
                conds.push(Cond {
                    set: set.to_string(),
                    prop: prop.to_string(),
                    op,
                    value,
                });
            }
        }
        Ok(Self {
            classes: strs(args, "classes"),
            exclude: strs(args, "exclude_classes"),
            storeys,
            gids: strs(args, "global_ids").into_iter().collect(),
            name: args
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_lowercase),
            conds,
            include_spatial: flag(args, "include_spatial", visual),
            include_spaces: flag(args, "include_spaces", !visual),
            include_openings: flag(args, "include_openings", !visual),
        })
    }

    fn matches(&self, m: &Model, e: &Element) -> bool {
        if !self.gids.is_empty() && !self.gids.contains(&e.global_id) {
            return false;
        }
        if !self.include_spaces && is_space_like(&e.class) {
            return false;
        }
        if !self.include_openings && m.class_matches(&e.class, "IfcOpeningElement") {
            return false;
        }
        let explicitly_asked = self
            .classes
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&e.class));
        if !self.include_spatial && !explicitly_asked && is_spatial_container(&m.schema, &e.class) {
            return false;
        }
        if !self.classes.is_empty() && !self.classes.iter().any(|c| m.class_matches(&e.class, c)) {
            return false;
        }
        if self.exclude.iter().any(|c| m.class_matches(&e.class, c)) {
            return false;
        }
        if let Some(n) = &self.name
            && !e.name.as_deref().unwrap_or("").to_lowercase().contains(n)
        {
            return false;
        }
        if !self.storeys.is_empty() {
            let sname = e.storey.as_deref().unwrap_or("").to_lowercase();
            let sgid = e
                .storey_id
                .and_then(|id| m.dm.entities.iter().find(|x| x.entity_id == id))
                .and_then(|x| x.global_id.as_deref());
            if !self.storeys.iter().any(|s| {
                let s = s.to_lowercase();
                (!sname.is_empty() && (sname == s || sname.contains(&s)))
                    || sgid.is_some_and(|g| g.eq_ignore_ascii_case(&s))
            }) {
                return false;
            }
        }
        if !self.conds.is_empty() {
            let props = m.flat_props(e);
            let qtys = m.flat_quantities(e);
            for c in &self.conds {
                let found: Vec<String> = props
                    .iter()
                    .filter(|(k, _)| key_matches(k, &c.set, &c.prop))
                    .map(|(_, v)| v.clone())
                    .chain(
                        qtys.iter()
                            .filter(|(k, _)| key_matches(k, &c.set, &c.prop))
                            .map(|(_, (v, _))| v.to_string()),
                    )
                    .collect();
                let ok = match c.op.as_str() {
                    "exists" => !found.is_empty(),
                    "missing" => found.is_empty(),
                    "ne" => found.iter().all(|v| !cmp_eq(v, c.value.as_ref().unwrap())),
                    _ => found
                        .iter()
                        .any(|v| cond_holds(v, &c.op, c.value.as_ref().unwrap())),
                };
                if !ok {
                    return false;
                }
            }
        }
        true
    }
}

/// Volumes that enclose other elements and would hide them in a render.
fn is_space_like(class: &str) -> bool {
    class.eq_ignore_ascii_case("IfcSpace") || class.eq_ignore_ascii_case("IfcSpatialZone")
}

fn key_matches(key: &str, set: &str, prop: &str) -> bool {
    let Some((s, p)) = key.split_once('.') else {
        return false;
    };
    (set == "*" || s.eq_ignore_ascii_case(set)) && p.eq_ignore_ascii_case(prop)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn cmp_eq(actual: &str, want: &Value) -> bool {
    if let (Ok(a), Some(b)) = (actual.trim().parse::<f64>(), want.as_f64()) {
        return (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
    }
    actual.trim().eq_ignore_ascii_case(value_text(want).trim())
}

fn cond_holds(actual: &str, op: &str, want: &Value) -> bool {
    match op {
        "eq" => cmp_eq(actual, want),
        "contains" => actual
            .to_lowercase()
            .contains(&value_text(want).to_lowercase()),
        _ => {
            let (Ok(a), Some(b)) = (
                actual.trim().parse::<f64>(),
                want.as_f64()
                    .or_else(|| want.as_str().and_then(|s| s.parse().ok())),
            ) else {
                return false;
            };
            match op {
                "gt" => a > b,
                "gte" => a >= b,
                "lt" => a < b,
                "lte" => a <= b,
                _ => false,
            }
        }
    }
}

/// Which property keys a `psets` selection keeps.
fn pset_selected(sel: &[String], key: &str) -> bool {
    sel.iter().any(|s| {
        s == "*" || {
            match s.split_once('.') {
                Some(_) => s.eq_ignore_ascii_case(key),
                None => key
                    .split_once('.')
                    .is_some_and(|(set, _)| set.eq_ignore_ascii_case(s)),
            }
        }
    })
}

// --------------------------------------------------------------- inspect

pub fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let depth = args.get("tree_depth").and_then(Value::as_u64).unwrap_or(4) as u16;
    let m = Model::load(path)?;
    ctx.check_deadline()?;
    let mut truncated = false;

    let mut classes: BTreeMap<&str, usize> = BTreeMap::new();
    for e in &m.elements {
        *classes.entry(e.class.as_str()).or_default() += 1;
    }
    let mut class_list: Vec<(&str, usize)> = classes.into_iter().collect();
    class_list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    if class_list.len() > ctx.max_rows {
        class_list.truncate(ctx.max_rows);
        truncated = true;
    }
    let class_counts: Map<String, Value> = class_list
        .iter()
        .map(|(c, n)| (c.to_string(), json!(n)))
        .collect();

    let gid_of: HashMap<u32, &str> =
        m.dm.entities
            .iter()
            .filter_map(|e| Some((e.entity_id, e.global_id.as_deref()?)))
            .collect();
    let mut node_budget = ctx.max_rows;
    let tree =
        m.dm.spatial_hierarchy
            .nodes
            .iter()
            .find(|n| n.entity_id == m.dm.spatial_hierarchy.project_id)
            .map(|root| spatial_json(&m, root.entity_id, depth, &gid_of, &mut node_budget, false));
    if node_budget == 0 {
        truncated = true;
    }

    let storeys: Vec<Value> = m
        .dm
        .spatial_hierarchy
        .nodes
        .iter()
        .filter(|n| n.type_name == "IFCBUILDINGSTOREY")
        .map(|n| {
            let count = m.elements.iter().filter(|e| e.storey_id == Some(n.entity_id) && !is_spatial_container(&m.schema, &e.class)).count();
            json!({"name": n.name, "global_id": gid_of.get(&n.entity_id), "elevation": n.elevation, "elements": count})
        })
        .collect();

    let project = m.dm.entities.iter().find(|e| e.type_name == "IFCPROJECT");
    let types =
        m.dm.entities
            .iter()
            .filter(|e| {
                ifc_lite_core::is_subtype_of_for_schema(
                    lookup_schema(&m.schema),
                    &e.type_name,
                    "IFCTYPEOBJECT",
                )
            })
            .count();
    let materials =
        m.dm.entities
            .iter()
            .filter(|e| e.type_name == "IFCMATERIAL")
            .count();

    let summary = json!({
        "file": {"path": path.display().to_string(), "size_bytes": m.file_size, "entity_count": m.dm.entities.len()},
        "schema": m.schema,
        "encoding": m.source.label(),
        "header": {
            "originating_system": m.header.originating_system,
            "preprocessor": m.header.preprocessor,
            "time_stamp": m.header.time_stamp,
            "author": m.header.author,
            "organization": m.header.organization,
            "file_name": m.header.file_name,
            "view_definition": m.header.description,
        },
        "project": project.map(|p| json!({"name": p.name, "global_id": p.global_id, "description": p.description, "phase": p.object_type})),
        "units": units(&m),
        "georeferencing": georef(&m),
        "counts": {
            "elements": m.elements.iter().filter(|e| !is_spatial_container(&m.schema, &e.class)).count(),
            "property_sets": m.dm.property_sets.len(),
            "quantity_sets": m.dm.quantity_sets.len(),
            "type_objects": types,
            "materials": materials,
            "relationships": m.dm.relationships.len(),
        },
        "storeys": storeys,
        "classes": class_counts,
        "spatial_tree": tree,
    });
    Ok(OpResult {
        summary,
        outputs: Vec::new(),
        truncated,
    })
}

fn spatial_json(
    m: &Model,
    id: u32,
    depth: u16,
    gid_of: &HashMap<u32, &str>,
    budget: &mut usize,
    full: bool,
) -> Value {
    let Some(n) = m.node(id) else {
        return Value::Null;
    };
    *budget = budget.saturating_sub(1);
    let mut o = json!({
        "class": crate::model::pascal(&n.type_name),
        "name": n.name,
        "global_id": gid_of.get(&n.entity_id),
    });
    if let Some(el) = n.elevation {
        o["elevation"] = json!(round3(el));
    }
    if full {
        o["elements"] = json!(
            n.element_ids
                .iter()
                .filter_map(|e| gid_of.get(e))
                .collect::<Vec<_>>()
        );
    } else {
        o["element_count"] = json!(n.element_ids.len());
    }
    if !n.children_ids.is_empty() {
        if n.level < depth && *budget > 0 {
            let mut kids = Vec::new();
            for c in &n.children_ids {
                if *budget == 0 {
                    break;
                }
                kids.push(spatial_json(m, *c, depth, gid_of, budget, full));
            }
            o["children"] = Value::Array(kids);
        } else {
            o["child_count"] = json!(n.children_ids.len());
        }
    }
    o
}

fn project_units(m: &Model) -> Option<ifc_lite_core::ProjectUnits> {
    let pid = ifc_lite_core::find_project_id(&m.bytes)?;
    let mut dec = ifc_lite_core::EntityDecoder::new(&m.bytes);
    Some(ifc_lite_core::ProjectUnits::resolve(&mut dec, pid))
}

/// Display units of quantity values (they are stored in project units).
fn quantity_units(m: &Model) -> Value {
    let Some(pu) = project_units(m) else {
        return Value::Null;
    };
    let sym = |measure: &str| pu.unit_for_measure(measure).map(|u| u.symbol);
    json!({
        "length": sym("IfcLengthMeasure"),
        "area": sym("IfcAreaMeasure"),
        "volume": sym("IfcVolumeMeasure"),
        "weight": sym("IfcMassMeasure"),
        "time": sym("IfcTimeMeasure"),
    })
}

fn units(m: &Model) -> Value {
    let Some(pu) = project_units(m) else {
        return Value::Null;
    };
    let mut o = Map::new();
    for (k, measure) in [
        ("length", "IfcLengthMeasure"),
        ("area", "IfcAreaMeasure"),
        ("volume", "IfcVolumeMeasure"),
        ("plane_angle", "IfcPlaneAngleMeasure"),
        ("mass", "IfcMassMeasure"),
        ("time", "IfcTimeMeasure"),
        ("currency", "IfcMonetaryMeasure"),
    ] {
        if let Some(u) = pu.unit_for_measure(measure) {
            o.insert(
                k.into(),
                json!({"symbol": u.symbol, "si_scale": u.si_scale}),
            );
        }
    }
    o.insert(
        "length_to_metres".into(),
        json!(pu.scales().length_unit().scale),
    );
    Value::Object(o)
}

fn georef(m: &Model) -> Value {
    let mut o = Map::new();
    if let Some(g) = ifc_lite_processing::extract_georeferencing(&m.bytes) {
        o.insert(
            "map_conversion".into(),
            serde_json::to_value(&g).unwrap_or(Value::Null),
        );
    }
    let mut dec = ifc_lite_core::EntityDecoder::new(&m.bytes);
    let sites: Vec<Value> = m
        .dm
        .entities
        .iter()
        .filter(|e| e.type_name == "IFCSITE")
        .filter_map(|e| {
            let loc = ifc_lite_core::site_ref_location(&mut dec, e.entity_id).ok().flatten()?;
            Some(json!({"site": e.name, "latitude": loc.latitude, "longitude": loc.longitude, "elevation": loc.elevation}))
        })
        .collect();
    if !sites.is_empty() {
        o.insert("site_ref_locations".into(), Value::Array(sites));
    }
    if o.is_empty() {
        Value::Null
    } else {
        Value::Object(o)
    }
}

// ----------------------------------------------------------------- query

struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

fn element_table(
    m: &Model,
    els: &[&Element],
    psets: &[String],
    quantities: bool,
    attributes: bool,
) -> Table {
    let mut pkeys = std::collections::BTreeSet::new();
    let mut qkeys = std::collections::BTreeSet::new();
    type Flat = (BTreeMap<String, String>, BTreeMap<String, (f64, String)>);
    let flat: Vec<Flat> = els
        .iter()
        .map(|e| {
            let p: BTreeMap<String, String> = if psets.is_empty() {
                BTreeMap::new()
            } else {
                m.flat_props(e)
                    .into_iter()
                    .filter(|(k, _)| pset_selected(psets, k))
                    .collect()
            };
            let q = if quantities {
                m.flat_quantities(e)
            } else {
                BTreeMap::new()
            };
            pkeys.extend(p.keys().cloned());
            qkeys.extend(q.keys().cloned());
            (p, q)
        })
        .collect();
    let mut headers: Vec<String> = ["global_id", "class", "name", "storey"]
        .map(String::from)
        .to_vec();
    if attributes {
        headers.extend(["description", "object_type", "tag", "predefined_type"].map(String::from));
    }
    headers.extend(qkeys.iter().cloned());
    headers.extend(pkeys.iter().cloned());
    let rows = els
        .iter()
        .zip(&flat)
        .map(|(e, (p, q))| {
            let mut r = vec![
                e.global_id.clone(),
                e.class.clone(),
                e.name.clone().unwrap_or_default(),
                e.storey.clone().unwrap_or_default(),
            ];
            if attributes {
                for a in [&e.description, &e.object_type, &e.tag, &e.predefined_type] {
                    r.push(a.clone().unwrap_or_default());
                }
            }
            r.extend(
                qkeys
                    .iter()
                    .map(|k| q.get(k).map(|(v, _)| fmt_num(*v)).unwrap_or_default()),
            );
            r.extend(pkeys.iter().map(|k| p.get(k).cloned().unwrap_or_default()));
            r
        })
        .collect();
    Table { headers, rows }
}

fn fmt_num(v: f64) -> String {
    let r = (v * 1e6).round() / 1e6;
    r.to_string()
}

pub fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let filter = Filter::from_args(args, false)?;
    let psets = strs(args, "psets");
    let quantities = flag(args, "quantities", true);
    let attributes = flag(args, "attributes", false);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize);
    let m = Model::load(path)?;
    let mut hits: Vec<&Element> = Vec::new();
    for (i, e) in m.elements.iter().enumerate() {
        if i % 4096 == 0 {
            ctx.check_deadline()?;
        }
        if filter.matches(&m, e) {
            hits.push(e);
            if limit.is_some_and(|l| hits.len() >= l) {
                break;
            }
        }
    }
    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    for e in &hits {
        *by_class.entry(e.class.as_str()).or_default() += 1;
    }
    let shown = hits.len().min(ctx.max_rows);
    let rows: Vec<Value> = hits[..shown]
        .iter()
        .map(|e| {
            let mut o = json!({"global_id": e.global_id, "class": e.class, "name": e.name, "storey": e.storey});
            if attributes {
                o["description"] = json!(e.description);
                o["object_type"] = json!(e.object_type);
                o["tag"] = json!(e.tag);
                o["predefined_type"] = json!(e.predefined_type);
            }
            if quantities {
                let q: Map<String, Value> = m.flat_quantities(e).into_iter().map(|(k, (v, _))| (k, json!(round6(v)))).collect();
                if !q.is_empty() {
                    o["quantities"] = Value::Object(q);
                }
            }
            if !psets.is_empty() {
                let p: Map<String, Value> = m.flat_props(e).into_iter().filter(|(k, _)| pset_selected(&psets, k)).map(|(k, v)| (k, json!(v))).collect();
                o["properties"] = Value::Object(p);
            }
            o
        })
        .collect();
    let mut outputs = Vec::new();
    let want_csv = args
        .get("csv")
        .and_then(Value::as_bool)
        .unwrap_or(hits.len() > CSV_AUTO_ROWS);
    if want_csv {
        let t = element_table(&m, &hits, &psets, quantities, attributes);
        let out = ctx.out_path("ifc-query", "csv");
        formats::table::write_csv(&t.headers, &t.rows, &out)?;
        outputs.push(Output::file(out));
    }
    let summary = json!({
        "matched": hits.len(),
        "returned": rows.len(),
        "by_class": by_class,
        "quantity_units": if quantities { quantity_units(&m) } else { Value::Null },
        "rows": rows,
    });
    Ok(OpResult {
        summary,
        outputs,
        truncated: shown < hits.len(),
    })
}

fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

// ------------------------------------------------------- render / glb

struct Scene {
    meshes: Vec<Mesh>,
    /// Per mesh: inside the camera frame (drawn in PNGs; the GLB keeps all).
    in_frame: Vec<bool>,
    off_frame: Vec<Value>,
    legend: BTreeMap<String, (String, usize)>,
    elements: usize,
    triangles: usize,
    bounds: Bbox,
    hidden: BTreeMap<String, usize>,
}

impl Scene {
    fn framed(&self) -> Vec<Mesh> {
        self.meshes
            .iter()
            .zip(&self.in_frame)
            .filter(|(_, f)| **f)
            .map(|(m, _)| m.clone())
            .collect()
    }
}

/// `args.frame`: "auto" (default, dense cluster of physical elements) or "all".
fn frame_all(args: &Value) -> Result<bool, FmtError> {
    match args.get("frame").and_then(Value::as_str) {
        None | Some("auto") => Ok(false),
        Some("all") => Ok(true),
        Some(o) => Err(FmtError::Args(format!(
            "frame must be \"auto\" or \"all\", got {o:?}"
        ))),
    }
}

/// Annotation-like classes that never widen the camera frame.
fn is_aux(m: &Model, class: &str) -> bool {
    ["IfcAnnotation", "IfcGrid", "IfcVirtualElement"]
        .iter()
        .any(|c| m.class_matches(class, c))
}

/// One framing item per element (keyed by express id) over `meshes`.
fn frame_items<'a>(
    m: &Model,
    meshes: impl Iterator<Item = &'a geom::WorldMesh>,
) -> (Vec<u32>, Vec<geom::FrameItem>) {
    let mut idx: HashMap<u32, usize> = HashMap::new();
    let mut ids = Vec::new();
    let mut items: Vec<geom::FrameItem> = Vec::new();
    for wm in meshes {
        let i = *idx.entry(wm.express_id).or_insert_with(|| {
            ids.push(wm.express_id);
            items.push(geom::FrameItem {
                bbox: Bbox::empty(),
                aux: is_aux(m, &wm.class),
            });
            items.len() - 1
        });
        for p in &wm.positions {
            items[i].bbox.add(*p);
        }
    }
    (ids, items)
}

fn off_frame_json(m: &Model, g: &Geometry, id: u32, dist: f64) -> Value {
    let el = m.elements.iter().find(|e| e.id == id);
    let class = el.map(|e| e.class.clone()).or_else(|| {
        g.meshes
            .iter()
            .find(|w| w.express_id == id)
            .map(|w| w.class.clone())
    });
    json!({"global_id": el.map(|e| &e.global_id), "class": class, "name": el.and_then(|e| e.name.as_ref()), "distance_m": round3(dist)})
}

fn build_scene(m: &Model, g: &Geometry, filter: &Filter, by_style: bool, all: bool) -> Scene {
    let by_id: HashMap<u32, &Element> = m.elements.iter().map(|e| (e.id, e)).collect();
    let mut keep: HashMap<u32, bool> = HashMap::new();
    let mut picked = Vec::new();
    let mut hidden: BTreeMap<String, usize> = BTreeMap::new();
    let mut bounds = Bbox::empty();
    for wm in &g.meshes {
        let ok = *keep
            .entry(wm.express_id)
            .or_insert_with(|| match by_id.get(&wm.express_id) {
                Some(e) => filter.matches(m, e),
                // Geometry for an entity without an element row (no GlobalId): keep
                // unless a selection is active.
                None => {
                    filter.classes.is_empty()
                        && filter.storeys.is_empty()
                        && filter.gids.is_empty()
                        && filter.name.is_none()
                }
            });
        if !ok {
            *hidden.entry(wm.class.clone()).or_default() += 1;
            continue;
        }
        for p in &wm.positions {
            bounds.add(*p);
        }
        picked.push(wm);
    }
    let (ids, items) = frame_items(m, picked.iter().copied());
    let framing = geom::choose_frame(&items, all);
    let drawn_ids: HashSet<u32> = ids
        .iter()
        .zip(&framing.drawn)
        .filter(|(_, d)| **d)
        .map(|(id, _)| *id)
        .collect();
    let off_frame = framing
        .off
        .iter()
        .map(|(i, d)| off_frame_json(m, g, ids[*i], *d))
        .collect();
    let origin = if bounds.is_empty() {
        [0.0; 3]
    } else {
        bounds.min
    };
    let mut legend: BTreeMap<String, (String, usize)> = BTreeMap::new();
    let mut elems = HashSet::new();
    let mut triangles = 0;
    let in_frame = picked
        .iter()
        .map(|wm| drawn_ids.contains(&wm.express_id))
        .collect();
    let meshes = picked
        .into_iter()
        .map(|wm| {
            let color = if by_style {
                wm.style_color
            } else {
                class_color(&wm.class)
            };
            let entry = legend
                .entry(wm.class.clone())
                .or_insert_with(|| (hex(class_color(&wm.class)), 0));
            if elems.insert(wm.express_id) {
                entry.1 += 1;
            }
            triangles += wm.indices.len() / 3;
            geom::to_render_mesh(wm, origin, color)
        })
        .collect();
    Scene {
        meshes,
        in_frame,
        off_frame,
        legend,
        elements: elems.len(),
        triangles,
        bounds,
        hidden,
    }
}

fn scene_summary(s: &Scene, by_style: bool) -> Value {
    let legend: Map<String, Value> = s
        .legend
        .iter()
        .map(|(k, (c, n))| {
            (
                k.clone(),
                if by_style {
                    json!({"elements": n})
                } else {
                    json!({"color": c, "elements": n})
                },
            )
        })
        .collect();
    json!({
        "elements_drawn": s.elements,
        "triangles": s.triangles,
        "bounds_world_m": s.bounds.json(),
        "classes": legend,
        "hidden_meshes_by_class": s.hidden,
    })
}

pub fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let views: Vec<String> = match args.get("views") {
        Some(_) => strs(args, "views"),
        None => args
            .get("view")
            .and_then(Value::as_str)
            .map(|v| vec![v.to_string()])
            .unwrap_or_else(|| vec!["iso".into()]),
    };
    for v in &views {
        check_view(v)?;
    }
    let w = width(args)?;
    let by_style = args.get("color_by").and_then(Value::as_str) == Some("style");
    let filter = Filter::from_args(args, true)?;
    let all = frame_all(args)?;
    let m = Model::load(path)?;
    ctx.check_deadline()?;
    let g = Geometry::for_model(&m)?;
    ctx.check_deadline()?;
    let scene = build_scene(&m, &g, &filter, by_style, all);
    if scene.meshes.is_empty() {
        return Err(FmtError::Other(
            "no geometry matches the filters (nothing to render)".into(),
        ));
    }
    let stem = stem(path);
    let glb = ctx.out_path(&stem, "glb");
    write_glb(&scene.meshes, &glb)?;
    let mut outputs = Vec::new();
    let framed = scene.framed();
    for v in &views {
        ctx.check_deadline()?;
        let out = ctx.out_path(&format!("{stem}-{v}"), "png");
        render_png(&framed, &out, v, w)?;
        outputs.push(Output::file(out).with_role(v.clone()));
    }
    outputs.push(Output::file(glb));
    let mut summary = scene_summary(&scene, by_style);
    summary["schema"] = json!(m.schema);
    summary["views"] = json!(views);
    summary["frame"] = json!(if all { "all" } else { "auto" });
    let truncated = scene.off_frame.len() > ctx.max_rows;
    summary["off_frame"] = json!(
        scene
            .off_frame
            .iter()
            .take(ctx.max_rows)
            .collect::<Vec<_>>()
    );
    summary["note"] = json!(
        "PNGs frame the dense cluster of physical elements; elements listed in off_frame are in the GLB but outside the images (frame: \"all\" draws everything). GLB is Z-up source rotated to glTF Y-up, shifted so the model's bbox minimum is the origin (see bounds_world_m)."
    );
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model")
        .to_string()
}

// --------------------------------------------------------------- convert

pub fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let m = Model::load(path)?;
    ctx.check_deadline()?;
    match to {
        "glb" => {
            let by_style = args.get("color_by").and_then(Value::as_str) == Some("style");
            let filter = Filter::from_args(args, true)?;
            let g = Geometry::for_model(&m)?;
            ctx.check_deadline()?;
            let scene = build_scene(&m, &g, &filter, by_style, true);
            if scene.meshes.is_empty() {
                return Err(FmtError::Other("no geometry matches the filters".into()));
            }
            let out = ctx.out_path(&stem(path), "glb");
            write_glb(&scene.meshes, &out)?;
            Ok(OpResult {
                summary: scene_summary(&scene, by_style),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "csv" => {
            let mut a = args.clone();
            if a.get("include_spatial").is_none() {
                a["include_spatial"] = json!(true);
            }
            let filter = Filter::from_args(&a, false)?;
            let psets = if args.get("psets").is_some() {
                strs(args, "psets")
            } else {
                vec!["*".into()]
            };
            let els: Vec<&Element> = m
                .elements
                .iter()
                .filter(|e| filter.matches(&m, e))
                .collect();
            let t = element_table(&m, &els, &psets, true, true);
            let out = ctx.out_path(&stem(path), "csv");
            formats::table::write_csv(&t.headers, &t.rows, &out)?;
            let cols = t.headers.len();
            Ok(OpResult {
                summary: json!({"rows": t.rows.len(), "columns": cols, "headers": t.headers.iter().take(ctx.max_rows).collect::<Vec<_>>()}),
                outputs: vec![Output::file(out)],
                truncated: cols > ctx.max_rows,
            })
        }
        "json" => {
            let gid_of: HashMap<u32, &str> =
                m.dm.entities
                    .iter()
                    .filter_map(|e| Some((e.entity_id, e.global_id.as_deref()?)))
                    .collect();
            let mut budget = usize::MAX;
            let root = m.dm.spatial_hierarchy.project_id;
            let tree = spatial_json(&m, root, u16::MAX, &gid_of, &mut budget, true);
            let elements: Map<String, Value> = m
                .elements
                .iter()
                .filter(|e| !is_spatial_container(&m.schema, &e.class))
                .map(|e| {
                    (
                        e.global_id.clone(),
                        json!({"class": e.class, "name": e.name, "storey": e.storey}),
                    )
                })
                .collect();
            let doc = json!({"schema": m.schema, "spatial_tree": tree, "elements": elements});
            let out = ctx.out_path(&stem(path), "json");
            std::fs::write(
                &out,
                serde_json::to_vec_pretty(&doc).map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            Ok(OpResult {
                summary: json!({"spatial_nodes": m.dm.spatial_hierarchy.nodes.len(), "elements": elements.len()}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "ifcjson" => {
            let doc = crate::export::ifcjson(&m);
            let out = ctx.out_path(&stem(path), "ifcjson.json");
            std::fs::write(&out, crate::export::to_text(&doc))?;
            let n = doc["data"].as_array().map(Vec::len).unwrap_or(0);
            Ok(OpResult {
                summary: json!({"objects": n, "schema": doc["schemaIdentifier"], "note": "ifcJSON carries the spatial tree, elements, attributes, property sets and quantities; geometry is not written."}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!(
            "convert ifc -> {other}; supported: glb, csv, json, ifcjson"
        ))),
    }
}

// ------------------------------------------------------------------ diff

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Same,
    Added,
    Removed,
    Changed,
}

fn status_color(s: Status) -> [f32; 4] {
    match s {
        Status::Same => [0.80, 0.80, 0.82, 1.0],
        Status::Added => [0.20, 0.72, 0.30, 1.0],
        Status::Removed => [0.86, 0.22, 0.20, 1.0],
        Status::Changed => [0.96, 0.60, 0.10, 1.0],
    }
}

pub fn diff(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let tol = args
        .get("tolerance")
        .and_then(Value::as_f64)
        .unwrap_or(0.001);
    let cmp_props = flag(args, "properties", true);
    let cmp_qtys = flag(args, "quantities", true);
    let cmp_geom = flag(args, "geometry", true);
    let view = args
        .get("view")
        .and_then(Value::as_str)
        .unwrap_or("iso")
        .to_string();
    check_view(&view)?;
    let w = width(args)?;
    let include_spaces = flag(args, "include_spaces", false);
    let frame_all_mode = frame_all(args)?;

    let ma = Model::load(a)?;
    ctx.check_deadline()?;
    let mb = Model::load(b)?;
    ctx.check_deadline()?;
    // Geometry needs both sides tessellated (STEP or IFCX); ifcJSON/ifcXML compare data only.
    let (ga, gb) = if cmp_geom && ma.has_geometry() && mb.has_geometry() {
        let ga = Geometry::for_model(&ma)?;
        ctx.check_deadline()?;
        let gb = Geometry::for_model(&mb)?;
        ctx.check_deadline()?;
        (Some(ga), Some(gb))
    } else {
        (None, None)
    };
    let cmp_geom = ga.is_some();
    let bbox_a = ga.as_ref().map(|g| g.element_bounds()).unwrap_or_default();
    let bbox_b = gb.as_ref().map(|g| g.element_bounds()).unwrap_or_default();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut status_a: HashMap<u32, Status> = HashMap::new();
    let mut status_b: HashMap<u32, Status> = HashMap::new();
    let mut change_kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut unchanged = 0usize;

    for (i, ea) in ma.elements.iter().enumerate() {
        if i % 2048 == 0 {
            ctx.check_deadline()?;
        }
        let Some(&j) = mb.by_gid.get(&ea.global_id) else {
            removed.push(json!({"global_id": ea.global_id, "class": ea.class, "name": ea.name, "storey": ea.storey}));
            status_a.insert(ea.id, Status::Removed);
            continue;
        };
        let eb = &mb.elements[j];
        let mut ch = Vec::new();
        let mut field = |kind: &'static str, key: String, before: Value, after: Value| {
            *change_kinds.entry(kind).or_default() += 1;
            ch.push(json!({"field": key, "before": before, "after": after}));
        };
        if ea.class != eb.class {
            field("class", "class".into(), json!(ea.class), json!(eb.class));
        }
        if ea.name != eb.name {
            field("name", "name".into(), json!(ea.name), json!(eb.name));
        }
        if ea.storey != eb.storey {
            field(
                "storey",
                "storey".into(),
                json!(ea.storey),
                json!(eb.storey),
            );
        }
        for (k, va, vb) in [
            ("description", &ea.description, &eb.description),
            ("object_type", &ea.object_type, &eb.object_type),
            ("tag", &ea.tag, &eb.tag),
            ("predefined_type", &ea.predefined_type, &eb.predefined_type),
        ] {
            if va != vb {
                field("attribute", k.into(), json!(va), json!(vb));
            }
        }
        if cmp_props {
            let pa = ma.flat_props(ea);
            let pb = mb.flat_props(eb);
            for (k, v) in &pa {
                match pb.get(k) {
                    None => field("property", format!("pset:{k}"), json!(v), Value::Null),
                    Some(v2) if v2 != v => {
                        field("property", format!("pset:{k}"), json!(v), json!(v2))
                    }
                    _ => {}
                }
            }
            for (k, v) in &pb {
                if !pa.contains_key(k) {
                    field("property", format!("pset:{k}"), Value::Null, json!(v));
                }
            }
        }
        if cmp_qtys {
            let qa = ma.flat_quantities(ea);
            let qb = mb.flat_quantities(eb);
            for (k, (v, _)) in &qa {
                match qb.get(k) {
                    None => field(
                        "quantity",
                        format!("qto:{k}"),
                        json!(round6(*v)),
                        Value::Null,
                    ),
                    Some((v2, _)) if (v - v2).abs() > 1e-6 * v.abs().max(v2.abs()).max(1e-9) => {
                        field(
                            "quantity",
                            format!("qto:{k}"),
                            json!(round6(*v)),
                            json!(round6(*v2)),
                        )
                    }
                    _ => {}
                }
            }
            for (k, (v, _)) in &qb {
                if !qa.contains_key(k) {
                    field(
                        "quantity",
                        format!("qto:{k}"),
                        Value::Null,
                        json!(round6(*v)),
                    );
                }
            }
        }
        if cmp_geom {
            match (bbox_a.get(&ea.id), bbox_b.get(&eb.id)) {
                (Some(x), Some(y)) => {
                    let (cx, cy) = (x.center(), y.center());
                    let d = [0, 1, 2].map(|i| cy[i] - cx[i]);
                    let (sx, sy) = (x.size(), y.size());
                    let moved = d.iter().any(|v| v.abs() > tol);
                    let resized = (0..3).any(|i| (sy[i] - sx[i]).abs() > tol);
                    if moved {
                        field(
                            "geometry",
                            "geometry.moved".into(),
                            json!(cx.map(round3)),
                            json!(cy.map(round3)),
                        );
                    }
                    if resized {
                        field(
                            "geometry",
                            "geometry.resized".into(),
                            json!(sx.map(round3)),
                            json!(sy.map(round3)),
                        );
                    }
                }
                (Some(_), None) => field(
                    "geometry",
                    "geometry".into(),
                    json!("present"),
                    json!("absent"),
                ),
                (None, Some(_)) => field(
                    "geometry",
                    "geometry".into(),
                    json!("absent"),
                    json!("present"),
                ),
                (None, None) => {}
            }
        }
        if ch.is_empty() {
            unchanged += 1;
        } else {
            status_a.insert(ea.id, Status::Changed);
            status_b.insert(eb.id, Status::Changed);
            changed.push(json!({"global_id": ea.global_id, "class": eb.class, "name": eb.name, "changes": ch}));
        }
    }
    for eb in &mb.elements {
        if !ma.by_gid.contains_key(&eb.global_id) {
            added.push(json!({"global_id": eb.global_id, "class": eb.class, "name": eb.name, "storey": eb.storey}));
            status_b.insert(eb.id, Status::Added);
        }
    }

    let mut outputs = Vec::new();
    let mut off_frame = Vec::new();
    if let (Some(ga), Some(gb)) = (&ga, &gb) {
        let skip = |m: &Model, class: &str| {
            (!include_spaces && is_space_like(class)) || m.class_matches(class, "IfcOpeningElement")
        };
        // One framing over both versions so the two images share a camera.
        let (ids_a, mut items) =
            frame_items(&ma, ga.meshes.iter().filter(|wm| !skip(&ma, &wm.class)));
        let (ids_b, items_b) =
            frame_items(&mb, gb.meshes.iter().filter(|wm| !skip(&mb, &wm.class)));
        items.extend(items_b);
        let framing = geom::choose_frame(&items, frame_all_mode);
        let mut frame = Bbox::empty();
        for (it, d) in items.iter().zip(&framing.drawn) {
            if *d {
                frame = frame.union(&it.bbox);
            }
        }
        let drawn_a: HashSet<u32> = ids_a
            .iter()
            .zip(&framing.drawn)
            .filter(|(_, d)| **d)
            .map(|(id, _)| *id)
            .collect();
        let drawn_b: HashSet<u32> = ids_b
            .iter()
            .zip(&framing.drawn[ids_a.len()..])
            .filter(|(_, d)| **d)
            .map(|(id, _)| *id)
            .collect();
        for (i, d) in &framing.off {
            let (side, m, g, id) = if *i < ids_a.len() {
                ("before", &ma, ga, ids_a[*i])
            } else {
                ("after", &mb, gb, ids_b[*i - ids_a.len()])
            };
            let mut o = off_frame_json(m, g, id, *d);
            o["side"] = json!(side);
            off_frame.push(o);
        }
        if !frame.is_empty() {
            let origin = frame.min;
            // Shared extent: both images use the same box, so they overlay 1:1.
            let shifted = (
                [0, 1, 2].map(|i| (frame.min[i] - origin[i]) as f32),
                [0, 1, 2].map(|i| (frame.max[i] - origin[i]) as f32),
            );
            for (role, m, g, st, drawn) in [
                ("before", &ma, ga, &status_a, &drawn_a),
                ("after", &mb, gb, &status_b, &drawn_b),
            ] {
                let meshes: Vec<Mesh> = g
                    .meshes
                    .iter()
                    .filter(|wm| !skip(m, &wm.class) && drawn.contains(&wm.express_id))
                    .map(|wm| {
                        geom::to_render_mesh(
                            wm,
                            origin,
                            status_color(*st.get(&wm.express_id).unwrap_or(&Status::Same)),
                        )
                    })
                    .collect();
                let out = ctx.out_path(&format!("ifc-diff-{role}"), "png");
                render_png_framed(&meshes, &out, &view, w, Some(shifted))?;
                outputs.push(Output::file(out).with_role(role));
            }
        }
    }

    let cap = ctx.max_rows;
    let truncated =
        added.len() > cap || removed.len() > cap || changed.len() > cap || off_frame.len() > cap;
    let (na, nr, nc) = (added.len(), removed.len(), changed.len());
    off_frame.truncate(cap);
    added.truncate(cap);
    removed.truncate(cap);
    changed.truncate(cap);
    let summary = json!({
        "before": {"path": a.display().to_string(), "schema": ma.schema, "elements": ma.elements.len()},
        "after": {"path": b.display().to_string(), "schema": mb.schema, "elements": mb.elements.len()},
        "counts": {"added": na, "removed": nr, "changed": nc, "unchanged": unchanged},
        "change_kinds": change_kinds,
        "legend": if cmp_geom { json!({"added": "green", "removed": "red", "changed": "orange", "unchanged": "grey"}) } else { Value::Null },
        "added": added,
        "removed": removed,
        "changed": changed,
        "frame": if frame_all_mode { "all" } else { "auto" },
        "off_frame": off_frame,
    });
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}
