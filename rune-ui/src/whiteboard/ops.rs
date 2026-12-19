//! Atomic Whiteboard board mutation operations & Yjs commit helpers.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/ops.ts` while preserving every frozen
//! seam function (`add_card`, `move_cards`, `delete_selection`, `add_frame`, `add_link`,
//! `add_ink_stroke`).
//!
//! All user-initiated edits:
//! 1. Capture a pre-mutation 5-map snapshot into `OpenBoardState.undo_stack` (max 100 steps).
//! 2. Commit via `doc_sync::transact_local(..., DocOrigin::Owner, ...)` (chunked at 60 writes /
//!    30 KiB to stay under the RPC frame limit, matching `ops.ts` `chunked`).
//! 3. Immediately refresh `OpenBoardState.board` & `yjs_revision` via `store::sync_from_yjs`.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::Tx;
use yrs::{Any, Array, Map, TransactionMut};

use crate::app::State;
use crate::doc_sync::{self, DocOrigin};

use super::binding::{
    card_to_wb_card, card_to_wb_source, decode_wb_board, drag_end, frame_to_wb_frame,
    ink_stroke_to_wb_stroke, link_to_wb_link, plain, push_wb_version, resize_membership,
    seed_meta_if_empty, write_wb_card, write_wb_frame, write_wb_link, write_wb_stroke, WbMaps,
};
use super::geom::riders_of_moved;
use super::model::{
    now_ms, truncate_chars, ulid, CanvasBg, Card, CardSnap, Frame, FrameColour, InkStroke, Link,
    LinkArrow, LinkStyle, MarkState, WbCard, WbCardState, WbSource, WbStroke, WbVersion,
    CARD_TITLE_MAX, FRAME_TITLE_MAX, LINK_LABEL_MAX, STICKY_MAX,
};
use super::store;
use super::undo;

/// Maximum writes per chunked Yjs transaction (`canvas/ops.ts` `CHUNK_WRITES`).
pub const CHUNK_WRITES: usize = 60;
/// Maximum payload bytes per chunked ink/bulk transaction (`canvas/ops.ts` `CHUNK_BYTES`).
pub const CHUNK_BYTES: usize = 30_000;
/// Default offset applied when duplicating cards/frames.
pub const DUPLICATE_OFFSET: f64 = 28.0;

/// Execute a chunked local `yrs` transaction with pre-initialized [`WbMaps`] and immediately
/// sync `OpenBoardState` from the mutated `yrs::Doc`.
fn commit_doc<F>(
    s: &mut State,
    doc_id: &str,
    origin: DocOrigin,
    record_undo: bool,
    f: F,
    tx: &mut Tx,
) -> bool
where
    F: FnOnce(&WbMaps, &mut TransactionMut<'_>),
{
    if record_undo {
        undo::record_before_mutation(s, doc_id);
    }

    let Some(maps) = doc_sync::with_doc(s, doc_id, WbMaps::of) else {
        return false;
    };

    let changed = doc_sync::transact_local(
        s,
        doc_id,
        origin,
        |txn| {
            seed_meta_if_empty(&maps, txn, now_ms());
            f(&maps, txn);
        },
        tx,
    );

    store::sync_from_yjs(s, doc_id);
    changed
}

fn next_z(s: &State, doc_id: &str) -> i32 {
    s.whiteboard
        .open
        .get(doc_id)
        .map(|ob| ob.board.max_z().saturating_add(1))
        .unwrap_or(1)
}

fn min_z(s: &State, doc_id: &str) -> i32 {
    s.whiteboard
        .open
        .get(doc_id)
        .map(|ob| ob.board.min_z())
        .unwrap_or(0)
}

// ============================================================================
// Frozen seam operations
// ============================================================================

/// Add a new card to `doc_id` (`ops.ts` `addCard`).
/// Assigns a fresh ULID if `card.id` is empty and places it above the highest z-index if `card.z == 0`.
pub fn add_card(s: &mut State, doc_id: &str, mut card: Card, tx: &mut Tx) {
    if card.id.is_empty() {
        card.id = ulid();
    }
    if card.z == 0 {
        card.z = next_z(s, doc_id);
    }
    card.title = truncate_chars(&card.title, CARD_TITLE_MAX);
    if matches!(card.kind, super::model::CardKind::Sticky) {
        card.body = truncate_chars(&card.body, STICKY_MAX);
    }

    let wb_card = card_to_wb_card(&card, "owner", now_ms());
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            write_wb_card(maps, txn, &wb_card);
        },
        tx,
    );
    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.cards.insert(card.id.clone(), card);
        }
    }
}

/// Move `ids` (cards and/or frames) by `(dx, dy)`, updating frame containment (`binding::drag_end`)
/// and translating any free ink strokes riding on moved cards (`geom::riders_of_moved`).
pub fn move_cards(s: &mut State, doc_id: &str, ids: &[String], dx: f64, dy: f64, tx: &mut Tx) {
    if ids.is_empty() || (dx.abs() < 1e-6 && dy.abs() < 1e-6) {
        return;
    }

    let (card_ids, frame_ids) = match s.whiteboard.open.get(doc_id) {
        Some(ob) => {
            let mut cs = BTreeSet::new();
            let mut fs = BTreeSet::new();
            for id in ids {
                if ob.board.cards.contains_key(id) {
                    cs.insert(id.clone());
                } else if ob.board.frames.contains_key(id) {
                    fs.insert(id.clone());
                }
            }
            (cs, fs)
        }
        None => return,
    };

    move_items(s, doc_id, &card_ids, &frame_ids, dx, dy, tx);
}

/// Delete all currently selected cards, frames, and links on `doc_id` (`ops.ts` `archiveCards` /
/// `removeFrame` / `removeLink`).
///
/// Matches React semantics:
/// - Selected cards are archived (`state = "archived"`, hidden from canvas, preserved for undo)
///   and any links referencing them are removed; anchored ink strokes on archived cards are hidden.
/// - Selected frames are removed from `frames` and their member cards have `frame` cleared.
/// - Selected links are removed from `links`.
pub fn delete_selection(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let (sel_cards, sel_frames, sel_links, board_snap) = match s.whiteboard.open.get(doc_id) {
        Some(ob) => (
            ob.selected_cards.clone(),
            ob.selected_frames.clone(),
            ob.selected_links.clone(),
            ob.board.clone(),
        ),
        None => return,
    };

    if sel_cards.is_empty() && sel_frames.is_empty() && sel_links.is_empty() {
        return;
    }

    // Collect links attached to any deleted card as well as explicitly selected links.
    let mut links_to_delete: BTreeSet<String> = sel_links;
    for link in board_snap.links.values() {
        if sel_cards.contains(&link.from_id) || sel_cards.contains(&link.to_id) {
            links_to_delete.insert(link.id.clone());
        }
    }

    // Collect cards whose parent frame is being removed (and are not themselves deleted).
    let mut cards_to_unframe: Vec<String> = Vec::new();
    for card in board_snap.cards.values() {
        if !sel_cards.contains(&card.id)
            && card
                .frame_id
                .as_deref()
                .is_some_and(|fid| sel_frames.contains(fid))
        {
            cards_to_unframe.push(card.id.clone());
        }
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for cid in &sel_cards {
                maps.set_field(txn, "cards", cid, "state", Some(Any::from("archived")));
            }
            for fid in &sel_frames {
                maps.delete(txn, "frames", fid);
            }
            for cid in &cards_to_unframe {
                maps.set_field(txn, "cards", cid, "frame", None);
            }
            for lid in &links_to_delete {
                maps.delete(txn, "links", lid);
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for cid in &sel_cards {
                ob.board.cards.remove(cid);
            }
            for fid in &sel_frames {
                ob.board.frames.remove(fid);
            }
            for cid in &cards_to_unframe {
                if let Some(c) = ob.board.cards.get_mut(cid) {
                    c.frame_id = None;
                }
            }
            for lid in &links_to_delete {
                ob.board.links.remove(lid);
            }
        }
    }

    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        if ob
            .inspector_card
            .as_deref()
            .is_some_and(|id| sel_cards.contains(id))
        {
            ob.inspector_card = None;
        }
        if ob
            .hovered_card
            .as_deref()
            .is_some_and(|id| sel_cards.contains(id))
        {
            ob.hovered_card = None;
        }
    }
}

/// Add a new frame to `doc_id` and adopt any loose cards whose center lies inside it (`ops.ts` `addFrame`).
pub fn add_frame(s: &mut State, doc_id: &str, mut frame: Frame, tx: &mut Tx) {
    if frame.id.is_empty() {
        frame.id = ulid();
    }
    frame.title = truncate_chars(&frame.title, FRAME_TITLE_MAX);
    frame.z = super::binding::FRAME_Z;

    let adopted: Vec<String> = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| resize_membership(&ob.board, &frame.id, frame.rect()).adopted)
        .unwrap_or_default();

    let wb_frame = frame_to_wb_frame(&frame, "owner");
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            write_wb_frame(maps, txn, &wb_frame);
            for cid in &adopted {
                maps.set_field(
                    txn,
                    "cards",
                    cid,
                    "frame",
                    Some(Any::from(wb_frame.id.as_str())),
                );
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for cid in &adopted {
                if let Some(c) = ob.board.cards.get_mut(cid) {
                    c.frame_id = Some(frame.id.clone());
                }
            }
            ob.board.frames.insert(frame.id.clone(), frame);
        }
    }
}

/// Add a link between two cards on `doc_id` (`ops.ts` `addLink`). Ignores self-links.
pub fn add_link(s: &mut State, doc_id: &str, mut link: Link, tx: &mut Tx) {
    if link.from_id.is_empty() || link.to_id.is_empty() || link.from_id == link.to_id {
        return;
    }
    if link.id.is_empty() {
        link.id = ulid();
    }
    if let Some(label) = &mut link.label {
        *label = truncate_chars(label, LINK_LABEL_MAX);
    }

    let wb_link = link_to_wb_link(&link, "owner");
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            write_wb_link(maps, txn, &wb_link);
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.links.insert(link.id.clone(), link);
        }
    }
}

/// Commit a completed freehand ink stroke to `doc_id`, automatically anchoring it to a card when
/// ≥ 60% of its path lies inside that card (`ink/anchor.ts` + `ops.ts` `addStroke`).
pub fn add_ink_stroke(s: &mut State, doc_id: &str, mut stroke: InkStroke, tx: &mut Tx) {
    if stroke.points.is_empty() {
        return;
    }
    if stroke.id.is_empty() {
        stroke.id = ulid();
    }

    let wb_stroke = {
        let board = match s.whiteboard.open.get(doc_id) {
            Some(ob) => ob.board.clone(),
            None => return,
        };
        let wb_opt = doc_sync::with_doc(s, doc_id, decode_wb_board);
        ink_stroke_to_wb_stroke(&stroke, &board, wb_opt.as_ref(), "owner", now_ms())
    };

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            write_wb_stroke(maps, txn, &wb_stroke);
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.ink.insert(stroke.id.clone(), stroke);
        }
    }
}

// ============================================================================
// Extended board mutations (`canvas/ops.ts` full parity)
// ============================================================================

/// Add a full-fidelity `WB_SCHEMA = 1` [`WbCard`] (supports all 14 card kinds).
pub fn add_wb_card(s: &mut State, doc_id: &str, mut card: WbCard, tx: &mut Tx) {
    if card.id.is_empty() {
        card.id = ulid();
    }
    if card.z == 0 {
        card.z = next_z(s, doc_id) as i64;
    }
    card.title = truncate_chars(&card.title, CARD_TITLE_MAX);
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            write_wb_card(maps, txn, &card);
        },
        tx,
    );
}

/// Move a batch of cards and frames by `(dx, dy)`, applying `binding::drag_end` frame membership
/// updates and translating any free ink strokes riding on moved cards.
pub fn move_items(
    s: &mut State,
    doc_id: &str,
    card_ids: &BTreeSet<String>,
    frame_ids: &BTreeSet<String>,
    dx: f64,
    dy: f64,
    tx: &mut Tx,
) {
    if (card_ids.is_empty() && frame_ids.is_empty()) || (dx.abs() < 1e-6 && dy.abs() < 1e-6) {
        return;
    }

    let (writes, rider_strokes) = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let writes = drag_end(&ob.board, card_ids, frame_ids, dx, dy);
        let moved_cards_all: BTreeSet<String> = writes.cards.iter().map(|c| c.id.clone()).collect();
        let riders = if let Some(wb) = doc_sync::with_doc(s, doc_id, decode_wb_board) {
            let anchored_stroke_ids: BTreeSet<String> = wb
                .ink
                .iter()
                .filter(|(_, st)| st.card.is_some())
                .map(|(id, _)| id.clone())
                .collect();
            let rider_ids = riders_of_moved(&ob.board, &moved_cards_all, &anchored_stroke_ids);
            rider_ids
                .into_iter()
                .filter_map(|(sid, _cid)| {
                    let mut st = wb.ink.get(&sid)?.clone();
                    st.o[0] += dx;
                    st.o[1] += dy;
                    st.bb[0] += dx;
                    st.bb[1] += dy;
                    Some(st)
                })
                .collect::<Vec<WbStroke>>()
        } else {
            Vec::new()
        };
        (writes, riders)
    };

    if writes.cards.is_empty() && writes.frames.is_empty() && rider_strokes.is_empty() {
        return;
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for fm in &writes.frames {
                maps.set_field(txn, "frames", &fm.id, "x", Some(Any::from(fm.x)));
                maps.set_field(txn, "frames", &fm.id, "y", Some(Any::from(fm.y)));
            }
            for cm in &writes.cards {
                maps.set_field(txn, "cards", &cm.id, "x", Some(Any::from(cm.x)));
                maps.set_field(txn, "cards", &cm.id, "y", Some(Any::from(cm.y)));
                if let Some(frame_change) = &cm.frame {
                    maps.set_field(
                        txn,
                        "cards",
                        &cm.id,
                        "frame",
                        frame_change.as_deref().map(Any::from),
                    );
                }
            }
            for st in &rider_strokes {
                write_wb_stroke(maps, txn, st);
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for fm in &writes.frames {
                if let Some(f) = ob.board.frames.get_mut(&fm.id) {
                    f.x = fm.x;
                    f.y = fm.y;
                }
            }
            for cm in &writes.cards {
                if let Some(c) = ob.board.cards.get_mut(&cm.id) {
                    c.x = cm.x;
                    c.y = cm.y;
                    if let Some(frame_change) = &cm.frame {
                        c.frame_id = frame_change.clone();
                    }
                }
            }
        }
    }
}

/// Resize a card to `(x, y, w, h)`, marking `sized = true` and clearing auto-`fit` (`ops.ts` `resizeCard`).
pub fn resize_card(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    tx: &mut Tx,
) {
    let w = w.max(80.0);
    let h = h.max(48.0);
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            maps.set_field(txn, "cards", card_id, "x", Some(Any::from(x)));
            maps.set_field(txn, "cards", card_id, "y", Some(Any::from(y)));
            maps.set_field(txn, "cards", card_id, "w", Some(Any::from(w)));
            maps.set_field(txn, "cards", card_id, "h", Some(Any::from(h)));
            maps.set_field(txn, "cards", card_id, "sized", Some(Any::Bool(true)));
            maps.set_field(txn, "cards", card_id, "fit", None);
        },
        tx,
    );

    if !committed {
        if let Some(c) = s
            .whiteboard
            .open
            .get_mut(doc_id)
            .and_then(|ob| ob.board.cards.get_mut(card_id))
        {
            c.x = x;
            c.y = y;
            c.w = w;
            c.h = h;
        }
    }
}

/// Update an existing card's title, geometry, colour, frame, or content body/kind.
pub fn update_card(s: &mut State, doc_id: &str, mut card: Card, tx: &mut Tx) {
    card.title = truncate_chars(&card.title, CARD_TITLE_MAX);
    if matches!(card.kind, super::model::CardKind::Sticky) {
        card.body = truncate_chars(&card.body, STICKY_MAX);
    }

    let prev = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.board.cards.get(&card.id).cloned());
    let content_changed = prev
        .as_ref()
        .is_none_or(|p| p.body != card.body || p.kind != card.kind);
    let (wb_kind, wb_source, rune_kind) = card_to_wb_source(&card);
    let version = WbVersion {
        source: wb_source,
        at: now_ms(),
        by: "owner".to_owned(),
        note: match &card.kind {
            super::model::CardKind::Image { caption, .. } if !caption.is_empty() => {
                Some(caption.clone())
            }
            _ => None,
        },
    };

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            if maps.entry(txn, "cards", &card.id).is_none() {
                let fresh = card_to_wb_card(&card, "owner", now_ms());
                write_wb_card(maps, txn, &fresh);
                return;
            }
            maps.set_field(txn, "cards", &card.id, "x", Some(Any::from(card.x)));
            maps.set_field(txn, "cards", &card.id, "y", Some(Any::from(card.y)));
            maps.set_field(txn, "cards", &card.id, "w", Some(Any::from(card.w)));
            maps.set_field(txn, "cards", &card.id, "h", Some(Any::from(card.h)));
            maps.set_field(txn, "cards", &card.id, "z", Some(Any::from(card.z as f64)));
            maps.set_field(
                txn,
                "cards",
                &card.id,
                "title",
                Some(Any::from(card.title.as_str())),
            );
            maps.set_field(
                txn,
                "cards",
                &card.id,
                "colour",
                card.colour.map(|c| Any::from(c.to_yjs_str())),
            );
            maps.set_field(
                txn,
                "cards",
                &card.id,
                "frame",
                card.frame_id.as_deref().map(Any::from),
            );
            if content_changed {
                maps.set_field(
                    txn,
                    "cards",
                    &card.id,
                    "kind",
                    Some(Any::from(wb_kind.as_str())),
                );
                maps.set_field(
                    txn,
                    "cards",
                    &card.id,
                    "rune_kind",
                    rune_kind.as_deref().map(Any::from),
                );
                // Stickies update in-place (matching `ops.ts` `setSticky`); other kinds push a new version.
                if wb_kind.in_place() {
                    if let Some(arr) = maps.card_versions(txn, &card.id) {
                        let len = arr.len(txn);
                        if len > 0 {
                            arr.remove(txn, len - 1);
                        }
                        arr.push_back(txn, plain(&version));
                    } else {
                        push_wb_version(maps, txn, &card.id, &version);
                    }
                } else {
                    push_wb_version(maps, txn, &card.id, &version);
                }
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.cards.insert(card.id.clone(), card);
        }
    }
}

/// Update a sticky card's text in place (truncated to `STICKY_MAX = 280` chars, `ops.ts` `setSticky`).
pub fn set_sticky(s: &mut State, doc_id: &str, card_id: &str, text: &str, tx: &mut Tx) {
    let body = truncate_chars(text, STICKY_MAX);
    let version = WbVersion {
        source: WbSource::Sticky { text: body.clone() },
        at: now_ms(),
        by: "owner".to_owned(),
        note: None,
    };

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            if let Some(arr) = maps.card_versions(txn, card_id) {
                let len = arr.len(txn);
                if len > 0 {
                    arr.remove(txn, len - 1);
                }
                arr.push_back(txn, plain(&version));
            } else {
                push_wb_version(maps, txn, card_id, &version);
            }
        },
        tx,
    );

    if !committed {
        if let Some(c) = s
            .whiteboard
            .open
            .get_mut(doc_id)
            .and_then(|ob| ob.board.cards.get_mut(card_id))
        {
            c.body = body;
        }
    }
}

/// Append a new [`WbVersion`] to a card and clear any `placeholder` (`ops.ts` `pushVersion`).
pub fn push_version(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    source: WbSource,
    note: Option<String>,
    tx: &mut Tx,
) {
    let version = WbVersion {
        source,
        at: now_ms(),
        by: "owner".to_owned(),
        note,
    };
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            push_wb_version(maps, txn, card_id, &version);
            maps.set_field(txn, "cards", card_id, "placeholder", None);
        },
        tx,
    );
}

/// Dim or un-dim cards (`state = "dimmed"` | `"active"`, `ops.ts` `dimCards`).
pub fn dim_cards(s: &mut State, doc_id: &str, ids: &[String], dimmed: bool, tx: &mut Tx) {
    if ids.is_empty() {
        return;
    }
    let st = if dimmed {
        WbCardState::Dimmed.as_str()
    } else {
        WbCardState::Live.as_str()
    };
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for id in ids {
                maps.set_field(txn, "cards", id, "state", Some(Any::from(st)));
            }
        },
        tx,
    );
}

/// Archive cards (`state = "archived"`, `ops.ts` `archiveCards`).
pub fn archive_cards(s: &mut State, doc_id: &str, ids: &[String], tx: &mut Tx) {
    if ids.is_empty() {
        return;
    }
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for id in ids {
                maps.set_field(txn, "cards", id, "state", Some(Any::from("archived")));
            }
        },
        tx,
    );
}

/// Restore archived cards (`state = "active"`, `ops.ts` `restoreCards`).
pub fn restore_cards(s: &mut State, doc_id: &str, ids: &[String], tx: &mut Tx) {
    if ids.is_empty() {
        return;
    }
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for id in ids {
                maps.set_field(txn, "cards", id, "state", Some(Any::from("active")));
            }
        },
        tx,
    );
}

/// Resize a frame and update card frame memberships (`binding::resize_membership`, `ops.ts` `resizeFrame`).
pub fn resize_frame(
    s: &mut State,
    doc_id: &str,
    frame_id: &str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    tx: &mut Tx,
) {
    let w = w.max(120.0);
    let h = h.max(80.0);
    let membership = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| resize_membership(&ob.board, frame_id, [x, y, w, h]))
        .unwrap_or_default();

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            maps.set_field(txn, "frames", frame_id, "x", Some(Any::from(x)));
            maps.set_field(txn, "frames", frame_id, "y", Some(Any::from(y)));
            maps.set_field(txn, "frames", frame_id, "w", Some(Any::from(w)));
            maps.set_field(txn, "frames", frame_id, "h", Some(Any::from(h)));
            for cid in &membership.adopted {
                maps.set_field(txn, "cards", cid, "frame", Some(Any::from(frame_id)));
            }
            for cid in &membership.released {
                maps.set_field(txn, "cards", cid, "frame", None);
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            if let Some(f) = ob.board.frames.get_mut(frame_id) {
                f.x = x;
                f.y = y;
                f.w = w;
                f.h = h;
            }
            for cid in &membership.adopted {
                if let Some(c) = ob.board.cards.get_mut(cid) {
                    c.frame_id = Some(frame_id.to_owned());
                }
            }
            for cid in &membership.released {
                if let Some(c) = ob.board.cards.get_mut(cid) {
                    c.frame_id = None;
                }
            }
        }
    }
}

/// Update a frame's title and/or colour (`ops.ts` `patchFrame`).
pub fn patch_frame(
    s: &mut State,
    doc_id: &str,
    frame_id: &str,
    title: Option<&str>,
    colour: Option<FrameColour>,
    tx: &mut Tx,
) {
    let clean_title = title.map(|t| truncate_chars(t, FRAME_TITLE_MAX));
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            if let Some(t) = &clean_title {
                maps.set_field(txn, "frames", frame_id, "title", Some(Any::from(t.as_str())));
            }
            if let Some(c) = colour {
                maps.set_field(
                    txn,
                    "frames",
                    frame_id,
                    "colour",
                    Some(Any::from(c.to_yjs_str())),
                );
            }
        },
        tx,
    );

    if !committed {
        if let Some(f) = s
            .whiteboard
            .open
            .get_mut(doc_id)
            .and_then(|ob| ob.board.frames.get_mut(frame_id))
        {
            if let Some(t) = clean_title {
                f.title = t;
            }
            if let Some(c) = colour {
                f.colour = c;
            }
        }
    }
}

/// Remove a frame and clear `frame` on every card that belonged to it (`ops.ts` `removeFrame`).
pub fn remove_frame(s: &mut State, doc_id: &str, frame_id: &str, tx: &mut Tx) {
    let members: Vec<String> = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| {
            ob.board
                .cards
                .values()
                .filter(|c| c.frame_id.as_deref() == Some(frame_id))
                .map(|c| c.id.clone())
                .collect()
        })
        .unwrap_or_default();

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            maps.delete(txn, "frames", frame_id);
            for cid in &members {
                maps.set_field(txn, "cards", cid, "frame", None);
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.frames.remove(frame_id);
            for cid in &members {
                if let Some(c) = ob.board.cards.get_mut(cid) {
                    c.frame_id = None;
                }
            }
        }
    }

    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_frames.remove(frame_id);
    }
}

/// Delete a single link by id (`ops.ts` `removeLink`).
pub fn delete_link(s: &mut State, doc_id: &str, link_id: &str, tx: &mut Tx) {
    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            maps.delete(txn, "links", link_id);
        },
        tx,
    );
    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.board.links.remove(link_id);
        }
    }
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_links.remove(link_id);
    }
}

/// Patch a link's label, style, and/or arrowhead (`ops.ts` `patchLink`).
pub fn patch_link(
    s: &mut State,
    doc_id: &str,
    link_id: &str,
    label: Option<Option<&str>>,
    style: Option<LinkStyle>,
    arrow: Option<LinkArrow>,
    tx: &mut Tx,
) {
    let clean_label = label.map(|opt| {
        opt.map(|l| truncate_chars(l, LINK_LABEL_MAX))
            .filter(|l| !l.is_empty())
    });

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            if let Some(lbl) = &clean_label {
                maps.set_field(txn, "links", link_id, "label", lbl.as_deref().map(Any::from));
            }
            if let Some(st) = style {
                maps.set_field(txn, "links", link_id, "style", Some(Any::from(st.as_str())));
            }
            if let Some(ar) = arrow {
                maps.set_field(txn, "links", link_id, "arrow", Some(Any::from(ar.as_str())));
            }
        },
        tx,
    );

    if !committed {
        if let Some(l) = s
            .whiteboard
            .open
            .get_mut(doc_id)
            .and_then(|ob| ob.board.links.get_mut(link_id))
        {
            if let Some(lbl) = clean_label {
                l.label = lbl;
            }
        }
    }
}

/// Commit a batch of ink strokes, chunked by [`CHUNK_WRITES`] and [`CHUNK_BYTES`] (`ops.ts` `chunked`).
pub fn add_ink_strokes(s: &mut State, doc_id: &str, strokes: Vec<InkStroke>, tx: &mut Tx) {
    if strokes.is_empty() {
        return;
    }
    undo::record_before_mutation(s, doc_id);

    let wb_strokes: Vec<WbStroke> = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let wb_opt = doc_sync::with_doc(s, doc_id, decode_wb_board);
        let at = now_ms();
        strokes
            .iter()
            .filter(|st| !st.points.is_empty())
            .map(|st| {
                let mut s_copy = st.clone();
                if s_copy.id.is_empty() {
                    s_copy.id = ulid();
                }
                ink_stroke_to_wb_stroke(&s_copy, &ob.board, wb_opt.as_ref(), "owner", at)
            })
            .collect()
    };

    let Some(maps) = doc_sync::with_doc(s, doc_id, WbMaps::of) else {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for mut st in strokes {
                if st.id.is_empty() {
                    st.id = ulid();
                }
                ob.board.ink.insert(st.id.clone(), st);
            }
        }
        return;
    };

    let mut i = 0;
    while i < wb_strokes.len() {
        let start = i;
        let mut bytes = 0usize;
        while i < wb_strokes.len() && (i - start) < CHUNK_WRITES {
            let sz = wb_strokes[i].pts.len() + 128;
            if i > start && bytes + sz > CHUNK_BYTES {
                break;
            }
            bytes += sz;
            i += 1;
        }
        let batch = &wb_strokes[start..i];
        doc_sync::transact_local(
            s,
            doc_id,
            DocOrigin::Owner,
            |txn| {
                seed_meta_if_empty(&maps, txn, now_ms());
                for st in batch {
                    write_wb_stroke(&maps, txn, st);
                }
            },
            tx,
        );
    }
    store::sync_from_yjs(s, doc_id);
}

/// Erase ink strokes by ID and clean up any marks that no longer reference any live stroke
/// (`ops.ts` `eraseStrokes`).
pub fn erase_ink_strokes(s: &mut State, doc_id: &str, stroke_ids: &[String], tx: &mut Tx) {
    if stroke_ids.is_empty() {
        return;
    }
    let doomed: BTreeSet<&str> = stroke_ids.iter().map(String::as_str).collect();

    // Find marks affected by erasing these strokes.
    let mut marks_to_delete = Vec::new();
    let mut marks_to_trim: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(wb) = doc_sync::with_doc(s, doc_id, decode_wb_board) {
        for (mid, mark) in &wb.marks {
            if mark.strokes.iter().any(|sid| doomed.contains(sid.as_str())) {
                let remaining: Vec<String> = mark
                    .strokes
                    .iter()
                    .filter(|sid| !doomed.contains(sid.as_str()))
                    .cloned()
                    .collect();
                if remaining.is_empty() {
                    marks_to_delete.push(mid.clone());
                } else {
                    marks_to_trim.push((mid.clone(), remaining));
                }
            }
        }
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for sid in stroke_ids {
                maps.delete(txn, "ink", sid);
            }
            for mid in &marks_to_delete {
                maps.delete(txn, "marks", mid);
            }
            for (mid, remaining) in &marks_to_trim {
                maps.set_field(txn, "marks", mid, "strokes", Some(plain(remaining)));
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for sid in stroke_ids {
                ob.board.ink.remove(sid);
            }
        }
    }
}

/// Pin or unpin a mark (`state = "pinned"` | `"answered"`, `ops.ts` `pinMark`).
pub fn pin_mark(s: &mut State, doc_id: &str, mark_id: &str, pinned: bool, tx: &mut Tx) {
    let state = if pinned {
        MarkState::Pinned.as_str()
    } else {
        MarkState::Answered.as_str()
    };
    commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            maps.set_field(txn, "marks", mark_id, "state", Some(Any::from(state)));
        },
        tx,
    );
}

/// Change the canvas background pattern (`meta.bg`, `ops.ts` `setBg`, non-undoable).
pub fn set_bg(s: &mut State, doc_id: &str, bg: CanvasBg, tx: &mut Tx) {
    commit_doc(
        s,
        doc_id,
        DocOrigin::Local,
        false,
        |maps, txn| {
            maps.set_meta(txn, "bg", Any::from(bg.as_str()));
        },
        tx,
    );
}

/// Record snapshot metadata (`card.snap`, `ops.ts` `setSnap`, non-undoable local metadata).
pub fn set_snap(s: &mut State, doc_id: &str, card_id: &str, snap: CardSnap, tx: &mut Tx) {
    commit_doc(
        s,
        doc_id,
        DocOrigin::Local,
        false,
        |maps, txn| {
            maps.set_field(txn, "cards", card_id, "snap", Some(plain(&snap)));
        },
        tx,
    );
}

/// Bring `ids` to the top of the z-order, preserving their relative stacking order.
pub fn bring_to_front(s: &mut State, doc_id: &str, ids: &[String], tx: &mut Tx) {
    if ids.is_empty() {
        return;
    }
    let ordered: Vec<(String, i32)> = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let mut items: Vec<&Card> = ids
            .iter()
            .filter_map(|id| ob.board.cards.get(id))
            .collect();
        items.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
        let base = ob.board.max_z();
        items
            .into_iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), base.saturating_add(i as i32 + 1)))
            .collect()
    };
    if ordered.is_empty() {
        return;
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for (id, z) in &ordered {
                maps.set_field(txn, "cards", id, "z", Some(Any::from(*z as f64)));
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for (id, z) in ordered {
                if let Some(c) = ob.board.cards.get_mut(&id) {
                    c.z = z;
                }
            }
        }
    }
}

/// Send `ids` to the back of the z-order, preserving their relative stacking order.
pub fn send_to_back(s: &mut State, doc_id: &str, ids: &[String], tx: &mut Tx) {
    if ids.is_empty() {
        return;
    }
    let ordered: Vec<(String, i32)> = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let mut items: Vec<&Card> = ids
            .iter()
            .filter_map(|id| ob.board.cards.get(id))
            .collect();
        items.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
        let n = items.len() as i32;
        let base = min_z(s, doc_id).saturating_sub(n);
        items
            .into_iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), base.saturating_add(i as i32)))
            .collect()
    };
    if ordered.is_empty() {
        return;
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for (id, z) in &ordered {
                maps.set_field(txn, "cards", id, "z", Some(Any::from(*z as f64)));
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for (id, z) in ordered {
                if let Some(c) = ob.board.cards.get_mut(&id) {
                    c.z = z;
                }
            }
        }
    }
}

/// Duplicate all currently selected cards and frames offset by `(DUPLICATE_OFFSET, DUPLICATE_OFFSET)`,
/// remapping internal links and frame memberships between the duplicated items, and select the
/// newly created copies. Returns the new card IDs.
pub fn duplicate_selection(s: &mut State, doc_id: &str, tx: &mut Tx) -> Vec<String> {
    let (sel_cards, sel_frames, board_snap, wb_opt) = match s.whiteboard.open.get(doc_id) {
        Some(ob) => (
            ob.selected_cards.clone(),
            ob.selected_frames.clone(),
            ob.board.clone(),
            doc_sync::with_doc(s, doc_id, decode_wb_board),
        ),
        None => return Vec::new(),
    };

    if sel_cards.is_empty() && sel_frames.is_empty() {
        return Vec::new();
    }

    // Include member cards of any selected frame.
    let mut cards_to_clone = sel_cards.clone();
    for card in board_snap.cards.values() {
        if card
            .frame_id
            .as_deref()
            .is_some_and(|fid| sel_frames.contains(fid))
        {
            cards_to_clone.insert(card.id.clone());
        }
    }

    let mut frame_remap: BTreeMap<String, String> = BTreeMap::new();
    let mut new_frames: Vec<(Frame, super::model::WbFrame)> = Vec::new();
    for fid in &sel_frames {
        let Some(fr) = board_snap.frames.get(fid) else {
            continue;
        };
        let new_id = ulid();
        frame_remap.insert(fid.clone(), new_id.clone());
        let mut cloned_f = fr.clone();
        cloned_f.id = new_id.clone();
        cloned_f.x += DUPLICATE_OFFSET;
        cloned_f.y += DUPLICATE_OFFSET;
        let mut wb_f = wb_opt
            .as_ref()
            .and_then(|wb| wb.frames.get(fid).cloned())
            .unwrap_or_else(|| frame_to_wb_frame(&cloned_f, "owner"));
        wb_f.id = new_id;
        wb_f.x = cloned_f.x;
        wb_f.y = cloned_f.y;
        wb_f.by = "owner".to_owned();
        new_frames.push((cloned_f, wb_f));
    }

    let mut card_remap: BTreeMap<String, String> = BTreeMap::new();
    let mut new_cards: Vec<(Card, WbCard)> = Vec::new();
    let mut z_cursor = board_snap.max_z();
    let at = now_ms();

    for cid in &cards_to_clone {
        let Some(card) = board_snap.cards.get(cid) else {
            continue;
        };
        let new_id = ulid();
        z_cursor = z_cursor.saturating_add(1);
        card_remap.insert(cid.clone(), new_id.clone());

        let mapped_frame = card
            .frame_id
            .as_ref()
            .and_then(|fid| frame_remap.get(fid).cloned())
            .or_else(|| card.frame_id.clone());

        let mut cloned_c = card.clone();
        cloned_c.id = new_id.clone();
        cloned_c.x += DUPLICATE_OFFSET;
        cloned_c.y += DUPLICATE_OFFSET;
        cloned_c.z = z_cursor;
        cloned_c.frame_id = mapped_frame.clone();

        let mut wb_c = wb_opt
            .as_ref()
            .and_then(|wb| wb.cards.get(cid).cloned())
            .unwrap_or_else(|| card_to_wb_card(&cloned_c, "owner", at));
        wb_c.id = new_id;
        wb_c.x = cloned_c.x;
        wb_c.y = cloned_c.y;
        wb_c.z = z_cursor as i64;
        wb_c.frame = mapped_frame;
        wb_c.by = "owner".to_owned();
        new_cards.push((cloned_c, wb_c));
    }

    // Clone any links whose endpoints are both in the duplicated card set.
    let mut new_links: Vec<(Link, super::model::WbLink)> = Vec::new();
    for link in board_snap.links.values() {
        if let (Some(nf), Some(nt)) = (card_remap.get(&link.from_id), card_remap.get(&link.to_id)) {
            let new_id = ulid();
            let mut cloned_l = link.clone();
            cloned_l.id = new_id.clone();
            cloned_l.from_id = nf.clone();
            cloned_l.to_id = nt.clone();
            let mut wb_l = wb_opt
                .as_ref()
                .and_then(|wb| wb.links.get(&link.id).cloned())
                .unwrap_or_else(|| link_to_wb_link(&cloned_l, "owner"));
            wb_l.id = new_id;
            wb_l.from = nf.clone();
            wb_l.to = nt.clone();
            wb_l.by = "owner".to_owned();
            new_links.push((cloned_l, wb_l));
        }
    }

    let committed = commit_doc(
        s,
        doc_id,
        DocOrigin::Owner,
        true,
        |maps, txn| {
            for (_, wb_f) in &new_frames {
                write_wb_frame(maps, txn, wb_f);
            }
            for (_, wb_c) in &new_cards {
                write_wb_card(maps, txn, wb_c);
            }
            for (_, wb_l) in &new_links {
                write_wb_link(maps, txn, wb_l);
            }
        },
        tx,
    );

    if !committed {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            for (f, _) in &new_frames {
                ob.board.frames.insert(f.id.clone(), f.clone());
            }
            for (c, _) in &new_cards {
                ob.board.cards.insert(c.id.clone(), c.clone());
            }
            for (l, _) in &new_links {
                ob.board.links.insert(l.id.clone(), l.clone());
            }
        }
    }

    let new_card_ids: Vec<String> = new_cards.iter().map(|(c, _)| c.id.clone()).collect();
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards = new_card_ids.iter().cloned().collect();
        ob.selected_frames = new_frames.iter().map(|(f, _)| f.id.clone()).collect();
        ob.selected_links.clear();
    }
    new_card_ids
}

/// Undo the last local mutation on `doc_id` (convenience wrapper over [`undo::undo`]).
pub fn undo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    undo::undo(s, doc_id, tx)
}

/// Redo the last undone local mutation on `doc_id` (convenience wrapper over [`undo::redo`]).
pub fn redo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    undo::redo(s, doc_id, tx)
}
