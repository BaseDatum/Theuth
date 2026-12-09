//! Guard against deploy Dockerfiles that narrow the Cargo workspace missing
//! a transitive workspace path dependency.
//!
//! Several `deploy/*/Dockerfile` images copy only a subset of `crates/*` and
//! rewrite `members = ["crates/*"]` in the root `Cargo.toml` via `sed` (and
//! strip `[patch.crates-io]`). When a built crate gains a new workspace path
//! dependency that is not added to both the `COPY` lines and the `sed`
//! `members` list, the Docker image build fails.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// One audited Dockerfile that narrows the Cargo workspace to build a subset of
/// workspace crates. Adding a new narrowed image is one entry here.
struct AuditedImage {
    /// Path to the Dockerfile relative to the workspace root.
    dockerfile: &'static str,
    /// Workspace crate names (directory/package names under `crates/`) built by
    /// this Dockerfile.
    crates: &'static [&'static str],
}

/// Every `deploy/` Dockerfile that builds workspace crate(s) by copying a
/// subset of `crates/` and narrowing `Cargo.toml`'s `members` list.
///
/// Dockerfiles that copy the whole repository (e.g. `deploy/update/Dockerfile`)
/// or build no workspace crate (e.g. `deploy/relay/Dockerfile.iroh-relay`,
/// `deploy/computer/Dockerfile*`, `deploy/vm/Dockerfile*`,
/// `deploy/do/host/caddy/Dockerfile`) are intentionally excluded.
const AUDITED_IMAGES: &[AuditedImage] = &[
    AuditedImage {
        dockerfile: "deploy/relay/Dockerfile",
        crates: &["relay"],
    },
    AuditedImage {
        dockerfile: "deploy/share-edge/Dockerfile",
        crates: &["share-edge"],
    },
];

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/relay must sit two levels below the workspace root")
        .to_path_buf()
}

/// Normalize a relative path using forward slashes, collapsing `.` and `..`.
fn normalize_rel_path(path: &Path) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                parts.push(
                    seg.to_str()
                        .ok_or_else(|| format!("non-UTF-8 path segment in {}", path.display()))?
                        .to_owned(),
                );
            }
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(format!("path escapes workspace root: {}", path.display()));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unexpected absolute path: {}", path.display()));
            }
        }
    }
    Ok(parts.join("/"))
}

/// Parse `[workspace.dependencies]` from the root `Cargo.toml` and return a map
/// from dependency key -> normalized workspace-relative path for every entry
/// that specifies `path = "..."`.
fn parse_workspace_path_deps(root_toml_str: &str) -> Result<BTreeMap<String, String>, String> {
    let doc: toml::Table = root_toml_str
        .parse()
        .map_err(|e| format!("failed to parse root Cargo.toml: {e}"))?;
    let mut out = BTreeMap::new();
    let Some(ws_deps) = doc
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(out);
    };

    for (key, val) in ws_deps {
        if let Some(path_str) = val
            .as_table()
            .and_then(|t| t.get("path"))
            .and_then(toml::Value::as_str)
        {
            let norm = normalize_rel_path(Path::new(path_str))?;
            out.insert(key.clone(), norm);
        }
    }
    Ok(out)
}

/// Collect direct workspace path dependencies from one crate's `Cargo.toml`
/// text, given that crate's workspace-relative directory (e.g. `crates/relay`).
///
/// Includes:
/// - `[dependencies]`
/// - `[build-dependencies]`
/// - `[target.<cfg>.dependencies]`
/// - `[target.<cfg>.build-dependencies]`
///
/// Excludes `[dev-dependencies]` and `[target.<cfg>.dev-dependencies]`.
fn parse_crate_direct_path_deps(
    crate_rel_dir: &str,
    crate_toml_str: &str,
    workspace_path_deps: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let doc: toml::Table = crate_toml_str
        .parse()
        .map_err(|e| format!("failed to parse {crate_rel_dir}/Cargo.toml: {e}"))?;

    let mut dep_tables: Vec<&toml::Table> = Vec::new();
    if let Some(t) = doc.get("dependencies").and_then(toml::Value::as_table) {
        dep_tables.push(t);
    }
    if let Some(t) = doc
        .get("build-dependencies")
        .and_then(toml::Value::as_table)
    {
        dep_tables.push(t);
    }
    if let Some(targets) = doc.get("target").and_then(toml::Value::as_table) {
        for target_val in targets.values() {
            if let Some(target_tbl) = target_val.as_table() {
                if let Some(t) = target_tbl
                    .get("dependencies")
                    .and_then(toml::Value::as_table)
                {
                    dep_tables.push(t);
                }
                if let Some(t) = target_tbl
                    .get("build-dependencies")
                    .and_then(toml::Value::as_table)
                {
                    dep_tables.push(t);
                }
            }
        }
    }

    let mut deps = Vec::new();
    for table in dep_tables {
        for (dep_key, val) in table {
            let Some(dep_tbl) = val.as_table() else {
                continue;
            };
            let resolved = if let Some(path_str) = dep_tbl.get("path").and_then(toml::Value::as_str)
            {
                let joined = Path::new(crate_rel_dir).join(path_str);
                Some(normalize_rel_path(&joined)?)
            } else if dep_tbl
                .get("workspace")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false)
            {
                let lookup_key = workspace_path_deps
                    .contains_key(dep_key)
                    .then_some(dep_key.as_str())
                    .or_else(|| dep_tbl.get("package").and_then(toml::Value::as_str));
                lookup_key.and_then(|k| workspace_path_deps.get(k).cloned())
            } else {
                None
            };

            if let Some(rel_path) = resolved {
                deps.push((dep_key.clone(), rel_path));
            }
        }
    }

    Ok(deps)
}

/// Build a map from Cargo package name -> workspace-relative directory
/// (`crates/<dir>`) for every crate under `crates/*`.
fn index_workspace_crates(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let crates_dir = root.join("crates");
    let entries = fs::read_dir(&crates_dir)
        .map_err(|e| format!("failed to read {}: {e}", crates_dir.display()))?;
    let mut map = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read crates/ entry: {e}"))?;
        let manifest = entry.path().join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let dir_name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("non-UTF-8 crate dir: {}", entry.path().display()))?;
        let rel_dir = format!("crates/{dir_name}");
        let raw = fs::read_to_string(&manifest)
            .map_err(|e| format!("failed to read {}: {e}", manifest.display()))?;
        let doc: toml::Table = raw
            .parse()
            .map_err(|e| format!("failed to parse {}: {e}", manifest.display()))?;
        let pkg_name = doc
            .get("package")
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{}: missing [package].name", manifest.display()))?;
        map.insert(pkg_name.to_owned(), rel_dir);
    }
    Ok(map)
}

/// Compute the transitive closure of workspace path dependencies for `roots`
/// (each root is a crate package name), returning a map from required
/// workspace-relative crate directory (e.g. `"crates/pqsig"`) to the shortest
/// dependency chain explaining why it is needed (e.g. `["relay", "pqsig"]`).
fn transitive_workspace_path_deps(
    root: &Path,
    workspace_path_deps: &BTreeMap<String, String>,
    pkg_to_dir: &BTreeMap<String, String>,
    built_crates: &[&str],
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut required: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut queue: VecDeque<(String, Vec<String>)> = VecDeque::new();

    for &crate_name in built_crates {
        let rel_dir = pkg_to_dir
            .get(crate_name)
            .cloned()
            .ok_or_else(|| format!("unknown workspace crate `{crate_name}`"))?;
        if required
            .insert(rel_dir.clone(), vec![crate_name.to_owned()])
            .is_none()
        {
            queue.push_back((rel_dir, vec![crate_name.to_owned()]));
        }
    }

    while let Some((rel_dir, chain)) = queue.pop_front() {
        let manifest_path = root.join(&rel_dir).join("Cargo.toml");
        let manifest_str = fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let direct = parse_crate_direct_path_deps(&rel_dir, &manifest_str, workspace_path_deps)?;
        for (dep_key, dep_dir) in direct {
            if !required.contains_key(&dep_dir) {
                let mut next_chain = chain.clone();
                let label = dep_dir
                    .strip_prefix("crates/")
                    .unwrap_or(&dep_key)
                    .to_owned();
                next_chain.push(label);
                required.insert(dep_dir.clone(), next_chain.clone());
                queue.push_back((dep_dir, next_chain));
            }
        }
    }

    Ok(required)
}

/// Join backslash-continued logical Dockerfile lines while dropping comment
/// lines (`# ...`).
fn dockerfile_logical_lines(contents: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw_line in contents.lines() {
        let trimmed = raw_line.trim();
        if current.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        // Comments inside a line-continued RUN block are skipped by Docker.
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(before_slash) = trimmed.strip_suffix('\\') {
            current.push_str(before_slash.trim_end());
            current.push(' ');
        } else {
            current.push_str(trimmed);
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Parse `COPY crates/<x> ./crates/<x>` lines from a Dockerfile, returning the
/// set of copied crate paths (`crates/<x>`).
fn parse_copied_crates(contents: &str) -> BTreeSet<String> {
    let mut copied = BTreeSet::new();
    for line in dockerfile_logical_lines(contents) {
        let mut tokens = line.split_whitespace();
        let Some(instr) = tokens.next() else {
            continue;
        };
        if !instr.eq_ignore_ascii_case("COPY") {
            continue;
        }
        let mut is_from_stage = false;
        let mut args = Vec::new();
        for tok in tokens {
            if tok.starts_with("--") {
                if tok.starts_with("--from=") {
                    is_from_stage = true;
                }
            } else {
                args.push(tok);
            }
        }
        if is_from_stage || args.len() != 2 {
            continue;
        }
        let src = args[0].trim_end_matches('/');
        let dst = args[1]
            .strip_prefix("./")
            .unwrap_or(args[1])
            .strip_prefix("/src/")
            .unwrap_or_else(|| args[1].strip_prefix("./").unwrap_or(args[1]))
            .trim_end_matches('/');
        if let Some(crate_dir) = src.strip_prefix("crates/")
            && !crate_dir.is_empty()
            && !crate_dir.contains('/')
            && dst == src
        {
            copied.insert(src.to_owned());
        }
    }
    copied
}

/// Parse the narrowed `members = [...]` list written into `Cargo.toml` by a
/// `sed` command in the Dockerfile.
fn parse_sed_members(dockerfile: &str, contents: &str) -> Result<BTreeSet<String>, String> {
    let mut found_lists: Vec<BTreeSet<String>> = Vec::new();

    for line in dockerfile_logical_lines(contents) {
        if !line.contains("sed") || !line.contains("Cargo.toml") {
            continue;
        }
        // Search for unescaped `members = [` (as opposed to the regex match
        // pattern `members = \["crates/\*"\]`, where `[` is escaped).
        let bytes = line.as_bytes();
        let mut search_from = 0;
        while let Some(rel_idx) = line[search_from..].find("members") {
            let idx = search_from + rel_idx;
            search_from = idx + "members".len();

            // Skip optional spaces, '=', optional spaces.
            let mut pos = search_from;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() || bytes[pos] != b'=' {
                continue;
            }
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            // Skip regex-escaped `\[` (the sed pattern side).
            if pos >= bytes.len() || bytes[pos] != b'[' {
                continue;
            }
            let Some(close_rel) = line[pos..].find(']') else {
                return Err(format!(
                    "{dockerfile}: unterminated `members = [...]` in sed command"
                ));
            };
            let array_literal = &line[pos..=pos + close_rel];
            // Ignore a pattern side that somehow omitted the backslash (still
            // contains the wildcard `crates/*`).
            if array_literal.contains('*') {
                continue;
            }
            let snippet = format!("members = {array_literal}");
            let parsed: toml::Table = snippet.parse().map_err(|e| {
                format!("{dockerfile}: invalid TOML in sed replacement `{snippet}`: {e}")
            })?;
            let arr = parsed
                .get("members")
                .and_then(toml::Value::as_array)
                .ok_or_else(|| format!("{dockerfile}: sed `members` is not an array"))?;
            let mut members = BTreeSet::new();
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    format!("{dockerfile}: non-string entry in sed `members` array")
                })?;
                members.insert(s.trim_end_matches('/').to_owned());
            }
            found_lists.push(members);
        }
    }

    match found_lists.len() {
        0 => Err(format!(
            "{dockerfile}: no `sed` command narrowing `members = [...]` in Cargo.toml found"
        )),
        1 => Ok(found_lists.pop().unwrap()),
        n => Err(format!(
            "{dockerfile}: expected 1 `sed` `members = [...]` rewrite, found {n}"
        )),
    }
}

/// Extract `-p <pkg>` / `--package <pkg>` arguments from `cargo build` and
/// `cargo zigbuild` invocations in a Dockerfile so the `AUDITED_IMAGES` table
/// cannot drift from the crates the Dockerfile actually builds.
fn parse_cargo_build_packages(contents: &str) -> BTreeSet<String> {
    let mut pkgs = BTreeSet::new();
    for line in dockerfile_logical_lines(contents) {
        // Split chained shell commands (`&&`, `;`, `||`).
        for segment in line.split("&&").flat_map(|s| s.split(';')) {
            let tokens: Vec<&str> = segment.split_whitespace().collect();
            let Some(cargo_idx) = tokens.iter().position(|&t| t == "cargo") else {
                continue;
            };
            let subcmd = tokens.get(cargo_idx + 1).copied().unwrap_or("");
            if subcmd != "build" && subcmd != "zigbuild" {
                continue;
            }
            let mut i = cargo_idx + 2;
            while i < tokens.len() {
                match tokens[i] {
                    "-p" | "--package" => {
                        if let Some(pkg) = tokens.get(i + 1) {
                            pkgs.insert((*pkg).to_owned());
                        }
                        i += 2;
                    }
                    tok if tok.starts_with("--package=") => {
                        if let Some(pkg) = tok.strip_prefix("--package=") {
                            pkgs.insert(pkg.to_owned());
                        }
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
        }
    }
    pkgs
}

fn collect_deploy_dockerfiles(dir: &Path, root: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_deploy_dockerfiles(&path, root, out);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with("Dockerfile")
            && !name.ends_with(".dockerignore")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[test]
fn deploy_dockerfiles_copy_and_list_all_transitive_workspace_deps() {
    let root = workspace_root();
    let root_toml =
        fs::read_to_string(root.join("Cargo.toml")).expect("failed to read workspace Cargo.toml");
    let workspace_path_deps =
        parse_workspace_path_deps(&root_toml).expect("failed to parse [workspace.dependencies]");
    let pkg_to_dir =
        index_workspace_crates(&root).expect("failed to index workspace crates under crates/");

    let mut failures: Vec<String> = Vec::new();

    for image in AUDITED_IMAGES {
        let df_path = root.join(image.dockerfile);
        let contents = fs::read_to_string(&df_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", image.dockerfile));

        // Guard against the Dockerfile building a crate not listed in AUDITED_IMAGES.
        let built_in_df = parse_cargo_build_packages(&contents);
        let declared: BTreeSet<String> = image.crates.iter().map(|s| (*s).to_owned()).collect();
        if built_in_df != declared {
            failures.push(format!(
                "  {} (table crates: [{}], Dockerfile cargo build -p: [{}]):\n    \
                 AUDITED_IMAGES entry does not match crates built by the Dockerfile",
                image.dockerfile,
                image.crates.join(", "),
                built_in_df.into_iter().collect::<Vec<_>>().join(", "),
            ));
        }

        let required =
            transitive_workspace_path_deps(&root, &workspace_path_deps, &pkg_to_dir, image.crates)
                .unwrap_or_else(|e| panic!("{}: {e}", image.dockerfile));

        let copied = parse_copied_crates(&contents);
        let members =
            parse_sed_members(image.dockerfile, &contents).unwrap_or_else(|e| panic!("{e}"));

        let mut image_issues = Vec::new();
        for (req_dir, chain) in &required {
            let reason = if chain.len() == 1 {
                format!("built crate {}", chain[0])
            } else {
                format!("required by {}", chain.join(" -> "))
            };
            if !copied.contains(req_dir) {
                image_issues.push(format!("    missing from COPY: {req_dir} ({reason})"));
            }
            if !members.contains(req_dir) {
                image_issues.push(format!(
                    "    missing from sed members: {req_dir} ({reason})"
                ));
            }
        }

        if !image_issues.is_empty() {
            failures.push(format!(
                "  {} (crates: {}):\n{}",
                image.dockerfile,
                image.crates.join(", "),
                image_issues.join("\n"),
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "Dockerfile workspace path dependency audit failed:\n{}",
        failures.join("\n"),
    );
}

#[test]
fn every_narrowed_deploy_dockerfile_is_in_audited_table() {
    let root = workspace_root();
    let mut dockerfiles = Vec::new();
    collect_deploy_dockerfiles(&root.join("deploy"), &root, &mut dockerfiles);
    dockerfiles.sort();

    let audited: BTreeSet<&str> = AUDITED_IMAGES.iter().map(|i| i.dockerfile).collect();
    let mut unaudited = Vec::new();

    for rel in dockerfiles {
        let contents = fs::read_to_string(root.join(&rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let built_pkgs = parse_cargo_build_packages(&contents);
        let copies_whole_repo = dockerfile_logical_lines(&contents).iter().any(|line| {
            let mut toks = line.split_whitespace();
            matches!(toks.next(), Some(cmd) if cmd.eq_ignore_ascii_case("COPY"))
                && toks.next() == Some(".")
        });
        if !built_pkgs.is_empty() && !copies_whole_repo && !audited.contains(rel.as_str()) {
            unaudited.push(format!(
                "  {rel} (builds: {})",
                built_pkgs.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
    }

    assert!(
        unaudited.is_empty(),
        "Found deploy Dockerfile(s) that build workspace crates without copying the whole repo, \
         missing from AUDITED_IMAGES in crates/relay/tests/dockerfile_copies.rs:\n{}",
        unaudited.join("\n"),
    );
}

#[test]
fn parser_handles_direct_workspace_build_and_target_deps_but_not_dev_deps() {
    let root_toml = r#"
[workspace]
members = ["crates/*"]

[workspace.dependencies]
ws-normal = { path = "crates/ws-normal" }
ws-build = { path = "crates/ws-build" }
ws-target = { path = "crates/ws-target" }
ws-target-build = { path = "crates/ws-target-build" }
ws-dev = { path = "crates/ws-dev" }
external = "1.0"
"#;
    let ws_deps = parse_workspace_path_deps(root_toml).unwrap();

    let crate_toml = r#"
[package]
name = "sample"
version = "0.1.0"

[dependencies]
ws-normal = { workspace = true }
direct-normal = { path = "../direct-normal" }
external = { workspace = true }

[build-dependencies]
ws-build = { workspace = true }
direct-build = { path = "../direct-build" }

[dev-dependencies]
ws-dev = { workspace = true }
direct-dev = { path = "../direct-dev" }

[target.'cfg(unix)'.dependencies]
ws-target = { workspace = true }

[target.'cfg(target_os = "linux")'.build-dependencies]
ws-target-build = { workspace = true }

[target.'cfg(unix)'.dev-dependencies]
direct-target-dev = { path = "../direct-target-dev" }
"#;

    let direct = parse_crate_direct_path_deps("crates/sample", crate_toml, &ws_deps).unwrap();
    let paths: BTreeSet<String> = direct.into_iter().map(|(_, p)| p).collect();
    let expected: BTreeSet<String> = [
        "crates/ws-normal",
        "crates/direct-normal",
        "crates/ws-build",
        "crates/direct-build",
        "crates/ws-target",
        "crates/ws-target-build",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    assert_eq!(paths, expected);
}
