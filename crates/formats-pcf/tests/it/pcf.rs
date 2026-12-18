use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Op, OutputKind, Registry};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn ctx(tag: &str) -> Ctx {
    let dir = std::env::temp_dir().join(format!("formats-pcf-test-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Ctx::new(dir, Duration::from_secs(120)).unwrap()
}

fn fmt() -> formats_pcf::PcfFormat {
    formats_pcf::PcfFormat
}

const FIXTURES: &[&str] = &[
    "all-records.pcf",
    "all-records-rev1.pcf",
    "steam-sample.pcf",
    "hexmesh_line.pcf",
    "swbpipe_model.pcf",
    "blaze_piping.pcf",
    "llull_s3d.pcf",
];

fn is_png(p: &Path) -> bool {
    std::fs::read(p)
        .map(|b| b.starts_with(b"\x89PNG") && b.len() > 1000)
        .unwrap_or(false)
}

#[test]
fn every_fixture_round_trips_byte_for_byte() {
    for f in FIXTURES {
        let bytes = std::fs::read(fixture(f)).unwrap();
        let doc = formats_pcf::Document::parse_bytes(&bytes);
        assert_eq!(doc.to_bytes(), bytes, "{f} did not round-trip");
    }
}

#[test]
fn registry_detects_pcf_and_rejects_bitmap_fonts() {
    let mut reg = Registry::new();
    formats_pcf::register(&mut reg);
    assert_eq!(
        reg.detect(&fixture("all-records.pcf")).unwrap().info().id,
        "pcf"
    );
    assert_eq!(
        fmt().sniff(Path::new("x.pcf"), b"\x01fcp\x0d\x00\x00\x00"),
        0
    );
    assert!(
        fmt().sniff(
            Path::new("x.txt"),
            b"ISOGEN-FILES ISOGEN.FLS\nUNITS-BORE MM\n"
        ) >= 90
    );
    for op in Op::ALL {
        let s = fmt().args_schema(op);
        assert_eq!(s["type"], "object", "{op:?}");
    }
}

#[test]
fn inspect_reports_structure() {
    let c = ctx("inspect");
    let r = fmt()
        .inspect(&c, &fixture("all-records.pcf"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["units"]["bore"], "MM");
    assert_eq!(s["pipelines"][0]["reference"], "100-P-2001-A1A");
    assert_eq!(s["pipelines"][0]["attributes"]["PIPING-SPEC"], "A1A");
    let counts = &s["counts_by_type"];
    for (k, n) in [
        ("PIPE", 11),
        ("WELD", 3),
        ("SUPPORT", 2),
        ("VALVE", 1),
        ("VALVE-ANGLE", 1),
        ("ELBOW", 1),
        ("BEND", 1),
        ("TEE", 1),
        ("TEE-SET-ON", 1),
        ("OLET", 1),
        ("REDUCER-CONCENTRIC", 1),
        ("REDUCER-ECCENTRIC", 1),
        ("FLANGE", 1),
        ("FLANGE-BLIND", 1),
        ("INSTRUMENT", 1),
        ("GASKET", 1),
        ("BOLT", 1),
        ("CAP", 1),
        ("COUPLING", 1),
        ("UNION", 1),
        ("FILTER", 1),
        ("TRAP", 1),
        ("MISC-COMPONENT", 1),
    ] {
        assert_eq!(counts[k], n, "count of {k}");
    }
    // Annotation and equipment records are kept but are not components.
    assert_eq!(s["unknown_records"]["MESSAGE-SQUARE"], 1);
    assert_eq!(s["unknown_records"]["EQUIPMENT-REFERENCE"], 1);
    // Straight pipe: 1380 + 700 + 1347.6 + 850 + 448 + 800 + 487.6 + 270 + 710 + 950 + 600
    let len = s["total_pipe_length"]["file_units"].as_f64().unwrap();
    assert!((len - 8543.2).abs() < 0.01, "pipe length {len}");
    assert_eq!(s["bounds"]["min"], json!([-3.0, 0.0, -2000.0]));
    assert_eq!(s["bounds"]["max"], json!([3440.0, 4040.0, 1750.0]));
    let ends: Vec<&str> = s["end_connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(
        ends.contains(&"END-CONNECTION-EQUIPMENT")
            && ends.contains(&"END-CONNECTION-PIPELINE")
            && ends.contains(&"END-POSITION-OPEN")
    );
    assert!(
        ends.contains(&"PIPE"),
        "CONTINUATION-flagged component listed: {ends:?}"
    );
    assert_eq!(s["materials"], 23);
    let bores: Vec<&str> = s["bore_sizes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["label"].as_str().unwrap())
        .collect();
    assert_eq!(bores, ["DN25", "DN50", "DN80", "DN100"]);
}

#[test]
fn inspect_inch_dialect_and_indented_materials() {
    let c = ctx("inspect2");
    let s = fmt()
        .inspect(&c, &fixture("swbpipe_model.pcf"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["bore_sizes"][0]["label"], "2\"");
    assert_eq!(s["header"]["STATUS"], "FOR-REVIEW");
    let s = fmt()
        .inspect(&c, &fixture("blaze_piping.pcf"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["pipelines"].as_array().unwrap().len(), 2);
    assert_eq!(s["line_ending"], "CRLF");
    let q = fmt()
        .query(
            &c,
            &fixture("blaze_piping.pcf"),
            &json!({"select": "components"}),
        )
        .unwrap()
        .summary;
    assert_eq!(q["rows"][0]["description"], "DN50 pipe, Cast iron");
    assert_eq!(q["rows"][1]["pipeline"], "NETWORK-201");
}

#[test]
fn query_filters_bom_welds_supports() {
    let c = ctx("query");
    let p = fixture("all-records.pcf");
    let q = |a: Value| fmt().query(&c, &p, &a).unwrap();
    let r = q(json!({"type": "valve"}));
    assert_eq!(
        r.summary["total"], 2,
        "group filter matches VALVE and VALVE-ANGLE"
    );
    let r = q(json!({"type": "PIPE", "bore": 80}));
    assert_eq!(r.summary["total"], 4);
    let r = q(json!({"item_code": "red-", "select": "components"}));
    assert_eq!(r.summary["total"], 2);
    assert_eq!(r.summary["rows"][0]["size"], "DN100x80");
    let r = q(json!({"text": "gate valve"}));
    assert_eq!(r.summary["rows"][0]["item_code"], "VLV-GATE-100");
    let r = q(json!({"attribute": {"SUPPORT-TYPE": "anchor"}}));
    assert_eq!(r.summary["rows"][0]["skey"], "ANCH");
    let r = q(json!({"select": "welds"}));
    assert_eq!(r.summary["total"], 3);
    let r = q(json!({"select": "supports"}));
    assert_eq!(r.summary["total"], 2);
    let r = q(json!({"select": "materials"}));
    assert_eq!(r.summary["total"], 23);

    let r = q(json!({"select": "bom", "csv": true}));
    let rows = r.summary["rows"].as_array().unwrap();
    let pipe100 = rows
        .iter()
        .find(|r| r["item_code"] == "PIPE-100-S40")
        .unwrap();
    assert_eq!(pipe100["count"], 5);
    assert!((pipe100["length"].as_f64().unwrap() - 5077.6).abs() < 0.01);
    assert_eq!(pipe100["qty"], "5.08 m");
    assert_eq!(
        pipe100["description"],
        "PIPE, SMLS, PE, ASME B36.10, ASTM A106 GR B, SCH 40"
    );
    assert_eq!(rows[0]["type"], "PIPE", "pipe listed first");
    assert!(rows.iter().all(|r| r["type"] != "WELD"));
    let gate = rows
        .iter()
        .find(|r| r["item_code"] == "VLV-GATE-100")
        .unwrap();
    assert_eq!(gate["weight"], 38.5);
    assert_eq!(r.outputs.len(), 1);
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(
        csv.lines()
            .next()
            .unwrap()
            .starts_with("pt,qty,count,size,item_code")
    );
    assert!(csv.contains("VLV-GATE-100"));

    // Row cap.
    let mut small = ctx("query-cap");
    small.max_rows = 3;
    let r = fmt().query(&small, &p, &json!({})).unwrap();
    assert!(r.truncated);
    assert_eq!(r.summary["returned"], 3);
    assert!(fmt().query(&c, &p, &json!({"select": "nope"})).is_err());
}

#[test]
fn render_writes_model_views_and_schematic() {
    let c = ctx("render");
    let r = fmt()
        .render(&c, &fixture("all-records.pcf"), &json!({}))
        .unwrap();
    let role = |n: &str| {
        r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some(n))
            .unwrap_or_else(|| panic!("no {n} output: {:?}", r.outputs))
    };
    let iso = role("isometric");
    assert_eq!(iso.kind, OutputKind::Image);
    assert!(is_png(&iso.path));
    let svg = std::fs::read_to_string(&role("isometric-svg").path).unwrap();
    assert!(
        svg.contains("BILL OF MATERIALS")
            && svg.contains("VLV-GATE-100")
            && svg.contains("100-P-2001-A1A")
            && svg.contains("DN100")
    );
    // END-POSITION-NULL is a bare marker; OPEN gets a readable label.
    assert!(
        !svg.contains(">NULL<")
            && svg.contains(">OPEN END<")
            && svg.contains(">CONT. ON 80-P-2002-A1A<")
    );
    let glb = std::fs::read(&role("model").path).unwrap();
    assert_eq!(&glb[..4], b"glTF");
    // Every displayed group present as a mesh.
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let gltf: Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
    let names: Vec<&str> = gltf["meshes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    for g in [
        "pipe",
        "elbow",
        "tee",
        "reducer",
        "flange",
        "valve",
        "instrument",
        "gasket",
        "weld",
        "support",
        "filter",
        "fitting",
        "misc",
    ] {
        assert!(names.contains(&g), "mesh group {g} missing from {names:?}");
    }
    for v in ["iso", "top"] {
        assert!(is_png(&role(v).path), "3D {v} view");
    }
    assert!(
        fmt()
            .render(
                &c,
                &fixture("all-records.pcf"),
                &json!({"views": ["sideways"]})
            )
            .is_err()
    );
}

#[test]
fn convert_to_every_target() {
    let c = ctx("convert");
    let p = fixture("all-records.pcf");
    for to in ["csv", "json", "glb", "svg", "png"] {
        let r = fmt().convert(&c, &p, to, &json!({})).unwrap();
        let out = &r.outputs[0].path;
        let bytes = std::fs::read(out).unwrap();
        match to {
            "csv" => {
                let s = String::from_utf8(bytes).unwrap();
                assert_eq!(s.lines().count(), 1 + 36, "header + components");
                assert!(s.starts_with("record,type,skey,item_code"));
            }
            "json" => {
                let v: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(v["components"].as_array().unwrap().len(), 36);
                assert_eq!(v["pipelines"][0]["reference"], "100-P-2001-A1A");
                assert!(!v["bom"].as_array().unwrap().is_empty());
            }
            "glb" => assert_eq!(&bytes[..4], b"glTF"),
            "svg" => assert!(String::from_utf8(bytes).unwrap().starts_with("<svg")),
            "png" => assert!(is_png(out)),
            _ => unreachable!(),
        }
    }
    assert!(matches!(
        fmt().convert(&c, &p, "dxf", &json!({})),
        Err(formats::FmtError::Unsupported(_))
    ));
}

#[test]
fn diff_reports_component_changes_with_images() {
    let c = ctx("diff");
    let r = fmt()
        .diff(
            &c,
            &fixture("all-records.pcf"),
            &fixture("all-records-rev1.pcf"),
            &json!({}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["identical"], false);
    assert_eq!(s["counts"]["added"], 1, "{s:#}");
    assert_eq!(s["counts"]["removed"], 1);
    assert_eq!(s["counts"]["changed"], 2);
    assert_eq!(s["counts"]["moved"], 1);
    assert_eq!(s["added"][0]["type"], "PIPE");
    assert_eq!(s["removed"][0]["type"], "MISC-COMPONENT");
    assert_eq!(s["removed"][0]["item_code"], "SIGHT-GLASS-80");
    let changed = s["changed"].as_array().unwrap();
    let valve = changed
        .iter()
        .find(|c| c["before"]["type"] == "VALVE")
        .unwrap();
    assert_eq!(
        valve["changes"]["ITEM-CODE"],
        json!(["VLV-GATE-100", "VLV-GLOBE-100"])
    );
    assert_eq!(valve["changes"]["SKEY"], json!(["GABW", "GLBW"]));
    let support = changed
        .iter()
        .find(|c| c["before"]["type"] == "SUPPORT")
        .unwrap();
    assert_eq!(support["changes"]["geometry"]["moved_mm"], 100.0);
    assert_eq!(
        s["pipeline_changes"][0]["changes"]["REVISION"],
        json!(["2", "3"])
    );
    let roles: Vec<&str> = r.outputs.iter().filter_map(|o| o.role.as_deref()).collect();
    assert_eq!(&roles[..4], ["before", "after", "before-3d", "after-3d"]);
    assert!(r.outputs[..4].iter().all(|o| is_png(&o.path)));
    // Shared framing: both schematic pages have the same size.
    let dims = |p: &Path| {
        let b = std::fs::read(p).unwrap();
        (
            u32::from_be_bytes(b[16..20].try_into().unwrap()),
            u32::from_be_bytes(b[20..24].try_into().unwrap()),
        )
    };
    assert_eq!(dims(&r.outputs[0].path), dims(&r.outputs[1].path));
    assert_eq!(dims(&r.outputs[2].path), dims(&r.outputs[3].path));
    // 3D pair is cropped to its shared content box (core's corner framing leaves wide margins).
    let (w3, h3) = dims(&r.outputs[2].path);
    assert!(
        w3 < 1600 || h3 < 1500,
        "3D diff image not cropped: {w3}x{h3}"
    );
    assert!(is_png(&r.outputs[0].path) && is_png(&r.outputs[1].path));

    let same = fmt()
        .diff(
            &c,
            &fixture("all-records.pcf"),
            &fixture("all-records.pcf"),
            &json!({"images": false}),
        )
        .unwrap();
    assert_eq!(same.summary["identical"], true);
    assert!(same.outputs.is_empty());
}

#[test]
fn edit_changes_only_touched_lines() {
    let c = ctx("edit");
    let src = fixture("all-records.pcf");
    let original = std::fs::read(&src).unwrap();
    let out = c.out_dir.join("edited.pcf");
    let r = fmt()
        .edit(&c, &src, &json!({"where": {"type": "VALVE", "item_code": "VLV-GATE-100"}, "set": {"ITEM-CODE": "VLV-GATE-100-NEW", "TAG": "XV-2001"}, "out": out}))
        .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), original, "input untouched");
    assert_eq!(r.outputs[0].path, out);
    let edited = std::fs::read_to_string(&out).unwrap();
    let orig = String::from_utf8(original.clone()).unwrap();
    let (a, mut b): (Vec<&str>, Vec<&str>) = (orig.lines().collect(), edited.lines().collect());
    assert_eq!(b.len(), a.len() + 1, "one line added");
    // The new attribute goes at the end of the valve record, right after its last attribute.
    let tag = b
        .iter()
        .position(|l| *l == "    TAG XV-2001")
        .expect("TAG line");
    assert_eq!(b[tag - 1], "    COMPONENT-IDENTIFIER 8");
    b.remove(tag);
    let changed: Vec<_> = a.iter().zip(&b).filter(|(x, y)| x != y).collect();
    assert_eq!(
        changed,
        [(
            &"    ITEM-CODE VLV-GATE-100",
            &"    ITEM-CODE VLV-GATE-100-NEW"
        )]
    );

    // Re-parsed result carries the edit.
    let q = fmt()
        .query(&c, &out, &json!({"attribute": {"TAG": "XV-2001"}}))
        .unwrap();
    assert_eq!(q.summary["rows"][0]["item_code"], "VLV-GATE-100-NEW");

    // Ambiguous selector is refused unless all=true.
    let err = fmt().edit(
        &c,
        &src,
        &json!({"where": {"type": "PIPE"}, "set": {"PAINTING-SPEC": "P1"}, "out": out}),
    );
    assert!(matches!(err, Err(formats::FmtError::Args(_))));
    let r = fmt().edit(&c, &src, &json!({"where": {"type": "PIPE", "bore": 80}, "all": true, "set": {"PAINTING-SPEC": "P1"}, "out": out})).unwrap();
    assert_eq!(r.summary["changes"].as_array().unwrap().len(), 4);

    // Pipeline and header targets.
    let r = fmt()
        .edit(&c, &src, &json!({"target": "pipeline", "set": {"REVISION": "3", "PIPELINE-REFERENCE": "100-P-2001-B"}, "out": out}))
        .unwrap();
    let rev = r.summary["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "REVISION")
        .unwrap();
    assert_eq!(rev["old"], "2");
    let s = fmt().inspect(&c, &out, &json!({})).unwrap().summary;
    assert_eq!(s["pipelines"][0]["reference"], "100-P-2001-B");
    assert_eq!(s["pipelines"][0]["attributes"]["REVISION"], "3");
    fmt().edit(&c, &src, &json!({"target": "header", "set": {"UNITS-WEIGHT": "LBS", "UNITS-WEIGHT-LENGTH": "FEET"}, "out": out})).unwrap();
    let s = fmt().inspect(&c, &out, &json!({})).unwrap().summary;
    assert_eq!(s["units"]["weight"], "LBS");
    assert_eq!(s["header"]["UNITS-WEIGHT-LENGTH"], "FEET");

    // Default target path is <stem>.edited.pcf next to the input: use a copy so the fixture dir stays clean.
    let copy = c.out_dir.join("copy.pcf");
    std::fs::copy(&src, &copy).unwrap();
    let r = fmt().edit(
        &c,
        &copy,
        &json!({"where": {"record": 1000}, "set": {"A": "B"}}),
    );
    assert!(r.is_err(), "no match");
    let r = fmt()
        .edit(
            &c,
            &copy,
            &json!({"where": {"identifier": "8"}, "unset": ["WEIGHT"]}),
        )
        .unwrap();
    assert_eq!(r.outputs[0].path, c.out_dir.join("copy.edited.pcf"));
    assert!(
        !std::fs::read_to_string(c.out_dir.join("copy.edited.pcf"))
            .unwrap()
            .contains("WEIGHT 38.5")
    );
}

#[test]
fn edit_preserves_crlf_and_spacing() {
    let c = ctx("edit-crlf");
    let src = fixture("blaze_piping.pcf");
    let out = c.out_dir.join("b.pcf");
    fmt().edit(&c, &src, &json!({"where": {"record": 7}, "set": {"MATERIAL-IDENTIFIER": "2", "ITEM-CODE": "CI-50"}, "out": out})).unwrap();
    let s = std::fs::read_to_string(&out).unwrap();
    assert!(
        s.contains("    MATERIAL-IDENTIFIER 2\r\n    ITEM-CODE CI-50\r\n"),
        "{s:?}"
    );
    assert_eq!(
        s.matches("\r\n").count(),
        s.matches('\n').count(),
        "only CRLF terminators"
    );
}
