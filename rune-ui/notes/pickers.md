# Lane Notes: `pickers`

Port of the new-chat selectors into `rune-ui/src/new_chat/pickers/`.

## Files Written

| File | Source(s) Ported |
|---|---|
| `src/new_chat/pickers/mod.rs` | `NewChatPane.tsx` state, default resolution, RPC fetches, event refresh, `NewChatSelection` (`DraftCreate` in `Composer.tsx` + `useDraftTarget`) |
| `src/new_chat/pickers/requirements.rs` | `components/chat/requirements.ts` |
| `src/new_chat/pickers/defaults.rs` | `lib/{memoryDefaults,peer-sync,sessionCaps,lens,private}.ts`, `components/projects/list.ts`, `components/profiles/format.ts`, `NewChatPane.tsx` default-project & formatting helpers |
| `src/new_chat/pickers/icon_picker_menu.rs` | `IconPickerMenu`, `PickerLabel`, `PickerItem`, `PickerSeparator`, `ICON_PICKER_BTN`, `MENU_HEADER`, `ROW_SEP` in `NewChatPane.tsx` |
| `src/new_chat/pickers/mode_picker.rs` | `components/chat/ModePicker.tsx` |
| `src/new_chat/pickers/mode_info.rs` | `components/chat/ModeInfo.tsx` (including vector `Shape` ports of `EpochsDiagram`, `FractalDiagram`, `LogDiagram`) |
| `src/new_chat/pickers/project_style.rs` | `lib/project-style.ts` + `components/sidebar/ProjectStyle.tsx` (`ProjectIcon`, `ProjectIconPicker`, `ProjectColorPicker`, `ProjectChipPreview`, `ProjectStyleDialog`) |
| `src/new_chat/pickers/project_picker.rs` | `NewChatProjectMenu` in `NewChatPane.tsx` |
| `src/new_chat/pickers/project_create_dialog.rs` | `NewProjectDialog` in `NewChatPane.tsx` |
| `src/new_chat/pickers/harness_glyph.rs` | `components/sidebar/harnessGlyph.tsx` + `Mark.tsx` (`ThetaGlyph`) |
| `src/new_chat/pickers/harness_picker.rs` | `NewChatHarnessMenu`, `harnessRows`, `pickHarness` in `NewChatPane.tsx` |
| `src/new_chat/pickers/browse_dialog.rs` | `BrowseDialog` in `NewChatPane.tsx` |
| `src/new_chat/pickers/machine_picker.rs` | `NewChatMachineMenu`, `NewChatFolderMenu`, `MachineRow`, `CLASS`, `machineRows`, `syncingTargetNote`, `vanishedTarget`, `pickMachine` in `NewChatPane.tsx` |
| `src/new_chat/pickers/new_chat_profile_menu.rs` | `NewChatProfileMenu`, `profileChipLabel`, `toggleProfileSelection`, `buildStackedMeasureProfile` in `NewChatPane.tsx` + `components/profiles/stack.ts` |
| `src/new_chat/pickers/private_toggle.rs` | `PrivateToggle`, `SyncingNote`, `PrivateNotice`, and full `CreateOptions` bar assembly in `NewChatPane.tsx` |

## Crate Dependencies

No additional crates required beyond what `rune-ui/Cargo.toml` already includes (`rune`, `serde`, `serde_json`, `std`).

## Assumptions About Other Lanes

### 1. `wire` lane (`src/wire/methods.rs`, `src/wire/types.rs`, `src/wire/mod.rs`)

- **Methods imported from `crate::wire::methods`** (UpperCamel of OpenRPC method names, positional tuple `Params`):
  - `ProjectsList` — `()` → `Vec<Project>`
  - `ListSessions` — `()` → `Vec<SessionSummary>`
  - `ListProjectStyles` — `()` → `Vec<ProjectStyle>`
  - `ProjectCreate` — `(String, Option<String>, Option<String>, Option<String>, Option<BTreeMap<String, String>>, Option<String>)` → `Project` (6 positional params: `name, description, icon, color, metadata, key`)
  - `SetProjectStyle` — `(String, Option<String>, Option<String>)` → `()` (or `Option<()>`; callback ignores `Ok(_)`)
  - `ProfilesList` — `()` → `Vec<ProfileSummary>`
  - `ProfileMeasure` — `(Profile,)` → `ProfileMeasureResult`
  - `MeshStatus` (imported as `MeshStatusMethod`) — `()` → `MeshStatus`
  - `SessionsSync` — `()` → `Vec<PeerSync>`
  - `ListAcp` — `(bool,)` → `Vec<EntryInfo>`
  - `EngineCall` — `(String, String, serde_json::Value)` → `serde_json::Value`
  - `PathComplete` — `(Option<SessionId>, String, uint, Option<String>)` → `PathCompletion` (passes `input.len() as _` for `cursor` so `usize`/`u64`/`u32` all coerce cleanly)
  - `MemoryDefaultsGet` — `()` → `MemoryDefaults`
  - `EndlessSettingsGet` — `()` → `EndlessConfig`
  - `TitleModel` — `()` → `Option<ModelInfo>`
  - `WorkspacesList` — `(Option<bool>,)` → `Vec<Workspace>`
  - `WorkspaceFocus` — `(Option<String>, Option<String>)` → `()`

- **Potential schema-name collisions in `crate::wire::types`** (check `src/wire/NAMES.md` during integration):
  In `openrpc-v1.json`, the following types appear under more than one owner and may have been prefixed by `gen_wire.py` with their owner (`Agent*` / `Nodes*`):
  - `MemoryMode` (owners: `agent`, `meeting`, `roster`, `sessionsync`) — may be `AgentMemoryMode`; variants assumed `Epochs`, `Fractal`, `Log` (derives `Copy, Clone, PartialEq, Eq`)
  - `Profile` (owners: `agent`, `meeting`, `roster`) — may be `AgentProfile`; fields used: `name`, `description`, `tools`, `mcp_servers`, `skills`, `prompt_sections`, `builtin_tools`, `mcp_tools`, `mcp_tool_allow`, `mcp_tool_deny`, `prompt_sections_include`, `prompt_sections_exclude`, `skills_include`, `skills_exclude`
  - `GroupState` (owners: `agent`, `roster`) — may be `AgentGroupState`; variants assumed `All`, `Selected`, `Off`
  - `ModelInfo` (owners: `agent`, `roster`) — may be `AgentModelInfo`; fields used: `id`, `name`
  - `PeerPath` (owners: `a2a`, `nodes`) — may be `NodesPeerPath`; variants assumed `Direct`, `Relay`, `Unknown`
  - `EngineClass` (owner: `nodes`) — variants assumed `Desktop`, `Laptop`, `Server`, `Phone`, `Tablet`
  - `MeshStatus` (owner: `nodes`) — fields used: `self_id`, `self_name`, `self_class`, `self_repos`, `peers` (`id`, `name`, `class`, `online`, `last_seen`, `path`, `repos`)
  - `PeerSync` (owner: `sessionsync`) — fields used: `peer`, `last_sync_at`, `backfill_pending`, `backfill_total`, `in_flight`
  - `EntryInfo` (owner: `agent`) — fields used: `key`, `label`, `command`, `available`, `version`, `source`
  - `ProfileSummary` (owner: `agent`) — fields used: `name`, `description`, `token_size`, `everything_size`, `tools`, `mcp_servers`, `skills`, `prompt_sections`, `builtin_tools`, `mcp_tools`, `mcp_tool_allow`, `mcp_tool_deny`, `prompt_sections_include`, `prompt_sections_exclude`, `skills_include`, `skills_exclude`
  - `ProfileMeasureResult` (owner: `agent`) — fields used: `token_size`, `everything_size`
  - `Project` (owner: `agent`) — fields used: `name`, `status` (compared as string or enum — see `defaults.rs::archived_project_names` / `merge_active_project_names` which match `p.status == "archived"`; if `status` is an enum `ProjectStatus::Archived`, adjust that one comparison)
  - `ProjectStyle` (owner: `agent`) — fields used: `name`, `icon`, `color`
  - `SessionSummary` (owner: `agent`) — field used: `project: Option<String>`
  - `Workspace` (owner: `agent`) — fields used: `id`, `name`, `projects`, `last_project`, `order`, `archived`
  - `MemoryDefaults` (owner: `agent`) — fields used: `loose: MemoryMode`, `group: MemoryMode`
  - `EndlessConfig` (owner: `agent`) — fields used: `enabled: bool`, `mode: Option<MemoryMode>`
  - `PathCompletion` (owner: `agent`) — fields used: `token_start`, `token_end`, `candidates` (`display`, `insert`, `is_dir`)

- **`crate::wire::Event`**: Assumed to implement `serde::Serialize` (as well as `Deserialize`) so `pickers::on_event` can inspect `type`/`event.type`/`topic` via `serde_json::to_value(ev)` without hard-coding the generated `Event` enum shape. If `Event` does not derive `Serialize`, either add `Serialize` to `Event` or match `Event` variants directly in `pickers::on_event`.

### 2. `rpc` lane (`src/rpc/`)

- `s.rpc.call::<M>(params, move |s: &mut State, res: Result<M::Result, RpcError>, tx: &mut Tx| { ... })`
- `s.rpc.fire::<M>(params)`
- `RpcError: std::fmt::Display` (used via `err.to_string()` for dialog/query error messages and checking `"Method not found"` / `"-32601"` for legacy capability fallback).

### 3. `theme` & `icons` lane (`src/theme.rs`, `src/icons.rs`)

- **`crate::theme::tok(cx) -> &'static Tok`**: All referenced `Tok` fields match CSS custom properties in `crates/desktop/ui/src/styles.css` verbatim (snake_cased without `--`):
  - `accent`, `accent_foreground`, `bg_layer_1`, `bg_layer_2`, `bg_layer_3`, `border`, `border_strong`, `border_subtle`, `chart_2`, `chart_3`, `chart_4`, `chart_5`, `fg_accent`, `fg_secondary`, `fg_tertiary`, `foreground`, `input`, `muted`, `popover_foreground`, `primary`, `primary_foreground`, `project_ochre`, `project_carnelian`, `project_malachite`, `project_faience`, `project_lapis`, `project_nile`, `project_umber`, `project_slate`, `project_sand`, `project_plum`, `radius`, `ring`, `status_danger_fg`, `status_success_fg`, `status_warning_bg`, `status_warning_border`, `status_warning_fg`.
  - No raw color literals appear anywhere in `pickers/` (only `Color::TRANSPARENT` and `Tok` fields with `.alpha(..)`).
- **`crate::icons::<name>(size: f32, color: rune::Color) -> rune::El`**:
  - **Rust keyword note**: Lucide `Box` (imported in `NewChatPane.tsx` for the Node/machine picker) is a Rust reserved keyword; called as `icons::box_icon(16.0, color)`. If `gen_icons.py` emitted `r#box` instead, update the single call in `machine_picker.rs:231`.
  - **Project icons from `lib/project-style.ts`**: All 24 allow-listed project icons are called in `project_style.rs` (`folder`, `briefcase`, `code`, `terminal`, `bug`, `database`, `server`, `cloud`, `globe`, `book`, `file_text`, `message_square`, `mic`, `music`, `camera`, `heart`, `star`, `flag`, `zap`, `rocket`, `wrench`, `flask_conical`, `shield`, `house`). `CONTRACT.md` notes `gen_icons.py` scans `components/chat/`, `components/ui/`, `Mark.tsx`, `components/sidebar/` — ensure `gen_icons.py` also includes `lib/project-style.ts` so all 24 icon functions exist in `src/icons.rs`.
  - Other icons used: `check`, `chevron_down`, `cpu`, `hat_glasses`, `info`, `layers`, `loader_2`, `plus`, `pyramid`.

### 4. `ui` lane (`src/ui/`)

Assumed primitive signatures (matching `CONTRACT.md` §Primitives):
- `s.ui.is_open(key: &str) -> bool`
- `s.ui.toggle(key: &str)`
- `s.ui.close(key: &str)`
- `ui::button(cx: &mut Cx<State>, child: El, variant: ButtonVariant, size: ButtonSize) -> El`
  - `ButtonVariant::{Default, Ghost, Outline}`
  - `ButtonSize::{Default, Sm}`
- `ui::dropdown_menu(cx: &mut Cx<State>, key: &str, open: bool, trigger: El, content: El) -> El`
- `ui::tooltip(cx: &mut Cx<State>, key: impl Into<String>, trigger: El, text: impl Into<String>) -> El`
- `ui::switch(cx: &mut Cx<State>, key: &str, on: bool) -> El`
- `ui::input(cx: &mut Cx<State>, key: &str, edit: &TextEdit, placeholder: &str) -> El`
- `ui::dialog(cx: &mut Cx<State>, key: &str, open: bool, content: El) -> El`

If any `ui` primitive omits `cx` (or takes `s` / different argument order), each call site is cleanly isolated (11 call sites total across `icon_picker_menu.rs`, `machine_picker.rs`, `private_toggle.rs`, `browse_dialog.rs`, `project_create_dialog.rs`, `project_style.rs`).

### 5. `new-chat`, `composer`, `meta`, and `app` lanes

- **`new-chat` placement**: Both the 5 required individual entry points (`mode_picker`, `mode_info`, `new_chat_profile_menu`, `machine_picker`, `project_picker`) and the complete composed options bar (`create_options`, plus `harness_picker`, `private_toggle`, `syncing_note`, `private_notice`, `project_create_dialog`, `browse_dialog`) are exported from `crate::new_chat::pickers`. `new_chat` can either call `pickers::create_options(s, cx)` directly or place the individual widgets plus `pickers::mode_info`, `pickers::syncing_note`, and `pickers::private_notice`.
- **`composer` consumption**: `s.pickers.selection() -> NewChatSelection` returns every field of `DraftCreate` (`private`, `view`, `project`, `memory`, `harness`, `environments`, `profiles`) plus `effective_mode`, `engine`, `cwd`, and `waiting_reason`.
- **`meta` reset on machine/harness change**: In `NewChatPane.tsx`, switching machine (`pickMachine`) or external harness (`pickHarness`) also clears any explicit model/effort pick in `ComposerMeta`. `pickers` does not mutate `s.meta` directly because `MetaState`'s reset method name is owned by the `meta` lane; the integrator can wire `s.meta.reset_pick()` (or equivalent) inside `pick_machine` (`machine_picker.rs:182`) and `pick_harness` (`harness_picker.rs:78`).

## Open Items

1. **"Edit profiles…" navigation** (`new_chat_profile_menu.rs`): The footer action closes the profile menu; navigating to Settings → Profiles is deferred until the Settings route is ported (surface 1 only has `Route::NewChat | Route::Session(String)`).
2. **`meta` model-pick reset on machine/harness switch**: Hook up `meta` lane's reset helper inside `machine_picker::pick_machine` and `harness_picker::pick_harness` once `MetaState` exposes it.
3. **Mobile `PickerBottomSheet`**: `NewChatPane.tsx` switches `IconPickerMenu` to a mobile bottom sheet on `< 640px` touch viewports (`useIsMobile`). This desktop Rune port uses anchored `ui::dropdown_menu` consistently.
4. **Live `now_ms` tick for `age(last_seen)`**: `s.pickers.now_ms` refreshes on `start`, `mesh_status`, `sessions_sync`, and `on_event`. If a periodic 30s relative-time refresh is desired while idle on NewChat, `app` can update `s.pickers.now_ms = pickers::now_epoch_ms()`.
5. **`Project.status` type**: `defaults.rs` checks `p.status == "archived"`. If `gen_wire.py` generates `ProjectStatus` as an enum instead of `String`, update those two comparisons in `defaults.rs`.
6. **External capability probes**: `PickerCapabilities` defaults to all-supported (`true`) and dynamically downgrades `profiles_supported`, `log_supported`, and `endless_supported` on `-32601` / `"Method not found"` errors. Once `rpc` exposes server `OpenRPC` method discovery (`hasMethod`), `app` or `pickers::start` can initialize `s.pickers.capabilities` directly via `requirements::Requirements`.
