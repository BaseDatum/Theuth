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


---

# Surface 3: panes, session view, status bar

Surface 3 completes the interactive desktop workspace of `theuth`, split into four cleanly decoupled parts:
- **Part A1 — Standalone Trellis Crate (`rune-ui/crates/trellis/`)**: an independent, content-agnostic tiling workspace crate porting `@danfessler/trellis` 0.3.0 (`dist/index.js` 5,220 lines, `dist/index.d.ts` 567 lines, `dist/style.css` 951 lines) and `@danfessler/trellis-react` 0.3.0 one-to-one to Rune. It depends **ONLY** on `rune`, `serde`, and `serde_json` — **zero dependencies on `theuth`** (no wire, rpc, session, sidebar, or tile types). Generic over host application state `S` via `ViewRenderer<S>` and `WorkspaceAccess<S>`, it owns the layout tree (`SplitNode`, `PanelNode`, `StageNode`, `FloatingPanel`, `HiddenPanel`), `LayoutDocument` sanitization/normalization, spatial navigation & maximize/frame mode, pointer/keyboard resize with seam snapping, tab strips & context menus, drag-and-drop with live reflow `DROP_SLOT` & drop-zone overlays, pop-out hooks, persistence/serialization, keymap & gesture keys, all 4 stock themes (`Dark`, `Light`, `Frost`, `Onyx`) + `--trellis-*` token overrides, and exact `motion.ts` physics (`RectSpring`, `LayoutTween`, `DOCK_EASE`).
- **Part A2 — Theuth Panes & Tiles Adapter (`rune-ui/src/panes/`)**: one Rust file per React adapter file (`lib/panes.ts`, `lib/tiles.ts`, `lib/tile-arrival.ts`, `lib/tile-shell.ts`, `lib/layout-agent.ts`, `lib/popout.ts`, `components/chat/Panes.tsx`, `pane-leaf.tsx`, `PopoutButton.tsx`, `WebFrame.tsx`, `web-native-frame.ts`, `components/tiles/*` including all 22 `kinds/*.tsx`, and `components/chat/floating/*`). Wraps `trellis::Workspace`, maps theuth tile kinds (`chat`, `draft`, `web`, and `tile:<kind>`), Space layout memory, sidebar split/drag hooks, `PanesTabClose` rules, agent `pane_manage` / `show_*` layout commands, and secondary pop-out windows via `Tx::open_shared_window`. Unported surface tile kinds (notes editor, whiteboard, decks, terminals, settings, browser, codemap, VM, window, plugin, skill, tasks-graph, new-task) render inside a real `TileFrame` with a clearly-marked placeholder body and complete pane/tab chrome. `src/panes/tests.rs` pins all 9 theuth Trellis test suites.
- **Part B — The Session View (`rune-ui/src/session/`)**: replaces `app::session_placeholder` with full `LiveSession` (`Route::Session(id)` and chat pane leaves), history loading + live `subscribe_events` reduction, virtualized `Transcript` with scroll anchoring / follow-on-stream / jump-to-latest / load-earlier / Grok turn ruler / entrance animations, session `Header` + menus + `MemoryPanel` + `LoadoutHost` + `ContextView` + sheets + banners, and **every** row, card, block, fence renderer (`json-render` full 62-component catalog, `openui`, `mermaid`, `typst`, `model3d`, runnable `cells`, `widgets`), media viewer/player, approval/ask/secret card, and session-mode `Composer`. **Decoupling invariant**: `src/session/` is just one kind of content rendered inside a Trellis view via `src/panes/pane_leaf.rs`, and `src/session/` MUST NEVER import `trellis`.
- **Part C — Status Bar & Composer Strips/Pills (`rune-ui/src/status/`)**: the 22 px global bottom `StatusBar` (`WorkspaceChip`, `PauseAll`, `NoticeHistory`, `StatusDot`, `QueuedChip`, `NeedsYou`, Plucked-Cord sparkline, `DesktopViewingPill`, `PublicSharePill`, `EventsChip`), the session composer-above strip & Folded Horizon `BackgroundArea`/`BackgroundCard` drawer (`TrayItems`, `SubagentStrip`, `DocsTray`, `LinksTray`, `HeldStrip`, `AdvisorPill`, `WebPill`, `DoubleChip`, `ToolEnvChips`, `ContactAllowStrip`, `Pulse`), `StreamRail` + `StreamHeaderPills` + `StreamDrawer`, and session-mode `Composer` wiring (queued sends, stop/hold, held deadline).

No local checkout of `anomalyco/opencode` exists in this workspace (`/Users/sky/Develop/misc/rune` only includes `rune-theme-opencode`); Surface 3 does **not** add an `opencode` dependency and instead builds directly on `rune`, `rune-kit` styled with theuth's `Tok` palette via `crate::theme_kit::kit(cx)`, and our standalone `trellis` crate.

---

## 3.1 Crate & Feature Reuse Map

| Render Kind / Feature | Rune Crate & Feature | Primary APIs Used |
| --- | --- | --- |
| Assistant & user markdown, GFM tables, lists, footnotes, inline code, links, streaming incremental cache | `rune-kit` (`markdown`, `syntax`, `math`) | `rune_kit::Markdown`, `MarkdownStyle`, `kit(cx)` |
| Syntax-highlighted code blocks & file viewer (`FileView`, `FileViewCard`, `CellEditor`) | `rune-kit` (`syntax`, `code-editor`) | `rune_kit::syntax`, `rune_kit::CodeEditor`, `CodeView` |
| Unified & split code diffs (`DiffView`, `DiffViewCard`, `DiffBody`, `json-render` `Diff`) | `rune-kit` (`diff` via `syntax` / core) | `rune_kit::diff::{DiffView, PreparedDiff, DiffLook}` |
| Mermaid diagrams (`Mermaid.tsx`, `MermaidView`, markdown `mermaid` fence) | `rune-kit` (`mermaid`) | `rune_kit::mermaid` (17 native diagram types) |
| LaTeX / display math inside markdown fences | `rune-kit` (`math`) | Built into `rune_kit::Markdown` sandboxed ratex-math |
| Charts (`BarChart`, `LineChart` in `surface/diagrams/`) | `rune-kit` (`chart`) | `rune_kit::BarChart`, `rune_kit::LineChart` |
| Structured tables (`Table` in `surface/registry.tsx`, `ContextView`) | `rune-kit` (`table`) | `rune_kit::Table`, `TableStyle` |
| Timelines (`Timeline`, `TimelineAxis`, `Gantt` helpers) | `rune-kit` (`timeline`) | `rune_kit::timeline::Timeline` |
| Pan/zoom diagrams & large SVGs (`DiagramFrame`, `Graph`, `Sequence`, `TreeDiagram`, `Treemap`, `Sankey`) | `rune-kit` (`zoom-pan`) + `rune::Canvas`/`Shape` | `rune_kit::zoom_pan::ZoomPan` |
| Image viewer, compare wipe slider, lightbox, annotations (`ImageMediaCard`, `ImageCompareCard`, `ImageGalleryLightbox`, `AnnotationLayer`) | `rune-kit` (`media-viewer`) + `rune` (`png`, `jpeg`, `webp`, `gif`, `svg-raster`) | `rune_kit::media_viewer::{MediaViewer, MediaViewerState, ViewerMode, WipeOrientation, AnnotationTool, AnnotationStroke, ViewerCamera, hit_test_wipe_handle}` |
| PDF previews (`ArtifactsCard`, `MediaTile`, `Attachments`) | `rune` (`pdf-preview` enabled by default) | Rune native PDF page rasterizer + page pager |
| Video & audio playback (`MediaPlayerCard`, `VideoCard`, `AudioCard`) | `rune` (`media`, `macos-media` enabled by default; re-exports `rune-media-av` / `rune-media-surface`) | Native AVFoundation/Metal player surfaces + waveform peaks canvas; headless scenes render deterministic poster/waveform frame |
| ANSI job logs & cell stdout/stderr (`TerminalViewer`, `JobLogTile`, `ansi-output`) | `rune-kit` (`ansi-log`) | `rune_kit::ansi_log::{AnsiLog, AnsiLogView}` |
| Standalone tiling workspace, tab strips, splits, resize, DnD overlays, maximize/stage, persistence, keymaps | `trellis` (`rune-ui/crates/trellis`, depends ONLY on `rune`, `serde`, `serde_json`) | `trellis::{Workspace, WorkspaceAccess, ViewRenderer, workspace_view, LayoutDocument, ThemeTokens}` — 1:1 port of `@danfessler/trellis` 0.3.0 |
| Virtualized transcript, scroll anchoring, stick-to-bottom | `rune` (`virtual-list` enabled by default) | `El::virtual_rows`, `El::virtual_rows_version`, `El::virtual_rows_append_only`, `El::virtual_rows_prefix_version`, `ScrollSpec::stick_bottom`, `El::stick_bottom_stop_at`, `Tx::read_anchors`, `Tx::scroll_to_anchor`, `Tx::scroll_to_bottom`, `Tx::release_stick_bottom` |
| Pop-out windows (`PopoutButton`, `TileFrame` popOut) | `rune` (`desktop-shell` enabled by default) | `Tx::open_shared_window`, `SharedWindowSpec<State>`, `Cx::window_key`, `Tx::window_key` |
| Animations, `RectSpring`/`LayoutTween`, & Plucked-Cord spring | `rune` (`rune-motion` re-exported) | `Spring`, `Anim`, `Curve::tween`, `LoopSpec`, `El::transition_motion`, `El::frame_motion`, `Tx::motion` |

---

## 3.2 Module Layout

```text
rune-ui/crates/trellis/           # Part A1 — Standalone content-agnostic Trellis 0.3.0 crate (ZERO theuth deps)
  Cargo.toml                      # Depends ONLY on `rune`, `serde`, `serde_json`
  src/
    lib.rs                        # Public API re-exports matching `@danfessler/trellis/dist/index.d.ts` 1:1
    model.rs                      # [trellis-model] All core data types, traits (`ViewRenderer<S>`), options, events
    tree.rs                       # [trellis-model] Pure tree ops (split, insert, move, remove, collapse, normalize)
    document.rs                   # [trellis-model] LayoutDocument queries, PanelLocation, empty_document, cloning
    builder.rs                    # [trellis-model] Declarative LayoutSpec builder (`spec::*`, `create_document`)
    sanitize.rs                   # [trellis-model] Document sanitizer (orphans, empty panels, weights, floating/hidden, missing types)
    spatial.rs                    # [trellis-model] Directional neighbor search (2D rect geometry) + seam detection
    view.rs                       # [trellis-model] View registry, ViewRules/ViewAllow resolution, ViewInstance lifetime & reuse policy
    layout.rs                     # [trellis-layout-resize] Recursive pixel rect solver (`layout_rects`), LayoutMetrics, stage/framing rects
    resize.rs                     # [trellis-layout-resize] Interactive split divider drag, min-size clamping, double-click equalize, seam snap
    navigation.rs                 # [trellis-layout-resize] Focus/select, cycle, directional nav, maximize/frame toggle, Stage & Hidden dock/restore
    workspace.rs                  # [trellis-layout-resize] `Workspace` controller + `WorkspaceAccess<S>` + `workspace_view` root Rune renderer
    tabs.rs                       # [trellis-tabs] Tab strip (`auto`/`always`/`never`), overflow scroll, inactive-tab close without activate, tab reorder
    panel.rs                      # [trellis-tabs] Panel chrome, floating panel window frame + 8-edge resize, hidden dock pills, focus ring
    menu.rs                       # [trellis-tabs] Built-in panel & tab context menus (split H/V, float/dock, maximize, close, close others, custom hooks)
    popout_hooks.rs               # [trellis-tabs] Host-supplied pop-out / tear-off request hooks (`PopoutRequest`)
    dnd.rs                        # [trellis-dnd] Drag state machine (6 px threshold, tab reorder, panel/edge/center/float targets, live reflow `DROP_SLOT`, 350 ms click suppress)
    drop_overlay.rs               # [trellis-dnd] Ghost preview (380x260 compact, 280 ms pickup / 150 ms settle), drop-slot highlight, source-slot fade
    persist.rs                    # [trellis-persist-keys] StorageBackend (`MemoryStorage`, `FileStorage`), debounced save/load, schema version & migration
    keymap.rs                     # [trellis-persist-keys] 19 default commands, Mod/Alt/Shift combo matcher, `format_combo`, custom keymap overrides
    gestures.rs                   # [trellis-persist-keys] Modifier gesture keys (float, swap, copy, force-tab, force-split) + pointer hit helpers
    tests.rs                      # [trellis-persist-keys] Standalone unit & headless tests pinning `@danfessler/trellis` 0.3.0 semantics
    style.rs                      # [trellis-style-motion] All 4 built-in themes (Dark/Light/Frost/Onyx), `ThemeTokens`, CSS var parity (`style.css`)
    motion.rs                     # [trellis-style-motion] `RectSpring` (k=210, c=29), `LayoutTween` (460 ms easeOutQuint), `trellis-appear` (220 ms), `DOCK_EASE`

rune-ui/src/
  theme_kit.rs                    # Kit bridge (`theme_kit::kit(cx)`), `trellis_tokens(&Tok, dark) -> trellis::ThemeTokens`, `chart_palette`
  panes/                          # Part A2 — Theuth adapter layer (1 Rust file per React file)
    mod.rs                        # Frozen seams: `PanesState`, `TileKind` (24), `TileRecord`, `DragPayload`, `DropEdge`, `PopoutTarget`, app entrypoints
    lib_panes.rs                  # [panes-adapter-core] Port of `lib/panes.ts`: wraps `trellis::Workspace`, Space layouts, closed stack, sidebar drag, serialize/apply
    lib_tiles.rs                  # [panes-adapter-core] Port of `lib/tiles.ts`: deterministic tile IDs, tile store, refresh/retarget, open_tile
    lib_tile_arrival.rs           # [panes-adapter-core] Port of `lib/tile-arrival.ts`: arrival tracking & unseen badge pulse
    lib_tile_shell.rs             # [panes-adapter-core] Port of `lib/tile-shell.ts`: tile shell insets & header metrics
    lib_layout_agent.rs           # [panes-adapter-core] Port of `lib/layout-agent.ts`: `LayoutCommandRequested`/`Resolved` -> `answer_layout_command` RPC
    panes.rs                      # [panes-adapter-core] Port of `components/chat/Panes.tsx`: mounts `trellis::workspace_view` via `TheuthViewRenderer`, EmptyWorkspace, sidebar drag overlay
    pane_leaf.rs                  # [panes-adapter-core] Port of `components/chat/pane-leaf.tsx`: dispatches `chat` -> `crate::session::view_live_session`, `draft`, `web`, `tile:<kind>`
    tests.rs                      # [panes-adapter-core] Headless tests pinning all 9 theuth Trellis test suites
    lib_popout.rs                 # [panes-adapter-tiles] Port of `lib/popout.ts`: `SharedWindowSpec` secondary window builder & window-key routing
    popout_button.rs              # [panes-adapter-tiles] Port of `components/chat/PopoutButton.tsx`
    web_frame.rs                  # [panes-adapter-tiles] Port of `components/chat/WebFrame.tsx`
    web_native_frame.rs           # [panes-adapter-tiles] Port of `components/chat/web-native-frame.ts`
    tiles/
      mod.rs                      # [panes-adapter-tiles] Tile module exports
      tile_frame.rs               # [panes-adapter-tiles] Port of `components/tiles/TileFrame.tsx` (52 px header chrome, sidebar toggle, back, title/meta, controls, popOut, close)
      tile_context.rs             # [panes-adapter-tiles] Port of `components/tiles/tile-context.tsx` (`TileContext`, `TileAlone`)
      registry.rs                 # [panes-adapter-tiles] Port of `components/tiles/registry.ts` (tile kind -> real Surface 3 body or clearly-marked placeholder)
      open.rs                     # [panes-adapter-tiles] Port of `components/tiles/open.ts` (open helpers + `talk_pane_to_keep`)
      host.rs                     # [panes-adapter-tiles] Port of `components/tiles/TileHost.tsx`
      types.rs                    # [panes-adapter-tiles] Port of `components/tiles/types.ts`
      kinds/
        mod.rs                    # [panes-adapter-tiles] Re-exports all 22 kind modules
        archive.rs, artifact.rs, browser.rs, codemap.rs, context.rs, diagram.rs, diff.rs, file.rs, jobs.rs, media.rs, memory.rs, new_task.rs, note.rs, plugin.rs, prompt.rs, skill.rs, tasks_graph.rs, terminals.rs, view.rs, vm.rs, whiteboard.rs, window.rs  # [panes-adapter-tiles] 1 file per `components/tiles/kinds/*.tsx`
    floating/
      mod.rs                      # [panes-adapter-tiles] Floating chat dock exports
      floating_composer_dock.rs   # [panes-adapter-tiles] Port of `components/chat/floating/FloatingComposerDock.tsx`
      reply_bubble.rs             # [panes-adapter-tiles] Port of `components/chat/floating/ReplyBubble.tsx`
      session_chip.rs             # [panes-adapter-tiles] Port of `components/chat/floating/SessionChip.tsx`
      open_session.rs             # [panes-adapter-tiles] Port of `components/chat/floating/openSession.ts`
      use_close_on_canvas.rs      # [panes-adapter-tiles] Port of `components/chat/floating/useCloseOnCanvas.ts`
      use_turn_reply.rs           # [panes-adapter-tiles] Port of `components/chat/floating/useTurnReply.ts`
    scenes.rs                     # [s3-scenes] Panes headless scenes (2x2 split + tab groups, drag overlay, empty workspace, light & dark)

  session/                        # Part B — Live session view, transcript, all cards/blocks/fences/banners (ZERO `trellis` imports)
    mod.rs                        # Frozen seams: SessionState, SessionSlice, Entry, EntryKind (26), Row (8), CardCtx, dispatch signatures
    store.rs                      # [session-store] Per-session slice storage, load_session pagination, freshness guard, pinning
    reduce.rs                     # [session-store] Full subscribe_events reducer (deltas, tool lifecycle, prompts, turns, subagents, artifacts, cells)
    rows.rs                       # [session-store] Entry -> Row folding (ToolRunCard runs, ActivityGroupCard groups, Gaps, Groups, Batches, Prompts, Forms)
    approvals_store.rs            # [session-store] Pending approvals, approval groups, secret batching, asks, element forms, RPC resolvers
    describe.rs                   # [session-store] Tool/entry one-line summaries, editDiff builder, injected tag parsers (voice/spoken/meeting/broadcast)
    scroll.rs                     # [session-store] Scroll anchor tracking, stick-bottom state machine, jump requests, entrance tracker
    live_session.rs               # [session-transcript-messages] LiveSession shell (Header + Banners + Transcript + StreamRail + BackgroundArea + ComposerRow)
    transcript.rs                 # [session-transcript-messages] Virtualized transcript (`El::virtual_rows`), stick-bottom, jump-to-latest, load-earlier, fork divider, NextSteps, PendingNoteBubble, live activity bar
    message.rs                    # [session-transcript-messages] Message dispatcher across all 26 EntryKind variants + Tombstone + Card + AskedDuring + PromptCard + FormPromptCard
    ruler.rs                      # [session-transcript-messages] Grok-style right-edge turn ruler ticks & jump-on-click
    search_session.rs             # [session-transcript-messages] In-session find bar (Cmd+F), match navigation, highlight state
    chrome.rs                     # [session-transcript-messages] ObservedBar, BroadcastDialog, Reserve, Stamp, disclosure, ShakeFence, subscription-limit notice
    message_user.rs               # [session-transcript-messages] MessageUser bubble, attachments, edit/resend/fork affordances, voice note/spoken rendering
    message_assistant.rs          # [session-transcript-messages] MessageAssistant streaming markdown (`rune_kit::Markdown`), streaming caret, custom fence dispatch (json-render, openui, mermaid, typst, model3d, cell), action bar (copy, speak, fork, branch), Stamp
    message_reasoning.rs          # [session-transcript-messages] MessageReasoning collapsible thinking block (streaming pulse, duration, auto-collapse)
    message_simple.rs             # [session-transcript-messages] MessageCompacted, MessageInfo, MessageVision, AdvisorNoteCard, StreamNoteRow, MeetingCard, LongText
    error_card.rs                 # [session-transcript-messages] ErrorCard (rate limit, auth, context overflow, `<message_file>` attachment, retry/switch model)
    citations.rs                  # [session-transcript-messages] `theuth://` CitationLink chips, hover previews, TaskKeyText resolution, Attachments & AttachChip
    header.rs                     # [session-header] 52 px session Header (title, edit, badges, mode/project, StreamHeaderPills, PopoutButton, actions, HeaderMenu)
    header_menu.rs                # [session-header] HeaderMenu + session-mode SessionMenu (rename, pin, fork, rewind, share, memory, context, prompt, loadout, jobs, tools, messaging, archive, delete)
    memory_panel.rs               # [session-header] MemoryPanel (facts, episodes, epochs, context overrides, harvester status)
    loadout.rs                    # [session-header] LoadoutHost, LoadoutPanel, RestartDialog (profiles, tool overrides, restart with profiles)
    sheets.rs                     # [session-header] ToolsSheet, MessagingSheet, JobsSheet
    context_view.rs               # [session-header] Model's-eye ContextViewBody, PromptViewBody, WindowBar, BlockCard, token breakdown
    banners.rs                    # [session-header] ResumeBanner, OrphansBanner, PauseAllBanner, OwnerOfflineCard, CommunicationNotice, FallbackNotice, AgentTileBanner, SharedBanner, PrivateStrip, UnreachableCard
    message_peer.rs               # [session-peers-harness] MessagePeer, GuestMessage, PeerGroup, peer identity colours & provenance
    peers.rs                      # [session-peers-harness] Peers panel, RosterCard, PresenceChip, ContactFiles
    send_card.rs                  # [session-peers-harness] SendCard, SentResults, jump-to-peer-message
    harness_cards.rs              # [session-peers-harness] All 13 harness cards (Autoresearch, Broadcast, ChildLost, ChildState, ContactInbox, ContactMessage, Desk, EngineRestart, Moved, ParentView, Resume, StreamStart, Wake)
    share_chat.rs                 # [session-peers-harness] ShareChatDialog & live chat-share guest management (`chatshare/*`)
    misc_cards.rs                 # [session-peers-harness] BoardCard, BoardQuoteCard, InvokeCard, SkillCard
    message_tool.rs               # [session-tools-core] MessageTool dispatcher (all 22+ specialized tool families + PlainTool + ReminderCard)
    tool_run_card.rs              # [session-tools-core] ToolRunCard (folded consecutive tool calls; collapsed chevron/summary/chips/spinner, expanded real nested cards)
    activity_group_card.rs        # [session-tools-core] ActivityGroupCard (folded non-prose activity group with real nested expansion)
    code_cards.rs                 # [session-tools-core] DiffView, DiffViewCard, FileViewCard, DiffBody (`rune_kit::diff::DiffView`), FileView (`rune_kit::syntax`)
    job_card.rs                   # [session-tools-core] JobCard, ScrapeCard, ScreenContextCard, ShowTimeCard, ViewOpenedCard
    mcp_app_card.rs               # [session-tools-rich] McpAppFrame / McpAppCard (interactive MCP app tool call status, controls, open-in-tile)
    view_cards.rs                 # [session-tools-rich] WebViewCard, PtyViewCard, WindowViewCard, NoteViewCard, WhiteboardViewCard, DesktopHandoffCard, BrowserLive, BrowserTargets, TerminalViewer (`rune_kit::ansi_log`)
    web_archive_card.rs           # [session-tools-rich] WebArchiveCard (snapshot selector, page preview, open archive tile)
    share_publish_card.rs         # [session-tools-rich] SharePublishCard, SharePublishApproval (`public-share/*`)
    env_profile_cards.rs          # [session-tools-rich] Inline EnvRequest/EnvDraft/EnvLogin/ProfileDraft tool cards
    approval_card.rs              # [session-approvals] ApprovalCard (single tool approval: approve/once/session/always/deny + reason + countdown + diff preview)
    approval_group_card.rs        # [session-approvals] ApprovalGroupCard (multi-item grouped approvals, per-item overrides, collapseAfter)
    batch_approval_card.rs        # [session-approvals] BatchApprovalCard (batched secret approvals, allowSessionRemember, seal timer)
    ask_card.rs                   # [session-approvals] AskCard (pending multi-question form + draft persistence) & AnsweredAskCard
    element_form_card.rs          # [session-approvals] ElementFormCard (structured dynamic form requested by agent -> answer_element_form)
    secret_cards.rs               # [session-approvals] SecretRequestCard (entry/expiry/destination/unlock) & SecretShowCard (timed reveal/copy)
    todo_card.rs                  # [session-approvals] TodoCard (task list progress bar, status icons, collapse/expand)
    artifact_card.rs              # [session-artifacts] ArtifactCard (code/html/svg/mermaid/pdf/csv/markdown/image preview, version switcher, export, open in tile/panel)
    artifact_panel.rs             # [session-artifacts] ArtifactPanel (side sheet when not tileable), ArtifactsCard (tray summary), HtmlPage, Viewer, ArchiveView
    mermaid_card.rs               # [session-artifacts] Mermaid.tsx & MermaidView (`rune_kit::mermaid` + source toggle + fullscreen DiagramTile)
    typst_card.rs                 # [session-artifacts] TypstBlock + TypstDocPane / TypstPage / PageStrip / Present (renders compiled SVG/PNG pages via `typst_render` RPC)
    model3d_card.rs               # [session-artifacts] Model3dFence + model3d stage/toolbar/camera-preset/export (renders engine-baked preview PNGs via `model_render` + interactive preset/orbit RPC calls)
    diagram_frame.rs              # [session-artifacts] DiagramFrame (zoom/pan via `rune_kit::zoom_pan`, copy/export SVG, open DiagramTile) & FenceSnapshot responder
    media_image.rs                # [session-media] ImageMediaCard (zoom/pan via `rune_kit::media_viewer`, caption, open MediaTile)
    media_compare.rs              # [session-media] ImageCompareCard (before/after wipe slider via `rune_kit::media_viewer::ViewerMode::Wipe`)
    media_gallery.rs              # [session-media] ImageGalleryLightbox (grid + filmstrip + keyboard nav + zoom)
    media_player.rs               # [session-media] MediaPlayerCard, VideoCard, AudioCard (transport, scrub bar, waveform peaks, captions, thumbnails, speed/volume/mute)
    media_annotations.rs          # [session-media] AnnotationLayer (draw/pin/text/eraser strokes synced via media_notes RPC)
    surface/
      mod.rs                      # [session-surface-core] SurfaceSpec, SurfaceNode, FenceContext, JsonRenderFence entry
      parse.rs                    # [session-surface-core] Incremental streaming JSONL/patch parser & bare-element normalization
      catalog.rs                  # [session-surface-core] Full 62-component schema registry & prop validation
      registry.rs                 # [session-surface-core] 37 core + deck UI components (Card..ResultBanner, Excerpt, Tag)
      openui.rs                   # [session-surface-core] OpenUIFence parser & component renderer
      widgets.rs                  # [session-surface-core] WidgetRenderer & widget_render responder
      diagrams/
        mod.rs                    # [session-surface-diagrams-charts] Diagram dispatcher + shared axis/legend/tooltip/palette helpers
        charts.rs                 # [session-surface-diagrams-charts] BarChart, LineChart, ScatterChart, RadarChart, Waterfall, Funnel (`rune_kit::chart` + `Canvas`)
        flow_area.rs              # [session-surface-diagrams-charts] Treemap, Sankey, Venn
        matrix.rs                 # [session-surface-diagrams-charts] Heatmap, Quadrant
        graph.rs                  # [session-surface-diagrams-graphs] Graph (layered DAG / force layout + node/edge selection), GraphDelta, StateMachine, Entities, TreeDiagram
        sequence.rs               # [session-surface-diagrams-graphs] Sequence diagram (lifelines, activation bars, sync/async/return messages, alt/loop frames)
        process.rs                # [session-surface-diagrams-graphs] Loop, Layers, Journey, Fishbone, Swimlane
        schedule.rs               # [session-surface-diagrams-graphs] Gantt, Kanban, TimelineAxis (`rune_kit::timeline`)
    cells/
      mod.rs                      # [session-cells] CellState, CellRunView, CellFence public entry
      store.rs                    # [session-cells] Cell run/kernel/output store + subscribe_events cell reducer
      cell_fence.rs               # [session-cells] Cell, CellFence, CellEditor (`rune_kit::CodeEditor`), CodeTokens, GuestCell, LineConfirm
      outputs.rs                  # [session-cells] Outputs router, ResultCard, ansi-output (`rune_kit::ansi_log`), image-output, json-output, traceback-output
      kernel_strip.rs             # [session-cells] KernelStrip (interpreter picker, restart, close, status dot)
      runbook.rs                  # [session-cells] RunbookBar (Run all, promote to note, reply-note link)
    scenes.rs                     # [s3-scenes] Kitchen-sink transcript (light & dark), tool families, approvals/asks/secrets, json-render/diagrams/mermaid/typst/cells, media/artifacts, header/memory/context-view

  status/                         # Part C — Global status bar, composer strips/pills, Folded Horizon drawer, stream rail/drawer
    mod.rs                        # Frozen seams: StatusState, NoticeItem, EventRate, TrayState, StreamInspectorState, public entrypoints
    store.rs                      # [status-bar] Notices ring buffer + expiry, 60 s event-rate ring, pause-all state, desktop-viewing, public-shares, events-status
    model.rs                      # [status-bar] Tone/Dot model, liveState (5 s grace), KIND_TAG, Plucked-Cord cubic-Bezier sparkline geometry + spring energy
    parts.rs                      # [status-bar] StatusDot, KindTag, QueuedChip, NeedsYou count, Reconnect countdown + Relaunch offer
    bar.rs                        # [status-bar] 22 px global StatusBar (left: WorkspaceChip + engine dot/name + PauseAll + QueuedChip + NeedsYou; center: animated Notice slot; right: DesktopViewingPill + PublicSharePill + EventsChip + Plucked-Cord sparkline + ev/s)
    workspace_chip.rs             # [status-bar] WorkspaceChip (colour dot, slide transition on switch, workspace switcher popover)
    pause_all.rs                  # [status-bar] PauseAll toggle chip & confirmation popover
    notice_history.rs             # [status-bar] NoticeHistory popover (filter, dismiss, clear all, sticky action buttons)
    background_area.rs            # [status-composer] BackgroundArea + BackgroundCard + Folded Horizon expand/collapse animation (jobs, terminals, subagents, todos, artifacts, docs, links)
    tray_items.rs                 # [status-composer] TrayItems horizontal overflow fitter (`tray_fit`), drag-to-split pills (`tray_drag`), DocsTray, LinksTray, CategoryMark
    subagent_strip.rs             # [status-composer] SubagentStrip (live child/subagent pills, blinking activity dot, archive-finished action)
    composer_pills.rs             # [status-composer] AdvisorPill, WebPill, DoubleChip, ToolEnvChips, ContactAllowStrip, Pulse, StopHoldMenu + popovers
    held_strip.rs                 # [status-composer] HeldStrip (held messages with countdown deadline, Release now / Discard actions)
    session_composer.rs           # [status-composer] Session-mode ComposerRow (wide toggle, session queued sends via `crate::composer`, stop/hold menu, live `ContextMeter`/`CostPill`)
    streams_store.rs              # [status-composer] Stream lane state, visible-row Y-offset map, docked vs overlay drawer state
    stream_rail.rs                # [status-composer] StreamRail (vertical aligned side-stream markers beside transcript)
    stream_header_pills.rs        # [status-composer] StreamHeaderPills (compact stream indicator chips in session Header)
    stream_drawer.rs              # [status-composer] StreamDrawer (docked/overlay read-only sub-stream transcript viewer)
    scenes.rs                     # [s3-scenes] Status bar (all chips, notice history open, workspace chip menu open, pause-all active), background tray expanded & collapsed, stream rail + drawer
```

---

## 3.3 Part B Exhaustive Inventory Checklist

Every React component, row variant, entry kind, tool card, fence renderer, `json-render` catalog entry, diagram kind, cell output, banner, sheet, and header control in the session view is listed below. **Nothing is out of scope** (only unported tile bodies in Part A2 render placeholder bodies inside a real `TileFrame`).

| # | React Component / Render Kind | Source Path (`crates/desktop/ui/src/...`) | Owner Lane | Rust Target File | Rune Crate / Primitive |
| --- | --- | --- | --- | --- | --- |
| 1 | `c.$session` route & `LiveSession` | `routes/c.$session.tsx`, `components/chat/LiveSession.tsx` | `session-transcript-messages` | `src/session/live_session.rs` | `rune` flex layout |
| 2 | `Transcript` (virtualized list, scroll anchor, stick-bottom, load-earlier, jump-to-latest, fork divider, live activity bar) | `components/chat/Transcript.tsx` | `session-transcript-messages` | `src/session/transcript.rs` | `El::virtual_rows`, `ScrollSpec::stick_bottom`, `Tx::read_anchors`, `Tx::scroll_to_anchor` |
| 3 | `Ruler` (right-edge turn ticks) | `components/chat/Transcript.tsx` (`Ruler`) | `session-transcript-messages` | `src/session/ruler.rs` | `rune` positioned overlay |
| 4 | `Row::Gap` (time gap divider) | `components/chat/rows.ts`, `Transcript.tsx` | `session-transcript-messages` | `src/session/transcript.rs` | `rune` row + hairline |
| 5 | `Row::Entry` dispatcher (`Message`, `Tombstone`, `Card`, `AskedDuring`) | `components/chat/Message.tsx` | `session-transcript-messages` | `src/session/message.rs` | `rune` match dispatch |
| 6 | `Row::Prompt` (`PromptCard`) | `components/chat/Message.tsx` | `session-transcript-messages` | `src/session/message.rs` | delegates to `session-approvals` |
| 7 | `Row::Form` (`FormPromptCard` / `ElementFormCard`) | `components/chat/ElementFormCard.tsx` | `session-approvals` | `src/session/element_form_card.rs` | `crate::ui` form controls |
| 8 | `Row::Run` (`ToolRunCard` folded tool calls) | `components/chat/ToolRunCard.tsx` | `session-tools-core` | `src/session/tool_run_card.rs` | `rune` collapsible + nested cards |
| 9 | `Row::Activity` (`ActivityGroupCard` folded non-prose) | `components/chat/ActivityGroupCard.tsx` | `session-tools-core` | `src/session/activity_group_card.rs` | `rune` collapsible + nested cards |
| 10 | `Row::Group` (`ApprovalGroupCard`) | `components/chat/ApprovalGroupCard.tsx` | `session-approvals` | `src/session/approval_group_card.rs` | `crate::ui` cards + buttons |
| 11 | `Row::Batch` (`BatchApprovalCard`) | `components/chat/BatchApprovalCard.tsx` | `session-approvals` | `src/session/batch_approval_card.rs` | `crate::ui` cards + countdown |
| 12 | `EntryKind::User` (`MessageUser`, attachments, voice note, spoken, edit/fork) | `components/chat/MessageUser.tsx`, `Attachments.tsx`, `AttachChip.tsx` | `session-transcript-messages` | `src/session/message_user.rs` | `rune_kit::Markdown` + `crate::ui` |
| 13 | `EntryKind::User` -> `MeetingCard` (injected meeting brief) | `components/chat/MeetingCard.tsx` | `session-transcript-messages` | `src/session/message_simple.rs` | `crate::ui` card |
| 14 | `EntryKind::User` -> `BroadcastCard` / `AppInputCard` | `components/chat/HarnessCards.tsx` | `session-peers-harness` | `src/session/harness_cards.rs` | `crate::ui` card |
| 15 | `EntryKind::Assistant` (`MessageAssistant`, streaming markdown, caret, action bar, `Stamp`, `Reserve`) | `components/chat/MessageAssistant.tsx`, `Stamp.tsx`, `Reserve.tsx` | `session-transcript-messages` | `src/session/message_assistant.rs` | `rune_kit::Markdown` (`markdown`, `syntax`, `math`) |
| 16 | `EntryKind::Reasoning` (`MessageReasoning` thinking block) | `components/chat/MessageReasoning.tsx` | `session-transcript-messages` | `src/session/message_reasoning.rs` | `rune` collapsible + `rune_motion` |
| 17 | `EntryKind::Tool` dispatcher (`MessageTool`, `PlainTool`, `ReminderCard`) | `components/chat/MessageTool.tsx`, `tool-card.ts` | `session-tools-core` | `src/session/message_tool.rs` | `rune` collapsible + `crate::ui` |
| 18 | `EntryKind::Tool` -> `SendCard` & `SentResults` | `components/chat/SendCard.tsx`, `SentResults.tsx` | `session-peers-harness` | `src/session/send_card.rs` | `crate::ui` card + jump trigger |
| 19 | `EntryKind::Tool` -> `JobCard` (shell/bg jobs) | `components/chat/JobCard.tsx` | `session-tools-core` | `src/session/job_card.rs` | `rune_kit::ansi_log` preview + tile open |
| 20 | `EntryKind::Tool` -> `DiffView` / `DiffViewCard` / `DiffBody` | `components/chat/DiffView.tsx`, `DiffViewCard.tsx`, `components/code/DiffBody.tsx` | `session-tools-core` | `src/session/code_cards.rs` | `rune_kit::diff::DiffView` |
| 21 | `EntryKind::Tool` -> `FileViewCard` / `FileView` | `components/chat/FileViewCard.tsx`, `components/code/FileView.tsx` | `session-tools-core` | `src/session/code_cards.rs` | `rune_kit::syntax` + line gutter |
| 22 | `EntryKind::Tool` -> `ScrapeCard`, `ScreenContextCard`, `ShowTimeCard`, `ViewOpenedCard` | `components/chat/{Scrape,ScreenContext,ShowTime,ViewOpened}Card.tsx` | `session-tools-core` | `src/session/job_card.rs` | `crate::ui` card + icon |
| 23 | `EntryKind::Tool` -> `McpAppFrame` / `McpAppCard` | `components/chat/McpAppFrame.tsx` | `session-tools-rich` | `src/session/mcp_app_card.rs` | `crate::ui` card + RPC status |
| 24 | `EntryKind::Tool` -> `WebViewCard`, `PtyViewCard`, `WindowViewCard`, `NoteViewCard`, `WhiteboardViewCard`, `DesktopHandoffCard` | `components/chat/{WebView,PtyView,WindowView,NoteView,WhiteboardView,DesktopHandoff}Card.tsx` | `session-tools-rich` | `src/session/view_cards.rs` | `crate::ui` card + tile open callback |
| 25 | `EntryKind::Tool` -> `WebArchiveCard` | `components/chat/WebArchiveCard.tsx` | `session-tools-rich` | `src/session/web_archive_card.rs` | `crate::ui` card + snapshot list |
| 26 | `EntryKind::Tool` -> `SharePublishCard` & `SharePublishApproval` | `components/public-share/*` | `session-tools-rich` | `src/session/share_publish_card.rs` | `crate::ui` card + approval buttons |
| 27 | `EntryKind::Tool` -> `Env*` & `ProfileDraft` inline tool cards | `components/chat/MessageTool.tsx` (env/profile branches) | `session-tools-rich` | `src/session/env_profile_cards.rs` | `crate::ui` card + RPC actions |
| 28 | `EntryKind::Tool` -> `ArtifactCard` & `ArtifactPanel` & `HtmlPage` | `components/chat/ArtifactCard.tsx`, `ArtifactPanel.tsx`, `HtmlPage.tsx`, `components/artifacts/*` | `session-artifacts` | `src/session/artifact_card.rs`, `artifact_panel.rs` | `rune_kit::Markdown`/`syntax`/`mermaid` + `rune` image/pdf |
| 29 | `EntryKind::Tool` -> `TodoCard` | `components/chat/TodoCard.tsx` | `session-approvals` | `src/session/todo_card.rs` | `crate::ui` checklist + progress |
| 30 | `EntryKind::Tool` -> `InvokeCard`, `SkillCard`, `BoardCard`, `BoardQuoteCard`, `RosterCard` | `components/chat/{Invoke,Skill,Board,BoardQuote,Roster}Card.tsx` | `session-peers-harness` | `src/session/misc_cards.rs`, `peers.rs` | `crate::ui` cards |
| 31 | `EntryKind::Tool` -> `SecretRequestCard` & `SecretShowCard` | `components/chat/SecretRequestCard.tsx`, `SecretShowCard.tsx` | `session-approvals` | `src/session/secret_cards.rs` | `crate::ui` masked input + countdown |
| 32 | `EntryKind::Tool` -> `AskCard` (pending & answered) | `components/chat/AskCard.tsx` | `session-approvals` | `src/session/ask_card.rs` | `crate::ui` radio/checkbox/text form |
| 33 | `EntryKind::Tool` -> `ApprovalCard` (inline & loose) | `components/chat/ApprovalCard.tsx` | `session-approvals` | `src/session/approval_card.rs` | `crate::ui` card + `rune_kit::diff` |
| 34 | `EntryKind::Tool` -> `ImageMediaCard`, `ImageCompareCard`, `ImageGalleryLightbox`, `AnnotationLayer` | `components/media/image/*` | `session-media` | `src/session/media_image.rs`, `media_compare.rs`, `media_gallery.rs`, `media_annotations.rs` | `rune_kit::media_viewer` (`MediaViewer`, `ViewerMode::Wipe`, `AnnotationStroke`) |
| 35 | `EntryKind::Tool` -> `MediaPlayerCard`, `VideoCard`, `AudioCard` (captions, peaks, thumbnails, transport) | `components/media/player/*` | `session-media` | `src/session/media_player.rs` | `rune` (`media`/`macos-media`) + `Canvas` waveform |
| 36 | `EntryKind::Peer` (`MessagePeer`, `GuestMessage`, `PeerGroup`) | `components/chat/MessagePeer.tsx`, `PeerGroup.tsx`, `Peers.tsx` | `session-peers-harness` | `src/session/message_peer.rs`, `peers.rs` | `crate::ui` card + `rune_kit::Markdown` |
| 37 | `EntryKind::Engine`, `Desk`, `Wake`, `StreamStart`, `Resume`, `Lost`, `Child`, `Autoresearch`, `Moved`, `EngineRestart`, `ContactInbox`, `ContactMessage`, `ParentView` (all 13 harness cards) | `components/chat/HarnessCards.tsx` | `session-peers-harness` | `src/session/harness_cards.rs` | `crate::ui` cards + status badges |
| 38 | `EntryKind::File` (`ContactFiles` / file transfer card) | `components/chat/ContactFiles.tsx` | `session-peers-harness` | `src/session/peers.rs` | `crate::ui` file card + fetch/export |
| 39 | `EntryKind::CellResult` (`ResultCard`) | `components/cells/ResultCard.tsx` | `session-cells` | `src/session/cells/outputs.rs` | `rune_kit::ansi_log` + media outputs |
| 40 | `EntryKind::Vision` (`MessageVision`) | `components/chat/MessageVision.tsx` | `session-transcript-messages` | `src/session/message_simple.rs` | `rune` image thumbnail + caption |
| 41 | `EntryKind::Info`, `Compacted`, `Interrupted`, `Advisory` (`AdvisorNoteCard`), `SiblingNote` (`StreamNoteRow`), `StreamDone` | `components/chat/Message{Info,Compacted}.tsx`, `AdvisorNoteCard.tsx`, `StreamNoteRow.tsx` | `session-transcript-messages` | `src/session/message_simple.rs` | `crate::ui` dividers/cards |
| 42 | `EntryKind::Error` (`ErrorCard` + `<message_file>` attachment) | `components/chat/ErrorCard.tsx`, `error-card.ts` | `session-transcript-messages` | `src/session/error_card.rs` | `crate::ui` danger card + retry action |
| 43 | Citations (`theuth://` links), `TaskKeyText`, `LongText`, `ShakeFence` | `components/chat/Citations.tsx`, `TaskKeyText.tsx`, `LongText.tsx`, `ShakeFence.tsx` | `session-transcript-messages` | `src/session/citations.rs`, `chrome.rs` | `crate::ui` chip + popover |
| 44 | Markdown fence: `mermaid` (`Mermaid.tsx`, `DiagramFrame`, `FenceSnapshot`) | `components/chat/Mermaid.tsx`, `DiagramFrame.tsx`, `FenceSnapshot.tsx` | `session-artifacts` | `src/session/mermaid_card.rs`, `diagram_frame.rs` | `rune_kit::mermaid` + `rune_kit::zoom_pan` |
| 45 | Markdown fence: `typst` (`TypstBlock`, `TypstDocPane`, `TypstPage`, `PageStrip`, `Present`) | `components/chat/TypstBlock.tsx`, `components/typst/*` | `session-artifacts` | `src/session/typst_card.rs` | `typst_render` RPC + `rune` SVG/PNG pages |
| 46 | Markdown fence: `model3d` (`Model3dFence`, `components/model3d/*`) | `components/chat/Model3dFence.tsx`, `components/model3d/*` | `session-artifacts` | `src/session/model3d_card.rs` | `model_eval`/`model_render`/`scene3d_build` RPC + interactive stage controls |
| 47 | Markdown fence: runnable code cells (`CellFence`, `Cell`, `CellEditor`, `KernelStrip`, `Outputs`, `RunbookBar`, `LineConfirm`, `GuestCell`, nteract outputs) | `components/cells/*` | `session-cells` | `src/session/cells/*` | `rune_kit::CodeEditor`, `rune_kit::ansi_log`, `rune_kit::syntax` |
| 48 | Markdown fence: `openui` (`OpenUIFence`) | `components/chat/surface/OpenUIFence*.{ts,tsx}` | `session-surface-core` | `src/session/surface/openui.rs` | `crate::ui` + `surface::registry` |
| 49 | Markdown fence: `widget` (`WidgetRenderer`) | `components/widgets/*` | `session-surface-core` | `src/session/surface/widgets.rs` | `widget_*` RPC + `surface::registry` |
| 50 | Markdown fence: `json-render` core & deck catalog (37 components: `Card`, `Stack`, `Grid`, `Separator`, `Heading`, `Text`, `Badge`, `Alert`, `Table`, `KeyValueList`, `Metric`, `MetricGrid`, `Progress`, `Bars`, `Timeline`, `Checklist`, `Tabs`, `Accordion`, `Steps`, `Callout`, `Code`, `Diff`, `Excerpt`, `Tree`, `Glossary`, `Quote`, `Image`, `LinkList`, `Tags`, `Gauge`, `Sparkline`, `Person`, `FileList`, `Calendar`, `Model3D`, `Scene3D`, `ActionButton`, `StreamControls`, `ResultBanner`) | `components/chat/surface/{catalog,parse,registry,Excerpt,Tag,JsonRenderFence*}.*` | `session-surface-core` | `src/session/surface/{mod,parse,catalog,registry}.rs` | `rune_kit::{Table, DiffView, Timeline, syntax}` + `crate::ui` |
| 51 | `json-render` diagrams — charts & area/flow/matrix (11 components: `BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel`, `Treemap`, `Sankey`, `Venn`, `Heatmap`, `Quadrant`) | `components/chat/surface/diagrams/{BarChart,LineChart,ScatterChart,RadarChart,Waterfall,Funnel,Treemap,Sankey,Venn,Heatmap,Quadrant}.tsx` | `session-surface-diagrams-charts` | `src/session/surface/diagrams/{mod,charts,flow_area,matrix}.rs` | `rune_kit::chart` (`BarChart`, `LineChart`), `rune_kit::zoom_pan`, `rune::Canvas`/`Shape` |
| 52 | `json-render` diagrams — graphs, sequence, process & schedule (14 components: `Graph`, `Sequence`, `Gantt`, `Loop`, `Layers`, `Journey`, `Fishbone`, `StateMachine`, `Entities`, `Swimlane`, `GraphDelta`, `Kanban`, `TimelineAxis`, `TreeDiagram`) | `components/chat/surface/{Graph,Sequence}.tsx`, `surface/diagrams/{Gantt,Loop,Layers,Journey,Fishbone,StateMachine,Entities,Swimlane,GraphDelta,Kanban,TimelineAxis,TreeDiagram}.tsx` | `session-surface-diagrams-graphs` | `src/session/surface/diagrams/{graph,sequence,process,schedule}.rs` | `rune_kit::timeline`, `rune_kit::zoom_pan`, `rune::Canvas`/`Shape` |
| 53 | Session `Header`, `HeaderMenu`, session-mode `SessionMenu`, `SearchSession`, `BroadcastDialog`, `ShareChatDialog`, `ObservedBar`, `NextSteps`, `PendingNoteBubble` | `components/chat/{Header,HeaderMenu,SessionMenu,SearchSession,BroadcastDialog,ObservedBar,NextSteps,PendingNote}.tsx`, `components/chatshare/*` | `session-header` / `session-transcript-messages` / `session-peers-harness` | `src/session/{header,header_menu,search_session,chrome,share_chat}.rs` | `crate::ui` overlays + `rune` header chrome |
| 54 | Session side panels & sheets (`MemoryPanel`, `LoadoutHost`/`LoadoutPanel`/`RestartDialog`, `ContextViewBody`/`PromptViewBody`/`WindowBar`/`BlockCard`, `ToolsSheet`, `MessagingSheet`, `JobsSheet`) | `components/chat/{MemoryPanel,ToolsSheet,MessagingSheet,JobsSheet}.tsx`, `loadout/*`, `components/context-view/*` | `session-header` | `src/session/{memory_panel,loadout,sheets,context_view}.rs` | `crate::ui` sheets + `rune_kit::Table` |
| 55 | Session banners (`ResumeBanner`, `OrphansBanner`, `PauseAllBanner`, `OwnerOfflineCard`, `CommunicationNotice`, `FallbackNotice`, `AgentTileBanner`, `SharedBanner`, `PrivateStrip`, `UnreachableCard`) | `components/chat/{ResumeBanner,OrphansBanner,PauseAllBanner,OwnerOfflineCard,CommunicationNotice,FallbackNotice,AgentTileBanner}.tsx` | `session-header` | `src/session/banners.rs` | `crate::ui` status banners |
| 56 | Session-mode `Composer` & composer strips (`ComposerRow` wide toggle, queued sends, stop/hold, `HeldStrip`, `BackgroundArea`/`BackgroundCard`, `TrayItems`, `SubagentStrip`, `DocsTray`, `LinksTray`, `AdvisorPill`, `WebPill`, `DoubleChip`, `ToolEnvChips`, `ContactAllowStrip`, `Pulse`, `StreamRail`, `StreamHeaderPills`, `StreamDrawer`) | `components/chat/{Composer,BackgroundArea,BackgroundCard,TrayItems,SubagentStrip,DocsTray,LinksTray,HeldStrip,AdvisorPill,WebPill,DoubleChip,ToolEnvChips,ContactAllowStrip,Pulse,StopHoldMenu,StreamRail,StreamHeaderPills,StreamDrawer}.tsx` | `status-composer` | `src/status/{background_area,tray_items,subagent_strip,composer_pills,held_strip,session_composer,streams_store,stream_rail,stream_header_pills,stream_drawer}.rs` | `crate::composer` + `crate::composer_meta` + `rune_motion` |

---

## 3.4 Ownership Table (24 Disjoint Lanes)

Every file in `rune-ui/crates/trellis/src/` and `rune-ui/src/{panes,session,status}/` belongs to **exactly one** lane. Skeleton/shared files pre-edited by the contract writer are listed under `contract (pre-edited)`.

| # | Lane | Owned Files (`rune-ui/...`) | Source Lines (approx.) |
| ---: | --- | --- | ---: |
| — | `contract` (pre-edited) | `Cargo.toml`, `crates/trellis/Cargo.toml`, `crates/trellis/src/lib.rs`, `tools/gen_icons.py`, `src/icons.rs`, `src/theme_kit.rs`, `src/main.rs`, `src/app.rs`, `src/scenes.rs`, `src/panes/mod.rs`, `src/session/mod.rs`, `src/status/mod.rs` | — |
| 1 | `trellis-model` | `crates/trellis/src/model.rs`, `crates/trellis/src/tree.rs`, `crates/trellis/src/document.rs`, `crates/trellis/src/builder.rs`, `crates/trellis/src/sanitize.rs`, `crates/trellis/src/spatial.rs`, `crates/trellis/src/view.rs` | ~1,615 |
| 2 | `trellis-layout-resize` | `crates/trellis/src/layout.rs`, `crates/trellis/src/resize.rs`, `crates/trellis/src/navigation.rs`, `crates/trellis/src/workspace.rs` | ~2,100 |
| 3 | `trellis-tabs` | `crates/trellis/src/tabs.rs`, `crates/trellis/src/panel.rs`, `crates/trellis/src/menu.rs`, `crates/trellis/src/popout_hooks.rs` | ~1,300 |
| 4 | `trellis-dnd` | `crates/trellis/src/dnd.rs`, `crates/trellis/src/drop_overlay.rs` | ~1,100 |
| 5 | `trellis-persist-keys` | `crates/trellis/src/persist.rs`, `crates/trellis/src/keymap.rs`, `crates/trellis/src/gestures.rs`, `crates/trellis/src/tests.rs` | ~750 + tests |
| 6 | `trellis-style-motion` | `crates/trellis/src/style.rs`, `crates/trellis/src/motion.rs` | ~1,060 |
| 7 | `panes-adapter-core` | `src/panes/lib_panes.rs`, `src/panes/lib_tiles.rs`, `src/panes/lib_tile_arrival.rs`, `src/panes/lib_tile_shell.rs`, `src/panes/lib_layout_agent.rs`, `src/panes/panes.rs`, `src/panes/pane_leaf.rs`, `src/panes/tests.rs` | ~4,080 + 1,994 tests |
| 8 | `panes-adapter-tiles` | `src/panes/lib_popout.rs`, `src/panes/popout_button.rs`, `src/panes/web_frame.rs`, `src/panes/web_native_frame.rs`, `src/panes/tiles/mod.rs`, `src/panes/tiles/tile_frame.rs`, `src/panes/tiles/tile_context.rs`, `src/panes/tiles/registry.rs`, `src/panes/tiles/open.rs`, `src/panes/tiles/host.rs`, `src/panes/tiles/types.rs`, `src/panes/tiles/kinds/mod.rs`, `src/panes/tiles/kinds/archive.rs`, `src/panes/tiles/kinds/artifact.rs`, `src/panes/tiles/kinds/browser.rs`, `src/panes/tiles/kinds/codemap.rs`, `src/panes/tiles/kinds/context.rs`, `src/panes/tiles/kinds/diagram.rs`, `src/panes/tiles/kinds/diff.rs`, `src/panes/tiles/kinds/file.rs`, `src/panes/tiles/kinds/jobs.rs`, `src/panes/tiles/kinds/media.rs`, `src/panes/tiles/kinds/memory.rs`, `src/panes/tiles/kinds/new_task.rs`, `src/panes/tiles/kinds/note.rs`, `src/panes/tiles/kinds/plugin.rs`, `src/panes/tiles/kinds/prompt.rs`, `src/panes/tiles/kinds/skill.rs`, `src/panes/tiles/kinds/tasks_graph.rs`, `src/panes/tiles/kinds/terminals.rs`, `src/panes/tiles/kinds/view.rs`, `src/panes/tiles/kinds/vm.rs`, `src/panes/tiles/kinds/whiteboard.rs`, `src/panes/tiles/kinds/window.rs`, `src/panes/floating/mod.rs`, `src/panes/floating/floating_composer_dock.rs`, `src/panes/floating/reply_bubble.rs`, `src/panes/floating/session_chip.rs`, `src/panes/floating/open_session.rs`, `src/panes/floating/use_close_on_canvas.rs`, `src/panes/floating/use_turn_reply.rs` | ~3,620 |
| 9 | `session-store` | `src/session/store.rs`, `src/session/reduce.rs`, `src/session/rows.rs`, `src/session/approvals_store.rs`, `src/session/describe.rs`, `src/session/scroll.rs` | ~4,500 |
| 10 | `session-transcript-messages` | `src/session/live_session.rs`, `src/session/transcript.rs`, `src/session/message.rs`, `src/session/ruler.rs`, `src/session/search_session.rs`, `src/session/chrome.rs`, `src/session/message_user.rs`, `src/session/message_assistant.rs`, `src/session/message_reasoning.rs`, `src/session/message_simple.rs`, `src/session/error_card.rs`, `src/session/citations.rs` | ~5,800 |
| 11 | `session-header` | `src/session/header.rs`, `src/session/header_menu.rs`, `src/session/memory_panel.rs`, `src/session/loadout.rs`, `src/session/sheets.rs`, `src/session/context_view.rs`, `src/session/banners.rs` | ~4,350 |
| 12 | `session-peers-harness` | `src/session/message_peer.rs`, `src/session/peers.rs`, `src/session/send_card.rs`, `src/session/harness_cards.rs`, `src/session/share_chat.rs`, `src/session/misc_cards.rs` | ~3,750 |
| 13 | `session-tools-core` | `src/session/message_tool.rs`, `src/session/tool_run_card.rs`, `src/session/activity_group_card.rs`, `src/session/code_cards.rs`, `src/session/job_card.rs` | ~3,300 |
| 14 | `session-tools-rich` | `src/session/mcp_app_card.rs`, `src/session/view_cards.rs`, `src/session/web_archive_card.rs`, `src/session/share_publish_card.rs`, `src/session/env_profile_cards.rs` | ~3,750 |
| 15 | `session-approvals` | `src/session/approval_card.rs`, `src/session/approval_group_card.rs`, `src/session/batch_approval_card.rs`, `src/session/ask_card.rs`, `src/session/element_form_card.rs`, `src/session/secret_cards.rs`, `src/session/todo_card.rs` | ~3,500 |
| 16 | `session-artifacts` | `src/session/artifact_card.rs`, `src/session/artifact_panel.rs`, `src/session/mermaid_card.rs`, `src/session/typst_card.rs`, `src/session/model3d_card.rs`, `src/session/diagram_frame.rs` | ~4,500 |
| 17 | `session-media` | `src/session/media_image.rs`, `src/session/media_compare.rs`, `src/session/media_gallery.rs`, `src/session/media_player.rs`, `src/session/media_annotations.rs` | ~4,800 |
| 18 | `session-surface-core` | `src/session/surface/mod.rs`, `src/session/surface/parse.rs`, `src/session/surface/catalog.rs`, `src/session/surface/registry.rs`, `src/session/surface/openui.rs`, `src/session/surface/widgets.rs` | ~4,200 |
| 19 | `session-surface-diagrams-charts` | `src/session/surface/diagrams/mod.rs`, `src/session/surface/diagrams/charts.rs`, `src/session/surface/diagrams/flow_area.rs`, `src/session/surface/diagrams/matrix.rs` | ~3,300 |
| 20 | `session-surface-diagrams-graphs` | `src/session/surface/diagrams/graph.rs`, `src/session/surface/diagrams/sequence.rs`, `src/session/surface/diagrams/process.rs`, `src/session/surface/diagrams/schedule.rs` | ~3,300 |
| 21 | `session-cells` | `src/session/cells/mod.rs`, `src/session/cells/store.rs`, `src/session/cells/cell_fence.rs`, `src/session/cells/outputs.rs`, `src/session/cells/kernel_strip.rs`, `src/session/cells/runbook.rs` | ~4,800 |
| 22 | `status-bar` | `src/status/store.rs`, `src/status/model.rs`, `src/status/parts.rs`, `src/status/bar.rs`, `src/status/workspace_chip.rs`, `src/status/pause_all.rs`, `src/status/notice_history.rs` | ~2,600 |
| 23 | `status-composer` | `src/status/background_area.rs`, `src/status/tray_items.rs`, `src/status/subagent_strip.rs`, `src/status/composer_pills.rs`, `src/status/held_strip.rs`, `src/status/session_composer.rs`, `src/status/streams_store.rs`, `src/status/stream_rail.rs`, `src/status/stream_header_pills.rs`, `src/status/stream_drawer.rs` | ~4,800 |
| 24 | `s3-scenes` | `src/panes/scenes.rs`, `src/session/scenes.rs`, `src/status/scenes.rs` | scenes |

> **Integrator note on Surface 2 sidebar hooks**: `src/sidebar/chrome.rs` (lines 185, 213, 259) and `src/sidebar/pinned_decks.rs` (lines 238, 253) currently set `s.new_chat.status_notice = Some("TODO: ...")` for "Open in split" and "Open in new window". Those 2 files remain Surface 2 files (not owned by a Surface 3 lane); the integrator wires their 5 one-line callbacks to `crate::panes::tiles::open::open_view_from_card` / `crate::panes::lib_popout::open_window` during final integration, plus `src/sidebar/session_row.rs` drag-to-split calling `crate::panes::begin_drag(s, payload, label, x, y)`.

---

## 3.5 Frozen Seam Signatures

All cross-lane types live in `crates/trellis/src/lib.rs` (+ `model.rs` / `workspace.rs`), `src/panes/mod.rs`, `src/session/mod.rs`, and `src/status/mod.rs`. Lanes MUST NOT alter these public signatures.

### 3.5.1 Standalone Trellis Crate (`crates/trellis/`) & Theuth Adapter (`src/panes/mod.rs`)

**Standalone `trellis` public API** (mirrors `@danfessler/trellis/dist/index.d.ts` 1:1; zero `theuth` imports):

```rust
// crates/trellis/src/model.rs & workspace.rs (re-exported from crates/trellis/src/lib.rs)
pub type Params = serde_json::Map<String, serde_json::Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis { Horizontal, Vertical }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edge { Left, Right, Top, Bottom }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LayoutNode {
    Split(SplitNode),   // id, axis, weights: Vec<f64>, children: Vec<LayoutNode>
    Panel(PanelNode),   // id, views: Vec<String>, active: String, framing, label, collapsed
    Stage(StageNode),   // id, primary: Box<LayoutNode>, detail: Option<Box<LayoutNode>>, ...
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutDocument {
    pub version: u32,
    pub root: Option<LayoutNode>,
    pub views: BTreeMap<String, ViewRecord>,
    pub floating: Vec<FloatingPanel>,
    pub hidden: Vec<HiddenPanel>,
    pub focused: Option<String>,
    pub maximized: Option<String>,
}

/// Content-agnostic renderer trait supplied by the host application (`S` = host state).
pub trait ViewRenderer<S: 'static> {
    fn render_view(&self, state: &S, cx: &mut Cx<S>, ctx: &ViewRenderCtx) -> El;
    fn render_tab_icon(&self, _state: &S, _cx: &mut Cx<S>, _ctx: &ViewRenderCtx) -> Option<El> { None }
    fn render_tab_bar_extra(&self, _state: &S, _cx: &mut Cx<S>, _panel_id: &str) -> Option<El> { None }
    fn render_empty(&self, _state: &S, _cx: &mut Cx<S>) -> Option<El> { None }
    fn customize_panel_menu(&self, _state: &S, _ctx: &PanelMenuContext, items: Vec<MenuEntry>) -> Vec<MenuEntry> { items }
}

/// Host state lens giving `trellis::workspace_view` read/write access to `&Workspace` inside `S`.
pub trait WorkspaceAccess<S: 'static>: Copy + 'static {
    fn get(state: &S) -> &Workspace;
    fn get_mut(state: &mut S) -> &mut Workspace;
}

/// Primary Rune mount entrypoint (analogous to `<Workspace>` in `@danfessler/trellis-react`).
pub fn workspace_view<S: 'static, A: WorkspaceAccess<S>, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    renderer: &R,
    tokens: &ThemeTokens,
) -> El;
```

**Theuth Adapter Seam (`src/panes/mod.rs`)** — wraps `trellis::Workspace` and maps theuth's 24 tile kinds, Space layout persistence, sidebar drag, closed-tab stack, pop-outs, and floating dock:

```rust
pub const CHAT_TYPE: &str = "chat";
pub const DRAFT_TYPE: &str = "draft";
pub const WEB_TYPE: &str = "web";
pub const CLOSED_MAX: usize = 10;
pub const STORAGE_KEY: &str = "theuth.panes";
pub const WORKSPACES_STORAGE_KEY: &str = "theuth.workspaces";
pub const WORKSPACE_LAYOUTS_V2_KEY: &str = "theuth.workspaceLayouts.v2";
pub const INSET_TARGET: &str = "__inset__";

pub type LeafId = String;
pub type TileId = String;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileKind {
    Artifact, Diff, File, Media, Diagram, Context, Jobs, View,
    Note, Whiteboard, Terminals, Browser, Vm, Codemap, TasksGraph,
    Archive, Memory, Plugin, Prompt, Skill, Window, NewTask, Deck, Settings,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DragPayload {
    Session { session_id: String, title: String },
    NewDraft { draft_id: String, title: String },
    View { path: String, title: String },
    Tile { kind: TileKind, props: serde_json::Value, key: Option<String>, title: String },
    Web { web_id: String, url: String, title: String },
    Deferred { title: String },
}

pub struct PanesState {
    pub ws: trellis::Workspace,
    pub leaves: Vec<LeafId>,
    pub first: Option<LeafId>,
    pub focused: Option<LeafId>,
    pub selected: Option<LeafId>,
    pub tiles: BTreeMap<TileId, TileRecord>,
    pub web_views: BTreeMap<String, WebViewEntry>,
    pub spaces: Vec<WorkspaceSpaceRecord>,
    pub active_space_id: String,
    pub sidebar_drag: Option<SidebarDragState>,
    pub pending_drop: Option<(DragPayload, DropPlacement)>,
    pub closed_stack: VecDeque<ClosedTile>,
    pub popouts: HashMap<String, PopoutTarget>,
    pub floating_dock: FloatingDockState,
    pub last_panel_by_kind: HashMap<String, String>,
    pub is_mobile: bool,
    pub space_switch_in_flight: bool,
}

// Entrypoints wired into `app.rs` & `tiles/open.rs`:
pub fn start(s: &mut State);
pub fn poll(s: &mut State, now_ms: f64, tx: &mut Tx) -> bool;
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn on_key(s: &mut State, key: &rune::KeyEvent, tx: &mut Tx) -> bool;
pub fn open_chat(s: &mut State, session_id: String, tx: &mut Tx);
pub fn open_tile(s: &mut State, kind: TileKind, host_session: String, key: Option<String>, title: String, props: serde_json::Value, edge: Option<DropEdge>, tx: &mut Tx) -> TileId;
pub fn begin_drag(s: &mut State, payload: DragPayload, label: String, x: f64, y: f64);
pub fn view(s: &State, cx: &mut Cx<State>) -> El;
```

**Pinned Headless Test Suites** (`crates/trellis/src/tests.rs` & `src/panes/tests.rs`):
- `crates/trellis/src/tests.rs` (`trellis-persist-keys`): tree ops, sanitize, layout rects, resize min/equalize, spatial nav, maximize/frame, stage/hidden dock, DnD live reflow & click-suppress, persistence round-trip, keymap combos.
- `src/panes/tests.rs` (`panes-adapter-core`): 1-to-1 Rust translations of all 9 theuth test suites:
  1. `lib/tiles.test.ts` (deterministic IDs, retarget, arrival badges)
  2. `lib/tile-groups.test.ts` (`group_view` same-kind MRU panel grouping)
  3. `lib/chat-tabs.test.ts` (chat tab placement, draft/chat promotion, active focus)
  4. `lib/space-tabs.test.ts` (per-Space layout save/restore, prune deleted session across spaces)
  5. `lib/layout-agent.test.ts` (`LayoutCommandRequested` ops, `serialize_layout`, `answer_layout_command`)
  6. `lib/panes.testing.ts` (test harness fixtures & helper assertions)
  7. `components/chat/Panes.test.ts` (workspace mounting, `EmptyWorkspace`, sidebar drag target & edge zone math)
  8. `components/chat/PanesTabClose.test.ts` (inactive-tab close without activate, active neighbor fallback, split collapse, `⌘⇧T` reopen)
  9. `components/sidebar/sidebar-tabs.test.ts` (sidebar open-in-split, drag-to-split, focus sync)

### 3.5.2 Session View (`src/session/mod.rs`)

```rust
/// All 26 exact `Entry` variants mirroring `store/sessions.ts`.
#[derive(Clone, Debug, PartialEq)]
pub enum EntryKind {
    User { text: String, attachments: Vec<AttachmentRef>, channel: Option<String>, edited: bool },
    Assistant { text: String, streaming: bool, model: Option<String>, stop_reason: Option<String>, usage: Option<TurnUsage>, stamp: Option<String> },
    Reasoning { text: String, streaming: bool, duration_ms: Option<u64> },
    Tool { call_id: String, name: String, input: serde_json::Value, output: Option<serde_json::Value>, status: ToolStatus, started_ms: u64, ended_ms: Option<u64>, meta: serde_json::Value },
    Peer { origin_id: String, sender: String, sender_kind: String, text: String, guest: bool, files: Vec<String> },
    Engine { text: String, level: String },
    Desk { title: String, summary: String, meta: serde_json::Value },
    Wake { reason: String, schedule: Option<String> },
    StreamStart { stream_id: String, label: String, model: Option<String> },
    Resume { reason: String, turn_id: Option<String> },
    Lost { child_id: String, title: String, reason: String },
    Child { child_id: String, title: String, status: String, summary: Option<String> },
    Autoresearch { status: String, iteration: u32, metric: Option<String>, detail: String },
    Moved { from_host: String, to_host: String },
    EngineRestart { version: Option<String>, reason: Option<String> },
    ContactInbox { from: String, subject: String, preview: String, mail_id: String },
    ContactMessage { from: String, text: String, direction: String, files: Vec<String> },
    File { transfer_id: String, name: String, size: u64, mime: Option<String>, status: String },
    CellResult { run_id: String, lang: String, status: String, outputs: Vec<serde_json::Value>, duration_ms: Option<u64> },
    ParentView { parent_session: String, title: String, note: String },
    Vision { caption: String, image_path: Option<String>, mime: Option<String> },
    Info { text: String, subtle: bool },
    Error { message: String, code: Option<String>, retryable: bool, message_file: Option<String> },
    Compacted { before_tokens: u64, after_tokens: u64, summary: Option<String> },
    Interrupted { reason: Option<String> },
    Advisory { text: String, model: Option<String>, kind: String },
    SiblingNote { from_stream: String, text: String },
    StreamDone { stream_id: String, summary: Option<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub seq: Option<i64>,
    pub ts_ms: u64,
    pub removed: bool,
    pub kind: EntryKind,
}

/// All 8 virtualized `Row` variants mirroring `components/chat/rows.ts`.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Entry { key: String, entry_idx: usize, prompts: Vec<PromptRef> },
    Run { key: String, entry_indices: Vec<usize>, prompts: Vec<PromptRef> },
    Activity { key: String, items: Vec<ActivityItem>, prompts: Vec<PromptRef> },
    Prompt { key: String, prompt: PromptRef, from: Option<String> },
    Batch { key: String, batch_id: String },
    Group { key: String, group_id: String },
    Form { key: String, form_id: String, from: Option<String> },
    Gap { key: String, label: String },
}

/// Uniform context passed to every transcript card view function.
#[derive(Clone, Debug)]
pub struct CardCtx<'a> {
    pub session_id: &'a str,
    pub pane_leaf: &'a str,
    pub read_only: bool,
    pub compact: bool,
    pub wide: bool,
    pub pane_width: f32,
}

// Per-card view signature convention (all lanes follow this exact shape):
// pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry, prompts: &[PromptRef]) -> El

// Entrypoints wired into `app.rs` & `panes/pane_leaf.rs`:
pub fn start(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool;
pub fn ensure_loaded(s: &mut State, session_id: &str);
pub fn view_live_session(s: &State, cx: &mut Cx<State>, session_id: &str, pane_leaf: &str, first: bool, read_only: bool) -> El;
```

### 3.5.3 Status Bar & Composer Strips (`src/status/mod.rs`)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind { Info, Done, Warn, Error, Progress }

#[derive(Clone, Debug)]
pub struct NoticeItem {
    pub id: String,
    pub kind: NoticeKind,
    pub text: String,
    pub detail: Option<String>,
    pub created_ms: u64,
    pub expires_ms: Option<u64>, // None = sticky
    pub action_label: Option<String>,
    pub cancel_label: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct StatusState {
    /// Set `true` in Surface 1 & 2 scenes so existing regression snapshots remain pixel-identical.
    pub bar_hidden: bool,
    pub notices: Vec<NoticeItem>,
    pub current_notice: Option<NoticeItem>,
    pub held_notice: Option<NoticeItem>,
    pub notice_history_open: bool,
    pub workspace_menu_open: bool,
    pub pause_all_open: bool,
    pub pause_all: bool,
    pub buckets: Vec<u32>,             // 60 one-second buckets
    pub spark_snap_dir: i8,            // -1 snap back, 0 rest, +1 stretch
    pub spark_snap_age_s: f32,
    pub last_rx_ms: u64,
    pub desktop_viewing: Option<DesktopViewingInfo>,
    pub active_public_shares: usize,
    pub events_blip_until_ms: u64,
    pub trays: BTreeMap<String, SessionTrayState>,
    pub streams: BTreeMap<String, SessionStreamsState>,
    pub active_popover: Option<StatusPopover>,
}

// Entrypoints wired into `app.rs` & `session/live_session.rs`:
pub fn start(s: &mut State);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool;
pub fn view_status_bar(s: &State, cx: &mut Cx<State>) -> El;
pub fn view_background_area(s: &State, cx: &mut Cx<State>, session_id: &str) -> El;
pub fn view_session_composer(s: &State, cx: &mut Cx<State>, session_id: &str, wide: bool) -> El;
pub fn view_stream_rail(s: &State, cx: &mut Cx<State>, session_id: &str) -> El;
pub fn view_stream_header_pills(s: &State, cx: &mut Cx<State>, session_id: &str) -> El;
pub fn view_stream_drawer(s: &State, cx: &mut Cx<State>, session_id: &str) -> El;
```

---

## 3.6 Verified `crate::wire` RPCs & Events

Every method below was verified against `rune-ui/src/wire/methods.rs` and `rune-ui/src/wire/event.rs` (note: standalone `crates/trellis/` uses **zero** RPCs or wire types):

- **Session core & composer (`session-store`, `session-transcript-messages`, `status-composer`)**:
  - `LoadSession` (`load_session`), `SendInput` (`send_input`), `Cancel` (`cancel` / stop turn), `QueueReleaseHeld` (`queue_release_held`), `QueueDiscardHeld` (`queue_discard_held`), `ResumeTurn` (`resume_turn`), `ResumeChild` (`resume_child`), `ResumePrivate` (`resume_private`), `RemoveContext` (`remove_context`), `ForkSession` / `RewindSession` (check `methods.rs` exact name before calling), `RenameSession`, `PinSession`, `ArchiveSession`, `DeleteSession`, `PutSessionAttachment`, `SessionSpeakLast`.
- **Header, memory, loadout, context, sheets (`session-header`)**:
  - `SessionMemory`, `SessionContextView`, `SessionContextBreakdown`, `SessionCost`, `SessionEffectiveTools`, `SessionLoadout`, `SessionRestartWithProfiles`, `SessionKnowledgeHarvester`, `SessionOrphans`, `SessionOwner`, `SessionMove`, `SessionTake`, `SessionSuffix`, `SessionSetNotebook`, `ContextItems`, `ResetSessionToolOverrides`, `ProfilesList`, `AgentsList`.
- **Approvals, asks, forms, secrets, todos (`session-approvals`)**:
  - `ResolveApproval`, `ResolveApprovalWithReason`, `ResolveApprovalBatch`, `AnswerAsk`, `AnswerElementForm`, `AnswerSecret`, `AnswerUnlock`, `SecretRequestsList`, `SecretShowCard`, `SecretShowReveal`, `ResolveAccessRequest`, `AddEnvAllowPattern`, `RevokeEnvAllowPattern`, `ProfileDraftDecide`.
- **Tools, artifacts, code, media, typst, model3d, widgets (`session-tools-*`, `session-artifacts`, `session-media`, `session-surface-core`)**:
  - `ArtifactBytes`, `AnswerFenceSnapshot`, `AnswerPagePreview`, `AnswerWidgetRender`, `AnswerWebViewCall`, `AnswerDeckRender`, `AppCallTool`, `AppCallStatus`, `AppClose`, `SessionCallTool`, `ResolveTaskKeys`, `ContactFile`, `ContactFileFetch`, `ContactFileExport`, `ContactFileThumbnail`, `ContactAnswer`, `ContactSend`, `PeerMessage`, `PeerDeliver`, `AnswerPeerRequest`, `ChatShareCreate`, `ChatShareList`, `ChatSharePresence`, `ChatShareRevoke`, `ChatShareRotateKey`, `ChatShareLink`, `ApproveEnvironment`, `RunEnvironmentLogin`, `CheckEnvironmentLogins`, `ArchiveFinishedSubagents`, `AdvisorOn`, `AdvisorStatus`.
- **Cells (`session-cells`)**:
  - `CellRun`, `CellRunAll`, `CellRunGet`, `CellRuns`, `CellState`, `CellStop`, `CellInput`, `CellOutput`, `CellOutputFile`, `CellAttach`, `CellDetach`, `CellResize`, `CellInterpreters`, `CellKernelRestart`, `CellKernelClose`, `CellPromote`, `CellReplyNoteGet`, `CellReplyNoteSet`, `CellLive`, `CellLatest`, `CellAsk`.
- **Panes adapter & layout agent (`panes-adapter-core`)**:
  - `AnswerLayoutCommand` (`answer_layout_command`).
- **Status bar (`status-bar`)**:
  - `PauseAllGet`, `PauseAllSet`, `SessionsStatus`.
- **Events (`crate::wire::Event`)**:
  - Streaming & transcript: `TurnStarted`, `TurnEnded`, `TextDelta`, `ReasoningDelta`, `ToolStarted`, `ToolDelta`, `ToolEnded`, `EntryAdded`, `EntryUpdated`, `SessionUpdated`, `SessionCompacted`, `SessionContextRemoved`, `SubagentUpdated`, `ArtifactUpdated`, `TodoUpdated`, `CellRunUpdated`, `CellOutputAppended`, `LayoutCommandRequested`, `LayoutCommandResolved`, `ApprovalRequested`, `ApprovalResolved`, `AskRequested`, `AskResolved`, `ElementFormRequested`, `ElementFormResolved`, `SecretRequested`, `SecretResolved`, `PauseAllChanged`, `NoticeEmitted`, `StreamUpdated`, `PeerMessageReceived`, `DesktopViewingChanged`, `PublicShareChanged`, `FenceSnapshotRequested`, `WidgetRenderRequested` (exact variant names in `src/wire/event.rs` MUST be matched exhaustively in `session/reduce.rs`, `panes/lib_layout_agent.rs`, and `status/store.rs`).

---

## 3.7 App-State, Window-Layout & Shared File Edits

All edits made to shared/workspace files by the contract skeleton:
1. `rune-ui/Cargo.toml` + `rune-ui/crates/trellis/Cargo.toml`: added `[workspace] members = [".", "crates/trellis"]`, added `trellis = { path = "crates/trellis" }` and `rune-kit` (`markdown`, `syntax`, `mermaid`, `math`, `chart`, `media-viewer`, `table`, `timeline`, `zoom-pan`, `shell-layout`, `ansi-log`, `code-editor`, `serde`). `crates/trellis/Cargo.toml` depends ONLY on `rune`, `serde`, and `serde_json`.
2. `rune-ui/tools/gen_icons.py` + `rune-ui/src/icons.rs`: scanned Surface 3 component directories, adding 188 lines (all 30 previously missing Lucide icons, 0 deletions).
3. `rune-ui/src/theme_kit.rs`: new helper module bridging `crate::theme::Tok` -> `rune_kit::Kit`, `trellis_tokens(&Tok, dark) -> trellis::ThemeTokens` (matching `styles.css:1878-2006` `.trellis` overrides with zero raw hex literals) + `TRELLIS_PANE_HEADER_HEIGHT = 26.0`, and `chart_palette`.
4. `rune-ui/src/main.rs`: added `mod panes; mod session; mod status; mod theme_kit;`.
5. `rune-ui/src/app.rs`:
   - Added `pub panes: crate::panes::PanesState`, `pub session: crate::session::SessionState`, `pub status: crate::status::StatusState` to `State`.
   - Wired `panes::start`, `session::start`, `status::start` in `start_lanes`; `on_event` fan-out in `on_event`; `poll` in `poll`; `panes::on_key` before `sidebar::on_key` in `on_key_preview`.
   - `navigate(Route::Session(id))` now calls `crate::panes::open_chat(s, id.clone(), tx)` and `crate::session::ensure_loaded(s, id)`.
   - `Route::Session(_)` renders `crate::panes::view(s, cx)` when `!s.panes.leaves.is_empty() || s.panes.floating_dock.open` (falling back to single-pane `LiveSession` when `s.panes` has no seeded leaves, keeping standalone `session-*` scenes decoupled) instead of `session_placeholder`.
   - Mounted `crate::status::view_status_bar(s, cx)` (22 px height, hidden when `s.status.bar_hidden` is true) at the bottom of `app/frame` below `app/layout` (matching `-MainShell.tsx:107`).
   - Secondary windows (`cx.window_key() != Some("main")`) route to `crate::panes::popout::view_window(s, cx, win_key)`.
6. `rune-ui/src/scenes.rs`:
   - Set `s.status.bar_hidden = true` inside `seed_connected_new_chat` so all 13 Surface 1 & 2 regression scenes stay 100% pixel-identical.
   - Registered 18 Surface 3 scenes (`panes-*`, `session-*`, `status-*`) and their default themes in `SCENES` and `default_theme_for_scene`.

---

## 3.8 Animation Table (React CSS / Trellis `motion.ts` & `style.css` -> `rune_motion`)

Respect reduced motion globally: whenever `cx.system_reduced_motion()`, `MotionPref::Off`, or `rune::is_headless()` is true, snap immediately with zero animation.

| React / Trellis CSS or Motion | Source (`styles.css` / `@danfessler/trellis` / component) | Rune Translation (`rune_motion` / `trellis::motion` / `El`) |
| --- | --- | --- |
| Trellis `RectSpring` (stiffness `210`, damping `29`, maxStep `0.032 s`, epsilon `1e-4`) | `@danfessler/trellis` `motion.ts` (`RectSpring`) | Exact damped spring integrator in `crates/trellis/src/motion.rs` (or `Spring::new(210.0, 29.0)`) driving animated panel/split/floating rects during live drag reflow |
| Trellis `LayoutTween` (`460 ms`, `easeOutQuint` = `1 - (1 - t)^5`) | `@danfessler/trellis` `motion.ts` (`LayoutTween`) | `LayoutTween` in `crates/trellis/src/motion.rs` for structural split/collapse/maximize/stage transitions |
| Trellis `trellis-appear` (`220 ms`, `cubic-bezier(0.22, 1, 0.36, 1)`, opacity `0->1`, scale `0.97->1`) | `@danfessler/trellis/dist/style.css` | `Anim::tween(0.22, Curve::ease_out())` on newly inserted panel/tab appearance |
| Trellis `DOCK_EASE` (`cubic-bezier(0.2, 0.75, 0.2, 1)`: hide `300 ms`, restore `380 ms`) | `@danfessler/trellis` `motion.ts` | `Anim::tween(0.30, ...)` hide-to-dock / `Anim::tween(0.38, ...)` restore-from-dock |
| Trellis Drag pickup (`280 ms`, `easeOutCubic` = `1 - (1 - t)^3`, compact `380×260`) & settle (`150 ms`) | `@danfessler/trellis` `drag.ts` (`PICKUP_MS`, `SETTLE_MS`) | `Anim::tween(0.28, Curve::ease_out())` ghost shrink-to-compact; `0.15` s drop settle |
| Trellis Tab hover/close (`120 ms`), tab-sort sibling slide (`180 ms cubic-bezier(0.2, 0.8, 0.2, 1)`), divider hover (`120 ms` + `150 ms` delay), drop-slot/source-slot fade (`140 ms`), menu open (`120 ms cubic-bezier(0.22, 1, 0.36, 1)`) | `@danfessler/trellis/dist/style.css` | Matching `Anim::tween` durations/delays in `crates/trellis/src/{tabs,resize,drop_overlay,menu}.rs` |
| `.paper-enter` / `paper-settle` (380 ms `cubic-bezier(0.22, 1, 0.36, 1)`, opacity 0->1, ty 6->0) | `styles.css:2178`, `Transcript.tsx` | `Anim::tween(0.38, Curve::ease_out())` on opacity & translateY (`El::transition_motion`) |
| `.paper-surface-enter` node/item stagger (320–340 ms + 50–55 ms/item, cap 320 ms) | `styles.css:2186-2212` | Per-item `Anim::tween(0.32, Curve::ease_out()).delay(i.min(6) as f32 * 0.055)` |
| `.stop-square-in` (320 ms `cubic-bezier(0.2, 0.9, 0.3, 1.35)`) | `styles.css:2165` | `Spring::new(420.0, 22.0)` (slight overshoot scale 0.6->1.0) |
| `.horizon-in` / `.horizon-out` (320 ms `cubic-bezier(0.55, 0.05, 0.85, 0.3)`) | `styles.css:2283-2287`, `BackgroundArea.tsx` | `Anim::tween(0.32, Curve::ease_in_out())` height + opacity reveal on Folded Horizon drawer |
| `.tray-pill-launch` / `.tray-pill-absorb` | `styles.css:2289-2292`, `TrayItems.tsx` | `Spring::new(340.0, 28.0)` chip insert/remove |
| `notice-in` (350 ms `ease-out`) + 200 ms fade-out hold | `styles.css:635`, `status/parts.tsx:167` | `Anim::tween(0.35, Curve::ease_out())` enter; `0.20` s exit hold in `status::poll` |
| `status-pulse` (2.4 s `ease-in-out infinite`) | `styles.css:638` | `LoopSpec` pulse (period 2.4 s, opacity 1.0 <-> 0.45) on `StatusDot` |
| `ws-chip-slide-next` / `ws-chip-slide-prev` (160 ms `ease-out`) | `styles.css:652-655` | `Anim::tween(0.16, Curve::ease_out())` horizontal slide ±8 pt |
| `share-breathe` (2 s / 1 s `ease-in-out infinite`) | `styles.css:671-674` | `LoopSpec` pulse on `PublicSharePill` |
| `events-blip` (1.8 s `ease-out 1`) | `styles.css:677` | `Anim::tween(1.8, Curve::ease_out())` highlight ring decay on `EventsChip` |
| `subagent-in` / `subagent-dash-in` (160 ms `ease-out`), `subagent-blink` (380 ms), `subagent-wait` (2.4 s infinite) | `styles.css:481-544` | `Anim::tween(0.16, Curve::ease_out())` + `LoopSpec` 2.4 s wait pulse |
| `link-dash-pulse` (520 ms `ease-out`) | `styles.css:558` | `Anim::tween(0.52, Curve::ease_out())` on `LinksTray` arrival |
| `theuth-flash` (600 ms `ease-out`) & `theuth-cite-pulse` (1.5 s `ease-out`) | `styles.css:1673, 1810` | `Anim::tween(0.60, Curve::ease_out())` / `1.50` s background tint decay on jump target |
| Plucked-Cord sparkline (`sparkPath` damped wave `exp(-age*5.8)` / `sin(age*46 - u*7.5)`) | `status/model.ts:80-122` | Exact analytic formula evaluated per frame in `status::poll` (`spark_snap_age_s`) while `energy > 0.008`, painted on `Canvas` |
| Streaming caret blink (`pty-blink` 1 s step-end) | `styles.css:337`, `MessageAssistant.tsx` | `LoopSpec` 1.0 s step toggle on trailing 2×14 pt accent bar |

---

## 3.9 Parity Notes & Rune Traps

1. **Strict Crate & Layer Decoupling (`trellis-*`, `panes-adapter-*`, `session-*`)**:
   - `rune-ui/crates/trellis/` MUST NEVER import anything from `theuth-rune` (no wire, rpc, session, sidebar, or tile types). All host-specific rendering passes through `ViewRenderer<S>` and `WorkspaceAccess<S>`.
   - `rune-ui/src/session/` MUST NEVER import `trellis`. `src/panes/pane_leaf.rs` calls `crate::session::view_live_session(...)` one-way with plain data (`session_id`, `pane_leaf`, `first`, `read_only`).
2. **Trellis 0.3.0 Live Reflow (`DROP_SLOT`) vs Sidebar Drag Overlay (`trellis-dnd`, `panes-adapter-core`)**:
   - Inside `trellis::dnd`, dragging an existing view/tab uses Trellis 0.3.0's exact algorithm: 6 px deadband (`THRESHOLD = 6.0`), `CLICK_SUPPRESS_MS = 350`, seam-width `MIN_SEAM_HIT_WIDTH = 8`, `DESKTOP_SPLIT_MAX_PX = 64`, `OVERLAY_EDGE_BAND = 0.14`, and live preview reflow via a transient `DROP_SLOT` sentinel node in the preview layout (never mutating the committed `LayoutDocument` until release; Escape restores cleanly).
   - External drags from theuth's sidebar (`DragPayload`) update `s.panes.sidebar_drag` and paint `view_sidebar_drag_overlay` in `overlay_hosts`, converting to a real `place_view` / `open_chat` / `open_tile` only on drop release.
3. **`PanesTabClose` & Theuth Overrides (`trellis-tabs`, `panes-adapter-core`)**:
   - Clicking `×` on an **inactive** tab MUST remove only that tab without activating it, without changing `focused`/`selected`, and without rebuilding sibling panels (`PanesTabClose.test.ts`).
   - Closing the active tab activates the neighbor (`idx.saturating_sub(1)` if last, else same index). Closing the last tab in a panel collapses its parent split and promotes the sibling; closing the last leaf in a Space shows `EmptyWorkspace`.
   - Every close pushes a `ClosedTile` onto `closed_stack` (capped at `CLOSED_MAX = 10`) so `⌘⇧T` reopens it in its prior position.
   - Theuth configures Trellis with: `gap: 1px`, `radius: 0px`, `tab_radius: 6px`, `tabbar_height: 34px` (`40px` coarse), `pane_header_height: 26px`, `tab_min_width: 108px`, `tab_max_width: 210px`, `floating: false`, `navigation: NavigationMode::Focus`, `keymap: { "frame.toggle": "Mod+Alt+Enter" }`, `on_missing_type: MissingTypePolicy::Drop`.
4. **Virtualized Transcript with Variable Heights (`session-transcript-messages`, `session-store`)**:
   - Use `El::virtual_rows` with `El::virtual_rows_version(slice.rows_version)` and `El::virtual_rows_append_only(true)` + `El::virtual_rows_prefix_version(slice.prefix_version)`. When an older page is prepended, bump `prefix_version` and restore the pre-prepend anchor captured via `Tx::read_anchors` using `Tx::scroll_to_anchor` so the viewport never jumps.
   - Streaming delta updates ONLY modify the tail entry — keep `prefix_version` stable so Rune skips re-measuring earlier rows.
5. **Follow-on-Stream & Scroll Anchoring (`session-transcript-messages`, `session-store`)**:
   - Attach `ScrollSpec::stick_bottom(true)` on the transcript scroll container. Any upward wheel/key/drag gesture calls `Tx::release_stick_bottom` and sets `unstuck = true`, revealing the floating Jump-to-Latest circular button (`bottom-3`, centered). Clicking Jump-to-Latest calls `Tx::scroll_to_bottom` and re-pins.
   - Never rely on wall-clock timers to detect resize reflow; `ScrollSpec::stick_bottom` handles viewport shrinks when `BackgroundArea` opens or the composer grows.
6. **Bounded Text in Cards (`ALL trellis-*, panes-*, session-*, status-* lanes`)**:
   - Every flex column/row holding text inside a card, tool header, tab title, chip, or banner MUST set `.min_w(0.0)` on the flex container and `.w_full().wrap()` (or `.truncate()` for single-line headers/pills) on text nodes. Unbounded `text(...)` inside a `row()` causes horizontal overflow caught by `tools/overflow.py`.
7. **Nested Horizontal Scroll (Tables, Code, Diffs, Diagrams)**:
   - The outer transcript scroll container MUST clip horizontal overflow (`overflow_x_hidden`); wide `Table`, `CodeView`, `DiffView`, and `DiagramFrame` blocks wrap themselves in their own bounded horizontal scroll box (`w_full().min_w(0.0)` + `ScrollSpec::horizontal()`).
8. **Collapsed Rows Never Hide Affordances (`session-tools-core`, `session-approvals`, `session-transcript-messages`)**:
   - Collapsed `ToolRunCard`, `ActivityGroupCard`, `MessageTool`, `MessageReasoning`, and `TodoCard` MUST always show their chevron, one-line summary/result, status/env chips, and running spinner; expanding renders the real nested cards (never a fake text dump).
9. **Pop-Out Secondary Windows (`trellis-tabs`, `panes-adapter-tiles`)**:
   - Use `Tx::open_shared_window(SharedWindowSpec::new(window_key, ...))`. Pop-out windows share `State` and route via `cx.window_key()`; they NEVER overwrite the main window's persisted layout (`PERSIST = !is_popout`) and hide their own pop-out/close header buttons when `TileAlone`.

---

## 3.10 Headless Scenes Plan (`s3-scenes`)

All 18 Surface 3 scenes use deterministic fixture state (zero network I/O, `status.bar_hidden = false`, animations settled) and MUST pass `tools/overflow.py` with 0 overflows:

| Scene Name | Default Theme | Coverage |
| --- | --- | --- |
| `session-kitchen-sink` | `light` | Full `LiveSession` with user/assistant markdown, streaming caret, reasoning, folded `ToolRunCard`, `ActivityGroupCard`, `ErrorCard`, `Citations`, `NextSteps`, `Ruler`, `Header`, `BackgroundArea`, `StatusBar` |
| `session-kitchen-sink-dark` | `dark` | Dark-mode counterpart of `session-kitchen-sink` |
| `session-tools-family` | `light` | Expanded `ToolRunCard`, `FileViewCard`, `DiffViewCard` (unified & split), `JobCard`, `McpAppCard`, `WebArchiveCard`, `SharePublishCard`, `ViewOpenedCard`, `PtyViewCard`, `PlainTool` |
| `session-approvals-asks` | `light` | Pending `ApprovalCard`, `ApprovalGroupCard`, `BatchApprovalCard`, `AskCard` (pending + answered), `ElementFormCard`, `SecretRequestCard`, `SecretShowCard`, `TodoCard` |
| `session-surface-core` | `light` | `json-render` kitchen sink (Card, MetricGrid, Table, Tabs, Steps, Timeline, Callout, Checklist, Code, Diff, Tree, Calendar, ResultBanner) + `OpenUIFence` + `WidgetRenderer` |
| `session-surface-diagrams` | `light` | Charts (`BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel`, `Heatmap`, `Sankey`, `Treemap`, `Venn`, `Quadrant`) + Graphs (`Graph`, `Sequence`, `StateMachine`, `Entities`, `Gantt`, `Kanban`, `Swimlane`, `TreeDiagram`) |
| `session-artifacts-media` | `light` | `ArtifactCard`, `Mermaid`, `TypstBlock`, `Model3dFence`, `ImageMediaCard`, `ImageCompareCard` (wipe slider), `ImageGalleryLightbox`, `MediaPlayerCard` (video + audio waveform) |
| `session-cells-peers` | `light` | Runnable `CellFence` + `KernelStrip` + `Outputs` (ANSI, JSON, image, traceback) + `RunbookBar` + `MessagePeer`, `SendCard`, `GuestMessage`, `HarnessCards` (Autoresearch, Child, Wake, Desk, ContactInbox) |
| `session-header-panels` | `light` | Session `Header` + `HeaderMenu` open + `MemoryPanel` + `LoadoutPanel` + `ContextViewBody` + all banners (`Resume`, `Orphans`, `PauseAll`, `OwnerOffline`) |
| `panes-split-2x2` | `light` | 2×2 Trellis split: chat pane, tab group (3 tabs: chat + `File` tile + `Diff` tile), `Artifact` tile, unported `Note` tile placeholder in real `TileFrame` |
| `panes-split-2x2-dark` | `dark` | Dark-mode counterpart of `panes-split-2x2` |
| `panes-drag-overlay` | `light` | Active drag from sidebar onto right split edge showing `DragOverlay` highlight rect & ghost pill |
| `panes-empty` | `light` | `EmptyWorkspace` landing view + `FloatingComposerDock` preview |
| `status-bar-full` | `light` | Global 22 px `StatusBar` with every chip (`WorkspaceChip`, `PauseAll`, `QueuedChip`, `NeedsYou`, live notice, `DesktopViewingPill`, `PublicSharePill`, `EventsChip`, Plucked-Cord sparkline) |
| `status-bar-menus` | `light` | `StatusBar` with `NoticeHistory` popover & `WorkspaceChip` switcher open |
| `status-tray-expanded` | `light` | Session composer with `BackgroundArea` Folded Horizon drawer expanded (`TrayItems`, `SubagentStrip`, `DocsTray`, `LinksTray`, `HeldStrip`, `AdvisorPill`, `WebPill`, `DoubleChip`, `ToolEnvChips`, `ContactAllowStrip`) |
| `status-stream-drawer` | `light` | Session with `StreamRail`, `StreamHeaderPills`, and docked `StreamDrawer` open |
| `status-bar-dark` | `dark` | Dark-mode `StatusBar` + expanded tray + stream rail |


---

# Performance pass

## P.0 Goal, Bar & Rune `63899f066..43fe33029` API Delta

**Owner's bar**: `rune-ui` MUST look and behave **identically** to the current Surface 1–3 port (zero visual or behavioural regression; all 36 headless scenes deterministic with 0 `tools/overflow.py` violations), while emitting **zero** Rune debug performance warnings (`RUNE_PERF_WARN`) and **zero** main-thread stalls across all live interactions.

**Rune fast-forward delta (`63899f066..43fe33029`, `/Users/sky/Develop/misc/rune`)**:
- **Zero breaking API removals** affecting `rune-ui`.
- **New debug warning**: `text-align-ignored` (`d6913e138`) now warns whenever `.align(...)` / `.align_y(...)` is called on a non-text element (`col()`, `row()`, `el()`). Four live sites exist in `rune-ui` (`artifact_card.rs:736`, `mermaid_card.rs:386`, `model3d_card.rs:1303`, `typst_card.rs:1603`).
- **New/key perf APIs leveraged by this pass** (verified against `docs/api-index.md`, `docs/kit-api-index.md`, and `crates/rune/src/lib.rs`):
  - `App::commit_budget(Duration)` & `App::stall_watchdog(Duration)` (`e80d5dfb0`): opt-in commit-time and UI-thread stall instrumentation.
  - `El::hover_delays(enter: Duration, leave: Duration)` & `Tx::defer_hover_enter(delay: Duration)`: native delayed hover notifications so pointer sweeps across rail/menu rows emit zero commits.
  - `WakeKey::new(u64)`, `Tx::wake_after_key(WakeKey, Duration)`, `Tx::wake_at_key(WakeKey, f64)`, `Tx::wake_at_unix_key(WakeKey, i64)`, `Tx::cancel_wake(WakeKey)`: coalesced, replaceable keyed wakes.
  - `Tx::live_only()`: suppress view rebuild & layout when a handler only mutates `Live<T>` / `LiveShape` or non-rendered bookkeeping.
  - `rune::LiveShape` + `El::live_shape(&LiveShape)` / `rune::canvas_live(&LiveShape)`: GPU-updated vector geometry without view commits or layout.
  - `rune::LocalTime::at(epoch_ms: i64)` (`.offset` seconds east of UTC via OS `localtime_r`): zero-subprocess local UTC offset (`#![forbid(unsafe_code)]`-safe).
  - `rune::task::spawn_background(name, work)` & `rune::Latest<T>`: managed off-thread work pool and latest-wins debounced background requests.
  - `rune::memo(id, version, build)` & `El::cache()` / `El::cache_key(u64)`: view-tree memoization and offscreen texture caching.
  - `Cx::layout_size(key)` / `Cx::layout_size_in(scope, key)`: size-only layout reads that do not depend on scroll offset.
  - `El::virtual_rows_append_only()` + `El::virtual_rows_prefix_version(v)`: O(1) streaming tail appends without re-measuring prefix rows.
  - `Markdown::on_link_key(key)` (plus `on_link_hover_key`, `link_pill_key`, `link_favicon_key`, `on_inline_text_key`) & `Highlighter::highlight_streaming(lang, code)`: required for `rune-kit` internal cache hits.

---

## P.1 Complete Rune Performance Warning-Class Table

Every diagnostic Rune's debug perf tooling (`crates/rune-devtools/src/tooling/perf_warn*.rs`, `crates/rune-host/src/app/observability.rs`, `crates/rune-el/src/input/key_diagnostics.rs`) can emit:

| Class | Source | Trigger / Threshold | Prescribed Rune Fix | Exact API Names |
| --- | --- | --- | --- | --- |
| `first-frame` | `perf_warn/launch.rs` | `setup + init + first view > 100 ms` (`APP_MS`) | Move IO, disk hydration, subprocess probes, and heavy setup out of `main`/`init`/first `view` into `App::on_ready` (or background threads); memoize static hero chrome | `App::on_ready`, `AppHandle::update`, `Tx::instant`, `rune::task::spawn_background`, `rune::memo` |
| `stall` | `perf_warn.rs` + `runq.rs` | Any `init`, `poll`, `update`, or event handler wall time `> 8.0 ms` (`STALL_MS`) AND `blocked > 4.0 * cpu` (`STALL_CPU_RATIO`) with `major_faults == 0` | Move all file IO, subprocesses (`Command::new`), JSON decode, image decode, and `O(N^2)` work off the UI thread | `rune::Latest`, `rune::task::spawn_background`, `crate::bg::*`, `AppHandle::update` / `update_if`, `rune::LocalTime::at` |
| `poll-round-cap` | `perf_warn.rs` | Follow-up `poll` rounds hit `MAX_POLL_ROUNDS` with work still queued | Never re-enqueue unbounded synchronous follow-ups in `poll`; coalesce batches per tick | `AppSpec::poll`, `Tx::wake_after_key` |
| `idle-poll` | `perf_warn/idle.rs` | `poll` returned `true` on `30` consecutive quiet frames (`POLL_FRAMES = 30`) with identical drawn instances | Return `true` from `poll` ONLY when visible state read by `view()` actually changed | `AppSpec::poll` return `bool` |
| `idle-draw` | `perf_warn/idle.rs` | `120` self-woken frames (`IDLE_FRAMES`) within `2.0 s` (`IDLE_SECS`) with no input/motion/visible change | Stop rescheduling `wake_after` once timers/animations settle; cancel keyed wakes when idle | `Tx::wake_after_key`, `Tx::wake_at_key`, `Tx::cancel_wake` |
| `scroll-commit-poll` | `perf_warn/commits.rs` | `poll` returned `true` and committed on `>= 6` frames (`COMMITS = 6`) and `>= 1/4` (`SHARE = 4`) of a scroll's frames | Drive continuous indicator/media motion via `LoopSpec` / `Sequence` / `LiveShape` / `Live<T>` (`poll` returns `false`); debounce scroll-stop with `Tx::wake_after_key` | `El::looping`, `LoopSpec`, `LiveShape`, `El::live_shape`, `Live<T>`, `Tx::wake_after_key` |
| `scroll-commit-handler` | `perf_warn/commits.rs` | Handler (`on_hover`, `on_hover_change`, `on_layout_tx`, `on_drawn_layout_tx`, `on_pointer_move_local`, `on_wheel`, `on_scroll_offset_state`, `on_visible_rows*`) committed on `>= 6` frames and `>= 1/4` of a scroll | Call `Tx::live_only()` when handler only updates `Live<T>` or bookkeeping, or when `on_wheel` returns `false` / `on_layout_tx` sees unchanged size; move hover visuals to `El::hover*` | `Tx::live_only`, `El::on_scroll_offset`, `El::on_scroll_offset_state`, `El::on_layout_tx`, `Live<T>` |
| `scroll-commit-read` | `perf_warn/commits.rs` | View's layout read (`Cx::window_layout`, `window_layout_in`, `anchor_placement`, `layout`) moved and committed on `>= 6` frames and `>= 1/4` of a scroll | Use `Cx::layout_size` for width/height reads, or gate `window_layout` strictly to active drag / open overlay | `Cx::layout_size`, `Cx::layout_size_in`, `Cx::window_layout_with`, `El::on_layout_tx` |
| `hover-rows` | `perf_warn/commits.rs` | Single `on_hover` / `on_hover_change` registration site committed the view for `>= 8` distinct elements (`HOVER_ROWS = 8`) | Paint hover via `El::hover` / `hover_fill` / `hover_group` / `group_*` / `hover_alone`; for hover popovers/tips, combine `El::hover_delays(enter, leave)` with `Tx::live_only()` + `Tx::wake_after_key` | `El::hover`, `El::hover_fill`, `El::hover_group`, `El::group_*`, `El::hover_alone`, `El::hover_delays`, `Tx::defer_hover_enter`, `Tx::live_only` |
| `instant-scroll` | `perf_warn/commits.rs` | `Tx::scroll_to_instant` / `scroll_to_y` / `scroll_key_to` moved the same scroll key on `8` consecutive committing frames (`INSTANT_FRAMES = 8`) | Use spring glide (`Tx::scroll_to_with`) instead of per-frame instant jumps | `Tx::scroll_to_with`, `Tx::scroll_to_bottom` |
| `virtual-overbuild` | `perf_warn.rs` | `El::virtualize` built `> 200` rows (`OVERBUILD_ROWS`) and `> 4×` mounted rows (`OVERBUILD_RATIO`) | Use `El::virtual_rows(count, est_h, key, build)` so offscreen rows are never built | `El::virtual_rows` |
| `virtual-remount-fallback` | `perf_warn.rs` | Virtual list shifted window on scroll-only commit (`CommitWhy::VIRTUAL`) but fell back to a full view rebuild | Keep `virtual_rows_version` & `virtual_rows_prefix_version` stable during scroll (never bump on scroll or unrelated ticks) | `El::virtual_rows_version`, `El::virtual_rows_prefix_version` |
| `virtual-reveal-selected` | `perf_warn.rs` | `.reveal_selected(true)` set on `virtual_rows` without `.virtual_selected_row(..)` | Set `.virtual_selected_row(idx)` or call `Tx::scroll_into_view*` explicitly | `El::virtual_selected_row`, `Tx::scroll_into_view` |
| `virtual-append-broken` | `perf_warn.rs` | `.virtual_rows_append_only()` changed an existing row's key without bumping `.virtual_rows_version(..)` | Always bump `virtual_rows_prefix_version` on prepend/edit and keep keys monotonic on tail append | `El::virtual_rows_append_only`, `El::virtual_rows_version`, `El::virtual_rows_prefix_version` |
| `memo-key-replaced` | `perf_warn.rs` | `rune::memo(id, ..)` wrapped a root element already keyed differently | Match the inner key to `id` or omit redundant `.key(..)` inside `memo` | `rune::memo`, `El::key` |
| `memo-id-reused` | `perf_warn.rs` | Same resolved memo/region `id` used twice in one view build | Give every `memo` / `region` a unique scoped key (include session/entry/block index) | `rune::memo`, `rune::region` |
| `live-text-ignored` | `perf_warn.rs` | `.live_text(..)` placed on a non-text, editable, rich, link, or secure element | Apply `.live_text(..)` only on plain `text(..)` elements | `El::live_text`, `LiveText` |
| `text-wrap-ignored` | `perf_warn.rs` | `.wrap()` / `.set_wrap()` / `.wrap_anywhere()` called on a non-text element | Remove or use `.flex_wrap()` on containers; keep `.wrap()`/`.wrap_anywhere()` on `text(..)` only | `El::wrap`, `El::wrap_anywhere`, `El::flex_wrap` |
| `text-align-ignored` | `perf_warn.rs` | `.align()` / `.set_align()` / `.align_y()` / `.set_align_y()` called on a non-text element (`col()`, `row()`, `el()`) | Replace with container alignment `.items_start()` / `.items_center()` / `.justify_center()` / `.center()` / `.self_center()` | `El::items_start`, `El::items_center`, `El::justify_center`, `El::center` |
| `commit-over-budget` / `ui-stall-watchdog` / `live-only-stale` / `duplicate-key` | `perf_warn/budget.rs`, `watchdog.rs`, `live_check`, `key_diagnostics.rs` | Commit exceeds `RUNE_COMMIT_BUDGET_MS` / `App::commit_budget`; UI thread stalls past `App::stall_watchdog`; `Tx::live_only()` used when view output would change; duplicate sibling keys | Memoize heavy view work (`Markdown`, `Highlighter`, Sugiyama, JSON parsing, `session_tree` lookups); pass Markdown `*_key` memo keys; keep `strict_keys(true)` | `rune::memo`, `El::cache`, `Markdown::on_link_key`, `Highlighter::highlight_streaming`, `App::commit_budget`, `App::stall_watchdog`, `App::strict_keys` |

---

## P.2 Complete `rune-ui` Performance Audit Table

Every site in `rune-ui/src/` and `rune-ui/crates/trellis/src/` that currently triggers or can trigger a Rune perf warning under live interactions:

| File : Line | Warning Class | Root Cause & Exact Fix | Owning Lane |
| --- | --- | --- | --- |
| `src/app.rs:76` | `first-frame`, `stall` | `State::default()` calls synchronous `prefs::hydrate_state(&mut state)` (`std::fs::read`) during `init`. Remove from `State::default()`; run `prefs::hydrate_async()` from `App::on_ready` via `bg::read_file_then` (headless keeps defaults). | `perf-rpc-host` |
| `src/app.rs:150` | `stall` | `setup(_s, _waker)` discards the `Waker`. Call `crate::bg::set_waker(waker)` here and `crate::bg::set_handle(handle.clone())` in `build_app()` so every lane can use `bg::*` and `rune::Latest`. | `perf-rpc-host` |
| `src/app.rs:483-493` | `first-frame`, `stall` | `on_ready` starts RPC and lanes; also call `crate::bg::warm_local_tz()` and `crate::sidebar::prefs::hydrate_async()` here, and wire optional `RUNE_PERF_WATCHDOG_MS` / `RUNE_COMMIT_BUDGET_MS` debug hooks in `build_app()`. | `perf-rpc-host` |
| `src/rpc/client.rs:328-332` | `first-frame`, `stall` | `Rpc::start` constructs `LocalTransport::from_env` on UI thread (ensure `discover` / `std::fs::read_to_string` in `transport.rs:126,152` executes exclusively inside `Worker::run` on `theuth-rpc`, never during `from_env`). | `perf-rpc-host` |
| `src/rpc/client.rs:382-389` | `stall` | `Rpc::call<M>` runs `serde_json::from_value::<M::Result>(val)` INSIDE `handle.update(...)` on the **main UI thread** (blocks hundreds of ms on 4,874-session `ListSessions` payloads). Move typed decoding to the `theuth-rpc` worker thread (`Cmd::CallDecoded`) and add `Rpc::call_map<M, R>` for off-thread post-decode transforms. | `perf-rpc-host` |
| `src/rpc/client.rs:1468-1481` | `stall`, `scroll-commit-poll`, `commit-over-budget` | `Worker::run` calls `self.handle.update(...)` once per `subscribe_events` notification (floods UI thread with dozens of commits per streaming burst). Coalesce all notifications drained in one socket-read slice (up to 64 events / 8 ms) into a **single** `handle.update` batch. | `perf-rpc-host` |
| `src/rpc/transport.rs:126,152` | `stall` | `LocalTransport::discover` / `read_engine_listen` perform sync `std::fs::read_to_string` / `std::fs::read`. Assert/guarantee `discover` is only ever called on the `theuth-rpc` background thread (and `live_check` CLI). | `perf-rpc-host` |
| `src/sidebar/store.rs:399-413` | `stall` (**Owner Warning #4: 2283 ms**) | `effective_lingering_map` loops over all 4,874 sessions calling `session_tree::root_of(&sess.id, sessions)`, which rebuilds `remote_mirrors(sessions)` (3 `BTreeMap`s over all 4,874 rows) on every iteration — `O(N^2 log N)` on UI thread! Replace with O(1) lookup on precomputed `SessionIndex`. | `perf-sidebar-store` |
| `src/sidebar/store.rs:351-383` | `stall`, `commit-over-budget` | `rebuild_rows` recomputes `active_roots`, `effective_lingering_map`, `build_rows`, and `SessionIndex` synchronously on UI thread after `ListSessions` arrives. Migrate `ListSessions` fetch to `s.rpc.call_map` to build `SessionIndex` off-thread, cache `index`, `active_roots`, and `rail_rows` on `StoreState`, and use `SessionIndex` in `rebuild_rows`. | `perf-sidebar-store` |
| `src/sidebar/store.rs:327-348` | `idle-draw` | `store::poll` relies on passive polling for `RELATIVE_TIME_TICK_MS` & linger expiry. Arm `tx.wake_after_key(bg::wake_keys::SIDEBAR_LINGER, next_due)` when lingering rows exist or relative tick is active; cancel when idle. | `perf-sidebar-store` |
| `src/sidebar/session_tree.rs:59-93,115-260` | `stall`, `commit-over-budget` | `root_of`, `open_target`, `is_root_chat`, `subtrees`, `active_roots`, and `build_rows` each rebuild `remote_mirrors` (`O(N log N)`) from scratch per call. Add `SessionIndex::build(&[SessionSummary])` (`O(N)`) and `*_with_index` methods (`O(1)` lookup). | `perf-sidebar-store` |
| `src/sidebar/session_tree.rs:691,726` | `stall` (**Owner Warning #5: 28 ms**) | `local_utc_offset_ms()` and `local_tz_abbr()` synchronously fork+exec `Command::new("date").output()` on the UI thread! Replace `local_utc_offset_ms` with `crate::bg::local_utc_offset_ms(now_ms)` (`rune::LocalTime::at`, 0 subprocesses) and `local_tz_abbr` with `crate::bg::local_tz_abbr()`. | `perf-sidebar-store` |
| `src/sidebar/prefs.rs:108,157,179-180` | `first-frame`, `stall` | `load()` does sync `std::fs::read` during `init`; `save_state()` does sync `create_dir_all` + `write` + `rename` on UI thread on every resize/toggle/space switch. Add `hydrate_async()` via `bg::read_file_then` and rewrite `save_state()` to dispatch via `bg::write_file_atomic`. | `perf-sidebar-store` |
| `src/sidebar/agent_tree.rs:226-253` | `idle-draw`, `scroll-commit-poll` | `agent_tree::poll` needs explicit `tx.wake_after_key(bg::wake_keys::SIDEBAR_AGENT_AGO, ...)` when `expanded_roots` is non-empty and `tx.cancel_wake` when empty; use `s.sidebar.store.index` instead of rescanning `sessions` in `agent_tree_row`. | `perf-sidebar-store` |
| `src/sidebar/mod.rs:96-136` | `scroll-commit-poll` (**Owner Warning #2: 6/6 scroll frames**), `virtual-remount-fallback`, `idle-draw` | `poll` scans all 4,874 sessions in `has_visible_thinking`, updates `ANIM_CLOCK_MS` every 33 ms, increments `s.sidebar.store.rows_version += 1`, and returns `true` — forcing full view + virtual-list rebuilds at 30 fps even during scroll! Replace with `indicators::tick_thinking_live(now_ms)` updating a shared `LiveShape`, arming `tx.wake_after_key(bg::wake_keys::SIDEBAR_THETA, Duration::from_millis(33))`, checking cached `!s.sidebar.store.active_roots.is_empty()` in O(1), and returning **`false`** (0 view commits, 0 `rows_version` bumps). | `perf-sidebar-indicators` |
| `src/sidebar/indicators.rs:20-36,199-213` | `scroll-commit-poll`, `commit-over-budget` | `thinking_indicator` rebuilds SVG path strings on every view rebuild using global `ANIM_CLOCK_MS`. Store a shared `LiveShape` per color (small `HashMap<u32, LiveShape>` or unit-normalized color-tinted `LiveShape` / `canvas_live`) updated in-place by `tick_thinking_live(now_ms)` via `LiveShape::update` so the exact `Moon \ Shadow` crescent animates at 30 fps with **zero** view commits (and holds `+1.2` rest pose in headless mode). | `perf-sidebar-indicators` |
| `src/sidebar/session_list.rs:526-540,563-586` | `scroll-commit-handler`, `virtual-remount-fallback` | Verify `on_scroll_offset_state` retains `tx.live_only()` on every branch; verify `rows_version` only increments on actual structural/label changes (never on animation ticks). | `perf-sidebar-indicators` |
| `src/sidebar/session_item.rs` | `commit-over-budget`, `hover-rows` | Audit `session_item` row builder: ensure all hover visuals use `El::hover_group()` + `group_*` / `hover_alone()` (zero `on_hover*` state); use O(1) `s.sidebar.store.index` for root/subtree/open_target checks. | `perf-sidebar-indicators` |
| `src/sidebar/rail.rs:535` | `hover-rows` (**Owner Warning #3: 8 elements**), `scroll-commit-handler` | `on_hover_change` on every rail section button commits the view on every pointer enter/leave. Add `.hover_delays(Duration::from_millis(HOVER_DWELL_MS), Duration::from_millis(CLOSE_DELAY_MS))`, call `tx.live_only()` when only mutating hover bookkeeping (or when `open_popover` does not change), and arm `tx.wake_after_key(bg::wake_keys::SIDEBAR_RAIL_HOVER, ...)`. | `perf-sidebar-rail` |
| `src/sidebar/rail.rs:125,168,202,210,362,384,614,628` | `commit-over-budget`, `first-frame` | `rail::view` calls `session_tree::{root_of, active_roots, build_rows, subtrees}` over all 4,874 sessions on EVERY view build! Read cached `s.sidebar.store.index`, `s.sidebar.store.active_roots`, and `s.sidebar.store.rail_rows` in O(1). | `perf-sidebar-rail` |
| `src/sidebar/rail.rs:975-1020` | `idle-draw` | `rail::poll` checks dwell/close timers without keyed wakes. Arm `tx.wake_after_key(bg::wake_keys::SIDEBAR_RAIL_HOVER, remaining)` only while a timer is active and cancel when idle. | `perf-sidebar-rail` |
| `src/sidebar/rail_popover.rs:102` | `hover-rows`, `scroll-commit-handler` | `on_hover_change` on popover surface commits on enter/leave even though it only toggles `pointer_in_popover` / `close_since_ms`. Call `tx.live_only()` and arm/cancel `bg::wake_keys::SIDEBAR_RAIL_HOVER`. | `perf-sidebar-rail` |
| `src/sidebar/rail_popover.rs:364,455,460,570,803,845,863,1015,1033,1281` | `commit-over-budget` | 10 per-frame `session_tree::{subtrees, is_root_chat, open_target, active_roots}` calls over all sessions inside `view` and click handlers. Replace all with O(1) `s.sidebar.store.index` & `s.sidebar.store.active_roots` lookups. | `perf-sidebar-rail` |
| `src/sidebar/app_sidebar.rs:104-161` | `scroll-commit-poll`, `idle-draw` | `app_sidebar::poll` steps `display_width` and checks `rail_tip_close_ms` without keyed wakes. Arm `tx.wake_after_key(bg::wake_keys::SIDEBAR_WIDTH, Duration::from_millis(16))` ONLY while `(target - display_width).abs() >= 0.5` and `SIDEBAR_RAIL_TIP` ONLY while `rail_tip_close_ms.is_some()`, cancelling immediately on settle. | `perf-sidebar-rail` |
| `src/sidebar/app_sidebar.rs:345,433` | `hover-rows` | `on_hover_change` on every rail nav button (8+ buttons!) and on the `RailTip` card commits the view on every pointer enter/leave. Add `.hover_delays(...)` on triggers, call `tx.live_only()` whenever `rail_tip_key` does not change, and arm `bg::wake_keys::SIDEBAR_RAIL_TIP` on leave. | `perf-sidebar-rail` |
| `src/sidebar/workspaces.rs:323-353,1410,1501,1623` | `hover-rows`, `idle-draw` | Three `on_hover_change` handlers commit on bookkeeping-only updates (`close_at_ms` / `pointer_in_popover`). Add `.hover_delays(...)` on rail trigger, call `tx.live_only()` when `popover_open` did not flip, and arm/cancel `bg::wake_keys::SIDEBAR_SPACES_HOVER`. | `perf-sidebar-rail` |
| `src/sidebar/library_popover.rs:374-410,1456,1484` | `hover-rows`, `idle-draw` | `on_hover_change` on rail Library trigger and popover surface commit on bookkeeping updates. Add `.hover_delays(...)`, call `tx.live_only()` when `open` did not flip, and arm/cancel `bg::wake_keys::SIDEBAR_LIBRARY_HOVER`. | `perf-sidebar-rail` |
| `crates/trellis/src/workspace.rs:2694-2700` | `scroll-commit-handler` | `.on_layout` commits unconditionally on every layout callback even when `[w, h]` and system flags are unchanged. Switch to `.on_layout_tx` and call `tx.live_only()` whenever `is_dark`/`reduced_motion`/`forced_colors` and `(w, h)` did not change. | `perf-trellis` |
| `crates/trellis/src/workspace.rs:2711-2714` | `scroll-commit-handler` | `.on_wheel` commits on EVERY wheel event over the workspace even when `ws.handle_wheel(ev)` returns `false` (ordinary transcript/sidebar scrolling!). Call `tx.live_only()` whenever `handle_wheel` returns `false`. | `perf-trellis` |
| `crates/trellis/src/tabs.rs:174,280,286,327,329` | `scroll-commit-read` | `cx.window_layout` called 5× per tabbar in `view`. Replace width-only reads (`327, 329`) with `cx.layout_size(...)`; gate root/tablist/tab `window_layout` calls (`174, 280, 286`) so they only run while a drag is active or overflow/drag metrics are needed. | `perf-trellis` |
| `crates/trellis/src/panel.rs:566,567,1340` | `scroll-commit-read` | `cx.window_layout` used solely for width (`r[2]`) at `566, 567` → replace with `cx.layout_size(...)`. At `1340`, gate `window_layout(&pill_key)` to when the pill menu/drag is open or compute anchor on press. | `perf-trellis` |
| `crates/trellis/src/menu.rs:1001,1066,1138` | `hover-rows`, `scroll-commit-read` | `on_hover_change` at `1001` commits on every menu item crossed (8+ items in context menus!). Call `tx.live_only()` when submenu/hover target did not change and use `.hover_fill(...)` for highlight + `.hover_delays` for submenu open. Gate `window_layout` (`1066, 1138`) strictly to when the menu/submenu is open. | `perf-trellis` |
| `crates/trellis/src/persist.rs:118,125,133-138,146,190` | `stall`, `first-frame` | `FileStorage` performs synchronous `std::fs::read_to_string`/`write`/`rename`/`remove_file` inside `start` and `poll`. Keep `FileStorage` for sync callers/tests, and expose `PersistDebouncer::take_due(&mut self, now_ms: f64) -> Option<LayoutDocument>` + `FileStorage::path_for_key(&self, key: &str) -> PathBuf` so host apps (`panes`) can run disk IO off-thread without `trellis` importing app crates. | `perf-trellis` |
| `src/panes/lib_panes.rs:476,499,516-551` | `stall`, `first-frame`, `scroll-commit-poll` | `configure_workspace` installs sync `trellis::FileStorage` and `start()` calls sync `hydrate_workspaces`. Replace with an async `BgFileStorage` (in-memory cache + `bg::write_file_atomic` / `bg::remove_file` + async initial load in `on_ready` via `bg::read_file_then`). In `poll`, arm `tx.wake_after_key(bg::wake_keys::PANES_*, ...)` only while Trellis springs/persist/arrivals are active, cancelling when idle. | `perf-panes-status` |
| `src/panes/mod.rs:290-325` | `idle-draw` | Ensure `panes::poll` propagates keyed wakes and returns `false` when nothing visible changed. | `perf-panes-status` |
| `src/status/store.rs:811-965` | `scroll-commit-poll`, `idle-draw` | `poll` drives Plucked-Cord spring (`904-957`) every frame and relies on passive wakes for notice expiry, 1 s rate roll, and reconnect countdown. Arm `tx.wake_after_key(bg::wake_keys::STATUS_*, ...)` for each active timer and cancel when settled; render the sparkline curve through a shared `LiveShape` (`status/bar.rs`) updated without view commits during scroll (`poll` returns `false` for pure sparkline wave frames, `true` only on width/notice/bucket transitions). | `perf-panes-status` |
| `src/status/store.rs:1080` | `stall` | `Command::new(bin).spawn()` runs on the UI thread in `relaunch_engine`. Dispatch via `crate::bg::spawn("theuth-relaunch", move || { ... })`. | `perf-panes-status` |
| `src/status/background_area.rs:60-115` | `scroll-commit-poll`, `idle-draw` | `poll` steps `horizon_anim` and 1 Hz deadlines without keyed wakes. Arm `tx.wake_after_key(bg::wake_keys::STATUS_HORIZON, Duration::from_millis(16))` ONLY while `(target - horizon_anim).abs() > 1e-4` and `STATUS_HELD_DEADLINE` ONLY while `has_active_deadlines`, cancelling on settle. | `perf-panes-status` |
| `src/status/bar.rs` | `scroll-commit-poll`, `commit-over-budget` | Bind sparkline `LiveShape` (`El::live_shape` / `canvas_live`) so wave animation runs at 60 fps with 0 view commits; ensure all status bar chip popovers/menus incur 0 view work when closed. | `perf-panes-status` |
| `src/ui/command.rs:600` | `hover-rows` | `item.on_hover(...)` fires on every command list item (348 items in `ModelPicker`!). Replace pointer-driven `set_highlighted` commits with pure `.hover_fill(t.accent)` + `El::hover_group()` (or `on_hover_change` with `tx.live_only()` if pointer only needs keyboard-sync on next arrow key) so sweeping the pointer across all 348 models emits **0** view commits. | `perf-ui-composer` |
| `src/ui/tooltip.rs:180` | `hover-rows` | Already uses `hover_delays`, but `on_hover_change` commits even when `is_tooltip_open(&key) == inside` (e.g. pointer leaves an un-opened tooltip). Call `tx.live_only()` whenever `set_tooltip_open` makes no state change. | `perf-ui-composer` |
| `src/composer/mod.rs:308-365` | `idle-draw` | Uses unkeyed `tx.wake_after(...)` in `poll` (`344, 354`), which accumulates overlapping timers. Switch to `tx.wake_after_key(bg::wake_keys::COMPOSER_STOP_HOLD / COMPOSER_SEND_ANIM, ...)` and cancel when idle. | `perf-ui-composer` |
| `src/composer/voice_hold.rs:85-113` | `idle-draw` | Uses unkeyed `tx.wake_at(...)` (`97, 109`). Switch to `tx.wake_at_key(bg::wake_keys::COMPOSER_VOICE_HOLD, ...)` and cancel when `Idle`. | `perf-ui-composer` |
| `src/composer/attach/mod.rs:447,701` | `stall` | `add_file_path` synchronously runs `std::fs::metadata` (`701`) and `decode_local_image` (`std::fs::read` + `raster_rgba_contain`, `447`) on the UI thread! Insert the `HeldItem::File` immediately with `size_bytes: None, pixels: None`, then run `metadata` + `decode_local_image` off-thread via `bg::spawn_then` and patch the held item by key when ready. | `perf-ui-composer` |
| `src/composer_meta/mod.rs:574-582` | `idle-draw` | `poll` disarms two-tap Clear confirmation without a keyed wake. Accept `tx: &mut Tx` (or arm `tx.wake_after_key(bg::wake_keys::COMPOSER_META_CLEAR, ...)` when armed and cancel on disarm). | `perf-ui-composer` |
| `src/composer_meta/composer_meta.rs:971` | `hover-rows` | `on_hover_change` on compact buttons commits the whole view on hover enter/leave. Call `tx.live_only()` when `context_compact_hint` did not change, and add `.hover_delays(Duration::from_millis(80), Duration::from_millis(60))` (or drive caption via `LiveText` + `tx.live_only()`). | `perf-ui-composer` |
| `src/new_chat/new_chat_pane.rs` | `first-frame`, `commit-over-budget` | Memoize static hero mark (`EclipseMark`) + greeting subtree with `rune::memo` keyed on `(dark, compact_mode)` to reduce first-frame and idle view build time. | `perf-ui-composer` |
| `src/session/transcript.rs:172,287-288` | `virtual-remount-fallback`, `commit-over-budget` | Sets `.virtual_rows_prefix_version(slice.prefix_version)` without `.virtual_rows_append_only()`! Add `.virtual_rows_append_only()` so streaming appends skip re-measuring all prior rows (ensure `reduce.rs` / `transcript.rs` bumps `prefix_version` on prepend/edit). | `perf-session-transcript` |
| `src/session/transcript.rs:425-456` | `scroll-commit-handler` | `on_scroll_offset_state` mutates `sl.scroll.active_row` on EVERY scroll frame WITHOUT calling `tx.live_only()` — committing the entire view on every frame of transcript scroll! Store a per-session `Live<f32>` scroll fraction (read by `ruler.rs`), update it inside `on_scroll_offset_state`, and call `tx.live_only()` unless `pinned_bottom` actually flipped or `should_load` triggered. | `perf-session-transcript` |
| `src/session/ruler.rs` | `scroll-commit-handler` | Read the per-session `Live<f32>` scroll fraction (via `El::live_offset` / `LiveShape` or debounced `SESSION_SCROLL_SETTLE` wake) instead of requiring per-frame `sl.scroll.active_row` view commits during scroll. | `perf-session-transcript` |
| `src/session/scroll.rs:114-185` | `idle-draw`, `instant-scroll` | Wire `tx.wake_after_key(bg::wake_keys::SESSION_SCROLL_SETTLE, ...)` for entering/flash expiry and cancel when empty; verify jump/restore paths never emit 8 consecutive `scroll_to_instant` commits. | `perf-session-transcript` |
| `src/session/message_assistant.rs:280-325` | `commit-over-budget` | Re-splits segments and rebuilds `Markdown::new(...)` on every commit without `rune::memo`, and attaches `.on_link_tx` (`304`) WITHOUT `.on_link_key(...)` (which defeats `rune-kit`'s internal Markdown cache!). Add `.on_link_key("theuth-href")` and wrap settled (`!*streaming`) assistant message bodies in `rune::memo`. | `perf-session-transcript` |
| `src/session/message_simple.rs:166,615` | `commit-over-budget` | Rebuilds `Markdown::new(...)` without `rune::memo` or `.on_link_key(...)`. Add `.on_link_key(...)` where links are wired and wrap settled message bodies in `rune::memo`. | `perf-session-transcript` |
| `src/session/mod.rs:603-650` | `idle-draw` | Ensure `session::poll` returns `false` when no sub-poll changed visible state and propagates `tx` to all sub-polls for keyed wakes. | `perf-session-transcript` |
| `src/session/artifact_card.rs:736` | `text-align-ignored` | `.align(Align::Start)` called on `col()`. Replace with `.items_start()`. Also wrap `Markdown::new` (`590, 592`) in `rune::memo`. | `perf-session-tools-artifacts` |
| `src/session/mermaid_card.rs:386` | `text-align-ignored`, `commit-over-budget` | `.align(Align::Start)` called on `col()` → replace with `.items_start()`. Wrap settled Mermaid diagram builds in `rune::memo` keyed on `(key, src_hash, dark)`. | `perf-session-tools-artifacts` |
| `src/session/model3d_card.rs:1303` | `text-align-ignored`, `commit-over-budget` | `.align(Align::Start)` called on `col()` → replace with `.items_start()`. Memoize JSON parse / card body with `rune::memo` keyed on `(key, src_hash, dark)`. | `perf-session-tools-artifacts` |
| `src/session/typst_card.rs:1603` | `text-align-ignored`, `commit-over-budget` | `.align(Align::Start)` called on `col()` → replace with `.items_start()`. Memoize settled Typst body with `rune::memo`. | `perf-session-tools-artifacts` |
| `src/session/code_cards.rs:782,1197,1272` | `commit-over-budget` | Constructs `Highlighter::builtin()` and re-highlights full file/diff code blocks on every view build! Reuse a `thread_local!` `Highlighter` (and `highlight_streaming` when streaming) and wrap settled `FileViewCard` / `DiffViewCard` / code blocks in `rune::memo`. | `perf-session-tools-artifacts` |
| `src/session/artifact_panel.rs:1034,1091,1639` | `commit-over-budget` | Rebuilds `Markdown::new` on every frame for open artifact panels. Wrap preview body in `rune::memo` keyed on `(art_id, content_hash, dark, view_mode)`. | `perf-session-tools-artifacts` |
| `src/session/diagram_frame.rs:359,876` | `scroll-commit-handler`, `stall` | `on_wheel` (`359`) commits on ordinary scroll when `!(ev.mods.ctrl \|\| ev.mods.cmd)` → call `tx.live_only()` before returning `false`. `save_bytes_dialog` (`876`) runs sync `std::fs::write(path, &bytes)` on UI thread → dispatch via `crate::bg::write_file(path, bytes)`. | `perf-session-tools-artifacts` |
| `src/session/job_card.rs:81-125` | `idle-draw` | `job_card::poll` tails running jobs every 2 s without keyed wakes. Arm `tx.wake_after_key(bg::wake_keys::SESSION_JOB_TAIL, Duration::from_secs(2))` ONLY when `any_active`, and cancel when idle. | `perf-session-tools-artifacts` |
| `src/session/approvals_store.rs:441-545` | `idle-draw` | `approvals_store::poll` wakes every 1 s via unkeyed `tx.wake_after` while collecting or showing a secret countdown. Switch to `tx.wake_after_key(bg::wake_keys::SESSION_APPROVALS, ...)` and cancel when idle. | `perf-session-tools-artifacts` |
| `src/session/media_image.rs:1340,1343,1459` | `stall`, `scroll-commit-handler` | Save callback (`1340, 1343`) synchronously executes `std::fs::read(&src_path)` + `std::fs::write(&dest, data)` on the UI thread → move to `crate::bg::spawn_then`! `on_wheel` (`1459`) returns `false` without `tx.live_only()` on normal scroll → call `tx.live_only()` when `!(ctrl \|\| cmd)`. | `perf-session-media` |
| `src/session/media_compare.rs:769,795` | `scroll-commit-handler`, `hover-rows` | `on_pointer_move_local` (`769`) and `on_hover_change` (`795`) commit the full view on every pointer move over the compare stage. Call `tx.live_only()` when only hover/cursor overlay moves (or drive reticle/loupe via `Live<f32>`). | `perf-session-media` |
| `src/session/media_annotations.rs:1264,1278` | `scroll-commit-handler`, `hover-rows` | `on_pointer_move_local` (`1264`) and `on_hover_change` (`1278`) commit the full view on every mouse pixel when hovering annotations/eraser. Always call `tx.live_only()` when tool != Eraser, and drive eraser cursor ring via `Live<[f32; 2]>` + `tx.live_only()`. | `perf-session-media` |
| `src/session/media_gallery.rs:987` | `scroll-commit-handler` | Lightbox `on_wheel` (`987`) commits view on every wheel notch; drive lightbox zoom/pan via `Live` or call `tx.live_only()` when zoom is clamped at min/max. | `perf-session-media` |
| `src/session/media_player.rs:467-522,1646,1651,2381,2386` | `scroll-commit-poll`, `scroll-commit-handler`, `hover-rows` | `media_player::poll` (`467`) returns `true` EVERY frame while playing — triggering `scroll-commit-poll` whenever the user scrolls while audio/video plays! Drive playhead fraction (`Live<f32>`) and timecode (`LiveText`) without view commits, arm `tx.wake_after_key(bg::wake_keys::SESSION_MEDIA_PLAYER, Duration::from_millis(50))`, and return `true` ONLY on play/pause/ended/A-B state transitions. In scrub-bar `on_pointer_move_local`/`on_hover_change` (`1646, 1651, 2381, 2386`), drive scrub preview via `Live` + `tx.live_only()`. | `perf-session-media` |
| `src/session/surface/diagrams/charts.rs:74,154,674,751,1079,1518,1793,2027` | `hover-rows`, `commit-over-budget` | `on_hover` (`154, 751`) across chart bars/series triggers `hover-rows` when sweeping >= 8 bars; replace with `El::hover_fill` / `hover_group` + `tx.live_only()` / `LiveText` tooltip readout. Memoize `serde_json::from_value` + chart builds (`74, 674, 1079, 1518, 1793, 2027`) with `rune::memo`. | `perf-session-surface-cells` |
| `src/session/surface/diagrams/flow_area.rs:169,531,930` | `commit-over-budget` | Re-deserializes `TreemapProps`, `SankeyProps`, `VennProps` and recomputes layouts on every view build. Wrap each diagram in `rune::memo` keyed on `(key, props_hash, dark)`. | `perf-session-surface-cells` |
| `src/session/surface/diagrams/matrix.rs:53,358` | `commit-over-budget` | Re-deserializes `HeatmapProps`, `QuadrantProps` on every view build. Wrap in `rune::memo` keyed on `(key, props_hash, dark)`. | `perf-session-surface-cells` |
| `src/session/surface/diagrams/graph.rs:2020,2136,2386,2866` | `commit-over-budget` | Runs full `layout_sugiyama(...)` graph layout inside `view` on EVERY frame! Wrap graph/state/entity/tree diagram renders in `rune::memo` keyed on `(key, props_hash, dark)`. | `perf-session-surface-cells` |
| `src/session/surface/diagrams/process.rs:1299` | `commit-over-budget` | Runs `layout_sugiyama(...)` inside `view` on every frame. Wrap in `rune::memo` keyed on `(key, props_hash, dark)`. | `perf-session-surface-cells` |
| `src/session/surface/parse.rs:214-275` | `commit-over-budget` | Re-parses full JSON / JSONL patch streams from `&str` on every view build. Cache parsed `SurfaceDoc` in a bounded thread-local LRU (`(hash, len) -> Arc<ParsedSurface>`) so unchanged fences hit in O(1). | `perf-session-surface-cells` |
| `src/session/surface/openui.rs:708,934,967` | `commit-over-budget` | Re-runs `Highlighter::builtin().highlight(...)` and `Markdown::new` every frame. Reuse a `thread_local!` `Highlighter` and wrap settled OpenUI blocks in `rune::memo`. | `perf-session-surface-cells` |
| `src/session/surface/registry.rs:1971,2290` | `commit-over-budget` | Calls `Highlighter::builtin()` on every view build. Reuse a `thread_local!` `Highlighter` and wrap code/diff widgets in `rune::memo`. | `perf-session-surface-cells` |
| `src/session/surface/widgets.rs:183-270` | `commit-over-budget` | Re-deserializes `ListItem`, `WidgetFamily`, `WidgetSnapshot`, `WidgetSpec`, `WidgetsNode` via `serde_json::from_value` on every frame. Wrap `view_widget` in `rune::memo` keyed on `(fence_key, spec_hash, dark)`. | `perf-session-surface-cells` |
| `src/session/cells/outputs.rs:312,835,851,1311` | `commit-over-budget` | Re-parses JSON outputs and rebuilds `Markdown::new` on every frame for cell outputs. Wrap rendered output items in `rune::memo` keyed on `(cell_key, output_idx, content_hash, dark)`. | `perf-session-surface-cells` |

---

## P.3 Frozen Shared Mechanisms (Exact Rust Signatures)

All parallel lanes MUST code directly against these frozen signatures. Do not rename, alter arguments, or duplicate them.

### P.3.1 Shared Off-Thread Runner, Timezone Cache & `WakeKey` Registry (`src/bg.rs` — IMPLEMENTED)

Already written in full in `rune-ui/src/bg.rs` and wired via `mod bg;` in `rune-ui/src/main.rs`:

```rust
// rune-ui/src/bg.rs
pub mod wake_keys {
    pub const RPC_EVENT_BATCH: WakeKey = WakeKey::new(1);
    pub const SIDEBAR_LINGER: WakeKey = WakeKey::new(2);
    pub const SIDEBAR_AGENT_AGO: WakeKey = WakeKey::new(3);
    pub const SIDEBAR_THETA: WakeKey = WakeKey::new(4);
    pub const SIDEBAR_WIDTH: WakeKey = WakeKey::new(5);
    pub const SIDEBAR_RAIL_HOVER: WakeKey = WakeKey::new(6);
    pub const SIDEBAR_RAIL_TIP: WakeKey = WakeKey::new(7);
    pub const SIDEBAR_LIBRARY_HOVER: WakeKey = WakeKey::new(8);
    pub const SIDEBAR_SPACES_HOVER: WakeKey = WakeKey::new(9);
    pub const COMPOSER_STOP_HOLD: WakeKey = WakeKey::new(10);
    pub const COMPOSER_SEND_ANIM: WakeKey = WakeKey::new(11);
    pub const COMPOSER_VOICE_HOLD: WakeKey = WakeKey::new(12);
    pub const COMPOSER_META_CLEAR: WakeKey = WakeKey::new(13);
    pub const PANES_PERSIST: WakeKey = WakeKey::new(14);
    pub const PANES_ARRIVAL: WakeKey = WakeKey::new(15);
    pub const PANES_SPRING: WakeKey = WakeKey::new(16);
    pub const STATUS_NOTICE: WakeKey = WakeKey::new(17);
    pub const STATUS_SPARK: WakeKey = WakeKey::new(18);
    pub const STATUS_RATE_ROLL: WakeKey = WakeKey::new(19);
    pub const STATUS_RECONNECT: WakeKey = WakeKey::new(20);
    pub const STATUS_HORIZON: WakeKey = WakeKey::new(21);
    pub const STATUS_HELD_DEADLINE: WakeKey = WakeKey::new(22);
    pub const SESSION_SCROLL_SETTLE: WakeKey = WakeKey::new(23);
    pub const SESSION_APPROVALS: WakeKey = WakeKey::new(24);
    pub const SESSION_JOB_TAIL: WakeKey = WakeKey::new(25);
    pub const SESSION_MEDIA_PLAYER: WakeKey = WakeKey::new(26);
}

pub fn set_handle(handle: AppHandle<State>);
pub fn set_waker(waker: Waker);
pub fn handle() -> Option<AppHandle<State>>;
pub fn waker() -> Option<Waker>;

pub fn spawn(name: &'static str, work: impl FnOnce() + Send + 'static);
pub fn spawn_then<T, W, A>(name: &'static str, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    A: FnOnce(&mut State, T, &mut Tx) + Send + 'static;
pub fn spawn_then_if<T, W, A>(name: &'static str, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    A: FnOnce(&mut State, T, &mut Tx) -> bool + Send + 'static;

pub fn write_file(path: PathBuf, bytes: Vec<u8>);
pub fn write_file_atomic(path: PathBuf, bytes: Vec<u8>);
pub fn remove_file(path: PathBuf);
pub fn write_file_then(
    path: PathBuf,
    bytes: Vec<u8>,
    done: impl FnOnce(&mut State, std::io::Result<()>, &mut Tx) + Send + 'static,
);
pub fn read_file_then(
    path: PathBuf,
    done: impl FnOnce(&mut State, std::io::Result<Vec<u8>>, &mut Tx) + Send + 'static,
);

pub fn local_utc_offset_ms(epoch_ms: i64) -> i64;
pub fn local_tz_abbr() -> &'static str;
pub fn warm_local_tz();
```

### P.3.2 Off-Thread Typed RPC Decode & Coalesced Event Pump (`src/rpc/client.rs` — owned by `perf-rpc-host`)

1. **`Rpc::call<M: Method>` (existing signature UNCHANGED)**:
   - Every existing caller automatically receives off-thread JSON deserialization!
   - Internally, `Rpc::call<M>` sends a worker-side transform closure (`Box<dyn FnOnce(Result<Value, RpcError>) -> Box<dyn FnOnce(&mut State, &mut Tx) + Send + 'static> + Send + 'static>`) on `Cmd::Call`, which runs `serde_json::from_value::<M::Result>(val)` **on the `theuth-rpc` worker thread** before invoking `self.handle.update(ui_apply)`.
2. **New frozen method `Rpc::call_map` (for heavy post-decode work such as `ListSessions` → `SessionIndex`)**:
   ```rust
   impl Rpc {
       /// Typed RPC call whose `map` closure runs on the `theuth-rpc` worker thread immediately
       /// after deserializing `M::Result`, delivering the precomputed `R` to `done` on the UI thread.
       pub fn call_map<M, R>(
           &self,
           params: M::Params,
           map: impl FnOnce(M::Result) -> R + Send + 'static,
           done: impl FnOnce(&mut State, Result<R, RpcError>, &mut Tx) + Send + 'static,
       )
       where
           M: Method,
           R: Send + 'static;
   }
   ```
3. **Coalesced `subscribe_events` Event Pump (`Worker::run`)**:
   - In `Worker::run`, accumulate decoded `crate::wire::Event` notifications from `SubOwner::MainFeed` in a `Vec<crate::wire::Event>` buffer (`event_batch`, max `64` events or flushed at end of each socket-drain pass / `8 ms` window).
   - Flush the entire `event_batch` in a **single** `self.handle.update(move |s, tx| { for ev in batch { crate::app::on_event(s, &ev, tx); } })` call instead of calling `self.handle.update` once per event. Preserve exact FIFO event order relative to RPC responses (flush `event_batch` immediately before delivering any RPC response or `ConnState` transition!).

### P.3.3 Precomputed `O(N)` `SessionIndex` & Cached Store Data (`src/sidebar/session_tree.rs` & `src/sidebar/store.rs` — owned by `perf-sidebar-store`, consumed by `perf-sidebar-rail` & `perf-sidebar-indicators`)

```rust
// rune-ui/src/sidebar/session_tree.rs
#[derive(Clone, Debug, Default)]
pub struct SessionIndex { /* O(N) precomputed HashMap/BTreeMap lookups */ }

impl SessionIndex {
    /// Build all mirror/root/open_target/subtree maps in a single O(N) pass over `sessions`.
    pub fn build(sessions: &[SessionSummary]) -> Self;
    /// O(1) lookup by session id.
    pub fn get<'a>(&self, id: &str, sessions: &'a [SessionSummary]) -> Option<&'a SessionSummary>;
    /// O(1) root chat id (falls back to `id` if unknown).
    pub fn root_of<'a>(&'a self, id: &'a str) -> &'a str;
    /// O(1) navigation target (folds mirrored remote root onto its proxy).
    pub fn open_target<'a>(&'a self, id: &'a str) -> &'a str;
    /// O(1) root chat predicate (matches `is_root_chat`).
    pub fn is_root_chat(&self, id: &str) -> bool;
    /// O(1) slice of session ids in `root_id`'s subtree (empty slice if none).
    pub fn subtree(&self, root_id: &str) -> &[String];
}

// O(N) variants using a prebuilt `SessionIndex` (existing public signatures remain for tests):
pub fn active_roots_with_index(
    sessions: &[SessionSummary],
    index: &SessionIndex,
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> BTreeSet<String>;

pub fn build_rows_with_index(
    sessions: &[SessionSummary],
    index: &SessionIndex,
    projects: &[Project],
    active_ids: &BTreeSet<String>,
    lingering: &BTreeMap<String, u64>,
    active_lens: &Lens,
    collapsed_projects: &BTreeSet<String>,
    expanded_roots: &BTreeSet<String>,
    archived_open: bool,
    now_ms: u64,
) -> (Vec<Row>, usize);
```

```rust
// rune-ui/src/sidebar/store.rs (fields added to `StoreState`, updated in `rebuild_rows` and `ListSessions`)
pub struct StoreState {
    // ... existing fields unchanged ...
    pub index: crate::sidebar::session_tree::SessionIndex,
    pub active_roots: BTreeSet<String>,
    /// Uncollapsed `build_rows` snapshot for `rail.rs` (zero `session_tree` work in `view`).
    pub rail_rows: Vec<crate::sidebar::session_tree::Row>,
    pub rail_elsewhere: usize,
}
```

```rust
// rune-ui/src/sidebar/prefs.rs (new frozen async hydration seam called from `app.rs` `on_ready`)
pub fn hydrate_async();
```

### P.3.4 Strict `poll` Return Contract (ALL Lanes)

1. Every `poll(s, now, tx) -> bool` function MUST return `true` **if and only if** a field read by `view()` actually changed.
2. Any sub-module that drives a timer (hover grace, countdown, toast expiry, relative-time tick, finite tween, job tail, media clock) MUST schedule its next wake using its reserved `bg::wake_keys::*` token via `tx.wake_after_key` / `tx.wake_at_key` and MUST call `tx.cancel_wake(key)` as soon as the timer becomes idle.
3. Continuous indicator/playhead/wave animations (`thinking_indicator`, status sparkline wave, media playhead) MUST update `Live<T>` / `LiveShape` / `LiveText` or use `El::looping` (`LoopSpec` / `Sequence`) and return **`false`** from `poll` so scrolling NEVER triggers `scroll-commit-poll`.
4. `composer_meta::poll` updates its signature to `pub fn poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool` (updated in `composer_meta/mod.rs` by `perf-ui-composer` and call site in `app.rs:155` by `perf-rpc-host`).
5. Sidebar sub-module wake seams (keeps existing `poll` signatures unchanged while `sidebar/mod.rs` arms/cancels `bg::wake_keys::SIDEBAR_*`):
   ```rust
   // perf-sidebar-store
   // src/sidebar/store.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;
   // src/sidebar/agent_tree.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;

   // perf-sidebar-rail
   // src/sidebar/rail.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;
   // src/sidebar/app_sidebar.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;
   // src/sidebar/workspaces.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;
   // src/sidebar/library_popover.rs
   pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>;
   ```

### P.3.5 Trellis Persistence Seam (`crates/trellis/src/persist.rs` — owned by `perf-trellis`, consumed by `perf-panes-status`)

Preserves the strict zero-`theuth-rune`-imports invariant in `crates/trellis/`:

```rust
// rune-ui/crates/trellis/src/persist.rs
impl FileStorage {
    /// Resolve the on-disk JSON path for `key` so host adapters can perform async disk I/O.
    pub fn path_for_key(&self, key: &str) -> std::path::PathBuf;
}

impl PersistDebouncer {
    /// If the debounce window has elapsed, take and return the pending `LayoutDocument`
    /// without invoking synchronous storage I/O.
    pub fn take_due(&mut self, now_ms: f64) -> Option<LayoutDocument>;
}
```

### P.3.6 Transcript ↔ Ruler Live Scroll Seam (`src/session/transcript.rs` & `src/session/ruler.rs` — both owned by `perf-session-transcript`)

- Store a per-session `Live<f32>` scroll fraction (range `0.0..=1.0`) in `SessionScrollState` (or thread-local keyed by `session_id`).
- `transcript.rs`'s `on_scroll_offset_state` updates the `Live<f32>` directly and calls `tx.live_only()` unless `pinned_bottom` flipped or `should_load` fired (0 view commits per scroll frame!).
- `ruler.rs` binds its active indicator position to that `Live<f32>` via `El::live_offset` / `LiveShape`, and only rebuilds on turn-list count/height changes.

---

## P.4 File Ownership Table (11 File-Disjoint Lanes)

Every modified file belongs to **exactly one** lane. `src/bg.rs` and `src/main.rs` are already finalized in the skeleton and MUST NOT be edited by any lane.

| Lane | Owned Files (Exclusive) | Site Count |
| --- | --- | --- |
| `perf-rpc-host` | `src/rpc/client.rs`, `src/rpc/transport.rs`, `src/app.rs` | 7 |
| `perf-sidebar-store` | `src/sidebar/store.rs`, `src/sidebar/session_tree.rs`, `src/sidebar/prefs.rs`, `src/sidebar/agent_tree.rs` | 7 |
| `perf-sidebar-indicators` | `src/sidebar/mod.rs`, `src/sidebar/indicators.rs`, `src/sidebar/session_item.rs`, `src/sidebar/session_list.rs` | 4 |
| `perf-sidebar-rail` | `src/sidebar/rail.rs`, `src/sidebar/rail_popover.rs`, `src/sidebar/app_sidebar.rs`, `src/sidebar/workspaces.rs`, `src/sidebar/library_popover.rs` | 9 |
| `perf-trellis` | `crates/trellis/src/workspace.rs`, `crates/trellis/src/tabs.rs`, `crates/trellis/src/panel.rs`, `crates/trellis/src/menu.rs`, `crates/trellis/src/persist.rs` | 6 |
| `perf-panes-status` | `src/panes/lib_panes.rs`, `src/panes/mod.rs`, `src/status/store.rs`, `src/status/background_area.rs`, `src/status/bar.rs` | 6 |
| `perf-ui-composer` | `src/ui/command.rs`, `src/ui/tooltip.rs`, `src/composer/mod.rs`, `src/composer/voice_hold.rs`, `src/composer/attach/mod.rs`, `src/composer_meta/mod.rs`, `src/composer_meta/composer_meta.rs`, `src/new_chat/new_chat_pane.rs` | 8 |
| `perf-session-transcript` | `src/session/transcript.rs`, `src/session/scroll.rs`, `src/session/ruler.rs`, `src/session/message_assistant.rs`, `src/session/message_simple.rs`, `src/session/mod.rs` | 7 |
| `perf-session-tools-artifacts` | `src/session/code_cards.rs`, `src/session/artifact_card.rs`, `src/session/artifact_panel.rs`, `src/session/typst_card.rs`, `src/session/mermaid_card.rs`, `src/session/model3d_card.rs`, `src/session/diagram_frame.rs`, `src/session/job_card.rs`, `src/session/approvals_store.rs` | 9 |
| `perf-session-media` | `src/session/media_image.rs`, `src/session/media_compare.rs`, `src/session/media_gallery.rs`, `src/session/media_player.rs`, `src/session/media_annotations.rs` | 5 |
| `perf-session-surface-cells` | `src/session/surface/parse.rs`, `src/session/surface/openui.rs`, `src/session/surface/registry.rs`, `src/session/surface/widgets.rs`, `src/session/surface/diagrams/charts.rs`, `src/session/surface/diagrams/flow_area.rs`, `src/session/surface/diagrams/matrix.rs`, `src/session/surface/diagrams/graph.rs`, `src/session/surface/diagrams/process.rs`, `src/session/cells/outputs.rs` | 10 |

*(Total: 11 lanes, 64 files, 78 audit entries, 0 overlapping files.)*

---

## P.5 Integrator Measurement & Verification Plan

### 1. Build & Regression Gates
1. `cargo check --workspace` and `cargo test --workspace` in `rune-ui/` — 0 errors, 0 new warnings.
2. Verify `#![forbid(unsafe_code)]` and crate-boundary invariants (`crates/trellis/` has zero `theuth_rune` / `crate::` app imports; `src/session/` has zero `trellis` imports).
3. Run all 36 headless scenes (`--scene <name> --snap <out.png> --tree <out.txt>`) and `python3 tools/overflow.py` — **0 overflows**, **0 duplicate-key panics**, **0 visual diffs** against pre-pass baseline snaps.

### 2. Live Instrumentation & Capture Command
Run a **debug** build against the live local theuth engine with all Rune perf diagnostics enabled and stderr teed to a log file:

```bash
RUNE_PERF_WARN=1 \
RUNE_COMMIT_BUDGET_MS=12 \
RUNE_PERF_WATCHDOG_MS=16 \
./target/debug/theuth-rune 2>&1 | tee /tmp/theuth-perf-after.log
```

*(Record a matching `/tmp/theuth-perf-before.log` on the pre-pass commit for before/after comparison. Also run one trace capture with `--trace /tmp/theuth-perf.trace.json` if desired to inspect per-stage commit timings: `view`, `layout`, `text`, `apply`, `paint`.)*

### 3. Mandatory Interaction Script (Exercise Every Surface for >= 60 s)
Execute each interaction sequentially in one live session while capturing stderr:
1. **Cold start**: Launch `theuth-rune` against a live engine with ~4,800+ sessions, wait 3 s for initial `ListSessions` + `on_ready` hydration to settle.
2. **Hover sweep (expanded sidebar + collapsed icon rail)**:
   - Hover smoothly across >= 15 session rows in the expanded sidebar.
   - Collapse to the 56 pt icon rail (`⌘B`), sweep quickly across all >= 8 rail buttons (New chat, Active, Projects, Library, Spaces, Settings) without pausing, then dwell 200 ms on one section to open its popover and move into the popover.
3. **Scroll (sidebar + long transcript)**:
   - Expand sidebar, scroll rapidly up and down through hundreds of rows while at least one session is in `Thinking` state.
   - Open a long session transcript (50+ messages with Markdown, code blocks, tool cards, diagrams/charts, and media cards) and scroll continuously top-to-bottom and back for >= 3 s.
4. **Open & switch sessions**: Switch rapidly between 5 sessions (including one with a deep subagent tree and one with `json-render` / Mermaid / code cards).
5. **Stream a reply**: Send a prompt in a session and observe a multi-paragraph streaming assistant reply with fenced code while scrolling slightly up and clicking Jump-to-Latest.
6. **Panes split / resize / drag**: Open a second pane via split, drag a tab between panels, resize a split gutter, open a tab context menu and hover across all >= 8 menu items, then close a tab and reopen with `⌘⇧T`.
7. **Status-bar & composer menus**:
   - Open each status-bar popover (`WorkspaceChip`, `PauseAll`, `NoticeHistory`, `EventsChip`), trigger a transient notice (e.g. copy action) so the Plucked-Cord sparkline animates, and wait 5 s idle.
   - Open the `ModelPicker` (348 models) and sweep the pointer across >= 15 models; open the `ContextMenu` and hover compact buttons; attach a local image file.
8. **Idle rest**: Leave the window completely untouched for 10 s.

### 4. Pass / Fail Criteria & Metrics Table
Record the following before/after metrics in `rune-ui/notes/integrator.md`:

| Metric | Target (Pass Bar) |
| --- | --- |
| `rune: first frame took ...` (`first-frame`) | **0 warnings** (`setup + init + first view < 100 ms`; record exact breakdown ms) |
| `rune: ... blocked ... ms` (`stall`) | **0 warnings** (0 UI-thread stalls `> 8 ms`) |
| `rune: poll returned true ... of ... frames of a scroll` (`scroll-commit-poll`) | **0 warnings** |
| `rune: ... committed the view on ... of ... frames of a scroll` (`scroll-commit-handler` / `scroll-commit-read`) | **0 warnings** |
| `rune: on_hover... committed the view for ... elements` (`hover-rows`) | **0 warnings** |
| `rune: poll returned true on 30 consecutive quiet frames` / `idle-draw` | **0 warnings** (0% steady-state CPU at idle) |
| `text-align-ignored` / `text-wrap-ignored` / `live-text-ignored` / `virtual-*` / `memo-*` / `instant-scroll` | **0 warnings** |
| `UiStalled` watchdog events (`RUNE_PERF_WATCHDOG_MS=16`) | **0 events** across all 8 interactions |
| `commit-over-budget` (`RUNE_COMMIT_BUDGET_MS=12`) during scroll & hover | **0 events** during scroll/hover; record p50/p95 commit ms before & after |
| `ListSessions` (4,874 sessions) UI-thread update duration | **`< 8 ms`** (down from **2,283 ms**) |
| Headless scenes (`36/36`) + `tools/overflow.py` | **36/36 pass**, **0 overflows**, **0 visual regressions** |


---

# Surface: library

> **Scope**: The `/library` route and every component in `crates/desktop/ui/src/components/library/` (incl. `sources/` and `secrets/`), full parity audit of the sidebar `LibraryPopover` (`src/sidebar/{library_popover,create_terminal,decks,whiteboards}.rs`), AND every screen/viewer a library row opens at full desktop fidelity: **Artifacts**, **Web Archives**, **Notes & Boards** (Yjs-synced block editor + Board Reader with anchors/excerpts/tours/ask), **Knowledge**, **Notebooks + Sources**, **Tools / MCP / Builtins / Categories / Always-Ask**, **Skills**, **Terminals + Terminal History**, **Meetings + Briefs**, **Secrets Vault** (separate screen — strictly isolated from `/library`), **Whiteboard Canvas** (full pan/zoom, cards of every kind, links, frames, pencil ink, lasso, undo/redo, send-to-chat), and **Decks + Frontpage** (live runtime stream, Surface/HTML/OpenUI/Markdown sections, HTML bridge + headless snapshot responder, script runs, pin/schedule/frontpage settings). All viewers open as Trellis panes via `src/panes` (view payloads, splits, popouts) or as standalone `Route::View(path)` routes. Desktop only; mobile/touch sheet variants are out of scope.

---

## L.1 Invariants & Architectural Decisions

1. **Secrets Isolation Invariant (Hard Rule)**:
   - Secrets NEVER appear in `LibraryItemType`, `ALL_SOURCES`, type chips, counts, omnibox `type:` tokens, omnibox suggestions, or unified search results.
   - Secrets live exclusively on `/secrets`, `/vault`, and `/vault/environments` (opened from the sidebar LibraryPopover "Secrets" link, explicit URL/navigation, or `ViewHost`).
2. **Dual Hosting via `ViewHost` & `LibraryRoute`**:
   - Every viewer and library screen renders identically whether hosted in a standalone main-window route (`Route::View(path)` -> `ViewHost::Route`) or inside a Trellis pane (`TileKind::View`, `TileKind::Note`, `TileKind::Whiteboard`, `TileKind::Deck`, `TileKind::Skill`, `TileKind::Terminals`, `TileKind::Archive`, `TileKind::Artifact` -> `ViewHost::Tile { tile_id }`).
   - `crate::library::router::parse_route(path: &str) -> LibraryRoute` is the single canonical parser for all 24 library/viewer route patterns and query params (`?q=`, `?tab=`, `?from=`, `?section=`, `?anchor=`, `?path=`, `?node=`).
   - `ViewTile` (`src/panes/tiles/kinds/view.rs`) maintains per-tile navigation history (`s.library.view_tile_history`) so in-tile back navigation (`originBack`), title syncing, and popout work identically to React's `ViewTile` + `MemoryRouter`.
3. **Reuse Existing `rune-ui` & `rune-kit` Subsystems — Zero Re-Porting**:
   - **Artifacts / Mermaid / Typst / 3D / Media**: call `crate::session::{artifact_card, mermaid_card, typst_card, model3d_card, diagram_frame, media_image, media_player}`, `crate::typst_doc`, `crate::three_d`, `crate::snapshot`.
   - **Terminals / PTY**: call `crate::term` (`rune-ui/crates/ghostty-term`) for live PTY tiles and `rune_kit::ansi_log` for terminal history transcripts.
   - **Inline Web / HTML Decks / Web Archive HTML**: call `crate::web` (`WebSurface` / `WKWebView` / native web view) and `crate::panes::web_frame`.
   - **Surface / OpenUI / Markdown in Decks & Viewers**: call `crate::session::surface::{parse, catalog, registry, openui}`, `rune_kit::Markdown`, `rune_kit::CodeEditor`, `rune_kit::Table`, `rune_kit::Tree`, `rune_kit::syntax`, `rune_kit::diff::DiffView`.
   - **Canvas & Pan/Zoom**: use `rune_kit::zoom_pan` and `rune_kit::node_graph` (enabled in `Cargo.toml`) + `rune::Canvas` for Whiteboard canvas, links, and pencil ink layers.
   - **Menus & Reorder**: use `rune_kit::menu` and `rune_kit::sortable` (enabled in `Cargo.toml`) alongside `crate::ui` overlays.
4. **Real Yjs CRDT Document Sync (`src/doc_sync/`)**:
   - Uses `yrs = "=0.28.2"` (`features = ["sync"]`) + `base64 = "0.23"` in `rune-ui/Cargo.toml` to mirror `crates/document/src/mirror.rs` byte-for-byte.
   - **Notes & Boards** operate on the `yrs::XmlFragment` named `"document-store"` (`doc.get_or_insert_xml_fragment("document-store")`).
   - **Whiteboards** operate on 7 `yrs::Map` roots: `meta` (`schema = 1`), `cards`, `links`, `frames`, `ink`, `marks`, `aliases`.
   - Sync protocol uses `methods::DocOpen`, `methods::DocUpdate`, `methods::DocJoin`, `methods::DocAwareness`, `methods::DocClose`, plus `Event::DocEvent` / `Event::DocumentChanged`. Local updates are queued and debounced (`WakeKey::DOC_SYNC_FLUSH`, 40 ms) with retry backoff (`WakeKey::DOC_SYNC_RETRY`).
5. **Performance Compliance (Inherited from Perf Pass)**:
   - Zero `on_hover` view-committing loops on list rows: use `hover_group` + `group_opacity` / `group_bg` for hover-revealed row actions in UnifiedLibrary, NotesList, VaultListPane, KnowledgeTree, DecksList, and WhiteboardsList.
   - Virtualize long lists (`El::virtual_rows`) for UnifiedLibrary rows, VaultListPane, Artifacts list, Knowledge tree, Terminal history transcript/events, and Meeting transcripts.
   - Never commit full view trees on pointer-move during Whiteboard pan/zoom, card drag, lasso, or ink drawing: use `Tx::live_only()` (`LiveValue` / `Canvas`) during drag and commit to `yrs::Doc` on pointer-up (and `WakeKey::WHITEBOARD_INK_IDLE` 1500 ms for ink strokes).
   - Never run unconditional animations or polling timers when a surface is idle; arm `WakeKey` timers only when active (e.g., `LIBRARY_AGO` 60 s only when `/library` is mounted; `SECRETS_REVEAL` only while a revealed secret has a TTL; `MEETING_TICK` only while recording; `DECK_REFRESH` only when a deck has a live interval).

---

## L.2 Crates & `rune-kit` Features Added (`rune-ui/Cargo.toml`)

Pre-edited by the contract skeleton:
- `rune-kit`: added features `"node-graph"`, `"menu"`, `"sortable"` (to existing `"markdown"`, `"syntax"`, `"math"`, `"mermaid"`, `"code-editor"`, `"table"`, `"diff"`, `"chart"`, `"timeline"`, `"ansi-log"`, `"media-viewer"`, `"zoom-pan"`, `"tree"`).
- `yrs = { version = "=0.28.2", features = ["sync"] }` — matches `crates/document` workspace version for exact Yjs v1 binary update & state-vector compatibility.
- `base64 = "0.23"` — base64 encoding/decoding of Yjs state vectors, updates, awareness frames, whiteboard blobs, and artifact/image bytes.

---

## L.3 Shared-File Edits Manifest (Pre-Edited by Contract Skeleton)

The following existing files outside the new Surface 4 directories were edited by the contract skeleton so all 32 lanes code against real, compiling-shaped seams:

| File (`rune-ui/...`) | Exact Change |
| --- | --- |
| `Cargo.toml` | Enabled `rune-kit` features `node-graph`, `menu`, `sortable`; added `yrs = "=0.28.2"` (`sync`) and `base64 = "0.23"`. |
| `src/bg.rs` | Reserved `WakeKey` constants `27..=40`: `LIBRARY_AGO`, `DOC_SYNC_RETRY`, `DOC_SYNC_FLUSH`, `SECRETS_REVEAL`, `VAULT_UNSEAL_POLL`, `KNOWLEDGE_SEARCH`, `TERMINAL_POLL`, `MEETING_TICK`, `WHITEBOARD_SHIMMER`, `WHITEBOARD_INK_IDLE`, `WHITEBOARD_AUTOSAVE`, `DECK_REFRESH`, `DECK_SNAP_TIMEOUT`, `EDITOR_FIND_DEBOUNCE`. |
| `src/theme.rs` | Added 8 light & dark whiteboard palette tokens to `Tok`, `build_light()`, `build_dark()`: `wb_sticky_bg`, `wb_sticky_border`, `wb_sticky_fg`, `wb_blue`, `wb_green`, `wb_amber`, `wb_red`, `wb_violet`. |
| `src/icons.rs` | Added 42 new `pub static` Lucide SVG definitions in `pub mod raw` and 45 `pub fn` wrappers (`bold`, `calendar_range`, `case_sensitive`, `clipboard`, `cloud_off`, `ellipsis`, `file_plus_2`, `focus`, `folder_git_2`, `frame`, `git_compare`, `grip_vertical`, `help_circle`, `highlighter`, `indent_decrease`, `indent_increase`, `italic`, `keyboard_off`, `lasso_select`, `link`, `list`, `list_tree`, `lock_keyhole_open`, `message_circle_question`, `message_square_more`, `mic_off`, `move_right`, `panel_left_close`, `panel_right_close`, `pen`, `pen_line`, `plug_zap`, `power`, `rectangle_horizontal`, `redo_2`, `replace`, `replace_all`, `scan`, `shapes`, `spline`, `strikethrough`, `table_of_contents`, `undo_2`, `whole_word`, `x_circle`). |
| `tools/gen_icons.py` | Added all 15 Surface 4 React directories to `SCAN_TARGETS`. |
| `src/main.rs` | Declared `mod deck; mod doc_sync; mod library; mod viewers; mod whiteboard;`. |
| `src/app.rs` | Added `State` fields `doc_sync`, `library`, `viewers`, `whiteboard`, `deck`; added `Route::View(String)` + `pub fn navigate_view(s: &mut State, path: String, tx: &mut Tx)`; wired `navigate`, `on_event`, `start_lanes`, `poll`, `on_key_preview`, `view`. |
| `src/scenes.rs` | Registered 30 Surface 4 headless scenes (15 surfaces × light & dark) in `SCENES` and `default_theme_for_scene`. |
| 11 exhaustive `Route` matches | Added `Route::View(_) => ...` arms to `src/composer_meta/composer_meta.rs` (3), `src/panes/lib_layout_agent.rs` (1), `src/panes/tiles/host.rs` (1), `src/sidebar/{app_sidebar,agent_tree,chrome,desks,pinned_decks,rail_popover,session_list,session_menu}.rs`. |

**Existing files owned by Surface 4 lanes (NOT pre-edited)**:
- `sidebar-library-parity` owns: `src/sidebar/{library_popover,create_terminal,decks,whiteboards}.rs` (replacing `open_unported_notice` stubs with real pane/route/popout/drag wiring).
- `library-panes-wiring` owns: `src/panes/tiles/registry.rs` and `src/panes/tiles/kinds/{view,note,whiteboard,skill,terminals,archive}.rs` (wiring real viewer rendering, `TileKind::Deck`, and `ViewTile` per-tile history).

---

## L.4 Module Layout

```text
rune-ui/src/
  doc_sync/                         # [doc-sync] Shared Yjs (yrs) document sync engine for Notes, Boards, Whiteboards
    mod.rs                          # DocSyncState, DocSession, ConnectionStatus, PeerPresence, ensure_open/close/apply_local
    provider.rs                     # RPC handshake (DocOpen/DocUpdate/DocJoin/DocClose), base64 framing, Event::DocEvent reducer
    queue.rs                        # Debounced outbound update queue (40 ms flush) & exponential retry backoff
    awareness.rs                    # Cursor/selection/viewport awareness encoding & peer presence map

  library/                          # /library unified surface, omnibox, 14 sources, Tools/MCP, Skills, Router
    mod.rs                          # [contract] LibraryState, ViewTileHistory, route dispatch, event fan-out
    router.rs                       # [library-core] LibraryRoute (24 variants), ViewHost, parse_route, open_in_pane_or_route
    sources_registry.rs             # [library-core] LibraryItemType (14 kinds, NO secrets), LibraryRow, LibrarySource trait, ALL_SOURCES
    filter.rs                       # [library-core] ParsedQuery, FilterToken (type:/project:/updated:/sub:), UpdatedWindow, SortOrder, apply_filter
    items.rs                        # [library-core] LibraryItemsStore (cache per source, live counts, invalidation, loading/error states)
    origin.rs                       # [library-core] OriginBack (from= query param, label, back navigation), moved-resource helpers, display names/requirements
    grouping.rs                     # [library-core] Time-bucket & project grouping (Today, Yesterday, This week, Earlier / by project)
    unified_library.rs              # [library-ui] UnifiedLibrary (virtualized dense list, type chips with live counts, project/updated/sort row, row menus, hover actions, keyboard nav)
    omnibox.rs                      # [library-ui] LibraryOmnibox (removable token chips, free-text input, suggestion dropdown with keyboard nav)
    scrollable_chip_row.rs          # [library-ui] ScrollableChipRow (horizontal chip strip with left/right fade masks + chevron buttons)
    web_archive_grid.rs             # [library-ui] WebArchiveGrid (thumbnail card grid toggle for Web Archives)
    overview.rs                     # [library-ui] Library Overview header/summary cards & empty/loading/error states
    page.rs                         # [library-ui] /library page shell (header, New menu, view toggle, UnifiedLibrary vs WebArchiveGrid)
    tools.rs                        # [library-tools] /tools page (MCP servers tab, Builtins tab, Categories tab, search, reload)
    tool_categories.rs              # [library-tools] ToolCategories list, enable/disable toggles, per-category tool counts
    builtins.rs                     # [library-tools] Builtins catalog (filterable list, descriptions, AlwaysAskSelect per tool)
    add_mcp_dialog.rs               # [library-tools] AddMcpDialog (stdio / SSE / HTTP transport form, env vars, headers, test connection)
    always_ask_select.rs            # [library-tools] AlwaysAskSelect dropdown (Default / Always Ask / Allow)
    mcp_home.rs                     # [library-tools] MCP Home action strip (discover/install curated servers, repo management)
    skills.rs                       # [library-skills] /skills & /skills/:name (skill list, search, sync, install/add repo, Markdown body viewer, copy/invoke)
    scenes.rs                       # [library-scenes] All 30 headless scenes (light & dark) for Library and every viewer
    sources/
      mod.rs                        # [contract] Re-exports all 14 source adapters + helpers
      helpers.rs                    # [library-sources-a] Shared row builders, time formatting, project lookup, row action helpers
      artifacts.rs                  # [library-sources-a] Artifacts source (ListArtifacts -> LibraryRow)
      web_archives.rs               # [library-sources-a] WebArchives source (WebArchiveList -> LibraryRow)
      knowledge.rs                  # [library-sources-a] Knowledge source (KnowledgeList -> LibraryRow)
      skills.rs                     # [library-sources-a] Skills source (ListSkills -> LibraryRow)
      notes.rs                      # [library-sources-a] Notes source (DocList kind=note -> LibraryRow)
      boards.rs                     # [library-sources-a] Boards source (DocList kind=board -> LibraryRow)
      whiteboards.rs                # [library-sources-b] Whiteboards source (DocList kind=whiteboard -> LibraryRow)
      decks.rs                      # [library-sources-b] Decks source (DeckList -> LibraryRow)
      terminals.rs                  # [library-sources-b] Live Terminals source (TerminalsList -> LibraryRow)
      terminal_history.rs           # [library-sources-b] Terminal History source (TerminalHistoryList -> LibraryRow)
      notebooks.rs                  # [library-sources-b] Notebooks source (NotebookList -> LibraryRow)
      asks.rs                       # [library-sources-b] Asks source (NotebookAskList / pending asks -> LibraryRow)
      meetings.rs                   # [library-sources-b] Meetings source (MeetingList -> LibraryRow)
      briefs.rs                     # [library-sources-b] Briefs source (BriefList -> LibraryRow)

  viewers/                          # All non-whiteboard/non-deck viewer screens
    mod.rs                          # [contract] ViewersState aggregating all 11 viewer states + lifecycle fan-out
    secrets/                        # Secrets Vault (/secrets, /vault, /vault/environments) — strictly separate from /library
      mod.rs                        # [contract] SecretsVaultState, VaultTab
      vault_view.rs                 # [secrets-vault-list] Top-level Vault screen (locked/unseal host vs 2-pane split + Settings tab)
      vault_list_pane.rs            # [secrets-vault-list] Left list pane (search, source/tag filters, virtualized rows, New Secret button)
      vault_filter.rs               # [secrets-vault-list] Search + filter predicate (local vault, 1Password/Bitwarden external, sends)
      labels.rs                     # [secrets-vault-list] Kind/source/status labels & icon mapping
      types.rs                      # [secrets-vault-list] Unified VaultListItem enum (Local, External, Send)
      sso.rs                        # [secrets-vault-list] External provider SSO/OAuth launch & poll banner
      vault_detail_pane.rs          # [secrets-vault-detail] Right detail pane (fields, masked values, TOTP countdown, versions, notes, edit/delete)
      reveal.rs                     # [secrets-vault-detail] Timed reveal/copy manager (`WakeKey::SECRETS_REVEAL`, auto-remask)
      add_secret_modal.rs           # [secrets-vault-detail] Create/Edit secret modal (kv/login/env/note kinds, fields, destination)
      send_dialog.rs                # [secrets-vault-detail] Secret Send dialog (create expiring share link, copy URL, revoke)
      destination_picker.rs         # [secrets-vault-detail] Destination picker (Local Vault vs External connection folder)
      add_connection.rs             # [secrets-vault-conn] Add External Secret Connection wizard (Bitwarden/Vaultwarden/1Password/AWS)
      conn_settings.rs              # [secrets-vault-conn] Per-connection sync/test/login/remove settings
      settings_tab.rs               # [secrets-vault-conn] Vault Settings tab (auto-lock, UX defaults, external connections, unlock devices)
      unlock_card.rs                # [secrets-vault-conn] Vault unlock card (master password, Touch ID / device unlock, unseal requests)
      unlock_host.rs                # [secrets-vault-conn] Locked/uninitialized/unsealing state switcher
      vault_settings.rs             # [secrets-vault-conn] Vault seal/lock/change-password/backup actions
      password_form.rs              # [secrets-vault-conn] Master password input + visibility toggle + strength meter
      unseal.rs                     # [secrets-vault-conn] Unseal request polling (`WakeKey::VAULT_UNSEAL_POLL`) & device approval
    artifacts/                      # [viewer-artifacts] /artifacts & /artifacts/:id
      mod.rs, viewer.rs, archive_view.rs, session_label.rs
    webarchive/                     # [viewer-webarchive] /archives/:id
      mod.rs, viewer.rs, types.rs
    notes/                          # [viewer-notes] /notes, /notes/:id, /boards
      mod.rs, notes_list.rs, note_page.rs, note_outline.rs, note_chat.rs, chat_picker.rs,
      export_menu.rs, move_note.rs, server_chip.rs, wide_layout.rs, stats.rs, groups.rs, create.rs
    editor/                         # BlockNote-parity Yjs rich block editor (shared by Notes & Notebooks)
      mod.rs                        # [contract] EditorState, BlockKind, BlockNode, Selection
      document_page.rs, editor.rs, blocks.rs, code_block.rs, frontmatter_block.rs,
      file_block.rs, image_block.rs, note_images.rs, note_links.rs, task_key_links.rs,
      reveal.rs, shortcuts.rs       # [viewer-editor-core]
      formatting_toolbar.rs, find_bar.rs, find_plugin.rs, image_lightbox.rs,
      guest_attachments.rs          # [viewer-editor-chrome]
    board/                          # [viewer-board] /boards/:id (read-first document board: sections, TOC, anchors, excerpts, ask, tour)
      mod.rs, board_reader.rs, sections.rs, toc.rs, side_pane.rs, ask.rs, tour.rs,
      reveal.rs, anchors.rs, blocks.rs, live.rs, units.rs
    knowledge/                      # [viewer-knowledge] /knowledge & /knowledge/*
      mod.rs, explorer.rs, tree.rs, document.rs, editor.rs, history.rs, backlinks.rs,
      new_doc_dialog.rs, search_box.rs, frontmatter.rs, status.rs
    notebooks/                      # [viewer-notebooks] /notebooks, /notebooks/:id, /notebooks/:id/asks/:askId
      mod.rs, notebooks_list.rs, notebook_page.rs, notes_column.rs, chat_column.rs,
      overviews_section.rs, ask_dialog.rs, ask_view.rs, note_pane.rs, notebook_guest.rs,
      header_actions.rs, store.rs
    sources/                        # [viewer-sources] /sources/:id & Notebook Sources column
      mod.rs, sources_column.rs, source_card.rs, source_page.rs, add_source_menu.rs, origin.rs
    terminals/                      # [viewer-terminals] /terminals, /terminals/:id, /terminal-history/:id
      mod.rs, terminals_list.rs, terminal_history_viewer.rs, node_terminal.rs,
      terminal_composer.rs, composer_model.rs, format.rs, store.rs
    meetings/                       # [viewer-meetings] /meetings, /meetings/new, /meetings/:id, /briefs
      mod.rs, meeting_list.rs, control_center.rs, review.rs, start_form.rs, brief_column.rs,
      detection_banner.rs, enroll_dialog.rs, event_switcher.rs, actions.rs, bar.rs,
      segment_menu.rs, project_chip.rs, brief_search.rs, brief_card.rs, brief_editor.rs, store.rs

  whiteboard/                       # Infinite canvas whiteboard (/whiteboards, /whiteboards/:id)
    mod.rs                          # [contract] WhiteboardState, OpenBoardState, re-exports model types
    model.rs, ops.rs, store.rs, binding.rs, geom.rs, fit.rs, lod.rs, undo.rs, wire.rs  # [whiteboard-model]
    canvas.rs, card_node.rs, frame_node.rs, link_edge.rs, overlays.rs, input.rs, lasso.rs  # [whiteboard-canvas]
    cards/
      mod.rs, bodies.rs, page_card.rs, task_card.rs, view_card.rs, web_card.rs, web_live.rs  # [whiteboard-cards]
    ink.rs, ink_layer.rs, ink_pack.rs, ink_stroke.rs, pencil_gestures.rs, send.rs, send_budget.rs  # [whiteboard-ink-send]
    whiteboard_view.rs, whiteboards_list.rs, cluster.rs, outline_view.rs, card_sheet.rs,
    composer.rs, tasks_picker.rs, view_picker.rs, add_to_whiteboard.rs, bubble.rs  # [whiteboard-chrome]

  deck/                             # Live Deck editor/runtime & Frontpage (/decks, /decks/:id, /frontpage)
    mod.rs                          # [contract] DeckState, DeckLiveEntry
    types.rs, store.rs, rpc.rs, bind.rs, format.rs, frontpage_rpc.rs, frontpage_ask.rs,
    frontpage_opml.rs, render_client.rs  # [deck-runtime]
    surface_section.rs, html_section.rs, html_bridge.rs, html_snapshot.rs, openui_section.rs,
    openui_library.rs, openui_provider.rs, deck_markdown.rs, card_body.rs, app_host.rs  # [deck-sections]
    deck_view.rs, decks_list.rs, bind_badge.rs, interval_picker.rs, pin_dialog.rs,
    frontpage_settings.rs           # [deck-view]
```

---

## L.5 Ownership Table (32 Disjoint Lanes — Zero Overlaps)

Every new or modified file in Surface 4 belongs to **exactly one** lane.

| # | Lane | Owned Files (`rune-ui/...`) | Files |
| ---: | --- | --- | ---: |
| — | `contract` (pre-edited) | `Cargo.toml`, `tools/gen_icons.py`, `src/{bg,theme,icons,main,app,scenes}.rs`, `src/library/mod.rs`, `src/library/sources/mod.rs`, `src/viewers/mod.rs`, `src/viewers/{secrets,editor}/mod.rs`, `src/whiteboard/mod.rs`, `src/deck/mod.rs`, plus 11 `Route::View(_)` arms in earlier surfaces | — |
| 1 | `doc-sync` | `src/doc_sync/{mod,provider,queue,awareness}.rs` | 4 |
| 2 | `library-core` | `src/library/{router,sources_registry,filter,items,origin,grouping}.rs` | 6 |
| 3 | `library-sources-a` | `src/library/sources/{helpers,artifacts,web_archives,knowledge,skills,notes,boards}.rs` | 7 |
| 4 | `library-sources-b` | `src/library/sources/{whiteboards,decks,terminals,terminal_history,notebooks,asks,meetings,briefs}.rs` | 8 |
| 5 | `library-ui` | `src/library/{unified_library,omnibox,scrollable_chip_row,web_archive_grid,overview,page}.rs` | 6 |
| 6 | `library-tools` | `src/library/{tools,tool_categories,builtins,add_mcp_dialog,always_ask_select,mcp_home}.rs` | 6 |
| 7 | `library-skills` | `src/library/skills.rs` | 1 |
| 8 | `sidebar-library-parity` | `src/sidebar/{library_popover,create_terminal,decks,whiteboards}.rs` | 4 |
| 9 | `secrets-vault-list` | `src/viewers/secrets/{vault_view,vault_list_pane,vault_filter,labels,types,sso}.rs` | 6 |
| 10 | `secrets-vault-detail` | `src/viewers/secrets/{vault_detail_pane,reveal,add_secret_modal,send_dialog,destination_picker}.rs` | 5 |
| 11 | `secrets-vault-conn` | `src/viewers/secrets/{add_connection,conn_settings,settings_tab,unlock_card,unlock_host,vault_settings,password_form,unseal}.rs` | 8 |
| 12 | `viewer-artifacts` | `src/viewers/artifacts/{mod,viewer,archive_view,session_label}.rs` | 4 |
| 13 | `viewer-webarchive` | `src/viewers/webarchive/{mod,viewer,types}.rs` | 3 |
| 14 | `viewer-notes` | `src/viewers/notes/{mod,notes_list,note_page,note_outline,note_chat,chat_picker,export_menu,move_note,server_chip,wide_layout,stats,groups,create}.rs` | 13 |
| 15 | `viewer-editor-core` | `src/viewers/editor/{document_page,editor,blocks,code_block,frontmatter_block,file_block,image_block,note_images,note_links,task_key_links,reveal,shortcuts}.rs` | 12 |
| 16 | `viewer-editor-chrome` | `src/viewers/editor/{formatting_toolbar,find_bar,find_plugin,image_lightbox,guest_attachments}.rs` | 5 |
| 17 | `viewer-board` | `src/viewers/board/{mod,board_reader,sections,toc,side_pane,ask,tour,reveal,anchors,blocks,live,units}.rs` | 12 |
| 18 | `viewer-knowledge` | `src/viewers/knowledge/{mod,explorer,tree,document,editor,history,backlinks,new_doc_dialog,search_box,frontmatter,status}.rs` | 11 |
| 19 | `viewer-notebooks` | `src/viewers/notebooks/{mod,notebooks_list,notebook_page,notes_column,chat_column,overviews_section,ask_dialog,ask_view,note_pane,notebook_guest,header_actions,store}.rs` | 12 |
| 20 | `viewer-sources` | `src/viewers/sources/{mod,sources_column,source_card,source_page,add_source_menu,origin}.rs` | 6 |
| 21 | `viewer-terminals` | `src/viewers/terminals/{mod,terminals_list,terminal_history_viewer,node_terminal,terminal_composer,composer_model,format,store}.rs` | 8 |
| 22 | `viewer-meetings` | `src/viewers/meetings/{mod,meeting_list,control_center,review,start_form,brief_column,detection_banner,enroll_dialog,event_switcher,actions,bar,segment_menu,project_chip,brief_search,brief_card,brief_editor,store}.rs` | 17 |
| 23 | `whiteboard-model` | `src/whiteboard/{model,ops,store,binding,geom,fit,lod,undo,wire}.rs` | 9 |
| 24 | `whiteboard-canvas` | `src/whiteboard/{canvas,card_node,frame_node,link_edge,overlays,input,lasso}.rs` | 7 |
| 25 | `whiteboard-cards` | `src/whiteboard/cards/{mod,bodies,page_card,task_card,view_card,web_card,web_live}.rs` | 7 |
| 26 | `whiteboard-ink-send` | `src/whiteboard/{ink,ink_layer,ink_pack,ink_stroke,pencil_gestures,send,send_budget}.rs` | 7 |
| 27 | `whiteboard-chrome` | `src/whiteboard/{whiteboard_view,whiteboards_list,cluster,outline_view,card_sheet,composer,tasks_picker,view_picker,add_to_whiteboard,bubble}.rs` | 10 |
| 28 | `deck-runtime` | `src/deck/{types,store,rpc,bind,format,frontpage_rpc,frontpage_ask,frontpage_opml,render_client}.rs` | 9 |
| 29 | `deck-sections` | `src/deck/{surface_section,html_section,html_bridge,html_snapshot,openui_section,openui_library,openui_provider,deck_markdown,card_body,app_host}.rs` | 10 |
| 30 | `deck-view` | `src/deck/{deck_view,decks_list,bind_badge,interval_picker,pin_dialog,frontpage_settings}.rs` | 6 |
| 31 | `library-panes-wiring` | `src/panes/tiles/registry.rs`, `src/panes/tiles/kinds/{view,note,whiteboard,skill,terminals,archive}.rs` | 7 |
| 32 | `library-scenes` | `src/library/scenes.rs` | 1 |

---

## L.6 Frozen Cross-Lane Seams

Lanes MUST NOT change public types or signatures in `contract`-owned files or in the seam definitions below.

### L.6.1 `src/doc_sync/mod.rs` (Yjs Document Engine)
```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionStatus { #[default] Idle, Connecting, Synced, Reconnecting, Offline }

#[derive(Clone, Debug)]
pub struct PeerPresence {
    pub client_id: u64,
    pub name: String,
    pub color: String,
    pub is_agent: bool,
    pub cursor_block: Option<String>,
    pub viewport: Option<[f64; 3]>,
}

pub struct DocSession {
    pub doc_id: String,
    pub kind: String,                    // "note" | "board" | "whiteboard"
    pub ydoc: yrs::Doc,
    pub revision: u64,                   // incremented on every local/remote Yjs txn
    pub status: ConnectionStatus,
    pub dirty: bool,
    pub pending_updates: Vec<Vec<u8>>,
    pub peers: Vec<PeerPresence>,
    pub ref_count: usize,
    pub last_error: Option<String>,
}

pub fn ensure_open(s: &mut State, doc_id: &str, kind: &str, tx: &mut Tx);
pub fn release(s: &mut State, doc_id: &str, tx: &mut Tx);
pub fn apply_local_update(s: &mut State, doc_id: &str, update: Vec<u8>, tx: &mut Tx);
pub fn send_awareness(s: &mut State, doc_id: &str, payload: serde_json::Value, tx: &mut Tx);
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx);
pub fn poll(s: &mut State, now_ms: f64, tx: &mut Tx) -> bool;
```

### L.6.2 `src/library/sources_registry.rs` & `src/library/router.rs`
```rust
/// 14 Library item types. Secrets are NEVER a variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LibraryItemType {
    Artifact, WebArchive, Knowledge, Skill, Note, Board, Whiteboard,
    Deck, Terminal, TerminalHistory, Notebook, Ask, Meeting, Brief,
}

#[derive(Clone, Debug)]
pub struct LibraryRow {
    pub id: String,
    pub kind: LibraryItemType,
    pub title: String,
    pub subtitle: Option<String>,
    pub project: Option<String>,
    pub updated_at_ms: i64,
    pub route_path: String,
    pub tile_kind: Option<crate::panes::TileKind>,
    pub tile_props: Option<serde_json::Value>,
    pub badge: Option<String>,
    pub sub_kind: Option<String>,
    pub search_blob: String,
    pub pinned: bool,
    pub deletable: bool,
    pub preview_url: Option<String>,
}

pub trait LibrarySource: Sync {
    fn kind(&self) -> LibraryItemType;
    fn token_name(&self) -> &'static str;
    fn label_plural(&self) -> &'static str;
    fn load(&self, s: &mut State);
    fn rows(&self, s: &State) -> Vec<LibraryRow>;
    fn is_loading(&self, s: &State) -> bool;
    fn error(&self, s: &State) -> Option<String>;
    fn open_row(&self, s: &mut State, row: &LibraryRow, host: ViewHost, split: bool, tx: &mut Tx);
    fn delete_row(&self, s: &mut State, row: &LibraryRow, tx: &mut Tx);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewHost {
    Route,
    Tile { tile_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryRoute {
    Library { query: Option<String>, tab: Option<String> },
    Artifacts, ArtifactDetail { id: String },
    WebArchiveDetail { id: String },
    Notes, NoteDetail { id: String, anchor: Option<String> },
    Boards, BoardDetail { id: String, section: Option<String>, anchor: Option<String> },
    Whiteboards, WhiteboardDetail { id: String },
    Decks, DeckDetail { id: String }, Frontpage,
    Knowledge { path: Option<String> },
    Notebooks, NotebookDetail { id: String }, NotebookAsk { notebook_id: String, ask_id: String },
    SourceDetail { id: String },
    Skills { name: Option<String> },
    Tools { tab: Option<String> },
    Terminals, TerminalLive { id: String, node: Option<String> }, TerminalHistory { id: String },
    Meetings, MeetingNew, MeetingDetail { id: String }, Briefs,
    Secrets { tab: Option<String> },
    Unknown(String),
}

pub fn parse_route(path: &str) -> LibraryRoute;
pub fn open_library_target(s: &mut State, path: &str, title: &str, host: ViewHost, split: bool, tx: &mut Tx);
```

### L.6.3 `src/library/mod.rs` & `src/viewers/mod.rs` Dispatch
- `library::view_route(s: &State, cx: &mut Cx<State>, path: &str, host: ViewHost) -> El`: master dispatcher used by BOTH `app.rs` (`Route::View(path)`) AND `panes/tiles/kinds/view.rs` (`ViewTile`).
- `library::navigate_tile(s: &mut State, tile_id: &str, path: String, title: String, tx: &mut Tx)` and `library::tile_go_back(s: &mut State, tile_id: &str, tx: &mut Tx)`: per-tile route stack in `s.library.view_tile_history`.
- `viewers::start`, `viewers::on_event`, `viewers::poll`, `viewers::on_key`: fans out to all 11 viewer submodules.

### L.6.4 `src/viewers/editor/mod.rs` (Block Editor Seam)
- Used by BOTH `viewer-notes` (`note_page.rs`) and `viewer-notebooks` (`note_pane.rs`):
  - `editor::editor::view(s: &State, cx: &mut Cx<State>, doc_id: &str, read_only: bool, host: ViewHost) -> El`
  - `editor::document_page::view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: ViewHost) -> El`
  - `editor::formatting_toolbar::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`
  - `editor::find_bar::view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`
  - `editor::image_lightbox::view(s: &State, cx: &mut Cx<State>) -> El`

### L.6.5 `src/whiteboard/mod.rs` (Whiteboard Cross-Lane Seam)
- `whiteboard-model` owns `model`, `ops`, `store`, `binding`, `geom`, `fit`, `lod`, `undo`, `wire`.
  - `OpenBoardState` holds `board: Board`, `viewport: Viewport`, `selection: BTreeSet<String>`, `editing_card: Option<String>`, `active_tool: InkTool`, `ink_colour: InkColour`, `ink_width: f64`, `undo: UndoHistory`, `outline_open: bool`, `card_sheet_id: Option<String>`, `sessions: Vec<WhiteboardSession>`, `yjs_revision: u64`.
- `whiteboard-canvas` exposes `canvas::view(s, cx, doc_id, host) -> El` and `input::on_key(s, key, tx) -> bool`.
- `whiteboard-cards` exposes `cards::view_card_body(s, cx, doc_id, card, lod) -> El`.
- `whiteboard-ink-send` exposes `ink_layer::view(s, cx, doc_id, viewport) -> El`, `send::open_send_bar(...)`, and `send::send_selection_to_session(...)`.
- `whiteboard-chrome` exposes `whiteboard_view::view(s, cx, doc_id, host) -> El`, `whiteboards_list::view(s, cx, host) -> El`, and `add_to_whiteboard::view_dialog(s, cx) -> El`.

### L.6.6 `src/deck/mod.rs` (Deck Cross-Lane Seam)
- `deck-runtime` exposes `store::{ensure_list_loaded, ensure_loaded, on_event, poll}`, `frontpage_rpc::ensure_loaded`, `render_client::{start, on_event, poll}`, and `rpc::*` helpers.
- `deck-sections` exposes `surface_section::view`, `html_section::view`, `openui_section::view`, `deck_markdown::view`, `card_body::view_section(s, cx, deck_id, section, host) -> El`.
- `deck-view` exposes `deck_view::view(s, cx, deck_id, host) -> El`, `deck_view::view_frontpage(s, cx, host) -> El`, `decks_list::view(s, cx, host) -> El`, and `deck_view::on_key(s, key, tx) -> bool`.

---

## L.7 Verified RPC Methods, Wire Types & Events

Every `crate::wire::methods::*` struct, `crate::wire::types::*` type, and `crate::wire::Event::*` variant below was verified verbatim against `rune-ui/src/wire/{methods.rs,event.rs,types/*.rs}`. **Zero RPCs are missing.** (Note: Frontpage settings, feeds, OPML, and Ask operate via `FrontpageGet` / `FrontpageSearch` + `DeckInteract` / client-side OPML XML.)

| Domain / Lanes | `crate::wire::methods::*` | Key `crate::wire::types::*` | `crate::wire::Event::*` |
| --- | --- | --- | --- |
| `doc-sync` | `DocOpen`, `DocUpdate`, `DocJoin`, `DocAwareness`, `DocSubscribe`, `DocUnsubscribe` | `DocOpen`, `DocEvent`, `Joined` | `DocumentChanged`, `DocumentSharing`, `RpcStream` |
| `library-sources-a/b` | `ListArtifacts`, `WebArchiveList`, `KnowledgeList`, `ListSkills`, `DocList`, `DeckList`, `TerminalsList`, `TerminalHistoryList`, `NotebookList`, `NotebookAskList`, `MeetingList`, `BriefList` | `Artifact`, `WebArchiveListResult`, `Concept`, `SkillMeta`, `DocSummary`, `DeckSummary`, `TerminalInfo`, `TerminalRecord`, `Notebook`, `NotebookAsk`, `MeetingSummary`, `Brief` | `DocumentChanged`, `DecksChanged`, `KnowledgeChanged`, `MeetingEvents`, `MeetingBriefs`, `DocumentSources`, `AgentNotebookAsk` |
| `library-tools` | `ListMcp`, `AddMcpServer`, `RemoveMcpServer`, `TestMcpServer`, `McpStart`, `McpStatus`, `McpLogin`, `McpLogout`, `SyncMcp`, `AddMcpRepo`, `SetMcpHome`, `SetMcpGate`, `SetMcpHidden`, `SetMcpCategory`, `ListBuiltins`, `SetBuiltinsDisabled`, `ListToolCategories`, `SetToolCategory`, `UpsertToolCategory`, `DeleteToolCategory`, `GetAlwaysAsk`, `SetAlwaysAsk` | `McpServer`, `McpToolInfo`, `McpTestResult`, `McpHomeAction`, `BuiltinTool`, `ToolCategoryInfo`, `AlwaysAskState` | `ToolsMcpProgress` |
| `library-skills` | `ListSkills`, `LoadSkill`, `AddSkill`, `RemoveSkill`, `AddSkillRepo`, `RemoveSkillRepo`, `SyncSkills` | `SkillMeta`, `SkillBody` | — |
| `secrets-vault-*` | `VaultStatus`, `VaultUnseal`, `VaultSeal`, `VaultAddPassword`, `VaultChangePassword`, `VaultUnlockDevices`, `VaultAddDevice`, `VaultRemoveMethod`, `VaultUnsealRequests`, `VaultAnswerUnseal`, `VaultSetAutoUnlock`, `ListSecrets`, `SetSecret`, `DeleteSecret`, `RestoreSecret`, `SecretShowReveal`, `SecretShowCard`, `ListSends`, `CreateSend`, `RevokeSend`, `CopySendLink`, `ListSecretConnections`, `AddSecretConnection`, `RemoveSecretConnection`, `ProbeSecretConnection`, `ListExternalSecrets`, `RevealExternalSecret`, `DeleteExternalSecret`, `RestoreExternalSecret`, `ImportExternalSecret`, `GetSecretUxSettings`, `SetSecretUxSetting`, `GetExternalSettings`, `SetExternalSetting` | `VaultStatus`, `SecretInfo`, `ConnInfo`, `SendRecord`, `UnlockDevice`, `UnsealRequestView`, `SecretShowReveal`, `SecretShowTotp`, `DestinationView`, `SecretUxSettings`, `ExternalSettings`, `ConnSettings` | `SecretsEvents` |
| `viewer-artifacts` | `ListArtifacts`, `GetArtifact`, `GetArtifactListing`, `ArtifactBytes`, `ArtifactSearchMatch`, `ExportArtifact`, `ArtifactsStorageStats` | `Artifact`, `ArtifactManifest`, `ArtifactBytes`, `ArtifactSearchHit`, `ArchiveListing`, `ExportResult` | `ArtifactShown` |
| `viewer-webarchive` | `WebArchiveList`, `WebArchiveGet`, `WebArchiveReadFormat`, `WebArchiveCapture`, `WebArchiveUpdate`, `WebArchiveDelete` | `WebArchiveDetail`, `WebArchiveFormatPayload`, `WebArchiveListResult`, `WebArchiveSnapshotRow` | — |
| `viewer-notes` & `viewer-board` | `DocList`, `DocCreate`, `DocDelete`, `DocRename`, `DocSetName`, `DocSetProject`, `DocMoveHome`, `DocExport`, `DocMarkdown`, `DocSnapshots`, `DocSnapshotMarkdown`, `DocRestore`, `DocStats`, `DocGetAttachment`, `DocUndoAgent` | `DocSummary`, `DocMeta`, `DocStats`, `SnapshotInfo`, `DocumentSharing` | `DocumentChanged`, `DocumentSharing`, `ArtifactNoteViewOpened` |
| `viewer-knowledge` | `KnowledgeList`, `KnowledgeGet`, `KnowledgePut`, `KnowledgeWrite`, `KnowledgeDelete`, `KnowledgeSearch`, `KnowledgeHistory`, `KnowledgeRevision`, `KnowledgeReadRevision`, `KnowledgeRestore`, `KnowledgeSync` | `Concept`, `Hit`, `Revision`, `History`, `KnowledgeSync` | `KnowledgeChanged` |
| `viewer-notebooks` | `NotebookList`, `NotebookCreate`, `NotebookGet`, `NotebookUpdate`, `NotebookDelete`, `NotebookDeletePreview`, `NotebookItemAdd`, `NotebookItemRemove`, `NotebookItemsList`, `NotebookAsk`, `NotebookAskList`, `NotebookChats`, `NotebookOverviews`, `NotebookOverviewRun`, `NotebookContextEstimate`, `NotebookContextSet`, `NotebookContextSetAll`, `NotebookContextClear`, `NbSearch` | `Notebook`, `NotebookDetail`, `NotebookItem`, `NotebookAsk` | `DocumentChanged`, `DocumentSources`, `AgentNotebookAsk` |
| `viewer-sources` | `SourceList`, `SourceGet`, `SourceAdd`, `SourceRefresh` | `RpcComposeSource`, `SharedSource`, `SourceAddArgs`, `SourceOrigin`, `SourceStatus` | `DocumentSources` |
| `viewer-terminals` | `TerminalsList`, `ListTerminals`, `EngineTerminal`, `CloudTerminal`, `SandboxTerminal`, `EngineShell`, `ShellsList`, `ShellInput`, `ShellResize`, `ShellClose`, `SubscribeShell`, `UnsubscribeShell`, `PtyInput`, `PtyResize`, `PtyScreen`, `SubscribePty`, `UnsubscribePty`, `TerminalSend`, `TerminalScreen`, `TerminalCancel`, `TerminalHistoryList`, `TerminalHistoryGet`, `TerminalHistoryRead`, `TerminalHistoryCommands`, `TerminalHistoryEvents`, `TerminalHistoryPin`, `TerminalHistoryDelete` | `TerminalInfo`, `TerminalRecord`, `TerminalCommand`, `TerminalEvent`, `TerminalReadPage`, `TerminalHistoryEventsResp` | `ArtifactPtyViewOpened`, `RpcStream` |
| `viewer-meetings` | `MeetingList`, `MeetingGet`, `MeetingStart`, `MeetingStop`, `MeetingPause`, `MeetingResume`, `MeetingDelete`, `MeetingStatus`, `MeetingTranscript`, `MeetingSpeakers`, `MeetingSuggestSpeakers`, `MeetingSpeakerEnroll`, `MeetingSpeakerDelete`, `MeetingSetSpeakers`, `MeetingSetProject`, `MeetingSetEvent`, `MeetingDetection`, `MeetingDetectionDismiss`, `MeetingDetectionSetEvent`, `MeetingBriefs`, `MeetingSummary`, `MeetingSummarize`, `MeetingEdit`, `BriefList`, `BriefGet`, `BriefPut`, `BriefDelete`, `BriefSearch`, `BriefTags` | `MeetingSummary`, `MeetingManifest`, `MeetingTranscript`, `MeetingStatus`, `SpeakerLabel`, `Segment`, `Brief`, `Detection` | `MeetingEvents`, `MeetingBriefs`, `MeetingCalendar` |
| `whiteboard-*` | `DocList`, `WhiteboardCreate`, `DocDelete`, `DocRename`, `DocOpen`, `DocUpdate`, `DocSubscribe`, `DocUnsubscribe`, `WbBlobPut`, `WbBlobGet`, `WhiteboardSessions`, `WhiteboardSendContext`, `WhiteboardUndoTurn`, `WhiteboardTurn`, `WhiteboardBind`, `WhiteboardUnbind`, `SessionWhiteboards` | `DocSummary`, `WhiteboardSession`, `WbBlob`, `WbBlobData`, `WbUndoResult`, `WbTurnInfo`, `WhiteboardCreated` | `DocumentChanged`, `ArtifactWhiteboardViewOpened`, `RpcStream` |
| `deck-*` | `DeckList`, `DeckCreate`, `DeckGet`, `DeckMoveHome`, `DeckSectionAdd`, `DeckSectionPatch`, `DeckSectionMove`, `DeckSectionArchive`, `DeckSectionDelete`, `DeckSectionHistory`, `DeckArchivedPurge`, `DeckFocus`, `DeckInteract`, `DeckRuntimeControl`, `DeckScheduleSet`, `DeckSubscribe`, `DeckUnsubscribe`, `DeckScriptRead`, `DeckScriptCheck`, `DeckScriptPropose`, `DeckScriptApprove`, `DeckScriptReject`, `DeckPinSet`, `DeckTrustSet`, `DeckSnapshots`, `DeckSnapshotGet`, `AnswerDeckRender`, `FrontpageGet`, `FrontpageSearch` | `DeckSummary`, `DeckDetail`, `DeckSection`, `DeckRuntimeStatus`, `DecksRuntimeState`, `DeckPin`, `DeckRenderRequested`, `DeckRenderAnswer`, `FrontpageGetResult`, `FrontpageSearchResult`, `FpStoryItem`, `FpFeedInfo`, `ScriptCheckResult`, `InteractResponse` | `DecksChanged`, `DecksRenderRequested`, `DecksRenderResolved`, `RpcStream` |

---

## L.8 Per-Component Visual & Behavioral Parity Notes

1. **UnifiedLibrary & Page (`/library`)**:
   - Outer container: max-width `1080px` centered (`px-6 py-5`, `gap-4`), background `t.bg`, title `Library` (`text-[18px] font-semibold text-fg`), right header cluster: `+ New` split button/popover (New note, New board, New whiteboard, New deck, New notebook, New terminal, Start meeting) + Grid/List view toggle (when Web Archives is active) + Refresh button.
   - **LibraryOmnibox**: full-width `h-10` rounded-lg (`8px`) input container (`bg-surface`, `border border-border`, focus ring `accent/40`), search icon `14px` left, removable filter chips (`h-6 px-2 rounded-md text-[11px] font-medium bg-elev border border-border` with `×` close button), free-text `TextInput` flex-1, clear-all `×` button right. Typing `type:`, `project:`, `updated:`, `sub:` or pressing `/` opens a floating suggestion dropdown (`max-h-72 overflow-y-auto`, keyboard `↑`/`↓`/`Enter`/`Tab`/`Backspace` to pop last chip/`Escape`).
   - **ScrollableChipRow**: 14 multi-select type filter chips (`All` + 14 `LibraryItemType`s — NEVER Secrets). Each chip `h-7 px-2.5 rounded-full text-[12px]`, inactive `bg-surface text-muted border-border`, active `bg-accent/15 text-accent border-accent/40`, with live numeric count pill (`text-[11px] tabular-nums opacity-75`). Left/right 24px gradient fade + scroll chevrons when overflowing.
   - **Filter & Sort Row**: `h-8`, left: Project dropdown pill (`All projects` + workspace projects), Updated dropdown (`Any time`, `Today`, `Past 7 days`, `Past 30 days`), Grouping toggle (`Date` / `Project` / `None`); right: result count + Sort select (`Newest`, `Oldest`, `Title A–Z`, `Type`).
   - **Unified Dense Row**: `h-[44px]` virtualized row (`px-3 rounded-lg hover:bg-surface-hover`), `hover_group` wraps row: left `16px` kind icon (kind-tinted), title (`text-[13px] font-medium text-fg truncate`), subtitle/project/sub-kind pill (`text-[11px] text-muted truncate`), right relative timestamp (`text-[11px] text-muted tabular-nums`, updates on 60 s `WakeKey::LIBRARY_AGO`), and hover-revealed actions (`group_opacity`): Open in split pane (`panel_right`), Popout window (`external_link`), More menu (`ellipsis`: Open, Open in split, Open in new window, Copy link, Delete with confirm). Click opens in current route/pane; `⌘+Click` or middle-click opens in split pane; `↑`/`↓`/`Enter` keyboard list nav.
   - **Empty / Loading / Error states**: Skeleton shimmer rows during initial load; "No matching items" with `Clear filters` button when filtered empty; per-source inline error pill when one source fails without blocking the other 13 sources.
2. **Sidebar `LibraryPopover` Parity (`sidebar-library-parity`)**:
   - Popover width `260px` (`p-1.5 rounded-xl bg-elev border border-border shadow-lg`).
   - Top quick-create row: `New note`, `New board`, `New whiteboard`, `New deck`, `New terminal` (each creates/opens immediately in active pane or split on `⌘+Click`).
   - Navigation entries: `All Library` (`/library`), `Notes`, `Boards`, `Whiteboards`, `Decks`, `Notebooks`, `Knowledge`, `Artifacts`, `Terminals`, `Meetings`, `Tools & MCP`, `Skills`, divider, **`Secrets Vault`** (`lock` icon, navigates to `/secrets` — clearly separated below divider).
   - **Recent** section (up to 6 most recently updated items across library sources): draggable onto Trellis panes via `crate::panes::start_sidebar_drag`, click opens in pane, right hover actions for split/popout.
3. **Secrets Vault (`/secrets`, `/vault`, `/vault/environments`)**:
   - When locked/uninitialized/unsealing: centered `UnlockHost` (`max-w-[420px]` card, `UnlockCard` with password form, Touch ID / device unlock trigger, pending `UnsealRequestView` approvals polling via `WakeKey::VAULT_UNSEAL_POLL`).
   - When unlocked: top tab bar (`Secrets` | `External` | `Sends` | `Settings`) + `+ Add secret` primary button + `Lock vault` button.
   - 2-pane split: left `300px` `VaultListPane` (search box, kind/destination filter chips, virtualized list rows with kind icon, title, subtitle/path, external provider badge); right flex-1 `VaultDetailPane` (field table with masked bullets `••••••••`, eye reveal button with timed auto-remask `WakeKey::SECRETS_REVEAL` 30 s, copy-to-clipboard button, TOTP 6-digit code with 30 s ring/bar countdown, version history collapsible, Send link button, Edit & Delete actions).
4. **Notes Editor & Board Reader (`/notes/:id`, `/boards/:id`)**:
   - **NotePage**: sticky header (`h-11 px-4 border-b border-border`): `OriginBack` chip if `?from=`, editable title (`text-[15px] font-semibold`), sync status dot (`Synced`/`Saving`/`Offline`), `ServerChip` (agent presence avatars), wide/narrow width toggle (`680px` vs `1040px`), Outline toggle (`220px` right rail), Chat toggle (`320px` right panel for linked session chat + `ChatPicker`), Export menu (Markdown / HTML / PDF / Copy), Move/Delete/Snapshots menu.
   - **Block Editor**: Yjs-backed block list (`paragraph`, `heading` 1–3, `bulletListItem`, `numberedListItem`, `checkListItem`, `quote`, `codeBlock` via `rune_kit::CodeEditor`, `frontmatter`, `image` with lightbox, `file` attachment, `table`, `divider`). Slash command menu (`/`) on empty block or line start, floating `FormattingToolbar` (bold, italic, underline, strikethrough, code, link, heading, highlight), `⌘F` `FindBar` (match count, case-sensitive, whole-word, replace, replace-all, debounced via `WakeKey::EDITOR_FIND_DEBOUNCE`), `[[note]]` wiki-links, `TASK-123` links, drag handle (`grip_vertical`) for block reorder via `rune_kit::sortable`.
   - **BoardReader (`/boards/:id`)**: Read-first editorial view of Yjs board document: left collapsible `TOC` (`220px`), centered prose/section cards with `SectionAnchor` pills & highlight reveal, right `SidePane` (Excerpts, Ask-about-board thread, Guided `Tour` step bar with Prev/Next/Exit, Live agent updates pulse).
5. **Artifacts & Web Archives (`/artifacts/:id`, `/archives/:id`)**:
   - **ArtifactViewer**: delegates content rendering directly to existing `crate::session::{artifact_card, mermaid_card, typst_card, model3d_card, media_image, media_player}` and `rune_kit::{Markdown, syntax, Table, diff}`; adds version picker, archive zip tree browser (`archive_view.rs`), source session jump (`session_label.rs`), Export & Delete.
   - **WebArchiveViewer**: header with URL, capture date, snapshot selector dropdown, format tabs (`Reader` via `rune_kit::Markdown`, `Rendered HTML` via `crate::web::WebSurface`, `Screenshot` via `rune_kit::media_viewer`, `Links` / `Metadata` / `Raw`), search within capture, tag editor, open original URL.
6. **Knowledge (`/knowledge`), Notebooks (`/notebooks/:id`), Sources (`/sources/:id`)**:
   - **Knowledge**: 2-pane explorer: left `260px` directory `rune_kit::Tree` + `SearchBox` (`WakeKey::KNOWLEDGE_SEARCH`) + `+ New` dialog + Sync button; right document viewer (`frontmatter` badges, `rune_kit::Markdown` body, `Edit` toggle -> `rune_kit::CodeEditor` with save/cancel, `History` slide-over with revision diff + restore, `Backlinks` footer).
   - **Notebooks**: 3-column desktop workspace (`SourcesColumn` `280px` | center `NotePane` or `NotesColumn` + `OverviewsSection` | right `ChatColumn` `360px` with `AskDialog` / `AskView` & context budget meter).
   - **Sources**: standalone `/sources/:id` viewer + `SourcesColumn` cards (status dot, refresh, origin badge, `AddSourceMenu` for URL/File/Note/Paste/WebArchive).
7. **Terminals (`/terminals`, `/terminals/:id`, `/terminal-history/:id`) & Meetings (`/meetings`, `/meetings/:id`, `/briefs`)**:
   - **Terminals**: live PTY renders existing `crate::term::TerminalView` (`ghostty-term`) + bottom `TerminalComposer` (command input + send-to-PTY); `TerminalHistoryViewer` renders `rune_kit::ansi_log` transcript + `Commands` timeline tab + `Events` tab + search filter.
   - **Meetings**: `DetectionBanner` (live audio app detected -> Start recording), `StartForm` (title, project chip, calendar `EventSwitcher`), live `ControlCenter` (audio meters, `WakeKey::MEETING_TICK` timer, Pause/Stop/Bookmark, live transcript stream, `BriefColumn` live notes), post-meeting `Review` (speaker `EnrollDialog`, segment action menu, transcript search, brief editor) & `/briefs` searchable brief library.
8. **Whiteboard Canvas (`/whiteboards/:id`)**:
   - Infinite canvas (`rune_kit::zoom_pan` + `rune::Canvas`) with dot grid background, LOD switching (`lod.rs`: Full `>= 0.55`, Compact `0.25..0.55`, Schematic `< 0.25`), `FrameNode` coloured containers (`wb_blue`, `wb_green`, `wb_amber`, `wb_red`, `wb_violet`), `CardNode` with 8-handle resize & 4 port connectors (`N`/`E`/`S`/`W`), Bezier `LinkEdge` with arrowheads & labels, sticky note cards (`wb_sticky_bg`/`border`/`fg`) + `PageCard` (inline markdown/note preview) + `TaskCard` + `ViewCard` (embedded viewer preview) + `WebCard` (snapshot or live `crate::web` toggle).
   - **Tools & Interactions**: bottom floating toolbar (`Select`, `Hand/Pan`, `Pen`, `Highlighter`, `Eraser`, `Lasso`, `Add Card`, `Add Frame`, `Add Link`, `Undo`/`Redo`, `Fit to view`, zoom %, `Outline` toggle). Ink strokes captured on `Canvas` at pointer cadence via `Tx::live_only()`, Douglas-Peucker simplified + packed (`ink_pack.rs`), committed to Yjs `ink` map on idle (`WakeKey::WHITEBOARD_INK_IDLE`).
   - **Send-to-Chat**: `Composer` floating bar (`send.rs`, `send_budget.rs`) lets user select cards/frames/ink region, shows token/image budget bar, attaches rendered canvas crop + card excerpts, and dispatches via `WbSendToSession` to an existing or new session.
9. **Decks & Frontpage (`/decks/:id`, `/frontpage`)**:
   - **DeckView**: top header (title, `BindBadge` data freshness/trust status, `IntervalPicker`, manual Refresh, `PinDialog`, Script editor/run drawer, Archive drawer, `+ Section`), responsive multi-column section grid (`card_body.rs`) dispatching by `SectionKind`:
     - `Surface` -> `crate::session::surface::registry`
     - `OpenUI` -> `crate::session::surface::openui` + `openui_library`
     - `Markdown` -> `rune_kit::Markdown`
     - `Html` -> `crate::web::WebSurface` with `html_bridge.rs` (`postMessage` RPC bridge for `DeckInteract`) and `html_snapshot.rs` (`DeckRenderRequested` -> `DeckRenderAnswer` headless snapshot responder with `WakeKey::DECK_SNAP_TIMEOUT`).
   - **Frontpage (`/frontpage`)**: daily briefing/news edition header, story feed cards with citations/sources, search bar (`FrontpageSearch`), Ask Frontpage (`frontpage_ask.rs`), `FrontpageSettings` modal (feeds, schedule, OPML import/export via `frontpage_opml.rs`).

---

## L.9 Rune Layout & Performance Traps (Surface 4 Specific)

1. **`El::pin` vs `flex_1` order**: Always apply `.flex_1().min_w_0().min_h_0()` BEFORE child scroll containers or `El::virtual_rows` inside split panes (`VaultView`, `KnowledgeExplorer`, `NotebookPage`, `DeckView`, `WhiteboardView`), otherwise Taffy expands the flex child to intrinsic content size and clips off-screen.
2. **`.items_start()` on horizontal rows with wrapping text**: Any row with a fixed icon + multi-line subtitle (e.g., `MeetingReview` segments, `BriefCard`, `SourceCard`, `ArtifactArchiveView`) MUST set `.items_start()` so icons align to line 1 rather than vertical center.
3. **Hover-revealed row buttons**: NEVER store `hovered_row: Option<String>` in state to show split/popout/menu buttons. Wrap each row in `.hover_group("lib-row")` and put `.group_opacity("lib-row", 0.0, 1.0)` on the trailing action cluster.
4. **Block Editor focus & cursor**: Use Rune's single active `TextInput` / `TextArea` per focused block (not 500 live `TextArea` widgets at once). Render unfocused blocks as lightweight styled `Text` / `Markdown` elements and swap the single focused block into an editable `TextArea` on click/keyboard nav (`↑`/`↓` at boundary moves focus to prev/next block).
5. **Whiteboard drag / pan / ink FPS**: Store live pointer drag deltas (`pan_delta`, `drag_offset`, `live_stroke_points`, `lasso_rect`) in `LiveValue` / transient canvas overlay updated with `Tx::live_only()`. Commit the final transform/stroke to `yrs::Doc` ONLY on pointer-up or `WakeKey::WHITEBOARD_INK_IDLE`.
6. **WKWebView (`crate::web`) lifecycle in Deck HTML sections, Web Archive HTML, and Whiteboard WebCard**: Key each native web surface by stable `(host_id, section_id_or_card_id)` and release it when the pane/route unmounts or switches tabs; never recreate a `WebSurface` on unrelated state mutations.
7. **Yjs revision memoization**: Key derived view models (`Board`, parsed `BlockNode` vec, outline headings) on `doc_session.revision: u64` so `view()` never walks `yrs::XmlFragment` or `yrs::Map` on every frame.
8. **Zero duplicate widget keys**: Every list row, chip, card, frame, link, section, and tree node MUST carry a deterministic unique `.key(...)` (e.g., `format!("lib-row:{}:{}", row.kind as u8, row.id)`).

---

## L.10 Headless Scenes (30 Scenes — Light & Dark)

Registered in `src/scenes.rs`, implemented by lane `library-scenes` in `src/library/scenes.rs`:
1. `library-home` / `library-home-dark` (UnifiedLibrary dense list + omnibox + type chips with live counts + project/updated/sort row)
2. `library-omnibox` (Omnibox open with removable `type:` / `project:` / `updated:` chips and suggestion dropdown)
3. `library-archive-grid` (WebArchiveGrid thumbnail card view)
4. `library-tools` / `library-tools-dark` (MCP servers + Builtins + Categories + AlwaysAsk)
5. `library-skills` / `library-skills-dark` (Skills explorer + Markdown detail)
6. `viewer-secrets` / `viewer-secrets-dark` (Secrets Vault 2-pane split + masked fields + TOTP + UnlockCard fixture)
7. `viewer-artifact` / `viewer-artifact-dark` (Artifact viewer + archive tree + version selector)
8. `viewer-webarchive` / `viewer-webarchive-dark` (Web Archive reader + snapshot picker + format tabs)
9. `viewer-note` / `viewer-note-dark` (Block editor + outline + formatting toolbar + find bar)
10. `viewer-board` / `viewer-board-dark` (Board reader + TOC + prose sections + anchors + tour bar + side pane)
11. `viewer-knowledge` / `viewer-knowledge-dark` (Knowledge explorer + directory tree + frontmatter + markdown + backlinks)
12. `viewer-notebook` / `viewer-notebook-dark` (Notebook 3-column Sources | Note | Chat workspace)
13. `viewer-terminals` / `viewer-terminals-dark` (Terminals list + ANSI history viewer)
14. `viewer-meetings` / `viewer-meetings-dark` (Meeting control center / review + transcript + briefs)
15. `viewer-whiteboard` / `viewer-whiteboard-dark` (Whiteboard canvas with frames, sticky/page/task/web cards, Bezier links, ink strokes, toolbar, send bar)
16. `viewer-deck` / `viewer-deck-dark` (Live Deck view with Surface, Markdown, OpenUI, and HTML sections + BindBadge + header)

*(All 30 scenes populate deterministic fixture state without a live engine and must pass `tools/overflow.py` with 0 overflows.)*
