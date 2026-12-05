---
name: svg-craft
description: Build, verify, animate, trace, and export SVGs and edit raster images in-process (`svg_build`, `svg_verify`, `svg_export`, `svg_trace`, `svg_animate`, `svg_frames`, `image_edit`). Load when creating icons, logos, wordmarks, diagrams, SVG/Lottie animations, favicon/app-icon packs, or editing raster assets.
---

# SVG & Image Craft (`svg-toolkit`)

In-process vector and raster toolkit built directly into theuth (no Node, Python, or FFmpeg dependencies). Every tool is a Python-callable runtime function (`Risk::ReadOnly`) that writes artifacts under this session's artifacts directory and attaches preview PNGs for visual inspection.

---

## 1. Core Workflow: Build → Verify → Iterate → Export

Never hand-write raw SVG `<path d="...">` coordinates when geometric shapes, booleans, or outlined strokes can express the design cleanly.

1. **Build** (`svg_build`): Author the SVG as a structured JSON spec (`view_box`, shapes, `boolean` ops, `stroke_to_outline`, outlined `text`, OKLCH `palette` + WCAG `contrast_checks`). Inspect the attached preview PNG immediately.
2. **Verify** (`svg_verify`): Render a multi-size contact sheet (`16, 24, 32, 64, 128` px on light, dark, and checkerboard backgrounds) and inspect both the sheet PNG and the structured lint report (`unoutlined_text`, `external_href`, `non_square_viewbox`, `inconsistent_stroke_widths`, `hardcoded_color`, `empty_svg` (error), `large_svg` (warning above 100 KB), plus the counts `path_count` and `file_size_bytes`). Use `compare_to` for SSIM/RMS visual regression checks against a reference.
3. **Iterate**: Fix optical balance, small-size legibility (16 px / 24 px), stroke consistency, or contrast issues by adjusting the JSON spec and re-running `svg_build` → `svg_verify` until clean.
4. **Animate (optional)** (`svg_animate` → `svg_frames`): Add declarative CSS `@keyframes` or SMIL motion (`draw_on`, `fade`, `scale`, `rotate`, `translate`, `path_morph`, `stagger_ms`), then render N frames + filmstrip + animated GIF with `svg_frames` to visually verify motion. (`svg_frames` also validates and renders Lottie JSON animations on CPU.)
5. **Export** (`svg_export`): Emit production PNGs, `.ico`, `.icns`, vector `.pdf`, `favicon_pack`, or `app_icon_pack`. Present final deliverables with `show{path}` (or attach via `message_user(files=[...])`).

---

## 2. Icon Discipline (24×24 Grid)

When designing UI icons, follow strict pixel-grid craft so icons stay razor-sharp at 16 px and 24 px:

- **Grid & viewBox:** Always use a square `view_box: [0, 0, 24, 24]`.
- **1 px safe zone (live area 22×22):** Keep all stroke outer edges inside `x, y ∈ [1, 23]` (so 2 px centred strokes stay on `[2, 22]`). Allow circular or diagonal shapes to overshoot into the 1 px pad slightly only for optical balance.
- **2 px centred strokes:** Use `stroke_width: 2` consistently across every stroke in the icon. Never mix `1.5`, `2`, and `2.5` in the same icon (`svg_verify` flags inconsistent stroke widths).
- **Round caps and joins:** Set `stroke_linecap: "round"` and `stroke_linejoin: "round"` unless an explicit geometric sharp-corner brand style demands miter/square.
- **Pixel snapping:** Place horizontal and vertical 2 px centred strokes on **integer** coordinates (`x = 4, 12, 20`) so they straddle `[x-1, x+1]` cleanly on whole pixels. (If using a 1 px stroke, place on `.5` half-pixels.)
- **`currentColor`:** Use `stroke: "currentColor"` (and `fill: "none"` for outline icons, or `fill: "currentColor"` for solid icons) so the icon adapts to light and dark themes automatically. Verify with `svg_verify(icon=True, expect_current_color=True)`.
- **Exporting icon outlines:** When a consumer requires filled shapes instead of strokes (e.g., icon fonts or boolean merges), set `stroke_to_outline: true` on the node or wrap it in `kind: "stroke_outline"`.

---

## 3. Logo & Wordmark Recipes

- **Geometric mark + boolean cutouts:** Combine simple primitives (`circle`, `rect`, `regular_polygon`, `star`) with `kind: "boolean"` (`union`, `difference`, `intersection`, `xor`) instead of approximating cutouts with opaque white shapes. True cutouts work on dark, light, and transparent backgrounds.
- **OKLCH palette + WCAG contrast:** Define brand colors in `spec.palette` using perceptual `{l, c, h}` OKLCH tokens and reference them as `"$primary"`, `"$ink"`, `"$surface"`. Add `contrast_checks` to verify ≥ 4.5:1 (AA normal text) or ≥ 3.0:1 (AA large text / UI graphics).
- **Outlined wordmarks:** Use `kind: "text"` with `to_outlines: true` (the default) so `usvg` flattens glyphs into self-contained `<path>` outlines with zero font dependencies on the viewer's machine. Always run `svg_verify` to confirm `unoutlined_text_count == 0`.
- **Responsive lockups:** Put the mark and wordmark in separate `<g id="mark">` and `<g id="wordmark">` groups so the mark can also be exported standalone as a square `favicon_pack` / `app_icon_pack`.

---

## 4. When to Trace vs. When to Build

| Situation | Tool | Why |
|---|---|---|
| UI icons, badges, geometric logos, charts, diagrams | **`svg_build`** | Clean primitives, exact symmetry, tiny byte size, `currentColor` support, pixel-aligned strokes. |
| Existing raster logo / hand-drawn ink / sticker / scan | **`svg_trace`** (`preset: "logo"`, `mode: "color"` or `"binary"`) | Recovers vector curves directly from pixels; check the side-by-side comparison PNG and SSIM score. |
| Multi-color raster artwork or poster | **`svg_trace`** (`preset: "illustration"`, `max_colors: 16..24`, `simplify: 1.2`) | Preserves layered color regions with simplified cubic splines. |
| Preparing a raster source before tracing (crop, remove background, resize) | **`image_edit`** → **`svg_trace`** | Stripping the background (`remove_background`) and cropping tight first produces dramatically cleaner traced SVGs. |
| Photographs | Keep as raster (`image_edit` to resize/convert to WebP/JPEG) or use `svg_trace(preset="photo")` only for stylized posterization. | Vectorizing full photos yields huge SVGs; raster WebP/JPEG is far smaller and sharper. |

---

## 5. Animation Recipes

- **Icon draw-on reveal:** Use `svg_animate` with `kind: "draw_on"` — path length is auto-computed via `kurbo`. Combine with `stagger_ms: 120` when targeting multiple paths (`target: "path"`) for a sequential hand-drawn effect.
- **Loading spinner:** Target a partial `arc` (e.g., `sweep_angle_deg: 270`) with `kind: "rotate"`, `from_deg: 0`, `to_deg: 360`, `easing: "linear"`, `iterations: "infinite"`.
- **Breathing / pulse badge:** Combine `fade` (`0.4 → 1.0`) and `scale` (`0.92 → 1.05`) with `direction: "alternate"`, `easing: "ease-in-out"`.
- **Shape morph:** Use `kind: "path_morph"` with 2+ paths that share the exact same SVG command sequence (e.g. a 4-point polygon morphing into another 4-point polygon or matching cubic loops). `svg_animate` validates structural compatibility before emitting CSS/SMIL.
- **Always verify motion visually:** Run `svg_frames(path=..., frames=8)` and inspect the attached filmstrip contact sheet (plus the generated `.gif` and individual PNG frames).
- **Lottie JSON:** Pass any `.json` Lottie file directly to `svg_frames(lottie_path=..., frames=8)` to validate the composition and render headless CPU frames via `velato` + `vello_cpu`.

---

## 6. Tool Reference & Worked JSON Specs

All tools are Python runtime functions (`await tool_name(...)`) returning structured dicts and attaching preview PNGs.

### 6.1 `svg_build` — Structured SVG Construction

```python
# 24x24 icon with boolean cutout, OKLCH palette, WCAG check, and round strokes
res = await svg_build(
    name="shield-check",
    spec={
        "view_box": [0, 0, 24, 24],
        "palette": {
            "brand": {"l": 0.56, "c": 0.21, "h": 258},
            "surface": "#ffffff",
        },
        "contrast_checks": [
            {"fg": "$brand", "bg": "$surface", "label": "brand-on-white"}
        ],
        "elements": [
            {
                "kind": "boolean",
                "op": "difference",
                "fill": "$brand",
                "shapes": [
                    {"kind": "circle", "cx": 12, "cy": 12, "r": 10},
                    {"kind": "circle", "cx": 12, "cy": 12, "r": 6},
                ],
            },
            {
                "kind": "polyline",
                "points": [[9, 12], [11, 14], [15, 10]],
                "fill": "none",
                "stroke": "currentColor",
                "stroke_width": 2,
                "stroke_linecap": "round",
                "stroke_linejoin": "round",
            },
        ],
    },
)
```

Supported `kind` values in `spec.elements`:
- Primitives: `rect` (`x, y, width, height, rx?, ry?`), `circle` (`cx, cy, r`), `ellipse` (`cx, cy, rx, ry`), `line` (`x1, y1, x2, y2`), `polyline` (`points`), `polygon` (`points`), `path` (`d`), `arc` (`cx, cy, rx, ry?, start_angle_deg, sweep_angle_deg, close_pie?`), `star` (`cx, cy, outer_r, inner_r, points, rotation_deg?`), `regular_polygon` (`cx, cy, r, sides, rotation_deg?`).
- Operations: `boolean` (`op: "union"|"difference"|"intersection"|"xor"`, `fill_rule?`, `shapes`), `stroke_outline` (`shape`, plus stroke attrs; or set `stroke_to_outline: true` on any node), `text` (`content, x, y, font_size, font_family?, font_weight?, text_anchor?, to_outlines: true`), `group` (`children`).
- Definitions: `gradients` (`kind: "linear"|"radial"`, `id`, `stops`), `clip_paths` (`id`, `shapes`).

### 6.2 `svg_verify` — Contact Sheet, Lints & Visual Diff

```python
check = await svg_verify(
    path=res["svg_path"],
    sizes=[16, 24, 32, 64, 128],
    icon=True,
    expect_current_color=False,
    # compare_to="/abs/path/to/reference.png",  # optional SSIM + RMS check
)
# Inspect check["report"]["issues"] and the attached contact sheet PNG.
```

### 6.3 `svg_export` — PNG, ICO, ICNS, Vector PDF & Icon Packs

```python
exported = await svg_export(
    path=res["svg_path"],
    formats=["png", "ico", "icns", "pdf", "favicon_pack"],
    sizes=[64, 256, 512],
    name="shield-check",
)
```

`sizes` applies to `png` (default `[256]`, each clamped to `8..=4096`); `favicon_pack` and `app_icon_pack` write their own fixed size sets (`favicon_pack`: `favicon.ico`, `favicon.svg`, 16/32/180/192/512 PNGs, `site.webmanifest`, `head-snippet.html`; `app_icon_pack`: `.ico`, `.icns` and 16..1024 PNGs).

### 6.4 `svg_trace` — Raster-to-SVG Vectorization

```python
traced = await svg_trace(
    image_path="/abs/path/to/logo.png",
    options={
        "preset": "logo",       # "logo" | "illustration" | "photo"
        "mode": "color",        # "color" | "binary"
        "max_colors": 8,
        "simplify": 1.5,
    },
)
# Inspect the attached side-by-side comparison PNG and traced["ssim"].
```

### 6.5 `svg_animate` — CSS `@keyframes` or SMIL Motion

```python
anim = await svg_animate(
    path=res["svg_path"],
    spec={
        "mode": "css",          # "css" | "smil"
        "tracks": [
            {
                "target": "polyline",
                "kind": "draw_on",
                "duration_ms": 900,
                "easing": "ease-out",
                "iterations": 1,
            },
            {
                "target": "path",
                "kind": "scale",
                "from": 0.9,
                "to": 1.0,
                "duration_ms": 600,
                "stagger_ms": 100,
                "direction": "alternate",
                "iterations": "infinite",
            },
        ],
    },
)
```

### 6.6 `svg_frames` — Headless Frame Sampling (SVG & Lottie)

```python
# Sample 8 frames of an animated SVG (writes PNGs, animated GIF, and attached filmstrip PNG)
frames = await svg_frames(
    path=anim["svg_path"],
    frames=8,
    size=256,
    fps=12,
)

# Or validate and render a Lottie JSON file headlessly on CPU
lottie_frames = await svg_frames(
    lottie_path="/abs/path/to/loader.json",
    frames=8,
    size=256,
)
```

### 6.7 `image_edit` — Raster Pipeline, Background Removal, Grids & Palette

Ops run in order on one image buffer: `resize`, `crop`, `pad`, `rotate`, `flip`, `remove_background`, `composite` (alias `overlay`: `overlay_path`, `x`, `y`, `opacity`, `scale`), `contact_sheet` (alias `grid`; replaces the buffer) and `palette` (returns dominant colours in the output).

```python
edited = await image_edit(
    path="/abs/path/to/raw-logo.png",
    ops=[
        {"op": "remove_background", "tolerance": 28, "feather": 10, "contiguous": True},
        {"op": "pad", "all": 16, "color": "transparent"},
        {"op": "resize", "width": 512, "preserve_aspect": True},
        {"op": "palette", "count": 5},
    ],
    format="webp",              # "png" | "jpeg" | "webp" | "ico"
    name="clean-logo",
)

# Tile several images into a contact sheet grid
grid = await image_edit(
    ops=[
        {
            "op": "contact_sheet",
            "paths": ["/abs/a.png", "/abs/b.png", "/abs/c.png", "/abs/d.png"],
            "columns": 2,
            "cell_size": 256,
            "padding": 12,
        }
    ],
    format="png",
    name="variants-grid",
)
```
