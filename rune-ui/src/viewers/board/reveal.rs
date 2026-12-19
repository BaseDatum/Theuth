//! Live agent drawing reveal & deep-link anchor reveal (`Reveal.tsx`, Design 71 M7).
//!
//! Tracks newly arriving top-level block IDs while an agent draws onto a live board,
//! renders the sticky `"theuth is drawing · <section>"` badge, and implements
//! deep-link reveal (`?section=` / `?anchor=`) including auto-expanding collapsed
//! enclosing sections and scrolling/pinning the target.
//!
//! Owned by lane `viewer-board`.

use std::collections::BTreeSet;

use rune::{el, row, text, Cx, El, TextStyle, Tx};

use crate::app::State;
use crate::theme::tok;

use super::anchors::{format_anchor, parse_anchor_loose, Anchor};
use super::blocks::{memoized_blocks, plain_text, BlockKind, DocBlock};
use super::live::{ensure_locate, to_locate};
use super::sections::toc_of;

/// Per-board reveal & deep-link pulse state.
#[derive(Clone, Debug, Default)]
pub struct RevealState {
    /// True once the initial snapshot's block IDs have been seeded as baseline.
    pub seeded: bool,
    /// All top-level block IDs observed so far.
    pub seen: BTreeSet<String>,
    /// Block IDs that arrived after the initial baseline (live-drawn blocks).
    pub risen: BTreeSet<String>,
    /// Most recently arrived block ID, used to label the drawing badge's section.
    pub last_fresh: Option<String>,
    /// Deep-linked block/section/anchor ID currently highlighted.
    pub pulse_target: Option<String>,
    /// Explicit override when an agent is known to be editing this board.
    pub agent_drawing: bool,
}

impl RevealState {
    /// Record `blocks` from the current Yjs revision, returning any newly arrived IDs.
    pub fn sync_blocks(&mut self, blocks: &[DocBlock]) -> Vec<String> {
        let ids: Vec<String> = blocks.iter().map(|b| b.id.clone()).collect();
        if !self.seeded {
            if !ids.is_empty() {
                self.seeded = true;
                for id in ids {
                    self.seen.insert(id);
                }
            }
            return Vec::new();
        }
        let fresh = fresh_ids(&self.seen, &ids);
        for id in &fresh {
            self.seen.insert(id.clone());
            self.risen.insert(id.clone());
        }
        if let Some(last) = fresh.last() {
            self.last_fresh = Some(last.clone());
        }
        fresh
    }
}

/// Return block IDs in `next` that were not present in `prev` (`freshIds` in `Reveal.tsx`).
pub fn fresh_ids(prev: &BTreeSet<String>, next: &[String]) -> Vec<String> {
    next.iter()
        .filter(|id| !prev.contains(*id))
        .cloned()
        .collect()
}

/// Find the `##` section heading title enclosing `target_id` (or the last `##` heading if `None`).
pub fn drawing_section_title(blocks: &[DocBlock], target_id: Option<&str>) -> Option<String> {
    let mut current: Option<String> = None;
    for b in blocks {
        if let BlockKind::Heading { level: 2, content } = &b.kind {
            let t = plain_text(content).trim().to_owned();
            if !t.is_empty() {
                current = Some(t);
            }
        }
        if let Some(tid) = target_id {
            if b.id == tid {
                return current;
            }
        }
    }
    current
}

/// Heuristic check for whether an agent is actively writing to `doc_id`.
pub fn is_agent_drawing(s: &State, doc_id: &str) -> bool {
    if let Some(ui) = s.viewers.board.by_doc.get(doc_id) {
        if ui.reveal.agent_drawing {
            return true;
        }
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id) {
        for peer in ch.awareness.peers.values() {
            if peer.cursor_block.is_some()
                && (peer.name.eq_ignore_ascii_case("theuth")
                    || peer.name.to_ascii_lowercase().contains("agent"))
            {
                return true;
            }
        }
    }
    false
}

/// Render the M7 sticky top-right `"theuth is drawing · <section>"` pill when active.
pub fn view_drawing_badge(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    section: Option<&str>,
) -> Option<El> {
    if !is_agent_drawing(s, doc_id) {
        return None;
    }
    let t = tok(cx);
    let label = match section.map(str::trim).filter(|v| !v.is_empty()) {
        Some(sec) => format!("theuth is drawing · {sec}"),
        None => "theuth is drawing".to_owned(),
    };

    Some(
        row()
            .key(format!("board-drawing-badge-{doc_id}"))
            .items_center()
            .gap(7.0)
            .px(11.0)
            .py(5.0)
            .radius(9999.0)
            .fill(t.bg_elevated)
            .border(1.0, t.border_default)
            .shadow(4.0, 12.0, t.fg_primary.alpha(0.08))
            .child(el().size(6.0, 6.0).radius(9999.0).fill(t.fg_accent))
            .child(
                text(label)
                    .font(TextStyle::new(11.5, 500.0).lh(15.0).mono())
                    .color(t.fg_secondary)
                    .max_w(260.0)
                    .truncate(),
            ),
    )
}

/// Frozen public seam: reveal a deep-linked section, block, or code anchor inside `doc_id`.
///
/// Expands any collapsed enclosing `##` section, pins code anchors in the side pane
/// (fetching live working-tree lines if needed), records the reveal pulse target, and
/// scrolls the target element into view.
pub fn reveal_anchor(s: &mut State, doc_id: &str, anchor: &str, tx: &mut Tx) {
    let trimmed = anchor.trim();
    if trimmed.is_empty() {
        return;
    }

    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();

    // Expand any collapsed enclosing `##` section for a direct block/heading ID.
    let target_block_id = trimmed.strip_prefix('#').unwrap_or(trimmed);
    let toc = toc_of(&blocks);
    if let Some(entry) = toc.iter().find(|e| e.id == target_block_id) {
        let ui = s.viewers.board.ui_mut(doc_id);
        if let Some(ref sec_id) = entry.section_id {
            ui.collapsed.remove(sec_id);
        }
        ui.active_section = Some(entry.id.clone());
        ui.reveal.pulse_target = Some(entry.id.clone());
        tx.scroll_key_to(format!("board-block-{}", entry.id), 48.0);
        return;
    }

    // Check if `target_block_id` is a non-heading block inside a collapsed section.
    if let Some(sec_id) = enclosing_section_of(&blocks, target_block_id) {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.collapsed.remove(&sec_id);
        ui.reveal.pulse_target = Some(target_block_id.to_owned());
        tx.scroll_key_to(format!("board-block-{target_block_id}"), 64.0);
        return;
    }

    // Otherwise parse as a code or block anchor (`code:path#L10-L20`, `path#L10`, `#id`).
    if let Some(parsed) = parse_anchor_loose(trimmed) {
        let formatted = format_anchor(&parsed);
        match &parsed {
            Anchor::Block { id } => {
                if let Some(sec_id) = enclosing_section_of(&blocks, id) {
                    s.viewers.board.ui_mut(doc_id).collapsed.remove(&sec_id);
                }
                let ui = s.viewers.board.ui_mut(doc_id);
                ui.reveal.pulse_target = Some(id.clone());
                ui.active_anchor = Some(formatted);
                tx.scroll_key_to(format!("board-block-{id}"), 64.0);
            }
            Anchor::Code { .. } => {
                if let Some(req) = to_locate(&parsed) {
                    ensure_locate(s, doc_id, formatted.clone(), req);
                }
                let ui = s.viewers.board.ui_mut(doc_id);
                ui.anchors.pin(parsed, formatted.clone(), None);
                ui.side_pane_open = true;
                ui.active_anchor = Some(formatted.clone());
                ui.reveal.pulse_target = Some(formatted);
            }
        }
    } else {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.reveal.pulse_target = Some(target_block_id.to_owned());
        tx.scroll_into_view(format!("board-block-{target_block_id}"));
    }
}

fn enclosing_section_of(blocks: &[DocBlock], block_id: &str) -> Option<String> {
    let mut cur_sec: Option<String> = None;
    for b in blocks {
        if matches!(b.kind, BlockKind::Heading { level: 2, .. }) {
            cur_sec = Some(b.id.clone());
        }
        if block_contains_id(b, block_id) {
            return cur_sec;
        }
    }
    None
}

fn block_contains_id(block: &DocBlock, id: &str) -> bool {
    if block.id == id {
        return true;
    }
    block.children.iter().any(|c| block_contains_id(c, id))
}
