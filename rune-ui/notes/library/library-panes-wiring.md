# Lane Notes: `library-panes-wiring`

## 1. Frozen Seam Mappings vs. Lane Brief Names

The frozen skeleton signatures in `rune-ui/src/` were kept verbatim (per contract rules). The following lane-brief names mapped to frozen module/function names:

| Lane brief name | Frozen signature used verbatim |
| --- | --- |
| `crate::library::view_route(s, cx, &path, ViewHost::Tile { tile_id })` | `crate::library::router::parse_view_path(&path)` + `crate::library::router::view_route(s, cx, &parsed, &ViewHost::Tile { tile_id, host_session, is_first_panel, tiled })` |
| `crate::library::{navigate_tile, tile_go_back}` | `crate::library::router::{navigate_tile, tile_go_back, tile_can_go_back, navigate_in_host}` (and tile-side wrappers `kinds::view::{navigate_tile, tile_go_back, tile_go_forward, cleanup_tile_history, prune_stale_history}`) |
| `crate::viewers::notes::view_note` | `crate::viewers::notes::view_detail(s, cx, doc_id, edit, notebook_id, host)` + `crate::viewers::notes::view_list(s, cx, host)` |
| `crate::viewers::board::view` (with `ViewHost`) | `crate::viewers::board::view_reader(s, cx, doc_id)` (no `ViewHost` parameter in frozen seam) |
| `crate::whiteboard::view_board` | `crate::whiteboard::view_detail(s, cx, doc_id, host)` + `crate::whiteboard::view_list(s, cx, host)` |
| `crate::viewers::terminals::view_live` | `crate::viewers::terminals::view_pty_tile(s, cx, pty_id, host)` (session PTY) and `crate::viewers::terminals::view_node_terminal(s, cx, engine, shell, host)` (node shell) |
| `crate::deck::view_deck` | `crate::deck::view_detail(s, cx, deck_id, anchor, host)`, `crate::deck::view_list(s, cx, host)`, `crate::deck::view_frontpage(s, cx, anchor, host)` |

## 2. Integrator Edits Needed in Unowned Files

### Edit 1: Clean up `ViewTile` history on close & migrate on draft promotion
- **File**: `rune-ui/src/panes/lib_panes.rs` inside `pub fn close_leaves` (line 1676)
- **Why**: `TileKind::View` stores per-tile history in `s.library.view_tile_history`, synced titles in `s.library.view_tile_titles`, and forward stacks in `kinds::view`. Our lane cannot edit `lib_panes.rs` or `lib_tiles.rs`. While `kinds::view` already prunes stale entries lazily and ignores empty/stale stacks, cleaning up eagerly on permanent tile close prevents stale entries from lingering if the same deterministic tile ID is reopened later.
- **Exact code** (in `close_leaves` where closed tile leaves are removed from `s.panes.tiles`, skipping tiles still hosted in `s.panes.popouts`):
```rust
for leaf in ids {
    if let Some(tid) = tile_of(leaf) {
        let pop_key = crate::panes::lib_popout::popout_label(
            &crate::panes::PopoutTarget::Tile(tid.to_owned()),
        );
        if !s.panes.popouts.contains_key(&pop_key) {
            crate::panes::tiles::kinds::view::cleanup_tile_history(s, tid);
        }
    }
}
```
- **Also in `rune-ui/src/panes/lib_tiles.rs` inside `pub fn promote_draft` (lines 580–586)**:
```rust
for (old_id, next_id) in tile_renames {
    if let Some(mut rec) = s.panes.tiles.remove(&old_id) {
        rec.id = next_id.clone();
        rec.host_session = session.to_owned();
        s.panes.tiles.insert(next_id.clone(), rec);
    }
    if let Some(hist) = s.library.view_tile_history.remove(&old_id) {
        s.library.view_tile_history.insert(next_id.clone(), hist);
    }
    if let Some(title) = s.library.view_tile_titles.remove(&old_id) {
        s.library.view_tile_titles.insert(next_id, title);
    }
}
```

### Edit 2: Trigger viewer `ensure_loaded` when opening Surface 4 tiles
- **File**: `rune-ui/src/panes/lib_tiles.rs` inside `pub fn open_tile` (lines 453–478, which already receives `tx: &mut Tx`)
- **Why**: Cards, sidebar items, and agent `show_*` actions open `View`, `Note`, `Whiteboard`, `Skill`, `Terminals`, `Archive`, and `Deck` tiles via `open_tile` / `open_surface_tile` / `open_view_from_card`. Viewers rely on `ensure_*` being invoked on mount/entry rather than inside pure `view()` functions.
- **Exact code** (right before returning `id` from `open_tile`):
```rust
if let Some(tile) = s.panes.tiles.get(&id).cloned() {
    match tile.kind {
        TileKind::View => {
            let path = crate::panes::tiles::kinds::view::active_path(s, &tile);
            let parsed = crate::library::router::parse_view_path(&path);
            crate::library::router::on_route_enter(s, &parsed, tx);
        }
        TileKind::Note => {
            let doc_id = crate::panes::tiles::kinds::note::doc_id_of(&tile);
            if doc_id.is_empty() {
                crate::viewers::notes::ensure_list_loaded(s);
            } else {
                crate::viewers::notes::ensure_loaded(s, &doc_id, tx);
            }
        }
        TileKind::Whiteboard => {
            let board_id = crate::panes::tiles::kinds::whiteboard::board_id_of(&tile);
            if board_id.is_empty() {
                crate::whiteboard::ensure_list_loaded(s);
            } else {
                crate::whiteboard::ensure_loaded(s, &board_id, tx);
            }
        }
        TileKind::Skill => {
            let name = crate::panes::tiles::kinds::skill::skill_name_of(&tile);
            crate::library::skills::ensure_loaded(s, name.as_deref());
        }
        TileKind::Terminals => {
            match crate::panes::tiles::kinds::terminals::resolve_target(&tile) {
                crate::panes::tiles::kinds::terminals::TerminalTarget::History { record_id, .. } => {
                    crate::viewers::terminals::ensure_history_loaded(s, &record_id);
                }
                crate::panes::tiles::kinds::terminals::TerminalTarget::Node { engine, shell, .. } => {
                    crate::viewers::terminals::ensure_node_terminal(s, &engine, &shell, tx);
                }
                crate::panes::tiles::kinds::terminals::TerminalTarget::List
                | crate::panes::tiles::kinds::terminals::TerminalTarget::LivePty { .. } => {
                    crate::viewers::terminals::ensure_list_loaded(s);
                }
            }
        }
        TileKind::Archive => {
            let archive_id = crate::panes::tiles::kinds::archive::archive_id_of(&tile);
            let snap_id = crate::panes::tiles::kinds::archive::snapshot_id_of(&tile);
            if !archive_id.is_empty() {
                crate::viewers::webarchive::ensure_loaded(s, &archive_id, snap_id.as_deref(), tx);
            }
        }
        TileKind::Deck => {
            let url = crate::panes::tiles::registry::tile_popout_url(s, &tile);
            let parsed = crate::library::router::parse_view_path(&url);
            crate::library::router::on_route_enter(s, &parsed, tx);
        }
        _ => {}
    }
}
```

### Edit 3: Align Trellis tab-bar icons in `pane_leaf.rs` with `registry.rs` & React `TILE_ICONS`
- **File**: `rune-ui/src/panes/pane_leaf.rs` inside `pub fn tile_kind_icon` (lines 51–78)
- **Why**: `pane_leaf.rs` currently uses older placeholder icons for 5 Surface 4 kinds whereas `registry.rs` now matches React `TILE_ICONS`:
```rust
TileKind::View => &icons::raw::PANELS_TOP_LEFT,
TileKind::Note => &icons::raw::NOTEBOOK_TEXT,
TileKind::Whiteboard => &icons::raw::PRESENTATION,
TileKind::Terminals => &icons::raw::SQUARE_TERMINAL,
TileKind::Skill => &icons::raw::BOOK_OPEN,
```

### Edit 4: Clear stale `view_tile_titles` on untitled in-tile navigation in `router.rs`
- **File**: `rune-ui/src/library/router.rs` inside `pub fn navigate_tile` (lines 616–618) and `pub fn tile_go_back` (line 650)
- **Why**: When a `ViewTile` navigates from a custom-titled page (stored in `s.library.view_tile_titles`) to a new route with `title == None`, removing the stale entry in `view_tile_titles` lets `kinds::view::resolved_title` compute the new route's live title immediately:
```rust
// In navigate_tile:
if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
    set_tile_title(s, tile_id, t);
} else {
    s.library.view_tile_titles.remove(tile_id);
    let next_title = crate::panes::tiles::kinds::view::live_route_title(s, &norm);
    panes_set_tile_title(s, tile_id, next_title);
}

// In tile_go_back:
s.library.view_tile_titles.remove(tile_id);
let prev_title = crate::panes::tiles::kinds::view::live_route_title(s, &prev_path);
panes_set_tile_title(s, tile_id, prev_title);
```

### Edit 5 (Optional): Re-export `tile_dedupe_key` and `tile_popout_url` from `src/panes/tiles/mod.rs`
- **File**: `rune-ui/src/panes/tiles/mod.rs`
- **Code**:
```rust
pub use registry::{
    render_tile, tile_dedupe_key, tile_icon, tile_icon_svg, tile_popout_url, tile_title,
    view_popped_tile, view_tile_leaf,
};
```

## 3. Design Decisions Recorded
- **`ViewTile` navigation bar vs `TileFrameOptions::on_back`**: `TileFrameOptions::on_back` in read-only `tile_frame.rs` is a plain function pointer `Option<fn(&mut State, &mut Tx)>` (cannot capture `tile_id`). As requested by the lane brief, `kinds/view.rs` renders a compact 32 px Back/Forward/breadcrumb bar at the top of the body whenever `can_back || can_forward`.
- **Forward stack invalidation**: Because `LibraryState` only exposes `view_tile_history: HashMap<TileId, Vec<String>>`, `kinds/view.rs` tracks a per-tile forward stack keyed by `(expected_active_path, Vec<String>)` in a `Mutex<HashMap<TileId, _>>`. Whenever a viewer navigates directly via `router::navigate_in_host`, `expected_active_path != current_path` automatically invalidates any stale forward stack.
- **`NoteTile` board detection**: `kinds/note.rs` delegates to `crate::viewers::board::view_reader` when `props["kind"] == "board"` (case-insensitive) and neither `props["edit"]` nor `s.viewers.notes.by_id[doc_id].editing_board` is true; otherwise delegates to `crate::viewers::notes::view_detail` (or `view_list` when `doc_id` is empty).
- **`TerminalsTile` unified modes**: `kinds/terminals.rs` supports all 4 terminal modes (`History`, `Node`, `LivePty`, `List`) under `TileKind::Terminals`, preserves `pub fn popped_terminal_stub` verbatim, wires `TerminalSelect` dropdown switching + `Stop` (`TerminalCancel` / `CancelJob`) + popped-window Focus action, and handles every prop shape used by existing callers (`ptyId`, `jobId`, `job` string or `{ session, job }`, `engine` + `shell`, `ownerTerminal`, `recordId`, `path`, `mode`).
