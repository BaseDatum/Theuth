---
name: forma
description: Build parametric 3D models with Forma-Pipe (model_eval, model_render, model_export) and 3D data visualizations with .scene3d (scene3d_build), then present them via show, Model3D/Scene3D json-render, or model3d fences. Load when a task genuinely needs 3D geometry or 3-axis spatial visualization.
---

# Forma & 3D Layer (`theuth-3d`)

Native 3D modeling and 3D data visualization built directly into theuth. One viewer, one camera model, and native offscreen PNG rendering (no external servers, no browser screenshots).

## 1. When to Use 3D — and When NOT To

**Prefer 2D first.** A 2D chart (`BarChart`, `LineChart`, `Scatter`, `Heatmap`), table, or `mermaid` diagram is almost always clearer, faster to scan, and easier to read than 3D. Never turn a 2-variable plot or a flat architecture diagram into 3D just for decoration.

**Use 3D only when depth or solid geometry is the point:**
- **Parametric models (`Forma-Pipe` → `.glb`):** brackets, flanges, enclosures, threaded fasteners, housings, mechanical layouts, or anything the user wants to orbit, measure, inspect in 4-view ortho, or export to a slicer/CAD tool (`.stl`, `.3mf`, `.step`, `.obj`, `.svg` blueprint).
- **3D data (`.scene3d`):** true 3-axis point clouds, spatial trajectories/segments, heightfield surfaces, 3D force/positioned graphs, or volumetric comparisons where 2D projections lose structure.

**Non-goals (be upfront about these):**
- No B-rep fillets, parametric sketcher, constraint solver, feature tree, or assembly mates (Forma is a watertight polyhedral mesh kernel; use `bevel(...)` for chamfers/rounded edges).
- No animation, rigging, physics, or interactive material authoring.
- `.step` export writes exact B-rep when analytic/B-rep surfaces are available, falling back to faceted geometry for mesh-only models (`notes` records `step: brep` vs `step: faceted (no B-rep)`); Forma has no editable parametric feature tree.

---

## 2. Runtime Tools (Python-Only, `Risk::ReadOnly`)

All four tools are called from Python (`await ...`) and return a uniform `Receipt` dict:
`{ok, artifact: {id, name, path, kind}?, preview: {id, name, path, kind}?, observation?, parts?, faces?, layers: [{kind, count}]?, ms, notes: [str]}`.

| Tool | Exact Arguments | Purpose |
|---|---|---|
| `model_eval` | `script: str`, `dialect: "pipe"\|"compact" = "pipe"`, `strict: bool = False`, `unit: str?`, `base: str?`, `title: str?`, `render: bool = True`, `size: int = 1024` | Evaluate Forma-Pipe/Compact script → `.glb` artifact + optional 2×2 contact sheet PNG (attached to tool result for visual inspection; `size` defaults to `agent.three_d.preview_size`, 1024, at most 2048). `base` accepts a `.glb` (exposed as `load("base.glb")`) or `.step`/`.stp` (imported via `forma-cad` into the initial scene; `script` may be empty) session artifact. |
| `model_render` | `artifact: str?` **or** `script: str?` (exactly one), `view: "quad"\|"front"\|"back"\|"left"\|"right"\|"top"\|"iso"\|"hero" = "iso"`, `size: int = 1024`, `part: str?`, `camera: Camera?`, `labels: bool = False` | Render a PNG of an existing model artifact or inline script (`quad/front/…` use CPU ortho; `hero` uses GPU perspective when available). |
| `model_export` | `artifact: str`, `format: "glb"\|"stl"\|"3mf"\|"step"\|"obj"\|"svg"`, `unit: str?` | Export an existing model artifact to a downloadable/printable format (`svg` writes a dimensioned 3-view blueprint). |
| `scene3d_build` | `spec: Scene3d?` **or** `layers: list[Layer]?` (exactly one), `title: str?`, `render: bool = True`, `size: int = 1024`, `camera: Camera?` | Validate and store a `.scene3d` data-viz artifact + optional offscreen PNG (wgpu + SVG labels, or CPU ortho fallback). |

### Worked Tool Calls & Visual Iteration Loop

```python
# 1. Build a part and inspect the attached 2x2 preview PNG (render=True default)
res = await model_eval(
    script='units("mm")\nflange = box(80, 40, 8, z0=0) | cut(cyl(10, 20, at=(0,0,4)))',
    strict=True,
    title="flange",
)
# Read res["observation"] (WT=ok, NM=0, bbox, queries) and inspect the preview image.
# Iterate by editing the script — or pass base=res["artifact"]["id"] to expose a .glb as load("base.glb")
# (or pass a .step/.stp session artifact to base= to import STEP geometry into the initial scene).
# For parameter sweeps (e.g. 20 variants), set render=False and render only the winner.

# 2. Render a hero angle or single part
hero = await model_render(artifact=res["artifact"]["id"], view="hero", size=1024)

# 3. Export for 3D printing or CAD
stl = await model_export(artifact=res["artifact"]["id"], format="stl")

# 4. Build a 3D data visualization from layers (camera & axes auto-framed)
viz = await scene3d_build(
    title="station-residuals",
    layers=[{
        "kind": "points",
        "points": [[0.1, 0.4, 0.2], [1.2, -0.3, 0.8], [-0.7, 0.9, -0.5]],
        "color": {"by": "residual", "ramp": "viridis"},
        "size": 5,
        "label": "stations",
    }],
)
```

### Inspect-and-Gate Loop (After Every `model_eval` / `model_render`)

Run this 4-step check after every build before handing over:

1. **Render:** `model_eval(render=True)` attaches a 2×2 `quad` contact sheet. Follow up with `model_render(artifact=..., view=..., size=1024)` for the views that matter (`front`/`back`/`left`/`right`/`top` for alignment, `hero` for perspective shading, `part="<name>"` to isolate a sub-part; keep `size <= 1024` so the PNG attaches for visual inspection).
2. **Measure:** Read `res["observation"]` from `model_eval` — each part prints `WT=ok|BAD NM=<n> B=<n> ... bbox=[...]..[...] size=[sx,sy,sz]` in the script's declared `units(...)`, plus any `section(part, z)` / `clearance(a, b)` queries (`model_render` returns `observation=None`). For a dimensioned 3-view drawing, run `model_export(artifact=..., format="svg")`.
3. **Check:** Compare `size`/`bbox` and query distances against the user's request with tolerance, check `WT=ok NM=0 B=0` and `res["notes"]` (self-intersection, micro-sliver, or clamp warnings), and visually inspect the attached render(s) for seams, gaps, collisions, missing features, and framing.
4. **Gate:** Apply the rubric below. **PASS** → hand over (`show` / `Model3D`). **WARN** → hand over and name the issue explicitly. **FAIL** → fix the script, re-run `model_eval`, and re-inspect first.

#### Handover Quality Rubric

| Criterion | PASS | WARN | FAIL (fix first) |
|---|---|---|---|
| **Dimensions** | Within `±1%` or `±0.5 mm` (whichever is larger) of requested sizes in `observation` (`size`/`bbox`) or `svg` blueprint | Off by `> 1%` (and `> 0.5 mm`) up to `±5%` | Off by `> 5%` or wrong units |
| **Watertight & seams** | `WT=ok NM=0 B=0`, no self-intersection/sliver warnings in `notes`, no visible seams or gaps in render | Minor micro-sliver `notes` warning on a visual-only model with no visible seam | `WT=BAD`, `NM > 0`, `B > 0`, self-intersection warning in `notes`, or visible seam/gap/coplanar z-fighting |
| **Part alignment** | Mates and offsets match request (`clearance(...)` / `bbox` within tolerance) and look flush/clear in ortho views | Non-functional cosmetic offset `<= 2%` (or `<= 1 mm`), no collision | Unintended overlap/collision, floating gap, or misaligned holes/axes |
| **Requested features** | Every requested part, cutout, hole count, and feature is present | Cosmetic detail simplified within Forma's non-goals (e.g. `bevel` chamfer instead of B-rep fillet) | Any requested part, cutout, or feature missing or wrong count |
| **Render readability** | Model framed cleanly in `quad`/`hero`, key features and holes legible without clipping or silhouette ambiguity | Slightly tight crop or low contrast on a secondary angle, primary features clear | Clipped, occluded, blank, or unreadable render |

#### Worked Catch: Unit Slip on an 80 mm Bracket

User request: *"80 × 40 × 8 mm mounting bracket with a Ø10 mm center through-hole."*

1. **First pass (unit slip — cm numbers under `units("mm")`):**
   ```python
   res = await model_eval(
       script='units("mm")\nbracket = box(8, 4, 0.8, z0=0) | cut(cyl(0.5, 2, at=(0, 0, 0.4)))',
       strict=True, title="bracket",
   )
   ```
   `res["observation"]` prints `- bracket: ... WT=ok NM=0 B=0 ... bbox=[-4.00,-2.00,0.00]..[4.00,2.00,0.80] size=[8.00,4.00,0.80]`.
2. **Inspect & grade:** Mesh is watertight and the `quad` preview looks proportional, but `size` is `8 × 4 × 0.8 mm` instead of `80 × 40 × 8 mm` (−90%, far beyond `±5%`) → **FAIL (Dimensions)**. Fix before handing over.
3. **Fix & re-render:**
   ```python
   res = await model_eval(
       script='units("mm")\nbracket = box(80, 40, 8, z0=0) | cut(cyl(5, 20, at=(0, 0, 4)))',
       strict=True, title="bracket",
   )
   hero = await model_render(artifact=res["artifact"]["id"], view="hero", size=1024)
   ```
   `res["observation"]` now reports `WT=ok NM=0 B=0 ... size=[80.00,40.00,8.00]` (0% error), `res["notes"]` is empty, and both `quad` and `hero` renders show a clean Ø10 mm through-hole with no seams → **PASS** → hand over via `show(path=res["artifact"]["path"], title="80x40x8 mm mounting bracket")`.

---

## 3. Forma-Pipe Language Cheat-Sheet

- **Coordinates & units:** Right-handed **Z-up** (auto-converted to Y-up on `.glb` export). Numbers default to metres; declare `units("mm")` (`m|cm|mm|um|in|ft`) at the top when modeling in other units (`.glb` scales to metres; `.3mf`/`.step` embed the unit; `.stl`/`.obj` keep raw numbers).
- **Syntax:** `name = expr | op | op` (multi-line `|` supported). Math: `+ - * / sqrt sin cos asin acos abs deg rad pi`. Comments start with `#`.
- **Multi-part scenes:** Every remaining named variable becomes a part in the `.glb`. Use `del("helper")` to drop intermediate construction solids after joining them with `add(...)`.
- **Common primitive kwargs:** `at=(x,y,z)` or batch `at=[(x,y,z), ...]`, `z0=Z` (sets bottom Z; overrides Z from `at=`), `rot=(rx,ry,rz)` (degrees).

### Primitives
| Primitive | Notes |
|---|---|
| `box(sx, sy, sz, at=, z0=)` | Centered at origin unless `at`/`z0` given |
| `cyl(r, h, segs=32, axis=x\|y\|z, at=, z0=)` | `axis` is unquoted (default `z`); `segs=6` makes a hex prism |
| `cone(r0, r1, h, segs=32, axis=z)` | Frustum, or cone when `r1=0` |
| `pipe(ro, ri, h, segs=32, axis=z)` | Hollow cylinder (outer `ro`, inner `ri`) |
| `sphere(r, segs=32)` / `torus(R, r, segs=32)` | UV sphere / major `R` + tube `r` torus |
| `extrude2d([(x,y), ...], z0, z1, holes=)` | Watertight 2D polygon extrusion with optional hole loops |
| `revolve([(r,z), ...], segs=32)` | Lathe profile around Z (auto-closes at `r=0`) |
| `loft([(z, [(x,y), ...]), ...], segs=24)` | Smooth multi-section loft (`segs` 8..128) |
| `thread(r0, r1, pitch, turns, segs=28)` | Watertight helical screw thread (`r0` minor, `r1` major) |
| `arc_tube(center=(x,y,z), rx=, rz=, start=-90, end=90, r=0.08)` | Elliptical XZ arc sweep (handles, loops) |
| `tube([(x,y,z), ...], r=0.08, closed=false)` | Circular pipe along polyline or `bezier()`/`nurbs()` |
| `sweep([(x,y), ...], [(x,y,z), ...], closed=false)` | Sweep 2D profile along 3D path |
| `text3d("TEXT", height=0.3, depth=0.08)` | Watertight extruded 3D text |
| `load("base.glb")` | Loads a `.glb` artifact passed via `model_eval(base=...)`; passing a `.step`/`.stp` artifact to `base=` imports it directly into the initial scene (filesystem import is disabled) |

### Booleans, Features, Selectors, Placement & Queries
- **Booleans:** `add(b, at=)` · `cut(b, at=)` · `intersect(b)` — pass `at=[(x1,y1,z1), ...]` for fast batch CSG.
- **Edge features (`bevel`):** `bevel(edges, w, segs=1)` — use **semantic edge selectors**: `vertical`, `horizontal`, `top_rim`, `bottom_rim`, `outer_rim`, `sharp`, `boundary`, `all`. Never guess integer edge indices.
- **Face features (`extrude`, `inset`):** `extrude(faces, d)` · `inset(faces, amt, depth=0)` — **face selectors**: `top`, `bottom`, `front`, `back`, `left`, `right`, `sides`, `all`.
- **Shell, subdivision, patterns, LOD:** `shell(t, open_top=true)` · `subsurf(levels=1, crease=false)` · `mirror(x|y|z)` · `array(n, step=(dx,dy,dz))` · `radial(n, r=, axis=z)` · `decimate(ratio=0.5, faces=)`.
- **Transforms & relational placement:** `move(x, y, z)` · `rot(rx, ry, rz)` · `scale(sx, sy, sz)` · `on(base, gap=0)` (rests cleanly on top of `base`) · `align(x|y|z, min|center|max, val)` · `align_z0(z)`.
- **Materials:** `mat("name", color=(r,g,b), metallic=0.1, roughness=0.5)` (RGB in `0..1`) · `color(r, g, b)`.
- **Spatial queries (printed in `observation`):**
  - `section(part, z)` — exact 2D cross-section loop count, area, perimeter, XY bounds at height `z`.
  - `clearance(part_a, part_b)` — exact minimum 3D surface distance and closest points (`CLEAR` vs collision).

### Three Verified Forma-Pipe Examples

#### 1. Brushed-Steel 5-Hole Mounting Flange (units, batch cut, cross-section)
```forma
units("mm")
flange = box(80, 40, 8, z0=0)
  | mat("brushed_steel", color=(0.55, 0.68, 0.85), metallic=0.9, roughness=0.25)
  | cut(cyl(10, 20, at=(0, 0, 4)))
  | cut(cyl(4, 20), at=[(-28, -10, 4), (-28, 10, 4), (28, -10, 4), (28, 10, 4)])
section(flange, 4.0)
```

#### 2. Beveled Hollow Enclosure with Lid (selectors, shell, relational placement, clearance)
```forma
units("mm")
base = box(60, 40, 20, z0=0)
  | bevel(vertical, 4, segs=3)
  | shell(3, open_top=true)
  | mat("anodized_teal", color=(0.18, 0.56, 0.60), metallic=0.7, roughness=0.35)
lid = box(60, 40, 3)
  | bevel(vertical, 4, segs=3)
  | on(base, gap=1.5)
  | mat("matte_slate", color=(0.24, 0.27, 0.31), metallic=0.1, roughness=0.7)
clearance(base, lid)
```

#### 3. Helical Threaded Hex Bolt (hex `segs=6`, `thread`, overlapping join, `del`)
```forma
head = cyl(0.7, 0.4, segs=6, z0=0)
shank = thread(0.32, 0.42, 0.16, 6) | align_z0(0.38)
bolt = head | add(shank)
  | mat("titanium", color=(0.74, 0.78, 0.84), metallic=0.92, roughness=0.22)
del("head")
del("shank")
```

### Modeling Rules, Caps & Failure Modes

- **Through-cuts:** Make cutting solids strictly taller than the target (e.g. `h=20` through an `8`-thick plate) so coplanar faces never create sliver ambiguity.
- **Overlapping joins:** Overlap parts slightly (`0.02` units) before `add(...)` rather than kissing on an exact zero-thickness plane (see `align_z0(0.38)` into a `0.40` head above).
- **Bevel before shell:** Apply `bevel(vertical, w)` *before* `shell(t)` so inner and outer corners stay uniform.
- **Batch cuts:** Prefer `cut(cyl(r, h), at=[p1, p2, ...])` over chained single `cut(...)` calls.
- **Strictness & warnings:** Non-manifold shells are warnings when `strict=False` and hard rollbacks when `strict=True`. Check `WT=ok NM=0` in `observation` before shipping printable/CAD parts.
- **Sandbox & caps (`agent.three_d`):**
  - Filesystem `load(...)` is always refused; pass a session artifact via `base=` (`.glb` exposed as `load("base.glb")`, or `.step`/`.stp` imported into the initial scene).
  - Default caps (hard max): `max_statements` 512 (4,096), `max_faces_per_part` 500,000 (500,000), `eval_ms` 10 s (60 s), `glb_max_bytes` 100 MiB (100 MiB), `evals_per_min` 30 (burst 5), `max_zombies` 2.
  - Other `agent.three_d` keys: `enabled` (default `true`; `false` turns the tools and viewer off and fences fall back to text), `concurrent` (2, max 4), `png_max_bytes` (4 MiB; a render over it is refused, pass a smaller `size`), `scene_max_bytes` (256 KiB, up to 1 MiB), `renderer` (`auto` | `cpu` | `gpu`), `preview_size` (default 1024, `128..=2048`) and `appearance` (`auto` | `dark` | `light`). Values outside a key's range are clamped to it; the ceilings in parentheses above are the hard maxima.
  - Primitives clamp `segs` to a supported range and report it as `WARNING: resolution clamped` in the observation; check face counts (F=) to confirm the resolution you asked for.
  - If refused for faces or GLB bytes: reduce `segs`, lower `subsurf` levels, or pipe through `decimate(faces=...)`.

---

## 4. The `.scene3d` Data-Visualization Spec

A `.scene3d` document is self-contained JSON (`v: 1`), no URLs, no expressions, no external assets, and **every number must be finite** (`NaN`/`±Inf` are rejected). Unknown fields are rejected (`deny_unknown_fields`).

### Top-Level Shape
```json
{
  "v": 1,
  "title": "Optional title (<= 120 chars)",
  "camera": { "mode": "perspective", "target": [0, 0, 0], "distance": 4.2, "yaw": 35, "pitch": 18, "fov": 42 },
  "axes": { "x": {"label": "x (m)"}, "y": {"label": "y (m)"}, "z": {"label": "z (m)"}, "grid": true, "ticks": 5 },
  "layers": [ /* 1..=8 layers */ ],
  "legend": { "items": [{"label": "series", "color": "#7fb2ff"}] },
  "caption": "Optional caption (<= 400 chars)"
}
```
- **Camera bounds:** `mode: "perspective" | "ortho"`, `|target[i]| <= 1e6`, `distance: 0.01..=1e5`, `yaw: -360..=360`, `pitch: -89..=89`, `fov: 10..=100` (perspective only; omit for `ortho`).
- **Colors:** Exact 6-digit hex `"#rrggbb"` (not `#rgb`), or `{"by": "x"|"y"|"z"|"height"|"residual", "ramp": "viridis"|"magma"|"coolwarm"|"blues"|"greys"}`.
- **Opacity:** `0.05..=1.0`. **Axis label:** `<= 40` chars, `ticks: 1..=20`.
- **Size caps:** `MAX_LAYERS = 8`, inline fence / Deck section `<= 256 KiB` (`MAX_SPEC_BYTES`), `.scene3d` artifact `<= 1 MiB` (`MAX_ARTIFACT_SPEC_BYTES`).

### Seven Layer Kinds & Caps
| `kind` | Required / Optional Fields | Cap |
|---|---|---|
| `points` | `points: [[x,y,z]]`, `color`, `size?` (1..24 px), `label?`, `opacity?` | 20,000 points |
| `lines` | `segments: [[[x0,y0,z0],[x1,y1,z1]]]`, `color`, `width?` (1..8 px), `label?`, `opacity?` | 20,000 segments |
| `mesh` | `vertices: [[x,y,z]]`, `indices: [u32]` (multiple of 3, in range), `color`, `opacity?`, `wireframe?` | 50,000 triangles |
| `surface` | `grid: {nx, ny}`, `heights: [[f64; ny]; nx]`, `color`, `opacity?`, `ramp?` | `nx, ny <= 256` |
| `graph` | `nodes: [{id, label?, pos?, size?, color?}]`, `edges: [{from, to, color?, width?, arrow?}]` | 2,000 nodes / 8,000 edges |
| `bars` | `items: [{x, z, height, color?, label?}]` | 5,000 bars |
| `labels` | `items: [{text, at: [x,y,z]}]` (non-empty `text <= 120` chars) | 200 labels |

> **Graph `pos` rule:** Omitting `pos` is valid for interactive display (the viewer / `scene3d_build` lays out positions with deterministic 3D force layout), while direct server-side PNG validation requires explicit `pos` on every node.

### Three `.scene3d` Recipes

1. **Scatter by residual:** `{"kind": "points", "points": [[0.1, 0.2, 0.3], [1.0, -0.4, 0.8]], "color": {"by": "residual", "ramp": "coolwarm"}, "size": 4, "label": "stations"}`
2. **Positioned 3D graph:** `{"kind": "graph", "nodes": [{"id": "api", "label": "API", "pos": [0, 1, 0], "color": "#7fb2ff"}, {"id": "db", "label": "DB", "pos": [1.5, 0, -0.5], "color": "#ff9e64"}], "edges": [{"from": "api", "to": "db", "arrow": true}]}`
3. **Heightfield surface:** `{"kind": "surface", "grid": {"nx": 3, "ny": 3}, "heights": [[0.0, 0.2, 0.0], [0.2, 0.8, 0.2], [0.0, 0.2, 0.0]], "color": {"by": "height", "ramp": "viridis"}, "opacity": 0.9}`

---

## 5. Showing Results to the User

Pick the presentation surface that fits the conversation:

1. **Artifact card (`show`):** Pass the file path returned by `model_eval`, `model_export`, or `scene3d_build` to open the full interactive viewer (orbit, presets, wireframe, measure, export, source tab):
   ```python
   await show(path=res["artifact"]["path"], title="5-hole mounting flange")
   ```
2. **Inline `json-render` (`Model3D` / `Scene3D`):** Embed inside a `json-render` surface alongside metrics, tables, or explanations:
   - `Model3D`: `{"type": "Model3D", "props": {"artifact": "<id or path>", "view": "iso", "height": 420, "caption": "80x40x8 mm steel flange", "wireframe": false, "measure": false}}` (`view`: `iso|front|back|left|right|top|hero`; `height`: `160..=1200`; pass an artifact reference, never raw bytes).
   - `Scene3D`: `{"type": "Scene3D", "props": {"spec": { ...Scene3d... }, "height": 420, "caption": "..."}}` (`spec <= 256 KiB`).
3. **Direct `model3d` fence (chat, notes, boards):** Write a fenced block whose body is a valid `Scene3d` JSON document (models are binary `.glb` artifacts and use `show` or `Model3D`, not fences):
   ````markdown
   ```model3d
   {"v":1,"title":"Peak","camera":{"mode":"perspective","target":[0,0,0],"distance":4,"yaw":35,"pitch":20,"fov":42},"layers":[{"kind":"points","points":[[0,0,0],[1,1,0],[-1,0.5,1]],"color":"#7fb2ff","size":5}]}
   ```
   ````
4. **Live Decks & Whiteboards:** Decks support `kind: "model_3d"` sections (a templated `Scene3d` spec with `{{path}}` bindings, never a Forma script). Whiteboards support `kind: "model"` cards referencing `{"artifact": "<id>", "view": "iso", "height": 320}`.
