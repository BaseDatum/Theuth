//! Real-file tests for IPC-2581, SPICE netlists and SPICE raw results. Fixtures and their sources: tests/fixtures/SOURCES.md.

use formats::{Ctx, Format, OpResult, OutputKind, Registry};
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
    formats_eda::register(&mut r);
    r
}

struct Env {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let out = match std::env::var_os("FORMATS_TEST_OUT") {
        Some(d) => PathBuf::from(d),
        None => dir.path().join("out"),
    };
    let ctx = Ctx::new(out, Duration::from_secs(120)).unwrap();
    Env { dir, ctx }
}

/// Decompress a `.xml.zst` fixture into the temp dir.
fn unzst(e: &Env, name: &str) -> PathBuf {
    let src = std::fs::File::open(fixture(name)).unwrap();
    let mut dec = ruzstd::decoding::StreamingDecoder::new(std::io::BufReader::new(src)).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut dec, &mut buf).unwrap();
    let p = e.dir.path().join(name.trim_end_matches(".zst"));
    std::fs::write(&p, buf).unwrap();
    p
}

fn png_ok(r: &OpResult) -> PathBuf {
    let png = r
        .outputs
        .iter()
        .find(|o| o.kind == OutputKind::Image)
        .expect("a png output");
    let bytes = std::fs::read(&png.path).unwrap();
    assert!(
        bytes.starts_with(b"\x89PNG"),
        "not a PNG: {}",
        png.path.display()
    );
    assert!(
        bytes.len() > 5000,
        "suspiciously small PNG {}",
        png.path.display()
    );
    png.path.clone()
}

fn get<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

// ---------------------------------------------------------------- IPC-2581

#[test]
fn ipc2581_detect_and_inspect_full() {
    let e = env();
    let r = reg();
    let p = unzst(&e, "testcase3-revc-full.xml.zst");
    let f = r.detect(&p).unwrap();
    assert_eq!(f.info().id, "ipc2581");
    let s = f.inspect(&e.ctx, &p, &Value::Null).unwrap().summary;
    assert_eq!(s["revision"], "C");
    assert_eq!(s["units"], "INCH");
    assert_eq!(s["counts"]["layers"], 17);
    assert_eq!(s["counts"]["components"], 42);
    assert_eq!(s["counts"]["logical_nets"], 261);
    assert_eq!(s["counts"]["packages"], 8);
    assert_eq!(s["counts"]["bom_items"], 25);
    assert_eq!(s["stackup"]["layers"].as_array().unwrap().len(), 11);
    assert_eq!(s["counts"]["copper_layers"], 6);
    assert!(s["counts"]["holes"].as_u64().unwrap() > 100);
    assert!(s["software"][0].as_str().unwrap().contains("Allegro"));
    let w = s["board_bounds"]["width"].as_f64().unwrap();
    assert!(w > 3.0 && w < 4.5, "board width {w}");
    let top_layer = s["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "TOP")
        .unwrap();
    assert!(top_layer["features"]["traces"].as_u64().unwrap() > 100);
}

#[test]
fn ipc2581_inspect_other_generators() {
    let e = env();
    let r = reg();
    for name in [
        "testcase9-revc-full.xml.zst",
        "testcase11-rdgflx-revc-full.xml.zst",
    ] {
        let p = unzst(&e, name);
        let s = get(&r, "ipc2581")
            .inspect(&e.ctx, &p, &Value::Null)
            .unwrap()
            .summary;
        assert!(s["counts"]["components"].as_u64().unwrap() > 0, "{name}");
        assert!(s["counts"]["layers"].as_u64().unwrap() > 5, "{name}");
        let out = get(&r, "ipc2581").render(&e.ctx, &p, &json!({})).unwrap();
        png_ok(&out);
    }
    // Assembly-only export: components and BOM but no nets.
    let p = fixture("testcase3-revc-assembly.xml");
    let s = get(&r, "ipc2581")
        .inspect(&e.ctx, &p, &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["counts"]["components"], 42);
    assert_eq!(s["counts"]["logical_nets"], 0);
    let err = get(&r, "ipc2581")
        .convert(&e.ctx, &p, "netlist", &json!({}))
        .unwrap_err();
    assert!(err.to_string().contains("LogicalNet"));
}

#[test]
fn ipc2581_query() {
    let e = env();
    let r = reg();
    let p = unzst(&e, "testcase3-revc-full.xml.zst");
    let f = get(&r, "ipc2581");
    let q = f
        .query(&e.ctx, &p, &json!({"refdes": "C*"}))
        .unwrap()
        .summary;
    let rows = q["rows"].as_array().unwrap();
    assert!(
        rows.len() >= 3
            && rows
                .iter()
                .all(|r| r["refdes"].as_str().unwrap().starts_with('C'))
    );
    let c7 = f
        .query(&e.ctx, &p, &json!({"refdes": "C7"}))
        .unwrap()
        .summary;
    assert_eq!(c7["count"], 1);
    assert_eq!(c7["rows"][0]["x"], "0.85");
    assert_eq!(c7["rows"][0]["package"], "1206T");
    assert!(!c7["pins"].as_array().unwrap().is_empty());
    let n = f.query(&e.ctx, &p, &json!({"net": "WE"})).unwrap().summary;
    assert_eq!(n["count"], 2);
    assert!(
        n["features_by_layer"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["layer"] == "TOP")
    );
    let on_net = f
        .query(&e.ctx, &p, &json!({"what": "components", "net": "WE"}))
        .unwrap()
        .summary;
    let refs: Vec<&str> = on_net["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["refdes"].as_str().unwrap())
        .collect();
    assert!(refs.contains(&"U5") && refs.contains(&"U6"));
    let st = f
        .query(&e.ctx, &p, &json!({"what": "stackup"}))
        .unwrap()
        .summary;
    assert_eq!(st["rows"][0]["layer"], "TOP");
    let lay = f
        .query(&e.ctx, &p, &json!({"what": "layers"}))
        .unwrap()
        .summary;
    assert_eq!(lay["count"], 17);
    let bom = f
        .query(&e.ctx, &p, &json!({"what": "bom"}))
        .unwrap()
        .summary;
    assert_eq!(bom["count"], 25);
    let all_nets = f.query(&e.ctx, &p, &json!({"what": "nets"})).unwrap();
    assert!(
        all_nets.outputs.iter().any(|o| o.kind == OutputKind::Table),
        "large result writes a CSV"
    );
    let bottom = f
        .query(&e.ctx, &p, &json!({"side": "bottom"}))
        .unwrap()
        .summary;
    assert!(
        bottom["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["side"] == "BOTTOM")
    );
}

#[test]
fn ipc2581_render() {
    let e = env();
    let r = reg();
    let p = unzst(&e, "testcase3-revc-full.xml.zst");
    let f = get(&r, "ipc2581");
    let top = f.render(&e.ctx, &p, &json!({})).unwrap();
    png_ok(&top);
    assert!(top.outputs.iter().any(|o| o.kind == OutputKind::Svg));
    let layers = top.summary["layers"].as_array().unwrap();
    assert!(layers.iter().any(|l| l == "TOP") && layers.iter().any(|l| l == "BOTTOM"));
    let bot = f
        .render(
            &e.ctx,
            &p,
            &json!({"side": "bottom", "per_layer": true, "highlight_net": "WE"}),
        )
        .unwrap();
    png_ok(&bot);
    assert!(bot.outputs.iter().filter(|o| o.role.is_some()).count() >= 2);
    assert!(f.render(&e.ctx, &p, &json!({"layers": ["NOPE"]})).is_err());
}

#[test]
fn ipc2581_convert() {
    let e = env();
    let r = reg();
    let p = unzst(&e, "testcase3-revc-full.xml.zst");
    let f = get(&r, "ipc2581");
    let bom = f.convert(&e.ctx, &p, "bom", &json!({})).unwrap();
    let text = std::fs::read_to_string(&bom.outputs[0].path).unwrap();
    assert!(text.starts_with("item,oem_design_number,quantity,refdes"));
    assert!(text.contains("CAPACITOR-5P") && text.contains("C7 C2 C1"));
    let pnp = f.convert(&e.ctx, &p, "pnp", &json!({})).unwrap();
    let text = std::fs::read_to_string(&pnp.outputs[0].path).unwrap();
    assert_eq!(text.lines().count(), 43);
    assert!(text.contains("C7,0.85,0.9,90,TOP,1206T,CAPACITOR-5P,5P,SMT"));
    let net = f
        .convert(&e.ctx, &p, "csv", &json!({"table": "netlist"}))
        .unwrap();
    let text = std::fs::read_to_string(&net.outputs[0].path).unwrap();
    assert!(text.contains("WE,U6,21") && text.contains("WE,U5,21"));
    let j = f.convert(&e.ctx, &p, "json", &json!({})).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&j.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["components"].as_array().unwrap().len(), 42);
    let svg = f
        .convert(&e.ctx, &p, "svg", &json!({"side": "all"}))
        .unwrap();
    assert!(
        std::fs::read_to_string(&svg.outputs[0].path)
            .unwrap()
            .starts_with("<svg")
    );
    let png = f.convert(&e.ctx, &p, "png", &json!({})).unwrap();
    assert!(
        std::fs::read(&png.outputs[0].path)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
}

#[test]
fn ipc2581_diff() {
    let e = env();
    let r = reg();
    let a = unzst(&e, "testcase3-revc-full.xml.zst");
    let text = std::fs::read_to_string(&a).unwrap().replace("\r\n", "\n");
    // Revision B of the same board: C7 moved, J1 removed from the placement, one pin dropped from net WE.
    let moved = text.replacen(
        "<Component refDes=\"C7\" packageRef=\"1206T\" layerRef=\"TOP\" part=\"CAPACITOR-5P\" mountType=\"SMT\" standoff=\"0.0\" height=\"0.020\">\n          <NonstandardAttribute name=\"VALUE\" value=\"5P\" type=\"STRING\"/>\n          <Xform rotation=\"90.000\"/>\n          <Location x=\"0.850\" y=\"0.900\"/>",
        "<Component refDes=\"C7\" packageRef=\"1206T\" layerRef=\"TOP\" part=\"CAPACITOR-5P\" mountType=\"SMT\" standoff=\"0.0\" height=\"0.020\">\n          <NonstandardAttribute name=\"VALUE\" value=\"10P\" type=\"STRING\"/>\n          <Xform rotation=\"0.000\"/>\n          <Location x=\"1.100\" y=\"0.900\"/>",
        1,
    );
    assert_ne!(moved, text, "fixture text changed; update the test");
    let moved = moved.replacen("<Component refDes=\"J1\"", "<Component refDes=\"J101\"", 1);
    let moved = moved.replacen(
        "<LogicalNet name=\"WE\">\n          <PinRef pin=\"21\" componentRef=\"U6\"/>\n",
        "<LogicalNet name=\"WE\">\n",
        1,
    );
    let b = e.dir.path().join("rev-b.xml");
    std::fs::write(&b, moved).unwrap();
    let d = get(&r, "ipc2581").diff(&e.ctx, &a, &b, &json!({})).unwrap();
    let s = &d.summary;
    assert_eq!(s["identical"], false);
    let mv = &s["components_moved"][0];
    assert_eq!(mv["refdes"], "C7");
    assert!((mv["dx"].as_f64().unwrap() - 0.25).abs() < 1e-9);
    assert_eq!(s["components_changed"][0]["value"], json!(["5P", "10P"]));
    assert_eq!(s["components_added"][0]["refdes"], "J101");
    assert_eq!(s["components_removed"][0]["refdes"], "J1");
    assert_eq!(s["nets_changed"][0]["net"], "WE");
    assert_eq!(s["nets_changed"][0]["pins_removed"], json!(["U6.21"]));
    let roles: Vec<_> = d
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .filter_map(|o| o.role.clone())
        .collect();
    assert_eq!(roles, vec!["before".to_string(), "after".to_string()]);
    let same = get(&r, "ipc2581")
        .diff(&e.ctx, &a, &a, &json!({"images": false}))
        .unwrap();
    assert_eq!(same.summary["identical"], true);
}

// ---------------------------------------------------------------- SPICE netlists

#[test]
fn spice_detect_and_inspect() {
    let e = env();
    let r = reg();
    for name in [
        "amp3.net",
        "top_circuit.net",
        "test_kicad_nets.cir",
        "adder_mos.cir",
        "all_elements_lt.net",
    ] {
        assert_eq!(
            r.detect(&fixture(name)).unwrap().info().id,
            "spice",
            "{name}"
        );
    }
    let f = get(&r, "spice");
    let s = f
        .inspect(&e.ctx, &fixture("amp3.net"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["title"], "Three stage operational amplifier");
    assert_eq!(s["subckts"][0]["name"], "PFC.SUB");
    assert_eq!(s["subckts"][0]["ports"].as_array().unwrap().len(), 7);
    assert_eq!(s["subckts"][0]["elements"], 18);
    assert_eq!(s["subckts"][0]["instances"], 1);
    assert_eq!(s["by_type"]["M (mosfet)"], 16);
    assert_eq!(s["includes"].as_array().unwrap().len(), 2);
    // PMOS/NMOS come from the .include files.
    assert_eq!(s["missing_models"].as_array().unwrap().len(), 16);
    assert!(s["missing_note"].is_string());
    let an: Vec<&str> = s["analyses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["directive"].as_str().unwrap())
        .collect();
    assert_eq!(an, vec![".ac", ".op"]);

    let s = f
        .inspect(&e.ctx, &fixture("adder_mos.cir"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["subckts"].as_array().unwrap().len(), 4);
    assert_eq!(s["models"].as_array().unwrap().len(), 2);
    assert_eq!(s["missing_models"].as_array().unwrap().len(), 0);
    assert_eq!(s["missing_subckts"].as_array().unwrap().len(), 0);
    assert_eq!(s["control_blocks"], 1);
    assert_eq!(s["by_type"]["V (voltage_source)"], 9);

    let s = f
        .inspect(&e.ctx, &fixture("test_kicad_nets.cir"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["title"], "KiCad schematic");
    assert_eq!(s["params"][0]["name"], "rval");
    assert_eq!(s["params"][0]["expr"], "20k");
    // XU1 has 5 nodes; OPAMP_IDEAL has 5 ports; port 3/4 (VCC/VEE) are unused inside the subckt.
    assert_eq!(s["subckt_pin_mismatch"].as_array().unwrap().len(), 0);
    assert_eq!(s["unused_subckt_ports"].as_array().unwrap().len(), 2);

    // The LTspice "every element" corpus: continuation lines, keyed params with spaces, unicode symbols.
    let s = f
        .inspect(&e.ctx, &fixture("all_elements_lt.net"), &Value::Null)
        .unwrap()
        .summary;
    assert!(s["elements"].as_u64().unwrap() > 60);
    assert_eq!(s["by_type"]["N (osdi_device)"], 2);
}

#[test]
fn spice_parse_details() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice");
    let q = |args: Value| {
        f.query(&e.ctx, &fixture("all_elements_lt.net"), &args)
            .unwrap()
            .summary
    };
    let el = q(json!({"element": "C2"}));
    assert_eq!(el["element"]["value"], "10µF");
    let n1 = q(json!({"element": "N1"}));
    assert_eq!(n1["element"]["model"], "BSIMBULK_osdi_P");
    assert!(
        n1["element"]["params"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "pd=2.51u"),
        "continuation line params"
    );
    let q1 = q(json!({"element": "Q1"}));
    assert_eq!(
        q1["rows"].as_array().unwrap().len(),
        4,
        "Q1 has a substrate node"
    );
    let q2 = q(json!({"element": "Q2"}));
    assert_eq!(q2["rows"].as_array().unwrap().len(), 3);
    assert_eq!(q2["element"]["model"], "BC517");
    let r1 = q(json!({"element": "R1"}));
    assert_eq!(r1["element"]["value"], "10k", "inline ; comment stripped");
    let f1 = q(json!({"element": "F1"}));
    assert_eq!(f1["element"]["value"], "formula");
    let k = q(json!({"element": "K2"}));
    assert_eq!(k["element"]["refs"].as_array().unwrap().len(), 5);
    let v2 = q(json!({"element": "V2"}));
    assert!(
        v2["element"]["value"]
            .as_str()
            .unwrap()
            .starts_with("PWL(1u 0")
    );
}

#[test]
fn spice_query() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice");
    let p = fixture("top_circuit.net");
    let n = f
        .query(&e.ctx, &p, &json!({"net": "N002"}))
        .unwrap()
        .summary;
    let els: Vec<&str> = n["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["element"].as_str().unwrap())
        .collect();
    assert_eq!(els, vec!["R1", "XX1"]);
    assert_eq!(
        n["rows"][1]["terminal"], "IN",
        "subckt port names label X terminals"
    );
    let el = f
        .query(&e.ctx, &p, &json!({"element": "XX1"}))
        .unwrap()
        .summary;
    assert_eq!(el["rows"][0]["net"], "N002");
    assert_eq!(el["element"]["model"], "sub_circuit");
    let sub = f
        .query(&e.ctx, &p, &json!({"subckt": "snubber"}))
        .unwrap()
        .summary;
    assert_eq!(sub["count"], 3);
    assert_eq!(sub["subckt"]["ports"], json!(["A", "B"]));
    assert_eq!(sub["subckt"]["instances"][0]["name"], "X2");
    let gnd = f
        .query(&e.ctx, &p, &json!({"net": "gnd", "subckt": "*"}))
        .unwrap()
        .summary;
    assert!(
        gnd["count"].as_u64().unwrap() >= 4,
        "ground is global across scopes"
    );
    let nets = f
        .query(
            &e.ctx,
            &fixture("adder_mos.cir"),
            &json!({"what": "nets", "subckt": "NAND"}),
        )
        .unwrap()
        .summary;
    assert!(
        nets["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["net"] == "net.1" && r["pins"] == "2")
    );
    let ms = f
        .query(
            &e.ctx,
            &fixture("adder_mos.cir"),
            &json!({"type": "M", "subckt": "*"}),
        )
        .unwrap()
        .summary;
    assert_eq!(ms["count"], 4);
    assert!(f.query(&e.ctx, &p, &json!({"net": "nope"})).is_err());
}

#[test]
fn spice_render_graph() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice");
    let out = f
        .render(&e.ctx, &fixture("amp3.net"), &json!({"subckt": "PFC.SUB"}))
        .unwrap();
    png_ok(&out);
    assert_eq!(out.summary["elements"], 18);
    let top = f
        .render(&e.ctx, &fixture("top_circuit.net"), &json!({}))
        .unwrap();
    png_ok(&top);
    assert!(
        top.summary["rails_as_tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "0")
    );
    let ob = f
        .render(
            &e.ctx,
            &fixture("adder_mos.cir"),
            &json!({"subckt": "ONEBIT"}),
        )
        .unwrap();
    png_ok(&ob);
}

#[test]
fn spice_convert() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice");
    let p = fixture("adder_mos.cir");
    let j = f.convert(&e.ctx, &p, "json", &json!({})).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&j.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["subckts"].as_array().unwrap().len(), 4);
    assert!(
        v["nets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "99")
    );
    let c = f.convert(&e.ctx, &p, "csv", &json!({})).unwrap();
    let text = std::fs::read_to_string(&c.outputs[0].path).unwrap();
    assert!(text.starts_with("subckt,name,type,kind,nodes,model,value,params,refs,line"));
    assert!(text.contains("NAND,M2,M,mosfet,net.1 in2 0 0,n1,"));
    let nets = f
        .convert(&e.ctx, &p, "csv", &json!({"table": "nets"}))
        .unwrap();
    assert!(
        std::fs::read_to_string(&nets.outputs[0].path)
            .unwrap()
            .contains(",X1,")
    );
}

#[test]
fn spice_edit_and_diff() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice");
    let src = e.dir.path().join("kicad.cir");
    std::fs::copy(fixture("test_kicad_nets.cir"), &src).unwrap();
    let original = std::fs::read(&src).unwrap();
    let out = f
        .edit(
            &e.ctx,
            &src,
            &json!({"edits": [
                {"op": "set_value", "element": "R1", "value": "22k"},
                {"op": "set_param", "name": "rval", "value": "47k"},
                {"op": "rename_net", "from": "/Vout", "to": "OUT"},
                {"op": "set_value", "element": "E1", "subckt": "OPAMP_IDEAL", "value": "1Meg"},
                {"op": "set_value", "element": "R1", "param": "tc1", "value": "0.001"}
            ]}),
        )
        .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), original, "input untouched");
    let edited = &out.outputs[0].path;
    assert_eq!(edited.file_name().unwrap(), "kicad.edited.cir");
    let text = std::fs::read_to_string(edited).unwrap();
    assert!(text.contains("R1 /sub/Vin_p 0 22k tc1=0.001\n"));
    assert!(text.contains(".param rval=47k\n"));
    assert!(text.contains("XU1 /sub/Vin_p /Vin_n VCC VEE OUT OPAMP_IDEAL"));
    assert!(text.contains("R2 /Vin_n OUT {rval}"));
    assert!(text.contains("E1 5 0 1 2 1Meg"));
    assert!(
        text.contains(".control\nop\nprint v(/Vout)"),
        "control block kept verbatim"
    );
    assert_eq!(out.summary["edits"][2]["pins_renamed"], 2);

    let d = f.diff(&e.ctx, &src, edited, &json!({})).unwrap().summary;
    assert_eq!(d["identical"], false);
    let ch = d["elements_changed"].as_array().unwrap();
    let r1 = ch.iter().find(|c| c["name"] == "R1").unwrap();
    assert_eq!(r1["value"]["before"], "10k");
    assert_eq!(r1["value"]["after"], "22k");
    assert_eq!(r1["params"]["tc1"]["after"], "0.001");
    assert!(
        ch.iter()
            .any(|c| c["name"] == "E1" && c["subckt"] == "OPAMP_IDEAL")
    );
    assert_eq!(d["params_changed"][0]["after"], "47k");
    assert!(
        d["nets_removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["net"] == "/Vout")
    );
    assert!(
        d["nets_added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["net"] == "OUT")
    );
    let same = f.diff(&e.ctx, &src, &src, &json!({})).unwrap().summary;
    assert_eq!(same["identical"], true);

    // UTF-8 µ survives an edit, out path honoured.
    let out2 = e.dir.path().join("top2.net");
    f.edit(
        &e.ctx,
        &fixture("top_circuit.net"),
        &json!({"edits": [{"op": "set_value", "element": "R2", "value": "2k2"}], "out": out2}),
    )
    .unwrap();
    let t2 = std::fs::read_to_string(&out2).unwrap();
    assert!(t2.contains("R2 N003 0 2k2") && t2.contains("L1 IN OUT 1µ"));
    // Errors: unknown element, ground rename, ambiguous element.
    assert!(
        f.edit(
            &e.ctx,
            &src,
            &json!({"edits": [{"op": "set_value", "element": "R9", "value": "1"}]})
        )
        .is_err()
    );
    assert!(
        f.edit(
            &e.ctx,
            &src,
            &json!({"edits": [{"op": "rename_net", "from": "0", "to": "x"}]})
        )
        .is_err()
    );
    assert!(f.edit(&e.ctx, &fixture("top_circuit.net"), &json!({"edits": [{"op": "set_value", "element": "C1", "subckt": "snubber", "value": "1"}], "out": e.dir.path().join("x.net")})).is_err());
}

// ---------------------------------------------------------------- SPICE raw

#[test]
fn raw_detect_and_inspect_all_flavours() {
    let e = env();
    let r = reg();
    let cases: &[(&str, &str, bool, usize, usize)] = &[
        // name, sweep, complex, vars, points
        ("ac_ngspice.bin.raw", "ac", true, 4, 51),
        ("ac_ngspice.ascii.raw", "ac", true, 4, 51),
        ("ac_ltspice.bin.raw", "ac", true, 0, 0),
        ("tran_ltspice.bin.raw", "transient", false, 0, 0),
        ("tran_step_ltspice.raw", "transient", false, 6, 120),
        ("dc_ngspice.ascii.raw", "dc", false, 3, 6),
        ("op_multi_ngspice.bin.raw", "op", false, 3, 1),
        ("noise_multi.bin.raw", "noise", false, 3, 401),
        ("tran_xyce.bin.raw", "transient", false, 4, 63),
        ("rc.raw", "transient", false, 6, 558),
    ];
    for &(name, sweep, complex, nv, np) in cases {
        let p = fixture(name);
        assert_eq!(r.detect(&p).unwrap().info().id, "spice_raw", "{name}");
        let s = get(&r, "spice_raw")
            .inspect(&e.ctx, &p, &Value::Null)
            .unwrap()
            .summary;
        let p0 = &s["plot_list"][0];
        assert_eq!(p0["sweep"], sweep, "{name}");
        assert_eq!(p0["complex"], complex, "{name}");
        if nv > 0 {
            assert_eq!(p0["variables"].as_array().unwrap().len(), nv, "{name}");
            assert_eq!(p0["points"], np, "{name}");
        }
        assert_eq!(
            p0["points"], p0["declared_points"],
            "{name}: layout read every declared point"
        );
        // Axis must be monotonic within a step: a wrong binary layout gives garbage.
        if sweep == "transient" {
            let ax = &p0["axis"];
            assert!(
                ax["min"].as_f64().unwrap() >= 0.0 && ax["max"].as_f64().unwrap() < 10.0,
                "{name}: {ax}"
            );
        }
    }
    let st = get(&r, "spice_raw")
        .inspect(&e.ctx, &fixture("tran_step_ltspice.raw"), &Value::Null)
        .unwrap()
        .summary;
    assert!(
        st["plot_list"][0]["steps"].as_u64().unwrap() > 1,
        "stepped run split into steps"
    );
    let lt = get(&r, "spice_raw")
        .inspect(&e.ctx, &fixture("tran_ltspice.bin.raw"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(lt["plot_list"][0]["encoding"], "binary (f64 axis + f32)");
}

#[test]
fn raw_binary_matches_ascii() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice_raw");
    let at = json!({"at": 1000.0, "vars": ["v(out)"], "complex": "re_im"});
    let b = f
        .query(&e.ctx, &fixture("ac_ngspice.bin.raw"), &at)
        .unwrap()
        .summary;
    let a = f
        .query(&e.ctx, &fixture("ac_ngspice.ascii.raw"), &at)
        .unwrap()
        .summary;
    let (vb, va) = (&b["values"][0], &a["values"][0]);
    for k in ["re(v(out))", "im(v(out))"] {
        let (x, y) = (vb[k].as_f64().unwrap(), va[k].as_f64().unwrap());
        assert!((x - y).abs() < 1e-9 * x.abs().max(1.0), "{k}: {x} vs {y}");
    }
    // RC low-pass: |v(out)| at 1 kHz is below 0 dB and phase negative.
    let db = f
        .query(
            &e.ctx,
            &fixture("ac_ngspice.bin.raw"),
            &json!({"at": "1k", "vars": "out"}),
        )
        .unwrap()
        .summary;
    assert!(db["values"][0]["db(v(out))"].as_f64().unwrap() <= 0.0);
    let d = f
        .diff(
            &e.ctx,
            &fixture("ac_ngspice.bin.raw"),
            &fixture("ac_ngspice.ascii.raw"),
            &json!({"images": false}),
        )
        .unwrap()
        .summary;
    for t in d["plots"][0]["traces"].as_array().unwrap() {
        assert!(t["rel_to_peak"].as_f64().unwrap() < 1e-9, "{t}");
    }
}

#[test]
fn raw_query_ranges_and_stats() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice_raw");
    let s = f
        .query(
            &e.ctx,
            &fixture("dc_ngspice.ascii.raw"),
            &json!({"from": 1, "to": 4}),
        )
        .unwrap()
        .summary;
    assert_eq!(s["rows_selected"], 4);
    assert_eq!(s["stats"]["i(v1)"]["min"], -0.004);
    assert_eq!(s["stats"]["v(r)"]["x_at_max"], 4.0);
    let at = f
        .query(
            &e.ctx,
            &fixture("dc_ngspice.ascii.raw"),
            &json!({"at": 2.5}),
        )
        .unwrap()
        .summary;
    assert!((at["values"][0]["v(r)"].as_f64().unwrap() - 2.5).abs() < 1e-12);
    let op = f
        .query(&e.ctx, &fixture("op_multi_ngspice.bin.raw"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(op["rows_selected"], 1);
    let big = f
        .query(&e.ctx, &fixture("rc.raw"), &json!({"vars": ["V(cap)"]}))
        .unwrap();
    assert!(big.outputs.iter().any(|o| o.kind == OutputKind::Table));
    let cap = &big.summary["stats"]["V(cap)"];
    assert!(cap["max"].as_f64().unwrap() > cap["min"].as_f64().unwrap());
    let stepped = f
        .query(
            &e.ctx,
            &fixture("tran_step_ltspice.raw"),
            &json!({"at": "1m", "vars": "V(out)"}),
        )
        .unwrap()
        .summary;
    assert!(
        stepped["values"].as_array().unwrap().len() > 1,
        "one row per step"
    );
    assert!(
        f.query(&e.ctx, &fixture("rc.raw"), &json!({"vars": ["nope"]}))
            .is_err()
    );
}

#[test]
fn raw_render() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice_raw");
    let ac = f
        .render(&e.ctx, &fixture("ac_ltspice.bin.raw"), &json!({}))
        .unwrap();
    png_ok(&ac);
    assert_eq!(ac.summary["log_x"], true);
    png_ok(&f.render(&e.ctx, &fixture("rc.raw"), &json!({})).unwrap());
    png_ok(
        &f.render(
            &e.ctx,
            &fixture("tran_step_ltspice.raw"),
            &json!({"vars": ["V(out)"]}),
        )
        .unwrap(),
    );
    png_ok(
        &f.render(&e.ctx, &fixture("noise_multi.bin.raw"), &json!({"plot": 0}))
            .unwrap(),
    );
    png_ok(
        &f.render(&e.ctx, &fixture("op_multi_ngspice.bin.raw"), &json!({}))
            .unwrap(),
    );
    png_ok(
        &f.render(
            &e.ctx,
            &fixture("tran_xyce.bin.raw"),
            &json!({"from": 0, "to": "0.5m"}),
        )
        .unwrap(),
    );
}

#[test]
fn raw_convert() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice_raw");
    let c = f
        .convert(&e.ctx, &fixture("ac_ngspice.bin.raw"), "csv", &json!({}))
        .unwrap();
    let text = std::fs::read_to_string(&c.outputs[0].path).unwrap();
    assert!(text.starts_with("frequency,db(v(in)),phase_deg(v(in)),db(v(out))"));
    assert_eq!(text.lines().count(), 52);
    let c = f
        .convert(&e.ctx, &fixture("tran_step_ltspice.raw"), "csv", &json!({}))
        .unwrap();
    assert!(
        std::fs::read_to_string(&c.outputs[0].path)
            .unwrap()
            .starts_with("step,time,V(in)")
    );
    let j = f
        .convert(&e.ctx, &fixture("noise_multi.bin.raw"), "json", &json!({}))
        .unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&j.outputs[0].path).unwrap()).unwrap();
    assert_eq!(
        v["plots"][0]["data"][1]["re"].as_array().unwrap().len(),
        401
    );
}

#[test]
fn raw_diff_between_simulators() {
    let e = env();
    let r = reg();
    let f = get(&r, "spice_raw");
    // The same AC test circuit simulated by ngspice and LTspice.
    let d = f
        .diff(
            &e.ctx,
            &fixture("ac_ngspice.bin.raw"),
            &fixture("ac_ltspice.bin.raw"),
            &json!({}),
        )
        .unwrap();
    let p = &d.summary["plots"][0];
    assert!(
        p["traces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "v(out)" && t["max_abs_dev"].is_number())
    );
    let roles: Vec<_> = d
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .filter_map(|o| o.role.clone())
        .collect();
    assert_eq!(roles, vec!["before".to_string(), "after".to_string()]);
}
