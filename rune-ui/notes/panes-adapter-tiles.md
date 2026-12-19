# Lane Notes: `panes-adapter-tiles`

## Crate Dependencies Needed
None. All code uses existing workspace dependencies (`rune`, `trellis`, `serde`, `serde_json`).

## Assumptions About Peer Lanes

### `panes-adapter-core`
- `crate::panes::lib_panes::{is_draft, is_tile, is_web, tile_leaf, open_chat, place_view, reveal_view, close_leaves, close_web}` behave per `CONTRACT.md` and `lib/panes.ts`.
  - Specifically, `lib_popout::pop_out_and_close` calls `lib_panes::close_leaves(s, &[leaf], false, true)` **without** calling `lib_tiles::close_tile` so the `TileRecord` stays available in `State::panes.tiles` for the secondary pop-out window. `on_popout_close` then calls `lib_tiles::close_tile(s, &tile_id)` once the secondary window closes if the tile is no longer mounted in the main window or another pop-out window.
- `crate::panes::lib_tiles::{open_tile, close_tile}` manage `State::panes.tiles` and Trellis workspace placement.
- `crate::panes::tiles::open::open_surface_tile` computes the grouping default edge (`DropEdge::Tab` when the anchor is already a frame `is_tile || is_web`, else `DropEdge::Right`) whenever `edge` is `None`, then passes `Some(resolved_edge)` to `lib_tiles::open_tile` and calls `lib_panes::reveal_view` if already mounted.

### `session-*` Lanes (10 Real Surface 3 Tile Bodies)
- `kinds/archive.rs` calls `crate::session::artifact_panel::view_archive(s, cx, archive_id, snapshot_id)`.
- `kinds/artifact.rs` calls `crate::session::artifact_panel::view_panel(s, cx, host_session, call_id)`.
- `kinds/context.rs` calls `crate::session::context_view::view_context(s, cx, session_id)`.
- `kinds/diagram.rs` calls `crate::session::diagram_frame::view_frame(s, cx, &frame_key, label, host_session, inner)`. Note: Rune does not expose a generic arbitrary-SVG DOM element, so raw SVG/diagram source passed via `tile.props["source"]` / `tile.props["svg"]` is rendered as a styled card inside `diagram_frame::view_frame`; if `session-artifacts` later adds a dedicated SVG rasterizer/canvas helper for diagrams, `kinds/diagram.rs` can swap `inner` to call it directly.
- `kinds/diff.rs` calls `crate::session::code_cards::view_diff_body(s, cx, &body_key, before, after, path, split)` and refreshes via `wire::methods::DiffViewRead` when `tile.props["spec"]` deserializes as `ArtifactDiffSpecInput`.
- `kinds/file.rs` calls `crate::session::code_cards::view_file_body(s, cx, &body_key, path, content, lang, highlight_lines)` and refreshes via `wire::methods::FileViewRead`.
- `kinds/jobs.rs` calls `crate::session::sheets::view_jobs_sheet(s, cx, session_id)` by default, or `crate::session::view_cards::view_job_log(s, cx, &log_key, ansi, running)` when `tile.props["jobId"]` is present (with a Stop button calling `wire::methods::CancelJob`).
- `kinds/media.rs`: `crate::session::media_image` and `crate::session::media_gallery` take `(&CardCtx, &Entry)` from the transcript rather than a standalone tile prop object. Accordingly, `kinds/media.rs` renders a self-contained themed media detail card inside `TileFrame` displaying the filename/title, `"Removed from context · archive only"` badge/subtitle when `item.occurrence.removed` is true, caption, path/URL, and copy/open-external actions.
- `kinds/memory.rs` calls `crate::session::memory_panel::view(s, cx, session_id)`.
- `kinds/prompt.rs` calls `crate::session::context_view::view_prompt(s, cx, session_id)`.

### `status-bar` Lane
- `lib_popout::on_popout_open_failed` pushes a `NoticeKind::Error` notice via `crate::status::store::push_notice`.

### `app` / `composer` / `sidebar` (Surfaces 1 & 2)
- `lib_popout::open_popout` opens secondary windows with `SharedWindowSpec::<State>::new(win_key, title, size, crate::app::view)` because `crate::app::view` already routes non-`"main"` `cx.window_key()` values into `overlay_hosts(crate::panes::popout::view_window(s, cx, win_key))`.
- `SharedWindowSpec::{on_close, on_open_failed}` take bare `fn` pointers (`fn(&mut State, &mut Tx)` / `fn(&mut State, &str, &mut Tx)`); both callbacks identify the secondary window via `tx.window_key()`.
- `FloatingComposerDock` does **not** embed `crate::composer::composer` directly because `composer.rs` uses unscoped static keys (`"composer/root"`, `"composer/editor"`, etc.), which would panic under `strict_keys(true)` whenever a chat pane and `FloatingComposerDock` are visible in the same window. Instead, `FloatingComposerDock` renders a scoped glass composer box (`"floating/composer/editor"`, `"floating/composer/send"`, `"floating/composer/stop"`) bound to `s.composer.editor` (mirrored into `s.panes.floating_dock.draft`) and dispatches directly to `crate::composer::send::submit` and `crate::composer::send::cancel_session` (`CancelReason::Stop`).

## Ephemeral `State::ui` Keys Used
To avoid modifying frozen structs in `src/panes/mod.rs`:
- `"floating/session-chip"` — `SessionChip` popover open/closed state
- `"floating/reply-collapsed"` — `ReplyBubble` collapsed-to-one-line toggle
- `"tile/{id}/diff-split"` — `Diff` tile unified (`false`) vs split (`true`) view toggle
- `"tile/{id}/diagram-reset"` — `Diagram` tile view reset toggle
- `"web/{id}/agent-active"` — `WebFrame` 36 px `AgentBar` visibility flag
- `"web/{id}/signed-in"` — `WebFrame` OAuth `SignedInFace` confirmation view flag

## Seam Aliases Added
- `lib_popout::open_window` forwards to `lib_popout::open_popout`.
- `tiles::registry::render_tile` dispatches any `(&TileRecord, &TileContext)` across all 24 `TileKind` variants (including `Deck` and `Settings`).
- `tiles::kinds::terminals::popped_terminal_stub` ports `PoppedTerminalStub.tsx`.
