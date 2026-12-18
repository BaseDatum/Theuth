//! Ops on real KiCad demo files and KiCad-exported Gerber/Excellon sets (see tests/fixtures/SOURCES.md).

use formats::{Ctx, Format, OutputKind, Registry};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_electronics::register(&mut r);
    r
}

/// Outputs go to $FORMATS_TEST_OUT/<name> when set (to look at the images), else a temp dir.
fn ctx(name: &str) -> (Ctx, Option<tempfile::TempDir>) {
    match std::env::var_os("FORMATS_TEST_OUT") {
        Some(d) => (
            Ctx::new(PathBuf::from(d).join(name), Duration::from_secs(120)).unwrap(),
            None,
        ),
        None => {
            let t = tempfile::tempdir().unwrap();
            (
                Ctx::new(t.path(), Duration::from_secs(120)).unwrap(),
                Some(t),
            )
        }
    }
}

fn fmt<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

fn png_ok(p: &Path) {
    let b = std::fs::read(p).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "{} not a png", p.display());
    assert!(
        b.len() > 5000,
        "{} suspiciously small ({} bytes)",
        p.display(),
        b.len()
    );
}

#[test]
fn detects_each_format() {
    let r = reg();
    assert_eq!(
        r.detect(&fx("ecc83-pp.kicad_sch")).unwrap().info().id,
        "kicad_sch"
    );
    assert_eq!(
        r.detect(&fx("ecc83-pp.kicad_pcb")).unwrap().info().id,
        "kicad_pcb"
    );
    assert_eq!(
        r.detect(&fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-CuTop.gbr"))
            .unwrap()
            .info()
            .id,
        "gerber"
    );
    assert_eq!(
        r.detect(&fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-PTH.drl"))
            .unwrap()
            .info()
            .id,
        "excellon"
    );
    for id in ["kicad_sch", "kicad_pcb", "gerber", "excellon"] {
        let f = fmt(&r, id);
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{id} {op:?}");
            assert!(
                s.get("properties").is_some() || s.get("description").is_some(),
                "{id} {op:?} schema is bare"
            );
        }
    }
}

// ------------------------------------------------------------------------------------------------- schematic

#[test]
fn sch_inspect_flat() {
    let r = reg();
    let (c, _t) = ctx("sch_inspect");
    let res = fmt(&r, "kicad_sch")
        .inspect(&c, &fx("ecc83-pp.kicad_sch"), &json!({}))
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["title_block"]["title"], "ECC Push-Pull");
    assert_eq!(s["counts"]["components"], 15, "{}", s["counts"]);
    assert_eq!(s["counts"]["power_flags"], 2);
    let bom = s["bom"].as_array().unwrap();
    let qty: u64 = bom.iter().map(|b| b["qty"].as_u64().unwrap()).sum();
    // The four mounting-hole/connector symbols are marked (in_bom no).
    assert_eq!(qty, 11);
    assert!(s["power_nets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n == "GND"));
    let gnd = s["nets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "GND")
        .expect("GND net");
    assert!(gnd["pins"].as_u64().unwrap() >= 3, "{gnd}");
    assert!(s["checks"]["duplicate_references"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(s["checks"]["unconnected_pins"].is_array());
}

#[test]
fn sch_inspect_hierarchy() {
    let r = reg();
    let (c, _t) = ctx("sch_hier");
    let s = fmt(&r, "kicad_sch")
        .inspect(&c, &fx("complex_hierarchy.kicad_sch"), &json!({}))
        .unwrap()
        .summary;
    let kids = s["hierarchy"]["children"].as_array().unwrap();
    assert_eq!(kids.len(), 2, "{}", s["hierarchy"]);
    assert!(kids
        .iter()
        .all(|k| k["file"] == "ampli_ht.kicad_sch" && k["symbols"].as_u64().unwrap() > 5));
    assert_eq!(s["counts"]["sheets"], 3);
    // Both instances of the sub-sheet get their own references (RV201 / RV301).
    let q = fmt(&r, "kicad_sch")
        .query(
            &c,
            &fx("complex_hierarchy.kicad_sch"),
            &json!({"ref": "RV", "kind": "components"}),
        )
        .unwrap();
    let refs: Vec<&str> = q.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ref"].as_str().unwrap())
        .collect();
    assert!(
        refs.contains(&"RV201") && refs.contains(&"RV301"),
        "{refs:?}"
    );
    assert!(
        s["checks"]["duplicate_references"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{}",
        s["checks"]
    );
    let single = fmt(&r, "kicad_sch")
        .inspect(
            &c,
            &fx("complex_hierarchy.kicad_sch"),
            &json!({"hierarchy": false}),
        )
        .unwrap()
        .summary;
    assert_eq!(single["counts"]["sheets"], 1);
}

#[test]
fn sch_query_kinds() {
    let r = reg();
    let (c, _t) = ctx("sch_query");
    let f = fmt(&r, "kicad_sch");
    let p = fx("ecc83-pp.kicad_sch");
    let comps = f
        .query(&c, &p, &json!({"ref": "R", "kind": "components"}))
        .unwrap()
        .summary;
    assert_eq!(comps["count"], 4);
    let u1 = f
        .query(
            &c,
            &p,
            &json!({"kind": "component_nets", "ref": "U1", "exact": true}),
        )
        .unwrap()
        .summary;
    let rows = u1["rows"].as_array().unwrap();
    assert!(rows.len() >= 7, "{u1}");
    let net_name = rows.iter().find(|r| r["pin"] == "1").unwrap()["net"]
        .as_str()
        .unwrap()
        .to_string();
    let net = f
        .query(
            &c,
            &p,
            &json!({"kind": "net", "net": net_name, "exact": true}),
        )
        .unwrap()
        .summary;
    assert!(net["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["ref"] == "U1" && r["pin"] == "1"));
    let gnd = f
        .query(&c, &p, &json!({"kind": "net", "net": "GND", "exact": true}))
        .unwrap()
        .summary;
    assert!(gnd["count"].as_u64().unwrap() >= 3);
    let by_fp = f
        .query(&c, &p, &json!({"footprint": "CP_Radial"}))
        .unwrap()
        .summary;
    assert!(by_fp["count"].as_u64().unwrap() >= 1, "{by_fp}");
    let by_field = f
        .query(&c, &p, &json!({"field": {"name": "Footprint"}}))
        .unwrap()
        .summary;
    assert_eq!(by_field["count"], 15);
    let nets = f
        .query(&c, &p, &json!({"kind": "nets", "csv": true}))
        .unwrap();
    assert_eq!(nets.outputs[0].kind, OutputKind::Table);
}

#[test]
fn sch_convert_bom_netlist_json() {
    let r = reg();
    let (c, _t) = ctx("sch_convert");
    let f = fmt(&r, "kicad_sch");
    let p = fx("ecc83-pp.kicad_sch");
    let bom = f.convert(&c, &p, "csv", &json!({})).unwrap();
    let text = std::fs::read_to_string(&bom.outputs[0].path).unwrap();
    assert!(text.starts_with("Reference,Value,Datasheet,Footprint,Qty,DNP"));
    assert!(text.contains("\"R1,R2"), "{text}");
    let nl = f
        .convert(&c, &p, "csv", &json!({"table": "netlist"}))
        .unwrap();
    assert!(std::fs::read_to_string(&nl.outputs[0].path)
        .unwrap()
        .contains("GND,"));
    let net = f.convert(&c, &p, "net", &json!({})).unwrap();
    let ntext = std::fs::read_to_string(&net.outputs[0].path).unwrap();
    assert!(ntext.starts_with("(export (version \"E\")"));
    assert!(ntext.contains("(comp (ref \"U1\")") && ntext.contains("(name \"GND\")"));
    // The netlist must itself be valid s-expressions with balanced parens.
    assert_eq!(ntext.matches('(').count(), ntext.matches(')').count());
    let j = f.convert(&c, &p, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&j.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["components"].as_array().unwrap().len(), 15);
    let comps = f
        .convert(
            &c,
            &fx("complex_hierarchy.kicad_sch"),
            "csv",
            &json!({"table": "components"}),
        )
        .unwrap();
    assert!(comps.summary["rows"].as_u64().unwrap() > 20);
}

#[test]
fn sch_diff_versions() {
    let r = reg();
    let (c, _t) = ctx("sch_diff");
    let res = fmt(&r, "kicad_sch")
        .diff(
            &c,
            &fx("ecc83-pp.kicad_sch"),
            &fx("ecc83-pp_v2.kicad_sch"),
            &json!({}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    let changed = s["components"]["changed"].as_array().unwrap();
    assert!(!changed.is_empty(), "{s}");
    // v2 swaps the P1..P4 connectors' value (CONN_1 instead of MOUNTING_HOLE etc.).
    assert!(
        changed.iter().any(|c| c["changes"].get("value").is_some()),
        "{s}"
    );
    assert!(!res.outputs.is_empty());
    let same = fmt(&r, "kicad_sch")
        .diff(
            &c,
            &fx("ecc83-pp.kicad_sch"),
            &fx("ecc83-pp.kicad_sch"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(same.summary["identical"], true, "{}", same.summary);
}

#[test]
fn sch_edit_preserves_formatting() {
    let r = reg();
    let (c, _t) = ctx("sch_edit");
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("ecc83-pp.kicad_sch");
    std::fs::copy(fx("ecc83-pp.kicad_sch"), &src).unwrap();
    let before = std::fs::read_to_string(&src).unwrap();
    let f = fmt(&r, "kicad_sch");
    let res = f.edit(&c, &src, &json!({"ref": "R1", "value": "2k2", "footprint": "Resistor_SMD:R_0805_2012Metric", "fields": {"MPN": "RC0805FR-072K2L"}})).unwrap();
    assert_eq!(
        std::fs::read_to_string(&src).unwrap(),
        before,
        "input must not change"
    );
    let out = &res.outputs[0].path;
    assert!(out.ends_with("ecc83-pp.edited.kicad_sch"));
    let after = std::fs::read_to_string(out).unwrap();
    // Only the edited regions differ: same line count + 1 (new property line), rest identical.
    let diff_lines = before
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        after.lines().count() == before.lines().count() + 1,
        "line count changed unexpectedly"
    );
    assert!(diff_lines >= 1);
    let q = f
        .query(&c, out, &json!({"ref": "R1", "exact": true}))
        .unwrap()
        .summary;
    let row = &q["rows"][0];
    assert_eq!(row["value"], "2k2");
    assert_eq!(row["footprint"], "Resistor_SMD:R_0805_2012Metric");
    assert!(row["fields"].as_str().unwrap().contains("RC0805FR-072K2L"));
    // Removing the field restores the original text exactly when value/footprint are put back.
    let orig = f
        .query(&c, &src, &json!({"ref": "R1", "exact": true}))
        .unwrap()
        .summary;
    let back = dir.path().join("back.kicad_sch");
    f.edit(&c, out, &json!({"ref": "R1", "value": orig["rows"][0]["value"], "footprint": orig["rows"][0]["footprint"], "fields": {"MPN": null}, "out": back.to_str().unwrap()})).unwrap();
    assert_eq!(std::fs::read_to_string(&back).unwrap(), before);
    assert!(f
        .edit(&c, &src, &json!({"ref": "R99", "value": "x"}))
        .is_err());
}

fn output_with_ext<'a>(res: &'a formats::OpResult, ext: &str) -> Vec<&'a formats::Output> {
    res.outputs
        .iter()
        .filter(|o| o.path.extension().and_then(|e| e.to_str()) == Some(ext))
        .collect()
}

#[test]
fn sch_render_kicad_7_8_9() {
    let r = reg();
    let (c, _t) = ctx("sch_render");
    let f = fmt(&r, "kicad_sch");
    // (fixture, strings the drawing must contain: references, values, labels, pin names, title)
    let cases: [(&str, &[&str]); 3] = [
        (
            "ecc83-pp.kicad_sch",
            &[
                "R1",
                "1.5K",
                "U1A",
                "ECC Push-Pull",
                "File: ecc83-pp.kicad_sch",
            ],
        ),
        (
            "pic_programmer_v8.kicad_sch",
            &["VCC_PIC", "CLOCK-RB6", "TXD", "U3"],
        ),
        (
            "pal-ntsc_v7.kicad_sch",
            &["TVB[0..7]", "BT812_RD-", "Size: A3"],
        ),
    ];
    for (file, needles) in cases {
        let res = f.render(&c, &fx(file), &json!({})).unwrap();
        let png = output_with_ext(&res, "png");
        let svg = output_with_ext(&res, "svg");
        assert_eq!((png.len(), svg.len()), (1, 1), "{file}");
        png_ok(&png[0].path);
        let text = std::fs::read_to_string(&svg[0].path).unwrap();
        for n in needles {
            assert!(
                text.contains(&format!(">{n}<")) || text.contains(n),
                "{file}: {n:?} not drawn"
            );
        }
        let s = &res.summary["rendered"][0];
        assert!(s["symbols_drawn"].as_u64().unwrap() > 10, "{file}: {s}");
        // Content sits on the page.
        let cm = s["content_mm"].as_array().unwrap();
        let pm = s["page_mm"].as_array().unwrap();
        assert!(
            cm[0].as_f64().unwrap() >= -1.0
                && cm[2].as_f64().unwrap() <= pm[0].as_f64().unwrap() + 1.0,
            "{file}: {s}"
        );
    }
    // ecc83: the multi-unit tube is drawn per unit (U1A, U1B), the 4 no-connects as crosses, wires in wire green.
    let res = f
        .render(
            &c,
            &fx("ecc83-pp.kicad_sch"),
            &json!({"frame": "content", "width": 1200}),
        )
        .unwrap();
    let svg = std::fs::read_to_string(&output_with_ext(&res, "svg")[0].path).unwrap();
    assert!(svg.contains(">U1B<"), "second unit of the ECC83 not drawn");
    assert!(svg.contains("#009600"));
    assert!(
        !svg.contains("Title:"),
        "frame=content draws no title block"
    );
    assert!(f
        .render(&c, &fx("ecc83-pp.kicad_sch"), &json!({"frame": "bogus"}))
        .is_err());
}

#[test]
fn sch_render_hierarchy_and_convert() {
    let r = reg();
    let (c, _t) = ctx("sch_render_hier");
    let f = fmt(&r, "kicad_sch");
    let p = fx("complex_hierarchy.kicad_sch");
    let all = f.render(&c, &p, &json!({"all_sheets": true})).unwrap();
    let pngs = output_with_ext(&all, "png");
    assert_eq!(pngs.len(), 3, "root + 2 instances of ampli_ht");
    for o in &pngs {
        png_ok(&o.path);
        assert!(o.role.as_deref().unwrap().starts_with("page-"));
    }
    // The two instances of the same sheet file carry different references.
    let svgs: Vec<String> = output_with_ext(&all, "svg")
        .iter()
        .map(|o| std::fs::read_to_string(&o.path).unwrap())
        .collect();
    assert!(
        svgs[0].contains("ampli_ht_vertical") && svgs[0].contains("File: ampli_ht.kicad_sch"),
        "sheet boxes on the root"
    );
    assert_ne!(svgs[1], svgs[2]);
    let one = f
        .render(&c, &p, &json!({"sheet": "/ampli_ht_vertical/"}))
        .unwrap();
    assert_eq!(one.summary["rendered"][0]["sheet"], "/ampli_ht_vertical/");
    assert_eq!(one.summary["rendered"][0]["file"], "ampli_ht.kicad_sch");
    let e = f
        .render(&c, &p, &json!({"sheet": "/nope/"}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("/ampli_ht_vertical/"), "error lists sheets: {e}");
    for to in ["svg", "png"] {
        let res = f
            .convert(&c, &fx("pic_programmer_v8.kicad_sch"), to, &json!({}))
            .unwrap();
        assert_eq!(res.outputs.len(), 1);
        assert_eq!(res.outputs[0].path.extension().unwrap(), to);
    }
}

#[test]
fn sch_diff_highlights_changed_symbol() {
    let r = reg();
    let (c, _t) = ctx("sch_diff_visual");
    let f = fmt(&r, "kicad_sch");
    let dir = tempfile::tempdir().unwrap();
    let src = fx("ecc83-pp.kicad_sch");
    // Value change on R1 (through the edit op) …
    let edited = dir.path().join("ecc83-edited.kicad_sch");
    f.edit(
        &c,
        &src,
        &json!({"ref": "R1", "value": "2k2", "out": edited.to_str().unwrap()}),
    )
    .unwrap();
    // … and R1 rotated, plus one wire deleted, in a hand-modified copy.
    let text = std::fs::read_to_string(&edited).unwrap();
    assert!(text.contains("(at 157.48 85.09 180)"));
    let mut moved = text.replacen("(at 157.48 85.09 180)", "(at 157.48 85.09 90)", 1);
    let wire_at = moved.find("\t(wire").unwrap();
    let wire_end = wire_at + moved[wire_at..].find("\n\t)\n").unwrap() + 4;
    moved.replace_range(wire_at..wire_end, "");
    let moved_path = dir.path().join("ecc83-moved.kicad_sch");
    std::fs::write(&moved_path, moved).unwrap();

    let res = f.diff(&c, &src, &edited, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    let sheet = &s["drawing"]["per_sheet"][0];
    assert_eq!(sheet["symbols"]["fields_changed"], json!(["R1"]), "{s}");
    let roles: Vec<&str> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert_eq!(roles, ["before", "after"]);
    for o in &res.outputs[..2] {
        png_ok(&o.path);
        assert_eq!(o.kind, OutputKind::Image);
    }

    let res = f.diff(&c, &src, &moved_path, &json!({})).unwrap();
    let d = &res.summary["drawing"];
    let sheet = &d["per_sheet"][0];
    let mv = &sheet["symbols"]["moved"][0];
    assert_eq!(mv["ref"], "R1", "{d}");
    assert_eq!(mv["change"], json!(["rotated"]));
    assert_eq!(sheet["wires"]["removed"], 1, "{d}");
    assert_eq!(sheet["wires"]["added"], 0);
    // The before/after images differ, and both are framed on the same page extent.
    let a = std::fs::read(&res.outputs[0].path).unwrap();
    let b = std::fs::read(&res.outputs[1].path).unwrap();
    assert_ne!(a, b);
    assert_eq!(
        a[16..24],
        b[16..24],
        "PNG sizes differ: not a shared extent"
    );
    let csv = res
        .outputs
        .iter()
        .find(|o| o.path.extension().unwrap() == "csv")
        .unwrap();
    let rows = std::fs::read_to_string(&csv.path).unwrap();
    assert!(
        rows.contains("symbol_rotated,R1") && rows.contains("wire_removed"),
        "{rows}"
    );

    // ecc83 v1 → v2 moved junctions: reported as drawing changes.
    let v = f
        .diff(&c, &src, &fx("ecc83-pp_v2.kicad_sch"), &json!({}))
        .unwrap();
    let j = &v.summary["drawing"]["per_sheet"][0]["junctions"];
    assert!(
        !j["added"].as_array().unwrap().is_empty() && !j["removed"].as_array().unwrap().is_empty(),
        "{j}"
    );
    let same = f.diff(&c, &src, &src, &json!({})).unwrap();
    assert_eq!(same.summary["drawing"]["changes"], 0);
}

#[test]
fn sch_render_video_hierarchy_optional() {
    let dir = std::env::var_os("KICAD_VIDEO_DEMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/kisch/video"));
    let root = dir.join("video.kicad_sch");
    if !root.exists() {
        eprintln!(
            "skipping: {} absent (see tests/fixtures/SOURCES.md)",
            root.display()
        );
        return;
    }
    let r = reg();
    let (c, _t) = ctx("sch_render_video");
    let res = fmt(&r, "kicad_sch")
        .render(&c, &root, &json!({"all_sheets": true}))
        .unwrap();
    let pngs = output_with_ext(&res, "png");
    assert_eq!(pngs.len(), 8, "{}", res.summary);
    for p in pngs {
        png_ok(&p.path);
    }
}

// ------------------------------------------------------------------------------------------------- pcb

#[test]
fn pcb_inspect() {
    let r = reg();
    let (c, _t) = ctx("pcb_inspect");
    let s = fmt(&r, "kicad_pcb")
        .inspect(&c, &fx("ecc83-pp.kicad_pcb"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["counts"]["footprints"], 15);
    assert!(s["counts"]["track_segments"].as_u64().unwrap() > 20);
    assert!(s["counts"]["zones"].as_u64().unwrap() >= 1);
    let w = s["board"]["width_mm"].as_f64().unwrap();
    assert!(w > 30.0 && w < 200.0, "{}", s["board"]);
    assert!(s["layers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["name"] == "B.Cu"));
    assert!(!s["track_widths"].as_array().unwrap().is_empty());
}

#[test]
fn pcb_query() {
    let r = reg();
    let (c, _t) = ctx("pcb_query");
    let f = fmt(&r, "kicad_pcb");
    let p = fx("ecc83-pp.kicad_pcb");
    let u1 = f
        .query(&c, &p, &json!({"ref": "U1", "exact": true}))
        .unwrap()
        .summary;
    assert_eq!(u1["count"], 1);
    let pads = f
        .query(&c, &p, &json!({"kind": "pads", "ref": "U1", "exact": true}))
        .unwrap()
        .summary;
    assert_eq!(pads["count"], 9, "{pads}");
    let gnd = f
        .query(
            &c,
            &p,
            &json!({"kind": "pads", "net": "GND", "exact": true}),
        )
        .unwrap()
        .summary;
    assert!(gnd["count"].as_u64().unwrap() >= 3);
    // GND is a pour (no tracks); Net-(P3-P1) is routed on B.Cu.
    let len = f
        .query(
            &c,
            &p,
            &json!({"kind": "net_length", "net": "Net-(P3-P1)", "exact": true}),
        )
        .unwrap()
        .summary;
    assert_eq!(len["rows"][0]["layers"], "B.Cu", "{len}");
    assert!(
        len["rows"][0]["track_length_mm"]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap()
            > 0.0,
        "{len}"
    );
}

#[test]
fn pcb_render_and_convert() {
    let r = reg();
    let (c, _t) = ctx("pcb_render");
    let f = fmt(&r, "kicad_pcb");
    let res = f
        .render(
            &c,
            &fx("ecc83-pp.kicad_pcb"),
            &json!({"per_layer": true, "layers": ["B.Cu", "F.SilkS", "Edge.Cuts"]}),
        )
        .unwrap();
    png_ok(&res.outputs[0].path);
    assert!(res
        .outputs
        .iter()
        .any(|o| o.role.as_deref() == Some("B.Cu")));
    let multi = f
        .render(&c, &fx("RoyalBlue54L-NFC-Antenna.kicad_pcb"), &json!({}))
        .unwrap();
    png_ok(&multi.outputs[0].path);
    let pos = f
        .convert(&c, &fx("ecc83-pp.kicad_pcb"), "csv", &json!({}))
        .unwrap();
    let t = std::fs::read_to_string(&pos.outputs[0].path).unwrap();
    assert!(t.starts_with("Ref,Val,Package,PosX,PosY,Rot,Side,Type"));
    // 15 footprints, the 4 mounting holes P5..P8 carry exclude_from_pos_files.
    assert_eq!(t.lines().count(), 12, "{t}");
    assert!(
        t.contains("\nU1,ECC83,Valve_ECC-83-1,149.2250,-113.6650,0.0000,top,through_hole")
            && !t.contains("\nP5,"),
        "{t}"
    );
    let j = f
        .convert(&c, &fx("ecc83-pp.kicad_pcb"), "json", &json!({}))
        .unwrap();
    assert_eq!(j.outputs[0].kind, OutputKind::Data);
    let svg = f
        .convert(&c, &fx("ecc83-pp.kicad_pcb"), "svg", &json!({}))
        .unwrap();
    assert_eq!(svg.outputs[0].kind, OutputKind::Svg);
}

#[test]
fn pcb_diff() {
    let r = reg();
    let (c, _t) = ctx("pcb_diff");
    let res = fmt(&r, "kicad_pcb")
        .diff(
            &c,
            &fx("ecc83-pp.kicad_pcb"),
            &fx("ecc83-pp_v2.kicad_pcb"),
            &json!({}),
        )
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    let fp = &s["footprints"];
    let n = fp["added"].as_array().unwrap().len()
        + fp["removed"].as_array().unwrap().len()
        + fp["changed"].as_array().unwrap().len();
    assert!(n > 0, "{s}");
    let roles: Vec<&str> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert!(
        roles.contains(&"before") && roles.contains(&"after"),
        "{roles:?}"
    );
    for o in res.outputs.iter().filter(|o| o.kind == OutputKind::Image) {
        png_ok(&o.path);
    }
}

// ------------------------------------------------------------------------------------------------- gerber / excellon

#[test]
fn gerber_inspect_layer_and_set() {
    let r = reg();
    let (c, _t) = ctx("gbr_inspect");
    let g = fmt(&r, "gerber");
    let s = g
        .inspect(
            &c,
            &fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-CuTop.gbr"),
            &json!({}),
        )
        .unwrap()
        .summary;
    assert_eq!(s["layer"], "copper_top");
    assert_eq!(s["units"], "mm");
    assert_eq!(s["file_function"], "Copper,L1,Top");
    assert!(s["counts"]["apertures"].as_u64().unwrap() >= 5);
    assert!(s["macros"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "RoundRect"));
    assert!(s["counts"]["flashes"].as_u64().unwrap() > 0);
    let ext = &s["extent_mm"];
    assert!(ext["width"].as_f64().unwrap() > 5.0, "{ext}");
    let set = g
        .inspect(&c, &fx("gerber_nfc"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(set["files"], 12);
    let keys: Vec<&str> = set["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["layer"].as_str().unwrap())
        .collect();
    for k in [
        "copper_top",
        "copper_bottom",
        "mask_top",
        "silk_top",
        "outline",
        "drill_pth",
        "drill_npth",
    ] {
        assert!(keys.contains(&k), "{k} missing from {keys:?}");
    }
}

#[test]
fn excellon_inspect_and_csv() {
    let r = reg();
    let (c, _t) = ctx("drl");
    let e = fmt(&r, "excellon");
    let p = fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-PTH.drl");
    let s = e.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["units"], "inch");
    assert_eq!(s["plated"], true);
    assert_eq!(s["counts"]["holes"], 2);
    let d = s["tools"][0]["diameter_mm"].as_f64().unwrap();
    assert!((d - 0.7112).abs() < 1e-3, "{d}");
    let csv = e.convert(&c, &p, "csv", &json!({})).unwrap();
    let t = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    // X5.9075 inch = 150.05 mm.
    assert!(t.contains("150.0505"), "{t}");
    let img = e.render(&c, &p, &json!({})).unwrap();
    assert!(std::fs::metadata(&img.outputs[0].path).unwrap().len() > 100);
}

#[test]
fn gerber_render_single_and_composite() {
    let r = reg();
    let (c, _t) = ctx("gbr_render");
    let g = fmt(&r, "gerber");
    let one = g
        .render(
            &c,
            &fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-CuTop.gbr"),
            &json!({}),
        )
        .unwrap();
    png_ok(&one.outputs[0].path);
    let comp = g
        .render(&c, &fx("gerber_nfc"), &json!({"side": "both"}))
        .unwrap();
    let roles: Vec<&str> = comp
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert!(roles.contains(&"top") && roles.contains(&"bottom"));
    for o in comp.outputs.iter().filter(|o| o.kind == OutputKind::Image) {
        png_ok(&o.path);
    }
    let conv = g
        .convert(
            &c,
            &fx("gerber_nfc/RoyalBlue54L-NFC-Antenna-SilkTop.gbr"),
            "svg",
            &json!({}),
        )
        .unwrap();
    assert_eq!(conv.outputs.len(), 1);
    assert_eq!(conv.outputs[0].kind, OutputKind::Svg);
}

#[test]
fn gerber_diff_detects_change() {
    let r = reg();
    let (c, _t) = ctx("gbr_diff");
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    for e in std::fs::read_dir(fx("gerber_nfc")).unwrap().flatten() {
        std::fs::copy(e.path(), a.join(e.file_name())).unwrap();
        std::fs::copy(e.path(), b.join(e.file_name())).unwrap();
    }
    // Change B: drop the first flash of the top copper and one PTH hole.
    let cu = b.join("RoyalBlue54L-NFC-Antenna-CuTop.gbr");
    let t = std::fs::read_to_string(&cu).unwrap();
    let idx = t.find("D03*").unwrap();
    let ls = t[..idx].rfind('\n').unwrap() + 1;
    let le = idx + 5;
    std::fs::write(&cu, format!("{}{}", &t[..ls], &t[le..])).unwrap();
    let drl = b.join("RoyalBlue54L-NFC-Antenna-PTH.drl");
    std::fs::write(
        &drl,
        std::fs::read_to_string(&drl)
            .unwrap()
            .replace("X6.0098Y-2.88\n", ""),
    )
    .unwrap();
    let g = fmt(&r, "gerber");
    let res = g.diff(&c, &a, &b, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    let changed: Vec<&str> = s["changed_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(changed.contains(&"copper_top"), "{s}");
    assert!(changed.contains(&"drill_pth"), "{s}");
    let cu_entry = s["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["layer"] == "copper_top")
        .unwrap();
    assert!(
        cu_entry["pixels_removed"].as_u64().unwrap() > 0
            && !cu_entry["changed_regions_mm"]
                .as_array()
                .unwrap()
                .is_empty()
    );
    let drill = s["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["layer"] == "drill_pth")
        .unwrap();
    assert_eq!(drill["drill"]["holes_removed"].as_array().unwrap().len(), 1);
    let roles: Vec<&str> = res
        .outputs
        .iter()
        .filter_map(|o| o.role.as_deref())
        .collect();
    assert!(roles.contains(&"before") && roles.contains(&"after") && roles.contains(&"diff"));
    // Single-file diff of identical layers.
    let same = g
        .diff(
            &c,
            &a.join("RoyalBlue54L-NFC-Antenna-SilkTop.gbr"),
            &b.join("RoyalBlue54L-NFC-Antenna-SilkTop.gbr"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(same.summary["identical"], true, "{}", same.summary);
}

/// Larger KiCad 4-layer Gerber set (tiny_tapeout demo); skipped when absent.
#[test]
fn gerber_large_set_optional() {
    let dir = match std::env::var_os("ELEC_LARGE_GERBERS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from("/tmp/elec-tt"),
    };
    if !dir.is_dir() {
        eprintln!("skipping: {} absent", dir.display());
        return;
    }
    let r = reg();
    let (c, _t) = ctx("gbr_large");
    let res = fmt(&r, "gerber").render(&c, &dir, &json!({})).unwrap();
    png_ok(&res.outputs[0].path);
}
