//! Text replacement inside DrawingML paragraphs (`<a:p>`), also when a match spans runs: the replacement goes into
//! the run where the match starts (keeping its formatting) and the matched text leaves the other runs.

use super::pkg::{xml_escape, xml_unescape};

/// `(start, end)` byte spans of every `<a:p …>…</a:p>` in `xml`.
fn paragraphs(xml: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = xml[i..].find("<a:p") {
        let s = i + off;
        let next = xml.as_bytes().get(s + 4).copied().unwrap_or(b' ');
        if next != b'>' && next != b' ' && next != b'/' {
            i = s + 4;
            continue;
        }
        let Some(gt) = xml[s..].find('>').map(|g| g + s) else {
            break;
        };
        if xml.as_bytes()[gt - 1] == b'/' {
            i = gt + 1;
            continue;
        }
        let Some(e) = xml[gt..].find("</a:p>").map(|e| e + gt + 6) else {
            break;
        };
        out.push((s, e));
        i = e;
    }
    out
}

/// `(content_start, content_end)` of every `<a:t>`…`</a:t>` in a paragraph.
fn runs(p: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = p[i..].find("<a:t") {
        let s = i + off;
        let next = p.as_bytes().get(s + 4).copied().unwrap_or(b' ');
        if next != b'>' && next != b' ' && next != b'/' {
            i = s + 4;
            continue;
        }
        let Some(gt) = p[s..].find('>').map(|g| g + s) else {
            break;
        };
        if p.as_bytes()[gt - 1] == b'/' {
            i = gt + 1;
            continue;
        }
        let Some(e) = p[gt..].find("</a:t>").map(|e| e + gt) else {
            break;
        };
        out.push((gt + 1, e));
        i = e + 6;
    }
    out
}

fn find_all(hay: &str, needle: &str, match_case: bool) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    let (h, n) = if match_case {
        (hay.to_string(), needle.to_string())
    } else {
        (hay.to_ascii_lowercase(), needle.to_ascii_lowercase())
    };
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = h[i..].find(&n) {
        out.push(i + off);
        i += off + n.len();
    }
    out
}

/// Replace `find` with `replace` in every paragraph of `xml`; `all == false` stops after the first match.
/// Returns the new XML and the number of replacements.
pub fn replace_in_xml(
    xml: &str,
    find: &str,
    replace: &str,
    all: bool,
    match_case: bool,
) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    let mut count = 0;
    for (ps, pe) in paragraphs(xml) {
        if !all && count > 0 {
            break;
        }
        let p = &xml[ps..pe];
        let spans = runs(p);
        if spans.is_empty() {
            continue;
        }
        let mut texts: Vec<String> = spans.iter().map(|&(s, e)| xml_unescape(&p[s..e])).collect();
        let joined: String = texts.concat();
        let mut matches = find_all(&joined, find, match_case);
        if matches.is_empty() {
            continue;
        }
        if !all {
            matches.truncate(1);
        }
        count += matches.len();
        // Apply from the end so earlier offsets stay valid.
        for &m in matches.iter().rev() {
            let (ms, me) = (m, m + find.len());
            let mut base = 0;
            let mut placed = false;
            for t in texts.iter_mut() {
                let (ts, te) = (base, base + t.len());
                base = te;
                let (os, oe) = (ms.max(ts), me.min(te));
                if os >= oe {
                    continue;
                }
                let (ls, le) = (os - ts, oe - ts);
                let rep = if placed { "" } else { replace };
                placed = true;
                t.replace_range(ls..le, rep);
            }
        }
        let mut np = String::with_capacity(p.len());
        let mut cur = 0;
        for (&(s, e), t) in spans.iter().zip(&texts) {
            np.push_str(&p[cur..s]);
            np.push_str(&xml_escape(t));
            cur = e;
        }
        np.push_str(&p[cur..]);
        out.push_str(&xml[last..ps]);
        out.push_str(&np);
        last = pe;
    }
    out.push_str(&xml[last..]);
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_across_runs_keeping_first_run() {
        let x = r#"<a:p><a:r><a:rPr b="1"/><a:t>Hello {{na</a:t></a:r><a:r><a:t>me}}!</a:t></a:r></a:p>"#;
        let (o, n) = replace_in_xml(x, "{{name}}", "A&B", true, true);
        assert_eq!(n, 1);
        assert_eq!(
            o,
            r#"<a:p><a:r><a:rPr b="1"/><a:t>Hello A&amp;B</a:t></a:r><a:r><a:t>!</a:t></a:r></a:p>"#
        );
    }

    #[test]
    fn case_insensitive_and_first_only() {
        let x = "<a:p><a:r><a:t>Foo foo</a:t></a:r></a:p><a:p><a:r><a:t>FOO</a:t></a:r></a:p>";
        let (o, n) = replace_in_xml(x, "foo", "bar", false, false);
        assert_eq!(n, 1);
        assert_eq!(
            o,
            "<a:p><a:r><a:t>bar foo</a:t></a:r></a:p><a:p><a:r><a:t>FOO</a:t></a:r></a:p>"
        );
    }
}
