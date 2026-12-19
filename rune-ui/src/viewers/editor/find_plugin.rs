//! Document block search matcher, replace engine, and highlight span builder.
//!
//! Ports `crates/desktop/ui/src/components/editor/findPlugin.ts`.
//! Owned by lane `viewer-editor-chrome`.

use std::collections::BTreeMap;
use std::ops::Range;

use rune::{Span, Tx};
use yrs::types::xml::XmlOut;
use yrs::{GetString as _, ReadTxn, Text as _, Xml as _, XmlElementRef, XmlFragment as _, XmlTextPrelim};

use crate::app::State;
use crate::doc_sync::DocOrigin;
use crate::theme::Tok;

use super::blocks::DocBlock;

/// Maximum selection length automatically prefilled into the find query on `⌘F`.
pub const MAX_PREFILL_LENGTH: usize = 200;

/// Yjs XML fragment name matching `crates/document/src/lib.rs` (`FRAGMENT`).
const DOCUMENT_STORE_FRAGMENT: &str = "document-store";

/// A single match span in UTF-8 byte coordinates `[start, end)` within a block's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub block_id: String,
    pub start: usize,
    pub end: usize,
}

/// Unicode word character predicate matching `/[\p{L}\p{N}_]/u` in `findPlugin.ts`.
#[inline]
pub fn is_word_char(ch: char) -> bool {
    ch.is_alphabetic() || ch.is_numeric() || ch == '_'
}

/// Pure string matcher returning non-overlapping UTF-8 `[start, end)` byte ranges within `text`.
///
/// - Non-overlapping left-to-right scan: searching `"aa"` in `"aaaa"` yields `(0, 2)` and `(2, 4)`.
/// - Handles length-changing Unicode case folding (e.g. `İ` → `i\u{0307}`) without drifting byte
///   offsets or splitting UTF-8 code points.
/// - `whole_word` enforces Unicode letter/number/underscore boundaries on edges that are themselves
///   word characters.
pub fn find_matches_in_text(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<(usize, usize)> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();

    if case_sensitive {
        let mut search_from = 0usize;
        while search_from < text.len() && text.len() - search_from >= query.len() {
            let Some(rel) = text[search_from..].find(query) else {
                break;
            };
            let orig_start = search_from + rel;
            let orig_end = orig_start + query.len();

            if whole_word && !check_whole_word_boundaries(text, orig_start, orig_end) {
                search_from = next_char_boundary(text, orig_start);
                continue;
            }

            out.push((orig_start, orig_end));
            search_from = orig_end;
        }
        return out;
    }

    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }

    // Build folded haystack alongside per-byte maps back into `text`'s UTF-8 byte coordinates.
    let mut haystack = String::with_capacity(text.len());
    let mut start_map: Vec<usize> = Vec::with_capacity(text.len());
    let mut end_map: Vec<usize> = Vec::with_capacity(text.len());

    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        let folded: String = ch.to_lowercase().collect();
        haystack.push_str(&folded);
        for _ in 0..folded.len() {
            start_map.push(orig_start);
            end_map.push(orig_end);
        }
    }

    let mut search_from = 0usize;
    let mut last_orig_end = 0usize;

    while search_from < haystack.len() && haystack.len() - search_from >= needle.len() {
        let Some(rel) = haystack[search_from..].find(&needle) else {
            break;
        };
        let found = search_from + rel;
        let match_end = found + needle.len();
        let orig_start = start_map[found];
        let orig_end = end_map[match_end - 1];

        // Guard against overlapping in original coordinates (possible with multi-byte folds).
        if orig_start < last_orig_end {
            search_from = next_char_boundary(&haystack, found);
            continue;
        }

        if whole_word && !check_whole_word_boundaries(text, orig_start, orig_end) {
            search_from = next_char_boundary(&haystack, found);
            continue;
        }

        out.push((orig_start, orig_end));
        last_orig_end = orig_end;
        search_from = match_end;
    }

    out
}

#[inline]
fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let step = s[idx..].chars().next().map_or(1, char::len_utf8);
    (idx + step).min(s.len())
}

#[inline]
fn check_whole_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let first_ch = text[start..].chars().next();
    let last_ch = text[..end].chars().next_back();
    let prev_ch = text[..start].chars().next_back();
    let next_ch = text[end..].chars().next();

    let left_ok = first_ch.is_none_or(|c| !is_word_char(c))
        || prev_ch.is_none_or(|c| !is_word_char(c));
    let right_ok = last_ch.is_none_or(|c| !is_word_char(c))
        || next_ch.is_none_or(|c| !is_word_char(c));
    left_ok && right_ok
}

/// Find all non-overlapping matches of `query` across a document's block tree in pre-order.
///
/// Matches never cross block boundaries. Consumed by both `find_bar` and `viewer-editor-core`
/// for inline match highlighting.
pub fn find_matches(
    blocks: &[DocBlock],
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<FindMatch> {
    if query.is_empty() || blocks.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    collect_matches_recursive(blocks, query, case_sensitive, whole_word, &mut matches);
    matches
}

fn collect_matches_recursive(
    blocks: &[DocBlock],
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    out: &mut Vec<FindMatch>,
) {
    for block in blocks {
        if !block.text.is_empty() {
            for (start, end) in
                find_matches_in_text(&block.text, query, case_sensitive, whole_word)
            {
                out.push(FindMatch {
                    block_id: block.id.clone(),
                    start,
                    end,
                });
            }
        }
        if !block.children.is_empty() {
            collect_matches_recursive(&block.children, query, case_sensitive, whole_word, out);
        }
    }
}

/// Wrap an arbitrary signed index modulo `length`, returning `None` when `length == 0`.
pub fn wrap_index(index: isize, length: usize) -> Option<usize> {
    if length == 0 {
        return None;
    }
    let len = length as isize;
    Some((((index % len) + len) % len) as usize)
}

/// Pick the first match at or after `(anchor_block_id, anchor_byte_offset)` in document order,
/// wrapping to `0` if all matches precede the anchor.
pub fn nearest_match_index(
    matches: &[FindMatch],
    anchor_block_id: Option<&str>,
    anchor_byte_offset: usize,
    blocks: &[DocBlock],
) -> usize {
    if matches.is_empty() {
        return 0;
    }
    let Some(anchor_id) = anchor_block_id else {
        return 0;
    };

    let mut order: BTreeMap<&str, usize> = BTreeMap::new();
    fn index_blocks<'a>(blocks: &'a [DocBlock], map: &mut BTreeMap<&'a str, usize>) {
        for b in blocks {
            let idx = map.len();
            map.insert(b.id.as_str(), idx);
            if !b.children.is_empty() {
                index_blocks(&b.children, map);
            }
        }
    }
    index_blocks(blocks, &mut order);

    let Some(&anchor_ord) = order.get(anchor_id) else {
        return 0;
    };

    matches
        .iter()
        .position(|m| {
            let m_ord = order.get(m.block_id.as_str()).copied().unwrap_or(usize::MAX);
            m_ord > anchor_ord || (m_ord == anchor_ord && m.start >= anchor_byte_offset)
        })
        .unwrap_or(0)
}

/// Format the match status label inside the find bar (`""`, `"No results"`, or `"3 of 12"`).
pub fn format_match_count(query: &str, match_count: usize, active_index: usize) -> String {
    if query.is_empty() {
        return String::new();
    }
    if match_count == 0 {
        return "No results".to_owned();
    }
    let shown = if active_index < match_count {
        active_index + 1
    } else {
        1
    };
    format!("{shown} of {match_count}")
}

/// Extract a clean single-line prefill query from the editor's current selection.
/// Returns `None` for empty, whitespace-only, multi-line, or overly long selections.
pub fn extract_prefill_selection(selected_text: &str) -> Option<String> {
    if selected_text.is_empty()
        || selected_text.contains('\n')
        || selected_text.contains('\r')
    {
        return None;
    }
    if selected_text.trim().is_empty() {
        return None;
    }
    if selected_text.chars().count() > MAX_PREFILL_LENGTH {
        return None;
    }
    Some(selected_text.to_owned())
}

/// Return all `(byte_range, is_active)` highlight spans for a single block.
///
/// Consumed by `viewer-editor-core` to paint match decorations in block text.
pub fn match_spans_for_block(
    matches: &[FindMatch],
    active_index: usize,
    block_id: &str,
) -> Vec<(Range<usize>, bool)> {
    matches
        .iter()
        .enumerate()
        .filter(|(_, m)| m.block_id == block_id)
        .map(|(idx, m)| (m.start..m.end, idx == active_index))
        .collect()
}

/// Build ready-to-apply `rune::Span` highlight decorations for a single block:
/// - Active match: highlighted in `accent` (`t.fg_accent`) with high-contrast inverse text.
/// - Other matches: highlighted in `accent/25` (`t.fg_accent.alpha(0.25)`).
pub fn highlight_spans_for_block(
    matches: &[FindMatch],
    active_index: usize,
    block_id: &str,
    t: &Tok,
) -> Vec<Span> {
    matches
        .iter()
        .enumerate()
        .filter(|(_, m)| m.block_id == block_id)
        .map(|(idx, m)| {
            if idx == active_index {
                Span::new(m.start, m.end)
                    .bg(t.fg_accent, 1.5)
                    .color(t.fg_inverse)
            } else {
                Span::new(m.start, m.end).bg(t.fg_accent.alpha(0.25), 1.5)
            }
        })
        .collect()
}

/// Replace a single match inside `blocks`, returning `(true, new_block_text)` if applied.
pub fn replace_match_in_blocks(
    blocks: &mut [DocBlock],
    m: &FindMatch,
    replacement: &str,
) -> Option<String> {
    for block in blocks.iter_mut() {
        if block.id == m.block_id {
            if m.start <= m.end
                && m.end <= block.text.len()
                && block.text.is_char_boundary(m.start)
                && block.text.is_char_boundary(m.end)
            {
                block.text.replace_range(m.start..m.end, replacement);
                return Some(block.text.clone());
            }
            return None;
        }
        if !block.children.is_empty()
            && let Some(updated) = replace_match_in_blocks(&mut block.children, m, replacement)
        {
            return Some(updated);
        }
    }
    None
}

/// Replace every match in `blocks` in reverse order within each block so earlier byte offsets
/// remain valid. Returns `(replaced_count, vec_of_(block_id, new_text))`.
pub fn replace_all_in_blocks(
    blocks: &mut [DocBlock],
    matches: &[FindMatch],
    replacement: &str,
) -> (usize, Vec<(String, String)>) {
    if matches.is_empty() {
        return (0, Vec::new());
    }

    let mut per_block: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    for m in matches {
        per_block
            .entry(m.block_id.as_str())
            .or_default()
            .push((m.start, m.end));
    }

    let mut replaced_count = 0usize;
    let mut updated: Vec<(String, String)> = Vec::new();
    apply_replacements_recursive(
        blocks,
        &per_block,
        replacement,
        &mut replaced_count,
        &mut updated,
    );
    (replaced_count, updated)
}

fn apply_replacements_recursive(
    blocks: &mut [DocBlock],
    per_block: &BTreeMap<&str, Vec<(usize, usize)>>,
    replacement: &str,
    replaced_count: &mut usize,
    updated: &mut Vec<(String, String)>,
) {
    for block in blocks.iter_mut() {
        if let Some(ranges) = per_block.get(block.id.as_str()) {
            let mut sorted = ranges.clone();
            sorted.sort_by(|a, b| b.0.cmp(&a.0));
            let mut touched = false;
            for (start, end) in sorted {
                if start <= end
                    && end <= block.text.len()
                    && block.text.is_char_boundary(start)
                    && block.text.is_char_boundary(end)
                {
                    block.text.replace_range(start..end, replacement);
                    *replaced_count += 1;
                    touched = true;
                }
            }
            if touched {
                updated.push((block.id.clone(), block.text.clone()));
            }
        }
        if !block.children.is_empty() {
            apply_replacements_recursive(
                &mut block.children,
                per_block,
                replacement,
                replaced_count,
                updated,
            );
        }
    }
}

/// Find a block by `block_id` anywhere in the tree (read-only).
pub(super) fn find_block<'a>(blocks: &'a [DocBlock], block_id: &str) -> Option<&'a DocBlock> {
    for b in blocks {
        if b.id == block_id {
            return Some(b);
        }
        if !b.children.is_empty()
            && let Some(found) = find_block(&b.children, block_id)
        {
            return Some(found);
        }
    }
    None
}

/// Find a block by `block_id` anywhere in the tree (mutable).
pub(super) fn find_block_mut<'a>(
    blocks: &'a mut [DocBlock],
    block_id: &str,
) -> Option<&'a mut DocBlock> {
    for b in blocks.iter_mut() {
        if b.id == block_id {
            return Some(b);
        }
        if !b.children.is_empty()
            && let Some(found) = find_block_mut(&mut b.children, block_id)
        {
            return Some(found);
        }
    }
    None
}

/// Sync updated `(block_id, new_text)` pairs into the document's live `yrs` `"document-store"`
/// `XmlFragment` in a single atomic `DocOrigin::Owner` transaction (preserving single-step undo).
pub(super) fn sync_blocks_text_to_yjs(
    s: &mut State,
    doc_id: &str,
    updates: Vec<(String, String)>,
    tx: &mut Tx,
) {
    if updates.is_empty() {
        return;
    }
    let Some(frag) = crate::doc_sync::with_doc(s, doc_id, |doc| {
        doc.get_or_insert_xml_fragment(DOCUMENT_STORE_FRAGMENT)
    }) else {
        return;
    };

    let by_id: BTreeMap<String, String> = updates.into_iter().collect();
    crate::doc_sync::transact_local(
        s,
        doc_id,
        DocOrigin::Owner,
        move |txn| {
            let children: Vec<XmlOut> = frag.children(txn).collect();
            for node in children {
                rewrite_block_text_in_xml(txn, node, &by_id);
            }
        },
        tx,
    );
}

fn rewrite_block_text_in_xml(
    txn: &mut yrs::TransactionMut<'_>,
    node: XmlOut,
    by_id: &BTreeMap<String, String>,
) {
    let XmlOut::Element(el) = node else {
        return;
    };

    if el.try_tag().is_some_and(|t| &**t == "blockContainer")
        && let Some(id) = el.get_attribute(txn, "id").map(|v| v.to_string(txn))
        && let Some(new_text) = by_id.get(&id)
    {
        replace_container_content_text(txn, &el, new_text);
    }

    let children: Vec<XmlOut> = el.children(txn).collect();
    for child in children {
        rewrite_block_text_in_xml(txn, child, by_id);
    }
}

fn replace_container_content_text(
    txn: &mut yrs::TransactionMut<'_>,
    container: &XmlElementRef,
    new_text: &str,
) {
    let children: Vec<XmlOut> = container.children(txn).collect();
    for child in children {
        let XmlOut::Element(content) = child else {
            continue;
        };
        if content.try_tag().is_some_and(|t| &**t == "blockGroup") {
            continue;
        }
        let first_text = content.children(txn).find_map(|c| match c {
            XmlOut::Text(t) => Some(t),
            _ => None,
        });
        if let Some(t) = first_text {
            let old_len = yrs::Text::len(&t, txn);
            if old_len > 0 {
                yrs::Text::remove_range(&t, txn, 0, old_len);
            }
            if !new_text.is_empty() {
                yrs::Text::insert(&t, txn, 0, new_text);
            }
        } else {
            content.push_back(txn, XmlTextPrelim::new(new_text));
        }
        return;
    }
}
