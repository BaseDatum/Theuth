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
    let _ = raw;
    todo!("implemented by L1-roster-core")
}
