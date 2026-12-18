use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, OutputKind, Registry};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Large public samples kept out of git (OCCT data/iges, pyiges impeller); tests skip when absent.
fn sample(name: &str) -> Option<PathBuf> {
    let dir = std::env::var("IGES_SAMPLES").unwrap_or_else(|_| "/tmp/efr".into());
    let p = Path::new(&dir).join(name);
    p.exists().then_some(p)
}

static IGES: formats_iges::IgesFormat = formats_iges::IgesFormat;

fn fmt() -> &'static dyn Format {
    &IGES
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(120)).unwrap()
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG");
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

#[test]
fn detect_by_content() {
    let mut reg = Registry::new();
    formats_iges::register(&mut reg);
    for f in ["cube-10x10.igs", "sample.igs", "example-arcs.iges"] {
        assert_eq!(reg.detect(&fixture(f)).unwrap().info().id, "iges", "{f}");
    }
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.igs");
    std::fs::write(&p, "hello world\n").unwrap();
    assert_eq!(fmt().sniff(&p, b"hello world\n"), 0);
}

#[test]
fn inspect_brep_cube() {
    let dir = tempfile::tempdir().unwrap();
    let r = fmt()
        .inspect(&ctx(dir.path()), &fixture("cube-10x10.igs"), &Value::Null)
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["units"], "MM");
    assert_eq!(s["global"]["native_system"], "Autodesk Inventor 2019");
    assert_eq!(s["global"]["iges_version"]["name"], "5.3");
    assert_eq!(s["entity_count"], 36);
    let types = s["entity_types"].as_array().unwrap();
    let count = |t: i64| {
        types
            .iter()
            .find(|x| x["type"] == t)
            .map(|x| x["count"].as_i64().unwrap())
            .unwrap_or(0)
    };
    assert_eq!(count(126), 12);
    assert_eq!(count(128), 6);
    assert_eq!(count(186), 1);
    assert_eq!(s["solids"][0]["faces"], 6);
    assert_eq!(s["solids"][0]["face_surface_types"][0]["type"], 128);
    // 10 mm cube: x,z in [-5,5], y in [0,10] (control nets of the planar faces overshoot by 0.01).
    let size = s["bounds"]["size"].as_array().unwrap();
    for (k, want) in [10.0, 10.0, 10.0].iter().enumerate() {
        assert!((size[k].as_f64().unwrap() - want).abs() < 0.1, "{size:?}");
    }
}

#[test]
fn inspect_points_and_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let r = fmt()
        .inspect(&ctx(dir.path()), &fixture("sample.igs"), &Value::Null)
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["categories"]["points"], 4);
    assert!(s["start_section"].as_str().unwrap().contains("ANSYS"));
    assert_eq!(s["bounds"]["min"].as_array().unwrap().len(), 3);
}

#[test]
fn query_filters_and_csv() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let f = fmt();
    let r = f
        .query(
            &c,
            &fixture("cube-10x10.igs"),
            &json!({"types": [128], "include_params": true}),
        )
        .unwrap();
    assert_eq!(r.summary["matched"], 6);
    let row = &r.summary["rows"][0];
    assert_eq!(row["name"], "Rational B-Spline Surface");
    assert_eq!(row["params"][0], 1);
    assert!(
        !row["parents"].as_array().unwrap().is_empty(),
        "128 under a 510 face"
    );
    assert_eq!(row["top_level"], false);
    // DE lookup and top-level selection.
    let r = f
        .query(&c, &fixture("cube-10x10.igs"), &json!({"des": [1]}))
        .unwrap();
    assert_eq!(r.summary["rows"][0]["type"], 186);
    let r = f
        .query(&c, &fixture("cube-10x10.igs"), &json!({"roots_only": true}))
        .unwrap();
    let types: Vec<i64> = r.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["type"].as_i64().unwrap())
        .collect();
    assert!(types.contains(&186) && !types.contains(&128), "{types:?}");
    // Row cap + CSV.
    let mut c2 = ctx(dir.path());
    c2.max_rows = 3;
    let r = f
        .query(&c2, &fixture("cube-10x10.igs"), &json!({"csv": true}))
        .unwrap();
    assert!(r.truncated);
    assert_eq!(r.summary["returned"], 3);
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert_eq!(csv.lines().count(), 37);
    assert!(matches!(
        f.query(&c, &fixture("cube-10x10.igs"), &json!({"types": ["x"]})),
        Err(formats::FmtError::Args(_))
    ));
}

#[test]
fn render_brep_cube_shaded() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let r = fmt()
        .render(&c, &fixture("cube-10x10.igs"), &json!({}))
        .unwrap();
    assert_eq!(r.summary["mode"], "shaded");
    assert_eq!(
        r.summary["drawn"]["surfaces"], 1,
        "one mesh for the 186 solid"
    );
    assert!(r.summary["drawn"]["triangles"].as_u64().unwrap() >= 12);
    let size = r.summary["bounds"]["size"].as_array().unwrap();
    for k in 0..3 {
        assert!(
            (size[k].as_f64().unwrap() - 10.0).abs() < 1e-3,
            "trimmed to the faces: {size:?}"
        );
    }
    keep(&r.outputs);
    let png = r
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Image)
        .unwrap();
    assert_eq!(png_size(&png.path).0, 1600);
    assert!(r.outputs.iter().any(|o| o.kind == OutputKind::Model3d));
}

#[test]
fn render_curves_wireframe() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let r = fmt()
        .render(
            &c,
            &fixture("example-arcs.iges"),
            &json!({"views": ["top", "iso"], "width": 800}),
        )
        .unwrap();
    assert_eq!(r.summary["mode"], "wireframe");
    assert!(
        r.summary["drawn"]["curves"].as_u64().unwrap() >= 3,
        "{}",
        r.summary
    );
    let pngs: Vec<_> = r
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .collect();
    keep(&r.outputs);
    assert_eq!(pngs.len(), 2);
    assert_eq!(png_size(&pngs[0].path).0, 800);
    assert!(r.outputs.iter().any(|o| o.kind == OutputKind::Svg));
    // Points-only file renders as dots.
    let r = fmt()
        .render(&c, &fixture("sample.igs"), &json!({}))
        .unwrap();
    assert_eq!(r.summary["drawn"]["points"], 4);
}

#[test]
fn convert_all_targets() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let f = fmt();
    let cube = fixture("cube-10x10.igs");
    let r = f.convert(&c, &cube, "stl", &Value::Null).unwrap();
    let b = std::fs::read(&r.outputs[0].path).unwrap();
    let n = u32::from_le_bytes(b[80..84].try_into().unwrap()) as usize;
    assert!(n >= 12);
    assert_eq!(b.len(), 84 + 50 * n);
    let r = f.convert(&c, &cube, "glb", &Value::Null).unwrap();
    assert_eq!(&std::fs::read(&r.outputs[0].path).unwrap()[..4], b"glTF");
    let r = f.convert(&c, &cube, "obj", &Value::Null).unwrap();
    let obj = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(obj.lines().any(|l| l.starts_with("f ")));
    let r = f.convert(&c, &cube, "json", &Value::Null).unwrap();
    let j: Value = serde_json::from_slice(&std::fs::read(&r.outputs[0].path).unwrap()).unwrap();
    assert_eq!(j["entities"].as_array().unwrap().len(), 36);
    assert_eq!(j["global"]["units"]["name"], "MM");
    let r = f.convert(&c, &cube, "csv", &Value::Null).unwrap();
    assert_eq!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .lines()
            .count(),
        37
    );
    let r = f
        .convert(
            &c,
            &fixture("example-arcs.iges"),
            "svg",
            &json!({"view": "top"}),
        )
        .unwrap();
    let svg = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(svg.contains("<polyline"));
    // Curves-only file: OBJ keeps polylines, STL refuses.
    let r = f
        .convert(&c, &fixture("example-arcs.iges"), "obj", &Value::Null)
        .unwrap();
    assert!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .lines()
            .any(|l| l.starts_with("l "))
    );
    assert!(
        f.convert(&c, &fixture("example-arcs.iges"), "stl", &Value::Null)
            .is_err()
    );
    assert!(f.convert(&c, &cube, "dxf", &Value::Null).is_err());
}

#[test]
fn edit_units_levels_colors_roundtrip_and_diff() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let f = fmt();
    let src = dir.path().join("cube.igs");
    std::fs::copy(fixture("cube-10x10.igs"), &src).unwrap();
    let orig = std::fs::read(&src).unwrap();
    let r = f
        .edit(&c, &src, &json!({"units": "IN", "where": {"types": [128]}, "set_level": 7, "set_color": "red", "author": "theuth"}))
        .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), orig, "input untouched");
    let out = r.outputs[0].path.clone();
    assert_eq!(out, dir.path().join("cube.edited.igs"));
    assert_eq!(r.summary["verified"]["units"], "IN");
    // Every line is 80 columns.
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.lines().all(|l| l.len() == 80), "fixed width");
    let i = f.inspect(&c, &out, &Value::Null).unwrap().summary;
    assert_eq!(i["units"], "IN");
    assert_eq!(i["global"]["author"], "theuth");
    let size = i["bounds"]["size"][0].as_f64().unwrap();
    assert!(
        (size - 10.0 / 25.4).abs() < 0.01,
        "geometry converted to inches: {size}"
    );
    let q = f.query(&c, &out, &json!({"levels": [7]})).unwrap();
    assert_eq!(q.summary["matched"], 6);
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["type"] == 128 && r["color"] == 2)
    );
    // Rendering the edited file still works (P pointers rewritten correctly).
    let rr = f.render(&c, &out, &json!({"width": 600})).unwrap();
    assert_eq!(rr.summary["mode"], "shaded");

    // Diff original vs edited.
    let d = f.diff(&c, &src, &out, &json!({"width": 800})).unwrap();
    let s = &d.summary;
    assert_eq!(s["identical"], false);
    assert!(
        s["global_changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "units_name" && g["after"] == "IN")
    );
    assert_eq!(s["by_de"]["added"], 0);
    assert!(s["by_de"]["changed"].as_u64().unwrap() >= 6);
    let ch = s["by_de"]["changed_list"].as_array().unwrap();
    let s128 = ch.iter().find(|x| x["type"] == 128).unwrap();
    assert!(
        s128["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["field"] == "level" && c["after"] == 7)
    );
    keep(&d.outputs);
    let roles: Vec<_> = d.outputs.iter().filter_map(|o| o.role.clone()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    // Identical files diff clean.
    let d = f.diff(&c, &src, &src, &json!({"images": false})).unwrap();
    assert_eq!(d.summary["identical"], true);

    // Relabel only + explicit out.
    let out2 = dir.path().join("relabel.igs");
    f.edit(
        &c,
        &src,
        &json!({"units": "M", "convert_geometry": false, "out": out2}),
    )
    .unwrap();
    let i = f.inspect(&c, &out2, &Value::Null).unwrap().summary;
    assert_eq!(i["units"], "M");
    assert!((i["bounds"]["size"][0].as_f64().unwrap() - 10.0).abs() < 0.1);
    assert!(f.edit(&c, &src, &json!({})).is_err());
    assert!(f.edit(&c, &src, &json!({"units": "furlong"})).is_err());
}

#[test]
fn trimmed_surfaces_occt_bearing() {
    let Some(p) = sample("bearing.iges") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let r = fmt().render(&c, &p, &json!({})).unwrap();
    let d = &r.summary["drawn"];
    assert!(d["surfaces"].as_u64().unwrap() >= 200, "{d}");
    assert!(d["triangles"].as_u64().unwrap() > 10_000);
    let i = fmt().inspect(&c, &p, &Value::Null).unwrap();
    assert!(i.summary["categories"]["surfaces"].as_u64().unwrap() >= 426);
    if let Ok(keep) = std::env::var("IGES_KEEP") {
        for o in &r.outputs {
            std::fs::copy(&o.path, Path::new(&keep).join(o.path.file_name().unwrap())).unwrap();
        }
    }
}

#[test]
fn trimmed_surfaces_impeller_and_hammer() {
    for name in ["impeller.igs", "hammer.iges"] {
        let Some(p) = sample(name) else { continue };
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let r = fmt().render(&c, &p, &json!({"width": 1200})).unwrap();
        assert_eq!(r.summary["mode"], "shaded", "{name}");
        eprintln!("{name}: {}", r.summary["drawn"]);
        // Every trimmed surface (incl. 120 revolutions trimmed in IGES parameter space) is trimmed, not drawn whole.
        assert_eq!(r.summary["drawn"]["drawn_untrimmed"], 0, "{name}");
        assert!(
            r.summary["drawn"]["surfaces"].as_u64().unwrap() >= 40,
            "{name}: {}",
            r.summary
        );
        if let Ok(keep) = std::env::var("IGES_KEEP") {
            for o in &r.outputs {
                std::fs::copy(&o.path, Path::new(&keep).join(o.path.file_name().unwrap())).unwrap();
            }
        }
    }
}

#[test]
fn deadline_is_respected() {
    let dir = tempfile::tempdir().unwrap();
    let c = Ctx::new(dir.path().join("o"), Duration::ZERO).unwrap();
    assert!(matches!(
        fmt().render(&c, &fixture("cube-10x10.igs"), &json!({})),
        Err(formats::FmtError::Timeout)
    ));
}

/// Copy outputs to `$IGES_KEEP` for eyeballing.
fn keep(outputs: &[formats::Output]) {
    if let Ok(dir) = std::env::var("IGES_KEEP") {
        for o in outputs {
            std::fs::copy(&o.path, Path::new(&dir).join(o.path.file_name().unwrap())).unwrap();
        }
    }
}
