use formats::{Ctx, Format, Op, OutputKind, Registry};
use formats_firmware::{BinFormat, DtbFormat, ElfFormat, IhexFormat, SrecFormat, SvdFormat};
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
    v.as_array().expect("rows array")
}

fn assert_png(o: &formats::Output) {
    assert_eq!(o.kind, OutputKind::Image);
    let b = std::fs::read(&o.path).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "not a PNG: {}", o.path.display());
    assert!(b.len() > 2000);
    // Keep a copy for eyeballing when requested.
    if let Ok(dir) = std::env::var("FW_RENDER_DIR") {
        let _ = std::fs::copy(&o.path, Path::new(&dir).join(o.path.file_name().unwrap()));
    }
}

#[test]
fn registry_detects_every_fixture() {
    let mut r = Registry::new();
    formats_firmware::register(&mut r);
    for (f, id) in [
        ("blinky.elf", "elf"),
        ("blinky.hex", "ihex"),
        ("blinky.srec", "srec"),
        ("blinky.bin", "bin"),
        ("ARM_Example.svd", "svd"),
        ("board.dtb", "dtb"),
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, id, "{f}");
    }
    for f in r.iter() {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{} {:?}", f.info().id, op);
        }
    }
}

// ---------- ELF ----------

#[test]
fn elf_inspect() {
    let (_d, c) = ctx();
    let r = ElfFormat
        .inspect(&c, &fx("blinky.elf"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["format"], "elf");
    assert_eq!(s["arch"], "Arm");
    assert_eq!(s["bits"], 32);
    assert_eq!(s["entry"].as_str().unwrap()[..6], *"0x0800");
    assert_eq!(s["build_id"].as_str().unwrap().len(), 40);
    let secs = rows(&s["sections"]);
    let text = secs.iter().find(|x| x["name"] == ".text").unwrap();
    assert_eq!(text["kind"], "code");
    let data = secs.iter().find(|x| x["name"] == ".data").unwrap();
    assert_eq!(data["addr"], "0x20000000");
    assert!(
        data["lma"].as_str().unwrap().starts_with("0x0800"),
        "data LMA in flash"
    );
    assert!(rows(&s["segments"]).iter().any(|g| g["type"] == "LOAD"));
    let top = rows(&s["top_symbols_by_size"]);
    assert_eq!(top[0]["name"], "lookup");
    assert_eq!(top[0]["size"], 256);
    assert!(top
        .iter()
        .any(|t| t["name"] == "checksum" && t["kind"] == "function"));
    assert_eq!(s["debug"]["has_dwarf"], true);
    assert_eq!(s["debug"]["compile_units"], 1);
    assert_eq!(s["debug"]["languages"]["C11"], 1);
    assert_eq!(s["size"]["bss"], 4);
}

#[test]
fn elf_query_symbols_addr2line_sizes_strings() {
    let (_d, c) = ctx();
    let p = fx("blinky.elf");
    let r = ElfFormat
        .query(
            &c,
            &p,
            &json!({"kind": "symbols", "pattern": "^(toggle_led|main)$", "sort": "name"}),
        )
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert_eq!(rs.len(), 2);
    assert_eq!(rs[0]["name"], "main");
    let toggle = rs[1]["addr"].as_str().unwrap().to_string();

    let a = u64::from_str_radix(toggle.trim_start_matches("0x"), 16).unwrap();
    let r = ElfFormat
        .query(
            &c,
            &p,
            &json!({"kind": "addr2line", "addresses": [toggle, format!("{:#x}", a + 3)]}),
        )
        .unwrap();
    let res = rows(&r.summary["results"]);
    assert_eq!(res[0]["function"], "toggle_led");
    assert!(res[0]["file"].as_str().unwrap().ends_with("blinky.c"));
    assert_eq!(res[0]["line"], 11);
    assert_eq!(res[1]["function"], "toggle_led");

    let r = ElfFormat
        .query(&c, &p, &json!({"kind": "size_by", "group": "file"}))
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert!(rs[0]["file"].as_str().unwrap().ends_with("blinky.c"));
    assert!(
        rs[0]["code_bytes"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 20
    );
    let r = ElfFormat
        .query(&c, &p, &json!({"kind": "size_by", "group": "compile_unit"}))
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0]["language"], "C11");

    let r = ElfFormat
        .query(&c, &p, &json!({"kind": "strings", "pattern": "blinky"}))
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    assert_eq!(rs[0]["string"], "theuth blinky firmware v1.2");
    assert_eq!(rs[0]["section"], ".rodata");
}

#[test]
fn elf_render_memory_map() {
    let (_d, c) = ctx();
    let r = ElfFormat.render(&c, &fx("blinky.elf"), &json!({})).unwrap();
    assert_png(&r.outputs[0]);
    let svg = std::fs::read_to_string(&r.outputs[1].path).unwrap();
    for needle in [
        ".isr_vector",
        ".text",
        ".rodata",
        ".data",
        ".bss",
        "LOAD #",
        "0x20000000",
        "(load image)",
    ] {
        assert!(svg.contains(needle), "svg lacks {needle}");
    }
}

#[test]
fn elf_convert_matches_objcopy() {
    let (_d, c) = ctx();
    let p = fx("blinky.elf");
    // blinky.hex / blinky.srec / blinky.bin were produced by `rust-objcopy -O ihex|srec|binary`.
    let r = ElfFormat.convert(&c, &p, "hex", &json!({})).unwrap();
    let ours = formats_firmware_testutil::image(&r.outputs[0].path);
    let objcopy = formats_firmware_testutil::image(&fx("blinky.hex"));
    let only_ours: Vec<_> = ours
        .keys()
        .filter(|k| !objcopy.contains_key(k))
        .map(|k| format!("{k:#x}"))
        .collect();
    let only_theirs: Vec<_> = objcopy
        .keys()
        .filter(|k| !ours.contains_key(k))
        .map(|k| format!("{k:#x}"))
        .collect();
    assert!(
        only_ours.is_empty() && only_theirs.is_empty(),
        "ours-only {only_ours:?} objcopy-only {only_theirs:?}"
    );
    assert_eq!(ours, objcopy);
    // objcopy -O binary pads gaps with 0x00; our default is erased-flash 0xFF.
    let r = ElfFormat
        .convert(&c, &p, "bin", &json!({"fill": 0}))
        .unwrap();
    assert_eq!(
        std::fs::read(&r.outputs[0].path).unwrap(),
        std::fs::read(fx("blinky.bin")).unwrap()
    );
    assert_eq!(r.summary["base_address"], "0x08000000");
    let r = ElfFormat.convert(&c, &p, "srec", &json!({})).unwrap();
    let ours = formats_firmware_testutil::image(&r.outputs[0].path);
    assert_eq!(ours, formats_firmware_testutil::image(&fx("blinky.srec")));
}

#[test]
fn elf_size_diff() {
    let (_d, c) = ctx();
    let r = ElfFormat
        .diff(&c, &fx("blinky.elf"), &fx("blinky2.elf"), &json!({}))
        .unwrap();
    let s = &r.summary;
    let syms = rows(&s["symbols"]);
    let find = |n: &str| {
        syms.iter()
            .find(|x| x["symbol"] == n)
            .unwrap_or_else(|| panic!("{n} in {syms:?}"))
    };
    assert_eq!(find("log_event")["change"], "added");
    assert_eq!(find("lookup")["change"], "grown");
    assert_eq!(find("lookup")["delta"], "+256");
    assert!(s["totals"]["delta"]["data"].as_i64().unwrap() >= 256);
    assert!(rows(&s["sections"])
        .iter()
        .any(|x| x["section"] == ".data" && x["change"] == "grown"));
    let roles: Vec<_> = r.outputs.iter().filter_map(|o| o.role.clone()).collect();
    assert!(roles.contains(&"before".to_string()) && roles.contains(&"after".to_string()));
    assert_png(
        r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some("after"))
            .unwrap(),
    );
}

// ---------- HEX / S-record / bin ----------

#[test]
fn ihex_inspect() {
    let (_d, c) = ctx();
    let r = IhexFormat
        .inspect(&c, &fx("blinky.hex"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["record_checksums_ok"], true);
    assert_eq!(s["lowest_address"], "0x08000000");
    assert_eq!(
        s["span_bytes"],
        std::fs::metadata(fx("blinky.bin")).unwrap().len()
    );
    assert_eq!(s["start_address"]["kind"], "linear");
    assert_eq!(s["vector_table"]["initial_sp"], "0x20005000");
    assert!(s["records"]["ext_linear"].as_u64().unwrap() >= 1);
}

#[test]
fn ihex_detects_bad_checksum() {
    let (d, c) = ctx();
    let text = std::fs::read_to_string(fx("blinky.hex")).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let l = &mut lines[2];
    let last = l.pop().unwrap();
    l.push(if last == '0' { '1' } else { '0' });
    let p = d.path().join("bad.hex");
    std::fs::write(&p, lines.join("\n")).unwrap();
    let r = IhexFormat.inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(r.summary["record_checksums_ok"], false);
    assert_eq!(r.summary["bad_records"][0]["line"], 3);
}

#[test]
fn srec_inspect_and_convert_round_trip() {
    let (_d, c) = ctx();
    let r = SrecFormat
        .inspect(&c, &fx("blinky.srec"), &json!({}))
        .unwrap();
    assert_eq!(r.summary["header"], "blinky.srec");
    assert_eq!(r.summary["record_checksums_ok"], true);
    assert_eq!(r.summary["lowest_address"], "0x08000000");
    let crc = r.summary["crc32"].clone();
    let h = SrecFormat
        .convert(&c, &fx("blinky.srec"), "hex", &json!({}))
        .unwrap();
    let back = IhexFormat
        .inspect(&c, &h.outputs[0].path, &json!({}))
        .unwrap();
    assert_eq!(back.summary["crc32"], crc);
    let s = IhexFormat
        .convert(&c, &h.outputs[0].path, "srec", &json!({"record_len": 16}))
        .unwrap();
    let back = SrecFormat
        .inspect(&c, &s.outputs[0].path, &json!({}))
        .unwrap();
    assert_eq!(back.summary["crc32"], crc);
    assert_eq!(back.summary["record_count_ok"], true);
}

#[test]
fn bin_needs_base_and_converts() {
    let (_d, c) = ctx();
    let p = fx("blinky.bin");
    assert!(BinFormat.convert(&c, &p, "hex", &json!({})).is_err());
    let r = BinFormat
        .convert(&c, &p, "hex", &json!({"base_address": "0x08000000"}))
        .unwrap();
    let ours = formats_firmware_testutil::image(&r.outputs[0].path);
    let objcopy = formats_firmware_testutil::image(&fx("blinky.hex"));
    // The flat binary also holds the alignment gap bytes objcopy's HEX leaves out.
    assert_eq!(ours.len() as u64, std::fs::metadata(&p).unwrap().len());
    assert!(objcopy.iter().all(|(k, v)| ours.get(k) == Some(v)));
    let i = BinFormat
        .inspect(&c, &p, &json!({"base_address": "0x08000000"}))
        .unwrap();
    assert_eq!(i.summary["vector_table"]["likely_cortex_m"], true);
    let s = BinFormat
        .convert(&c, &p, "srec", &json!({"base_address": 0x0800_0000u64}))
        .unwrap();
    assert!(std::fs::read_to_string(&s.outputs[0].path)
        .unwrap()
        .contains("S3"));
}

#[test]
fn hex_byte_diff() {
    let (_d, c) = ctx();
    let r = IhexFormat
        .diff(&c, &fx("blinky.hex"), &fx("blinky2.hex"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["identical"], false);
    assert!(s["bytes_added"].as_u64().unwrap() > 0);
    assert!(s["bytes_changed"].as_u64().unwrap() > 0);
    let ch = rows(&s["changes"]);
    assert!(ch
        .iter()
        .any(|x| x["change"] == "changed" && x["start"].as_str().unwrap().starts_with("0x0800")));
    assert_png(
        r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some("before"))
            .unwrap(),
    );
    // Same contents in another encoding are identical.
    let r = IhexFormat
        .diff(
            &c,
            &fx("blinky.hex"),
            &fx("blinky.srec"),
            &json!({"visual": false}),
        )
        .unwrap();
    assert_eq!(r.summary["identical"], true);
    let r = IhexFormat
        .diff(
            &c,
            &fx("blinky.hex"),
            &fx("blinky.elf"),
            &json!({"visual": false}),
        )
        .unwrap();
    assert_eq!(r.summary["identical"], true);
}

#[test]
fn hex_render() {
    let (_d, c) = ctx();
    let r = IhexFormat
        .render(&c, &fx("blinky.hex"), &json!({}))
        .unwrap();
    assert_png(&r.outputs[0]);
}

// ---------- SVD ----------

#[test]
fn svd_inspect() {
    let (_d, c) = ctx();
    let r = SvdFormat
        .inspect(&c, &fx("ARM_Example.svd"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["device"], "ARM_Example");
    assert_eq!(s["cpu"]["name"], "CM3");
    assert_eq!(s["peripheral_count"], 3);
    let p = rows(&s["peripherals"]);
    assert_eq!(p[0]["name"], "TIMER0");
    assert_eq!(p[0]["base"], "0x40010000");
    assert_eq!(p[1]["derived_from"], "TIMER0");
    assert_eq!(p[1]["registers"], p[0]["registers"]);
    assert!(
        p[0]["registers"].as_u64().unwrap() >= 10,
        "RELOAD[%s] array expanded"
    );
}

#[test]
fn svd_query_fields_address_and_decode() {
    let (_d, c) = ctx();
    let p = fx("ARM_Example.svd");
    let r = SvdFormat
        .query(&c, &p, &json!({"peripheral": "timer0", "register": "CR"}))
        .unwrap();
    let rs = rows(&r.summary["rows"]);
    let en = rs.iter().find(|x| x["field"] == "EN").unwrap();
    assert_eq!(en["bits"], "[0]");
    assert_eq!(en["values"], "0=Disable, 1=Enable");
    assert_eq!(en["reset"], "0x00000000");
    let mode = rs.iter().find(|x| x["field"] == "MODE").unwrap();
    assert_eq!(mode["bits"], "[6:4]");

    let r = SvdFormat
        .query(
            &c,
            &p,
            &json!({"peripheral": "TIMER0", "register": "CR", "value": "0x11"}),
        )
        .unwrap();
    let dec = rows(&r.summary["decoded"]["fields"]);
    assert_eq!(
        dec.iter().find(|f| f["field"] == "EN").unwrap()["meaning"],
        "Enable"
    );
    assert_eq!(
        dec.iter().find(|f| f["field"] == "MODE").unwrap()["meaning"],
        "Single_ZERO_MAX"
    );

    let r = SvdFormat
        .query(&c, &p, &json!({"address": "0x40010120", "fields": false}))
        .unwrap();
    assert_eq!(r.summary["registers"][0]["peripheral"], "TIMER1");
    assert_eq!(r.summary["registers"][0]["register"], "COUNT");
}

#[test]
fn svd_render_and_csv() {
    let (_d, c) = ctx();
    let p = fx("ARM_Example.svd");
    let r = SvdFormat.render(&c, &p, &json!({})).unwrap();
    assert_png(&r.outputs[0]);
    let r = SvdFormat
        .render(&c, &p, &json!({"peripheral": "TIMER0"}))
        .unwrap();
    assert_png(&r.outputs[0]);
    let svg = std::fs::read_to_string(&r.outputs[1].path).unwrap();
    assert!(svg.contains("PRESCALE_RD") && svg.contains("RELOAD"));
    let r = SvdFormat.convert(&c, &p, "csv", &json!({})).unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv
        .lines()
        .next()
        .unwrap()
        .starts_with("peripheral,register,address"));
    assert!(csv.contains("TIMER2,COUNT,0x40010220"));
}

#[test]
fn svd_diff() {
    let (_d, c) = ctx();
    let r = SvdFormat
        .diff(
            &c,
            &fx("ARM_Example.svd"),
            &fx("ARM_Example_v2.svd"),
            &json!({}),
        )
        .unwrap();
    let ch = rows(&r.summary["changes"]);
    let by = |id: &str| {
        ch.iter()
            .find(|x| x["id"] == id)
            .unwrap_or_else(|| panic!("{id} in {ch:?}"))
    };
    assert_eq!(by("TIMER0.STATUS")["change"], "added");
    assert!(by("TIMER0.CR")["detail"]
        .as_str()
        .unwrap()
        .contains("reset 0x00000000 → 0x00000001"));
    // TIMER1/TIMER2 derive from TIMER0, so they inherit the change.
    assert!(by("TIMER2.COUNT")["detail"]
        .as_str()
        .unwrap()
        .contains("access read-write → read-only"));
}

#[test]
fn svd_large_real_device_if_present() {
    let p = Path::new("/tmp/fwfix/STM32F030.svd");
    if !p.exists() {
        eprintln!("skip: {} absent", p.display());
        return;
    }
    let (_d, c) = ctx();
    let r = SvdFormat.inspect(&c, p, &json!({})).unwrap();
    assert!(r.summary["peripheral_count"].as_u64().unwrap() > 20);
    let r = SvdFormat.render(&c, p, &json!({})).unwrap();
    assert_png(&r.outputs[0]);
    let r = SvdFormat
        .query(&c, p, &json!({"peripheral": "RCC", "register": "AHBENR"}))
        .unwrap();
    assert!(rows(&r.summary["rows"])
        .iter()
        .any(|x| x["field"] == "IOPAEN"));
}

// ---------- DTB ----------

#[test]
fn dtb_inspect() {
    let (_d, c) = ctx();
    let r = DtbFormat.inspect(&c, &fx("board.dtb"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["model"], "Theuth Test Board (Cortex-A53)");
    assert_eq!(s["compatible"], json!(["theuth,testboard", "arm,vexpress"]));
    assert_eq!(s["compatible_strings"]["arm,cortex-a53"], 2);
    assert_eq!(s["memory"][0]["reg"][0], "0x40000000+0x20000000");
    assert_eq!(s["disabled_nodes"], 1);
    let tree = rows(&s["tree"]);
    let uart = tree
        .iter()
        .find(|n| n["path"] == "/soc/serial@9000000")
        .unwrap();
    assert_eq!(uart["reg"][0], "0x09000000+0x1000");
    assert_eq!(uart["status"], "okay");
    assert_eq!(s["phandle_count"], 1);
}

#[test]
fn dtb_query() {
    let (_d, c) = ctx();
    let p = fx("board.dtb");
    let r = DtbFormat
        .query(&c, &p, &json!({"path": "serial0"}))
        .unwrap();
    let n = &r.summary["nodes"][0];
    assert_eq!(n["path"], "/soc/serial@9000000");
    assert_eq!(
        n["properties"]["clock-names"],
        json!(["uartclk", "apb_pclk"])
    );
    assert_eq!(n["properties"]["interrupts"], json!([0, 1, 4]));
    let r = DtbFormat
        .query(&c, &p, &json!({"compatible": "primecell"}))
        .unwrap();
    assert_eq!(r.summary["matches"], 3);
    let r = DtbFormat
        .query(&c, &p, &json!({"path": "/soc/ethernet"}))
        .unwrap();
    assert_eq!(
        r.summary["nodes"][0]["properties"]["local-mac-address"],
        "52 54 00 12 34 56"
    );
    assert_eq!(r.summary["nodes"][0]["properties"]["dma-coherent"], true);
    let r = DtbFormat.query(&c, &p, &json!({"phandle": 1})).unwrap();
    assert_eq!(
        r.summary["nodes"][0]["path"],
        "/soc/interrupt-controller@8000000"
    );
}

#[test]
fn dtb_to_dts() {
    let (d, c) = ctx();
    let r = DtbFormat
        .convert(&c, &fx("board.dtb"), "dts", &json!({}))
        .unwrap();
    let dts = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(dts.starts_with("/dts-v1/;"));
    assert!(dts.contains("\t\tserial@9000000 {\n"));
    assert!(dts.contains("compatible = \"arm,pl011\", \"arm,primecell\";"));
    assert!(dts.contains("reg = <0x0 0x9000000 0x0 0x1000>;"));
    assert!(dts.contains("local-mac-address = [52 54 00 12 34 56];"));
    assert!(dts.contains("\t\t\tinterrupt-controller;\n"));
    // Round trip through dtc when it is installed: recompiling our DTS reproduces the blob.
    if let Ok(out) = std::process::Command::new("dtc")
        .args(["-I", "dts", "-O", "dtb", "-o"])
        .arg(d.path().join("rt.dtb"))
        .arg(&r.outputs[0].path)
        .output()
    {
        if out.status.success() {
            assert_eq!(
                std::fs::read(d.path().join("rt.dtb")).unwrap(),
                std::fs::read(fx("board.dtb")).unwrap()
            );
        }
    }
}

#[test]
fn ops_listed_are_implemented() {
    let (_d, c) = ctx();
    let fmts: [(&dyn Format, &str); 6] = [
        (&ElfFormat, "blinky.elf"),
        (&IhexFormat, "blinky.hex"),
        (&SrecFormat, "blinky.srec"),
        (&BinFormat, "blinky.bin"),
        (&SvdFormat, "ARM_Example.svd"),
        (&DtbFormat, "board.dtb"),
    ];
    for (f, file) in fmts {
        let p = fx(file);
        assert!(f.inspect(&c, &p, &json!({"base_address": 0})).is_ok());
        assert_eq!(
            f.info().ops.contains(&Op::Render),
            !matches!(
                f.render(&c, &p, &json!({})),
                Err(formats::FmtError::Unsupported(_))
            ),
            "{}",
            f.info().id
        );
        assert_eq!(
            f.info().ops.contains(&Op::Edit),
            !matches!(
                f.edit(&c, &p, &json!({})),
                Err(formats::FmtError::Unsupported(_))
            ),
            "{}",
            f.info().id
        );
    }
}

mod formats_firmware_testutil {
    use std::collections::BTreeMap;
    use std::path::Path;

    /// Address → byte map of a HEX or S-record file (independent minimal reader for cross-checks).
    pub fn image(p: &Path) -> BTreeMap<u64, u8> {
        let text = std::fs::read_to_string(p).unwrap();
        let mut m = BTreeMap::new();
        let mut base = 0u64;
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let hexb = |s: &str| {
                (0..s.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                    .collect::<Vec<u8>>()
            };
            if let Some(b) = l.strip_prefix(':') {
                let b = hexb(b);
                let off = u16::from_be_bytes([b[1], b[2]]) as u64;
                match b[3] {
                    0 => {
                        for (i, x) in b[4..4 + b[0] as usize].iter().enumerate() {
                            m.insert(base + off + i as u64, *x);
                        }
                    }
                    4 => base = (u16::from_be_bytes([b[4], b[5]]) as u64) << 16,
                    _ => {}
                }
            } else if let Some(t) = l.strip_prefix('S') {
                let kind = t.as_bytes()[0] - b'0';
                let b = hexb(&t[1..]);
                let alen = match kind {
                    1 => 2,
                    2 => 3,
                    3 => 4,
                    _ => continue,
                };
                let a = b[1..1 + alen]
                    .iter()
                    .fold(0u64, |a, &x| (a << 8) | x as u64);
                for (i, x) in b[1 + alen..b.len() - 1].iter().enumerate() {
                    m.insert(a + i as u64, *x);
                }
            }
        }
        m
    }
}
