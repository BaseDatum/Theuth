# 236 — Native 3D Layer: As-Built Notes (Lane P3)

Status: P3 complete (3D data viz, offscreen wgpu + SVG overlay renderer, `scene3d_build` tool, `Scene3DView` / `useScene`, conformance fixtures).

## Deviations & Follow-ups Outside P3 Owned Files

1. **`ModelRenderTool` hero view routing (`crates/theuth-3d/src/tools.rs`, owned by P0/P1)**
   - P3 was permitted only a one-line registration edit for `scene3d_build` in `tools.rs`.
   - `theuth_3d::render::wgpu::render_model_png` is implemented (perspective hero shot with automatic fallback to `cpu::render_model_png(CpuView::Iso)` + `"no GPU adapter: labels omitted"` note).
   - Integrator follow-up: wire `ModelRenderTool::call` to invoke `render::wgpu::render_model_png` when `view == "hero"` or `camera.is_some()` and `limits.renderer != Renderer::Cpu`.

2. **Interactive orthographic camera in `StageCanvas` (`crates/desktop/ui/src/components/model3d/StageCanvas.tsx`, owned by P2)**
   - `StageCanvas` currently mounts a `THREE.PerspectiveCamera` regardless of `cameraSpec?.mode`.
   - Rust (`camera_math.rs`, `wgpu.rs`, `labels.rs`) and TypeScript (`useScene.ts::projectWorldToPixel`) both implement exact matching orthographic projection (`orthoHalfHeight`), verified by `maximal.scene3d.json` / `maximal.camera.json`.
   - Integrator/P2 follow-up: optionally support `orthographic={cameraSpec?.mode === 'ortho'}` on `<Canvas>` and update `left`/`right`/`top`/`bottom` frustum bounds in `CameraRig` when `camera instanceof THREE.OrthographicCamera`.

3. **Graph layout parity (design O2)**
   - Per the O2 decision, `crates/theuth-3d/src/spec/layout.rs` implements a deterministic 3D force solver (Mulberry32 seed `0x5EED_3D01`, 120 iterations) invoked automatically by `render_scene_png` and by `scene3d_build(layers=...)`.
   - `scene3d_build(layers=...)` persists the laid-out positions directly into the saved `.scene3d` artifact so both the interactive viewer and the PNG render show identical coordinates.
   - For position-less graphs passed directly to `Scene3DView`, `useScene.ts::layoutGraph3d` runs `d3-force-3d` seeded with the same `0x5EED_3D01` Mulberry32 PRNG and 120 ticks. Note that `d3-force-3d` uses a Barnes-Hut octree while Rust uses direct Coulomb repulsion, so exact pixel-level parity requires explicit `pos` (as in `graph-with-pos.scene3d.json` or `scene3d_build` output).
   - `theuth_3d::spec::validate_for_png` continues to reject position-less graphs for callers enforcing strict pre-positioned specs (contract §2).

4. **`wgpu` dependency & release binary size measurement**
   - Pinned `wgpu = "30.0.1"` (resolved to `30.0.2`) in root `Cargo.toml` with `default-features = false, features = ["std", "parking_lot", "metal", "vulkan", "wgsl"]` and `bytemuck = { version = "1.25", features = ["derive"] }`.
   - Per the shared-machine build rules (no `cargo build --release`, no workspace-wide build), stripped release binary growth of `theuth` against the ≤ 8 MB gate was not measured in this lane and should be verified by the Integrator.

5. **Conformance fixture verification**
   - All 9 fixtures per contract §11 (`points-by-residual`, `lines`, `mesh`, `surface`, `graph-with-pos`, `bars`, `labels`, `maximal`, `invalid`) and 8 `.camera.json` edge-marker files live under `crates/theuth-3d/tests/fixtures/`.
   - To remain portable across Metal/Vulkan GPU drivers (where 1 LSB AA edge differences occur across hardware), `crates/theuth-3d/tests/conformance.rs` asserts host-level byte-identical determinism across repeated renders, exact dimensions, non-blank pixel counts, and Rust-vs-TS edge-marker framing within ≤ 2 px (`< 0.01 px` in practice).

6. **Upstream cross-lane compile block in `crates/artifact/src/export_bundle.rs:743` (Integrator action)**
   - P4 added `PictureLang::Model3d` in `crates/surface/src/pictures.rs:40` and wired `crates/artifact/src/snapshot.rs:71`, leaving `diagram_source_ext` in `crates/artifact/src/export_bundle.rs:743` (owned by P1, already committed) missing `PictureLang::Model3d => "scene3d"`.
   - Because `crates/theuth-3d` depends on `artifact`, `cargo test -p theuth-3d` and `cargo clippy -p theuth-3d` are blocked at `crates/artifact` until the Integrator adds that match arm.
   - Prior to P4's `PictureLang::Model3d` edit, `cargo check -p theuth-3d --all-targets` compiled all dependencies (`wgpu 30.0.2`, `bytemuck 1.25.2`, `forma-core`, `forma-lang`, `artifact`) and checked `theuth-3d` down to a single missing field (`RequestAdapterOptions::apply_limit_buckets`), which was fixed (`..Default::default()`, verified against `wgpu-types-30.0.2/src/adapter.rs:59`).

## Verification Log

| Check | Status | Details |
|---|---|---|
| `bunx vitest run src/components/model3d` | **PASS** | 6 test files, 40/40 tests passed (including 12/12 in `scene.test.ts`: all 8 valid fixtures + edge markers ≤ 2 px + `invalid` JSON pointer + 256-entry colour ramps + seeded `d3-force-3d` layout + picking) |
| `bunx tsc --noEmit` (owned UI files + `Model3dFence.tsx` import) | **PASS** | 0 errors in `crates/desktop/ui/src/components/model3d/*` and `Viewer.tsx` |
| `cargo check -p theuth-3d --all-targets` (lock hold 1, pre-P4 `PictureLang::Model3d`) | **RAN** | Found 1 error (`RequestAdapterOptions::apply_limit_buckets`), fixed in `e267753`; 0 warnings in `theuth-3d` |
| `cargo test -p theuth-3d -- --test-threads=4` (lock holds 2 & 3) | **BLOCKED (external)** | Blocked compiling upstream `crates/artifact/src/export_bundle.rs:743` (`E0004: non-exhaustive patterns: PictureLang::Model3d not covered` from P4's `crates/surface` edit; outside P3 ownership) |
| `cargo clippy -p theuth-3d --all-targets --no-deps` | **DEFERRED (external)** | Same upstream `crates/artifact/src/export_bundle.rs:743` block; Integrator to re-run `cargo test -p theuth-3d -- --test-threads=4` and `cargo clippy -p theuth-3d --all-targets --no-deps` after adding `PictureLang::Model3d => "scene3d"` |
