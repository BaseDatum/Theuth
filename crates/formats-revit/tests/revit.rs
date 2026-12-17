//! Revit format tests on real files: committed fixtures (Revit 2013/2014 families, rvt-rs synthetic projects) and,
//! when present, larger public samples in `/tmp/rvt-samples` (see tests/fixtures/SOURCES.md).

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, OutputKind, Registry};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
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
            (Ctx::new(t.path(), Duration::from_secs(300)).unwrap(), Some(t))
        }
    }
}

fn is_png(p: &Path) -> bool {
    std::fs::read(p).map(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")).unwrap_or(false)
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    (u32::from_be_bytes(b[16..20].try_into().unwrap()), u32::from_be_bytes(b[20..24].try_into().unwrap()))
}

fn role<'a>(r: &'a formats::OpResult, role: &str) -> Option<&'a formats::Output> {
    r.outputs.iter().find(|o| o.role.as_deref() == Some(role))
}

#[test]
fn sniff_and_detect() {
    let reg = registry();
    let f = fmt(&reg);
    for name in ["bricks.rfa", "empty.rfa", "synthetic-architectural-2024.rvt"] {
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
        let props = s["properties"].as_object().unwrap_or_else(|| panic!("{op:?} has no properties"));
        for (k, v) in props {
            assert!(v.get("description").is_some(), "{op:?}.{k} lacks a description");
        }
    }
}

#[test]
fn inspect_family_2013() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).inspect(&ctx, &fixture("empty.rfa"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["revit"]["release"], 2013);
    assert_eq!(s["revit"]["build"], "20120221_2030(x64)");
    assert_eq!(s["file"]["kind"], "family");
    assert_eq!(s["category"], "Mass");
    assert_eq!(s["worksharing"]["workshared"], false);
    let types = s["part_atom"]["family_types"].as_array().unwrap();
    assert_eq!(types[0]["parameters"][0]["name"], "Default_Elevation");
    assert!(s["streams"]["count"].as_u64().unwrap() >= 5);
    assert!(s["streams"]["list"].as_array().unwrap().iter().any(|x| x["name"] == "BasicFileInfo"));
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
    let r = fmt(&reg).inspect(&ctx, &fixture("synthetic-structural-2023.rvt"), &json!({"streams": false})).unwrap();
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
    assert!(r.summary["rows"].as_array().unwrap().iter().any(|row| row["parameter"] == "Default_Elevation"));

    let r = f.query(&ctx, &p, &json!({"source": "file_info", "name": "Username"})).unwrap();
    let rows = r.summary["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| row["key"].as_str().unwrap().to_lowercase().contains("username")));

    let r = f.query(&ctx, &p, &json!({"source": "streams"})).unwrap();
    assert!(r.summary["rows"].as_array().unwrap().iter().any(|row| row["name"] == "RevitPreview4.0"));

    let r = f.query(&ctx, &p, &json!({"source": "classes", "class": "Wall", "limit": 5})).unwrap();
    assert!(r.summary["total_rows"].as_u64().unwrap() > 5);
    assert_eq!(r.summary["returned"], 5);
    assert!(r.truncated);
    assert!(r.outputs.iter().any(|o| o.kind == OutputKind::Table), "more than 50 rows => CSV");

    assert!(matches!(f.query(&ctx, &p, &json!({"source": "elements"})), Err(FmtError::Unsupported(_))));
    assert!(matches!(f.query(&ctx, &p, &json!({"source": "nope"})), Err(FmtError::Args(_))));
}

#[test]
fn render_family_gives_preview_and_says_why_no_geometry() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).render(&ctx, &fixture("bricks.rfa"), &json!({})).unwrap();
    assert!(is_png(&role(&r, "preview").unwrap().path));
    assert_eq!(r.summary["geometry"]["rendered"], false);
    assert!(r.summary["geometry"]["reason"].as_str().unwrap().contains("family"));
    assert!(matches!(fmt(&reg).render(&ctx, &fixture("bricks.rfa"), &json!({"view": "side"})), Err(FmtError::Args(_))));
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

    assert!(matches!(f.convert(&ctx, &p, "glb", &json!({})), Err(FmtError::Unsupported(_))));
    assert!(matches!(f.convert(&ctx, &p, "dwg", &json!({})), Err(FmtError::Unsupported(_))));
}

#[test]
fn diff_two_families() {
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).diff(&ctx, &fixture("empty.rfa"), &fixture("bricks.rfa"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["metadata_identical"], false);
    assert_eq!(s["identity"]["name"]["before"], "empty");
    assert_eq!(s["identity"]["name"]["after"], "bricks");
    assert!(s["streams"]["changed_count"].as_u64().unwrap() > 0);
    assert!(is_png(&role(&r, "before").unwrap().path));
    assert!(is_png(&role(&r, "after").unwrap().path));

    let same = fmt(&reg).diff(&ctx, &fixture("bricks.rfa"), &fixture("bricks.rfa"), &json!({})).unwrap();
    assert_eq!(same.summary["metadata_identical"], true);
}

// ----- larger public samples (skip when absent) -----

#[test]
fn project_2023_inspect_query_render_convert() {
    let Some(p) = sample("office2023.rvt") else { return };
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let r = f.inspect(&ctx, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["revit"]["release"], 2023);
    assert_eq!(s["elements"]["decoded"], true);
    assert_eq!(s["elements"]["by_ifc_class"]["IFCWALL"], 12);
    assert_eq!(s["elements"]["storeys"].as_array().unwrap().len(), 2);

    let q = f.query(&ctx, &p, &json!({"ifc_class": "wall", "with_properties": true})).unwrap();
    let rows = q.summary["rows"].as_array().unwrap();
    assert!(rows.len() >= 12, "walls + curtain walls");
    assert!(rows.iter().all(|row| row["ifc_class"].as_str().unwrap().contains("WALL")));
    assert!(rows.iter().all(|row| !row["global_id"].as_str().unwrap().is_empty()));
    let gid = rows[0]["global_id"].as_str().unwrap().to_string();
    let one = f.query(&ctx, &p, &json!({"id": gid})).unwrap();
    assert_eq!(one.summary["total_rows"], 1);
    // The first exterior wall is Revit element 305347; the element and its raw record share that id.
    let wall = f.query(&ctx, &p, &json!({"id": 305347})).unwrap();
    assert_eq!(wall.summary["rows"][0]["ifc_class"], "IFCWALL");
    assert!(wall.summary["rows"][0]["name"].as_str().unwrap().contains("Wall-Ext_102Bwk"));
    let rec = f.query(&ctx, &p, &json!({"source": "records", "id": [305347]})).unwrap();
    assert_eq!(rec.summary["rows"][0]["class"], "Wall");

    let st = f.query(&ctx, &p, &json!({"source": "storeys"})).unwrap();
    assert_eq!(st.summary["rows"][1]["elevation_m"], "4");

    let rec = f.query(&ctx, &p, &json!({"source": "records", "class": "Wall", "limit": 20})).unwrap();
    assert!(rec.summary["total_rows"].as_u64().unwrap() > 0);
    let id: u64 = rec.summary["rows"][0]["id"].as_str().unwrap().parse().unwrap();
    let byid = f.query(&ctx, &p, &json!({"source": "records", "id": id, "with_properties": true})).unwrap();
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
    assert!(std::fs::read(&c.outputs[0].path).unwrap().starts_with(b"glTF"));
    let c = f.convert(&ctx, &p, "json", &json!({})).unwrap();
    let doc: Value = serde_json::from_slice(&std::fs::read(&c.outputs[0].path).unwrap()).unwrap();
    assert_eq!(doc["elements"]["list"].as_array().unwrap().len(), 134);
}

#[test]
fn project_2020_mep_and_top_view() {
    let Some(p) = sample("connector2020.rvt") else { return };
    let reg = registry();
    let f = fmt(&reg);
    let (ctx, _t) = ctx();
    let q = f.query(&ctx, &p, &json!({"ifc_class": "pipesegment"})).unwrap();
    assert_eq!(q.summary["total_rows"], 2);
    let r = f.render(&ctx, &p, &json!({"view": "top", "width": 800})).unwrap();
    assert_eq!(png_size(&role(&r, "top").unwrap().path).0, 800);
    let i = f.inspect(&ctx, &p, &json!({"elements": false})).unwrap();
    assert_eq!(i.summary["revit"]["release"], 2020);
    assert_eq!(i.summary["elements"]["decoded"], false);
}

#[test]
fn diff_project_2023_vs_2025() {
    let (Some(a), Some(b)) = (sample("office2023.rvt"), sample("office2025.rvt")) else { return };
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).diff(&ctx, &a, &b, &json!({"view": "iso"})).unwrap();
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
    let (Some(a), Some(b)) = (sample("roomtag.rfa"), sample("tag2021.rfa")) else { return };
    let reg = registry();
    let (ctx, _t) = ctx();
    let r = fmt(&reg).diff(&ctx, &a, &b, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["identity"]["release"]["before"], 2016);
    assert_eq!(s["identity"]["release"]["after"], 2021);
    assert_eq!(s["identity"]["name"]["after"], "3dSpatialElementTag");
    let fp = &s["family_type_parameters"];
    let n = |k: &str| fp[k].as_u64().unwrap();
    assert!(n("added_count") + n("removed_count") + n("changed_count") > 0, "{fp}");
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
    let classes: Vec<&str> =
        r.summary["geometry"]["classes"].as_array().unwrap().iter().map(|c| c["ifc_class"].as_str().unwrap()).collect();
    assert!(classes.contains(&"IFCWALL") && classes.contains(&"IFCWINDOW"), "{classes:?}");
}

#[test]
fn deadline_is_respected() {
    let Some(p) = sample("office2023.rvt") else { return };
    let reg = registry();
    let t = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::new(t.path(), Duration::from_secs(1)).unwrap();
    ctx.deadline = std::time::Instant::now();
    assert!(matches!(fmt(&reg).query(&ctx, &p, &json!({})), Err(FmtError::Timeout)));
}
