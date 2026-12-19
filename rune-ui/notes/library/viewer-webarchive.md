# Lane `viewer-webarchive` — Integrator Notes

## 1. Frozen Seam Compliance
All frozen public types, fields, and function signatures in `rune-ui/src/viewers/webarchive/{mod,types,viewer}.rs` were kept verbatim:
- `ArchiveViewerTab` (`Reader`, `Page`, `Shot`, `Text`, `Links`, `Meta`)
- `ArchiveOpenRecord` (exact 9 `pub` fields preserved with no added private fields, so struct-literal fixtures with `..Default::default()` in `library-scenes` compile without changes)
- `WebArchiveViewerState` (`pub by_id: BTreeMap<String, ArchiveOpenRecord>`, plus `pub(crate) ui: BTreeMap<String, ArchiveUiState>` for transient UI state)
- `start`, `ensure_loaded`, `on_event`, `poll`, `on_key`, `view`
- `types::ArchiveFormatTab` (`Reader`, `Page`, `Shot`, `Links`, `Metadata`, `Raw`)

## 2. Wire RPC Mapping vs Prompt Brief
The lane brief listed conceptual method names (`WebArchiveFormat`, `WebArchiveSearch`, `WebArchiveTag`). Actual OpenRPC methods in `rune-ui/src/wire/methods.rs` (matching `crates/desktop/ui/src/components/webarchive/types.ts` and `CONTRACT.md §L.7`) were used verbatim:
- Detail load: `methods::WebArchiveGet` (`(archive_id, snapshot_id) -> WebArchiveDetail`)
- Per-format lazy fetch: `methods::WebArchiveReadFormat` (`(archive_id, format, snapshot_id) -> WebArchiveFormatPayload`), cached per `(snapshot_id, format)` with fallback lookup for bare format keys (e.g. `"reader_md"`, `"shot"`) seeded by headless scenes
- Re-archive: `methods::WebArchiveCapture` (`(url, None, None, None, Some(false), None) -> CaptureSummary`)
- Save for later & Tag add/remove: `methods::WebArchiveUpdate` (`(archive_id, later, read, tags_add, tags_remove, note, offline_pin) -> WebArchiveListItem`)
- Delete snapshot / Delete archive: `methods::WebArchiveDelete` (`(archive_id, snapshot_id) -> bool`)

## 3. `crate::web` Surface Lifecycle (`Original page` tab)
- Rendered HTML (`ArchiveViewerTab::Page`) mounts `crate::web::web_view` with `WebSandbox::Artifact`, `WebHeight::Fill`, `WebSource::Html { html: build_sandboxed_srcdoc(&payload.data), base_url: None }`, strict no-script/no-network CSP (`STRICT_WEBARCHIVE_CSP`), and `WebEvent::LinkClicked` routed to `open_live_url`.
- `crate::web::web_view` is **only** mounted while `active_tab == ArchiveViewerTab::Page` and the viewer is on screen. Leaving `Page` mode or closing the archive route/tile unmounts the `NativeView` slot, triggering `crate::web::host`'s `El::on_unmount` park (80 ms) and drop (15 s) lifecycle automatically. `select_tab` and `poll` also clear `ui.active_web_key` via `release_web_surface`.
- Zoom (`50%..=200%`, `⌘+`/`⌘-`/`⌘0` and toolbar buttons) is applied live via `crate::web::web_eval(web_key, "document.documentElement.style.zoom = '...%';")` without reloading `WebSource::Html`.

## 4. Reused `rune-ui` & `rune-kit` Modules
- **Reader tab**: `rune_kit::Markdown` + `MarkdownStyle` (Newsreader/Georgia serif 16.5/27.2, 660 px measure), `rune_kit::markdown::{find, Case}` for live `⌘F` highlights, `on_link_tx` for external `http(s)` links. Prefers `reader_md`, falls back to sanitized `reader_html` converted to Markdown via `reader_html_to_markdown`.
- **Screenshot tab**: off-thread base64 + `rune::raster_rgba_contain` via `crate::bg::spawn_then` into `Pixels`, rendered with `rune_kit::media_viewer::{MediaViewer, MediaViewerState}` (`SurfaceFit::Fit`) for zoom/pan, plus truncation warning banner when `truncated == true`. Includes a headless-only fallback decode cache when a fixture pre-seeds `formats["shot"]` without calling `ensure_loaded`.
- **Raw tab**: `rune_kit::syntax::{Highlighter, SyntaxTheme}` (thread-local cached `Highlighter::builtin()`) + `rune::rich` over `Page HTML` | `Reader HTML` | `Reader Markdown` | `Manifest JSON`.
- **Chrome & UI**: `crate::ui::{button, dropdown_menu, dialog, tooltip}`, `crate::icons`, `crate::theme::tok`, `crate::theme_kit::kit`, `crate::new_chat::header::corner_pad_left`.

## 5. External Edits Required by Integrator
**None.** Both `library/router.rs` and `panes/tiles/kinds/archive.rs` already dispatch to `crate::viewers::webarchive::view`, and `poll()` auto-loads any newly mounted `TileKind::Archive` or `Route::View("/archives/...")` whose `by_id` entry has not been initialized yet.

## Orchestrator review (parity — must fix)
The format tab strip in `WebArchiveViewer.tsx` (~lines 589–640) has exactly three tabs: `Reader`, `Original page`, `Screenshot`. Each is disabled with an `Unavailable (<reason>)` tooltip when its format isn't usable, and shows its size. Remove the invented `Links`, `Metadata` and `Raw` tabs and their sub-views (the Raw source switcher, the Metadata tag editor, the Links list page). Outbound links, tags, formats and snapshot history belong only in the side rail, as the original renders them there. Also re-check the inline search (`⌘F`) and zoom controls against the original; keep only what `WebArchiveViewer.tsx` actually has.
