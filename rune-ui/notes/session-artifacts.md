# Lane Notes: `session-artifacts`

## Owned Files Written

| File | Lines | Frozen Seam(s) |
|---|---|---|
| `rune-ui/src/session/diagram_frame.rs` | 971 | `diagram_frame::view_frame` (+ `view_frame_ext`, `on_event`, `open_diagram_tile`, SVG/PNG/base64 helpers) |
| `rune-ui/src/session/mermaid_card.rs` | 400 | `mermaid_card::view` (+ `view_fill`) |
| `rune-ui/src/session/typst_card.rs` | 1,620 | `typst_card::view` (+ `view_doc_pane`, `typst_thumb`) |
| `rune-ui/src/session/model3d_card.rs` | 1,316 | `model3d_card::view` (+ `view_model`, `view_scene`) |
| `rune-ui/src/session/artifact_panel.rs` | 2,167 | `artifact_panel::view_panel`, `artifact_panel::view_archive` (+ `view_sheet`, `view_artifacts_card`, `view_html_page`, `show_artifact`, `extract_artifact_meta`, `find_artifact_versions`, `kind_icon`) |
| `rune-ui/src/session/artifact_card.rs` | 787 | `artifact_card::view` |
| **Total** | **7,261** | All 7 frozen seam signatures preserved verbatim |

## Cargo Dependencies & Features

- **Zero new crates required.** Standard RFC 4648 base64 encode/decode is implemented inline in `diagram_frame.rs` (`b64_encode`, `b64_decode`).
- **Optional feature flag recommendation for `rune-ui/Cargo.toml`**:
  - Adding `"pdf-preview"` to `rune` features enables native macOS PDF page rasterization via `rune::PdfPreview` in `artifact_panel.rs`. Without `"pdf-preview"`, `PdfPreview::open` returns `Err(PdfPreviewError::Unsupported)` and the viewer gracefully renders an explanatory fallback card with a working "Download PDF" action.
  - Verify `rune` enables its `"png"` feature (default or explicit) so `rune::encode_png_rgba8` succeeds at runtime for PNG export and `AnswerFenceSnapshot` rasterization. `rune_kit`'s `"markdown"`, `"syntax"`, `"mermaid"`, and `"zoom-pan"` features are already enabled in `rune-ui/Cargo.toml`.

## Architecture & State Decisions

1. **Frozen `SessionState` / `SessionSlice` compliance**:
   - No fields were added to `SessionState` or `SessionSlice`.
   - Interactive UI toggles (Preview/Source mode, active page, fullscreen modal open, present mode open, presenter notes drawer, slide strip, camera preset, wireframe toggle, expanded folders, copied badges, error details) are stored in `s.ui` (`UiState`) under deterministic per-card/per-panel keys.
   - Async RPC response caches (`ArtifactBytes`, `TypstCompile`, `TypstDocOpen`, `GetArtifactListing`, `PdfPreview`, `FrameTransform`, `OrbitState`, answered `FenceSnapshotId` set) live in module-local `OnceLock<Mutex<HashMap<...>>>` caches. Every RPC completion / drag / wheel callback increments a revision counter via `s.ui.set_highlighted_index(&rev_key, rev.wrapping_add(1))` so Rune re-renders immediately without polling.
2. **Decoupling**:
   - Zero `trellis` imports anywhere in our 6 files. Opening a pane goes exclusively through `crate::panes::open_tile` with `TileKind::{Artifact, Diagram, Archive}`.
   - Zero hardcoded color hex literals anywhere; all colors come from `theme::Tok` (and `color_hex(t.*)` when passing theme colors to Typst RPC `types::Theme`).
3. **Mermaid & DiagramFrame**:
   - `DiagramFrame` supports drag-to-pan (`Phase::Down`/`Move`/`Up`), `Ctrl`/`Cmd`+wheel zoom (`ev.mods.ctrl || ev.mods.cmd`), double-click reset (`on_double_press`), zoom `−` / `%` / `+` pills (clamped to `rune_kit::zoom_pan::{DEFAULT_MIN_SCALE, DEFAULT_MAX_SCALE}`), Copy SVG, Export SVG / PNG via `Tx::save_file` + `rune::svg_rgba_with_options` + `rune::encode_png_rgba8`, fullscreen modal via `ui::dialog_with` (`Esc` to close), and "Open in pane" (`TileKind::Diagram`).
   - `mermaid_card` uses `rune_kit::mermaid::try_drawing` + `try_svg_bare` with `MarkdownStyle::from_kit(&theme_kit::kit(cx))`, plus Diagram/Source segmented toggle, Copy source, error card with collapsible source, and streaming/empty state.
4. **`FenceSnapshot` & `PagePreview` answering (critical engine handshake)**:
   - `diagram_frame::on_event(s: &mut State, ev: &Event, _tx: &mut Tx)` handles:
     - `Event::ArtifactFenceSnapshotRequested`: immediately fires `AnswerFenceSnapshot` with `Started { client: Desktop }`, then for `FenceLang::Mermaid` renders SVG via `rune_kit::mermaid::try_svg_bare`, rasterizes to PNG via `svg_rgba_with_options` + `encode_png_rgba8`, base64-encodes, and fires `Done`. For unsupported offscreen fence languages (`Html`, `JsonRender`, `Openui`, `Model3d`, `Typst`, etc.), immediately answers `Failed { error }` so the engine never hangs waiting on a 20s timeout.
     - `Event::ArtifactFenceSnapshotResolved`: cleans up the in-flight request ID set.
     - `Event::ArtifactPagePreviewRequested`: fires `Started` then `Done` with estimated height clamped to `80..=2000` and `loaded: true` (native Rune has no DOM iframe; structured HTML preview renders natively).
     - `Event::ArtifactPagePreviewResolved`: no-op cleanup.
5. **Typst**:
   - `typst_card::view` (chat fence) calls `methods::TypstCompile` with `Layout::Inline` and `types::Theme` derived from `Tok` + `cx.system_dark()`.
   - `typst_card::view_doc_pane` (`.typ` artifact) calls `methods::TypstDocOpen`.
   - Includes multi-page SVG rendering (`TypstPage`), vertical/horizontal `PageStrip` thumbnails, page nav (`1 / N`), zoom controls, Preview/Source toggle with line numbers & diagnostic line highlighting, Export SVG/PNG/PDF (`methods::TypstExport` + local save), Open in `Diagram` pane, Recompile, fullscreen `Present` slide mode (keyboard `Left`/`Right`/`Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End`/`Space`/`N`/`T`/`Esc` + presenter notes drawer from `output.notes` + slide strip), compiling state, and diagnostic error cards with hints.
6. **3D / `.scene3d`**:
   - `model3d_card::view` (chat fence), `view_model` (`.glb`/`.gltf`/`.stl`/`.obj`/`.step` artifacts), and `view_scene` (`.scene3d` artifacts).
   - Validates `.scene3d` JSON (version check, `layers` check, 200k primitive cap, points/polylines/edges/bars/surface grids).
   - Full stage toolbar: camera presets (`Iso`, `Front`, `Back`, `Left`, `Right`, `Top`, `Bot`, `Fit`), Wireframe/Shaded toggle, Bounding dimensions readout (`W × H × D`), JSON toggle, Re-render via `SessionCallTool` (`model_render` / `scene3d_build`), Export STL/GLB via `SessionCallTool` (`model_export`) or Save `.scene3d`.
   - Renders engine preview PNG via `methods::ArtifactBytes` when available, and an interactive drag-to-orbit 3D projection canvas (`rune::canvas_with` + `rune::Shape` with ground grid, RGB X/Y/Z axis triad, bounding box, shaded faces, layer polylines/bars/points) for headless `.scene3d` and models.
7. **Artifacts & HTML & Archives**:
   - `artifact_panel::view_panel` supports all 17 `RpcComposeKind` icons, version switcher dropdown, Preview/Source segmented toggle, Copy, Export (`Tx::save_file` + `methods::ExportArtifact`), Open in pane, and previews for: Markdown (`rune_kit::Markdown`), code/text (syntax-highlighted fenced `Markdown`), CSV/TSV (RFC 4180 parser + scrollable zebra table + row/col summary), Mermaid, SVG, raster images (`rune::raster_rgba_contain`), PDF (`rune::PdfPreview`), HTML (`view_html_page` structured preview + inline `<svg>` rasterization + Page/Source toggle), Typst, 3D model, `.scene3d`, archive/webarchive (`view_archive` with `methods::GetArtifactListing` collapsible directory tree), and binary fallback.
   - `artifact_card::view` supports Running/Compiling state, Error state with expandable details, rich inline cards (`mermaid`, `typst`, `scene`, `html`), and standard `ArtifactCard` with header (wrench + tool name, version switcher, inline Preview/Source segmented toggle, Copy, Export, Open in pane, `⋯` More menu), 56×72 thumbnail slot, title/meta/origin, click-to-open (`show_artifact`), and expandable inline drawer.

## Assumptions About Other Lanes & Integrator Hookups

1. **`session::on_event` (`session-store` / integrator)**:
   - Call `crate::session::diagram_frame::on_event(s, ev, tx);` inside `session::on_event` so `Event::ArtifactFenceSnapshotRequested` and `Event::ArtifactPagePreviewRequested` are answered reliably.
2. **Artifact side-sheet mount (`session-shell` / `sheets.rs` / `live_session.rs`)**:
   - Mount `crate::session::artifact_panel::view_sheet(s, cx, session_id)` inside the live session view (or `sheets.rs`) so setting `slice.artifact_panel_call_id = Some(call_id)` opens the right-side artifact drawer when the user picks "Open in side panel" or when tiling falls back.
3. **Markdown fence dispatcher (`session-markdown`)**:
   - Routes `mermaid` fences to `mermaid_card::view`, `typst` fences to `typst_card::view`, `model3d` / `scene3d` fences to `model3d_card::view`, and `html` / `page` fences (if routed here) to `artifact_panel::view_html_page`.
4. **Tool card dispatcher (`session-tools-core`)**:
   - Routes artifact-producing tool calls (`compose`, `artifact_*`, `write_artifact`, `typst_render`, `model_export`, `scene3d_build`, etc.) to `artifact_card::view(s, cx, ctx, entry)`.
   - Also exposes `artifact_panel::view_artifacts_card(s, cx, session_id, card_key, entries)` if the transcript renders multi-artifact tray cards (`ArtifactsCard.tsx`).
5. **Pane tile adapters (`panes-adapter-tiles`)**:
   - `TileKind::Artifact`: reads `props["callId"]` (string) and calls `session::artifact_panel::view_panel(s, cx, &host_session, call_id)`.
   - `TileKind::Diagram`: reads `props["svg"]`, `props["name"]`, `props["label"]`, `props["background"]` and renders via `session::diagram_frame::view_frame_ext` + `svg_preview_el`.
   - `TileKind::Archive`: reads `props["archiveId"]` and optional `props["snapshotId"]` and calls `session::artifact_panel::view_archive(s, cx, archive_id, snapshot_id)`.

## Open Items / Intentional Native-Rune Differences

- **Interactive HTML / JS sandbox (`HtmlPage.tsx`)**: Rune has no embedded browser/DOM iframe; `view_html_page` renders a clean structured preview (document title, embedded `<svg>` elements rasterized natively, readable prose extracted into `rune_kit::Markdown`) plus full Page/Source toggle, Copy HTML, and Save `.html`.
- **WebGL / Three.js orbit viewer (`model3d/*`)**: Replaced by engine-rendered preview images (`model_render` via `SessionCallTool` + `ArtifactBytes`) and an interactive native 2D-projected 3D canvas (`rune::canvas_with` + `rune::Shape`) with drag-to-orbit, camera presets, wireframe/shaded toggle, bounding dimensions, and STL/GLB export.
- **Typst live source editor (`TypstEditor.tsx` / CodeMirror)**: Ported as a read-only syntax/line-numbered Source view with diagnostic error line highlighting, copy, recompile, and export; live editing (`typst_doc_update` / `typst_doc_save` / source-to-page jump `typst_doc_jump`) can be wired on top of `rune_kit::code_editor` in a follow-up pass.
- **CSV Table**: Implemented as a lightweight RFC 4180 parser + scrollable zebra-striped Rune grid rather than `rune_kit::Table` to avoid coupling to `Table`'s column-state generic lens on frozen `SessionState`; can be upgraded to `rune_kit::Table` if column sorting/resizing is added to `SessionState`.
