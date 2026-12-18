use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Registry};
use serde_json::{json, Value};

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_plant::register(&mut r);
    r
}

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(120)).unwrap()
}

/// The DEXPI 2.0 reference P&ID, unpacked into `dir`.
fn reference_pid(dir: &Path) -> PathBuf {
    let mut gz =
        flate2::read::GzDecoder::new(std::fs::File::open(fx("reference_pid.xml.gz")).unwrap());
    let mut s = String::new();
    gz.read_to_string(&mut s).unwrap();
    let p = dir.join("reference_pid.xml");
    std::fs::write(&p, s).unwrap();
    p
}

fn proteus(r: &Registry) -> &dyn Format {
    r.get("proteus").unwrap()
}

fn dexpi(r: &Registry) -> &dyn Format {
    r.get("dexpi").unwrap()
}

fn png_width(p: &Path) -> u32 {
    let b = std::fs::read(p).unwrap();
    assert_eq!(
        &b[..8],
        b"\x89PNG\r\n\x1a\n",
        "{} is not a PNG",
        p.display()
    );
    u32::from_be_bytes([b[16], b[17], b[18], b[19]])
}

fn find<'a>(rows: &'a Value, key: &str, val: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r[key] == val)
        .unwrap_or_else(|| panic!("no row with {key}={val} in {rows}"))
}

#[test]
fn detects_both_dexpi_generations() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    for f in [
        "C05V01-SAG.EX01.xml",
        "E06V01-AUD.EX01.xml",
        "I02V01_AUD.EX01.xml",
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, "proteus", "{f}");
    }
    assert_eq!(
        r.detect(&reference_pid(d.path())).unwrap().info().id,
        "dexpi"
    );
    assert_eq!(
        r.detect(&fx("flash_separation_bfd.xml")).unwrap().info().id,
        "dexpi"
    );
    for f in [proteus(&r), dexpi(&r)] {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object");
        }
    }
}

#[test]
fn inspect_autocad_plant_export() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let s = proteus(&r)
        .inspect(&ctx(d.path()), &fx("E06V01-AUD.EX01.xml"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["originating_system"], "AutoCAD PnID");
    assert_eq!(s["units"], "Millimetre");
    let pump = find(&s["equipment"], "tag", "P-4713");
    assert_eq!(pump["class"], "CentrifugalPump");
    assert_eq!(pump["nozzles"], json!(["N-2", "N-1"]));
    find(&s["equipment"], "tag", "H-1009");
    let line = find(&s["lines"], "line_number", "47132");
    assert_eq!(line["size"], "80");
    assert_eq!(line["spec"], "75HB13");
    // The exporter left the segment's Connection empty; From/To come from the line attributes.
    assert_eq!(line["from"], "P-4713");
    assert_eq!(line["to"], "H-1009");
    assert_eq!(s["quality"]["dangling"].as_array().unwrap().len(), 2);
    assert_eq!(
        s["quality"]["unconnected_nozzles"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
}

#[test]
fn inspect_comos_export_with_loops() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let s = proteus(&r)
        .inspect(&ctx(d.path()), &fx("C05V01-SAG.EX01.xml"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["drawings"][0]["name"], "FB.001");
    assert_eq!(s["counts"]["equipment"], 3);
    assert_eq!(s["counts"]["component"], 3);
    assert_eq!(s["counts"]["signal_connections"], 6);
    let lt = find(&s["instruments"], "tag", "LT-100");
    assert_eq!(lt["loop"], "100");
    let q2 = find(&s["lines"], "line_number", "Q002");
    assert_eq!(q2["from"], "PU-112/N03");
    assert_eq!(q2["to"], "TA-113/N01");
    // Q003 ends at its in-line root valve.
    assert_eq!(find(&s["lines"], "line_number", "Q003")["to"], "V001");
    let unconnected = &s["quality"]["unconnected_nozzles"];
    assert_eq!(
        unconnected,
        &json!([{"id": "XMP_13", "nozzle": "PU-112/N04"}])
    );
    let only = proteus(&r)
        .inspect(
            &ctx(d.path()),
            &fx("C05V01-SAG.EX01.xml"),
            &json!({"sections": ["counts"]}),
        )
        .unwrap()
        .summary;
    assert!(only.get("equipment").is_none() && only.get("counts").is_some());
}

#[test]
fn query_filters_and_attribute_rows() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let f = proteus(&r);
    let p = fx("C05V01-SAG.EX01.xml");
    let v = f.query(&c, &p, &json!({"class": "valve"})).unwrap().summary;
    assert_eq!(v["count"], 3);
    let v = f
        .query(&c, &p, &json!({"tag": "V00*", "kind": "component"}))
        .unwrap()
        .summary;
    assert_eq!(v["count"], 3);
    let v = f.query(&c, &p, &json!({"regex": "^LI"})).unwrap().summary;
    let tags: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["LI-103", "LIC-101"]);
    let v = f
        .query(&c, &p, &json!({"line_number": "Q003"}))
        .unwrap()
        .summary;
    let tags: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert!(tags.contains(&"V001") && tags.contains(&"Q003"), "{tags:?}");
    let v = f
        .query(
            &c,
            &fx("E06V01-AUD.EX01.xml"),
            &json!({"kind": "line", "spec": "75HB*"}),
        )
        .unwrap()
        .summary;
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["size"], "80");
    let v = f
        .query(
            &c,
            &fx("E06V01-AUD.EX01.xml"),
            &json!({"attr_name": "Medium", "attr_value": "Air"}),
        )
        .unwrap()
        .summary;
    assert_eq!(v["items"][0]["tag"], "P-4713");
    let res = f
        .query(&c, &p, &json!({"tag": "TA-113", "attributes": true}))
        .unwrap();
    let rows = &res.summary["rows"];
    let desc = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Description")
        .unwrap();
    assert_eq!(
        desc["value"],
        "Vessel with dished heads, with optional agitator"
    );
    assert_eq!(desc["set"], "ComosProperties");
    let csv = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(
        csv.starts_with("id,tag,kind,class,set,name,value,units"),
        "{csv}"
    );
    assert!(f.query(&c, &p, &json!({"kind": "bogus"})).is_err());
}

#[test]
fn connectivity_queries() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let f = proteus(&r);
    let p = fx("C05V01-SAG.EX01.xml");
    let v = f
        .query(&c, &p, &json!({"connected_to": "TA-113"}))
        .unwrap()
        .summary;
    find(&v["connected_equipment"], "tag", "PU-112");
    let through: Vec<&str> = v["through"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert!(
        through.contains(&"V001") && through.contains(&"V003"),
        "{through:?}"
    );
    assert!(v["lines"].as_array().unwrap().iter().any(|l| l == "Q002"));
    let v = f
        .query(
            &c,
            &p,
            &json!({"trace": {"from": "PU-112", "to": "TA-113"}}),
        )
        .unwrap()
        .summary;
    assert_eq!(v["connected"], true);
    let path: Vec<&str> = v["path"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["describe"].as_str().unwrap())
        .collect();
    assert_eq!(path, ["PU-112", "PU-112/N03", "TA-113/N01", "TA-113"]);
    // Through the instrumentation: level transmitter to the control valve.
    let v = f
        .query(&c, &p, &json!({"trace": {"from": "LT-100", "to": "V003"}}))
        .unwrap()
        .summary;
    assert_eq!(v["connected"], true);
    assert!(v["valves"].as_array().unwrap().iter().any(|x| x == "V003"));
    let v = f
        .query(&c, &p, &json!({"downstream_of": "PU-112"}))
        .unwrap()
        .summary;
    let tags: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert!(
        tags.contains(&"TA-113") && tags.contains(&"V001"),
        "{tags:?}"
    );
    let v = f
        .query(&c, &p, &json!({"upstream_of": "TA-113"}))
        .unwrap()
        .summary;
    let tags: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert!(
        tags.contains(&"PU-112") && !tags.contains(&"V001"),
        "{tags:?}"
    );
    assert!(f.query(&c, &p, &json!({"connected_to": "NOPE-1"})).is_err());
}

#[test]
fn render_proteus_drawing_and_schematic() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let res = proteus(&r)
        .render(
            &c,
            &fx("C05V01-SAG.EX01.xml"),
            &json!({"highlight": ["TA-113"]}),
        )
        .unwrap();
    assert_eq!(res.summary["mode"], "drawing");
    assert!(res.summary["shapes"].as_u64().unwrap() > 100);
    assert_eq!(png_width(&res.outputs[0].path), 1600);
    let svg = std::fs::read_to_string(&res.outputs[1].path).unwrap();
    assert!(
        svg.contains(">TA-113<") && svg.contains("#dc1e1e"),
        "tags drawn and highlight applied"
    );
    // AutoCAD exports draw symbols from the ShapeCatalogue.
    let res = proteus(&r)
        .render(&c, &fx("E06V01-AUD.EX01.xml"), &json!({"width": 800}))
        .unwrap();
    assert_eq!(png_width(&res.outputs[0].path), 800);
    assert!(res.summary["shapes"].as_u64().unwrap() > 20);
    let res = proteus(&r)
        .render(
            &c,
            &fx("C05V01-SAG.EX01.xml"),
            &json!({"mode": "schematic"}),
        )
        .unwrap();
    assert_eq!(res.summary["mode"], "schematic");
    let svg = std::fs::read_to_string(&res.outputs[1].path).unwrap();
    assert!(svg.contains(">PU-112<") && svg.contains(">V003<"));
}

#[test]
fn convert_targets() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let f = proteus(&r);
    let p = fx("C05V01-SAG.EX01.xml");
    let res = f.convert(&c, &p, "csv", &json!({})).unwrap();
    assert_eq!(res.outputs.len(), 3);
    let lines = std::fs::read_to_string(&res.outputs[1].path).unwrap();
    assert!(
        lines.lines().next().unwrap().contains("line_number") && lines.contains("Q002"),
        "{lines}"
    );
    let res = f.convert(&c, &p, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&res.outputs[0].path).unwrap()).unwrap();
    assert!(
        v["items"].as_array().unwrap().len() > 30 && !v["edges"].as_array().unwrap().is_empty()
    );
    let res = f.convert(&c, &p, "graphml", &json!({})).unwrap();
    let g = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(
        g.contains("<graphml")
            && g.contains("<data key=\"tag\">TA-113</data>")
            && g.contains("<data key=\"ekind\">signal</data>")
    );
    let res = f.convert(&c, &p, "png", &json!({"width": 640})).unwrap();
    assert_eq!(png_width(&res.outputs[0].path), 640);
    assert!(f.convert(&c, &p, "dwg", &json!({})).is_err());
}

#[test]
fn diff_revisions_with_before_after() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let res = proteus(&r)
        .diff(
            &c,
            &fx("I02V01_AUD.EX01.xml"),
            &fx("I02V02_AUD.EX01.xml"),
            &json!({}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    let roles: Vec<&str> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert_eq!(roles, ["before", "before-svg", "after", "after-svg"]);
    assert!(png_width(&res.outputs[0].path) == 1600 && png_width(&res.outputs[2].path) == 1600);
    let same = proteus(&r)
        .diff(
            &c,
            &fx("I02V01_AUD.EX01.xml"),
            &fx("I02V01_AUD.EX01.xml"),
            &json!({"render": false}),
        )
        .unwrap();
    assert_eq!(same.summary["identical"], true);
    assert!(same.outputs.is_empty());
}

#[test]
fn edit_line_spec_and_equipment_description() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let f = proteus(&r);
    let src = d.path().join("e06.xml");
    std::fs::copy(fx("E06V01-AUD.EX01.xml"), &src).unwrap();
    let before = std::fs::read(&src).unwrap();
    let res = f.edit(&c, &src, &json!({"changes": [{"tag": "47132", "attribute": "PipingClassCodeAssignmentClass", "value": "99XX01"}]})).unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), before, "input untouched");
    let out = &res.outputs[0].path;
    assert_eq!(out, &d.path().join("e06.edited.xml"));
    let after = std::fs::read_to_string(out).unwrap();
    // Only the attribute value changed.
    assert_eq!(after.len(), before.len());
    assert_eq!(after.matches("99XX01").count(), 1);
    let s = f
        .inspect(&c, out, &json!({"sections": ["lines"]}))
        .unwrap()
        .summary;
    assert_eq!(s["lines"][0]["spec"], "99XX01");
    let diff = f
        .diff(&c, &src, out, &json!({"render": false}))
        .unwrap()
        .summary;
    assert_eq!(
        diff["line_list_changes"],
        json!([{"line_number": "47132", "field": "spec", "before": "75HB13", "after": "99XX01"}])
    );

    let res = f
        .edit(
            &c,
            &fx("C05V01-SAG.EX01.xml"),
            &json!({"changes": [
                {"tag": "TA-113", "attribute": "Description", "value": "Feed tank <A&B>"},
                {"tag": "PU-112", "attribute": "TagName", "value": "PU-112A"},
                {"tag": "TA-113", "attribute": "DesignNote", "value": "x", "create": true}
            ], "out": d.path().join("c05.xml").to_str().unwrap()}),
        )
        .unwrap();
    assert_eq!(res.summary["verified"], true);
    let s = f
        .inspect(
            &c,
            &d.path().join("c05.xml"),
            &json!({"sections": ["equipment"]}),
        )
        .unwrap()
        .summary;
    assert_eq!(
        find(&s["equipment"], "tag", "TA-113")["description"],
        "Feed tank <A&B>"
    );
    find(&s["equipment"], "tag", "PU-112A");
    let q = f
        .query(
            &c,
            &d.path().join("c05.xml"),
            &json!({"attr_name": "DesignNote"}),
        )
        .unwrap()
        .summary;
    assert_eq!(q["count"], 1);
    assert!(f
        .edit(
            &c,
            &src,
            &json!({"changes": [{"tag": "P-4713", "attribute": "NoSuchAttr", "value": "1"}]})
        )
        .is_err());
    assert!(f
        .edit(
            &c,
            &src,
            &json!({"changes": [{"tag": "ZZZ", "attribute": "Tag", "value": "1"}]})
        )
        .is_err());
}

#[test]
fn dexpi2_reference_pid_end_to_end() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let c = ctx(d.path());
    let f = dexpi(&r);
    let p = reference_pid(d.path());
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["counts"]["line"], 11);
    assert_eq!(s["counts"]["nozzle"], 19);
    let t = find(&s["equipment"], "tag", "T4750");
    assert_eq!(t["class"], "Tank");
    let l = find(&s["lines"], "line_number", "47122");
    assert_eq!(
        (l["size"].as_str(), l["spec"].as_str(), l["fluid"].as_str()),
        (Some("DN 80"), Some("75HB13"), Some("MNb"))
    );
    assert_eq!(
        (l["from"].as_str(), l["to"].as_str()),
        (Some("P4711/N2"), Some("H1007/N1"))
    );
    assert_eq!(s["loops"].as_array().unwrap().len(), 4);
    assert!(s["quality"]["dangling"].as_array().unwrap().len() >= 4);

    let v = f
        .query(&c, &p, &json!({"trace": {"from": "P4711", "to": "T4750"}}))
        .unwrap()
        .summary;
    let path: Vec<&str> = v["path"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["describe"].as_str().unwrap())
        .collect();
    assert!(path.contains(&"H1007"), "{path:?}");
    let v = f
        .query(&c, &p, &json!({"kind": "component", "class": "valve"}))
        .unwrap()
        .summary;
    assert_eq!(v["count"], 11);

    let res = f.render(&c, &p, &json!({})).unwrap();
    assert_eq!(res.summary["mode"], "drawing");
    assert!(res.summary["shapes"].as_u64().unwrap() > 400);
    assert_eq!(png_width(&res.outputs[0].path), 1600);
    let res = f
        .render(&c, &p, &json!({"mode": "schematic", "highlight": "47126"}))
        .unwrap();
    assert_eq!(res.summary["mode"], "schematic");

    let res = f.edit(&c, &p, &json!({"changes": [{"tag": "47123", "attribute": "PipingClassCode", "value": "99ZZ"}, {"tag": "T4750", "attribute": "TagName", "value": "T4751"}]})).unwrap();
    let out = res.outputs[0].path.clone();
    let (a, b) = (
        std::fs::read_to_string(&p).unwrap(),
        std::fs::read_to_string(&out).unwrap(),
    );
    let changed_lines = a.lines().zip(b.lines()).filter(|(x, y)| x != y).count();
    assert_eq!(a.lines().count(), b.lines().count());
    assert_eq!(
        changed_lines, 3,
        "line and its segment carry the spec, plus the tag number"
    );
    let diff = f.diff(&c, &p, &out, &json!({})).unwrap();
    let s = &diff.summary;
    assert_eq!(s["line_list_changes"][0]["after"], "99ZZ");
    assert!(s["removed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["tag"] == "T4750"));
    assert!(s["added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["tag"] == "T4751"));
    assert_eq!(
        diff.outputs
            .iter()
            .filter(|o| o.role.as_deref() == Some("before") || o.role.as_deref() == Some("after"))
            .count(),
        2
    );
    let res = f.convert(&c, &p, "graphml", &json!({})).unwrap();
    assert!(std::fs::read_to_string(&res.outputs[0].path)
        .unwrap()
        .contains("PlateHeatExchanger1"));
}

#[test]
fn dexpi2_block_flow_diagram_renders() {
    let d = tempfile::tempdir().unwrap();
    let r = reg();
    let res = dexpi(&r)
        .render(
            &ctx(d.path()),
            &fx("flash_separation_bfd.xml"),
            &json!({"mode": "drawing"}),
        )
        .unwrap();
    assert!(res.summary["shapes"].as_u64().unwrap() > 10);
    assert_eq!(png_width(&res.outputs[0].path), 1600);
}

#[test]
fn large_comos_and_smartplant_samples() {
    let r = reg();
    for (f, eq) in [
        ("/tmp/plantdl/C01V01-SAG.EX01.XML", "T4750"),
        ("/tmp/plantdl/C01V01-HEX.EX01.xml", "T4750"),
    ] {
        let p = PathBuf::from(f);
        if !p.exists() {
            eprintln!("skipping {f}: absent");
            continue;
        }
        let d = tempfile::tempdir().unwrap();
        let c = ctx(d.path());
        let fm = r.detect(&p).unwrap();
        let s = fm.inspect(&c, &p, &json!({})).unwrap().summary;
        find(&s["equipment"], "tag", eq);
        assert!(s["lines"].as_array().unwrap().len() >= 10, "{f}");
        let res = fm.render(&c, &p, &json!({})).unwrap();
        assert!(res.summary["shapes"].as_u64().unwrap() > 500);
    }
}
