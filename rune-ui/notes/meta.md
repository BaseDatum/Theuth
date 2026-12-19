# Lane Notes: `meta`

Owned directory: `rune-ui/src/composer_meta/**`

## Crate Dependencies

None beyond `rune-ui/Cargo.toml` (`rune`, `serde`, `serde_json`). All formatting, timestamps (`std::time::SystemTime`), nanos money math (`i128`), and vector shapes (`rune::Shape`) use only `std` + `rune` + `serde_json`.

## Assumptions About Other Lanes

### 1. `app` lane (`crate::app`)
- `State` embeds `pub meta: crate::composer_meta::MetaState`, `pub rpc: crate::rpc::Rpc`, `pub conn: crate::rpc::ConnState`, `pub route: crate::app::Route`.
- `Route` has variants `Route::NewChat` and `Route::Session(String)`.
- Lifecycle hooks called by `app`:
  - `crate::composer_meta::start(s: &mut State)` called once from `on_ready`.
  - `crate::composer_meta::on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut rune::Tx)` called from `crate::app::on_event`.
  - `crate::composer_meta::poll(s: &mut State, now_ms: u64) -> bool` called from `app`'s frame poll loop so the two-tap Clear arming automatically disarms after `CLEAR_CONFIRM_MS` (4000 ms). Returns `true` only when visible state actually changes.
  - When navigating to `Route::Session(id)`, `app` should call `crate::composer_meta::fetch_for_session(s, id)` so session cost, approvals, always-ask, advisor, knowledge harvester, memory, and ACP harness options load.

### 2. `composer` & `pickers` lanes (`crate::composer`, `crate::new_chat::pickers`)
- `composer` embeds:
  - `crate::composer_meta::composer_meta(s, cx)` inside the top of the composer box (above the input).
  - `crate::composer_meta::composer_model(s, cx, ComposerModelProps::default())` on the composer toolbar (left of talk/mic/send). Its measured slot key is `"composer-meta/model-slot"`.
  - `crate::composer_meta::context_button(s, cx)` and `crate::composer_meta::approval_shield(s, cx)` on the composer toolbar (left side, after the MCP button).
  - `crate::composer_meta::context_picker(s, cx)` and `crate::composer_meta::cost_dialog(s, cx, session)` as modal overlays mounted once in the composer / active route.
- New-chat model stability (`Composer.new-chat-model.test.ts`):
  - `s.meta.selected_model() -> Option<String>` and `s.meta.selected_effort() -> Option<String>` return the explicit draft pick (`None` = engine default).
  - `composer` must NOT clear `s.meta.draft_pick` before navigation completes. On first send:
    1. Read `let model = s.meta.selected_model(); let effort = s.meta.selected_effort();`.
    2. Create session with `model` / `effort` (plus `s.meta.draft_approvals_override`, `s.meta.draft_advisor`, `s.meta.draft_knowledge_harvester` if set).
    3. Call `s.meta.seed_session_model(new_session_id, model, effort)` before navigating so the mounted session immediately shows the chosen model/effort without flashing the engine default.
    4. Call `s.meta.spend_draft_pick()` AFTER navigation to `Route::Session(new_session_id)` completes.
  - When `s.pickers.selection()` changes target harness/engine/private flag on `Route::NewChat`, call `s.meta.sync_draft_target(harness, engine, private)` (and `crate::composer_meta::fetch_for_engine(s, engine)` if the target engine changed).
  - While voice recording is active, set `s.meta.voice_recording = true` so `composer_meta` preserves its 12 px height invisibly without jumping the composer box.
  - Slash commands (`/model`, `/effort`, `/advisor`, `/shake`) can call `s.meta.open_model_menu(advisor)` or `crate::composer_meta::open_context_picker(s, session, word, targets, expected_revision)`.

### 3. `rpc` lane (`crate::rpc`)
- `Rpc::call<M: Method>(&self, params: M::Params, done: impl FnOnce(&mut State, Result<M::Result, RpcError>, &mut Tx) + Send + 'static)` matches `CONTRACT.md`.
- `RpcError` implements `std::fmt::Display` (`err.to_string()`).
- `ConnState` implements `PartialEq` with variant `ConnState::Open`.

### 4. `wire` lane (`crate::wire`)
- `crate::wire::Event` derives `serde::Serialize` (used by `on_event` via `serde_json::to_value(ev)` so `meta` stays decoupled from how `wire` structures topic/event wrappers while inspecting `type` and payload fields). If `Event` wraps `{ topic, event }` rather than flat `{ type, ... }`, the integrator should unwrap one level at the top of `meta::on_event`.
- Methods used in `crate::wire::methods` (positional `Params` tuples matching `openrpc-v1.json`):
  - `AdvisorStatus((String,)) -> AdvisorStatus`
  - `Compact((String, Option<CompactStyle>)) -> u32`
  - `ContextItems((String,)) -> ContextSnapshot`
  - `EndlessSettingsGet(()) -> EndlessConfig`
  - `GetAlwaysAsk((Option<String>,)) -> AlwaysAskState`
  - `GetApprovals((Option<String>,)) -> ApprovalsState`
  - `HarnessOptions((String,)) -> Vec<ConfigOption>`
  - `Info(()) -> Info`
  - `KnowledgeHarvesterModel(()) -> Option<ModelInfo>`
  - `ListLogins(()) -> Vec<LoginInfo>`
  - `ListModels((Option<String>,)) -> Vec<ModelInfo>`
  - `ListProviders(()) -> Vec<ProviderInfo>`
  - `LogIndexStatus(()) -> LogIndexStatus`
  - `RemoveContext((String, String, Vec<ContextTarget>)) -> ContextRemoval`
  - `ResumeChild((String,)) -> ChildResumed`
  - `SessionCost((String,)) -> SessionCost`
  - `SessionKnowledgeHarvester((String,)) -> SessionKnowledgeHarvester`
  - `SessionMemory((String,)) -> SessionMemory`
  - `SetAdvisor((String, Option<String>, Option<String>)) -> AdvisorStatus`
  - `SetApprovals((Option<String>, bool, Option<bool>)) -> ApprovalsState`
  - `SetEffort((Option<String>, Option<String>, Option<bool>)) -> ()`
  - `SetHarnessOption((String, String, String)) -> SetOptionResult`
  - `SetModel((Option<String>, String, Option<bool>)) -> ModelInfo`
  - `SetModelFavorite((String, bool)) -> Vec<String>`
  - `SetSessionKnowledgeHarvester((String, Option<String>, Option<String>)) -> SessionKnowledgeHarvester`
  - `UsageLimits(()) -> UsageLimits`
- Types used in `crate::wire::types` (verified against `src/wire/NAMES.md`, `src/wire/methods.rs`, and `src/wire/types/{agent,rpc_compose}.rs`):
  - `AdvisorState` (`Off`, `Idle`, `Reviewing`, `Paused`, `Stopped`), `AdvisorStatus` (`model`, `effort`, `state`, `detail`, `step`)
  - `AlwaysAskState` (`global`, `session`, `inherited`), `ApprovalsState` (`global`, `session`, `pin`)
  - `CompactStyle` (`Snap`, `Cut`, `Summary`, `Clear`)
  - `ConfigOption` (`id`, `name`, `current`, `options`, `category`), `ConfigValue` (`value`, `name`, `description`)
  - `AgentContextTarget`, `AgentContextTargetInput` (converted via `shake::to_input_target`), `ContextItem`, `ContextKind`, `ContextOwner`, `ContextSnapshot`, `ContextRemoval`
  - `AgentCoverage` (`Complete`, `Unknown`, `Ambiguous`), `CostBucket` (`dispatched`, `returned`, `estimated_for_unavailable`, `unavailable`, `unresolved`), `CostScope` (`Native`, `Observed`, `OpaqueRemoteInclusive`), `Money` (`currency`, `nanos`), `ObservedMeta` (`cost_rule`), `RemoteTokens`, `SessionCost`
  - `AgentEndlessConfig` (`tail_mode`, `tail_low_bytes`, `tail_high_bytes`), `LogIndexState`, `LogIndexStatus`, `MemoryMode`, `SessionMemory`, `TailMode`, `TailOverride`, `ViewLine`
  - `AgentProviderInfo` (`name`, `has_key`), `LimitStatus`, `LoginInfo`, `ModelInfo` (`id`, `name`, `provider`, `context`, `efforts`, `local`, `image`, `reasoning`), `ProviderLimits`, `UsageLimits`, `UsageWindow`
  - `SessionKnowledgeHarvester` (`model`, `effort`)

### 5. `theme` lane (`crate::theme`, `crate::icons`)
- Verified against `src/theme.rs` and `src/icons.rs`.
- `crate::theme::tok(cx) -> &'static Tok` fields used:
  - `accent`, `background`, `bg_elevated`, `bg_layer_2`, `border`, `border_default`, `border_subtle`
  - `chart_1`, `chart_2`, `chart_3`, `chart_4`, `chart_5`, `chart_6`
  - `fg_accent`, `fg_primary`, `fg_secondary`, `fg_tertiary`, `foreground`
  - `muted_foreground`, `popover`, `primary_foreground`, `radius`, `share_amber`
  - `status_danger_bg`, `status_danger_border`, `status_danger_fg`
  - `status_warning_bg`, `status_warning_border`, `status_warning_fg`
- `crate::icons::<name>(size: f32, color: rune::Color) -> rune::El` (all 22 verified present in `src/icons.rs`):
  - `braces`, `brain`, `check`, `chevron_down`, `chevron_left`, `chevron_right`, `coins`, `eye`, `gauge`, `images`, `minus`, `pilcrow`, `rotate_ccw`, `scissors`, `scroll_text`, `search`, `shield`, `shield_check`, `shield_off`, `sparkles`, `star`, `x`

### 6. `ui` lane (`crate::ui`)
- Verified against `src/ui/{button,dialog,tooltip}.rs`:
  - `ui::button(cx, content, variant, size) -> El` (`ButtonVariant::{Default, Outline, Ghost, Destructive}`, `ButtonSize::{Default, Sm, Icon}`)
  - `ui::dialog(cx, key, open, content) -> El`
  - `ui::tooltip(trigger, text) -> El`

## Open Items / Notes for Integrator

1. **Costs view navigation**: clicking a subscription limit in `ComposerMeta` currently opens `cost_dialog` (`s.meta.cost_dialog_open = true`) because `/costs` is outside surface 1 (`Route` only has `NewChat | Session(String)`). Once a `Route::Costs` variant exists, swap the `MetaData::Limit` press handler to navigate to `/costs`.
2. **Memory panel & Tools sheet**: `ContextButton` sets `s.meta.memory_panel_open = true` on `OpenPanel`, and `ApprovalShield`'s `"Always ask"` row sets `s.meta.last_notice`. Wire these once `MemoryPanel` and `ToolsSheet` are ported in surface 2.
3. **Thumbnail previews in `ContextPicker`**: `Badge` renders the monospace format tag (`IMG` / `DOC` / MIME subtype) and `Braces`/`Pilcrow` icons. Once the transcript session store holds loaded attachment paths in Rune, `pick_item_row` can pass image thumbnails for loaded entries.
4. **Remote mesh engine proxying (`forEngine`) & `agy` 5-minute quota refresh timer**: single-engine RPC calls are wired directly through `s.rpc.call`; once `rpc` exposes an `engine_call` proxy wrapper and mesh peer store exists, route remote-draft / remote-session calls through it and hook the 5-minute `usage_limits_refresh("agy")` interval in `poll`.
5. **Pulse animation on `ShieldState::Waiting` / `ContextBand::Critical`**: static danger styling is in place; add a Rune `Anim` / `Cycle` opacity pulse if desired when animating states are integrated.
6. **Toast notifications**: user-facing feedback (`"Tail trimmed"`, `"Removed from context: ..."`, RPC errors) is recorded in `s.meta.last_notice: Option<String>` for the app/toast host to surface.
