//! OpenUSD import: hand-written usda stages, a usdz package and a usdc crate written from them with `openusd`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, OutputKind, Registry};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/usd")
        .join(name)
}

fn setup() -> (Registry, tempfile::TempDir, Ctx) {
    let mut r = Registry::new();
    formats_mech::register(&mut r);
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap();
    (r, dir, ctx)
}

fn usd<'a>(r: &'a Registry, p: &Path) -> &'a dyn Format {
    let f = r
        .detect(p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    assert_eq!(f.info().id, "usd", "{}", p.display());
    f
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn vec3(v: &Value) -> [f64; 3] {
    let a = v.as_array().unwrap_or_else(|| panic!("not an array: {v}"));
    [
        a[0].as_f64().unwrap(),
        a[1].as_f64().unwrap(),
        a[2].as_f64().unwrap(),
    ]
}

fn assert_vec(v: &Value, want: [f64; 3], tol: f64) {
    let got = vec3(v);
    assert!(
        (0..3).all(|i| close(got[i], want[i], tol)),
        "{got:?} != {want:?}"
    );
}

fn part<'a>(s: &'a Value, key: &str) -> &'a Value {
    s["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"].as_str().unwrap().contains(key))
        .unwrap_or_else(|| panic!("no part {key}: {s}"))
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG");
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

/// The Y-up, centimetre `scene.usda` read back in Z-up metres: a red 20 cm cube translated 1 m along X and a blue
/// sphere of radius 5 cm raised 50 cm (Y-up, so +Z after conversion); the invisible cube and the curve are left out.
fn check_scene(s: &Value) {
    assert_eq!(s["units"]["length"], "m", "{s}");
    assert!(s["up_axis"].as_str().unwrap().starts_with('Y'), "{s}");
    assert_eq!(s["meters_per_unit"], 0.01);
    assert_eq!(s["unit"]["name"], "centimeters");
    assert_eq!(s["default_prim"], "World");
    assert_eq!(s["part_count"], 2, "{s}");
    assert_eq!(s["counts"]["meshes"], 1);
    assert_eq!(s["counts"]["gprims"], 1);
    assert_eq!(s["counts"]["by_type"]["Cube"], 1);
    assert_eq!(s["skipped"]["BasisCurves"], 1, "{s}");
    // 8 + 12 for the cube; a 32 × 16 UV sphere has 15 rings of 32 plus two poles, 2·32 + 14·64 triangles.
    assert_eq!(s["totals"]["vertices"], 8 + 15 * 32 + 2);
    assert_eq!(s["totals"]["triangles"], 12 + 64 + 14 * 64);
    assert_vec(&s["totals"]["bbox_min"], [-0.05, -0.1, -0.1], 1e-6);
    assert_vec(&s["totals"]["bbox_max"], [1.1, 0.1, 0.55], 1e-6);

    let cube = part(s, "/World/Body/Box");
    assert_eq!(cube["color"], "#ff0000");
    assert_eq!(cube["watertight"], true);
    assert!(
        close(cube["volume"].as_f64().unwrap(), 0.008, 1e-9),
        "{cube}"
    );
    assert_vec(&cube["bbox_min"], [0.9, -0.1, -0.1], 1e-6);
    let ball = part(s, "/World/Ball");
    assert_eq!(ball["color"], "#0000ff");
    assert_eq!(ball["watertight"], true);
    assert!(ball["volume"].as_f64().unwrap() > 0.0);
    assert_vec(&ball["bbox_min"], [-0.05, -0.05, 0.45], 1e-6);

    let h = s["hierarchy"].as_array().unwrap();
    let box_row = h
        .iter()
        .find(|r| r["path"] == "/World/Body/Box")
        .unwrap_or_else(|| panic!("{s}"));
    assert_eq!(box_row["parent"], "/World/Body");
    assert_eq!(box_row["type"], "Mesh");
    assert!(h.iter().any(|r| r["path"] == "/World/Hidden"));
}

#[test]
fn usda_inspect_render_convert() {
    let (r, _d, c) = setup();
    let p = fx("scene.usda");
    let f = usd(&r, &p);
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    check_scene(&s);
    assert_eq!(s["encoding"], "usda (text)");
    assert!(
        s["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("invisible")),
        "{s}"
    );

    let res = f.render(&c, &p, &json!({"width": 640})).unwrap();
    let png = res
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Image)
        .unwrap();
    assert_eq!(png_size(&png.path).0, 640);

    let glb = f.convert(&c, &p, "glb", &json!({})).unwrap();
    let bytes = std::fs::read(&glb.outputs[0].path).unwrap();
    assert!(bytes.starts_with(b"glTF"));
}

#[test]
fn usdz_package_is_read() {
    let (r, d, c) = setup();
    let p = d.path().join("scene.usdz");
    let mut w = openusd::usdz::ArchiveWriter::create(&p).unwrap();
    w.add_layer("scene.usda", &std::fs::read(fx("scene.usda")).unwrap())
        .unwrap();
    w.finish().unwrap();
    let f = usd(&r, &p);
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    check_scene(&s);
    assert_eq!(s["encoding"], "usdz (package)");
    // Content sniffing alone (no extension) still finds the package.
    let bare = d.path().join("package.bin");
    std::fs::copy(&p, &bare).unwrap();
    assert_eq!(r.detect(&bare).unwrap().info().id, "usd");
}

#[test]
fn usdc_roundtrip_is_read() {
    let (r, d, c) = setup();
    let layer = openusd::sdf::Layer::open(fx("scene.usda").to_str().unwrap()).unwrap();
    for name in ["scene.usdc", "scene_crate.usd"] {
        let p = d.path().join(name);
        layer.export(p.to_str().unwrap()).unwrap();
        assert!(
            std::fs::read(&p).unwrap().starts_with(b"PXR-USDC"),
            "{name}"
        );
        let f = usd(&r, &p);
        let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
        check_scene(&s);
        assert_eq!(s["encoding"], "usdc (binary crate)");
    }
}

/// Z-up millimetres: a two-face mesh split by `materialBind` GeomSubsets into green and blue parts, two instances
/// of a 4 mm cube prototype (one mirrored), and a guide cylinder that is left out.
#[test]
fn materials_subsets_and_instances() {
    let (r, _d, c) = setup();
    let p = fx("materials.usda");
    let f = usd(&r, &p);
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["units"]["length"], "mm", "{s}");
    assert_eq!(s["up_axis"], "Z");
    assert_eq!(s["part_count"], 4, "{s}");
    assert_eq!(s["counts"]["materials"], 2);
    assert_eq!(s["counts"]["instances"], 2);

    let left = part(&s, "/Root/Slab/Left");
    assert_eq!(left["color"], "#00ff00");
    assert_eq!(left["material"], "Green");
    assert_eq!(left["triangles"], 2);
    assert_vec(&left["bbox_max"], [10.0, 10.0, 0.0], 1e-9);
    let right = part(&s, "/Root/Slab/Right");
    assert_eq!(right["color"], "#0000ff");
    assert_vec(&right["bbox_min"], [10.0, 0.0, 0.0], 1e-9);

    for (key, x) in [("/Root/InstA/Box", 100.0), ("/Root/InstB/Box", 200.0)] {
        let b = part(&s, key);
        assert_eq!(b["watertight"], true, "{b}");
        // A mirrored instance is re-wound, so its volume stays positive.
        assert!(close(b["volume"].as_f64().unwrap(), 64.0, 1e-9), "{b}");
        assert_vec(&b["bbox_min"], [x - 2.0, -2.0, -2.0], 1e-9);
    }
    assert_vec(&s["totals"]["bbox_max"], [202.0, 10.0, 2.0], 1e-9);
    let mats = s["materials"].as_array().unwrap();
    assert!(
        mats.iter()
            .any(|m| m["name"] == "Blue" && m["color"][2] == 1.0),
        "{s}"
    );
    assert!(
        s["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("guide")),
        "{s}"
    );
}

#[test]
fn malformed_usda_is_a_parse_error() {
    let (r, d, c) = setup();
    let p = d.path().join("bad.usda");
    std::fs::write(
        &p,
        "#usda 1.0\ndef Mesh \"M\" {\n  int[] faceVertexCounts = [3, \n",
    )
    .unwrap();
    let f = usd(&r, &p);
    assert!(matches!(
        f.inspect(&c, &p, &json!({})),
        Err(formats::FmtError::Parse(_))
    ));
    // Faces that index past the points are dropped, not a panic.
    let p = d.path().join("oob.usda");
    std::fs::write(
        &p,
        "#usda 1.0\ndef Mesh \"M\" {\n int[] faceVertexCounts = [3, 3, 7]\n int[] faceVertexIndices = [0, 1, 2, 0, 2, 9]\n \
         point3f[] points = [(0,0,0), (1,0,0), (0,1,0)]\n}\n",
    )
    .unwrap();
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["totals"]["triangles"], 1, "{s}");
}
