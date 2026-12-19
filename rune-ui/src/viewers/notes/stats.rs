//! Note document statistics & date/time formatting (`components/notes/NoteStats.ts`).
//!
//! Frozen seam: `NoteStats { pub words: usize, pub chars: usize, pub read_minutes: usize }`.
//! Computes CJK-aware word count, character counts (with/without spaces), paragraph count,
//! reading time (225 WPM), and relative/absolute timestamp helpers.

use yrs::types::xml::XmlOut;
use yrs::{ReadTxn, Transact as _, Xml as _, XmlFragment as _};

use crate::viewers::editor::blocks::{DocBlock, DocBlockKind};

/// Reading speed assumed for note reading-time estimates (words per minute).
pub const READING_WPM: usize = 225;

/// Frozen seam (`CONTRACT.md`): core note metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoteStats {
    pub words: usize,
    pub chars: usize,
    pub read_minutes: usize,
}

/// Extended document metrics rendered in the note header badge tooltip, outline footer,
/// and status footer bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DetailedNoteStats {
    pub words: usize,
    pub chars: usize,
    pub chars_no_spaces: usize,
    pub paragraphs: usize,
    pub read_minutes: usize,
}

impl From<DetailedNoteStats> for NoteStats {
    fn from(d: DetailedNoteStats) -> Self {
        Self {
            words: d.words,
            chars: d.chars,
            read_minutes: d.read_minutes,
        }
    }
}

/// Returns `true` for CJK ideographs, Hiragana, Katakana, and Hangul syllables so each
/// character counts as a word, matching `NoteStats.ts`.
#[inline]
fn is_cjk(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3040..=0x309F   // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7AF // Hangul Syllables
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x2A6DF // CJK Extension B
    )
}

/// CJK-aware word counter matching `countWords()` in `NoteStats.ts`.
pub fn count_words(text: &str) -> usize {
    let mut words = 0usize;
    let mut in_latin_word = false;

    for ch in text.chars() {
        if is_cjk(ch) {
            if in_latin_word {
                words += 1;
                in_latin_word = false;
            }
            words += 1;
        } else if ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}' || ch == '-' {
            if !in_latin_word && ch.is_alphanumeric() {
                in_latin_word = true;
            }
        } else if in_latin_word {
            words += 1;
            in_latin_word = false;
        }
    }
    if in_latin_word {
        words += 1;
    }
    words
}

/// Estimated reading time in minutes (`0` when empty, otherwise `ceil(words / 225)` clamped to >= 1).
pub fn estimate_reading_minutes(words: usize) -> usize {
    if words == 0 {
        0
    } else {
        words.div_ceil(READING_WPM).max(1)
    }
}

/// Compute detailed statistics from plain block texts.
pub fn stats_from_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> DetailedNoteStats {
    let mut words = 0usize;
    let mut chars = 0usize;
    let mut chars_no_spaces = 0usize;
    let mut paragraphs = 0usize;

    for line in lines {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            paragraphs += 1;
        }
        words += count_words(line);
        for ch in line.chars() {
            chars += 1;
            if !ch.is_whitespace() {
                chars_no_spaces += 1;
            }
        }
    }

    DetailedNoteStats {
        words,
        chars,
        chars_no_spaces,
        paragraphs,
        read_minutes: estimate_reading_minutes(words),
    }
}

/// Extract per-block text lines from a `yrs::Doc`'s `"document-store"` XML fragment,
/// skipping frontmatter blocks (matching `NoteStats.ts`).
pub fn extract_fragment_lines(doc: &yrs::Doc) -> Vec<String> {
    let frag = doc.get_or_insert_xml_fragment("document-store");
    let txn = doc.transact();
    let mut out = Vec::new();
    for node in frag.children(&txn) {
        collect_xml_block_lines(&txn, node, &mut out);
    }
    out
}

fn collect_xml_block_lines<T: ReadTxn>(txn: &T, node: XmlOut, out: &mut Vec<String>) {
    match node {
        XmlOut::Element(el) => {
            let tag = el.try_tag();
            match tag.map(|t| &**t) {
                Some("frontmatter") | Some("divider") | Some("horizontalRule") => return,
                Some("blockContainer") | Some("blockGroup") => {
                    for child in el.children(txn) {
                        collect_xml_block_lines(txn, child, out);
                    }
                    return;
                }
                _ => {}
            }
            let mut buf = String::new();
            collect_inline_text(txn, XmlOut::Element(el), &mut buf);
            if !buf.trim().is_empty() {
                out.push(buf);
            }
        }
        XmlOut::Text(t) => {
            let s = crate::viewers::editor::blocks::xml_text_plain(txn, &t);
            if !s.trim().is_empty() {
                out.push(s);
            }
        }
        XmlOut::Fragment(f) => {
            for child in f.children(txn) {
                collect_xml_block_lines(txn, child, out);
            }
        }
    }
}

fn collect_inline_text<T: ReadTxn>(txn: &T, node: XmlOut, buf: &mut String) {
    match node {
        XmlOut::Text(t) => buf.push_str(&crate::viewers::editor::blocks::xml_text_plain(txn, &t)),
        XmlOut::Element(el) => {
            let tag = el.try_tag();
            match tag.map(|t| &**t) {
                Some("frontmatter") => return,
                Some("hardBreak") | Some("br") => {
                    buf.push('\n');
                    return;
                }
                _ => {}
            }
            for child in el.children(txn) {
                collect_inline_text(txn, child, buf);
            }
        }
        XmlOut::Fragment(f) => {
            for child in f.children(txn) {
                collect_inline_text(txn, child, buf);
            }
        }
    }
}

/// Compute detailed stats directly from a live `yrs::Doc`.
pub fn stats_from_doc(doc: &yrs::Doc) -> DetailedNoteStats {
    let lines = extract_fragment_lines(doc);
    stats_from_lines(lines.iter().map(String::as_str))
}

/// Compute detailed stats from decoded editor `DocBlock`s (used as fallback when `yrs::Doc`
/// fragment has not been hydrated yet, e.g. headless fixtures).
pub fn stats_from_blocks(blocks: &[DocBlock]) -> DetailedNoteStats {
    let mut lines: Vec<&str> = Vec::new();
    collect_block_lines(blocks, &mut lines);
    stats_from_lines(lines)
}

fn collect_block_lines<'a>(blocks: &'a [DocBlock], out: &mut Vec<&'a str>) {
    for b in blocks {
        if !matches!(b.kind, DocBlockKind::Frontmatter | DocBlockKind::Divider)
            && !b.text.trim().is_empty()
        {
            out.push(&b.text);
        }
        if !b.children.is_empty() {
            collect_block_lines(&b.children, out);
        }
    }
}

/// Compute detailed stats for `doc_id` from `doc_sync` with editor-block fallback.
pub fn stats_for_doc(s: &crate::app::State, doc_id: &str) -> DetailedNoteStats {
    if let Some(d) = crate::doc_sync::with_doc(s, doc_id, stats_from_doc)
        && (d.words > 0 || d.chars > 0)
    {
        return d;
    }
    if let Some(inst) = s.viewers.editor.docs.get(doc_id) {
        return stats_from_blocks(&inst.blocks);
    }
    DetailedNoteStats::default()
}

/// Format an unsigned integer with comma thousands separators (`1234` -> `"1,234"`).
pub fn fmt_count(n: usize) -> String {
    let raw = n.to_string();
    let len = raw.len();
    if len <= 3 {
        return raw;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Compact badge label: `"1,240 words · 6 min"` or `"0 words"`.
pub fn format_badge_summary(stats: DetailedNoteStats) -> String {
    let w = if stats.words == 1 {
        "1 word".to_owned()
    } else {
        format!("{} words", fmt_count(stats.words))
    };
    if stats.read_minutes == 0 {
        w
    } else {
        format!("{w} · {} min", stats.read_minutes)
    }
}

/// Reading-time label (`"< 1 min read"` / `"1 min read"` / `"N min read"`).
pub fn format_reading_time(stats: DetailedNoteStats) -> String {
    if stats.words == 0 {
        "Empty".to_owned()
    } else if stats.words < READING_WPM / 2 {
        "< 1 min read".to_owned()
    } else {
        format!("{} min read", stats.read_minutes.max(1))
    }
}

/// Relative edited label (`"Edited just now"`, `"Edited 5m ago"`, `"Edited 2d ago"`).
pub fn format_relative_edited(updated_ms: i64, now_ms: u64) -> String {
    if updated_ms <= 0 {
        return String::new();
    }
    let rel = crate::composer_meta::money::ago(updated_ms as u64, now_ms);
    format!("Edited {rel}")
}

/// Local `HH:MM` clock label for snapshot timestamps.
pub fn hhmm_local(epoch_ms: i64) -> String {
    let lt = rune::LocalTime::at(epoch_ms);
    format!("{:02}:{:02}", lt.hour, lt.minute)
}

/// Full local date/time string (`"Dec 19, 2026, 17:42"`).
pub fn full_at(epoch_ms: i64) -> String {
    let lt = rune::LocalTime::at(epoch_ms);
    let mon = month_short(lt.month);
    format!(
        "{mon} {}, {}, {:02}:{:02}",
        lt.day, lt.year, lt.hour, lt.minute
    )
}

/// Local calendar day header (`"Today"`, `"Yesterday"`, `"Dec 19"` or `"Dec 19, 2025"`).
pub fn day_heading(epoch_ms: i64, now_ms: i64) -> String {
    let lt = rune::LocalTime::at(epoch_ms);
    let now = rune::LocalTime::at(now_ms);
    let day_diff = calendar_day_ordinal(now.year, now.month, now.day)
        - calendar_day_ordinal(lt.year, lt.month, lt.day);
    if day_diff == 0 {
        "Today".to_owned()
    } else if day_diff == 1 {
        "Yesterday".to_owned()
    } else if lt.year == now.year {
        format!("{} {}", month_short(lt.month), lt.day)
    } else {
        format!("{} {}, {}", month_short(lt.month), lt.day, lt.year)
    }
}

/// Gregorian civil day number (Howard Hinnant's algorithm) for exact local calendar day diffs.
pub(crate) fn calendar_day_ordinal(year: i32, month: u32, day: u32) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "—",
    }
}
