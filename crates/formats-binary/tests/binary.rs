//! Integration tests over self-built fixtures (see tests/fixtures/SOURCES.md).

use formats::{Ctx, Format, Registry};
use formats_binary::BinaryFormat;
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

fn inspect(name: &str, args: Value) -> Value {
    let (_d, c) = ctx();
    BinaryFormat.inspect(&c, &fx(name), &args).unwrap().summary
}

fn query(name: &str, args: Value) -> Value {
    let (_d, c) = ctx();
    BinaryFormat.query(&c, &fx(name), &args).unwrap().summary
}

fn listing(v: &Value) -> &str {
    v["listing"].as_str().expect("listing")
}

#[test]
fn registry_picks_binary_by_content() {
    let mut r = Registry::new();
    formats_binary::register(&mut r);
    for f in [
        "libdemo-x64.so",
        "demo-x64.o",
        "demo.exe",
        "demo.dll",
        "demo-fat",
        "libdemo.dylib",
        "demo.wasm",
        "hello.com",
        "demo-thumb.o",
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, "binary", "{f}");
    }
    // A text file named .com is not a DOS program.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("example.com");
    std::fs::write(&p, "<html><body>hello</body></html>\n").unwrap();
    assert!(r.detect(&p).is_err());
}

#[test]
fn elf_shared_object() {
    let s = inspect("libdemo-x64.so", json!({}));
    assert_eq!(s["container"], "elf");
    assert_eq!(s["arch"], "x86-64");
    assert_eq!(s["kind"], "shared library");
    assert_eq!(s["soname"], "libdemo.so.1");
    assert_eq!(s["build_id"].as_str().unwrap().len(), 40);
    let exports: Vec<&str> = s["dynamic_exports"]["first"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        exports.contains(&"classify") && exports.contains(&"greet"),
        "{exports:?}"
    );

    let d = query(
        "libdemo-x64.so",
        json!({"kind": "disasm", "symbol": "demo_main"}),
    );
    assert_eq!(d["bounded_by"], "symbol");
    let l = listing(&d);
    assert!(
        l.contains("call") && l.contains("classify"),
        "call resolved to a name:\n{l}"
    );
    assert!(l.contains("ret"), "{l}");

    let att = query(
        "libdemo-x64.so",
        json!({"kind": "disasm", "symbol": "classify", "syntax": "att"}),
    );
    assert!(
        listing(&att).contains('%'),
        "AT&T registers: {}",
        listing(&att)
    );
}

#[test]
fn elf_cfg_has_branches() {
    let g = query(
        "libdemo-x64.so",
        json!({"kind": "cfg", "symbol": "classify"}),
    );
    let blocks = g["blocks"].as_array().unwrap();
    assert!(blocks.len() >= 3, "{g}");
    let kinds: Vec<&str> = g["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"taken") && kinds.contains(&"not_taken"),
        "{kinds:?}"
    );
}

#[test]
fn relocatable_object_names_relocations() {
    let d = query(
        "demo-x64.o",
        json!({"kind": "disasm", "symbol": "demo_main"}),
    );
    assert!(listing(&d).contains("reloc classify"), "{}", listing(&d));
}

#[test]
fn aarch64_and_thumb() {
    let d = query(
        "libdemo-a64.so",
        json!({"kind": "disasm", "symbol": "demo_main"}),
    );
    assert_eq!(d["arch"], "aarch64");
    let l = listing(&d);
    assert!(l.contains("bl ") && l.contains("classify"), "{l}");
    let t = query(
        "demo-thumb.o",
        json!({"kind": "disasm", "symbol": "classify"}),
    );
    assert_eq!(t["arch"], "thumb", "{t}");
    assert!(!listing(&t).contains("(bad)"), "{}", listing(&t));
}

#[test]
fn pe_exe_and_dll() {
    let s = inspect("demo.exe", json!({}));
    assert_eq!(s["container"], "pe");
    assert_eq!(s["machine"], "x86-64");
    assert_eq!(s["subsystem"], "windows console");
    let dlls: Vec<&str> = s["imports"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["dll"].as_str())
        .collect();
    assert!(
        dlls.iter().any(|d| d.eq_ignore_ascii_case("KERNEL32.dll")),
        "{dlls:?}"
    );
    assert_eq!(s["version_info"]["company_name"], "theuth fixtures");
    assert_eq!(s["version_info"]["fixed_file_version"], "1.2.3.4");
    assert!(s["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "version"));
    assert_eq!(s["signature"]["present"], false);
    // The entry point disassembles and IAT calls resolve to import names.
    let d = query("demo.exe", json!({"kind": "disasm", "count": 400}));
    assert!(d["instructions"].as_u64().unwrap() > 10);

    let s = inspect("demo.dll", json!({}));
    assert_eq!(s["kind"], "dll");
    let ex: Vec<&str> = s["exports"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(ex.contains(&"classify") && ex.contains(&"greet"), "{ex:?}");
    let d = query("demo.dll", json!({"kind": "disasm", "symbol": "classify"}));
    assert!(listing(&d).contains("ret"), "{}", listing(&d));
    let imp = query(
        "demo.exe",
        json!({"kind": "imports", "pattern": "CriticalSection$"}),
    );
    assert!(imp["total"].as_u64().unwrap() >= 1, "{imp}");
}

#[test]
fn macho_fat_signed() {
    let s = inspect("demo-fat", json!({}));
    assert_eq!(s["container"], "macho-fat");
    let arches: Vec<&str> = s["slices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["arch"].as_str())
        .collect();
    assert!(
        arches.contains(&"x86_64") && arches.iter().any(|a| a.starts_with("arm64")),
        "{arches:?}"
    );
    let cs = &s["code_signature"];
    assert_eq!(cs["present"], true);
    assert_eq!(cs["identifier"], "com.theuth.fixture.demo");
    assert_eq!(cs["entitlements"]["com.apple.security.app-sandbox"], true);
    assert_eq!(cs["cms_signature"], false);
    assert!(s["dylibs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["name"].as_str().unwrap().contains("libSystem")));
    // LC_MAIN's entryoff (a file offset) is reported as the VM address in __TEXT.
    let entry =
        u64::from_str_radix(s["entry"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    assert!(
        entry >= 0x1_0000_0000,
        "entry {entry:#x} is not a VM address"
    );

    for (arch, mnemonic) in [("x86_64", "ret"), ("arm64", "ret")] {
        let d = query(
            "demo-fat",
            json!({"kind": "disasm", "symbol": "main", "arch": arch}),
        );
        assert!(listing(&d).contains(mnemonic), "{arch}: {}", listing(&d));
        assert!(listing(&d).contains("classify"), "{arch}: {}", listing(&d));
    }
    let s = inspect("libdemo.dylib", json!({}));
    assert_eq!(s["install_name"], "@rpath/libdemo.dylib");
}

#[test]
fn wasm_module() {
    let s = inspect("demo.wasm", json!({}));
    assert_eq!(s["container"], "wasm");
    assert_eq!(s["imports"][0]["module"], "env");
    assert_eq!(s["imports"][0]["name"], "log_i32");
    let ex: Vec<&str> = s["exports"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(ex.contains(&"run") && ex.contains(&"classify"), "{ex:?}");
    let d = query(
        "demo.wasm",
        json!({"kind": "disasm", "function": "classify"}),
    );
    let wat = listing(&d);
    assert!(wat.starts_with("(;@") || wat.contains("(func"), "{wat}");
    assert!(wat.contains("i32."), "{wat}");
    assert!(!wat.contains("(func $run"), "only one function: {wat}");
    let f = query("demo.wasm", json!({"kind": "functions"}));
    assert!(f["total"].as_u64().unwrap() >= 3);
}

#[test]
fn dos_com() {
    let s = inspect("hello.com", json!({}));
    assert_eq!(s["container"], "dos-com");
    let first = s["first_instructions"].as_str().unwrap();
    let flat = first.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("mov ah, 9") && flat.contains("int 21h"),
        "{first}"
    );
    let st = query("hello.com", json!({"kind": "strings", "min_len": 6}));
    assert_eq!(st["rows"][0]["text"], "Hello, COM!$");
    assert_eq!(st["rows"][0]["addr"], "0x10d");
    let h = query("hello.com", json!({"kind": "hexdump", "length": 16}));
    assert!(
        h["dump"]
            .as_str()
            .unwrap()
            .starts_with("00000000  b4 09 ba 0d"),
        "{h}"
    );
}

#[test]
fn render_cfg_and_callgraph() {
    let (_d, c) = ctx();
    let r = BinaryFormat
        .render(&c, &fx("libdemo-x64.so"), &json!({"symbol": "classify"}))
        .unwrap();
    let png = std::fs::read(&r.outputs[0].path).unwrap();
    assert!(png.starts_with(b"\x89PNG") && png.len() > 2000);
    let r = BinaryFormat
        .render(
            &c,
            &fx("libdemo-x64.so"),
            &json!({"view": "callgraph", "symbol": "demo_main"}),
        )
        .unwrap();
    let names: Vec<&str> = r.summary["functions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    // Exported functions are called through the PLT; the stub is named after its JUMP_SLOT symbol.
    assert!(names.contains(&"classify@plt"), "{names:?}");
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    let (_d, c) = ctx();
    let d = tempfile::tempdir().unwrap();
    let mut bytes = std::fs::read(fx("libdemo-x64.so")).unwrap();
    bytes.truncate(200);
    let p = d.path().join("cut.so");
    std::fs::write(&p, &bytes).unwrap();
    let _ = BinaryFormat.inspect(&c, &p, &json!({}));
    let _ = BinaryFormat.query(&c, &p, &json!({"kind": "disasm"}));
    let mut w = std::fs::read(fx("demo.wasm")).unwrap();
    w.truncate(40);
    let p = d.path().join("cut.wasm");
    std::fs::write(&p, &w).unwrap();
    assert!(BinaryFormat.inspect(&c, &p, &json!({})).is_err());
}
