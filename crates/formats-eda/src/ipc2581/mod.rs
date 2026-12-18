//! IPC-2581 rev B/C: inspect (header, layers, stackup, counts), query (components, nets, layers, packages, BOM,
//! stackup), render (fab-coloured board layers with component outlines and reference designators), convert (BOM,
//! pick-and-place, netlist CSV, JSON, SVG/PNG) and diff (components moved/added/removed, net changes).

mod model;

use crate::{
    arg_bool, arg_list, arg_str, arg_width, esc, f, file_stem, rows_json, write_csv, write_json,
    write_svg_png,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use model::{Bbox, Board, Component, Geom, Pt, Shape, ShapeKind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::Path;

/// IPC-2581 format.
pub struct Ipc2581Format;

static INFO: FormatInfo = FormatInfo {
    id: "ipc2581",
    name: "IPC-2581 (DPMX) PCB assembly and fabrication data",
    family: "electronics",
    extensions: &["xml", "cvg", "ipc2581"],
    used_for: "PCB design hand-off: layers, stackup, components, BOM, nets; board images in fab colours; BOM / pick-and-place / netlist export; revision diff",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["bom", "pnp", "netlist", "csv", "json", "svg", "png"],
};

const MAX_BYTES: u64 = 512 << 20;

fn load(path: &Path, ctx: &Ctx) -> Result<Board, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; IPC-2581 files over 512 MiB are not loaded"
        )));
    }
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    model::parse(&text, ctx)
}

fn r6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// Fab colour key of a layer (KiCad palette).
fn layer_key(b: &Board, name: &str) -> (&'static str, &'static str) {
    let Some(l) = b.layer(name) else {
        return ("other", "#A0A0A0");
    };
    let side = b.side_of(l);
    let fun = l.function.to_ascii_uppercase();
    let inner_idx = b
        .layers
        .iter()
        .filter(|x| is_copper(&x.function) && b.side_of(x) == "INTERNAL")
        .position(|x| x.name == l.name)
        .unwrap_or(0);
    const INNER: [&str; 6] = [
        "#7FC87F", "#CE7D2C", "#4FCBCB", "#DB628B", "#7B76C6", "#CCBD5C",
    ];
    if is_copper(&fun) {
        return match side {
            "TOP" => ("copper_top", "#C83434"),
            "BOTTOM" => ("copper_bottom", "#4D7FC4"),
            _ => ("copper_inner", INNER[inner_idx % INNER.len()]),
        };
    }
    match (fun.as_str(), side) {
        ("SOLDERMASK", "BOTTOM") => ("mask_bottom", "#02FFEE"),
        ("SOLDERMASK", _) => ("mask_top", "#D864FF"),
        ("SILKSCREEN" | "LEGEND", "BOTTOM") => ("silk_bottom", "#E8B2A7"),
        ("SILKSCREEN" | "LEGEND", _) => ("silk_top", "#F2EDA1"),
        ("SOLDERPASTE" | "PASTEMASK", "BOTTOM") => ("paste_bottom", "#00C2C2"),
        ("SOLDERPASTE" | "PASTEMASK", _) => ("paste_top", "#B5A69A"),
        ("DRILL" | "ROUT" | "V_CUT" | "SCORE", _) => ("drill", "#E8E8E8"),
        ("BOARD_OUTLINE" | "BOARDFAB" | "PROFILE", _) => ("outline", "#D0D2CD"),
        (
            "ASSEMBLY" | "COMPONENT_TOP" | "COMPONENT_BOTTOM" | "DOCUMENT" | "GRAPHIC"
            | "COURTYARD",
            "BOTTOM",
        ) => ("fab_bottom", "#585D84"),
        (
            "ASSEMBLY" | "COMPONENT_TOP" | "COMPONENT_BOTTOM" | "DOCUMENT" | "GRAPHIC"
            | "COURTYARD",
            _,
        ) => ("fab_top", "#AFAFAF"),
        _ => ("other", "#A0A0A0"),
    }
}

fn is_copper(fun: &str) -> bool {
    matches!(
        fun.to_ascii_uppercase().as_str(),
        "CONDUCTOR"
            | "SIGNAL"
            | "PLANE"
            | "MIXED"
            | "CONDFILM"
            | "CONDFOIL"
            | "POWER_GROUND"
            | "COATINGCOND"
            | "EMBEDDED_COMPONENT"
    ) && !fun.eq_ignore_ascii_case("COATINGCOND")
}

fn feature_counts(b: &Board, layer: &str) -> Value {
    match b.features.iter().find(|f| f.layer == layer) {
        Some(lf) => {
            json!({"shapes": lf.shapes.len(), "pads": lf.pads, "vias": lf.vias, "traces": lf.traces, "areas": lf.areas, "holes": lf.holes,
                           "nets": lf.shapes.iter().filter_map(|s| s.net.as_deref()).collect::<HashSet<_>>().len()})
        }
        None => Value::Null,
    }
}

fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let b = load(path, ctx)?;
    let mut truncated = false;
    let bounds = b.bounds().map(|(lo, hi)| json!({"min": [r6(lo.0), r6(lo.1)], "max": [r6(hi.0), r6(hi.1)], "width": r6(hi.0 - lo.0), "height": r6(hi.1 - lo.1)}));
    let layers: Vec<Value> = b
        .layers
        .iter()
        .map(|l| json!({"name": l.name, "function": l.function, "side": l.side, "polarity": l.polarity, "features": feature_counts(&b, &l.name)}))
        .collect();
    let stackup: Vec<Value> = b
        .stackup
        .iter()
        .map(|s| json!({"seq": s.sequence, "layer": s.layer, "thickness": s.thickness, "material": s.material, "dk": s.dielectric_constant,
                        "function": b.layer(&s.layer).map(|l| l.function.clone())}))
        .collect();
    let top = b
        .components
        .iter()
        .filter(|c| b.comp_side(c) == "TOP")
        .count();
    let mut mounts: BTreeMap<String, usize> = BTreeMap::new();
    for c in &b.components {
        *mounts
            .entry(if c.mount.is_empty() {
                "UNSPECIFIED".into()
            } else {
                c.mount.clone()
            })
            .or_default() += 1;
    }
    let comps: Vec<Value> = b
        .components
        .iter()
        .take(ctx.max_rows.min(80))
        .map(|c| json!({"refdes": c.refdes, "package": c.package, "part": c.part, "value": c.value, "side": b.comp_side(c), "x": r6(c.at.0), "y": r6(c.at.1), "rotation": c.rotation}))
        .collect();
    truncated |= b.components.len() > comps.len();
    let mut nets_by_pins: Vec<&model::LNet> = b.nets.iter().collect();
    nets_by_pins.sort_by(|a, c| c.pins.len().cmp(&a.pins.len()).then(a.name.cmp(&c.name)));
    let top_nets: Vec<Value> = nets_by_pins
        .iter()
        .take(25)
        .map(|n| json!({"net": n.name, "pins": n.pins.len()}))
        .collect();
    let packages: Vec<Value> = b
        .packages
        .iter()
        .take(ctx.max_rows.min(100))
        .map(|p| {
            json!({"name": p.name, "type": p.ptype, "pins": p.pins.len(), "height": p.height,
                        "used_by": b.components.iter().filter(|c| c.package == p.name).count()})
        })
        .collect();
    let summary = json!({
        "format": "ipc2581",
        "revision": b.revision,
        "function_mode": b.function_mode,
        "units": b.units,
        "software": b.software,
        "history": b.history.as_ref().map(|(o, l)| json!({"origination": o, "last_change": l})),
        "owner": b.owner,
        "step": b.step,
        "steps": b.steps,
        "board_bounds": bounds,
        "counts": {
            "layers": b.layers.len(),
            "copper_layers": b.layers.iter().filter(|l| is_copper(&l.function)).count(),
            "packages": b.packages.len(),
            "components": b.components.len(),
            "components_top": top,
            "components_bottom": b.components.len() - top,
            "bom_items": b.bom.len(),
            "logical_nets": b.nets.len(),
            "phy_nets": b.phy_nets,
            "padstack_defs": b.padstack_defs,
            "holes": b.drill_sizes.iter().map(|d| d.1).sum::<usize>(),
            "vias": b.features.iter().map(|f| f.vias).max().unwrap_or(0),
        },
        "mount_types": mounts,
        "drill_sizes": b.drill_sizes.iter().map(|(d, n)| json!({"diameter": d, "count": n})).collect::<Vec<_>>(),
        "stackup": {"name": b.stackup_name, "thickness": b.stackup_thickness, "layers": stackup},
        "layers": layers,
        "packages": packages,
        "components_preview": comps,
        "largest_nets": top_nets,
        "warnings": b.warnings,
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

/// `*`/`?` wildcard match, case-insensitive.
fn glob(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.to_ascii_uppercase().chars().collect();
    let t: Vec<char> = s.to_ascii_uppercase().chars().collect();
    let (mut i, mut j, mut star, mut mark) = (0usize, 0usize, None, 0usize);
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(si) = star {
            i = si + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == '*' {
        i += 1;
    }
    i == p.len()
}

fn comp_rows(b: &Board, comps: &[&Component]) -> Vec<Vec<String>> {
    comps
        .iter()
        .map(|c| {
            vec![
                c.refdes.clone(),
                format!("{}", r6(c.at.0)),
                format!("{}", r6(c.at.1)),
                format!("{}", c.rotation),
                b.comp_side(c).to_string(),
                c.package.clone(),
                c.part.clone(),
                c.value.clone().unwrap_or_default(),
                c.mount.clone(),
            ]
        })
        .collect()
}

const PNP_HEADERS: [&str; 9] = [
    "refdes",
    "x",
    "y",
    "rotation",
    "side",
    "package",
    "part",
    "value",
    "mount_type",
];

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let b = load(path, ctx)?;
    let what = arg_str(args, "what").unwrap_or(if args.get("net").is_some() {
        "nets"
    } else {
        "components"
    });
    let mut summary = serde_json::Map::new();
    summary.insert("units".into(), json!(b.units));
    let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match what {
        "components" => {
            let refdes = arg_str(args, "refdes");
            let package = arg_str(args, "package");
            let part = arg_str(args, "part");
            let side = arg_str(args, "side").map(str::to_ascii_uppercase);
            let bbox: Option<Vec<f64>> = args
                .get("bbox")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_f64).collect());
            if bbox.as_ref().is_some_and(|v| v.len() != 4) {
                return Err(FmtError::Args("`bbox` is [x0, y0, x1, y1]".into()));
            }
            let net_comps: Option<HashSet<String>> = arg_str(args, "net").map(|n| {
                b.nets
                    .iter()
                    .filter(|x| glob(n, &x.name))
                    .flat_map(|x| x.pins.iter().map(|p| p.0.clone()))
                    .collect()
            });
            let comps: Vec<&Component> = b
                .components
                .iter()
                .filter(|c| refdes.is_none_or(|p| glob(p, &c.refdes)))
                .filter(|c| package.is_none_or(|p| glob(p, &c.package)))
                .filter(|c| part.is_none_or(|p| glob(p, &c.part)))
                .filter(|c| side.as_deref().is_none_or(|s| b.comp_side(c) == s))
                .filter(|c| {
                    bbox.as_ref().is_none_or(|v| {
                        c.at.0 >= v[0].min(v[2])
                            && c.at.0 <= v[0].max(v[2])
                            && c.at.1 >= v[1].min(v[3])
                            && c.at.1 <= v[1].max(v[3])
                    })
                })
                .filter(|c| net_comps.as_ref().is_none_or(|s| s.contains(&c.refdes)))
                .collect();
            if comps.len() == 1 {
                let c = comps[0];
                let nets: Vec<Value> = b
                    .nets
                    .iter()
                    .flat_map(|n| {
                        n.pins
                            .iter()
                            .filter(|p| p.0 == c.refdes)
                            .map(move |p| json!({"pin": p.1, "net": n.name}))
                    })
                    .collect();
                summary.insert("pins".into(), json!(nets));
            }
            (PNP_HEADERS.to_vec(), comp_rows(&b, &comps))
        }
        "nets" => {
            let pat = arg_str(args, "net").unwrap_or("*");
            let refdes = arg_str(args, "refdes");
            let mut rows = vec![];
            let mut nets = 0;
            for n in b.nets.iter().filter(|n| glob(pat, &n.name)) {
                let pins: Vec<&(String, String)> = n
                    .pins
                    .iter()
                    .filter(|p| refdes.is_none_or(|r| glob(r, &p.0)))
                    .collect();
                if refdes.is_some() && pins.is_empty() {
                    continue;
                }
                nets += 1;
                for p in pins {
                    rows.push(vec![
                        n.name.clone(),
                        p.0.clone(),
                        p.1.clone(),
                        n.pins.len().to_string(),
                    ]);
                }
            }
            if let Some(n) = arg_str(args, "net").filter(|n| !n.contains(['*', '?'])) {
                // Copper features of this net per layer.
                let per_layer: Vec<Value> = b
                    .features
                    .iter()
                    .filter_map(|lf| {
                        let k = lf
                            .shapes
                            .iter()
                            .filter(|s| s.net.as_deref() == Some(n))
                            .count();
                        (k > 0).then(|| json!({"layer": lf.layer, "shapes": k}))
                    })
                    .collect();
                summary.insert("features_by_layer".into(), json!(per_layer));
            }
            summary.insert("nets_matched".into(), json!(nets));
            (vec!["net", "refdes", "pin", "net_pin_count"], rows)
        }
        "layers" => (
            vec![
                "name", "function", "side", "polarity", "shapes", "pads", "vias", "traces",
                "areas", "holes",
            ],
            b.layers
                .iter()
                .map(|l| {
                    let lf = b.features.iter().find(|f| f.layer == l.name);
                    let g = |k: fn(&model::LayerFeat) -> usize| lf.map(k).unwrap_or(0).to_string();
                    vec![
                        l.name.clone(),
                        l.function.clone(),
                        l.side.clone(),
                        l.polarity.clone(),
                        g(|f| f.shapes.len()),
                        g(|f| f.pads),
                        g(|f| f.vias),
                        g(|f| f.traces),
                        g(|f| f.areas),
                        g(|f| f.holes),
                    ]
                })
                .collect(),
        ),
        "packages" => {
            let pat = arg_str(args, "package").unwrap_or("*");
            (
                vec!["name", "type", "pins", "height", "used_by"],
                b.packages
                    .iter()
                    .filter(|p| glob(pat, &p.name))
                    .map(|p| {
                        vec![
                            p.name.clone(),
                            p.ptype.clone(),
                            p.pins.len().to_string(),
                            p.height.map(|h| h.to_string()).unwrap_or_default(),
                            b.components
                                .iter()
                                .filter(|c| c.package == p.name)
                                .count()
                                .to_string(),
                        ]
                    })
                    .collect(),
            )
        }
        "bom" => (BOM_HEADERS.to_vec(), bom_rows(&b)),
        "stackup" => (
            vec![
                "sequence",
                "layer",
                "function",
                "thickness",
                "material",
                "dielectric_constant",
            ],
            b.stackup
                .iter()
                .map(|s| {
                    vec![
                        s.sequence.map(|x| x.to_string()).unwrap_or_default(),
                        s.layer.clone(),
                        b.layer(&s.layer)
                            .map(|l| l.function.clone())
                            .unwrap_or_default(),
                        s.thickness.map(|x| x.to_string()).unwrap_or_default(),
                        s.material.clone().unwrap_or_default(),
                        s.dielectric_constant
                            .map(|x| x.to_string())
                            .unwrap_or_default(),
                    ]
                })
                .collect(),
        ),
        w => {
            return Err(FmtError::Args(format!(
                "what {w:?}: use components, nets, layers, packages, bom or stackup"
            )));
        }
    };
    let (rj, truncated) = rows_json(ctx, &headers, &rows);
    summary.insert("what".into(), json!(what));
    summary.insert("count".into(), json!(rows.len()));
    summary.insert("rows".into(), rj);
    let mut outputs = vec![];
    if rows.len() > 50 {
        outputs.push(write_csv(
            ctx,
            &format!("{}-{what}", file_stem(path)),
            &headers,
            &rows,
        )?);
    }
    Ok(OpResult {
        summary: Value::Object(summary),
        outputs,
        truncated,
    })
}

const BOM_HEADERS: [&str; 8] = [
    "item",
    "oem_design_number",
    "quantity",
    "refdes",
    "package",
    "category",
    "description",
    "populate",
];

fn bom_rows(b: &Board) -> Vec<Vec<String>> {
    if !b.bom.is_empty() {
        return b
            .bom
            .iter()
            .enumerate()
            .map(|(i, it)| {
                let pk: BTreeSet<&str> = it.refs.iter().map(|r| r.package.as_str()).collect();
                vec![
                    (i + 1).to_string(),
                    it.oem.clone(),
                    it.quantity
                        .map(|q| q.to_string())
                        .unwrap_or_else(|| it.refs.len().to_string()),
                    it.refs
                        .iter()
                        .map(|r| r.refdes.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    pk.into_iter().collect::<Vec<_>>().join(" "),
                    it.category.clone(),
                    it.chars
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                    if it.refs.iter().all(|r| r.populate) {
                        "true".into()
                    } else {
                        "partial".into()
                    },
                ]
            })
            .collect();
    }
    // No <Bom>: group placed components by part + package.
    let mut groups: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    for c in &b.components {
        groups
            .entry((
                c.part.clone(),
                c.package.clone(),
                c.value.clone().unwrap_or_default(),
            ))
            .or_default()
            .push(c.refdes.clone());
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(i, ((part, pkg, val), refs))| {
            vec![
                (i + 1).to_string(),
                part,
                refs.len().to_string(),
                refs.join(" "),
                pkg,
                String::new(),
                if val.is_empty() {
                    String::new()
                } else {
                    format!("VALUE={val}")
                },
                "true".into(),
            ]
        })
        .collect()
}

/// Render options.
struct RenderOpts {
    layers: Vec<String>,
    components: bool,
    labels: bool,
    highlight_net: Option<String>,
    highlight_refdes: HashSet<String>,
    width: u32,
    bounds: Option<(Pt, Pt)>,
    title: String,
}

/// Default layers for a side: outline, opposite copper (dim), this copper, silk, drills.
fn default_layers(b: &Board, side: &str) -> Vec<String> {
    let mut out = vec![];
    let opp = if side == "BOTTOM" { "TOP" } else { "BOTTOM" };
    let want = |l: &model::Layer, s: &str, cat: &str| {
        b.side_of(l) == s && layer_key(b, &l.name).0.starts_with(cat)
    };
    if side == "ALL" {
        for l in &b.layers {
            let k = layer_key(b, &l.name).0;
            if k.starts_with("copper") || k.starts_with("silk") || k == "drill" || k == "outline" {
                out.push(l.name.clone());
            }
        }
        return out;
    }
    for l in &b.layers {
        if want(l, opp, "copper") {
            out.push(l.name.clone());
        }
    }
    for l in &b.layers {
        if want(l, side, "copper") {
            out.push(l.name.clone());
        }
    }
    for l in &b.layers {
        if want(l, side, "silk") {
            out.push(l.name.clone());
        }
    }
    for l in &b.layers {
        let k = layer_key(b, &l.name).0;
        if k == "drill" || k == "outline" {
            out.push(l.name.clone());
        }
    }
    out
}

fn path_d(pts: &[Pt], closed: bool, d: &mut String) {
    for (i, p) in pts.iter().enumerate() {
        let _ = write!(
            d,
            "{}{} {}",
            if i == 0 { "M" } else { "L" },
            f(p.0),
            f(-p.1)
        );
    }
    if closed {
        d.push('Z');
    }
}

fn shape_svg(s: &Shape, color: &str, opacity: f64, out: &mut String) {
    let op = if opacity < 1.0 {
        format!(r#" opacity="{opacity}""#)
    } else {
        String::new()
    };
    match &s.g {
        Geom::Circle { c, r } => {
            if s.fill {
                let _ = write!(
                    out,
                    r#"<circle cx="{}" cy="{}" r="{}" fill="{color}"{op}/>"#,
                    f(c.0),
                    f(-c.1),
                    f(*r)
                );
            } else {
                let _ = write!(
                    out,
                    r#"<circle cx="{}" cy="{}" r="{}" fill="none" stroke="{color}" stroke-width="{}"{op}/>"#,
                    f(c.0),
                    f(-c.1),
                    f(*r),
                    f(s.width.max(0.0))
                );
            }
        }
        Geom::Path { pts, closed } => {
            if pts.is_empty() {
                return;
            }
            let mut d = String::new();
            path_d(pts, *closed, &mut d);
            if *closed && s.fill {
                let sw = if s.width > 0.0 {
                    format!(
                        r#" stroke="{color}" stroke-width="{}" stroke-linejoin="round""#,
                        f(s.width)
                    )
                } else {
                    String::new()
                };
                let _ = write!(out, r#"<path d="{d}" fill="{color}"{sw}{op}/>"#);
            } else {
                let w = if s.width > 0.0 { s.width } else { 0.0 };
                let _ = write!(
                    out,
                    r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round" vector-effect="{}"{op}/>"#,
                    f(w),
                    if w == 0.0 {
                        "non-scaling-stroke"
                    } else {
                        "none"
                    }
                );
            }
        }
        Geom::Area { rings } => {
            let mut d = String::new();
            for r in rings {
                path_d(r, true, &mut d);
            }
            let _ = write!(
                out,
                r#"<path d="{d}" fill="{color}" fill-rule="evenodd"{op}/>"#
            );
        }
    }
}

fn render_svg(b: &Board, o: &RenderOpts, ctx: &Ctx) -> Result<String, FmtError> {
    let bounds = o.bounds.or_else(|| {
        // Profile plus everything drawn (text and tabs can sit just outside the profile).
        let (lo, hi) = b.bounds()?;
        let mut bx = Bbox { lo, hi };
        for lf in b.features.iter().filter(|lf| o.layers.contains(&lf.layer)) {
            lf.shapes.iter().for_each(|s| bx.shape(s));
        }
        Some((bx.lo, bx.hi))
    });
    let (lo, hi) = bounds.ok_or_else(|| {
        FmtError::Unsupported(
            "no board geometry (profile, layer features or components) to draw".into(),
        )
    })?;
    let (w, h) = ((hi.0 - lo.0).max(1e-6), (hi.1 - lo.1).max(1e-6));
    let pad = w.max(h) * 0.04;
    let header = w.max(h) * 0.07;
    let (vx, vy, vw, vh) = (
        lo.0 - pad,
        -hi.1 - pad - header,
        w + 2.0 * pad,
        h + 2.0 * pad + header,
    );
    let px_per_unit = f64::from(o.width) / vw;
    let hair = 1.0 / px_per_unit; // one pixel in board units
    let mut s = String::new();
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{} {} {} {}" font-family="Helvetica, Arial, sans-serif"><rect x="{}" y="{}" width="{}" height="{}" fill="#1E1E1E"/>"##,
        o.width,
        (f64::from(o.width) * vh / vw).ceil(),
        f(vx),
        f(vy),
        f(vw),
        f(vh),
        f(vx),
        f(vy),
        f(vw),
        f(vh)
    );
    // Board substrate from the profile.
    let mut prof = String::new();
    for p in &b.profile {
        if let Geom::Path { pts, .. } = &p.g {
            path_d(pts, true, &mut prof);
        }
    }
    if !prof.is_empty() {
        let _ = write!(
            s,
            r##"<path d="{prof}" fill="#0F2A1C" fill-rule="evenodd"/>"##
        );
    }
    let mut legend: Vec<(String, &'static str)> = vec![];
    for name in &o.layers {
        ctx.check_deadline()?;
        let Some(lf) = b.features.iter().find(|x| &x.layer == name) else {
            continue;
        };
        let (key, color) = layer_key(b, name);
        legend.push((name.clone(), color));
        let opacity = match key {
            k if k.starts_with("copper") => {
                if o.layers
                    .iter()
                    .filter(|l| layer_key(b, l).0.starts_with("copper"))
                    .count()
                    > 1
                    && Some(name)
                        != o.layers
                            .iter()
                            .rev()
                            .find(|l| layer_key(b, l).0.starts_with("copper"))
                {
                    0.55
                } else {
                    0.85
                }
            }
            _ => 1.0,
        };
        let _ = write!(s, r#"<g id="{}">"#, esc(name));
        for sh in &lf.shapes {
            if key == "drill" || sh.kind == ShapeKind::Hole {
                continue; // drawn last
            }
            let hl = o
                .highlight_net
                .as_ref()
                .is_some_and(|n| sh.net.as_deref() == Some(n.as_str()));
            let (c, op) = if o.highlight_net.is_some() {
                if hl {
                    ("#FFFFFF", 1.0)
                } else {
                    (color, opacity * 0.35)
                }
            } else {
                (color, opacity)
            };
            shape_svg(sh, c, op, &mut s);
        }
        s.push_str("</g>");
    }
    // Drill holes on top: dark fill, light ring.
    let mut holes = String::new();
    for name in &o.layers {
        let Some(lf) = b.features.iter().find(|x| &x.layer == name) else {
            continue;
        };
        for sh in lf.shapes.iter().filter(|x| x.kind == ShapeKind::Hole) {
            if let Geom::Circle { c, r } = sh.g {
                let _ = write!(
                    holes,
                    r##"<circle cx="{}" cy="{}" r="{}" fill="#141414" stroke="#E8E8E8" stroke-width="{}"/>"##,
                    f(c.0),
                    f(-c.1),
                    f(r),
                    f(hair * 0.8)
                );
            } else {
                shape_svg(sh, "#E8E8E8", 1.0, &mut holes);
            }
        }
    }
    s.push_str(&holes);
    // Board outline.
    if !prof.is_empty() {
        let _ = write!(
            s,
            r##"<path d="{prof}" fill="none" stroke="#D0D2CD" stroke-width="{}"/>"##,
            f(hair * 2.0)
        );
    }
    // Component outlines and labels.
    if o.components {
        let show_side: HashSet<&str> = {
            let sides: HashSet<&str> = o
                .layers
                .iter()
                .filter_map(|l| b.layer(l))
                .map(|l| b.side_of(l))
                .collect();
            if sides.contains("TOP") && !sides.contains("BOTTOM") {
                ["TOP"].into()
            } else if sides.contains("BOTTOM") && !sides.contains("TOP") {
                ["BOTTOM"].into()
            } else {
                ["TOP", "BOTTOM"].into()
            }
        };
        let font = (w.max(h) / 90.0).max(hair * 9.0);
        let mut labels = String::new();
        for c in &b.components {
            let side = b.comp_side(c);
            if !show_side.contains(side) && !o.highlight_refdes.contains(&c.refdes) {
                continue;
            }
            let hl = o.highlight_refdes.contains(&c.refdes);
            let color = if hl {
                "#FF3030"
            } else if side == "TOP" {
                "#E0E0E0"
            } else {
                "#9AA6D8"
            };
            let mut bb = Bbox::default();
            if let Some(p) = b.package(&c.package) {
                for sh in &p.outline {
                    let g = match &sh.g {
                        Geom::Path { pts, closed } => Geom::Path {
                            pts: pts.iter().map(|q| c.xf.apply(*q)).collect(),
                            closed: *closed,
                        },
                        Geom::Area { rings } => Geom::Area {
                            rings: rings
                                .iter()
                                .map(|r| r.iter().map(|q| c.xf.apply(*q)).collect())
                                .collect(),
                        },
                        Geom::Circle { c: cc, r } => Geom::Circle {
                            c: c.xf.apply(*cc),
                            r: *r,
                        },
                    };
                    let t = Shape {
                        g,
                        fill: false,
                        width: if hl { hair * 3.0 } else { hair * 1.2 },
                        kind: ShapeKind::Other,
                        net: None,
                    };
                    bb.shape(&t);
                    shape_svg(&t, color, if hl { 1.0 } else { 0.8 }, &mut s);
                }
                if p.outline.is_empty() {
                    for pin in &p.pins {
                        bb.add(c.xf.apply(pin.at));
                    }
                }
            }
            if bb.empty() {
                bb.add(c.at);
            }
            if hl {
                let m = hair * 6.0;
                let _ = write!(
                    s,
                    r##"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="#FF3030" stroke-width="{}"/>"##,
                    f(bb.lo.0 - m),
                    f(-bb.hi.1 - m),
                    f(bb.hi.0 - bb.lo.0 + 2.0 * m),
                    f(bb.hi.1 - bb.lo.1 + 2.0 * m),
                    f(hair * 2.5)
                );
            }
            if o.labels {
                let _ = write!(
                    labels,
                    r##"<text x="{}" y="{}" font-size="{}" text-anchor="middle" fill="{}" paint-order="stroke" stroke="#1E1E1E" stroke-width="{}">{}</text>"##,
                    f(c.at.0),
                    f(-c.at.1 + font * 0.35),
                    f(font),
                    if hl { "#FF6060" } else { "#FFFFFF" },
                    f(font * 0.25),
                    esc(&c.refdes)
                );
            }
        }
        s.push_str(&labels);
    }
    // Title and legend.
    let fs = header * 0.32;
    let _ = write!(
        s,
        r##"<text x="{}" y="{}" font-size="{}" font-weight="bold" fill="#FFFFFF">{}</text>"##,
        f(vx + pad),
        f(vy + header * 0.45),
        f(fs),
        esc(&o.title)
    );
    let mut lx = vx + pad;
    let ly = vy + header * 0.85;
    for (name, color) in legend {
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="{}" height="{}" fill="{color}"/><text x="{}" y="{}" font-size="{}" fill="#DDDDDD">{}</text>"##,
            f(lx),
            f(ly - fs * 0.6),
            f(fs * 0.6),
            f(fs * 0.6),
            f(lx + fs * 0.8),
            f(ly),
            f(fs * 0.7),
            esc(&name)
        );
        lx += fs * (1.6 + name.chars().count() as f64 * 0.42);
    }
    let _ = write!(
        s,
        r##"<text x="{}" y="{}" font-size="{}" text-anchor="end" fill="#999999">{} × {} {}</text>"##,
        f(vx + vw - pad),
        f(vy + header * 0.45),
        f(fs * 0.7),
        f(r6(w)),
        f(r6(h)),
        esc(&b.units.to_ascii_lowercase())
    );
    s.push_str("</svg>");
    Ok(s)
}

fn opts_from(b: &Board, args: &Value, path: &Path) -> Result<RenderOpts, FmtError> {
    let side = arg_str(args, "side").unwrap_or("top").to_ascii_uppercase();
    if !["TOP", "BOTTOM", "ALL"].contains(&side.as_str()) {
        return Err(FmtError::Args("side is top, bottom or all".into()));
    }
    let mut layers = arg_list(args, "layers");
    for l in &layers {
        if b.layer(l).is_none() {
            return Err(FmtError::Args(format!(
                "no layer {l:?}; have {:?}",
                b.layers.iter().map(|l| &l.name).collect::<Vec<_>>()
            )));
        }
    }
    if layers.is_empty() {
        layers = default_layers(b, &side);
    }
    let highlight_net = arg_str(args, "highlight_net").map(str::to_string);
    if let Some(n) = &highlight_net
        && !b.nets.iter().any(|x| &x.name == n)
        && !b
            .features
            .iter()
            .any(|lf| lf.shapes.iter().any(|s| s.net.as_ref() == Some(n)))
    {
        return Err(FmtError::Args(format!("no net {n:?}")));
    }
    Ok(RenderOpts {
        layers,
        components: arg_bool(args, "components", true),
        labels: arg_bool(args, "labels", b.components.len() <= 600),
        highlight_net,
        highlight_refdes: arg_list(args, "highlight_refdes").into_iter().collect(),
        width: arg_width(args),
        bounds: None,
        title: format!(
            "{} — {} side",
            if b.step.is_empty() {
                file_stem(path)
            } else {
                b.step.clone()
            },
            side.to_ascii_lowercase()
        ),
    })
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let b = load(path, ctx)?;
    let o = opts_from(&b, args, path)?;
    let svg = render_svg(&b, &o, ctx)?;
    let stem = format!(
        "{}-{}",
        file_stem(path),
        arg_str(args, "side").unwrap_or("top")
    );
    let mut outputs = write_svg_png(ctx, &stem, &svg, o.width, None)?;
    let mut per = vec![];
    if arg_bool(args, "per_layer", false) {
        for l in &o.layers {
            let lo = RenderOpts {
                layers: vec![l.clone()],
                components: false,
                labels: false,
                highlight_net: o.highlight_net.clone(),
                highlight_refdes: HashSet::new(),
                width: o.width,
                bounds: b.bounds(),
                title: format!("layer {l}"),
            };
            let svg = render_svg(&b, &lo, ctx)?;
            let p = ctx.out_path(&format!("{}-{l}", file_stem(path)), "png");
            formats::render::svg_to_png(&svg, &p, o.width)?;
            outputs.push(formats::Output::file(&p).with_role(l.clone()));
            per.push(l.clone());
        }
    }
    Ok(OpResult {
        summary: json!({"layers": o.layers, "components": o.components, "labels": o.labels, "highlight_net": o.highlight_net, "per_layer_images": per, "units": b.units,
                        "board_bounds": b.bounds().map(|(lo, hi)| [r6(lo.0), r6(lo.1), r6(hi.0), r6(hi.1)])}),
        outputs,
        truncated: false,
    })
}

fn board_json(b: &Board) -> Value {
    json!({
        "revision": b.revision, "units": b.units, "step": b.step, "software": b.software,
        "board_bounds": b.bounds().map(|(lo, hi)| [r6(lo.0), r6(lo.1), r6(hi.0), r6(hi.1)]),
        "layers": b.layers.iter().map(|l| json!({"name": l.name, "function": l.function, "side": l.side, "polarity": l.polarity})).collect::<Vec<_>>(),
        "stackup": b.stackup.iter().map(|s| json!({"layer": s.layer, "sequence": s.sequence, "thickness": s.thickness, "material": s.material, "dk": s.dielectric_constant})).collect::<Vec<_>>(),
        "packages": b.packages.iter().map(|p| json!({"name": p.name, "type": p.ptype, "height": p.height, "pins": p.pins.iter().map(|q| json!({"number": q.number, "x": r6(q.at.0), "y": r6(q.at.1)})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "components": b.components.iter().map(|c| json!({"refdes": c.refdes, "package": c.package, "part": c.part, "value": c.value, "layer": c.layer, "side": b.comp_side(c), "mount_type": c.mount, "x": r6(c.at.0), "y": r6(c.at.1), "rotation": c.rotation, "mirror": c.mirror})).collect::<Vec<_>>(),
        "bom": b.bom.iter().map(|it| json!({"oem_design_number": it.oem, "quantity": it.quantity, "category": it.category, "pin_count": it.pin_count,
            "refdes": it.refs.iter().map(|r| json!({"refdes": r.refdes, "package": r.package, "layer": r.layer, "populate": r.populate})).collect::<Vec<_>>(),
            "characteristics": it.chars.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<_, _>>()})).collect::<Vec<_>>(),
        "nets": b.nets.iter().map(|n| json!({"name": n.name, "pins": n.pins.iter().map(|(c, p)| format!("{c}.{p}")).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "drill_sizes": b.drill_sizes.iter().map(|(d, n)| json!({"diameter": d, "count": n})).collect::<Vec<_>>(),
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let b = load(path, ctx)?;
    let stem = file_stem(path);
    let to = if to == "csv" {
        arg_str(args, "table").unwrap_or("bom")
    } else {
        to
    };
    let (out, rows) = match to {
        "bom" => {
            let rows = bom_rows(&b);
            (
                write_csv(ctx, &format!("{stem}-bom"), &BOM_HEADERS, &rows)?,
                rows.len(),
            )
        }
        "pnp" => {
            let side = arg_str(args, "side").map(str::to_ascii_uppercase);
            let comps: Vec<&Component> = b
                .components
                .iter()
                .filter(|c| side.as_deref().is_none_or(|s| b.comp_side(c) == s))
                .collect();
            let rows = comp_rows(&b, &comps);
            (
                write_csv(ctx, &format!("{stem}-pnp"), &PNP_HEADERS, &rows)?,
                rows.len(),
            )
        }
        "netlist" | "nets" => {
            if b.nets.is_empty() {
                return Err(FmtError::Unsupported(
                    "this file has no <LogicalNet> connectivity (assembly/BOM-only export)".into(),
                ));
            }
            let rows: Vec<Vec<String>> = b
                .nets
                .iter()
                .flat_map(|n| {
                    n.pins
                        .iter()
                        .map(move |(c, p)| vec![n.name.clone(), c.clone(), p.clone()])
                })
                .collect();
            (
                write_csv(
                    ctx,
                    &format!("{stem}-netlist"),
                    &["net", "refdes", "pin"],
                    &rows,
                )?,
                rows.len(),
            )
        }
        "json" => (write_json(ctx, &stem, &board_json(&b))?, b.components.len()),
        "svg" | "png" => {
            let o = opts_from(&b, args, path)?;
            let svg = render_svg(&b, &o, ctx)?;
            let p = ctx.out_path(&stem, to);
            if to == "svg" {
                std::fs::write(&p, svg)?;
            } else {
                formats::render::svg_to_png(&svg, &p, o.width)?;
            }
            (formats::Output::file(p), o.layers.len())
        }
        t => {
            return Err(FmtError::Unsupported(format!(
                "convert to {t:?}; supported: bom, pnp, netlist, csv (table=bom|pnp|netlist), json, svg, png"
            )));
        }
    };
    Ok(OpResult {
        summary: json!({"to": to, "rows": rows, "written": out.path}),
        outputs: vec![out],
        truncated: false,
    })
}

fn diff(ctx: &Ctx, a: &Path, bpath: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let ba = load(a, ctx)?;
    let bb = load(bpath, ctx)?;
    let tol = args
        .get("tolerance")
        .and_then(Value::as_f64)
        .unwrap_or(1e-6);
    let ca: BTreeMap<&str, &Component> = ba
        .components
        .iter()
        .map(|c| (c.refdes.as_str(), c))
        .collect();
    let cb: BTreeMap<&str, &Component> = bb
        .components
        .iter()
        .map(|c| (c.refdes.as_str(), c))
        .collect();
    let mut added = vec![];
    let mut removed = vec![];
    let mut moved = vec![];
    let mut changed = vec![];
    let mut highlight_a: HashSet<String> = HashSet::new();
    let mut highlight_b: HashSet<String> = HashSet::new();
    for (r, c) in &cb {
        if !ca.contains_key(r) {
            added.push(json!({"refdes": r, "package": c.package, "part": c.part, "x": r6(c.at.0), "y": r6(c.at.1), "side": bb.comp_side(c)}));
            highlight_b.insert(r.to_string());
        }
    }
    for (r, x) in &ca {
        let Some(y) = cb.get(r) else {
            removed.push(json!({"refdes": r, "package": x.package, "part": x.part, "x": r6(x.at.0), "y": r6(x.at.1), "side": ba.comp_side(x)}));
            highlight_a.insert(r.to_string());
            continue;
        };
        let (dx, dy) = (y.at.0 - x.at.0, y.at.1 - x.at.1);
        let drot = ((y.rotation - x.rotation + 540.0) % 360.0) - 180.0;
        let side_a = ba.comp_side(x);
        let side_b = bb.comp_side(y);
        if dx.abs() > tol || dy.abs() > tol || drot.abs() > 1e-6 || side_a != side_b {
            moved.push(json!({"refdes": r, "from": [r6(x.at.0), r6(x.at.1)], "to": [r6(y.at.0), r6(y.at.1)], "dx": r6(dx), "dy": r6(dy),
                              "distance": r6(dx.hypot(dy)), "rotation": [x.rotation, y.rotation], "side": [side_a, side_b]}));
            highlight_a.insert(r.to_string());
            highlight_b.insert(r.to_string());
        }
        let mut ch = serde_json::Map::new();
        if x.package != y.package {
            ch.insert("package".into(), json!([x.package, y.package]));
        }
        if x.part != y.part {
            ch.insert("part".into(), json!([x.part, y.part]));
        }
        if x.value != y.value {
            ch.insert("value".into(), json!([x.value, y.value]));
        }
        if !ch.is_empty() {
            ch.insert("refdes".into(), json!(r));
            changed.push(Value::Object(ch));
            highlight_a.insert(r.to_string());
            highlight_b.insert(r.to_string());
        }
    }
    let na: BTreeMap<&str, BTreeSet<String>> = ba
        .nets
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                n.pins.iter().map(|(c, p)| format!("{c}.{p}")).collect(),
            )
        })
        .collect();
    let nb: BTreeMap<&str, BTreeSet<String>> = bb
        .nets
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                n.pins.iter().map(|(c, p)| format!("{c}.{p}")).collect(),
            )
        })
        .collect();
    let mut nets_added = vec![];
    let mut nets_removed = vec![];
    let mut nets_changed = vec![];
    for (n, p) in &nb {
        if !na.contains_key(n) {
            nets_added.push(json!({"net": n, "pins": p}));
        }
    }
    for (n, p) in &na {
        match nb.get(n) {
            None => nets_removed.push(json!({"net": n, "pins": p})),
            Some(q) if q != p => nets_changed.push(json!({"net": n, "pins_added": q.difference(p).collect::<Vec<_>>(), "pins_removed": p.difference(q).collect::<Vec<_>>()})),
            _ => {}
        }
    }
    let la: BTreeSet<&str> = ba.layers.iter().map(|l| l.name.as_str()).collect();
    let lb: BTreeSet<&str> = bb.layers.iter().map(|l| l.name.as_str()).collect();
    let mut truncated = false;
    let capv = |v: Vec<Value>, t: &mut bool| -> Value {
        if v.len() > ctx.max_rows {
            *t = true;
            Value::Array(v.into_iter().take(ctx.max_rows).collect())
        } else {
            Value::Array(v)
        }
    };
    let identical = added.is_empty()
        && removed.is_empty()
        && moved.is_empty()
        && changed.is_empty()
        && nets_added.is_empty()
        && nets_removed.is_empty()
        && nets_changed.is_empty()
        && la == lb;
    // Before/after board images with changed parts highlighted, on a shared extent.
    let mut outputs = vec![];
    if arg_bool(args, "images", true) {
        let mut bx = Bbox::default();
        for (lo, hi) in [ba.bounds(), bb.bounds()].into_iter().flatten() {
            bx.add(lo);
            bx.add(hi);
        }
        if !bx.empty() {
            for (role, board, hl, p) in [
                ("before", &ba, highlight_a, a),
                ("after", &bb, highlight_b, bpath),
            ] {
                let mut o = opts_from(board, args, p)?;
                o.highlight_refdes = hl;
                o.bounds = Some((bx.lo, bx.hi));
                o.title = format!(
                    "{role}: {}",
                    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
                );
                let svg = render_svg(board, &o, ctx)?;
                outputs.extend(write_svg_png(
                    ctx,
                    &format!("{}-{role}", file_stem(p)),
                    &svg,
                    o.width,
                    Some(role),
                )?);
            }
        }
    }
    let summary = json!({
        "identical": identical,
        "counts": {"components_added": added.len(), "components_removed": removed.len(), "components_moved": moved.len(), "components_changed": changed.len(),
                   "nets_added": nets_added.len(), "nets_removed": nets_removed.len(), "nets_changed": nets_changed.len()},
        "components_added": capv(added, &mut truncated),
        "components_removed": capv(removed, &mut truncated),
        "components_moved": capv(moved, &mut truncated),
        "components_changed": capv(changed, &mut truncated),
        "nets_added": capv(nets_added, &mut truncated),
        "nets_removed": capv(nets_removed, &mut truncated),
        "nets_changed": capv(nets_changed, &mut truncated),
        "layers_added": lb.difference(&la).collect::<Vec<_>>(),
        "layers_removed": la.difference(&lb).collect::<Vec<_>>(),
        "units": [ba.units, bb.units],
        "note": "changed components are outlined in red on the before/after images",
    });
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn schema(op: Op) -> Value {
    let render_props = json!({
        "side": {"type": "string", "enum": ["top", "bottom", "all"], "default": "top", "description": "View: top (bottom copper dimmed underneath), bottom, or every copper/silk layer."},
        "layers": {"type": "array", "items": {"type": "string"}, "description": "Exact layer names to draw, in order (overrides side)."},
        "components": {"type": "boolean", "default": true, "description": "Draw package outlines of placed components."},
        "labels": {"type": "boolean", "description": "Reference-designator labels (default on up to 600 components)."},
        "highlight_net": {"type": "string", "description": "Draw this net's copper in white, everything else dimmed."},
        "highlight_refdes": {"type": "array", "items": {"type": "string"}, "description": "Outline these components in red."},
        "per_layer": {"type": "boolean", "default": false, "description": "Also write one PNG per drawn layer."},
        "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
    });
    match op {
        Op::Inspect => {
            json!({"type": "object", "properties": {}, "description": "Revision, units, software, board size, layers with feature counts, stackup, counts (components/nets/vias/holes), drill sizes, packages, largest nets."})
        }
        Op::Query => json!({"type": "object", "properties": {
            "what": {"type": "string", "enum": ["components", "nets", "layers", "packages", "bom", "stackup"], "default": "components", "description": "Table to query (default components; nets when `net` is given)."},
            "refdes": {"type": "string", "description": "Reference designator, * and ? wildcards (\"U*\", \"C1?\")."},
            "net": {"type": "string", "description": "Net name (wildcards allowed). what=nets: its pins and copper per layer; what=components: parts on the net."},
            "package": {"type": "string", "description": "Package name filter (wildcards)."},
            "part": {"type": "string", "description": "Part number filter (wildcards)."},
            "side": {"type": "string", "enum": ["top", "bottom"], "description": "Component side filter."},
            "bbox": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "Components whose origin lies in [x0, y0, x1, y1] (file units)."}
        }}),
        Op::Render => json!({"type": "object", "properties": render_props}),
        Op::Convert => {
            let mut p = render_props.as_object().cloned().unwrap_or_default();
            p.insert("table".into(), json!({"type": "string", "enum": ["bom", "pnp", "netlist"], "default": "bom", "description": "For to=csv: which table."}));
            p.insert("side".into(), json!({"type": "string", "enum": ["top", "bottom", "all"], "description": "pnp: only this side; svg/png: view side."}));
            json!({"type": "object", "properties": p, "description": "to = bom | pnp | netlist (CSV), csv (+table), json (whole model), svg | png (board image)."})
        }
        Op::Diff => json!({"type": "object", "properties": {
            "tolerance": {"type": "number", "default": 1e-6, "description": "Movement below this (file units) is ignored."},
            "images": {"type": "boolean", "default": true, "description": "Write before/after board images with changes outlined."},
            "side": {"type": "string", "enum": ["top", "bottom", "all"], "default": "top"},
            "width": {"type": "integer", "default": 1600}
        }}),
        Op::Edit => json!({"type": "object"}),
    }
}

impl Format for Ipc2581Format {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(head);
        if s.contains("<IPC-2581") { 98 } else { 0 }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b, args)
    }
}
