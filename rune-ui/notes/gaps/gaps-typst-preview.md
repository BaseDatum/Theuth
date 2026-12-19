# Lane `gaps-typst-preview` Notes

## Files Owned & Written/Modified
- `rune-ui/src/typst_doc/preview.rs` (new) — off-thread SVG rasterization worker + content-hash LRU cache, live paged `typst_preview`, `PageStrip` thumbnail sidebar, diagnostic `ErrorBar`, fullscreen slide `typst_present_overlay` (backdrop parsing, speaker notes drawer, bottom slide strip, full keyboard navigation), responsive split `typst_doc_pane` (`COMPACT_PX = 640.0`, draggable split divider, toolbar, dirty/compile/save/export/conflict banners, `⌘S` save), and the app-integrated live document registry (`view_live_typst_pane`, `poll_live_docs`, `poll_raster_cache`, `on_artifact_shown`, `close_live_doc`, `offer_external_version`) composing `crate::typst_doc::session::TypstDoc` and `crate::typst_doc::editor::typst_editor`.
- `rune-ui/src/session/typst_card.rs` (updated) — upgraded `view_doc_pane` (and added `view_doc_pane_with_version` and `view_file_doc_pane`) to delegate to `crate::typst_doc::preview::view_live_typst_pane`; replaced all synchronous `rasterize_svg_*` and `save_bytes_dialog` calls in `typst_thumb` and chat ```` ```typst ```` blocks (`typst_card::view`) with off-thread `request_svg_pixels`, `export_svg_to_png_async`, and `write_bytes_async`.
- `rune-ui/src/session/artifact_panel.rs` (updated) — routed both `art.kind == "typst"` and `art.ext().eq_ignore_ascii_case("typ")` to `typst_card::view_doc_pane_with_version` (when `!art.id.is_empty()`) or `typst_card::view_file_doc_pane` (for local `.typ` files), skipped redundant `ArtifactBytes` fetches for `.typ`, and hid the redundant read-only `Preview | Source` header toggle so `TypstDocPane`'s own live Edit/Preview toolbar takes over.

## Required Integrator Edits Outside Owned Files

### 1. `rune-ui/Cargo.toml`
**No new Cargo dependencies needed.** Uses `rune`'s built-in `svg_rgba_with_options` / `encode_png_rgba8` and the existing workspace crates.

### 2. `rune-ui/src/main.rs`
*(Shared with `gaps-typst-session.md` — add once)*:
```rust
mod typst_doc;
```
(Note: `rune-ui/src/typst_doc/mod.rs` already declares `pub mod editor;` and `pub mod preview;`.)

### 3. `rune-ui/src/app.rs`

#### 3a. `fn setup(_s: &mut State, waker: Waker)` (currently line 150)
Register the Rune waker with `typst_doc::preview` (which also calls `crate::typst_doc::set_global_waker` internally so both the SVG raster worker and the `TypstDoc` session worker wake `poll` immediately with zero idle polling):
```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::typst_doc::preview::register_waker(waker.clone());
}
```
*(If `gaps-typst-session`'s `set_global_waker(waker.clone())` is also added here, calling both is idempotent and harmless.)*

#### 3b. `pub fn start_lanes(s: &mut State)` (currently line 135, called from `App::on_ready`)
Pre-warm the background SVG raster worker thread after frame 1 (rather than on first `view()`):
```rust
    crate::typst_doc::preview::warm_raster_worker();
```

#### 3c. `fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (currently lines 154–195)
Poll both the off-thread SVG raster completion queue and open live `TypstDoc` sessions, and OR them into the returned `bool` (both return `true` strictly when visible state changed):
```rust
    let typst_raster_changed = crate::typst_doc::preview::poll_raster_cache();
    let typst_docs_changed = crate::typst_doc::preview::poll_live_docs(tx);
```
and include `|| typst_raster_changed || typst_docs_changed` in the return expression at lines 188–194.

#### 3d. `pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx)` (currently lines 120–132)
Forward `Event::ArtifactShown` to open live Typst documents so clean editors auto-reload newer agent versions and dirty editors display the conflict banner (`Keep editing` / `Reload`):
```rust
    if let crate::wire::Event::ArtifactShown(art_ev) = ev {
        crate::typst_doc::preview::on_artifact_shown(&art_ev.session, &art_ev.artifact);
    }
```

### 4. `rune-ui/src/panes/tiles/kinds/file.rs` (Live editing for `.typ` files opened in a File tile / `show_file`)
In `pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El` (right after `path` is resolved at lines 21–26, before building the read-only `code_cards::view_file_body`), route `.typ` files to `typst_card::view_file_doc_pane` inside `TileFrame` (matching `crates/desktop/ui/src/components/tiles/kinds/file.tsx`):
```rust
    let is_typst = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("typ"));
    if is_typst && !path.is_empty() {
        let host_session = host::host_session_of(s, tile);
        let body = crate::session::typst_card::view_file_doc_pane(
            s,
            cx,
            std::path::Path::new(path),
            &tile.title,
            host_session,
        );
        let subtitle_override = if tile.subtitle.is_none() {
            Some(path.to_string())
        } else {
            None
        };
        return tile_frame::view(
            s,
            cx,
            tile,
            ctx,
            subtitle_override.as_deref(),
            Vec::new(),
            body,
        );
    }
```
*(Optional cleanup hook: when a tile or artifact panel closes a Typst document, calling `crate::typst_doc::preview::close_live_doc(&key)` — where `key` is `format!("typdoc:{artifact_id}")` or `format!("typfile:{path}")` — disposes the engine session and clears `remove_local_editor_state`.)*

## Seam Consumption & Deviations
- **SEAM Y (`crate::typst_doc::session::TypstDoc`)**: Consumed with **zero deviations**. Uses the exact frozen public types (`TypstDoc`, `TypstPage`, `TypstDiag`, `DocTarget`, `CompileStatus`, `DiagSeverity`, `ExportFormat`) plus additive parity accessors exposed by `gaps-typst-session` (`notes`, `is_slides`, `is_dirty`, `is_opening`, `is_saving`, `millis`, `open_error`, `update_error`, `save_error`, `export_state`, `clear_export_state`, `export_page`, `pending_version`, `offer_version`, `on_artifact_shown`, `reload_pending`, `dismiss_pending`, `retry_open`, `set_doc_context`, `request_jump_from_click`, `take_pending_jump`, `dispose`).
- **Sibling `crate::typst_doc::editor` (`gaps-typst-editor`)**: Composed directly inside `preview.rs::build_live_editor_view` via `typst_editor(doc, &ed_opts, cx, ...)` with `EditorOpts`, `EditorAction`, `JumpTarget`, and `remove_local_editor_state` cleanup on close/reload/re-open. Zero deviations.
- **No conflicts with `gaps-web-html`**: `artifact_panel.rs` keeps `view_html_page` and all non-Typst viewers untouched so `gaps-web-html`'s integrator edits apply cleanly.

## Design Decisions & Performance Notes
1. **Strict off-UI-thread SVG rasterization & file export**:
   - All `rune::svg_rgba_with_options`, `rune::encode_png_rgba8`, and `std::fs::write` calls execute on a dedicated background worker thread (`typst-svg-raster`), never in `view()`, `poll()`, or event handlers.
   - Cache key is `(content_hash, bucketed_max_side)` with 64 px resolution bucketing and pointer-keyed hash memoization (`(ptr, len) -> u64`) for `Arc<str>` pages, eliminating repeated hashing during 60 fps scrolling/hovering.
   - Slot-keyed stale fallback (`RasterLookup::Stale(Pixels)`) keeps the previous rasterized frame visible while zooming or live-editing so pages never flash blank during re-rasterization.
   - Viewport-adjacent pages (`i.abs_diff(active_page) <= 2`) are prioritized at the front of the worker queue.
2. **White paper rendering**:
   - Pages always render on `Color::WHITE` with a subtle `1.0` pt `Color::BLACK.alpha(0.10)` border and `shadow(1.0, 3.0, Color::BLACK.alpha(0.10))`, separated by `16.0` pt gaps on `t.bg_layer_1` (matching `TypstPage.tsx` and Design 250 §1).
3. **HiDPI scale constant**:
   - Rune's `Cx` does not expose a `scale_factor()` method (`api-index.md`), so rasterization targets `HI_DPI_RASTER_SCALE = 2.0` (Retina-sharp) bucketed to 64 px increments and capped safely.
4. **Bidirectional jump sync**:
   - Clicking a preview page computes exact `(x_pt, y_pt)` from `Tx::press_point()`, immediately applies `doc.jump_from_click` and bumps `JumpTarget { seq, offset }` so the editor opens/scrolls immediately, AND dispatches `doc.request_jump_from_click` so the exact engine `typst_doc_jump` byte offset refines the caret once `poll_live_docs` receives it.
   - Cursor movement in `typst_editor` emits `EditorAction::PreviewSync { cursor, page, x_pt, y_pt }`, updating the highlight overlay band/dot (`cursor_highlight_key`) and scrolling the target page into view when the page changes.
5. **Split-pane divider drag**:
   - Captures initial `split_ratio` into `drag.data` on `Phase::Down` and applies `(drag.data + drag.dx / body_w).clamp(0.25, 0.75)` on `Phase::Move | Phase::Up` using window-space `drag.dx` for smooth, jitter-free resizing.
