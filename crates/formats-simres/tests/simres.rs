//! Real-file tests for Exodus II, CGNS (HDF5) and OpenFOAM. Fixture origins: tests/fixtures/SOURCES.md.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Registry};
use serde_json::{Value, json};

fn fx(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(p)
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap()
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_simres::register(&mut r);
    r
}

fn fmt<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

fn png_dims(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG", "{} is not a PNG", p.display());
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

fn var_names(s: &Value) -> Vec<String> {
    s["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap().to_string())
        .collect()
}

/// sqnz_s.hdf.cgns ships gzip-compressed; unpack into the temp dir.
fn sqnz(dir: &tempfile::TempDir) -> PathBuf {
    use std::io::Read;
    let gz = std::fs::read(fx("cgns/sqnz_s.hdf.cgns.gz")).unwrap();
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&gz[..])
        .read_to_end(&mut out)
        .unwrap();
    let p = dir.path().join("sqnz_s.hdf.cgns");
    std::fs::write(&p, out).unwrap();
    p
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let t = dst.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

// ------------------------------------------------------------------ detection

#[test]
fn detects_each_flavour() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    assert_eq!(
        r.detect(&fx("exodus/disk_out_ref.ex2")).unwrap().info().id,
        "exodus"
    );
    assert_eq!(
        r.detect(&fx("exodus/simple_diffusion_out.e"))
            .unwrap()
            .info()
            .id,
        "exodus"
    );
    assert_eq!(
        r.detect(&fx("exodus/biplane_rms_pressure_bs.exo"))
            .unwrap()
            .info()
            .id,
        "exodus"
    );
    assert_eq!(r.detect(&sqnz(&d)).unwrap().info().id, "cgns");
    assert_eq!(
        r.detect(&fx("openfoam/cavity/case.foam"))
            .unwrap()
            .info()
            .id,
        "openfoam"
    );
    assert_eq!(
        r.detect(&fx("openfoam/cavity/system/controlDict"))
            .unwrap()
            .info()
            .id,
        "openfoam"
    );
    for f in r.list() {
        for op in f.ops {
            let s = r.get(f.id).unwrap().args_schema(*op);
            assert_eq!(s["type"], "object", "{} {op:?}", f.id);
            assert!(
                s["properties"].as_object().is_some_and(|p| !p.is_empty()),
                "{} {op:?} schema has no properties",
                f.id
            );
        }
    }
}

// ------------------------------------------------------------------ Exodus

#[test]
fn exodus_inspect_classic_64bit_and_netcdf4() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let ex = fmt(&r, "exodus");

    let s = ex
        .inspect(&c, &fx("exodus/disk_out_ref.ex2"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["meta"]["flavour"], "netcdf-classic");
    assert_eq!(s["mesh"]["nodes"], 8499);
    assert!(s["mesh"]["cells"].as_u64().unwrap() > 7000);
    let names = var_names(&s);
    assert!(names.iter().any(|n| n == "Temp"), "{names:?}");
    assert!(!s["sets"].as_array().unwrap().is_empty());

    let s = ex
        .inspect(&c, &fx("exodus/simple_diffusion_out.e"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["meta"]["flavour"], "netcdf-64bit-offset");
    assert_eq!(var_names(&s), vec!["u"]);
    let set_names: Vec<&str> = s["sets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert!(
        set_names.contains(&"left") && set_names.contains(&"right"),
        "{set_names:?}"
    );

    let s = ex
        .inspect(&c, &fx("exodus/biplane_rms_pressure_bs.exo"), &json!({}))
        .unwrap()
        .summary;
    assert!(
        s["meta"]["flavour"]
            .as_str()
            .unwrap()
            .starts_with("netcdf4")
    );
    assert!(s["mesh"]["nodes"].as_u64().unwrap() > 0);
    // Side-set variables only (RMS pressure on side sets).
    let sv = s["set_variables"].as_array().unwrap();
    assert!(sv.iter().all(|v| v["kind"] == "side_set"));
    let name = sv[0]["name"].as_str().unwrap();
    let q = ex
        .query(
            &c,
            &fx("exodus/biplane_rms_pressure_bs.exo"),
            &json!({"var": name}),
        )
        .unwrap()
        .summary;
    assert!(q["stats"]["count"].as_u64().unwrap() > 0, "{q}");
    assert_eq!(q["location"], "side_set");
}

#[test]
fn exodus_query_sets_boxes_and_history() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let ex = fmt(&r, "exodus");
    let f = fx("exodus/simple_diffusion_out.e");
    // Dirichlet BCs of the MOOSE test: u = 0 on "left", u = 1 on "right".
    let left = ex
        .query(&c, &f, &json!({"var": "u", "set": "left"}))
        .unwrap()
        .summary;
    assert!(left["stats"]["count"].as_u64().unwrap() > 1);
    assert!(left["stats"]["max"].as_f64().unwrap().abs() < 1e-9);
    let right = ex
        .query(&c, &f, &json!({"var": "u", "set": "right"}))
        .unwrap()
        .summary;
    assert!((right["stats"]["min"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    // Box over the left half: values between 0 and 0.5 + slack.
    let bx = ex
        .query(
            &c,
            &f,
            &json!({"var": "u", "box": {"min": [0, 0, -1], "max": [0.25, 1, 1]}, "sort": "desc"}),
        )
        .unwrap();
    let st = &bx.summary["stats"];
    assert!(st["max"].as_f64().unwrap() <= 0.3, "{st}");
    let rows = bx.summary["rows"].as_array().unwrap();
    assert!(rows.len() > 2);
    let v0: f64 = rows[0][4].as_str().unwrap().parse().unwrap();
    let v1: f64 = rows[1][4].as_str().unwrap().parse().unwrap();
    assert!(v0 >= v1, "sorted descending");

    // Transient file: time history of the whole field.
    let t = fx("exodus/simple_transient_diffusion_out.e");
    let h = ex
        .query(&c, &t, &json!({"var": "u", "all_steps": true}))
        .unwrap()
        .summary;
    assert!(h["row_count"].as_u64().unwrap() > 2);
    // Max grows over time from the zero initial condition.
    let rows = h["rows"].as_array().unwrap();
    let first_max: f64 = rows[0][4].as_str().unwrap().parse().unwrap_or(0.0);
    let last_max: f64 = rows.last().unwrap()[4].as_str().unwrap().parse().unwrap();
    assert!(last_max >= first_max);

    // Element (cell) variable on disk_out_ref is absent; nodal query with ids + CSV output for large selections.
    let q = ex
        .query(&c, &fx("exodus/disk_out_ref.ex2"), &json!({"var": "Temp"}))
        .unwrap();
    assert_eq!(q.summary["selected"], 8499);
    assert!(q.truncated);
    assert_eq!(q.outputs.len(), 1);
    assert!(q.outputs[0].path.exists());
}

#[test]
fn exodus_render_convert_diff() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let ex = fmt(&r, "exodus");
    let f = fx("exodus/disk_out_ref.ex2");
    let res = ex.render(&c, &f, &json!({"var": "Temp"})).unwrap();
    assert_eq!(png_dims(&res.outputs[0].path).0, 1600);
    assert!(res.outputs[1].path.extension().unwrap() == "glb");
    assert!(res.summary["triangles"].as_u64().unwrap() > 1000);
    let blocks = ex
        .render(
            &c,
            &fx("exodus/biplane_rms_pressure_bs.exo"),
            &json!({"view": "top", "glb": false}),
        )
        .unwrap();
    assert_eq!(blocks.outputs.len(), 1);

    for to in ["csv", "json", "vtu", "glb"] {
        let out = ex.convert(&c, &f, to, &json!({})).unwrap();
        let p = &out.outputs[0].path;
        assert!(std::fs::metadata(p).unwrap().len() > 1000, "{to}");
        if to == "vtu" {
            let t = std::fs::read_to_string(p).unwrap();
            assert!(t.contains(r#"NumberOfPoints="8499""#));
            assert!(t.contains(r#"Name="Temp""#));
        }
        if to == "csv" {
            let t = std::fs::read_to_string(p).unwrap();
            assert_eq!(t.lines().count(), 8500);
            assert!(t.lines().next().unwrap().contains("Temp"));
        }
    }

    // Same mesh, steady vs transient result.
    let a = fx("exodus/simple_diffusion_out.e");
    let b = fx("exodus/simple_transient_diffusion_out.e");
    let df = ex.diff(&c, &a, &b, &json!({})).unwrap();
    let s = &df.summary;
    assert_eq!(s["variables"][0]["var"], "u");
    assert!(!s["variables"][0]["steps"].as_array().unwrap().is_empty());
    let roles: Vec<_> = df.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    assert_eq!(png_dims(&df.outputs[0].path), png_dims(&df.outputs[1].path));
}

// ------------------------------------------------------------------ CGNS

#[test]
fn cgns_structured_multizone() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let cg = fmt(&r, "cgns");
    let f = sqnz(&d);
    let s = cg.inspect(&c, &f, &json!({})).unwrap().summary;
    let zones = s["meta"]["zones"].as_array().unwrap();
    assert_eq!(zones.len(), 12, "12-block constricting channel");
    assert!(zones.iter().all(|z| z["type"] == "Structured"));
    assert!(s["mesh"]["cells"].as_u64().unwrap() > 1000);
    assert!(
        s["sets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "bc")
    );
    let png = cg.render(&c, &f, &json!({})).unwrap();
    assert_eq!(png_dims(&png.outputs[0].path).0, 1600);
    let vtu = cg.convert(&c, &f, "vtu", &json!({})).unwrap();
    let t = std::fs::read_to_string(&vtu.outputs[0].path).unwrap();
    assert!(t.contains("UnstructuredGrid"));
    // Diffing a file with itself: no mesh changes.
    let df = cg
        .diff(&c, &f, &f, &json!({"images": false}))
        .unwrap()
        .summary;
    assert_eq!(df["mesh"]["same_topology"], true);
    assert_eq!(df["mesh"]["nodes_moved"], 0);
    if !s["variables"].as_array().unwrap().is_empty() {
        let v = s["variables"][0]["name"].as_str().unwrap();
        let q = cg.query(&c, &f, &json!({"var": v})).unwrap().summary;
        assert!(q["stats"]["count"].as_u64().unwrap() > 0);
    } else {
        assert!(cg.query(&c, &f, &json!({"var": "Density"})).is_err());
    }
}

/// Larger public CGNS samples (cgns.github.io/cgns-archives): unstructured YF-17 with solution, structured bump with
/// cell-centred solution. Skipped when absent.
#[test]
fn cgns_large_samples_when_present() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let cg = fmt(&r, "cgns");
    for name in ["yf17_hdf5.cgns", "bump_hdf5.cgns", "multi_hdf5.cgns"] {
        let p = Path::new("/tmp/simres-dl").join(name);
        if !p.exists() {
            eprintln!("skip {name}: not downloaded");
            continue;
        }
        let s = cg.inspect(&c, &p, &json!({})).unwrap().summary;
        let vars = var_names(&s);
        assert!(!vars.is_empty(), "{name}: has a flow solution");
        let v = &vars[0];
        let q = cg.query(&c, &p, &json!({"var": v})).unwrap().summary;
        assert!(q["stats"]["count"].as_u64().unwrap() > 0, "{name}");
        let res = cg.render(&c, &p, &json!({"var": v})).unwrap();
        assert!(png_dims(&res.outputs[0].path).1 > 300);
    }
}

// ------------------------------------------------------------------ OpenFOAM

#[test]
fn openfoam_cavity_inspect_query_render_convert() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let of = fmt(&r, "openfoam");
    let case = fx("openfoam/cavity");
    let s = of.inspect(&c, &case, &json!({})).unwrap().summary;
    assert_eq!(s["mesh"]["cells"], 400);
    assert_eq!(s["mesh"]["nodes"], 882);
    assert_eq!(s["time"]["steps"], 6);
    assert_eq!(s["time"]["last"], 2.5);
    assert_eq!(s["meta"]["controlDict"]["endTime"], "2.5");
    let names = var_names(&s);
    assert!(
        names.contains(&"p".to_string()) && names.contains(&"U".to_string()),
        "{names:?}"
    );
    let patches: Vec<(&str, &str)> = s["sets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["name"].as_str().unwrap(), x["type"].as_str().unwrap()))
        .collect();
    assert_eq!(
        patches,
        vec![
            ("movingWall", "wall"),
            ("fixedWalls", "wall"),
            ("frontAndBack", "empty")
        ]
    );

    // Lid velocity is the movingWall boundary value (1 0 0).
    let q = of
        .query(
            &c,
            &case,
            &json!({"var": "U", "set": "movingWall", "component": "x"}),
        )
        .unwrap()
        .summary;
    assert_eq!(q["location"], "patch_face");
    assert_eq!(q["stats"]["count"], 20);
    assert_eq!(q["stats"]["min"], 1.0);
    // Cell values over time, in a box.
    let q = of
        .query(
            &c,
            &case,
            &json!({"var": "p", "time": 0.5, "box": {"min": [0, 0, -1], "max": [0.05, 0.05, 1]}}),
        )
        .unwrap()
        .summary;
    assert_eq!(q["step"], 1);
    assert_eq!(q["selected"], 100);
    // phi is a surface field: listed, not a cell variable.
    assert!(of.query(&c, &case, &json!({"var": "phi"})).is_err());

    let res = of
        .render(&c, &fx("openfoam/cavity/case.foam"), &json!({"var": "U"}))
        .unwrap();
    assert_eq!(res.summary["view"], "top");
    assert_eq!(png_dims(&res.outputs[0].path).0, 1600);

    let vtu = of.convert(&c, &case, "vtu", &json!({"step": -1})).unwrap();
    let t = std::fs::read_to_string(&vtu.outputs[0].path).unwrap();
    assert!(t.contains(r#"Name="faces""#) && t.contains(r#"Name="U" NumberOfComponents="3""#));
    let csv = of.convert(&c, &case, "csv", &json!({"var": "U"})).unwrap();
    let t = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    assert_eq!(t.lines().count(), 401);
    assert!(t.lines().next().unwrap().contains("U_magnitude"));
}

#[test]
fn openfoam_binary_mesh_and_fields() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let of = fmt(&r, "openfoam");
    let case = fx("openfoam/bin_box");
    let s = of.inspect(&c, &case, &json!({})).unwrap().summary;
    assert_eq!(s["meta"]["mesh_format"], "binary");
    let cells = s["mesh"]["cells"].as_u64().unwrap();
    assert!(cells > 0);
    let q = of
        .query(&c, &case, &json!({"var": "alpha"}))
        .unwrap()
        .summary;
    assert_eq!(q["stats"]["count"].as_u64().unwrap(), cells);
    let u = of
        .query(&c, &case, &json!({"var": "U", "component": "magnitude"}))
        .unwrap()
        .summary;
    assert!(u["stats"]["max"].as_f64().unwrap() > 0.0);
    let res = of
        .render(&c, &case, &json!({"var": "alpha", "glb": false}))
        .unwrap();
    assert_eq!(png_dims(&res.outputs[0].path).0, 1600);
}

#[test]
fn openfoam_diff_and_edit() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let of = fmt(&r, "openfoam");
    let case = fx("openfoam/cavity");
    // "b": the same case with the last time directory replaced by an earlier solution.
    let b = d.path().join("cavity_b");
    copy_dir(&case, &b);
    std::fs::remove_dir_all(b.join("2.5")).unwrap();
    copy_dir(&case.join("0.5"), &b.join("2.5"));
    let df = of.diff(&c, &case, &b, &json!({"var": "p"})).unwrap();
    let p = df.summary["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["var"] == "p")
        .unwrap();
    let steps = p["steps"].as_array().unwrap();
    let last = steps.iter().find(|s| s["step"] == 5).unwrap();
    assert!(last["max_abs_diff"]["value"].as_f64().unwrap() > 0.0);
    assert!(last["changed"].as_u64().unwrap() > 0);
    let first = steps.iter().find(|s| s["step"] == 1).unwrap();
    assert_eq!(first["max_abs_diff"]["value"], 0.0);
    assert_eq!(df.outputs.len(), 2);
    assert_eq!(df.outputs[0].role.as_deref(), Some("before"));

    // Edit a copy; the fixture stays untouched.
    let before = std::fs::read(case.join("system/controlDict")).unwrap();
    let out = d.path().join("edited");
    let e = of
        .edit(&c, &case, &json!({"end_time": 5, "delta_t": 0.0025, "patch_types": {"fixedWalls": "patch"}, "out": out.to_str().unwrap()}))
        .unwrap();
    assert_eq!(
        std::fs::read(case.join("system/controlDict")).unwrap(),
        before
    );
    assert_eq!(e.outputs.len(), 2);
    let s = of
        .inspect(&c, &out, &json!({"ranges": false}))
        .unwrap()
        .summary;
    assert_eq!(s["meta"]["controlDict"]["endTime"], "5");
    assert_eq!(s["meta"]["controlDict"]["deltaT"], "0.0025");
    assert_eq!(s["sets"][1]["type"], "patch");
    assert_eq!(
        s["time"]["steps"], 1,
        "only the initial-condition directory is copied"
    );
    let changes = e.summary["changes"].as_array().unwrap();
    assert!(
        changes
            .iter()
            .any(|c| c["key"] == "endTime" && c["old"] == "2.5")
    );
    assert!(
        changes
            .iter()
            .any(|c| c["patch"] == "fixedWalls" && c["old"] == "wall")
    );
}
