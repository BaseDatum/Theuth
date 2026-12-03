# 236 — Native 3D layer: P4 (Surfaces) As-Built Notes

Status: P4 complete (2026-12-03), branch `feat/3d-layer`.
Contract: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) §7–§9, §12 row P4.
Design: [`236-3d-layer.md`](./236-3d-layer.md) §8, §13 P4.

## 1. Crate Dependency Graph & `// 236-MIRROR(P3)` Shims

`crates/theuth-3d` depends on `artifact`, and `artifact` depends on `surface`. Adding `theuth-3d` to `crates/surface/Cargo.toml` or `crates/artifact/Cargo.toml` would create a workspace dependency cycle (`surface -> theuth-3d -> artifact -> surface`).

To preserve the frozen contract without editing crates outside P4's lane:

1. **Rust `.scene3d` mirror (`crates/surface/src/{spec,validate}.rs`)**: marked `// 236-MIRROR(P3)`. Mirrors `theuth_3d::scene::Scene3d`, all seven `Layer` variants, every cap in `limits.rs`, and all validation rules verbatim (`validate_scene3d`, `parse_and_validate_scene3d`). `crates/decks/src/binding.rs` (`evaluate_model3d`) and `crates/artifact/src/snapshot.rs` (`FenceLang::Model3d`) validate through `surface::parse_and_validate_scene3d`.
2. **TypeScript zero-`three` `.scene3d` validator (`crates/desktop/ui/src/components/chat/Model3dFence.tsx`)**: marked `// 236-MIRROR(P3)`. Mirrors `theuth_3d::spec::validate` (`validateScene3dSpec`, `parseScene3dJson`) with zero runtime imports from `three`, `@react-three/fiber`, `@react-three/drei`, or `d3-force-3d`, so `registry.tsx`, `Model3dFence.tsx`, boards, and Decks keep the 3D bundle strictly lazy.
3. **Integrator cleanup option**: if desired, extract a leaf crate `crates/theuth-3d-spec` (depending only on `serde`/`schemars`) used by `theuth-3d`, `surface`, and `decks`, then delete the Rust mirror.

## 2. Engine Wiring Needed at Integration (Outside P4 Files)

1. **Wire `model3d` fence PNG rendering into `artifact::snapshot`**:
   - `crates/artifact/src/snapshot.rs` implements `FenceLang::Model3d` and short-circuits in `render_gated` before checking `live` or `backoff_until`, **never** publishing `FenceSnapshotRequested` or `FenceSnapshotResolved` (contract §9, design L9).
   - Because `artifact` cannot depend on `theuth-3d`, `snapshot.rs` exposes:
     ```rust
     pub type Model3dRenderer =
         Arc<dyn Fn(&str, u32, Appearance, u32) -> Result<Vec<u8>, String> + Send + Sync>;
     pub fn register_model3d_renderer(renderer: Model3dRenderer);
     ```
   - **Integrator action** (in `crates/theuth`, `ThreeDPlugin` startup): register a closure that parses the JSON via `theuth_3d::spec::parse`, maps `artifact::snapshot::Appearance` + `(width * scale).min(1568)`, and calls `theuth_3d::render::render_scene_png`.
   - Until registered, `render_gated` returns `SnapshotOutcome::NoRenderer` (zero `FenceSnapshotRequested` events), and `paint()` falls back cleanly to the `▦ scene · N layers · M points` text summary.

2. **One-line exhaustive match outside P4 (`crates/artifact/src/export_bundle.rs:742-748`)**:
   - `crates/artifact/src/export_bundle.rs` (owned by P1) has `fn diagram_source_ext(lang: PictureLang)` matching `Mermaid`, `JsonRender`, and `Openui` exhaustively.
   - **Integrator action**: add `PictureLang::Model3d => "scene3d",` at line 747 so `artifact` (and downstream `decks`) compiles with `PictureLang::Model3d`.

3. **Regenerate wire/TS bindings (`just wire-schema-accept`, `just ts-desktop-from-fixtures`)**:
   - `crates/desktop/ui/src/rpc/bindings/surface-catalog.json` still reflects 60 components (pre-`Model3D`/`Scene3D`), so `src/components/chat/surface/catalog.test.ts` currently reports `+ "Model3D"` and `+ "Scene3D"`.
   - When regenerating `surface-catalog.json`, update `catalog.test.ts`:
     - Update the expected component count from `60` to `62`.
     - Teach `fromZod` / `fromJson` to accept `z.unknown()` for `Scene3D.props.spec` (per contract §7: *"zod (`catalog.ts`): `model3DProps`, `scene3DProps` mirroring the structs, with `spec` as `z.unknown()` plus a runtime `validateScene3d` call in `registry.tsx`'s component"*).
   - Remove the single `// 236-TEMP(wire)` cast in `crates/desktop/ui/src/components/decks/useDeckLive.ts` once `src/rpc/bindings/method.decks.input.ts` includes `'model_3d'` in `SectionKind`.

## 3. Minimal Additive Companion Files Touched for Exhaustive Compilation

All additions are strictly additive and inside P4's surface areas (no other lane owns these files per contract §12):

- `crates/surface/src/{prompt,export,lib}.rs`, `crates/surface/fixtures/json-render/valid-3d.json`, `crates/surface/tests/golden/valid-3d-w{60,100}.txt`: `EXAMPLES` array (60 → 62), exhaustive `Component` / `PictureLang` matches, and catalog-coverage fixture + TUI golden snapshots for `Model3D`/`Scene3D`.
- `crates/document/src/wb/{place,outline,engine,tools}.rs`: `CardKind::Model` default size `(360, 320)`, outline summary, `Source::Model` placement/update validation (`artifact`, `view`, `height`), and `WbPlaceArgs` doc comment.
- `crates/desktop/ui/src/components/decks/{types.ts,deck-format.ts,deck-bind.ts,DeckView.tsx,useDeckLive.ts}`: `'model_3d'` in `SectionKind`, label `'3D Scene'`, client bind status, and `DeckModel3dSection` host.
- `crates/desktop/ui/src/components/whiteboard/{canvas/model.ts,canvas/lod.ts,canvas/fit.ts,OutlineView.tsx,add.ts}`: `'model'` in `CardKind`/`Source`, `readSource`, `BUDGETED`, `FIT_KINDS` (`fits_content: true`), `VERSIONED` (`in_place: false`), `KIND_LABEL`, and `SIZE`.

## 4. Contract Alignment Notes

- `SectionKind::Model3d` carries `#[serde(rename = "model_3d")]` because `#[serde(rename_all = "snake_case")]` on `Model3d` would otherwise produce `"model3d"` instead of contract §8's `"model_3d"`.
- `Model3DView` and `Scene3DView` are lazy-loaded via `React.lazy` in `registry.tsx`, `Model3dFence.tsx`, `DeckSurfaceSection.tsx`, `bodies.tsx`, and `CardSheet.tsx`, keeping `three`/`r3f`/`drei` out of the main bundle and preserving existing Vitest mocks.
- `crates/surface/src/spec.rs` `Model3D` and `Scene3D` appear directly after `Heatmap` in declaration order (matching `catalog.ts` and `catalog.rs`).
