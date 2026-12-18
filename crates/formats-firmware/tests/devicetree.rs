//! Device-tree source and blob tests on the dtc test suite, a preprocessor-heavy board and,
//! when present, a full Zephyr board tree.

use formats::{Ctx, Format, Op, OutputKind, Registry};
use formats_firmware::{DtbFormat, DtsFormat};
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
    let c = Ctx::new(d.path(), Duration::from_secs(120)).unwrap();
    (d, c)
}

fn compile_dtb(c: &Ctx, p: &Path, args: Value) -> Vec<u8> {
    let r = DtsFormat
        .convert(c, p, "dtb", &args)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    std::fs::read(&r.outputs[0].path).unwrap()
}

/// Decompile a blob with our DTB reader, for readable assertion failures.
fn show(c: &Ctx, blob: &[u8]) -> String {
    let p = c.out_path("show", "dtb");
    std::fs::write(&p, blob).unwrap();
    let r = DtbFormat.convert(c, &p, "dts", &json!({})).unwrap();
    std::fs::read_to_string(&r.outputs[0].path).unwrap()
}

fn assert_same_blob(c: &Ctx, ours: &[u8], reference: &Path) {
    let want = std::fs::read(reference).unwrap();
    if ours != want.as_slice() {
        panic!(
            "{} differs from dtc\n--- ours ---\n{}\n--- dtc ---\n{}",
            reference.display(),
            show(c, ours),
            show(c, &want)
        );
    }
}

fn assert_png(o: &formats::Output) {
    assert_eq!(o.kind, OutputKind::Image);
    let b = std::fs::read(&o.path).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "not a PNG: {}", o.path.display());
    assert!(b.len() > 5000);
    if let Ok(dir) = std::env::var("FW_RENDER_DIR") {
        let _ = std::fs::copy(&o.path, Path::new(&dir).join(o.path.file_name().unwrap()));
    }
}

#[test]
fn dtc_test_suite_compiles_byte_identical() {
    let (_d, c) = ctx();
    for name in [
        "test_tree1",
        "include0",
        "references",
        "path-references",
        "delete_reinstate_multilabel",
        "sized_cells",
        "char_literal",
        "escapes",
        "omit-no-ref",
        "multilabel",
        "label_repeated",
        "overlay_base",
        "overlay_overlay",
        "overlay_overlay_bypath",
    ] {
        let ours = compile_dtb(&c, &fx(&format!("dtc/{name}.dts")), json!({}));
        assert_same_blob(&c, &ours, &fx(&format!("dtc/ref/{name}.dtb")));
    }
    // dtc -@ : __symbols__
    let ours = compile_dtb(&c, &fx("dtc/overlay_base.dts"), json!({"symbols": true}));
    assert_same_blob(&c, &ours, &fx("dtc/ref/overlay_base.symbols.dtb"));
}

#[test]
fn preprocessed_board_matches_cpp_plus_dtc() {
    let (_d, c) = ctx();
    for (src, reference) in [
        ("dts/theuth-board.dts", "dts-ref/theuth-board.dtb"),
        ("dts/theuth-board-v2.dts", "dts-ref/theuth-board-v2.dtb"),
        ("dts/theuth-cam.dtso", "dts-ref/theuth-cam.dtbo"),
    ] {
        let ours = compile_dtb(&c, &fx(src), json!({}));
        assert_same_blob(&c, &ours, &fx(reference));
    }
}

#[test]
fn dts_inspect() {
    let (_d, c) = ctx();
    let r = DtsFormat
        .inspect(&c, &fx("dts/theuth-board.dts"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["model"], "Theuth Dev Board");
    assert_eq!(s["plugin"], false);
    assert_eq!(s["labels"]["uart0"], "/soc/bus@10000000/serial@10000000");
    assert_eq!(s["aliases"]["serial0"], "/soc/bus@10000000/serial@10000000");
    assert_eq!(s["memory"][0]["reg"][0], "0x40000000+0x20000000");
    assert_eq!(s["source"]["files"], 4);
    assert_eq!(s["source"]["unresolved_includes"], json!([]));
    let inc: Vec<&str> = s["source"]["includes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["include"].as_str().unwrap())
        .collect();
    assert_eq!(
        inc,
        [
            "theuth-soc.dtsi",
            "dt-bindings/interrupt-controller/arm-gic.h",
            "dt-bindings/gpio/gpio.h"
        ]
    );
    assert_eq!(s["warning_count"], 0, "{}", s["warnings"]);
    // spi0 was deleted by the #else branch.
    assert!(s["labels"].get("spi0").is_none());
    assert_eq!(s["compatible_strings"]["theuth,uart"], 2);
    assert_eq!(
        s["dtb_size"],
        std::fs::metadata(fx("dts-ref/theuth-board.dtb"))
            .unwrap()
            .len()
    );
}

#[test]
fn dts_inspect_overlay_source() {
    let (_d, c) = ctx();
    let r = DtsFormat
        .inspect(&c, &fx("dts/theuth-cam.dtso"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["plugin"], true);
    assert_eq!(s["is_overlay"], true);
    assert_eq!(
        s["fragments"],
        json!([{"fragment": "fragment@0", "target": "&i2c1"}, {"fragment": "fragment@1", "target": "&/leds"}])
    );
    let q = DtsFormat
        .query(
            &c,
            &fx("dts/theuth-cam.dtso"),
            &json!({"path": "/__fixups__"}),
        )
        .unwrap();
    let fixups = &q.summary["nodes"][0]["properties"];
    assert_eq!(fixups["i2c1"], "/fragment@0:target:0");
    assert_eq!(
        fixups["gpio0"],
        json!([
            "/fragment@0/__overlay__/camera@3c:reset-gpios:0",
            "/fragment@1/__overlay__/led-1:gpios:0"
        ])
    );
}

#[test]
fn dts_query_labels_and_sources() {
    let (_d, c) = ctx();
    let p = fx("dts/theuth-board.dts");
    let r = DtsFormat.query(&c, &p, &json!({"label": "uart0"})).unwrap();
    let n = &r.summary["nodes"][0];
    assert_eq!(n["path"], "/soc/bus@10000000/serial@10000000");
    assert_eq!(n["labels"], json!(["uart0"]));
    assert_eq!(n["properties"]["status"], "okay");
    assert_eq!(n["properties"]["interrupts"], json!([0, 32, 4]));
    // status was overridden in the board file; compatible comes from the macro in the .dtsi.
    assert!(
        n["property_sources"]["status"]
            .as_str()
            .unwrap()
            .ends_with("theuth-board.dts:51"),
        "{}",
        n["property_sources"]
    );
    assert!(
        n["property_sources"]["compatible"]
            .as_str()
            .unwrap()
            .ends_with("theuth-soc.dtsi:66"),
        "{}",
        n["property_sources"]
    );
    assert!(n["defined_at"]
        .as_str()
        .unwrap()
        .ends_with("theuth-soc.dtsi:66"));
    // Path by alias, by label, unit address omitted, and status filter.
    let r = DtsFormat
        .query(&c, &p, &json!({"path": "&i2c1", "recursive": true}))
        .unwrap();
    assert_eq!(r.summary["matches"], 2);
    assert_eq!(
        r.summary["nodes"][1]["properties"]["compatible"],
        "atmel,24c32"
    );
    let r = DtsFormat
        .query(&c, &p, &json!({"status": "disabled"}))
        .unwrap();
    let paths: Vec<&str> = r.summary["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["/soc/bus@10000000/serial@10001000"]);
    // Phandles are assigned like dtc: gic first (interrupt-parent at the root).
    let r = DtsFormat.query(&c, &p, &json!({"phandle": 1})).unwrap();
    assert_eq!(
        r.summary["nodes"][0]["path"],
        "/soc/interrupt-controller@8000000"
    );
    let r = DtsFormat
        .query(&c, &p, &json!({"path": "/leds/led-0"}))
        .unwrap();
    assert_eq!(
        r.summary["nodes"][0]["properties"]["gpios"],
        json!([3, 5, 1])
    );
}

#[test]
fn dts_overlays_merge_onto_base() {
    let (_d, c) = ctx();
    let args = json!({"overlays": [fx("dts/theuth-cam.dtso")]});
    let p = fx("dts/theuth-board.dts");
    let r = DtsFormat.query(&c, &p, &json!({"path": "/soc/bus@10000000/i2c@10003000/camera@3c", "overlays": args["overlays"]})).unwrap();
    let cam = &r.summary["nodes"][0];
    assert_eq!(cam["properties"]["compatible"], "ovti,ov5640");
    // &gpio0 and &clk_apb resolve to the base tree's phandles.
    let gpio = DtsFormat
        .query(
            &c,
            &p,
            &json!({"label": "gpio0", "overlays": args["overlays"]}),
        )
        .unwrap();
    let gpio_ph = gpio.summary["nodes"][0]["properties"]["phandle"][0]
        .as_u64()
        .unwrap();
    assert_eq!(cam["properties"]["reset-gpios"], json!([gpio_ph, 7, 1]));
    assert!(cam["property_sources"]["compatible"]
        .as_str()
        .unwrap()
        .contains("theuth-cam.dtso"));
    let r = DtsFormat.inspect(&c, &p, &args).unwrap();
    assert_eq!(r.summary["labels"]["cam_led"], "/leds/led-1");
    assert_eq!(r.summary["is_overlay"], false);
}

#[test]
fn dts_render_address_map() {
    let (_d, c) = ctx();
    let r = DtsFormat
        .render(&c, &fx("dts/theuth-board.dts"), &json!({}))
        .unwrap();
    assert_png(&r.outputs[0]);
    assert!(r.outputs[1].path.extension().unwrap() == "svg");
    let svg = std::fs::read_to_string(&r.outputs[1].path).unwrap();
    for label in [
        "serial@10000000",
        "gpio@10002000",
        "interrupt-controller@8000000",
        "memory@40000000",
        "firmware@5ff00000",
    ] {
        assert!(svg.contains(label), "{label} missing from the map");
    }
    // eeprom@50 sits on I2C (no `ranges`), so it is not CPU-addressable.
    assert!(!svg.contains("eeprom"));
    let table = r.summary["table"].as_array().unwrap();
    let uart = table
        .iter()
        .find(|t| t["path"] == "/soc/bus@10000000/serial@10001000")
        .unwrap();
    assert_eq!(uart["start"], "0x10001000");
    assert_eq!(uart["status"], "disabled");
}

#[test]
fn dtb_render_address_map() {
    let (_d, c) = ctx();
    let r = DtbFormat
        .render(&c, &fx("board.dtb"), &json!({"width": 1200}))
        .unwrap();
    assert_png(&r.outputs[0]);
    assert_eq!(r.summary["regions"], 7);
}

#[test]
fn dts_convert_flat_source_and_csv() {
    let (d, c) = ctx();
    let p = fx("dts/theuth-board.dts");
    let r = DtsFormat.convert(&c, &p, "dts", &json!({})).unwrap();
    let flat = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(flat.contains("uart0: serial@10000000 {"));
    assert!(flat.contains("gic: interrupt-controller@8000000 {"));
    assert!(!flat.contains("spi@"));
    // The flattened source compiles back to the same blob.
    let again = d.path().join("again.dts");
    std::fs::write(&again, &flat).unwrap();
    let ours = compile_dtb(&c, &again, json!({}));
    assert_same_blob(&c, &ours, &fx("dts-ref/theuth-board.dtb"));
    let r = DtsFormat.convert(&c, &p, "csv", &json!({})).unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv.starts_with("path,property,value,source"));
    assert!(csv.lines().any(|l| l
        .starts_with("/soc/bus@10000000/i2c@10003000,clock-frequency,<0x61a80>,")
        && l.contains("theuth-board.dts:56")));
}

#[test]
fn dts_diff_board_revisions() {
    let (_d, c) = ctx();
    let r = DtsFormat
        .diff(
            &c,
            &fx("dts/theuth-board.dts"),
            &fx("dts/theuth-board-v2.dts"),
            &json!({}),
        )
        .unwrap();
    let s = &r.summary;
    let changes = s["changes"].as_array().unwrap();
    let has = |kind: &str, path: &str, prop: &str| {
        changes
            .iter()
            .any(|c| c["change"] == kind && c["path"] == path && c["property"] == prop)
    };
    assert!(has("node_added", "/soc/bus@10000000/spi@10004000", ""));
    assert!(has(
        "node_added",
        "/soc/bus@10000000/spi@10004000/flash@0",
        ""
    ));
    assert!(has("node_removed", "/leds/led-0", ""));
    assert!(has(
        "property_changed",
        "/soc/bus@10000000/serial@10001000",
        "status"
    ));
    assert!(has("property_changed", "/memory@40000000", "reg"));
    let mem = changes
        .iter()
        .find(|c| c["path"] == "/memory@40000000")
        .unwrap();
    assert_eq!(mem["before"], "<0x0 0x40000000 0x0 0x20000000>");
    assert_eq!(mem["after"], "<0x0 0x40000000 0x0 0x40000000>");
    assert_eq!(s["nodes_added"], 2);
    assert_eq!(s["nodes_removed"], 1);
    let roles: Vec<_> = r.outputs.iter().filter_map(|o| o.role.as_deref()).collect();
    assert!(roles.contains(&"before") && roles.contains(&"after"));
    for o in r
        .outputs
        .iter()
        .filter(|o| o.role.as_deref() == Some("before") || o.role.as_deref() == Some("after"))
    {
        assert_png(o);
    }
    // Shared extent: both SVGs have the same height.
    let svgs: Vec<String> = r
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "svg")
        .map(|o| std::fs::read_to_string(&o.path).unwrap())
        .collect();
    let h = |s: &str| {
        s.split("height=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(h(&svgs[0]), h(&svgs[1]));
}

#[test]
fn diff_source_against_blob() {
    let (_d, c) = ctx();
    let r = DtsFormat
        .diff(
            &c,
            &fx("board.dts"),
            &fx("board.dtb"),
            &json!({"ignore_phandles": false}),
        )
        .unwrap();
    assert_eq!(r.summary["identical"], true, "{}", r.summary);
    let r = DtbFormat
        .diff(
            &c,
            &fx("dts-ref/theuth-board.dtb"),
            &fx("dts/theuth-board-v2.dts"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(r.summary["nodes_added"], 2);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

#[test]
fn dts_edit_appends_overrides() {
    let (d, c) = ctx();
    let work = d.path().join("src");
    copy_tree(&fx("dts"), &work);
    let p = work.join("theuth-board.dts");
    let before = std::fs::read_to_string(&p).unwrap();
    let r = DtsFormat
        .edit(
            &c,
            &p,
            &json!({
                "set": [
                    {"path": "&uart1", "property": "status", "value": "okay"},
                    {"path": "/soc/bus/i2c", "property": "clock-frequency", "value": 100000},
                    {"path": "/leds/led-1", "property": "gpios", "value": "<&gpio0 6 GPIO_ACTIVE_HIGH>"},
                    {"path": "/leds/led-1", "property": "label", "value": "heartbeat"}
                ],
                "add_node": ["/leds/led-1"],
                "delete_property": [{"path": "/leds/led-0", "property": "default-state"}],
                "delete_node": ["/timer"]
            }),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        before,
        "input must not change"
    );
    let out = &r.outputs[0].path;
    assert_eq!(out, &work.join("theuth-board.edited.dts"));
    let text = std::fs::read_to_string(out).unwrap();
    assert!(text.starts_with(&before));
    assert!(text.contains("&uart1 {\n\tstatus = \"okay\";\n};"));
    assert!(text.contains("/delete-node/ &{/timer};"));
    let vals = r.summary["resulting_values"].as_array().unwrap();
    assert_eq!(vals[0]["value"], "\"okay\"");
    assert_eq!(vals[1]["path"], "/soc/bus@10000000/i2c@10003000");
    assert_eq!(vals[1]["value"], "<0x186a0>");
    // The edited source compiles, with the changes applied.
    let q = DtsFormat
        .query(&c, out, &json!({"path": "/leds", "recursive": true}))
        .unwrap();
    let nodes = q.summary["nodes"].as_array().unwrap();
    let led1 = nodes.iter().find(|n| n["path"] == "/leds/led-1").unwrap();
    assert_eq!(led1["properties"]["label"], "heartbeat");
    assert_eq!(led1["properties"]["gpios"], json!([3, 6, 0]));
    let led0 = nodes.iter().find(|n| n["path"] == "/leds/led-0").unwrap();
    assert!(led0["properties"].get("default-state").is_none());
    assert!(DtsFormat
        .query(&c, out, &json!({"path": "/timer"}))
        .is_err());
    // Bad edits are rejected before anything is written.
    let e = DtsFormat.edit(&c, &p, &json!({"set": [{"path": "/nope", "property": "x", "value": 1}], "out": d.path().join("bad.dts")}));
    assert!(e.is_err());
    assert!(!d.path().join("bad.dts").exists());
    let e = DtsFormat.edit(&c, &p, &json!({"set": [{"path": "&uart1", "property": "clocks", "value": "<&no_such_label>"}], "out": d.path().join("bad.dts")}));
    assert!(matches!(e, Err(formats::FmtError::Args(m)) if m.contains("no_such_label")));
    assert!(!d.path().join("bad.dts").exists());
}

#[test]
fn dtb_edit_round_trips() {
    let (d, c) = ctx();
    let out = d.path().join("edited.dtb");
    let r = DtbFormat
        .edit(
            &c,
            &fx("board.dtb"),
            &json!({
                "set": [
                    {"path": "serial0", "property": "status", "value": "disabled"},
                    {"path": "/soc/rtc", "property": "interrupts", "value": [0, 9, 4]},
                    {"path": "/soc/new@0", "property": "compatible", "value": ["theuth,new", "simple"]}
                ],
                "add_node": ["/soc/new@0"],
                "delete_property": [{"path": "/soc/ethernet@a000000", "property": "dma-coherent"}],
                "delete_node": ["/psci"],
                "out": out
            }),
        )
        .unwrap();
    assert_eq!(r.outputs[0].path, out);
    let q = DtbFormat
        .query(&c, &out, &json!({"path": "/soc", "recursive": true}))
        .unwrap();
    let nodes = q.summary["nodes"].as_array().unwrap();
    let get = |p: &str| {
        nodes
            .iter()
            .find(|n| n["path"] == p)
            .unwrap_or_else(|| panic!("{p}"))
    };
    assert_eq!(
        get("/soc/serial@9000000")["properties"]["status"],
        "disabled"
    );
    assert_eq!(
        get("/soc/rtc@9010000")["properties"]["interrupts"],
        json!([0, 9, 4])
    );
    assert_eq!(
        get("/soc/new@0")["properties"]["compatible"],
        json!(["theuth,new", "simple"])
    );
    assert!(get("/soc/ethernet@a000000")["properties"]
        .get("dma-coherent")
        .is_none());
    let diff = DtbFormat
        .diff(&c, &fx("board.dtb"), &out, &json!({}))
        .unwrap();
    assert_eq!(diff.summary["nodes_removed"], 1);
    assert_eq!(diff.summary["nodes_added"], 1);
    // Unedited blobs serialise byte-identically (dtc layout).
    let same = d.path().join("same.dtb");
    DtbFormat
        .edit(&c, &fx("board.dtb"), &json!({"set": [{"path": "/", "property": "model", "value": "Theuth Test Board (Cortex-A53)"}], "out": same}))
        .unwrap();
    assert_eq!(
        std::fs::read(&same).unwrap(),
        std::fs::read(fx("board.dtb")).unwrap()
    );
}

#[test]
fn registry_and_schemas() {
    let mut r = Registry::new();
    formats_firmware::register(&mut r);
    for (f, id) in [
        ("dts/theuth-board.dts", "dts"),
        ("dts/theuth-soc.dtsi", "dts"),
        ("dts/theuth-cam.dtso", "dts"),
        ("dtc/ref/overlay_overlay.dtb", "dtb"),
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, id, "{f}");
    }
    for f in [&DtsFormat as &dyn Format, &DtbFormat] {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object");
            assert!(
                s["properties"].as_object().is_some_and(|p| p
                    .values()
                    .all(|v| v.get("description").is_some() || v.get("items").is_some())),
                "{:?}",
                op
            );
        }
        assert!(f.info().ops.contains(&Op::Edit));
    }
}

/// Full Zephyr board tree (nRF52840 DK), when a Zephyr checkout is at $ZEPHYR_BASE or
/// /tmp/dtsfix/zephyr. Compared with `clang -E | dtc` when both are installed.
#[test]
fn zephyr_board_matches_cpp_plus_dtc() {
    let base = std::env::var("ZEPHYR_BASE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/dtsfix/zephyr"));
    let board = base.join("boards/nordic/nrf52840dk/nrf52840dk_nrf52840.dts");
    if !board.is_file() {
        eprintln!("skipping: no Zephyr tree at {}", base.display());
        return;
    }
    let (d, c) = ctx();
    let r = DtsFormat.inspect(&c, &board, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["model"], "Nordic nRF52840 DK NRF52840");
    assert_eq!(
        s["source"]["unresolved_includes"],
        json!([]),
        "{}",
        s["source"]
    );
    assert_eq!(s["unresolved_references"], json!([]));
    assert!(s["node_count"].as_u64().unwrap() > 100);
    let render = DtsFormat.render(&c, &board, &json!({})).unwrap();
    assert_png(&render.outputs[0]);
    let ours = compile_dtb(&c, &board, json!({}));
    let pp = d.path().join("pp.dts");
    let inc = [
        "dts",
        "dts/arm",
        "dts/vendor",
        "dts/common",
        "include",
        "include/zephyr",
    ]
    .map(|i| format!("-I{}", base.join(i).display()));
    let ok = std::process::Command::new("clang")
        .args([
            "-E",
            "-nostdinc",
            "-undef",
            "-D__DTS__",
            "-x",
            "assembler-with-cpp",
            "-P",
        ])
        .args(inc)
        .arg(format!("-I{}", board.parent().unwrap().display()))
        .arg(&board)
        .arg("-o")
        .arg(&pp)
        .status()
        .is_ok_and(|s| s.success())
        && std::process::Command::new("dtc")
            .args(["-q", "-I", "dts", "-O", "dtb", "-o"])
            .arg(d.path().join("ref.dtb"))
            .arg(&pp)
            .status()
            .is_ok_and(|s| s.success());
    if ok {
        assert_same_blob(&c, &ours, &d.path().join("ref.dtb"));
    }
}
