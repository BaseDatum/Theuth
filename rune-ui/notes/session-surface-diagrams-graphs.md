# Lane Notes: `session-surface-diagrams-graphs`

## Owned Files Implemented
- `rune-ui/src/session/surface/diagrams/graph.rs` — `Graph`, `GraphDelta`, `StateMachine`, `Entities`, `TreeDiagram` (plus shared `pub(crate)` diagram toolkit and deterministic Sugiyama layered DAG layout engine).
- `rune-ui/src/session/surface/diagrams/sequence.rs` — `Sequence` (actors, dashed lifelines, LIFO activation boxes, `call`/`return`/`async` arrows, self-loops, `alt`/`opt`/`loop`/`par` fragment boxes + `[else]` dividers, notes).
- `rune-ui/src/session/surface/diagrams/process.rs` — `Loop`, `Layers`, `Journey`, `Fishbone`, `Swimlane`.
- `rune-ui/src/session/surface/diagrams/schedule.rs` — `Gantt`, `Kanban`, `TimelineAxis`.

## Frozen Seam Signatures Preserved
- `graph::view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El`
- `sequence::view(s: &State, cx: &mut Cx<State>, props: &serde_json::Value, key: &str) -> El`
- `process::view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El`
- `schedule::view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El`

## Assumptions About Sibling Lanes
1. **Dispatcher (`session-surface-diagrams-charts` in `diagrams/mod.rs`)**:
   - Calls `graph::view` for `"Graph"`, `"GraphDelta"`, `"StateMachine"`, `"Entities"`, `"TreeDiagram"` (also accepts `"Tree"`).
   - Calls `sequence::view` for `"Sequence"`.
   - Calls `process::view` for `"Loop"`, `"Layers"`, `"Journey"`, `"Fishbone"`, `"Swimlane"`.
   - Calls `schedule::view` for `"Gantt"`, `"Kanban"`, `"TimelineAxis"` (also accepts `"Timeline"`).
   - Wraps rendered diagram elements in `session::diagram_frame::view_frame` (`rune_kit::zoom_pan`) where appropriate (`Kanban` is a native scrollable flex board and also works cleanly inside or outside `view_frame`).
2. **Interactive Selection State (`UiState`)**:
   - Rather than modifying frozen `SessionState`, click-to-highlight neighborhood state uses the existing `State::ui.highlighted(key)` / `set_highlighted` / `clear_highlighted` API under namespaced keys `diagram:{key}` (clicking an already-selected unit or clicking the canvas background clears the highlight).
3. **Icons & Theme**:
   - Zero raw colour literals; all colours come from `crate::theme::tok(cx)` and `crate::theme_kit::chart_palette(t)`.
   - All 25 `Graph` node icons plus Kanban's over-WIP warning icon (`icons::triangle_alert`) come from `crate::icons::*`.
   - Kanban tags use `crate::ui::{badge, BadgeVariant}`.

## Architectural Decisions & Parity Notes
1. **Deterministic Layout (Zero `HashMap`/`HashSet`/`rand`)**:
   - Every lookup table, set, and iteration across all 4 files uses `BTreeMap`, `BTreeSet`, and authored slice indices.
   - Replaces async JS `elkjs` with a synchronous, pure-Rust deterministic Sugiyama layered DAG engine (`graph::layout_sugiyama`): DFS cycle-breaking in authored order, Kahn longest-path layering, 6-pass barycenter crossing minimization with group/partition grouping and deterministic tie-breaking, recursive nested compound group bounding boxes (`[top=28, side=12]`), field-level port attachment for `Entities`, partitioned lane bands for `Swimlane`, and orthogonal `r=8` rounded-elbow routing with self-loops and multi-edge spread.
   - `TreeDiagram` uses a synchronous deterministic tidy tree layout (`TB` and `LR`) for `nodes` and `org`, plus recursive containment boxes for `nested` and an indented `list` fallback.
2. **`TimelineAxis` vs `rune_kit::timeline::Timeline`**:
   - Inspected `rune_kit_core::timeline`: `rune_kit::timeline::Timeline` is a video/audio NLE frame-accurate track/clip editor (integer `Frame` coordinates, playhead, track headers, mutable `TimelineState`), whereas `TimelineAxis.tsx` is a chronological ISO-8601 UTC milestone & duration-span axis with greedy lane packing (`LANE = 28`, `r = 5` dots, `h = 12` span bars, UTC time ticks).
   - Implemented `TimelineAxis` directly in `schedule.rs` using our pure-Rust proleptic Gregorian UTC parser & nice UTC tick generator (supporting both horizontal lane-packed mode matching `TimelineAxis.tsx` 1:1 and optional vertical spine mode).
3. **Zero New Cargo Dependencies**:
   - No additions to `Cargo.toml` are needed. Everything uses `std`, `rune`, `serde_json`, and existing `rune-ui` modules (`app`, `icons`, `theme`, `theme_kit`, `ui`).
4. **Decoupling**:
   - Zero imports of `trellis` anywhere in the 4 owned files.
