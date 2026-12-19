# Lane 17 (`session-media`) Integration Notes

## Owned Files Written

- `rune-ui/src/session/media_annotations.rs`
- `rune-ui/src/session/media_image.rs`
- `rune-ui/src/session/media_compare.rs`
- `rune-ui/src/session/media_gallery.rs`
- `rune-ui/src/session/media_player.rs`

All frozen seams from `CONTRACT.md` and `rune-ui/src/session/mod.rs` are preserved verbatim:

- `media_image::view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El`
- `media_compare::view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El`
- `media_gallery::LightboxState { pub open: bool, pub active_index: usize, pub items: Vec<String> }`
- `media_gallery::view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El`
- `media_player::view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El`
- `media_annotations::view_toolbar(s: &State, cx: &mut Cx<State>, key: &str) -> El`

Zero `trellis` imports anywhere in `rune-ui/src/session/media_*.rs`. Zero raw hex/RGB color literals (all colors come from `crate::theme::tok(cx)` and `crate::ui::scrim_color()`).

---

## Cargo Dependencies & Features Needed (Integrator-Owned `rune-ui/Cargo.toml`)

All 5 files compile against the current `rune-ui/Cargo.toml` without adding dependencies. To light up live hardware media decoding and compressed image decoding beyond the deterministic vector/procedural renderer, the integrator can add:

1. **Native video/audio playback (`rune` `"media"` / `"macos-media"` features)**:
   - Currently `rune-ui/Cargo.toml` enables `features = ["woff2", "native-file-dialog", "tooling"]` on `rune`.
   - Enabling `"media"` / `"macos-media"` unlocks `rune::Player` and `el().video(&player, SurfaceFit::Fit)` for live AVFoundation playback inside `media_player::view` (`VideoCard` / `AudioCard`).
   - Also wire a `media_player::poll(now, tx)` hook into `session::poll` (frozen in `session/mod.rs`) when live playback timer ticking is desired.
2. **Compressed raster image decoding (optional crate, e.g. `image = { version = "0.25", default-features = false, features = ["png", "jpeg", "webp", "gif"] }`)**:
   - `media_image.rs` already calls `methods::ArtifactBytes` in live mode (`!rune::is_headless()`) and decodes the returned standard base64 payload with a pure-Rust `decode_base64` helper.
   - `render_visual_surface` already supports displaying `rune::Pixels` via `el().pixels_fit(&pixels, SurfaceFit::Fit)`.
   - Once an image decoder crate is added to `Cargo.toml`, decode the PNG/JPEG/WebP bytes inside the `ArtifactBytes` callback into `Pixels::from_rgba(w, h, rgba)` and store in `ImageCardState.decoded_pixels`.

---

## Architectural Decisions

1. **Per-card interactive state storage (thread-local stores vs frozen `SessionState`)**:
   - `SessionState` in `rune-ui/src/session/mod.rs` is frozen and exposes only `pub media_lightboxes: BTreeMap<String, media_gallery::LightboxState>`.
   - To keep per-card zoom/pan cameras, compare wipe position/orientation, gallery active slide, player playhead/volume/rate/captions/A-B loop/regions, and annotation strokes/tool/drafts interactive without altering `SessionState`, each module keeps a `thread_local! { RefCell<BTreeMap<String, ...>> }` keyed by `"{prefix}:{ctx.pane_leaf}:{card_id}"`.
   - `s.session.media_lightboxes` is read and updated in lockstep by both `media_gallery::view` and `media_image::view` so external scenes (`s3-scenes`) can pre-open a lightbox directly via `s.session.media_lightboxes.insert(card_id, LightboxState { open: true, active_index, items })` without knowing the internal pane-prefixed key (`resolve_lightbox_key` checks both `card_id` and `key`).
   - If the integrator later prefers hoisting these maps into `SessionState`, each store is isolated behind `with_*_state_mut` / `snapshot_*_state` helpers.
2. **Headless determinism (zero disk/network I/O)**:
   - All RPC calls (`ArtifactBytes`, `MediaNotesGet`, `MediaNotesPut`, `SendInput`, `Steer`, `MediaControlReply`) guard on `if rune::is_headless() { return; }`.
   - `media_image::render_visual_surface` and `media_player::render_video_frame_canvas` / `render_waveform_canvas` generate rich, theme-aware, FNV-1a-seeded procedural vector compositions (`Shape` via `canvas_with`) that respond accurately to `ViewerCamera` zoom/pan (`media_to_screen`), split-wipe clipping (`compute_viewer_layout`), gallery slide index, and video playhead progress.
3. **Delegation from `media_image::view`**:
   - If an `Entry` routed to `media_image::view` contains `compare` / `before`+`after` payload fields, `media_image::view` delegates directly to `media_compare::view`.
   - If it contains multiple `images` / `items` / `slides` (or `mode == "gallery"`), `media_image::view` delegates directly to `media_gallery::view`.
   - Direct calls to `media_compare::view` and `media_gallery::view` also work standalone.
4. **Annotation coordinate parity**:
   - All W3C Web Annotation selectors (`FragmentSelector` with `xywh=percent:...`, `SvgSelector` with `<polygon>`/`<polyline>`, and `PointSelector` for Pin/Text) use normalized `[0.0, 1.0]` coordinates and convert into `rune_kit::media_viewer::AnnotationStroke` (`Rect`, `Freehand`, `Ellipse`) mapped through `media_to_screen` / `screen_to_media_clamped`.

---

## Assumptions About Other Lanes

1. **`session-transcript` / `message_tool.rs` dispatch**:
   - Assumes tool entries (`EntryKind::Tool`) for image, compare, gallery, video, and audio cards carry their structured metadata in `output` (or fallback to `input` / `meta`), supporting all React field aliases:
     - Image: `path`, `url`, `src`, `title`, `caption`, `alt`, `width`, `height`, `mime` / `mimeType`, `size` / `bytes`, `artifact_id` / `artifactId`, `notes`.
     - Compare: `before` / `after` (or `left` / `right` or `a` / `b`), `before_label` / `after_label` (`labelA` / `labelB`), `position` / `initialPosition`, `orientation` (`"horizontal"` | `"vertical"`).
     - Gallery: `images` / `items` / `slides` array of strings or objects `{ path, title, caption, width, height, mime }`, `active_index` / `activeIndex`.
     - Player: `kind` (`"video"` | `"audio"`), `path` / `url`, `mime` / `mimeType`, `title`, `caption`, `duration_ms` / `durationMs` / `duration`, `current_time_ms` / `currentTimeMs`, `fps`, `sample_rate` / `sampleRate`, `channels`, `peaks`, `captions` / `subtitles` / `vtt` / `tracks`, `regions` / `chapters`, `inline_playback` / `inlinePlayback`, `notes`.
   - Also supports `EntryKind::Vision { caption, image_path, mime }` in `media_image::view`.
2. **`panes` adapter (`openMediaTile`)**:
   - Calls `crate::panes::open_tile(s, TileKind::Media, ctx.session_id.to_owned(), Some(format!("media:{card_id}")), title, props, Some(DropEdge::Right), tx)` with `props = { "cardId", "path", "title", "mediaKind" }`.
   - Assumes `panes/tile_media.rs` reads `cardId`, `path`, `title`, and `mediaKind` (`"image" | "compare" | "gallery" | "video" | "audio" | "media"`).
3. **`s3-scenes` fixtures**:
   - `LightboxState` can be pre-seeded in `s.session.media_lightboxes` using either `entry.id` / `call_id` (`card_id`) or `media-gal:{pane_leaf}:{card_id}`.
   - Initial annotations can be embedded in `output.notes` (array of `wire::types::MediaNote` JSON objects) and are automatically seeded on first render for deterministic headless snapshots.
4. **Engine `media:control` events (`session/reduce.rs`)**:
   - `media_annotations::send_control_reply_rpc` and `MediaControlAction` / `MediaImageControlState` are ready to be called from `session/reduce.rs` when `Event::MediaControlRequested` arrives in live mode.

---

## Port Coverage Matrix

| React source | Rust target | Status | Notes |
|---|---|---|---|
| `media/image/types.ts` | `media_image.rs` | Fully ported | `ImageMediaSpec`, `ImageSlide`, `ImageCardMode`, flexible JSON extraction |
| `media/image/ImageMediaCard.tsx` | `media_image.rs` | Fully ported | `ViewerMode::Single`, zoom `-/fit/1:1/+`, wheel/drag/dblclick, annotate, copy, lightbox expand, Open in pane, loading/error/caption/meta |
| `media/image/ImageCompareCard.tsx` | `media_compare.rs` | Fully ported | `ViewerMode::SplitWipe`, `hit_test_wipe_handle`, `screen_to_wipe_position`, L\|R & T/B toggle, A/B badges, `%` pill, drag + keyboard arrows/Home/End/0 |
| `media/image/ImageGalleryLightbox.tsx` + `lightboxSafeArea.ts` | `media_gallery.rs` | Fully ported | Responsive 4:3 thumbnail grid, inline prev/next, fullscreen modal portal (`OVERLAY_MODALS`) with macOS 38pt safe area, filmstrip (`scroll_x`), counter (`2 / 6`), zoom/pan, keyboard nav |
| `media/image/AnnotationLayer.tsx` + `notesAdapter.ts` + `controlBus.ts` | `media_annotations.rs` | Fully ported | `Select/Rect/Polygon/Pen/Pin/Text/Eraser` palette, `AnnotationStroke` rendering, W3C fragment/SVG/point selectors, undo/clear, notes list with `@mm:ss` jump & delete, "Send feedback to agent", `MediaNotesGet`/`MediaNotesPut`/`MediaControlReply` RPC wiring |
| `media/player/AnnotationBridge.tsx` | `media_annotations.rs` + `media_player.rs` | Fully ported | Paused-frame annotation banner with `@mm:ss` badge, tool palette + overlay bound to current frame `t_ms` |
| `media/player/MediaPlayerCard.tsx` + `types.ts` | `media_player.rs` | Fully ported | Classification (`Video` / `Audio` / `Unsupported`) + `MediaInfoCard` fallback when `inline_playback == false` |
| `media/player/VideoCard.tsx` + `thumbnails.ts` + `captions.ts` + `transport.ts` | `media_player.rs` | Partly ported (UI 100%, native AV decoding pending `rune` `"media"` feature) | Full transport, scrub bar with chapter/A-B/pin markers & hover thumbnail preview, WebVTT/SRT captions parser & overlay, frame step `-1/+1`, speed `0.25×..2×`, volume/mute, fullscreen modal, paused-frame annotations, deterministic cinema frame canvas |
| `media/player/AudioCard.tsx` + `peaks.ts` + `transport.ts` | `media_player.rs` | Partly ported (UI 100%, live audio output pending `rune` `"media"` feature) | Zoomable (`1×..20×`) waveform peaks bar graph, played/unplayed split, region/A-B bands, playhead, hover timestamp, timeline note pins, region add/remove chips, speed/loop/volume/mute |
| `media/player/dispatcher.ts` | `media_player.rs` + `media_annotations.rs` | Partly ported | Pure transport/control helpers ported; engine `media:control` event hook awaits `session/reduce.rs` wiring |
| Save-to-disk download button (`save()`) | — | Not ported | Requires `rune::file_dialog` save wiring in live mode; Copy action + Open in pane are ported |
