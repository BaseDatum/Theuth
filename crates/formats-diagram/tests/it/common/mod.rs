#![allow(dead_code)]

use formats::{Ctx, Format, OpResult, Registry};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn registry() -> Registry {
    let mut r = Registry::new();
    formats_diagram::register(&mut r);
    r
}

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Outputs go to a stable directory under the system temp dir so they can be looked at after a run.
pub fn ctx(test: &str) -> Ctx {
    let dir = std::env::temp_dir()
        .join("formats-diagram-tests")
        .join(test);
    let _ = std::fs::remove_dir_all(&dir);
    Ctx::new(dir, Duration::from_secs(120)).unwrap()
}

pub fn format<'a>(r: &'a Registry, file: &Path) -> &'a dyn Format {
    r.detect(file)
        .unwrap_or_else(|e| panic!("detect {}: {e}", file.display()))
}

/// Asserts a PNG output exists, is a PNG, and is non-trivial; returns its dimensions.
pub fn check_png(res: &OpResult, role: Option<&str>) -> (u32, u32) {
    let out = res
        .outputs
        .iter()
        .find(|o| o.mime == "image/png" && (role.is_none() || o.role.as_deref() == role))
        .unwrap_or_else(|| panic!("no png output with role {role:?}: {:?}", res.outputs));
    let bytes = std::fs::read(&out.path).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert!(
        bytes.len() > 2000,
        "png suspiciously small: {}",
        bytes.len()
    );
    let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (w, h)
}

pub fn svg_text(res: &OpResult) -> String {
    let out = res
        .outputs
        .iter()
        .find(|o| o.mime == "image/svg+xml")
        .expect("svg output");
    std::fs::read_to_string(&out.path).unwrap()
}

pub fn rows(res: &OpResult) -> &Vec<Value> {
    res.summary["rows"].as_array().expect("rows")
}

/// Copies `src` to a temp file with `edit` applied to its text, for diff tests.
pub fn variant(src: &Path, test: &str, edit: impl FnOnce(String) -> String) -> PathBuf {
    let dir = std::env::temp_dir()
        .join("formats-diagram-tests")
        .join(format!("{test}-src"));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(src.file_name().unwrap());
    std::fs::write(&p, edit(std::fs::read_to_string(src).unwrap())).unwrap();
    p
}
