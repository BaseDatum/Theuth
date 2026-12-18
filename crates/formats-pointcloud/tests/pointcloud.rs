use formats::{Ctx, Format, OpResult, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_pointcloud::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(120)).unwrap()
}

fn fmt<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

fn las_count(p: &Path) -> u64 {
    let mut r = las::Reader::from_path(p).unwrap();
    r.read_all().unwrap().len() as u64
}

fn is_png(p: &Path) -> bool {
    std::fs::read(p)
        .map(|b| b.starts_with(b"\x89PNG"))
        .unwrap_or(false)
}

fn csv_rows(p: &Path) -> usize {
    std::fs::read_to_string(p).unwrap().lines().count() - 1
}

fn class_count(res: &OpResult, code: u64) -> u64 {
    res.summary["stats"]["classification"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == code)
        .map(|c| c["count"].as_u64().unwrap())
        .unwrap_or(0)
}

#[test]
fn detects_every_fixture() {
    let r = reg();
    for (file, id) in [
        ("simple.las", "las"),
        ("autzen.laz", "las"),
        ("bunnyFloat.e57", "e57"),
        ("house_2_ok_ascii.ply", "ply"),
        ("tetrahedron_little_endian.ply", "ply"),
        ("ascii.pcd", "pcd"),
        ("demo_compressed.pcd", "pcd"),
    ] {
        assert_eq!(r.detect(&fx(file)).unwrap().info().id, id, "{file}");
    }
}

#[test]
fn inspect_las_header_stats_and_classes() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let res = fmt(&r, "las")
        .inspect(&ctx(&d), &fx("simple.las"), &json!({}))
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["point_count"], 1065);
    assert_eq!(s["header"]["version"], "1.2");
    assert_eq!(s["header"]["point_format"], 3);
    assert!(s["attributes"].as_array().unwrap().contains(&json!("red")));
    assert_eq!(s["stats"]["points"], 1065);
    assert_eq!(s["stats"]["complete"], true);
    let total: u64 = s["stats"]["classification"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["count"].as_u64().unwrap())
        .sum();
    assert_eq!(total, 1065);
    // Streamed bounds agree with the header bounds.
    for k in 0..3 {
        let a = s["stats"]["bounds"]["min"][k].as_f64().unwrap();
        let b = s["header_bounds"]["min"][k].as_f64().unwrap();
        assert!((a - b).abs() < 0.01, "{a} vs {b}");
    }
    assert!(s["stats"]["returns"].as_array().unwrap().len() > 1);
}

#[test]
fn inspect_las_crs_and_laz_and_14() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let s = fmt(&r, "las")
        .inspect(&c, &fx("epsg_4326.las"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["crs"]["epsg"], 4326, "{}", s["crs"]);
    let s = fmt(&r, "las")
        .inspect(&c, &fx("autzen.laz"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["header"]["compressed"], true);
    assert_eq!(s["stats"]["points"], las_count(&fx("autzen.laz")));
    let s = fmt(&r, "las")
        .inspect(&c, &fx("test1_4.las"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["header"]["version"], "1.4");
    assert_eq!(
        s["stats"]["points"].as_u64().unwrap(),
        las_count(&fx("test1_4.las"))
    );
    let s = fmt(&r, "las")
        .inspect(&c, &fx("extrabytes.laz"), &json!({"stats": false}))
        .unwrap()
        .summary;
    assert!(s["header"]["extra_bytes_per_point"].as_u64().unwrap() > 0);
    assert!(s.get("stats").is_none());
}

#[test]
fn inspect_e57_scans_and_images() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let s = fmt(&r, "e57")
        .inspect(&c, &fx("bunnyFloat.e57"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["header"]["scan_count"], 1);
    assert!(s["point_count"].as_u64().unwrap() > 30_000);
    assert_eq!(s["stats"]["points"], s["point_count"]);
    let s = fmt(&r, "e57")
        .inspect(&c, &fx("tinyCartesianFloatRgb.e57"), &json!({}))
        .unwrap()
        .summary;
    assert!(s["attributes"].as_array().unwrap().contains(&json!("red")));
    let res = fmt(&r, "e57")
        .inspect(
            &c,
            &fx("tiny_pc_and_images.e57"),
            &json!({"extract_images": true}),
        )
        .unwrap();
    let n = res.summary["header"]["image_count"].as_u64().unwrap();
    assert!(n > 0);
    assert_eq!(res.outputs.len() as u64, n);
    for o in &res.outputs {
        assert!(std::fs::metadata(&o.path).unwrap().len() > 0);
    }
    // Spherical-only scans are converted to Cartesian points.
    let s = fmt(&r, "e57")
        .inspect(&c, &fx("tiny_spherical.e57"), &json!({}))
        .unwrap()
        .summary;
    assert!(s["stats"]["points"].as_u64().unwrap() > 0);
}

#[test]
fn inspect_ply_and_pcd() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let s = fmt(&r, "ply")
        .inspect(&c, &fx("house_2_ok_ascii.ply"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["point_count"], 5);
    assert_eq!(s["header"]["faces"], 3);
    assert_eq!(s["stats"]["bounds"]["max"][1], 2.0);
    let s = fmt(&r, "ply")
        .inspect(&c, &fx("tetrahedron_little_endian.ply"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["stats"]["points"], s["point_count"]);
    let s = fmt(&r, "pcd")
        .inspect(&c, &fx("ascii.pcd"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["point_count"], 213);
    assert_eq!(s["stats"]["points"], 213);
    assert!(s["attributes"].as_array().unwrap().contains(&json!("red")));
    let s = fmt(&r, "pcd")
        .inspect(&c, &fx("demo_compressed.pcd"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["header"]["data"], "binarycompressed");
    assert_eq!(s["stats"]["points"], s["point_count"]);
}

#[test]
fn query_filters_on_las() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fmt(&r, "las");
    let all = f.inspect(&c, &fx("simple.las"), &json!({})).unwrap();
    let ground = class_count(&all, 2);
    assert!(ground > 0);
    let q = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"filter": {"classification": [2]}}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"].as_u64().unwrap(), ground);

    let q = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"filter": {"returns": "first"}}),
        )
        .unwrap();
    let firsts: u64 = all.summary["stats"]["returns"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["return"] == 1)
        .map(|r| r["count"].as_u64().unwrap())
        .sum();
    assert_eq!(q.summary["matched"].as_u64().unwrap(), firsts);

    // bbox: lower-left quarter in XY; polygon covering the same square must match the same points.
    let b = &all.summary["stats"]["bounds"];
    let (x0, y0) = (b["min"][0].as_f64().unwrap(), b["min"][1].as_f64().unwrap());
    let (x1, y1) = (b["max"][0].as_f64().unwrap(), b["max"][1].as_f64().unwrap());
    let (mx, my) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let qb = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"filter": {"bbox": [x0 - 1.0, y0 - 1.0, mx, my]}}),
        )
        .unwrap();
    let qp = f
        .query(&c, &fx("simple.las"), &json!({"filter": {"polygon": [[x0 - 1.0, y0 - 1.0], [mx, y0 - 1.0], [mx, my], [x0 - 1.0, my]]}}))
        .unwrap();
    let nb = qb.summary["matched"].as_u64().unwrap();
    assert!(nb > 0 && nb < 1065);
    assert_eq!(nb, qp.summary["matched"].as_u64().unwrap());
    assert!(qb.summary["stats"]["bounds"]["max"][0].as_f64().unwrap() <= mx);
}

#[test]
fn query_points_sample_and_write() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fmt(&r, "las");
    let q = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"mode": "points", "limit": 800}),
        )
        .unwrap();
    assert_eq!(q.summary["rows"].as_array().unwrap().len(), c.max_rows);
    assert!(q.truncated);
    assert_eq!(csv_rows(&q.outputs[0].path), 800);
    let row = &q.summary["rows"][0];
    assert!(row["x"].is_number() && row["classification"].is_number());

    let q = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"mode": "sample", "n": 50, "columns": ["x", "y", "z", "intensity"]}),
        )
        .unwrap();
    assert_eq!(q.summary["sampled"], 50);
    let text = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert_eq!(text.lines().next().unwrap(), "x,y,z,intensity");
    assert_eq!(text.lines().count(), 51);

    let q = f
        .query(
            &c,
            &fx("autzen.laz"),
            &json!({"filter": {"z_min": 420.0}, "write": "laz"}),
        )
        .unwrap();
    let n = q.summary["matched"].as_u64().unwrap();
    let out = &q.outputs.last().unwrap().path;
    assert_eq!(las_count(out), n);
    assert!(
        las::Reader::from_path(out)
            .unwrap()
            .header()
            .point_format()
            .is_compressed
    );

    let err = f
        .query(&c, &fx("simple.las"), &json!({"columns": ["nope"]}))
        .unwrap_err();
    assert!(err.to_string().contains("nope"));
}

#[test]
fn query_e57_ply_pcd() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let q = fmt(&r, "e57")
        .query(
            &c,
            &fx("bunnyFloat.e57"),
            &json!({"mode": "sample", "n": 10}),
        )
        .unwrap();
    assert_eq!(q.summary["sampled"], 10);
    assert!(
        q.summary["columns"]
            .as_array()
            .unwrap()
            .contains(&json!("scan_index"))
    );
    let q = fmt(&r, "ply")
        .query(
            &c,
            &fx("house_2_ok_ascii.ply"),
            &json!({"filter": {"bbox": [0.0, -2.0, 2.0, 3.0]}}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 3); // (1,-1) (1,1) (0,2)
    let q = fmt(&r, "pcd")
        .query(&c, &fx("ascii.pcd"), &json!({"mode": "points", "limit": 5}))
        .unwrap();
    assert_eq!(q.summary["rows"].as_array().unwrap().len(), 5);
}

#[test]
fn convert_round_trips() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let las_f = fmt(&r, "las");
    // las -> laz -> las keeps every record and the header.
    let laz = las_f
        .convert(&c, &fx("simple.las"), "laz", &json!({}))
        .unwrap();
    let laz_path = &laz.outputs[0].path;
    assert_eq!(las_count(laz_path), 1065);
    let back = las_f.convert(&c, laz_path, "las", &json!({})).unwrap();
    let mut a = las::Reader::from_path(fx("simple.las")).unwrap();
    let mut b = las::Reader::from_path(&back.outputs[0].path).unwrap();
    assert_eq!(
        a.header().point_format().to_u8().unwrap(),
        b.header().point_format().to_u8().unwrap()
    );
    let (pa, pb) = (a.read_all().unwrap(), b.read_all().unwrap());
    assert_eq!(
        pa.points().map(|p| p.unwrap()).collect::<Vec<_>>(),
        pb.points().map(|p| p.unwrap()).collect::<Vec<_>>()
    );
    // CRS VLRs survive.
    let crs = las_f
        .convert(&c, &fx("epsg_4326.las"), "laz", &json!({}))
        .unwrap();
    let s = las_f
        .inspect(&c, &crs.outputs[0].path, &json!({"stats": false}))
        .unwrap()
        .summary;
    assert_eq!(s["crs"]["epsg"], 4326);

    // e57 -> las keeps the points and colours.
    let e = fmt(&r, "e57")
        .convert(&c, &fx("tinyCartesianFloatRgb.e57"), "las", &json!({}))
        .unwrap();
    let src = fmt(&r, "e57")
        .inspect(&c, &fx("tinyCartesianFloatRgb.e57"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(
        las_count(&e.outputs[0].path),
        src["stats"]["points"].as_u64().unwrap()
    );
    let h = las::Reader::from_path(&e.outputs[0].path).unwrap();
    assert!(h.header().point_format().has_color);
    let e = fmt(&r, "e57")
        .convert(&c, &fx("bunnyFloat.e57"), "laz", &json!({}))
        .unwrap();
    assert_eq!(
        e.summary["written_points"],
        src_points(&r, &c, "e57", "bunnyFloat.e57")
    );

    // ply / pcd -> las.
    let p = fmt(&r, "ply")
        .convert(&c, &fx("house_2_ok_ascii.ply"), "las", &json!({}))
        .unwrap();
    let mut pr = las::Reader::from_path(&p.outputs[0].path).unwrap();
    let pts: Vec<las::Point> = pr
        .read_all()
        .unwrap()
        .points()
        .map(|p| p.unwrap())
        .collect();
    assert_eq!(pts.len(), 5);
    assert!((pts[4].y - 2.0).abs() < 1e-6);
    let p = fmt(&r, "pcd")
        .convert(&c, &fx("ascii.pcd"), "laz", &json!({}))
        .unwrap();
    assert_eq!(las_count(&p.outputs[0].path), 213);

    // csv, decimated.
    let v = las_f
        .convert(&c, &fx("simple.las"), "csv", &json!({"max_points": 100}))
        .unwrap();
    let rows = csv_rows(&v.outputs[0].path);
    assert!((90..=100).contains(&rows), "{rows}");
    assert!(
        las_f
            .convert(&c, &fx("simple.las"), "e57", &json!({}))
            .is_err()
    );
}

fn src_points(r: &Registry, c: &Ctx, id: &str, file: &str) -> Value {
    fmt(r, id)
        .inspect(c, &fx(file), &json!({}))
        .unwrap()
        .summary["stats"]["points"]
        .clone()
}

#[test]
fn render_every_format() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for (id, file, color) in [
        ("las", "simple.las", "auto"),
        ("las", "simple.las", "classification"),
        ("las", "autzen.laz", "intensity"),
        ("e57", "bunnyFloat.e57", "height"),
        ("e57", "tinyCartesianFloatRgb.e57", "auto"),
        ("ply", "house_2_ok_ascii.ply", "auto"),
        ("pcd", "ascii.pcd", "auto"),
    ] {
        let res = fmt(&r, id)
            .render(&c, &fx(file), &json!({"color_by": color}))
            .unwrap();
        assert_eq!(res.outputs.len(), 2, "{file}");
        for o in &res.outputs {
            assert!(is_png(&o.path), "{}", o.path.display());
        }
        assert!(res.summary["rendered_points"].as_u64().unwrap() > 0);
    }
    // The Stanford bunny is stored Y-up with no pose: auto renders it upright; LAS stays Z-up.
    let res = fmt(&r, "e57")
        .render(&c, &fx("bunnyFloat.e57"), &json!({"views": ["front"]}))
        .unwrap();
    assert!(
        res.summary["up_axis"].as_str().unwrap().starts_with('y'),
        "{}",
        res.summary["up_axis"]
    );
    let res = fmt(&r, "e57")
        .render(
            &c,
            &fx("bunnyFloat.e57"),
            &json!({"views": ["front"], "up_axis": "z"}),
        )
        .unwrap();
    assert!(res.summary["up_axis"].as_str().unwrap().starts_with('z'));
    let res = fmt(&r, "las")
        .render(&c, &fx("simple.las"), &json!({"views": ["top"]}))
        .unwrap();
    assert!(res.summary["up_axis"].as_str().unwrap().starts_with('z'));
    assert!(
        fmt(&r, "las")
            .render(&c, &fx("simple.las"), &json!({"up_axis": "x"}))
            .is_err()
    );
    let res = fmt(&r, "las")
        .render(&c, &fx("simple.las"), &json!({"color_by": "auto"}))
        .unwrap();
    assert_eq!(res.summary["color_by"], "rgb");
    let res = fmt(&r, "las")
        .render(
            &c,
            &fx("simple.las"),
            &json!({"views": ["front"], "max_points": 100}),
        )
        .unwrap();
    assert_eq!(res.outputs.len(), 1);
    assert!(res.truncated);
    assert!(res.summary["rendered_points"].as_u64().unwrap() <= 100);
    assert!(
        fmt(&r, "pcd")
            .render(&c, &fx("ascii.pcd"), &json!({"color_by": "classification"}))
            .is_err()
    );
}

#[test]
fn diff_las_after_removing_ground() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fmt(&r, "las");
    let edited = f
        .query(
            &c,
            &fx("simple.las"),
            &json!({"filter": {"exclude_classification": [2]}, "write": "las"}),
        )
        .unwrap();
    let b = edited.outputs.last().unwrap().path.clone();
    let res = f
        .diff(
            &c,
            &fx("simple.las"),
            &b,
            &json!({"color_by": "classification"}),
        )
        .unwrap();
    let s = &res.summary;
    let removed = s["count"]["delta"].as_i64().unwrap();
    assert!(removed < 0);
    let ch = s["classification_changes"].as_array().unwrap();
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0]["code"], 2);
    assert_eq!(ch[0]["after"], 0);
    assert_eq!(ch[0]["delta"].as_i64().unwrap(), removed);
    assert!(s["spatial"]["changed_cells"].as_u64().unwrap() > 0);
    assert!(
        s["spatial"]["largest_changes"][0]["kind"]
            .as_str()
            .is_some()
    );
    let roles: Vec<&str> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert_eq!(roles, ["before", "after", "change"]);
    for o in &res.outputs {
        assert!(is_png(&o.path));
    }
    // A diff of a file with itself reports nothing.
    let same = f
        .diff(&c, &fx("simple.las"), &fx("simple.las"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(same["count"]["delta"], 0);
    assert_eq!(same["header_changes"].as_array().unwrap().len(), 0);
    assert_eq!(same["spatial"]["changed_cells"], 0);
}

#[test]
fn diff_across_formats() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let laz = fmt(&r, "e57")
        .convert(&c, &fx("bunnyFloat.e57"), "laz", &json!({}))
        .unwrap();
    let res = fmt(&r, "e57")
        .diff(&c, &fx("bunnyFloat.e57"), &laz.outputs[0].path, &json!({}))
        .unwrap();
    assert_eq!(res.summary["count"]["delta"], 0);
    // Quantisation to the LAS scale keeps bounds within a millimetre.
    for k in 0..3 {
        assert!(
            res.summary["bounds"]["delta_min"][k]
                .as_f64()
                .unwrap()
                .abs()
                < 1e-3
        );
    }
}

/// Larger PDAL sample; runs only when present (`/tmp/pcsamples/autzen_trim.las`).
#[test]
fn large_optional_autzen_trim() {
    let p = Path::new("/tmp/pcsamples/autzen_trim.las");
    if !p.exists() {
        return;
    }
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let res = fmt(&r, "las")
        .render(&c, p, &json!({"color_by": "classification"}))
        .unwrap();
    assert!(is_png(&res.outputs[0].path));
    let s = fmt(&r, "las").inspect(&c, p, &json!({})).unwrap().summary;
    assert_eq!(s["stats"]["points"], s["point_count"]);
}
