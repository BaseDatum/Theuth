//! UTF-8 text coordinate conversions, diagnostic range mapping, and non-blocking
//! bidirectional click/cursor jump heuristics for live Typst documents.

use std::ops::Range;

use crate::typst_doc::session::{DiagSeverity, TypstDiag, TypstPage};
use crate::wire::types;

/// Cached exact `(byte_offset <-> (page, x_pt, y_pt))` correspondence observed from the engine's
/// `typst_doc_jump` RPC for the current source revision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JumpAnchor {
    pub page: usize,
    pub x_pt: f32,
    pub y_pt: f32,
    pub byte_offset: usize,
}

/// Clamp `byte` to `0..=s.len()` and walk backward to the nearest UTF-8 character boundary.
pub fn snap_char_boundary(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// Convert a 1-based `(line, col)` position (matching `typst::syntax::Lines`, where `col` counts
/// Unicode scalar values starting at 1) into a UTF-8 byte offset inside `source`.
///
/// Out-of-bounds lines/columns clamp cleanly to the end of the line or `source.len()`.
/// Passing `line == 0` returns `0`.
pub fn line_col_to_byte(source: &str, line: usize, col: usize) -> usize {
    if line == 0 || source.is_empty() {
        return 0;
    }

    let target_line = line - 1;
    let target_col = col.saturating_sub(1);

    let mut cur_line: usize = 0;
    let mut line_start: usize = 0;

    for (idx, b) in source.bytes().enumerate() {
        if cur_line == target_line {
            break;
        }
        if b == b'\n' {
            cur_line += 1;
            line_start = idx + 1;
        }
    }

    if cur_line < target_line {
        return source.len();
    }

    let rest = &source[line_start..];
    let line_end_rel = rest.find('\n').unwrap_or(rest.len());
    let mut line_slice = &rest[..line_end_rel];
    if let Some(stripped) = line_slice.strip_suffix('\r') {
        line_slice = stripped;
    }

    if target_col == 0 {
        return line_start;
    }

    for (char_idx, (rel_byte, _ch)) in line_slice.char_indices().enumerate() {
        if char_idx == target_col {
            return line_start + rel_byte;
        }
    }

    line_start + line_slice.len()
}

/// Convert a UTF-8 byte offset in `source` into a 1-based `(line, col)` pair (Unicode scalar
/// columns, matching `typst::syntax::Lines` and `TypstEditor.goTo`).
pub fn byte_to_line_col(source: &str, byte: usize) -> (usize, usize) {
    let clamped = snap_char_boundary(source, byte);
    let prefix = &source[..clamped];
    let mut line: usize = 1;
    let mut last_nl: usize = 0;

    for (idx, b) in prefix.bytes().enumerate() {
        if b == b'\n' {
            line += 1;
            last_nl = idx + 1;
        }
    }

    let col_str = &prefix[last_nl..];
    let col = col_str.chars().count() + 1;
    (line, col)
}

/// Convert an engine wire [`types::Diag`] (1-based line/col) into a SEAM Y [`TypstDiag`] with
/// UTF-8 byte range into `source`.
pub fn wire_diag_to_typst_diag(source: &str, d: &types::Diag) -> TypstDiag {
    let severity = if d.severity.eq_ignore_ascii_case("warning") {
        DiagSeverity::Warning
    } else {
        DiagSeverity::Error
    };

    let file = d.file.clone().unwrap_or_default();

    let range = if file.is_empty() && d.line > 0 {
        let start = line_col_to_byte(source, d.line as usize, d.col.max(1) as usize);
        let end = if d.end_line > 0 {
            line_col_to_byte(source, d.end_line as usize, d.end_col.max(1) as usize).max(start)
        } else {
            start
        };
        start..end
    } else {
        0..0
    };

    TypstDiag {
        severity,
        message: d.message.clone(),
        file,
        range,
        hints: d.hints.clone(),
    }
}

/// Approximate printable vertical margins of a Typst page (standard ~72 pt or 10% of page height).
fn vertical_margin_pt(height_pt: f32) -> f32 {
    if height_pt <= 0.0 {
        0.0
    } else {
        (height_pt * 0.10).clamp(12.0, 72.0).min(height_pt * 0.25)
    }
}

/// Approximate printable horizontal margins of a Typst page.
fn horizontal_margin_pt(width_pt: f32) -> f32 {
    if width_pt <= 0.0 {
        0.0
    } else {
        (width_pt * 0.10).clamp(12.0, 72.0).min(width_pt * 0.25)
    }
}

/// Find the byte offset where body content begins (skipping leading `#set`, `#show`, `#let`,
/// `#import`, blank lines, and comment lines).
fn body_start_offset(source: &str) -> usize {
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        let is_preamble = trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("#set ")
            || trimmed.starts_with("#set(")
            || trimmed.starts_with("#show ")
            || trimmed.starts_with("#show:")
            || trimmed.starts_with("#import ")
            || trimmed.starts_with("#let ");
        if !is_preamble {
            return offset;
        }
        offset += line.len();
    }
    0
}

/// Split `source` into per-page byte ranges using explicit `#pagebreak` / `pagebreak(` / `#slide`
/// markers when their count matches `page_count`, otherwise dividing the body region evenly across
/// lines.
fn page_byte_ranges(source: &str, page_count: usize) -> Vec<Range<usize>> {
    if page_count == 0 {
        return Vec::new();
    }
    if source.is_empty() {
        return vec![0..0; page_count];
    }
    if page_count == 1 {
        let start = body_start_offset(source);
        return vec![start..source.len()];
    }

    // Collect explicit break positions (`#pagebreak`, `pagebreak(`, `#slide[`, `#slide(`).
    let mut breaks: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#pagebreak")
            || trimmed.starts_with("pagebreak(")
            || trimmed.starts_with("#slide[")
            || trimmed.starts_with("#slide(")
            || trimmed.starts_with("#title-slide")
        {
            breaks.push(offset);
        }
        offset += line.len();
    }

    // Case 1: N-1 `#pagebreak`s separating N pages.
    if breaks.len() + 1 == page_count {
        let mut ranges = Vec::with_capacity(page_count);
        let mut start = body_start_offset(source).min(breaks[0]);
        for &brk in &breaks {
            ranges.push(start..brk.max(start));
            start = brk;
        }
        ranges.push(start..source.len());
        return ranges;
    }

    // Case 2: N `#slide` / `#title-slide` entries for an N-slide deck.
    if breaks.len() == page_count {
        let mut ranges = Vec::with_capacity(page_count);
        for i in 0..page_count {
            let start = breaks[i];
            let end = if i + 1 < page_count {
                breaks[i + 1]
            } else {
                source.len()
            };
            ranges.push(start..end.max(start));
        }
        return ranges;
    }

    // Fallback: partition body lines evenly across `page_count` pages.
    let body_start = body_start_offset(source);
    let body = &source[body_start..];
    let mut line_starts: Vec<usize> = vec![body_start];
    for (idx, b) in body.bytes().enumerate() {
        if b == b'\n' && body_start + idx + 1 < source.len() {
            line_starts.push(body_start + idx + 1);
        }
    }

    let total_lines = line_starts.len().max(1);
    let mut ranges = Vec::with_capacity(page_count);
    for p in 0..page_count {
        let l0 = (p * total_lines) / page_count;
        let l1 = ((p + 1) * total_lines) / page_count;
        let start = line_starts[l0.min(total_lines - 1)];
        let end = if p + 1 == page_count {
            source.len()
        } else {
            line_starts[l1.min(total_lines - 1)]
        };
        ranges.push(start..end.max(start));
    }
    ranges
}

/// Non-blocking click `(page, x_pt, y_pt)` -> UTF-8 byte offset in `source`.
///
/// Uses an exact cached [`JumpAnchor`] from `typst_doc_jump` when one lies within 4 pt of the
/// click; otherwise interpolates cleanly within the page's source range (respecting explicit
/// `#pagebreak` / `#slide` boundaries and printable margins).
pub fn estimate_source_offset(
    source: &str,
    pages: &[TypstPage],
    page: usize,
    x_pt: f32,
    y_pt: f32,
    anchors: &[JumpAnchor],
) -> Option<usize> {
    if pages.is_empty() || page >= pages.len() || !x_pt.is_finite() || !y_pt.is_finite() {
        return None;
    }
    if source.is_empty() {
        return Some(0);
    }

    // 1. Exact cached engine anchor within 4 pt tolerance.
    let mut best_anchor: Option<(f32, usize)> = None;
    for a in anchors.iter().filter(|a| a.page == page) {
        let dx = a.x_pt - x_pt;
        let dy = a.y_pt - y_pt;
        let d2 = dx * dx + dy * dy;
        if d2 <= 16.0 && best_anchor.is_none_or(|(best_d2, _)| d2 < best_d2) {
            best_anchor = Some((d2, a.byte_offset));
        }
    }
    if let Some((_, off)) = best_anchor {
        return Some(snap_char_boundary(source, off));
    }

    // 2. Interpolate vertically (and horizontally along the matched line) within the page slice.
    let pg = &pages[page];
    let ranges = page_byte_ranges(source, pages.len());
    let range = ranges.get(page)?.clone();
    let slice = &source[range.clone()];
    if slice.is_empty() {
        return Some(snap_char_boundary(source, range.start));
    }

    let vm = vertical_margin_pt(pg.height_pt);
    let usable_h = (pg.height_pt - 2.0 * vm).max(1.0);
    let y_frac = ((y_pt - vm) / usable_h).clamp(0.0, 1.0);

    let lines: Vec<(usize, &str)> = {
        let mut out = Vec::new();
        let mut pos = range.start;
        for line in slice.split_inclusive('\n') {
            out.push((pos, line.trim_end_matches(['\r', '\n'])));
            pos += line.len();
        }
        out
    };
    if lines.is_empty() {
        return Some(snap_char_boundary(source, range.start));
    }

    let line_idx = ((y_frac * (lines.len().saturating_sub(1)) as f32).round() as usize)
        .min(lines.len() - 1);
    let (line_start, line_text) = lines[line_idx];

    let hm = horizontal_margin_pt(pg.width_pt);
    let usable_w = (pg.width_pt - 2.0 * hm).max(1.0);
    let x_frac = ((x_pt - hm) / usable_w).clamp(0.0, 1.0);

    let char_count = line_text.chars().count();
    let target_char = ((x_frac * char_count as f32).round() as usize).min(char_count);
    let rel_byte = line_text
        .char_indices()
        .nth(target_char)
        .map_or(line_text.len(), |(b, _)| b);

    Some(snap_char_boundary(source, line_start + rel_byte))
}

/// Non-blocking editor cursor byte offset -> preview `(page_index, x_pt, y_pt)`.
///
/// Uses exact [`JumpAnchor`] interpolation when anchors exist for the current source revision;
/// otherwise maps cleanly through page byte ranges and printable margins.
pub fn estimate_cursor_position(
    source: &str,
    pages: &[TypstPage],
    cursor: usize,
    anchors: &[JumpAnchor],
) -> Option<(usize, f32, f32)> {
    if pages.is_empty() {
        return None;
    }
    let clamped = snap_char_boundary(source, cursor);

    // 1. Check exact / bracketing anchors if any exist.
    if !anchors.is_empty() {
        let mut exact: Option<JumpAnchor> = None;
        let mut before: Option<JumpAnchor> = None;
        let mut after: Option<JumpAnchor> = None;
        for &a in anchors {
            if a.page >= pages.len() {
                continue;
            }
            if a.byte_offset == clamped {
                exact = Some(a);
                break;
            }
            if a.byte_offset < clamped
                && before.is_none_or(|b| a.byte_offset > b.byte_offset)
            {
                before = Some(a);
            }
            if a.byte_offset > clamped
                && after.is_none_or(|b| a.byte_offset < b.byte_offset)
            {
                after = Some(a);
            }
        }
        if let Some(a) = exact {
            return Some((a.page, a.x_pt, a.y_pt));
        }
        if let (Some(b), Some(a)) = (before, after)
            && b.page == a.page
            && a.byte_offset > b.byte_offset
        {
            let t = (clamped - b.byte_offset) as f32 / (a.byte_offset - b.byte_offset) as f32;
            let x = b.x_pt + (a.x_pt - b.x_pt) * t;
            let y = b.y_pt + (a.y_pt - b.y_pt) * t;
            return Some((b.page, x, y));
        }
    }

    // 2. Map through page byte ranges.
    let ranges = page_byte_ranges(source, pages.len());
    let mut page_idx = 0usize;
    for (i, r) in ranges.iter().enumerate() {
        if clamped >= r.start && (clamped < r.end || i + 1 == ranges.len()) {
            page_idx = i;
            break;
        }
        if clamped < r.start {
            page_idx = i;
            break;
        }
    }

    let pg = &pages[page_idx];
    let range = &ranges[page_idx];
    let vm = vertical_margin_pt(pg.height_pt);
    let hm = horizontal_margin_pt(pg.width_pt);
    let usable_h = (pg.height_pt - 2.0 * vm).max(1.0);
    let usable_w = (pg.width_pt - 2.0 * hm).max(1.0);

    let span_len = range.end.saturating_sub(range.start);
    let y_frac = if span_len == 0 {
        0.0
    } else {
        (clamped.saturating_sub(range.start) as f32 / span_len as f32).clamp(0.0, 1.0)
    };

    // Column fraction along the cursor's current line.
    let line_start = source[..clamped].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[clamped..]
        .find('\n')
        .map_or(source.len(), |i| clamped + i);
    let line_text = source[line_start..line_end].trim_end_matches('\r');
    let col_chars = source[line_start..clamped].chars().count();
    let total_chars = line_text.chars().count().max(1);
    let x_frac = (col_chars as f32 / total_chars as f32).clamp(0.0, 1.0);

    let x_pt = (hm + x_frac * usable_w).clamp(0.0, pg.width_pt.max(0.0));
    let y_pt = (vm + y_frac * usable_h).clamp(0.0, pg.height_pt.max(0.0));
    Some((page_idx, x_pt, y_pt))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn line_col_roundtrip_utf8_and_crlf() {
        let src = "= Héllo\r\nα + β = γ\nlast";
        assert_eq!(line_col_to_byte(src, 1, 1), 0);
        // '='(0), ' '(1), 'H'(2), 'é'(3..5), 'l'(5)
        assert_eq!(line_col_to_byte(src, 1, 4), 3);
        assert_eq!(line_col_to_byte(src, 1, 5), 5);
        assert_eq!(byte_to_line_col(src, 0), (1, 1));

        // Line 2 starts right after "\r\n" (bytes 0..10: `= H` (3) + `é` (2) + `llo` (3) + `\r\n` (2) = 10)
        let l2 = line_col_to_byte(src, 2, 1);
        assert_eq!(&src[l2..l2 + 2], "α");
        assert_eq!(byte_to_line_col(src, l2), (2, 1));

        // Col 5 on line 2 is `β` (chars: 'α', ' ', '+', ' ', 'β')
        let beta = line_col_to_byte(src, 2, 5);
        assert_eq!(&src[beta..beta + 2], "β");
        assert_eq!(byte_to_line_col(src, beta), (2, 5));

        // Out-of-bounds clamps safely.
        assert_eq!(line_col_to_byte(src, 99, 10), src.len());
        assert_eq!(line_col_to_byte(src, 0, 1), 0);
    }

    #[test]
    fn wire_diag_maps_to_byte_range() {
        let src = "#let x = 1\n#unknown_var + 2\n";
        let d = types::Diag {
            severity: "error".into(),
            message: "unknown variable: unknown_var".into(),
            hints: vec!["did you mean x?".into()],
            file: None,
            line: 2,
            col: 2,
            end_line: 2,
            end_col: 13,
        };
        let mapped = wire_diag_to_typst_diag(src, &d);
        assert_eq!(mapped.severity, DiagSeverity::Error);
        assert_eq!(mapped.file, "");
        assert_eq!(&src[mapped.range.clone()], "unknown_var");
        assert_eq!(mapped.hints, vec!["did you mean x?"]);
    }

    #[test]
    fn bidirectional_jump_respects_pagebreaks() {
        let src = "= Page 1\nFirst paragraph\n#pagebreak()\n= Page 2\nSecond paragraph\n";
        let pages = vec![
            TypstPage {
                index: 0,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from("<svg/>"),
            },
            TypstPage {
                index: 1,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from("<svg/>"),
            },
        ];
        let p2_idx = src.find("= Page 2").unwrap();
        let (pg, _x, _y) = estimate_cursor_position(src, &pages, p2_idx, &[]).unwrap();
        assert_eq!(pg, 1);

        let clicked = estimate_source_offset(src, &pages, 1, 100.0, 120.0, &[]).unwrap();
        assert!(clicked >= src.find("#pagebreak()").unwrap());
    }
}
