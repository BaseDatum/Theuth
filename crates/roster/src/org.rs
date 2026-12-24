//! Optional presentation-only organisation tag (`org:` in `agents/<name>.md`, design 255).

/// Maximum length of an `org` tag in Unicode scalar values.
pub const ORG_MAX_CHARS: usize = 64;

/// Validation error when `org` contains ASCII or Unicode control characters.
pub const ERR_ORG_CONTROL_CHARS: &str = "org: control characters are not allowed";

/// Validation error when `org` exceeds [`ORG_MAX_CHARS`].
pub const ERR_ORG_TOO_LONG: &str = "org: expected at most 64 characters";

/// Refusal message when a caller attempts to change `org` on the built-in `theuth` root agent.
pub const ERR_THEUTH_ORG_IMMUTABLE: &str =
    "theuth is the built-in default agent: org cannot be changed";

/// Normalize and validate an optional `org` tag:
/// - `None` or whitespace-only `Some` becomes `Ok(None)`.
/// - Leading and trailing whitespace is trimmed.
/// - Any control character (including newlines and NUL) returns `Err(ERR_ORG_CONTROL_CHARS)`.
/// - More than [`ORG_MAX_CHARS`] Unicode scalar values returns `Err(ERR_ORG_TOO_LONG)`.
/// - Otherwise returns `Ok(Some(trimmed))` preserving original casing.
pub fn normalize_org(raw: Option<String>) -> Result<Option<String>, String> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ERR_ORG_CONTROL_CHARS.to_owned());
    }
    if trimmed.chars().count() > ORG_MAX_CHARS {
        return Err(ERR_ORG_TOO_LONG.to_owned());
    }
    Ok(Some(trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_org_handles_none_and_blank() {
        assert_eq!(normalize_org(None), Ok(None));
        assert_eq!(normalize_org(Some(String::new())), Ok(None));
        assert_eq!(normalize_org(Some("   ".into())), Ok(None));
        assert_eq!(normalize_org(Some(" \t\n ".into())), Ok(None));
    }

    #[test]
    fn normalize_org_trims_and_preserves_casing_and_unicode() {
        assert_eq!(
            normalize_org(Some("  4aDay  ".into())),
            Ok(Some("4aDay".into()))
        );
        assert_eq!(
            normalize_org(Some("GSC".into())),
            Ok(Some("GSC".into()))
        );
        assert_eq!(
            normalize_org(Some("  日本語  ".into())),
            Ok(Some("日本語".into()))
        );
    }

    #[test]
    fn normalize_org_enforces_max_chars() {
        let exact_ascii = "a".repeat(ORG_MAX_CHARS);
        assert_eq!(
            normalize_org(Some(exact_ascii.clone())),
            Ok(Some(exact_ascii))
        );
        let exact_unicode = "日".repeat(ORG_MAX_CHARS);
        assert_eq!(
            normalize_org(Some(exact_unicode.clone())),
            Ok(Some(exact_unicode))
        );

        let too_long_ascii = "a".repeat(ORG_MAX_CHARS + 1);
        assert_eq!(
            normalize_org(Some(too_long_ascii)),
            Err(ERR_ORG_TOO_LONG.to_owned())
        );
        let too_long_unicode = "日".repeat(ORG_MAX_CHARS + 1);
        assert_eq!(
            normalize_org(Some(too_long_unicode)),
            Err(ERR_ORG_TOO_LONG.to_owned())
        );
    }

    #[test]
    fn normalize_org_rejects_control_characters() {
        for bad in ["a\nb", "a\tb", "a\0b", "\0", "a\u{0007}b", "a\rb"] {
            assert_eq!(
                normalize_org(Some(bad.into())),
                Err(ERR_ORG_CONTROL_CHARS.to_owned()),
                "expected control-char error for {bad:?}"
            );
        }
    }
}
