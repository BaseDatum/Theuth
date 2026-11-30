//! Embedded per-harness ACP plugins (`assets/harness-plugins/**`):
//! extraction to `<data_dir>/harness-plugins/<name>/` (content-hash gated,
//! preserving executable bits on `bin/*`) and per-harness activation helpers
//! for Claude Code, Codex, omp, and Antigravity.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/harness_plugins.rs"));

/// Subdirectory under `<data_dir>` holding extracted harness plugins.
pub const DIR: &str = "harness-plugins";
/// Placeholder substituted with `<data_dir>/harness-plugins` in config templates.
pub const PLUGIN_DIR_VAR: &str = "${THEUTH_PLUGIN_DIR}";

/// Root extraction directory: `<data_dir>/harness-plugins`.
#[must_use]
pub fn plugin_root(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// Extract embedded files for `name` (e.g. `"claude-code"`, `"codex"`, `"omp"`,
/// `"antigravity"`) into `<data_dir>/harness-plugins/<name>/` when the content
/// hash differs or the directory is missing. Returns the extracted directory.
pub fn extract_plugin(data_dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let prefix = format!("{name}/");
    let files: Vec<(&str, &[u8])> = HARNESS_PLUGIN_FILES
        .iter()
        .filter_map(|(rel, bytes)| rel.strip_prefix(&prefix).map(|inner| (inner, *bytes)))
        .collect();
    extract_files(&plugin_root(data_dir), name, &files)
}

/// Compute a deterministic SHA-256 hex digest over sorted `(rel_path, bytes)` entries.
#[must_use]
pub fn content_hash(files: &[(&str, &[u8])]) -> String {
    let mut sorted: Vec<(&str, &[u8])> = files.to_vec();
    sorted.sort_by_key(|(rel, _)| *rel);
    let mut h = Sha256::new();
    for (rel, bytes) in sorted {
        h.update((rel.len() as u64).to_le_bytes());
        h.update(rel.as_bytes());
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    hex::encode(h.finalize())
}

/// Extract `files` (paths relative to `<plugin_root>/<name>/`) when the hash
/// stamp `<plugin_root>/.<name>.sha256` differs or the destination directory is
/// missing. Sets executable mode (`0o755` on Unix) for files under any `bin/`
/// path segment and removes stale files no longer present in `files`.
pub fn extract_files(
    plugin_root: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> anyhow::Result<PathBuf> {
    let dest = plugin_root.join(name);
    let stamp = plugin_root.join(format!(".{name}.sha256"));
    let want = content_hash(files);
    if dest.is_dir()
        && std::fs::read_to_string(&stamp)
            .ok()
            .is_some_and(|have| have.trim() == want)
    {
        return Ok(dest);
    }
    std::fs::create_dir_all(&dest)
        .with_context(|| format!("create plugin dir {}", dest.display()))?;

    let mut keep = BTreeSet::new();
    for (rel, bytes) in files {
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        write_file_maybe_exec(&target, bytes, is_bin_path(rel))?;
        keep.insert((*rel).to_owned());
    }
    prune_stale(&dest, &dest, &keep)?;
    platform::files::write_atomic(&stamp, want.as_bytes())
        .with_context(|| format!("write hash stamp {}", stamp.display()))?;
    Ok(dest)
}

fn is_bin_path(rel: &str) -> bool {
    rel.split('/').any(|seg| seg == "bin")
}

fn write_file_maybe_exec(target: &Path, bytes: &[u8], exec: bool) -> anyhow::Result<()> {
    platform::files::write_atomic(target, bytes)
        .with_context(|| format!("write {}", target.display()))?;
    #[cfg(unix)]
    if exec {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("chmod +x {}", target.display()))?;
    }
    #[cfg(not(unix))]
    let _ = exec;
    Ok(())
}

fn prune_stale(root: &Path, dir: &Path, keep: &BTreeSet<String>) -> anyhow::Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            prune_stale(root, &path, keep)?;
            if std::fs::read_dir(&path)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false)
            {
                let _ = std::fs::remove_dir(&path);
            }
        } else if ft.is_file() {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if !keep.contains(&rel_str) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

/// Recursively substitute `${THEUTH_PLUGIN_DIR}` with `plugin_dir` in every
/// JSON string value and object key.
pub fn substitute_plugin_dir(value: &mut Value, plugin_dir: &str) {
    match value {
        Value::String(s) => {
            if s.contains(PLUGIN_DIR_VAR) {
                *s = s.replace(PLUGIN_DIR_VAR, plugin_dir);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                substitute_plugin_dir(item, plugin_dir);
            }
        }
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (k, mut v) in old {
                let k = if k.contains(PLUGIN_DIR_VAR) {
                    k.replace(PLUGIN_DIR_VAR, plugin_dir)
                } else {
                    k
                };
                substitute_plugin_dir(&mut v, plugin_dir);
                map.insert(k, v);
            }
        }
        _ => {}
    }
}

/// Deep-merge `overlay` (explicit user config) onto `base` (plugin default):
/// - Objects merge recursively.
/// - Arrays concatenate unique entries (user entries first, then any plugin entries not already present).
/// - Scalars / mismatched types: `overlay` wins so explicit user config overrides defaults.
#[must_use]
pub fn deep_merge_json(base: Value, overlay: Value) -> Value {
    match (base, overlay) {
        (Value::Object(mut base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                let merged = match base_map.remove(&k) {
                    Some(existing) => deep_merge_json(existing, v),
                    None => v,
                };
                base_map.insert(k, merged);
            }
            Value::Object(base_map)
        }
        (Value::Array(base_arr), Value::Array(mut overlay_arr)) => {
            for item in base_arr {
                if !overlay_arr.contains(&item) {
                    overlay_arr.push(item);
                }
            }
            Value::Array(overlay_arr)
        }
        (_, overlay) => overlay,
    }
}

/// Build the `CODEX_CONFIG` JSON env value from `<plugin_root>/codex/codex-config.json`
/// with `${THEUTH_PLUGIN_DIR}` substituted by `plugin_root`, deep-merged with any
/// existing `CODEX_CONFIG` JSON from `entry.env`.
pub fn build_codex_config(
    plugin_root: &Path,
    existing_env: Option<&str>,
) -> anyhow::Result<String> {
    let config_path = plugin_root.join("codex").join("codex-config.json");
    let raw = std::fs::read_to_string(&config_path)
        .with_context(|| format!("read {}", config_path.display()))?;
    let mut plugin_val: Value =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", config_path.display()))?;
    let dir_str = plugin_root.to_string_lossy().into_owned();
    substitute_plugin_dir(&mut plugin_val, &dir_str);

    let merged = match existing_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(user_raw) => match serde_json::from_str::<Value>(user_raw) {
            Ok(user_val) => deep_merge_json(plugin_val, user_val),
            Err(e) => {
                tracing::warn!(
                    "CODEX_CONFIG in agents.yaml is not valid JSON ({e}); leaving untouched"
                );
                return Ok(user_raw.to_owned());
            }
        },
        None => plugin_val,
    };
    serde_json::to_string(&merged).context("serialize CODEX_CONFIG")
}

/// Append `-e <ext_path>` to `omp acp` args if not already present.
pub fn append_omp_args(args: &mut Vec<String>, ext_path: &Path) {
    let target = ext_path.to_string_lossy().into_owned();
    let already = args.windows(2).any(|w| {
        matches!(w[0].as_str(), "-e" | "--extension" | "--trusted-extension") && w[1] == target
    });
    if !already {
        args.push("-e".to_owned());
        args.push(target);
    }
}

/// Install the extracted Antigravity plugin into `<home>/.gemini/config/plugins/theuth/`
/// (excluding `hooks.json`) and idempotently merge `<plugin_root>/antigravity/hooks.json`
/// into `<home>/.gemini/config/hooks.json` (backing up once to `hooks.json.bak-theuth`).
pub fn install_antigravity_plugin(plugin_root: &Path, home: &Path) -> anyhow::Result<()> {
    let src_dir = plugin_root.join("antigravity");
    if !src_dir.is_dir() {
        bail!(
            "missing extracted antigravity plugin at {}",
            src_dir.display()
        );
    }
    let gemini_config = home.join(".gemini").join("config");
    let dest_plugin = gemini_config.join("plugins").join("theuth");
    copy_dir_excluding_hooks(&src_dir, &dest_plugin)?;

    let src_hooks = src_dir.join("hooks.json");
    if src_hooks.is_file() {
        let dest_hooks = gemini_config.join("hooks.json");
        let backup = gemini_config.join("hooks.json.bak-theuth");
        merge_antigravity_hooks(&src_hooks, &dest_hooks, &backup, plugin_root)?;
    }
    Ok(())
}

fn copy_dir_excluding_hooks(src_root: &Path, dest_root: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dest_root)
        .with_context(|| format!("create {}", dest_root.display()))?;
    let mut keep = BTreeSet::new();
    copy_tree(src_root, src_root, dest_root, &mut keep)?;
    prune_stale(dest_root, dest_root, &keep)?;
    Ok(())
}

fn copy_tree(
    src_root: &Path,
    dir: &Path,
    dest_root: &Path,
    keep: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(src_root).unwrap_or(&path);
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        // Top-level hooks.json is merged into ~/.gemini/config/hooks.json instead.
        if rel_str == "hooks.json" {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            std::fs::create_dir_all(dest_root.join(rel))?;
            copy_tree(src_root, &path, dest_root, keep)?;
        } else if ft.is_file() {
            let target = dest_root.join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let bytes = std::fs::read(&path)?;
            let unchanged = std::fs::read(&target).ok().as_deref() == Some(bytes.as_slice());
            if !unchanged {
                write_file_maybe_exec(&target, &bytes, is_bin_path(&rel_str))?;
            }
            keep.insert(rel_str);
        }
    }
    Ok(())
}

fn is_theuth_hook_entry(entry: &Value) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };
    if obj.get("tag").and_then(Value::as_str) == Some("theuth")
        || obj.get("source").and_then(Value::as_str) == Some("theuth")
        || obj.get("managed_by").and_then(Value::as_str) == Some("theuth")
        || obj.get("theuth").and_then(Value::as_bool) == Some(true)
        || obj.get("_theuth").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    if let Some(name) = obj.get("name").and_then(Value::as_str)
        && (name == "theuth" || name.starts_with("theuth:") || name.starts_with("theuth-"))
    {
        return true;
    }
    false
}

fn tag_theuth_hook_entry(mut entry: Value) -> Value {
    if !is_theuth_hook_entry(&entry)
        && let Some(obj) = entry.as_object_mut()
    {
        obj.insert("tag".to_owned(), Value::String("theuth".to_owned()));
    }
    entry
}

/// Merge `src_hooks` into `dest_hooks` idempotently, preserving non-theuth entries
/// and backing up an existing `dest_hooks` once to `backup_path`.
pub fn merge_antigravity_hooks(
    src_hooks: &Path,
    dest_hooks: &Path,
    backup_path: &Path,
    plugin_root: &Path,
) -> anyhow::Result<()> {
    let src_raw = std::fs::read_to_string(src_hooks)
        .with_context(|| format!("read {}", src_hooks.display()))?;
    let mut src_val: Value =
        serde_json::from_str(&src_raw).with_context(|| format!("parse {}", src_hooks.display()))?;
    substitute_plugin_dir(&mut src_val, &plugin_root.to_string_lossy());

    let existed = dest_hooks.exists();
    let existing_raw = if existed {
        Some(
            std::fs::read_to_string(dest_hooks)
                .with_context(|| format!("read {}", dest_hooks.display()))?,
        )
    } else {
        None
    };

    // Antigravity's native hooks.json schema uses named top-level hook blocks
    // (e.g. `{"theuth": {"SessionStart": [...], "PreToolUse": [...]}}`).
    if let Some(theuth_block) = src_val.get("theuth").and_then(Value::as_object) {
        let mut dest_val: Value = match existing_raw.as_deref().map(str::trim) {
            Some("") | None => Value::Object(Map::new()),
            Some(raw) => serde_json::from_str(raw)
                .with_context(|| format!("parse existing {}", dest_hooks.display()))?,
        };
        let original_val = dest_val.clone();
        let Some(root_obj) = dest_val.as_object_mut() else {
            bail!("existing {} is not a JSON object", dest_hooks.display());
        };
        if theuth_block.is_empty() {
            if !existed {
                return Ok(());
            }
            root_obj.remove("theuth");
        } else {
            root_obj.insert("theuth".to_owned(), Value::Object(theuth_block.clone()));
        }
        if existed && dest_val == original_val {
            return Ok(());
        }
        if let Some(parent) = dest_hooks.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        if existed && !backup_path.exists() {
            std::fs::copy(dest_hooks, backup_path).with_context(|| {
                format!(
                    "backup {} to {}",
                    dest_hooks.display(),
                    backup_path.display()
                )
            })?;
        }
        let out = serde_json::to_string_pretty(&dest_val).context("serialize hooks.json")?;
        platform::files::write_atomic(dest_hooks, format!("{out}\n").as_bytes())
            .with_context(|| format!("write {}", dest_hooks.display()))?;
        return Ok(());
    }

    let src_map: Map<String, Value> = match src_val.get("hooks").and_then(Value::as_object) {
        Some(m) => m.clone(),
        None => Map::new(),
    };

    let mut dest_val: Value = match existing_raw.as_deref().map(str::trim) {
        Some("") | None => serde_json::json!({ "hooks": {} }),
        Some(raw) => serde_json::from_str(raw)
            .with_context(|| format!("parse existing {}", dest_hooks.display()))?,
    };
    let original_val = dest_val.clone();

    let Some(root_obj) = dest_val.as_object_mut() else {
        bail!("existing {} is not a JSON object", dest_hooks.display());
    };
    let hooks_val = root_obj
        .entry("hooks".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks_val.is_object() {
        bail!(
            "existing {} has non-object `hooks` field",
            dest_hooks.display()
        );
    }
    let dest_hooks_map = hooks_val.as_object_mut().expect("object");

    // 1. Strip any previously installed theuth-tagged entries from every event.
    let mut empty_after_strip = Vec::new();
    for (event, arr_val) in dest_hooks_map.iter_mut() {
        if let Some(arr) = arr_val.as_array_mut() {
            let before = arr.len();
            arr.retain(|item| !is_theuth_hook_entry(item));
            if before > 0 && arr.is_empty() && !src_map.contains_key(event) {
                empty_after_strip.push(event.clone());
            }
        }
    }
    for k in empty_after_strip {
        dest_hooks_map.remove(&k);
    }

    // 2. Append current theuth entries from src_hooks (tagged with "theuth").
    for (event, src_entries) in src_map {
        let Some(entries) = src_entries.as_array() else {
            continue;
        };
        if entries.is_empty() {
            continue;
        }
        let target_arr = dest_hooks_map
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()));
        if !target_arr.is_array() {
            *target_arr = Value::Array(Vec::new());
        }
        let arr = target_arr.as_array_mut().expect("array");
        for entry in entries {
            let tagged = tag_theuth_hook_entry(entry.clone());
            if !arr.contains(&tagged) {
                arr.push(tagged);
            }
        }
    }

    let hooks_empty = dest_hooks_map.is_empty();
    if existed && dest_val == original_val {
        return Ok(());
    }
    if !existed && hooks_empty {
        // Nothing to install yet (e.g. empty placeholder hooks.json) and no user file existed.
        return Ok(());
    }

    if let Some(parent) = dest_hooks.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    if existed && !backup_path.exists() {
        std::fs::copy(dest_hooks, backup_path).with_context(|| {
            format!(
                "backup {} to {}",
                dest_hooks.display(),
                backup_path.display()
            )
        })?;
    }
    let out = serde_json::to_string_pretty(&dest_val).context("serialize hooks.json")?;
    platform::files::write_atomic(dest_hooks, format!("{out}\n").as_bytes())
        .with_context(|| format!("write {}", dest_hooks.display()))?;
    Ok(())
}

/// Build a concise single-line summary from a harness hook JSON payload.
#[must_use]
pub fn summarize_hook_payload(payload: &Value) -> String {
    let mut parts = Vec::new();
    let pick = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            payload
                .get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    };
    if let Some(tool) = pick(&["tool_name", "toolName", "tool"]) {
        parts.push(format!("tool={tool}"));
    }
    if let Some(agent) = pick(&["agent_type", "agentType", "subagent", "agent_id", "agentId"]) {
        parts.push(format!("agent={agent}"));
    }
    if let Some(reason) = pick(&["stop_reason", "stopReason", "reason", "status", "message"]) {
        parts.push(reason);
    }
    let joined = parts.join(" ");
    let collapsed: String = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 160 {
        let mut out: String = collapsed.chars().take(159).collect();
        out.push('…');
        out
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_placeholders_extract_with_hash_gating_and_exec_bits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("harness-plugins");

        // Embedded placeholders exist for all four harnesses.
        for name in ["claude-code", "codex", "omp", "antigravity"] {
            let dir = extract_plugin(tmp.path(), name).unwrap();
            assert!(dir.is_dir(), "expected extracted dir for {name}");
        }
        assert!(
            root.join("claude-code/.claude-plugin/plugin.json")
                .is_file()
        );
        assert!(root.join("codex/codex-config.json").is_file());
        assert!(root.join("omp/theuth.ts").is_file());
        assert!(root.join("antigravity/plugin.json").is_file());
        assert!(root.join("antigravity/hooks.json").is_file());

        // Custom extraction tests: hash gating, stale pruning, and bin/* exec bits.
        let v1: &[(&str, &[u8])] = &[
            ("bin/hook.sh", b"#!/bin/sh\necho v1\n"),
            ("old.txt", b"stale"),
        ];
        let dir = extract_files(&root, "demo", v1).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("bin/hook.sh")).unwrap(),
            "#!/bin/sh\necho v1\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("bin/hook.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(
                mode & 0o111,
                0,
                "bin/hook.sh must be executable, mode={mode:o}"
            );
        }

        // Modify file on disk without changing hash stamp: same hash skips overwrite.
        std::fs::write(dir.join("old.txt"), b"sentinel").unwrap();
        extract_files(&root, "demo", v1).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("old.txt")).unwrap(),
            "sentinel",
            "unchanged content hash must not overwrite extracted files"
        );

        // Changed content hash overwrites files and prunes removed files.
        let v2: &[(&str, &[u8])] = &[("bin/hook.sh", b"#!/bin/sh\necho v2\n")];
        extract_files(&root, "demo", v2).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("bin/hook.sh")).unwrap(),
            "#!/bin/sh\necho v2\n"
        );
        assert!(
            !dir.join("old.txt").exists(),
            "stale file should be pruned on hash change"
        );
    }

    #[test]
    fn codex_config_substitutes_plugin_dir_and_deep_merges() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("harness-plugins");
        let codex_dir = root.join("codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("codex-config.json"),
            r#"{
                "hooks": {
                    "SessionStart": [{"command": "${THEUTH_PLUGIN_DIR}/codex/bin/hook.sh"}],
                    "Stop": [{"command": "${THEUTH_PLUGIN_DIR}/codex/bin/stop.sh"}]
                },
                "model": "default-model"
            }"#,
        )
        .unwrap();

        // Without existing CODEX_CONFIG
        let plain: Value = serde_json::from_str(&build_codex_config(&root, None).unwrap()).unwrap();
        assert_eq!(
            plain["hooks"]["SessionStart"][0]["command"],
            format!("{}/codex/bin/hook.sh", root.display())
        );
        assert_eq!(plain["model"], "default-model");

        // Deep-merged with existing CODEX_CONFIG in entry.env
        let existing = r#"{
            "model": "user-model",
            "hooks": {
                "SessionStart": [{"command": "/user/hook.sh"}],
                "PreToolUse": [{"command": "/user/pre.sh"}]
            }
        }"#;
        let merged: Value =
            serde_json::from_str(&build_codex_config(&root, Some(existing)).unwrap()).unwrap();
        assert_eq!(merged["model"], "user-model", "explicit user scalar wins");
        assert_eq!(merged["hooks"]["PreToolUse"][0]["command"], "/user/pre.sh");
        assert_eq!(
            merged["hooks"]["Stop"][0]["command"],
            format!("{}/codex/bin/stop.sh", root.display())
        );
        let start_hooks = merged["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(start_hooks.len(), 2);
        assert_eq!(start_hooks[0]["command"], "/user/hook.sh");
        assert_eq!(
            start_hooks[1]["command"],
            format!("{}/codex/bin/hook.sh", root.display())
        );
    }

    #[test]
    fn omp_args_appends_extension_idempotently() {
        let ext = Path::new("/data/harness-plugins/omp/theuth.ts");
        let mut args = vec!["acp".to_owned()];
        append_omp_args(&mut args, ext);
        assert_eq!(
            args,
            vec!["acp", "-e", "/data/harness-plugins/omp/theuth.ts"]
        );
        // Second call is a no-op
        append_omp_args(&mut args, ext);
        assert_eq!(
            args,
            vec!["acp", "-e", "/data/harness-plugins/omp/theuth.ts"]
        );
    }

    #[test]
    fn antigravity_install_and_hooks_merge_preserve_user_hooks_and_backup_once() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_root = tmp.path().join("data/harness-plugins");
        let agy_src = plugin_root.join("antigravity");
        std::fs::create_dir_all(agy_src.join("bin")).unwrap();
        std::fs::write(agy_src.join("plugin.json"), r#"{"name":"theuth"}"#).unwrap();
        std::fs::write(agy_src.join("bin/hook.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            agy_src.join("hooks.json"),
            r#"{
                "hooks": {
                    "SessionStart": [
                        {"matcher": ".*", "hooks": [{"type": "command", "command": "${THEUTH_PLUGIN_DIR}/antigravity/bin/hook.sh"}]}
                    ],
                    "Stop": [
                        {"matcher": ".*", "tag": "theuth", "hooks": [{"type": "command", "command": "t hook"}]}
                    ]
                }
            }"#,
        )
        .unwrap();

        let home = tmp.path().join("home");
        let gemini_cfg = home.join(".gemini/config");
        std::fs::create_dir_all(&gemini_cfg).unwrap();
        let original_hooks = r#"{
  "hooks": {
    "SessionStart": [
      { "matcher": ".*", "hooks": [{ "type": "command", "command": "/user/custom.sh" }] }
    ],
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "/user/guard.sh" }] }
    ]
  }
}
"#;
        std::fs::write(gemini_cfg.join("hooks.json"), original_hooks).unwrap();

        // First install
        install_antigravity_plugin(&plugin_root, &home).unwrap();

        // Plugin copied without hooks.json
        assert!(gemini_cfg.join("plugins/theuth/plugin.json").is_file());
        assert!(gemini_cfg.join("plugins/theuth/bin/hook.sh").is_file());
        assert!(!gemini_cfg.join("plugins/theuth/hooks.json").exists());

        // Backup created once with exact original contents
        let backup_path = gemini_cfg.join("hooks.json.bak-theuth");
        assert_eq!(
            std::fs::read_to_string(&backup_path).unwrap(),
            original_hooks
        );

        // Merged hooks preserve user entries and append tagged theuth entries
        let merged: Value =
            serde_json::from_str(&std::fs::read_to_string(gemini_cfg.join("hooks.json")).unwrap())
                .unwrap();
        let ss = merged["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0]["hooks"][0]["command"], "/user/custom.sh");
        assert_eq!(ss[1]["tag"], "theuth");
        assert_eq!(
            ss[1]["hooks"][0]["command"],
            format!("{}/antigravity/bin/hook.sh", plugin_root.display())
        );
        assert_eq!(merged["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(merged["hooks"]["Stop"].as_array().unwrap().len(), 1);

        // Second install is idempotent and does NOT overwrite hooks.json.bak-theuth
        std::fs::write(&backup_path, "ORIGINAL_BACKUP_SENTINEL").unwrap();
        install_antigravity_plugin(&plugin_root, &home).unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup_path).unwrap(),
            "ORIGINAL_BACKUP_SENTINEL"
        );
        let merged2: Value =
            serde_json::from_str(&std::fs::read_to_string(gemini_cfg.join("hooks.json")).unwrap())
                .unwrap();
        assert_eq!(
            merged2["hooks"]["SessionStart"].as_array().unwrap().len(),
            2
        );
        assert_eq!(merged2["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn embedded_antigravity_plugin_merges_top_level_theuth_block_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        extract_plugin(&data_dir, "antigravity").unwrap();
        let root = plugin_root(&data_dir);

        let home = tmp.path().join("home");
        let gemini_cfg = home.join(".gemini/config");
        std::fs::create_dir_all(&gemini_cfg).unwrap();
        let user_hooks = r#"{
  "my-guard": {
    "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "/user/guard.sh" }] }]
  }
}
"#;
        std::fs::write(gemini_cfg.join("hooks.json"), user_hooks).unwrap();

        install_antigravity_plugin(&root, &home).unwrap();
        assert!(gemini_cfg.join("plugins/theuth/plugin.json").is_file());
        assert!(gemini_cfg.join("plugins/theuth/bin/theuth-hook").is_file());
        assert!(
            gemini_cfg
                .join("plugins/theuth/skills/theuth-collab/SKILL.md")
                .is_file()
        );
        assert!(!gemini_cfg.join("plugins/theuth/hooks.json").exists());

        let merged: Value =
            serde_json::from_str(&std::fs::read_to_string(gemini_cfg.join("hooks.json")).unwrap())
                .unwrap();
        assert!(
            merged["my-guard"]["PreToolUse"].is_array(),
            "user hook preserved"
        );
        assert!(merged["theuth"]["SessionStart"].is_array());
        assert!(merged["theuth"]["PreToolUse"].is_array());
        assert!(merged["theuth"]["PostToolUse"].is_array());
        assert!(merged["theuth"]["Stop"].is_array());

        let backup = gemini_cfg.join("hooks.json.bak-theuth");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), user_hooks);

        // Idempotent second install does not overwrite backup.
        std::fs::write(&backup, "KEEP_ORIGINAL").unwrap();
        install_antigravity_plugin(&root, &home).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "KEEP_ORIGINAL");
    }

    #[test]
    fn summarize_payload_extracts_concise_fields() {
        let v = serde_json::json!({
            "tool_name": "Bash",
            "agent_type": "research",
            "status": "ok"
        });
        assert_eq!(summarize_hook_payload(&v), "tool=Bash agent=research ok");
        assert_eq!(summarize_hook_payload(&serde_json::json!({})), "");
    }
}
