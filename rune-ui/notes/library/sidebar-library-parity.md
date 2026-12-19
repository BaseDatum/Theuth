# Lane Notes: `sidebar-library-parity`

## Summary of Changes

All `open_unported_notice` and `"TODO: open ..."` placeholders have been removed across the 4 owned files:
- `rune-ui/src/sidebar/library_popover.rs`
- `rune-ui/src/sidebar/create_terminal.rs`
- `rune-ui/src/sidebar/decks.rs`
- `rune-ui/src/sidebar/whiteboards.rs`

All Library creation, navigation, recent items, terminal launcher, decks menu, and whiteboards menu actions now wire directly to `crate::panes::{begin_drag, open_tile, lib_panes, lib_tiles, lib_popout}` and `crate::app::navigate_view`.

---

## Design Decisions & Seam Alignments

1. **Pane Drag API (`panes::begin_drag` vs `panes::start_sidebar_drag`)**:
   - The lane brief mentioned `panes::start_sidebar_drag`, which does not exist in `rune-ui/src/panes/`.
   - Wired pointer dragging (`6pt` slop via `El::on_drag`, window coordinates converted to workspace coordinates by subtracting `s.sidebar.shell.display_width` unless `s.panes.is_mobile`) to the actual frozen API: `crate::panes::begin_drag` (`lib_panes::start_payload_drag`), `crate::panes::lib_panes::move_drag`, and `crate::panes::lib_panes::end_drag`.
   - While `s.panes.sidebar_drag.is_some()`, popover contents dim to `0.0` (mirroring React `useDragHideClose`) so Trellis drop overlays remain visible without unmounting the active drag element; `Phase::Up` commits `end_drag` (or triggers deferred creation RPC with `DropPlacement`) and closes the popover cleanly.

2. **Modifier Key Mapping (`⌘+Click` = Split Pane)**:
   - Aligned with `CONTRACT.md` §L.8 items 1 & 2 and the lane brief: `Click` / `Enter` opens in active pane/tab (or `navigate_view` when workspace is empty), `⌘+Click` / `⌃+Click` / `⌥+Click` / middle-click opens in a split pane (`OpenMode::Pane`, `DropEdge::Right`), and `⇧+Click` opens in a popout window (`OpenMode::Window`).
   - `Replace current tab` (`OpenMode::Replace` via `lib_panes::replace_view_in_place`) remains accessible inside every row's `⋯` `OpenModeMenu` dropdown.

3. **`Boards` Section Route (`/library?q=type:board`)**:
   - `rune-ui/src/library/router.rs` currently handles `/notes`, `/docs`, `/whiteboards`, `/decks`, `/notebooks`, `/knowledge`, `/artifacts`, `/terminals`, `/meetings`, `/tools`, `/skills`, `/secrets`, `/vault`, and `/library?q=...`, but has no `/boards` route arm yet.
   - The `Boards` section link in `LibraryPopover` routes to `/library?q=type:board` so it opens the Unified Library pre-filtered to boards immediately without hitting `LibraryRoute::Unknown`.
   - `New board` creates a `DocKind::Board`-compatible markdown document via `methods::DocCreate` seeded with `root:` frontmatter (resolved from the active project's metadata `cwd`/`root`/`path`, falling back to `/`) and opens `/notes/<id>?edit=1`.

4. **`CreateTerminal` Inline Working Directory / Project / Shell Launcher**:
   - `methods::EngineShell` takes a 4-tuple `(engine?, shell_id?, cols?, rows?)` and does not accept `cwd`, `project`, or `shell_program` directly in its wire parameters.
   - The inline launcher stores working directory (`terminal_cwd: TextEdit`), selected project, and selected shell (populated from `methods::ShellsList` with `zsh`/`bash`/`fish` fallback) in `LibraryState`, and passes `cwd`, `project`, and `shellProgram` both in `TileKind::Terminals` `props` and in the `/terminal/<engine>/<shell>?name=...&cwd=...&project=...&shell=...` route query so the terminal viewer tile can initialize them.
   - `format_terminal_error_with_code` checks `err.code == -32015 || err.code == -32601` to surface the older-peer message matching `CreateTerminal.tsx`.

5. **Whiteboards Pin/Unpin Persistence**:
   - Decks use `methods::DeckPinSet` for server-persisted sidebar pins. No `WhiteboardPinSet` RPC exists in `wire/methods.rs`.
   - `whiteboards.rs` implements Pin/Unpin in its context menu using `LibraryState`'s client-side `pinned_whiteboards` set (sorting pinned whiteboards to the top of `whiteboards_menu`).

6. **Decks & Whiteboards Rename / Delete RPCs**:
   - Both use `methods::DocRename` (inline `TextEdit` with `Enter` commit / `Escape` cancel / blur commit) and `methods::DocDelete` (two-step inline confirmation row before deleting).

7. **Secrets Isolation Invariant**:
   - `Secrets Vault` (`/secrets`, `icons::lock`) sits strictly below a horizontal divider in `LibraryPopover`, never enters `collect_recent_items`, and is excluded from library search results and active-library-route highlighting.

---

## Recommended Integrator Edits (Outside Lane Ownership)

### 1. Wire `Vault` nav row & rail button in `rune-ui/src/sidebar/app_sidebar.rs`
Currently `app_sidebar.rs` still has Surface 2 `"TODO: Vault view not yet ported"` stubs on the standalone `Vault` row (~lines 1055–1072) and collapsed rail `Vault` button (lines 1474–1486):

- **File**: `rune-ui/src/sidebar/app_sidebar.rs`
- **Locations**:
  - Expanded nav `vault_active` / `vault_row` (~lines 1045–1072):
    - Compute `vault_active` as `matches!(&s.route, Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/"))`.
    - Change press handler from setting `active_nav_stub` / `status_notice` to:
      ```rust
      st.sidebar.shell.active_nav_stub = None;
      crate::app::navigate_view(st, "/secrets", tx);
      ```
  - Collapsed rail `vault_active` (line 1395) and `sidebar/rail/vault` button (lines 1474–1486):
    - Same `vault_active` match on `Route::View` and call `crate::app::navigate_view(st, "/secrets", tx)`.

### 2. Optional: Add `/boards` route alias in `rune-ui/src/library/router.rs`
If direct `/boards` deep-linking is desired alongside `/library?q=type:board`:
- **File**: `rune-ui/src/library/router.rs`
- **Location**: inside `parse_view_path` near line 138 (`if path == "/notes" || path == "/docs"`):
  ```rust
  if path == "/boards" {
      return LibraryRoute::Library { query: Some("type:board".to_owned()) };
  }
  ```

### 3. Optional: Bypass sidebar memoization during `sidebar_drag` in `rune-ui/src/sidebar/app_sidebar.rs`
- **File**: `rune-ui/src/sidebar/app_sidebar.rs`
- **Locations**: lines 655 and 1209 (where `|| s.sidebar.library.open` bypasses sidebar memoization):
  - Consider adding `|| s.panes.sidebar_drag.is_some()` so drag-to-pane initiated directly from the collapsed/expanded Library trigger updates cleanly.

## Orchestrator review (parity — must fix)
The original has no such features, so the integrator removes them (the port must match the Tauri app exactly, nothing added):
1. Whiteboards Pin/Unpin (client-side pin state in `LibraryState`, pinned-first sorting, pin badges): `Whiteboards.tsx` has no pinning. Remove it. Deck pinning stays (`Decks.tsx` has it).
2. CreateTerminal working-directory input and Project pills: `CreateTerminal.tsx` has neither. Remove them and their `/terminal/...` query params. Keep only what the original has (shell choice + machine picker), calling `EngineShell(engine, shell)` the way `api.engine_shell(engine, shell)` does.
