# 233 — Workspaces: scoped lenses over projects

Status: contract · 2026-12-03 · owner decisions locked · not built. Extends `223-projects.md` (first-class project records) and pairs with `232-environments.md` (§21–22 joint contract; built on separate branches, merged as one release after owner testing).

> Verification note: paths and line numbers marked `(unverified)` are carried from the 2026-12-03 explorer gap report (`workspace-lens-must-haves.md`) and were not re-read in this pass; all unmarked paths/lines were verified directly against `feat/workspace-lenses`.

---

## 0. Summary

A **workspace** is a saved lens over the user's projects: a name, optional icon/colour, ordering key, lifecycle (`active` | `archived`), a per-device layout/route/last-project state, and a **set of project labels**. Selecting a workspace scopes every list, picker, search, command palette, and new-item default down to those projects. A workspace owns no content—sessions, tasks, notes, boards, whiteboards, decks, notebooks, and meetings continue to carry at most one `project` label (design 223), and a project may belong to multiple workspaces simultaneously. Today's workspace store (`crates/desktop/ui/src/lib/panes.ts:103-335`) is localStorage-only layout state with no project scope; this design upgrades it into a mesh-replicated lens while fixing the underlying unfiled-creation, search-truncation, cross-lens-navigation, and unenforced-archive gaps that would otherwise make lens scoping leak or hide work.

**Split with Environments (design 232 §21):** *a Workspace decides what's in front of you; an Environment decides what agents can touch.* Main (`⌘1`, synthesized) ⇄ Machine (synthesized): both mean "everything" and are always present.

---

> **Naming (owner, 2026-12-03, main `8cbe52741`):** the code, RPCs, tables and this design say *workspace*; everything the user sees says **Space / Spaces** — the sidebar row, the ⌘` switcher, the iPad/phone chip, archive/restore dialogs, the peek bar ("Outside this space · Switch to <name>", "← Back to <name>"), badges ("also in <space>"), search's scope toggle (`<space>` / Everywhere), empty states and toasts. "Main" stays "Main".

## 1. Goals & Non-Goals

### Goals
- **One-keystroke context switching (`⌘1` Main, `⌘2–9` lenses):** switching from Client A to Client B scopes sidebar, rail, Library, Tasks, search, command palette, attach picker, and new-item defaults in one step.
- **Multi-project lenses with overlap:** a workspace holds a flat set of zero or more project labels; projects may appear in several workspaces (badged `"also in …"`).
- **Zero Unfiled black hole:** every interactive and agent creation path inside a lens or project carries a project label so newly created items do not vanish into Main.
- **Safe cross-lens navigation:** opening an item outside the active lens never overwrites the current lens's saved Trellis layout.
- **Engine-enforced project archiving:** archiving a project actually stops writes and background work across all actors (desktop, agents, tasks, schedules, decks, shares, cells, TUI), while still allowing unarchive and moving items out.
- **Cohesive Environments pairing (232):** workspaces and projects can attach default (`on` / `available`) environments resolved by one shared `new_item_defaults` function.

### Non-Goals
- **Not a permission or security wall:** Workspaces carry zero enforcement. Access confinement, credential overlays, and OS sandboxing belong exclusively to Environments (`232-environments.md`).
- **No `workspace_id` on content:** Content keeps its single `project` label (design 223). Moving a project in or out of a workspace is a membership edit on `workspace_projects`, never a content rewrite.
- **Never scope global surfaces:** Inbox/Attention, Routines (as a global registry), Knowledge, Agents, Costs, and Settings stay harness-wide. (Inbox is badged and filterable; Routines show a derived "Touches this workspace" section.)
- **No sub-projects / hierarchy in v1:** Projects have no parent today (`crates/agent/migrations/0079_projects_entity.sql:6-9`); a lens is a flat set of normalized project labels.
- **No TUI lenses in v1:** The TUI remains unscoped. This is safe because archive enforcement and environment activation live in the engine, not the desktop UI.
- **Project rename stays out of scope** (same as `docs/design/223-projects.md:27`).
- **Per-channel default `project:` for Slack/Telegram/Signal/A2A** is not a v1 blocker; messages from external channels land Unfiled (visible in Main + Inbox), with optional per-channel `project:` config noted as a follow-up.

---

## 2. Data Model, Storage & Wire Contract

### 2.1 Entities

| Entity | Scope | Persisted where | Notes |
|---|---|---|---|
| **Main** (`id = "main"`) | Built-in lens: all active projects + Unfiled | Synthesized in memory/UI; **never a SQL row** | Always slot `⌘1`; cannot be archived, deleted, or reordered off slot 1. Groups lists by project plus an **Unfiled** group. |
| **Workspace** | Mesh-wide | Replicated SQLite table `workspaces` | Name, lifecycle (`active` \| `archived`), fractional `sort_key`, optional mineral `color` & Lucide `icon` (same allow-lists as `crates/agent/src/project.rs:33-86`), soft delete via `deleted_ms`. |
| **Workspace ↔ Project** | Mesh-wide | Replicated SQLite table `workspace_projects` | One row per `(workspace_id, project)` pair (`present` 1/0) so concurrent Mac and iPad edits merge per membership instead of clobbering a JSON array. |
| **Workspace ↔ Environment** | Mesh-wide | Replicated SQLite table `workspace_environments` | Owned by 233 per `232-environments.md` §21.2 & §22; read by `environments::workspace_environments(workspace_id)`. Carries `mode` (`on` \| `available`). |
| **Per-device lens state** | Local to one device + engine | `localStorage` keyed by `(engineId, workspaceId)` | Trellis `LayoutDocument`, remembered lens-local full-screen `route`, and `lastProject` (most recently used project in this lens on this device). Never replicated. |
| **Unfiled** (`project IS NULL`) | Content without a project label | Existing content tables | Never shown inside a scoped lens; shown under **Unfiled** in Main (and globally in Inbox/Everywhere search). |

### 2.2 Replicated Tables (Migration `0085_workspaces.sql`)

The stage-1 record replica (`crates/replica/src/engine.rs:758-771`) enforces strict schema rules: **single-column primary key only** (composite PKs are rejected at `engine.rs:762`), an `hlc TEXT` column (`engine.rs:763-770`), **no `NOT NULL`, `UNIQUE`, `CHECK`, or `FOREIGN KEY` constraints**, and **soft deletion only** (so a late column update from another machine never resurrects a deleted row). All three tables mirror `crates/agent/migrations/0074_prompt_suffixes.sql:8-21` and attach in `Store::replicate_records()` (`crates/agent/src/store.rs:1235-1240`) with **no `SESSIONS_WIRE_SCHEMA` bump**.

Migration numbering (joint contract with 232):
- `0083_session_environments.sql` — owned by 232 (`sessions.environments`)
- `0084_project_environments.sql` — owned by 232 (`project_environments`)
- **`0085_workspaces.sql` — owned by 233** (all further 233 migrations take `0086+`).

| Table | Column | Type | Semantics |
|---|---|---|---|
| `workspaces` | `id` | `TEXT PRIMARY KEY` | Client/server-generated ULID/UUID; `"main"` is reserved and rejected on write. |
| | `name` | `TEXT` | Display name (trimmed, 1–128 UTF-8 bytes, no control chars; validated in RPC). |
| | `status` | `TEXT` | `'active'` \| `'archived'`; readers treat `NULL` as `'active'`. |
| | `sort_key` | `TEXT` | Fractional-index ASCII key for `⌘2–9` ordering across devices (ties broken by `created_ms`, `id`). |
| | `color` | `TEXT` | Allow-listed mineral colour key (`project::COLORS`, `crates/agent/src/project.rs:64-86`) or `NULL`. |
| | `icon` | `TEXT` | Allow-listed Lucide icon key (`project::ICONS`, `crates/agent/src/project.rs:33-58`) or `NULL`. |
| | `created_ms` | `INTEGER` | Creation timestamp (unix ms). |
| | `deleted_ms` | `INTEGER` | Soft-delete tombstone (unix ms); set once, never cleared. Rows with `deleted_ms IS NOT NULL` are dead forever. |
| | `hlc` | `TEXT` | Replica HLC column. |
| `workspace_projects` | `id` | `TEXT PRIMARY KEY` | Synthetic key `"<workspace_id>\u{1f}<project>"` (ASCII Unit Separator `0x1F`, disallowed in project names by `normalize_project`'s `char::is_control` check at `crates/agent/src/project.rs:17`). |
| | `workspace_id` | `TEXT` | Workspace `id`. |
| | `project` | `TEXT` | Normalized project label (`project::normalize_project`). |
| | `present` | `INTEGER` | `1` = member, `0` = removed (soft toggle; never `DELETE`). Readers treat `NULL` as `0`. |
| | `hlc` | `TEXT` | Replica HLC column. |
| `workspace_environments` | `id` | `TEXT PRIMARY KEY` | Synthetic key `"<workspace_id>\u{1f}<env>"`. |
| | `workspace_id` | `TEXT` | Workspace `id`. |
| | `env` | `TEXT` | Environment name (`^[a-z0-9][a-z0-9-]{0,47}$`, `232-environments.md` §13.1). |
| | `mode` | `TEXT` | `'on'` \| `'available'`. Nullable; readers treat `NULL` as `'on'`; RPC validates `on \| available` (`232-environments.md` §22). |
| | `present` | `INTEGER` | `1` = attached, `0` = detached (never `DELETE`). Readers treat `NULL` as `0`. |
| | `hlc` | `TEXT` | Replica HLC column. |

```sql
-- crates/agent/migrations/0085_workspaces.sql
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    name TEXT,
    status TEXT,
    sort_key TEXT,
    color TEXT,
    icon TEXT,
    created_ms INTEGER,
    deleted_ms INTEGER,
    hlc TEXT
);

CREATE TABLE workspace_projects (
    id TEXT PRIMARY KEY,
    workspace_id TEXT,
    project TEXT,
    present INTEGER,
    hlc TEXT
);

CREATE TABLE workspace_environments (
    id TEXT PRIMARY KEY,
    workspace_id TEXT,
    env TEXT,
    mode TEXT,
    present INTEGER,
    hlc TEXT
);

CREATE INDEX idx_workspace_projects_ws ON workspace_projects (workspace_id);
CREATE INDEX idx_workspace_projects_proj ON workspace_projects (project);
CREATE INDEX idx_workspace_environments_ws ON workspace_environments (workspace_id);
```

### 2.3 Wire & RPC Contract (`WorkspacesApi`, `crates/agent/src/workspaces.rs`)

Mirrors `ProjectsApi` (`crates/agent/src/projects.rs:659-695`) and the joint Environments contract (`232-environments.md` §21.2 & §22). Audience: `owner`.

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceEnvEntry {
    pub env: String,
    /// "on" | "available" (NULL in DB reads as "on").
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Workspace {
    pub id: String,
    pub name: String,
    /// "active" | "archived".
    pub status: String,
    pub sort_key: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub created_ms: Option<i64>,
    /// Normalized project labels with present = 1, sorted.
    pub projects: Vec<String>,
    /// Attached environment defaults with present = 1.
    pub environments: Vec<WorkspaceEnvEntry>,
}

/// Returned by `workspace_archive_preview` so the archive dialog can offer sole-project & sole-env archival.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WorkspaceArchiveImpact {
    /// Active projects that belong ONLY to this active workspace.
    pub sole_projects: Vec<String>,
    /// Approved environments attached ONLY to this active workspace (and no active project outside `sole_projects`).
    pub sole_environments: Vec<String>,
}
```

| RPC Method | Request | Response | Notes |
|---|---|---|---|
| `workspaces_list` | `{ include_archived?: bool }` | `Workspace[]` | Live rows (`deleted_ms IS NULL`), ordered by `(sort_key, created_ms, id)`. Does NOT include Main (synthesized by client). |
| `workspace_create` | `{ id?: string, name: string, projects?: string[], color?: string, icon?: string, sort_key?: string }` | `Workspace` | Rejects `id == "main"` or blank name; normalizes every project label; allocates end `sort_key` if omitted. |
| `workspace_update` | `{ id: string, name?: string, status?: "active"\|"archived", sort_key?: string, color?: string, icon?: string }` | `Workspace` | `""` clears `color`/`icon`. Rejects `"main"` or soft-deleted ids. |
| `workspace_delete` | `{ id: string }` | `{ deleted: bool }` | Sets `deleted_ms = now_ms` (and clears `workspace_projects`/`workspace_environments` `present = 0` for hygiene). Rejects `"main"`. Nothing on content detaches. |
| `workspace_set_project` | `{ workspace: string, project: string, present: bool }` | `Workspace` | Normalizes `project`; writes `workspace_projects` row. Rejects `"main"` or deleted workspace. |
| `workspace_archive_preview` | `{ id: string }` | `WorkspaceArchiveImpact` | Computes sole active projects and sole environments for the archive confirmation dialog. |
| `get_workspace_environments` | `{ workspace: string }` | `{ environments: WorkspaceEnvEntry[] }` | Exact contract name from `232-environments.md` §21.2 & §22. |
| `set_workspace_environments` | `{ workspace: string, env: string, on: bool, mode?: "on"\|"available" }` | `{ environments: WorkspaceEnvEntry[] }` | Exact contract name from `232` §21.2 & §22. `mode` defaults to `"on"`. **Human-press rule (219 §2.4) required when `on: true`** (same as `set_project_environments` and `set_session_environments`). Turning off (`on: false`) is never gated. |
| `new_item_defaults` | `{ workspace?: string, project?: string, last_project?: string }` | `NewItemDefaults` | Exposes §4's single resolver to UI and tools. |

- **Wire event:** `WorkspacesChanged {}` on topic `"agent.workspaces"` with `always_wanted: true`, published on local mutations and by a replica watcher watching `workspaces`, `workspace_projects`, and `workspace_environments` (exact pattern of `ProjectsChanged` + `watch()` in `crates/agent/src/projects.rs:118-151`).
- **Cross-crate reader for 232:** `crates/agent` exposes a read helper (or registers a lookup) so `environments::workspace_environments(workspace_id)` reads `workspace_environments` (returning empty when the table/row is absent, per `232-environments.md` §21.1).

---

## 3. Visibility Rules per Surface

In every table below, let $P(W)$ be the set of **active** projects in lens $W$ (excluding projects with `status == "archived"` unless the user explicitly opens "Show archived"). A project belonging to multiple active workspaces shows an `"also in …"` badge in the workspace switcher/settings and project header.

| Surface | Main (`⌘1`, scope = all) | Active Lens $W$ | Archived Project $p$ | Archived Workspace $W_a$ |
|---|---|---|---|---|
| **Sidebar sessions (Active / Pinned / Linger)** (`SessionList.tsx:221-370` (unverified)) | All non-system sessions grouped by project + **Unfiled** | Only sessions with `project ∈ P(W)` + **"N running elsewhere"** pill if any active turn/job/PTY runs outside $P(W)$ | Hidden by default; accessible via Projects › Archived (read-only) | Hidden in switcher under **Archived** group; cannot be navigated via `⌘2–9` |
| **Collapsed Rail** (`Rail.tsx:568` (unverified)) | All active/pinned sessions | Scoped to `P(W)` + running-elsewhere dot/pill | Hidden | Hidden from rail popover main list (under Archived disclosure) |
| **Trellis Panes** | Main's per-device layout | $W$'s per-device layout | Open pane turns read-only with "Project archived · Unarchive / Move out" banner | If active when archived remotely: banner (§9) |
| **Search & Command Palette** (`SearchPanel.tsx`, `rpc-compose/src/search.rs:192-301`) | All active projects + Unfiled + Global; hits badged with project | Scoped to `P(W)` (Unfiled excluded) + Global knowledge; visible **Everywhere** toggle expands to all projects + Unfiled | Excluded from lens & default Main search; included only when **Everywhere** + "Include archived" toggled | Not a search scope |
| **`@` / `+` Attach Picker** (`AttachPicker.tsx:109` (unverified)) | All active projects + Unfiled | Scoped to `P(W)` by default, with visible **Everywhere** toggle | Excluded | N/A |
| **Library: Notes, Boards, Whiteboards, Decks, Notebooks, Meetings, Artifacts** | All active items grouped/badged by project + Unfiled | Filtered to `project ∈ P(W)`; **tab counts match the filtered lists** | Hidden by default (viewable read-only under Archived) | N/A |
| **Multi-project containers (Notebooks & Whiteboards)** | All members shown | Container visible if container's `project ∈ P(W)`. **Always show all members inside the container**; out-of-lens members carry a project badge (owner ruling 2026-12-03) | Container read-only; members remain readable | N/A |
| **Sources (PDF / URL / etc.)** | All sources | Visible if **any** notebook containing the source has `project ∈ P(W)` (shared sources stay visible even if another containing notebook is in an archived or out-of-lens project) | Hidden only if *every* containing notebook is archived or out-of-lens | N/A |
| **Meeting notes** (`docs.project` is `NULL`) | Project resolved via owning `meeting.project` (else Unfiled) | Visible iff owning `meeting.project ∈ P(W)`; badges & archive checks look through to the meeting | Read-only iff owning meeting's project is archived | N/A |
| **Tasks (`/tasks`)** (`crates/tasks/src/types.rs:533-546`) | All active tasks across projects + Unfiled | Filtered via project **set** `projects: P(W)` (`include_unfiled: false`). Cross-project parents/blockers render as **muted links** (never vanish). Global `boardMemory.ts:23` (unverified) redirect removed; board memory keyed by lens | Read-only; hidden from active board; skipped by wake dispatch & ranking | N/A |
| **Inbox & Attention** | **Harness-wide** (never scoped, always delivered) | **Harness-wide** (never scoped, always delivered); each card badged with its project & workspace(s), with a quick filter chip for active lens / workspace | Delivered if already pending; action buttons respect archive guard | Badge shows archived state if no active lens holds it |
| **Routines** | **Global** (all routines) | **Global** list + derived **"Touches this workspace"** section matching routines that (a) set `project: p ∈ P(W)`, (b) infer `p ∈ P(W)` via `cwd`, or (c) bind to a session in `P(W)` | Offered for pause when project archives (§6); fires targeting archived project skip cleanly | No routines auto-paused on workspace archive |
| **Knowledge, Agents, Costs, Settings** | **Global** (never scoped) | **Global** (never scoped) | N/A | N/A |

**Moving a running chat out of the active lens:** `set_session_project` has no busy guard; if the user reassigns a running session's project to one outside $P(W)$, the session leaves the active lens's sidebar and a toast appears: `"Moved to <Project> · Switch"` (routing through `openAcrossLenses`, §5).

---

## 4. New-Item Defaults & Closing the Unfiled Black Hole

Unfiled content does not appear in scoped lenses. Therefore **every creation path that silently drops `project` breaks lens scoping** — and once project-level environment defaults exist (`232-environments.md` §21.5), dropping `project` is also a **security bug** because the session would silently fall back to `Machine`.

### 4.1 Single Resolver (`new_item_defaults`)

Owned by 233 (`crates/agent/src/workspaces.rs`), shared by desktop UI, server-side `CreateSession`, and tools:

```rust
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NewItemDefaults {
    /// Resolved project label (`None` in Main or an empty lens with no explicit pick).
    pub project: Option<String>,
    /// Environments switched ON by default for a new session (`mode = "on"`).
    pub environments: Vec<String>,
    /// Environments pinned at top of the `+` sheet as one-tap chips (`mode = "available"`).
    pub available: Vec<String>,
}

/// Precedence:
/// - Project: explicit `project` > per-device `last_project` (if in active lens & active)
///            > first active project in `lens` > None.
/// - Environments (232 §21.1 & §22): explicit session toggle (applied by caller)
///            > project default ∪ workspace default (on ∪ on, available ∪ available, on beats available)
///            > Machine (empty `environments`).
/// Archived projects and archived environments are skipped during default resolution.
pub async fn new_item_defaults(
    lens: Option<&WorkspaceId>,
    project: Option<&str>,
    last_project: Option<&str>,
) -> anyhow::Result<NewItemDefaults>;
```

- **Project picker beside New session:** In a multi-project lens, New session defaults to the lens's per-device `last_project` (falling back to the first active project in `lens.projects`). A compact project picker beside New session changes the project for the draft and updates `last_project` for `(engineId, workspaceId)`.
- **Environment lookups from 232:** `new_item_defaults` calls `environments::project_environments(project)` and `environments::workspace_environments(workspace_id)` (defined in `232-environments.md` §21.1 & §22).
- **Multi-environment union rule (`232` §22):** when both a project and a workspace define environment memberships, `on_set = proj.on ∪ ws.on`, `avail_set = (proj.available ∪ ws.available) \ on_set`. Explicit per-session toggle always wins.
- **Surfaces without a lens** (Slack/Telegram/Signal, A2A, routines, TUI/CLI, command mode, Main): call `new_item_defaults(None, project, None)` — resolves via project only.
- **Subagents (local & remote):** inherit the parent session's active environment set and project (may only narrow environments; never re-resolve from lens/project defaults, `232` §21.1).
- **Agent context line (`232` §21.4):** derived from the **session**, never the UI's active lens:
  `project: <p> · environments: <a, b> (fence open|standard|strict, rules …)` plus provenance `created in lens <name>` when known. Injected into the per-turn frame (`crates/agent/src/frame.rs` (unverified)) by 232 lane H; 233 stores/passes the optional `created_in_lens` provenance metadata at session creation and ensures `frame.rs` exposes `session.project` even when no environments are active.
- **Interim security fallback (`232` §21.5):** until every creation path below lands, any unfixed path spawned from an existing session inherits the creating session's environments.

### 4.2 Complete Matrix of Creation Paths to Fix

| # | Creation path | Current code location | Required fix |
|---|---|---|---|
| 1 | Note chat | `NoteChat.tsx:138` (unverified) | Inherit host note's `project` (fallback to lens's `last_project` if note is Unfiled). |
| 2 | Notebook threads, overviews, insights, ask | `NotebookContext.ts:76-99`, `agent/src/overviews.rs:737`, `notebook_context.rs:1339`, `ask.rs:806`, `supervisor.rs:15408` (all unverified) | Inherit host notebook's `project`; enforce server-side in `CreateSession` when `notebook` is set (`supervisor.rs:15408` (unverified)). |
| 3 | Whiteboard chat | `WhiteboardView.tsx:517` (unverified) | Inherit whiteboard's `project` (fallback to lens's `last_project`). |
| 4 | Terminal composer, routine draft, autoresearch setup, `/autoresearch` | `TerminalComposer.tsx:181`, `routines/draft.ts:161`, `autoresearch/setup.ts:158`, `slash.ts:663` (all unverified) | Default to `new_item_defaults(activeLens, None, lastProject).project`. |
| 5 | Agent tools: `doc_create`, `notebook_create`, `wb_create`, `deck_create` | `crates/document/src/tools.rs:1095-1100`, `crates/document/src/nb_tools.rs:142`, `wb/tools.rs:136` (unverified), `crates/decks/src/tools.rs:170-180` | When `project` arg is omitted, default to the calling session's project — copying the exact `session_project(&cx)` pattern in `task_create` (`crates/tasks/src/tools.rs:268-271`). Never consult the UI lens. |
| 6 | Whiteboards & Decks RPC/Summary missing `project` | `crates/document/src/rpc_whiteboards.rs:17-18`, `crates/decks/src/rpc.rs:212-217`, `DeckSummary` in `crates/decks/src/owner.rs:2499-2505` | Add optional `project: Option<String>` to `whiteboard_create`, `deck_create`, `DeckCreateArgs`, and `DeckSummary` (backed by existing `docs.project`). |
| 7 | Plain routines (no `agent:`) ignore `project:` | `crates/schedule/src/lib.rs:1582-1595` (uses `project` only when `agent` is `Some`), `crates/schedule/src/lib.rs:2327-2344` (`new_session` drops `project`) | Pass `spec.project` into `agent::NewSession` / `SetSessionProject` when plain routines spawn a session. |
| 8 | Remote subagents (`agent: "@node"`) | `acp/src/meta.rs` (unverified) | `acp::SessionMeta` gains `project: Option<String>` and `environments: Vec<String>` — **owned by 232 lane H** (`232` §21.2); 233 verifies remote subagent propagation. |
| 9 | Library popover, empty-workspace "New", UI notebook create | `LibraryPopover.tsx:779`, `Panes.tsx:530`, `useNotebooks.ts:18` (hardcoded `null`) (all unverified) | Pass `new_item_defaults` project instead of `null`. |
| 10 | Draft settings store | `NewChatPane.tsx:540-565`, `drafts.ts:288` (both unverified) | Key draft state by `workspaceId`; clear `opening` state on workspace switch so a draft from Lens A cannot leak into Lens B. |
| 11 | Picking "None" or creating a new project inside a lens | `ProjectPicker.tsx:81`, `TaskModal.tsx:190` (both unverified) | Creating a new project while inside a lens shows a **checked-by-default** toggle `"Add to <Workspace>"` (calls `workspace_set_project`). Choosing `"None"` inside a lens shows an inline warning: `"Files to Main (won't show in <Workspace>)"`. |
| 12 | Forking an archived session | `store.fork()` (`232` §21.2 owns preserving env set) | Never copy an **archived** project label onto the fork (which would yield an immediately uneditable session); re-target the fork's project to the active lens's default project (or `None` in Main) and surface a subtle note. |
| 13 | Channels (Slack/Telegram/Signal), A2A inboxes, TUI `/new`, CLI `t -p` | Various | Acceptable to land Unfiled in v1 (visible in Main + Inbox). Optional per-channel `project:` config is a cheap follow-up. |

---

## 5. Cross-Lens Opens (`openAcrossLenses`)

Today every cross-lens open calls `usePanes.getState().show(session)` (`crates/desktop/ui/src/lib/panes.ts:768-786`, `useRoutedPane` at `panes.ts:1408-1422`), which **replaces the focused pane in the active lens** and persists that corruption into the active lens's saved layout. Meanwhile agent-opened tiles either mutate whichever lens happens to be mounted (`applyLayoutOp`, `panes.ts:1571`), force-navigate (`BrowserShowLive`), or silently drop (`tile-arrival.ts:13`, `web-arrival.ts:32`).

### 5.1 Decided Rule (owner ruling 2026-12-03)

**Invariant:** Opening a target outside the active lens **never rewrites the current lens's saved Trellis layout**.

```mermaid
flowchart TD
  open["openAcrossLenses(target)"] --> inLens{"Active lens is Main OR\ntarget.project ∈ activeLens?"}
  inLens -- "Yes" --> normal["Open normally in active lens"]
  inLens -- "No" --> count{"How many active lenses\nhold target.project?"}
  count -- "Exactly 1 (lens L)" --> sw["Switch to lens L\nOpen target in L\nToast: '← Back to <prev>'"]
  count -- "0 (Unfiled / archived / unassigned)\nor ≥ 2 lenses" --> peek["Open as Peek (transient overlay/view;\nactive lens layout untouched)\nBanner: 'Outside this workspace · Switch'"]
```

- When opening as a **Peek**, the banner offers one-click **Switch** (to Main if 0 active lenses hold the target, or a small lens picker listing the matching active lenses + Main if ≥ 2 lenses hold it). Closing the peek returns directly to the untouched active lens.
- **Undo toast** (`"← Back to <previous>"`): one click switches back to the previous workspace and restores its exact prior route/pane focus.

### 5.2 Every Caller Replaced by `openAcrossLenses(target)`

| Caller | Current location | Change |
|---|---|---|
| Chat route `/c/$session` | `routes/c.$session.tsx:38` (unverified), `useRoutedPane` (`crates/desktop/ui/src/lib/panes.ts:1408-1422`) | Resolve target session's project before calling `usePanes.show()`; if out-of-lens, route via `openAcrossLenses`. |
| Inbox / Attention pointers | `attention/model.ts:505` (unverified) | Call `openAcrossLenses` instead of raw `navigate` / `show`. |
| Search & Command Palette hits | `SearchPanel.tsx:483` (unverified) | Call `openAcrossLenses` (critical when **Everywhere** toggle is on). |
| Inline citations | `lib/citations.ts:11-72` (unverified) | Call `openAcrossLenses`. |
| Push notification taps | `lib/push.ts:259` (unverified) | Call `openAcrossLenses`. |
| OS deep links (`theuth://…`) | `crates/desktop/src/lib.rs:838-855` → frontend `"navigate"` listener | Route deep links through `parseTheuthHref` + `openAcrossLenses`. |
| `parseTheuthHref` | `lib/citations.ts` / deep-link parser (unverified) | Extend to parse **whiteboards**, **decks**, and **notebooks** in addition to chats, notes, meetings, and attention. |
| Agent layout ops (`show_view`, `pane_manage`) | `applyLayoutOp` (`crates/desktop/ui/src/lib/panes.ts:1571-1600`) | Check whether `session` (the calling agent's session) is in the currently mounted lens. If **yes**, apply to the active lens as today. If **no**, apply to the owning lens's stored layout (if exactly one active lens holds `session`'s project) or return `{ kind: 'done', note: 'queued for background lens' }` — never mutate an unrelated mounted lens. |
| `BrowserShowLive` | `App.tsx:637` (unverified) | Never force-navigate an unrelated active lens; attach to the owning session's lens and toast `"Agent opened live browser in <Lens> · Switch"`. |
| `show_note`, `show_pty`, `show_file`, `show_web` tile arrivals | `tile-arrival.ts:13`, `web-arrival.ts:32` (both unverified) | Instead of silently dropping arrivals when the owning chat is not in `leaves`, enqueue a per-`(engineId, workspaceId)` pending-tile arrival for the session's lens (flushed when that lens mounts) and show an unread indicator on that lens in the switcher. |

---

## 6. Lifecycle: Archive, Restore & Delete

### 6.1 Workspaces
- **Archive workspace:**
  1. UI calls `workspace_archive_preview { id }` to discover `sole_projects` and `sole_environments`.
  2. Confirmation dialog offers (both checkboxes **on by default** for `sole_projects`, explicit opt-in or checked per impact for `sole_environments`):
     - `"Archive N projects used only by <Workspace>"` (calls `project_update { status: "archived" }` for each checked project).
     - `"Archive M environments used only by <Workspace>"` (per `232` §21.3, archives sole envs; live sessions on those envs pause fail-closed).
  3. Sets `workspaces.status = 'archived'`. The workspace itself pauses nothing.
  4. Moves to the **Archived** section of the switcher, dropped from `⌘2–9` and chip swipe.
- **Restore workspace:** `workspace_update { id, status: "active" }`. Restores the lens; does not silently unarchive projects or environments (offers a follow-up link if all its projects are currently archived).
- **Delete workspace:** `workspace_delete { id }` sets `deleted_ms = now_ms`. Removes the lens only; **zero content or project labels are detached**. Main cannot be archived or deleted (`deleteWorkspace` at `crates/desktop/ui/src/lib/panes.ts:945` must explicitly reject `id === DEFAULT_WORKSPACE_ID` in addition to the server guard).

### 6.2 Projects — Engine-Side Archive Enforcement

Today `projects.status = 'archived'` (`crates/agent/migrations/0079_projects_entity.sql:7`) is purely cosmetic. Every actor keeps writing to archived projects, and pickers resurrect them.

**Cross-crate hook (no reverse dependencies):** `crates/document`, `crates/tasks`, `crates/decks`, `crates/cells`, and `crates/meeting` cannot depend on `crates/agent`. Follow the exact `register_label_source` pattern in `crates/agent/src/projects.rs:327-335` (or place a tiny lock-free hook in `crates/runtime` / `crates/tools` alongside `232`'s `spawn_wrap`):

```rust
pub trait ProjectArchiveCheck: Send + Sync {
    /// True iff `project` has a row in `projects` with `status == "archived"`.
    fn is_archived(&self, project: &str) -> bool;
}

pub fn register_project_archive_check(check: Arc<dyn ProjectArchiveCheck>);
pub fn is_project_archived(project: &str) -> bool;
```

`crates/agent` maintains an in-memory `HashSet<String>` of archived project names (populated at startup from `projects`, updated synchronously on `project_update`/`project_delete` and from the `projects` replica watcher in `crates/agent/src/projects.rs:133-151`) so `is_project_archived` is O(1), synchronous, and zero-I/O on hot paths.

**Enforcement rule:**
- Every write targeting an archived project fails with structured error code `project_archived` (`"project <name> is archived — unarchive it or move this item to an active project"`).
- **Two always-allowed escapes:**
  1. Unarchiving the project (`project_update { name, status: "active" }`).
  2. **Moving an item out** of an archived project (`set_session_project`, `doc` set project, `task_update(project)`, `notebook_update(project)`, `meeting_set_project`) to an active project or `None`.
- **Every actor gated:**
  - **Sessions:** `SendInput`, `Steer`, `Regenerate` (`supervisor.rs:4457` (unverified)) and `CreateSession` with an archived `project`.
  - **Tasks:** task creation/mutation in archived project; wake dispatch (`crates/tasks/src/ledger.rs:2683-2705`) skips wakes whose task belongs to an archived project; task ranking (`tasks/src/rank.rs` (unverified)) and roster capacity (`roster/config.rs:108` (unverified)) exclude archived projects; schedule-filed tasks targeting an archived project skip with a `message_user` notice.
  - **Documents / Notes / Boards / Whiteboards / Notebooks:** block edits (`doc_insert`/`doc_replace`/`doc_delete`), share guest writes (`document/src/share.rs:328` (unverified)), and cell execution (`cells/src/note.rs:150` (unverified)). For **meeting notes** (`docs.project` is `NULL`), the archive check resolves the owning meeting's `project` through the meeting binding.
  - **Decks:** script runs and section edits (`crates/decks/src/owner.rs:1176` (unverified)) skip/refuse when the deck's `docs.project` is archived.
  - **Meetings:** starting a new meeting cannot auto-file into an archived project (skip archived projects in memory/lens lookup; fall through to transcript inference or Unfiled).
- **Routine pause offer on project archive:** when the user archives project $p$, query routines that touch $p$ via all three links:
  1. Explicit `project: p` in schedule frontmatter.
  2. `agent:` routines with no `project:` whose `cwd` resolves to $p$ via `project_of_cwd` (`crates/tasks/src/lib.rs:1551-1563`).
  3. Routines bound to an existing session whose `project == p`.
  Offer to pause them in the archive confirmation dialog (plus offer to archive sole `project_environments` per `232` §21.3).
- **Picker hygiene (stop resurrecting archived projects):** `ProjectPicker.tsx:16`, `tasks/queries.ts:103`, and companion `Store.swift:410` (all unverified) must stop unioning raw labels from `list_sessions` as active projects. Source the project list from `projects_list` (which already includes implicit labels, `crates/agent/src/projects.rs:357-380`) and filter out `status === 'archived'` in creation pickers.

### 6.3 Project Delete & Label Hygiene
- **Clear workspace memberships:** `delete_project` (`crates/agent/src/projects.rs:384-404`) sets `workspace_projects.present = 0` for all rows with `project = name`, publishes `WorkspacesChanged`, and adds `emptied_workspaces: Vec<String>` to `ProjectDeleted` (`projects.rs:85-96`) so the UI can warn if a workspace now has zero projects.
- **Stop implicit label revival:**
  - `project_delete` purges rows referencing `name` from `cal_project_memory` (`crates/meeting/src/calendar/prebrief.rs:40`).
  - `project_of_cwd` (`crates/tasks/src/lib.rs:1551-1563`) ignores sessions whose project is archived (and deleted projects already had session labels detached).
  - If schedule files still carry `project: <name>`, `project_delete` reports those routine names in the response so the UI can warn / offer to clear or pause them.
- **Normalization gaps:** apply `project::normalize_project` (`crates/agent/src/project.rs:13-28`) in:
  - `crates/tasks/src/ledger.rs:892` (task create/update)
  - `crates/agent/src/rpc_notebooks.rs:228` and `crates/document/src/nb_tools.rs:142` (notebook create/update)
  - `crates/document/src/tools.rs:1095-1100` (`doc_create`)
  so whitespace variants like `" Alpha "` can never spawn ghost projects.

---

## 7. Meetings & Pseudo-Projects

### 7.1 Zero-Friction Meeting Filing Chain

Owner requirement: starting a meeting (especially from the macOS companion island) must **never** require picking a project up front.

When a meeting starts, its initial `project` is resolved in strict precedence (skipping any archived project at steps 2–4):

1. **Explicit pick** — user explicitly chose a project on start.
2. **Calendar event `uid:` memory** — `cal_project_memory` (`crates/meeting/src/calendar/prebrief.rs:59-75`).
3. **Normalized `title:` memory** — `norm_title` key in `cal_project_memory` (`prebrief.rs:44-56`).
4. **Active lens's last-used project (NEW)** — if started while a non-Main lens is active on the desktop/companion, use `new_item_defaults(activeLens, None, lastProject).project`.
5. **Post-meeting transcript inference (NEW, owner ruling 2026-12-03):** if `manifest.project` is still `None` when the meeting ends and transcription completes, run a lightweight classification step against the active project list (name + description + recent meeting titles) and **file automatically** when a confident match is found:
   - Writes `manifest.project` and updates the meeting's session project (`SetSessionProject`).
   - Marks `manifest.project_inferred = true` so the meeting card/header renders a `"Filed to <X> · Change"` chip (one-tap Undo to Unfiled, or pick another project).
   - **Every user correction** (either changing an inferred project or manually filing/refiling a meeting) writes `uid:` and `title:` memory via `remember()` (`prebrief.rs:213`), so future recurrences of that series resolve immediately at step 2 or 3.

### 7.2 Removing Pseudo-Projects (owner ruling 2026-12-03)

Today two hardcoded strings pollute project lists and pickers:
1. **`"meetings"` pseudo-project:**
   - Remove the `.or_else(|| Some("meetings".into()))` fallback in **both** `crates/meeting/src/calendar/prebrief.rs:225` and `crates/meeting/src/lib.rs:2581`. Unfiled meetings set their session project to `None` (true Unfiled; visible in Main under Unfiled and in Meetings library).
   - One-time startup/migration cleanup: for existing sessions with `project = 'meetings'` linked to a meeting whose `manifest.project` is `None` (and no explicit user-created `"meetings"` project row with description/metadata), clear `sessions.project = NULL`.
2. **`"plugins"` pseudo-project:**
   - In `crates/plugins/src/broker.rs:46-54`, remove `project: Some("plugins".into())` and mark brokered headless plugin sessions as **system sessions** (`kind = SessionKind::System` or dedicated system flag, `project: None`).
   - System sessions are hidden from all workspace lenses, Main's session sidebar, search by default, `projects_list` implicit label collection (`SessionLabels::labels` in `crates/agent/src/projects.rs:479-487`), and project pickers. They remain inspectable via plugin logs/diagnostics.

---

## 8. Search

Today `rpc-compose/src/search.rs:192-301` fans out to every search owner and each owner truncates at `limit` (default 10) **before returning**. Filtering hits client-side by lens produces empty or sparse pages whenever the top 10 global hits belong to other projects.

### 8.1 Server-Side Scope Filter (Applied Before Limit)

Extend the search request (`crates/search/src/lib.rs`, `crates/rpc-compose/src/search.rs:192-197`, RPC `search`, and agent tool `search`) with:

```rust
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SearchScope {
    /// When `Some(list)`, restrict project-bearing categories to items whose project is in `list`.
    /// When `None`, search across all projects (Everywhere / Main).
    pub projects: Option<Vec<String>>,
    /// Include items with `project IS NULL`. Defaults to `true` when `projects` is `None`,
    /// `false` when `projects` is `Some(...)`.
    pub include_unfiled: Option<bool>,
    /// Include items belonging to archived projects (default `false`).
    pub include_archived: Option<bool>,
}
```

- **Push down into every project-bearing owner** (`SearchSessionPage`, `SearchArtifacts`, `SearchNotes`, `SearchMeetings`, `SearchSources`, `SearchNotebooks`, `SearchWhiteboards`, `SearchDecks`): apply `SearchScope` *before* ranking truncation (`limit`).
- **Global categories (`Knowledge`, `KnowledgeHistory`):** unaffected by `projects` (knowledge is global, §1/§3); always returned in their own group clearly badged Global.
- **`project: Option<String>` on every project-bearing hit:** every hit DTO carries its resolved `project` so Main and Everywhere results display project badges cleanly.

### 8.2 Specific Search Bugs Fixed Alongside Scoping
1. **Note hits missing project:** `DocSummary::from(&DocMeta)` (`crates/document/src/meta.rs:504-517`) hardcodes `project: None`. Populate `project` from `DocMeta` / `docs.project` so note search hits and document listings carry their real project.
2. **Meetings 500-row pre-filter cap:** `crates/meeting/src/search.rs:17` (`MAX_MEETINGS: u32 = 500`) caps meetings *before* matching. Push the `projects` + `include_unfiled` SQL filter into the meeting query *before* applying `MAX_MEETINGS` so lenses with older meetings still match them.
3. **Whiteboards & Decks absent from search:** add `SearchCategory::Whiteboards` and `SearchCategory::Decks` to `SearchCategory::ALL` (`crates/search/src/lib.rs:90-99`) and wire them into `rpc-compose/src/search.rs:205-301`.
4. **Lens-keyed client caches:** key `lib/search.ts:120-290` caches, TanStack Query keys, and "Recent" lists (`SearchPanel.tsx:769` (unverified)) by `(activeWorkspaceId, everywhere)` so switching lenses never flashes stale hits from the previous lens.
5. **Attach picker (`@` / `+`):** pass active lens's `SearchScope` to `AttachPicker.tsx:109` (unverified) with an inline **Everywhere** toggle.
6. **Agent `search` tool scoping (owner ruling 2026-12-03):** when an agent calls `search`, default `scope` to the **calling session's project** (`projects: session.project.map(|p| vec![p])`), never the UI's active lens. Add an explicit `everywhere: bool` parameter (default `false`) for cross-project lookup.

---

## 9. Client: Shortcuts, Storage, Migration & Resilience

### 9.1 Shortcuts & Device Parity
- **`⌘1` = Main, `⌘2–9` = active lenses** (`Ctrl+1..9` on non-Apple). **`⌘0` remains Actual Size zoom** (`ZOOM_RESET_ACCEL = "CmdOrCtrl+0"` in `crates/desktop/src/lib.rs:757`, `desktopZoomActionFromKey` in `crates/desktop/ui/src/lib/hotkeys.ts:84,106`).
- **Skip archived lenses:** `⌘2–9` (`switchWorkspaceByIndex`, `panes.ts:914-918`) and horizontal chip swipe (`stepWorkspace`, `crates/desktop/ui/src/components/status/WorkspaceChip.tsx:113-126`) iterate only over `[Main, ...activeWorkspaces]` in `sort_key` order—archived lenses are never stepped into.
- **iPad hardware keyboard chords:** `crates/desktop/ui/src/lib/hotkeys.ts:62-72` currently disables `⌘1–9` and `⌘\`` whenever `touch()` (`pointer: coarse`) is true, blocking iPads with Magic Keyboard / external keyboards. Remove the `!touch()` gate around physical modifier chords (`metaKey` / `ctrlKey`); software keyboards do not emit `⌘` chords.
- **Phone workspace switcher:** `StatusBar` returns `null` on mobile (`crates/desktop/ui/src/components/status/StatusBar.tsx:26-27`), and `Workspaces.tsx:79` uses `showOnHover` for the switcher chevron, leaving phones with no way to switch lenses. Add a compact tappable workspace pill in `PhoneStatusLine` and make the mobile sidebar Workspace row open the switcher directly (or provide an always-visible chevron on touch).

### 9.2 Per-Device Storage & Fixing `prepareStored`
Today `crates/desktop/ui/src/lib/panes.ts:103, 278-291` stores every workspace in one global `theuth.workspaces` localStorage key not scoped by engine. Switching engines runs `prepareStored` (`panes.ts:1345-1368`), which strips views whose `params.engine !== o.engine` and calls `saveActiveWorkspaceLayout` (`panes.ts:1329`), **permanently wiping the other engine's layout**. There is also no cross-tab `storage` listener.

**Fix:**
- Split local storage from replicated metadata:
  - Workspace metadata (`id`, `name`, `status`, `sort_key`, `color`, `icon`, `projects`, `environments`) lives in the engine's SQLite replica (`workspaces_list` + `WorkspacesChanged`).
  - Per-device layout state lives in `localStorage` under `theuth.workspaceLayouts.v2`, keyed by `engineId → workspaceId → { layout: LayoutDocument | null, route?: string, lastProject?: string }`, plus `activeWorkspaceByEngine[engineId]`.
- **One-time migration per engine:** on first connect to `engineId` after upgrade, migrate any existing `theuth.workspaces` layouts into `theuth.workspaceLayouts.v2[engineId]` (preserving Main's layout and any custom layouts). If `theuth.workspaces` had non-Main local workspaces and the engine has zero `workspaces` rows, upload them once via `workspace_create` (with empty project sets so the user can assign projects) and mark `migratedEngines[engineId] = true`.
- **Engine switch never wipes layouts:** `prepareStored` operates strictly on `theuth.workspaceLayouts.v2[o.engine][activeWorkspaceId]`.
- **Cross-tab coherence:** listen to `window.addEventListener('storage', ...)` for `theuth.workspaceLayouts.v2` so two desktop/browser tabs do not silently overwrite each other's saved layouts or `lastProject`.
- **Never save harness-wide routes as a lens's route:** extend `IGNORED_WORKSPACE_ROUTE_PREFIXES` in `parseWorkspaceHref` (`crates/desktop/ui/src/lib/panes.ts:191-214`, fed by `ActiveWorkspaceRouteSync` at `crates/desktop/ui/src/components/sidebar/WorkspaceSwitcher.tsx:37-45`) with `/attention`, `/costs`, `/settings`, `/knowledge`, `/agents`, and `/routines` so switching lenses never drags you back into Settings or Costs.
- **Prune deleted sessions across all lenses:** when a session is deleted (`App.tsx:659` (unverified)), prune its leaf and dependent frames from **every** `workspaceId` under `theuth.workspaceLayouts.v2[engineId]`, not only the currently mounted lens.

### 9.3 Pop-Outs, Empty Lenses & Remote Mutations
- **Pop-out windows (`panes.ts:100`):** pass `?workspace=<activeWorkspaceId>` when spawning pop-outs (`lib/popout.ts` (unverified)). Pop-outs continue to set `PERSIST = false` (never mutating the main window's layout), while inheriting the lens for new-item defaults and search scope.
- **Empty-lens state:** a newly created lens with `projects.length === 0` renders an inline project picker card ("Choose projects for <Workspace>" + "Create new project") instead of a blank sidebar and empty workspace canvas.
- **Remote delete or archive of the active lens:**
  - **Remote delete** (`WorkspacesChanged` arrives and `activeWorkspaceId` is gone): switch `activeWorkspaceId` to `main`, preserve any open unsent draft composers (re-parent them into Main's view or draft tray so no typed text is lost), and show a toast `"Workspace <name> was deleted on another device — switched to Main"`.
  - **Remote archive** (`activeWorkspaceId` flips to `status === 'archived'`): keep the user in place with a top banner `"<name> was archived on another device · Switch to Main | Restore"`; once the user switches away, it lives only in the Archived section.

---

## 10. Artifacts

`Artifact` (`crates/artifact/src/lib.rs:181-205`) currently stores only `session: SessionId`, and artifact rows do not replicate across the mesh.

### 10.1 Project Resolution Order
1. **Live root session:** look up `artifact.session`; if it is a subagent (`parent IS NOT NULL`, where `sessions.project` is stored as `NULL` per `crates/agent/src/store.rs:1606`), walk `parent` to the root session and read its live `project`.
2. **Fallback provenance columns (new on `artifacts` table):**
   - `source_doc TEXT NULL` — set for note/board/whiteboard/deck exports (which run under the nil `EXPORT_SESSION`, `export.rs:73` (unverified)). Resolve live via `docs.project` (or owning meeting's project for meeting notes).
   - `notebook TEXT NULL` — set for notebook overview/audio/briefing/FAQ/timeline/mindmap artifacts. Resolve live via `notebooks.project`.
   - `project_snapshot TEXT NULL` — denormalized copy of the resolved project at artifact creation time, used when the owning session was deleted or belongs to an offline mesh peer.
3. **Unfiled (`None`):** if none of the above yields a project.

```
live root session.project  →  live source_doc.project  →  live notebook.project  →  project_snapshot  →  Unfiled
```

Because live lookups come first, moving a session, doc, or notebook to a different project immediately moves its artifacts into the new project/lens; `project_snapshot` guarantees exports and offline/deleted-session artifacts do not vanish into Unfiled.

---

## 11. Sync & Mesh

- **Record replica attachment:** add `WORKSPACE_TABLES = ["workspaces", "workspace_projects", "workspace_environments"]` alongside `SUFFIX_TABLES` (`crates/agent/src/store/suffixes.rs:14`) and attach in `Store::replicate_records()` (`crates/agent/src/store.rs:1235-1240`).
- **Conflict semantics:** per-column LWW on `workspaces` (name/color/icon/sort_key/status converge cleanly; `deleted_ms` is monotonic—once deleted, never resurrected); per-row LWW on `workspace_projects` and `workspace_environments` (`present` 0/1 and `mode` converge independently per member without clobbering sibling projects/envs).
- **Older peers (`crates/replica/src/apply.rs:81-99`):** peers running a build without `0085_workspaces.sql` park incoming rows for unknown tables in `_replica_parked` until `UNATTACHED_MAX` / 7-day TTL, after which parked rows are dropped.
  - **Mitigation:** when an engine upgrades to the build containing `0085_workspaces.sql`, `replicate_records()` runs `announce_unstamped()` as usual (`store.rs:1258`) AND triggers a one-time peer sync re-announcement of live rows in `WORKSPACE_TABLES` (keyed by a local meta flag `workspaces_reannounced_v1` in SQLite). If a peer comes back online more than 7 days after another peer created workspaces, it still receives the full current workspace table set upon upgrading.
- **Standalone iOS engine (`crates/desktop/src/ios_engine.rs:484-503`):** the embedded iOS engine runs without the replica, tasks, schedule, or meeting plugins. `0085_workspaces.sql` still runs on its local `agent` SQLite store, so lenses work locally on standalone iOS (no mesh sync). When the iOS app pairs with a mesh engine, it talks to the paired engine's replicated `workspaces` tables and keeps per-engine layouts isolated via `theuth.workspaceLayouts.v2[engineId]`.

---

## 12. Build Phases & Lanes (File Ownership)

Ordering rule: **Unfiled creation fixes and engine-side archive enforcement MUST land before UI lens scoping** so testing never hits the Unfiled black hole or cosmetic-archive regressions.

### Joint-Release Coordination with Environments (`232-environments.md`)
- Branch `feat/workspace-lenses` (design 233) and branch `feat/environments` (design 232) stay separate during build and **merge together only after owner testing**.
- **Migrations:** 232 owns `0083_session_environments.sql` and `0084_project_environments.sql`; **233 owns `0085_workspaces.sql`+** (ping the Environments session once `0085` is committed on `feat/workspace-lenses`).
- **Shared changes owned by 232 lane H** (233 does NOT duplicate these):
  - `acp::SessionMeta` gaining `project` and `environments` (`232` §21.2)
  - `store.fork()` keeping the source session's environment set (`232` §21.2)
  - Per-turn agent context line injection (`project: … · environments: … · created in lens …`, `232` §21.4)
  - `project_environments` table and `get/set_project_environments` RPCs (`232` §21.2, §22)
- **Shared hooks owned by 233:** `new_item_defaults(...)`, `workspace_environments` table + `get/set_workspace_environments` RPCs, and `is_project_archived` hook.

### Implementation Lanes

| Phase / Lane | Scope | Owned files (disjoint) |
|---|---|---|
| **Phase 1 / Lane W1 — Core Schema, Replica, RPC & Archive Hook** | Migration `0085_workspaces.sql`; `crates/agent/src/store/workspaces.rs` & `crates/agent/src/workspaces.rs` (`WorkspacesApi`, `WorkspacesChanged`, `new_item_defaults`, `get/set_workspace_environments` with human-press rule); `Store::replicate_records` attach + one-time upgrade re-announce; `is_project_archived` hook + `project_delete` clearing `workspace_projects` (`emptied_workspaces`); `normalize_project` fixes; session fork off archived project; plugin system-session flag (`crates/plugins/src/broker.rs`). | `crates/agent/migrations/0085_workspaces.sql`, `crates/agent/src/store/workspaces.rs`, `crates/agent/src/workspaces.rs`, `crates/agent/src/projects.rs`, `crates/agent/src/store.rs`, `crates/agent/src/rpc_notebooks.rs`, `crates/agent/src/frame.rs`, `crates/plugins/src/broker.rs` |
| **Phase 1 / Lane W2 — Unfiled Creation & Archive Enforcement Across Crates** | `project_archived` checks in supervisor (`SendInput`/`Steer`/`Regenerate`), tasks (`ledger.rs` dispatch + create/update + `normalize_project`, `rank.rs`, `roster/config.rs`, `project_of_cwd`), document (`tools.rs` `doc_create` session-project default, `nb_tools.rs` `notebook_create` default, `wb/tools.rs`, `rpc_whiteboards.rs` `project`, `share.rs`), cells (`cells/src/note.rs`), decks (`rpc.rs`, `tools.rs`, `owner.rs` `DeckSummary.project` + script runner archive guard), schedule (`lib.rs` plain-routine `project:` + routine-touches-project query). Server-side `CreateSession` notebook-project inheritance. | `crates/agent/src/supervisor.rs`, `crates/document/src/{tools.rs,nb_tools.rs,rpc_whiteboards.rs,share.rs,wb/tools.rs}`, `crates/tasks/src/{ledger.rs,lib.rs,rank.rs,types.rs}`, `crates/decks/src/{rpc.rs,tools.rs,owner.rs}`, `crates/cells/src/note.rs`, `crates/schedule/src/lib.rs`, `crates/roster/src/config.rs` (unverified path) |
| **Phase 2 / Lane W3 — Search, Artifacts & Meetings** | Server-side `SearchScope` (`projects`, `include_unfiled`, `include_archived`) pushed into all owners before limit; `project` on every hit; fix `DocSummary::from(&DocMeta)` (`crates/document/src/meta.rs`); meetings search SQL filter before 500 cap (`crates/meeting/src/search.rs`); add `Whiteboards` & `Decks` to `SearchCategory::ALL`; agent `search` tool defaults to session project + `everywhere`; artifact fallback columns (`source_doc`, `notebook`, `project_snapshot`) + resolution order; meeting filing chain (active-lens `last_project` + post-meeting transcript inference with `"Filed to X · Change"` + memory write on correction) + remove `"meetings"` pseudo-label (`prebrief.rs:225`, `meeting/src/lib.rs:2581`) + purge `cal_project_memory` on `project_delete`. | `crates/search/src/lib.rs`, `crates/rpc-compose/src/search.rs`, `crates/document/src/meta.rs`, `crates/artifact/src/**`, `crates/meeting/src/{lib.rs,search.rs,calendar/prebrief.rs}` |
| **Phase 3 / Lane W4 — Desktop Client Store, Cross-Lens Opens & Lens-Scoped UI** | Replicated workspace store + `theuth.workspaceLayouts.v2` per-`(engineId, workspaceId)` layout/route/`lastProject` + one-time migration + `prepareStored` fix + `storage` listener + prune deleted sessions across all lenses + ignore harness-wide routes + `?workspace=` pop-outs; `openAcrossLenses` helper + peek view + back toast + `parseTheuthHref` + `applyLayoutOp` / `BrowserShowLive` / tile-arrival queueing; shortcuts (`⌘1` Main, `⌘2–9` skip archived, iPad chords, phone switcher, chip swipe skip archived); lens-scoped sidebar/rail + "N running elsewhere" pill + move-out toast; Library scoped + accurate tab counts + multi-project container badges + shared sources; Tasks multi-project filter + lens-keyed `boardMemory` + muted cross-project links; Search & AttachPicker Everywhere toggle + lens-keyed cache; UI creation defaults + `drafts.ts` keyed by lens + `ProjectPicker` auto-join/None warning/no archive resurrection; Archive dialogs (sole projects, sole envs, touching routines); empty-lens onboarding picker; remote delete/archive handling; meeting `"Filed to X · Change"` chip. | `crates/desktop/ui/src/lib/{panes.ts,hotkeys.ts,search.ts,citations.ts,push.ts,popout.ts,drafts.ts,boardMemory.ts,tile-arrival.ts,web-arrival.ts,open-across-lenses.ts}`, `crates/desktop/ui/src/components/{sidebar/**,status/**,workspaces/**,search/**,chat/**,library/**,tasks/**,meetings/**}`, `crates/desktop/ui/src/routes/**`, `crates/desktop/ui/src/App.tsx` |
| **Phase 4 / Integration** | Wire 232 + 233 together on joint test branch: connect `environments::workspace_environments` & `project_environments` into `new_item_defaults`, regenerate TS bindings (`just ts-desktop`), wire schema checks, run full acceptance suite with owner. | Integration wiring only (`Cargo.toml`, plugin boot registration, TS bindings) |

---

## 13. Tests & Acceptance

### Headline Switching Acceptance Test
> **`⌘2` from Client A to Client B changes every list in one keystroke, nothing from A is in front of you, one Everywhere search still finds A's note.**

Concrete E2E assertions for the headline test:
1. Create projects `Client A` and `Client B`; create workspaces `Alpha` (`{Client A}`) at `⌘2` and `Beta` (`{Client B}`) at `⌘3`.
2. In `Alpha`, create a chat, a note (`"Alpha Q4 plan"`), a task, a deck, and a whiteboard — verify none land Unfiled and all appear immediately in `Alpha`.
3. Press `⌘3` (`Beta`): sidebar sessions, rail, Library tabs + tab counts, Tasks board, Attach picker, and default Search show **zero** items from `Client A`; `Alpha`'s Trellis layout is saved intact; a running turn in `Client A` surfaces only as `"1 running elsewhere"`.
4. Open Search in `Beta` and query `"Alpha Q4 plan"` → 0 hits scoped; toggle **Everywhere** → returns `"Alpha Q4 plan"` badged `Client A`.
5. Click the hit → `openAcrossLenses` switches to `Alpha` (since `Alpha` is the sole active lens holding `Client A`), opens the note without corrupting `Beta`'s layout, and shows `"← Back to Beta"`. Pressing Back returns to `Beta` with `Beta`'s layout intact.

### Per-Phase Verification Matrix

| Phase | Automated checks |
|---|---|
| **Phase 1 (W1 + W2)** | SQLite replica tests: `workspaces`, `workspace_projects`, `workspace_environments` attach cleanly (`engine.rs` single-PK + `hlc` check passes); concurrent Mac+iPad membership edits merge without clobbering; soft-deleted workspace never resurrects on late column edit; `project_delete` sets `present = 0` and reports `emptied_workspaces`. Archive enforcement unit/integration tests: `project_archived` returned on `SendInput`, `task_create`, `doc_insert`, `deck` script tick, `share` guest edit, `cells` run; `dispatch` skips archived tasks; `project_of_cwd` skips archived sessions; **unarchive** and **move-out** succeed. Creation-path tests: `doc_create`, `notebook_create`, `wb_create`, `deck_create` inherit calling session's project; plain schedule passes `project:` to `NewSession`; `normalize_project` trims `" Alpha "` on tasks and notebooks; plugin broker sessions are system sessions (`project: None`) excluded from `projects_list`. |
| **Phase 2 (W3)** | Search tests: 20 hits in Project A + 1 hit in Project B with `limit: 5` and `projects: ["B"]` returns Project B's hit (filtering before limit); `DocSummary::from(&DocMeta)` carries `project`; meetings search finds a Project B meeting older than 500 Project A meetings; `Whiteboards` and `Decks` return hits; agent `search` tool scopes to session project unless `everywhere: true`. Artifact tests: subagent artifact resolves via root session; `EXPORT_SESSION` export resolves via `source_doc`; overview resolves via `notebook`; deleted-session artifact falls back to `project_snapshot`. Meeting tests: filing precedence (pick > uid > title > lens `last_project` > transcript auto-file); correction writes `cal_project_memory`; unfiled meeting session has `project: None` (never `"meetings"`). |
| **Phase 3 (W4)** | Vitest/UI tests: `⌘0` zooms (never switches lens), `⌘1` goes to Main, `⌘2–9` skip archived lenses; coarse-pointer + `metaKey` still switches (iPad keyboard); phone switcher visible & works; `prepareStored` on engine switch does not wipe engine A's layout; `storage` event syncs tabs; harness-wide routes not saved as lens route; deleted session pruned across all lenses; `openAcrossLenses` (1 lens → switch + toast; 0 or ≥2 lenses → peek + banner; layout untouched); remote archive/delete of active lens preserves open drafts; empty lens shows project picker; notebook/whiteboard spanning projects renders all members with out-of-lens badges; shared source visible when one notebook is in-lens and another is archived. |
| **Phase 4 (Joint 232×233)** | `new_item_defaults` precedence matrix: explicit toggle > project ∪ workspace (`on` beats `available`) > Machine; archiving a workspace offers sole projects + sole envs; archiving an active env pauses live sessions fail-closed (never falls back to Machine); agent context line reflects session project + environments + `created in lens <name>`, unaffected when the user switches UI lenses mid-turn. |

---

## 14. Resolved Questions (owner rulings 2026-12-03)

1. **Transcript auto-file confidence (§7.1):** one structured field inside the existing post-meeting summary turn (no extra model call, `meeting.model`). Only `high` confidence auto-files with `"Filed to X · Change"`; anything lower stays Unfiled (visible in Main).
2. **Duplicate local workspaces on upgrade (§9.2):** merge by normalized name — the second device to upload joins the existing row and keeps its own per-device layout.
3. **Peek form (§5.1):** a **temporary full view** — the peek takes the pane area with a `← Back to <lens>` bar, a project badge and `Switch to <lens> ⌘↩`; closing restores the lens's layout untouched. Same form on desktop, iPad and phone (chosen over a slide-over sheet from the 2026-12-03 mock).
4. **Per-channel default `project:` (§4.2 #13):** not in v1; channel chats stay Unfiled (Main + Inbox).

Coordination note from 232: 232 owns `0083_session_environments.sql` (adds `sessions.environments`, `SESSIONS_WIRE_SCHEMA` 80→83) and `0084`. If a 233 migration adds a column to a session-log table in `store::TABLES`, its wire-schema bump must go above 83, and whichever branch merges second renumbers.