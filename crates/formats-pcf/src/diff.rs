//! Component-level diff of two PCFs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use formats::mesh::Mesh;
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};

use crate::bom::{round, size_label};
use crate::geom::{Frame, bounds_m, build_meshes};
use crate::iso::{self, Extent, Mark};
use crate::model::{Component, Pcf, dist};

const GEOMETRY_KEYS: &[&str] = &[
    "END-POINT",
    "CENTRE-POINT",
    "BRANCH1-POINT",
    "BRANCH2-POINT",
    "CO-ORDS",
];

/// Geometry key: type plus every coordinate snapped to the tolerance grid (millimetres), sorted.
fn geo_key(pcf: &Pcf, c: &Component, tol_mm: f64) -> String {
    let mm = pcf.units.coord_to_mm();
    let mut pts: Vec<String> = c
        .coords()
        .iter()
        .map(|p| {
            format!(
                "{},{},{}",
                (p[0] * mm / tol_mm).round() as i64,
                (p[1] * mm / tol_mm).round() as i64,
                (p[2] * mm / tol_mm).round() as i64
            )
        })
        .collect();
    pts.sort();
    pts.dedup();
    format!("{}|{}", c.kind, pts.join(";"))
}

fn non_geo_attrs(pcf: &Pcf, c: &Component) -> BTreeMap<String, String> {
    pcf.attributes(c.record)
        .into_iter()
        .filter(|(k, _)| !GEOMETRY_KEYS.contains(&k.split('#').next().unwrap_or("")))
        .collect()
}

fn describe(pcf: &Pcf, c: &Component) -> Value {
    json!({
        "record": c.record + 1,
        "type": c.kind,
        "item_code": c.item_code,
        "size": size_label(pcf, c),
        "identifier": c.identifier,
        "at": c.centroid().map(|p| [round(p[0]), round(p[1]), round(p[2])]),
    })
}

fn field_changes(a: &Pcf, ca: &Component, b: &Pcf, cb: &Component) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let (aa, ab) = (non_geo_attrs(a, ca), non_geo_attrs(b, cb));
    for k in aa.keys().chain(ab.keys()) {
        if out.contains_key(k) {
            continue;
        }
        let (va, vb) = (aa.get(k), ab.get(k));
        if va != vb {
            out.insert(k.clone(), json!([va, vb]));
        }
    }
    let bores = |c: &Component| {
        c.all_points()
            .map(|p| (p.bore, p.end_type.clone()))
            .collect::<Vec<_>>()
    };
    if bores(ca) != bores(cb) {
        out.insert(
            "bores".into(),
            json!([size_label(a, ca), size_label(b, cb)]),
        );
    }
    if ca.description != cb.description
        && !out.contains_key("ITEM-DESCRIPTION")
        && !out.contains_key("DESCRIPTION")
    {
        out.insert(
            "description".into(),
            json!([ca.description, cb.description]),
        );
    }
    out
}

fn record_attr_changes(
    a: &Pcf,
    ra: Option<usize>,
    b: &Pcf,
    rb: Option<usize>,
) -> BTreeMap<String, Value> {
    let aa = ra.map(|r| a.attributes(r)).unwrap_or_default();
    let ab = rb.map(|r| b.attributes(r)).unwrap_or_default();
    let mut out = BTreeMap::new();
    for k in aa.keys().chain(ab.keys()) {
        if aa.get(k) != ab.get(k) {
            out.insert(k.clone(), json!([aa.get(k), ab.get(k)]));
        }
    }
    out
}

pub fn diff(ctx: &Ctx, pa: &Path, pb: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let a = crate::load(pa)?;
    let b = crate::load(pb)?;
    let tol = args
        .get("tolerance")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .max(1e-6);
    let images = args.get("images").and_then(Value::as_bool).unwrap_or(true);

    let mut b_by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (j, c) in b.components.iter().enumerate() {
        b_by_key.entry(geo_key(&b, c, tol)).or_default().push(j);
    }
    let mut matched_b = vec![false; b.components.len()];
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut unmatched_a = Vec::new();
    for (i, c) in a.components.iter().enumerate() {
        ctx.check_deadline()?;
        let key = geo_key(&a, c, tol);
        let cand = b_by_key.get(&key).and_then(|v| {
            // Prefer the candidate with the same item code.
            v.iter()
                .copied()
                .filter(|j| !matched_b[*j])
                .min_by_key(|j| (b.components[*j].item_code != c.item_code) as u8)
        });
        match cand {
            Some(j) => {
                matched_b[j] = true;
                pairs.push((i, j));
            }
            None => unmatched_a.push(i),
        }
    }
    // Second pass: same type + item code, nearest centroid → moved/reshaped.
    let mut moved: Vec<(usize, usize, f64)> = Vec::new();
    let mut removed = Vec::new();
    let mm_a = a.units.coord_to_mm();
    let mm_b = b.units.coord_to_mm();
    for i in unmatched_a {
        ctx.check_deadline()?;
        let ca = &a.components[i];
        let Some(pa_c) = ca.centroid() else {
            removed.push(i);
            continue;
        };
        let pa_mm = [pa_c[0] * mm_a, pa_c[1] * mm_a, pa_c[2] * mm_a];
        let best = b
            .components
            .iter()
            .enumerate()
            .filter(|(j, cb)| {
                !matched_b[*j]
                    && cb.kind == ca.kind
                    && cb.item_code == ca.item_code
                    && (ca.item_code.is_some()
                        || ca.identifier.is_some() && cb.identifier == ca.identifier)
            })
            .filter_map(|(j, cb)| {
                cb.centroid()
                    .map(|p| (j, dist(pa_mm, [p[0] * mm_b, p[1] * mm_b, p[2] * mm_b])))
            })
            .filter(|(j, d)| {
                *d <= 2000.0
                    || (ca.identifier.is_some() && b.components[*j].identifier == ca.identifier)
            })
            .min_by(|x, y| x.1.total_cmp(&y.1));
        match best {
            Some((j, d)) => {
                matched_b[j] = true;
                moved.push((i, j, d));
            }
            None => removed.push(i),
        }
    }
    let added: Vec<usize> = (0..b.components.len()).filter(|j| !matched_b[*j]).collect();

    let mut marks_a: HashMap<usize, Mark> = HashMap::new();
    let mut marks_b: HashMap<usize, Mark> = HashMap::new();
    let mut changed = Vec::new();
    for &(i, j) in &pairs {
        let (ca, cb) = (&a.components[i], &b.components[j]);
        let f = field_changes(&a, ca, &b, cb);
        if !f.is_empty() {
            marks_a.insert(ca.record, Mark::Changed);
            marks_b.insert(cb.record, Mark::Changed);
            changed
                .push(json!({"before": describe(&a, ca), "after": describe(&b, cb), "changes": f}));
        }
    }
    for &(i, j, d) in &moved {
        let (ca, cb) = (&a.components[i], &b.components[j]);
        marks_a.insert(ca.record, Mark::Changed);
        marks_b.insert(cb.record, Mark::Changed);
        let mut f = field_changes(&a, ca, &b, cb);
        f.insert(
            "geometry".into(),
            json!({"moved_mm": round(d), "length": [round(ca.length()), round(cb.length())]}),
        );
        changed.push(json!({"before": describe(&a, ca), "after": describe(&b, cb), "changes": f}));
    }
    for &i in &removed {
        marks_a.insert(a.components[i].record, Mark::Removed);
    }
    for &j in &added {
        marks_b.insert(b.components[j].record, Mark::Added);
    }

    // Header and pipeline changes.
    let mut header = BTreeMap::new();
    let hk = |p: &Pcf| -> BTreeMap<String, String> {
        p.doc
            .records
            .iter()
            .zip(&p.classes)
            .filter(|(_, c)| **c == crate::model::Class::Header)
            .map(|(r, _)| (r.keyword().to_string(), r.head.value.clone()))
            .collect()
    };
    let (ha, hb) = (hk(&a), hk(&b));
    for k in ha.keys().chain(hb.keys()) {
        if ha.get(k) != hb.get(k) {
            header.insert(k.clone(), json!([ha.get(k), hb.get(k)]));
        }
    }
    let mut pipelines = Vec::new();
    let n = a.pipelines.len().max(b.pipelines.len());
    for k in 0..n {
        let (pa_, pb_) = (a.pipelines.get(k), b.pipelines.get(k));
        let mut ch = record_attr_changes(&a, pa_.map(|p| p.record), &b, pb_.map(|p| p.record));
        if pa_.map(|p| &p.reference) != pb_.map(|p| &p.reference) {
            ch.insert(
                "PIPELINE-REFERENCE".into(),
                json!([pa_.map(|p| &p.reference), pb_.map(|p| &p.reference)]),
            );
        }
        if !ch.is_empty() {
            pipelines.push(json!({"pipeline": pb_.or(pa_).map(|p| &p.reference), "changes": ch}));
        }
    }

    let cap = ctx.max_rows;
    let truncated = added.len() > cap || removed.len() > cap || changed.len() > cap;
    let mut outputs = Vec::new();
    if images {
        let stem_a = format!(
            "{}-before",
            pa.file_stem().and_then(|s| s.to_str()).unwrap_or("a")
        );
        let stem_b = format!(
            "{}-after",
            pb.file_stem().and_then(|s| s.to_str()).unwrap_or("b")
        );
        // One shared extent so the pair overlays: same scale and position in both images.
        let extent = Extent::of(&a).union(Extent::of(&b));
        let oa = crate::iso_outputs(
            ctx,
            &stem_a,
            &iso::draw(&a, &marks_a, " — BEFORE", Some(extent)),
            1600,
            "before",
        )?;
        let ob = crate::iso_outputs(
            ctx,
            &stem_b,
            &iso::draw(&b, &marks_b, " — AFTER", Some(extent)),
            1600,
            "after",
        )?;
        ctx.check_deadline()?;
        // 3D pair in one frame: a shared recentring origin and shared camera bounds.
        let origin = match (bounds_m(&a), bounds_m(&b)) {
            (Some((la, ha)), Some((lb, hb))) => {
                Some([0, 1, 2].map(|k| (la[k].min(lb[k]) + ha[k].max(hb[k])) / 2.0))
            }
            (Some((l, h)), None) | (None, Some((l, h))) => {
                Some([0, 1, 2].map(|k| (l[k] + h[k]) / 2.0))
            }
            (None, None) => None,
        };
        let mesh_of = |p: &Pcf, marks: &HashMap<usize, Mark>| {
            let frame = Frame::new(p, origin);
            build_meshes(p, Some(&frame), &|rec| {
                Some(match marks.get(&rec) {
                    Some(Mark::Added) => "added",
                    Some(Mark::Removed) => "removed",
                    Some(Mark::Changed) => "changed",
                    None => "unchanged",
                })
            })
        };
        let (ma, mb) = (mesh_of(&a, &marks_a), mesh_of(&b, &marks_b));
        let both: Vec<Mesh> = ma.iter().chain(mb.iter()).cloned().collect();
        let frame_bounds = Some(formats::mesh::bounds(&both));
        let pa3 = ctx.out_path(&format!("{stem_a}-3d"), "png");
        let pb3 = ctx.out_path(&format!("{stem_b}-3d"), "png");
        formats::mesh::render_png_framed(&ma, &pa3, "iso", 1600, frame_bounds)?;
        formats::mesh::render_png_framed(&mb, &pb3, "iso", 1600, frame_bounds)?;
        // Core frames the bounds' eight corners, which leaves wide margins: crop both to their shared content box.
        crate::crop::crop_shared(&[&pa3, &pb3], 0.05)?;
        // PNG compare pairs first (schematic, then 3D), SVGs after.
        outputs.push(oa[0].clone());
        outputs.push(ob[0].clone());
        outputs.push(Output::file(pa3).with_role("before-3d"));
        outputs.push(Output::file(pb3).with_role("after-3d"));
        outputs.push(oa[1].clone());
        outputs.push(ob[1].clone());
    }
    let unchanged = pairs.len() + moved.len() - changed.len();
    Ok(OpResult {
        summary: json!({
            "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && header.is_empty() && pipelines.is_empty(),
            "counts": {"a_components": a.components.len(), "b_components": b.components.len(), "added": added.len(), "removed": removed.len(), "changed": changed.len(), "moved": moved.len(), "unchanged": unchanged},
            "tolerance_mm": tol,
            "header_changes": header,
            "pipeline_changes": pipelines,
            "added": added.iter().take(cap).map(|j| describe(&b, &b.components[*j])).collect::<Vec<_>>(),
            "removed": removed.iter().take(cap).map(|i| describe(&a, &a.components[*i])).collect::<Vec<_>>(),
            "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
            "images": if images { "before/after pairs share one frame: schematic isometric (roles before/after) and shaded 3D (before-3d/after-3d); removed red, added green, changed amber, unchanged grey in 3D" } else { "" },
        }),
        outputs,
        truncated,
    })
}
