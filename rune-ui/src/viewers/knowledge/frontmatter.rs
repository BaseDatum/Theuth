//! YAML frontmatter parser, concept-id validator, new-doc scaffold, and frontmatter
//! badge/metadata strip for Knowledge docs.
//!
//! Ports `crates/desktop/ui/src/components/knowledge/frontmatter.ts` and frontmatter badge
//! presentation in `Document.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Cx, El, col, row, text};

use crate::app::State;
use crate::theme::{text_xs, text_xs_mono, tok, weight};
use crate::ui::badge::{BadgeVariant, badge};

/// A concept file split at its leading `---` block (`Split` in `frontmatter.ts`, okf 25 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Split<'a> {
    pub frontmatter: Option<&'a str>,
    pub body: &'a str,
}

/// Separate the leading frontmatter from the markdown body; a `---` rule inside the body is left alone.
///
/// Mirrors `/^---\n(?:([\s\S]*?)\n)?---(?:\n|$)/` (also normalizing CRLF line endings).
pub fn strip_frontmatter(raw: &str) -> Split<'_> {
    let rest = if let Some(r) = raw.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = raw.strip_prefix("---\n") {
        r
    } else {
        return Split {
            frontmatter: None,
            body: raw,
        };
    };

    // Empty frontmatter block: `---\n---\n` or `---\n---`.
    if rest == "---" {
        return Split {
            frontmatter: Some(""),
            body: "",
        };
    }
    if let Some(body) = rest.strip_prefix("---\r\n").or_else(|| rest.strip_prefix("---\n")) {
        return Split {
            frontmatter: Some(""),
            body,
        };
    }

    // Scan line-by-line for the closing `---` line.
    let bytes = rest.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = match bytes[pos..].iter().position(|&b| b == b'\n') {
            Some(rel) => pos + rel,
            None => bytes.len(),
        };
        let line_clean = rest[line_start..line_end].trim_end_matches('\r');
        if line_clean == "---" {
            let fm_end = if line_start > 0 {
                // Trim the preceding `\n` (and `\r` if CRLF).
                let mut e = line_start - 1;
                if e > 0 && bytes[e - 1] == b'\r' {
                    e -= 1;
                }
                e
            } else {
                0
            };
            let body_start = if line_end < bytes.len() {
                line_end + 1
            } else {
                bytes.len()
            };
            return Split {
                frontmatter: Some(&rest[..fm_end]),
                body: &rest[body_start..],
            };
        }
        pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };
    }

    Split {
        frontmatter: None,
        body: raw,
    }
}

/// The text a new concept starts from: `type` is the first id segment, the rest is filled in by
/// the user (`scaffold` in `frontmatter.ts`).
pub fn scaffold(id: &str, title: &str) -> String {
    let kind = id.split('/').next().unwrap_or(id);
    format!("---\ntype: {kind}\ntitle: {title}\ndescription: \ntags: []\n---\n\n")
}

/// What a typed concept id becomes on write: lowercased, `error` set when the daemon would refuse it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdCheck {
    pub id: String,
    pub lowered: bool,
    pub error: Option<String>,
}

/// Validates a single concept id segment against `^[A-Za-z0-9_][A-Za-z0-9_.-]*$`.
pub fn is_valid_segment(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Reserved concept ids that cannot be created or navigated to as documents.
pub fn is_reserved_id(id: &str) -> bool {
    matches!(id, "index" | "log")
}

/// Validate a user-typed concept id (`checkId` in `frontmatter.ts`).
pub fn check_id(raw: &str) -> IdCheck {
    let trimmed = raw.trim();
    let id = trimmed.to_ascii_lowercase();
    let lowered = id != trimmed;
    if id.is_empty() {
        return IdCheck {
            id,
            lowered,
            error: None,
        };
    }
    let segs: Vec<&str> = id.split('/').collect();
    if segs.len() > 3 {
        return IdCheck {
            id,
            lowered,
            error: Some("At most 3 segments".to_owned()),
        };
    }
    if !segs.iter().all(|s| is_valid_segment(s)) {
        return IdCheck {
            id,
            lowered,
            error: Some(
                "Segments are letters, digits, _ . - and start with a letter, digit or _"
                    .to_owned(),
            ),
        };
    }
    if is_reserved_id(&id) {
        return IdCheck {
            id: id.clone(),
            lowered,
            error: Some(format!("\"{id}\" is reserved")),
        };
    }
    IdCheck {
        id,
        lowered,
        error: None,
    }
}

/// Parsed subset of YAML frontmatter fields for rendering when viewing raw text directly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedFrontmatter {
    pub doc_type: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub status: Option<String>,
    pub scope: Option<String>,
    pub source: Option<String>,
    pub timestamp: Option<String>,
    pub verified: Option<String>,
    pub superseded_by: Option<String>,
    pub merged_into: Option<String>,
    pub owner: Option<String>,
    pub visibility: Option<String>,
    pub extra: Vec<(String, String)>,
}

/// Parse simple YAML frontmatter key/value pairs and inline/block tag lists.
pub fn parse_yaml(fm: &str) -> ParsedFrontmatter {
    let mut out = ParsedFrontmatter::default();
    let mut in_list_key: Option<String> = None;

    for raw_line in fm.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(item) = trimmed.strip_prefix("- ") {
            if let Some(ref k) = in_list_key {
                let val = unquote(item.trim());
                if !val.is_empty() && k == "tags" {
                    out.tags.push(val);
                }
            }
            continue;
        }
        in_list_key = None;
        let Some((k_raw, v_raw)) = line.split_once(':') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val_trimmed = v_raw.trim();
        if val_trimmed.is_empty() {
            if key == "tags" || key == "evidence" {
                in_list_key = Some(key);
            }
            continue;
        }

        match key.as_str() {
            "type" => out.doc_type = Some(unquote(val_trimmed)),
            "title" => out.title = Some(unquote(val_trimmed)),
            "description" => out.description = Some(unquote(val_trimmed)),
            "tags" => {
                if let Some(inner) = val_trimmed
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                {
                    for part in inner.split(',') {
                        let tag = unquote(part.trim());
                        if !tag.is_empty() {
                            out.tags.push(tag);
                        }
                    }
                } else {
                    let tag = unquote(val_trimmed);
                    if !tag.is_empty() {
                        out.tags.push(tag);
                    }
                }
            }
            "status" => out.status = Some(unquote(val_trimmed)),
            "scope" => out.scope = Some(unquote(val_trimmed)),
            "source" => out.source = Some(unquote(val_trimmed)),
            "timestamp" => out.timestamp = Some(unquote(val_trimmed)),
            "verified" => out.verified = Some(unquote(val_trimmed)),
            "superseded_by" => out.superseded_by = Some(unquote(val_trimmed)),
            "merged_into" => out.merged_into = Some(unquote(val_trimmed)),
            "owner" => out.owner = Some(unquote(val_trimmed)),
            "visibility" => out.visibility = Some(unquote(val_trimmed)),
            other => {
                let v = unquote(val_trimmed);
                if !v.is_empty() {
                    out.extra.push((other.to_owned(), v));
                }
            }
        }
    }
    out
}

fn unquote(s: &str) -> String {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

/// Renders parsed YAML frontmatter metadata badges/chips from a raw concept file.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, raw: &str) -> Option<El>`.
#[allow(dead_code)]
pub fn view(_s: &State, cx: &mut Cx<State>, raw: &str) -> Option<El> {
    let split = strip_frontmatter(raw);
    let fm_text = split.frontmatter?;
    let parsed = parse_yaml(fm_text);

    let mut chips: Vec<El> = Vec::new();
    let t = tok(cx);

    if let Some(ref kind) = parsed.doc_type {
        chips.push(badge(cx, kind.as_str(), BadgeVariant::Outline));
    }
    if let Some(ref st) = parsed.status
        && st != "tidy"
    {
        chips.push(badge(cx, st.as_str(), BadgeVariant::Secondary));
    }
    if let Some(ref vis) = parsed.visibility
        && vis != "shared"
    {
        chips.push(badge(cx, vis.as_str(), BadgeVariant::Secondary));
    }
    for tag in &parsed.tags {
        chips.push(badge(cx, tag.as_str(), BadgeVariant::Secondary));
    }

    let mut notes: Vec<El> = Vec::new();
    if let Some(ref sup) = parsed.superseded_by {
        notes.push(
            row()
                .items_center()
                .gap(4.0)
                .child(
                    text("superseded by")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(sup.as_str())
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }
    if let Some(ref merged) = parsed.merged_into {
        notes.push(
            row()
                .items_center()
                .gap(4.0)
                .child(
                    text("merged into")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(merged.as_str())
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    if chips.is_empty() && notes.is_empty() {
        return None;
    }

    let mut out = col().key("knowledge/frontmatter").w_full().gap(6.0);
    if !chips.is_empty() {
        let mut r = row().w_full().min_w(0.0).flex_wrap().items_center().gap(6.0);
        for c in chips {
            r = r.child(c);
        }
        out = out.child(r);
    }
    if !notes.is_empty() {
        let mut r = row().w_full().min_w(0.0).flex_wrap().items_center().gap(12.0);
        for n in notes {
            r = r.child(n);
        }
        out = out.child(r);
    }
    Some(out)
}
