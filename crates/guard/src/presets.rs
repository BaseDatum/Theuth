//! Built-in filesystem grant presets for `guard: sandboxed` (design doc 232 §17.2 B1).
//!
//! Uses the canonical preset list from [`access_rules::preset_paths`].

use std::path::{Path, PathBuf};

/// One filesystem grant produced by expanding a named preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetGrant {
    /// Expanded absolute path on disk (may or may not exist yet).
    pub path: PathBuf,
    /// True for read-write (`rw`), false for read-only (`r`).
    pub write: bool,
}

/// Canonical preset name for common developer toolchain caches (§17.2 B1).
pub const PRESET_TOOLCHAIN_CACHES: &str = "toolchain-caches";

/// Expand a named preset into concrete [`PresetGrant`] paths using `access_rules::preset_paths`,
/// resolving `~` against `home` and including `tmpdir` when provided for `toolchain-caches`.
///
/// Returns `None` if `name` is not a recognized built-in preset.
#[must_use]
pub fn expand_preset(
    name: &str,
    home: Option<&Path>,
    tmpdir: Option<&Path>,
) -> Option<Vec<PresetGrant>> {
    let trimmed = name.trim();
    let raw = access_rules::preset_paths(trimmed);
    if raw.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(raw.len() + 1);
    for (glob, write) in raw {
        let base = glob.strip_suffix("/**").unwrap_or(&glob);
        let path = if let Some(rest) = base.strip_prefix("~/") {
            let Some(h) = home else {
                continue;
            };
            h.join(rest)
        } else if base == "~" {
            let Some(h) = home else {
                continue;
            };
            h.to_path_buf()
        } else {
            let p = PathBuf::from(base);
            if !p.is_absolute() {
                continue;
            }
            p
        };
        let grant = PresetGrant { path, write };
        if !out.contains(&grant) {
            out.push(grant);
        }
    }

    // Ensure policy-scoped `$TMPDIR` (e.g. per-session tmp dir or test override) is also covered.
    if trimmed == PRESET_TOOLCHAIN_CACHES
        && let Some(t) = tmpdir
        && t.is_absolute()
    {
        let grant = PresetGrant {
            path: t.to_path_buf(),
            write: true,
        };
        if !out.contains(&grant) {
            out.push(grant);
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolchain_caches_contains_all_b1_paths_and_rustup_is_readonly() {
        let home = Path::new("/tmp/fake-home");
        let tmp = Path::new("/tmp/fake-tmp");
        let grants = expand_preset(PRESET_TOOLCHAIN_CACHES, Some(home), Some(tmp)).unwrap();

        let expected_rw = [
            "/tmp/fake-home/.cache",
            "/tmp/fake-home/Library/Caches",
            "/tmp/fake-home/.npm",
            "/tmp/fake-home/.bun/install/cache",
            "/tmp/fake-home/.cargo/registry",
            "/tmp/fake-home/.cargo/git",
            "/tmp/fake-home/go/pkg/mod",
            "/tmp/fake-home/.terraform.d/plugin-cache",
            "/tmp/fake-home/.local/share/uv",
            "/tmp/fake-home/.cache/uv",
            "/tmp/fake-home/.gradle/caches",
            "/tmp/fake-home/.m2/repository",
            "/tmp/fake-tmp",
        ];
        for p in expected_rw {
            assert!(
                grants.contains(&PresetGrant {
                    path: PathBuf::from(p),
                    write: true,
                }),
                "missing rw preset path {p}"
            );
        }

        assert!(
            grants.contains(&PresetGrant {
                path: PathBuf::from("/tmp/fake-home/.rustup"),
                write: false,
            }),
            "~/.rustup must be read-only"
        );
        assert!(expand_preset("unknown-preset", Some(home), Some(tmp)).is_none());
    }
}
