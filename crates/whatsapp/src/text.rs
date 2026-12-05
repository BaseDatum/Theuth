//! Outbound text shaping for WhatsApp: Markdown → WhatsApp native markup
//! (`*bold*`, `_italic_`, `~strike~`, ```` ```mono``` ````) and chunking.

pub use markdown::chunks as chunk_text;

/// Maximum characters per outbound WhatsApp message.
pub const MAX_CHUNK_CHARS: usize = 4000;

/// Converts Markdown into WhatsApp-formatted text:
///
/// - Fenced code blocks (` ``` ` / `~~~`) are normalized to ` ``` ` fences and
///   their contents are kept verbatim (no emphasis/link rewriting inside).
/// - Inline code (`` `code` ``) becomes ```` ```code``` ```` verbatim.
/// - ATX headings (`# Title`) become bold (`*Title*`).
/// - `**bold**` / `__bold__` become `*bold*`.
/// - `*italic*` / `_italic_` (at word boundaries, preserving `snake_case` and
///   list bullets `* item`) become `_italic_`.
/// - `~~strike~~` becomes `~strike~`.
/// - Links `[text](url)` and `![alt](url)` become `text (url)` (or bare `url`
///   when `text` is empty or matches `url`).
#[must_use]
pub fn markdown_to_whatsapp(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut in_fence = false;
    for (i, line) in md.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let indent = &line[..line.len() - trimmed.len()];
            in_fence = !in_fence;
            // WhatsApp renders triple backticks as a monospace block without a language tag.
            out.push_str(indent);
            out.push_str("```");
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        out.push_str(&format_line(line));
    }
    if md.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn format_line(line: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);
    let hashes = rest.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes)
        && let Some(heading_text) = rest[hashes..].strip_prefix(' ')
    {
        let inner = format_inline_with_code(heading_text.trim());
        if inner.is_empty() {
            return String::new();
        }
        if inner.starts_with('*') && inner.ends_with('*') && inner.len() >= 2 {
            return format!("{indent}{inner}");
        }
        return format!("{indent}*{inner}*");
    }
    format_inline_with_code(line)
}

/// Splits a line into inline-code spans (emitted as ```` ```code``` ```` verbatim)
/// and regular text segments (formatted for links + WhatsApp emphasis).
fn format_inline_with_code(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '`' {
            // Count opening backticks.
            let mut ticks = 0;
            while i + ticks < chars.len() && chars[i + ticks] == '`' {
                ticks += 1;
            }
            // Find matching closing run of exact length `ticks`.
            let content_start = i + ticks;
            let mut j = content_start;
            let mut found = None;
            while j < chars.len() {
                if chars[j] == '`' {
                    let mut close_ticks = 0;
                    while j + close_ticks < chars.len() && chars[j + close_ticks] == '`' {
                        close_ticks += 1;
                    }
                    if close_ticks == ticks {
                        found = Some(j);
                        break;
                    }
                    j += close_ticks;
                } else {
                    j += 1;
                }
            }
            if let Some(close_at) = found {
                if seg_start < i {
                    let seg: String = chars[seg_start..i].iter().collect();
                    out.push_str(&format_non_code(&seg));
                }
                let code: String = chars[content_start..close_at].iter().collect();
                out.push_str("```");
                out.push_str(&code);
                out.push_str("```");
                i = close_at + ticks;
                seg_start = i;
                continue;
            }
            i += ticks;
            continue;
        }
        i += 1;
    }
    if seg_start < chars.len() {
        let seg: String = chars[seg_start..].iter().collect();
        out.push_str(&format_non_code(&seg));
    }
    out
}

fn format_non_code(seg: &str) -> String {
    let with_links = replace_links(seg);
    let chars: Vec<char> = with_links.chars().collect();
    format_emphasis(&chars, 0, chars.len())
}

/// Rewrites `[text](url)` (and `![alt](url)`) as `text (url)`, or bare `url`
/// when `text` is empty or identical to `url`.
fn replace_links(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' || (chars[i] == '!' && chars.get(i + 1) == Some(&'[')) {
            let open = if chars[i] == '!' { i + 1 } else { i };
            if let Some((text, url, end)) = parse_link(&chars, open) {
                if text.is_empty() || text == url {
                    out.push_str(&url);
                } else {
                    out.push_str(&text);
                    out.push_str(" (");
                    out.push_str(&url);
                    out.push(')');
                }
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_link(chars: &[char], open: usize) -> Option<(String, String, usize)> {
    let close = (open + 1..chars.len()).find(|&j| chars[j] == ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let paren = (close + 2..chars.len()).find(|&j| chars[j] == ')')?;
    let text: String = chars[open + 1..close].iter().collect();
    let url: String = chars[close + 2..paren].iter().collect();
    Some((text, url, paren + 1))
}

fn format_emphasis(chars: &[char], start: usize, end: usize) -> String {
    let mut out = String::with_capacity(end.saturating_sub(start));
    let mut i = start;
    while i < end {
        let prev = if i > start { Some(chars[i - 1]) } else { None };
        // Double markers: `**bold**`, `__bold__`, `~~strike~~`.
        if i + 1 < end
            && matches!(
                (chars[i], chars[i + 1]),
                ('*', '*') | ('_', '_') | ('~', '~')
            )
        {
            let m = chars[i];
            let ok_open = m != '_'
                || prev.is_none_or(|p| !p.is_alphanumeric());
            if ok_open
                && let Some(close) = find_double_close(chars, i + 2, end, m)
            {
                let wa_delim = if m == '~' { '~' } else { '*' };
                out.push(wa_delim);
                out.push_str(&format_emphasis(chars, i + 2, close));
                out.push(wa_delim);
                i = close + 2;
                continue;
            }
        }
        // Single emphasis markers: `*italic*`, `_italic_`.
        if matches!(chars[i], '*' | '_') {
            let m = chars[i];
            let next = (i + 1 < end).then(|| chars[i + 1]);
            let can_open = prev.is_none_or(|p| !p.is_alphanumeric())
                && next.is_some_and(|n| !n.is_whitespace() && n != m);
            if can_open && let Some(close) = find_single_close(chars, i + 1, end, m) {
                out.push('_');
                out.push_str(&format_emphasis(chars, i + 1, close));
                out.push('_');
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn find_double_close(chars: &[char], from: usize, end: usize, marker: char) -> Option<usize> {
    if from >= end || chars[from].is_whitespace() {
        return None;
    }
    let mut j = from;
    while j + 1 < end {
        if chars[j] == marker && chars[j + 1] == marker {
            // For `***bold italic***`, prefer closing on the trailing `**` when
            // three markers appear in a row so `*` stays inside.
            if j + 2 < end && chars[j + 2] == marker {
                j += 1;
                continue;
            }
            if j > from && !chars[j - 1].is_whitespace() {
                let after = (j + 2 < end).then(|| chars[j + 2]);
                if marker != '_' || after.is_none_or(|a| !a.is_alphanumeric()) {
                    return Some(j);
                }
            }
        }
        j += 1;
    }
    None
}

fn find_single_close(chars: &[char], from: usize, end: usize, marker: char) -> Option<usize> {
    let mut j = from;
    while j < end {
        if chars[j] == marker {
            // Skip double markers (`**` / `__`) when scanning for a single close.
            if j + 1 < end && chars[j + 1] == marker {
                j += 2;
                continue;
            }
            let prev = chars[j - 1];
            let after = (j + 1 < end).then(|| chars[j + 1]);
            if !prev.is_whitespace()
                && prev != marker
                && after.is_none_or(|a| !a.is_alphanumeric())
            {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bold_italic_strike_mono_headers_and_links() {
        let md = "# Title\n\nThis is **bold**, __also bold__, *italic*, _em_, ~~gone~~, and `cargo test`.\nSee [docs](https://example.com) and [https://a.b](https://a.b).";
        assert_eq!(
            markdown_to_whatsapp(md),
            "*Title*\n\nThis is *bold*, *also bold*, _italic_, _em_, ~gone~, and ```cargo test```.\nSee docs (https://example.com) and https://a.b."
        );
    }

    #[test]
    fn preserves_fenced_code_blocks_and_list_bullets() {
        let md = "Steps:\n- first\n* second\n```rust\nlet x = **not_bold**;\n```\ndone";
        assert_eq!(
            markdown_to_whatsapp(md),
            "Steps:\n- first\n* second\n```\nlet x = **not_bold**;\n```\ndone"
        );
    }

    #[test]
    fn preserves_snake_case_and_code_contents() {
        assert_eq!(
            markdown_to_whatsapp("use foo_bar_baz and `a * b + c_d` here"),
            "use foo_bar_baz and ```a * b + c_d``` here"
        );
    }

    #[test]
    fn handles_nested_bold_italic() {
        assert_eq!(
            markdown_to_whatsapp("***both***"),
            "*_both_*"
        );
    }

    #[test]
    fn heading_already_bold_does_not_double_wrap() {
        assert_eq!(markdown_to_whatsapp("## **Summary**"), "*Summary*");
    }
}
