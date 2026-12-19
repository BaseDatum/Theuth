# Lane Notes: `session-surface-diagrams-charts`

## Owned Files Written
- `rune-ui/src/session/surface/diagrams/mod.rs` — All-25 diagram kind dispatcher (`render_diagram`) + shared palette, unit state, `UiState` selection/legend helpers, scale/tick math, category-axis layout (flat / 2-line wrap / −40° rotated + stride thinning), vector geometry helpers, and empty-state/container builders.
- `rune-ui/src/session/surface/diagrams/charts.rs` — `BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel`.
- `rune-ui/src/session/surface/diagrams/flow_area.rs` — `Treemap`, `Sankey`, `Venn`.
- `rune-ui/src/session/surface/diagrams/matrix.rs` — `Heatmap`, `Quadrant`.

## Crate Dependencies Needed
- **None.** All 11 diagrams and shared helpers use only already-present workspace dependencies (`rune`, `rune_kit`, `serde`, `serde_json`, `std`).
- `Sankey` replaces `d3-sankey` with a deterministic pure-Rust multi-column DAG layout (cycle stripping via DFS, longest-path staging + sink justification, 12-pass weighted barycenter vertical relaxation + column collision resolution, crossing-minimizing ribbon port ordering, and cubic-Bezier weighted ribbons via `rune::Path::cubic_to`).

## Assumptions About Other Lanes & Frozen Seams
1. **`session-artifacts` (`crate::session::diagram_frame::view_frame`)**:
   - Assumed exact frozen signature: `pub fn view_frame(s: &State, cx: &mut Cx<State>, key: &str, label: &str, session_id: &str, body: El) -> El`.
   - `render_diagram` wraps all vector/canvas diagrams (`BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel`, `Treemap`, `Sankey`, `Venn`, `Quadrant`, plus sibling diagrams `Graph`, `GraphDelta`, `StateMachine`, `Entities`, `TreeDiagram`, `Sequence`, `Loop`, `Layers`, `Journey`, `Fishbone`, `Swimlane`, `Gantt`, `TimelineAxis`) in `diagram_frame::view_frame`.
   - `Heatmap` and `Kanban` are rendered directly without `view_frame`, matching React where both are scrollable HTML table/grid layouts outside `<DiagramFrame>`.
2. **`session-surface-diagrams-graphs` sibling modules**:
   - Dispatched using their frozen skeleton signatures:
     - `graph::view(s, cx, kind, props, key)` for `"Graph" | "GraphDelta" | "StateMachine" | "Entities" | "TreeDiagram"`
     - `sequence::view(s, cx, props, key)` (no `kind` parameter) for `"Sequence"`
     - `process::view(s, cx, kind, props, key)` for `"Loop" | "Layers" | "Journey" | "Fishbone" | "Swimlane"`
     - `schedule::view(s, cx, kind, props, key)` for `"Gantt" | "TimelineAxis" | "Kanban"`
   - If the sibling lane wants to reuse any of our shared helpers (`DiagramPalette`, `UnitState`, `unit_paint`, `paint_of`, `num`, `with_unit`, `plot_stage`, `chart_container`, `empty_diagram`, `selected_unit`, `toggle_unit`), they are `pub(crate)` in `diagrams/mod.rs`.
3. **`rune_kit::{BarChart, LineChart}` integration**:
   - Verified in `/Users/sky/Develop/misc/rune/crates/rune-kit-core/src/lib.rs` that `BarChart` and `LineChart` are re-exported at the crate root (`rune_kit::BarChart`, `rune_kit::LineChart`), while the internal `chart` module is private.
   - Single-series non-negative standard upright/horizontal `BarChart` (no custom axis titles or unit state overrides) renders via `rune_kit::BarChart` styled with `crate::theme_kit::kit(cx)` and `chart_palette(t)`. Multi-series grouped, stacked, dumbbell, negative-bar, auto-horizontal, custom axis titles, and unit-state variants render via the custom `rune::Shape` + overlay pipeline for 1:1 React parity.
   - Standard multi-series `LineChart` (`variant == "line"`, no custom axis titles or unit state overrides, no active unit selection) renders via `rune_kit::LineChart` styled with `kit(cx)` and `chart_palette(t)`. `area`, `step`, `slope`, `bump`, custom axis titles, unit states, and unit selection render via the custom `rune::Shape` + overlay pipeline.
4. **Per-diagram interactive state via `State::ui` (`UiState`)**:
   - Zero new fields were added to `State` or `SessionState`.
   - Unit click selection uses `s.ui.highlighted("{key}/__sel")` / `set_highlighted` / `clear_highlighted` (Escape clears selection).
   - Legend series hiding uses `s.ui.is_open("{key}/__leg/{series}")` / `toggle`.
   - `rune_kit::{BarChart, LineChart}` hover band tracking uses `s.ui.highlighted_index("{key}/__hov")` / `set_highlighted_index` (storing `0` for `None` and `i + 1` for `Some(i)`).
   - Interactive hover tooltips on every vector data point/bar/slice/cell/node/ribbon/overlap use Rune's zero-commit `.help(...)` (per `REACT.md` #6).
5. **Prop schema compatibility (`catalog.ts`)**:
   - All 11 prop structs match `crates/desktop/ui/src/components/chat/surface/catalog.ts` (`camelCase`, optional fields with `#[serde(default)]` so streaming/partial JSON renders gracefully without panicking).
   - `BarChartProps.labels` accepts `alias = "categories"`, `LineChartProps.labels` accepts `alias = "x"`, and `HeatmapProps.cells` accepts `alias = "values"`.
   - `FunnelStage.value` is `Option<f64>` (matching `catalog.ts`), falling back to a clean linear conceptual taper when values are omitted.
6. **Zero hardcoded colours & zero text overflow**:
   - All colours come from `crate::theme::tok(cx)` and `crate::theme_kit::chart_palette(t)`.
   - Every text label is bounded inside a fixed-width clipped container (`.clip_soft(0.0)` + `.single_line().truncate()`), bottom category axes progress flat -> 2-line wrap -> −40° rotation with stride thinning, and truncated axis labels expose the full text via `.help_when_truncated(...)`.

## Open Items for Integrator Verification
- Run `cargo check` / `cargo test` across `rune-ui` once all lanes finish (this lane did not run `cargo` per lane rules).
- Verified by static source inspection:
  - `rune::Path` derives `Clone` (`rune-shape/src/path.rs:92`).
  - `crate::session::diagram_frame::view_frame` matches `(s, cx, key, label, session_id, body) -> El` (`diagram_frame.rs:142`).
  - All sibling diagram modules (`graph::view`, `sequence::view`, `process::view`, `schedule::view`) match their dispatched signatures.
  - `rune_kit::BarChart::on_hover` / `rune_kit::LineChart::on_hover` match `Fn(&mut S, Option<usize>) + 'static` (`rune-kit-core/src/chart/{bar,line}.rs`).
  - 0 hardcoded hex colour literals, 0 `trellis` imports, 0 `todo!()`, 0 `unsafe` blocks across all owned files.

