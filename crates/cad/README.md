# `cad` — Native theuth CAD tools

In-process DWG/DXF inspection, query, engineering takeoff, rendering, QA audit,
revision diff, and safe review annotation for theuth, compiled directly into the
harness behind the `cad` Cargo feature (default ON for desktop/CLI builds, OFF
for iOS and `--no-default-features` lightweight builds).

## Tools

| Tool | Risk tier | Purpose |
| --- | --- | --- |
| `cad_inspect` | `read_only` | Title block, notes, tables, frames, dimensions, XREFs, and drawing metadata |
| `cad_query` | `read_only` | Spatial R*-Tree geometry queries, text/regex search, and block instance lookup |
| `cad_measure` | `read_only` | Block BOM counts, per-layer lengths, closed-loop areas, and CSV takeoff |
| `cad_render` | `read_only` | Render PNG/JPG/PDF/SVG/tiles; outputs a session artifact path ready for `show{path}` |
| `cad_audit` | `read_only` | QA hygiene, dimension overrides, leader bindings, and standards checks as structured `findings` rows |
| `cad_diff` | `read_only` | Semantic/spatial revision diff plus a before/after PNG pair ready for `show{path, compare_to}` |
| `cad_annotate` | `mutating` | Create, edit, or add review annotations — always writes a copy unless `in_place: true` is explicitly set |

## Configuration

```yaml
cad:
  enabled: true
  # AutoCAD .shx font directory passed through as --shx-dir / shx_dir.
  # Default: ~/.theuth/cad/fonts (<data_dir>/cad/fonts).
  shx_dir: ~/.theuth/cad/fonts
  # Per-call timeout in seconds for blocking CAD work (default: 120).
  timeout_secs: 120
```

## Feature gating

In `crates/theuth`:

- Default features include `cad`.
- Disabling the feature (`cargo check -p theuth --no-default-features`) omits
  this crate and all CAD dependencies (`maiyulao-cad`, `acadrust`) completely.

## Upstream engine & third-party licenses

- **`maiyulao-cad`** (`github.com/skymoore/maiyulao-cad`, forked from
  `github.com/daugf2527/maiyulao-cad`, pure-Rust DWG/DXF engine with a minimal
  public `call_tool` / `tool_schemas` dispatcher): **MIT License**.
- **`acadrust`** (`github.com/hakanaktt/acadrust`, rev `26fd980`, pure-Rust
  DWG/DXF reader/writer used by `maiyulao-cad`): **Mozilla Public License 2.0
  (MPL-2.0)** — verified against upstream `LICENSE`. MPL-2.0 is a file-level
  weak copyleft license compatible with theuth's AGPL-3.0-or-later workspace
  license (MPL-2.0 §3.3 Secondary License compatibility).
