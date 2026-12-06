//! Walk a root with `ignore` (60 §5.1): what `grep` can see is what gets
//! indexed. Metadata only — file contents are read at parse time, for the
//! changed set.

use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::lang::Language;

/// Hard cap on files per root (60 §11).
pub const MAX_FILES: usize = 50_000;

/// One walked file.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Root-relative, forward slashes.
    pub path: String,
    /// Modified time as unix nanoseconds (sync key).
    pub mtime_ns: i64,
    /// Byte size (sync key).
    pub size: i64,
    /// By extension.
    pub language: Language,
}

/// The walk result.
#[derive(Debug, Default)]
pub struct Walk {
    /// Files in path order.
    pub entries: Vec<Entry>,
    /// The walk stopped at [`MAX_FILES`].
    pub truncated: bool,
}

/// Walk `root`: gitignore/`.ignore`/hidden rules plus `.codeindexignore`; skip
/// files over `max_bytes` and generated paths; stop at [`MAX_FILES`].
pub fn walk(root: &Path, max_bytes: u64) -> Walk {
    let skip_vendor = root.join("Cargo.toml").is_file() || root.join("go.mod").is_file();
    let mut b = ignore::WalkBuilder::new(root);
    b.add_custom_ignore_filename(".codeindexignore");
    b.sort_by_file_path(|a, b| a.cmp(b));
    b.filter_entry(move |e| {
        let name = e.file_name().to_string_lossy();
        let is_dir = e.file_type().is_some_and(|t| t.is_dir());
        if is_dir {
            // `depth() == 1` = a direct child of the root.
            !(name == "node_modules"
                || name == "target"
                || (skip_vendor && name == "vendor" && e.depth() == 1))
        } else {
            !generated_file(&name)
        }
    });
    let mut out = Walk::default();
    for entry in b.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() > max_bytes {
            continue;
        }
        if out.entries.len() >= MAX_FILES {
            out.truncated = true;
            break;
        }
        let rel = entry.path().strip_prefix(root).unwrap_or(entry.path());
        out.entries.push(entry_of(rel, &meta));
    }
    out
}

/// One file of `root` as the walk would list it, or `None` when it is not a
/// regular file or exceeds `max_bytes` (`codemap_touch`, 73 §5.2).
pub fn entry(root: &Path, rel: &str, max_bytes: u64) -> Option<Entry> {
    let meta = std::fs::metadata(root.join(rel)).ok()?;
    (meta.is_file() && meta.len() <= max_bytes).then(|| entry_of(Path::new(rel), &meta))
}

/// Check whether one root-relative file would be included by [`walk`] (respects
/// `.gitignore`/`.ignore`/`.codeindexignore`/hidden rules, `node_modules`/
/// `target`/`vendor`, generated-file skips and `max_bytes`), without walking
/// unrelated subtrees.
pub fn walk_one(root: &Path, rel: &str, max_bytes: u64) -> Option<Entry> {
    let target = root.join(rel);
    let skip_vendor = root.join("Cargo.toml").is_file() || root.join("go.mod").is_file();
    let mut b = ignore::WalkBuilder::new(root);
    b.add_custom_ignore_filename(".codeindexignore");
    let target_filter = target.clone();
    b.filter_entry(move |e| {
        if e.depth() == 0 {
            return true;
        }
        let p = e.path();
        let name = e.file_name().to_string_lossy();
        let is_dir = e.file_type().is_some_and(|t| t.is_dir());
        if is_dir {
            target_filter.starts_with(p)
                && !(name == "node_modules"
                    || name == "target"
                    || (skip_vendor && name == "vendor" && e.depth() == 1))
        } else {
            p == target_filter && !generated_file(&name)
        }
    });
    for entry in b.build() {
        let Ok(entry) = entry else { continue };
        if entry.path() != target || !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() > max_bytes {
            return None;
        }
        return Some(entry_of(Path::new(rel), &meta));
    }
    None
}

fn entry_of(rel: &Path, meta: &std::fs::Metadata) -> Entry {
    let path = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let language = rel
        .extension()
        .and_then(|e| e.to_str())
        .map_or(Language::Other, Language::from_ext);
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    Entry {
        path,
        mtime_ns,
        size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
        language,
    }
}

/// `*.min.js`, `*.pb.go`, `*_generated.*` (60 §5.1).
fn generated_file(name: &str) -> bool {
    name.ends_with(".min.js")
        || name.ends_with(".pb.go")
        || name
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem.ends_with("_generated"))
}

/// Path heuristic for `files.is_test` (60 §4): a `test`/`tests`/`__tests__`
/// directory, `*_test.go`, `test_*.py`/`*_test.py`, `*.test.*`/`*.spec.*`.
pub fn is_test_path(path: &str) -> bool {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    dir.split('/').any(is_test_dir)
        || name.ends_with("_test.go")
        || name.starts_with("test_") && name.ends_with(".py")
        || name.ends_with("_test.py")
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn is_test_dir(d: &str) -> bool {
    matches!(d, "test" | "tests" | "__tests__" | "testdata")
}

/// Test *data* rather than a test: fixtures, snapshots, `testdata`. Such
/// files are `is_test` (kept out of `direct`) but exercise nothing, so they
/// get no subject.
pub fn is_test_data(path: &str) -> bool {
    path.split('/').any(|d| {
        matches!(
            d,
            "fixtures" | "__fixtures__" | "testdata" | "snapshots" | "__snapshots__" | "golden"
        )
    })
}

/// The files a test at `path` most plausibly exercises, by convention, best
/// first (60 §8 `test_subject`): the test marker stripped from the name
/// (`foo.test.ts`, `foo.spec.ts`, `foo_test.go`, `test_foo.py`, `foo_test.py`
/// → `foo.*`), looked for in the same directory, beside the `tests`/
/// `__tests__` directory (`__tests__/foo.tsx → ../foo.tsx`) and under a
/// sibling `src` (`tests/…/foo → src/…/foo`, `crates/x/tests/foo.rs →
/// crates/x/src/foo.rs`); a Rust test under `tests/` falls back to the
/// crate's `src/lib.rs` then `src/main.rs`. The caller keeps the first
/// candidate that is an indexed non-test file.
pub fn subject_candidates(path: &str) -> Vec<String> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut stems: Vec<&str> = Vec::with_capacity(4);
    for s in [
        stem.strip_suffix(".test"),
        stem.strip_suffix(".spec"),
        stem.strip_suffix("_test"),
        stem.strip_prefix("test_"),
        Some(stem),
    ]
    .into_iter()
    .flatten()
    {
        if !stems.contains(&s) {
            stems.push(s);
        }
    }
    let parts: Vec<&str> = dir.split('/').filter(|d| !d.is_empty()).collect();
    let join = |segs: &[&str]| segs.join("/");
    let mut dirs: Vec<String> = Vec::with_capacity(4);
    let mut crate_root: Option<String> = None;
    match parts.iter().rposition(|d| is_test_dir(d)) {
        Some(i) => {
            let (before, after) = (&parts[..i], &parts[i + 1..]);
            let src: Vec<&str> = before
                .iter()
                .chain(["src"].iter())
                .chain(after)
                .copied()
                .collect();
            dirs.push(join(&[before, after].concat()));
            dirs.push(join(&src));
            // One level of nesting (`tests/unit/foo`) may still mirror `src/`;
            // deeper trees are suites of their own, not the crate's API.
            if after.len() == 1 {
                dirs.push(join(before));
                dirs.push(join(&[before, &["src"]].concat()));
            }
            if after.len() <= 1 {
                crate_root = Some(join(&[before, &["src"]].concat()));
            }
        }
        None => dirs.push(dir.to_owned()),
    }
    let file = |d: &str, s: &str| {
        let dot = if ext.is_empty() { "" } else { "." };
        if d.is_empty() {
            format!("{s}{dot}{ext}")
        } else {
            format!("{d}/{s}{dot}{ext}")
        }
    };
    let mut out: Vec<String> = Vec::with_capacity(dirs.len() * stems.len() + 2);
    for d in &dirs {
        for s in &stems {
            let c = file(d, s);
            if c != path && !out.contains(&c) {
                out.push(c);
            }
        }
    }
    if ext == "rs"
        && let Some(root) = crate_root
    {
        out.push(file(&root, "lib"));
        out.push(file(&root, "main"));
    }
    out
}

/// Entry points the manifests name (60-as-built CI-RANK §entry points; 147
/// W4), root-relative and existing on disk: Cargo `[lib]`/`[[bin]]` targets
/// (implicit `src/lib.rs`, `src/main.rs`, `src/bin/*.rs` included),
/// `package.json` `main`/`bin`/`exports`, `pyproject.toml`
/// `[project.scripts]` / `[tool.poetry.scripts]` modules. A JS target under
/// a build directory (`dist/cli.js`) also names its source by stem
/// (`src/cli.ts`) — the build output is usually gitignored and never indexed;
/// a manifest that names nothing on disk falls back to the language's
/// conventions ([`JS_CONVENTIONS`], [`PY_CONVENTIONS`]). `manifests` are
/// root-relative manifest paths. Go `package main` files come from the
/// index, not from here.
pub fn entry_points(root: &Path, manifests: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in manifests {
        let dir = m.rsplit_once('/').map_or("", |(d, _)| d);
        let name = m.rsplit('/').next().unwrap_or(m);
        let abs = root.join(m);
        let before = out.len();
        let push = |out: &mut Vec<String>, rel: &str| {
            let rel = rel.trim_start_matches("./");
            let full = if dir.is_empty() {
                rel.to_owned()
            } else {
                format!("{dir}/{rel}")
            };
            if root.join(&full).is_file() {
                out.push(full);
            }
        };
        match name {
            // Plain `toml`, not `cargo_toml::Manifest::from_path`: its
            // workspace discovery and target completion cost ~4 ms per
            // manifest (0.2 s per rank on this repo). Cargo's implicit targets
            // are a directory listing.
            "Cargo.toml" => {
                let Some(v) = std::fs::read_to_string(&abs)
                    .ok()
                    .and_then(|s| s.parse::<toml::Table>().ok())
                else {
                    continue;
                };
                if !v.contains_key("package") {
                    continue;
                }
                // `[lib]` is a table, `[[bin]]` an array of tables.
                let paths = |section: &str| -> Vec<&str> {
                    match v.get(section) {
                        Some(toml::Value::Table(t)) => t
                            .get("path")
                            .and_then(toml::Value::as_str)
                            .into_iter()
                            .collect(),
                        Some(toml::Value::Array(a)) => a
                            .iter()
                            .filter_map(|t| t.get("path").and_then(toml::Value::as_str))
                            .collect(),
                        _ => Vec::new(),
                    }
                };
                push(
                    &mut out,
                    paths("lib").first().copied().unwrap_or("src/lib.rs"),
                );
                push(&mut out, "src/main.rs");
                for b in paths("bin") {
                    push(&mut out, b);
                }
                if let Ok(rd) = std::fs::read_dir(root.join(dir).join("src/bin")) {
                    let mut names: Vec<String> = rd
                        .flatten()
                        .filter_map(|e| {
                            let n = e.file_name().to_string_lossy().into_owned();
                            let file = e.file_type().is_ok_and(|t| t.is_file());
                            if file && n.ends_with(".rs") {
                                Some(format!("src/bin/{n}"))
                            } else if !file
                                && root
                                    .join(dir)
                                    .join("src/bin")
                                    .join(&n)
                                    .join("main.rs")
                                    .is_file()
                            {
                                Some(format!("src/bin/{n}/main.rs"))
                            } else {
                                None
                            }
                        })
                        .collect();
                    names.sort_unstable();
                    for n in names {
                        push(&mut out, &n);
                    }
                }
            }
            "package.json" => {
                let Some(v) = std::fs::read_to_string(&abs)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                else {
                    continue;
                };
                for key in ["main", "bin", "exports"] {
                    let mut leaves = Vec::new();
                    json_strings(&v[key], &mut leaves);
                    for s in leaves {
                        push(&mut out, s);
                        for src in source_of_build_target(s) {
                            push(&mut out, &src);
                        }
                    }
                }
                if out.len() == before {
                    for c in JS_CONVENTIONS {
                        push(&mut out, c);
                    }
                }
            }
            "pyproject.toml" => {
                let Some(v) = std::fs::read_to_string(&abs)
                    .ok()
                    .and_then(|s| s.parse::<toml::Table>().ok())
                else {
                    continue;
                };
                let scripts = [
                    v.get("project").and_then(|p| p.get("scripts")),
                    v.get("tool")
                        .and_then(|t| t.get("poetry"))
                        .and_then(|p| p.get("scripts")),
                ];
                for spec in scripts
                    .into_iter()
                    .flatten()
                    .filter_map(toml::Value::as_table)
                    .flat_map(|t| t.values())
                    .filter_map(toml::Value::as_str)
                {
                    // `pkg.mod:func` → `pkg/mod.py` | `pkg/mod/__init__.py`, also under `src/`.
                    let module = spec.split(':').next().unwrap_or(spec).replace('.', "/");
                    for cand in [
                        format!("{module}.py"),
                        format!("{module}/__init__.py"),
                        format!("src/{module}.py"),
                        format!("src/{module}/__init__.py"),
                    ] {
                        push(&mut out, &cand);
                    }
                }
                if out.len() == before {
                    for c in PY_CONVENTIONS {
                        push(&mut out, c);
                    }
                    if let Some(pkg) = v
                        .get("project")
                        .and_then(|p| p.get("name"))
                        .and_then(toml::Value::as_str)
                    {
                        let pkg = pkg.replace('-', "_");
                        push(&mut out, &format!("src/{pkg}/__main__.py"));
                        push(&mut out, &format!("{pkg}/__main__.py"));
                    }
                }
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Every string leaf of a JSON value (`exports` nests conditions and subpaths).
fn json_strings<'a>(v: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    match v {
        serde_json::Value::String(s) => out.push(s),
        serde_json::Value::Array(a) => a.iter().for_each(|x| json_strings(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| json_strings(x, out)),
        _ => {}
    }
}

/// JS/TS entry conventions tried when a `package.json` names nothing on disk.
pub const JS_CONVENTIONS: [&str; 8] = [
    "src/index.ts",
    "src/index.tsx",
    "src/main.ts",
    "src/cli.ts",
    "src/index.js",
    "index.ts",
    "index.js",
    "main.js",
];

/// Python entry conventions tried when a `pyproject.toml` names no script;
/// `src/<pkg>/__main__.py` and `<pkg>/__main__.py` follow from the project name.
pub const PY_CONVENTIONS: [&str; 3] = ["main.py", "app.py", "manage.py"];

/// Build directories whose JS targets map back to `src/` by stem.
const BUILD_DIRS: [&str; 4] = ["dist", "build", "out", "lib"];

/// `dist/cli.js` → `src/cli.ts`, `src/cli.tsx`, `src/cli.mts`, …: the source
/// candidates of a manifest target under a build directory (`.d.ts` and
/// `.js`/`.mjs`/`.cjs` outputs; nested paths keep their directories).
fn source_of_build_target(target: &str) -> Vec<String> {
    let t = target.trim_start_matches("./");
    let Some((first, rest)) = t.split_once('/') else {
        return Vec::new();
    };
    if !BUILD_DIRS.contains(&first) {
        return Vec::new();
    }
    let stem = rest
        .strip_suffix(".d.ts")
        .or_else(|| rest.strip_suffix(".js"))
        .or_else(|| rest.strip_suffix(".mjs"))
        .or_else(|| rest.strip_suffix(".cjs"));
    let Some(stem) = stem else {
        return Vec::new();
    };
    ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs"]
        .iter()
        .map(|ext| format!("src/{stem}.{ext}"))
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristics() {
        assert!(generated_file("app.min.js"));
        assert!(generated_file("api.pb.go"));
        assert!(generated_file("schema_generated.rs"));
        assert!(!generated_file("generated.rs"));
        assert!(is_test_path("crates/x/tests/it.rs"));
        assert!(is_test_path("pkg/a_test.go"));
        assert!(is_test_path("src/test_store.py"));
        assert!(is_test_path("src/store.test.ts"));
        assert!(!is_test_path("src/testing.rs"));
        assert!(!is_test_path("src/contest.py"));
    }

    #[test]
    fn subject_candidates_by_convention() {
        let first = |p: &str| subject_candidates(p).remove(0);
        assert_eq!(first("src/store.test.ts"), "src/store.ts");
        assert_eq!(first("src/store.spec.tsx"), "src/store.tsx");
        assert_eq!(first("pkg/a_test.go"), "pkg/a.go");
        assert_eq!(first("pkg/test_store.py"), "pkg/store.py");
        assert_eq!(first("pkg/store_test.py"), "pkg/store.py");
        assert_eq!(first("src/__tests__/foo.tsx"), "src/foo.tsx");
        let c = subject_candidates("crates/x/tests/rank.rs");
        assert_eq!(c[0], "crates/x/rank.rs");
        assert!(c.contains(&"crates/x/src/rank.rs".to_owned()), "{c:?}");
        assert!(c.contains(&"crates/x/src/lib.rs".to_owned()), "{c:?}");
        assert_eq!(c.last().unwrap(), "crates/x/src/main.rs");
        let c = subject_candidates("tests/unit/test_store.py");
        assert!(c.contains(&"src/unit/store.py".to_owned()), "{c:?}");
        assert!(c.contains(&"src/store.py".to_owned()), "{c:?}");
        assert!(c.contains(&"store.py".to_owned()), "{c:?}");
        assert!(!subject_candidates("tests/it.rs").contains(&"tests/it.rs".to_owned()));
        // Deep fixture trees never map onto the crate root.
        let c = subject_candidates("crates/x/tests/fixtures/rust/crates/a/src/lib.rs");
        assert!(!c.contains(&"crates/x/src/lib.rs".to_owned()), "{c:?}");
        assert!(is_test_data("crates/x/tests/fixtures/rust/a.rs"));
        assert!(!is_test_data("crates/x/tests/index.rs"));
    }

    #[test]
    fn entry_points_from_manifests() {
        let d = std::env::temp_dir().join(format!("theuth-walk-{}", uuid::Uuid::new_v4()));
        let w = |rel: &str, body: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        w("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        w(
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n[[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n",
        );
        w("crates/a/src/lib.rs", "");
        w("crates/a/src/main.rs", "");
        w("crates/a/src/tool.rs", "");
        w("crates/a/src/bin/extra.rs", "");
        w("crates/a/src/other.rs", "");
        w(
            "web/package.json",
            r#"{"main": "./dist/index.js", "bin": {"cli": "bin/cli.js"}, "exports": {".": {"import": "./src/index.ts", "types": "./missing.d.ts"}}}"#,
        );
        w("web/dist/index.js", "");
        w("web/bin/cli.js", "");
        w("web/src/index.ts", "");
        w(
            "py/pyproject.toml",
            "[project]\nname = \"p\"\n[project.scripts]\np = \"pkg.cli:main\"\n[tool.poetry.scripts]\nq = \"pkg:run\"\n",
        );
        w("py/src/pkg/cli.py", "");
        w("py/src/pkg/__init__.py", "");
        let manifests: Vec<String> = [
            "Cargo.toml",
            "crates/a/Cargo.toml",
            "web/package.json",
            "py/pyproject.toml",
        ]
        .map(str::to_owned)
        .to_vec();
        let got = entry_points(&d, &manifests);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(
            got,
            [
                "crates/a/src/bin/extra.rs",
                "crates/a/src/lib.rs",
                "crates/a/src/main.rs",
                "crates/a/src/tool.rs",
                "py/src/pkg/__init__.py",
                "py/src/pkg/cli.py",
                "web/bin/cli.js",
                "web/dist/index.js",
                "web/src/index.ts",
            ]
        );
    }

    #[test]
    fn entry_points_fall_back_to_conventions() {
        let d = std::env::temp_dir().join(format!("theuth-walk-{}", uuid::Uuid::new_v4()));
        let w = |rel: &str, body: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        // omm-shaped: `bin` points at a gitignored build output; `dist/` may or
        // may not exist on disk, the source is named either way.
        w(
            "package.json",
            r#"{"name": "oh-my-mermaid", "bin": {"omm": "dist/cli.js"}, "main": "./dist/index.js", "types": "./dist/index.d.ts"}"#,
        );
        w("src/cli.ts", "");
        w("src/index.ts", "");
        w("src/commands/init.ts", "");
        // A manifest naming nothing on disk: conventions.
        w(
            "web/package.json",
            r#"{"name": "web", "main": "lib/missing.js"}"#,
        );
        w("web/src/main.ts", "");
        w("web/src/other.ts", "");
        // No scripts: `main.py` and `src/<pkg>/__main__.py`.
        w("py/pyproject.toml", "[project]\nname = \"my-tool\"\n");
        w("py/src/my_tool/__main__.py", "");
        w("py/src/my_tool/core.py", "");
        w("dj/pyproject.toml", "[project]\nname = \"site\"\n");
        w("dj/manage.py", "");
        let manifests: Vec<String> = [
            "package.json",
            "web/package.json",
            "py/pyproject.toml",
            "dj/pyproject.toml",
        ]
        .map(str::to_owned)
        .to_vec();
        let got = entry_points(&d, &manifests);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(
            got,
            [
                "dj/manage.py",
                "py/src/my_tool/__main__.py",
                "src/cli.ts",
                "src/index.ts",
                "web/src/main.ts",
            ]
        );
        assert_eq!(
            source_of_build_target("./build/commands/x.d.ts")[0],
            "src/commands/x.ts"
        );
        assert!(source_of_build_target("bin/cli.js").is_empty());
    }
}
