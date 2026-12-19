//! Local Whiteboard undo/redo history stack (max 100 steps).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/undo.ts`.
//!
//! Because Yjs CRDT state merges are monotonic (re-applying an older V1 update cannot roll back
//! newer edits), each history entry stores a compact serialized snapshot of the 5 undoable maps
//! (`cards`, `links`, `frames`, `ink`, `marks`, matching `UNDO_MAPS` in `undo.ts` — never `meta`
//! or `aliases`). Undo and redo compute an entry-level diff against the live `yrs::Doc` and
//! emit forward CRDT mutations via `doc_sync::transact_local(..., DocOrigin::Owner, ...)`,
//! chunked so large restores stay under the RPC frame budget.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeMap;

use base64::Engine as _;
use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::doc_sync::{self, DocOrigin};

use super::binding::{
    board_from_wb, decode_wb_board, write_wb_card, write_wb_frame, write_wb_link, write_wb_mark,
    write_wb_stroke, WbMaps,
};
use super::model::{
    Board, BoxRect, WbBoard, WbCard, WbFrame, WbLink, WbMark, WbMeta, WbStroke,
};

/// Maximum number of local undo/redo steps retained per open board.
pub const MAX_UNDO_STEPS: usize = 100;

/// Transaction meta key grouping multi-chunk writes as one undo step (`canvas/undo.ts`).
pub const GROUP_META_KEY: &str = "wb-group";

/// The 5 maps tracked by local undo/redo (matching `canvas/undo.ts`; `meta` & `aliases` excluded).
pub const UNDO_MAPS: [&str; 5] = ["cards", "links", "frames", "ink", "marks"];

/// Maximum entries written per chunked Yjs transaction during undo/redo restore.
const RESTORE_CHUNK_WRITES: usize = 60;

/// Frozen per-board undo/redo history stack stored in `OpenBoardState.undo_stack`.
#[derive(Clone, Debug, Default)]
pub struct UndoHistory {
    pub undo_snapshots: Vec<Vec<u8>>,
    pub redo_snapshots: Vec<Vec<u8>>,
}

impl UndoHistory {
    pub fn can_undo(&self) -> bool {
        !self.undo_snapshots.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_snapshots.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_snapshots.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_snapshots.len()
    }

    /// Push a pre-mutation snapshot onto the undo stack, capping at [`MAX_UNDO_STEPS`] and
    /// clearing the redo stack.
    pub fn push_undo(&mut self, snapshot: Vec<u8>) {
        if self.undo_snapshots.last().is_some_and(|last| last == &snapshot) {
            return;
        }
        self.undo_snapshots.push(snapshot);
        if self.undo_snapshots.len() > MAX_UNDO_STEPS {
            let overflow = self.undo_snapshots.len() - MAX_UNDO_STEPS;
            self.undo_snapshots.drain(0..overflow);
        }
        self.redo_snapshots.clear();
    }

    /// Push a snapshot onto the redo stack, capping at [`MAX_UNDO_STEPS`].
    pub fn push_redo(&mut self, snapshot: Vec<u8>) {
        self.redo_snapshots.push(snapshot);
        if self.redo_snapshots.len() > MAX_UNDO_STEPS {
            let overflow = self.redo_snapshots.len() - MAX_UNDO_STEPS;
            self.redo_snapshots.drain(0..overflow);
        }
    }

    /// Clear both stacks (e.g. on board close or reset).
    pub fn clear(&mut self) {
        self.undo_snapshots.clear();
        self.redo_snapshots.clear();
    }
}

// ============================================================================
// Serializable 5-map snapshot payload
// ============================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StrokeSnap {
    id: String,
    /// Base64-encoded 6-byte LE packed point buffer.
    pts_b64: String,
    n: u32,
    o: [f64; 2],
    bb: BoxRect,
    tool: String,
    colour: String,
    width: f64,
    p: u8,
    card: Option<String>,
    ver: Option<u32>,
    cs: Option<[f64; 2]>,
    at: i64,
    by: String,
}

impl From<&WbStroke> for StrokeSnap {
    fn from(s: &WbStroke) -> Self {
        Self {
            id: s.id.clone(),
            pts_b64: base64::engine::general_purpose::STANDARD.encode(&s.pts),
            n: s.n,
            o: s.o,
            bb: s.bb,
            tool: s.tool.clone(),
            colour: s.colour.clone(),
            width: s.width,
            p: s.p,
            card: s.card.clone(),
            ver: s.ver,
            cs: s.cs,
            at: s.at,
            by: s.by.clone(),
        }
    }
}

impl StrokeSnap {
    fn to_wb_stroke(&self) -> WbStroke {
        let pts = base64::engine::general_purpose::STANDARD
            .decode(&self.pts_b64)
            .unwrap_or_default();
        WbStroke {
            id: self.id.clone(),
            pts,
            n: self.n,
            o: self.o,
            bb: self.bb,
            tool: self.tool.clone(),
            colour: self.colour.clone(),
            width: self.width,
            p: self.p,
            card: self.card.clone(),
            ver: self.ver,
            cs: self.cs,
            at: self.at,
            by: self.by.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct BoardUndoSnapshot {
    cards: BTreeMap<String, WbCard>,
    links: BTreeMap<String, WbLink>,
    frames: BTreeMap<String, WbFrame>,
    ink: BTreeMap<String, StrokeSnap>,
    marks: BTreeMap<String, WbMark>,
}

impl BoardUndoSnapshot {
    fn from_wb(wb: &WbBoard) -> Self {
        Self {
            cards: wb.cards.clone(),
            links: wb.links.clone(),
            frames: wb.frames.clone(),
            ink: wb
                .ink
                .iter()
                .map(|(k, v)| (k.clone(), StrokeSnap::from(v)))
                .collect(),
            marks: wb.marks.clone(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if let Ok(snap) = serde_json::from_slice::<Self>(bytes) {
            return Some(snap);
        }
        let board = serde_json::from_slice::<Board>(bytes).ok()?;
        let fallback_bytes = capture_board_fallback(&board);
        serde_json::from_slice::<Self>(&fallback_bytes).ok()
    }

    fn into_wb_board(self, meta: WbMeta, aliases: BTreeMap<String, String>) -> WbBoard {
        let ink = self
            .ink
            .into_iter()
            .map(|(k, v)| (k, v.to_wb_stroke()))
            .collect();
        let mark_of = WbBoard::index_marks(&self.marks);
        WbBoard {
            meta,
            cards: self.cards,
            links: self.links,
            frames: self.frames,
            ink,
            marks: self.marks,
            aliases,
            mark_of,
        }
    }
}

/// Capture the 5 undoable maps of `ydoc` as snapshot bytes.
pub fn capture_doc_snapshot(ydoc: &yrs::Doc) -> Vec<u8> {
    let wb = decode_wb_board(ydoc);
    BoardUndoSnapshot::from_wb(&wb).encode()
}

/// Capture the 5 undoable maps of a `Board` fallback (when no `doc_sync` channel is open).
pub fn capture_board_fallback(board: &Board) -> Vec<u8> {
    use super::binding::{card_to_wb_card, frame_to_wb_frame, ink_stroke_to_wb_stroke, link_to_wb_link};
    let mut wb = WbBoard::default();
    for (id, c) in &board.cards {
        wb.cards.insert(id.clone(), card_to_wb_card(c, "owner", 0));
    }
    for (id, f) in &board.frames {
        wb.frames.insert(id.clone(), frame_to_wb_frame(f, "owner"));
    }
    for (id, l) in &board.links {
        wb.links.insert(id.clone(), link_to_wb_link(l, "owner"));
    }
    for (id, st) in &board.ink {
        wb.ink
            .insert(id.clone(), ink_stroke_to_wb_stroke(st, board, None, "owner", 0));
    }
    BoardUndoSnapshot::from_wb(&wb).encode()
}

/// Capture the current state of `doc_id` before a user mutation and push it onto `undo_stack`.
pub fn record_before_mutation(s: &mut State, doc_id: &str) {
    let snap = doc_sync::with_doc(s, doc_id, capture_doc_snapshot).or_else(|| {
        s.whiteboard
            .open
            .get(doc_id)
            .map(|ob| capture_board_fallback(&ob.board))
    });
    if let (Some(bytes), Some(ob)) = (snap, s.whiteboard.open.get_mut(doc_id)) {
        ob.undo_stack.push_undo(bytes);
    }
}

// ============================================================================
// Diff-based CRDT restore (`undo` / `redo`)
// ============================================================================

enum RestoreOp {
    PutCard(WbCard),
    DelCard(String),
    PutFrame(WbFrame),
    DelFrame(String),
    PutLink(WbLink),
    DelLink(String),
    PutStroke(WbStroke),
    DelStroke(String),
    PutMark(WbMark),
    DelMark(String),
}

fn diff_snapshots(current: &BoardUndoSnapshot, target: &BoardUndoSnapshot) -> Vec<RestoreOp> {
    let mut ops = Vec::new();

    for id in current.cards.keys() {
        if !target.cards.contains_key(id) {
            ops.push(RestoreOp::DelCard(id.clone()));
        }
    }
    for (id, c) in &target.cards {
        if current.cards.get(id) != Some(c) {
            ops.push(RestoreOp::PutCard(c.clone()));
        }
    }

    for id in current.frames.keys() {
        if !target.frames.contains_key(id) {
            ops.push(RestoreOp::DelFrame(id.clone()));
        }
    }
    for (id, f) in &target.frames {
        if current.frames.get(id) != Some(f) {
            ops.push(RestoreOp::PutFrame(f.clone()));
        }
    }

    for id in current.links.keys() {
        if !target.links.contains_key(id) {
            ops.push(RestoreOp::DelLink(id.clone()));
        }
    }
    for (id, l) in &target.links {
        if current.links.get(id) != Some(l) {
            ops.push(RestoreOp::PutLink(l.clone()));
        }
    }

    for id in current.ink.keys() {
        if !target.ink.contains_key(id) {
            ops.push(RestoreOp::DelStroke(id.clone()));
        }
    }
    for (id, st) in &target.ink {
        if current.ink.get(id) != Some(st) {
            ops.push(RestoreOp::PutStroke(st.to_wb_stroke()));
        }
    }

    for id in current.marks.keys() {
        if !target.marks.contains_key(id) {
            ops.push(RestoreOp::DelMark(id.clone()));
        }
    }
    for (id, mk) in &target.marks {
        if current.marks.get(id) != Some(mk) {
            ops.push(RestoreOp::PutMark(mk.clone()));
        }
    }

    ops
}

fn apply_restore_ops(s: &mut State, doc_id: &str, ops: &[RestoreOp], tx: &mut Tx) -> bool {
    if ops.is_empty() {
        return false;
    }
    let Some(maps) = doc_sync::with_doc(s, doc_id, WbMaps::of) else {
        return false;
    };

    let mut any_changed = false;
    for chunk in ops.chunks(RESTORE_CHUNK_WRITES) {
        let changed = doc_sync::transact_local(
            s,
            doc_id,
            DocOrigin::Owner,
            |txn| {
                for op in chunk {
                    match op {
                        RestoreOp::PutCard(c) => write_wb_card(&maps, txn, c),
                        RestoreOp::DelCard(id) => maps.delete(txn, "cards", id),
                        RestoreOp::PutFrame(f) => write_wb_frame(&maps, txn, f),
                        RestoreOp::DelFrame(id) => maps.delete(txn, "frames", id),
                        RestoreOp::PutLink(l) => write_wb_link(&maps, txn, l),
                        RestoreOp::DelLink(id) => maps.delete(txn, "links", id),
                        RestoreOp::PutStroke(st) => write_wb_stroke(&maps, txn, st),
                        RestoreOp::DelStroke(id) => maps.delete(txn, "ink", id),
                        RestoreOp::PutMark(mk) => write_wb_mark(&maps, txn, mk),
                        RestoreOp::DelMark(id) => maps.delete(txn, "marks", id),
                    }
                }
            },
            tx,
        );
        any_changed |= changed;
    }
    any_changed
}

fn restore_snapshot(s: &mut State, doc_id: &str, target_bytes: &[u8], tx: &mut Tx) -> bool {
    let Some(target) = BoardUndoSnapshot::decode(target_bytes) else {
        return false;
    };

    if let Some(current_wb) = doc_sync::with_doc(s, doc_id, decode_wb_board) {
        let current = BoardUndoSnapshot::from_wb(&current_wb);
        let ops = diff_snapshots(&current, &target);
        let changed = apply_restore_ops(s, doc_id, &ops, tx);
        super::store::sync_from_yjs(s, doc_id);
        return changed || !ops.is_empty();
    }

    // Fallback when no `doc_sync` channel is open yet: project snapshot directly into `OpenBoardState`.
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        let title = ob.board.title.clone();
        let aliases = ob.board.aliases.clone();
        let wb = target.into_wb_board(WbMeta::default(), aliases);
        ob.board = board_from_wb(&wb, &title);
        return true;
    }
    false
}

/// Undo the most recent local mutation on `doc_id`. Returns `true` if a step was reverted.
pub fn undo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    let target_bytes = match s.whiteboard.open.get_mut(doc_id) {
        Some(ob) => match ob.undo_stack.undo_snapshots.pop() {
            Some(bytes) => bytes,
            None => return false,
        },
        None => return false,
    };

    let current_bytes = doc_sync::with_doc(s, doc_id, capture_doc_snapshot).or_else(|| {
        s.whiteboard
            .open
            .get(doc_id)
            .map(|ob| capture_board_fallback(&ob.board))
    });

    if let (Some(curr), Some(ob)) = (current_bytes, s.whiteboard.open.get_mut(doc_id)) {
        ob.undo_stack.push_redo(curr);
    }

    let ok = restore_snapshot(s, doc_id, &target_bytes, tx);
    prune_selection(s, doc_id);
    ok
}

/// Redo the most recently undone local mutation on `doc_id`. Returns `true` if a step was reapplied.
pub fn redo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    let target_bytes = match s.whiteboard.open.get_mut(doc_id) {
        Some(ob) => match ob.undo_stack.redo_snapshots.pop() {
            Some(bytes) => bytes,
            None => return false,
        },
        None => return false,
    };

    let current_bytes = doc_sync::with_doc(s, doc_id, capture_doc_snapshot).or_else(|| {
        s.whiteboard
            .open
            .get(doc_id)
            .map(|ob| capture_board_fallback(&ob.board))
    });

    if let (Some(curr), Some(ob)) = (current_bytes, s.whiteboard.open.get_mut(doc_id)) {
        ob.undo_stack.undo_snapshots.push(curr);
        if ob.undo_stack.undo_snapshots.len() > MAX_UNDO_STEPS {
            let overflow = ob.undo_stack.undo_snapshots.len() - MAX_UNDO_STEPS;
            ob.undo_stack.undo_snapshots.drain(0..overflow);
        }
    }

    let ok = restore_snapshot(s, doc_id, &target_bytes, tx);
    prune_selection(s, doc_id);
    ok
}

/// Remove any selected/hovered/inspected IDs that no longer exist on the board after undo/redo.
fn prune_selection(s: &mut State, doc_id: &str) {
    let Some(ob) = s.whiteboard.open.get_mut(doc_id) else {
        return;
    };
    let board = &ob.board;
    ob.selected_cards.retain(|id| board.cards.contains_key(id));
    ob.selected_frames.retain(|id| board.frames.contains_key(id));
    ob.selected_links.retain(|id| board.links.contains_key(id));
    if ob
        .hovered_card
        .as_deref()
        .is_some_and(|id| !board.cards.contains_key(id))
    {
        ob.hovered_card = None;
    }
    if ob
        .inspector_card
        .as_deref()
        .is_some_and(|id| !board.cards.contains_key(id))
    {
        ob.inspector_card = None;
    }
}
