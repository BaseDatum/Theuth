# theuth → Rune port: lane contract (surface 1: RPC client, new chat view, composer)

The source of truth for the look is the Tauri/React app in this same worktree: `../crates/desktop/ui/src`.
The port must look EXACTLY like it. This file defines who owns what and the seams between lanes.
Lanes write code in parallel and **nobody compiles**; an integrator builds it afterwards, so code to
these seams precisely and write every assumption you made about another lane into `notes/<lane>.md`.

## Required reading before writing any code (all lanes)
In the local Rune checkout `/Users/sky/Develop/misc/rune` (dev, 7e4a5140d):
1. `REACT.md` — the whole file. Its "React habits that bite" list is binding.
2. `crates/rune/README.md` and `ARCHITECTURE.md`.
3. `examples/react-port/` (`react/App.tsx`, `src/lib.rs`, `tests/port.rs`) — the pattern to copy.
4. `crates/rune-kit/` (README + the widget you need) before hand-rolling a widget; `examples/kit-gallery`.
Rune's own source is the API reference: grep `crates/rune/src` for a method before using it. Never invent an API.

## Parity rules (the owner's bar)
1. Never hand-pick a value that exists in the source. Colours, radii, font sizes, spacing come from
   `../crates/desktop/ui/src/styles.css` (via `crate::theme`) and from the exact Tailwind classes in the TSX
   (Tailwind v4 scale: spacing unit 4 px, `text-xs` 12/16, `text-sm` 14/20, `text-base` 16/24, `rounded-md`
   = `--radius` − 2 px, etc. — read the `@theme` block in styles.css for this app's overrides).
2. No colour literals outside `src/theme.rs`. Every element reads `crate::theme::tok(cx)`.
3. One React component → one Rust file, named after it in snake_case, in the lane's directory.
4. Never hide an affordance: every chip, chevron, tooltip, spinner, disabled state and empty state the
   React renders is ported, including hover/press styling (`.hover_fill`, `.press_fill`).
5. Icons only from `crate::icons` (generated from the app's own `lucide-react`), never font glyphs.

## Rune layout traps already paid for on this machine
- `el()` is a leaf box, not a flex container: containers are `col()`/`row()`/`grid()`.
- Text never shrinks or wraps by itself: in a `row()` give text `.truncate()` + `.grow(1.0).min_w(0.0)`;
  in a `col()` give it a width and `.wrap()`. A child at its parent's width inside a padded parent
  overruns by the padding — use the content width.
- No `mx_auto`: centre with `.items_center()` on the parent.
- A `.grow(1.0)` scroll area needs a bounded ancestor height and `.min_h(0.0)` on every column between.
- Never put `.window_drag()` on a whole header row — it swallows every press in it; only on empty spacer areas.
- Scope keys: `"composer/send"`, `"new-chat/mode-picker"`; keys are window-wide.
- Buttons ported from web `<button>` need `.press_on_return()`; shortcuts that must win while typing go in
  `.on_key_preview(..)`.

## Crate layout and ownership
`rune-ui/` is its own cargo workspace (empty `[workspace]`), path-depends on `../../../misc/rune/crates/rune`.

| Lane | Owns (create/edit only these) | Ports from |
|---|---|---|
| `wire` | `tools/gen_wire.py`, `src/wire/**` (generated) | `../crates/theuth/tests/fixtures/wire/openrpc-v1.json` |
| `rpc` | `src/rpc/**`, `src/live_check.rs` | `ui/src/rpc/{client,transport,discovery,topics}.ts`, `ui/src/lib/rpc.ts`, `ui/src/lib/engine-call.ts` |
| `theme` | `tools/gen_theme.py`, `tools/gen_icons.py`, `src/theme.rs`, `src/icons.rs`, `assets/fonts/**` | `ui/src/styles.css`, `ui/node_modules/lucide-react` |
| `ui` | `src/ui/**` | `ui/src/components/ui/{button,dropdown-menu,dialog,tooltip,switch,input,textarea,popover,responsive-popover,sheet,separator,badge,label,select,command}.tsx` |
| `new-chat` | `src/new_chat/*.rs` (not `pickers/`) | `NewChatPane.tsx` (pane layout), `Header.tsx`, `../Mark.tsx`, `../link/LinkFailure.tsx` banner, `HarnessCards.tsx` |
| `pickers` | `src/new_chat/pickers/**` | `NewChatPane.tsx` menus (profile, machine, project + create dialog), `ModePicker.tsx`, `ModeInfo.tsx`, `requirements.ts`, `sidebar/ProjectStyle.tsx` bits used |
| `composer` | `src/composer/*.rs` (not `attach/`, `slash/`) | `Composer.tsx`, `VoiceHold.tsx`, `composer-icons.ts` |
| `attach` | `src/composer/attach/**`, `src/composer/slash/**` | `Attachments.tsx`, `AttachChip.tsx`, `AttachPicker.tsx`, `slash.ts` |
| `meta` | `src/composer_meta/**` | `ComposerMeta.tsx`, `ModelMenu.tsx`, `ModelPicker.tsx`, `ModelCombobox.tsx`, `model-label.ts`, `ContextMeter.tsx`, `CostPill.tsx`, `ContextPicker.tsx` |
| `app` | `src/main.rs`, `src/app.rs`, `src/scenes.rs`, `tools/overflow.py`, `Cargo.toml` | `App.tsx`/`main.tsx` window chrome around the new-chat route |

(`ui/` = `../crates/desktop/ui/src`.) Each lane writes its own `mod.rs`. Every lane may write
`notes/<lane>.md`. Need a crate dependency? Do not edit `Cargo.toml`; list it in your notes.

## Seams

### App state (`app` lane, `src/app.rs`)
```rust
pub struct State {
    pub rpc: crate::rpc::Rpc,                       // cheap Clone handle
    pub conn: crate::rpc::ConnState,                // Connecting | Open | Reconnecting | Closed
    pub route: Route,                               // NewChat | Session(String)
    pub new_chat: crate::new_chat::NewChatState,
    pub pickers: crate::new_chat::pickers::PickersState,
    pub composer: crate::composer::ComposerState,
    pub attach: crate::composer::attach::AttachState,
    pub slash: crate::composer::slash::SlashState,
    pub meta: crate::composer_meta::MetaState,
    pub ui: crate::ui::UiState,                     // which menu/popover/dialog/tooltip is open, by key
}
pub enum Route { NewChat, Session(String) }
pub fn navigate(s: &mut State, to: Route, tx: &mut rune::Tx);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut rune::Tx); // fans out to lanes' on_event
```
Every lane-state struct implements `Default`. Each lane exposes, in its `mod.rs`:
- `pub fn start(s: &mut State)` — kick off its initial RPC fetches (called once from `on_ready`); may be empty.
- `pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut rune::Tx)` — may be empty.
A `Route::Session(id)` renders a placeholder for now (sessions are the next surface).

### Components
Every ported React component becomes `pub fn <snake_case_name>(s: &State, cx: &mut rune::Cx<State>, ..props) -> rune::El`
in a file of the same name. Known cross-lane calls (name exactly these):
- `crate::new_chat::new_chat_pane(s, cx)` — the whole route; `app` renders it.
- `crate::composer::composer(s, cx, ComposerMode::NewChat)` — `new_chat` embeds it where `<Composer>` sits.
- `crate::new_chat::pickers::{mode_picker, mode_info, new_chat_profile_menu, machine_picker, project_picker}(s, cx)` — `new_chat` places them.
- `crate::composer_meta::composer_meta(s, cx)` — `composer` embeds it where `<ComposerMeta>` sits.
- `crate::composer::attach::attachments(s, cx)`, `crate::composer::attach::attach_picker(s, cx)`,
  `crate::composer::slash::slash_menu(s, cx)` — `composer` embeds them.
- `crate::new_chat::pickers::NewChatSelection` (mirrors `DraftCreate` in Composer.tsx: mode, profiles,
  project, machine/engine, harness, …) and `s.pickers.selection() -> NewChatSelection`.
- `s.meta.selected_model() -> Option<String>` and `s.meta.selected_effort() -> Option<String>`.
- `s.attach.files() -> Vec<crate::wire::types::…>` (whatever `steer`'s `files` param type is).
- `ComposerMode` is defined in `crate::composer` (`NewChat` now; `Session(String)` later).

### Theme and icons (`theme` lane)
- `crate::theme::tok(cx) -> &'static Tok` picks light/dark by `cx.system_dark()`. `Tok` fields are the CSS
  custom properties of styles.css, snake_cased without `--` (`--muted-foreground` → `muted_foreground`,
  `--radius` → `radius` as f32), typed as Rune colours / f32. Every colour the TSX uses through a Tailwind
  class maps to a field this way (`text-muted-foreground` → `t.muted_foreground`).
- `crate::theme::font::{SANS, MONO}` and type ramp helpers `crate::theme::text_xs/sm/base/lg(..)` mirroring
  Tailwind sizes + line heights in the app's fonts.
- `crate::icons::<snake_case lucide name>(size: f32, color: rune::Color) -> rune::El` for every lucide icon
  imported anywhere under `ui/src/components/chat/`, `ui/src/components/ui/`, `ui/src/components/Mark.tsx`,
  `ui/src/components/sidebar/`. (`Loader2` → `icons::loader_2`, `ChevronDown` → `icons::chevron_down`.)

### Primitives (`ui` lane)
shadcn components as functions with the same names and props as the TSX (`button(label_or_children, ButtonVariant::Ghost, ButtonSize::Icon)`,
`dropdown_menu(key, open, trigger, items)`, `tooltip(key, trigger, text)`, `switch(key, on)`, `dialog(key, open, content)`, …).
Variants are enums named after the `cva` variant keys. Open/closed state lives in `s.ui` keyed by the element key.
Read the TSX for the exact classes; consumers rely on the names, the `ui` lane documents signatures at the top of each file.

### Wire and RPC (`wire`, `rpc` lanes)
- `crate::wire::Method` trait: `const NAME: &'static str; type Params: Serialize; type Result: DeserializeOwned;`
  one unit struct per OpenRPC method in `crate::wire::methods`, named UpperCamel of the method name
  (`new_session` → `NewSession`). `Params` is a tuple of the positional params (non-required → `Option<T>`).
- Schema types in `crate::wire::types`, named by the last dotted segment of the schema key
  (`method.agent.output.EntryInfo` → `EntryInfo`); on a collision, prefix the owner segment in UpperCamel
  (`AgentEntryInfo`). The generator writes the full name map to `src/wire/NAMES.md`.
- `crate::wire::Event` is the notification payload of `subscribe_events`.
- `crate::rpc::Rpc`:
  ```rust
  impl Rpc {
      pub fn call<M: Method>(&self, params: M::Params,
          done: impl FnOnce(&mut State, Result<M::Result, RpcError>, &mut Tx) + Send + 'static);
      pub fn fire<M: Method>(&self, params: M::Params);             // result ignored, still routed by id
      pub fn focus_session(&self, session: Option<String>);         // set_event_focus + subscribe_events, re-sent on every reconnect
  }
  ```
  `done` runs on the UI thread through `AppHandle::update`. Events reach `crate::app::on_event`.
  Connection: `ws://<listen>/?token=<token>&client=<tag>` from `~/.theuth/engine.json` (`listen`) and
  `~/.theuth/token`. Reconnect with backoff exactly as `client.ts`.
