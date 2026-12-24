# 255 — Optional `org` Tag on Roster Agents & Grouped Agents View

- **Task:** T-876
- **Status:** Planned & Frozen Contract (ready for parallel lane implementation)
- **Scope:** Presentation-only organisation tag (`org:`) on roster agent files (`agents/<name>.md`), exposed through the roster parser, RPC API, agent management tools (`agent_put`, `agent_propose`, `agent_draft`, `agents_list`), and grouped collapsible sections in the Agents view across Desktop, Web, and iOS.

---

## 1. Problem & Goal

Operators running many roster agents on one theuth instance across multiple organisations (for example, 8 agents for `4aDay`, 9 agents for `GSC`, and 1 ungrouped helper such as `usage-watch`) currently see a single flat roster distinguished only by agent-name suffixes. Adding `org: gsc` to `agents/<name>.md` fails to load because `crates/roster/src/file.rs`'s `FrontMatter` struct uses `#[serde(deny_unknown_fields)]`.

**Goal:**
1. Accept optional free-text `org: <string>` in `agents/<name>.md` front matter and round-trip it losslessly through parse, render, SQLite cache, mesh replication (`engine_agents_list`), and JSON-RPC (`agents_list`, `agent_get`, `agent_put`).
2. Accept optional `org` in `agent_propose`, `agent_put`, and `agent_draft` tools, and surface it in `agents_list` tool output.
3. Group the Agents view (`/agents`) by `org` with collapsible section headers and counts — plus a final `"Ungrouped"` section for untagged agents — across Desktop, Web, and iOS, and display the `org` badge on agent cards, Hiring Inbox rows, and Agent Detail pages.
4. Keep the feature **strictly presentation-only**: zero change to routing, `reports_to`, desks, budgets, limits, environments, tool profiles, task ownership, or knowledge visibility/sharing. When `org` is absent on every agent, the Agents view looks and behaves identically to today.

---

## 2. Decisions & Rationale

| # | Decision | Rationale |
| :--- | :--- | :--- |
| **D1** | **Field name is `org: Option<String>` everywhere** (`agents/<name>.md`, `AgentFile`, `AgentProposeArgs`, `AgentPutArgs`, `AgentDraft`, JSON-RPC, `agents_list` tool). | Matches T-876 verbatim (`org: gsc`) and keeps one canonical name across files, wire, tools, and UI. |
| **D2** | **Free text with lightweight hygiene (`normalize_org`):** trim whitespace; empty/blank → `None`; reject control chars (`char::is_control`); max 64 Unicode scalar values (`ORG_MAX_CHARS = 64`). Preserve original casing on disk and in JSON. | T-876 requires free text so `"4aDay"`, `"GSC"`, `"Acme Corp"`, and non-ASCII names all work. Rejecting control chars prevents malformed YAML/UI; 64-char cap blocks accidental multi-line pastes without restricting real org names. |
| **D3** | **YAML rendering uses `yaml_str(o)` (double-quoted YAML scalar), emitted immediately after `reports_to:`, omitted when `None`.** | Matches `title:` and `capabilities:` in `crates/roster/src/file.rs`. Guarantees strings with `:`, `#`, leading `~`, or numeric/boolean strings (`"4aDay"`, `"true"`, `"123"`) survive `parse(name, &render(&f))` round-trip while hand-written unquoted `org: gsc` or `org: 4aDay` still parses cleanly. |
| **D4** | **Serde / OpenRPC wire shape is additive & omitted when `None`** (`#[serde(default, skip_serializing_if = "Option::is_none")]`, `#[cfg_attr(feature = "ts", ts(optional))]`). | Full backward compatibility across rolling mesh upgrades, existing SQLite JSON rows (`agents.front_matter_json`, `engine_agents.file_json`), older clients, and existing UI tests asserting exact key sets when `org` is unset (`AgentDetail.root.test.ts`, `AgentDetail.reportsTo.test.ts`). Zero SQL migration needed. |
| **D5** | **Built-in `theuth` root always has `org: None`; attempts to set `org` on `theuth` via `PutAgent` are refused** with `ERR_THEUTH_ORG_IMMUTABLE`. | `theuth` has no file (`agents/theuth.md` is reserved) and spans all organisations as the root of every reporting line, matching `title`, `reports_to`, and `capabilities` in `Roster::put_theuth`. |
| **D6** | **Edit semantics for `agent_put` match `model`/`effort`/`capabilities`:** omitting `org` (`None`) keeps the stored value; passing `""` (or whitespace) clears `org` to `None`; passing a non-empty string sets it. | Consistent with `merge_clearable_str` in `crates/roster/src/tools.rs` and `agent_draft` Replace guidance. Because `org` is presentation-only, any authorized `agent_put` caller (owner chat, Agents view, or root `theuth` desk editing an existing agent) may set or clear it without a special owner-press gate. |
| **D7** | **Zero-change fallback when no agent has `org` (`hasAnyOrg(...) === false`).** | Directly satisfies T-876 acceptance: *"with org absent everywhere the Agents view looks and behaves as today"*. No `"Ungrouped"` header, no org badges, and the 2-way toggle (`Org chart` / `List`) remains untouched. |
| **D8** | **Case-insensitive grouping with deterministic canonical display label.** Group key = `trimmed.toLowerCase()`; canonical label = code-unit-smallest trimmed label among members sharing that key (e.g. `"GSC"` over `"gsc"`, `"4aDay"` over `"4aday"`, exact preservation when all members use the same casing). Named groups sort alphabetically (`localeCompare(..., { sensitivity: 'base', numeric: true })`), followed by final `"Ungrouped"` (only when non-empty). | Prevents accidental split groups when one file says `org: gsc` and another says `org: GSC`, while remaining 100% deterministic regardless of roster ordering and preserving exact author casing whenever consistent. |
| **D9** | **Intra-org reporting tree preservation inside each group (no cross-org duplication).** Within each group, an agent whose `reports_to` manager is in the *same* group nests beneath that manager; an agent whose manager is in another group (e.g. `theuth`) sits at depth 0 of its own group while still displaying its real `Reports to` value. Local `theuth` always sorts first inside `"Ungrouped"`. | Preserves visual reporting hierarchy inside each org (e.g. `eng-4aday` under `cos-4aday`) without altering or hiding real `reports_to` relationships. |
| **D10** | **Desktop, Web, and iOS share `crates/desktop/ui` — view model when `hasAnyOrg` is `true`:** Desktop/Web/iPad wide viewports gain a 3-way toggle (`Groups` \| `Org chart` \| `List`) defaulting to `Groups` (collapsible org sections of responsive Agent cards) when `localStorage['theuth.agents-view']` is unset; `List` renders collapsible org sections of table rows; `Org chart` renders the pan/zoom `reports_to` tree with `OrgBadge` on every tagged card. Mobile/iOS narrow viewports (`sidebar.isMobile`) always render the collapsible grouped `Table` with 44px (`min-h-11`) touch targets on headers. | Desktop (Tauri), Web (`relay`/`theuth` HTTP), and iOS (`crates/desktop/ios` Tauri WebView) all render `crates/desktop/ui`. Defaulting to `Groups` when `org:` tags exist means desktop/web operators immediately see collapsible org sections on `/agents`, while preserving access to the full cross-org pan/zoom `OrgChart` tree. |
| **D11** | **Collapsed org state persists in `localStorage` under `theuth.agents-org-collapsed`** (JSON array of lowercase group keys; default all expanded = `[]`), shared by `Groups` and `List` views across Desktop, Web, and iOS. | Local-first, zero backend schema churn, fails safe when storage is unavailable, and keeps user collapse preferences across reloads and view switches. |
| **D12** | **UI editing in `AgentDetail` (`Runtime` tab) and `HireWizard` (`Role` step)** via a free-text input (`Organisation`) with HTML `<datalist>` suggestions populated from `distinctOrgs(...)`. | Supports arbitrary free text while offering one-click reuse of existing org names to avoid typos. Keeping the `org` key omitted from `AgentDetail`'s draft when untouched preserves exact wire payloads for existing tests. |
| **D13** | **Swift `TheuthKit.AgentFile` gains optional `public var org: String? = nil`.** | Keeps the macOS companion app's wire model in sync with zero breaking changes to existing Swift initializers or tests. |

---

## 3. Wire, Tool & RPC Shapes

### 3.1 `AgentFile` (`crates/roster/src/types.rs`)
Additive optional field placed immediately after `reports_to`:
```rust
/// Optional organisation tag (`org:` in `agents/<name>.md`, design 255);
/// presentation-only grouping in the Agents view.
#[serde(default, skip_serializing_if = "Option::is_none")]
#[cfg_attr(feature = "ts", ts(optional))]
pub org: Option<String>,
```
- **JSON wire shape** (`agents_list`, `agent_get`, `agent_put`, `engine_agents_list`):
  - When set: `"org": "4aDay"`
  - When unset: property omitted (accepted as absent, `null`, or `""` on deserialize; normalized to `None`).
- **Generated TypeScript type** (via `just wire-schema-accept && just ts` into `method.roster.{output,input,receiver}.AgentFile`):
  - `org?: string | null` (NOT in OpenRPC `required`).

### 3.2 Roster RPC (`crates/roster/src/rpc.rs`)
No new RPC methods are required; existing methods automatically carry `AgentFile.org`:
- `agents_list() -> Vec<AgentSummary>` (each `AgentSummary.file.org`)
- `agent_get(name) -> AgentFile` (`file.org`)
- `agent_put(file: AgentFile) -> ()` (normalizes/validates `file.org` via `org::normalize_org`, refuses changing `org` on `theuth`)
- `engine_agents_list() -> Vec<EngineAgent>` (each `EngineAgent.file.org`, replicated across mesh via `engine_agents.file_json`)

### 3.3 Agent Tools
1. **`agent_propose` & `agent_put`** (`crates/roster/src/tools.rs`, `AgentProposeArgs` flattened into `AgentPutArgs`):
   ```rust
   /// Optional organisation tag for grouping in the Agents view (free text, up to 64 chars). On edit: omit to keep stored, pass `""` to clear.
   #[serde(default)]
   pub org: Option<String>,
   ```
   - `file_of` / `merge_onto` apply `crate::org::normalize_org(merge_clearable_str(org, prev_org))?`.
2. **`agents_list` tool** (`crates/roster/src/tools.rs`, `AgentsListTool`):
   - Text line appends ` org: {o}` when `f.org` is `Some(o)` (after budget, before ` roles:`).
   - Structured JSON row includes `"org": f.org` (`string | null`).
3. **`agent_draft` tool** (`crates/app/src/agent_draft.rs`, `AgentDraft`):
   ```rust
   /// Optional organisation tag for grouping in the Agents view (free text, up to 64 chars).
   #[serde(default)]
   pub org: Option<String>,
   ```
   - `validate` calls `roster::org::normalize_org(d.org.clone())?`.
   - `source` card metadata pushes `format!("org `{org}`")` right after `reports to \`...\`` when non-empty.
   - `then` replace instructions include `` `org` `` in the `""` clear list.

---

## 4. Data Files & Storage

### 4.1 `agents/<name>.md`
Files remain the source of truth:
```yaml
---
title: "Platform Engineer"
reports_to: tech-gsc
org: "GSC"
model: anthropic/claude-sonnet-4-6
---

You own the GSC backend platform.
```
- Hand-written unquoted `org: gsc` or `org: 4aDay` parses cleanly.
- Blank `org: ""` or omitted `org:` parses as `None` and is omitted by `file::render`.
- No existing `agents/<name>.md` files need migration.

### 4.2 `roster.sqlite`
`crates/roster/src/store.rs` serializes `AgentFile` into `agents.front_matter_json` and `engine_agents.file_json` via `serde_json::to_value` / `serde_json::from_value`. Because `org` has `#[serde(default, skip_serializing_if = "Option::is_none")]`, existing rows deserialize cleanly with `org: None` and updated rows persist `"org": "..."` with **zero SQL migration**.

### 4.3 Browser / WebView `localStorage`
- `theuth.agents-view`: existing key (`'groups' | 'org' | 'list'`). When `hasAnyOrg` is `false`, `'groups'` falls back to `'org'`. When `hasAnyOrg` is `true` and key is unset, defaults to `'groups'`.
- `theuth.agents-org-collapsed`: JSON string array of collapsed lowercase group keys (e.g. `["gsc", ""]`). Defaults to empty set (all expanded).

---

## 5. UI & Platform Behaviour

### 5.1 Shared UI (`crates/desktop/ui`) — Desktop, Web, iOS
All three platforms render `crates/desktop/ui/src/components/agents/AgentsView.tsx`:

1. **Zero-org compatibility (`hasAnyOrg === false`)**:
   - Exact existing layout: 2-item toggle (`Org chart` \| `List`) on `sm+`, pan/zoom `<OrgChart>` or flat `<Table>`, no group headers, no `"Ungrouped"` section, no `OrgBadge`.
2. **Grouped mode (`hasAnyOrg === true`)**:
   - **Desktop / Web / iPad (`!sidebar.isMobile`)**:
     - 3-item toggle: `Groups` (`LayoutGrid`), `Org chart` (`Network`), `List` (`List`).
     - **`Groups` view (default when `VIEW_KEY` unset)**: vertical list of collapsible sections (`data-org-group={g.key}`). Each section header is a full-width `<button type="button" aria-expanded={!collapsed} data-org-toggle={g.key}>` (`min-h-11 sm:min-h-9`) with chevron, org label (`g.label`), and tabular count (`<span data-org-count>{g.count}</span>`). Expanded body renders a responsive grid (`grid gap-3 p-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4`) of Agent cards (same identity, status, active switch, open count, budget bar, live session strip, health hover/dot as `OrgChart` cards, plus `<OrgBadge org={nodeOrg(node)} />`).
     - **`List` view**: collapsible sections with the same header button & persisted collapse state; each expanded section shows the table rows (`flattenGroupRows(g.nodes)`) with intra-org `reports_to` indentation.
     - **`Org chart` view**: full pan/zoom `reports_to` `<OrgChart>` unchanged in topology, with `<OrgBadge>` rendered inline on tagged cards.
   - **iOS / Mobile (`sidebar.isMobile === true`)**:
     - Always renders the collapsible grouped `<Table>` (never pan/zoom canvas on phones) with `min-h-11` (44px) collapsible header buttons for comfortable touch interaction.
3. **Cards, Inbox, Detail & Wizard**:
   - **`OrgBadge`** (`identity.tsx`): `<Badge variant="secondary" data-slot="org-badge" className="max-w-28 truncate font-normal" title={`Org: ${label}`}>{label}</Badge>`; returns `null` when absent/blank.
   - **`OrgChart.tsx`**: renders `<OrgBadge org={nodeOrg(node)} />` on local and remote cards when set.
   - **`HiringInbox.tsx`**: renders `<OrgBadge org={a.file.org} />` beside the proposed agent's title/name when set.
   - **`AgentDetail.tsx`**:
     - Header: `<OrgBadge org={file.data.org} />` beside `<MemoryBadge>`.
     - Overview → Identity card (when `!root`): `['Org', ...]` row with value (`f.org ?? dim('none')`) and `Change` link (`aria-label="Change organisation"`) to `/agents/$name/runtime`.
     - Runtime tab → Reporting line section (when `!root`): `Organisation` input (`id="rt-org"`, `list="rt-org-options"`, placeholder `"e.g. 4aDay, GSC"`) with `orgError(d.org)` validation and clean omission when untouched.
   - **`HireWizard.tsx` & `wizard.ts`**:
     - Role step: `Organisation` input (`id="ro-org"`, `list="ro-org-options"`, placeholder `"e.g. 4aDay, GSC"`) validated via `orgError`.
     - Review step: `['Organisation', d.org?.trim() || dim('none')]`.

### 5.2 macOS Companion (`TheuthKit`)
`crates/desktop/companion/Sources/TheuthKit/Models.swift` adds `public var org: String? = nil` to `AgentFile`. The menu-bar `AgentsPanel` continues grouping live sessions/desks by host as designed in 149 W1.

---

## 6. Frozen Contract (Committed on `plan-orgtag`)

Every shared type, constant, module registration, and stub signature is committed on `plan-orgtag` before lanes begin:

| File | Frozen Exports / Symbols | Implemented By |
| :--- | :--- | :--- |
| `crates/roster/src/org.rs` | `ORG_MAX_CHARS`, `ERR_ORG_CONTROL_CHARS`, `ERR_ORG_TOO_LONG`, `ERR_THEUTH_ORG_IMMUTABLE`, `pub fn normalize_org(raw: Option<String>) -> Result<Option<String>, String>` | L1 |
| `crates/roster/src/lib.rs` | `pub mod org;` + `pub use org::{...};` | L1 (actor methods) |
| `crates/roster/src/types.rs` | `AgentFile.org: Option<String>`, `AgentFileDe.org: Option<String>` | L1 (tests) |
| `crates/desktop/ui/src/components/agents/org-groups.ts` | `UNGROUPED_KEY`, `UNGROUPED_LABEL`, `ORG_COLLAPSED_KEY`, `ORG_MAX_CHARS`, `ERR_ORG_CONTROL_CHARS`, `ERR_ORG_TOO_LONG`, `OrgGroup`, `normalizeOrg`, `orgKey`, `orgError`, `nodeOrg`, `hasAnyOrg`, `distinctOrgs`, `groupNodesByOrg`, `flattenGroupRows`, `loadCollapsedOrgs`, `saveCollapsedOrgs`, `toggleCollapsedOrg` | L3 |
| `crates/desktop/ui/src/components/agents/identity.tsx` | `export function OrgBadge({ org, className })` | L3 |
| `crates/desktop/ui/src/components/tasks/home.ts` | `RemoteAgent.org?: string \| null` | L3 |

---

## 7. Out of Scope

- No org-scoped routing, task visibility, knowledge isolation, budget aggregation, permissions, or access control.
- No org management table/CRUD or org-level settings file (`org` is purely a free-text tag on `agents/<name>.md`).
- No changes to sidebar `AgentTree` / `Desks`, Tasks board filters, Activity feed, or Costs view.
- No changes to macOS companion `AgentsPanel` host-grouping layout.

---

## 8. Lane Breakdown & Verification

| Lane | Brief | Owned Files | Size |
| :--- | :--- | :--- | :--- |
| **L1** | `docs/tasks/orgtag/L1-roster-core.md` | `crates/roster/src/org.rs`, `crates/roster/src/file.rs`, `crates/roster/src/lib.rs`, `crates/roster/src/types.rs`, `crates/roster/src/attention.rs`, `crates/desktop/companion/Sources/TheuthKit/Models.swift` | S |
| **L2** | `docs/tasks/orgtag/L2-agent-tools.md` | `crates/roster/src/tools.rs`, `crates/roster/src/tests/desk_roster_edits.rs`, `crates/roster/src/tests/agent_environments.rs`, `crates/roster/src/tests/agent_limits.rs`, `crates/app/src/agent_draft.rs` | M |
| **L3** | `docs/tasks/orgtag/L3-ui-agents-view.md` | `crates/desktop/ui/src/components/agents/org-groups.ts`, `org-groups.test.ts`, `AgentsView.tsx`, `AgentsView.org.test.tsx`, `OrgChart.tsx`, `HiringInbox.tsx`, `identity.tsx`, `crates/desktop/ui/src/components/tasks/home.ts`, `home.test.ts` | M |
| **L4** | `docs/tasks/orgtag/L4-ui-agent-forms.md` | `crates/desktop/ui/src/components/agents/AgentDetail.tsx`, `AgentDetail.org.test.tsx`, `HireWizard.tsx`, `wizard.ts`, `wizard.test.ts` | S–M |

End-to-end compilation, OpenRPC/TS binding regeneration, unit/UI/iOS checks, and live proof are documented in `docs/tasks/orgtag/INTEGRATION.md`.
