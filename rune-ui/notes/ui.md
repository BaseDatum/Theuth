# Lane Notes: `ui` (`rune-ui/src/ui/**`)

## Crate Dependencies
- **None added.** Built directly on `rune` (already in `rune-ui/Cargo.toml`) using Rune's native portal (`El::portal` / `El::overlay_target` / `EscapeBand`), anchored overlay (`El::anchored_fit` / `El::anchored_rect_fit` / `El::anchored_backdrop`), modal focus trap (`El::modal_tx` / `El::on_escape` / `El::focus_return`), roving focus group + built-in typeahead (`El::focus_group` / `El::focus_highlight`), tooltip (`El::help` / `HelpLook`), and text editor (`text_input`) primitives. `rune-kit` is not required.

## Cross-Lane Seam Assumptions

### `app` lane (`crate::app::State`)
- `crate::app::State` has a public field `pub ui: crate::ui::UiState` (per `CONTRACT.md`).
- Recommended app root wiring in `app::view`:
  1. Call `crate::ui::configure_cx(cx);` once per view build to install the shadcn `HelpLook` (tooltips) and default 3 px focus ring (`ring-ring/50`).
  2. Wrap the window root `El` with `crate::ui::overlay_hosts(root)` so `OVERLAY_MODALS`, `OVERLAY_POPOVERS`, and `OVERLAY_TOOLTIPS` mount above all page content with explicit `EscapeBand::{MODAL, POPOVER, TOOLTIP}` precedence. (If omitted, Rune's `El::portal` still falls back to the window root layer automatically without panicking.)
- `crate::ui::start(&mut State)` and `crate::ui::on_event(&mut State, &crate::wire::Event, &mut Tx)` are provided as no-ops per `CONTRACT.md`.

### `theme` lane (`crate::theme`)
- `crate::theme::tok(cx: &Cx<State>) -> &'static Tok` (per `CONTRACT.md`).
- `Tok` fields referenced by `src/ui/**` (matching the `:root` shadcn CSS variables in `crates/desktop/ui/src/styles.css` lines 198–225):
  - `radius: f32` (`--radius`, `12.0`)
  - `background: rune::Color`
  - `foreground: rune::Color`
  - `popover: rune::Color`
  - `popover_foreground: rune::Color`
  - `primary: rune::Color`
  - `primary_foreground: rune::Color`
  - `secondary: rune::Color`
  - `secondary_foreground: rune::Color`
  - `muted_foreground: rune::Color`
  - `accent: rune::Color`
  - `accent_foreground: rune::Color`
  - `destructive: rune::Color`
  - `border: rune::Color`
  - `input: rune::Color`
  - `ring: rune::Color`
- `crate::theme::font::SANS` is assumed to be `rune::Family` (used in one centralized helper `text_style` in `src/ui/mod.rs`). If `theme` defines `SANS` as `&'static str` instead, update that single line to `Family::Named(crate::theme::font::SANS)`.
- All Tailwind opacity/shadow colors derive from `Tok` fields via `.alpha(..)` except `Color::TRANSPARENT` and `Color::BLACK.alpha(..)` for Tailwind's `bg-black/50` modal scrim and standard Tailwind `shadow-xs`/`shadow-md`/`shadow-lg` drop shadows (no hex/RGB color literals anywhere in `src/ui/**`).

### `icons` lane (`crate::icons`)
- Assumed function signature `pub fn <name>(size: f32, color: rune::Color) -> rune::El` (per `CONTRACT.md`).
- Lucide icon names referenced by `src/ui/**` (canonical base names, matching lucide-react's icon files and `components/chat/` imports):
  - `icons::check` (`CheckIcon` in `dropdown-menu.tsx`, `select.tsx`)
  - `icons::chevron_down` (`ChevronDownIcon` in `select.tsx`)
  - `icons::chevron_right` (`ChevronRightIcon` in `dropdown-menu.tsx`)
  - `icons::circle` (`CircleIcon` in `dropdown-menu.tsx`)
  - `icons::search` (`SearchIcon` in `command.tsx`)
  - `icons::x` (`XIcon` in `dialog.tsx`, `sheet.tsx`)
  - Note: `ChevronUpIcon` (`SelectScrollUpButton`) is not needed because Rune's `ScrollSpec` viewport scrolls smoothly with wheel/trackpad/keyboard without Radix's scroll-arrow buttons.

### Consumer lanes (`composer`, `meta`, `new-chat`, `pickers`, `attach`)
- Every file in `src/ui/` documents all public function, struct, and enum signatures in its top-of-file doc comment.
- All primitives are also re-exported from `crate::ui::*`.
- `Command` keeps its active highlighted item value in `s.ui.highlighted(cmd_key)`, directly replacing cmdk's `useCommandState((s) => s.value)` used in `ModelPicker.tsx` (e.g. `Alt+Enter` favorite toggle).
- `Popover` provides `popover_portal` + `PopoverAnchor::Key` / `PopoverAnchor::Rect` for triggerless anchored popovers like `AttachPicker`'s virtual-ref anchor.

## Intentional Desktop / Scope Notes & Open Items
- **No mobile / iOS touch chrome:** Per the lane brief, `responsive_popover` implements desktop behaviour only (portaled `Popover` with `side = Top`, `align = Start`, `side_offset = 8.0`, `aria-label = title`). `safe-chrome.tsx` iOS notch insets and `touch-rows.tsx` `pointer-coarse:min-h-11` mobile caps are omitted on desktop.
- **Field dictation mic (`dictation.tsx`):** `input.tsx` and `textarea.tsx` wrap inputs with `DictatedInput`/`DictatedTextarea` from `ui/dictation.tsx` (not owned by the `ui` lane; the composer opts out with `dictate={false}` anyway). `input` and `textarea` port the full shadcn field styles, `one_line` mode, and `textarea_scroll_box` without the dictation mic button.
- **Liquid Glass opt-in (`styles/liquid-glass.css`):** Default warm bone/soot tokens from `styles.css` are used; `html[data-glass="on"]` backdrop-blur overrides are not wired yet.
- **Select scroll buttons:** `SelectScrollUpButton` and `SelectScrollDownButton` are omitted because Rune's `ScrollSpec` viewport handles wheel/trackpad/keyboard scrolling natively.
- **Rust edition:** Uses `let`-chains (`if let ... && ...`), valid in `edition = "2024"` (`Cargo.toml`).
- **Not compiled:** Per hard rules, no `cargo check` / `rustc` was run; the integrator should verify compilation against the other parallel lanes' `theme`, `icons`, `wire`, and `app` modules.
