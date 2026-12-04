# 236 — Native 3D layer (theuth-3d): models and 3D data visualization

Status: design v1 · 2026-12-03 · not built · written against `43ef8c1b8` (v2.36.0), forma at `eb7d3ac` (v0.4.2). Companion: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) (the exact Rust types, tool schemas, json-render props and enum additions the builders code against). This design adds one crate, one viewer and one interchange; it changes no existing default and removes nothing.

## The ask

Sky, 2026-12-03, verbatim:

- Scope: "MODELS + 3D DATA VIZ. One native 3D layer: forma-built objects AND 3D data visualization (3D scatter, 3D graphs, point clouds, surfaces) in the same viewer."
- Dependency: "build a native crate now. NO MCP integration at all (not forma-mcp, not an MCP drop-in phase). forma is linked as a Rust library; theuth is the 3D layer."
- Deliverable: "a design doc only (no code), including a researched Alternatives section."
- After the research: a thin facade crate with our own scene types; forma as the CSG/export/render backend pinned to a git rev ≥ v0.4.2; three.js + r3f on WebGL2 bundled through Vite; data viz on the same scene; two native PNG paths (forma CPU for model thumbnails, wgpu offscreen for perspective and viz pictures), no DOM snapshots.

## 0. Decisions in one screen

- **L1. One layer, two payloads.** Models (forma scripts → meshes) and 3D data (scene specs) share one crate, one camera model, one viewer and one picture path. They differ only in how geometry is produced: a kernel call or a data table.
- **L2. A facade crate, `crates/theuth-3d`, owns the scene.** Our own `Scene`, `Camera`, `Layer`, `Material` types; forma is one backend behind a `Kernel` seam. Nothing outside the crate names a forma type. A second kernel (opencascade-rs, manifold-csg) is additive, not a rewrite.
- **L3. forma is a pinned git dependency, not vendored, not forked, not MCP.** `rev = "eb7d3ac…"` (v0.4.2) in `[workspace.dependencies]`; the two bugs on our path are worked around inside the facade (§10), so no `[patch]` is needed. Vendoring is the documented response to the repo disappearing (§12).
- **L4. No MCP anywhere.** forma-mcp is not linked, not configured, not mentioned in the prompt. `forma-cli`, `forma-server` and `forma-wasm` are not built. No npm package, no subprocess, no worker for the model path.
- **L5. GLB is the model interchange; `.scene3d` (JSON) is the data interchange.** Both are artifacts. The viewer reads both; the picture path reads both.
- **L6. Untrusted scripts run in a bounded worker.** Fresh `Scene` per call, `allow_fs_import = false`, `max_statements`, `max_faces_per_part`, wall clock, `catch_unwind`, a concurrency semaphore and a zombie cap. The caps are the defense; the timeout is the backstop (§3.3, §9).
- **L7. Four runtime tools and a skill.** `model_eval`, `model_render`, `model_export`, `scene3d_build`, all non-direct (python-only), `Risk::ReadOnly`, plus `skills/system/forma/SKILL.md`. No direct tools: the model list stays short.
- **L8. One viewer, five hosts.** An artifact kind, a json-render component pair (`Model3D`, `Scene3D`), a Deck section kind (`model_3d`), a whiteboard card (`model`), and boards/notes through the same fences. All five are the same React component tree.
- **L9. The picture path never touches the DOM.** Model thumbnails use forma's CPU rasterizer on our own merged mesh; perspective and every data-viz picture use a wgpu offscreen renderer with an SVG label overlay rasterised by `artifact::svg`. `foreignObject → canvas` stays for text surfaces only.
- **L10. A Deck section is a templated scene spec, never a script.** Live frames can drive live 3D (`{{data.x}}` holes); a section never evaluates forma.
- **L11. iOS and web get the viewer, not the renderer.** WKWebView runs WebGL2; the PNG path is server-side, so a device without a GPU adapter still gets a picture.
- **L12. Caps are part of the product.** Faces, points, spec bytes, PNG bytes, evals per minute, concurrent evals: each is a config key with a default, a hard maximum and a refusal message (§11).

## 1. Problem, goals, non-goals

### 1.1 Problem

theuth draws 2D well and 3D not at all. Ask for a bracket, a gearbox layout, a point cloud or a 3-axis surface and the answer is mermaid, a screenshot of something else, or prose. There is no way for an agent to *make* an object and no way for a person to *turn* one.

Two needs, one gap:
- **Models.** "Make me a 40 × 30 × 4 mm flange with four M4 holes" is a modelling request, and the answer should be an object the person can orbit, measure and export to a printer or a CAD tool.
- **3D data.** "Plot these 12,000 points by x/y/z, colour by residual" is a visualization request, and the answer should be the same viewer with axes, a legend and a camera that does not lie.

### 1.2 Goals

| # | Goal | Done when |
|---|---|---|
| G1 | An agent writes a part in a language and gets an object | `model_eval` returns a GLB artifact with a preview PNG, ≤ 2 s p95 |
| G2 | An agent turns data into a 3D view | `scene3d_build` returns a `.scene3d` artifact and a PNG, ≤ 500 ms p95 for 20k points |
| G3 | One viewer for both, on every surface | the artifact viewer, a chat fence, a Deck section, a whiteboard card and a board all render through one component |
| G4 | Channels and the TUI get a picture | Slack/Telegram/Signal receive a PNG for a model or a scene; the TUI prints a one-line summary plus the same PNG artifact |
| G5 | Nothing new to install or run | no npm CLI, no server, no MCP, no Python; `cargo build` and `bun install` are the whole story |
| G6 | Safe on untrusted scripts and untrusted bytes | §9's caps hold under a fuzz corpus; a hostile script cannot hang or OOM the engine |
| G7 | Export where people need it | GLB for the web, STL/3MF for printers, STEP/OBJ on request |

### 1.3 Non-goals

- **Not a CAD editor.** No sketcher, no constraint solver, no feature tree, no direct-manipulation of faces. The script is the document; the viewer is a viewer.
- **Not a B-rep kernel.** forma is a mesh kernel; no fillets in v1 (§12 says what would change that).
- **No animation, no rigging, no physics.** A scene is a still frame; a Deck can re-render a new frame from new data.
- **No material authoring UI.** Materials are named presets (`brushed_steel`, `matte_plastic`, `glass`) plus a colour; PBR is read-only.
- **No mesh repair, no boolean editing, no assembly mates.**
- **No second charting language.** `.scene3d` has seven layer kinds and stays at seven; anything 2D belongs to the existing chart family (123).
- **Not the model's default output.** A session still answers in prose and diagrams; 3D is for when 3D is the answer.

## 2. Facts relied on

### 2.1 forma (scout of `/tmp/forma-scout` at `eb7d3ac`, 2026-12-03)

| Fact | Value | Where |
|---|---|---|
| Licence | GPL-3.0-or-later (theuth is GPL-3.0-or-later) | repo `LICENSE` |
| Crates | `forma-core` (kernel, 12.5k LOC), `forma-lang`, `forma-cli`, `forma-mcp`, `forma-server`, `forma-wasm` | workspace |
| Script API | `forma_lang::eval_script(&mut Scene, Dialect, &str) -> Result<Observation, String>`, `Dialect::{Pipe,Compact}`, `SPEC_PIPE`, `spec_topic`, `SPEC_PIPE_GBNF` | `forma-lang/src/lib.rs#L34-L66` |
| Transactional | an eval error rolls the scene back to its pre-eval state | `forma-lang/src/lib.rs#L53-L65` |
| Scene | `new`, `set_part`, `get_part`, `part_names`, `merged_mesh`, `export_mesh_bytes`, `export_scene_glb_bytes`, `render_preview*`, `export_blueprint_svg`, `checkpoint`/`rollback`/`undo`, `clearance`, `section_z`, `insert_asset` | `forma-core/src/scene.rs#L77-L192` |
| Scene caps | `allow_fs_import` **defaults true**, `max_faces_per_part` 200,000, `max_statements` 4,096, `unit`, `strict_manifold` | `forma-core/src/scene.rs#L53-L94` |
| Assets | `insert_asset(name, bytes)` — in-memory, 32 entries, FIFO eviction; `load("x.glb")` resolves an asset before the disk | `forma-core/src/scene.rs#L96-L127` |
| Exporters | GLB (mesh and scene), STEP, 3MF, binary STL, OBJ | `forma-core/src/export.rs#L195,#L352,#L525,#L549,#L588,#L721` |
| Renderer | pure-Rust CPU rasterizer, PNG bytes in memory (`render_quad_png_bytes`, `render_view_png_bytes`), 2×2 contact sheet F/R/T/ISO, orthographic only, 128–2048 px, 22 ms @512 | `forma-core/src/render.rs#L369-L400` |
| Mesh | `PolyMesh { verts: Vec<Vec3>, faces: Vec<Face>, materials: Vec<Material> }`, `append_mesh` is public | `forma-core/src/mesh.rs#L89-L100,#L684` |
| Deps | serde, serde_json, thiserror, smallvec; no C, no `build.rs`, no `unsafe` in core/lang | `Cargo.toml` |
| Maturity | 52 commits, 3,217 stars in a day, 34 open issues, 70 tests pass in 14.5 s, no PR CI (#56) | repo |
| Measured | native release build 18.95 s, 1.79 MB stripped; library consumer eval 3.44 ms; flange GLB 36,696 B, PNG 21,289 B | scout |
| Distribution | **not on crates.io** (`forma-core` there is an unrelated crate) | crates.io |

### 2.2 theuth (this tree)

| Fact | Where |
|---|---|
| Surface fences are exactly `json-render`, `openui`, `mermaid`; one scanner serves inventory, projection and history | `crates/agent/src/context.rs#L581,#L607` |
| The surface catalog is 60 components, mirrored in Rust, in the TUI and in TS | `crates/surface/src/spec.rs#L39-L164`, `crates/surface/src/render.rs#L46`, `crates/desktop/ui/src/components/chat/surface/catalog.ts#L185`, `registry.tsx#L285` |
| `Image.src` must be http(s) or `data:image`; Slack accepts http(s) images only | `crates/surface/src/validate.rs#L263-L268`, `crates/surface/src/slack.rs#L234-L245` |
| Channel pictures come from a connected client drawing the fence (`foreignObject → canvas`), 20 s, 4 MB PNG, 720 px Slack / 560 px phone, scale 2 | `crates/artifact/src/snapshot.rs#L27-L45,#L356`, `FenceSnapshot.tsx#L168-L226` |
| Artifact kinds are derived from the extension; `.mmd` is the precedent for a source kind | `crates/artifact/src/kind.rs#L20-L40`, `crates/artifact/src/lib.rs#L113-L138` |
| A shown artifact's bytes reach the UI through `useText` (text) or the asset protocol (images) | `crates/desktop/ui/src/components/chat/ArtifactCard.tsx#L145` |
| Artifact viewer branches on kind, with a TUI read-path table next to it | `Viewer.tsx#L421-L453`, `crates/tui/src/components/artifacts_apps.rs#L430-L438` |
| Decks have four section kinds and one bind evaluator per kind | `crates/document/src/deck/mod.rs#L135-L179`, `crates/decks/src/binding.rs#L166-L171` |
| Whiteboard cards have 13 kinds and a client switch per kind | `crates/document/src/wb/model.rs#L33-L60`, `crates/desktop/ui/src/components/whiteboard/canvas/cards/bodies.tsx#L222-L241` |
| Boards classify `json-render` roots into diagram/excerpt/surface | `crates/desktop/ui/src/components/board/blocks.ts#L86-L111` |
| Notes render fences with the chat `plugins` table, so a fence added there appears in notes | `crates/desktop/ui/src/components/notes/NotePage.tsx#L746-L757`, `MessageAssistant.tsx#L42-L49` |
| The UI has no 3D library; it has WebGPU (`typegpu`, `vgpu`) for the talk orb | `crates/desktop/ui/package.json#L14-L84` |
| The Tauri CSP allows no CDN: `script-src 'self' 'wasm-unsafe-eval' blob:` | `crates/desktop/tauri.conf.json#L50` |
| The Rust side already has `png 0.18`, `image` (png), `resvg 0.47` with system fonts, and no `wgpu` | `Cargo.toml#L199,#L344,#L389` |
| Tools are structs implementing `Tool` with `DIRECT`; non-direct tools get python stubs automatically | `crates/tools/src/lib.rs#L401-L414`, `crates/agent/src/repl.rs#L665` |
| The per-feature registration idiom is `pub async fn register(...)` from the plugin's start | `crates/decision/src/tool.rs#L674-L714,#L787`, `crates/decks/src/lib.rs#L134` |

Two facts decide much of what follows. First, the channel picture path is a **DOM rasteriser in the client**: it draws an element into an SVG `foreignObject` and blits it through a canvas (`FenceSnapshot.tsx#L168-L217`). A WebGL canvas survives that only by luck; a 3D scene will not. Second, the UI has **no 3D dependency at all** and the CSP forbids a CDN, so anything we add is bundled and version-pinned by Vite.

## 3. Architecture

```
                       agent (python runtime)                user (viewer)
                                 |                                |
              model_eval / model_render / model_export    artifact / fence /
              scene3d_build   (crates/theuth-3d/tools.rs)  Deck / whiteboard card
                                 |                                |
                                 v                                v
  +-------------------------------------------------+   +-----------------------+
  | crates/theuth-3d                                |   | desktop/ui            |
  |  scene/    our Scene, Camera, Layer, Material   |   |  components/model3d/  |
  |  spec/     .scene3d parse + caps (one grammar)  |   |   Scene3DView (r3f)   |
  |  backend/forma.rs   script -> Mesh, exporters   |   |   ModelView (GLB/STL) |
  |  render/cpu.rs      forma ortho PNG (thumbs)    |   |   one camera, one look|
  |  render/wgpu.rs     offscreen perspective PNG   |   +-----------------------+
  |  render/labels.rs   SVG overlay -> resvg        |              ^
  |  tools.rs  limits.rs                            |              | GLB / .scene3d
  +-------------------------------------------------+              |
            |                    |                                  |
            v                    v                                  |
     vendor-free git dep     artifact store  -----------------------+
     forma-core/forma-lang   (Kind::Model / Kind::Scene, preview sidecar)
```

### 3.1 The facade and the kernel seam

`crates/theuth-3d` is the only crate that knows forma exists. Its public surface is our types:

- `scene`: `Scene3d` (the interchange, §4.2), `Model` (a mesh with parts and materials), `Camera`, `Layer`, `Style`, `BBox`.
- `kernel`: `trait Kernel { fn eval(&self, src: &str, dialect: Dialect, opts: &EvalOpts) -> Result<Model, KernelError>; fn export(&self, m: &Model, f: Format) -> Result<Vec<u8>, KernelError>; }` with `FormaKernel` as the only implementation in v1.
- `render`: `render_model_png(&Model, RenderOpts) -> Png`, `render_scene_png(&Scene3d, RenderOpts) -> Png`.
- `spec`: parse, validate and cap a `.scene3d` document.

The seam exists for one reason: §12 keeps `opencascade-rs` (fillets, STEP fidelity) and `manifold-csg` (robust booleans) as plausible successors, and neither may leak into the viewer, the artifact format or the tools. A second kernel implements `Kernel` and converts to our `Model`; the viewer never sees it.

`Model` is deliberately *not* `forma_core::PolyMesh`: it carries unit, part names, per-part material names and a bbox we computed, so a kernel that does not have those types can still produce one.

### 3.2 Dependency: a pinned git rev

```toml
# Cargo.toml [workspace.dependencies]
forma-core = { git = "https://github.com/wrong-nebula/forma", rev = "eb7d3ac…" }
forma-lang = { git = "https://github.com/wrong-nebula/forma", rev = "eb7d3ac…" }
```

- **Rev, not tag, not branch.** A tag can be moved; `rev` cannot. `Cargo.lock` then pins the whole graph, including forma's four transitive deps.
- **≥ v0.4.2** because that release is the GPL-3.0-or-later switch and the version the alternatives research reviewed.
- **Cost, stated plainly.** The first build of a clean checkout needs network and a `git` binary; after that Cargo's git cache serves it. Release builds on this machine already have it. A build on a machine with no network fails at resolve time, not at link time — the failure is loud.
- **Not vendored** because we carry no patch (§10): both bugs on our path are avoided in the facade, so there is nothing to fork. Vendoring is the fallback if the repo disappears or if we ever must patch (§12).
- **No `[patch]`** — a `[patch]` against a git source is a second source of truth that has to be re-pointed on every bump; we avoid it until a fix cannot live in the facade.

### 3.3 The eval worker and its caps

A script is untrusted text. forma's evaluator is a tree of arithmetic and mesh operations with no I/O and no `unsafe`; the risks are cost, not memory safety. The worker therefore bounds *cost*:

| Bound | Default | Hard max | Refusal |
|---|---|---|---|
| `max_statements` | 512 | 4,096 | the statement that crossed it, from forma |
| `max_faces_per_part` | 500,000 | 500,000 | "part X has N faces; raise max_faces or simplify" |
| wall clock per eval | 10 s | 60 s | "eval abandoned after 10 s (3 evals still running)" |
| concurrent evals per engine | 2 | 4 | queued, 10 s wait, then refused |
| evals per session per minute | 30 (burst 5) | 120 | "slow down: 30 evals/min" |
| GLB bytes | 100 MiB | 100 MiB | "reduce faces: N MiB > 100 MiB" |
| abandoned evals (zombies) | 2 | 2 | "3 evals are still running; wait or raise max_zombies" |

Mechanics:

- Each call builds a fresh `Scene` with `allow_fs_import = false`, `max_statements` and `max_faces_per_part` from config, and `unit` from the request. Nothing is shared between calls, so a panic or an abandoned thread cannot corrupt the next call.
- The eval runs on `tokio::task::spawn_blocking` inside `std::panic::catch_unwind(AssertUnwindSafe(..))`. A panic becomes `Err("forma panicked: …")`, not a dead engine.
- **A timeout cannot kill a Rust thread.** On timeout the handle is dropped, the eval is counted as a zombie and the caller gets an error. The zombie cap is what keeps that honest: two abandoned evals and the third call refuses instead of quietly piling up threads. In practice the caps bite long before the clock does — a 5-statement part evaluates in 3.44 ms, and the largest legal script (4,096 statements, 500k faces) finishes well within the 10 s default timeout.
- `allow_fs_import = false` is not a preference: the default is `true` (`forma-core/src/scene.rs#L87`) and a script may call `load("anything.glb")`. With it false, `load` resolves only against `Scene::assets`, which we fill explicitly (`insert_asset`) from the `base` artifact (§5.1).
- One `Semaphore` per engine bounds concurrency; the token bucket bounds a loop in a session. Both are process-local, so a mesh of engines does not multiply the caps per session.

### 3.4 What the facade never does

- Never reads a path the script names. The tool names the artifact (`model-<slug>.glb`); the script names parts.
- Never writes into the data dir directly; it hands bytes to `artifact::Store`.
- Never returns a forma type, a `PolyMesh`, an `Arc`, or a `Result<_, String>` from forma.
- Never renders through a client. A picture is produced where the bytes are.

## 4. Interchanges

### 4.1 Models: GLB, plus the formats people ask for

The model artifact is a **GLB** (glTF 2.0 binary, Y-up, `POSITION`/`NORMAL`/`TEXCOORD_0`, `pbrMetallicRoughness`) written by forma's `export_scene_glb_bytes` and named by us (§10, #57). It is the only model format the viewer loads, and the only one a `.scene3d` may embed.

Exports are separate artifacts, produced on request, never stored beside the model:

| Format | Extension | Why |
|---|---|---|
| GLB | `.glb` | the viewer, the web, anyone |
| STL (binary) | `.stl` | 3D printing, the most-asked format |
| 3MF | `.3mf` | printing with units and colour |
| STEP | `.step` | CAD round-trip; mesh-derived, so treat as "geometry, not features" |
| OBJ | `.obj` | the universal fallback |
| Blueprint SVG | `.svg` | a dimensioned 2D drawing, from forma's own SVG writer |

A model artifact carries a **preview sidecar**: `<blob>.preview.png` (the contact sheet, §7.1) and `<blob>.source.forma` (the script that made it, when the caller passed one). The sidecar is how the viewer offers a "Source" tab and how a later `model_eval(base: …)` can re-open the script — it is a file next to the blob, like the archive listing sidecar (`crates/artifact/src/store.rs`), not a new table.

### 4.2 Data: the `.scene3d` spec

A `.scene3d` file is JSON, one document, versioned, with no expressions, no URLs and no references to other documents. It is the same grammar in four places: the viewer (TS), the wgpu renderer (Rust), the Deck section template, and the json-render `Scene3D` props. The full schema is in the contract; the shape is:

```json
{
  "v": 1,
  "title": "Residuals by station, 3 axes",
  "camera": { "mode": "perspective", "target": [0,0,0], "distance": 4.2, "yaw": 35, "pitch": 18, "fov": 42 },
  "axes": { "x": {"label": "x (m)"}, "y": {"label": "y (m)"}, "z": {"label": "z (m)"}, "grid": true },
  "layers": [
    { "kind": "points", "points": [[0.1,0.2,0.3]], "color": "#7fb2ff", "size": 3, "label": "stations" },
    { "kind": "graph", "nodes": [{"id":"a","label":"a","pos":[0,0,0]}], "edges": [{"from":"a","to":"b"}] },
    { "kind": "surface", "grid": {"nx": 32, "ny": 32}, "heights": [[0.0]], "color": "#2b6", "opacity": 0.85 }
  ],
  "legend": { "items": [{"label": "residual > 2σ", "color": "#ff6b6b"}] },
  "caption": "Colour is residual; axes are metres."
}
```

| Layer | Fields | Cap |
|---|---|---|
| `points` | `points`, `color` or `color.by`+`ramp`, `size`, `label` | 20,000 points |
| `lines` | `segments`, `color`, `width` | 20,000 segments |
| `mesh` | `vertices`, `indices`, `color`, `opacity`, `wireframe` | 50,000 triangles |
| `surface` | `grid`, `heights`, `color`, `opacity`, `ramp` | 256×256 |
| `graph` | `nodes[{id,label,pos,size,color}]`, `edges[{from,to,color,width,arrow}]` | 2,000 nodes / 8,000 edges |
| `bars` | `items[{x,z,height,color,label}]` | 5,000 bars |
| `labels` | `items[{text,at}]` | 200 |

Rules that make one grammar safe in four renderers:

- **Numbers are finite.** NaN and ±Inf are rejected at parse, not clamped.
- **Colours are hex or a named ramp** (`viridis`, `magma`, `coolwarm`, `blues`); a ramp is computed by us, identically in TS and Rust, from a 256-entry table shipped in both (a conformance fixture compares them).
- **Camera is a target, a distance, a yaw, a pitch and a fov.** No matrices, no quaternions, no per-layer camera.
- **Layout is data, not code.** A graph may omit `pos`; then the client lays it out with `d3-force-3d` and the PNG path uses the same algorithm's Rust port — or, if that port is not exact, the spec is *required* to carry positions for a PNG (§7.2, O2).
- **8 layers maximum, 256 KiB maximum** for a fence, 1 MiB for an artifact.
- **No URLs, no external images, no fonts named by the author.**

### 4.3 Why not one format

GLB could carry a point cloud (`POINTS` primitives) and a scene spec could carry a mesh. We keep them apart because they have different editors, different caps and different failure modes: a GLB is opaque binary that three.js parses; a scene spec is inspectable JSON an agent writes by hand and a Deck templates. Making either pretend to be the other costs a converter and a class of bugs, and buys nothing the viewer needs.

## 5. Agent-facing surface

### 5.1 The four runtime tools

All four are `impl Tool` with `DIRECT = false` (python-only, so the tool list does not grow), `RISK = Risk::ReadOnly` (they read nothing outside the session's own artifacts and write nothing but their own artifact), `CONSUMES_SECRETS = false`, registered by `crates/theuth-3d/src/tools.rs::register(rt)` the way `decision` and `decks` register (`crates/decision/src/tool.rs#L787`). Their `Args` derive `JsonSchema`, so the python stubs are generated (`crates/agent/src/repl.rs#L665`) and a call is `await model_eval(script="…")`.

| Tool | Args | Returns |
|---|---|---|
| `model_eval` | `script`, `dialect="pipe"`, `strict=false`, `unit`, `base=None`, `title`, `render=true`, `size=1024` | receipt: model artifact, preview artifact, observation text, parts, warnings, ms |
| `model_render` | `artifact` or `script`, `view="iso"`, `size=1024`, `part=None`, `camera=None`, `labels=false` | receipt: PNG artifact (forma ortho for `quad/front/…`, wgpu for `hero`) |
| `model_export` | `artifact`, `format`, `unit=None` | receipt: exported artifact + a one-line summary |
| `scene3d_build` | `spec` or `layers`, `title`, `render=true`, `size=1024`, `camera=None` | receipt: `.scene3d` artifact, PNG artifact, a one-line summary of layers and counts |

Design rules for the tool surface:

- **A receipt, never a wall of JSON.** `content` is one line: `model_eval ok · flange.glb · 4 parts · 36.7 KB · 3.4 ms · preview in the card`. `structured` carries the ids for a script that wants them.
- **The model looks at what it made.** With `render=true`, `ToolOutput.files` carries the preview PNG path (`crates/tools/src/lib.rs#L343-L346`), so the picture arrives as an image part of the tool result and the model can criticise its own part and iterate. One image per call, ≤ 1024 px.
- **`base` composes without hidden state.** `base` is a previous model artifact id; the facade loads its GLB into `Scene::assets` and the script may `load("base.glb")`. There is no server-side scene to get out of sync, and a checkpoint/rollback story is unnecessary.
- **`render=false`** exists for loops: an agent that makes 40 variants should render one.
- **Refusals name the fix.** "part `flange` has 584,120 faces; max_faces_per_part is 500,000 — cut the array or raise the cap" beats a stack trace.

### 5.2 The skill

`skills/system/forma/SKILL.md` (namespace `system`, the `run-workflow` shape) teaches, in this order:

1. What the layer is for and what it is not (no fillets, no assemblies, no animation).
2. The language: primitives, pipes, selectors, `at=`/`on`/`align`, sections and clearance — quoting `forma_lang::SPEC_PIPE` rather than paraphrasing it, so a language change upstream updates the skill's appendix in one place.
3. The four tools with one worked call each, including the look-at-your-render loop.
4. The caps and the refusals, so the model sizes its part before it evaluates.
5. `.scene3d`: the seven layers, the caps, and three recipes (a scatter by residual, a force-laid graph, a surface from a grid).
6. Failure modes: non-manifold parts are warnings, not errors; a part over the face cap; a script that hits `max_statements`.

The skill is loaded on demand (`load_skill`), not always-on, so it costs nothing in a session that never draws.

### 5.3 No MCP

The research and the owner agree: forma-mcp is a server for harnesses that cannot link a library. We can, so we do. Concretely:

- No `forma-mcp` process, no JSON-RPC hop, no per-call process spawn, no MCP tool names in the prompt, no `mcp.json` entry.
- No `forma-cli` subprocess either: the CLI is a thin wrapper over the same two library crates, and a subprocess would add a fork, a temp directory and a parse of stdout to a 3.4 ms call.
- No `forma-wasm`/`forma-3d` npm package: the WASM build exists so *browsers* can evaluate; our browser has a server that can, and shipping a second evaluator would mean two answers to "what does this script make".

The one thing MCP would have given us — a tool description a foreign harness can read — is what the skill provides, in the prompt budget we already pay for skills.

## 6. The viewer

### 6.1 Stack

| Piece | Choice | Why |
|---|---|---|
| Renderer | three.js r187 (`three@^0.187`) | WebGL2, GLTFLoader/STLLoader/3MFLoader, 186 KB gz core, MIT |
| React binding | `@react-three/fiber@^9`, `@react-three/drei@^10` | declarative scene graph in the component tree we already have; drei gives OrbitControls, `<Environment>`, `<Grid>`, `<Html>`; 58 KB gz |
| Layout | `d3-force-3d` | graph layout without adopting 3d-force-graph's renderer |
| Bundling | Vite, one lazy chunk | CSP forbids a CDN (`tauri.conf.json#L50`) |
| Text in 3D | drei `<Html>` for labels in-app, an SVG overlay in the PNG path | crisp at any DPI, no font atlas |

Exact versions are pinned at P2 with a React 19 peer check; the numbers above are the research's measurements, not a promise.

### 6.2 One component tree, five hosts

`crates/desktop/ui/src/components/model3d/`:

```
Model3DView.tsx     GLB/STL/3MF from an artifact: load, frame, orbit, views, wireframe, measure
Scene3DView.tsx     a .scene3d document: layers, axes, legend, picking, camera presets
useScene.ts         spec -> three objects (points, instanced bars, line segments, surface mesh, graph)
useModel.ts         artifact bytes -> GLTFLoader/STLLoader/3MFLoader parse (lazy, cached by id)
camera.ts           the one camera model shared with the Rust renderer (target/distance/yaw/pitch/fov)
theme.ts            palette, grid, background per appearance (dark/light), matching the PNG renderer
fallback.tsx        no WebGL2: the preview PNG plus a one-line reason
```

| Host | Entry | Interaction |
|---|---|---|
| Artifact viewer | `Viewer.tsx#L421-L453` gains `Kind::Model` and `Kind::Scene` branches | full: orbit, views, wireframe, measure, export, source tab |
| json-render `Model3D` / `Scene3D` | `spec.rs`, `catalog.ts`, `registry.tsx` | orbit and view presets; no export; a caption and a height |
| Deck `model_3d` section | `SectionKind::Model3d`, `deck-render-client.tsx` | orbit; live data through the template; no export |
| Whiteboard `model` card | `CardKind::Model`, `bodies.tsx` | orbit inside the card; resize; no export |
| Board / note fence | a `model3d` fence through `plugins` | static until clicked ("open"), then orbit |

Every host uses the same camera presets and the same materials, so a part looks the same in a chat and in a Deck. That is a hard rule, enforced by one `theme.ts` and one `camera.ts` and checked by a screenshot fixture per host.

### 6.3 Bundle, CSP and loading

- The three/r3f/drei chunk is **dynamic**: `const { Model3DView } = await import('@/components/model3d/Model3DView')` from a `Suspense` boundary, the way `FenceSnapshot` lazy-loads its renderer (`lib/fence-snapshot.ts#L141`). A session that never shows a model never downloads it.
- Target: **≤ 300 KB gz for the whole 3D chunk** (three + r3f + drei subset + loaders). drei is imported by submodule, not from the barrel, to keep tree-shaking honest.
- **No CSP change.** `script-src 'self' 'wasm-unsafe-eval' blob:` already allows a bundled chunk; three uses no `eval`; the loaders are bundled. `worker-src` is unset and falls back through `script-src`, which allows `blob:` workers if a loader ever needs one.
- **Model bytes come over IPC, not the asset protocol.** `connect-src` does not include `asset:` (`tauri.conf.json#L50`), so `GLTFLoader.load(url)` against an `asset://` URL would be blocked. The viewer asks the engine for the artifact's bytes (`artifact_bytes` RPC, the binary sibling of `useText` at `ArtifactCard.tsx#L145`), builds a `Blob` and calls `GLTFLoader.parse(arrayBuffer, '')`. One new RPC, no CSP widening.
- A foreign GLB that references external buffers or textures will fail to resolve them; the viewer says "self-contained GLB only" rather than showing an empty stage.

### 6.4 iOS and web

- **iOS (WKWebView).** WebGL2 is available on every iOS the app supports; the same chunk runs. `<Html>` labels and OrbitControls work with touch (drei's controls handle pinch). The one iOS-specific piece is that a large mesh scene must not fight the chat for memory: the viewer disposes geometries and textures on unmount, and the artifact cap (100 MiB GLB) bounds what can arrive.
- **Web client.** The browser build has no asset protocol at all, so the IPC bytes path is the only one and it already works there.
- **No GPU.** If `WebGL2RenderingContext` is missing or the context is lost twice, the host falls back to the preview PNG and says why (`fallback.tsx`). A phone in Low Power Mode that drops the context gets a still, not a black rectangle.

## 7. Pictures without a DOM

The channel path must produce a PNG with no browser: Slack and Telegram have no canvas, the TUI has no pixels, and the client-side `foreignObject` rasteriser is exactly what a WebGL canvas defeats. So the engine draws.

### 7.1 Models

`render/cpu.rs` calls forma's in-memory renderer (`forma-core/src/render.rs#L381-L400`) on **our own merged mesh**, never on `Scene::merged_mesh(None)`:

```
let mut out = PolyMesh::new();
for name in scene.part_names() { out.append_mesh(&scene.get_part(&name)?); }
render_quad_png_bytes(&out, size)          // or render_view_png_bytes(&out, size, view)
```

That is the #58 workaround (§10) and it is the whole of it: 22 ms at 512 px, 128–2048 px, orthographic, aliased, no labels. For a thumbnail and for VLM inspection that is the right trade — a model preview does not need a perspective hero, and an orthographic contact sheet (F/R/T/ISO) is more informative than one flattering angle.

### 7.2 Data viz and hero shots

`render/wgpu.rs` renders the same `Scene3d` the viewer renders, offscreen, to `TextureFormat::Rgba8Unorm`, reads it back (256-byte row alignment) and encodes PNG with the `png` crate already in the workspace (`Cargo.toml#L344`):

- **Geometry** is built by `scene/` in Rust, mirroring `useScene.ts` field for field: points as instanced quads with a size in pixels, lines as camera-facing quads, surfaces as indexed meshes, graphs as instanced spheres and cylinders, bars as boxes.
- **Camera** is the spec's: perspective with the spec's fov/distance/yaw/pitch, or ortho. This is the piece forma cannot do.
- **Labels, axes ticks and the legend** are a second pass: an SVG overlay drawn by `render/labels.rs` from the same camera projection, rasterised by `artifact::svg::rasterize` (`crates/artifact/src/svg.rs#L32`, which already loads system fonts and caps the long edge at 1568 px) and alpha-composited over the wgpu buffer. Text stays crisp, and we add no font atlas and no text-shaping dependency.
- **Determinism.** Same spec, same size, same appearance → byte-identical PNG (fixed MSAA sample count, no time-dependent anything, no random jitter). The conformance fixtures depend on it.

Cost: a new `wgpu` dependency (no version exists in the workspace today), Metal on macOS, Vulkan on Linux, and a binary growth we must measure (target ≤ 8 MB; P3 gate). It is engine-side only — the iOS app and the browser never link it.

### 7.3 The fallback ladder

| Situation | Path | Result |
|---|---|---|
| Model thumbnail, any host | forma CPU | contact sheet PNG, 22 ms |
| Model hero (`view: "hero"`) | wgpu → else forma `iso` | perspective PNG → orthographic PNG |
| Data viz, GPU adapter present | wgpu + SVG overlay | perspective PNG with labels |
| Data viz, no adapter | spec → forma meshes (`points`→octahedra, `lines`→thin boxes, `surface`→mesh; ≤ 5,000 primitives) → forma CPU | orthographic PNG, **no labels**, plus the line "no GPU adapter: labels omitted" in the receipt |
| Any of the above in a channel | the PNG is attached as the message's file | Slack 720 px, phone 560 px, scale 2, ≤ 4 MB (`snapshot.rs#L27-L45`) |
| TUI | one line: `▣ flange.glb · 4 parts · 36.7 KB · preview: artifact` | the PNG artifact is openable in the artifacts app |

The DOM path stays for what it is good at: text surfaces. A `json-render` or `mermaid` fence still snapshots through the client; a `model3d` fence or a `Kind::Model`/`Kind::Scene` artifact never does.

### 7.4 TUI

`crates/tui/src/components/artifacts_apps.rs#L430-L438` gains the two kinds. Neither is a text kind, so `artifact_read_path` returns the **preview sidecar** for `Kind::Model` and the **spec text** for `Kind::Scene` (an inspectable JSON in the pager is genuinely useful), and the card line carries parts/faces/layers. No ASCII shading in v1 (O1).

## 8. Surfaces, file by file

Each subsection is a lane in the build (§13) and a file list a builder can be held to. Every addition is additive: no existing kind, component, prop or field changes meaning.

### 8.1 Artifacts (`Kind::Model`, `Kind::Scene`)

- `crates/artifact/src/kind.rs#L20-L40`: `glb|gltf|stl|3mf` → `Kind::Model`; `scene3d` → `Kind::Scene` (the `.mmd` precedent). `.obj` and `.step` stay `Kind::File`: they are exports, not something the viewer opens.
- `crates/artifact/src/lib.rs#L113-L175`: two variants, `as_str`/`parse`, mime (`model/gltf-binary`, `model/stl`, `application/vnd.ms-package.3dmanufacturing-3dmodel+xml`, `application/x-theuth-scene3d`).
- `crates/artifact/src/sniff.rs#L11`: `demote` checks the magic — `glTF` for GLB, `solid`/binary STL length for STL, `PK\x03\x04` for 3MF, `{` + `"v"` for a scene — so a `.glb` that is really a PNG shows as a file, not a black stage.
- `crates/artifact/src/store.rs#L750-L797`: `show` accepts a binary path for these kinds (no UTF-8 read), stores `preview` and `source` sidecars, and refuses > 100 MiB with the reduce-faces line.
- `crates/artifact/src/export_bundle.rs#L1219-L1236`: `.glb`/`.3mf`/`.stl` stored (already compressed or binary), `.obj`/`.step`/`.scene3d` deflated.
- `Viewer.tsx#L421-L453`: `model` and `scene` branches; `TEXT_KINDS` must not claim them.
- `crates/tui/src/components/artifacts_apps.rs#L430-L438`: the two kinds as above.
- `crates/theuth/src/mcp.rs` tool descriptions: only if the `show` description enumerates extensions (check at P1).

### 8.2 json-render `Model3D` and `Scene3D`

One new component in the 60, or two? **Two**, because their props are genuinely different and a union would be a worse schema for the model:

| Component | Props (contract §5) | Notes |
|---|---|---|
| `Model3D` | `artifact` (id or path), `view`, `height`, `caption`, `wireframe`, `measure` | `artifact` is a reference, not bytes: fences stay small |
| `Scene3D` | `spec` (inline, ≤ 256 KiB), `height`, `caption` | self-contained, so it survives the PNG path and a Deck template |

Touch points, all of them: `crates/surface/src/spec.rs#L39-L164` (two variants + props), `crates/surface/src/validate.rs` (caps, finite numbers, layer count, `artifact` non-empty), `crates/surface/src/render.rs#L46` (TUI: `▣ model name · 4 parts` / `▦ scene: 3 layers, 12k points`), `crates/surface/src/slack.rs#L234` (same one-liner; no image block — the PNG comes from the artifact or the fence), `catalog.ts#L185` (zod), `registry.tsx#L285` (components), `parse.ts#L52` needs nothing (it reads `COMPONENTS`).

The Rust `Component` enum, the zod catalog and the TUI renderer are three mirrors of one catalog; a component is not done until all three compile, and `crates/surface`'s catalog test is the gate.

### 8.3 Decks

- `crates/document/src/deck/mod.rs#L135-L179`: `SectionKind::Model3d`, wire `"model_3d"`, `max_content_bytes` = 256 KiB, `default_col_span` 6.
- `crates/decks/src/binding.rs#L166-L171`: `evaluate_model3d` interpolates the section template against the frame exactly as `evaluate_json_render` does, then validates the result as a `Scene3d` and reports layer counts and a bind report. A frame value that breaks the spec is a section error, not a deck error.
- `crates/decks/src/tools.rs`: `deck_section_add(kind="model_3d", …)` accepts the kind; the script API's `deck_data` path is unchanged.
- `crates/desktop/ui/src/components/decks/deck-render-client.tsx#L290-L296,#L549-L558`: the validation branch and the render branch; `DeckSurfaceSection.tsx#L230` gains the sibling.

Why a section kind rather than "use a json_render section with a Scene3D root": the Deck renderer treats `json_render` sections as *json-render specs*, interpolated and parsed by `parseSpec`; a 3D section is a different document with a different validator and a different height policy, and folding it into `json_render` would make every Deck error message lie about which document failed.

### 8.4 Whiteboards

- `crates/document/src/wb/model.rs#L33-L60`: `CardKind::Model` (`"model"`), `in_place` false (a card has versions), `fits_content` true (a model card sizes to its frame like an image).
- Card source: `{ "artifact": "<id>", "view": "iso", "height": 320 }` — a reference, like `Deck` and `View` cards, so the board stays small and a re-render of the model updates every card that points at it.
- `crates/desktop/ui/src/components/whiteboard/canvas/cards/bodies.tsx#L222-L241`: a `model` branch that mounts `Model3DView` with `BareSurface` (no inner card), the way `diagram` does.
- `CardSheet.tsx#L82`: the kind's icon, title and "open" action.
- `crates/document/src/wb/*` tool validation and the outline: `model` appears in the kind list with its version count.

### 8.5 Boards and notes

A board or a note draws 3D through the **fence**, not through a new block type:

- `crates/agent/src/context.rs#L581`: `SURFACE_LANGS` gains `"model3d"` — a fourth surface language, so the fence is counted, projected, shakeable and removed from context like the other three.
- `crates/surface/src/pictures.rs#L42`: `PictureLang::Model3d`; `crates/artifact/src/snapshot.rs#L60`: `FenceLang::Model3d`; the channel path for a `model3d` fence does **not** ask a client (L9) — it renders in the engine (§7.2) and returns the PNG through the same `SnapshotOutcome`.
- `MessageAssistant.tsx#L42-L49`: a fourth renderer entry; notes inherit it through `plugins` (`NotePage.tsx#L746-L757`), boards through `blocks.ts#L86-L111` (a `model3d` fence is a `surface` code kind, prose width, with a "open" affordance).
- The fence body is a `Scene3d` document. A model is *not* a fence: it is binary, and an artifact card is the right object for it. An agent that wants a bracket in a board does `model_eval` then `show`.

## 9. Security

### 9.1 Threat model

| Adversary | Can | Cannot |
|---|---|---|
| A model writing a forma script | burn CPU, allocate meshes, name parts, call `load` | touch the disk, the network, a path, another session |
| A model writing a `.scene3d` | produce 256 KiB of JSON, 20k points | execute code, fetch a URL, name a file |
| A user showing a foreign `.glb` | hand three.js arbitrary bytes | run code in our origin (no scripts in glTF), fetch (self-contained only) |
| A Deck frame | drive a template | break a section beyond its own error |

### 9.2 Controls

- **No I/O in the kernel.** `allow_fs_import = false` (§3.3); assets are inserted by us; forma does no network and no `unsafe` in core/lang. Nothing a script names is a path.
- **Caps everywhere** (§3.3, §4.2, §11) with refusals that name the cap. Caps are checked *before* allocation where the format allows (layer counts, point counts) and by the kernel where it does not (faces).
- **Panic containment.** `catch_unwind` around every eval; a fresh `Scene` per call; the worker's channel stays healthy after a panic.
- **Timeout honesty.** A hung eval is abandoned, counted, and capped (§3.3). We do not pretend a Rust thread was killed.
- **Renderer isolation.** The wgpu device is created once per process with `power_preference` low and no surface; a device loss falls back to forma. A viz spec cannot make the renderer allocate more than its caps.
- **Artifact hygiene.** Bytes are written by us under `<data_dir>/artifacts/`, `0600` dir, name minted from a slug; the script never supplies a filename. Sidecars share the blob stem.
- **CSP unchanged.** No `unsafe-eval`, no CDN, no new origin. The 3D chunk is `'self'`; model bytes come over IPC.
- **Deck sections are data.** A section interpolates `{{…}}` and validates; it cannot call a tool, read a file, or evaluate a script (L10). That keeps a Deck renderable by a client that has no engine.
- **Channels.** The PNG is generated server-side and bounded (4 MB, 1568 px long edge); no channel ever receives a spec it must understand.

### 9.3 What we accept

- A legal script can still be *slow* (4,096 statements × 500k faces). The wall clock bounds the wait, not the CPU; two zombies per engine is the budget.
- A mesh can be non-manifold or self-intersecting; we render it anyway and report `strict_manifold` warnings rather than refusing.
- The painter of the picture is us: a `.scene3d` can be ugly (overlapping layers, a bad camera). The validator checks legality, not taste.

## 10. forma upstream: the two bugs on our path

| Issue | What happens | On our path? | Response |
|---|---|---|---|
| [#57](https://github.com/wrong-nebula/forma/issues/57) — scene export writes GLB to the `.png` path | the CLI writes GLB bytes to whatever `--out` names, extension ignored (`forma-cli/src/main.rs#L267-L280`) | **No.** We call `export_scene_glb_bytes` and name the artifact `.glb` ourselves; the CLI is not linked | a comment in `backend/forma.rs` (`UPSTREAM.md` lives beside it); upstream a one-line extension check |
| [#58](https://github.com/wrong-nebula/forma/issues/58) — render only draws the last part | `merged_mesh(None)` returns the last modified part when one exists (`forma-core/src/scene.rs#L589-L605`), so `render_preview*` draws one part | **Yes**, on every multi-part model | §7.1: we build the union ourselves from `part_names()` + `get_part()` + `append_mesh` (`forma-core/src/mesh.rs#L684`); upstream the same three lines |

Also noted, not bugs: the renderer is orthographic only, aliased, has no transparency and no text — which is why §7.2 exists. `render_preview` clamps to 128–2048 px, so a "hero" above 2048 is a wgpu job.

**Version policy.** The rev is pinned; a bump is a deliberate PR with: `cargo update -p forma-core`, the facade's test suite (which covers multi-part merge, fs refusal, face caps, export magic bytes), and a re-run of the conformance fixtures (§14). We do not track `main`. We file issues upstream for anything we work around, with the workaround linked, so the day upstream fixes it we can delete code instead of carrying it.

**If the repo disappears.** Vendor `forma-core` and `forma-lang` into `vendor/forma/` at the pinned rev (they have no build script and no C, so a copy is complete), record the rev and a sha256 manifest, and switch the two dependencies to `path`. That is a two-hour change, and it is the reason the facade exists: nothing outside `crates/theuth-3d` would notice.

## 11. Config (`agent.three_d`, all optional, applied live)

| Key | Default | Range | Meaning |
|---|---|---|---|
| `enabled` | true | bool | the tools and the viewer; off = fences render their text fallback |
| `max_statements` | 512 | 16–4,096 | per eval |
| `max_faces_per_part` | 500,000 | 1,000–500,000 | per part |
| `eval_ms` | 10,000 | 200–60,000 | wall clock per eval |
| `max_zombies` | 2 | 0–4 | abandoned evals before refusal |
| `concurrent` | 2 | 1–4 | evals at once per engine |
| `evals_per_min` | 30 | 1–120 | per session |
| `glb_max_bytes` | 100 MiB | 1–100 MiB | artifact ceiling |
| `png_max_bytes` | 4 MiB | 256 KiB–4 MiB | every picture |
| `scene_max_bytes` | 256 KiB | 16 KiB–1 MiB | fence / section spec ceiling |
| `renderer` | `auto` | `auto`/`cpu`/`gpu` | `cpu` forces forma for everything (no wgpu device) |
| `preview_size` | 1024 | 128–2048 | model thumbnail |
| `appearance` | `auto` | `auto`/`dark`/`light` | picture background, follows the client |

Per agent: `three_d: off` in `agents/<name>.md` hides the tools and makes fences fall back. Per session: `/3d off` (same effect, session-scoped). Settings › 3D shows the caps, the last ten evals with ms and faces, the GPU adapter line (`metal` / `none`) and a "Test render" button.

## 12. Alternatives considered

Researched 2026-12-03, links checked live. The verdict in one line: forma behind our facade, three.js in the viewer, wgpu + forma for pictures. The groups below record what else was on the table and why it is not in v1, so a later switch is a decision with a paper trail rather than a rediscovery.

### 12.1 Modeling kernels

| Option | Licence | Deps/size | Strengths | Weaknesses | Fit |
|---|---|---|---|---|---|
| **forma** | GPL-3.0-or-later ([LICENSE](https://github.com/wrong-nebula/forma)) | pure Rust, 4 deps, 1.79 MB bin / 769 KB wasm | agent DSL, manifold-checked CSG, GLB/STL/STEP/3MF/OBJ, CPU PNG, snapshots | one day old; mesh not B-rep; no fillets; ortho-only renderer; renders one part ([#58](https://github.com/wrong-nebula/forma/issues/58)) | **adopt** |
| [truck](https://github.com/ricosjp/truck) | Apache-2.0 | pure Rust, B-rep/NURBS, `truck-stepio` 0.3.0 | real B-rep, STEP in/out, tessellation | low-level topology API (no DSL), thin/slow booleans, last crates cut 2024-09 | fallback, later STEP fidelity |
| [Fornjot](https://github.com/hannobraun/fornjot) | MPL-2.0 (`fj` 0.49.0) | Rust | B-rep ambitions | shut down, repo archived 2026-06-19 | out |
| [opencascade-rs](https://github.com/bschwind/opencascade-rs) | LGPL-2.1 + [OCCT exception](https://github.com/Open-Cascade-SAS/OCCT/blob/master/OCCT_LGPL_EXCEPTION.txt) | C++/CMake, builds OCCT from source by default | best-in-class B-rep: fillets, STEP round-trip | minutes-long build, tens of MB, FFI, no wasm | later escape hatch |
| [manifold / manifold-csg](https://github.com/zmerlynn/manifold-csg) | Apache-2.0 | C++ kernel via FFI + `cc` | most robust guaranteed-manifold booleans, fast | mesh only, no STEP/3MF, no DSL, C++ in our build | boolean fallback |
| [csgrs](https://github.com/timschmidt/csgrs) | MIT | pure Rust BSP CSG | OpenSCAD-like API | crates.io stale (0.20.1, 2025-07) vs repo 0.23.0; weaker booleans | watch |
| [libfive](https://github.com/libfive/libfive) | MPL-2.0 core | C++/Guile | implicit/F-rep, organic blends | niche, stale crate, not CAD exchange | no |
| OpenSCAD CLI | GPL-2.0-or-later | external binary + CGAL | superb DSL, 3MF/STL | subprocess + files, slow, no STEP, no iOS | no |
| [build123d](https://github.com/gumyr/build123d) / CadQuery | Apache-2.0 | Python + OCP wheel (hundreds of MB) | best B-rep DSL | embed CPython in Rust; no wasm; heavy | no for v1 |
| [replicad](https://github.com/sgenoud/replicad) / [opencascade.js](https://www.npmjs.com/package/opencascade.js) | MIT / LGPL-2.1-only | OCCT as wasm (66 MB unpacked) | B-rep + STEP in the webview | huge payload, slow, a second JS runtime | no |
| headless [bpy](https://pypi.org/project/bpy/) | GPL-3.0 | 953 MB, Python pinned | Cycles/EEVEE beauty renders | 1.3 s cold start, mesh modeling, no STEP | no |

**Recommendation.** forma as the kernel behind the `theuth-3d` facade (L2), pinned to a git rev ≥ v0.4.2. Its weaknesses — mesh-only, no fillets — are acceptable for agent-authored parametric parts, and the facade keeps [opencascade-rs](https://github.com/bschwind/opencascade-rs) (`default-features = false`, dynamically linked OCCT) as a drop-in for fillets and STEP fidelity later. **No OCCT in v1:** a from-source C++ build inside a Tauri + iOS workspace is the single biggest risk to a clean `cargo build`, and it would be paid on every machine and every CI run.

### 12.2 Interactive viewers

| Option | Licence | Size (gz) | glTF | iOS WKWebView | Fit |
|---|---|---|---|---|---|
| [three.js](https://github.com/mrdoob/three.js) r187 + [r3f](https://github.com/pmndrs/react-three-fiber)/[drei](https://github.com/pmndrs/drei) | MIT | 186 KB + 58 KB | GLTFLoader | WebGL2 yes | **adopt** |
| [model-viewer](https://github.com/google/model-viewer) 4.4 | Apache-2.0 | ships its own three fork | yes + AR | yes | models only, cannot host our geometry |
| [Babylon.js](https://github.com/BabylonJS/Babylon.js) 9.38 | Apache-2.0 | 1.9 MB full | yes | yes | too heavy |
| [PlayCanvas](https://github.com/playcanvas/engine) 2.24 | MIT | 730 KB | yes | yes | editor-shaped, weak React story |
| [Bevy](https://github.com/bevyengine/bevy) wasm | MIT/Apache | multi-MB wasm | via plugins | WebGPU only ([iOS 26+](https://webkit.org/blog/17333/webkit-features-in-safari-26-0/)) | no |
| [three-d](https://github.com/asny/three-d) | MIT | wasm + wgpu | limited | WebGPU only | no |

**Recommendation.** three.js + r3f, WebGL2, no wasm in the render path. It bundles through Vite under `script-src 'self'` with no `eval`, runs in WKWebView on every iOS we support, and shares one scene with data viz. model-viewer is skipped because it is a closed glTF display pipeline that cannot host our own points, axes and surfaces; wasm GPU renderers wait until the iOS floor is 26.

### 12.3 3D data visualization

| Option | Licence | Size (gz) | Strengths | Weaknesses | Fit |
|---|---|---|---|---|---|
| **three.js scene of our own** | MIT | shares 12.2's chunk | one camera, one look, exact control, points/lines/surfaces/graphs | we build the primitives | **adopt** |
| [deck.gl](https://github.com/visgl/deck.gl) 9.4 | MIT | 551 KB | GPU points/lines at 10⁵–10⁶, WebGPU in v10 | no surfaces, heavy, own camera model | only if > 1 M points |
| [Plotly](https://github.com/plotly/plotly.js) 3D | MIT | 1.4 MB | scatter3d/surface/isosurface turnkey | perf ceiling ~10⁵, styling not ours | prototype only |
| [ECharts-GL](https://github.com/ecomfe/echarts-gl) 2.1 | BSD-3 | 172 KB | scatter3D/surface/globe, maintained 2026-05 | limited camera/picking, own renderer | no |
| [3d-force-graph](https://github.com/vasturiano/3d-force-graph) | MIT | 412 KB incl. three | force layouts solved | owns its renderer | take `d3-force-3d`, not the component |
| [regl-scatterplot](https://github.com/flekschas/regl-scatterplot) | MIT | 60 KB | very fast 2D scatter | 2D only | no |
| [vtk.js](https://github.com/Kitware/vtk-js) | BSD-3 | ~1 MB | scientific rendering, volume | heavy, its own widgets | no |

**Recommendation.** data viz runs on the **same three.js scene** as models — `Points`/`InstancedMesh` for point clouds and bars, `LineSegments` for edges, indexed meshes for surfaces and graphs — with `d3-force-3d` for layout. One renderer means one camera model, one palette, one picking path and one PNG path (§7.2). deck.gl comes in only when a dataset exceeds ~1 M points, and then as a second backend behind `Scene3DView`, not as a replacement.

### 12.4 Headless PNG for channels and the TUI

| Option | Licence | Deps | Quality | Fit |
|---|---|---|---|---|
| forma CPU rasterizer | GPL-3.0 | none | 22 ms @512, ortho, aliased, one part (fixed by §7.1) | **adopt** for model thumbnails |
| **wgpu offscreen** (Metal/Vulkan) | MIT/Apache | pure Rust, +MBs, GPU required | full quality, perspective, points | **adopt** for viz and hero shots |
| [tiny-skia](https://github.com/linebender/tiny-skia) | BSD-3 | CPU | 2D only — you write the 3D rasterizer | no (forma already is one) |
| [raqote](https://github.com/jrmuizel/raqote) | BSD-3 | CPU | 2D, low activity (2024) | no |
| three.js headless (Playwright/SwiftShader) | MIT | +~300 MB browser | pixel-identical to the app | CI fallback |
| [vtk](https://vtk.org/) offscreen (EGL/OSMesa) | BSD-3 | C++ build | best scientific | no |
| bpy Cycles | GPL-3.0 | 953 MB | prettiest | no |

**Recommendation.** two native paths, no DOM snapshots: forma's rasterizer for model thumbnails and VLM inspection, a small wgpu offscreen renderer for perspective heroes and every data-viz picture — the case the current `foreignObject → canvas` path cannot do. Budget for a CPU fallback: if wgpu cannot get an adapter (headless Linux, a VM, a locked-down Mac), the ladder in §7.3 falls back to forma ortho with an honest note. Playwright/SwiftShader stays the pixel-identical option for a CI screenshot fixture, not for runtime.

### 12.5 Why forma over X

Only forma gives all four at once: a pure-Rust zero-FFI build, a DSL written for agents (token-cheap, semantic selectors, transactional rollback), CAD exports including STEP and 3MF, and a CPU renderer that makes channel pictures possible without a GPU. truck has the geometry but no language and weak booleans; OCCT has the geometry but costs a C++ toolchain; manifold has the booleans but no exports and no DSL; csgrs has the API but a stale release; Blender, OpenSCAD and build123d each cost a process or a runtime we would have to ship.

### 12.6 What would make us switch

- **Real fillets/chamfers or STEP round-trip fidelity demanded** → `opencascade-rs`, dynamic-linked OCCT (`default-features = false`), behind the same `Kernel` seam.
- **Boolean failures on real parts** (mesh-kernel limits, non-manifold inputs) → `manifold-csg` as the boolean backend, forma's DSL kept.
- **forma stalls** (single maintainer, no PR CI [#56](https://github.com/wrong-nebula/forma/issues/56), 34 issues in 24 h) → vendor the repo at the pinned rev (§10); if it dies, `truck` + our own DSL is the least-lossy successor, and the facade is what makes that a backend swap.
- **> 1 M point datasets** → deck.gl behind `Scene3DView`; **headless GPU unreliable on servers** → Playwright/SwiftShader for the fixture, forma ortho for runtime.
- **iOS floor below 26 and we want GPU previews there** → stay on forma CPU; do not adopt a wasm/WebGPU renderer.

## 13. Build order

Six phases. Each is a lane with owned files, a gate, and an acceptance check that can fail. No phase starts before the previous gate passes; P4's surfaces may run in parallel with P5 once P2 is merged.

### P0 — facade, kernel, caps (engine only)

Files: `crates/theuth-3d/Cargo.toml`, `src/lib.rs`, `src/limits.rs`, `src/scene/{mod,validate}.rs`, `src/backend/{mod,forma}.rs`, `src/eval.rs`, `Cargo.toml` (two git deps + member), `Cargo.lock`.

Acceptance: the flange script evaluates in ≤ 20 ms warm and returns 4 parts; a script calling `load("x.glb")` with no asset fails with the sandbox message, not a panic; a 100k-face part is refused at 50k with the named cap; a deliberately bad script is caught, not a crash; a 5 s loop is abandoned at 2 s and the second zombie refuses the third call; `render=false` writes no PNG. Gate: `cargo test -p theuth-3d`, `cargo clippy -p theuth-3d --all-targets --no-deps`.

### P1 — artifacts and the model picture

Files: `crates/artifact/src/{kind,lib,sniff,store,export_bundle}.rs`, `crates/theuth-3d/src/render/{cpu,mod}.rs`, `crates/tui/src/components/artifacts_apps.rs`.

Acceptance: `show{path: "bracket.glb"}` creates `Kind::Model` with `preview.png` and `source.forma` sidecars; a `.glb` that is really a PNG demotes to `file`; a two-part model's preview shows both parts (#58 workaround proven by an image diff against a one-part render); the TUI card shows parts and size; the export bundle round-trips the sidecars. Gate: `cargo test -p artifact -p theuth-3d -p tui`.

### P2 — the viewer

Files: `crates/desktop/ui/src/components/model3d/*`, `Viewer.tsx`, `package.json`, `vite.config.ts`, `crates/artifact/src/rpc_artifacts.rs` (the `artifact_bytes` RPC and its binding), `ArtifactCard.tsx`.

Acceptance: orbit, zoom, the six axis presets, wireframe, measure between two picked points; a 50k-triangle GLB holds 60 fps on this M-series machine and does not drop the context on an iPhone simulator; the 3D chunk is ≤ 300 KB gz and is not fetched until a model is shown; no CSP change; no console error under `show`'s page check; unmount frees GPU memory (WebGL context count stable over 20 open/close cycles). Gate: `bun run check`, `bun run test`, a Playwright screenshot of the viewer for the fixture.

### P3 — data viz and the GPU picture

Files: `crates/theuth-3d/src/{spec/*,render/{wgpu,labels}.rs}`, `crates/theuth-3d/tests/fixtures/*.scene3d.json`, `Scene3DView.tsx`, `useScene.ts`, `theme.ts`.

Acceptance: the seven layer kinds render in the app and in the PNG; the conformance set (6 fixtures) produces a non-blank, correctly framed PNG for each in both paths, and the Rust and TS cameras agree to within 2 px on a marker at the frame edge; a 20k-point scene renders in ≤ 500 ms p95 and its PNG in ≤ 400 ms; the no-adapter path produces the forma fallback and the receipt says labels were omitted; the wgpu device is created once and a device loss falls back without a panic; binary growth measured and ≤ 8 MB. Gate: `cargo test -p theuth-3d` including the fixture test, `bun run test`.

### P4 — surfaces

Files: `crates/surface/src/{spec,validate,render,slack}.rs`, `catalog.ts`, `registry.tsx`, `crates/agent/src/context.rs`, `crates/surface/src/pictures.rs`, `crates/artifact/src/snapshot.rs`, `MessageAssistant.tsx`, `blocks.ts`, `crates/document/src/deck/mod.rs`, `crates/decks/src/{binding,tools}.rs`, `deck-render-client.tsx`, `DeckSurfaceSection.tsx`, `crates/document/src/wb/model.rs`, `bodies.tsx`, `CardSheet.tsx`, the wb tools.

Acceptance: `Model3D` and `Scene3D` render in chat, a note and a board; the same spec in a `model3d` fence produces the same PNG in Slack as in the app (fixture); a Deck `model_3d` section with `{{data.x}}` holes follows a frame and a bad frame value shows a section error, not a blank; a whiteboard model card orbits and survives a reload; the surface catalog test, the TUI renderer and the zod catalog all accept the two components. Gate: `cargo test -p surface -p document -p decks`, `bun run check`.

### P5 — channels, TUI, iOS, web

Files: `crates/slack/src/bubble.rs`, `crates/telegram/*`, `crates/signal/*`, `crates/chat-common/*` (artifact picture attach), `crates/tui/src/components/artifacts_apps.rs`, `fallback.tsx`, `crates/desktop/ui/src/lib/platform.ts` gates.

Acceptance: a model shown in a Slack thread arrives as an image plus a one-line caption, ≤ 4 MB, 720 px; Telegram and Signal the same at 560 px; a `model3d` fence in a channel renders without a connected client; the TUI shows the summary line and opens the preview; on the iOS simulator a model orbits and a scene renders, and with WebGL disabled both fall back to the PNG with the reason. Gate: channel fixtures, `bun run check`, the iOS simulator screenshot.

### P6 — hardening and docs

Files: `crates/theuth-3d/tests/fuzz_scene3d.rs`, `docs/design/236-as-built-*.md`, `skills/system/forma/SKILL.md` (final), `crates/theuth/harness.md`, `THIRD-PARTY-NOTICES`.

Acceptance: a 10k-case spec fuzz produces no panic and no unbounded allocation; every cap in §11 has a test that proves the refusal text; the skill's worked calls all run; the notices list forma, three.js, r3f, drei, d3-force-3d and wgpu with their licences.

## 14. Verification

- **Unit and integration** per phase, as above.
- **Conformance fixtures** (`crates/theuth-3d/tests/fixtures/`): seven `.scene3d` documents, one per layer kind (the graph with explicit positions), a maximal spec at the caps, and a deliberately invalid one. Each has a golden PNG (byte-compared for the Rust path) and a framing assertion for the TS path (a marker at a known world position must land within 2 px of a known pixel). This is what stops the two renderers drifting.
- **Picture parity**: one model and one scene rendered through the artifact path, the fence path and the Deck path must produce identical PNGs (same bytes for the Rust paths).
- **Perf**: `model_eval` p95 ≤ 2 s end to end (including artifact write) on this machine; `model_render` p95 ≤ 300 ms; `scene3d_build` p95 ≤ 500 ms at 20k points; the viewer at 60 fps for 50k triangles; the 3D chunk ≤ 300 KB gz.
- **Safety**: the fuzz corpus, the zombie test, the fs-refusal test, the face-cap test, the panic test.
- **Accessibility**: every 3D host has a text alternative (the caption plus a one-line summary) and the canvas is `aria-hidden` with the summary adjacent, so a screen reader gets the point.
- **Regression**: `cargo test -p theuth-3d -p artifact -p surface -p document -p decks -p tui`; `bun run check && bun run test`; the wire schema snapshot if the `artifact_bytes` RPC lands.

## 15. Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| forma is one day old and moves fast | high | a bump breaks the facade | pinned rev; the facade test suite is the bump gate; workarounds are three lines, not a fork |
| The repo is deleted or rewritten | low | build breaks | rev is immutable on GitHub; vendoring is a documented two-hour change (§10) |
| wgpu adds size and a GPU dependency to the engine | medium | +MBs, a device needed | measured gate ≤ 8 MB; `renderer: cpu` config; the forma fallback ladder; engine-side only |
| The scene spec becomes a second charting language | medium | scope creep, two truths | seven layer kinds, fixed; 2D stays in the 123 chart family |
| Two renderers drift (TS vs Rust) | medium | a picture that disagrees with the app | conformance fixtures and a framing assertion in CI |
| WebGL lost in WKWebView under memory pressure | medium | a black card on iOS | context-loss handling, dispose on unmount, PNG fallback with a reason |
| drei's barrel import bloats the chunk | medium | a slow first model | submodule imports, the 300 KB gate |
| The painter's-algorithm fallback looks wrong | low | a bad picture with no GPU | cap the fallback at 5,000 primitives and say labels were omitted |
| A GLB from a foreign tool references external files | low | an empty stage | "self-contained GLB only" message; sniff + parse in a try/catch |
| Agents overuse 3D for things a chart does better | medium | noisy answers | the skill's first section says when *not* to use it; the system prompt names `Scene3D` next to the chart family, not above it |

## 16. Open questions

- **O1. An ASCII view in the TUI?** Today the TUI gets a one-line summary and the PNG artifact. A half-block shaded preview (60×24) is cheap and would make a terminal session feel alive; it is also a fourth renderer. Recommend: no in v1, revisit if the TUI is used for models.
- **O2. Graph layout in the PNG path.** The app lays out a position-less graph with `d3-force-3d`. The Rust path must either port that layout exactly (a deterministic force solver is not hard but is not free) or require `pos` for a PNG. Recommend: require `pos` in v1, and have `scene3d_build` lay out in the app and write the positions back into the spec.
- **O3. Is a GPU dependency in the engine acceptable on a headless node?** wgpu on macOS Metal needs no display; on a Linux server it needs Vulkan or falls back to forma. If the answer is "no GPU anywhere", the viz PNG loses perspective and labels, which is a product decision, not an engineering one.
- **O4. STEP as a first-class export?** forma writes it, it costs nothing, and it invites "why are there no fillets" — recommend shipping it with the label "mesh-derived geometry, not features".
- **O5. Do models belong in the Library?** Design A/C's source registry could take `Kind::Model` as a source with a thumbnail; that is a one-line registry entry later, but it changes what "search" means for a binary.
- **O6. Should the viewer be allowed to re-evaluate a script?** The source sidecar and `model_eval(base: …)` make an edit-and-run tab nearly free. It would make the artifact viewer a small editor — recommend yes in a later design, not this one.
- **O7. Web client artifact bytes.** Confirm the browser build has an HTTP route for `artifact_bytes` (the IPC path does not exist there); if not, P2 must add one.
- **O8. 50k faces or 200k?** The cap is a product call: 50k keeps a GLB under 2 MB and a phone happy; 200k lets a real bracket through. Recommend 50k for artifacts, `model_export` allowed up to 200k.
