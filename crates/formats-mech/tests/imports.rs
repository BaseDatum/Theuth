//! The in-house scene importers end to end (PLY mesh, OFF, 3DS, AMF, VRML97 / X3D classic, VRML 1.0, X3D XML):
//! fixtures are written by the tests themselves (cubes, boxes, primitives).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Op, Registry};
use serde_json::{Value, json};

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_mech::register(&mut r);
    r
}

struct T {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn t() -> T {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap();
    T { dir, ctx }
}

impl T {
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

fn gz(bytes: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}

fn fmt<'a>(r: &'a Registry, path: &Path, id: &str) -> &'a dyn Format {
    let f = r
        .detect(path)
        .unwrap_or_else(|e| panic!("detect {}: {e}", path.display()));
    assert_eq!(f.info().id, id, "detected format for {}", path.display());
    f
}

fn close3(v: &Value, want: [f64; 3]) {
    let a: Vec<f64> = v
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    for k in 0..3 {
        assert!((a[k] - want[k]).abs() < 1e-4, "{a:?} vs {want:?}");
    }
}

/// Inspect, render (PNG) and convert to GLB; returns the inspect summary.
fn roundtrip(f: &dyn Format, t: &T, p: &Path) -> Value {
    let s = f.inspect(&t.ctx, p, &json!({})).unwrap().summary;
    let r = f
        .render(&t.ctx, p, &json!({"width": 300, "glb": false}))
        .unwrap();
    let png = std::fs::read(&r.outputs[0].path).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let c = f.convert(&t.ctx, p, "glb", &json!({})).unwrap();
    assert!(
        std::fs::read(&c.outputs[0].path)
            .unwrap()
            .starts_with(b"glTF")
    );
    assert!(f.info().ops.contains(&Op::Convert));
    s
}

const CUBE_V: [[f64; 3]; 8] = [
    [0., 0., 0.],
    [1., 0., 0.],
    [1., 1., 0.],
    [0., 1., 0.],
    [0., 0., 1.],
    [1., 0., 1.],
    [1., 1., 1.],
    [0., 1., 1.],
];
/// Outward quads.
const CUBE_F: [[u32; 4]; 6] = [
    [0, 3, 2, 1],
    [4, 5, 6, 7],
    [0, 1, 5, 4],
    [2, 3, 7, 6],
    [0, 4, 7, 3],
    [1, 2, 6, 5],
];

fn closed_unit_cube(s: &Value) {
    assert_eq!(s["totals"]["triangles"], 12, "{s}");
    assert_eq!(s["totals"]["watertight"], true, "{s}");
    assert!(
        (s["totals"]["volume"].as_f64().unwrap() - 1.0).abs() < 1e-6,
        "{s}"
    );
}

#[test]
fn ply_mesh_ascii_and_binary_beat_the_point_cloud_reader() {
    let t = t();
    let r = reg();
    let mut a = String::from(
        "ply\nformat ascii 1.0\ncomment cube\nelement vertex 8\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nelement face 6\nproperty list uchar int vertex_indices\nend_header\n",
    );
    for v in CUBE_V {
        a += &format!("{} {} {} 255 0 0\n", v[0], v[1], v[2]);
    }
    for f in CUBE_F {
        a += &format!("4 {} {} {} {}\n", f[0], f[1], f[2], f[3]);
    }
    let p = t.write("cube.ply", a.as_bytes());
    let f = fmt(&r, &p, "ply-mesh");
    let s = roundtrip(f, &t, &p);
    closed_unit_cube(&s);
    assert_eq!(s["vertex_colors"], true);
    assert_eq!(s["parts"][0]["color"], "#ff0000");
    assert_eq!(s["faces"]["polygons_triangulated"], 6);

    // binary_little_endian with float xyz and a uint list.
    let mut b = b"ply\nformat binary_little_endian 1.0\nelement vertex 8\nproperty float x\nproperty float y\nproperty float z\nelement face 6\nproperty list uchar uint vertex_indices\nend_header\n".to_vec();
    for v in CUBE_V {
        for c in v {
            b.extend_from_slice(&(c as f32).to_le_bytes());
        }
    }
    for f in CUBE_F {
        b.push(4);
        for i in f {
            b.extend_from_slice(&i.to_le_bytes());
        }
    }
    let p = t.write("cube_bin.ply", &b);
    closed_unit_cube(
        &fmt(&r, &p, "ply-mesh")
            .inspect(&t.ctx, &p, &json!({}))
            .unwrap()
            .summary,
    );

    // Vertex-only PLY is not claimed by the mesh reader.
    let p = t.write("pts.ply", b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n");
    assert!(r.detect(&p).is_err() || r.detect(&p).unwrap().info().id != "ply-mesh");
}

#[test]
fn off_cube_with_face_colours() {
    let t = t();
    let r = reg();
    let mut s = String::from("OFF\n# a cube\n8 6 12\n");
    for v in CUBE_V {
        s += &format!("{} {} {}\n", v[0], v[1], v[2]);
    }
    for f in CUBE_F {
        s += &format!("4 {} {} {} {} 0 0 255\n", f[0], f[1], f[2], f[3]);
    }
    let p = t.write("cube.off", s.as_bytes());
    let sum = roundtrip(fmt(&r, &p, "off"), &t, &p);
    closed_unit_cube(&sum);
    assert_eq!(sum["colors"], "face");
    assert_eq!(sum["parts"][0]["color"], "#0000ff");
    // Truncated files are errors, not panics.
    let bad = t.write("bad.off", b"OFF\n8 6 0\n0 0 0\n");
    assert!(
        reg()
            .get("off")
            .unwrap()
            .inspect(&t.ctx, &bad, &json!({}))
            .is_err()
    );
}

fn chunk(id: u16, body: &[u8]) -> Vec<u8> {
    let mut v = id.to_le_bytes().to_vec();
    v.extend_from_slice(&((body.len() + 6) as u32).to_le_bytes());
    v.extend_from_slice(body);
    v
}

#[test]
fn three_ds_objects_materials_and_hierarchy() {
    let t = t();
    let r = reg();
    // Material "Green" with a 24-bit diffuse colour.
    let mut mat = chunk(0xA000, b"Green\0");
    mat.extend(chunk(0xA020, &chunk(0x0011, &[0, 255, 0])));
    let mut verts = 8u16.to_le_bytes().to_vec();
    for v in CUBE_V {
        for c in v {
            verts.extend_from_slice(&((c + 10.0) as f32).to_le_bytes());
        }
    }
    let mut faces = 12u16.to_le_bytes().to_vec();
    let mut tri_count = 0u16;
    for f in CUBE_F {
        for tri in [[f[0], f[1], f[2]], [f[0], f[2], f[3]]] {
            for i in tri {
                faces.extend_from_slice(&(i as u16).to_le_bytes());
            }
            faces.extend_from_slice(&0u16.to_le_bytes());
            tri_count += 1;
        }
    }
    let mut group = b"Green\0".to_vec();
    group.extend_from_slice(&tri_count.to_le_bytes());
    for i in 0..tri_count {
        group.extend_from_slice(&i.to_le_bytes());
    }
    faces.extend(chunk(0x4130, &group));
    let mut mesh = chunk(0x4110, &verts);
    mesh.extend(chunk(0x4120, &faces));
    let mut obj = b"Box01\0".to_vec();
    obj.extend(chunk(0x4100, &mesh));
    let mut edit = chunk(0x3D3E, &3u32.to_le_bytes());
    edit.extend(chunk(0xAFFF, &mat));
    edit.extend(chunk(0x4000, &obj));
    let mut node_hdr = b"Box01\0".to_vec();
    node_hdr.extend_from_slice(&[0, 0, 0, 0, 0xFF, 0xFF]);
    let kf = chunk(0xB002, &chunk(0xB010, &node_hdr));
    let mut main = chunk(0x0002, &3u32.to_le_bytes());
    main.extend(chunk(0x3D3D, &edit));
    main.extend(chunk(0xB000, &kf));
    let p = t.write("box.3ds", &chunk(0x4D4D, &main));
    let s = roundtrip(fmt(&r, &p, "3ds"), &t, &p);
    closed_unit_cube(&s);
    close3(&s["totals"]["bbox_min"], [10.0, 10.0, 10.0]);
    assert_eq!(s["parts"][0]["key"], "Box01");
    assert_eq!(s["parts"][0]["material"], "Green");
    assert_eq!(s["parts"][0]["color"], "#00ff00");
    assert_eq!(s["hierarchy"][0]["name"], "Box01");
    assert_eq!(s["counts"]["objects"], 1);
}

fn amf_doc(unit: &str) -> String {
    let mut v = String::new();
    for p in CUBE_V {
        v += &format!(
            "<vertex><coordinates><x>{}</x><y>{}</y><z>{}</z></coordinates></vertex>",
            p[0], p[1], p[2]
        );
    }
    let mut tr = String::new();
    for f in CUBE_F {
        for t in [[f[0], f[1], f[2]], [f[0], f[2], f[3]]] {
            tr += &format!(
                "<triangle><v1>{}</v1><v2>{}</v2><v3>{}</v3></triangle>",
                t[0], t[1], t[2]
            );
        }
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<amf unit="{unit}" version="1.1">
  <material id="2"><metadata type="name">Red PLA</metadata><color><r>1</r><g>0</g><b>0</b></color></material>
  <object id="1"><metadata type="name">cube</metadata>
    <mesh><vertices>{v}</vertices><volume materialid="2">{tr}</volume></mesh>
  </object>
  <constellation id="3">
    <instance objectid="1"><deltax>0</deltax><deltay>0</deltay><deltaz>0</deltaz></instance>
    <instance objectid="1"><deltax>5</deltax><deltay>0</deltay><deltaz>0</deltaz><rz>90</rz></instance>
  </constellation>
</amf>"#
    )
}

#[test]
fn amf_plain_and_zipped_with_constellation_and_units() {
    let t = t();
    let r = reg();
    let p = t.write("cube.amf", amf_doc("inch").as_bytes());
    let s = roundtrip(fmt(&r, &p, "amf"), &t, &p);
    assert_eq!(s["units"]["length"], "in");
    assert_eq!(s["part_count"], 2);
    assert_eq!(s["counts"]["instances"], 2);
    assert_eq!(s["parts"][0]["color"], "#ff0000");
    assert_eq!(s["parts"][0]["material"], "Red PLA");
    // Second instance: rotated 90° about Z then moved +5 in X → x in [4, 5].
    close3(&s["parts"][1]["bbox_min"], [4.0, 0.0, 0.0]);
    close3(&s["parts"][1]["bbox_max"], [5.0, 1.0, 1.0]);

    // Zipped AMF in centimetres → metres.
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    z.start_file("cube.amf", zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(amf_doc("centimeter").as_bytes()).unwrap();
    let zbytes = z.finish().unwrap().into_inner();
    let p = t.write("zipped.amf", &zbytes);
    let s = fmt(&r, &p, "amf")
        .inspect(&t.ctx, &p, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["units"]["length"], "m");
    close3(&s["totals"]["bbox_max"], [0.05, 0.01, 0.01]);
}

const WRL: &str = r#"#VRML V2.0 utf8
# comment
PROTO Ignored [ field SFFloat x 1 ] { Group {} }
DEF Root Transform {
  translation 0 5 0
  children [
    DEF RedBox Shape {
      appearance Appearance { material DEF Red Material { diffuseColor 1 0 0 } }
      geometry Box { size 2 4 6 }
    }
    Transform {
      translation 10 0 0
      children Shape {
        appearance Appearance { material Material { diffuseColor 0 0 1 transparency 0.5 } }
        geometry IndexedFaceSet {
          coord Coordinate { point [ 0 0 0, 1 0 0, 1 1 0, 0 1 0 ] }
          coordIndex [ 0 1 2 3 -1 ]
          solid FALSE
        }
      }
    }
    Shape { appearance Appearance { material USE Red } geometry Sphere { radius 1 } }
    Inline { url [ "parts/wheel.wrl" "http://example.invalid/wheel.wrl" ] }
  ]
}
ROUTE Root.translation TO Root.translation
Script { url "javascript: function f() { }" }
"#;

#[test]
fn vrml97_hierarchy_primitives_and_gzip() {
    let t = t();
    let r = reg();
    let p = t.write("scene.wrl", WRL.as_bytes());
    let s = roundtrip(fmt(&r, &p, "vrml"), &t, &p);
    assert_eq!(s["part_count"], 3, "{s}");
    assert_eq!(s["units"]["length"], "m");
    // RedBox: VRML x[-1,1] y[3,7] z[-3,3] → Z-up x[-1,1] y[-3,3] z[3,7].
    let red = &s["parts"][0];
    assert_eq!(red["key"], "RedBox");
    assert_eq!(red["color"], "#ff0000");
    close3(&red["bbox_min"], [-1.0, -3.0, 3.0]);
    close3(&red["bbox_max"], [1.0, 3.0, 7.0]);
    assert_eq!(red["watertight"], true);
    assert!((red["volume"].as_f64().unwrap() - 48.0).abs() < 1e-6);
    // The quad: 2 triangles at x 10..11, VRML y 5..6 → z 5..6.
    close3(&s["parts"][1]["bbox_min"], [10.0, 0.0, 5.0]);
    assert_eq!(s["parts"][1]["triangles"], 2);
    let notes = s["notes"].to_string();
    assert!(
        notes.contains("PROTO") && notes.contains("ROUTE") && notes.contains("Script"),
        "{notes}"
    );
    assert!(
        s["hierarchy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "Root")
    );
    assert!(
        s["hierarchy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["url"] == "parts/wheel.wrl"),
        "{}",
        s["hierarchy"]
    );

    // Gzipped (.wrz) and X3D classic (.x3dvz) variants.
    let p = t.write("scene.wrz", &gz(WRL.as_bytes()));
    assert_eq!(
        fmt(&r, &p, "vrml")
            .inspect(&t.ctx, &p, &json!({}))
            .unwrap()
            .summary["part_count"],
        3
    );
    let x3dv = WRL.replace(
        "#VRML V2.0 utf8",
        "#X3D V3.3 utf8\nPROFILE Interchange\nCOMPONENT Core:1\nMETA \"title\" \"t\"",
    );
    let p = t.write("scene.x3dvz", &gz(x3dv.as_bytes()));
    let s = fmt(&r, &p, "vrml")
        .inspect(&t.ctx, &p, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["part_count"], 3);
    assert_eq!(s["encoding"], "X3D classic VRML");
}

#[test]
fn vrml1_separator_state() {
    let t = t();
    let r = reg();
    let src = "#VRML V1.0 ascii\nSeparator {\n Material { diffuseColor 0 1 0 }\n Translation { translation 0 0 2 }\n Coordinate3 { point [ 0 0 0, 1 0 0, 0 1 0 ] }\n IndexedFaceSet { coordIndex [ 0, 1, 2, -1 ] }\n Cube { width 2 height 2 depth 2 }\n}\n";
    let p = t.write("old.wrl", src.as_bytes());
    let s = fmt(&r, &p, "vrml")
        .inspect(&t.ctx, &p, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["part_count"], 2, "{s}");
    assert_eq!(s["parts"][0]["color"], "#00ff00");
    // VRML z = 2 → Z-up y = -2.
    close3(&s["parts"][0]["bbox_min"], [0.0, -2.0, 0.0]);
    assert_eq!(s["parts"][1]["triangles"], 12);
}

const X3D: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE X3D PUBLIC "ISO//Web3D//DTD X3D 3.3//EN" "http://www.web3d.org/specifications/x3d-3.3.dtd">
<X3D profile="Interchange" version="3.3">
  <head><meta name="title" content="t"/></head>
  <Scene>
    <Transform DEF="Up" translation="0 5 0">
      <Shape DEF="Blue">
        <Appearance><Material DEF="M" diffuseColor="0 0 1"/></Appearance>
        <IndexedTriangleSet index="0 2 1 0 3 2 4 5 6 4 6 7 0 1 5 0 5 4 2 3 7 2 7 6 0 4 7 0 7 3 1 2 6 1 6 5">
          <Coordinate point="0 0 0 1 0 0 1 0 1 0 0 1 0 1 0 1 1 0 1 1 1 0 1 1"/>
        </IndexedTriangleSet>
      </Shape>
      <Transform translation="3 0 0" rotation="0 1 0 1.5708">
        <Shape USE="Blue"/>
      </Transform>
      <Shape><Appearance><Material USE="M"/></Appearance><Cylinder radius="1" height="2"/></Shape>
    </Transform>
    <ROUTE fromNode="a" fromField="b" toNode="c" toField="d"/>
  </Scene>
</X3D>"#;

#[test]
fn x3d_xml_def_use_and_gzip() {
    let t = t();
    let r = reg();
    let p = t.write("scene.x3d", X3D.as_bytes());
    let s = roundtrip(fmt(&r, &p, "x3d"), &t, &p);
    assert_eq!(s["part_count"], 3, "{s}");
    assert_eq!(s["parts"][0]["key"], "Blue");
    assert_eq!(s["parts"][0]["color"], "#0000ff");
    assert_eq!(s["parts"][0]["triangles"], 12);
    assert_eq!(s["parts"][0]["watertight"], true);
    // The cube: VRML x[0,1] y[5,6] z[0,1] → Z-up y[-1,0] z[5,6].
    close3(&s["parts"][0]["bbox_min"], [0.0, -1.0, 5.0]);
    assert_eq!(s["parts"][1]["key"], "Blue#2");
    let p = t.write("scene.x3dz", &gz(X3D.as_bytes()));
    assert_eq!(
        fmt(&r, &p, "x3d")
            .inspect(&t.ctx, &p, &json!({}))
            .unwrap()
            .summary["part_count"],
        3
    );
}

#[test]
fn malformed_inputs_are_errors_not_panics() {
    let t = t();
    let r = reg();
    for (id, bytes) in [
        ("3ds", b"MM\xff\xff\xff\xff\x02\x00".to_vec()),
        ("amf", b"<?xml version='1.0'?><amf><object id='1'><mesh><vertices><vertex/></vertices></mesh></object></amf>".to_vec()),
        ("vrml", b"#VRML V2.0 utf8\nTransform { children [ Shape { geometry IndexedFaceSet { coordIndex [ 0 1 2 -1 ] coord Coordinate { point [ 0 0 0 ] } } } ".to_vec()),
        ("x3d", b"<?xml version='1.0'?><X3D><Scene><Shape><IndexedFaceSet coordIndex='0 1 9 -1'><Coordinate point='0 0'/></IndexedFaceSet></Shape></Scene></X3D>".to_vec()),
        ("ply-mesh", b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n3 0 5 -7\n".to_vec()),
    ] {
        let p = t.write(&format!("bad.{id}"), &bytes);
        // Either a clean error or an empty/partial scene; never a panic.
        let _ = r.get(id).unwrap().inspect(&t.ctx, &p, &json!({}));
    }
}
