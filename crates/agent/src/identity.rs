//! Session identity (design 248 §6.2): short human-readable role names (≤ 3 words)
//! and fixed mission lines captured at spawn so the Attention inbox leads with who
//! is asking and what they are working on.

use std::time::Duration;

/// Maximum words kept in a session role name (design 248 §6.2).
pub const ROLE_MAX_WORDS: usize = 3;
/// Maximum characters kept in a session role name.
pub const ROLE_MAX_CHARS: usize = 40;
/// Maximum characters kept in a fixed mission line.
pub const MISSION_MAX_CHARS: usize = 160;
/// Token cap for the optional title-model role naming side call.
pub const ROLE_MAX_TOKENS: u32 = 24;
/// Timeout for the optional title-model role naming side call.
pub const ROLE_TIMEOUT: Duration = Duration::from_secs(6);

/// System prompt for naming a subagent's role from its spawn brief.
pub const ROLE_SYSTEM: &str = "\
Name this subagent's role in 2–3 short words (for example: \"Build fixer\", \"Test runner\", \"Migration writer\", \"Release captain\").
Reply with ONLY the role name — no quotes, no punctuation, no explanation.";

/// Stored identity of a session (`session_identity` table).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionIdentity {
    /// Short role name (≤ 3 words).
    pub role: Option<String>,
    /// Fixed one-sentence mission captured at spawn.
    pub mission: Option<String>,
}

/// Normalize a candidate role name: collapse whitespace, strip surrounding quotes
/// and trailing punctuation, keep at most [`ROLE_MAX_WORDS`] words and
/// [`ROLE_MAX_CHARS`] chars. Returns `None` when nothing remains.
#[must_use]
pub fn normalize_role(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_' | '“' | '”' | '‘' | '’'))
        .trim_start_matches(['#', '-', ':', '•'])
        .trim();
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '`' | ',' | '.' | ';' | ':' | '!' | '?' | '(' | ')'
                )
            })
        })
        .filter(|w| !w.is_empty())
        .take(ROLE_MAX_WORDS)
        .collect();
    if words.is_empty() {
        return None;
    }
    let joined = words.join(" ");
    let clipped: String = joined.chars().take(ROLE_MAX_CHARS).collect();
    let trimmed = clipped.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Parse the title model's reply into a normalized role name.
#[must_use]
pub fn parse_role_response(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))?;
    let stripped = line
        .strip_prefix("Role:")
        .or_else(|| line.strip_prefix("role:"))
        .unwrap_or(line);
    normalize_role(stripped)
}

/// Strip leading filler phrases from a spawn brief so the generated fallback role
/// lands on the actual task words ("Build fixer", "Fix vault build", etc.).
fn strip_brief_lead(s: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "please ",
        "can you ",
        "could you ",
        "your task is to ",
        "your job is to ",
        "task: ",
        "goal: ",
        "mission: ",
        "you are a ",
        "you are an ",
        "you are ",
        "act as a ",
        "act as an ",
        "act as ",
        "help me ",
        "help ",
    ];
    let mut cur = s.trim();
    loop {
        let lower = cur.to_ascii_lowercase();
        let mut matched = false;
        for p in PREFIXES {
            if lower.starts_with(p) {
                cur = cur[p.len()..].trim_start();
                matched = true;
                break;
            }
        }
        if !matched {
            break;
        }
    }
    cur
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn humanize_peer_name(name: &str) -> Option<String> {
    let words: Vec<String> = name
        .split(['-', '_', ' '])
        .filter(|w| !w.is_empty())
        .take(ROLE_MAX_WORDS)
        .map(str::to_owned)
        .collect();
    if words.is_empty() {
        return None;
    }
    Some(capitalize_first(&words.join(" ")))
}

/// Deterministic fallback role name (≤ 3 words) when `spawn_subagent` omits `role`
/// (or before/without a title-model side call). Always returns a non-empty string.
#[must_use]
pub fn fallback_role(brief: &str, peer_name: Option<&str>) -> String {
    if let Some(first) = extract_mission(brief) {
        let trimmed = strip_brief_lead(&first);
        let words: Vec<&str> = trimmed
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\''
                            | '`'
                            | ','
                            | '.'
                            | ';'
                            | ':'
                            | '!'
                            | '?'
                            | '('
                            | ')'
                            | '['
                            | ']'
                    )
                })
            })
            .filter(|w| !w.is_empty())
            .take(ROLE_MAX_WORDS)
            .collect();
        if !words.is_empty() {
            let candidate = capitalize_first(&words.join(" "));
            if let Some(role) = normalize_role(&candidate) {
                return role;
            }
        }
    }
    if let Some(name) = peer_name.and_then(humanize_peer_name) {
        return name;
    }
    "Subagent".to_owned()
}

/// Extract the fixed one-sentence mission line from a spawn brief or charter text.
/// Strips fenced code blocks and leading markdown markers, collapses whitespace,
/// cuts at the first sentence end (or [`MISSION_MAX_CHARS`]).
#[must_use]
pub fn extract_mission(text: &str) -> Option<String> {
    let mut in_fence = false;
    let mut first_para = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.is_empty() {
            if !first_para.is_empty() {
                break;
            }
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>'])
            .trim();
        if !cleaned.is_empty() {
            first_para.push(cleaned);
        }
    }
    if first_para.is_empty() {
        return None;
    }
    let joined = first_para
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        return None;
    }
    // Cut at the first sentence boundary (`.` / `?` / `!` followed by whitespace or end).
    let mut sentence_end = None;
    let bytes = joined.as_bytes();
    for (i, ch) in joined.char_indices() {
        if matches!(ch, '.' | '?' | '!') {
            let next = i + ch.len_utf8();
            if next >= bytes.len() || bytes[next].is_ascii_whitespace() {
                sentence_end = Some(next);
                break;
            }
        }
    }
    let slice = sentence_end.map_or(joined.as_str(), |end| &joined[..end]);
    if slice.chars().count() <= MISSION_MAX_CHARS {
        return Some(slice.to_owned());
    }
    let mut out: String = slice.chars().take(MISSION_MAX_CHARS - 1).collect();
    if let Some(sp) = out.rfind(' ')
        && sp > MISSION_MAX_CHARS / 2
    {
        out.truncate(sp);
    }
    out.push('…');
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_role_caps_to_three_words_and_strips_wrappers() {
        assert_eq!(
            normalize_role("  \"Build fixer.\" "),
            Some("Build fixer".into())
        );
        assert_eq!(
            normalize_role("Senior Rust migration writer extra"),
            Some("Senior Rust migration".into())
        );
        assert_eq!(normalize_role("   "), None);
    }

    #[test]
    fn fallback_role_derives_from_brief_or_peer_name() {
        assert_eq!(
            fallback_role(
                "Please fix the vault build after schema split.",
                Some("w2-a7f3")
            ),
            "Fix the vault"
        );
        assert_eq!(fallback_role("   ", Some("build-fixer")), "Build fixer");
        assert_eq!(fallback_role("", None), "Subagent");
    }

    #[test]
    fn extract_mission_takes_first_sentence_skipping_fences() {
        let brief = "```sh\necho hi\n```\n\n# Vault rebuild\nGet the vault workspace building and green. Do not touch the public API.";
        assert_eq!(
            extract_mission(brief),
            Some("Vault rebuild Get the vault workspace building and green.".into())
        );
        let simple = "Fix the flaky relay test. Then open a PR.";
        assert_eq!(
            extract_mission(simple),
            Some("Fix the flaky relay test.".into())
        );
        assert_eq!(extract_mission("   \n\n  "), None);
    }

    #[test]
    fn parse_role_response_strips_prefix_and_fences() {
        assert_eq!(
            parse_role_response("```\nRole: Build fixer\n```"),
            Some("Build fixer".into())
        );
    }
}
