//! FBX import: binary 7.4 files written here byte by byte (one with a zlib-compressed array) and a hand-written
//! ASCII fixture of the same scene: a translated Null parent holding a rotated, scaled cube with two materials.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, Registry};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fbx")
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

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG", "{} is not a PNG", p.display());
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

fn assert_vec(v: &Value, want: [f64; 3], tol: f64) {
    let a: Vec<f64> = v
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    assert!(
        a.iter().zip(want).all(|(x, y)| close(*x, y, tol)),
        "{a:?} != {want:?}"
    );
}

// ---------------- binary FBX writer ----------------

enum P {
    I(i32),
    L(i64),
    D(f64),
    S(String),
    Ad(Vec<f64>),
    Ai(Vec<i32>),
    /// i32 array, zlib-compressed.
    Aiz(Vec<i32>),
}

fn s(v: &str) -> P {
    P::S(v.into())
}

struct N {
    name: &'static str,
    props: Vec<P>,
    kids: Vec<N>,
}

fn n(name: &'static str, props: Vec<P>, kids: Vec<N>) -> N {
    N { name, props, kids }
}

/// `P: "name", "type", "", "A", values...`
fn p70(name: &str, vals: &[f64]) -> N {
    let mut props = vec![s(name), s("Number"), s(""), s("A")];
    props.extend(vals.iter().map(|&v| P::D(v)));
    n("P", props, vec![])
}

fn pint(name: &str, v: i32) -> N {
    n(
        "P",
        vec![s(name), s("int"), s("Integer"), s(""), P::I(v)],
        vec![],
    )
}

fn write_prop(out: &mut Vec<u8>, p: &P) {
    match p {
        P::I(v) => {
            out.push(b'I');
            out.extend(v.to_le_bytes());
        }
        P::L(v) => {
            out.push(b'L');
            out.extend(v.to_le_bytes());
        }
        P::D(v) => {
            out.push(b'D');
            out.extend(v.to_le_bytes());
        }
        P::S(v) => {
            out.push(b'S');
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(v.as_bytes());
        }
        P::Ad(v) => {
            out.push(b'd');
            let data: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(0u32.to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
        }
        P::Ai(v) | P::Aiz(v) => {
            out.push(b'i');
            let mut data: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            let enc = matches!(p, P::Aiz(_)) as u32;
            if enc == 1 {
                let mut e =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&data).unwrap();
                data = e.finish().unwrap();
            }
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(enc.to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
        }
    }
}

fn write_node(out: &mut Vec<u8>, node: &N) {
    let start = out.len();
    out.extend([0u8; 12]);
    out.push(node.name.len() as u8);
    out.extend(node.name.as_bytes());
    let p0 = out.len();
    for p in &node.props {
        write_prop(out, p);
    }
    let plen = out.len() - p0;
    if !node.kids.is_empty() {
        for k in &node.kids {
            write_node(out, k);
        }
        out.extend([0u8; 13]);
    }
    let end = out.len() as u32;
    out[start..start + 4].copy_from_slice(&end.to_le_bytes());
    out[start + 4..start + 8].copy_from_slice(&(node.props.len() as u32).to_le_bytes());
    out[start + 8..start + 12].copy_from_slice(&(plen as u32).to_le_bytes());
}

fn fbx_bytes(version: u32, nodes: &[N]) -> Vec<u8> {
    let mut out = b"Kaydara FBX Binary  \x00\x1a\x00".to_vec();
    out.extend(version.to_le_bytes());
    for node in nodes {
        write_node(&mut out, node);
    }
    out.extend([0u8; 13]);
    out
}

fn obj(kind: &'static str, id: i64, name: &str, class: &str, kids: Vec<N>) -> N {
    n(
        kind,
        vec![P::L(id), s(&format!("{name}\x00\x01{kind}")), s(class)],
        kids,
    )
}

struct Opts {
    y_up: bool,
    cm_per_unit: f64,
    scale: [f64; 3],
    per_polygon: bool,
}

/// The test scene: Null "Parent" at (10,20,0) → Mesh "Cube" (rotated 90° about Z, scaled, at (0,0,5)); red
/// (diffuse 1,0,0 × factor 0.5) and blue materials.
fn scene(o: &Opts) -> Vec<N> {
    let axes = if o.y_up {
        vec![
            pint("UpAxis", 1),
            pint("UpAxisSign", 1),
            pint("FrontAxis", 2),
            pint("FrontAxisSign", 1),
            pint("CoordAxis", 0),
            pint("CoordAxisSign", 1),
        ]
    } else {
        vec![
            pint("UpAxis", 2),
            pint("UpAxisSign", 1),
            pint("FrontAxis", 1),
            pint("FrontAxisSign", -1),
            pint("CoordAxis", 0),
            pint("CoordAxisSign", 1),
        ]
    };
    let mut gs = axes;
    gs.push(p70("UnitScaleFactor", &[o.cm_per_unit]));
    let verts = vec![
        -1., -1., -1., 1., -1., -1., 1., 1., -1., -1., 1., -1., -1., -1., 1., 1., -1., 1., 1., 1.,
        1., -1., 1., 1.,
    ];
    let index = vec![
        0, 3, 2, -2, 4, 5, 6, -8, 0, 1, 5, -5, 2, 3, 7, -7, 0, 4, 7, -4, 1, 2, 6, -6,
    ];
    let lem = if o.per_polygon {
        vec![
            n("MappingInformationType", vec![s("ByPolygon")], vec![]),
            n("Materials", vec![P::Ai(vec![0, 0, 0, 0, 1, 1])], vec![]),
        ]
    } else {
        vec![
            n("MappingInformationType", vec![s("AllSame")], vec![]),
            n("Materials", vec![P::Ai(vec![0])], vec![]),
        ]
    };
    let conn = |a: i64, b: i64| n("C", vec![s("OO"), P::L(a), P::L(b)], vec![]);
    vec![
        n(
            "FBXHeaderExtension",
            vec![],
            vec![n("FBXVersion", vec![P::I(7400)], vec![])],
        ),
        n("Creator", vec![s("theuth fbx test")], vec![]),
        n(
            "GlobalSettings",
            vec![],
            vec![n("Properties70", vec![], gs)],
        ),
        n(
            "Objects",
            vec![],
            vec![
                obj(
                    "Geometry",
                    100,
                    "Cube",
                    "Mesh",
                    vec![
                        n("Vertices", vec![P::Ad(verts)], vec![]),
                        n("PolygonVertexIndex", vec![P::Aiz(index)], vec![]),
                        n("LayerElementMaterial", vec![P::I(0)], lem),
                    ],
                ),
                obj(
                    "Model",
                    200,
                    "Parent",
                    "Null",
                    vec![n(
                        "Properties70",
                        vec![],
                        vec![p70("Lcl Translation", &[10., 20., 0.])],
                    )],
                ),
                obj(
                    "Model",
                    300,
                    "Cube",
                    "Mesh",
                    vec![n(
                        "Properties70",
                        vec![],
                        vec![
                            p70("Lcl Translation", &[0., 0., 5.]),
                            p70("Lcl Rotation", &[0., 0., 90.]),
                            p70("Lcl Scaling", &o.scale),
                        ],
                    )],
                ),
                obj(
                    "Material",
                    400,
                    "Red",
                    "",
                    vec![n(
                        "Properties70",
                        vec![],
                        vec![
                            p70("DiffuseColor", &[1., 0., 0.]),
                            p70("DiffuseFactor", &[0.5]),
                        ],
                    )],
                ),
                obj(
                    "Material",
                    401,
                    "Blue",
                    "",
                    vec![n(
                        "Properties70",
                        vec![],
                        vec![p70("DiffuseColor", &[0., 0., 1.])],
                    )],
                ),
                obj("NodeAttribute", 500, "Parent", "Null", vec![]),
            ],
        ),
        n(
            "Connections",
            vec![],
            vec![
                conn(200, 0),
                conn(300, 200),
                conn(100, 300),
                conn(400, 300),
                conn(401, 300),
            ],
        ),
    ]
}

fn write_tmp(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// Y-up cm scene, split per material: bbox (x 8..12, y -6..-4, z 19..21) cm → metres.
fn check_two_material_scene(f: &dyn Format, c: &Ctx, p: &Path, encoding: &str) {
    let s = f.inspect(c, p, &json!({})).unwrap().summary;
    assert_eq!(s["encoding"], encoding);
    assert_eq!(s["fbx_version"], 7400);
    assert_eq!(s["up_axis"], "Y (converted to Z-up)");
    assert_eq!(s["unit"]["name"], "centimetre");
    assert_eq!(s["part_count"], 2, "{s}");
    assert_eq!(s["totals"]["triangles"], 12);
    assert_eq!(s["totals"]["vertices"], 16);
    assert_vec(&s["totals"]["bbox_min"], [0.08, -0.06, 0.19], 1e-9);
    assert_vec(&s["totals"]["bbox_max"], [0.12, -0.04, 0.21], 1e-9);
    assert_eq!(s["counts"]["models"], 2);
    assert_eq!(s["counts"]["meshes"], 1);
    assert_eq!(s["counts"]["materials"], 2);
    let h = s["hierarchy"].as_array().unwrap();
    assert!(
        h.iter()
            .any(|m| m["name"] == "Parent" && m["parent"].is_null() && m["type"] == "Null"),
        "{h:?}"
    );
    assert!(
        h.iter()
            .any(|m| m["name"] == "Cube" && m["parent"] == "Parent" && m["type"] == "Mesh"),
        "{h:?}"
    );
    let mats = s["materials"].as_array().unwrap();
    assert_eq!(mats[0]["name"], "Red");
    assert_vec(
        &mats[0]["color"].as_array().unwrap()[..3].to_vec().into(),
        [0.5, 0.0, 0.0],
        1e-6,
    );
    let parts = s["parts"].as_array().unwrap();
    let red = parts
        .iter()
        .find(|r| r["material"] == "Red")
        .unwrap_or_else(|| panic!("{parts:?}"));
    assert_eq!(red["triangles"], 8);
    assert_eq!(red["color"], "#800000");
    let blue = parts.iter().find(|r| r["material"] == "Blue").unwrap();
    assert_eq!(blue["triangles"], 4);
    assert_eq!(blue["color"], "#0000ff");
}

#[test]
fn binary_fbx_hierarchy_materials_units() {
    let r = reg();
    let (d, c) = ctx();
    let bytes = fbx_bytes(
        7400,
        &scene(&Opts {
            y_up: true,
            cm_per_unit: 1.0,
            scale: [1., 2., 1.],
            per_polygon: true,
        }),
    );
    let p = write_tmp(d.path(), "scene.fbx", &bytes);
    let f = fmt(&r, &p, "fbx");
    check_two_material_scene(f, &c, &p, "binary");
}

#[test]
fn ascii_fbx_matches_binary() {
    let r = reg();
    let (_d, c) = ctx();
    let p = fx("cube_hierarchy_ascii.fbx");
    let f = fmt(&r, &p, "fbx");
    check_two_material_scene(f, &c, &p, "ascii");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["creator"], "theuth test fixture");
}

#[test]
fn mirrored_z_up_mm_cube_is_closed_and_outward() {
    let r = reg();
    let (d, c) = ctx();
    let bytes = fbx_bytes(
        7400,
        &scene(&Opts {
            y_up: false,
            cm_per_unit: 0.1,
            scale: [-1., 2., 1.],
            per_polygon: false,
        }),
    );
    let p = write_tmp(d.path(), "mirror.fbx", &bytes);
    let f = fmt(&r, &p, "fbx");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["up_axis"], "Z (converted to Z-up)");
    assert_eq!(s["unit"]["name"], "millimetre");
    assert_eq!(s["units"]["length"], "mm");
    assert_eq!(s["part_count"], 1);
    assert_eq!(s["parts"][0]["material"], "Red");
    assert_vec(&s["totals"]["bbox_min"], [8.0, 19.0, 4.0], 1e-9);
    assert_vec(&s["totals"]["bbox_max"], [12.0, 21.0, 6.0], 1e-9);
    assert_eq!(s["totals"]["watertight"], true);
    let v = s["totals"]["volume"].as_f64().unwrap();
    assert!(
        close(v, 16.0, 1e-9),
        "mirrored transform must flip winding: volume {v}"
    );
}

#[test]
fn render_and_convert_glb() {
    let r = reg();
    let (d, c) = ctx();
    let bytes = fbx_bytes(
        7400,
        &scene(&Opts {
            y_up: true,
            cm_per_unit: 1.0,
            scale: [1., 2., 1.],
            per_polygon: true,
        }),
    );
    for p in [
        write_tmp(d.path(), "scene.fbx", &bytes),
        fx("cube_hierarchy_ascii.fbx"),
    ] {
        let f = fmt(&r, &p, "fbx");
        let res = f
            .render(&c, &p, &json!({"width": 400, "glb": false}))
            .unwrap();
        let png = res
            .outputs
            .iter()
            .find(|o| o.path.extension().is_some_and(|e| e == "png"))
            .expect("png output");
        assert_eq!(png_size(&png.path).0, 400);
        let glb = f.convert(&c, &p, "glb", &json!({})).unwrap();
        let b = std::fs::read(&glb.outputs[0].path).unwrap();
        assert!(b.starts_with(b"glTF"));
    }
}

#[test]
fn old_truncated_and_bomb_files_fail_cleanly() {
    let r = reg();
    let (d, c) = ctx();
    let f = r.get("fbx").expect("fbx registered");
    // FBX 6.1 is refused with a clear message.
    let p = write_tmp(d.path(), "old.fbx", &fbx_bytes(6100, &[]));
    match f.inspect(&c, &p, &json!({})) {
        Err(FmtError::Unsupported(m)) => assert!(m.contains("6100"), "{m}"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // Every truncation of a valid file errors or loads; none panics.
    let good = fbx_bytes(
        7400,
        &scene(&Opts {
            y_up: true,
            cm_per_unit: 1.0,
            scale: [1.; 3],
            per_polygon: true,
        }),
    );
    for cut in (27..good.len()).step_by(7) {
        let p = write_tmp(d.path(), "cut.fbx", &good[..cut]);
        let _ = f.inspect(&c, &p, &json!({}));
    }
    // A compressed array claiming 100M elements from a few bytes trips the bomb guard.
    let mut bomb = b"Kaydara FBX Binary  \x00\x1a\x00".to_vec();
    bomb.extend(7400u32.to_le_bytes());
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(&[0u8; 4096]).unwrap();
    let z = e.finish().unwrap();
    let mut prop = vec![b'i'];
    prop.extend(100_000_000u32.to_le_bytes());
    prop.extend(1u32.to_le_bytes());
    prop.extend((z.len() as u32).to_le_bytes());
    prop.extend(&z);
    let name = b"Vertices";
    let end = (bomb.len() + 13 + name.len() + prop.len()) as u32;
    bomb.extend(end.to_le_bytes());
    bomb.extend(1u32.to_le_bytes());
    bomb.extend((prop.len() as u32).to_le_bytes());
    bomb.push(name.len() as u8);
    bomb.extend(name);
    bomb.extend(prop);
    bomb.extend([0u8; 13]);
    let p = write_tmp(d.path(), "bomb.fbx", &bomb);
    assert!(matches!(
        f.inspect(&c, &p, &json!({})),
        Err(FmtError::TooLarge(_))
    ));
    // Malformed ASCII errors without panicking.
    let p = write_tmp(d.path(), "bad.fbx", b"; FBX 7.4.0 project file\nFBXHeaderExtension: {\n FBXVersion: 7400\n}\nObjects: { Geometry: 1, \"x\" {\n");
    assert!(matches!(
        f.inspect(&c, &p, &json!({})),
        Err(FmtError::Parse(_))
    ));
}
