# 236 — Native 3D layer: As-built notes (Lane P2 — the viewer)

Status: built on `feat/3d-layer` (2026-12-03).

## What landed

1. **Dependencies & Vite chunking (`crates/desktop/ui/package.json`, `bun.lock`, `vite.config.ts`)**
   - Replaced the `crates/desktop/ui/node_modules` symlink with a local `bun install`, then added exact contract dependencies: `three@0.187.0`, `@react-three/fiber@9.8.2`, `@react-three/drei@10.7.9`, `d3-force-3d@3.0.8`, and dev `@types/three@0.187.0`.
   - Added a `vendor-three` manual chunk (`three`, `@react-three/*`, `three-stdlib`, `d3-force-3d`) before the `d3-` recharts matcher so `d3-force-3d` stays in the lazy 3D bundle.
   - Measured Vite production bundle: `vendor-three` = **272.34 kB gz**, `Model3DStage` = **7.86 kB gz** (total **280.20 kB gz** ≤ 300 KB gz target), with zero references in `index.html` or the main entry chunk.

2. **`artifact_bytes` RPC (`crates/artifact/src/rpc_artifacts.rs`)**
   - Added `ArtifactBytes { bytes: String, mime: String }` and `artifact_bytes(path: PathBuf, session: Option<SessionId>) -> RpcResult<ArtifactBytes>` on `ArtifactArtifactsApi`.
   - Trailing `Option<SessionId>` preserves contract §10's 1-arg call `artifact_bytes(path)` while matching `get_attachment`'s private-tree authorization (`session`) and allowlisted path resolution (`resolve_attachment_file_with`).
   - Enforces `artifact::MAX_BYTES` before reading and maps 3D extensions (`glb`, `gltf`, `stl`, `3mf`, `scene3d`, `png`, `svg`) to the exact MIME types in contract §6.

3. **3D model viewer (`crates/desktop/ui/src/components/model3d/**`)**
   - `Model3DView.tsx`: zero static `three`/`r3f`/`drei` imports; probes `hasWebGL2()` first, then dynamically imports `Model3DStage.tsx` via `React.lazy` inside a `Suspense` + error boundary.
   - `Model3DStage.tsx`: orbit/zoom, six axis presets (`front`, `back`, `left`, `right`, `top`, `bottom`) + `iso`, fit-to-bounds framing, wireframe toggle (restores authored wireframe flags), two-point surface measure with drag guard + midpoint `<Html>` distance/delta readout, WebGL context-loss handling (drops to preview PNG fallback after 2 losses), and full GPU disposal on unmount.
   - `useModel.ts`: fetches model bytes via `artifact_bytes` (`rpc.ts`), caches raw `ArrayBuffer` only (8 entries / 32 MiB LRU; never retains GPU resources across unmounts), rejects external `buffers[].uri`/`images[].uri` in glTF/GLB (`"Self-contained GLB only"`), and lazily imports `GLTFLoader`, `STLLoader`, or `3MFLoader`.
   - `StageCanvas.tsx`, `camera.ts`, `theme.ts`, `fallback.tsx`, `dispose.ts`: exported for lane **P3 (`Scene3DView`)** to reuse the same r3f `<Canvas>`, `CameraRig`, `StageLights`, `StageGrid`, CSS-variable theme, and WebGL fallback.

4. **Artifact wiring (`Viewer.tsx`, `ArtifactCard.tsx`)**
   - `Viewer.tsx`: routes `kind === 'model'` to `ModelBody` (interactive `Model3DView` + `Model | Source` toggle when `a.source` is present).
   - `ArtifactCard.tsx`: adds `model` / `scene` to `TEXT_KINDS` (`false`) and `GLYPH` (`Box`); model cards render `a.preview` (or derived `<stem>.preview.png` sidecar) with fallback to the `Box` glyph on error.

## Integrator / follow-up notes

- **Wire bindings regeneration (Integrator):** run `just wire-schema-accept` and `just ts-desktop-from-fixtures` once P1 + P2 are integrated, then grep and remove:
  - `// 236-TEMP(wire)` in `crates/desktop/ui/src/components/model3d/rpc.ts` (switch `fetchArtifactBytes` to typed `api.artifact_bytes`).
  - `// 236-MIRROR(P1)` in `crates/desktop/ui/src/components/model3d/rpc.ts`, `crates/desktop/ui/src/components/chat/ArtifactCard.tsx`, and `crates/desktop/ui/src/components/model3d/card.test.ts` (replace `ExtendedKind` with regenerated `Kind`).
- **Scene3D (`kind === 'scene'`):** `Viewer.tsx` currently routes only `model` (P2 scope); P3/P4 will add the `scene` branch using `Scene3DView` built atop `StageCanvas.tsx`, `camera.ts`, `theme.ts`, and `fallback.tsx`.
- **O7 (web client):** `fetchArtifactBytes` uses `RpcClient.call('artifact_bytes', ...)` over the existing JSON-RPC transport (same path as `get_attachment`), so no extra HTTP route or CSP change was needed.
- **Playwright / 20-cycle WebGL soak:** deferred to integration once the engine binary with P0+P1+P2 is built and running; unit tests cover camera framing/presets, measure math, fallback decisions, GPU disposal, kind routing, `ArtifactCard` preview rendering, and real `/tmp/forma-scout/out/flange.glb` parsing via `GLTFLoader`.
