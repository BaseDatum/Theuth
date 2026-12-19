# `theme` lane notes

## Files written

- `rune-ui/tools/gen_theme.py` — CSS parser & codegen for `src/theme.rs`
- `rune-ui/tools/gen_icons.py` — Lucide ESM parser & codegen for `src/icons.rs`
- `rune-ui/src/theme.rs` — generated theme tokens (`Tok`), `tok(cx)`, font handles, and Tailwind type ramp helpers
- `rune-ui/src/icons.rs` — generated Lucide vector icons (`rune::Icon` + `rune::icon(..).color(..)`) plus `theta_glyph`, `project_icon`, and `composer-icons.ts` constants
- `rune-ui/assets/fonts/`:
  - `inter-latin-wght-normal.woff2` (47 KB, from `@fontsource-variable/inter/files/`)
  - `inter-latin-ext-wght-normal.woff2` (83 KB, from `@fontsource-variable/inter/files/`)
  - `inter-LICENSE.txt`
  - `newsreader-400-600.woff2` (57 KB, from `crates/desktop/ui/public/fonts/`)
  - `newsreader-400i.woff2` (24 KB, from `crates/desktop/ui/public/fonts/`)
  - `newsreader-OFL.txt`

## Fonts & `AppSpec` wiring (for the `app` lane)

### 1. Required `Cargo.toml` feature for `.woff2` fonts
In `rune` (`crates/rune/Cargo.toml:221`), native WOFF2 container decoding is **off by default** (to omit `rune-brotli` on minimal builds).
To decode the bundled `.woff2` files passed to `AppSpec::fonts` on macOS/Linux/Windows, the `app` lane must enable the `woff2` feature on `rune` in `rune-ui/Cargo.toml`:

```toml
rune = { path = "../../../misc/rune/crates/rune", features = ["woff2"] }
```

*(Note: `theme::font::FONTS` uses `include_bytes!` and compiles even without `features = ["woff2"]`, but without `woff2` enabled, Rune skips decoding `.woff2` buffers at runtime and falls back to OS system fonts. Also note: passing a non-empty `AppSpec::fonts` suppresses Rune's built-in `embedded-fonts` Inter fallback, so enable `woff2` whenever setting `fonts: theme::font::FONTS`.)*

### 2. Exact `AppSpec` configuration
In the Tauri app (`crates/desktop/ui/src/styles.css:291`):
- `--font-sans: -apple-system-body, ui-sans-serif, -apple-system, system-ui, "Segoe UI", Helvetica, Arial, sans-serif;`
  On macOS WKWebView this resolves to Apple's San Francisco UI font. In Rune's CoreText bridge (`rune-text-fonts/src/fonts/system_fonts/apple_names.rs:36`), San Francisco is named `"System Font"`.
- `--font-mono` uses Tailwind v4's default (`ui-monospace, SFMono-Regular, Menlo, ...`). Rune maps `"ui-monospace"` to `Family::SystemMono` (SF Mono on macOS).
- `--font-serif` is `"Newsreader", Georgia, serif` (loaded from `newsreader-400-600.woff2` and `newsreader-400i.woff2`).
- `@fontsource-variable/inter` (`inter-latin-wght-normal.woff2`, `inter-latin-ext-wght-normal.woff2`) is bundled for OpenUI surfaces and as the sans fallback off macOS.

Wire `AppSpec` in `src/app.rs` / `src/main.rs` as:

```rust
AppSpec {
    fonts: crate::theme::font::FONTS,
    families: crate::theme::font::FAMILIES, // ("System Font, Inter", "ui-monospace")
    ..AppSpec::new("theuth", (1200.0, 800.0), State::default, view)
}
```

If `woff2` is not yet enabled during early integration, leave `fonts: &[]` (keeps Rune's built-in Inter) while still setting `families: crate::theme::font::FAMILIES` so macOS renders San Francisco (`System Font`) and SF Mono (`ui-monospace`).

## `crate::theme` seam & decisions

- **Theme lookup**:
  - `crate::theme::tok(cx) -> &'static Tok` picks light/dark from `cx.system_dark()`.
  - `crate::theme::tok_for(dark: bool) -> &'static Tok`, `crate::theme::light()`, `crate::theme::dark()` are also exposed for `rune::memo` closures that take `dark: bool` instead of `cx`.
  - Uses `std::sync::OnceLock<Tok>` internally so `build_light()`/`build_dark()` call Rune's native constructors (`rune::Color::srgb`, `rune::Color::srgba`, `rune::Color::srgb_u8(...).alpha(...)`, `rune::oklch`, `rune::oklcha`, `rune::Color::from_oklab`), since `Color::srgb` / `oklch` are non-`const` functions in Rune.
- **`Tok` fields (137 total: 116 `Color`, 18 `f32`, 3 `Family`)**:
  - Every `:root` and `.dark` CSS custom property from `styles.css` (snake_cased without `--`), including all base palette (`bg_page`, `bg_layer_1..3`, `fg_*`, `border_*`, `status_*`), `share_amber`, `sidebar`, `project_*` (10 mineral hues), `dash_link`, `chart_1..8`, `ansi_*` (16 ANSI tokens), shadcn aliases (`background`, `foreground`, `card`, `popover`, `primary`, `secondary`, `muted`, `muted_foreground`, `accent`, `destructive`, `border`, `input`, `ring`, `sidebar_*`), `radius` (`12.0`), `safe_*` (`0.0`), and `composer_fade_*`.
  - Every `@theme inline` `--color-*` alias stripped of `--color-` so Tailwind utilities map 1-to-1: `layer_1`, `layer_2`, `layer_3`, `elevated`, `danger`, `danger_bg`, `danger_border`, `info`, `info_bg`, `info_border`, `success`, `success_bg`, `success_border`, `warning`, `warning_bg`, `warning_border`.
  - `@theme inline` radii: `radius_sm` (`8.0`), `radius_md` (`10.0`), `radius_lg` (`12.0`), `radius_xl` (`16.0`), plus `pub mod radius::{SM, MD, LG, XL, FULL}`.
  - `@theme` font handles on `Tok` (`font_sans`, `font_serif`, `font_mono`) and `crate::theme::font::{SANS, MONO, SERIF, INTER, FAMILIES, FONTS}`.
  - Opt-in Liquid Glass tunables from `@import "./styles/liquid-glass.css"` (`lg_base`, `lg_opaque_backdrop`, `lg_titlebar_h`, `lg_alpha_*`, `lg_blur_overlay`, `lg_composer_base`, `lg_overlay_base`, `lg_hairline`, `lg_composer_border`, `lg_composer_border_focus`, `lg_pill`, `lg_scrim`, `lg_tooltip_bg`, `lg_tooltip_fg`). Liquid Glass overrides of `--sidebar-accent`/`--sidebar-border`/`--accent` are intentionally NOT applied to the default `:root`/`.dark` tokens.
  - 6 non-color/non-f32 CSS shorthand vars (`--lg-composer-rim`, `--lg-composer-rim-focus`, `--lg-overlay-rim`, `--lg-shadow-composer`, `--lg-shadow-overlay`, `--lg-shadow-dialog`) are omitted from `Tok` (gradients/shadows are constructed via Rune's `El::border_linear_gradient` / `El::shadow`).
- **Type ramp helpers**:
  - `rune::TextStyle` takes `(size, weight)` in `TextStyle::new` and has no `.weight(..)` builder method. Therefore the type ramp helpers take `weight: f32`:
    - `text_xs(weight)` → `12.0 / 16.0`
    - `text_sm(weight)` → `14.0 / 20.0`
    - `text_base(weight)` → `16.0 / 24.0`
    - `text_lg(weight)` → `18.0 / 28.0`
    - `text_xl(weight)` → `20.0 / 28.0`
    - `text_2xl(weight)` → `24.0 / 32.0`
    - `text_3xl(weight)` → `30.0 / 36.0`
    - `text_px(size, line_height, weight)` for arbitrary Tailwind sizes (`text-[11px]`, `text-[13px]`, etc.)
    - `text_xs_mono(weight)`, `text_sm_mono(weight)`, `text_base_mono(weight)`, `text_lg_mono(weight)`
  - Weight constants: `theme::weight::{NORMAL, MEDIUM, SEMIBOLD, BOLD}` (`400.0`, `500.0`, `600.0`, `700.0`).
  - Spacing helper: `theme::SPACING` (`4.0`) and `theme::sp(units)`.
  - Project colour helper: `theme::project_color(t, key)` (resolves mineral + legacy keys from `lib/project-style.ts` with fallback to `t.fg_tertiary`).
  - Brand pen constant: `theme::mark_pen()` (`#8f2f1f`, constant in both light and dark per `Mark.tsx`).

## `crate::icons` seam & decisions

- **Rendering mechanism**: Uses Rune's native static SVG icon engine (`rune::Icon` + `rune::icon(&raw::..., size).color(color)`).
  - Every Lucide icon is emitted as a `pub static` in `crate::icons::raw` with `view: 24.0` and `<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">...</g>`.
  - Rune's monochrome icon rasterizer natively handles all 7 Lucide SVG primitives (`path`, `circle`, `ellipse`, `line`, `polyline`, `polygon`, `rect`), preserves per-element `fill="currentColor"` dots (e.g. `images`, `key-round`, `palette`), scales `stroke-width` proportionally with `size / 24.0`, caches bitmaps in the glyph atlas, and sets `RoleTag::ICON`.
  - Callers needing custom stroke widths (e.g. `strokeWidth={1.75}`) can chain `.icon_stroke_scale(1.75 / 2.0)` on the returned `rune::El`; callers spinning `loader_2` can chain `.icon_rotation(rad)`.
- **Coverage**: 187 unique Lucide icons → 200 functions covering every `lucide-react` import across `components/chat/`, `components/ui/`, `components/Mark.tsx`, `components/sidebar/`, `components/link/`, `lib/project-style.ts`, `lib/nav.ts`, `App.tsx`, and `main.tsx`.
- **Alias & keyword handling**:
  - Aliases are resolved via `lucide-react/dist/esm/lucide-react.mjs` (`Loader2` → `loader_2` sharing `raw::LOADER_CIRCLE`, `AlertCircle` → `alert_circle` sharing `raw::CIRCLE_ALERT`, `CheckCircle2` → `check_circle_2` sharing `raw::CIRCLE_CHECK`, `ChevronDownIcon` → `chevron_down_icon`, `PanelLeftIcon` → both `panel_left_icon` and `panel_left`, etc.).
  - `Box` is a Rust keyword → exposed as `icons::r#box(size, color)` and unescaped alias `icons::box_icon(size, color)`.
  - `gen_icons.py` checks `crates/desktop/ui/node_modules/lucide-react` first and falls back to the main git worktree's `node_modules` via `git rev-parse --git-common-dir` (since worktrees do not duplicate `node_modules`).
- **Additional helpers in `crate::icons`**:
  - `icons::theta_glyph(size, color)` — static resting pose of the one-colour 24×24 `ThetaGlyph` from `components/Mark.tsx` (expressed via `fill-rule="evenodd"` crescent + `fill-opacity="0.55"` reed-pen bar).
  - `icons::project_icon(name, size, color)` — allow-listed 24-icon lookup matching `lib/project-style.ts`'s `iconFor`.
  - `icons::{COMPOSER_ICON_BOX, COMPOSER_ICON_BOX_COMPACT, COMPOSER_ICON_SIZE, COMPOSER_ICON_STROKE}` from `components/chat/composer-icons.ts`.

## Non-Lucide inline SVGs noted for other lanes

- **`new-chat` lane**:
  - `components/Mark.tsx`: `Mark` (two-colour crescent + `#8f2f1f` pen bar; use `theme::mark_pen()`), `EclipseMark` (animated eclipse shadow disc), `SendMark` (pulse/arrive animations), and animated `ThetaGlyph` (`animate = true`). Static resting `ThetaGlyph` is available via `icons::theta_glyph`.
  - `components/sidebar/harnessGlyph.tsx`: custom 24×24 line marks for harnesses (`omp`, `claude`, `opencode`, `codex`, `antigravity`, and ACP catalog harnesses + monograms) used by `HarnessCards.tsx`.
- **`meta` lane**:
  - `components/chat/ComposerMeta.tsx` (`ContextRing`): dynamic circular progress ring (`pct` 0–100, `r=8` on 24×24 grid, background opacity `0.28`, clockwise from 12 o'clock) — draw dynamically with `rune::Shape` / `canvas` (or `StrokeStyle` / arc path).
- **`pickers` lane**:
  - `components/chat/ModeInfo.tsx`: 3 custom `250×120` mode illustration diagrams (Chat / Agents / Workflows) — bespoke illustrations, not icons.

## Open items / assumptions for integrator

- **Type ramp signature**: Other lanes assuming zero-arg `theme::text_xs()` vs weight-arg `theme::text_xs(weight: f32)` may need a trivial signature reconciliation during integration (because `rune::TextStyle` has no `.weight(..)` builder method, `weight: f32` was chosen as the parameter).
- **Crate dependencies**: No new third-party crates needed beyond `rune`; `Cargo.toml` only needs `features = ["woff2"]` added to `rune` to load the bundled `.woff2` fonts on native targets.
- **No build/compile was run** per lane rules; both generated Rust files were statically verified with Python (balanced delimiters, zero NaN/Inf, zero unresolved `var()`, 1-to-1 `Tok` field parity, valid XML in all 188 `Icon` bodies, valid `wOF2` headers in all 4 font files).
