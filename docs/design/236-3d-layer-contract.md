# 236 — Native 3D layer: LANE CONTRACT (frozen for the build)

Status: contract rev 1 (2026-12-03). Binding for builders **P0–P6** and the **Integrator**.
Companion design: [`236-3d-layer.md`](./236-3d-layer.md).

Every lane codes against these exact crate names, type names, field names, serde tags, tool names, config keys and file boundaries. **Do not rename.** A blocking mismatch is recorded in `docs/design/236-as-built-P<n>.md`, not fixed in a file you do not own.

---

## 0. Rules for all builders

1. **Disjoint ownership.** Each phase edits only the files listed for it in the design (§13) and repeated in §12 here. Everything else is read-only. Never fix a compile error outside your files.
2. **The catalog is three mirrors.** A json-render component exists only when `crates/surface/src/spec.rs`, `crates/desktop/ui/src/components/chat/surface/catalog.ts` and `crates/surface/src/render.rs` all accept it. A lane that adds one adds all three plus `registry.tsx`, in one commit.
3. **No wire/schema churn except one RPC.** Only P2 may add `artifact_bytes` and its binding; only the Integrator regenerates `crates/theuth/tests/fixtures/wire/*` and `crates/desktop/ui/src/rpc/bindings/*` (`just wire-schema-accept`, `just ts-desktop-from-fixtures`). No `SESSIONS_WIRE_SCHEMA` change: nothing here replicates.
4. **Dependency additions, exact.** Workspace: `forma-core`, `forma-lang` (git, `rev = "eb7d3ac…"`), `wgpu` (pinned at build), `bytemuck`. UI: `three`, `@react-three/fiber`, `@react-three/drei`, `d3-force-3d`. Nothing else without asking.
5. **Temporary shims** carry `// 236-MIRROR(P<n>)` (a local mirror type) or `// 236-TEMP(wire)` (a TS type waiting on regenerated bindings). The Integrator greps and removes both.
6. **No forma type leaves `crates/theuth-3d`.** If a `PolyMesh`, `Scene`, `Observation` or forma error string appears in another crate's public API, the lane is wrong.

---

## 1. Crate layout (`crates/theuth-3d`)

```
Cargo.toml
src/lib.rs                  pub mod scene; spec; backend; render; tools; limits; pub use scene::*
src/limits.rs               every cap in design §11 as a const + a Limits struct built from config
src/scene/mod.rs            Scene3d, Model, Camera, Layer, Style, BBox, Palette
src/scene/validate.rs       spec legality + caps (shared by tools, Decks, fences)
src/spec/mod.rs             parse/serialize a Scene3d document for artifacts, Decks and fences (validate + caps facade)
src/backend/mod.rs          trait Kernel, KernelError, EvalOpts, Format
src/backend/forma.rs        FormaKernel: eval, export, merge (the #58 workaround)
src/eval.rs                 the worker: semaphore, token bucket, spawn_blocking, catch_unwind, zombies
src/render/mod.rs           render_model_png, render_scene_png, RenderOpts, Png
src/render/cpu.rs           forma ortho (thumbnails, fallback)
src/render/wgpu.rs          offscreen perspective renderer (device, pipeline, readback)
src/render/labels.rs        SVG overlay (axes ticks, labels, legend) -> artifact::svg::rasterize
src/tools.rs                pub async fn register(rt: &Runtime, three_d: Arc<ThreeD>)
tests/fixtures/*.scene3d.json
tests/conformance.rs
```

`crates/theuth-3d` is a workspace member by the `crates/*` glob; no `Cargo.toml` edit is needed for membership, only for the two git dependencies in `[workspace.dependencies]`.

---

## 2. Scene types (the interchange and the internal model)

```rust
// crates/theuth-3d/src/scene/mod.rs
pub const SCENE_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Scene3d {
    pub v: u32,                                    // must equal SCENE_VERSION
    pub title: Option<String>,                     // ≤ 120 chars
    pub camera: Camera,
    pub axes: Option<Axes>,
    pub layers: Vec<Layer>,                        // 1..=8
    pub legend: Option<Legend>,
    pub caption: Option<String>,                   // ≤ 400 chars
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Camera {
    pub mode: CameraMode,                          // "perspective" | "ortho"
    pub target: [f64; 3],                          // finite, |x| ≤ 1e6
    pub distance: f64,                             // 0.01..=1e5
    pub yaw: f64,                                  // degrees, -360..=360
    pub pitch: f64,                                // degrees, -89..=89
    pub fov: Option<f64>,                          // degrees 10..=100, perspective only
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CameraMode { Perspective, Ortho }

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Axes {
    pub x: Option<AxisLabel>, pub y: Option<AxisLabel>, pub z: Option<AxisLabel>,
    pub grid: Option<bool>,                        // default true
    pub ticks: Option<u32>,                        // default 5, max 20
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AxisLabel { pub label: String }        // ≤ 40 chars

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layer {
    Points(PointsLayer),      // tag "points"
    Lines(LinesLayer),        // "lines"
    Mesh(MeshLayer),          // "mesh"
    Surface(SurfaceLayer),    // "surface"
    Graph(GraphLayer),        // "graph"
    Bars(BarsLayer),          // "bars"
    Labels(LabelsLayer),      // "labels"
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PointsLayer {
    pub points: Vec<[f64; 3]>,                     // ≤ MAX_POINTS
    pub color: Color,                              // hex or {by,ramp}
    pub size: Option<f64>,                         // px, 1..=24, default 3
    pub label: Option<String>,
    pub opacity: Option<f64>,                      // 0.05..=1
}
// LinesLayer { segments: Vec<[[f64;3];2]>, color, width: Option<f64> (1..=8), label, opacity }
// MeshLayer  { vertices: Vec<[f64;3]>, indices: Vec<u32>, color, opacity, wireframe: Option<bool> }
// SurfaceLayer { grid: Grid{nx,ny}, heights: Vec<Vec<f64>>, color, opacity, ramp: Option<Ramp> }
// GraphLayer { nodes: Vec<GraphNode>, edges: Vec<GraphEdge> }   // GraphNode{id,label?,pos?,size?,color?}, GraphEdge{from,to,color?,width?,arrow?}
// BarsLayer  { items: Vec<BarItem> }                            // BarItem{x,z,height,color?,label?}
// LabelsLayer{ items: Vec<LabelItem> }                          // LabelItem{text,at}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Color { Hex(String), ByValue { by: ValueField, ramp: Ramp } }
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueField { X, Y, Z, Height, Residual }
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Ramp { Viridis, Magma, Coolwarm, Blues, Greys }
```

**Caps** (`src/limits.rs`, one const each, asserted in `validate.rs`): `MAX_LAYERS 8`, `MAX_POINTS 20_000`, `MAX_SEGMENTS 20_000`, `MAX_TRIANGLES 50_000`, `MAX_SURFACE 256` (per axis), `MAX_NODES 2_000`, `MAX_EDGES 8_000`, `MAX_BARS 5_000`, `MAX_LABELS 200`, `MAX_SPEC_BYTES 262_144`, `MAX_ARTIFACT_SPEC_BYTES 1_048_576`.

**Validation rules** (each returns `SpecError { at: String, msg: String }` with a JSON pointer): `v == 1`; every number finite; camera ranges; layer count and per-layer caps; `indices` in range and a multiple of 3; `heights` is `nx × ny`; graph edge endpoints exist in `nodes`; a graph with any node lacking `pos` is rejected **for the PNG path only** (design O2), accepted for the app; hex colours match `^#[0-9a-fA-F]{6}$`; `caption`/`title`/`label` lengths.

**Model** (never a forma type):

```rust
pub struct Model {
    pub parts: Vec<Part>,        // name, mesh (verts/indices/normals), material
    pub unit: Unit,              // metre|cm|mm|um|in|ft, our enum
    pub bbox: BBox,
    pub source: Option<String>,  // the script, verbatim, when the caller gave one
}
pub struct Part { pub name: String, pub verts: Vec<[f32;3]>, pub indices: Vec<u32>, pub material: Material }
pub struct Material { pub name: String, pub base_color: [f32;4], pub metallic: f32, pub roughness: f32 }
```

## 3. The kernel seam

```rust
// crates/theuth-3d/src/backend/mod.rs
#[async_trait::async_trait]
pub trait Kernel: Send + Sync {
    fn name(&self) -> &'static str;                                  // "forma"
    fn eval(&self, src: &str, dialect: Dialect, opts: &EvalOpts) -> Result<Model, KernelError>;
    fn export(&self, model: &Model, format: Format) -> Result<Vec<u8>, KernelError>;
    fn render_cpu(&self, model: &Model, opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError>;
}
pub struct EvalOpts { pub max_statements: usize, pub max_faces_per_part: usize, pub unit: Unit, pub strict_manifold: bool, pub base_glb: Option<Vec<u8>> }
pub enum Format { Glb, Stl, ThreeMf, Step, Obj, SvgBlueprint }
pub enum KernelError { Refused(String), Failed(String), Panic(String), Abandoned }
```

`FormaKernel::eval` maps to `forma_lang::eval_script` with a fresh `Scene` (`allow_fs_import = false`, caps from `EvalOpts`, `insert_asset("base.glb", bytes)` when given), then reads `part_names()` + `get_part()` into our `Part`s. It never calls `Scene::merged_mesh(None)`. `FormaKernel::render_cpu` builds the union itself (`PolyMesh::new()` + `append_mesh` per part) and calls `render_quad_png_bytes` / `render_view_png_bytes`.

## 4. Tools

```rust
// crates/theuth-3d/src/tools.rs
pub struct ModelEvalTool(pub Arc<ThreeD>);
impl Tool for ModelEvalTool {
    const NAME: &'static str = "model_eval";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;                 // python-only
    const CONSUMES_SECRETS: bool = false;
    type Args = ModelEvalArgs;
}
```

| Tool | Args (serde field names) |
|---|---|
| `model_eval` | `script: String`, `dialect: Option<"pipe"\|"compact">`, `strict: Option<bool>`, `unit: Option<String>`, `base: Option<String>`, `title: Option<String>`, `render: Option<bool>`, `size: Option<u32>` |
| `model_render` | `artifact: Option<String>`, `script: Option<String>` (exactly one), `view: Option<String>` (`quad\|front\|back\|left\|right\|top\|iso\|hero`), `size: Option<u32>`, `part: Option<String>`, `camera: Option<Camera>`, `labels: Option<bool>` |
| `model_export` | `artifact: String`, `format: "glb"\|"stl"\|"3mf"\|"step"\|"obj"\|"svg"`, `unit: Option<String>` |
| `scene3d_build` | `spec: Option<Scene3d>`, `layers: Option<Vec<Layer>>` (exactly one), `title: Option<String>`, `render: Option<bool>`, `size: Option<u32>`, `camera: Option<Camera>` |

**Receipt** (`structured`, one shape for all four):

```rust
pub struct Receipt {
    pub ok: bool,
    pub artifact: Option<ArtifactRef>,       // { id, name, path, kind }
    pub preview: Option<ArtifactRef>,
    pub observation: Option<String>,         // model_eval: forma's Observation.text
    pub parts: Option<usize>,
    pub faces: Option<usize>,
    pub layers: Option<Vec<LayerSummary>>,   // { kind, count }
    pub ms: u64,
    pub notes: Vec<String>,                  // e.g. "no GPU adapter: labels omitted"
}
```

`content` is one line, e.g. `model_eval ok · flange.glb · 4 parts · 36.7 KB · 3.4 ms · preview attached`. With `render=true`, `ToolOutput.files = vec![preview_png_path]` (one image, ≤ 1024 px). Refusals are `ToolOutput::err` with the cap and the fix in the text.

## 5. Config

`agent.three_d` — keys, defaults and ranges are design §11 verbatim; the struct is

```rust
pub struct ThreeDConfig {
    pub enabled: bool, pub max_statements: usize, pub max_faces_per_part: usize,
    pub eval_ms: u64, pub max_zombies: usize, pub concurrent: usize, pub evals_per_min: u32,
    pub glb_max_bytes: u64, pub png_max_bytes: u64, pub scene_max_bytes: u64,
    pub renderer: Renderer, pub preview_size: u32, pub appearance: Appearance,
}
```

`renderer: Renderer { Auto, Cpu, Gpu }`. Per agent `three_d: off`; per session `/3d off`.

## 6. Artifact additions

| Kind | Extensions | `as_str` | Mime |
|---|---|---|---|
| `Model` | `glb`, `gltf`, `stl`, `3mf` | `"model"` | `model/gltf-binary`, `model/gltf+json`, `model/stl`, `application/vnd.ms-package.3dmanufacturing-3dmodel+xml` |
| `Scene` | `scene3d` | `"scene"` | `application/x-theuth-scene3d` |

Sidecars, same blob stem: `<stem>.preview.png` (model contact sheet), `<stem>.source.forma` (the script, when one was given). `sniff::demote`: `glTF` magic for GLB, `PK\x03\x04` + `[Content_Types].xml` for 3MF, `solid ` or a 80-byte header + `u32` triangle count for STL, `{"v":1` for a scene; a mismatch → `Kind::File`. Caps: `MAX_MODEL_BYTES 100 MiB` (config), `MAX_PNG 4 MiB` (existing).

## 7. Surface additions

```rust
// crates/surface/src/spec.rs — after Heatmap, in the chart family (declaration order is the catalog order shown to the model)
/// A 3D model artifact, turned by the reader (design 236 §8.2).
Model3D(Model3DProps),
/// A 3D data scene: points, lines, surfaces, graphs (design 236 §8.2).
Scene3D(Scene3DProps),
```

```rust
#[serde(deny_unknown_fields)]
pub struct Model3DProps {
    pub artifact: String,            // artifact id or path; never bytes
    pub view: Option<String>,        // iso|front|back|left|right|top|hero
    pub height: Option<u32>,         // 160..=1200, default 420
    pub caption: Option<String>,
    pub wireframe: Option<bool>,
    pub measure: Option<bool>,
}
#[serde(deny_unknown_fields)]
pub struct Scene3DProps {
    pub spec: Scene3d,               // inline, ≤ MAX_SPEC_BYTES
    pub height: Option<u32>,
    pub caption: Option<String>,
}
```

Validate: `artifact` non-empty and ≤ 512 chars; `spec` through `theuth_3d::spec::validate`; height range; `caption` ≤ 400. TUI (`render.rs`): `Model3D` → `▣ {name or "model"} · {view}` + caption in DIM; `Scene3D` → `▦ scene · {n} layers · {points} points` + caption. Slack (`slack.rs`): the same one-liner as a `rich_text` block; no `image` block (the picture comes from the artifact or the fence path). zod (`catalog.ts`): `model3DProps`, `scene3DProps` mirroring the structs, with `spec` as `z.unknown()` plus a runtime `validateScene3d` call in `registry.tsx`'s component (the zod mirror cannot express the layer union cheaply, and `parse.ts` must not become the 3D validator).

## 8. Document additions

```rust
// crates/document/src/deck/mod.rs
pub enum SectionKind { JsonRender, Note, Html, Openui, Model3d }   // wire "model_3d"
// max_content_bytes: Model3d = MAX_SPEC_BYTES (262_144); default_col_span: 6

// crates/document/src/wb/model.rs
pub enum CardKind { …, Deck, Model }                               // wire "model"
// in_place: false; fits_content: true
// source: { "artifact": "<id>", "view": "iso"|…, "height": u32 }
```

`decks/src/binding.rs`: `evaluate_model3d` → interpolate the template against the frame (same substitution as `evaluate_json_render`), parse as `Scene3d`, validate, return `SectionBindReport` with `ok`, `layers`, and the first `SpecError` at its pointer.

## 9. Fence additions

- `crates/agent/src/context.rs#L581`: `SURFACE_LANGS: [&str; 4] = ["json-render", "openui", "mermaid", "model3d"]`.
- `crates/surface/src/pictures.rs#L42`: `PictureLang::Model3d` (`"model3d"`, no alias).
- `crates/artifact/src/snapshot.rs#L60`: `FenceLang::Model3d`.
- `MessageAssistant.tsx#L42-L49`: `{ language: 'model3d', component: Model3dFence }`.
- The fence body is a `Scene3d` document. The snapshot path renders it **in the engine** (`theuth_3d::render_scene_png`) and never publishes a `FenceSnapshotRequested`; the client renders it locally when it has the spec.

## 10. TS surface

```ts
// crates/desktop/ui/src/components/model3d/
export function Model3DView(p: { artifact: string; view?: View; height?: number; wireframe?: boolean; measure?: boolean; bare?: boolean }): JSX.Element
export function Scene3DView(p: { spec: Scene3d; height?: number; caption?: string; bare?: boolean }): JSX.Element
// both dynamic-imported; both dispose on unmount; both fall back to the preview PNG
```

New RPC (P2 only): `artifact_bytes(path: string) -> { bytes: string /* base64 */, mime: string }`, the binary sibling of the text read behind `useText` (`ArtifactCard.tsx#L145`). The viewer decodes to `ArrayBuffer`, then `GLTFLoader.parse(buffer, '')`. No `asset://` fetch (CSP `connect-src` does not allow it).

## 11. Conformance fixtures

`tests/fixtures/<name>.scene3d.json` + `<name>.camera.json` (`{ "marker_world": [x,y,z], "marker_px": [px,py], "size": 1024, "appearance": "dark" }`). Nine fixtures: one per layer kind (`points-by-residual`, `lines`, `mesh`, `surface`, `graph-with-pos`, `bars`, `labels`), a maximal spec at every cap, and a deliberately invalid one. The Rust test asserts the golden PNG bytes; the TS test asserts the marker lands within 2 px. A new layer kind or a camera change must update both or fail.

## 12. Lane file ownership

| Lane | Owns |
|---|---|
| P0 | `crates/theuth-3d/{Cargo.toml,src/lib.rs,src/limits.rs,src/scene/**,src/backend/**,src/eval.rs}`, `Cargo.toml` (deps) |
| P1 | `crates/theuth-3d/src/render/{cpu,mod}.rs`, `crates/artifact/src/{kind,lib,sniff,store,export_bundle}.rs`, `crates/tui/src/components/artifacts_apps.rs` |
| P2 | `crates/desktop/ui/src/components/model3d/**`, `Viewer.tsx`, `ArtifactCard.tsx`, `package.json`, `vite.config.ts`, the `artifact_bytes` RPC + binding |
| P3 | `crates/theuth-3d/src/{spec/**,render/{wgpu,labels}.rs,scene/**}`, `Scene3DView.tsx`, `useScene.ts`, `theme.ts`, `tests/**` |
| P4 | `crates/surface/src/{spec,validate,render,slack,pictures}.rs`, `catalog.ts`, `registry.tsx`, `crates/agent/src/context.rs`, `crates/artifact/src/snapshot.rs`, `MessageAssistant.tsx`, `blocks.ts`, `crates/document/src/{deck/mod.rs,wb/model.rs}`, `crates/decks/src/{binding,tools}.rs`, `deck-render-client.tsx`, `DeckSurfaceSection.tsx`, `bodies.tsx`, `CardSheet.tsx`, wb tools |
| P5 | `crates/slack/src/bubble.rs`, `crates/{telegram,signal,chat-common}/**`, `fallback.tsx`, `platform.ts` gates, TUI lines |
| P6 | `crates/theuth-3d/tests/fuzz_scene3d.rs`, `skills/system/forma/SKILL.md`, `THIRD-PARTY-NOTICES`, `docs/design/236-as-built-*.md` |
