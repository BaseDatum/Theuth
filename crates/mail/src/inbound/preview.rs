//! Untrusted header and body text made safe to show on one line of the inbox: no control,
//! bidi-override or zero-width characters, whitespace collapsed, length capped.

/// Characters that reorder or hide text (Trojan-Source style spoofing) or carry nothing visible.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{061C}'
            | '\u{FEFF}'
            | '\u{00AD}'
    )
}

/// `s` on one line: control characters become spaces, invisible ones are dropped, runs of
/// whitespace collapse, and the result is at most `max_chars` characters (`…` marks a cut).
#[must_use]
pub fn clean(s: &str, max_chars: usize) -> String {
    let mut out: Vec<char> = Vec::with_capacity(max_chars.min(s.len()) + 1);
    let mut space = false;
    for c in s.chars() {
        if out.len() > max_chars {
            break;
        }
        if invisible(c) {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    if out.len() > max_chars {
        out.truncate(max_chars.saturating_sub(1));
        while out.last() == Some(&' ') {
            out.pop();
        }
        out.push('…');
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_no_spoofing_capped() {
        assert_eq!(clean("  Hello\r\n\tworld \u{0007} ", 80), "Hello world");
        assert_eq!(clean("pay\u{202E}fdp.exe", 80), "payfdp.exe");
        assert_eq!(clean("a\u{200B}b\u{FEFF}c", 80), "abc");
        assert_eq!(clean("abcdefghij", 5), "abcd…");
        assert_eq!(clean("abcde", 5), "abcde");
        assert_eq!(clean("ab cd ef", 4), "ab…");
        assert_eq!(clean("ab cd", 5), "ab cd");
        assert_eq!(clean("", 5), "");
        assert_eq!(clean("ééééé é", 6), "ééééé…");
    }
}
