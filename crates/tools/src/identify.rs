//! `file_identify`: read-only content-based file-type identification tool
//! backed by Google Magika (`filetype` crate, with `infer`/`mime_guess` fallback).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{Risk, Tool, ToolCx, ToolOutput};

/// Default maximum number of files identified per call.
pub const DEFAULT_MAX_FILES: usize = 100;
/// Hard ceiling on files identified per call.
pub const MAX_FILES_CAP: usize = 500;

/// Arguments for [`FileIdentify`].
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct FileIdentifyArgs {
    /// Files, directories, or glob patterns (`*.dat`, `src/**/*`) to identify.
    /// Relative paths resolve against the session working directory.
    pub paths: Vec<String>,
    /// Maximum number of files to identify across all inputs (default 100, cap 500).
    #[serde(default)]
    pub max_files: Option<usize>,
}

/// One entry in the structured `file_identify` response.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IdentifiedEntry {
    /// Input or expanded path.
    pub path: String,
    /// Content-based identification when the file could be read.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub identity: Option<filetype::FileIdentity>,
    /// Error message when the path could not be accessed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Identify file content types (even when extensions are missing or wrong).
pub struct FileIdentify;

#[async_trait::async_trait]
impl Tool for FileIdentify {
    const NAME: &'static str = "file_identify";
    const RISK: Risk = Risk::ReadOnly;
    type Args = FileIdentifyArgs;
    const RETURNS: &'static str = "dict";

    fn description(&self) -> String {
        "Identify the true content type of one or more files, directories, or glob patterns using content-based detection (Google Magika with magic-byte and extension fallback). Works offline with zero setup and catches missing or wrong extensions (e.g. a PDF or ZIP renamed to .txt, extensionless code or binaries, JSON named .dat). Accepts files, directories (walked recursively, respecting .gitignore), and globs (`*.dat`, `dir/**/*`), capped at `max_files` (default 100, max 500). Returns `{label, mime, group, description, is_text, score, method, extensions}` for each file.".into()
    }

    async fn call(&self, a: FileIdentifyArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        anyhow::ensure!(
            !a.paths.is_empty(),
            "`paths` must contain at least one path or pattern"
        );
        let cap = a
            .max_files
            .unwrap_or(DEFAULT_MAX_FILES)
            .clamp(1, MAX_FILES_CAP);
        let session = cx.session;
        let cwd = crate::seat::cwd(session).ok();
        let resources_root = cx.resources.root.clone();

        let (entries, truncated) = tokio::task::spawn_blocking(move || {
            identify_many(session, cwd.as_deref(), &resources_root, &a.paths, cap)
        })
        .await??;

        let mut lines = Vec::with_capacity(entries.len() + 2);
        for entry in &entries {
            match (&entry.identity, &entry.error) {
                (Some(id), _) => {
                    lines.push(format!(
                        "{}: {} ({}, {}, {}, score {:.2}, via {})",
                        entry.path,
                        id.label,
                        id.mime,
                        id.group,
                        if id.is_text { "text" } else { "binary" },
                        id.score,
                        id.method
                    ));
                }
                (_, Some(err)) => {
                    lines.push(format!("{}: error: {err}", entry.path));
                }
                (None, None) => {}
            }
        }
        if truncated {
            lines.push(format!(
                "[file_identify: capped at {cap} files; narrow `paths` or raise `max_files` up to {MAX_FILES_CAP}]"
            ));
        }

        let mut out = ToolOutput::ok(lines.join("\n"));
        out.structured = Some(json!({
            "files": entries,
            "count": entries.len(),
            "truncated": truncated,
        }));
        Ok(out)
    }
}

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// Split a glob string into `(base_dir, relative_pattern)`.
fn split_glob(raw: &str, cwd: Option<&Path>) -> (PathBuf, String) {
    let normalized = raw.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let first_meta = parts
        .iter()
        .position(|p| has_glob_meta(p))
        .unwrap_or(parts.len());

    let prefix_str = parts[..first_meta].join("/");
    let pattern = parts[first_meta..].join("/");
    let root = if prefix_str.is_empty() {
        if normalized.starts_with('/') {
            PathBuf::from("/")
        } else {
            cwd.map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        }
    } else if normalized.starts_with('/') {
        PathBuf::from(format!("/{prefix_str}"))
    } else if let Some(base) = cwd {
        base.join(&prefix_str)
    } else {
        PathBuf::from(&prefix_str)
    };
    (root, pattern)
}

fn identify_many(
    session: runtime::SessionId,
    cwd: Option<&Path>,
    resources_root: &Path,
    inputs: &[String],
    cap: usize,
) -> anyhow::Result<(Vec<IdentifiedEntry>, bool)> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    let mut errors: Vec<IdentifiedEntry> = Vec::new();
    let mut truncated = false;

    for raw in inputs {
        if targets.len() + errors.len() >= cap {
            truncated = true;
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }

        if has_glob_meta(trimmed) {
            let (root, pattern) = split_glob(trimmed, cwd);
            if !root.exists() {
                errors.push(IdentifiedEntry {
                    path: trimmed.to_owned(),
                    identity: None,
                    error: Some(format!("base directory does not exist: {}", root.display())),
                });
                continue;
            }
            let matcher = match globset::GlobBuilder::new(&pattern)
                .literal_separator(true)
                .build()
            {
                Ok(g) => g.compile_matcher(),
                Err(e) => {
                    errors.push(IdentifiedEntry {
                        path: trimmed.to_owned(),
                        identity: None,
                        error: Some(format!("invalid glob pattern: {e}")),
                    });
                    continue;
                }
            };
            let by_name = !pattern.contains('/');
            let include_hidden = pattern.starts_with('.') || pattern.contains("/.");
            let mut matched = Vec::new();
            let walk = ignore::WalkBuilder::new(&root)
                .hidden(!include_hidden)
                .follow_links(false)
                .sort_by_file_path(|a, b| a.cmp(b))
                .build();
            for entry in walk.flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let p = entry.into_path();
                if !crate::guard_gate::path_allowed_for_session(session, &p) {
                    continue;
                }
                if crate::seat::refuse_cell_record(resources_root, &p).is_err() {
                    continue;
                }
                let ok = if by_name {
                    p.file_name().is_some_and(|n| matcher.is_match(n))
                } else {
                    p.strip_prefix(&root)
                        .ok()
                        .is_some_and(|rel| matcher.is_match(rel))
                };
                if ok {
                    matched.push(p);
                }
            }
            for p in matched {
                if targets.len() + errors.len() >= cap {
                    truncated = true;
                    break;
                }
                if seen.insert(p.clone()) {
                    let display = display_path(&p, cwd);
                    targets.push((display, p));
                }
            }
            continue;
        }

        let resolved = crate::seat::resolve(session, Path::new(trimmed));
        if !crate::guard_gate::path_allowed_for_session(session, &resolved) {
            errors.push(IdentifiedEntry {
                path: trimmed.to_owned(),
                identity: None,
                error: Some("access denied by session environment".to_owned()),
            });
            continue;
        }
        if let Err(e) = crate::seat::refuse_cell_record(resources_root, &resolved) {
            errors.push(IdentifiedEntry {
                path: trimmed.to_owned(),
                identity: None,
                error: Some(e.to_string()),
            });
            continue;
        }

        if resolved.is_dir() {
            let walk = ignore::WalkBuilder::new(&resolved)
                .hidden(true)
                .follow_links(false)
                .sort_by_file_path(|a, b| a.cmp(b))
                .build();
            for entry in walk.flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let p = entry.into_path();
                if !crate::guard_gate::path_allowed_for_session(session, &p) {
                    continue;
                }
                if crate::seat::refuse_cell_record(resources_root, &p).is_err() {
                    continue;
                }
                if targets.len() + errors.len() >= cap {
                    truncated = true;
                    break;
                }
                if seen.insert(p.clone()) {
                    let display = display_path(&p, cwd);
                    targets.push((display, p));
                }
            }
        } else if seen.insert(resolved.clone()) {
            targets.push((trimmed.to_owned(), resolved));
        }
    }

    let mut results = Vec::with_capacity(targets.len() + errors.len());
    for (display, path) in targets {
        match filetype::identify_path(&path) {
            Ok(id) => results.push(IdentifiedEntry {
                path: display,
                identity: Some(id),
                error: None,
            }),
            Err(e) => results.push(IdentifiedEntry {
                path: display,
                identity: None,
                error: Some(e.to_string()),
            }),
        }
    }
    results.extend(errors);
    Ok((results, truncated))
}

fn display_path(path: &Path, cwd: Option<&Path>) -> String {
    if let Some(base) = cwd
        && let Ok(rel) = path.strip_prefix(base)
    {
        return rel.display().to_string();
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::{ErasedTool, SessionResources};
    use runtime::SessionId;

    fn cx(dir: &Path) -> ToolCx {
        ToolCx {
            session: SessionId::new(),
            call_id: "id-1".into(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    fn make_zip_bytes() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("hello.txt", opts).unwrap();
            zw.write_all(b"hello archive\n").unwrap();
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    #[tokio::test]
    async fn file_identify_handles_files_globs_directories_and_caps() {
        let dir = crate::test_dir("file-identify");
        let root = dir.path();
        std::fs::write(
            root.join("report.txt"),
            b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n%%EOF\n",
        )
        .unwrap();
        std::fs::write(root.join("bundle.txt"), make_zip_bytes()).unwrap();
        std::fs::write(
            root.join("rust_noext"),
            b"use std::collections::HashMap;\n\npub fn greet(name: &str) -> String {\n    let mut m: HashMap<&str, usize> = HashMap::new();\n    m.insert(name, name.len());\n    format!(\"hello {name}\")\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("payload.dat"),
            b"{\n  \"service\": \"theuth\",\n  \"version\": 2,\n  \"enabled\": true,\n  \"tags\": [\"a\", \"b\", \"c\"]\n}\n",
        )
        .unwrap();

        let sub = root.join("nested");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(
            sub.join("script_noext"),
            b"#!/usr/bin/env bash\nset -euo pipefail\necho \"deploying $1\"\n",
        )
        .unwrap();
        std::fs::write(
            sub.join("data.csv"),
            b"id,name,score\n1,alice,98.5\n2,bob,91.0\n3,carol,95.2\n",
        )
        .unwrap();

        // 1. Direct wrong-extension + extensionless files
        let out = ErasedTool::call(
            &FileIdentify,
            json!({
                "paths": [
                    root.join("report.txt"),
                    root.join("bundle.txt"),
                    root.join("rust_noext"),
                    root.join("payload.dat"),
                ]
            }),
            cx(root),
        )
        .await
        .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let v = out.structured.unwrap();
        let files = v["files"].as_array().unwrap();
        assert_eq!(files.len(), 4);
        assert_eq!(files[0]["label"], "pdf");
        assert_eq!(files[0]["mime"], "application/pdf");
        assert_eq!(files[1]["label"], "zip");
        assert_eq!(files[1]["mime"], "application/zip");
        assert_eq!(files[2]["label"], "rust");
        assert_eq!(files[2]["is_text"], true);
        assert_eq!(files[3]["label"], "json");
        assert_eq!(files[3]["is_text"], true);

        // 2. Glob pattern
        let glob_out = ErasedTool::call(
            &FileIdentify,
            json!({ "paths": [format!("{}/*.dat", root.display())] }),
            cx(root),
        )
        .await
        .unwrap();
        assert!(!glob_out.is_error, "{}", glob_out.content);
        let gv = glob_out.structured.unwrap();
        assert_eq!(gv["count"], 1);
        assert_eq!(gv["files"][0]["label"], "json");

        // 3. Directory walk with max_files cap
        let dir_out = ErasedTool::call(
            &FileIdentify,
            json!({ "paths": [root], "max_files": 3 }),
            cx(root),
        )
        .await
        .unwrap();
        assert!(!dir_out.is_error, "{}", dir_out.content);
        let dv = dir_out.structured.unwrap();
        assert_eq!(dv["count"], 3);
        assert_eq!(dv["truncated"], true);

        // 4. Missing file reports per-entry error without aborting valid entries
        let missing_out = ErasedTool::call(
            &FileIdentify,
            json!({ "paths": [root.join("report.txt"), root.join("does_not_exist.bin")] }),
            cx(root),
        )
        .await
        .unwrap();
        assert!(!missing_out.is_error, "{}", missing_out.content);
        let mv = missing_out.structured.unwrap();
        assert_eq!(mv["files"][0]["label"], "pdf");
        assert!(mv["files"][1]["error"].is_string());
    }
}
