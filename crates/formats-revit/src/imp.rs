//! The `rvt`-backed implementation of [`formats::Format`] for Revit files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use formats::mesh::Mesh;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use rvt::RevitFile;
use rvt::control::{CancelToken, WalkerControl};
use rvt::ifc::ExportRun;
use rvt::ifc::entities::{IfcEntity, PropertyValue};
use rvt::ifc::{ExportOptions, IfcModel, run_export_with_limits_and_control};
use rvt::part_atom::PartAtom;
use serde_json::{Value, json};

const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const EXTS: &[&str] = &["rvt", "rfa", "rte", "rft"];
const DEFAULT_WIDTH: u32 = 1600;
const FT: f64 = 0.3048;

static INFO: FormatInfo = FormatInfo {
    id: "rvt",
    name: "Autodesk Revit (RVT project / RFA family / RTE, RFT templates), experimental",
    family: "bim",
    extensions: EXTS,
    used_for: "Read Revit files without Revit (experimental, read-only): release/build, worksharing, family category and \
               type parameters, stream table, preview thumbnail; on projects the decoded building elements (IFC class, \
               name, storey, material, properties) with approximate bodies as GLB/PNG/IFC4",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["json", "png", "glb", "ifc"],
};

/// The Revit format.
pub struct Revit;

// ---------------------------------------------------------------------------------------------------------------
// Opening, metadata and model decoding
// ---------------------------------------------------------------------------------------------------------------

fn rvt_err(e: rvt::Error) -> FmtError {
    match e {
        rvt::Error::Cancelled => FmtError::Timeout,
        other => FmtError::Parse(other.to_string()),
    }
}

fn open(path: &Path) -> Result<RevitFile, FmtError> {
    RevitFile::open(path).map_err(rvt_err)
}

fn kind_of(path: &Path) -> &'static str {
    match formats::ext_of(path).as_str() {
        "rfa" => "family",
        "rte" => "project template",
        "rft" => "family template",
        _ => "project",
    }
}

fn is_project(path: &Path) -> bool {
    matches!(kind_of(path), "project" | "project template")
}

fn opt(s: Option<&str>) -> Value {
    s.map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null)
}

fn atom_json(a: &PartAtom) -> Value {
    let types = a.family_types().unwrap_or_default();
    json!({
        "title": a.title,
        "entry_title": a.entry_title,
        "id": a.id,
        "updated": a.updated,
        "categories": a.categories.iter().map(|c| json!({"term": c.term, "scheme": c.scheme})).collect::<Vec<_>>(),
        "taxonomies": a.taxonomies.iter().map(|t| json!({"term": t.term, "label": t.label})).collect::<Vec<_>>(),
        "omniclass": a.omniclass,
        "family_types": types.iter().map(|t| json!({
            "name": t.name,
            "parameters": t.parameters.iter().map(|p| json!({
                "name": p.name,
                "display_name": p.display_name,
                "kind": p.kind,
                "type": p.type_of_parameter,
                "units": p.units,
                "value": p.value,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// The family category PartAtom names (a `<category>` whose scheme is the Revit category scheme).
fn atom_category(a: &PartAtom) -> Option<String> {
    a.categories
        .iter()
        .find(|c| c.scheme.as_deref().is_some_and(|s| s.contains("category")))
        .or_else(|| a.categories.first())
        .map(|c| c.term.clone())
}

/// Everything readable without decoding elements: fast on any size.
struct Meta {
    json: Value,
    version: u32,
    preview: Option<Vec<u8>>,
    streams: Vec<(String, u64)>,
    bfi_props: BTreeMap<String, String>,
    atom: Option<PartAtom>,
    classes: Option<BTreeSet<String>>,
}

fn read_meta(rf: &mut RevitFile, path: &Path) -> Result<Meta, FmtError> {
    let bfi = rf.basic_file_info().map_err(rvt_err)?;
    let atom = rf.part_atom().ok();
    let proj_info = rf.project_information().ok().flatten();
    let preview = rf.preview_png().ok().filter(|p| p.len() > 8);
    let mut streams: Vec<(String, u64)> = rf
        .stream_names()
        .into_iter()
        .map(|n| (n.clone(), rf.stream_size(&n).unwrap_or(0)))
        .collect();
    streams.sort_by(|a, b| a.0.cmp(&b.0));
    let classes = rf.class_names().ok();
    let partitions = rf.partition_stream_names();
    let bfi_props: BTreeMap<String, String> = bfi
        .properties
        .iter()
        .map(|p| (p.key.clone(), p.value.clone()))
        .collect();
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let total_stream_bytes: u64 = streams.iter().map(|s| s.1).sum();
    let preview_dims = preview.as_deref().and_then(png_dims);

    let name = proj_info
        .as_ref()
        .and_then(|p| p.entry_title.clone().or_else(|| p.title.clone()))
        .or_else(|| {
            atom.as_ref()
                .and_then(|a| a.entry_title.clone().or_else(|| a.title.clone()))
        })
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()));

    let json = json!({
        "file": {
            "name": path.file_name().map(|s| s.to_string_lossy()),
            "size_bytes": file_size,
            "kind": kind_of(path),
            "container": "OLE2 compound file (CFB)",
        },
        "name": name,
        "category": atom.as_ref().and_then(atom_category),
        "revit": {
            "release": if bfi.version > 0 { json!(bfi.version) } else { Value::Null },
            "build": bfi.build,
            "locale": bfi.locale,
            "document_guid": bfi.document_guid().map(str::to_string).or(bfi.guid.clone()),
            "original_path": bfi.original_path,
            "last_save_path": opt(bfi.last_save_path()),
            "client_app": opt(bfi.client_app_name()),
            "username": opt(bfi.username()),
            "author": opt(bfi.author()),
            "document_increments": bfi.document_increments(),
            "schema_layout_release": rf.layout_release().ok(),
        },
        "worksharing": {
            "status": opt(bfi.worksharing()),
            "workshared": bfi.is_workshared(),
            "central_model_path": opt(bfi.central_model_path()),
            "single_user_cloud_model": bfi.is_single_user_cloud_model(),
            "all_local_changes_saved_to_central": bfi.all_local_changes_saved_to_central(),
            "open_workset_default": bfi.open_workset_default(),
        },
        "basic_file_info": bfi_props,
        "part_atom": atom.as_ref().map(atom_json),
        "project_information": proj_info.as_ref().map(atom_json),
        "preview": preview.as_ref().map(|p| json!({
            "bytes": p.len(),
            "width": preview_dims.map(|d| d.0),
            "height": preview_dims.map(|d| d.1),
        })),
        "streams": {
            "count": streams.len(),
            "total_bytes": total_stream_bytes,
            "partitions": partitions,
            "list": streams.iter().map(|(n, s)| json!({"name": n, "size": s})).collect::<Vec<_>>(),
        },
        "schema": {
            "class_count": classes.as_ref().map(BTreeSet::len),
        },
    });
    Ok(Meta {
        json,
        version: bfi.version,
        preview,
        streams,
        bfi_props,
        atom,
        classes,
    })
}

fn png_dims(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((w, h))
}

/// Run `f` with a walker control that is cancelled when `ctx.deadline` passes.
fn with_deadline<T>(ctx: &Ctx, f: impl FnOnce(&WalkerControl) -> T) -> T {
    let token = CancelToken::new();
    let control = WalkerControl::new().with_cancel(token.clone());
    let done = Arc::new(AtomicBool::new(false));
    let deadline = ctx.deadline;
    let watcher = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if Instant::now() >= deadline {
                    token.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })
    };
    let out = f(&control);
    done.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    out
}

/// Decode the project's elements into rvt's IFC model (the build `rvt-ifc` runs).
fn decode_model(ctx: &Ctx, rf: &mut RevitFile) -> Result<ExportRun, FmtError> {
    ctx.check_deadline()?;
    with_deadline(ctx, |control| {
        run_export_with_limits_and_control(
            rf,
            &ExportOptions::default(),
            rvt::walker::WalkerLimits::default(),
            control,
        )
    })
    .map_err(rvt_err)
}

/// One decoded building element, flattened for rows and diffs.
struct Elem {
    index: usize,
    global_id: Option<String>,
    /// The Revit element id, where rvt names the element "Family:Type:<id>".
    revit_id: Option<u32>,
    ifc_type: String,
    name: String,
    predefined_type: Option<String>,
    storey: Option<String>,
    material: Option<String>,
    location_m: Option<[f64; 3]>,
    properties: Vec<(String, String, String)>,
}

fn pv(v: &PropertyValue) -> String {
    match v {
        PropertyValue::Text(s) | PropertyValue::Label(s) | PropertyValue::Identifier(s) => {
            s.clone()
        }
        PropertyValue::Integer(i) | PropertyValue::CountValue(i) => i.to_string(),
        PropertyValue::Real(f) | PropertyValue::Ratio(f) => fmt_num(*f),
        PropertyValue::Boolean(b) => b.to_string(),
        PropertyValue::Logical(b) => b.map(|b| b.to_string()).unwrap_or_else(|| "unknown".into()),
        PropertyValue::LengthFeet(f) | PropertyValue::PositiveLengthFeet(f) => {
            format!("{} m", fmt_num(f * FT))
        }
        PropertyValue::AreaSquareFeet(f) => format!("{} m2", fmt_num(f * FT * FT)),
        PropertyValue::VolumeCubicFeet(f) => format!("{} m3", fmt_num(f * FT * FT * FT)),
        PropertyValue::AngleRadians(f) => format!("{} deg", fmt_num(f.to_degrees())),
        PropertyValue::List(items) => items.iter().map(pv).collect::<Vec<_>>().join(", "),
        PropertyValue::Enumerated(items) => items.join(", "),
        other => match serde_json::to_value(other) {
            Ok(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| format!("{v} ({k})"))
                .collect::<Vec<_>>()
                .join(" "),
            Ok(v) => v.to_string(),
            Err(_) => format!("{other:?}"),
        },
    }
}

fn fmt_num(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        let s = format!("{f:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn elements(model: &IfcModel) -> Vec<Elem> {
    // Property sets attached separately (IfcRelDefinesByProperties) by element index.
    let mut extra: BTreeMap<usize, Vec<(String, String, String)>> = BTreeMap::new();
    for e in &model.entities {
        if let IfcEntity::ElementPropertySet { element, set } = e {
            let v = extra.entry(*element).or_default();
            for p in &set.properties {
                v.push((set.name.clone(), p.name.clone(), pv(&p.value)));
            }
        }
    }
    let mut out = Vec::new();
    for (index, e) in model.entities.iter().enumerate() {
        if let IfcEntity::BuildingElement {
            ifc_type,
            name,
            predefined_type,
            storey_index,
            material_index,
            property_set,
            location_feet,
            ..
        } = e
        {
            let mut properties = Vec::new();
            if let Some(set) = property_set {
                for p in &set.properties {
                    properties.push((set.name.clone(), p.name.clone(), pv(&p.value)));
                }
            }
            properties.extend(extra.remove(&index).unwrap_or_default());
            out.push(Elem {
                index,
                global_id: model.global_ids.elements.get(&index).cloned(),
                revit_id: name.rsplit_once(':').and_then(|(_, id)| id.parse().ok()),
                ifc_type: ifc_type.clone(),
                name: name.clone(),
                predefined_type: predefined_type.clone(),
                storey: storey_index
                    .and_then(|i| model.building_storeys.get(i))
                    .map(|s| s.name.clone()),
                material: material_index
                    .and_then(|i| model.materials.get(i))
                    .map(|m| m.name.clone()),
                location_m: location_feet.map(|l| [l[0] * FT, l[1] * FT, l[2] * FT]),
                properties,
            });
        }
    }
    out
}

fn model_summary(run: &ExportRun, elems: &[Elem], max_notes: usize) -> Value {
    let model = &run.model;
    let mut by_type: BTreeMap<&str, usize> = BTreeMap::new();
    for e in elems {
        *by_type.entry(e.ifc_type.as_str()).or_default() += 1;
    }
    let mut by_storey: BTreeMap<&str, usize> = BTreeMap::new();
    for e in elems {
        *by_storey
            .entry(e.storey.as_deref().unwrap_or("(none)"))
            .or_default() += 1;
    }
    let types = model
        .entities
        .iter()
        .filter(|e| matches!(e, IfcEntity::BuildingElementType { .. }))
        .count();
    let notes: Vec<String> = run
        .notes
        .iter()
        .take(max_notes)
        .map(|n| n.to_string())
        .collect();
    json!({
        "project_name": model.project_name,
        "building_elements": elems.len(),
        "by_ifc_class": by_type,
        "by_storey": by_storey,
        "element_types": types,
        "storeys": model.building_storeys.iter().map(|s| json!({
            "name": s.name,
            "elevation_m": round3(s.elevation_feet * FT),
        })).collect::<Vec<_>>(),
        "materials": model.materials.len(),
        "partial_read": run.diagnostics.is_partial(),
        "unread_streams": run.unread.len(),
        "notes": notes,
        "reader": "rvt 0.29.0 element records (experimental; bodies are mostly bounding boxes or saved meshes)",
    })
}

fn round3(f: f64) -> f64 {
    (f * 1000.0).round() / 1000.0
}

// ---------------------------------------------------------------------------------------------------------------
// Geometry: rvt's glTF document flattened into Z-up meshes (metres), one per IFC class
// ---------------------------------------------------------------------------------------------------------------

fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    // Column-major: (a*b)[c*4+r] = sum_k a[k*4+r] * b[c*4+k]
    let mut o = [0f32; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

const IDENTITY: [f32; 16] = [
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
];

fn meshes_from_model(model: &IfcModel) -> Vec<Mesh> {
    use rvt::ifc::gltf::build_gltf;
    let (doc, bin) = build_gltf(model);
    let mut by_type: BTreeMap<String, Mesh> = BTreeMap::new();
    let roots: Vec<usize> = doc
        .scenes
        .iter()
        .flat_map(|s| s.nodes.iter().copied())
        .collect();
    let mut stack: Vec<(usize, [f32; 16], Option<String>)> =
        roots.into_iter().map(|n| (n, IDENTITY, None)).collect();
    let mut guard = 0usize;
    while let Some((ni, parent, inherited)) = stack.pop() {
        guard += 1;
        if guard > 4_000_000 {
            break;
        }
        let Some(node) = doc.nodes.get(ni) else {
            continue;
        };
        let m = node.matrix.map(|m| mat_mul(&parent, &m)).unwrap_or(parent);
        let ifc_type = node
            .extras
            .as_ref()
            .map(|x| x.ifc_type.clone())
            .or(inherited);
        for &c in &node.children {
            stack.push((c, m, ifc_type.clone()));
        }
        let Some(mesh) = node.mesh.and_then(|i| doc.meshes.get(i)) else {
            continue;
        };
        let key = ifc_type.unwrap_or_else(|| "Other".into());
        for prim in &mesh.primitives {
            if prim.mode != 4 {
                continue;
            }
            let Some(pos) = prim
                .attributes
                .get("POSITION")
                .and_then(|&a| read_vec3(&doc, &bin, a))
            else {
                continue;
            };
            let idx = match prim.indices {
                Some(a) => match read_indices(&doc, &bin, a) {
                    Some(i) => i,
                    None => continue,
                },
                None => (0..pos.len() as u32).collect(),
            };
            let color = prim
                .material
                .and_then(|i| doc.materials.get(i))
                .map(|mt| legible(mt.pbr_metallic_roughness.base_color_factor));
            let out = by_type.entry(key.clone()).or_insert_with(|| Mesh {
                name: key.clone(),
                color,
                ..Default::default()
            });
            let base = out.positions.len() as u32;
            for p in &pos {
                let x = m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12];
                let y = m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13];
                let z = m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14];
                // glTF is Y-up; formats meshes are Z-up.
                out.positions.push([x, -z, y]);
            }
            out.indices.extend(
                idx.iter()
                    .filter(|&&i| (i as usize) < pos.len())
                    .map(|i| i + base),
            );
        }
    }
    by_type
        .into_values()
        .filter(|m| !m.indices.is_empty())
        .collect()
}

/// rvt's glTF colours are linear (Revit's default 50% grey is 0.212); the core rasteriser draws colours as given,
/// so convert to sRGB for the PNG render. The GLB keeps rvt's linear colours.
fn legible(c: [f32; 4]) -> [f32; 4] {
    let s = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    [s(c[0]), s(c[1]), s(c[2]), c[3]]
}

fn accessor_bytes<'a>(
    doc: &rvt::ifc::gltf::GltfDocument,
    bin: &'a [u8],
    a: usize,
    elem: usize,
) -> Option<(&'a [u8], usize, u32)> {
    let acc = doc.accessors.get(a)?;
    let view = doc.buffer_views.get(acc.buffer_view)?;
    let start = view.byte_offset + acc.byte_offset;
    let comp = match acc.component_type {
        5121 => 1,
        5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    };
    let len = acc.count * elem * comp;
    let end = start.checked_add(len)?;
    if end > bin.len() || end > view.byte_offset + view.byte_length {
        return None;
    }
    Some((&bin[start..end], acc.count, acc.component_type))
}

fn read_vec3(doc: &rvt::ifc::gltf::GltfDocument, bin: &[u8], a: usize) -> Option<Vec<[f32; 3]>> {
    let (b, count, ct) = accessor_bytes(doc, bin, a, 3)?;
    if ct != 5126 {
        return None;
    }
    let f = |i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Some(
        (0..count)
            .map(|i| [f(i * 12), f(i * 12 + 4), f(i * 12 + 8)])
            .collect(),
    )
}

fn read_indices(doc: &rvt::ifc::gltf::GltfDocument, bin: &[u8], a: usize) -> Option<Vec<u32>> {
    let (b, count, ct) = accessor_bytes(doc, bin, a, 1)?;
    Some(match ct {
        5121 => b.iter().map(|&v| v as u32).collect(),
        5123 => (0..count)
            .map(|i| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]) as u32)
            .collect(),
        5125 => (0..count)
            .map(|i| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]))
            .collect(),
        _ => return None,
    })
}

fn triangle_count(meshes: &[Mesh]) -> usize {
    meshes.iter().map(|m| m.indices.len() / 3).sum()
}

// ---------------------------------------------------------------------------------------------------------------
// Args helpers
// ---------------------------------------------------------------------------------------------------------------

fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn arg_bool(a: &Value, k: &str, default: bool) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(default)
}

fn width(a: &Value) -> Result<u32, FmtError> {
    match a.get("width") {
        None | Some(Value::Null) => Ok(DEFAULT_WIDTH),
        Some(v) => match v.as_u64() {
            Some(w) if (64..=8192).contains(&w) => Ok(w as u32),
            _ => Err(FmtError::Args("width must be an integer 64..8192".into())),
        },
    }
}

fn view(a: &Value) -> Result<&str, FmtError> {
    let v = arg_str(a, "view").unwrap_or("iso");
    if ["iso", "top", "front", "right"].contains(&v) {
        Ok(v)
    } else {
        Err(FmtError::Args(format!(
            "view must be iso|top|front|right, got {v:?}"
        )))
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "revit".into())
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

fn write_preview(
    ctx: &Ctx,
    path: &Path,
    meta: &Meta,
    suffix: &str,
) -> Result<Option<Output>, FmtError> {
    let Some(png) = &meta.preview else {
        return Ok(None);
    };
    let out = ctx.out_path(&format!("{}{suffix}", stem(path)), "png");
    std::fs::write(&out, png)?;
    Ok(Some(Output::file(out)))
}

const NO_FAMILY_GEOMETRY: &str = "family/template files: the rvt crate reads metadata, previews and types only; \
                                  family geometry is not decoded";

// ---------------------------------------------------------------------------------------------------------------
// The Format impl
// ---------------------------------------------------------------------------------------------------------------

impl Format for Revit {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(&OLE_MAGIC) {
            return 0;
        }
        let ext = formats::ext_of(path);
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        };
        let marker = |s: &str| {
            let n = utf16(s);
            head.windows(n.len()).any(|w| w == n.as_slice())
        };
        let revit_dir = marker("BasicFileInfo") || marker("RevitPreview4.0") || marker("PartAtom");
        match (EXTS.contains(&ext.as_str()), revit_dir) {
            (true, true) => 100,
            (true, false) => 90,
            (false, true) => 70,
            (false, false) => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let width = json!({"type": "integer", "minimum": 64, "maximum": 8192, "default": DEFAULT_WIDTH,
            "description": "PNG width in pixels for geometry renders (the embedded preview keeps its own size)."});
        let view = json!({"type": "string", "enum": ["iso", "top", "front", "right"], "default": "iso",
            "description": "Camera for the geometry render (Z-up; 'top' is a plan view)."});
        let elements = json!({"type": "boolean", "default": true,
            "description": "Decode project elements with rvt's element reader (seconds to minutes on big models; \
                            projects only). false = metadata only."});
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "elements": elements,
                    "streams": {"type": "boolean", "default": true, "description": "List every OLE stream with its size."},
                },
                "additionalProperties": false,
            }),
            Op::Query => json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string",
                        "enum": ["elements", "records", "storeys", "types", "file_info", "streams", "classes"],
                        "description": "What to list. elements: decoded building elements (IFC class, name, storey, \
                            material, location in metres, properties; projects only). records: raw element records \
                            from the partition walker with Revit element ids, class names and parameters (projects). \
                            storeys: levels with elevations. types: family types and their parameters from PartAtom \
                            (families). file_info: BasicFileInfo key/values. streams: OLE streams and sizes. classes: \
                            Revit schema class names. Default: elements for projects, types for families."},
                    "ifc_class": {"type": "string", "description": "elements: keep IFC classes containing this text (case-insensitive), e.g. 'IfcWall', 'Door'."},
                    "class": {"type": "string", "description": "records/classes: keep Revit class names containing this text, e.g. 'Wall', 'Level'."},
                    "name": {"type": "string", "description": "Keep rows whose name contains this text (case-insensitive): element name, type name, parameter, key or stream."},
                    "storey": {"type": "string", "description": "elements: keep elements on storeys whose name contains this text."},
                    "id": {"description": "records: Revit element id(s). elements: Revit element id(s), IFC GlobalId(s) or entity index(es).",
                        "oneOf": [{"type": ["integer", "string"]}, {"type": "array", "items": {"type": ["integer", "string"]}}]},
                    "property": {"type": "string", "description": "elements: keep elements having a property whose name contains this text (adds it as a column)."},
                    "with_properties": {"type": "boolean", "default": false, "description": "elements: add every property as 'Pset.Name=value' in one column; records: add parameters JSON."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Max rows returned in the summary (capped by the host's max_rows)."},
                    "csv": {"type": "boolean", "description": "Write all matching rows to a CSV output (default: when more than 50 rows match)."},
                },
                "additionalProperties": false,
            }),
            Op::Render => json!({
                "type": "object",
                "properties": {
                    "view": view,
                    "width": width,
                    "geometry": {"type": "boolean", "default": true, "description": "Also decode project elements and render their bodies to PNG + GLB (projects only)."},
                },
                "additionalProperties": false,
            }),
            Op::Convert => json!({
                "type": "object",
                "description": "to = json (all metadata + element summary), png (embedded preview), glb (decoded element bodies, glTF 2.0, metres, Y-up), ifc (IFC4 STEP from rvt's exporter). glb/ifc are projects only.",
                "properties": {
                    "elements": {"type": "boolean", "default": true, "description": "json: include the decoded element summary and element list (projects)."},
                },
                "additionalProperties": false,
            }),
            Op::Diff => json!({
                "type": "object",
                "description": "Compare two Revit files: release/build, BasicFileInfo fields, streams and sizes, PartAtom family type parameters, schema classes, and (projects) element counts and elements by GlobalId, with before/after images.",
                "properties": {
                    "elements": elements,
                    "view": view,
                    "width": width,
                },
                "additionalProperties": false,
            }),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut rf = open(path)?;
        let meta = read_meta(&mut rf, path)?;
        let mut summary = meta.json.clone();
        let mut res = OpResult::default();
        if !arg_bool(args, "streams", true) {
            summary["streams"].as_object_mut().map(|o| o.remove("list"));
        } else if let Some(list) = summary["streams"]["list"].as_array_mut()
            && list.len() > ctx.max_rows
        {
            list.truncate(ctx.max_rows);
            res.truncated = true;
        }
        if let Some(o) = write_preview(ctx, path, &meta, "-preview")? {
            res.outputs.push(o.with_role("preview"));
        }
        summary["elements"] = if !is_project(path) {
            json!({"decoded": false, "reason": "families and family templates carry no project elements; PartAtom family_types holds their types and parameters"})
        } else if !arg_bool(args, "elements", true) {
            json!({"decoded": false, "reason": "elements=false"})
        } else {
            let t0 = Instant::now();
            match decode_model(ctx, &mut rf) {
                Ok(run) => {
                    let elems = elements(&run.model);
                    let mut s = model_summary(&run, &elems, 20);
                    s["decoded"] = json!(true);
                    s["decode_ms"] = json!(t0.elapsed().as_millis() as u64);
                    s
                }
                Err(FmtError::Timeout) => return Err(FmtError::Timeout),
                Err(e) => json!({"decoded": false, "reason": e.to_string()}),
            }
        };
        summary["readability"] = readability(path, meta.version);
        res.summary = summary;
        Ok(res)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut rf = open(path)?;
        let default_source = if is_project(path) {
            "elements"
        } else {
            "types"
        };
        let source = arg_str(args, "source").unwrap_or(default_source);
        let name_f = arg_str(args, "name");
        let ids: Vec<String> = match args.get("id") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(a)) => a.iter().map(id_str).collect(),
            Some(v) => vec![id_str(v)],
        };
        let with_props = arg_bool(args, "with_properties", false);
        let mut note: Option<String> = None;

        let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match source {
            "elements" | "storeys" => {
                if !is_project(path) {
                    return Err(FmtError::Unsupported(format!(
                        "{source}: {} files hold no project elements; use source=types",
                        kind_of(path)
                    )));
                }
                let run = decode_model(ctx, &mut rf)?;
                if source == "storeys" {
                    let rows = run
                        .model
                        .building_storeys
                        .iter()
                        .filter(|s| name_f.is_none_or(|n| contains_ci(&s.name, n)))
                        .map(|s| {
                            vec![
                                s.name.clone(),
                                fmt_num(round3(s.elevation_feet * FT)),
                                fmt_num(round3(s.elevation_feet)),
                            ]
                        })
                        .collect();
                    (vec!["name", "elevation_m", "elevation_ft"], rows)
                } else {
                    let prop_f = arg_str(args, "property");
                    let mut headers = vec![
                        "index",
                        "revit_id",
                        "global_id",
                        "ifc_class",
                        "name",
                        "predefined_type",
                        "storey",
                        "material",
                        "x_m",
                        "y_m",
                        "z_m",
                        "property_count",
                    ];
                    if prop_f.is_some() {
                        headers.push("matched_properties");
                    }
                    if with_props {
                        headers.push("properties");
                    }
                    let mut rows = Vec::new();
                    for e in elements(&run.model) {
                        if let Some(c) = arg_str(args, "ifc_class")
                            && !contains_ci(&e.ifc_type, c)
                        {
                            continue;
                        }
                        if let Some(n) = name_f
                            && !contains_ci(&e.name, n)
                        {
                            continue;
                        }
                        if let Some(s) = arg_str(args, "storey")
                            && !e.storey.as_deref().is_some_and(|st| contains_ci(st, s))
                        {
                            continue;
                        }
                        if !ids.is_empty()
                            && !ids.iter().any(|i| {
                                e.global_id.as_deref() == Some(i.as_str())
                                    || e.index.to_string() == *i
                                    || e.revit_id.is_some_and(|r| r.to_string() == *i)
                            })
                        {
                            continue;
                        }
                        let matched: Vec<String> = match prop_f {
                            Some(p) => e
                                .properties
                                .iter()
                                .filter(|(_, n, _)| contains_ci(n, p))
                                .map(|(s, n, v)| format!("{s}.{n}={v}"))
                                .collect(),
                            None => vec![],
                        };
                        if prop_f.is_some() && matched.is_empty() {
                            continue;
                        }
                        let loc = |k: usize| {
                            e.location_m
                                .map(|l| fmt_num(round3(l[k])))
                                .unwrap_or_default()
                        };
                        let mut row = vec![
                            e.index.to_string(),
                            e.revit_id.map(|r| r.to_string()).unwrap_or_default(),
                            e.global_id.clone().unwrap_or_default(),
                            e.ifc_type.clone(),
                            e.name.clone(),
                            e.predefined_type.clone().unwrap_or_default(),
                            e.storey.clone().unwrap_or_default(),
                            e.material.clone().unwrap_or_default(),
                            loc(0),
                            loc(1),
                            loc(2),
                            e.properties.len().to_string(),
                        ];
                        if prop_f.is_some() {
                            row.push(matched.join("; "));
                        }
                        if with_props {
                            row.push(
                                e.properties
                                    .iter()
                                    .map(|(s, n, v)| format!("{s}.{n}={v}"))
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            );
                        }
                        rows.push(row);
                    }
                    (headers, rows)
                }
            }
            "records" => {
                if !is_project(path) {
                    return Err(FmtError::Unsupported(format!(
                        "records: {} files hold no partition element records; use source=types",
                        kind_of(path)
                    )));
                }
                let class_f = arg_str(args, "class");
                let decoded: Vec<rvt::walker::DecodedElement> = with_deadline(ctx, |control| {
                    rvt::walker::iter_elements_with_control(
                        &mut rf,
                        rvt::walker::PRODUCTION_ELEMENT_MIN_SCORE,
                        rvt::walker::WalkerLimits::default(),
                        control,
                    )
                    .map(|it| it.collect())
                })
                .map_err(rvt_err)?;
                ctx.check_deadline()?;
                let kept: Vec<rvt::walker::DecodedElement> = decoded
                    .into_iter()
                    .filter(|e| class_f.is_none_or(|c| contains_ci(&e.class, c)))
                    .filter(|e| {
                        ids.is_empty() || e.id.is_some_and(|id| ids.contains(&id.to_string()))
                    })
                    .collect();
                let saved = with_props.then(|| {
                    rvt::elements::parameters::saved_parameters_lossy(&mut rf, &kept).value
                });
                let mut headers = vec!["id", "class", "field_count", "confidence", "fields"];
                if with_props {
                    headers.push("parameters");
                }
                let rows = kept
                    .iter()
                    .map(|e| {
                        let fields: Vec<String> = e
                            .fields
                            .iter()
                            .take(24)
                            .map(|(n, v)| format!("{n}={}", field_str(v)))
                            .collect();
                        let mut row = vec![
                            e.id.map(|i| i.to_string()).unwrap_or_default(),
                            e.class.clone(),
                            e.fields.len().to_string(),
                            format!("{:.2}", e.provenance.confidence),
                            fields.join("; "),
                        ];
                        if let Some(saved) = &saved {
                            let params: Vec<Value> =
                                rvt::elements::parameters::parameter_entries_from_decoded(e)
                                    .iter()
                                    .map(|p| p.to_json_value())
                                    .chain(saved.entries_for(e))
                                    .collect();
                            row.push(Value::Array(params).to_string());
                        }
                        row
                    })
                    .collect();
                note = Some(
                    "records are rvt's partition walker output: Revit element ids and schema class names with the \
                     decoded fields; built-in parameters carry no names"
                        .into(),
                );
                (headers, rows)
            }
            "types" => {
                let meta = read_meta(&mut rf, path)?;
                let mut rows = Vec::new();
                if let Some(atom) = &meta.atom {
                    for t in atom.family_types().unwrap_or_default() {
                        for p in &t.parameters {
                            let row = vec![
                                t.name.clone(),
                                p.name.clone(),
                                p.display_name.clone().unwrap_or_default(),
                                p.value.clone(),
                                p.units.clone().unwrap_or_default(),
                                p.type_of_parameter.clone().unwrap_or_default(),
                                p.kind.clone().unwrap_or_default(),
                            ];
                            if name_f
                                .is_none_or(|n| contains_ci(&t.name, n) || contains_ci(&p.name, n))
                            {
                                rows.push(row);
                            }
                        }
                    }
                }
                if meta.atom.is_none() {
                    note = Some(
                        "this file has no PartAtom stream, so no family types are readable".into(),
                    );
                } else if rows.is_empty() && name_f.is_none() {
                    note = Some("PartAtom lists no family types with parameters".into());
                }
                (
                    vec![
                        "type",
                        "parameter",
                        "display_name",
                        "value",
                        "units",
                        "parameter_type",
                        "kind",
                    ],
                    rows,
                )
            }
            "file_info" => {
                let meta = read_meta(&mut rf, path)?;
                let rows = meta
                    .bfi_props
                    .iter()
                    .filter(|(k, _)| name_f.is_none_or(|n| contains_ci(k, n)))
                    .map(|(k, v)| vec!["BasicFileInfo".into(), k.clone(), v.clone()])
                    .collect();
                (vec!["source", "key", "value"], rows)
            }
            "streams" => {
                let meta = read_meta(&mut rf, path)?;
                let rows = meta
                    .streams
                    .iter()
                    .filter(|(n, _)| name_f.is_none_or(|f| contains_ci(n, f)))
                    .map(|(n, s)| vec![n.clone(), s.to_string()])
                    .collect();
                (vec!["name", "size_bytes"], rows)
            }
            "classes" => {
                let classes = rf.class_names().map_err(rvt_err)?;
                let f = arg_str(args, "class").or(name_f);
                let rows = classes
                    .into_iter()
                    .filter(|c| f.is_none_or(|f| contains_ci(c, f)))
                    .map(|c| vec![c])
                    .collect();
                (vec!["class"], rows)
            }
            other => return Err(FmtError::Args(format!("unknown source {other:?}"))),
        };

        let total = rows.len();
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|l| l as usize)
            .unwrap_or(ctx.max_rows)
            .min(ctx.max_rows);
        let mut res = OpResult::default();
        if arg_bool(args, "csv", total > 50) && total > 0 {
            let out = ctx.out_path(&format!("{}-{source}", stem(path)), "csv");
            let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
            formats::table::write_csv(&h, &rows, &out)?;
            res.outputs.push(Output::file(out));
        }
        res.truncated = total > limit;
        let shown: Vec<Value> = rows
            .iter()
            .take(limit)
            .map(|r| {
                Value::Object(
                    headers
                        .iter()
                        .zip(r)
                        .map(|(h, v)| (h.to_string(), json!(v)))
                        .collect(),
                )
            })
            .collect();
        res.summary = json!({
            "source": source,
            "columns": headers,
            "total_rows": total,
            "returned": shown.len(),
            "rows": shown,
        });
        if let Some(n) = note {
            res.summary["note"] = json!(n);
        }
        Ok(res)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let width = width(args)?;
        let view = view(args)?;
        let mut rf = open(path)?;
        let meta = read_meta(&mut rf, path)?;
        let mut res = OpResult::default();
        let preview = write_preview(ctx, path, &meta, "-preview")?;
        let has_preview = preview.is_some();
        if let Some(o) = preview {
            res.outputs.push(o.with_role("preview"));
        }
        let geometry = if !is_project(path) {
            json!({"rendered": false, "reason": NO_FAMILY_GEOMETRY})
        } else if !arg_bool(args, "geometry", true) {
            json!({"rendered": false, "reason": "geometry=false"})
        } else {
            match decode_model(ctx, &mut rf) {
                Err(FmtError::Timeout) => return Err(FmtError::Timeout),
                Err(e) => {
                    json!({"rendered": false, "reason": format!("element decode failed: {e}")})
                }
                Ok(run) => {
                    let meshes = meshes_from_model(&run.model);
                    if meshes.is_empty() {
                        json!({"rendered": false, "reason": "the element reader recovered no bodies from this file"})
                    } else {
                        ctx.check_deadline()?;
                        let png = ctx.out_path(&format!("{}-{view}", stem(path)), "png");
                        formats::mesh::render_png(&meshes, &png, view, width)?;
                        let glb = ctx.out_path(&stem(path), "glb");
                        std::fs::write(&glb, rvt::ifc::gltf::model_to_glb(&run.model))?;
                        res.outputs.push(Output::file(&png).with_role(view));
                        res.outputs.push(Output::file(&glb));
                        let (lo, hi) = formats::mesh::bounds(&meshes);
                        json!({
                            "rendered": true,
                            "view": view,
                            "classes": meshes.iter().map(|m| json!({"ifc_class": m.name, "triangles": m.indices.len() / 3})).collect::<Vec<_>>(),
                            "triangles": triangle_count(&meshes),
                            "bounds_m": {"min": lo, "max": hi},
                            "fidelity": "approximate: rvt draws most bodies as bounding boxes, saved meshes or extrusions; not for measurement",
                            "partial_read": run.diagnostics.is_partial(),
                        })
                    }
                }
            }
        };
        if res.outputs.is_empty() {
            return Err(FmtError::Unsupported(format!(
                "nothing to render: no RevitPreview4.0 thumbnail and no geometry ({})",
                geometry["reason"].as_str().unwrap_or("")
            )));
        }
        res.summary = json!({
            "name": meta.json["name"],
            "release": meta.json["revit"]["release"],
            "preview": if has_preview { meta.json["preview"].clone() } else { json!({"available": false}) },
            "geometry": geometry,
        });
        Ok(res)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let mut rf = open(path)?;
        let mut res = OpResult::default();
        match to {
            "png" => {
                let meta = read_meta(&mut rf, path)?;
                let o = write_preview(ctx, path, &meta, "")?.ok_or_else(|| {
                    FmtError::Unsupported("png: this file has no RevitPreview4.0 thumbnail".into())
                })?;
                res.summary = json!({"to": "png", "source": "RevitPreview4.0 thumbnail", "preview": meta.json["preview"]});
                res.outputs.push(o);
            }
            "json" => {
                let meta = read_meta(&mut rf, path)?;
                let mut doc = meta.json.clone();
                if let Some(c) = &meta.classes {
                    doc["schema"]["classes"] = json!(c);
                }
                doc["readability"] = readability(path, meta.version);
                if is_project(path) && arg_bool(args, "elements", true) {
                    match decode_model(ctx, &mut rf) {
                        Ok(run) => {
                            let elems = elements(&run.model);
                            doc["elements"] = model_summary(&run, &elems, usize::MAX);
                            doc["elements"]["list"] = elems
                                .iter()
                                .map(|e| {
                                    json!({
                                        "index": e.index, "revit_id": e.revit_id, "global_id": e.global_id, "ifc_class": e.ifc_type, "name": e.name,
                                        "predefined_type": e.predefined_type, "storey": e.storey, "material": e.material,
                                        "location_m": e.location_m,
                                        "properties": e.properties.iter().map(|(s, n, v)| json!({"set": s, "name": n, "value": v})).collect::<Vec<_>>(),
                                    })
                                })
                                .collect();
                        }
                        Err(FmtError::Timeout) => return Err(FmtError::Timeout),
                        Err(e) => {
                            doc["elements"] = json!({"decoded": false, "reason": e.to_string()})
                        }
                    }
                }
                let out = ctx.out_path(&stem(path), "json");
                std::fs::write(
                    &out,
                    serde_json::to_vec_pretty(&doc).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                res.summary = json!({
                    "to": "json",
                    "elements": doc["elements"]["building_elements"],
                    "bytes": std::fs::metadata(&out)?.len(),
                });
                res.outputs.push(Output::file(out));
            }
            "glb" | "ifc" => {
                if !is_project(path) {
                    return Err(FmtError::Unsupported(format!("{to}: {NO_FAMILY_GEOMETRY}")));
                }
                let run = decode_model(ctx, &mut rf)?;
                let elems = elements(&run.model);
                if elems.is_empty() {
                    return Err(FmtError::Unsupported(format!(
                        "{to}: the element reader recovered no building elements from this file"
                    )));
                }
                let out = ctx.out_path(&stem(path), to);
                if to == "glb" {
                    std::fs::write(&out, rvt::ifc::gltf::model_to_glb(&run.model))?;
                } else {
                    let f = std::fs::File::create(&out)?;
                    let mut w = std::io::BufWriter::new(f);
                    rvt::ifc::step_writer::write_step_to(&run.model, &Default::default(), &mut w)?;
                    use std::io::Write;
                    w.flush()?;
                }
                res.summary = json!({
                    "to": to,
                    "building_elements": elems.len(),
                    "partial_read": run.diagnostics.is_partial(),
                    "fidelity": "experimental: rvt-rs recovered elements; bodies mostly bounding boxes or saved meshes",
                    "bytes": std::fs::metadata(&out)?.len(),
                });
                res.outputs.push(Output::file(out));
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other:?}; supported: json, png, glb, ifc"
                )));
            }
        }
        Ok(res)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let width = width(args)?;
        let view = view(args)?;
        let mut ra = open(a)?;
        let mut rb = open(b)?;
        let ma = read_meta(&mut ra, a)?;
        let mb = read_meta(&mut rb, b)?;
        let cap = ctx.max_rows;
        let mut truncated = false;

        // Release / identity.
        let mut identity = serde_json::Map::new();
        for (k, va, vb) in [
            (
                "release",
                &ma.json["revit"]["release"],
                &mb.json["revit"]["release"],
            ),
            (
                "build",
                &ma.json["revit"]["build"],
                &mb.json["revit"]["build"],
            ),
            (
                "document_guid",
                &ma.json["revit"]["document_guid"],
                &mb.json["revit"]["document_guid"],
            ),
            ("name", &ma.json["name"], &mb.json["name"]),
            ("category", &ma.json["category"], &mb.json["category"]),
            (
                "worksharing",
                &ma.json["worksharing"]["status"],
                &mb.json["worksharing"]["status"],
            ),
            (
                "central_model_path",
                &ma.json["worksharing"]["central_model_path"],
                &mb.json["worksharing"]["central_model_path"],
            ),
            (
                "file_size",
                &ma.json["file"]["size_bytes"],
                &mb.json["file"]["size_bytes"],
            ),
        ] {
            if va != vb {
                identity.insert(k.into(), json!({"before": va, "after": vb}));
            }
        }

        // BasicFileInfo key/values.
        let bfi = map_diff(&ma.bfi_props, &mb.bfi_props, cap, &mut truncated);

        // Streams.
        let sa: BTreeMap<String, u64> = ma.streams.iter().cloned().collect();
        let sb: BTreeMap<String, u64> = mb.streams.iter().cloned().collect();
        let streams = map_diff(&sa, &sb, cap, &mut truncated);

        // Family type parameters.
        let params = |m: &Meta| -> BTreeMap<String, String> {
            let mut out = BTreeMap::new();
            if let Some(atom) = &m.atom {
                for t in atom.family_types().unwrap_or_default() {
                    for p in t.parameters {
                        let v = match &p.units {
                            Some(u) if !u.is_empty() => format!("{} [{u}]", p.value),
                            _ => p.value.clone(),
                        };
                        out.insert(format!("{} / {}", t.name, p.name), v);
                    }
                }
            }
            out
        };
        let family_params = map_diff(&params(&ma), &params(&mb), cap, &mut truncated);

        // Schema classes.
        let classes = match (&ma.classes, &mb.classes) {
            (Some(ca), Some(cb)) => {
                let added: Vec<&String> = cb.difference(ca).take(cap).collect();
                let removed: Vec<&String> = ca.difference(cb).take(cap).collect();
                json!({"before": ca.len(), "after": cb.len(), "added": added, "removed": removed})
            }
            _ => Value::Null,
        };

        let mut res = OpResult::default();

        // Elements and geometry (projects).
        let mut elements_diff = Value::Null;
        let mut rendered = false;
        if is_project(a) && is_project(b) && arg_bool(args, "elements", true) {
            let runs = (decode_model(ctx, &mut ra), decode_model(ctx, &mut rb));
            match runs {
                (Err(FmtError::Timeout), _) | (_, Err(FmtError::Timeout)) => {
                    return Err(FmtError::Timeout);
                }
                (Ok(xa), Ok(xb)) => {
                    let ea = elements(&xa.model);
                    let eb = elements(&xb.model);
                    let count = |es: &[Elem]| {
                        let mut m: BTreeMap<String, usize> = BTreeMap::new();
                        for e in es {
                            *m.entry(e.ifc_type.clone()).or_default() += 1;
                        }
                        m
                    };
                    let (ca, cb) = (count(&ea), count(&eb));
                    let mut counts = serde_json::Map::new();
                    for k in ca.keys().chain(cb.keys()).collect::<BTreeSet<_>>() {
                        let (x, y) = (
                            ca.get(k).copied().unwrap_or(0),
                            cb.get(k).copied().unwrap_or(0),
                        );
                        if x != y {
                            counts.insert(
                                k.clone(),
                                json!({"before": x, "after": y, "delta": y as i64 - x as i64}),
                            );
                        }
                    }
                    let key = |e: &Elem| e.global_id.clone();
                    let ia: BTreeMap<String, &Elem> =
                        ea.iter().filter_map(|e| key(e).map(|k| (k, e))).collect();
                    let ib: BTreeMap<String, &Elem> =
                        eb.iter().filter_map(|e| key(e).map(|k| (k, e))).collect();
                    let brief = |e: &Elem| json!({"global_id": e.global_id, "revit_id": e.revit_id, "ifc_class": e.ifc_type, "name": e.name, "storey": e.storey});
                    let added: Vec<Value> = ib
                        .iter()
                        .filter(|(k, _)| !ia.contains_key(*k))
                        .map(|(_, e)| brief(e))
                        .collect();
                    let removed: Vec<Value> = ia
                        .iter()
                        .filter(|(k, _)| !ib.contains_key(*k))
                        .map(|(_, e)| brief(e))
                        .collect();
                    let mut changed = Vec::new();
                    for (k, x) in &ia {
                        let Some(y) = ib.get(k) else { continue };
                        let mut what = serde_json::Map::new();
                        if x.name != y.name {
                            what.insert("name".into(), json!([x.name, y.name]));
                        }
                        if x.ifc_type != y.ifc_type {
                            what.insert("ifc_class".into(), json!([x.ifc_type, y.ifc_type]));
                        }
                        if x.storey != y.storey {
                            what.insert("storey".into(), json!([x.storey, y.storey]));
                        }
                        if x.material != y.material {
                            what.insert("material".into(), json!([x.material, y.material]));
                        }
                        let moved = match (x.location_m, y.location_m) {
                            (Some(p), Some(q)) => {
                                (0..3).map(|i| (p[i] - q[i]).powi(2)).sum::<f64>().sqrt() > 1e-3
                            }
                            (p, q) => p.is_some() != q.is_some(),
                        };
                        if moved {
                            what.insert("location_m".into(), json!([x.location_m, y.location_m]));
                        }
                        let props = |e: &Elem| -> BTreeMap<String, String> {
                            e.properties
                                .iter()
                                .map(|(s, n, v)| (format!("{s}.{n}"), v.clone()))
                                .collect()
                        };
                        let mut t = false;
                        let pd = map_diff(&props(x), &props(y), 50, &mut t);
                        if pd["changed_count"].as_u64().unwrap_or(0) > 0
                            || pd["added_count"].as_u64().unwrap_or(0) > 0
                            || pd["removed_count"].as_u64().unwrap_or(0) > 0
                        {
                            what.insert("properties".into(), pd);
                        }
                        if !what.is_empty() {
                            changed.push(json!({"global_id": k, "ifc_class": y.ifc_type, "name": y.name, "changes": what}));
                        }
                    }
                    let (na, nr, nc) = (added.len(), removed.len(), changed.len());
                    truncated |= na > cap || nr > cap || nc > cap;
                    elements_diff = json!({
                        "before": ea.len(),
                        "after": eb.len(),
                        "count_changes_by_ifc_class": counts,
                        "matched_by": "IFC GlobalId (from the Revit UniqueId)",
                        "added_count": na, "removed_count": nr, "changed_count": nc,
                        "added": added.into_iter().take(cap).collect::<Vec<_>>(),
                        "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
                        "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
                    });
                    let ga = meshes_from_model(&xa.model);
                    let gb = meshes_from_model(&xb.model);
                    if !ga.is_empty() && !gb.is_empty() {
                        ctx.check_deadline()?;
                        let (la, ha) = formats::mesh::bounds(&ga);
                        let (lb, hb) = formats::mesh::bounds(&gb);
                        let frame = (
                            [la[0].min(lb[0]), la[1].min(lb[1]), la[2].min(lb[2])],
                            [ha[0].max(hb[0]), ha[1].max(hb[1]), ha[2].max(hb[2])],
                        );
                        let pa = ctx.out_path(&format!("{}-before-{view}", stem(a)), "png");
                        let pb = ctx.out_path(&format!("{}-after-{view}", stem(b)), "png");
                        formats::mesh::render_png_framed(&ga, &pa, view, width, Some(frame))?;
                        formats::mesh::render_png_framed(&gb, &pb, view, width, Some(frame))?;
                        res.outputs.push(Output::file(pa).with_role("before"));
                        res.outputs.push(Output::file(pb).with_role("after"));
                        rendered = true;
                    }
                }
                (xa, xb) => {
                    elements_diff = json!({
                        "decoded": false,
                        "before_error": xa.err().map(|e| e.to_string()),
                        "after_error": xb.err().map(|e| e.to_string()),
                    });
                }
            }
        }

        // Preview thumbnails: the compare pair when no geometry was rendered.
        let (ra_role, rb_role) = if rendered {
            ("preview-before", "preview-after")
        } else {
            ("before", "after")
        };
        if let Some(o) = write_preview(ctx, a, &ma, "-preview-before")? {
            res.outputs.push(o.with_role(ra_role));
        }
        if let Some(o) = write_preview(ctx, b, &mb, "-preview-after")? {
            res.outputs.push(o.with_role(rb_role));
        }

        let identical = identity.is_empty()
            && bfi["changed_count"] == 0
            && bfi["added_count"] == 0
            && bfi["removed_count"] == 0
            && streams["changed_count"] == 0
            && streams["added_count"] == 0
            && streams["removed_count"] == 0
            && family_params["changed_count"] == 0
            && family_params["added_count"] == 0
            && family_params["removed_count"] == 0;
        res.summary = json!({
            "before": {"file": a.file_name().map(|s| s.to_string_lossy()), "release": ma.json["revit"]["release"], "kind": kind_of(a)},
            "after": {"file": b.file_name().map(|s| s.to_string_lossy()), "release": mb.json["revit"]["release"], "kind": kind_of(b)},
            "metadata_identical": identical,
            "identity": identity,
            "basic_file_info": bfi,
            "streams": streams,
            "family_type_parameters": family_params,
            "schema_classes": classes,
            "elements": elements_diff,
        });
        res.truncated = truncated;
        Ok(res)
    }
}

fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn field_str(v: &rvt::walker::InstanceField) -> String {
    use rvt::walker::InstanceField as F;
    match v {
        F::ElementId { id, .. } => format!("#{id}"),
        F::Integer { value, .. } => value.to_string(),
        F::Float { value, .. } => fmt_num(*value),
        F::Bool(b) => b.to_string(),
        F::String(s) => {
            let mut s = s.clone();
            if s.len() > 80 {
                let mut end = 80;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.truncate(end);
                s.push('…');
            }
            s
        }
        F::RefContainer { col_a, .. } => format!("[{} refs]", col_a.len()),
        F::Vector(items) => format!("[{} items]", items.len()),
        F::Bytes(b) => format!("<{} bytes>", b.len()),
        F::Guid(_) => "<guid>".into(),
        F::Pointer { .. } => "<ptr>".into(),
        _ => "?".into(),
    }
}

/// Added / removed / changed keys between two maps, each list capped at `cap`.
fn map_diff<V: PartialEq + Clone + Into<Value>>(
    a: &BTreeMap<String, V>,
    b: &BTreeMap<String, V>,
    cap: usize,
    truncated: &mut bool,
) -> Value {
    let val = |v: &V| -> Value { v.clone().into() };
    let added: Vec<Value> = b
        .iter()
        .filter(|(k, _)| !a.contains_key(*k))
        .map(|(k, v)| json!({"key": k, "value": val(v)}))
        .collect();
    let removed: Vec<Value> = a
        .iter()
        .filter(|(k, _)| !b.contains_key(*k))
        .map(|(k, v)| json!({"key": k, "value": val(v)}))
        .collect();
    let changed: Vec<Value> = a
        .iter()
        .filter_map(|(k, v)| {
            b.get(k)
                .filter(|w| *w != v)
                .map(|w| json!({"key": k, "before": val(v), "after": val(w)}))
        })
        .collect();
    *truncated |= added.len() > cap || removed.len() > cap || changed.len() > cap;
    json!({
        "added_count": added.len(), "removed_count": removed.len(), "changed_count": changed.len(),
        "added": added.into_iter().take(cap).collect::<Vec<_>>(),
        "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
        "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
    })
}

/// What this reader can and cannot get out of a file of this kind and release (rvt 0.29.0 support matrix).
fn readability(path: &Path, release: u32) -> Value {
    let project_status = match release {
        2023..=2025 => "partial",
        2008..=2022 | 2026 | 2027 => "experimental",
        _ => "unsupported",
    };
    if is_project(path) {
        json!({
            "metadata_preview_schema": "readable",
            "elements": project_status,
            "geometry": "approximate (bounding boxes, saved meshes, extrusions); not for measurement",
            "not_readable": ["sheets/views as drawings", "annotation", "exact family geometry", "built-in parameter names", "schedules as Revit shows them"],
        })
    } else {
        json!({
            "metadata_preview_schema": "readable",
            "family_types_and_parameters": "readable from PartAtom",
            "elements": "not applicable",
            "geometry": "not readable (family solids are not decoded)",
        })
    }
}
