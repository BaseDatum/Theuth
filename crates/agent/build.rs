//! Embeds `assets/harness-plugins/**` into `agent` so every ACP harness plugin
//! can be extracted to `<data_dir>/harness-plugins/<name>/` at spawn time without
//! requiring a source checkout. Writes `$OUT_DIR/harness_plugins.rs`:
//! `pub static HARNESS_PLUGIN_FILES: &[(&str, &[u8])]`, sorted by relative path.
//! Keeps dot-directories/files such as `.claude-plugin/` and `.mcp.json`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../assets/harness-plugins");
    println!("cargo:rerun-if-changed=../../assets/harness-plugins");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    let mut out = String::from(
        "/// Every bundled harness plugin file: (path relative to `assets/harness-plugins/`, bytes).\n         pub static HARNESS_PLUGIN_FILES: &[(&str, &[u8])] = &[\n",
    );
    for (rel, abs) in &files {
        let _ = writeln!(out, "    ({rel:?}, include_bytes!({abs:?})),");
    }
    out.push_str("];\n");
    let dest =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("harness_plugins.rs");
    std::fs::write(dest, out).expect("write harness_plugins.rs");
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".DS_Store" | ".git" | "target" | "node_modules"
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            walk(root, &path, files);
        } else if ft.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let abs = std::fs::canonicalize(&path).unwrap_or(path);
            files.push((rel, abs.to_string_lossy().into_owned()));
        }
    }
}
