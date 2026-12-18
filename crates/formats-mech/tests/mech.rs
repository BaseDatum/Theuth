//! Every op on real files: stepmesh / NIST STEP, Khronos glTF, tobj OBJ, stl_io STL, 3MF test-suite files.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, Op, OutputKind, Registry};
use serde_json::json;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn optional(name: &str) -> Option<PathBuf> {
    let dir = std::env::var("MECH_SAMPLES").unwrap_or_else(|_| "/tmp/mechdl".into());
    let p = Path::new(&dir).join(name);
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: optional sample {} absent", p.display());
        None
    }
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_mech::register(&mut r);
    r
}

fn ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap();
    (dir, ctx)
}

fn fmt<'a>(r: &'a Registry, path: &Path, id: &str) -> &'a dyn Format {
    let f = r
        .detect(path)
        .unwrap_or_else(|e| panic!("detect {}: {e}", path.display()));
    assert_eq!(f.info().id, id, "detected format for {}", path.display());
    f
}

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * b.abs().max(1e-12)
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG", "{} is not a PNG", p.display());
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    (w, h)
}

// ---------------- STEP ----------------

#[test]
fn step_inspect_header_units_tree() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("assembly_two_boxes.step");
    let f = fmt(&r, &p, "step");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["application_protocol"], "AP214");
    assert_eq!(s["header"]["originating_system"], "Open CASCADE 7.9");
    assert_eq!(s["header"]["author"][0], "Author");
    assert_eq!(s["header"]["time_stamp"], "2026-01-01T00:00:00");
    assert_eq!(s["units"]["length"], "mm");
    assert_eq!(s["part_count"], 2);
    // Assembly: one root with two child occurrences.
    let tree = s["assembly_tree"].as_array().unwrap();
    assert_eq!(tree.len(), 1, "{tree:?}");
    let kids = tree[0]["children"].as_array().unwrap();
    let placed: u64 = kids.iter().map(|k| k["count"].as_u64().unwrap_or(1)).sum();
    assert_eq!(placed, 2, "{kids:?}");
    assert!(close(
        s["totals"]["volume_sum_of_closed_parts"].as_f64().unwrap(),
        12000.0,
        1e-6
    ));
    assert_eq!(s["totals"]["watertight"], true);
}

#[test]
fn step_inch_file_is_converted_to_mm() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("box_inch.step");
    let f = fmt(&r, &p, "step");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["units"]["length"], "mm");
    assert!(
        s["declared_units"]["length"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u == "inch")
    );
    // 1 in³ = 16387.064 mm³.
    let q = f
        .query(&c, &p, &json!({"group_by": "total"}))
        .unwrap()
        .summary;
    let v = q["rows"][0]["volume"].as_f64().unwrap();
    assert!(close(v, 16387.064, 1e-6), "volume {v}");
}

#[test]
fn step_declared_units_listed() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("box_inch.step");
    let s = fmt(&r, &p, "step")
        .inspect(&c, &p, &json!({"tessellate": false}))
        .unwrap()
        .summary;
    let declared = s["declared_units"]["length"].as_array().unwrap();
    assert!(declared.iter().any(|u| u == "inch"), "{declared:?}");
    assert_eq!(s["declared_units"]["geometry_length"]["mm_per_unit"], 25.4);
    assert!(
        s.get("parts").is_none(),
        "tessellate=false has no part table"
    );
    // NIST CTC 1 declares mm for geometry (and other units for PMI presentation).
    let p = fx("nist_ctc_01_asme1_ap242-e1.stp");
    let s = fmt(&r, &p, "step")
        .inspect(&c, &p, &json!({"tessellate": false}))
        .unwrap()
        .summary;
    assert_eq!(
        s["declared_units"]["geometry_length"]["mm_per_unit"], 1.0,
        "{}",
        s["declared_units"]
    );
}

#[test]
fn step_nist_ap242_inspect_and_query() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("nist_ctc_01_asme1_ap242-e1.stp");
    let f = fmt(&r, &p, "step");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["application_protocol"], "AP242");
    assert!(s["product_count"].as_u64().unwrap() >= 1);
    assert!(
        s.get("mesh_error").is_none(),
        "mesh error: {}",
        s["mesh_error"]
    );
    assert!(s["totals"]["triangles"].as_u64().unwrap() > 100);
    let q = f
        .query(
            &c,
            &p,
            &json!({"group_by": "part", "sort_by": "volume", "csv": true}),
        )
        .unwrap();
    assert!(!q.summary["rows"].as_array().unwrap().is_empty());
    assert_eq!(q.outputs[0].kind, OutputKind::Table);
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert!(csv.starts_with("key,name,instances"));
}

#[test]
fn step_gzip_stpz_ap203_inch() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("nist_ftc_09_asme1_rd.stpz");
    let f = fmt(&r, &p, "step");
    let s = f
        .inspect(&c, &p, &json!({"tessellate": false}))
        .unwrap()
        .summary;
    assert_eq!(s["application_protocol"], "AP203");
    let declared = s["declared_units"]["length"].as_array().unwrap();
    assert!(declared.iter().any(|u| u == "inch"), "{declared:?}");
}

#[test]
fn step_no_geometry_reports_mesh_error() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("external_reference.step");
    let f = fmt(&r, &p, "step");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert!(
        s["mesh_error"]
            .as_str()
            .unwrap()
            .contains("no solid geometry"),
        "{s}"
    );
    assert!(f.render(&c, &p, &json!({})).is_err());
}

#[test]
fn step_query_by_name_and_bad_name() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("assembly_two_boxes.step");
    let f = fmt(&r, &p, "step");
    let all = f
        .query(&c, &p, &json!({"group_by": "name"}))
        .unwrap()
        .summary;
    let rows = all["rows"].as_array().unwrap();
    let name = rows[0]["name"].as_str().unwrap().to_string();
    let one = f
        .query(&c, &p, &json!({"name": name, "exact": true}))
        .unwrap()
        .summary;
    assert!(!one["rows"].as_array().unwrap().is_empty());
    let r0 = &one["rows"][0];
    assert!(r0["centroid"].is_array() && r0["surface_area"].as_f64().unwrap() > 0.0);
    let err = f
        .query(&c, &p, &json!({"name": "no-such-part"}))
        .unwrap_err();
    assert!(matches!(err, FmtError::Args(_)));
}

#[test]
fn step_render_views_and_glb() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("fillet_box.step");
    let f = fmt(&r, &p, "step");
    let res = f
        .render(&c, &p, &json!({"view": "all", "width": 800}))
        .unwrap();
    let pngs: Vec<_> = res
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .collect();
    assert_eq!(pngs.len(), 4);
    assert_eq!(png_size(&pngs[0].path).0, 800);
    let roles: Vec<_> = pngs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, ["iso", "top", "front", "right"]);
    let glb = res
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Model3d)
        .unwrap();
    let g = gltf::Gltf::open(&glb.path).unwrap();
    assert!(g.meshes().count() >= 1);
}

#[test]
fn step_convert_all_targets_roundtrip() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("torus.step");
    let f = fmt(&r, &p, "step");
    let vol = f
        .query(&c, &p, &json!({"group_by": "total"}))
        .unwrap()
        .summary["rows"][0]["volume"]
        .as_f64()
        .unwrap();
    for to in ["stl", "obj", "3mf", "glb"] {
        let res = f.convert(&c, &p, to, &json!({})).unwrap();
        let out = &res.outputs[0].path;
        assert!(out.exists(), "{to}");
        // Read it back with our own reader and compare the enclosed volume.
        let g = fmt(&r, out, if to == "glb" { "gltf" } else { to });
        let q = g
            .query(&c, out, &json!({"group_by": "total"}))
            .unwrap()
            .summary;
        let v2 = q["rows"][0]["volume"]
            .as_f64()
            .unwrap_or_else(|| panic!("{to}: not closed after roundtrip: {q}"));
        let scale = match to {
            "glb" => 1e-9, // mm³ -> m³
            _ => 1.0,
        };
        assert!(
            close(v2, vol * scale, 1e-3),
            "{to}: {v2} vs {}",
            vol * scale
        );
    }
    let csv = f.convert(&c, &p, "csv", &json!({})).unwrap();
    assert!(
        std::fs::read_to_string(&csv.outputs[0].path)
            .unwrap()
            .lines()
            .count()
            == 2
    );
    assert!(matches!(
        f.convert(&c, &p, "dwg", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
}

#[test]
fn step_diff_parts_and_volume() {
    let r = reg();
    let (_d, c) = ctx();
    let a = fx("box.step");
    let b = fx("box_with_hole.step");
    let f = fmt(&r, &a, "step");
    let res = f.diff(&c, &a, &b, &json!({"width": 600})).unwrap();
    let s = &res.summary;
    // Single part on each side under different product names: paired as a rename with the volume change.
    assert_eq!(s["renamed"].as_array().unwrap().len(), 1, "{s}");
    let changed = s["changed"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "{s}");
    let dv = changed[0]["volume"]["delta"].as_f64().unwrap();
    assert!(dv < 0.0 || changed[0]["bbox"].is_object(), "{s}");
    let roles: Vec<_> = res
        .outputs
        .iter()
        .map(|o| o.role.clone().unwrap())
        .collect();
    assert_eq!(roles, ["before", "after"]);
    // Shared camera: both images have the same size.
    assert_eq!(
        png_size(&res.outputs[0].path),
        png_size(&res.outputs[1].path)
    );
    // Self-diff is empty.
    let same = f
        .diff(&c, &a, &a, &json!({"images": false}))
        .unwrap()
        .summary;
    assert_eq!(same["parts"]["unchanged"], 1);
    assert!(same["changed"].as_array().unwrap().is_empty());
}

#[test]
fn step_args_schemas_describe_every_property() {
    let r = reg();
    for id in ["step", "gltf", "obj", "stl", "3mf"] {
        let f = r.get(id).unwrap();
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object");
            for (k, v) in s["properties"].as_object().unwrap() {
                assert!(
                    v["description"].is_string(),
                    "{id} {op:?} {k} lacks a description"
                );
            }
        }
        assert!(!f.info().ops.contains(&Op::Edit));
    }
}

#[test]
fn step_faceted_brep_with_file_colours() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("IDC-Header_2x05_P1.27mm_Vertical.stp");
    let f = fmt(&r, &p, "step");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert!(s.get("mesh_error").is_none(), "{}", s["mesh_error"]);
    assert_eq!(s["brep_solids_defined"], 17);
    assert_eq!(s["part_count"], 17);
    assert_eq!(s["totals"]["watertight"], true, "{}", s["totals"]);
    assert!(s["totals"]["volume"].as_f64().unwrap() > 0.0);
    let parts = s["parts"].as_array().unwrap();
    // KiCad model: a dark body and gold pins from STYLED_ITEM → COLOUR_RGB.
    let colours: std::collections::BTreeSet<&str> =
        parts.iter().filter_map(|p| p["color"].as_str()).collect();
    assert_eq!(parts.iter().filter(|p| p["color"].is_string()).count(), 17);
    assert!(colours.contains("#1f1f1f"), "{colours:?}");
    assert!(colours.len() >= 2, "{colours:?}");
    let res = f.render(&c, &p, &json!({"width": 800})).unwrap();
    let legend = res.summary["legend"].as_array().unwrap();
    assert!(legend.iter().all(|l| l["from_file"] == true));
    let png = res
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Image)
        .unwrap();
    assert_eq!(png_size(&png.path).0, 800);
    let by_part = f
        .render(
            &c,
            &p,
            &json!({"width": 800, "color_by": "part", "glb": false}),
        )
        .unwrap();
    assert_eq!(by_part.summary["legend"][0]["rgb"], "#4e79a7");
}

#[test]
fn step_faceted_without_representation_reports_gap() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("gapped-tetrahedron.stp");
    let s = fmt(&r, &p, "step")
        .inspect(&c, &p, &json!({}))
        .unwrap()
        .summary;
    assert!(s.get("mesh_error").is_none(), "{}", s["mesh_error"]);
    assert_eq!(s["totals"]["triangles"], 4);
    // One corner is 1e-6 mm off: the shell does not close.
    assert_eq!(s["totals"]["watertight"], false);
    assert!(s["totals"]["volume"].is_null());
}

#[test]
fn step_nist_styled_solid_colour() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("nist_ctc_01_asme1_ap242-e1.stp");
    let s = fmt(&r, &p, "step")
        .inspect(&c, &p, &json!({}))
        .unwrap()
        .summary;
    assert!(s["parts"][0]["color"].is_string(), "{}", s["parts"]);
}

// ---------------- glTF ----------------

#[test]
fn gltf_glb_inspect_and_render() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("Box.glb");
    let f = fmt(&r, &p, "gltf");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["container"], "glb");
    assert_eq!(s["totals"]["triangles"], 12);
    assert_eq!(s["counts"]["materials"], 1);
    assert_eq!(s["units"]["length"], "m");
    // Box.glb duplicates vertices per face (for normals): welded it is closed.
    assert_eq!(s["totals"]["watertight"], true, "{s}");
    let v = s["totals"]["volume"].as_f64().unwrap();
    assert!(close(v, 1.0, 1e-5), "{v}");
    let res = f
        .render(&c, &p, &json!({"view": "top", "color_by": "material"}))
        .unwrap();
    assert_eq!(png_size(&res.outputs[0].path).0, 1600);
}

#[test]
fn gltf_embedded_without_indices() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("TriangleWithoutIndices.gltf");
    let f = fmt(&r, &p, "gltf");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["container"], "gltf");
    assert_eq!(s["totals"]["triangles"], 1);
    assert_eq!(s["totals"]["watertight"], false);
    assert!(s["totals"]["volume"].is_null());
    assert_eq!(s["totals"]["boundary_edges"], 3);
}

#[test]
fn gltf_large_engine_assembly() {
    let Some(p) = optional("2CylinderEngine.glb") else {
        return;
    };
    let r = reg();
    let (_d, c) = ctx();
    let f = fmt(&r, &p, "gltf");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert!(s["part_count"].as_u64().unwrap() > 20);
    let res = f.render(&c, &p, &json!({"glb": false})).unwrap();
    assert!(res.outputs[0].path.exists());
}

// ---------------- OBJ ----------------

#[test]
fn obj_inspect_query_materials() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("cornell_box.obj");
    let f = fmt(&r, &p, "obj");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    let mats = s["materials"].as_array().unwrap();
    assert!(mats.len() >= 4, "{mats:?}");
    assert!(s["part_count"].as_u64().unwrap() >= 5);
    // Y-up OBJ is rotated: the box's height (OBJ y) becomes z.
    let z_up = f
        .query(&c, &p, &json!({"group_by": "total"}))
        .unwrap()
        .summary;
    let raw = f
        .query(&c, &p, &json!({"group_by": "total", "y_up": false}))
        .unwrap()
        .summary;
    assert!(close(
        z_up["rows"][0]["size"][2].as_f64().unwrap(),
        raw["rows"][0]["size"][1].as_f64().unwrap(),
        1e-9
    ));
    let by_name = f.query(&c, &p, &json!({"name": "light"})).unwrap().summary;
    assert_eq!(by_name["rows_total"], 1);
    assert!(by_name["rows"][0]["material"].is_string());
}

#[test]
fn obj_render_convert_diff() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("cornell_box.obj");
    let f = fmt(&r, &p, "obj");
    let res = f
        .render(&c, &p, &json!({"color_by": "material", "width": 640}))
        .unwrap();
    assert_eq!(png_size(&res.outputs[0].path).0, 640);
    let obj = f.convert(&c, &p, "obj", &json!({})).unwrap();
    assert!(
        obj.outputs
            .iter()
            .any(|o| o.path.extension().unwrap() == "mtl")
    );
    let d = f
        .diff(&c, &p, &obj.outputs[0].path, &json!({"images": false}))
        .unwrap()
        .summary;
    assert!(d["changed"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!(d["parts"]["added"], 0);
}

// ---------------- STL ----------------

#[test]
fn stl_binary_and_ascii_agree() {
    let r = reg();
    let (_d, c) = ctx();
    let b = fx("bunny_99.stl");
    let a = fx("bunny_99_ascii.stl");
    let fb = fmt(&r, &b, "stl");
    let fa = fmt(&r, &a, "stl");
    let sb = fb.inspect(&c, &b, &json!({})).unwrap().summary;
    let sa = fa.inspect(&c, &a, &json!({})).unwrap().summary;
    assert_eq!(sb["encoding"], "binary");
    assert_eq!(sa["encoding"], "ascii");
    assert_eq!(sb["totals"]["triangles"], 99);
    assert_eq!(sa["totals"]["triangles"], 99);
    // 99 triangles of a bunny: an open patch.
    assert_eq!(sb["totals"]["watertight"], false);
    assert!(sb["totals"]["boundary_edges"].as_u64().unwrap() > 0);
    let d = fb.diff(&c, &b, &a, &json!({"width": 500})).unwrap();
    assert_eq!(d.outputs.len(), 2);
    assert_eq!(
        d.summary["totals"]["triangles"]["before"],
        d.summary["totals"]["triangles"]["after"]
    );
}

#[test]
fn stl_render_and_convert() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("bunny_99.stl");
    let f = fmt(&r, &p, "stl");
    let res = f
        .render(&c, &p, &json!({"view": ["front", "right"]}))
        .unwrap();
    assert_eq!(
        res.outputs
            .iter()
            .filter(|o| o.kind == OutputKind::Image)
            .count(),
        2
    );
    let m = f.convert(&c, &p, "3mf", &json!({})).unwrap();
    let back = fmt(&r, &m.outputs[0].path, "3mf")
        .inspect(&c, &m.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(back["totals"]["triangles"], 99);
}

// ---------------- 3MF ----------------

#[test]
fn threemf_components_and_transforms() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("mesh-composedpart.3mf");
    let f = fmt(&r, &p, "3mf");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["unit"], "millimeter");
    assert!(
        s["part_count"].as_u64().unwrap() >= 2,
        "{}",
        s["part_count"]
    );
    assert!(s["totals"]["triangles"].as_u64().unwrap() > 0);
    let res = f.render(&c, &p, &json!({"width": 900})).unwrap();
    assert_eq!(png_size(&res.outputs[0].path).0, 900);
    let q = f
        .query(&c, &p, &json!({"group_by": "name", "sort_by": "triangles"}))
        .unwrap()
        .summary;
    let rows = q["rows"].as_array().unwrap();
    assert!(
        rows.windows(2)
            .all(|w| w[0]["triangles"].as_u64() >= w[1]["triangles"].as_u64())
    );
}

#[test]
fn threemf_materials_and_small_files() {
    let r = reg();
    let (_d, c) = ctx();
    for name in ["P_XPX_0702_02.3mf", "mesh_vertexcolor-material.3mf"] {
        let p = fx(name);
        let f = fmt(&r, &p, "3mf");
        let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
        assert!(
            s["totals"]["triangles"].as_u64().unwrap() > 0,
            "{name}: {s}"
        );
        let out = f.convert(&c, &p, "stl", &json!({})).unwrap();
        assert!(std::fs::metadata(&out.outputs[0].path).unwrap().len() > 84);
    }
}

#[test]
fn optional_nist_assemblies() {
    for name in [
        "nist_ctc_02_asme1_ap242-e2.stp",
        "nist_ctc_05_asme1_ap242-e1.stp",
    ] {
        let Some(p) = optional(name) else { continue };
        let r = reg();
        let (_d, c) = ctx();
        let s = fmt(&r, &p, "step")
            .inspect(&c, &p, &json!({}))
            .unwrap()
            .summary;
        assert!(s["product_count"].as_u64().unwrap() >= 1, "{name}");
        eprintln!(
            "{name}: parts {} mesh_error {}",
            s["part_count"], s["mesh_error"]
        );
    }
}
