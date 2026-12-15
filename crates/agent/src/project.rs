//! Project label normalization (design doc 51 §3). One rule, applied once at
//! the API boundary: no control characters, trimmed, 1–128 UTF-8 bytes; case
//! and interior spaces are kept. No slug, no path or cwd inference.
//!
//! Project style (51 §3 as-built): the icon and colour allow-lists. Keys, not
//! hex or SVG, so every client maps them through its own theme.

/// Longest accepted label in UTF-8 bytes after trimming.
pub const MAX_BYTES: usize = 128;

/// Normalize a project label. `None` clears (`Ok(None)`); `Some` must have
/// no control characters and trim to 1..=[`MAX_BYTES`] bytes.
pub fn normalize_project(input: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = input else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err("project must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("project must not be empty".into());
    }
    if trimmed.len() > MAX_BYTES {
        return Err(format!("project must be at most {MAX_BYTES} bytes"));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Lucide icon names a project may use. Copied from
/// `crates/desktop/ui/src/lib/project-style.ts` (`ICONS`): the two lists
/// must stay the same set, the UI renders only these.
pub const ICONS: &[&str] = &[
    "Folder",
    "Briefcase",
    "Code",
    "Terminal",
    "Bug",
    "Database",
    "Server",
    "Cloud",
    "Globe",
    "Book",
    "FileText",
    "MessageSquare",
    "Mic",
    "Music",
    "Camera",
    "Heart",
    "Star",
    "Flag",
    "Zap",
    "Rocket",
    "Wrench",
    "FlaskConical",
    "Shield",
    "House",
];

/// Palette keys a project colour may use (`project-style.ts` `COLORS` + `LEGACY_COLORS`). The first ten are
/// the mineral palette the desktop offers; the rest are the pre-palette Tailwind keys, still accepted on write so
/// old clients keep working. The desktop renders them as: red→carnelian, orange→ochre, amber→sand,
/// green→malachite, teal→faience, blue→lapis, indigo→slate, violet→plum, pink→plum, gray→umber.
pub const COLORS: &[&str] = &[
    "ochre",
    "carnelian",
    "malachite",
    "faience",
    "lapis",
    "nile",
    "umber",
    "slate",
    "sand",
    "plum",
    // legacy
    "red",
    "orange",
    "amber",
    "green",
    "teal",
    "blue",
    "indigo",
    "violet",
    "pink",
    "gray",
];

/// Reserved default key for tasks/items that belong to no project (`project = None`).
pub const UNFILED_PROJECT_KEY: &str = "UNF";

/// Validate a human-readable project key: `[A-Z][A-Z0-9]{0,5}` (1–6 ASCII uppercase
/// alphanumerics, starting with an uppercase letter).
pub fn validate_project_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    let bytes = key.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 6
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if !ok {
        return Err(format!(
            "project key {raw:?} must match [A-Z][A-Z0-9]{{0,5}} (1–6 uppercase letters/digits starting with a letter)"
        ));
    }
    Ok(key.to_owned())
}

/// Derive a unique default project key matching `[A-Z][A-Z0-9]{0,5}` for `name`,
/// avoiding every key in `used`.
///
/// Strategy:
/// - Single-word names (e.g. `"Theuth"`): first letter (`"T"`), then longer prefixes (`"TH"`, `"THE"`, … up to 6).
/// - Multi-word names (e.g. `"Base Datum"`): initials (`"BD"`), then first letter, then joined prefixes.
/// - Fallback: base prefix + numeric suffix (`"T2"`, `"T3"`, …), or `"P"`, `"P2"`, … when `name` has no ASCII letters.
pub fn derive_project_key(name: &str, used: &std::collections::HashSet<String>) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_uppercase())
        .collect();

    let mut candidates: Vec<String> = Vec::new();
    let mut push_cand = |s: String| {
        if validate_project_key(&s).is_ok() && !candidates.contains(&s) {
            candidates.push(s);
        }
    };

    if words.len() > 1 {
        let initials: String = words
            .iter()
            .filter_map(|w| w.chars().next())
            .take(6)
            .collect();
        push_cand(initials);
    }

    let joined: String = words.concat();
    let alpha_start: String = joined
        .chars()
        .skip_while(|c| !c.is_ascii_uppercase())
        .collect();
    if !alpha_start.is_empty() {
        for len in 1..=alpha_start.len().min(6) {
            push_cand(alpha_start[..len].to_owned());
        }
    }

    for c in &candidates {
        if !used.contains(c) {
            return c.clone();
        }
    }

    let base = candidates
        .first()
        .map(|s| s.as_str())
        .unwrap_or("P");
    for n in 2u32..=99_999 {
        let suffix = n.to_string();
        let max_base = 6usize.saturating_sub(suffix.len()).max(1);
        let prefix: String = base.chars().take(max_base).collect();
        let cand = format!("{prefix}{suffix}");
        if validate_project_key(&cand).is_ok() && !used.contains(&cand) {
            return cand;
        }
    }
    "P99999".to_owned()
}

/// Check a project style against the allow-lists; `None` is always fine.
pub fn validate_style(icon: Option<&str>, color: Option<&str>) -> Result<(), String> {
    if let Some(i) = icon
        && !ICONS.contains(&i)
    {
        return Err(format!("unknown project icon {i:?}"));
    }
    if let Some(c) = color
        && !COLORS.contains(&c)
    {
        return Err(format!("unknown project colour {c:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_then_checks_byte_boundaries() {
        let ok = |n: usize| normalize_project(Some(&format!("  {} \u{3000}", "é".repeat(n / 2))));
        assert_eq!(ok(126).unwrap().unwrap().len(), 126);
        assert_eq!(ok(128).unwrap().unwrap().len(), 128);
        assert!(ok(130).is_err());
        assert_eq!(
            normalize_project(Some(&"a".repeat(129))).unwrap_err(),
            "project must be at most 128 bytes"
        );
        assert_eq!(
            normalize_project(Some(&"a".repeat(128)))
                .unwrap()
                .unwrap()
                .len(),
            128
        );
        // Whitespace beyond the limit is fine: the limit applies after trimming.
        let padded = format!("{}{}", "a".repeat(127), " ".repeat(10));
        assert_eq!(
            normalize_project(Some(&padded)).unwrap().unwrap().len(),
            127
        );
    }

    #[test]
    fn rejects_controls_empty_and_keeps_case() {
        for bad in [
            "a\0b", "a\tb", "a\nb", "a\rb", "a\u{7f}b", "\u{85}x", "x\u{9b}",
        ] {
            assert!(normalize_project(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(normalize_project(Some("")).is_err());
        assert!(normalize_project(Some("   \u{a0}\u{2003}")).is_err());
        assert_eq!(normalize_project(None), Ok(None));
        assert_eq!(
            normalize_project(Some("  My  Big Project "))
                .unwrap()
                .as_deref(),
            Some("My  Big Project")
        );
    }
}
