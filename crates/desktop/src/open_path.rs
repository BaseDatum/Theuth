//! The directories under `<data_dir>` the shell hands to the OS — Settings → Plugins → *open the
//! plugin directory*, Settings → Labs → *open the artifact directory*, a cell's run folder.
//!
//! `tauri-plugin-opener`'s `open_path` command refuses a path outside its ACL scope with
//! `Not allowed to open path <path>` (`Error::ForbiddenPath`), which names neither what refused nor
//! what it compared against. This route owns the same list in one place and refuses with both sides,
//! so a refusal is diagnosable from the message alone. `capabilities/default.json` grants the same
//! roots to the opener plugin (asserted by `capabilities_grant_every_root`), so a path that opens
//! here also opens for the plugin's own `open_path` / `reveal_item_in_dir`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Subtrees of `<data_dir>` the UI may open in Finder/Explorer: theuth's own directories only, never
/// `token`, the vault or the databases.
pub const OPEN_ROOTS: &[&str] = &["artifacts", "files", "cells", "skills", "plugins"];

/// `path` in the form the OS will see it: every existing ancestor canonicalised (so a symlinked data
/// dir, or macOS `/var` → `/private/var`, cannot make an allowed path look outside), with the
/// components below the deepest existing ancestor re-attached (a root the engine creates on first use,
/// `artifacts/` before the first `show`, still resolves inside itself). `None` for a relative path
/// with no existing ancestor.
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut rest: Vec<&OsStr> = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canonical) = std::fs::canonicalize(cur) {
            let mut out = canonical;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        rest.push(cur.file_name()?);
        cur = cur.parent()?;
    }
}

/// The refusal: the path it was asked to open and every root it was checked against.
fn refusal(path: &Path, roots: &[PathBuf]) -> String {
    let roots: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
    format!(
        "not allowed to open {}: it is outside the allowed roots {}",
        path.display(),
        roots.join(", ")
    )
}

/// `path` as it will be opened, or the refusal: `path` must be one of [`OPEN_ROOTS`] under `data_dir`
/// or inside one. A path outside every root — and a sibling that merely shares a prefix
/// (`<data_dir>/plugins-old`) — is refused; the comparison is component-wise on canonical forms.
pub fn resolve(path: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let roots: Vec<PathBuf> = OPEN_ROOTS
        .iter()
        .filter_map(|root| resolved(&data_dir.join(root)))
        .collect();
    let Some(target) = resolved(path) else {
        return Err(refusal(path, &roots));
    };
    if roots.iter().any(|root| target.starts_with(root)) {
        Ok(target)
    } else {
        Err(refusal(&target, &roots))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data dir of our own under the system temp dir, canonical (macOS `/var` → `/private/var`, the
    /// symlink the real check has to survive), removed when the test ends.
    struct DataDir(PathBuf);

    impl DataDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("theuth-open-path-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("plugins").join("nanolize"))
                .expect("create the fixture data dir");
            Self(std::fs::canonicalize(&dir).expect("canonical fixture data dir"))
        }
    }

    impl Drop for DataDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_plugin_directory_is_allowed() {
        let data = DataDir::new("plugin");
        let dir = data.0.join("plugins").join("nanolize");
        assert_eq!(
            resolve(&dir, &data.0).expect("a plugin directory is one of ours"),
            dir
        );
    }

    #[test]
    fn a_root_the_engine_has_not_created_yet_is_allowed() {
        let data = DataDir::new("artifacts");
        let dir = data.0.join("artifacts"); // created on the first `show`, not before
        assert!(!dir.exists());
        assert_eq!(resolve(&dir, &data.0).expect("inside a root"), dir);
    }

    #[test]
    fn a_path_outside_every_root_is_refused_with_both_sides() {
        let data = DataDir::new("outside");
        let outside = data.0.join("logs").join("desktop.log.2026-12-11");
        std::fs::create_dir_all(data.0.join("logs")).unwrap();
        let refusal = resolve(&outside, &data.0).expect_err("logs/ is not openable");
        assert!(
            refusal.contains(&outside.display().to_string()),
            "{refusal}"
        );
        for root in OPEN_ROOTS {
            assert!(
                refusal.contains(&data.0.join(root).display().to_string()),
                "the refusal names {root}: {refusal}"
            );
        }
    }

    #[test]
    fn a_sibling_sharing_a_prefix_is_not_inside_the_root() {
        let data = DataDir::new("sibling");
        let sibling = data.0.join("plugins-old");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(
            resolve(&sibling, &data.0).is_err(),
            "plugins-old is not plugins/"
        );
    }

    #[test]
    fn a_path_outside_the_data_dir_is_refused() {
        let data = DataDir::new("elsewhere");
        let elsewhere = std::fs::canonicalize("/tmp").unwrap();
        let refusal = resolve(&elsewhere, &data.0).expect_err("/tmp is not ours");
        assert!(
            refusal.contains(&elsewhere.display().to_string()),
            "{refusal}"
        );
        assert!(
            refusal.contains(&data.0.join("plugins").display().to_string()),
            "{refusal}"
        );
    }

    /// The opener plugin's ACL is what refuses `openPath` in the webview; it must grant every root
    /// this module allows, or the two routes disagree about what the app may open.
    #[test]
    fn capabilities_grant_every_root() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities/default.json");
        let text = std::fs::read_to_string(&path).expect("read capabilities/default.json");
        let json: serde_json::Value = serde_json::from_str(&text).expect("parse capabilities");
        let allow = json["permissions"]
            .as_array()
            .expect("permissions")
            .iter()
            .find(|p| p["identifier"] == "opener:allow-open-path")
            .and_then(|p| p["allow"].as_array())
            .expect("opener:allow-open-path with an allow list");
        let mut granted: Vec<String> = allow
            .iter()
            .filter_map(|e| e["path"].as_str().map(str::to_owned))
            .collect();
        granted.sort();
        let mut expected: Vec<String> = OPEN_ROOTS
            .iter()
            .map(|root| format!("$HOME/.theuth/{root}/**"))
            .collect();
        expected.sort();
        assert_eq!(granted, expected);
    }
}
