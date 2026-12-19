# Lane Notes: `trellis-model`

## Crate Dependencies
- **None added.** `crates/trellis/` continues to depend strictly on `rune`, `serde`, and `serde_json` (zero `theuth` imports).

## Frozen Seams vs. `CONTRACT.md` Prose
Where `CONTRACT.md` prose (Section 3.5.1 / `notes/s3-lanes.md`) used shorthand names that differed from the pre-edited skeleton files in `crates/trellis/src/lib.rs` and `crates/trellis/src/*.rs`, we preserved **every frozen skeleton signature verbatim** because all 5 sibling `trellis-*` lanes and `panes-adapter-*` import them directly and because the skeleton types match `@danfessler/trellis/dist/index.d.ts` 0.3.0 1:1:
- `Axis::{X, Y}` (serialized `"x" | "y"`), `PanelNode { id, views, selected }`, `StageNode { id, child }`, `LayoutDocument { schema: 1, version, root, floating, hidden, views, navigation }`.
- `PanelLocation::{Docked, Floating, Hidden}` in `document.rs`.
- `ViewRenderer<S>` methods (`render_content`, `render_tab_icon`, `render_tab_accessory`, `render_empty`, `render_stage_empty`, `render_backdrop`, `render_chrome`, `customize_panel_menu`).
- `sanitize<F: Fn(&str) -> bool>(input: LayoutDocument, is_known_type: F) -> LayoutDocument` (matching `index.js`; `MissingTypePolicy::{Placeholder, Drop}` is applied by `persist::prepare_document` in `trellis-persist-keys`).

## Key Decisions & Parity Details
1. **1:1 `@danfessler/trellis` 0.3.0 JSON wire compatibility (`model.rs`)**:
   - `LayoutNode` uses `#[serde(tag = "kind", rename_all = "lowercase")]`.
   - `FloatingPanel.panel` and `HiddenPanel.panel` use a custom `panel_node_tagged` serde helper so they serialize `"kind": "panel"` just like `@danfessler/trellis` (`sanitize` in JS rejects floating/hidden panels without `kind: "panel"`), while accepting both tagged and untagged `PanelNode` JSON on deserialization.
   - Resilient `#[serde(default)]` attributes on `SplitNode::{weights, children}`, `PanelNode::{views, selected}`, `FloatingPanel::{rect, z, layer}`, `HiddenPanel::restore`, and `LayoutDocument::root` mirror JS `sanitize()` fallbacks (`{x: 0.2, y: 0.2, w: 0.4, h: 0.4}`, `z: 1`, etc.) without affecting serialization. `LayoutDocument::schema` intentionally has no serde default so documents missing `"schema": 1` are rejected by `persist::load_persisted`.
2. **`ViewRules::default()` (`model.rs`)**:
   - Implemented `Default` manually with `closable: true` (matching upstream `closable !== false` in `workspace.ts`), fixing the skeleton's derived `closable: false`.
   - Derived `Copy` + `PartialEq` + `Eq` on `ReusePolicy` and `PartialEq` on `ViewRules`.
3. **Deterministic `uid(prefix)` (`document.rs`)**:
   - Uses a process-wide `AtomicU64` formatted in base36 (`{prefix}-{base36}`) rather than `Math.random()`, keeping headless scenes/tests deterministic with zero extra crate dependencies.
4. **Pure tree & document ops (`tree.rs`, `document.rs`)**:
   - 1:1 port of `src/model/tree.ts` (`slice`, `sum`, `find_node`, `panels_of`, `find_stage`, `normalize`, `remove_node`, `insert_beside`, `replace_node`) and `src/model/document.ts` (`all_panels`, `locate_panel`, `panel_of_view`, `update_panel`, `remove_panel`, `detach_view`, `close_view`, `select_view`, `reorder_tabs`, `insert_panel`, `merge_into`, `clamp_float`, `float_panel`, `raise_float`, `parent_split`, `restore_target_for`, `hide_panel`, `restore_panel`, `view_ids`).
   - Preserves inactive-tab close semantics in `detach_view`: removing a non-selected view leaves `panel.selected` unchanged; removing the selected view selects `views[index.min(views.len() - 1)]`.
   - Added non-breaking helpers `normalize_weights`, `find_panel`, `find_view_panel` in `tree.rs` and `all_panel_ids`, `find_view_location` in `document.rs`.
5. **Declarative layout builder (`builder.rs`)**:
   - 1:1 port of `src/model/builder.ts` (`create_document` + `layout::*`), pre-collecting explicit view IDs so generated `{type}-{n}` IDs never collide, rejecting duplicate view IDs, multiple stages, and nested stages with matching error messages.
   - Added ergonomic non-breaking helpers `ViewSpec::{with_id, with_params, with_title}`, `From<ViewSpec> for LayoutSpec`, `layout::panel_with`, and `layout::float`.
6. **Spatial geometry (`spatial.rs`)**:
   - 1:1 port of `src/model/spatial.ts` (`leaf_ids`, `focus_layout` with `range:[splitId,...children]` virtual splits, `nav_parent`, `nav_node`, `same_rect`, `contains_node`, `best_fit`, `hierarchy_step`, `frame_leaves`, `rectangle_camera`, `record_visit`, `saved_frame_destination`, `maximize_transition`, `drop_edge` 28% band, `drop_rects`, `seam_target`, `tile_drop_target`, `frame_drop_target`, `insert_at_seam`, `apply_dock_target`).
   - Added `find_neighbor(entries, id, direction)` for 2D overlap + center-distance directional neighbor lookup.
7. **View runtime controller & rules (`view.rs`)**:
   - 1:1 port of `src/runtime/view.ts` (`ViewController::{add_close_guard, remove_close_guard, can_close, update, set_badge, dispose}` emitting `Resize`, `Visibility`, `Focus`, `Interactive`, `Scale`, `Change` in exact upstream order only when fields change).
   - Added `resolve_view_rules`, `is_region_allowed`, `is_view_closable`, `effective_reuse_policy`, and `CleanupList` (LIFO cleanup runner mirroring `src/runtime/lifetime.ts`).

## Assumptions About Other Lanes
- **`trellis-layout-resize` (`layout.rs`)**: `spatial::{focus_layout, saved_frame_destination}` call `crate::layout::layout_rects(root, metrics)` and expect `Entry { node, rect, parent, scale, is_virtual }` populated for every node in `root` (including `StageNode` and `SplitNode` and `PanelNode`), with `parent: None` on the root node and `parent: Some(parent_id)` on descendants.
- **`trellis-persist-keys` (`persist.rs`)**: `prepare_document` calls `crate::sanitize::sanitize` (passing `|_| true` for `MissingTypePolicy::Placeholder` or `|ty| known_types.contains_key(ty)` for `MissingTypePolicy::Drop`, or post-dropping via `document::close_view` as in `workspace.ts:3658-3660`).
- **Rust toolchain**: Avoided let-chains (`if let ... && ...`) everywhere so the crate compiles cleanly on any Rust 2024 toolchain (`1.85+`), not just `1.88+`.
