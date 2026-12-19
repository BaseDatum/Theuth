# Lane Notes: `whiteboard-canvas`

## Owned Files Implemented
- `rune-ui/src/whiteboard/lasso.rs`
- `rune-ui/src/whiteboard/input.rs`
- `rune-ui/src/whiteboard/link_edge.rs`
- `rune-ui/src/whiteboard/frame_node.rs`
- `rune-ui/src/whiteboard/card_node.rs`
- `rune-ui/src/whiteboard/overlays.rs`
- `rune-ui/src/whiteboard/canvas.rs`

## Frozen Seam Verification
All 7 frozen cross-lane signatures were kept verbatim:
- `canvas::view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El`
- `card_node::view(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El`
- `frame_node::view(s: &State, cx: &mut Cx<State>, doc_id: &str, frame: &Frame) -> El`
- `link_edge::view_links(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`
- `overlays::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`
- `input::on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool`
- `lasso::point_in_polygon(px: f64, py: f64, poly: &[(f64, f64)]) -> bool`

## Architectural Decisions
1. **Per-board `CanvasRuntime` (thread-local registry in `input.rs`)**:
   - Because `OpenBoardState` in `src/whiteboard/mod.rs` is frozen, transient gesture and GPU live handles (`Live<[f32; 2]>`, `Live<f32>`, `LiveShape` for infinite dot grid, live overlay vectors, wet ink preview, hover brush/eraser dot, snap guides, drag offsets, quick-connect menu, dimmed reason labels, and focusable inline editor state) live in `input::CanvasRuntime` keyed by `doc_id`.
2. **Zero-rebuild 60–120fps FPS rule (`Tx::live_only()`)**:
   - Pan, wheel zoom, trackpad pinch (`on_magnify`), card drag (with alignment snap guides), frame drag (with contained cards), card/frame resize, marquee selection, freehand lasso, frame creation rubberband, port-to-cursor rubberband link drag, wet ink stroke drawing, and pen/eraser hover dot all update `Live` / `LiveShape` handles with `tx.live_only()` without mutating `OpenBoardState` or `yrs::Doc` per move frame.
   - Mutations commit once on `Phase::Up` (or `GesturePhase::Ended` / LOD-or-cull boundary crossing) via the Yjs-synced `ops::*` operations (`ops::move_items`, `ops::resize_card`, `ops::resize_frame`, `ops::patch_frame`, `ops::remove_frame`, `ops::add_frame`, `ops::add_card`, `ops::set_sticky`, `ops::update_card`, `ops::dim_cards`, `ops::add_link`, `ops::patch_link`, `ops::delete_link`, `ops::add_ink_stroke`, `ops::erase_ink_strokes`, `ops::delete_selection`, `ops::duplicate_selection`, `ops::undo`, `ops::redo`).
3. **Inline Editing Without Unowned `State` Edits**:
   - Rune's `text_input` + `El::on_edit` requires borrowing `&'a mut TextEdit` directly from `&'a mut State`. Because `OpenBoardState` is frozen and does not contain a `TextEdit` field for canvas inline editing, `input::view_inline_editor` implements a focusable key-driven inline editor (supporting cursor movement, `Home`/`End`, `Backspace`/`Delete`, `Cmd+A` select-all, single-line `Enter` commit / multiline `Cmd+Enter` commit & `Enter` newline, `Escape` cancel, and blur-to-commit via `on_focus_change`).

## Optional Integrator Follow-Ups
1. **Global Space-key release (`rune-ui/src/whiteboard/mod.rs`)** *(optional)*:
   - `canvas.rs` attaches `.on_key_up(input::on_key_up)` on the canvas root. If focus leaves the canvas while Space is held, exposing `pub fn on_key_up(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool { input::on_key_up(s, k, tx) }` in `src/whiteboard/mod.rs` and routing window key-up events to it will ensure `space_held` always clears even if focus shifts mid-drag.
2. **Persisting Dim Reason Tags (`rune-ui/src/whiteboard/ops.rs`)** *(optional)*:
   - `ops::dim_cards` currently persists the boolean `dimmed` flag to Yjs; the optional human-entered dim reason string (`DimCard` / `DimSelection`) is currently kept in `CanvasRuntime::dimmed_reasons` for the session. If cross-session persistence of dim reason text is desired, extend `ops::dim_cards` to accept `reason: Option<&str>` and sync it into `WbCard`.
3. **Native `TextEdit` Upgrade** *(optional)*:
   - If the integrator prefers Rune's native IME/selection `TextEdit` for canvas inline editing (sticky body, card title, frame title, link label, dim reason), add `pub inline_edit: rune::TextEdit` to `OpenBoardState` in `src/whiteboard/mod.rs` and swap `input::view_inline_editor` to `rune::text_input`.

## Orchestrator review (parity — must fix; these are the owner's own rulings)
`drag_intent` is wrong. Port `input.ts` `dragIntent` exactly, with its `DragFrom` = Pane | Header | Body and `DragIntent` = Pan | Move | Marquee | Lasso | Frame. Also port `pan.test.ts` as a Rust unit test.
- Space held, the middle button or the Hand tool → pan everywhere (Hand no longer drags cards).
- On the empty canvas: the Select tool → **lasso**; the Frame tool → frame; otherwise a plain drag **pans** and Shift-drag draws a **marquee**. The current code marquees on every empty-canvas drag, which is wrong.
- On a card: the title bar (or a bare card's caption) → move; the body → move **only when the card is selected**; an unselected card's body → **pan the board**. The current code drags the card from anywhere, which is wrong.
- Below the drag threshold it's a click: a click selects, a double-click enters. A held press that moved more than 4 px never opens a context menu.
- **No chrome from a resting cursor:** a toolbar never appears just because the cursor rests over something. Card, frame and link toolbars show on selection, not hover. Port dots appear on hover only in link mode or while hovering a selected card's edge; follow `CardNode.tsx`.
- **One wheel layer at a time:** an un-entered card takes no wheel, so the board zooms. Inside an entered card, the inner scroll or diagram view takes the wheel and stops it reaching the board.
- Frames and links get a screen-constant hit band: 12 px on a frame's outline (20 px for touch) and a screen-constant hit stroke on links.
- Cards size to their content (240×160 up to 1600×1200, scaled down whole, never cropped) unless the owner resized them or explicit w/h were given.
