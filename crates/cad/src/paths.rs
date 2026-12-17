//! Path helpers for CAD outputs, session artifact directories, and safe copy protection.

use std::path::{Component, Path, PathBuf};

use tools::ToolCx;

/// Maximum sanitized file stem length for generated artifact names.
const MAX_STEM_LEN: usize = 64;

/// Expand a leading `~` or `~/...` against the current user's home directory.
pub fn expand_tilde(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| path.to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

/// Session-scoped CAD artifact output directory (`<resources>/artifacts/cad/<session>`).
pub fn session_cad_dir(cx: &ToolCx) -> PathBuf {
    cx.resources
        .dir("artifacts")
        .join("cad")
        .join(cx.session.to_string())
}

/// Sanitize a file stem into safe ASCII characters.
pub fn sanitize_stem(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_STEM_LEN));
    for ch in raw.chars() {
        if out.len() >= MAX_STEM_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Pick a non-colliding file path `<dir>/<stem>.<ext>` (or `<stem>-2.<ext>`, …).
pub fn unique_file_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let clean_stem = sanitize_stem(stem, "cad");
    let clean_ext = ext.trim_start_matches('.');
    let first = dir.join(format!("{clean_stem}.{clean_ext}"));
    if !first.exists() {
        return first;
    }
    for idx in 2u32..=9999 {
        let candidate = dir.join(format!("{clean_stem}-{idx}.{clean_ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{clean_stem}-{}.{clean_ext}", uuid::Uuid::new_v4()))
}

/// Pick a non-colliding directory path `<dir>/<stem>` (or `<stem>-2`, …).
pub fn unique_dir_path(dir: &Path, stem: &str) -> PathBuf {
    let clean_stem = sanitize_stem(stem, "cad");
    let first = dir.join(&clean_stem);
    if !first.exists() {
        return first;
    }
    for idx in 2u32..=9999 {
        let candidate = dir.join(format!("{clean_stem}-{idx}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{clean_stem}-{}", uuid::Uuid::new_v4()))
}

/// Synthesize a non-colliding sibling copy path next to `original`:
/// `<dir>/<stem>.annotated.<ext>` (or `<stem>.annotated-2.<ext>` if taken).
pub fn default_annotate_copy_path(original: &Path) -> PathBuf {
    let parent = original
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("drawing");
    let ext = original
        .extension()
        .and_then(|s| s.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("dwg");
    let first = parent.join(format!("{stem}.annotated.{ext}"));
    if !first.exists() {
        return first;
    }
    for idx in 2u32..=9999 {
        let candidate = parent.join(format!("{stem}.annotated-{idx}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}.annotated-{}.{ext}", uuid::Uuid::new_v4()))
}

/// Ensure the parent directory of `file_path` exists.
pub fn ensure_parent_dir(file_path: &Path) -> std::io::Result<()> {
    if let Some(parent) = file_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Normalize a path lexically against the current working directory (without requiring the final
/// component to exist) and canonicalize the deepest existing ancestor.
pub fn normalize_for_compare(path: &Path) -> PathBuf {
    let expanded = expand_tilde(path);
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded)
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    // Canonicalize the deepest existing prefix, then append remaining normalized components.
    let mut cleaned = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    let mut prefix = cleaned.clone();
    let mut tail = Vec::new();
    while !prefix.exists() {
        let Some(name) = prefix.file_name().map(ToOwned::to_owned) else {
            break;
        };
        tail.push(name);
        if !prefix.pop() {
            break;
        }
    }
    let mut resolved = std::fs::canonicalize(&prefix).unwrap_or(prefix);
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    resolved
}

/// Return `true` when `a` and `b` refer to the same filesystem path.
pub fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    let na = normalize_for_compare(a);
    let nb = normalize_for_compare(b);
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        na.to_string_lossy()
            .eq_ignore_ascii_case(&nb.to_string_lossy())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        na == nb
    }
}

/// Return a temporary sibling path in the same directory as `target`, preserving its extension so
/// `maiyulao-cad` picks the right output format (`.dwg` vs `.dxf`).
pub fn temp_sibling_path(target: &Path) -> PathBuf {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("drawing");
    let ext = target
        .extension()
        .and_then(|s| s.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("dwg");
    parent.join(format!(".{stem}.theuth-tmp-{}.{ext}", uuid::Uuid::new_v4()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotate_copy_never_collides_with_original() {
        let dir = tempfile::tempdir().unwrap();
        let orig = dir.path().join("iso-1.dwg");
        std::fs::write(&orig, b"orig").unwrap();

        let copy1 = default_annotate_copy_path(&orig);
        assert_eq!(copy1, dir.path().join("iso-1.annotated.dwg"));
        assert!(!paths_refer_to_same_file(&orig, &copy1));

        std::fs::write(&copy1, b"v1").unwrap();
        let copy2 = default_annotate_copy_path(&orig);
        assert_eq!(copy2, dir.path().join("iso-1.annotated-2.dwg"));
    }

    #[test]
    fn same_file_detection_handles_dot_segments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plan.dwg");
        std::fs::write(&file, b"dwg").unwrap();
        let alias = dir.path().join(".").join("plan.dwg");
        assert!(paths_refer_to_same_file(&file, &alias));
    }
}
