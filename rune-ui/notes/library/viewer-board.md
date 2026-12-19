# Lane `viewer-board` — Integrator Notes

## Optional / Recommended Wiring Outside Owned Files

All 12 owned files in `rune-ui/src/viewers/board/` implement the frozen seams verbatim and compile against existing `rune-ui` crates (`yrs`, `rune`, `rune-kit`, `serde_json`) with **zero new Cargo dependencies** (SHA-256 for `LocateAnchor::text_sha` is implemented in pure Rust in `live.rs`).

To activate automatic background live-anchor verification (`code.locate`) and live-drawing reveal tracking (`M6` / `M7`) without waiting for the user to click the `"Verify anchors"` pill, apply these two small read-only hookups in integrator-owned files:

### 1. Wire `board::on_event` in `rune-ui/src/viewers/mod.rs`

In `rune-ui/src/viewers/mod.rs`, inside `pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx)`:

```rust
board::on_event(s, ev);
```

### 2. Trigger `board::ensure_verified` when a board opens / updates

In `rune-ui/src/viewers/notes/mod.rs` (inside `ensure_loaded`) or in `rune-ui/src/doc_sync/provider.rs` (after a remote Yjs update increments `channel.revision`):

```rust
crate::viewers::board::ensure_verified(s, doc_id);
```

### 3. Deep-link `?section=` / `?anchor=` query parameters

When `library/router.rs` (`on_route_enter`) or `notes/note_page.rs` opens a board route carrying a `?section=<id>` or `?anchor=<ref>` query parameter, call the frozen seam:

```rust
crate::viewers::board::reveal::reveal_anchor(s, doc_id, target, tx);
```

This auto-expands any collapsed enclosing `##` section, pins code anchors in the SidePane (fetching live working-tree lines if uncovered by an excerpt), highlights the target block, and scrolls it into view.

### 4. NoteChat draft key alignment (`ask.rs`)

`ask::ask_board` writes the composed `[board …]` draft into:
- `s.viewers.board.ui_mut(doc_id).ask_draft`
- `s.composer.clear_editor_to(&format!("note:{doc_id}"), &composed)`
- `s.viewers.notes.by_id.entry(doc_id.to_owned()).or_default().chat_open = true`

If `viewer-notes` (`notes/note_chat.rs`) uses a different composer `draft_key` for per-note chat (for example, a bound `session_id` rather than `"note:{doc_id}"`), align either `note_chat.rs` or line 354 of `rune-ui/src/viewers/board/ask.rs` to use the same draft key.

## Behavioral Notes & Subtle Framework Differences

- **Frozen seams vs brief**:
  - `doc_sync::ensure_open` takes 3 arguments (`(s, doc_id, tx)`), not 4 (`kind`), and boards open via `notes/note_page.rs -> board::view_reader(s, cx, doc_id)` (matching React's `routes/notes_.$id.tsx` -> `NotePage.tsx` -> `<BoardReader />`; `routes/boards.$id.tsx` does not exist in React).
  - All frozen structs/fields (`BoardViewUi`, `BoardState`, `BoardSection`, `BoardAnchor`, `BoardUnit`, `PANE_MIN`/`PANE_MAX`/`PANE_DEFAULT`) and function signatures (`view_reader`, `on_key`, `view_blocks`, `view_live_pill`, `reveal_anchor`, `toc::view`, `side_pane::view`, `tour::view`, `ask::view`, `board_reader::view`) were kept verbatim.
  - Extra per-doc fields on `BoardViewUi` default cleanly via `BoardViewUi::default()`, and `effective_pinned()` / `effective_tour()` fall back to the frozen `active_anchor` / `tour_step` fields so headless scenes mutating only frozen fields still render SidePane and Tour accurately.
- **Floating Ask button positioning (`ask.rs`)**: Rune's `SelectionChange` provides the selected text without a DOM `Range.getBoundingClientRect()` coordinate, so `view_ask_float` anchors cleanly at the bottom-right of the reader stage (`abs().bottom(24.0).right(28.0)`) while a selection is active, alongside the `⌘⇧A` / `Ctrl+Shift+A` shortcut.
- **Diagram node click/highlight (`tour.rs`)**: `crate::session::surface::diagrams::render_diagram` renders the diagram visual and receives `highlightNodes` in its props; additionally, `tour::view_diagram` renders an interactive addressable-unit chip bar directly beneath each diagram so every unit with a `ref` is directly clickable to pin in SidePane or jump stops in Tour mode, with live active-anchor overlap highlighting.
- **Live drawing reveal (`reveal.rs`)**: Newly arrived blocks are tracked in `RevealState::risen` and rendered with a subtle left accent bar while the sticky top-right `"theuth is drawing · <section>"` pill is shown; continuous CSS `@keyframes` shimmer/rise stagger is omitted in favor of static Rune paint styling.

## Orchestrator review (parity)
- The Ask pill must sit at the text selection, as it does in the original, not fixed at the bottom-right. Use the selection's rect from Rune's text layout if it exposes one. If it doesn't, record exactly what's missing rather than leaving the fixed position in silently.
- The live reveal must animate the way the original does: the staggered fade-in on blocks arriving from the agent and the pulse on a deep link. Use Rune's animation (`LoopSpec`/`Live`, as the whiteboard lane does) instead of static accent bars.
- Wire all four integrator hooks in this file. The draft key in point 4 must match `note_chat.rs`.
