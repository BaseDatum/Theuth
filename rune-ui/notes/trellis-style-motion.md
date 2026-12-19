# Lane `trellis-style-motion` Notes

## Owned Files
- `rune-ui/crates/trellis/src/style.rs`
- `rune-ui/crates/trellis/src/motion.rs`

## Crate Dependencies
- None added. Uses only `rune` and `serde` (already present in `rune-ui/crates/trellis/Cargo.toml`).
- Standalone decoupling invariant preserved: zero imports from `theuth-rune` (`wire`, `rpc`, `session`, `sidebar`, `panes`, `tiles`).

## Decisions & Seam Reconciliations

1. **Theme & MotionPref enum variants match upstream `@danfessler/trellis` 0.3.0 & frozen skeleton**:
   - The lane brief prose mentioned `Dark`/`Light`/`Frost`/`Onyx` and `MotionPref::Off` from an early draft, whereas the actual upstream `@danfessler/trellis` 0.3.0 (`dist/index.d.ts:389,408` and `dist/style.css:3-106`), the frozen skeleton (`crates/trellis/src/style.rs`, `model.rs`, `workspace.rs`), and pre-edited `rune-ui/src/theme_kit.rs` define:
     - `Theme::{Light, Medium, Dark, Darker, System}`
     - `MotionPref::{System, Full, Reduced}`
   - All frozen enum variants, struct fields, and function signatures (`tokens_for_theme`, `resolve_tokens`, `RectSpring`, `LayoutTween`, `LeavingPanel`, `EnteringPanel`, `ease_out_quint`, `lerp_rect`, `cubic_bezier`, `dock_ease`, `to_rune_*`) were preserved verbatim so downstream lanes (`trellis-model`, `trellis-layout-resize`, `trellis-tabs`, `trellis-dnd`, `panes-adapter-core`) and `src/theme_kit.rs` compile without friction.

2. **Exact CSS custom property & palette parity (`style.rs`)**:
   - Ported every `--trellis-*` custom property and shadow layer across all 4 stock themes (`light`, `medium`, `dark`, `darker`) plus `system` (`prefers-color-scheme: dark` -> `dark`, light -> `light`) from `@danfessler/trellis/dist/style.css` lines 3-106 and 285/511/894.
   - Added `ThemeTokenOverrides` + `ThemeTokens::apply_partial` for partial host overrides alongside the frozen `resolve_tokens(theme, system_dark, overrides: Option<&ThemeTokens>, forced_colors)` signature.
   - Added `ThemeTokens::with_coarse_pointer(bool)` (`tabbar_height: 40.0`, `tab_min_width >= 148.0`), `ThemeTokens::with_system_contrast(rune::SystemContrast)` (exact `forced-colors: active` Canvas/CanvasText/Highlight mapping), `resolve_tokens_for_cx`, `ShadowLayer::to_rune_shadow`, `ShadowSpec::to_rune_shadows`, `ShadowSpec::to_rune_shadows_with_border`, and CSS derived helpers (`divider_hit_size`, `selected_tab_top_highlight`, `drop_slot_tab_bg`, `marquee_bg`, `menu_shadow`, `frame_icon_size_for`, `line_height`).
   - Used `rune::Color::srgb` and `rune::Color::srgb_u8(r, g, b).alpha(a)` (verified against `rune-core/src/color.rs`) so floating-point CSS `rgba(...)` opacities like `0.045`, `0.05`, `0.06`, `0.07` preserve full precision.

3. **Exact `motion.ts` physics & `MotionEngine` (`motion.rs`)**:
   - `RectSpring`: exact semi-implicit Euler spring from `dist/index.js:1890-1925` (`STIFFNESS = 210.0`, `DAMPING = 29.0`, `MAX_STEP = 0.032`, `EPSILON = 1e-4`, `dt` fallback `0.016`, `SAME_RECT_EPSILON = 1e-9`). Snaps cleanly via `finish()` and returns `false` once settled.
   - `LayoutTween`: exact 460 ms `easeOutQuint` tween from `dist/index.js:1932-1958`.
   - `cubic_bezier`: exact 24-iteration binary-search solver from `dist/index.js:1959-1976`, plus `DOCK_EASE = (0.2, 0.75, 0.2, 1.0)`, `TRELLIS_EASE = (0.22, 1.0, 0.36, 1.0)`, `TAB_SORT_EASE = (0.2, 0.8, 0.2, 1.0)`, and `dock_ease` / `trellis_ease` / `ease_out_cubic`.
   - `LeavingPanel`, `EnteringPanel`, `AppearingPanel`: exact hide (`300 ms`, opacity `1.0 -> 0.1`), restore (`380 ms`, opacity `0.1 -> 1.0`), and `trellis-appear` (`220 ms`, opacity `0 -> 1`, scale `0.97 -> 1`) samplers plus `default_hide_target`.
   - `MotionEngine`: unified coordinator tracking per-panel `RectSpring`s, camera `RectSpring`, `LayoutTween`, and leaving/entering/appearing transitions. Respects `MotionPref::Reduced`, `cx.system_reduced_motion()`, and `rune::is_headless()`, snapping immediately when reduced/headless and returning `false` from `step(dt)` / `tick(now_ms)` once settled so idle workspaces request zero redraw frames.
   - Rune `Anim` bridges (`to_rune_spring`, `to_rune_appear_anim`, `to_rune_tab_sort_anim`, `to_rune_menu_anim`, `to_rune_slot_fade_anim`, `to_rune_hover_anim`, plus additive `to_rune_divider_hover_anim`, `to_rune_dock_hide_anim`, `to_rune_dock_restore_anim`, `to_rune_pickup_anim`, `to_rune_settle_anim`): verified against `rune-motion` (`Spring::from_stiffness_damping(210.0, 29.0, 1.0)`, `Curve::tween`, `Easing::cubic`, `AnimExt::delay`, `Anim::INSTANT`).

## Assumptions About Other Lanes
- `trellis-layout-resize` (`workspace.rs`) may continue using `Workspace`'s existing `camera: RectSpring`, `tween: LayoutTween`, `leaving`, and `entering` fields directly OR adopt `MotionEngine`; both paths are fully supported and kept in sync.
- `trellis-tabs`, `trellis-dnd`, and `trellis-layout-resize` can call `tokens.shadow_float.to_rune_shadows()`, `tokens.divider_hit_size()`, `tokens.menu_shadow()`, `to_rune_*_anim(ws.reduced_motion)`, etc.
- `crates/trellis/src/lib.rs` (contract-owned, not edited by this lane) already re-exports `MotionPref, ShadowSpec, Theme, ThemeTokens, resolve_tokens, tokens_for_theme`. If the integrator wants `MotionEngine`, `DOCK_EASE`, `APPEAR_MS`, `DOCK_HIDE_MS`, `DOCK_RESTORE_MS`, `ShadowLayer`, or `ThemeTokenOverrides` re-exported at the crate root in addition to `trellis::motion::*` and `trellis::style::*`, they can add them to `lib.rs`.
