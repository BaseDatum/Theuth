use formats::{Ctx, Format, Registry};
use serde_json::json;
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
    Ctx::new(dir.path(), Duration::from_secs(300)).unwrap()
}

fn fmt<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

/// x, y, z (cm), intensity, class, return, returns, rgb.
type Row = (i64, i64, i64, u16, u8, u8, u8, Option<[u16; 3]>);

/// Every point of a LAS/LAZ/COPC file as comparable tuples, sorted.
fn points(p: &Path) -> Vec<Row> {
    let mut r = las::Reader::from_path(p).unwrap();
    let mut v: Vec<_> = r
        .read_all()
        .unwrap()
        .points()
        .map(|p| {
            let p = p.unwrap();
            let q = |v: f64| (v * 100.0).round() as i64;
            (
                q(p.x),
                q(p.y),
                q(p.z),
                p.intensity,
                u8::from(p.classification),
                p.return_number,
                p.number_of_returns,
                p.color.map(|c| [c.red, c.green, c.blue]),
            )
        })
        .collect();
    v.sort();
    v
}

#[test]
fn copc_fixture_inspect_lod_and_node_limited_query() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    // las-rs's autzen.copc.laz: a one-node COPC written by PDAL.
    let s = fmt(&r, "copc")
        .inspect(&c, &fx("autzen.copc.laz"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(r.detect(&fx("autzen.copc.laz")).unwrap().info().id, "copc");
    assert_eq!(s["header"]["copc"]["levels"][0]["points"], 107);
    assert_eq!(s["stats"]["points"], 107);

    // A multi-level tree: simple.las rebuilt with small leaves.
    let built = fmt(&r, "las")
        .convert(
            &c,
            &fx("simple.las"),
            "copc",
            &json!({"copc_leaf_points": 100}),
        )
        .unwrap();
    let p = built.outputs[0].path.clone();
    let f = fmt(&r, "copc");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    let copc = &s["header"]["copc"];
    assert!(copc["depth"].as_i64().unwrap() >= 2, "{copc}");
    let level_sum: u64 = copc["levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["points"].as_u64().unwrap())
        .sum();
    assert_eq!(level_sum, s["point_count"].as_u64().unwrap());
    assert_eq!(s["stats"]["points"], s["point_count"]);

    // A small budget reads only the root level.
    let res = f
        .render(&c, &p, &json!({"views": ["top"], "max_points": 120}))
        .unwrap();
    assert_eq!(res.summary["copc_lod"]["max_level"], 0);
    let level0 = copc["levels"][0]["points"].as_u64().unwrap();
    assert_eq!(
        res.summary["copc_lod"]["points_read"].as_u64().unwrap(),
        level0
    );
    let full = f.render(&c, &p, &json!({"views": ["top"]})).unwrap();
    assert_eq!(full.summary["copc_lod"]["points_read"], s["point_count"]);

    // A bbox query reads only intersecting nodes and matches a full LAS scan with the same filter.
    let b = &s["stats"]["bounds"];
    let (x0, y0) = (b["min"][0].as_f64().unwrap(), b["min"][1].as_f64().unwrap());
    let (x1, y1) = (b["max"][0].as_f64().unwrap(), b["max"][1].as_f64().unwrap());
    let bbox = json!([x0, y0, x0 + (x1 - x0) * 0.3, y0 + (y1 - y0) * 0.3]);
    let q = f
        .query(&c, &p, &json!({"filter": {"bbox": bbox}}))
        .unwrap()
        .summary;
    let nodes = &q["copc_nodes"];
    assert!(
        nodes["nodes_read"].as_u64().unwrap() < nodes["nodes_total"].as_u64().unwrap(),
        "{nodes}"
    );
    let plain = f.convert(&c, &p, "laz", &json!({})).unwrap();
    assert_eq!(r.detect(&plain.outputs[0].path).unwrap().info().id, "las");
    let ql = fmt(&r, "las")
        .query(
            &c,
            &plain.outputs[0].path,
            &json!({"filter": {"bbox": bbox}}),
        )
        .unwrap()
        .summary;
    assert_eq!(q["matched"], ql["matched"]);
    assert!(q["matched"].as_u64().unwrap() > 0);
}

#[test]
fn copc_round_trip_from_las_with_octree_and_spill() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for args in [
        json!({}),
        json!({"copc_leaf_points": 100}),
        json!({"copc_leaf_points": 100, "copc_memory_points": 10}),
    ] {
        let res = fmt(&r, "las")
            .convert(&c, &fx("simple.las"), "copc", &args)
            .unwrap();
        let out = &res.outputs[0].path;
        assert!(out.to_string_lossy().ends_with(".copc.laz"));
        assert_eq!(res.summary["copc"]["points"], 1065, "{args}");
        assert_eq!(r.detect(out).unwrap().info().id, "copc");
        // Re-reads as COPC through the hierarchy, and as plain LAZ, with identical points.
        let mut cr = las::CopcReader::from_path(out).unwrap();
        let all = cr
            .query(las::LodSelection::All, las::BoundsSelection::All)
            .unwrap();
        assert_eq!(all.len(), 1065);
        assert_eq!(points(out), points(&fx("simple.las")), "{args}");
        let s = fmt(&r, "copc")
            .inspect(&c, out, &json!({}))
            .unwrap()
            .summary;
        let depth = s["header"]["copc"]["depth"].as_i64().unwrap();
        if args.get("copc_leaf_points").is_some() {
            assert!(depth >= 2, "{depth}");
            assert_eq!(
                res.summary["copc"]["spilled"],
                args.get("copc_memory_points").is_some()
            );
        }
    }
    // Filtered conversion keeps only matching points.
    let res = fmt(&r, "las")
        .convert(
            &c,
            &fx("simple.las"),
            "copc",
            &json!({"filter": {"classification": [2]}}),
        )
        .unwrap();
    let q = fmt(&r, "las")
        .query(
            &c,
            &fx("simple.las"),
            &json!({"filter": {"classification": [2]}}),
        )
        .unwrap();
    assert_eq!(res.summary["copc"]["points"], q.summary["matched"]);
}

#[test]
fn copc_from_other_formats() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for (id, file, n) in [
        ("e57", "bunnyFloat.e57", 30571u64),
        ("ply", "house_2_ok_ascii.ply", 5),
        ("pcd", "ascii.pcd", 213),
        ("las", "autzen.laz", 0),
    ] {
        let res = fmt(&r, id)
            .convert(&c, &fx(file), "copc", &json!({"copc_leaf_points": 1000}))
            .unwrap();
        let out = &res.outputs[0].path;
        let mut cr = las::CopcReader::from_path(out).unwrap();
        let got = cr
            .query(las::LodSelection::All, las::BoundsSelection::All)
            .unwrap()
            .len() as u64;
        let want = if n > 0 {
            n
        } else {
            las::Reader::from_path(fx(file))
                .unwrap()
                .header()
                .number_of_points()
        };
        assert_eq!(got, want, "{file}");
        assert_eq!(res.summary["copc"]["points"].as_u64().unwrap(), want);
    }
}

/// Public sample (~10M points, 81 MB); runs only when present at /tmp/pcsamples/autzen-classified.copc.laz.
#[test]
fn large_optional_autzen_classified() {
    let p = Path::new("/tmp/pcsamples/autzen-classified.copc.laz");
    if !p.exists() {
        return;
    }
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fmt(&r, "copc");
    let s = f.inspect(&c, p, &json!({"stats": false})).unwrap().summary;
    assert!(s["header"]["copc"]["depth"].as_i64().unwrap() > 3);
    let res = f
        .render(
            &c,
            p,
            &json!({"color_by": "classification", "max_points": 500000}),
        )
        .unwrap();
    let lod = &res.summary["copc_lod"];
    assert!(lod["points_read"].as_u64().unwrap() <= 500_000, "{lod}");
    assert!(
        lod["max_level"].as_i64().unwrap() < s["header"]["copc"]["depth"].as_i64().unwrap() - 1
    );
    println!("{}", res.outputs[0].path.display());
    let b = &s["header_bounds"];
    let (x0, y0) = (b["min"][0].as_f64().unwrap(), b["min"][1].as_f64().unwrap());
    let q = f
        .query(
            &c,
            p,
            &json!({"filter": {"bbox": [x0, y0, x0 + 100.0, y0 + 100.0]}}),
        )
        .unwrap()
        .summary;
    assert!(
        q["copc_nodes"]["nodes_read"].as_u64().unwrap() * 4
            < q["copc_nodes"]["nodes_total"].as_u64().unwrap()
    );
}
