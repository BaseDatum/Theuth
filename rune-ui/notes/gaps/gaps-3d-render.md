# Lane `gaps-3d-render` — Integrator Notes

Owner of **SEAM D** (`crate::three_d` under `rune-ui/src/three_d/`).

Implements the real interactive hardware-accelerated 3D viewer (`wgpu 31` + CPU software fallback) and offscreen PNG renderer for models (`GLB`, `glTF`, `STL`, `OBJ`, `PLY`, `Forma`) and `.scene3d` v1 data visualizations.

---

## Required Integrator Edits (Outside Owned Files)

### 1. `rune-ui/Cargo.toml`
Add these dependencies under `[dependencies]` (every exact version is already present in the local Cargo cache `~/.cargo/registry/src/`):

```toml
wgpu = "31"
bytemuck = { version = "1", features = ["derive"] }
pollster = "1"
png = "0.18"
gltf = "1.4"
stl_io = "0.11"
tobj = "4"
```

> **Note on workspace isolation**: `rune-ui/Cargo.toml` defines its own `[workspace]`, so it cannot path-depend on `../crates/theuth-3d` or `../crates/theuth-3d-spec` (both use `*.workspace = true` referencing the root workspace). `rune-ui/src/three_d/` is therefore self-contained using only cached crates.io dependencies and mirrors the canonical `theuth-3d-spec` v1 JSON schema identically.

### 2. `rune-ui/src/main.rs`
Add the module declaration alongside the other top-level modules (e.g. near `mod theme;` around line 23):

```rust
mod three_d;
```

### 3. `rune-ui/src/app.rs`
Wire the event-loop `Waker` and UI-dirty poll hook so background 3D frame uploads (`NativeSurface::push_bytes`) and off-thread model/scene loads wake the Rune window immediately with zero idle CPU:

1. In `fn setup(_s: &mut State, _waker: Waker)` (around line 150):
```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::three_d::init_waker(waker);
}
```

2. In `fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (around line 187, right before the final `||` return expression):
```rust
    let three_d_changed = crate::three_d::take_pending_ui_updates();
```
and include `|| three_d_changed` in the returned boolean expression.

---

## Seam D Status & Deviations

All frozen SEAM D signatures in `rune-ui/src/three_d/mod.rs` match the contract verbatim:

- `pub enum ModelFormat { Glb, Gltf, Stl, Obj, Ply, Forma }`
- `pub enum ModelSource { Bytes { data: Arc<[u8]>, format: ModelFormat }, Path(PathBuf), Url(String) }`
- `pub struct ViewerSpec { pub key: String, pub model: Option<ModelSource>, pub scene: Option<serde_json::Value>, pub view: Option<String>, pub wireframe: bool, pub measure: bool, pub height: f32, pub dark: bool }`
- `pub enum ViewerEvent { Loaded { triangles: u64, bounds: [f32; 6] }, Error(String), Picked(Option<String>), CameraChanged }`
- `pub enum ViewerCmd { ResetView, SetView(String), Wireframe(bool), Measure(bool), Screenshot }`
- `pub fn viewer<S: 'static>(spec: &ViewerSpec, cx: &mut Cx<S>, on_event: impl Fn(&mut S, ViewerEvent, &mut Tx) + 'static) -> El`
- `pub fn viewer_command(key: &str, cmd: ViewerCmd)`
- `pub fn render_png(spec: &ViewerSpec, width: u32, height: u32, done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static)`

### Non-breaking Additions
- `pub fn init_waker(waker: rune::Waker)` — registers the app waker for `NativeSurface` and background loads.
- `pub fn take_pending_ui_updates() -> bool` — returns `true` only when a viewer's visible overlay state or async event queue changed (zero-idle polling).

### Coordination with `gaps-3d-host` (`rune-ui/src/session/model3d_card.rs`)
- Inspected `model3d_card.rs` (`build_stage_with_overlays` and `parse_picked_point`):
  - Because `model3d_card.rs` renders the outer card toolbar, title pill, legend, colorbar, and hover/pick readout, `three_d::viewer` renders the clean 3D viewport plus only camera-projection-dependent overlays (projected 3D `.scene3d` axis ticks/titles/annotations, projected 3D measurement midpoint distance pill, loading overlay, error+retry overlay, and transient screenshot toast).
  - When `measure` mode is active and the user clicks a 3D surface point, `three_d::viewer` emits `ViewerEvent::Picked(Some(r#"{"point":[x,y,z]}"#))` which matches `model3d_card::parse_picked_point` directly.
  - When `measure` mode is inactive and the user hovers/clicks a `.scene3d` item or mesh, `three_d::viewer` emits `ViewerEvent::Picked(Some("Title: detail"))`.

---

## Design Decisions

1. **Zero-commit 60 fps rendering**: Frames are rendered on a dedicated `Condvar`-driven background worker thread (`theuth-3d-render`) that sleeps at 0% CPU when idle, and published directly to `rune::native_surface::NativeSurface` via `Format::Rgbx` (zero R/B channel swizzle). Orbit, pan, zoom, and damping call `tx.live_only()` so Rune never re-runs `view()` or Taffy layout during camera drags.
2. **Zero optional GPU features**: `wgpu 31` is initialized with `wgpu::Features::empty()` so it runs on 100% of Metal, Vulkan, and DX12 adapters. Wireframe mode draws deduplicated triangle edge segments via a portable `LineList` pipeline instead of requiring `POLYGON_MODE_LINE`.
3. **Headless / no-GPU safety**: If no `wgpu` adapter is available (or on unrecoverable device loss), `gpu::render_frame_rgba` falls back seamlessly to a built-in z-buffered CPU 3D perspective rasterizer so both interactive viewing and `render_png` still work.
4. **Canonical `.scene3d` v1 schema + aliases**: `scene3d.rs` parses the exact `theuth-3d-spec` v1 schema (`v`, `title`, `camera { mode, target, distance, yaw, pitch, fov }`, `axes`, `legend`, `caption`, and all 7 layers: `points`, `lines { segments }`, `mesh { vertices, indices }`, `surface { grid, heights, ramp }`, `graph { nodes, edges { arrow } }` with seeded Mulberry32 deterministic 3D force layout, `bars`, `labels { items { text, at } }`), while also accepting legacy aliases (`polylines`, `triangles`, `xs/zs/ys`, `pos`).
5. **External glTF safety**: Matching `useModel.ts::findExternalGltfRefs`, `ModelSource::Bytes` glTF inputs that reference non-`data:` external buffers return an actionable error instead of reading arbitrary disk paths. `ModelFormat::Forma` accepts evaluated GLB bytes or `.scene3d` JSON directly, and returns a clear diagnostic for unevaluated Forma source text.
6. **Async `ViewerEvent` delivery without requiring `&mut S` in `view()`**: Background loads queue `ViewerEvent::Loaded` / `ViewerEvent::Error` and bump an `event_seq` counter; `viewer()` attaches a zero-size `.inert()` sentinel keyed by `event_seq` whose `on_mount` drains and dispatches queued events with `(&mut S, &mut Tx)`.
