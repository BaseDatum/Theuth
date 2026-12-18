//! IGES 5.3 fixed-format ASCII (`.igs`/`.iges`) for the formats registry: inspect (entity histogram, units,
//! bounds, levels, colours, subfigures, B-rep solids), query entities, render (tessellated NURBS/trimmed/bounded
//! surfaces and B-rep faces, or a curve wireframe), convert (GLB/STL/OBJ/JSON/CSV/SVG), diff and edit (units/scale,
//! levels/colours) with the fixed-width sections re-emitted and re-parsed.

mod geom;
mod parse;
mod view;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Value, json};

use geom::{CURVE_TYPES, Scene, SceneOpts, V3, child_ptrs, color_rgb, roots};
use parse::{
    Entity, Iges, fmt_real, hollerith, tok_int, tok_real, tok_str, type_name, unit_flag, unit_info,
};

/// Register the IGES format.
pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(IgesFormat));
}

static INFO: FormatInfo = FormatInfo {
    id: "iges",
    name: "IGES (Initial Graphics Exchange Specification) 5.3",
    family: "mech",
    extensions: &["igs", "iges"],
    used_for: "Neutral CAD exchange: NURBS curves/surfaces, trimmed surfaces, B-rep solids, wireframes, drawings",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["glb", "stl", "obj", "json", "csv", "svg"],
};

pub struct IgesFormat;

const DEFAULT_WIDTH: u32 = 1600;
const VIEWS: &str = "iso | top | front | right | bottom | back | left";

fn load(path: &Path) -> Result<Iges, FmtError> {
    let bytes = std::fs::read(path)?;
    Iges::parse(&bytes)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("iges")
        .to_string()
}

fn version_name(flag: i64) -> &'static str {
    match flag {
        1 => "1.0",
        2 => "ANSI Y14.26M-1981",
        3 => "2.0",
        4 => "3.0",
        5 => "ASME/ANSI Y14.26M-1987",
        6 => "4.0",
        7 => "ASME Y14.26M-1989",
        8 => "5.0",
        9 => "5.1",
        10 => "5.2",
        11 => "5.3",
        _ => "unknown",
    }
}

fn color_name(c: i64) -> String {
    match c {
        0 => "none".into(),
        1 => "black".into(),
        2 => "red".into(),
        3 => "green".into(),
        4 => "blue".into(),
        5 => "yellow".into(),
        6 => "magenta".into(),
        7 => "cyan".into(),
        8 => "white".into(),
        c if c < 0 => format!("definition #{}", -c),
        c => format!("{c}"),
    }
}

fn color_number(v: &Value) -> Result<i64, FmtError> {
    if let Some(n) = v.as_i64() {
        return Ok(n);
    }
    let s = v
        .as_str()
        .ok_or_else(|| FmtError::Args("color must be a number or a name".into()))?;
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "none" | "default" => 0,
        "black" => 1,
        "red" => 2,
        "green" => 3,
        "blue" => 4,
        "yellow" => 5,
        "magenta" => 6,
        "cyan" => 7,
        "white" => 8,
        o => {
            return Err(FmtError::Args(format!(
                "unknown colour {o:?}: use 0-8, a negative 314 DE pointer, or black/red/green/blue/yellow/magenta/cyan/white"
            )));
        }
    })
}

fn rgb_hex(c: Option<[u8; 3]>) -> Value {
    c.map(|[r, g, b]| json!(format!("#{r:02x}{g:02x}{b:02x}")))
        .unwrap_or(Value::Null)
}

fn status_json(e: &Entity) -> Value {
    let s = e.status;
    json!({
        "blank": if s[0] == 1 { "blanked" } else { "visible" },
        "subordinate": match s[1] { 0 => "independent", 1 => "physically_dependent", 2 => "logically_dependent", _ => "both" },
        "use": match s[2] { 0 => "geometry", 1 => "annotation", 2 => "definition", 3 => "other", 4 => "logical_positional", 5 => "2d_parametric", 6 => "construction", _ => "unknown" },
        "hierarchy": match s[3] { 0 => "global_top_down", 1 => "global_defer", _ => "use_property" },
    })
}

/// Decoded parameter tokens: numbers as numbers, Hollerith strings as strings, empty as null.
fn decode_params(e: &Entity, limit: usize) -> Vec<Value> {
    e.params
        .iter()
        .take(limit)
        .map(|t| {
            if t.is_empty() {
                Value::Null
            } else if let Ok(i) = t.trim().parse::<i64>() {
                json!(i)
            } else if let Some(r) = tok_real(t) {
                json!(r)
            } else {
                json!(tok_str(t))
            }
        })
        .collect()
}

fn round_bounds(lo: V3, hi: V3) -> Value {
    let r = |v: f64| (v * 1e6).round() / 1e6;
    json!({
        "min": [r(lo[0]), r(lo[1]), r(lo[2])],
        "max": [r(hi[0]), r(hi[1]), r(hi[2])],
        "size": [r(hi[0] - lo[0]), r(hi[1] - lo[1]), r(hi[2] - lo[2])],
    })
}

fn global_json(g: &Iges) -> Value {
    let (flag, name) = g.units();
    let ver = g.gint(23).unwrap_or(0);
    json!({
        "sender_product_id": g.gstr(3),
        "file_name": g.gstr(4),
        "native_system": g.gstr(5),
        "preprocessor_version": g.gstr(6),
        "receiver_product_id": g.gstr(12),
        "model_scale": g.model_scale(),
        "units": {"flag": flag, "name": name, "metres_per_unit": unit_info(flag).map(|u| u.1)},
        "max_line_weight_gradations": g.gint(16),
        "max_line_width": g.greal(17),
        "exchange_date": g.gstr(18),
        "min_resolution": g.greal(19),
        "max_coordinate": g.greal(20),
        "author": g.gstr(21),
        "organization": g.gstr(22),
        "iges_version": {"flag": ver, "name": version_name(ver)},
        "drafting_standard": g.gint(24),
        "model_date": g.gstr(25),
        "application_protocol": g.gstr(26),
        "delimiters": {"parameter": g.pd.to_string(), "record": g.rd.to_string()},
    })
}

/// Strings of a 212 General Note.
fn note_texts(e: &Entity) -> Vec<String> {
    let n = e
        .params
        .first()
        .and_then(|t| tok_int(t))
        .unwrap_or(0)
        .max(0) as usize;
    (0..n.min(64))
        .filter_map(|k| e.params.get(12 + 12 * k).map(|t| tok_str(t)))
        .collect()
}

// ---------------------------------------------------------------- query filter

#[derive(Default)]
struct Filter {
    types: Option<HashSet<i32>>,
    forms: Option<HashSet<i64>>,
    levels: Option<HashSet<i64>>,
    colors: Option<HashSet<i64>>,
    des: Option<HashSet<u32>>,
    de_range: Option<(u32, u32)>,
    label: Option<String>,
    roots_only: bool,
}

fn int_set<T: TryFrom<i64> + std::hash::Hash + Eq>(
    v: &Value,
    key: &str,
) -> Result<Option<HashSet<T>>, FmtError> {
    let Some(x) = v.get(key) else { return Ok(None) };
    if x.is_null() {
        return Ok(None);
    }
    let arr: Vec<Value> = match x {
        Value::Array(a) => a.clone(),
        o => vec![o.clone()],
    };
    let mut s = HashSet::new();
    for a in arr {
        let n = match &a {
            Value::Number(_) => a.as_i64(),
            Value::String(t) => t.trim().parse::<i64>().ok(),
            _ => None,
        }
        .ok_or_else(|| FmtError::Args(format!("{key}: expected integers, got {a}")))?;
        s.insert(T::try_from(n).map_err(|_| FmtError::Args(format!("{key}: {n} out of range")))?);
    }
    Ok(Some(s))
}

impl Filter {
    fn from_args(v: &Value) -> Result<Filter, FmtError> {
        let mut colors: Option<HashSet<i64>> = None;
        if let Some(c) = v.get("colors").filter(|c| !c.is_null()) {
            let arr = match c {
                Value::Array(a) => a.clone(),
                o => vec![o.clone()],
            };
            colors = Some(arr.iter().map(color_number).collect::<Result<_, _>>()?);
        }
        let de_range = match v.get("de_range") {
            Some(Value::Array(a)) if a.len() == 2 => {
                let lo = a[0]
                    .as_u64()
                    .ok_or_else(|| FmtError::Args("de_range: two integers".into()))?;
                let hi = a[1]
                    .as_u64()
                    .ok_or_else(|| FmtError::Args("de_range: two integers".into()))?;
                Some((lo as u32, hi as u32))
            }
            Some(Value::Null) | None => None,
            Some(_) => return Err(FmtError::Args("de_range: [first, last]".into())),
        };
        Ok(Filter {
            types: int_set(v, "types")?,
            forms: int_set(v, "forms")?,
            levels: int_set(v, "levels")?,
            colors,
            des: int_set(v, "des")?,
            de_range,
            label: v
                .get("label")
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_uppercase()),
            roots_only: v
                .get("roots_only")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn is_empty(&self) -> bool {
        self.types.is_none()
            && self.forms.is_none()
            && self.levels.is_none()
            && self.colors.is_none()
            && self.des.is_none()
            && self.de_range.is_none()
            && self.label.is_none()
            && !self.roots_only
    }

    fn matches(&self, e: &Entity, root: &HashSet<u32>) -> bool {
        self.types.as_ref().is_none_or(|s| s.contains(&e.etype))
            && self.forms.as_ref().is_none_or(|s| s.contains(&e.form))
            && self.levels.as_ref().is_none_or(|s| s.contains(&e.level))
            && self.colors.as_ref().is_none_or(|s| s.contains(&e.color))
            && self.des.as_ref().is_none_or(|s| s.contains(&e.de))
            && self.de_range.is_none_or(|(a, b)| e.de >= a && e.de <= b)
            && self
                .label
                .as_ref()
                .is_none_or(|l| e.label.to_ascii_uppercase().contains(l.as_str()))
            && (!self.roots_only || root.contains(&e.de))
    }
}

fn filter_schema() -> Value {
    json!({
        "types": {"type": "array", "items": {"type": "integer"}, "description": "IGES entity type numbers, e.g. [128,144] surfaces, [110,100,126] curves, [186] solids, [212] notes, [308,408] subfigures"},
        "forms": {"type": "array", "items": {"type": "integer"}, "description": "Form numbers"},
        "levels": {"type": "array", "items": {"type": "integer"}, "description": "Level numbers (DE field 5; negative = 406 multi-level property pointer)"},
        "colors": {"type": "array", "items": {"type": ["integer", "string"]}, "description": "Colour numbers 0-8 or names (black, red, green, blue, yellow, magenta, cyan, white); negative = 314 colour definition DE"},
        "des": {"type": "array", "items": {"type": "integer"}, "description": "Directory Entry sequence numbers (odd numbers: 1, 3, 5, ...)"},
        "de_range": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "[first, last] DE number range, inclusive"},
        "label": {"type": "string", "description": "Substring of the 8-char entity label (case-insensitive)"},
        "roots_only": {"type": "boolean", "description": "Only top-level entities (not referenced by a composite, trimmed surface, B-rep, subfigure, ...)"},
    })
}

fn opts_view(a: &Value) -> Result<(String, u32), FmtError> {
    let view = a
        .get("view")
        .and_then(Value::as_str)
        .unwrap_or("iso")
        .to_string();
    view::camera(&view)?;
    let width = a
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_WIDTH))
        .clamp(200, 8000) as u32;
    Ok((view, width))
}

fn title(g: &Iges, path: &Path, sc: &Scene, view: &str) -> String {
    let (_, units) = g.units();
    format!(
        "{} - {} view - units {} - {} surfaces, {} curves, {} points",
        file_name(path),
        view,
        if units.is_empty() { "?".into() } else { units },
        sc.surfaces.len(),
        sc.curves.len(),
        sc.points.len()
    )
}

/// Render `sc` to PNG: shaded meshes when it has surfaces (and `mode` allows), else the projected wireframe.
/// Returns (png path, "shaded" | "wireframe", optional svg path).
#[allow(clippy::too_many_arguments)]
fn render_scene(
    ctx: &Ctx,
    sc: &Scene,
    name: &str,
    view: &str,
    width: u32,
    mode: &str,
    frame: Option<(V3, V3)>,
    caption: &str,
) -> Result<(std::path::PathBuf, &'static str, Option<std::path::PathBuf>), FmtError> {
    let shaded = mode != "wireframe" && !sc.surfaces.is_empty();
    if shaded {
        let meshes = view::meshes(sc);
        let png = ctx.out_path(&format!("{name}-{view}"), "png");
        let fb = frame.map(|(a, b)| (a.map(|v| v as f32), b.map(|v| v as f32)));
        formats::mesh::render_png_framed(&meshes, &png, view, width, fb)?;
        return Ok((png, "shaded", None));
    }
    let svg = view::wire_svg(sc, view, width, frame, caption, true)?;
    let sp = ctx.out_path(&format!("{name}-{view}-wire"), "svg");
    std::fs::write(&sp, &svg)?;
    let png = ctx.out_path(&format!("{name}-{view}-wire"), "png");
    formats::render::svg_to_png(&svg, &png, width)?;
    Ok((png, "wireframe", Some(sp)))
}

fn full_scene(g: &Iges, ctx: &Ctx, only: Option<HashSet<u32>>) -> Result<Scene, FmtError> {
    Scene::build(
        g,
        ctx,
        &SceneOpts {
            surfaces: true,
            curves: true,
            cheap: false,
            only,
        },
    )
}

fn problems_json(sc: &Scene) -> Value {
    json!(
        sc.problems
            .iter()
            .take(20)
            .map(|(de, w)| json!({"de": de, "issue": w}))
            .collect::<Vec<_>>()
    )
}

fn scene_stats(sc: &Scene) -> Value {
    json!({
        "surfaces": sc.surfaces.len(),
        "triangles": sc.surfaces.iter().map(|s| s.4.len() / 3).sum::<usize>(),
        "curves": sc.curves.len(),
        "points": sc.points.len(),
        "subfigure_instances": sc.instances,
        "drawn_untrimmed": sc.untrimmed,
        "not_drawn_types": sc.skipped.iter().map(|(t, n)| json!({"type": t, "name": type_name(*t), "count": n})).collect::<Vec<_>>(),
        "problems": problems_json(sc),
        "problem_count": sc.problems.len(),
    })
}

fn only_from(g: &Iges, a: &Value) -> Result<Option<HashSet<u32>>, FmtError> {
    let f = Filter::from_args(a)?;
    if f.is_empty() {
        return Ok(None);
    }
    let rs: HashSet<u32> = roots(g).iter().map(|e| e.de).collect();
    Ok(Some(
        g.entities
            .iter()
            .filter(|e| f.matches(e, &rs))
            .map(|e| e.de)
            .collect(),
    ))
}

/// Content signature of an entity for DE-independent matching.
fn signature(e: &Entity) -> String {
    let mut s = format!("{}/{}:", e.etype, e.form);
    for t in &e.params {
        if let Some(v) = tok_real(t).filter(|_| !t.contains(['H', 'h'])) {
            let r = if v == 0.0 {
                0.0
            } else {
                let m = 10f64.powi(6 - v.abs().log10().ceil() as i32);
                (v * m).round() / m
            };
            s.push_str(&format!("{r},"));
        } else {
            s.push_str(t);
            s.push(',');
        }
    }
    s
}

fn params_equal(a: &Entity, b: &Entity) -> bool {
    a.params.len() == b.params.len()
        && a.params.iter().zip(&b.params).all(|(x, y)| {
            if x == y {
                return true;
            }
            match (tok_real(x), tok_real(y)) {
                (Some(p), Some(q)) => (p - q).abs() <= 1e-9 * (1.0 + p.abs().max(q.abs())),
                _ => tok_str(x) == tok_str(y),
            }
        })
}

/// Scale the coordinate-bearing parameters of `e` by `f`. Returns false when the type has coordinates we do not
/// know how to scale (reported to the caller), true otherwise.
fn scale_entity(e: &mut Entity, f: f64) -> bool {
    let n = e.params.len();
    let mut idx: Vec<usize> = Vec::new();
    let mut sq: Vec<usize> = Vec::new();
    let geti = |e: &Entity, i: usize| {
        e.params.get(i).and_then(|t| tok_int(t)).unwrap_or(0).max(0) as usize
    };
    match e.etype {
        100 => idx.extend(0..7),
        104 => {
            idx.extend([3, 4]);
            sq.push(5);
            idx.extend(6..11);
        }
        106 => {
            let ip = geti(e, 0);
            let cnt = geti(e, 1);
            match ip {
                1 => idx.extend(2..3 + 2 * cnt),
                2 => idx.extend(2..2 + 3 * cnt),
                3 => (0..cnt).for_each(|k| idx.extend(2 + 6 * k..5 + 6 * k)),
                _ => {}
            }
        }
        108 => idx.extend([3, 5, 6, 7, 8]),
        110 => idx.extend(0..6),
        112 => {
            let segs = geti(e, 3);
            idx.extend(5 + segs..5 + segs + 12 * (segs + 1));
        }
        116 => idx.extend(0..3),
        122 => idx.extend(1..4),
        124 => idx.extend([3, 7, 11]),
        126 => {
            let (k, m) = (geti(e, 0), geti(e, 1));
            let c = 6 + (k + m + 2) + (k + 1);
            idx.extend(c..c + 3 * (k + 1));
        }
        128 => {
            let (k1, k2, m1, m2) = (geti(e, 0), geti(e, 1), geti(e, 2), geti(e, 3));
            let d = 9 + (k1 + m1 + 2) + (k2 + m2 + 2) + (k1 + 1) * (k2 + 1);
            idx.extend(d..d + 3 * (k1 + 1) * (k2 + 1));
        }
        192 | 194 | 196 => idx.push(2),
        198 => idx.extend([2, 3]),
        212 => {
            let ns = geti(e, 0);
            for k in 0..ns {
                let b = 1 + 12 * k;
                idx.extend([b + 1, b + 2, b + 8, b + 9, b + 10]);
            }
        }
        408 => idx.extend(1..4),
        502 => idx.extend(1..1 + 3 * geti(e, 0)),
        0 | 102 | 118 | 120 | 123 | 141 | 142 | 143 | 144 | 186 | 302 | 304 | 306 | 308 | 310
        | 312 | 314 | 316 | 322 | 402 | 406 | 410 | 504 | 508 | 510 | 514 => {}
        _ => return false,
    }
    let mut apply = |i: usize, k: f64| {
        if i < n
            && let Some(v) = tok_real(&e.params[i])
        {
            e.params[i] = fmt_real(v * k);
        }
    };
    for i in idx {
        apply(i, f);
    }
    for i in sq {
        apply(i, f * f);
    }
    true
}

impl Format for IgesFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let first = head.split(|&b| b == b'\n').next().unwrap_or(&[]);
        let first = first.strip_suffix(b"\r").unwrap_or(first);
        if first.len() >= 80
            && first[72] == b'S'
            && first[73..80]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b' ')
        {
            let has_g = head
                .split(|&b| b == b'\n')
                .take(200)
                .any(|l| l.len() >= 73 && l[72] == b'G');
            return if has_g { 95 } else { 70 };
        }
        if first.len() >= 73 && first[72] == b'S' {
            return 50;
        }
        0
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "bounds": {"type": "boolean", "default": true, "description": "Compute the model bounding box (from curves, control nets and B-rep vertices; no tessellation)"},
                    "max_list": {"type": "integer", "default": 50, "description": "Cap on listed subfigures, solids and notes"},
                },
                "additionalProperties": false,
            }),
            Op::Query => {
                let mut p = filter_schema();
                p["include_params"] = json!({"type": "boolean", "default": false, "description": "Include decoded parameter data (numbers, strings) per row"});
                p["max_params"] = json!({"type": "integer", "default": 64, "description": "Cap on parameters per row when include_params"});
                p["csv"] = json!({"type": "boolean", "description": "Write the matched rows as CSV (always written when more than 50 rows match)"});
                json!({"type": "object", "properties": p, "additionalProperties": false,
                       "description": "Entities matching every given filter (all filters optional; none = every entity). Rows are capped at max_rows."})
            }
            Op::Render => {
                let mut p = filter_schema();
                p["view"] = json!({"type": "string", "default": "iso", "description": VIEWS});
                p["views"] = json!({"type": "array", "items": {"type": "string"}, "description": "Several views in one call (overrides view)"});
                p["width"] = json!({"type": "integer", "default": DEFAULT_WIDTH, "description": "PNG width in pixels"});
                p["mode"] = json!({"type": "string", "enum": ["auto", "shaded", "wireframe"], "default": "auto", "description": "auto: shaded surfaces (128/143/144/186/...) when present, else a wireframe of curves; wireframe: curves, points and surface outlines"});
                p["glb"] = json!({"type": "boolean", "default": true, "description": "Also write a GLB of the tessellated surfaces"});
                json!({"type": "object", "properties": p, "additionalProperties": false,
                       "description": "Tessellates NURBS (128), trimmed (144), bounded (143), ruled/revolved/tabulated surfaces and B-rep (186) faces; filters restrict to top-level entities that match."})
            }
            Op::Convert => json!({
                "type": "object",
                "properties": {
                    "view": {"type": "string", "default": "iso", "description": format!("svg only: projection ({VIEWS})")},
                    "width": {"type": "integer", "default": DEFAULT_WIDTH, "description": "svg only: width in px"},
                    "include_params": {"type": "boolean", "default": true, "description": "json only: include decoded parameter data"},
                },
                "additionalProperties": false,
                "description": "glb/stl: tessellated surfaces; obj: surfaces plus curves as polylines; json: global section and every entity; csv: entity table; svg: projected curves, points and surface outlines",
            }),
            Op::Diff => json!({
                "type": "object",
                "properties": {
                    "view": {"type": "string", "default": "iso", "description": VIEWS},
                    "width": {"type": "integer", "default": DEFAULT_WIDTH},
                    "images": {"type": "boolean", "default": true, "description": "Render before/after images on a shared extent"},
                    "max_list": {"type": "integer", "default": 100, "description": "Cap on listed added/removed/changed DEs"},
                },
                "additionalProperties": false,
                "description": "Compares Global fields, entity counts per type, entities by DE number (type, form, level, colour, transform, parameters) and by content signature (renumbering-proof).",
            }),
            Op::Edit => {
                let mut wh = filter_schema();
                wh.as_object_mut().map(|m| m.remove("roots_only"));
                json!({
                    "type": "object",
                    "properties": {
                        "units": {"type": ["string", "integer"], "description": "New units: IN, MM, FT, MI, M, KM, MIL, UM, CM, UIN or the IGES flag 1-11"},
                        "convert_geometry": {"type": "boolean", "default": true, "description": "With units: scale coordinates so physical sizes are preserved (false only relabels the units)"},
                        "scale": {"type": "number", "description": "Multiply all coordinates (points, curves, control points, vertices, transforms' translations, note sizes) by this factor"},
                        "model_scale": {"type": "number", "description": "Set the Global model-space scale (field 13)"},
                        "author": {"type": "string", "description": "Set the Global author (field 21)"},
                        "organization": {"type": "string", "description": "Set the Global organization (field 22)"},
                        "where": {"type": "object", "properties": wh, "description": "Which entities set_level/set_color apply to (default: all)"},
                        "set_level": {"type": "integer", "description": "New level number for the matched entities"},
                        "set_color": {"type": ["integer", "string"], "description": "New colour for the matched entities: 0-8, a name, or a negative 314 DE pointer"},
                        "out": {"type": "string", "description": "Output path (default <stem>.edited.<ext> next to the input)"},
                        "in_place": {"type": "boolean", "description": "Overwrite the input"},
                    },
                    "additionalProperties": false,
                    "description": "Rewrites all five fixed-width sections (P pointers and line counts recomputed) and re-parses the result to verify it.",
                })
            }
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let g = load(path)?;
        let max_list = a.get("max_list").and_then(Value::as_u64).unwrap_or(50) as usize;
        let mut truncated = false;
        let mut by_type: BTreeMap<i32, (usize, BTreeMap<i64, usize>)> = BTreeMap::new();
        let mut levels: BTreeMap<i64, usize> = BTreeMap::new();
        let mut colors: BTreeMap<i64, usize> = BTreeMap::new();
        let (mut blanked, mut dependent) = (0, 0);
        for e in &g.entities {
            let t = by_type.entry(e.etype).or_default();
            t.0 += 1;
            *t.1.entry(e.form).or_insert(0) += 1;
            *levels.entry(e.level).or_insert(0) += 1;
            *colors.entry(e.color).or_insert(0) += 1;
            blanked += usize::from(e.status[0] == 1);
            dependent += usize::from(e.status[1] != 0);
        }
        let mut types: Vec<Value> = by_type
            .iter()
            .map(|(t, (n, forms))| {
                let mut v = json!({"type": t, "name": type_name(*t), "count": n});
                if forms.len() > 1 || forms.keys().any(|f| *f != 0) {
                    v["forms"] = json!(
                        forms
                            .iter()
                            .map(|(f, c)| (f.to_string(), json!(c)))
                            .collect::<serde_json::Map<_, _>>()
                    );
                }
                v
            })
            .collect();
        types.sort_by(|x, y| y["count"].as_u64().cmp(&x["count"].as_u64()));
        let count = |f: &dyn Fn(i32) -> bool| g.entities.iter().filter(|e| f(e.etype)).count();
        let categories = json!({
            "points": count(&|t| t == 116),
            "curves": count(&|t| CURVE_TYPES.contains(&t)),
            "surfaces": count(&|t| matches!(t, 108 | 114 | 118 | 120 | 122 | 128 | 140 | 143 | 144 | 190..=198)),
            "solids_brep": count(&|t| t == 186),
            "csg_solids": count(&|t| (150..=184).contains(&t)),
            "brep_topology": count(&|t| matches!(t, 502 | 504 | 508 | 510 | 514)),
            "annotations": count(&|t| parse::is_annotation(t)),
            "dimensions": count(&|t| parse::is_dimension(t)),
            "transforms": count(&|t| t == 124),
            "colour_definitions": count(&|t| t == 314),
            "subfigure_definitions": count(&|t| t == 308),
            "subfigure_instances": count(&|t| matches!(t, 408 | 412 | 414)),
            "views_drawings": count(&|t| matches!(t, 404 | 410)),
            "properties_associativities": count(&|t| matches!(t, 402 | 406)),
        });
        let color_list: Vec<Value> = colors
            .iter()
            .map(|(c, n)| {
                let mut v = json!({"color": c, "name": color_name(*c), "count": n, "rgb": rgb_hex(color_rgb(&g, *c))});
                if *c < 0
                    && let Some(d) = g.get(*c)
                    && let Some(t) = d.params.get(3)
                {
                    v["name"] = json!(tok_str(t));
                }
                v
            })
            .collect();
        let rootset = roots(&g);
        // Subfigures.
        let mut instances: HashMap<i64, Vec<u32>> = HashMap::new();
        for e in g
            .entities
            .iter()
            .filter(|e| matches!(e.etype, 408 | 412 | 414))
        {
            if let Some(p) = e.params.first().and_then(|t| tok_int(t)) {
                instances.entry(p).or_default().push(e.de);
            }
        }
        let subs: Vec<Value> = g
            .entities
            .iter()
            .filter(|e| e.etype == 308)
            .take(max_list)
            .map(|e| {
                let members = child_ptrs(e);
                let mut mt: BTreeMap<i32, usize> = BTreeMap::new();
                for m in &members {
                    if let Some(me) = g.get(*m) {
                        *mt.entry(me.etype).or_insert(0) += 1;
                    }
                }
                json!({
                    "de": e.de,
                    "name": e.params.get(1).map(|t| tok_str(t)).unwrap_or_default(),
                    "depth": e.params.first().and_then(|t| tok_int(t)),
                    "members": members.len(),
                    "member_types": mt.iter().map(|(t, n)| json!({"type": t, "name": type_name(*t), "count": n})).collect::<Vec<_>>(),
                    "instances": instances.get(&(e.de as i64)).cloned().unwrap_or_default(),
                })
            })
            .collect();
        truncated |= g.entities.iter().filter(|e| e.etype == 308).count() > max_list;
        // B-rep solids.
        let solids: Vec<Value> = g
            .entities
            .iter()
            .filter(|e| e.etype == 186)
            .take(max_list)
            .map(|e| {
                let shells = geom::shell_ptrs(e);
                let faces: usize = shells.iter().filter_map(|s| g.get(*s)).map(|s| geom::face_ptrs(s).len()).sum();
                let mut stypes: BTreeMap<i32, usize> = BTreeMap::new();
                for s in shells.iter().filter_map(|s| g.get(*s)) {
                    for f in geom::face_ptrs(s).iter().filter_map(|f| g.get(*f)) {
                        if let Some(se) = f.params.first().and_then(|t| tok_int(t)).and_then(|p| g.get(p)) {
                            *stypes.entry(se.etype).or_insert(0) += 1;
                        }
                    }
                }
                json!({"de": e.de, "label": e.label, "shells": shells.len(), "voids": shells.len().saturating_sub(1), "faces": faces,
                       "face_surface_types": stypes.iter().map(|(t, n)| json!({"type": t, "name": type_name(*t), "count": n})).collect::<Vec<_>>()})
            })
            .collect();
        let notes: Vec<Value> = g
            .entities
            .iter()
            .filter(|e| e.etype == 212)
            .take(max_list)
            .map(|e| json!({"de": e.de, "text": note_texts(e)}))
            .collect();
        let bounds = if a.get("bounds").and_then(Value::as_bool).unwrap_or(true) {
            let sc = Scene::build(
                &g,
                ctx,
                &SceneOpts {
                    surfaces: true,
                    curves: true,
                    cheap: true,
                    only: None,
                },
            )?;
            sc.bounds().map(|(lo, hi)| {
                let mut b = round_bounds(lo, hi);
                b["source"] = json!("curves, points, surface control nets and B-rep vertices (control nets can overshoot slightly)");
                b
            })
        } else {
            None
        };
        let mut start = g.start.join("\n");
        truncated |= ctx.cap_text(&mut start);
        let (_, units) = g.units();
        let summary = json!({
            "format": "iges",
            "file": file_name(path),
            "size_bytes": std::fs::metadata(path)?.len(),
            "units": units,
            "global": global_json(&g),
            "start_section": start,
            "entity_count": g.entities.len(),
            "entity_types": types,
            "categories": categories,
            "top_level_entities": rootset.len(),
            "blanked": blanked,
            "dependent": dependent,
            "levels": levels.iter().map(|(l, n)| json!({"level": l, "count": n})).collect::<Vec<_>>(),
            "colors": color_list,
            "bounds": bounds,
            "solids": solids,
            "subfigures": subs,
            "notes": notes,
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let g = load(path)?;
        let f = Filter::from_args(a)?;
        let include = a
            .get("include_params")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_params = a.get("max_params").and_then(Value::as_u64).unwrap_or(64) as usize;
        let rs: HashSet<u32> = roots(&g).iter().map(|e| e.de).collect();
        let mut parents: HashMap<u32, Vec<u32>> = HashMap::new();
        for e in &g.entities {
            for c in child_ptrs(e) {
                if c > 0 {
                    parents.entry(c as u32).or_default().push(e.de);
                }
            }
        }
        let matched: Vec<&Entity> = g.entities.iter().filter(|e| f.matches(e, &rs)).collect();
        let mut rows = Vec::new();
        for e in matched.iter().take(ctx.max_rows) {
            let mut r = json!({
                "de": e.de, "type": e.etype, "name": type_name(e.etype), "form": e.form,
                "level": e.level, "color": e.color, "color_name": color_name(e.color), "transform": e.transform,
                "label": e.label, "subscript": e.subscript, "status": status_json(e), "top_level": rs.contains(&e.de),
                "param_count": e.params.len(),
                "parents": parents.get(&e.de).map(|p| p.iter().take(8).copied().collect::<Vec<_>>()).unwrap_or_default(),
            });
            if e.etype == 212 {
                r["text"] = json!(note_texts(e));
            }
            if include {
                r["params"] = json!(decode_params(e, max_params));
            }
            rows.push(r);
        }
        let truncated = matched.len() > rows.len();
        let mut outputs = Vec::new();
        if matched.len() > 50 || a.get("csv").and_then(Value::as_bool) == Some(true) {
            let headers: Vec<String> = [
                "de",
                "type",
                "name",
                "form",
                "level",
                "color",
                "transform",
                "label",
                "subscript",
                "status",
                "top_level",
                "param_count",
                "params",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            let body: Vec<Vec<String>> = matched
                .iter()
                .map(|e| {
                    vec![
                        e.de.to_string(),
                        e.etype.to_string(),
                        type_name(e.etype).into(),
                        e.form.to_string(),
                        e.level.to_string(),
                        e.color.to_string(),
                        e.transform.to_string(),
                        e.label.clone(),
                        e.subscript.to_string(),
                        e.status.iter().map(|d| format!("{d:02}")).collect(),
                        rs.contains(&e.de).to_string(),
                        e.params.len().to_string(),
                        if include {
                            e.params
                                .iter()
                                .take(max_params)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" ")
                        } else {
                            String::new()
                        },
                    ]
                })
                .collect();
            let p = ctx.out_path(&format!("{}-entities", stem(path)), "csv");
            formats::table::write_csv(&headers, &body, &p)?;
            outputs.push(Output::file(p));
        }
        Ok(OpResult {
            summary: json!({"matched": matched.len(), "returned": rows.len(), "rows": rows}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let g = load(path)?;
        let (view, width) = opts_view(a)?;
        let views: Vec<String> = match a.get("views").and_then(Value::as_array) {
            Some(v) if !v.is_empty() => v
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            _ => vec![view],
        };
        for v in &views {
            view::camera(v)?;
        }
        let mode = a.get("mode").and_then(Value::as_str).unwrap_or("auto");
        if !matches!(mode, "auto" | "shaded" | "wireframe") {
            return Err(FmtError::Args(format!(
                "mode {mode:?}: auto, shaded or wireframe"
            )));
        }
        let only = only_from(&g, a)?;
        let sc = full_scene(&g, ctx, only)?;
        if sc.surfaces.is_empty() && sc.curves.is_empty() && sc.points.is_empty() {
            return Err(FmtError::Unsupported(format!(
                "nothing drawable: no surfaces, curves or points among the selected top-level entities (not drawn: {})",
                sc.skipped
                    .iter()
                    .map(|(t, n)| format!("{n}×{t} {}", type_name(*t)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if mode == "shaded" && sc.surfaces.is_empty() {
            return Err(FmtError::Args("mode shaded: the file (or selection) has no tessellatable surfaces; use auto or wireframe".into()));
        }
        let name = stem(path);
        let mut outputs = Vec::new();
        let mut kind = "";
        for v in &views {
            let caption = title(&g, path, &sc, v);
            let (png, k, svg) = render_scene(ctx, &sc, &name, v, width, mode, None, &caption)?;
            kind = k;
            outputs.push(Output::file(png).with_role(v.clone()));
            if let Some(s) = svg {
                outputs.push(Output::file(s).with_role(v.clone()));
            }
        }
        if kind == "shaded" && a.get("glb").and_then(Value::as_bool).unwrap_or(true) {
            let glb = ctx.out_path(&name, "glb");
            formats::mesh::write_glb(&view::meshes(&sc), &glb)?;
            outputs.push(Output::file(glb));
        }
        let (_, units) = g.units();
        let summary = json!({
            "mode": kind,
            "views": views,
            "units": units,
            "bounds": sc.bounds().map(|(lo, hi)| round_bounds(lo, hi)),
            "drawn": scene_stats(&sc),
        });
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }

    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, a: &Value) -> Result<OpResult, FmtError> {
        let g = load(path)?;
        let to = to.trim().trim_start_matches('.').to_ascii_lowercase();
        let name = stem(path);
        match to.as_str() {
            "glb" | "stl" | "obj" => {
                let sc = full_scene(&g, ctx, None)?;
                if sc.surfaces.is_empty()
                    && (to != "obj" || (sc.curves.is_empty() && sc.points.is_empty()))
                {
                    return Err(FmtError::Unsupported(format!(
                        "{to} needs surfaces and this file has no tessellatable surfaces (types 128/143/144/186/118/120/122); use obj (keeps curves as polylines) or svg"
                    )));
                }
                let out = ctx.out_path(&name, &to);
                let tris: usize = sc.surfaces.iter().map(|s| s.4.len() / 3).sum();
                match to.as_str() {
                    "glb" => formats::mesh::write_glb(&view::meshes(&sc), &out)?,
                    "stl" => {
                        view::write_stl(&sc, &out)?;
                    }
                    _ => view::write_obj(&sc, &out)?,
                }
                let (_, units) = g.units();
                Ok(OpResult {
                    summary: json!({"to": to, "path": out, "units": units, "triangles": tris, "drawn": scene_stats(&sc),
                                    "note": if to == "glb" { "glTF is written Z-up rotated to Y-up; coordinates are in the file's units, not metres" } else { "coordinates are in the file's units" }}),
                    outputs: vec![Output::file(out)],
                    truncated: false,
                })
            }
            "json" => {
                let include = a
                    .get("include_params")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let ents: Vec<Value> = g
                    .entities
                    .iter()
                    .map(|e| {
                        let mut v = json!({"de": e.de, "type": e.etype, "name": type_name(e.etype), "form": e.form, "level": e.level,
                                           "color": e.color, "transform": e.transform, "label": e.label, "subscript": e.subscript,
                                           "status": e.status, "line_font": e.font, "line_weight": e.weight, "view": e.view, "structure": e.structure,
                                           "label_display": e.label_assoc});
                        if include {
                            v["params"] = json!(decode_params(e, usize::MAX));
                        }
                        v
                    })
                    .collect();
                let doc = json!({"start": g.start, "global": global_json(&g), "entities": ents});
                let out = ctx.out_path(&name, "json");
                std::fs::write(
                    &out,
                    serde_json::to_vec(&doc).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                Ok(OpResult {
                    summary: json!({"to": "json", "path": out, "entities": g.entities.len()}),
                    outputs: vec![Output::file(out)],
                    truncated: false,
                })
            }
            "csv" => {
                let rs: HashSet<u32> = roots(&g).iter().map(|e| e.de).collect();
                let headers: Vec<String> = [
                    "de",
                    "type",
                    "name",
                    "form",
                    "level",
                    "color",
                    "color_name",
                    "transform",
                    "label",
                    "subscript",
                    "status",
                    "top_level",
                    "line_font",
                    "line_weight",
                    "param_count",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                let rows: Vec<Vec<String>> = g
                    .entities
                    .iter()
                    .map(|e| {
                        vec![
                            e.de.to_string(),
                            e.etype.to_string(),
                            type_name(e.etype).into(),
                            e.form.to_string(),
                            e.level.to_string(),
                            e.color.to_string(),
                            color_name(e.color),
                            e.transform.to_string(),
                            e.label.clone(),
                            e.subscript.to_string(),
                            e.status.iter().map(|d| format!("{d:02}")).collect(),
                            rs.contains(&e.de).to_string(),
                            e.font.to_string(),
                            e.weight.to_string(),
                            e.params.len().to_string(),
                        ]
                    })
                    .collect();
                let out = ctx.out_path(&name, "csv");
                formats::table::write_csv(&headers, &rows, &out)?;
                Ok(OpResult {
                    summary: json!({"to": "csv", "path": out, "rows": rows.len(), "columns": headers}),
                    outputs: vec![Output::file(out)],
                    truncated: false,
                })
            }
            "svg" => {
                let (view, width) = opts_view(a)?;
                let sc = full_scene(&g, ctx, None)?;
                let svg =
                    view::wire_svg(&sc, &view, width, None, &title(&g, path, &sc, &view), true)?;
                let out = ctx.out_path(&format!("{name}-{view}"), "svg");
                std::fs::write(&out, svg)?;
                Ok(OpResult {
                    summary: json!({"to": "svg", "path": out, "view": view, "drawn": scene_stats(&sc)}),
                    outputs: vec![Output::file(out)],
                    truncated: false,
                })
            }
            o => Err(FmtError::Unsupported(format!(
                "convert to {o:?}: supported targets are {}",
                INFO.convert_to.join(", ")
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, pa: &Path, pb: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let (ga, gb) = (load(pa)?, load(pb)?);
        let max_list = a.get("max_list").and_then(Value::as_u64).unwrap_or(100) as usize;
        let mut truncated = false;
        // Global fields.
        let mut global = Vec::new();
        for n in 3..=26 {
            if n == 18 {
                continue; // exchange date changes on every export
            }
            let (x, y) = (ga.gfield(n), gb.gfield(n));
            let same = x == y
                || matches!((tok_real(x), tok_real(y)), (Some(p), Some(q)) if (p - q).abs() <= 1e-12 * (1.0 + p.abs()));
            if !same && tok_str(x) != tok_str(y) {
                global.push(json!({"field": n, "name": parse::GLOBAL_FIELDS[n - 1], "before": tok_str(x), "after": tok_str(y)}));
            }
        }
        // Counts.
        let mut ca: BTreeMap<i32, i64> = BTreeMap::new();
        let mut cb: BTreeMap<i32, i64> = BTreeMap::new();
        for e in &ga.entities {
            *ca.entry(e.etype).or_insert(0) += 1;
        }
        for e in &gb.entities {
            *cb.entry(e.etype).or_insert(0) += 1;
        }
        let mut counts = Vec::new();
        for t in ca
            .keys()
            .chain(cb.keys())
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
        {
            let (x, y) = (
                ca.get(&t).copied().unwrap_or(0),
                cb.get(&t).copied().unwrap_or(0),
            );
            if x != y {
                counts.push(json!({"type": t, "name": type_name(t), "before": x, "after": y, "delta": y - x}));
            }
        }
        // By DE.
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let (mut n_added, mut n_removed, mut n_changed) = (0usize, 0usize, 0usize);
        for e in &ga.entities {
            match gb.get(e.de as i64) {
                None => {
                    n_removed += 1;
                    if removed.len() < max_list {
                        removed
                            .push(json!({"de": e.de, "type": e.etype, "name": type_name(e.etype)}));
                    }
                }
                Some(f) => {
                    let mut what = Vec::new();
                    if e.etype != f.etype {
                        what.push(json!({"field": "type", "before": e.etype, "after": f.etype}));
                    }
                    for (k, x, y) in [
                        ("form", e.form, f.form),
                        ("level", e.level, f.level),
                        ("color", e.color, f.color),
                        ("transform", e.transform, f.transform),
                    ] {
                        if x != y {
                            what.push(json!({"field": k, "before": x, "after": y}));
                        }
                    }
                    if e.label != f.label {
                        what.push(json!({"field": "label", "before": e.label, "after": f.label}));
                    }
                    if e.status != f.status {
                        what.push(
                            json!({"field": "status", "before": e.status, "after": f.status}),
                        );
                    }
                    if e.etype == f.etype && !params_equal(e, f) {
                        let first = e
                            .params
                            .iter()
                            .zip(&f.params)
                            .position(|(x, y)| x != y && tok_real(x) != tok_real(y));
                        what.push(json!({"field": "params", "before_count": e.params.len(), "after_count": f.params.len(), "first_differing_index": first}));
                    }
                    if !what.is_empty() {
                        n_changed += 1;
                        if changed.len() < max_list {
                            changed.push(json!({"de": e.de, "type": e.etype, "name": type_name(e.etype), "changes": what}));
                        }
                    }
                }
            }
        }
        for f in &gb.entities {
            if ga.get(f.de as i64).is_none() {
                n_added += 1;
                if added.len() < max_list {
                    added.push(json!({"de": f.de, "type": f.etype, "name": type_name(f.etype)}));
                }
            }
        }
        truncated |=
            n_added > added.len() || n_removed > removed.len() || n_changed > changed.len();
        // By content.
        let mut sig: HashMap<String, i64> = HashMap::new();
        for e in &ga.entities {
            *sig.entry(signature(e)).or_insert(0) += 1;
        }
        let mut same_content = 0usize;
        for f in &gb.entities {
            if let Some(n) = sig.get_mut(&signature(f))
                && *n > 0
            {
                *n -= 1;
                same_content += 1;
            }
        }
        let mut outputs = Vec::new();
        let mut img = Value::Null;
        if a.get("images").and_then(Value::as_bool).unwrap_or(true) {
            let (view, width) = opts_view(a)?;
            let sa = full_scene(&ga, ctx, None)?;
            let sb = full_scene(&gb, ctx, None)?;
            let frame = match (sa.bounds(), sb.bounds()) {
                (Some((l1, h1)), Some((l2, h2))) => Some((
                    [l1[0].min(l2[0]), l1[1].min(l2[1]), l1[2].min(l2[2])],
                    [h1[0].max(h2[0]), h1[1].max(h2[1]), h1[2].max(h2[2])],
                )),
                (x, y) => x.or(y),
            };
            if frame.is_some() {
                let mode = if !sa.surfaces.is_empty() && !sb.surfaces.is_empty() {
                    "auto"
                } else {
                    "wireframe"
                };
                let (p1, k, _) = render_scene(
                    ctx,
                    &sa,
                    &format!("{}-before", stem(pa)),
                    &view,
                    width,
                    mode,
                    frame,
                    &format!("BEFORE {}", title(&ga, pa, &sa, &view)),
                )?;
                let (p2, _, _) = render_scene(
                    ctx,
                    &sb,
                    &format!("{}-after", stem(pb)),
                    &view,
                    width,
                    mode,
                    frame,
                    &format!("AFTER {}", title(&gb, pb, &sb, &view)),
                )?;
                outputs.push(Output::file(p1).with_role("before"));
                outputs.push(Output::file(p2).with_role("after"));
                img = json!({"mode": k, "view": view, "shared_bounds": frame.map(|(l, h)| round_bounds(l, h))});
            }
        }
        let identical = global.is_empty()
            && counts.is_empty()
            && n_added == 0
            && n_removed == 0
            && n_changed == 0;
        let summary = json!({
            "identical": identical,
            "entities": {"before": ga.entities.len(), "after": gb.entities.len()},
            "global_changes": global,
            "type_count_changes": counts,
            "by_de": {"added": n_added, "removed": n_removed, "changed": n_changed,
                      "added_list": added, "removed_list": removed, "changed_list": changed},
            "by_content": {"unchanged": same_content, "before_only": ga.entities.len() - same_content, "after_only": gb.entities.len() - same_content,
                           "note": "content matching ignores DE numbers, so renumbered but identical entities count as unchanged"},
            "images": img,
        });
        Ok(OpResult {
            summary,
            outputs,
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let mut g = load(path)?;
        let before = g.clone();
        let mut changes = Vec::new();
        let mut factor = 1.0;
        if let Some(u) = a.get("units").filter(|u| !u.is_null()) {
            let flag = match u {
                Value::Number(n) => n.as_i64().filter(|f| unit_info(*f).is_some()),
                Value::String(s) => unit_flag(s),
                _ => None,
            }
            .ok_or_else(|| FmtError::Args(format!("units {u}: use IN, MM, FT, MI, M, KM, MIL, UM, CM, UIN or a flag 1-11 (except 3)")))?;
            let (old_flag, old_name) = g.units();
            let (new_name, new_m) = unit_info(flag).expect("checked");
            if a.get("convert_geometry")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                let old_m = unit_info(old_flag).map(|u| u.1).or_else(|| unit_flag(&old_name).and_then(unit_info).map(|u| u.1)).ok_or_else(|| {
                    FmtError::Args(format!("current units {old_name:?} (flag {old_flag}) are not convertible; pass convert_geometry: false to relabel"))
                })?;
                factor *= old_m / new_m;
            }
            g.set_gfield(14, flag.to_string());
            g.set_gfield(15, hollerith(new_name));
            changes.push(json!({"units": {"before": old_name, "after": new_name}}));
        }
        if let Some(s) = a.get("scale").filter(|s| !s.is_null()) {
            let s = s
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(|| FmtError::Args("scale: a positive number".into()))?;
            factor *= s;
        }
        let mut not_scaled: BTreeMap<i32, usize> = BTreeMap::new();
        if (factor - 1.0).abs() > 1e-15 {
            for e in &mut g.entities {
                if !scale_entity(e, factor) {
                    *not_scaled.entry(e.etype).or_insert(0) += 1;
                }
            }
            for n in [17, 19, 20] {
                if let Some(v) = g.greal(n) {
                    g.set_gfield(n, fmt_real(v * factor));
                }
            }
            changes.push(json!({"geometry_scaled_by": factor}));
        }
        if let Some(ms) = a.get("model_scale").filter(|s| !s.is_null()) {
            let ms = ms
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(|| FmtError::Args("model_scale: a positive number".into()))?;
            changes.push(json!({"model_scale": {"before": g.model_scale(), "after": ms}}));
            g.set_gfield(13, fmt_real(ms));
        }
        for (key, n) in [("author", 21), ("organization", 22)] {
            if let Some(s) = a.get(key).and_then(Value::as_str) {
                changes.push(json!({key: {"before": g.gstr(n), "after": s}}));
                g.set_gfield(n, hollerith(s));
            }
        }
        let set_level = a
            .get("set_level")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| FmtError::Args("set_level: an integer".into()))
            })
            .transpose()?;
        let set_color = a
            .get("set_color")
            .filter(|v| !v.is_null())
            .map(color_number)
            .transpose()?;
        if let Some(c) = set_color
            && c < 0
            && before.get(c).is_none_or(|d| d.etype != 314)
        {
            return Err(FmtError::Args(format!(
                "set_color {c}: DE {} is not a 314 colour definition",
                -c
            )));
        }
        if set_level.is_some() || set_color.is_some() {
            let f = Filter::from_args(a.get("where").unwrap_or(&Value::Null))?;
            let rs: HashSet<u32> = HashSet::new();
            let mut n = 0;
            let mut des = Vec::new();
            for e in &mut g.entities {
                if !f.matches(e, &rs) {
                    continue;
                }
                let mut hit = false;
                if let Some(l) = set_level
                    && e.level != l
                {
                    e.level = l;
                    hit = true;
                }
                if let Some(c) = set_color
                    && e.color != c
                {
                    e.color = c;
                    hit = true;
                }
                if hit {
                    n += 1;
                    if des.len() < 100 {
                        des.push(e.de);
                    }
                }
            }
            changes.push(json!({"entities_changed": n, "set_level": set_level, "set_color": set_color, "des": des}));
        }
        if changes.is_empty() {
            return Err(FmtError::Args("nothing to change: give units, scale, model_scale, author, organization, set_level or set_color".into()));
        }
        let text = g.write();
        // Verify by re-parsing before writing anything.
        let re = Iges::parse(text.as_bytes())
            .map_err(|e| FmtError::Other(format!("re-parse of the edited file failed: {e}")))?;
        if re.entities.len() != g.entities.len()
            || re
                .entities
                .iter()
                .zip(&g.entities)
                .any(|(x, y)| x.etype != y.etype || x.params.len() != y.params.len())
        {
            return Err(FmtError::Other(
                "edited file did not re-parse to the same entities; nothing written".into(),
            ));
        }
        let out = formats::edit_target(path, a);
        std::fs::write(&out, &text)?;
        let (_, units) = re.units();
        let summary = json!({
            "path": out,
            "changes": changes,
            "not_scaled_types": not_scaled.iter().map(|(t, n)| json!({"type": t, "name": type_name(*t), "count": n})).collect::<Vec<_>>(),
            "verified": {"entities": re.entities.len(), "units": units, "model_scale": re.model_scale(), "lines": text.lines().count()},
        });
        Ok(OpResult {
            summary,
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
