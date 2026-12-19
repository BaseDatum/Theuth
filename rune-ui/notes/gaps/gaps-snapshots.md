# Lane `gaps-snapshots` — Integrator Notes

Owner of Gap #3 (Diagram snapshots & HTML page preview probes):
- `rune-ui/src/snapshot/mod.rs` (new)
- `rune-ui/src/snapshot/fence.rs` (new)
- `rune-ui/src/snapshot/page_preview.rs` (new)
- `rune-ui/src/snapshot/typst.rs` (new)
- `rune-ui/src/session/diagram_frame.rs` (updated)

---

## 1. Required Integrator Edits (outside owned files)

### A. `rune-ui/src/main.rs`

Add `mod snapshot;` in alphabetical order alongside the other top-level modules (around line 21, right after `mod sidebar;`):

```rust
mod sidebar;
mod snapshot;
mod status;
```

*(Note: `mod web;` and `mod three_d;` are also required by their respective lanes and consumed by `crate::snapshot`.)*

### B. `rune-ui/src/app.rs`

1. **`setup` (line 150)**: register the Rune `Waker` so background snapshot/clipboard workers wake `poll` without idle timers:

```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::snapshot::setup(waker);
}
```

*(Clone `waker.clone()` if also passing it to `crate::web::setup`, `crate::typst_doc::...`, etc.)*

2. **`on_event` (lines 120–132)**: `crate::session::on_event` already calls `diagram_frame::on_event(s, ev, tx)`, which now delegates directly to `crate::snapshot::on_event(s, ev, tx)`. Optionally you may also call `crate::snapshot::on_event(s, ev, tx);` directly in `app::on_event` — both `fence` and `page_preview` deduplicate active requests by id, so calling once or twice is safe.

3. **`poll` (lines 154–195)**: drive snapshot timeout deadlines, HTML page-preview settle/load timers, and async clipboard/save actions:

```rust
    let status_changed = crate::status::poll(s, now, tx);
    let snapshot_changed = crate::snapshot::poll(s, now, tx);
    meta_changed
        || composer_changed
        || sidebar_changed
        || panes_changed
        || session_changed
        || pane_req_changed
        || status_changed
        || snapshot_changed
```

4. **`view` (lines 294–301)**: mount `crate::snapshot::host_view(s, cx)` inside `root` (zero size / zero overhead when idle; mounts offscreen `crate::web::web_view` slots only while an `ArtifactPagePreviewRequested` probe is active):

```rust
    let mut root = el()
        .key("app/window")
        .role("window")
        .label(WINDOW_TITLE)
        .w_full()
        .h_full()
        .system_material(SystemMaterial::Sidebar)
        .fill(t.background)
        .on_key_preview(on_key_preview)
        .child(frame)
        .child(crate::snapshot::host_view(s, cx));
```

### C. `rune-ui/Cargo.toml`

**No new dependencies or features are required.** All APIs used (`rune::Runtime::with_text`, `rune::text::TextSystem`, `Runtime::capture_subtree_pixels`, `Tx::capture_subtree_with`, `Tx::copy_image_then`, `rune::ImageCache`, `rune::svg_rgba_with_options`, `rune::encode_png_rgba8`, `rune_kit::mermaid::try_svg_bare`) are already enabled by `rune`'s default features (`cpu-boot`, `png`, `svg`, `svg-raster`, `text-full`, `full-runtime`) and existing `rune-ui/Cargo.toml` dependencies.

### D. Optional 1-line polish in `rune-ui/src/session/surface/openui.rs`

During `FenceLang::Openui` snapshots, `fence.rs` passes `session_id: ""` which already suppresses the `"Open as app"` toolbar button (`openui.rs:624`). The `"Show source"` toggle button at `openui.rs:678` is still rendered unless guarded. Optionally wrap the toolbar attachment in `openui.rs` with:

```rust
if !crate::snapshot::is_snapshot_mode() {
    // attach toolbar
}
```

---

## 2. Seam Usage & Design Decisions

### SEAM W (`crate::web`)
- **`FenceLang::Html` snapshots** (`snapshot/fence.rs`) call `crate::web::web_snapshot(&spec, width, scale, done)` directly with `WebSource::Html`, `WebSandbox::Artifact`, `themed: true`, `transparent: false`. Because `WebSpec` doesn't carry an explicit `dark: bool` override separate from the live window theme, `snapshot::inject_html_appearance_override(&html, dark)` injects a `<style data-theuth-snap-appearance>` block setting `:root` CSS variables (`--background`, `--foreground`, `--bg-page`, etc.) and `color-scheme` from `theme::dark()`/`theme::light()` so dark/light snapshot requests match the requested `ArtifactAppearance` even when the live window uses the opposite theme.
- **`ArtifactPagePreviewRequested` probes** (`snapshot/page_preview.rs`) need `content_height`, `console: Vec<ConsoleLine>`, and `loaded: bool`, which `web_snapshot` does not return (it returns PNG bytes). Therefore `page_preview.rs` uses `crate::web::web_view` inside `snapshot::host_view(s, cx)` pinned offscreen at `(-10000, 0)` with `opacity(0.0)` (exact mirror of React `page-preview.ts`'s hidden iframe). It consumes `WebEvent::Loading(false)`, `WebEvent::ContentHeight(h)`, and `WebEvent::Console { level, text }` and implements the exact `SETTLE_MS = 300`, `MEASURE_MS = 6000`, `LOAD_MS = 10_000`, height clamp `80..=2000`, and console clamp `20 × 500 chars` with omission warning.

### SEAM D (`crate::three_d`)
- **`FenceLang::Model3d` snapshots** (`snapshot/fence.rs`) call `crate::three_d::render_png(&spec, px_w, px_h, done)` directly. If `req.source` parses as a JSON object it is passed as `ViewerSpec.scene` (`Scene3D` spec); otherwise it is passed as `ViewerSpec.model = Some(ModelSource::Bytes { data, format: ModelFormat::Forma })`.

### Off-thread Rune CPU renderer (`JsonRender`, `Openui`)
- A single lazy background worker thread (`theuth-fence-snapshot`) owns a warm `rune::Runtime<State>` initialized with `rune::text::TextSystem::new(theme::font::FONTS, theme::font::FAMILIES)`.
- Advantages:
  - Runs 100% off the UI thread (zero main-thread stalls, zero startup cost until the first snapshot arrives).
  - Honors the exact requested `ArtifactAppearance` (`rt.set_system_dark(dark)`), `width` (with D4 width widening up to `MAX_FRAME = 1600`), and D4 scale ladder `[requested, 1.5, 1.0]` enforcing `MAX_SIDE = 8000` and `MAX_PNG_BYTES = 4 MiB`.
  - Renders through the exact live transcript renderers (`surface::view_json_render_fence_with_ctx`, `surface::openui::view_openui_fence`) under `SnapshotModeGuard` so `diagram_frame` omits floating toolbars and extra toolbar padding.
  - Works even when the desktop window is hidden/minimized.

### Typst block snapshots (`snapshot/typst.rs`)
- `crates/typeset/Cargo.toml` uses `.workspace = true` inherited from the root repo workspace, whereas `rune-ui/` is an isolated Cargo `[workspace]`. Path-depending on `../crates/typeset` from `rune-ui/Cargo.toml` would fail Cargo manifest resolution.
- Meanwhile, the engine's `render_visual(kind: "typst")` already runs `typeset::picture` headlessly on the engine side (`crates/artifact/src/render_tool.rs`), and `FenceLang` in the wire schema is `JsonRender | Mermaid | Openui | Html | Model3d`.
- `snapshot/typst.rs` provides `render_typst_block` (compiles via `methods::TypstCompile` RPC with themed `types::Theme` and `Layout::Inline`, then rasterizes page 1 SVG to a D4-bounded PNG + standalone SVG off-thread) and `rasterize_typst_svg` for direct off-thread export/snapshot use with zero extra `Cargo.toml` dependencies.

### `diagram_frame.rs` Copy PNG / Save PNG parity
- Preserves all 17 existing public types/functions and signatures.
- Hides floating toolbar, extra `pt(38.0)` toolbar clearance, and fullscreen modal when `crate::snapshot::is_snapshot_mode()` is true (matching React `DiagramFrame.tsx`'s `useSnapshot()`).
- Wraps every diagram body in a keyed capture container (`{tf_key}:capture`) filled with the card's opaque surface color.
- Enables **Copy PNG** and **Export as PNG…** for **all** `DiagramFrame` instances:
  - SVG-backed diagrams (Mermaid, etc.): Copy SVG (standalone with opaque background + checkmark auto-reset via `schedule_copy_reset`), Copy PNG (off-thread SVG rasterization -> `ImageCache::rgba` + `img.wait()` on worker -> `Tx::copy_image_then`), Export as SVG… (off-thread write), Export as PNG… (immediate Save File dialog + off-thread D4 rasterization & write).
  - Non-SVG diagrams (all 25 native Rune `json-render` canvas diagrams): Copy PNG (`Tx::capture_subtree_with` at 2× -> worker `ImageCache::rgba` + `wait()` -> `Tx::copy_image_then` + checkmark auto-reset) and Export as PNG… (`Tx::capture_subtree_with` at 2× -> worker PNG encode -> `save_bytes_dialog` -> off-thread write).

---

## 3. Compliance & Performance Checklist
- `#![forbid(unsafe_code)]`: zero `unsafe` blocks across all files.
- No color literals outside `src/theme.rs`: all colors sourced from `theme::tok(cx)` / `theme::dark()` / `theme::light()`.
- No blocking work on UI thread: SVG rasterization, PNG encoding, Rune CPU subtree rendering, `Image::wait()`, and `std::fs::write` all run on background worker threads.
- `snapshot::poll` returns `true` only when `page_preview`'s mounted host set changes, and arms zero timers when no snapshots or page previews are active.
