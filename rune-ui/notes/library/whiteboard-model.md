# Lane `whiteboard-model` — Integrator Notes

## 1. Frozen Seam Compliance & Cross-Lane Compatibility

All frozen types, variants, fields, and function signatures in `rune-ui/src/whiteboard/mod.rs` and the 9 owned skeleton files (`model.rs`, `ops.rs`, `store.rs`, `binding.rs`, `geom.rs`, `fit.rs`, `lod.rs`, `undo.rs`, `wire.rs`) were kept **100% verbatim**:

- `Board` gained `#[derive(Serialize, Deserialize)]` (purely additive) because sibling lane `whiteboard-canvas` (`input.rs:1205,1222`) calls `serde_json::to_vec(&ob.board)` / `serde_json::from_slice::<Board>(&prev_bytes)`.
- `undo.rs` decodes both our full-fidelity 5-map `WB_SCHEMA = 1` snapshots AND fallback `Board` JSON snapshots pushed by `input.rs` until the integrator unifies undo/redo calls below.
- `fit.rs` uses the exact screen-space pan convention from `geom.rs` (`screen = world * zoom + pan`, so centering `(cx, cy)` yields `pan = view_half - center * zoom`).

## 2. React Sources Ported vs Brief Filenames

The brief listed `crates/desktop/ui/src/components/whiteboard/canvas/wire.ts`; that file lives at `crates/desktop/ui/src/components/whiteboard/wire.ts` and was ported in full along with supporting modules:
- `canvas/model.ts` + `canvas/ids.ts` + `ink/pack.ts` + backend twin `crates/document/src/wb/{model,pack}.rs` -> `model.rs` & `binding.rs`
- `canvas/geom.ts` + `canvas/rows.ts` + `canvas/beside.ts` + `ink/anchor.ts` -> `geom.rs`
- `canvas/binding.ts` -> `binding.rs`
- `canvas/ops.ts` -> `ops.rs`
- `canvas/store.ts` + `canvas/useBoard.ts` + `useWhiteboards.ts` -> `store.rs`
- `canvas/fit.ts` -> `fit.rs`
- `canvas/lod.ts` -> `lod.rs`
- `canvas/undo.ts` -> `undo.rs`
- `wire.ts` + `useWhiteboards.ts` + `useSessionWhiteboards.ts` + `canvas/turns.ts` -> `wire.rs`

## 3. Design Decisions & `WB_SCHEMA = 1` Parity

1. **Full 14-kind Yjs fidelity alongside frozen 7-variant `CardKind`**:
   - `model.rs` keeps the frozen 7-variant `CardKind` (`Sticky`, `Text`, `Image`, `Page`, `Task`, `View`, `Web`) verbatim and adds full-fidelity `WB_SCHEMA = 1` types (`WbCardKind` with all 14 kinds, `WbSource`, `WbVersion`, `WbCard`, `WbLink`, `WbFrame`, `WbStroke`, `WbMark`, `WbMeta`, `WbBoard`) cached per open board in `store::cached_wb_board(doc_id)`.
   - Reading (`binding::decode_wb_board` -> `board_from_wb`): excludes `state == "archived"` cards from `Board.cards` (while preserving them in Yjs so `restore_cards` / undo work), auto-computes omitted link ports via `facing_ports`, and transforms card-anchored strokes into world space using `geom::scale_of(cs, card.w, card.h)`.
   - Writing (`ops.rs`): writes canonical `WB_SCHEMA = 1` nested `Y.Map`s + `versions` `Y.Array` + 6-byte LE `Any::Buffer` packed strokes (auto-anchored via `geom::anchor_card_of` at `ANCHOR_SHARE = 0.6`). `CardKind::Text` writes Yjs `"diagram"` (if fenced) or `"sticky"` with optional `"rune_kind": "text"` hint so React's strict `CARD_KINDS` reader never skips Rune-authored cards.
   - Single-field edits (`move_cards`, `resize_card`, `patch_frame`, `patch_link`, `dim_cards`, `archive_cards`) mutate individual keys on the existing nested `Y.Map` so unknown fields authored by Tauri/React or the engine are preserved verbatim.
2. **CRDT-safe local Undo/Redo (`undo.rs`, max 100 steps)**:
   - Because Yjs V1 update merges are monotonic, `UndoHistory` stores serialized 5-map snapshots (`cards`, `links`, `frames`, `ink`, `marks` — excluding `meta` & `aliases`, matching `canvas/undo.ts`).
   - `undo::undo` / `undo::redo` compute entry-level diffs against the live `yrs::Doc` and commit forward CRDT writes via `doc_sync::transact_local(..., DocOrigin::Owner, ...)` chunked at 60 entries per transaction.
3. **Keyed wake hygiene (`store.rs`)**:
   - `store::poll` arms `wake_keys::WHITEBOARD_SHIMMER` at 16ms **only** while a `ViewportAnimation` is active and cancels it immediately once finished.

## 4. Recommended Integrator Edits in Sibling Lanes (Not Owned by `whiteboard-model`)

Sibling lanes (`whiteboard-canvas`, `whiteboard-chrome`) coded only against the 6 frozen `ops.rs` skeleton functions before our extended `ops.rs` API existed, so a few mutations currently edit `ob.board` in memory without committing to Yjs (which means the next `store::sync_from_yjs` would overwrite them when a `doc_sync` revision arrives). Recommended surgical upgrades during integration:

1. **`rune-ui/src/whiteboard/input.rs` (`commit_card_resize`, `commit_frame_resize`, `commit_frame_move`, `undo_board`, `redo_board`)**:
   - Route `commit_card_resize` to `ops::resize_card(s, doc_id, card_id, rect[0], rect[1], rect[2], rect[3], tx)` (requires passing `tx: &mut Tx`).
   - Route `commit_frame_resize` to `ops::resize_frame(s, doc_id, frame_id, rect[0], rect[1], rect[2], rect[3], tx)`.
   - Route `commit_frame_move` to `ops::move_items(s, doc_id, &BTreeSet::new(), &BTreeSet::from([frame_id.to_owned()]), dx, dy, tx)` (which moves the frame + its member cards + riding ink in one Yjs transaction).
   - Route `undo_board` / `redo_board` to `ops::undo(s, doc_id, tx)` / `ops::redo(s, doc_id, tx)` so Cmd+Z / Cmd+Shift+Z syncs back to the engine via `doc_sync`.
   - Remove manual `ob.yjs_revision = ob.yjs_revision.wrapping_add(1);` mutations in `input.rs` / `card_node.rs` once routed through `ops::*` (since `ob.yjs_revision` tracks `doc_sync.channels[doc_id].revision` for change detection!).
2. **`rune-ui/src/whiteboard/whiteboard_view.rs` (`do_undo`, `do_redo`, lines 425–453)**:
   - Replace the manual `undo_snapshots.pop()` stub (which currently pops without restoring the board!) with:
     ```rust
     if ops::undo(s, doc_id, tx) {
         notify(s, NoticeKind::Info, "Undid last change", None);
         tx.instant();
     }
     ```
     and similarly `ops::redo(s, doc_id, tx)` in `do_redo`.
3. **No `Cargo.toml`, `mod.rs`, `app.rs`, `bg.rs`, or `main.rs` edits required** for `whiteboard-model`:
   - `yrs = { version = "=0.28.2", features = ["sync"] }` and `base64 = "0.23"` are already in `rune-ui/Cargo.toml`.
   - `wake_keys::WHITEBOARD_SHIMMER` is already in `rune-ui/src/bg.rs`.
   - `whiteboard::{ensure_list_loaded, ensure_loaded, on_event, poll}` are already wired in `rune-ui/src/whiteboard/mod.rs`.
