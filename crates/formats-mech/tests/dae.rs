//! COLLADA import on a hand-written fixture: Y-up centimetres, node hierarchy, triangles + polylist, colours.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, OutputKind, Registry};
use serde_json::json;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dae")
        .join(name)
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

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG", "{} is not a PNG", p.display());
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    (w, h)
}

#[test]
fn dae_inspect_hierarchy_units_colours() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("two_parts.dae");
    let f = fmt(&r, &p, "dae");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["up_axis"], "Y (converted to Z-up)");
    assert_eq!(s["unit"]["name"], "centimeter");
    assert_eq!(s["units"]["length"], "m");
    assert_eq!(s["asset"]["authoring_tool"], "theuth hand-written");
    assert_eq!(s["counts"]["geometries"], 2);
    assert_eq!(s["counts"]["materials"], 2);
    assert_eq!(s["counts"]["nodes"], 3);
    assert_eq!(s["part_count"], 2);
    let t = &s["totals"];
    assert_eq!(t["vertices"], 16);
    assert_eq!(t["triangles"], 24);
    assert_eq!(t["watertight"], true);
    // Y-up cm: cube x 10..11, y 0..1, z 0..1; box x 0..2, y 5..7, z 0..2 → Z-up (x,-z,y) in metres.
    let lo: Vec<f64> = t["bbox_min"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let hi: Vec<f64> = t["bbox_max"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    for (a, b) in lo.iter().zip([0.0, -0.02, 0.0]) {
        assert!(close(*a, b), "{lo:?}");
    }
    for (a, b) in hi.iter().zip([0.11, 0.0, 0.07]) {
        assert!(close(*a, b), "{hi:?}");
    }
    let parts = s["parts"].as_array().unwrap();
    let red = parts
        .iter()
        .find(|p| p["material"] == "Red")
        .expect("red part");
    assert_eq!(red["color"], "#ff0000");
    assert_eq!(red["triangles"], 12);
    let blue = parts
        .iter()
        .find(|p| p["material"] == "Blue")
        .expect("blue part");
    assert_eq!(blue["color"], "#0000ff");
    assert_eq!(blue["triangles"], 12);
    assert!(close(blue["volume"].as_f64().unwrap(), 8e-6), "{blue}");
    let mats = s["materials"].as_array().unwrap();
    assert_eq!(mats.len(), 2);
    assert_eq!(mats[0]["color"], json!([1.0, 0.0, 0.0, 1.0]));
    let h = s["hierarchy"].as_array().unwrap();
    let child = h.iter().find(|n| n["name"] == "Child").unwrap();
    assert_eq!(child["parent"], "Parent");
    assert_eq!(child["type"], "node");
    assert!(
        h.iter()
            .any(|n| n["name"] == "BoxNode" && n["parent"].is_null())
    );
}

#[test]
fn dae_render_and_convert_glb() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("two_parts.dae");
    let f = fmt(&r, &p, "dae");
    let res = f.render(&c, &p, &json!({"width": 400})).unwrap();
    let png = res
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Image)
        .unwrap();
    assert_eq!(png_size(&png.path).0, 400);
    let res = f.convert(&c, &p, "glb", &json!({})).unwrap();
    let b = std::fs::read(&res.outputs[0].path).unwrap();
    assert_eq!(&b[..4], b"glTF");
}

#[test]
fn dae_malformed_is_parse_error() {
    let r = reg();
    let (d, c) = ctx();
    let p = d.path().join("bad.dae");
    std::fs::write(&p, "<?xml version=\"1.0\"?>\n<COLLADA version=\"1.4.1\"><asset><unit meter=\"x\"/></asset><library_geometries>").unwrap();
    let f = fmt(&r, &p, "dae");
    assert!(matches!(
        f.inspect(&c, &p, &json!({})),
        Err(FmtError::Parse(_))
    ));
}
