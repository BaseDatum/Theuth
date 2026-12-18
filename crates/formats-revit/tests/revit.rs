//! Revit format tests on real files: committed fixtures (Revit 2013/2014 families, rvt-rs synthetic projects) and,
//! when present, larger public samples in `/tmp/rvt-samples` (see tests/fixtures/SOURCES.md).

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, OutputKind, Registry};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A public sample from `RVT_SAMPLES` (default `/tmp/rvt-samples`); `None` (test skips) when absent.
fn sample(name: &str) -> Option<PathBuf> {
    let dir = std::env::var("RVT_SAMPLES").unwrap_or_else(|_| "/tmp/rvt-samples".into());
    let p = Path::new(&dir).join(name);
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skip: {} absent", p.display());
        None
    }
}

fn registry() -> Registry {
    let mut r = Registry::new();
    formats_revit::register(&mut r);
    r
}

fn fmt(reg: &Registry) -> &dyn Format {
    reg.get("rvt").expect("rvt registered")
}

/// Output dir: a temp dir, or `RVT_RENDER_DIR` to keep the files for a look.
fn ctx() -> (Ctx, Option<tempfile::TempDir>) {
    match std::env::var("RVT_RENDER_DIR") {
        Ok(d) => (Ctx::new(d, Duration::from_secs(300)).unwrap(), None),
        Err(_) => {
            let t = tempfile::tempdir().unwrap();
            (
                Ctx::new(t.path(), Duration::from_secs(300)).unwrap(),
                Some(t),
            )
        }
    }
}

fn is_png(p: &Path) -> bool {
    std::fs::read(p)
        .map(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"))
        .unwrap_or(false)
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

fn role<'a>(r: &'a formats::OpResult, role: &str) -> Option<&'a formats::Output> {
    r.outputs.iter().find(|o| o.role.as_deref() == Some(role))
}

#[test]
fn sniff_and_detect() {
    let reg = registry();
    let f = fmt(&reg);
    for name in [
        "bricks.rfa",
        "empty.rfa",
        "synthetic-architectural-2024.rvt",
    ] {
        let p = fixture(name);
        let head = formats::read_head(&p).unwrap();
        assert!(f.sniff(&p, &head) >= 90, "{name}");
        assert_eq!(reg.detect(&p).unwrap().info().id, "rvt");
    }
    // An OLE file that is not Revit-named and a non-OLE file named .rvt.
    assert_eq!(f.sniff(Path::new("x.rvt"), b"not an ole file at all"), 0);
    let info = f.info();
    assert_eq!(info.family, "bim");
    assert!(info.extensions.contains(&"rfa"));
}

#[test]
fn args_schemas_describe_every_op() {
    let reg = registry();
    let f = fmt(&reg);
    for op in f.info().ops {
        let s = f.args_schema(*op);
        assert_eq!(s["type"], "object", "{op:?}");
        let props = s["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{op:?} has no properties"));
        for (k, v) in props {
            assert!(
                v.get("description").is_some(),
                "{op:?}.{k} lacks a description"
            );
        }
    }
}

#[test]
fn inspect_family_2013() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg)
        .inspect(&ctx, &fixture("empty.rfa"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["revit"]["release"], 2013);
    assert_eq!(s["revit"]["build"], "20120221_2030(x64)");
    assert_eq!(s["file"]["kind"], "family");
    assert_eq!(s["category"], "Mass");
    assert_eq!(s["worksharing"]["workshared"], false);
    let types = s["part_atom"]["family_types"].as_array().unwrap();
    assert_eq!(types[0]["parameters"][0]["name"], "Default_Elevation");
    assert!(s["streams"]["count"].as_u64().unwrap() >= 5);
    assert!(
        s["streams"]["list"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "BasicFileInfo")
    );
    assert!(s["schema"]["class_count"].as_u64().unwrap() > 1000);
    assert_eq!(s["elements"]["decoded"], false);
    let prev = role(&r, "preview").expect("preview output");
    assert!(is_png(&prev.path));
    assert_eq!(png_size(&prev.path), (128, 128));
}

#[test]
fn inspect_synthetic_project_metadata() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg)
        .inspect(
            &ctx,
            &fixture("synthetic-structural-2023.rvt"),
            &json!({"streams": false}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["revit"]["release"], 2023);
    assert_eq!(s["file"]["kind"], "project");
    assert!(s["streams"].get("list").is_none());
    // The synthetic file carries no element records rvt decodes: the reader says so with a count of zero.
    assert_eq!(s["elements"]["decoded"], true);
    assert_eq!(s["elements"]["building_elements"], 0);
    assert_eq!(s["readability"]["elements"], "partial");
}

#[test]
fn query_family_types_file_info_streams_classes() {
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let p = fixture("bricks.rfa");
    let r = f.query(&ctx, &p, &json!({})).unwrap();
    assert_eq!(r.summary["source"], "types");
    assert!(
        r.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["parameter"] == "Default_Elevation")
    );

    let r = f
        .query(
            &ctx,
            &p,
            &json!({"source": "file_info", "name": "Username"}),
        )
        .unwrap();
    let rows = r.summary["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| {
        row["key"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("username")
    }));

    let r = f.query(&ctx, &p, &json!({"source": "streams"})).unwrap();
    assert!(
        r.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "RevitPreview4.0")
    );

    let r = f
        .query(
            &ctx,
            &p,
            &json!({"source": "classes", "class": "Wall", "limit": 5}),
        )
        .unwrap();
    assert!(r.summary["total_rows"].as_u64().unwrap() > 5);
    assert_eq!(r.summary["returned"], 5);
    assert!(r.truncated);
    assert!(
        r.outputs.iter().any(|o| o.kind == OutputKind::Table),
        "more than 50 rows => CSV"
    );

    assert!(matches!(
        f.query(&ctx, &p, &json!({"source": "elements"})),
        Err(FmtError::Unsupported(_))
    ));
    assert!(matches!(
        f.query(&ctx, &p, &json!({"source": "nope"})),
        Err(FmtError::Args(_))
    ));
}

#[test]
fn render_family_gives_preview_and_says_why_no_geometry() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg)
        .render(&ctx, &fixture("bricks.rfa"), &json!({}))
        .unwrap();
    assert!(is_png(&role(&r, "preview").unwrap().path));
    assert_eq!(r.summary["geometry"]["rendered"], false);
    assert!(
        r.summary["geometry"]["reason"]
            .as_str()
            .unwrap()
            .contains("family")
    );
    assert!(matches!(
        fmt(&reg).render(&ctx, &fixture("bricks.rfa"), &json!({"view": "side"})),
        Err(FmtError::Args(_))
    ));
}

#[test]
fn convert_family_json_png_and_refuse_glb() {
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let p = fixture("bricks.rfa");
    let r = f.convert(&ctx, &p, "json", &json!({})).unwrap();
    let doc: Value = serde_json::from_slice(&std::fs::read(&r.outputs[0].path).unwrap()).unwrap();
    assert_eq!(doc["category"], "Mass");
    assert!(doc["schema"]["classes"].as_array().unwrap().len() > 1000);
    assert!(doc["basic_file_info"].as_object().unwrap().len() > 3);

    let r = f.convert(&ctx, &p, "png", &json!({})).unwrap();
    assert!(is_png(&r.outputs[0].path));

    assert!(matches!(
        f.convert(&ctx, &p, "glb", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
    assert!(matches!(
        f.convert(&ctx, &p, "dwg", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
}

#[test]
fn diff_two_families() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg)
        .diff(
            &ctx,
            &fixture("empty.rfa"),
            &fixture("bricks.rfa"),
            &json!({}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["metadata_identical"], false);
    assert_eq!(s["identity"]["name"]["before"], "empty");
    assert_eq!(s["identity"]["name"]["after"], "bricks");
    assert!(s["streams"]["changed_count"].as_u64().unwrap() > 0);
    assert!(is_png(&role(&r, "before").unwrap().path));
    assert!(is_png(&role(&r, "after").unwrap().path));

    let same = fmt(&reg)
        .diff(
            &ctx,
            &fixture("bricks.rfa"),
            &fixture("bricks.rfa"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(same.summary["metadata_identical"], true);
}

// ----- larger public samples (skip when absent) -----

#[test]
fn project_2023_inspect_query_render_convert() {
    let Some(p) = sample("office2023.rvt") else {
        return;
    };
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let r = f.inspect(&ctx, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["revit"]["release"], 2023);
    assert_eq!(s["elements"]["decoded"], true);
    assert_eq!(s["elements"]["by_ifc_class"]["IFCWALL"], 12);
    assert_eq!(s["elements"]["storeys"].as_array().unwrap().len(), 2);

    let q = f
        .query(
            &ctx,
            &p,
            &json!({"ifc_class": "wall", "with_properties": true}),
        )
        .unwrap();
    let rows = q.summary["rows"].as_array().unwrap();
    assert!(rows.len() >= 12, "walls + curtain walls");
    assert!(
        rows.iter()
            .all(|row| row["ifc_class"].as_str().unwrap().contains("WALL"))
    );
    assert!(
        rows.iter()
            .all(|row| !row["global_id"].as_str().unwrap().is_empty())
    );
    let gid = rows[0]["global_id"].as_str().unwrap().to_string();
    let one = f.query(&ctx, &p, &json!({"id": gid})).unwrap();
    assert_eq!(one.summary["total_rows"], 1);
    // The first exterior wall is Revit element 305347; the element and its raw record share that id.
    let wall = f.query(&ctx, &p, &json!({"id": 305347})).unwrap();
    assert_eq!(wall.summary["rows"][0]["ifc_class"], "IFCWALL");
    assert!(
        wall.summary["rows"][0]["name"]
            .as_str()
            .unwrap()
            .contains("Wall-Ext_102Bwk")
    );
    let rec = f
        .query(&ctx, &p, &json!({"source": "records", "id": [305347]}))
        .unwrap();
    assert_eq!(rec.summary["rows"][0]["class"], "Wall");

    let st = f.query(&ctx, &p, &json!({"source": "storeys"})).unwrap();
    assert_eq!(st.summary["rows"][1]["elevation_m"], "4");

    let rec = f
        .query(
            &ctx,
            &p,
            &json!({"source": "records", "class": "Wall", "limit": 20}),
        )
        .unwrap();
    assert!(rec.summary["total_rows"].as_u64().unwrap() > 0);
    let id: u64 = rec.summary["rows"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let byid = f
        .query(
            &ctx,
            &p,
            &json!({"source": "records", "id": id, "with_properties": true}),
        )
        .unwrap();
    assert!(byid.summary["total_rows"].as_u64().unwrap() >= 1);
    assert!(byid.summary["rows"][0].get("parameters").is_some());

    let r = f.render(&ctx, &p, &json!({})).unwrap();
    assert_eq!(r.summary["geometry"]["rendered"], true);
    let png = role(&r, "iso").unwrap();
    assert!(is_png(&png.path));
    assert_eq!(png_size(&png.path).0, 1600);
    assert!(r.outputs.iter().any(|o| o.kind == OutputKind::Model3d));
    assert!(r.summary["geometry"]["triangles"].as_u64().unwrap() > 1000);

    let c = f.convert(&ctx, &p, "ifc", &json!({})).unwrap();
    let ifc = std::fs::read_to_string(&c.outputs[0].path).unwrap();
    assert!(ifc.starts_with("ISO-10303-21;"));
    assert!(ifc.contains("IFCWALL"));
    let c = f.convert(&ctx, &p, "glb", &json!({})).unwrap();
    assert!(
        std::fs::read(&c.outputs[0].path)
            .unwrap()
            .starts_with(b"glTF")
    );
    let c = f.convert(&ctx, &p, "json", &json!({})).unwrap();
    let doc: Value = serde_json::from_slice(&std::fs::read(&c.outputs[0].path).unwrap()).unwrap();
    assert_eq!(doc["elements"]["list"].as_array().unwrap().len(), 134);
}

#[test]
fn project_2020_mep_and_top_view() {
    let Some(p) = sample("connector2020.rvt") else {
        return;
    };
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let q = f
        .query(&ctx, &p, &json!({"ifc_class": "pipesegment"}))
        .unwrap();
    assert_eq!(q.summary["total_rows"], 2);
    let r = f
        .render(&ctx, &p, &json!({"view": "top", "width": 800}))
        .unwrap();
    assert_eq!(png_size(&role(&r, "top").unwrap().path).0, 800);
    let i = f.inspect(&ctx, &p, &json!({"elements": false})).unwrap();
    assert_eq!(i.summary["revit"]["release"], 2020);
    assert_eq!(i.summary["elements"]["decoded"], false);
}

#[test]
fn diff_project_2023_vs_2025() {
    let (Some(a), Some(b)) = (sample("office2023.rvt"), sample("office2025.rvt")) else {
        return;
    };
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg)
        .diff(&ctx, &a, &b, &json!({"view": "iso"}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["identity"]["release"]["before"], 2023);
    assert_eq!(s["identity"]["release"]["after"], 2025);
    assert_eq!(s["elements"]["before"], 134);
    assert_eq!(s["elements"]["after"], 134);
    assert!(is_png(&role(&r, "before").unwrap().path));
    assert!(is_png(&role(&r, "after").unwrap().path));
    assert!(role(&r, "preview-before").is_some());
}

#[test]
fn diff_family_2016_vs_2021() {
    let (Some(a), Some(b)) = (sample("roomtag.rfa"), sample("tag2021.rfa")) else {
        return;
    };
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).diff(&ctx, &a, &b, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["identity"]["release"]["before"], 2016);
    assert_eq!(s["identity"]["release"]["after"], 2021);
    assert_eq!(s["identity"]["name"]["after"], "3dSpatialElementTag");
    let fp = &s["family_type_parameters"];
    let n = |k: &str| fp[k].as_u64().unwrap();
    assert!(
        n("added_count") + n("removed_count") + n("changed_count") > 0,
        "{fp}"
    );
    assert!(is_png(&role(&r, "after").unwrap().path));
}

#[test]
fn project_2019_render() {
    let Some(p) = sample("gentk.rvt") else { return };
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).render(&ctx, &p, &json!({})).unwrap();
    assert_eq!(r.summary["release"], 2019);
    assert_eq!(r.summary["geometry"]["rendered"], true);
    let classes: Vec<&str> = r.summary["geometry"]["classes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["ifc_class"].as_str().unwrap())
        .collect();
    assert!(
        classes.contains(&"IFCWALL") && classes.contains(&"IFCWINDOW"),
        "{classes:?}"
    );
}

#[test]
fn deadline_is_respected() {
    let Some(p) = sample("office2023.rvt") else {
        return;
    };
    let reg = registry();
    let t = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::new(t.path(), Duration::from_secs(1)).unwrap();
    ctx.deadline = std::time::Instant::now();
    assert!(matches!(
        fmt(&reg).query(&ctx, &p, &json!({})),
        Err(FmtError::Timeout)
    ));
}

/// World-space (feet, Z-up) boxes of the GLB's element nodes, keyed by node name, with their IFC class.
fn glb_boxes(glb: &Path) -> Vec<(String, String, [f64; 3], [f64; 3])> {
    let b = std::fs::read(glb).unwrap();
    let n = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
    let d: Value = serde_json::from_slice(&b[20..20 + n]).unwrap();
    let mut out = Vec::new();
    for node in d["nodes"].as_array().unwrap() {
        let (Some(mesh), Some(ty)) = (node["mesh"].as_u64(), node["extras"]["ifcType"].as_str())
        else {
            continue;
        };
        let acc = &d["accessors"]
            [d["meshes"][mesh as usize]["primitives"][0]["attributes"]["POSITION"]
                .as_u64()
                .unwrap() as usize];
        let v = |k: &str| -> [f64; 3] { std::array::from_fn(|i| acc[k][i].as_f64().unwrap()) };
        let (lo, hi) = (v("min"), v("max"));
        let m: Vec<f64> = match node["matrix"].as_array() {
            Some(a) => a.iter().map(|x| x.as_f64().unwrap()).collect(),
            None => vec![
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
            ],
        };
        let (mut wlo, mut whi) = ([f64::MAX; 3], [f64::MIN; 3]);
        for c in 0..8 {
            let p = [
                if c & 1 == 0 { lo[0] } else { hi[0] },
                if c & 2 == 0 { lo[1] } else { hi[1] },
                if c & 4 == 0 { lo[2] } else { hi[2] },
            ];
            for r in 0..3 {
                let w = m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r];
                wlo[r] = wlo[r].min(w);
                whi[r] = whi[r].max(w);
            }
        }
        out.push((
            node["name"].as_str().unwrap_or("").to_string(),
            ty.to_string(),
            wlo,
            whi,
        ));
    }
    out
}

/// The 2023 office sample's one desk (M_Desk 312290) lies outside the building. This test proves that is the
/// source model, not a placement bug: the desk is on Level 0, the raw partition record holds the same centre the
/// GLB draws (no transform applied twice or dropped), and Revit's own plan thumbnail shows the desk at the very
/// pixels the same plan mapping predicts, apart from the building outline.
#[test]
fn desk_placement_matches_revit_thumbnail() {
    let Some(p) = sample("office2023.rvt") else {
        return;
    };
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let glb = f.convert(&ctx, &p, "glb", &json!({})).unwrap();
    let boxes = glb_boxes(&glb.outputs[0].path);
    let desk = boxes
        .iter()
        .find(|b| b.1 == "IFCFURNITURE" && b.0.ends_with(":312290"))
        .expect("desk 312290");
    let building: Vec<_> = boxes
        .iter()
        .filter(|b| ["IFCWALL", "IFCCURTAINWALL", "IFCSLAB", "IFCPLATE"].contains(&b.1.as_str()))
        .collect();
    let (mut blo, mut bhi) = ([f64::MAX; 3], [f64::MIN; 3]);
    for b in &building {
        for i in 0..3 {
            blo[i] = blo[i].min(b.2[i]);
            bhi[i] = bhi[i].max(b.3[i]);
        }
    }
    let slab_top = building
        .iter()
        .filter(|b| b.1 == "IFCSLAB")
        .map(|b| b.3[2])
        .fold(f64::MIN, f64::max);

    // On the storey: Level 0 is at 0 m, the slab's top is there, and the desk stands on it.
    let st = f
        .query(&ctx, &p, &json!({"source": "storeys", "name": "Level 0"}))
        .unwrap();
    assert_eq!(st.summary["rows"][0]["elevation_m"], "0");
    assert!(
        slab_top.abs() < 1e-3 && desk.2[2].abs() < 1e-3,
        "desk z {} slab top {slab_top}",
        desk.2[2]
    );
    // Outside the building in plan: wholly to its -X side, within its Y range.
    assert!(
        desk.3[0] < blo[0] - 15.0,
        "desk {:?} building min x {}",
        desk.3,
        blo[0]
    );
    assert!(desk.2[1] > blo[1] && desk.3[1] < bhi[1]);

    // The raw element record's bbox centre is the GLB's centre: no transform dropped or applied twice.
    let rec = f
        .query(&ctx, &p, &json!({"source": "records", "id": 312290}))
        .unwrap();
    let fields = rec.summary["rows"][0]["fields"]
        .as_str()
        .unwrap()
        .to_string();
    let field = |k: &str| -> f64 {
        fields
            .split("; ")
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("{k} in {fields}"))
            .parse()
            .unwrap()
    };
    assert!((field("m_locationX") - (desk.2[0] + desk.3[0]) / 2.0).abs() < 0.01);
    assert!((field("m_locationY") - (desk.2[1] + desk.3[1]) / 2.0).abs() < 0.01);

    // Revit's own plan thumbnail: map model XY to pixels with the building outline's uniform scale.
    let prev = f.convert(&ctx, &p, "png", &json!({})).unwrap();
    let dec = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(&prev.outputs[0].path).unwrap(),
    ));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let (w, h, bpp) = (
        info.width as i64,
        info.height as i64,
        info.color_type.samples() as i64,
    );
    let dark = |x: i64, y: i64| {
        x >= 0 && y >= 0 && x < w && y < h && buf[((y * w + x) * bpp) as usize] < 128
    };
    // The building outline: the largest 8-connected set of dark pixels.
    let mut seen = vec![false; (w * h) as usize];
    let mut best: Vec<(i64, i64)> = vec![];
    for y0 in 0..h {
        for x0 in 0..w {
            if !dark(x0, y0) || seen[(y0 * w + x0) as usize] {
                continue;
            }
            let (mut comp, mut stack) = (vec![], vec![(x0, y0)]);
            seen[(y0 * w + x0) as usize] = true;
            while let Some((x, y)) = stack.pop() {
                comp.push((x, y));
                for (dx, dy) in [
                    (-1, -1),
                    (0, -1),
                    (1, -1),
                    (-1, 0),
                    (1, 0),
                    (-1, 1),
                    (0, 1),
                    (1, 1),
                ] {
                    let (nx, ny) = (x + dx, y + dy);
                    if dark(nx, ny) && !seen[(ny * w + nx) as usize] {
                        seen[(ny * w + nx) as usize] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            if comp.len() > best.len() {
                best = comp;
            }
        }
    }
    let px_lo = best.iter().map(|p| p.0).min().unwrap() as f64;
    let px_hi = best.iter().map(|p| p.0).max().unwrap() as f64;
    let py_lo = best.iter().map(|p| p.1).min().unwrap() as f64;
    let s = (px_hi - px_lo) / (bhi[0] - blo[0]);
    let to_px = |x: f64, y: f64| (px_lo + (x - blo[0]) * s, py_lo + (bhi[1] - y) * s);
    let (x0, y1) = to_px(desk.2[0], desk.2[1]);
    let (x1, y0) = to_px(desk.3[0], desk.3[1]);
    let in_building = |x: i64, y: i64| best.contains(&(x, y));
    let hits: Vec<(i64, i64)> = ((y0 - 1.5).floor() as i64..=(y1 + 1.5).ceil() as i64)
        .flat_map(|y| ((x0 - 1.5).floor() as i64..=(x1 + 1.5).ceil() as i64).map(move |x| (x, y)))
        .filter(|&(x, y)| dark(x, y) && !in_building(x, y))
        .collect();
    assert!(
        hits.len() >= 3,
        "Revit's thumbnail has no mark where the desk maps ({x0:.1}..{x1:.1}, {y0:.1}..{y1:.1})"
    );
}
