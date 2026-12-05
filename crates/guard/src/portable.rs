//! Platform-independent helpers shared by the Unix-only sandbox compiler ([`crate::compile`],
//! [`crate::seatbelt`], [`crate::linux_ns`], all built on `nono`) and the session wrap
//! ([`crate::wrap`]). `nono` does not build on Windows, so the wrap and [`crate::GuardPlugin`]
//! take these from here and keep compiling there; on Windows the wrap refuses `guard: sandboxed`
//! through [`crate::exec::ensure_guard_supported_for_fence`] (fail closed).

use std::path::{Path, PathBuf};
use std::str::FromStr;

use access_rules::Fence;

/// Parse a profile's `fence` string (empty defaults to [`Fence::Open`]).
pub fn parse_profile_fence(raw: &str) -> anyhow::Result<Fence> {
    if raw.trim().is_empty() {
        return Ok(Fence::Open);
    }
    Fence::from_str(raw).map_err(|e| anyhow::anyhow!(e))
}

/// Canonicalize `path` if it exists; otherwise canonicalize the longest existing ancestor
/// and re-append the non-existent suffix.
///
/// Essential on macOS where `/var` → `/private/var` and `/tmp` → `/private/tmp`: Seatbelt
/// matches against kernel-canonical paths even for paths that do not exist yet.
#[must_use]
pub fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut missing = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in missing.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    path.to_path_buf()
}
