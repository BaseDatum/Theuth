# Lane Notes: `sidebar-library`

## Owned files
- `rune-ui/src/sidebar/library_popover.rs`
- `rune-ui/src/sidebar/create_terminal.rs`
- `rune-ui/src/sidebar/decks.rs`
- `rune-ui/src/sidebar/whiteboards.rs`

## Cross-lane dependencies & assumptions
1. **`sidebar-shell` (`crate::sidebar::chrome`)**:
   - Calls `chrome::sidebar_nav_row(cx, key, icon, label, active, trailing, on_press)` and `chrome::sidebar_row_actions(cx, key, path, title)` per `CONTRACT.md`.
   - Assumes `sidebar_nav_row` renders the standard `h-9` (36 pt) expanded nav row with `.hover_group()` so `sidebar_row_actions` reveals on row hover, and does not conflict with `popover_with(..., wire_trigger_toggle(false))`.
2. **`sidebar-desks` (`crate::sidebar::desks`)**:
   - Reads `s.sidebar.desks.decks` directly (does NOT duplicate `methods::DeckList` fetching).
   - Calls `crate::sidebar::desks::refresh_decks(s)` after `methods::DeckCreate` and `methods::DeckPinSet` succeed.
   - `decks::deck_status_dot(t, state)` and `decks::deck_live_dot(t, deck)` are exported for `PinnedDecks` (`sidebar-desks` lane) and `LibraryPopover`.
3. **`sidebar-spaces` (`crate::sidebar::workspaces`)**:
   - Calls `crate::sidebar::workspaces::active_lens(s)` to filter `"Recent"` notes, whiteboards, and decks by the active Space (`Lens::projects`). User-created terminals have no project and always appear.
4. **Surface 1 (`crate::new_chat` & `crate::new_chat::pickers` & `crate::composer_meta::money`)**:
   - Reads `s.pickers.mesh` (`Option<MeshStatus>`) for node discovery in `CreateTerminal` and multi-node detection in `LibraryPopover`.
   - Calls `active_space_default_project` and `archived_project_names` from `crate::new_chat::pickers` to resolve default project for new notes, decks, and whiteboards.
   - Reads `s.new_chat.can_popout` to gate `"Open in new window"` (`app_window`) buttons and menu items.
   - Writes `s.new_chat.status_notice = Some("TODO: open ...")` for unported Library destinations (Notes, Decks, Whiteboards, Terminals, `/library`, `/decks`, `/whiteboards`).
   - Uses `crate::composer_meta::money::{ago, now_ms}` and `crate::new_chat::pickers::age` for relative timestamps.

## Design decisions & minor intentional divergences
- **`create_note` module placement**: Frozen skeleton placed `create_note` in `library_popover.rs`, while the lane brief listed it under `whiteboards.rs`. Implemented `create_note` in `library_popover.rs` and re-exported `pub use crate::sidebar::library_popover::create_note;` in `whiteboards.rs` so callers importing from either module compile cleanly.
- **Popover dimensions**: Used `width(Some(296.0))`, `max_height(460.0)`, `padding(6.0)`, `Side::Right` per the lane brief (`LibraryPopover.tsx` uses `w-80` = 320 px; easily tunable in `library_popover_props`).
- **Kind icons**: Used `LibraryPopover.tsx`'s exact Lucide icons (`sticky_note`, `layers`, `presentation`, `terminal`) rather than alternative icons so the port matches the Tauri desktop app visually.
- **New terminal multi-node behavior**: When paired mesh peers exist (`mesh.peers` non-empty), plain click / `Enter` on `"New terminal"` switches `subview` to `LibrarySubView::CreateTerminal` (per lane brief) AND renders the trailing `chevron_right` (`"Choose machine…"`) button (matching Tauri), while modifier clicks (`Cmd`/`Alt`/`Shift`/middle-click) spawn a local shell directly in the requested open mode.
- **Rail trigger interaction**: Click toggles `s.sidebar.library.open` (matching the lane brief). Hover-dwell auto-open on the collapsed rail (`RailPopover` hover timer) is intentionally left out of `library_rail` to avoid coupling to `rail`'s timer state; `rail::close_popover` / `app::navigate` can close `s.sidebar.library.open` if desired.
- **Unported features**:
  - Drag-to-pane (`startPaneDrag` / HTML5 drag data) is not ported because multi-pane workspace dragging is not yet in Surface 1/2.
  - Deck/Note/Whiteboard/Terminal/Library routes themselves are unported surfaces; activating or creating items executes the real RPC (`DocCreate`, `DeckCreate`, `WhiteboardCreate`, `EngineShell`, `DeckPinSet`), refreshes state, closes the popover, and logs a clear `"TODO: open <kind> <id>"` notice in `s.new_chat.status_notice`.
  - `Decks.tsx` `PinnedDecks` sidebar section is owned by the `sidebar-desks` lane (`pinned_decks.rs`), so `decks.rs` provides the shared helpers (`deck_status_dot`, `deck_live_dot`, `compute_pin_move_updates`, `DECK_TEMPLATES`, `create_deck`, `toggle_deck_pin`, `deck_menu_item`, `decks_menu`).

## Crate dependencies
- None added. Uses only crates already present in `rune-ui/Cargo.toml` (`rune`, `std`).
