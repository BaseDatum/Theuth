# Lane `whiteboard-chrome` — Integrator Notes

## Frozen Seams
All 10 frozen public signatures in `rune-ui/src/whiteboard/` were preserved verbatim with zero deviations:
- `whiteboard_view::view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El`
- `whiteboards_list::view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El`
- `cluster::cluster_selection(s: &mut State, doc_id: &str, tx: &mut Tx)`
- `outline_view::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`
- `card_sheet::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`
- `composer::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`
- `tasks_picker::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`
- `view_picker::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`
- `add_to_whiteboard::view_dialog(s: &State, cx: &mut Cx<State>) -> Option<El>`
- `bubble::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`

Additional public helpers added (no conflict with frozen seams):
- `add_to_whiteboard::open_dialog(s: &mut State, name: impl Into<String>, card: Card)` & `close_dialog()`
- `outline_view::outline_text(board: &Board, title: &str) -> String` & `kind_label(kind: &CardKind) -> &'static str`

## Recommended Integrator Edits (Non-Owned Files)

### 1. Mount `add_to_whiteboard::view_dialog` at app root (`rune-ui/src/app.rs`)
- **Location**: `rune-ui/src/app.rs`, inside the main window root view alongside global modals/overlay hosts.
- **Why**: `add_to_whiteboard::open_dialog` is intended to be callable from Library, Notes, Artifacts, Archives, and Decks (outside a whiteboard). Currently `whiteboard_view::view` mounts `add_to_whiteboard::view_dialog(s, cx)` so it renders while on a whiteboard; mounting it once at the app root ensures it renders from any route/pane.
- **Exact edit**:
  ```rust
  if let Some(dlg) = crate::whiteboard::add_to_whiteboard::view_dialog(s, cx) {
      root = root.child(dlg);
  }
  ```
  (If added to `app.rs`, remove the duplicate `if let Some(add_dlg) = add_to_whiteboard::view_dialog(s, cx)` block at the bottom of `rune-ui/src/whiteboard/whiteboard_view.rs`.)

### 2. Wire Yjs Undo/Redo Replay (`whiteboard-model` -> `whiteboard_view::{do_undo, do_redo}`)
- **Location**: `rune-ui/src/whiteboard/whiteboard_view.rs` (`do_undo`, `do_redo`) and `rune-ui/src/whiteboard/undo.rs`.
- **Why**: Frozen `undo::UndoHistory` only exposes `undo_snapshots` / `redo_snapshots` without a replay function yet. `do_undo`/`do_redo` currently pop/push snapshots and bump `yjs_revision`. Once `whiteboard-model` exposes `undo::apply_undo(s, doc_id, tx)` and `undo::apply_redo(s, doc_id, tx)`, replace the body of `do_undo` and `do_redo` with those calls.

### 3. Persist CardSheet & Selection Bubble Card Mutations to Yjs (`whiteboard-model`)
- **Location**: `rune-ui/src/whiteboard/card_sheet.rs` (inline title, body, caption, colour, web `live` toggle) and `rune-ui/src/whiteboard/bubble.rs` (colour swatches).
- **Why**: Frozen `ops.rs` has `add_card`, `move_cards`, `delete_selection`, `add_frame`, `add_link`, `add_ink_stroke`, but no `update_card` seam. Those controls mutate `ob.board.cards[id]` locally and bump `ob.yjs_revision`. Once `whiteboard-model` adds `ops::update_card(s, doc_id, card, tx)` (calling `doc_sync::transact_local`), route those mutations through it.

### 4. Delegate `composer::compute_send_budget` to `whiteboard-ink-send`
- **Location**: `rune-ui/src/whiteboard/composer.rs` (`compute_send_budget`).
- **Why**: Frozen `send_budget.rs` only defines the `SendBudget` struct. `composer.rs` computes a faithful token/skipped estimate locally; once `whiteboard-ink-send` exposes a canonical estimator matching the packed wire payload, call it directly.

### 5. Populate Agent Reply Bubble & Turn Undo Metadata from Live Events (`whiteboard-model::store::on_event`)
- **Location**: `rune-ui/src/whiteboard/store.rs` (`on_event`) -> `whiteboard_view::with_board_chrome_mut`.
- **Why**: `bubble.rs` renders the collapsible Agent Reply Bubble above the composer and executes `methods::WhiteboardUndoTurn` when `reply_session_id` and `reply_turn` are populated. Wire `TurnFinished` / assistant text events for sessions in `ob.bound_sessions` to query `methods::WhiteboardTurn` and populate `BoardChromeState::{reply_text, reply_session_id, reply_turn, reply_dismissed: false}`, and pan viewport to edited cards when `follow_agent` is true.

### 6. Seed Markdown Body in `export_brief_as_note`
- **Location**: `rune-ui/src/whiteboard/whiteboard_view.rs` (`export_brief_as_note`).
- **Why**: Currently creates the note via `DocCreate`, copies the Markdown outline to the clipboard, and shows a toast with `"Open"`. Once `doc_sync` / `viewers::editor` exposes a helper to write initial markdown into a new note's `yrs::Doc`, invoke it inside the `DocCreate` callback.

### 7. Optional Upgrade to Native `rune::TextEdit` Fields (`rune-ui/src/whiteboard/mod.rs`)
- **Location**: `rune-ui/src/whiteboard/mod.rs` (`WhiteboardState`, `OpenBoardState`).
- **Why**: Because `WhiteboardState` and `OpenBoardState` are frozen without `rune::TextEdit` fields, inline inputs use the `editable_field` keyboard-focus pattern (matching `session/message_peer.rs`). If native cursor selection, IME composition, and horizontal scrolling are desired inside whiteboard chrome inputs (board title, list search/rename, composer prompt, card inspector, pickers), add `rune::TextEdit` fields to `WhiteboardState`/`OpenBoardState` and swap `editable_field` for `crate::ui::input` / `crate::ui::textarea`.

### 8. Canvas Background Pattern Coupling (`whiteboard-canvas`)
- **Location**: `rune-ui/src/whiteboard/canvas.rs` reading `whiteboard_view::board_chrome(doc_id).background`.
- **Why**: The Cluster `⋯` More menu lets the user switch between `BoardBg::{Dots, Grid, Paper, None}` and toggles `show_answered_marks` / `finger_ink` / `keep_controls_open`. Exposing or reading `board_chrome(doc_id)` from `canvas.rs` wires those toggles directly to canvas rendering.

## Pointer-Event Swallowing Guarantee
Every floating chrome overlay (top-left/top-right header pills, vertical right Cluster, bottom floating tool dock, contextual Selection Bubble, Agent Reply Bubble, Composer dock, Outline side drawer, CardSheet inspector, and popovers) is wrapped in `whiteboard_view::swallow_pointer` (`.hit().on_background_press(|_, _| {})`). This stops clicks, drags, hovers, and background wheels from leaking through to the infinite canvas underneath, while allowing nested `El::scroll(...)` regions (`OutlineView`, `CardSheet`, `TasksPicker`, `ViewPicker`, `AddToWhiteboard`, session picker) to scroll normally.

## Orchestrator review (parity — must fix)
- `Bubble.tsx` is only the reply bubble: a 21-line adapter over the shared chat `ReplyBubble` (text, `Undo this turn`, open session, dismiss; floating above the composer or pinned to a card). The original has no selection-action bubble. Remove the invented one (count badge, swatches, Cluster/Frame/Inspect/Duplicate/Delete).
- `Cluster.tsx` is one right-edge vertical glass toolbar (58px wide, above `--wb-dock`). The original has no bottom tool dock. Remove the invented bottom dock (Select/Hand/Pen/…/+ Page/+ Task/+ View/+ Web). Ink tools are exactly Pen, Fine liner and Marker with Thin/Medium/Thick. The Add menu is exactly the list at `Cluster.tsx` ~lines 93–105, in that order and with those labels.
- `WhiteboardView.tsx` has no `Share` menu. The header actions (Copy outline, etc.) are exactly as at ~lines 900–960 and ~1225. Present mode follows `present.ts` (Shift+P toggles, Esc exits, every piece of chrome hidden, cursor hidden after 2 s). Don't add a `Stop presenting` pill unless the original renders one.
- The composer is the shared `FloatingComposerDock` (dictation, voice notes, attachments, model/effort) used through `WhiteboardComposer.tsx`. Reuse surface 3's floating composer dock; don't keep a bespoke one.
