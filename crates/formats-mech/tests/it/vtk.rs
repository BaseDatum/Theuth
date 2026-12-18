//! VTK legacy and XML datasets: vtkio test assets and pyvista example data (FEA blow-moulding, CFD combustor).

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, OutputKind, Registry};
use serde_json::json;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/vtk")
        .join(name)
}

fn setup() -> (Registry, tempfile::TempDir, Ctx) {
    let mut r = Registry::new();
    formats_mech::register(&mut r);
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap();
    (r, dir, ctx)
}

fn vtk<'a>(r: &'a Registry, p: &Path) -> &'a dyn Format {
    let f = r
        .detect(p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    assert_eq!(f.info().id, "vtk", "{}", p.display());
    f
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG");
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

fn field<'a>(s: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    s["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
        .unwrap_or_else(|| panic!("no field {name}: {s}"))
}

#[test]
fn legacy_fea_inspect_fields_and_cells() {
    let (r, _d, c) = setup();
    let p = fx("blow.vtk");
    let s = vtk(&r, &p).inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["dataset"], "unstructured_grid");
    assert_eq!(s["points"], 687);
    assert_eq!(s["cells"], 1057);
    let types = s["cell_types"].as_object().unwrap();
    assert_eq!(
        types.values().map(|v| v.as_u64().unwrap()).sum::<u64>(),
        1057
    );
    let d = field(&s, "displacement9");
    assert_eq!(d["components"], 3);
    assert_eq!(d["association"], "point");
    assert!(d["max"].as_f64().unwrap() > d["min"].as_f64().unwrap());
    assert_eq!(field(&s, "thickness9")["components"], 1);
}

#[test]
fn query_stats_and_point_and_cell_values() {
    let (r, _d, c) = setup();
    let p = fx("structured_grid.vtk");
    let f = vtk(&r, &p);
    let q = f
        .query(&c, &p, &json!({"point_id": 3, "cell_id": 0}))
        .unwrap()
        .summary;
    let cellval = q["cell"]["values"]["cellval"][0].as_f64().unwrap();
    assert_eq!(cellval, 1489.0);
    assert_eq!(q["cell"]["values"]["cellvec"].as_array().unwrap().len(), 3);
    let pos: Vec<f64> = q["point"]["position"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert!(
        (pos[0] - 0.1).abs() < 1e-6 && (pos[1] - 0.234843).abs() < 1e-6 && pos[2] == 0.0,
        "{pos:?}"
    );
    let s = field(&q, "cellvec");
    assert_eq!(s["components_stats"].as_array().unwrap().len(), 3);
    let only = f.query(&c, &p, &json!({"field": "ptval"})).unwrap().summary;
    assert_eq!(only["fields"].as_array().unwrap().len(), 1);
    assert!(matches!(
        f.query(&c, &p, &json!({"point_id": 99})),
        Err(FmtError::Args(_))
    ));
}

#[test]
fn zlib_xml_structured_cfd_is_read() {
    let (r, _d, c) = setup();
    let p = fx("multicomb_0.vts");
    let f = vtk(&r, &p);
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["dataset"], "structured_grid");
    let dims = s["dimensions"].as_array().unwrap();
    let n: u64 = dims.iter().map(|d| d.as_u64().unwrap()).product();
    assert_eq!(s["points"].as_u64().unwrap(), n);
    let rho = field(&s, "Density");
    assert!(rho["min"].as_f64().unwrap() > 0.0);
    assert_eq!(field(&s, "Momentum")["components"], 3);
    let res = f.render(&c, &p, &json!({"field": "Density"})).unwrap();
    let png = &res.outputs[0];
    assert_eq!(png.kind, OutputKind::Image);
    assert_eq!(png_size(&png.path).0, 1600);
    assert_eq!(res.summary["colouring"]["field"], "Density");
    assert_eq!(res.outputs[1].kind, OutputKind::Model3d);
}

#[test]
fn zlib_unstructured_matches_uncompressed() {
    let (r, _d, c) = setup();
    let a = fx("hexahedron.vtu");
    let b = fx("hexahedron_zlib.vtu");
    let f = vtk(&r, &a);
    let sa = f.inspect(&c, &a, &json!({})).unwrap().summary;
    let sb = f.inspect(&c, &b, &json!({})).unwrap().summary;
    assert_eq!(sa["points"], sb["points"]);
    assert_eq!(sa["cell_types"], sb["cell_types"]);
    assert_eq!(sa["bounds"], sb["bounds"]);
    let d = f
        .diff(&c, &a, &b, &json!({"images": false}))
        .unwrap()
        .summary;
    assert_eq!(d["points"]["delta"], 0);
}

#[test]
fn render_cell_field_and_component() {
    let (r, _d, c) = setup();
    let p = fx("blow.vtk");
    let f = vtk(&r, &p);
    let res = f
        .render(
            &c,
            &p,
            &json!({"field": "displacement9", "component": 2, "width": 1000, "glb": false}),
        )
        .unwrap();
    assert_eq!(png_size(&res.outputs[0].path).0, 1000);
    assert_eq!(res.summary["colouring"]["component"], 2);
    assert!(matches!(
        f.render(&c, &p, &json!({"field": "nope"})),
        Err(FmtError::Args(_))
    ));
    assert!(matches!(
        f.render(&c, &p, &json!({"field": "thickness0", "component": 1})),
        Err(FmtError::Args(_))
    ));
}

#[test]
fn quadratic_tets_and_poly_data_surfaces() {
    let (r, _d, c) = setup();
    for name in [
        "QuadraticTetra.vtu",
        "polyEx0.vtp",
        "tet.vtu",
        "volume_complex.vti",
        "rectilinear_grid.vtk",
    ] {
        let p = fx(name);
        let f = vtk(&r, &p);
        let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
        assert!(s["points"].as_u64().unwrap() > 0, "{name}: {s}");
        let stl = f.convert(&c, &p, "stl", &json!({})).unwrap();
        let bytes = std::fs::metadata(&stl.outputs[0].path).unwrap().len();
        assert!(bytes > 84, "{name}: empty STL");
    }
}

#[test]
fn convert_glb_and_field_csv() {
    let (r, _d, c) = setup();
    let p = fx("structured_grid.vtk");
    let f = vtk(&r, &p);
    let csv = f.convert(&c, &p, "csv", &json!({})).unwrap();
    assert_eq!(csv.outputs.len(), 2);
    let pts = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    assert!(
        pts.starts_with("point_id,x,y,z,ptval"),
        "{}",
        pts.lines().next().unwrap()
    );
    assert_eq!(pts.lines().count(), 9);
    let cells = std::fs::read_to_string(&csv.outputs[1].path).unwrap();
    assert!(cells.lines().next().unwrap().contains("cellvec[2]"));
    let glb = f.convert(&c, &p, "glb", &json!({})).unwrap();
    assert!(
        gltf::Gltf::open(&glb.outputs[0].path)
            .unwrap()
            .meshes()
            .count()
            >= 1
    );
    assert!(matches!(
        f.convert(&c, &p, "xlsx", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
}

#[test]
fn diff_fields_one_scale_one_extent() {
    let (r, _d, c) = setup();
    let p = fx("blow.vtk");
    let f = vtk(&r, &p);
    // The same mesh, coloured by two time steps of thickness: use a field present in both files.
    let d = f
        .diff(&c, &p, &p, &json!({"field": "thickness9", "width": 900}))
        .unwrap();
    let s = &d.summary;
    let t = s["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["field"] == "thickness9")
        .unwrap();
    assert_eq!(t["identical"], true);
    assert_eq!(t["delta"]["mean"], 0.0);
    let roles: Vec<_> = d.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, ["before", "after"]);
    assert_eq!(png_size(&d.outputs[0].path), png_size(&d.outputs[1].path));
    // Different files: added/removed fields and point/cell deltas.
    let g = fx("hexahedron.vtu");
    let d2 = f
        .diff(&c, &p, &g, &json!({"images": false}))
        .unwrap()
        .summary;
    assert!(
        d2["fields_removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "point:thickness0")
    );
    assert_eq!(d2["points"]["delta"], 8 - 687);
}
