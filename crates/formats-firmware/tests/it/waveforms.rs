use formats::{Ctx, Format, OutputKind, Registry};
use formats_firmware::{FstFormat, GhwFormat, VcdFormat};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn ctx() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let c = Ctx::new(d.path(), Duration::from_secs(60)).unwrap();
    (d, c)
}

fn rows(v: &Value) -> &Vec<Value> {
    v.as_array().expect("array")
}

fn assert_png(o: &formats::Output) {
    assert_eq!(o.kind, OutputKind::Image);
    let b = std::fs::read(&o.path).unwrap();
    assert!(b.starts_with(b"\x89PNG") && b.len() > 2000);
    if let Ok(dir) = std::env::var("FW_RENDER_DIR") {
        let _ = std::fs::copy(&o.path, Path::new(&dir).join(o.path.file_name().unwrap()));
    }
}

#[test]
fn detects_vcd_and_fst() {
    let mut r = Registry::new();
    formats_firmware::register(&mut r);
    assert_eq!(r.detect(&fx("uart.vcd")).unwrap().info().id, "vcd");
    assert_eq!(r.detect(&fx("adc_capture.vcd")).unwrap().info().id, "vcd");
    assert_eq!(r.detect(&fx("ghdl_record.ghw")).unwrap().info().id, "ghw");
    assert_eq!(r.detect(&fx("counter.fst")).unwrap().info().id, "fst");
    assert_eq!(
        r.detect(&fx("verilator_basic.fst")).unwrap().info().id,
        "fst"
    );
}

#[test]
fn vcd_inspect() {
    let (_d, c) = ctx();
    let r = VcdFormat.inspect(&c, &fx("uart.vcd"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["timescale"], "1ns");
    assert_eq!(s["time_start"], 0);
    assert_eq!(s["time_end"], 200);
    assert_eq!(s["signal_count"], 5);
    let sig = |p: &str| {
        rows(&s["signals"])
            .iter()
            .find(|x| x["path"] == p)
            .cloned()
            .unwrap()
    };
    assert_eq!(sig("top.uart.data")["width"], 8);
    assert_eq!(sig("top.uart.data")["transitions"], 4);
    assert_eq!(sig("top.uart.data")["initial"], "xx");
    assert_eq!(sig("top.uart.data")["final"], "0a");
    assert_eq!(sig("top.clk")["transitions"], 40);
    let scopes = rows(&s["scopes"]);
    assert_eq!(scopes[0]["path"], "top");
    assert_eq!(scopes[1]["path"], "top.uart");
    assert_eq!(s["busiest"][0]["path"], "top.clk");
}

#[test]
fn vcd_query_values_and_transitions() {
    let (_d, c) = ctx();
    let p = fx("uart.vcd");
    let r = VcdFormat
        .query(
            &c,
            &p,
            &json!({"kind": "values_at", "time": 125, "signals": ["data", "valid", "top.uart.tx"]}),
        )
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert_eq!(rs[0]["signal"], "top.uart.data");
    assert_eq!(rs[0]["value"], "01000011");
    assert_eq!(rs[0]["display"], "43");
    assert_eq!(rs[1]["value"], "1");
    assert_eq!(rs[2]["value"], "0");
    let r = VcdFormat
        .query(
            &c,
            &p,
            &json!({"kind": "transitions", "signals": "top.uart.*", "from": 40, "to": 80}),
        )
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert_eq!(rs[0]["time"], "40");
    assert!(rs
        .iter()
        .any(|x| x["signal"] == "top.uart.data" && x["display"] == "42" && x["time"] == "80"));
    assert!(rs.iter().all(|x| x["signal"] != "top.clk"));
}

#[test]
fn vcd_render() {
    let (_d, c) = ctx();
    let r = VcdFormat.render(&c, &fx("uart.vcd"), &json!({})).unwrap();
    assert_png(&r.outputs[0]);
    let svg = std::fs::read_to_string(&r.outputs[1].path).unwrap();
    assert!(svg.contains("top.uart.data") && svg.contains(">41<") && svg.contains(">0a<"));
    let r = VcdFormat
        .render(
            &c,
            &fx("adc_capture.vcd"),
            &json!({"from": 1800, "to": 2800}),
        )
        .unwrap();
    assert_png(&r.outputs[0]);
    assert_eq!(r.summary["from"], 1800);
    let svg = std::fs::read_to_string(&r.outputs[1].path).unwrap();
    assert!(
        svg.contains(">3.3<") && svg.contains(">fff<"),
        "real and bus labels drawn"
    );
    let q = VcdFormat
        .query(
            &c,
            &fx("adc_capture.vcd"),
            &json!({"time": 2650, "signals": ["volts", "frames", "sample"]}),
        )
        .unwrap();
    let rs = rows(&q.summary["rows"]);
    assert_eq!(rs[0]["value"], "3.3");
    assert_eq!(rs[1]["display"], "00000002");
    assert_eq!(rs[2]["display"], "fff");
}

#[test]
fn fst_matches_vcd_and_converts() {
    let (_d, c) = ctx();
    // counter.fst is counter.vcd converted by the wellen authors: same signals, same values.
    let a = VcdFormat
        .query(
            &c,
            &fx("counter.vcd"),
            &json!({"kind": "transitions", "signals": ["tb.dut.counter"]}),
        )
        .unwrap();
    let b = FstFormat
        .query(
            &c,
            &fx("counter.fst"),
            &json!({"kind": "transitions", "signals": ["tb.dut.counter"]}),
        )
        .unwrap();
    assert_eq!(a.summary["rows"], b.summary["rows"]);
    assert!(rows(&a.summary["rows"]).iter().any(|x| x["display"] == "f"));

    let r = FstFormat
        .convert(&c, &fx("counter.fst"), "vcd", &json!({}))
        .unwrap();
    let vcd = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(vcd.contains("$enddefinitions $end") && vcd.contains("$scope module dut $end"));
    // The VCD we wrote reads back with the same transitions.
    let back = VcdFormat
        .query(
            &c,
            &r.outputs[0].path,
            &json!({"kind": "transitions", "signals": ["tb.dut.counter"]}),
        )
        .unwrap();
    assert_eq!(back.summary["rows"], b.summary["rows"]);
    let d = VcdFormat
        .diff(
            &c,
            &fx("counter.vcd"),
            &r.outputs[0].path,
            &json!({"visual": false}),
        )
        .unwrap();
    assert_eq!(d.summary["identical"], true, "{}", d.summary);

    let r = FstFormat
        .inspect(&c, &fx("verilator_basic.fst"), &json!({}))
        .unwrap();
    assert!(r.summary["signal_count"].as_u64().unwrap() > 0);
    assert_eq!(r.summary["file_format"], "fst");
    let r = FstFormat
        .render(&c, &fx("verilator_basic.fst"), &json!({}))
        .unwrap();
    assert_png(&r.outputs[0]);
}

#[test]
fn vcd_to_csv() {
    let (_d, c) = ctx();
    let r = VcdFormat
        .convert(&c, &fx("uart.vcd"), "csv", &json!({"signals": ["data"]}))
        .unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines[0], "time,signal,value,display");
    assert_eq!(lines[1], "0,top.uart.data,xxxxxxxx,xx");
    assert_eq!(lines[2], "40,top.uart.data,01000001,41");
    assert_eq!(lines.len(), 6);
}

#[test]
fn vcd_diff_first_divergence() {
    let (_d, c) = ctx();
    let r = VcdFormat
        .diff(&c, &fx("uart.vcd"), &fx("uart_v2.vcd"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["identical"], false);
    assert_eq!(s["added"], json!(["top.uart.state"]));
    assert_eq!(s["removed"], json!([]));
    assert_eq!(s["first_divergence"]["time"], 120);
    assert_eq!(s["first_divergence"]["signal"], "top.uart.data");
    let d = &rows(&s["diverged"])[0];
    assert_eq!(d["before"], "43");
    assert_eq!(d["after"], "44");
    assert_eq!(s["diverged_count"], 1);
    let before = r
        .outputs
        .iter()
        .find(|o| o.role.as_deref() == Some("before"))
        .unwrap();
    let after = r
        .outputs
        .iter()
        .find(|o| o.role.as_deref() == Some("after"))
        .unwrap();
    assert_png(before);
    assert_png(after);
    let svg = |role: &str| {
        std::fs::read_to_string(
            &r.outputs
                .iter()
                .find(|o| o.role.as_deref() == Some(role))
                .unwrap()
                .path,
        )
        .unwrap()
    };
    // The added signal is drawn in the after image and marked absent in the before image, on the same row.
    assert!(svg("after-svg").contains("uart.state") && svg("after-svg").contains(">added<"));
    assert!(
        svg("before-svg").contains("uart.state") && svg("before-svg").contains("not in this file")
    );
    let r = VcdFormat
        .diff(&c, &fx("uart_v2.vcd"), &fx("uart.vcd"), &json!({}))
        .unwrap();
    assert_eq!(r.summary["removed"], json!(["top.uart.state"]));
    let before = r
        .outputs
        .iter()
        .find(|o| o.role.as_deref() == Some("before-svg"))
        .unwrap();
    assert!(std::fs::read_to_string(&before.path)
        .unwrap()
        .contains(">removed<"));
}

#[test]
fn ghw_inspect_query_render_convert() {
    let (_d, c) = ctx();
    let p = fx("ghdl_record.ghw");
    let r = GhwFormat.inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(r.summary["file_format"], "ghw");
    let sigs = rows(&r.summary["signals"]);
    let paths: Vec<&str> = sigs.iter().filter_map(|s| s["path"].as_str()).collect();
    let b = paths
        .iter()
        .find(|p| p.ends_with("rr.b"))
        .unwrap_or_else(|| panic!("{paths:?}"));
    // rr.b <= "1010" at 100 ns; GHW times are in fs.
    let q = GhwFormat
        .query(&c, &p, &json!({"time": 120_000_000u64, "signals": [b]}))
        .unwrap();
    assert_eq!(q.summary["rows"][0]["value"], "1010");
    assert_eq!(q.summary["rows"][0]["display"], "a");
    let q = GhwFormat
        .query(&c, &p, &json!({"time": 60_000_000u64, "signals": [b]}))
        .unwrap();
    assert_eq!(q.summary["rows"][0]["value"], "hlz-");
    let r = GhwFormat.render(&c, &p, &json!({})).unwrap();
    assert_png(&r.outputs[0]);
    let v = GhwFormat.convert(&c, &p, "vcd", &json!({})).unwrap();
    let back = VcdFormat
        .query(
            &c,
            &v.outputs[0].path,
            &json!({"time": 120_000_000u64, "signals": [b]}),
        )
        .unwrap();
    assert_eq!(back.summary["rows"][0]["value"], "1010");
}
