# Lane Notes: `session-surface-core`

## Owned Files Written
- `rune-ui/src/session/surface/mod.rs`
- `rune-ui/src/session/surface/parse.rs`
- `rune-ui/src/session/surface/catalog.rs`
- `rune-ui/src/session/surface/registry.rs`
- `rune-ui/src/session/surface/openui.rs`
- `rune-ui/src/session/surface/widgets.rs`

## Crate Dependencies Needed
None! All 6 files build exclusively on existing `rune-ui/Cargo.toml` dependencies (`rune`, `rune-kit`, `serde`, `serde_json`, `std`). No `regex`, `base64`, or `jsonrepair` crate is needed — structural JSON repair, RFC-6902 JSONL patch application, anchor parsing, `{{path|default}}` template interpolation, and streaming OpenUI Lang parsing are implemented in pure Rust.

## Frozen Seams & Cross-Lane Integration Assumptions
1. **`surface::diagrams::render_diagram(s, cx, kind, props, key, session_id)`** (owned by `session-surface-diagrams-charts` and `session-surface-diagrams-flow`):
   - Called for all 25 diagram kinds (`catalog::is_diagram_kind(kind)`), plus:
     - `Timeline` when `props.scale == "time"` -> dispatched as `"TimelineAxis"`
     - `Tree` when `props.layout` is present and `!= "list"` -> dispatched as `"TreeDiagram"`
     - OpenUI diagram calls (`AreaChart` mapped to `"LineChart"`, plus all catalog diagram kinds)
   - Assumed exact signature from skeleton `rune-ui/src/session/surface/diagrams/mod.rs`:
     `(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str, session_id: &str) -> El`.
2. **`session::model3d_card::view(s, cx, key, source, session_id)`** (owned by `session-artifacts`):
   - Called by `Model3D` (passes `props.code` if present else serialized `props`) and `Scene3D` (passes serialized `props.scene` if present else serialized `props`).
   - Assumed exact signature from skeleton `rune-ui/src/session/model3d_card.rs`.
3. **`session::message_assistant`** (owned by `session-messages`):
   - Calls `surface::view_json_render_fence`, `surface::openui::view_openui_fence`, and `surface::widgets::view_widget` directly via the frozen seams.
   - For bare-mode rendering or interactive deck embedding (e.g. `DeckTile` in `tiles-decks`), callers can use `surface::view_json_render_fence_with_ctx(s, cx, key, source, &FenceCtx { ... })` with `DeckInteractCtx`.
4. **Widget render event hook (`widgets.render-requested@1`)**:
   - `surface::widgets::handle_widget_render_requested(s: &mut State, req: &WidgetRenderRequested)` is exported so the session/app event router can invoke it on `Event::WidgetsRenderRequested(req)`.
   - Currently responds with `WidgetRenderAnswer::Started` followed by `WidgetRenderAnswer::Done { client: Client::Desktop, width, height, png_base64: None, errors: None }` because offscreen GPU PNG snapshot capture is not yet wired into `rune-ui`'s app shell. Once an offscreen snapshot capture helper exists, it can populate `png_base64` inside `handle_widget_render_requested`.

## Architectural Decisions & `rune-kit` API Findings
1. **Interactive state without mutating frozen `State` / `SessionState`**:
   - All transient interactive UI state (Tabs active index, Accordion open/closed, Tree branch collapse, Excerpt 18-line expand, Code/Excerpt "Copied" state, Image click-to-load, FenceFallback / OpenUI "show source", OpenUI `PublishApp` status, OpenUI interactive option toggles & modal toggle, ActionButton confirm/busy state, and DeckInteract/DeckRuntimeControl/Widget action result banners) is stored in `s.ui` (`crate::ui::UiState`) under collision-free key prefixes (`{key}/...`, `surface/deck-result/{deck_id}`, `widget/action-status/{key}`).
2. **`rune-kit` widget suitability**:
   - `rune_kit::syntax::{Highlighter, SyntaxTheme}` and `rune_kit::Markdown` are stateless and used directly for `Code`, `Excerpt`, OpenUI `CodeBlock`, OpenUI source view, and OpenUI `TextContent`/`MarkDownRenderer`.
   - `rune_kit::Table` does not exist in `rune-kit-core`. `Table` is implemented natively with `.scroll_x()`, `.min_w(0.0)`, word wrapping, header borders, hover row tint, and tabular figures matching `registry.tsx`.
   - `rune_kit::timeline::Timeline` is a stateful video-editor NLE track/clip timeline (requires `&mut S -> &mut TimelineState`), whereas `json-render`'s `Timeline` is a vertical event list (and delegates `scale == "time"` to `diagrams::render_diagram(..., "TimelineAxis", ...)`).
   - `rune_kit::diff::DiffView` requires persistent `DiffState` on `S`, whereas `json-render`'s `Diff` is a stateless 2-column Before/After comparison card; implemented directly with side-by-side line markers and `.scroll_x()`.
3. **Zero colour literals outside `theme.rs`**:
   - React's `WidgetRenderer.tsx` had hardcoded `DARK_PALETTE`/`LIGHT_PALETTE` hex strings; in Rune these map strictly through `crate::theme::tok(cx)` tokens (`bg_elevated`, `bg_layer_2`, `border_default`, `fg_primary`, `fg_secondary`, `fg_accent`, `status_*_fg`) to satisfy `CONTRACT.md` Parity Rule 2.
4. **Decoupling**:
   - Zero imports of `trellis` anywhere in `rune-ui/src/session/surface/*`.
   - Every `Card`, `Stack`, `Grid`, `MetricGrid`, `Tabs`, `Accordion`, and `OpenUI` container enforces `.min_w(0.0)` on its children to prevent flex overflow.
   - Both `registry::render_node` and `openui::render_expr` guard against cyclic graphs via a `BTreeSet<String>` visited set and a hard `MAX_DEPTH = 32` cap.
