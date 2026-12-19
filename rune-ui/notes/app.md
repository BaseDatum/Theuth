# `app` lane notes

## Files written

| File | Lines | Purpose |
|---|---:|---|
| `rune-ui/src/main.rs` | 35 | All 11 lane `mod` declarations (`app`, `composer`, `composer_meta`, `icons`, `live_check`, `new_chat`, `rpc`, `scenes`, `theme`, `ui`, `wire`), `--live-check` CLI dispatch exiting with `live_check::run()`'s `i32` code, macOS GPU prewarm when not headless, and Rune `--scene/--snap/--tree` passthrough via `app::run()`. |
| `rune-ui/src/app.rs` | 402 | `State` and `Route` per `CONTRACT.md`, `navigate`, `on_event` fan-out across all 7 UI lanes, `start_lanes`, `setup`, `poll`, window chrome (`SystemMaterial::Sidebar` underlay + 90% vibrancy content tint on live macOS / opaque `t.background` in headless & reduced-transparency, 52 pt overlay titlebar band, 80 pt macOS traffic-light clearance, pinned background `.window_drag()` strip), `ui::configure_cx` + `ui::overlay_hosts`, `Route::NewChat` → `crate::new_chat::new_chat_pane(s, cx)`, themed `Route::Session(id)` placeholder, `AppSpec` wiring (fonts, families, min size, scenes), and `App::on_ready` RPC boot + lane startup. |
| `rune-ui/src/scenes.rs` | 199 | 5 headless fixture scenes (`new-chat`, `new-chat-dark`, `new-chat-typing`, `new-chat-offline`, `model-menu-open`) wired into `AppSpec::scenes` with deterministic fixture state (no live engine) and per-scene default theme helper (`default_theme_for_scene`). |
| `rune-ui/tools/overflow.py` | 330 | Tree JSON overflow checker for `theuth-rune --tree`: walks Rune's flat `elements` list (`path`, `rect`, `clips`, `role`, `exiting`), skips scroll/clip viewport children and exiting subtrees, checks overlay roles against the viewport and normal nodes against their nearest present ancestor, surfaces Rune's `overflow:` warnings, and exits non-zero on any violation. Tested via `python3` against hand-made JSON fixtures. |
| `rune-ui/Cargo.toml` | 14 | Enabled required `rune` features (`woff2`, `native-file-dialog`, `tooling`). No additional third-party crates were requested by any lane. |

## Window chrome & scope decisions

1. **Tauri window parity (`crates/desktop/tauri.conf.json` + `tauri.macos.conf.json`)**:
   - App ID: `"io.theuth.mac"` (`rune::set_app_id`).
   - Title: `"theuth"`; initial size: `(1200.0, 800.0)`; minimum size: `(720.0, 480.0)`.
   - macOS overlay titlebar: `Titlebar::new(52.0)` (matches `Header.tsx` `h-[52px]`, centers macOS traffic lights in the 52 pt band, enables `full_size_content` and `drag_regions`).
   - Window transparency & vibrancy: `WindowOptions::default().transparent(true)` + `WindowBackdrop::Blur` + root `SystemMaterial::Sidebar` (matching `window_glass.rs` `NSVisualEffectView` + `liquid-glass.css` `--lg-alpha-content: 90%` tint on live macOS, solid `t.background` in headless snapshots and reduced-transparency mode).
   - Top drag region: pinned 52 pt background strip (`app/titlebar-drag`) inset by `insets.leading.max(80.0)` on macOS (`pl-20` in `lib/sidebar-corner.ts`) and placed behind `app/route` so header buttons painted above it receive pointer clicks cleanly.
2. **Sidebar out of scope (surface 1)**:
   - Desktop sidebar (expanded and collapsed icon rail) is not ported in surface 1.
   - `State::default()` sets `new_chat.sidebar_open = false` so `new_chat::header` renders full-window exactly as the Tauri app does with the sidebar closed (80 pt macOS traffic-light clearance + top-left search trigger and sidebar toggle).
3. **`Route::Session(id)` placeholder**:
   - Renders a themed placeholder card with the session ID, live connection state, a 52 pt header bar with macOS traffic-light clearance, and `"New chat"` / `"Back to new chat"` buttons returning to `Route::NewChat`.
4. **Headless scene theme polarity (`scene_theme_argv`)**:
   - Headless Rune defaults to dark when `--theme` is omitted (`rune-devtools/.../run_pool.rs`). Because every lane reads `crate::theme::tok(cx)` (`cx.system_dark()`), `app::build_app()` inspects `--scene` when `--theme` is not explicitly provided and passes `--theme dark` for `new-chat-dark` and `--theme light` for the four light scenes (`new-chat`, `new-chat-typing`, `new-chat-offline`, `model-menu-open`). An explicit `--theme light|dark` CLI flag always takes precedence.

## `Cargo.toml` dependencies & features audited across lanes

Checked all landed `rune-ui/notes/*.md` (`attach.md`, `new-chat.md`, `rpc.md`, `theme.md`, `ui.md`, `wire.md`) and scanned every `^use ` across `rune-ui/src/`:
- Third-party crates used: `rune`, `serde`, `serde_json`, `tungstenite = "0.24"` (all already present in `Cargo.toml`; zero new crates needed).
- Added `rune` features:
  - `woff2`: required by `theme` (`theme::font::FONTS` bundles 4 `.woff2` files; off by default in `rune/Cargo.toml:221`).
  - `native-file-dialog`: required by `attach` (`Tx::open_files` / `FileDialogOptions`; off by default in `rune/Cargo.toml:154`).
  - `tooling`: enables `--scene`, `--snap`, and `--tree` in release builds as well as debug builds (`rune/Cargo.toml:131`).

## Assumptions & verified seams with other lanes

### Verified directly against landed files on disk
- **`rpc` & `live_check`** (`src/rpc/mod.rs`, `src/rpc/client.rs`, `src/live_check.rs`, `notes/rpc.md`):
  - `Rpc::default()`, `s.rpc.start(handle)`, `s.rpc.focus_session(Option<String>)`, `ConnState::{Connecting, Open, Reconnecting, Closed}`.
  - `live_check::run() -> i32`.
- **`theme`** (`src/theme.rs`, `notes/theme.md`):
  - `theme::tok(cx)`, `theme::font::{FONTS, FAMILIES}`, `theme::weight::{NORMAL, SEMIBOLD}`, `theme::text_lg(w)`, `theme::text_sm(w)`, `theme::text_sm_mono(w)`, `theme::text_xs(w)`.
- **`ui`** (`src/ui/mod.rs`, `src/ui/button.rs`, `notes/ui.md`):
  - `UiState`, `UiState::close_all()`, `configure_cx(cx)`, `overlay_hosts(root)`, `button(cx, label, variant, size)`, `ui::start`, `ui::on_event`.
- **`new-chat`** (`src/new_chat/mod.rs`, `src/new_chat/new_chat_pane.rs`, `src/new_chat/header.rs`, `notes/new-chat.md`):
  - `NewChatState`, `new_chat_pane(s, cx)`, `new_chat::start`, `new_chat::on_event`, `s.new_chat.{sidebar_open, sidebar_rail, endless_settings_loaded, memory_defaults, approvals}`.
- **`composer_meta`** (`src/composer_meta/mod.rs`, `src/composer_meta/model_menu.rs`, `src/composer_meta/money.rs`):
  - `MetaState`, `open_model_menu(bool)`, `close_model_menu()`, `close_context_menu()`, `fetch_for_session(s, id)`, `composer_meta::start`, `composer_meta::on_event`, `composer_meta::poll(s, money::now_ms())`.
- **`attach` & `slash`** (`src/composer/attach/mod.rs`, `src/composer/slash/mod.rs`, `notes/attach.md`):
  - `AttachState`, `SlashState`, `attach::{start, on_event}`, `slash::{start, on_event}`, `s.slash.skills`.
- **`wire`** (`src/wire/mod.rs`, `src/wire/types/agent.rs`, `notes/wire.md`):
  - `Event`, `ModelInfo`, `ApprovalsState`, `MemoryDefaults`, `MemoryMode`.

### Assumed (lanes whose `mod.rs` / `notes/*.md` had not landed at time of writing)
- **`composer` (`src/composer/mod.rs`)**:
  - Exposes `pub mod attach;`, `pub mod slash;`, `pub struct ComposerState` (`Default`) with `pub input: rune::TextEdit` (already referenced by `attach/attach_picker.rs` and `slash/mod.rs`), `pub fn start(s: &mut State)`, and `pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx)`.
  - Text editor element carries `.key("composer/input")` (used by `rune::scene_focus("composer/input", false)` in `new-chat-typing` and by `slash/mod.rs`).
- **`pickers` (`src/new_chat/pickers/mod.rs`)**:
  - Exposes `pub struct PickersState` (`Default`), `pub fn start(s: &mut State)`, and `pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx)`.

## Open items for integration

1. **Composer `poll` hook**: `src/composer/voice_hold.rs` defines `VoiceHoldState::poll(&mut self, now: f64, tx: &mut Tx) -> bool`. Once `src/composer/mod.rs` lands, if it exposes `crate::composer::poll(s, now, tx) -> bool`, OR it into `app::poll` alongside `composer_meta::poll`.
2. **Final `Cargo.toml` check for remaining lanes**: When `notes/composer.md`, `notes/meta.md`, and `notes/pickers.md` land, check if any of those three requested an additional crate dependency or `rune` feature (a full scan of all currently landed `.rs` files in `rune-ui/src/` showed zero extra crates beyond `rune`, `serde`, `serde_json`, `tungstenite`).
3. **Foreground reconnect hook**: `rpc::Rpc::on_foreground()` is implemented in `rpc/client.rs`; if desired in a later pass, hook window activation events to `s.rpc.on_foreground()` to match `client.ts`'s `#foreground` probe.
4. **Build & smoke verification**: Per hard rules, no `cargo` / `rustc` command was executed in this lane; the integrator should build `rune-ui/`, run `--live-check`, render all 5 `--scene` snapshots (`--snap` + `--tree`), and run `python3 rune-ui/tools/overflow.py` on each tree dump.
