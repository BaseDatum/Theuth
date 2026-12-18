use formats::{Ctx, Format, Op, OpResult, OutputKind, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_bim::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(120)).unwrap()
}

fn ifc(r: &Registry) -> &dyn Format {
    r.get("ifc").unwrap()
}

/// Keep rendered PNGs for a human look: copied to $TMPDIR/fmt-bim-png.
fn keep_pngs(res: &OpResult, tag: &str) {
    let dir = std::env::temp_dir().join("fmt-bim-png");
    std::fs::create_dir_all(&dir).unwrap();
    for o in res.outputs.iter().filter(|o| o.kind == OutputKind::Image) {
        let role = o.role.clone().unwrap_or_default();
        std::fs::copy(&o.path, dir.join(format!("{tag}-{role}.png"))).unwrap();
    }
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(
        &b[..8],
        b"\x89PNG\r\n\x1a\n",
        "{} is not a PNG",
        p.display()
    );
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

#[test]
fn detect_and_sniff() {
    let r = reg();
    for f in [
        "ifc2x3-building-architecture.ifc",
        "ifc4-building-architecture.ifc",
        "ifc43-building-architecture.ifc",
    ] {
        assert_eq!(r.detect(&fixture(f)).unwrap().info().id, "ifc");
    }
    assert_eq!(ifc(&r).sniff(Path::new("x.txt"), b"hello"), 0);
    for op in [
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ] {
        assert!(ifc(&r).info().ops.contains(&op));
        assert!(ifc(&r).args_schema(op)["type"] == "object");
    }
}

#[test]
fn inspect_ifc2x3() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let res = ifc(&r)
        .inspect(
            &ctx(&d),
            &fixture("ifc2x3-building-architecture.ifc"),
            &json!({}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["schema"], "IFC2X3");
    assert_eq!(
        s["header"]["originating_system"],
        "BIM_Tools - Sketchup_IFC_manager - 5.6.0"
    );
    assert_eq!(s["project"]["name"], "ifc silly sample scene - project");
    assert_eq!(s["units"]["length"]["symbol"], "mm");
    assert_eq!(s["units"]["length_to_metres"], 0.001);
    assert!(
        s["classes"]["IfcWallStandardCase"].as_u64().unwrap_or(0)
            + s["classes"]["IfcWall"].as_u64().unwrap_or(0)
            > 0,
        "{}",
        s["classes"]
    );
    let tree = &s["spatial_tree"];
    assert_eq!(tree["class"], "IfcProject");
    assert_eq!(tree["children"][0]["class"], "IfcSite");
    assert_eq!(tree["children"][0]["children"][0]["class"], "IfcBuilding");
    assert_eq!(
        tree["children"][0]["children"][0]["children"][0]["class"],
        "IfcBuildingStorey"
    );
    assert_eq!(s["storeys"][0]["name"], "00 groundfloor");
    assert!(s["file"]["entity_count"].as_u64().unwrap() > 1000);
    assert!(s["counts"]["quantity_sets"].as_u64().unwrap() > 0);
}

#[test]
fn inspect_ifc4_georef() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let res = ifc(&r)
        .inspect(
            &ctx(&d),
            &fixture("ifc4-wall-with-opening-and-window.ifc"),
            &json!({}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["schema"], "IFC4");
    assert_eq!(s["classes"]["IfcWall"], 1);
    assert_eq!(s["classes"]["IfcWindow"], 1);
    assert_eq!(s["classes"]["IfcOpeningElement"], 1);
    let g = &s["georeferencing"];
    let site = &g["site_ref_locations"][0];
    assert!(
        (site["latitude"].as_f64().unwrap() - 24.4666).abs() < 0.01,
        "{g}"
    );
    assert!(
        (site["longitude"].as_f64().unwrap() - 54.4166).abs() < 0.01,
        "{g}"
    );
}

#[test]
fn inspect_ifc43() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let res = ifc(&r)
        .inspect(
            &ctx(&d),
            &fixture("ifc43-building-architecture.ifc"),
            &json!({"tree_depth": 2}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["schema"], "IFC4X3_ADD2");
    assert!(s["counts"]["elements"].as_u64().unwrap() > 5);
    // depth 2 stops at level 2 (this export nests a site in a site, then the building)
    let inner = &s["spatial_tree"]["children"][0]["children"][0];
    assert_eq!(inner["class"], "IfcSite");
    assert!(
        inner.get("children").is_none() && inner["child_count"].as_u64().unwrap() >= 1,
        "{inner}"
    );
    let deep = ifc(&r)
        .inspect(
            &ctx(&d),
            &fixture("ifc43-building-architecture.ifc"),
            &json!({"tree_depth": 3}),
        )
        .unwrap();
    let b = &deep.summary["spatial_tree"]["children"][0]["children"][0]["children"][0];
    assert_eq!(b["class"], "IfcBuilding");
    assert!(
        b.get("children").is_none() && b["child_count"].as_u64().unwrap() >= 1,
        "{b}"
    );
}

#[test]
fn query_by_class_storey_and_pset() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifc4-building-architecture.ifc");
    let walls = ifc(&r)
        .query(
            &c,
            &f,
            &json!({"classes": ["IfcWall"], "psets": ["Pset_WallCommon"]}),
        )
        .unwrap();
    let n = walls.summary["matched"].as_u64().unwrap();
    assert!(n >= 4, "{}", walls.summary);
    let row = &walls.summary["rows"][0];
    assert!(row["global_id"].as_str().unwrap().len() == 22);
    assert_eq!(row["storey"], "00 groundfloor");
    assert!(row["class"].as_str().unwrap().starts_with("IfcWall"));
    assert!(
        row["quantities"]
            .as_object()
            .is_some_and(|q| q.keys().any(|k| k.starts_with("Qto_WallBaseQuantities."))),
        "{row}"
    );

    // supertype filter covers walls, slabs, roofs ...
    let built = ifc(&r)
        .query(&c, &f, &json!({"classes": ["IfcBuildingElement"]}))
        .unwrap();
    assert!(built.summary["matched"].as_u64().unwrap() > n);

    // property filter: the floor slab's FireRating is REI30 in this sample
    let fire = ifc(&r)
        .query(&c, &f, &json!({"where": [{"key": "*.FireRating", "op": "eq", "value": "rei30"}], "psets": ["*.FireRating", "Pset_SlabCommon"]}))
        .unwrap();
    let rows = fire.summary["rows"].as_array().unwrap();
    assert!(!rows.is_empty(), "{}", fire.summary);
    assert!(rows.iter().all(|r| {
        r["properties"]
            .as_object()
            .unwrap()
            .values()
            .any(|v| v == "REI30")
    }));
    assert_eq!(walls.summary["quantity_units"]["length"], "mm");

    // numeric quantity filter
    let big = ifc(&r).query(&c, &f, &json!({"where": [{"key": "Qto_SlabBaseQuantities.NetVolume", "op": "gt", "value": 1.0}]})).unwrap();
    assert!(big.summary["matched"].as_u64().unwrap() >= 1);
    assert!(
        big.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["class"] == "IfcSlab")
    );

    // name + storey filters, forced CSV
    let named = ifc(&r)
        .query(
            &c,
            &f,
            &json!({"name": "outer wall", "storey": "groundfloor", "csv": true}),
        )
        .unwrap();
    assert!(named.summary["matched"].as_u64().unwrap() >= 1);
    let csv = std::fs::read_to_string(&named.outputs[0].path).unwrap();
    assert!(csv.starts_with("global_id,class,name,storey"));
    assert_eq!(
        csv.lines().count() as u64,
        named.summary["matched"].as_u64().unwrap() + 1
    );

    // bad args are rejected
    assert!(
        ifc(&r)
            .query(&c, &f, &json!({"where": [{"key": "NoDot", "value": 1}]}))
            .is_err()
    );
}

#[test]
fn query_caps_rows() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let mut c = ctx(&d);
    c.max_rows = 3;
    let res = ifc(&r)
        .query(&c, &fixture("ifc4-building-architecture.ifc"), &json!({}))
        .unwrap();
    assert!(res.truncated);
    assert_eq!(res.summary["rows"].as_array().unwrap().len(), 3);
    assert!(res.summary["matched"].as_u64().unwrap() > 3);
}

#[test]
fn render_views_and_glb() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for (f, tag) in [
        ("ifc2x3-building-architecture.ifc", "ifc2x3"),
        ("ifc4-building-architecture.ifc", "ifc4"),
        ("ifc4-building-hvac.ifc", "ifc4-hvac"),
        ("ifc43-building-architecture.ifc", "ifc43"),
    ] {
        let res = ifc(&r)
            .render(&c, &fixture(f), &json!({"views": ["iso", "top"]}))
            .unwrap();
        keep_pngs(&res, tag);
        let pngs: Vec<_> = res
            .outputs
            .iter()
            .filter(|o| o.kind == OutputKind::Image)
            .collect();
        assert_eq!(pngs.len(), 2);
        assert_eq!(png_size(&pngs[0].path).0, 1600);
        let glb = res
            .outputs
            .iter()
            .find(|o| o.kind == OutputKind::Model3d)
            .unwrap();
        assert_eq!(&std::fs::read(&glb.path).unwrap()[..4], b"glTF");
        assert!(
            res.summary["triangles"].as_u64().unwrap() > 100,
            "{}",
            res.summary
        );
        // spaces and openings hidden by default
        assert!(res.summary["classes"].get("IfcSpace").is_none());
        assert!(res.summary["classes"].get("IfcOpeningElement").is_none());
        // the samples' far-off "geo-reference" marker proxy leaves the frame, and is reported
        let off = res.summary["off_frame"].as_array().unwrap();
        let names: Vec<&str> = off.iter().filter_map(|o| o["name"].as_str()).collect();
        assert!(names.contains(&"geo-reference"), "{tag}: {off:?}");
        assert!(
            off.iter()
                .all(|o| o["distance_m"].as_f64().unwrap() > 5.0 && o["global_id"].is_string())
        );
        // walls, slabs, ducts stay in
        assert!(
            off.iter()
                .all(|o| !o["class"].as_str().unwrap().starts_with("IfcWall")
                    && o["class"] != "IfcDuctSegment")
        );
    }
    let all = ifc(&r)
        .render(
            &c,
            &fixture("ifc4-building-hvac.ifc"),
            &json!({"frame": "all", "views": ["iso"], "width": 400}),
        )
        .unwrap();
    assert_eq!(all.summary["off_frame"].as_array().unwrap().len(), 0);
    assert!(
        ifc(&r)
            .render(
                &c,
                &fixture("ifc4-building-hvac.ifc"),
                &json!({"frame": "tight"})
            )
            .is_err()
    );
    let spaces = ifc(&r)
        .render(
            &c,
            &fixture("ifc4-building-architecture.ifc"),
            &json!({"include_spaces": true, "views": ["right"], "width": 400}),
        )
        .unwrap();
    assert!(
        spaces.summary["classes"].get("IfcSpace").is_some(),
        "{}",
        spaces.summary
    );
    let walls = ifc(&r)
        .render(
            &c,
            &fixture("ifc4-building-architecture.ifc"),
            &json!({"classes": ["IfcWall"], "views": ["front"], "width": 400}),
        )
        .unwrap();
    assert!(
        walls.summary["classes"]
            .as_object()
            .unwrap()
            .keys()
            .all(|k| k.starts_with("IfcWall"))
    );
    assert!(
        ifc(&r)
            .render(
                &c,
                &fixture("ifc4-building-architecture.ifc"),
                &json!({"views": ["bogus"]})
            )
            .is_err()
    );
}

#[test]
fn convert_glb_csv_json() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifc4-building-architecture.ifc");
    let glb = ifc(&r).convert(&c, &f, "glb", &json!({})).unwrap();
    assert_eq!(&std::fs::read(&glb.outputs[0].path).unwrap()[..4], b"glTF");

    let csv = ifc(&r).convert(&c, &f, "csv", &json!({})).unwrap();
    let text = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    let header = text.lines().next().unwrap();
    assert!(
        header.contains("Pset_SlabCommon.FireRating")
            && header.contains("Qto_SlabBaseQuantities.NetVolume"),
        "{header}"
    );
    assert!(text.contains("IfcBuildingStorey"));

    let js = ifc(&r).convert(&c, &f, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&js.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["spatial_tree"]["class"], "IfcProject");
    fn find<'a>(n: &'a Value, class: &str) -> Option<&'a Value> {
        if n["class"] == class {
            return Some(n);
        }
        n["children"]
            .as_array()?
            .iter()
            .find_map(|c| find(c, class))
    }
    let storey = find(&v["spatial_tree"], "IfcBuildingStorey").expect("storey in tree");
    let els = storey["elements"].as_array().unwrap();
    assert!(els.len() >= 4);
    // every listed element id resolves in the element table (walls, slab, furniture...)
    let resolved = els
        .iter()
        .filter(|g| v["elements"][g.as_str().unwrap()].is_object())
        .count();
    assert!(resolved >= 4, "{storey}");

    assert!(matches!(
        ifc(&r).convert(&c, &f, "dwg", &json!({})),
        Err(formats::FmtError::Unsupported(_))
    ));
}

/// Edit a real file textually: rename the wall, set its FireRating, move the
/// window 0.5 m along X.
fn variant(dir: &Path) -> PathBuf {
    let src = std::fs::read_to_string(fixture("ifc4-wall-with-opening-and-window.ifc")).unwrap();
    let out = src
        .replace(
            "'Wall for Test Example', 'Description of Wall'",
            "'Wall renamed', 'Description of Wall'",
        )
        .replace(
            "#52 = IFCPROPERTYSINGLEVALUE('FireRating', 'FireRating', IFCLABEL('')",
            "#52 = IFCPROPERTYSINGLEVALUE('FireRating', 'FireRating', IFCLABEL('REI90')",
        )
        .replace(
            "#105 = IFCCARTESIANPOINT((0., 50., 0.));",
            "#105 = IFCCARTESIANPOINT((500., 50., 0.));",
        );
    assert_ne!(out, src);
    let p = dir.join("variant.ifc");
    std::fs::write(&p, out).unwrap();
    p
}

#[test]
fn diff_reports_changes_with_images() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let a = fixture("ifc4-wall-with-opening-and-window.ifc");
    let b = variant(d.path());
    let res = ifc(&r).diff(&c, &a, &b, &json!({})).unwrap();
    keep_pngs(&res, "diff");
    let s = &res.summary;
    assert_eq!(s["counts"]["added"], 0);
    assert_eq!(s["counts"]["removed"], 0);
    let changed = s["changed"].as_array().unwrap();
    let wall = changed
        .iter()
        .find(|c| c["global_id"] == "3ZYW59sxj8lei475l7EhLU")
        .expect("wall changed");
    let fields: Vec<&str> = wall["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert!(
        fields.contains(&"name") && fields.contains(&"pset:Pset_WallCommon.FireRating"),
        "{fields:?}"
    );
    let window = changed
        .iter()
        .find(|c| c["global_id"] == "0tA4DSHd50le6Ov9Yu0I9X")
        .expect("window changed");
    let mv = window["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["field"] == "geometry.moved")
        .expect("moved");
    let dx = mv["after"][0].as_f64().unwrap() - mv["before"][0].as_f64().unwrap();
    assert!((dx - 0.5).abs() < 1e-3, "{mv}");
    let roles: Vec<_> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert_eq!(roles, ["before", "after"]);
    assert_eq!(
        png_size(&res.outputs[0].path),
        png_size(&res.outputs[1].path)
    );

    // identical files: nothing changed
    let same = ifc(&r)
        .diff(&c, &a, &a, &json!({"geometry": false}))
        .unwrap();
    assert_eq!(same.summary["counts"]["changed"], 0);
    assert!(same.outputs.is_empty());
}

#[test]
fn diff_added_removed() {
    // Architecture and HVAC exports of one scene: different elements, so both
    // added and removed are non-empty.
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let res = ifc(&r)
        .diff(
            &c,
            &fixture("ifc4-building-architecture.ifc"),
            &fixture("ifc4-building-hvac.ifc"),
            &json!({"geometry": false}),
        )
        .unwrap();
    let s = &res.summary;
    assert!(
        s["counts"]["added"].as_u64().unwrap() > 0,
        "{}",
        s["counts"]
    );
    assert!(s["counts"]["removed"].as_u64().unwrap() > 0);
    assert!(s["added"][0]["global_id"].is_string() && s["added"][0]["class"].is_string());
}

/// Larger IFC4.3 infrastructure sample (buildingSMART Infra-Bridge.ifc, 1.7 MB):
/// not committed; set FMT_BIM_BRIDGE or leave it at /tmp/efr/samples/bridge43.ifc.
#[test]
fn ifc43_bridge_when_present() {
    let p = std::env::var_os("FMT_BIM_BRIDGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/efr/samples/bridge43.ifc"));
    if !p.exists() {
        eprintln!("skipping: {} not present", p.display());
        return;
    }
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let ins = ifc(&r).inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(ins.summary["schema"], "IFC4X3_ADD2");
    assert!(
        ins.summary["classes"]["IfcBeam"].as_u64().unwrap() > 0,
        "{}",
        ins.summary["classes"]
    );
    let res = ifc(&r)
        .render(&c, &p, &json!({"views": ["iso", "front"]}))
        .unwrap();
    keep_pngs(&res, "bridge43");
    assert!(res.summary["triangles"].as_u64().unwrap() > 10_000);
}

#[test]
fn ifczip_inspect_and_query() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let zpath = d.path().join("house.ifczip");
    let mut zw = zip::ZipWriter::new(std::fs::File::create(&zpath).unwrap());
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("Building-Architecture.ifc", opts).unwrap();
    zw.write_all(&std::fs::read(fixture("ifc4-building-architecture.ifc")).unwrap())
        .unwrap();
    zw.finish().unwrap();

    let r = reg();
    assert_eq!(r.detect(&zpath).unwrap().info().id, "ifc");
    let c = ctx(&d);
    let ins = ifc(&r).inspect(&c, &zpath, &json!({})).unwrap();
    assert_eq!(ins.summary["schema"], "IFC4");
    assert_eq!(ins.summary["classes"]["IfcWall"], 4);
    let q = ifc(&r)
        .query(&c, &zpath, &json!({"classes": ["IfcSlab"]}))
        .unwrap();
    assert_eq!(q.summary["matched"], 3);
}

/// Every byte outside the reported splices is identical to the input.
fn assert_only_spliced(orig: &[u8], out: &[u8], splices: &[Value], befores: &[String]) {
    let (mut o, mut n) = (0usize, 0usize);
    for s in splices {
        let off = s["offset"].as_u64().unwrap() as usize;
        let old_len = s["old_len"].as_u64().unwrap() as usize;
        let new_len = s["new_len"].as_u64().unwrap() as usize;
        let keep = off - n;
        assert_eq!(
            &out[n..off],
            &orig[o..o + keep],
            "bytes outside splices changed"
        );
        o += keep;
        let old = String::from_utf8_lossy(&orig[o..o + old_len]).into_owned();
        assert!(
            befores.contains(&old),
            "spliced span {old:?} is not an edited token"
        );
        o += old_len;
        n = off + new_len;
    }
    assert_eq!(&out[n..], &orig[o..], "tail changed");
}

fn edit_case(file: &str) {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let input = fixture(file);
    let orig = std::fs::read(&input).unwrap();
    let out = d.path().join("edited.ifc");
    let slab = "3zR0BOEcLADRKln4HYporH";
    let res = ifc(&r)
        .edit(
            &c,
            &input,
            &json!({"out": out, "edits": [
                {"global_id": slab, "attribute": "Name", "value": "Bodenplatte – Keller's ä"},
                {"global_id": slab, "attribute": "Description", "value": null},
                {"global_id": slab, "attribute": "ObjectType", "value": "slab on ground"},
                {"global_id": slab, "pset": "pset_slabcommon", "property": "FireRating", "value": "REI90"},
                {"global_id": slab, "pset": "Pset_SlabCommon", "property": "IsExternal", "value": false}
            ]}),
        )
        .unwrap();
    assert_eq!(std::fs::read(&input).unwrap(), orig, "input modified");
    assert_eq!(res.outputs[0].path, out);
    let s = &res.summary;
    assert_eq!(s["verified"], true);
    let edits = s["edits"].as_array().unwrap();
    assert_eq!(
        edits[0]["after"],
        "'Bodenplatte \\X2\\2013\\X0\\ Keller''s \\X2\\00E4\\X0\\'"
    );
    assert_eq!(edits[1]["after"], "$");
    assert_eq!(edits[3]["before"], "IFCLABEL('REI30')");
    assert_eq!(edits[3]["after"], "IFCLABEL('REI90')");
    assert_eq!(edits[4]["after"], "IFCBOOLEAN(.F.)");
    let befores: Vec<String> = edits
        .iter()
        .map(|e| e["before"].as_str().unwrap().to_string())
        .collect();
    let written = std::fs::read(&out).unwrap();
    assert_only_spliced(&orig, &written, s["splices"].as_array().unwrap(), &befores);

    // A consumer reading the copy sees the new values.
    let q = ifc(&r)
        .query(
            &c,
            &out,
            &json!({"global_ids": [slab], "attributes": true, "psets": ["Pset_SlabCommon"]}),
        )
        .unwrap();
    let row = &q.summary["rows"][0];
    assert_eq!(row["name"], "Bodenplatte – Keller's ä");
    assert!(row["description"].is_null());
    assert_eq!(row["object_type"], "slab on ground");
    assert_eq!(row["properties"]["Pset_SlabCommon.FireRating"], "REI90");
    assert_eq!(row["properties"]["Pset_SlabCommon.IsExternal"], "false");
    let before = ifc(&r).inspect(&c, &input, &json!({})).unwrap();
    let after = ifc(&r).inspect(&c, &out, &json!({})).unwrap();
    assert_eq!(
        before.summary["file"]["entity_count"],
        after.summary["file"]["entity_count"]
    );
}

#[test]
fn edit_ifc2x3() {
    edit_case("ifc2x3-building-architecture.ifc");
}

#[test]
fn edit_ifc4() {
    edit_case("ifc4-building-architecture.ifc");
}

#[test]
fn edit_default_target_and_errors() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let input = d.path().join("wall.ifc");
    std::fs::copy(fixture("ifc4-wall-with-opening-and-window.ifc"), &input).unwrap();
    let wall = "3ZYW59sxj8lei475l7EhLU";
    let res = ifc(&r)
        .edit(&c, &input, &json!({"edits": [{"global_id": wall, "pset": "Pset_WallCommon", "property": "FireRating", "value": "EI 60"}]}))
        .unwrap();
    assert_eq!(res.outputs[0].path, d.path().join("wall.edited.ifc"));
    // the pset was IFCLABEL('') before; the type is kept
    assert_eq!(res.summary["edits"][0]["after"], "IFCLABEL('EI 60')");
    let bad = |a: Value| ifc(&r).edit(&c, &input, &a).is_err();
    assert!(bad(json!({"edits": []})));
    assert!(bad(
        json!({"edits": [{"global_id": "nope", "attribute": "Name", "value": "x"}]})
    ));
    assert!(bad(
        json!({"edits": [{"global_id": wall, "attribute": "Tag", "value": "x"}]})
    ));
    assert!(bad(
        json!({"edits": [{"global_id": wall, "pset": "Pset_WallCommon", "property": "NoSuchProp", "value": "x"}]})
    ));
    assert!(bad(
        json!({"edits": [{"global_id": wall, "pset": "Pset_WallCommon", "property": "Combustible", "value": "maybe"}]})
    ));
    assert!(bad(
        json!({"out": input, "edits": [{"global_id": wall, "attribute": "Name", "value": "x"}]})
    ));
    // in_place rewrites the input itself
    let ok = ifc(&r).edit(&c, &input, &json!({"in_place": true, "edits": [{"global_id": wall, "attribute": "Name", "value": "W1"}]})).unwrap();
    assert_eq!(ok.outputs[0].path, input);
    assert!(std::fs::read_to_string(&input).unwrap().contains("'W1'"));
}

// ------------------------------------------------- IFCX / ifcJSON / ifcXML

fn find_class<'a>(n: &'a Value, class: &str) -> Option<&'a Value> {
    if n["class"] == class {
        return Some(n);
    }
    n["children"]
        .as_array()?
        .iter()
        .find_map(|c| find_class(c, class))
}

#[test]
fn ifcjson_ifc2x3_hello_wall() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifcjson-hello-wall-with-door.json");
    let fmt = r.detect(&f).unwrap();
    assert_eq!(fmt.info().id, "ifcjson");
    let ins = fmt.inspect(&c, &f, &json!({})).unwrap();
    let s = &ins.summary;
    assert_eq!(s["schema"], "IFC2X3");
    assert_eq!(s["encoding"], "ifcjson");
    assert_eq!(
        s["header"]["originating_system"],
        "IFC2JSON_python Version 0.0.1"
    );
    assert_eq!(s["classes"]["IfcWallStandardCase"], 1, "{}", s["classes"]);
    assert_eq!(s["classes"]["IfcDoor"], 1);
    assert!(
        find_class(&s["spatial_tree"], "IfcBuildingStorey").is_some(),
        "{}",
        s["spatial_tree"]
    );
    let q = fmt
        .query(
            &c,
            &f,
            &json!({"classes": ["IfcWall"], "psets": ["Pset_WallCommon"]}),
        )
        .unwrap();
    let row = &q.summary["rows"][0];
    assert_eq!(row["name"], "Wall xyz");
    assert_eq!(row["storey"], "Default Building Storey");
    assert!(
        row["properties"]
            .as_object()
            .unwrap()
            .keys()
            .any(|k| k.starts_with("Pset_WallCommon.")),
        "{row}"
    );
    // no tessellation in ifcJSON: render says so instead of drawing nothing
    assert!(matches!(
        fmt.render(&c, &f, &json!({})),
        Err(formats::FmtError::Unsupported(_))
    ));
}

#[test]
fn ifcjson_ifc4_column_type_props() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifcjson-column-extruded-solid.json");
    let ins = r.detect(&f).unwrap().inspect(&c, &f, &json!({})).unwrap();
    assert_eq!(ins.summary["schema"], "IFC4");
    assert_eq!(
        ins.summary["classes"]["IfcColumnStandardCase"], 1,
        "{}",
        ins.summary["classes"]
    );
    let q = r
        .detect(&f)
        .unwrap()
        .query(&c, &f, &json!({"classes": ["IfcColumn"]}))
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
}

#[test]
fn ifcxml_ifc4_surface_member() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifcxml-surface-member.ifcxml");
    let fmt = r.detect(&f).unwrap();
    assert_eq!(fmt.info().id, "ifcxml");
    let ins = fmt.inspect(&c, &f, &json!({})).unwrap();
    assert_eq!(ins.summary["encoding"], "ifcxml");
    assert_eq!(ins.summary["project"]["name"], "IfcProject");
    assert_eq!(
        ins.summary["classes"]["IfcStructuralSurfaceMember"], 1,
        "{}",
        ins.summary["classes"]
    );
    assert!(
        find_class(&ins.summary["spatial_tree"], "IfcBuilding").is_some(),
        "{}",
        ins.summary["spatial_tree"]
    );
    let csv = fmt.convert(&c, &f, "csv", &json!({})).unwrap();
    assert!(
        std::fs::read_to_string(&csv.outputs[0].path)
            .unwrap()
            .contains("2NLMheYlP7Q8nixbVQjxxv")
    );
}

/// Not committed (no licence on the IfcOpenShell/files repo): the IFC4 spec's
/// wall-with-opening-and-window as ifcXML. Same GlobalIds as the STEP fixture.
#[test]
fn ifcxml_matches_step_when_present() {
    let p = PathBuf::from("/tmp/fmt-bim-ifcx/wwow.ifcxml");
    if !p.exists() {
        eprintln!("skipping: {} not present", p.display());
        return;
    }
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let fmt = r.detect(&p).unwrap();
    let q = fmt
        .query(
            &c,
            &p,
            &json!({"classes": ["IfcWall"], "psets": ["Pset_WallCommon"]}),
        )
        .unwrap();
    let row = &q.summary["rows"][0];
    assert_eq!(row["global_id"], "3ZYW59sxj8lei475l7EhLU");
    assert_eq!(row["storey"], "Default Building Storey");
    assert_eq!(
        row["properties"]["Pset_WallCommon.Combustible"], "false",
        "{row}"
    );
    let diff = ifc(&r)
        .diff(
            &c,
            &fixture("ifc4-wall-with-opening-and-window.ifc"),
            &p,
            &json!({}),
        )
        .unwrap();
    assert_eq!(diff.summary["counts"]["added"], 0, "{}", diff.summary);
    assert_eq!(diff.summary["counts"]["removed"], 0, "{}", diff.summary);
    assert!(
        diff.outputs.is_empty(),
        "no geometry on the ifcXML side, so no images"
    );
}

#[test]
fn convert_to_ifcjson_round_trips() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("ifc4-building-architecture.ifc");
    let res = ifc(&r).convert(&c, &f, "ifcjson", &json!({})).unwrap();
    let out = &res.outputs[0].path;
    let doc: Value = serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
    assert_eq!(doc["type"], "ifcJSON");
    assert_eq!(doc["schemaIdentifier"], "IFC4");
    // read back: same elements, storeys, properties and quantities
    let back = r.detect(out).unwrap();
    assert_eq!(back.info().id, "ifcjson");
    let q = back
        .query(&c, out, &json!({"classes": ["IfcWall"]}))
        .unwrap();
    assert_eq!(q.summary["matched"], 4);
    assert_eq!(q.summary["rows"][0]["storey"], "00 groundfloor");
    let fire = back
        .query(
            &c,
            out,
            &json!({"where": [{"key": "Pset_SlabCommon.FireRating", "value": "REI30"}]}),
        )
        .unwrap();
    assert_eq!(
        fire.summary["rows"][0]["global_id"],
        "3zR0BOEcLADRKln4HYporH"
    );
    assert_eq!(
        fire.summary["rows"][0]["quantities"]["Qto_SlabBaseQuantities.NetVolume"],
        6.4375
    );
    let diff = ifc(&r).diff(&c, &f, out, &json!({})).unwrap();
    assert_eq!(diff.summary["counts"]["added"], 0, "{}", diff.summary);
    assert_eq!(diff.summary["counts"]["removed"], 0);
    assert_eq!(
        diff.summary["counts"]["changed"], 0,
        "{}",
        diff.summary["changed"]
    );
}

/// IFC5 examples (buildingSMART/IFC5-development; the repo states no licence
/// for them, so they are not committed): fetched to /tmp/fmt-bim-ifcx.
#[test]
fn ifcx_when_present() {
    let dir = PathBuf::from("/tmp/fmt-bim-ifcx");
    let wall = dir.join("hello-wall.ifcx");
    if !wall.exists() {
        eprintln!("skipping: {} not present", wall.display());
        return;
    }
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let fmt = r.detect(&wall).unwrap();
    assert_eq!(fmt.info().id, "ifcx");
    let ins = fmt.inspect(&c, &wall, &json!({})).unwrap();
    let s = &ins.summary;
    assert_eq!(s["encoding"], "ifcx");
    assert_eq!(s["classes"]["IfcWall"], 1, "{}", s["classes"]);
    assert_eq!(s["classes"]["IfcWindow"], 2);
    assert_eq!(s["project"]["name"], "My Project");
    let storey = find_class(&s["spatial_tree"], "IfcBuildingStorey").expect("storey");
    assert_eq!(storey["name"], "My Storey");
    let q = fmt
        .query(&c, &wall, &json!({"classes": ["IfcWall"], "psets": ["*"]}))
        .unwrap();
    let row = &q.summary["rows"][0];
    assert_eq!(row["global_id"], "2JUHrTM_j3UxZiBnyBfByx");
    assert_eq!(row["storey"], "My Storey");
    assert_eq!(
        row["properties"]["bsi::ifc::prop.IsExternal"], "true",
        "{row}"
    );
    let ren = fmt.render(&c, &wall, &json!({"views": ["iso"]})).unwrap();
    keep_pngs(&ren, "ifcx-hello-wall");
    assert!(
        ren.summary["classes"]["IfcWall"]["elements"] == 1,
        "{}",
        ren.summary
    );
    assert!(ren.summary["classes"].get("IfcWindow").is_some());
    let same = fmt.diff(&c, &wall, &wall, &json!({})).unwrap();
    assert_eq!(same.summary["counts"]["changed"], 0);
    assert_eq!(same.outputs.len(), 2);

    let arch = dir.join("Building-Architecture.ifcx");
    if arch.exists() {
        let ren = fmt.render(&c, &arch, &json!({"views": ["iso"]})).unwrap();
        keep_pngs(&ren, "ifcx-building-architecture");
        assert!(
            ren.summary["classes"].get("IfcWall").is_some(),
            "{}",
            ren.summary
        );
        let js = fmt.convert(&c, &arch, "ifcjson", &json!({})).unwrap();
        let q = r
            .detect(&js.outputs[0].path)
            .unwrap()
            .query(&c, &js.outputs[0].path, &json!({"classes": ["IfcWall"]}))
            .unwrap();
        assert!(q.summary["matched"].as_u64().unwrap() >= 4);
    }
}
