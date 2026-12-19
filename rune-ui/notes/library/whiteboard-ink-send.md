# Integrator Notes — Lane `whiteboard-ink-send`

Owned files written:
- `rune-ui/src/whiteboard/ink_pack.rs`
- `rune-ui/src/whiteboard/ink_stroke.rs`
- `rune-ui/src/whiteboard/pencil_gestures.rs`
- `rune-ui/src/whiteboard/ink.rs`
- `rune-ui/src/whiteboard/ink_layer.rs`
- `rune-ui/src/whiteboard/send_budget.rs`
- `rune-ui/src/whiteboard/send.rs`

---

## 1. Required Edit in Unowned File (MUST APPLY)

### 1.1 Wire `ink::poll_ink_idle` into `whiteboard::store::poll`

- **File**: `rune-ui/src/whiteboard/store.rs`
- **Location**: `pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool` (around lines 374–421, right before `dirty` is returned)
- **Why**: `whiteboard/mod.rs` delegates `whiteboard::poll` to `store::poll`. Our lane drives both the 450 ms straight-line hold-to-snap timer (live-only `LiveShape` update) and the 1500 ms idle ink Yjs flush timer on `crate::bg::wake_keys::WHITEBOARD_INK_IDLE`. Without this 1-line call, `WHITEBOARD_INK_IDLE` wakes will not fire `ink::poll_ink_idle`.
- **Exact edit**:

```rust
    // 3. Drive ink hold-to-snap & 1500 ms idle Yjs batch flush (`WakeKey::WHITEBOARD_INK_IDLE`).
    if super::ink::poll_ink_idle(s, _now, tx) {
        dirty = true;
    }

    dirty
```

### 1.2 (Optional / Recommended) Flush pending ink on board close / unmount

- **File**: `rune-ui/src/whiteboard/store.rs`
- **Location**: `pub fn close_board(s: &mut State, doc_id: &str)` (around line 214)
- **Why**: If a user closes a whiteboard within 1500 ms of finishing a stroke before `WHITEBOARD_INK_IDLE` fires, flushing pending strokes preserves the last strokes in Yjs. (Requires passing `tx: &mut Tx` or letting `poll_ink_idle` flush on idle.)

### 1.3 (Optional / Recommended) Expose `send::marks_tray_view` in `whiteboard-chrome::composer`

- **File**: `rune-ui/src/whiteboard/composer.rs` (owned by `whiteboard-chrome`)
- **Integration**: `whiteboard-chrome` can embed `super::send::marks_tray_view(s, cx, doc_id)` above the composer text input to render staged crop chips (with `×` removal), `"Include N off-screen"` toggle, error banner, and `send_budget::budget_gauge_view` (token/byte progress bar + warning/over-budget state + `WbSkipped` items list).
- `super::send::open_send_bar(s, doc_id, tx)` is also implemented matching `CONTRACT.md § L.6.5`.

### 1.4 (Optional) Hydrate `ink::StrokeMeta` when remote Yjs ink arrives

- **File**: `rune-ui/src/whiteboard/binding.rs` / `store.rs` (owned by `whiteboard-model`)
- **Context**: Because frozen `model::InkStroke` only carries `{ id, tool, colour, width, points }`, sidecar fields (`card_id`, `card_ver`, `card_size`, `at_ms`, `by`, `has_pressure`, `bb`, `cached_outline`) are kept in `ink::StrokeMeta` (populated automatically on local draw and lazily synthesized for outlines/bboxes for remote strokes). If full card-anchored scaling (`cs`) for remote-loaded Yjs ink is desired on initial hydrate, `store::sync_from_yjs` can hydrate `StrokeMeta` entries from `WbBoard.ink` (add a small setter in `ink.rs` during integration if needed).

---

## 2. Decisions & Notes Recorded (No Deviations from Frozen Seams)

- **All frozen signatures preserved verbatim**:
  - `ink_pack::{pack_points, unpack_points}`
  - `ink_stroke::stroke_outline`
  - `pencil_gestures::{PencilGesture, classify_stroke}`
  - `ink::simplify_points`
  - `ink_layer::view`
  - `send_budget::SendBudget`
  - `send::send_selection_to_session` (plus `send::open_send_bar` from `CONTRACT.md § L.6.5`)
- **React path mapping**: The prompt listed `ink/ink.ts`, `ink/InkLayer.tsx`, and `ink/pencilGestures.ts`; in the React tree these live at `ink/{anchor,colour,life,marks,render}.ts`, `canvas/InkLayer.tsx`, `canvas/{send,compose}.ts`, and `pencil-gestures.ts`. All of those files were ported completely across the 7 owned Rust modules.
- **Highlighter alpha**: Set `ink::HIGHLIGHTER_ALPHA = 0.35` per the lane brief (React `ink/render.ts` used `MARKER_OPACITY = 0.45`). Trivially adjustable via the single constant `ink::HIGHLIGHTER_ALPHA` if desired.
- **Transient live stroke rendering**: Active strokes and eraser hit previews render exclusively through a per-doc `rune::LiveShape` (`canvas_live`) updated under `Tx::live_only()` — zero view rebuilds and zero Yjs writes occur mid-stroke. On `Phase::Up`, strokes simplify via RDP, anchor to cards (>= 60% inside via Liang-Barsky), split at 4,000 points, and batch-commit to Yjs after 1500 ms idle (`WakeKey::WHITEBOARD_INK_IDLE`) or immediately before Send-to-Chat.
- **Native window pixel capture vs software PNG compositor**: React `send/send.ts` prefers a Tauri native screenshot capture (`CanvasHost.capture`) and falls back to `canvas/compose.ts`. In Rune, `send.rs` runs an off-UI-thread software RGBA PNG compositor (`crate::bg::spawn_then` + `png 0.18` + `base64 0.23`) that renders canvas background, frames, cards (including cached PNG blobs from `OpenBoardState.blob_cache`), and scanline-rasterized vector ink strokes (with exact linear-to-sRGB colour conversion and pen/highlighter alpha blending).
- **On-device handwriting OCR (`recognizeText`)**: React gates this behind an iOS-only Vision bridge (`null` on desktop). Omitted cleanly on desktop, matching React's desktop behavior.

## Orchestrator review (must fix)
1. **The marks tray is required, not optional.** It is part of the original `WhiteboardComposer.tsx`. Mount `send::marks_tray_view` in `composer.rs` where the original puts it.
2. **Duplicate code with the `whiteboard-model` lane.** Both lanes wrote the 6-byte stroke packer (`ink_pack.rs` vs `model.rs::{pack_stroke_points, unpack_stroke_points}`) and the 60% card-anchor logic (`ink_stroke.rs` vs `geom.rs::{anchor_card_of, riders_of_moved, clipped_length, share_inside}`). Keep one copy of each (the model lane's, which `binding.rs` uses) and point the other callers at it, so the two can never produce different bytes or anchors.
3. Also `store::poll` must call `ink::poll_ink_idle` (required item 1 above) and must not conflict with the model lane's viewport-animation wake handling in the same function.
