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

---

# Surface 2: left sidebar

Desktop left sidebar + collapsed icon rail port of `crates/desktop/ui/src/components/sidebar/` and
`crates/desktop/ui/src/components/ui/sidebar.tsx` (+ `resize-handle.tsx`, `EngineSwitcher.tsx`,
`AttentionBadge.tsx`, `Indicators.tsx`, `DeckPinIcons.ts`, `lib/session-tree.ts`, `lib/remote-roots.ts`,
`lib/session-location.ts`, `lib/selection.ts`, `lib/desks.ts`, `lib/lens.ts`).

**Desktop-only scope**: mobile Sheet drawer (`isMobile` / `< 768px`) is out of scope, as in Surface 1.
**Navigation**: clicking a chat or subagent opens `Route::Session(id)` (the existing placeholder); clicking
Chat / New chat / project `+` goes to `Route::NewChat` (optionally setting `s.pickers.preset_project`).
Unported secondary surfaces (Search dialog, Broadcast dialog, Task modal, Inbox, Agents, Projects,
Library page, Vault, Decks view, Whiteboards view, Notes view, Terminal view, Settings, Pop-out window,
Split-pane workspace) log/set `s.new_chat.status_notice` with a `TODO` note and do not panic.

**Reuse from Surface 1 (do NOT duplicate)**:
- `crate::new_chat::pickers::project_style::{project_icon, project_style_dialog, color_for, bg_color_for, resolve_color_key, PROJECT_COLOR_KEYS, PROJECT_ICON_NAMES}` — `ProjectStyle.tsx` is already ported.
- `crate::new_chat::pickers::harness_glyph::{harness_glyph, harness_key, theta_glyph, HarnessKey}` — `harnessGlyph.tsx` is already ported.
- `crate::new_chat::sidebar_toggle::sidebar_toggle_icon` — `SidebarToggleIcon.tsx` is already ported.
- `crate::new_chat::header::corner_pad_left` — macOS traffic-light clearance logic is already ported.
- `crate::composer_meta::money::{ago, cost_short, cost_total, now_ms}` and `crate::composer_meta::model_label::model_labels` — relative time, cost, and short model labels are already ported.
- `s.pickers.{projects, project_styles, lenses, active_lens_id, last_project_by_lens, mesh, peer_sync}` — single source of truth for projects, styles, spaces/lenses, and mesh status; Surface 2 reads these directly and never re-fetches `projects_list` / `list_project_styles` / `mesh_status` redundantly.

## Module layout (`src/sidebar/`)

```text
rune-ui/src/sidebar/
├── mod.rs                # FROZEN SKELETON: module tree, SidebarState container, top-level facade
├── store.rs              # StoreState, RPC fetch/refresh, subscribe_events live reduction, poll
├── session_tree.rs       # Row enum, build_rows, subtrees, root_of, capped_tree, remote-roots, session-location
├── selection.rs          # multi-select range/toggle math (lib/selection.ts)
├── linger.rs             # lingering_roots (8s fade-out after turn finish, timer tick)
├── app_sidebar.rs        # ShellState, desktop Sidebar (expanded + 56px rail), ResizeHandle, shortcuts
├── chrome.rs             # SidebarRowActions, SidebarPopoutButton, SearchTrigger, NewChatOnMenu, nav row helper
├── engine_switcher.rs    # EngineSwitcher (expanded + compact rail)
├── attention_badge.rs    # AttentionBadge (stopped count / unread dot)
├── scenes.rs             # Headless fixtures: scene_sidebar_open, scene_sidebar_open_dark, scene_sidebar_rail
├── session_list.rs       # ListState, virtualized SessionList (El::virtual_rows), remembered scroll, running-elsewhere pill
├── project_header.rs     # Collapsible ProjectHeader, ProjectMenu portal, Archived toggle
├── select_bar.rs         # Multi-select footer bar + bulk Archive/Unarchive/Delete confirm dialog
├── session_item.rs       # ItemState, SessionItem row (1-row / 2-row), activity/pending/subagents/chips, inline SessionEdit
├── session_meta_chips.rs # SessionMetaChips (project, context mode, relative age, non-default runtime)
├── indicators.rs         # ThinkingIndicator (ThetaGlyph), HarvestIndicator, PtyIcon (custom Shape), Pulse dot
├── session_menu.rs       # MenuState, shared SessionMenu portal (ProjectItems, SpaceItems submenus), Delete alert dialog, RPC actions
├── open_in_cli.rs        # cli_command, can_open_in_cli, open_in_cli RPC flow (engine_shell + shell_input)
├── agent_tree.rs         # TreeState, AgentTree container, list_agents + session_cost fetch, show-more cap (TREE_CAP = 5)
├── subagent_row.rs       # SubagentRow (indented branch, status dot, observed/stream/harness tags, model, cost, age)
├── desks.rs              # DesksState, roster agents tile grid, DeskTree, desk_open RPC
├── pinned_decks.rs       # PinnedDecksRows (expanded) + PinnedDecksRail (collapsed) + DeckPinIcons lookup + sorting
├── rail.rs               # RailState, RailSections (Active, Pinned, Projects, Ungrouped, RunningElsewhere, RailDesks)
├── rail_popover.rs       # RailPopover, PopHeader, PopChat, PopSubagent, PopDesk, RailTip (hover delay + Show all N)
├── workspaces.rs         # SpacesState, WorkspaceRow, WorkspaceRail, SpacesPopoverBody, lens CRUD & sync
├── workspace_switcher.rs # WorkspaceSwitcherDialog + NewWorkspaceDialog / inline editor
├── library_popover.rs    # LibraryState, LibraryRow, LibraryRail, LibraryPopover (search, New, Recent, OpenModeMenu)
├── create_terminal.rs    # CreateTerminal node sub-view inside LibraryPopover + engine_shell RPC
├── decks.rs              # DeckMenuItem, deck_status_dot, DeckRow helpers for LibraryPopover & PinnedDecks
└── whiteboards.rs        # WhiteboardRow / whiteboard_create helpers for LibraryPopover
```

## Ownership table (every new or changed file has exactly one owner)

| File | Owner | Role |
|---|---|---|
| `rune-ui/src/main.rs` | **skeleton (integrator)** | Added `mod sidebar;` |
| `rune-ui/src/icons.rs` | **skeleton (integrator)** | Added missing Lucide `raw::SLASH` + `pub fn slash` |
| `rune-ui/src/app.rs` | **skeleton (integrator)** | Added `State::sidebar`, wired `start`/`on_event`/`poll`/`on_key`/`view` split layout + `session_placeholder` corner pad |
| `rune-ui/src/new_chat/sidebar_toggle.rs` | **skeleton (integrator)** | Routed press handler to `crate::sidebar::toggle(s, tx)` |
| `rune-ui/src/scenes.rs` | **skeleton (integrator)** | Preserved Surface 1 scenes (`sidebar.shell.open = false, rail_enabled = false`); registered `sidebar-open`, `sidebar-open-dark`, `sidebar-rail` |
| `rune-ui/src/sidebar/mod.rs` | **skeleton (integrator)** | Frozen `SidebarState` struct, module declarations, top-level `start`/`on_event`/`poll`/`on_key`/`toggle`/`view` facade |
| `src/sidebar/store.rs`, `src/sidebar/session_tree.rs`, `src/sidebar/selection.rs`, `src/sidebar/linger.rs` | **`sidebar-store`** | Session list & live counts store, event reduction, tree/bucket/mirror/location algorithms, selection, lingering |
| `src/sidebar/app_sidebar.rs`, `src/sidebar/chrome.rs`, `src/sidebar/engine_switcher.rs`, `src/sidebar/attention_badge.rs`, `src/sidebar/scenes.rs` | **`sidebar-shell`** | Desktop sidebar frame (expanded + 56 px rail), drag-resize handle, nav chrome, row hover actions, engine switcher, attention badge, headless scenes |
| `src/sidebar/session_list.rs`, `src/sidebar/project_header.rs`, `src/sidebar/select_bar.rs` | **`sidebar-list`** | Virtualized `SessionList` (`El::virtual_rows`), `ProjectHeader` + `ProjectMenu`, `Archived` toggle, remembered scroll, multi-select bar |
| `src/sidebar/session_item.rs`, `src/sidebar/session_meta_chips.rs`, `src/sidebar/indicators.rs` | **`sidebar-item`** | `SessionItem` (1-row/2-row), activity/pending/subagent badges, mesh/machine chips, inline `SessionEdit`, `SessionMetaChips`, custom `Indicators` |
| `src/sidebar/session_menu.rs`, `src/sidebar/open_in_cli.rs` | **`sidebar-menu`** | Shared `SessionMenu` dropdown portal (rename/pin/move project/move space/archive/open in CLI/delete), `Delete chat?` dialog, `OpenInCli` RPC flow |
| `src/sidebar/agent_tree.rs`, `src/sidebar/subagent_row.rs` | **`sidebar-tree`** | Nested `AgentTree` below open root chats, `list_agents` + `session_cost` RPCs, `TREE_CAP = 5`, `SubagentRow` |
| `src/sidebar/desks.rs`, `src/sidebar/pinned_decks.rs` | **`sidebar-desks`** | `Desks` tile grid + `DeskTree` + `desk_open`, `PinnedDecksRows` + `PinnedDecksRail` + `DeckPinIcons` lookup |
| `src/sidebar/rail.rs`, `src/sidebar/rail_popover.rs` | **`sidebar-rail`** | Collapsed rail `RailSections`, `RailDesks`, hover-delay `RailPopover` (`PopHeader`/`PopChat`/`PopSubagent`/`PopDesk`), `RailTip`, `Show all N →` |
| `src/sidebar/workspaces.rs`, `src/sidebar/workspace_switcher.rs` | **`sidebar-spaces`** | `Workspaces` row/rail/popover, Space lens switching (`⌘1`–`⌘9`), Space CRUD RPCs, `WorkspaceSwitcherDialog` / `NewWorkspaceDialog` |
| `src/sidebar/library_popover.rs`, `src/sidebar/create_terminal.rs`, `src/sidebar/decks.rs`, `src/sidebar/whiteboards.rs` | **`sidebar-library`** | `LibraryPopover` (search, New, Recent, `OpenModeMenu`), `CreateTerminal` node sub-view, `Decks` / `Whiteboards` row & create helpers |

**Rule**: No lane may edit any skeleton-owned file or another lane's files. Each lane owns its own `*State`
struct inside its primary file and may add private helper fields/methods to that struct freely without
changing frozen `pub` fields or cross-lane function signatures.

## Cross-lane seams (frozen Rust signatures)

All types and functions below exist verbatim in the skeleton files under `rune-ui/src/sidebar/`.

### `src/sidebar/mod.rs` (frozen container)
```rust
pub struct SidebarState {
    pub shell: app_sidebar::ShellState,
    pub store: store::StoreState,
    pub list: session_list::ListState,
    pub item: session_item::ItemState,
    pub menu: session_menu::MenuState,
    pub tree: agent_tree::TreeState,
    pub desks: desks::DesksState,
    pub rail: rail::RailState,
    pub spaces: workspaces::SpacesState,
    pub library: library_popover::LibraryState,
}

pub fn start(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool;
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool;
pub fn toggle(s: &mut State, tx: &mut Tx);
pub fn set_open(s: &mut State, open: bool);
pub fn sync_header_flags(s: &mut State);
pub fn view(s: &State, cx: &mut Cx<State>) -> El;
```

### `sidebar-store` (`store.rs`, `session_tree.rs`, `selection.rs`, `linger.rs`)
```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    #[default]
    Idle,
    Thinking,
    Reasoning,
    Streaming,
    Tool,
    Harvesting,
    Waiting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingCounts {
    pub jobs: usize,
    pub ptys: usize,
    pub reminders: usize,
    pub approvals: usize,
    pub asks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Header { key: String, label: String },
    Project { key: String, name: Option<String>, count: usize, running: usize, collapsed: bool },
    Session { key: String, id: String, in_active: bool, lingering: bool },
    AgentTree { key: String, root_id: String },
    ArchivedToggle { key: String, count: usize, open: bool },
}

pub struct StoreState {
    pub sessions: Vec<SessionSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub activities: BTreeMap<String, LiveActivity>,
    pub pending: BTreeMap<String, PendingCounts>,
    pub unread: BTreeSet<String>,
    pub lingering: BTreeMap<String, u64>,      // root_id -> expires_at_ms
    pub attention: Vec<AttentionItem>,
    pub rows: Vec<Row>,                         // memoized/rebuilt on session/collapse/space change
    pub rows_version: u64,                      // passed to El::virtual_rows_version
    pub running_elsewhere: usize,               // count of running chats outside active space
    pub now_ms: u64,
}

pub fn start(s: &mut State);
pub fn refresh_sessions(s: &mut State);
pub fn refresh_live_counts(s: &mut State);
pub fn refresh_attention(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now_ms: u64) -> bool;
pub fn rebuild_rows(s: &mut State);

// session_tree.rs pure helpers:
pub fn is_root_chat(sess: &SessionSummary, sessions: &[SessionSummary]) -> bool;
pub fn open_target<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str;
pub fn root_of<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str;
pub fn subtrees(sessions: &[SessionSummary]) -> BTreeMap<String, Vec<String>>;
pub fn active_roots(sessions: &[SessionSummary], activities: &BTreeMap<String, LiveActivity>, pending: &BTreeMap<String, PendingCounts>) -> BTreeSet<String>;
pub fn is_session_running(sess: &SessionSummary, activities: &BTreeMap<String, LiveActivity>, pending: &BTreeMap<String, PendingCounts>) -> bool;
pub fn finished_subagent_count(root_id: &str, sessions: &[SessionSummary], activities: &BTreeMap<String, LiveActivity>, pending: &BTreeMap<String, PendingCounts>) -> usize;
pub fn row_machine_name(sess: &SessionSummary, mesh: Option<&MeshStatus>) -> Option<String>;
pub fn build_rows(
    sessions: &[SessionSummary],
    projects: &[Project],
    active_lens: &Lens,
    collapsed_projects: &BTreeSet<String>,
    archived_open: bool,
    expanded_trees: &BTreeSet<String>,
    active_ids: &BTreeSet<String>,
    lingering: &BTreeMap<String, u64>,
    now_ms: u64,
) -> (Vec<Row>, usize);

// selection.rs:
pub fn next_selection(
    current: &BTreeSet<String>,
    anchor: Option<&str>,
    clicked: &str,
    ordered_ids: &[String],
    shift: bool,
    meta: bool,
) -> (BTreeSet<String>, Option<String>);

// linger.rs:
pub const LINGER_MS: u64 = 8_000;
pub fn prune_lingering(lingering: &mut BTreeMap<String, u64>, now_ms: u64) -> bool;
```

### `sidebar-shell` (`app_sidebar.rs`, `chrome.rs`, `engine_switcher.rs`, `attention_badge.rs`, `scenes.rs`)
```rust
pub const SIDEBAR_WIDTH_DEFAULT: f32 = 256.0;
pub const SIDEBAR_WIDTH_MIN: f32 = 192.0;
pub const SIDEBAR_WIDTH_MAX: f32 = 448.0;
pub const SIDEBAR_WIDTH_ICON: f32 = 56.0;

pub struct ShellState {
    pub open: bool,
    pub rail_enabled: bool,
    pub width: f32,
    pub dragging: bool,
    pub new_chat_on_open: bool,
    pub engine_menu_open: bool,
    pub update_ready: bool,
    pub app_version: String,
    pub active_nav_stub: Option<String>,
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El;
pub fn toggle(s: &mut State, tx: &mut Tx);
pub fn set_open(s: &mut State, open: bool);
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool;

// chrome.rs:
pub fn sidebar_nav_row(cx: &Cx<State>, key: &str, icon: El, label: &str, active: bool, trailing: Option<El>, on_press: impl Fn(&mut State, &mut Tx) + 'static) -> El;
pub fn sidebar_row_actions(cx: &Cx<State>, key: &str, path: &'static str, title: &'static str) -> El;
pub fn sidebar_popout_button(t: Tok, key: &str, session_id: String) -> El;
pub fn sidebar_search_trigger(s: &State, cx: &mut Cx<State>, key: &str, rail: bool) -> El;
pub fn new_chat_on_menu(s: &State, cx: &mut Cx<State>) -> El;

// engine_switcher.rs:
pub fn engine_switcher(s: &State, cx: &mut Cx<State>, compact: bool) -> El;

// attention_badge.rs:
pub fn attention_badge(s: &State, cx: &Cx<State>, compact: bool) -> Option<El>;

// scenes.rs:
pub fn scene_sidebar_open(s: &mut State);
pub fn scene_sidebar_open_dark(s: &mut State);
pub fn scene_sidebar_rail(s: &mut State);
```

### `sidebar-list` (`session_list.rs`, `project_header.rs`, `select_bar.rs`)
```rust
pub struct ListState {
    pub collapsed_projects: BTreeSet<String>,   // "" key = Ungrouped bucket
    pub archived_open: bool,
    pub selected_ids: BTreeSet<String>,
    pub anchor_id: Option<String>,
    pub bulk_delete_open: bool,
    pub bulk_busy: bool,
    pub scroll_by_space: BTreeMap<String, f32>,
    pub project_menu_target: Option<ProjectMenuTarget>,
}

pub struct ProjectMenuTarget {
    pub name: String,
    pub anchor_key: String,
}

pub fn session_list(s: &State, cx: &mut Cx<State>) -> El;
pub fn project_header_row(s: &State, t: Tok, dark: bool, name: Option<&str>, count: usize, running: usize, collapsed: bool) -> El;
pub fn project_menu_portal(s: &State, cx: &mut Cx<State>) -> El;
pub fn select_bar(s: &State, cx: &mut Cx<State>) -> Option<El>;
pub fn bulk_delete_dialog(s: &State, cx: &mut Cx<State>) -> El;
pub fn restore_scroll_for_space(s: &mut State, space_id: &str, tx: &mut Tx);
```

### `sidebar-item` (`session_item.rs`, `session_meta_chips.rs`, `indicators.rs`)
```rust
pub struct ItemState {
    pub editing_id: Option<String>,
    pub edit_title: TextEdit,
}

/// Renders one session row inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn session_item_row(
    s: &State,
    t: Tok,
    dark: bool,
    session_id: &str,
    in_active: bool,
    lingering: bool,
) -> El;
pub fn start_rename(s: &mut State, session_id: &str, current_title: &str, tx: &mut Tx);
pub fn commit_rename(s: &mut State, tx: &mut Tx);
pub fn cancel_rename(s: &mut State);

// session_meta_chips.rs:
pub fn session_meta_chips(s: &State, t: Tok, sess: &SessionSummary, hide_project: bool) -> Option<El>;

// indicators.rs:
pub fn thinking_indicator(size: f32, color: Color) -> El;
pub fn harvest_indicator(size: f32, color: Color) -> El;
pub fn pty_icon(live: bool, size: f32, color: Color) -> El;
pub fn pulse_dot(size: f32, color: Color) -> El;
```

### `sidebar-menu` (`session_menu.rs`, `open_in_cli.rs`)
```rust
pub struct SessionMenuTarget {
    pub session_id: String,
    pub anchor_key: String,
    pub pointer_rect: Option<[f32; 4]>, // Some when opened via right-click
}

pub struct MenuState {
    pub open_target: Option<SessionMenuTarget>,
    pub delete_confirm_id: Option<String>,
    pub busy: bool,
}

pub fn open_session_menu(s: &mut State, target: SessionMenuTarget);
pub fn close_session_menu(s: &mut State);
pub fn session_menu_portal(s: &State, cx: &mut Cx<State>) -> El;
pub fn delete_session_dialog(s: &State, cx: &mut Cx<State>) -> El;

// Action helpers (also usable by select_bar / rail_popover):
pub fn toggle_pin_session(s: &mut State, id: String, pinned: bool);
pub fn toggle_archive_session(s: &mut State, id: String, archived: bool);
pub fn delete_session_now(s: &mut State, id: String, tx: &mut Tx);
pub fn move_session_to_project(s: &mut State, id: String, project: Option<String>);
pub fn archive_finished_subagents(s: &mut State, root_id: String);
pub fn take_session(s: &mut State, id: String);

// open_in_cli.rs:
pub fn can_open_in_cli(s: &State) -> bool;
pub fn cli_command(session_id: Option<&str>) -> Option<String>;
pub fn open_in_cli(s: &mut State, session_id: Option<String>);
```

### `sidebar-tree` (`agent_tree.rs`, `subagent_row.rs`)
```rust
pub const TREE_CAP: usize = 5;

pub struct TreeState {
    pub expanded_roots: BTreeSet<String>,
    pub show_all_roots: BTreeSet<String>,
    pub agents_by_root: BTreeMap<String, Vec<AgentInfo>>,
    pub costs_by_root: BTreeMap<String, SessionCost>,
    pub loading_roots: BTreeSet<String>,
}

pub fn toggle_tree(s: &mut State, root_id: &str);
pub fn fetch_tree(s: &mut State, root_id: String);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now_ms: u64) -> bool;
pub fn agent_tree_row(s: &State, t: Tok, dark: bool, root_id: &str) -> El;
pub fn subagent_row(s: &State, t: Tok, dark: bool, agent: &AgentInfo, cost: Option<&CostBucket>, depth: usize) -> El;
```

### `sidebar-desks` (`desks.rs`, `pinned_decks.rs`)
```rust
pub struct DesksState {
    pub agents: Vec<AgentSummary>,
    pub decks: Vec<DeckSummary>,
    pub loading: bool,
    pub opening_agent: Option<String>,
    pub active_desk_agent: Option<String>,
    pub deck_menu_id: Option<String>,
}

pub fn start(s: &mut State);
pub fn refresh_agents(s: &mut State);
pub fn refresh_decks(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn open_desk(s: &mut State, agent_name: String, tx: &mut Tx);
pub fn desks_section(s: &State, cx: &mut Cx<State>) -> Option<El>;

// pinned_decks.rs:
pub fn pinned_decks_rows(s: &State, cx: &mut Cx<State>) -> Option<El>;
pub fn pinned_decks_rail(s: &State, cx: &mut Cx<State>) -> Option<El>;
pub fn deck_pin_icon(key: Option<&str>, size: f32, color: Color) -> El;
pub fn deck_pin_color(t: Tok, color_key: Option<&str>) -> Option<Color>;
pub fn sort_pinned_decks(decks: &[DeckSummary]) -> Vec<&DeckSummary>;
```

### `sidebar-rail` (`rail.rs`, `rail_popover.rs`)
```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailPopoverKind {
    Active,
    Pinned,
    Project(Option<String>), // None = Ungrouped
    RunningElsewhere,
    Desk(String),            // roster agent name
}

pub struct RailState {
    pub open_popover: Option<RailPopoverKind>,
    pub hover_candidate: Option<RailPopoverKind>,
    pub hover_since_ms: u64,
    pub show_all_projects: bool,
    pub tip_text: Option<String>,
}

pub fn rail_sections(s: &State, cx: &mut Cx<State>) -> El;
pub fn rail_desks(s: &State, cx: &mut Cx<State>) -> Option<El>;
pub fn rail_popover_portal(s: &State, cx: &mut Cx<State>) -> El;
pub fn poll(s: &mut State, now_ms: u64) -> bool;
pub fn close_popover(s: &mut State);
```

### `sidebar-spaces` (`workspaces.rs`, `workspace_switcher.rs`)
```rust
pub struct SpacesState {
    pub popover_open: bool,
    pub switcher_open: bool,
    pub editor_open: bool,
    pub editor_id: Option<String>, // None = create new space
    pub editor_name: TextEdit,
    pub editor_color: Option<ProjectColorKey>,
    pub editor_icon: Option<String>,
    pub editor_projects: BTreeSet<String>,
    pub editor_busy: bool,
    pub editor_error: Option<String>,
    pub show_archived: bool,
    pub remote_archived_banner: Option<(String, String)>, // (id, name)
}

pub fn start(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn active_lens(s: &State) -> Lens;
pub fn switch_space(s: &mut State, id: &str, tx: &mut Tx);
pub fn switch_space_by_index(s: &mut State, index: usize, tx: &mut Tx) -> bool;
pub fn workspace_row(s: &State, cx: &mut Cx<State>) -> El;
pub fn workspace_rail(s: &State, cx: &mut Cx<State>) -> El;
pub fn workspace_switcher_dialog(s: &State, cx: &mut Cx<State>) -> El;
pub fn space_editor_dialog(s: &State, cx: &mut Cx<State>) -> El;
```

### `sidebar-library` (`library_popover.rs`, `create_terminal.rs`, `decks.rs`, `whiteboards.rs`)
```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibrarySubView {
    #[default]
    Main,
    CreateTerminal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTerminalItem {
    pub shell: String,
    pub engine: String,
    pub name: String,
    pub created_ms: u64,
}

pub struct LibraryState {
    pub open: bool,
    pub query: TextEdit,
    pub subview: LibrarySubView,
    pub docs: Vec<DocSummary>,
    pub loading_docs: bool,
    pub user_terminals: Vec<UserTerminalItem>,
    pub creating: bool,
    pub error: Option<String>,
}

pub fn start(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn library_row(s: &State, cx: &mut Cx<State>) -> El;
pub fn library_rail(s: &State, cx: &mut Cx<State>) -> El;
pub fn create_terminal_view(s: &State, cx: &mut Cx<State>) -> El;
pub fn deck_status_dot(t: Tok, state: DecksRuntimeState) -> Color;
pub fn create_deck(s: &mut State, project: Option<String>, tx: &mut Tx);
pub fn create_whiteboard(s: &mut State, project: Option<String>, tx: &mut Tx);
pub fn create_note(s: &mut State, project: Option<String>, tx: &mut Tx);
```

## Verified `crate::wire` RPC methods & events

Every method below was verified against `rune-ui/src/wire/methods.rs`, `rune-ui/src/wire/types/`, and
`rune-ui/src/wire/event.rs`.

| Lane | `crate::wire::methods::*` | `Params` tuple | `Result` type |
|---|---|---|---|
| `sidebar-store` | `ListSessions` | `()` | `Vec<SessionSummary>` |
| `sidebar-store` | `ListLiveCounts` | `()` | `Vec<LiveCountsRow>` |
| `sidebar-store` | `AttentionList` | `()` | `Vec<AttentionItem>` |
| `sidebar-item` / `sidebar-menu` | `RenameSession` | `(SessionId, String)` | `()` |
| `sidebar-menu` / `sidebar-list` | `PinSession` | `(SessionId, bool)` | `()` |
| `sidebar-menu` / `sidebar-list` | `ArchiveSession` | `(SessionId, bool)` | `()` |
| `sidebar-menu` / `sidebar-list` | `DeleteSession` | `(SessionId,)` | `()` |
| `sidebar-menu` | `SetSessionProject` | `(SessionId, Option<String>)` | `()` |
| `sidebar-menu` | `ArchiveFinishedSubagents` | `(SessionId,)` | `ArchiveFinishedSubagentsResult` |
| `sidebar-menu` | `SessionTake` | `(SessionId, String)` | `SessionOwner` |
| `sidebar-menu` | `EngineShell` | `(Option<String>, Option<String>, Option<u16>, Option<u16>)` | `EngineShell` |
| `sidebar-menu` | `ShellInput` | `(String, Option<String>, Option<Vec<Key>>, Option<String>)` | `()` |
| `sidebar-tree` | `ListAgents` | `(SessionId,)` | `Vec<AgentInfo>` |
| `sidebar-tree` | `SessionCost` | `(SessionId,)` | `SessionCost` |
| `sidebar-desks` | `AgentsList` | `()` | `Vec<AgentSummary>` |
| `sidebar-desks` | `DeskOpen` | `(String,)` | `SessionId` |
| `sidebar-desks` | `DeckList` | `(Option<u32>,)` | `Vec<DeckSummary>` |
| `sidebar-desks` | `DeckPinSet` | `(String, bool, Option<String>, Option<String>, Option<String>, Option<i64>)` | `DeckSummary` |
| `sidebar-spaces` | `WorkspacesList` | `(Option<bool>,)` | `Vec<Workspace>` |
| `sidebar-spaces` | `WorkspaceCreate` | `(String, Option<Vec<String>>, Option<String>, Option<String>, Option<String>, Option<String>)` | `Workspace` |
| `sidebar-spaces` | `WorkspaceUpdate` | `(String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)` | `Workspace` |
| `sidebar-spaces` | `WorkspaceArchive` | `(String,)` | `WorkspaceArchived` |
| `sidebar-spaces` | `WorkspaceRestore` | `(String,)` | `Workspace` |
| `sidebar-spaces` | `WorkspaceDelete` | `(String,)` | `WorkspaceDeleted` |
| `sidebar-spaces` | `WorkspaceSetProjects` | `(String, Option<Vec<String>>, Option<Vec<String>>)` | `Workspace` |
| `sidebar-spaces` | `WorkspaceFocus` | `(Option<String>, Option<String>)` | `()` |
| `sidebar-library` | `DocList` | `(Option<DocKind>, Option<u32>)` | `Vec<DocSummary>` |
| `sidebar-library` | `DocCreate` | `(String, Option<String>, Option<String>)` | `DocSummary` |
| `sidebar-library` | `DeckCreate` | `(Option<String>, Option<String>, Option<bool>, Option<String>, Option<String>)` | `DeckDetail` |
| `sidebar-library` | `WhiteboardCreate` | `(Option<String>, Option<String>)` | `WhiteboardCreated` |
| `sidebar-library` | `EngineShell` | `(Option<String>, Option<String>, Option<u16>, Option<u16>)` | `EngineShell` |

### Subscribed `crate::wire::Event` variants consumed by sidebar lanes
- **`sidebar-store`**:
  - `Event::AgentEvents(ev)`:
    - `TurnStarted { session, .. }` / `TurnResumed { session, .. }` → mark `LiveActivity::Thinking`, clear lingering, mark `running = true`, rebuild rows.
    - `ReasoningDelta { session, .. }` → `LiveActivity::Reasoning`.
    - `TextDelta { session, .. }` → `LiveActivity::Streaming`.
    - `ToolCallPending { session, .. }` / `ToolCallStarted { session, .. }` → `LiveActivity::Tool`.
    - `Harvesting { session }` → `LiveActivity::Harvesting`; `Harvested { session, .. }` → clear if harvesting.
    - `TurnFinished { session, .. }` / `TurnSuspended { session, .. }` / `Error { session, .. }` → set `LiveActivity::Idle`, `running = false`, add root to `lingering` (`now_ms + LINGER_MS`), mark unread if not currently open route, rebuild rows.
    - `TitleChanged { session, title, tags }` → patch matching `SessionSummary` in place (`title`, `tags`).
    - `SessionMetadataChanged { session, project }` → patch `project` in place + rebuild rows.
    - `SessionOwnerChanged { session, owner, here, epoch, .. }` → patch `owner`/`here`/`epoch` in place.
    - `SessionActivityChanged { session, activity, .. }` → map `SessionActivityState::{Running, Waiting, Idle}` + rebuild rows.
    - `SessionDeleted { session }` → remove from `sessions` + `selected_ids` + `lingering` + rebuild rows.
    - `SubagentSpawned { .. }` / `ObservedChildChanged { .. }` / `StreamForked { .. }` → call `refresh_sessions(s)`.
  - `Event::ToolsJobs(ToolsJobEvent::{JobStarted, JobFinished, ..})` → update `pending[session].jobs` / `.ptys` (or `refresh_live_counts`).
  - `Event::ToolsReminders(ReminderEvent::{ReminderSet, ReminderCancelled, ReminderFired})` → update `pending[session].reminders`.
  - `Event::ToolsApprovalRequested` / `ToolsApprovalResolved` / `ToolsAskRequested` / `ToolsAskResolved` → update `pending` + `refresh_attention`.
  - `Event::RosterAttention(_)` → `refresh_attention(s)`.
  - `Event::AgentProjects(_)` / `Event::AgentWorkspaces(_)` → `rebuild_rows(s)` (after `pickers::on_event` refreshes caches).
  - `Event::RpcStream(StreamControl::Lagged { .. })` → full resync (`refresh_sessions`, `refresh_live_counts`, `refresh_attention`).
- **`sidebar-tree`**: `AgentEvents(SubagentSpawned | ObservedChildChanged | TurnStarted | TurnFinished | SessionDeleted | StreamForked)` → refetch `list_agents` + `session_cost` for any currently expanded root.
- **`sidebar-desks`**: `Event::DecksChanged(_)` → `refresh_decks(s)`; `Event::AgentGraph(_)` / `Event::TasksChanged(_)` / `Event::RosterAttention(_)` → `refresh_agents(s)`.
- **`sidebar-spaces`**: `Event::AgentWorkspaces(_)` → sync lenses and remote-archived banner.
- **`sidebar-library`**: `Event::DocumentChanged(_)` → `DocList` refresh; `Event::DecksChanged(_)` → shares `s.sidebar.desks.decks`.
- **`sidebar-shell`**: `Event::UpdateReady(_)` → set `s.sidebar.shell.update_ready = true`.

## App-state & shell integration (`src/app.rs`, `src/main.rs`, `src/scenes.rs`, `src/new_chat/sidebar_toggle.rs`)

Done in skeleton (integrator-owned):
1. `src/main.rs`: added `mod sidebar;`.
2. `src/app.rs`:
   - Added `pub sidebar: crate::sidebar::SidebarState` to `State`.
   - `State::default()` initializes desktop defaults: `sidebar.shell.open = true`, `sidebar.shell.rail_enabled = true`, `sidebar.shell.width = 256.0`, and mirrors `new_chat.sidebar_open = true`, `new_chat.sidebar_rail = false`.
   - `start_lanes(s)` calls `crate::sidebar::start(s)`.
   - `on_event(s, ev, tx)` calls `crate::sidebar::on_event(s, ev, tx)` (after `pickers::on_event` so project/workspace caches stay fresh).
   - `poll(s, now, tx)` ORs `crate::sidebar::poll(s, now, tx)`.
   - `navigate(s, to, tx)` clears `s.sidebar.store.unread` for `Route::Session(id)` and calls `crate::sidebar::session_menu::close_session_menu(s)`.
   - `view(s, cx)` wraps `app/window` with `.on_key_preview(crate::sidebar::on_key)` and places a horizontal `row().key("app/layout").w_full().h_full().min_h(0.0)` containing:
     - `crate::sidebar::view(s, cx)` when `s.sidebar.shell.open || s.sidebar.shell.rail_enabled`, followed by
     - `col().key("app/shell").grow(1.0).min_w(0.0).h_full().min_h(0.0).fill(shell_bg)` containing `route_content`.
   - `session_placeholder` uses `crate::new_chat::header::corner_pad_left(...)` so it clears traffic lights only when the sidebar is closed/rail.
3. `src/new_chat/sidebar_toggle.rs`: press handler calls `crate::sidebar::toggle(s, tx)`.
4. `src/scenes.rs`:
   - `seed_connected_new_chat` sets `s.sidebar.shell.open = false; s.sidebar.shell.rail_enabled = false;` so all 5 Surface 1 scenes remain pixel-identical.
   - Registers 3 new Surface 2 scenes: `("sidebar-open", crate::sidebar::scenes::scene_sidebar_open)`, `("sidebar-open-dark", crate::sidebar::scenes::scene_sidebar_open_dark)`, `("sidebar-rail", crate::sidebar::scenes::scene_sidebar_rail)`, with `default_theme_for_scene` returning `Some("light")` for `sidebar-open`/`sidebar-rail` and `Some("dark")` for `sidebar-open-dark`.

## Theme tokens & icons audit

- **Theme tokens (`src/theme.rs`)**: **0 new tokens needed.** Every required token already exists on `Tok`:
  - Sidebar surfaces: `sidebar`, `sidebar_foreground`, `sidebar_primary`, `sidebar_primary_foreground`, `sidebar_accent`, `sidebar_accent_foreground`, `sidebar_border`, `sidebar_ring`
  - Liquid glass vibrancy: `lg_base`, `lg_alpha_sidebar`, `lg_alpha_content`, `lg_hairline`, `lg_pill`, `lg_tooltip_bg`, `lg_tooltip_fg`
  - Semantic text/borders/status: `fg_primary`, `fg_secondary`, `fg_tertiary`, `muted`, `muted_foreground`, `accent`, `destructive`, `border`, `popover`, `popover_foreground`, `status_success_fg`, `status_warning_fg`, `status_warning_bg`, `status_danger_fg`, `status_info_fg`
  - Mineral project/space/deck palette: `project_ochre`, `project_carnelian`, `project_malachite`, `project_faience`, `project_lapis`, `project_nile`, `project_umber`, `project_slate`, `project_sand`, `project_plum`
- **Icons (`src/icons.rs`)**: 52 of 53 Lucide icons imported directly across `components/sidebar/*`, `EngineSwitcher`, `AttentionBadge`, and `Indicators` already exist in `src/icons.rs`.
  - **1 missing icon added in skeleton**: `raw::SLASH` + `pub fn slash(size: f32, color: Color) -> El` (`M22 2 2 22`).
  - **`DeckPinIcons` catalog**: 80 of 187 catalog icons exist in `src/icons.rs`; `pinned_decks::deck_pin_icon` maps all 80 present keys (normalized kebab-case) and falls back to `icons::layout_dashboard` for any ungenerated key (matching React's fallback to `LayoutDashboard`).

## Component parity notes (sizes, paddings, fonts, radii, colours)

- **Expanded sidebar frame (`ui/sidebar.tsx` + `liquid-glass.css`)**:
  - Width: `256px` default (`SIDEBAR_WIDTH_DEFAULT`), drag-resizable `192..=448px` (`SIDEBAR_WIDTH_MIN..=MAX`); double-click on right-edge handle resets to `256px`; keyboard `←`/`→` on focused resize handle nudges by `16px`.
  - Background: when live vibrancy (`!is_headless() && !reduced_transparency` on macOS/Blur): `t.lg_base.alpha(t.lg_alpha_sidebar)` (`0.42` light / `0.50` dark); otherwise solid `t.sidebar`. Right border: `1px` `t.sidebar_border` (or `t.lg_hairline` in glass).
  - Resize handle (`resize-handle.tsx`): `8px` wide hit strip overlapping the right edge (`-right-1`), `Cursor::ResizeColumn`, hairline `2px` pill indicator on hover/drag in `t.sidebar_ring.alpha(0.5)` / `t.fg_accent`.
- **Expanded header (`AppSidebar.tsx`)**:
  - `h-[52px]`, `p-2` (`8px`), `pl-20` (`80px`) on macOS for traffic lights, `gap-1` (`4px`), `items_center()`.
  - Empty spacer carries `.window_drag()`; controls (`EngineSwitcher`, `SearchTrigger` 36×36, `Broadcast` `Rss` 18px in 36×36 ghost button, Collapse `SidebarToggleIcon(false)` 20px in 36×36 ghost button) never carry `.window_drag()`.
- **Expanded top nav menu (`AppSidebar.tsx`)**:
  - Container: `px-1.5` (`6px`), `gap-1` (`4px`).
  - Nav rows: `h-9` (`36px`), `px-2.5` (`10px`), `gap-2` (`8px`), `radius(10.0)` (`rounded-[10px]`, or `8.0` in glass), `text-sm` (`14px / 20px`, weight `400`, active `500` + `fill(t.sidebar_accent)` + `t.sidebar_accent_foreground`), hover `fill(t.sidebar_accent)`.
  - Leading icons: `16px` (`size-4`) in `t.fg_secondary` (active: `t.sidebar_accent_foreground`):
    - Inbox (`bird` + `AttentionBadge`), Spaces (`eye` + 8px color dot + space name), Chat (`message_circle` + `⌘N` hint + `NewChatOnMenu` chevron when mesh peers exist), Task (`hourglass`), Agents (`feather`), Projects (`pyramid`), Library (`landmark`), Vault (`vault`).
  - Hover row actions (`SidebarRowActions`): revealed on hover via `hover_group()` + `group_opacity(0.0, 1.0)` on the right (`right: 6px`), two `24×24` (`size-6`) ghost buttons (`columns_2` "Open in split", `app_window` "Open in new window") with `14px` (`size-3.5`) icons.
- **Desks & Pinned Decks (`Desks.tsx`, `PinnedDecks.tsx`)**:
  - Pinned decks: standard `h-9` nav rows with `deck_pin_icon` (`16px`) tinted with `deck_pin_color`, `deck_status_dot` (`6px` circle), hover `ellipsis` menu (`Unpin`, `Open`).
  - Desks section: `px-2 pt-2 pb-1`, `text-[11px] font-medium uppercase tracking-wider text-fg-tertiary` ("Agents"), responsive tile grid (`44px` min tiles, `gap-1.5`), each tile `h-11 rounded-[10px]` showing monogram/avatar + status dot (`status_success_fg` working, `status_warning_fg` blocked/paused, `fg_tertiary` idle) + tooltip; active desk expands inline `DeskTree` showing desk streams.
- **SessionList & SessionItem (`SessionList.tsx`, `SessionItem.tsx`, `SessionMetaChips.tsx`)**:
  - Section headers (`Active`, `Pinned`, day groups `Today` / `Yesterday` / `Previous 7 days` / `Older`): `h-7` (`28px`), `px-2.5`, `text-[11px] font-medium uppercase tracking-wider text-fg-tertiary`.
  - Project headers (`ProjectHeader`): `h-8` (`32px`), `px-2`, `gap-1.5`, `rounded-[8px]`, `14px` chevron (`chevron_right` / `chevron_down`), `14px` `project_icon`, `text-[13px] font-medium text-fg-secondary` truncated, running dot/count badge, hover `+` (`plus` → new chat in project) and `⋯` (`ellipsis` → `ProjectMenu`).
  - Single-row `SessionItem`: `h-9` (`36px`), `px-2.5`, `gap-2`, `rounded-[10px]`, `text-sm` (`14px / 20px`) truncated title (`min_w(0.0).grow(1.0).truncate()`), leading glyph (`14px`: `ThinkingIndicator` / `HarvestIndicator` / `HarnessGlyph` / `PinnedGlyph`), trailing compact badges (`SessionPending`: jobs/PTYs/reminders `12px` icons + count, `SessionSubagents`: `network` icon + count clicking toggles `AgentTree`, `MeshChip` / `MachineChip`), hover actions (`SidebarPopoutButton` + `⋯` `SessionMenu` trigger).
  - Two-row `SessionItem` (used when pinned, active, in Active section, open, or live turn): `h-auto`, `py-1.5` (`6px`), `min_h(54.0)`, `gap-1` (`4px`), row 2 renders `SessionMetaChips`: `h-[18px]`, `px-1.5`, `rounded-[4px]`, `text-[10px]` (`text_px(10.0, 14.0, weight::MEDIUM)`), `fill(t.muted.alpha(0.6))`, `color(t.fg_tertiary)` — chips for project (with mineral tint dot/icon), memory mode (`Epochs` / `Fractal` / `Log`), relative last-active (`ago`), and non-default runtime/harness.
  - Lingering finished rows in `Active` section: `.opacity(0.70)` for `8s` (`LINGER_MS`) after `TurnFinished`.
  - Unread indicator: `6px` dot in `t.fg_accent` (or medium title weight) cleared on opening `Route::Session(id)`.
  - `AgentTree` / `SubagentRow`: indented `8.0 + depth * 12.0` px, `h-7` (`28px`), `text-xs` (`12px`), status dot (`6px`), name truncated, optional `Observed` source pill (`ACP`/`opencode`/`omp task`) or stream tag (`s1`), model short label, cost (`cost_short`), relative age (`ago`), capped at `TREE_CAP = 5` with `Show more (N)` / `Show less` link row.
  - Multi-select bar (`select_bar.rs`): pinned below scroller, `h-10` (`40px`), `px-2.5`, `border_top(1.0, t.sidebar_border)`, `fill(t.sidebar)`, shows `N selected`, `X` clear, `Archive`/`Unarchive`, `Delete` (`destructive`).
- **Footer (`AppSidebar.tsx`)**: `px-1.5 py-1.5`, `border_top(1.0, t.sidebar_border)`, Settings row (`h-9`, `settings_2` `16px`, "Settings", version `v0.x.y` in `text-xs text-fg-tertiary`, update-ready dot in `t.status_info_fg`, hover `SidebarRowActions`).
- **Collapsed Icon Rail (`56px` = `3.5rem`, `AppSidebar.tsx` + `Rail.tsx`)**:
  - Top `52px` drag strip (`h(52.0).w_full().window_drag()`) clearing macOS traffic lights.
  - Top utility column (`px-2.5`, `gap-1`, `items_center()`): Expand (`SidebarToggleIcon(true)` `36×36`), `EngineSwitcher(compact=true)` (when >1 engine), `SearchTrigger` (`36×36`), Broadcast (`rss` `36×36`).
  - Scrollable icon nav (`grow(1.0).min_h(0.0).scroll_y(...)`, `items_center()`, `gap-1`): `36×36` icon buttons (`rounded-[10px]`) for Inbox (+ compact `AttentionBadge`), Spaces (+ 8px color dot), New chat, New task, Agents, Projects, Library, Vault, `PinnedDecksRail`, `1px × 32px` divider (`w(32.0).h(1.0).fill(t.sidebar_border)`), then `RailSections` (Active, Pinned, per-project icons with `6px` `status_success_fg` running dot, Ungrouped, RunningElsewhere, `RailDesks`). Hovering a rail section opens `RailPopover` (`Side::Right`, `w(272.0)`, `max_h(420.0)`) after `120ms` hover dwell (or immediately on press).
  - Pinned bottom: Settings (`settings_2` `36×36` + update dot).

## Sidebar-specific Rune layout traps (MANDATORY rules for all lanes)

1. **Virtualize the session list with `El::virtual_rows` — NEVER loop `Vec<El>` over all sessions**:
   Live engines return **4,800+ sessions**. `session_list.rs` MUST use `col().scroll_y(ScrollSpec::vertical()).virtual_rows(count, 40.0, key_fn, build_fn).virtual_rows_version(s.sidebar.store.rows_version)` on a `grow(1.0).min_h(0.0)` container.
   - **Closure signature trap**: `El::virtual_rows` passes `(&State, usize) -> El` — there is **NO `&mut Cx<State>`** inside `build_fn`! Capture `let t = crate::theme::tok(cx); let dark = cx.system_dark();` (`Tok: Copy`) outside `virtual_rows` and move them into `build_fn`.
   - **No per-row overlay portals inside `virtual_rows`**: Do NOT call `dropdown_menu` / `popover` inside each virtualized row. Instead, each row's `⋯` button or `.on_secondary_press(...)` writes `s.sidebar.menu.open_target = Some(...)` (or `s.sidebar.list.project_menu_target = Some(...)`), and a **single** `session_menu_portal(s, cx)` / `project_menu_portal(s, cx)` renders once outside `virtual_rows` anchored to `PopoverAnchor::Key(anchor_key)` or `PopoverAnchor::Rect(rect)`.
2. **Flex scroll chain (`min_h(0.0)` everywhere)**:
   Every flex ancestor from `app/layout` → `sidebar/root` → `sidebar/content` → `sidebar/session-list` MUST set `.min_h(0.0)` and `.grow(1.0)` (on the flexible middle pane) or `.h_full()` (on the outer frame). Missing `min_h(0.0)` causes the session list to push the footer off-screen instead of scrolling.
3. **Text truncation with ellipsis (`min_w(0.0)` + `grow(1.0)` + `truncate()`)**:
   Every session title, project name, space name, and subagent name inside a `row()` MUST carry `.grow(1.0).min_w(0.0).truncate().help_when_truncated(full_title)`. Trailing badges and hover action buttons MUST carry `.shrink(0.0)` so long titles clip cleanly instead of pushing icons off the right edge.
4. **Hover-revealed row actions without state mutations**:
   NEVER track row hover in `State` (which would re-commit the whole tree on mouse move). Put `.hover_group()` on the row container and `.group_opacity(0.0, 1.0)` on the trailing action buttons (`SidebarRowActions`, `SidebarPopoutButton`, `⋯` trigger, project `+`/`⋯`). When a row's menu is currently open (`is_menu_open`), force `.opacity(1.0)` so the button stays visible while the popover is open.
5. **Drag-resize handle (`Cursor::ResizeColumn` + `El::on_drag`)**:
   Use `Cursor::ResizeColumn` (NOT `ColResize` — that variant does not exist in Rune). In `.on_drag(|s: &mut State, drag: &mut Drag, _tx| ...)`, record `s.sidebar.shell.width` into `drag.data` on `Phase::Start`, compute `(drag.data + drag.dx).clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)` on `Phase::Move`, and clear `dragging = false` on `Phase::End | Phase::Cancel`. Attach `.on_double_press(|s: &mut State, _| s.sidebar.shell.width = SIDEBAR_WIDTH_DEFAULT)`.
6. **Window drag strip safety**:
   NEVER put `.window_drag()` on the entire 52 px sidebar header or rail top container; place it ONLY on an empty spacer (`el().grow(1.0).h_full().window_drag()`) in the expanded header and on the empty top 52 px drag band in the rail so interactive buttons never lose pointer events.
7. **Deterministic unique keys (`strict_keys(true)`)**:
   `app.rs` runs with `.strict_keys(true)`. Prefix every key with the module namespace (`"sidebar/..."`, `"sidebar/row/{id}"`, `"sidebar/proj/{name}"`, `"sidebar/sub/{id}"`, `"sidebar/rail/..."`, `"sidebar/space/..."`, `"sidebar/lib/..."`). Never duplicate keys between `Active`, `Pinned`, and project/day sections — include the section prefix in `Row::key` (e.g. `"active:{id}"`, `"pinned:{id}"`, `"sess:{id}"`).
8. **No `println!` / no unsafe / no raw hex colours**:
   Keep `#![forbid(unsafe_code)]`; pull every colour from `crate::theme::tok(cx)` (or `Tok` copy); use `crate::icons::*` or `rune::Shape` canvases.

