# Lane L3: UI Agents View — Org Grouping, Collapsible Sections & Cards (Desktop, Web, iOS)

**Feature:** Optional `org` tag on roster agents (design `docs/design/255-orgtag-plan.md`, board T-876).
**Worker rules:**
- Write code and Vitest unit/component tests **only**. Do **NOT** run `npm install`, `bun install`, `cargo`, or build commands. One integrator regenerates wire bindings and runs typecheck/tests for all lanes together.
- Edit **ONLY** your OWNED files listed below. Never modify another lane's files (do NOT edit `AgentDetail.tsx`, `HireWizard.tsx`, or `wizard.ts` — those belong to L4).
- Do not hardcode any machine hostname, path, or username.
- Follow every literal string, `localStorage` key, `data-*` attribute, and function signature from the frozen contract verbatim.

---

## 1. Goal

Implement the presentation-only `org` grouping experience in the shared `crates/desktop/ui` Agents view (which powers Desktop, Web, and iOS):
1. Implement all pure org-grouping, validation, and collapse-persistence functions in `crates/desktop/ui/src/components/agents/org-groups.ts`.
2. Implement `OrgBadge` in `crates/desktop/ui/src/components/agents/identity.tsx`.
3. Propagate `org` onto `RemoteAgent` in `crates/desktop/ui/src/components/tasks/home.ts`.
4. Update `AgentsView.tsx` so:
   - When **no** displayed agent has `org` (`hasAnyOrg === false`): the page looks and behaves **identically to today** (2-way toggle `Org chart` \| `List`, pan/zoom `OrgChart` or flat `Table`, no `"Ungrouped"` header, no org badges).
   - When **at least one** displayed agent has `org` (`hasAnyOrg === true`):
     - Desktop/Web/iPad wide viewports (`!sidebar.isMobile`) offer a 3-way toggle: `Groups` (default when `localStorage['theuth.agents-view']` is unset), `Org chart`, and `List`.
     - `Groups` renders collapsible org sections (sorted alphabetically, final `"Ungrouped"` section if non-empty), each showing a responsive grid of Agent cards with `<OrgBadge />`.
     - `List` (and mobile/iOS `sidebar.isMobile === true`) renders the same collapsible org sections with touch-friendly headers (`min-h-11 sm:min-h-9`) containing table rows indented by intra-org `reports_to`.
     - Collapse/expand state persists in `localStorage` under `theuth.agents-org-collapsed` (default: all expanded).
5. Show `<OrgBadge />` on `OrgChart.tsx` cards and `HiringInbox.tsx` proposed-hire rows when `org` is set.

---

## 2. Owned Files (Create or Edit ONLY These)

1. `crates/desktop/ui/src/components/agents/org-groups.ts`
2. `crates/desktop/ui/src/components/agents/org-groups.test.ts` (create new)
3. `crates/desktop/ui/src/components/agents/AgentsView.tsx`
4. `crates/desktop/ui/src/components/agents/AgentsView.org.test.tsx` (create new)
5. `crates/desktop/ui/src/components/agents/OrgChart.tsx`
6. `crates/desktop/ui/src/components/agents/HiringInbox.tsx`
7. `crates/desktop/ui/src/components/agents/identity.tsx`
8. `crates/desktop/ui/src/components/tasks/home.ts`
9. `crates/desktop/ui/src/components/tasks/home.test.ts`

## 3. Files You May Read (Do NOT Edit)

- `docs/design/255-orgtag-plan.md`
- `crates/desktop/ui/src/components/agents/tree.ts`
- `crates/desktop/ui/src/components/agents/AgentSessionRows.tsx`
- `crates/desktop/ui/src/components/agents/HealthPopover.tsx`
- `crates/desktop/ui/src/components/agents/HealthPopover.test.tsx`
- `crates/desktop/ui/src/components/agents/MemoryBadge.tsx`
- `crates/desktop/ui/src/components/agents/sessions.ts`
- `crates/desktop/ui/src/components/agents/useAgentSessions.ts`
- `crates/desktop/ui/src/components/ui/collapsible.tsx`
- `crates/desktop/ui/src/components/ui/badge.tsx`
- `crates/desktop/ui/src/components/tasks/helpers.ts`
- `crates/desktop/ui/src/components/tasks/mock.ts`

---

## 4. Frozen Contract (Already Committed on `plan-orgtag`)

All exported names, types, and constants in `crates/desktop/ui/src/components/agents/org-groups.ts`, `identity.tsx`, and `home.ts` are frozen (L4 imports `normalizeOrg`, `orgError`, `distinctOrgs`, `ORG_MAX_CHARS` from `./org-groups` and `OrgBadge` from `./identity`). Keep every exported signature identical!

After the integrator regenerates bindings (`just wire-schema-accept && just ts`), `AgentFile` in `@/rpc/bindings/method.roster.output` and `method.roster.input` has `org?: string | null`. Code directly against `file.org` (`string | null | undefined`).

---

## 5. Step-by-Step Work

### Step 1: `crates/desktop/ui/src/components/tasks/home.ts` & `home.test.ts`
1. In `remoteAgents(...)` in `home.ts`: populate `org: r.file.org?.trim() || null,` on each returned `RemoteAgent`.
2. In `home.test.ts`: add a test verifying `remoteAgents` populates `org` from `r.file.org` (trimmed, `null` when absent/blank). Keep all existing assertions untouched.

### Step 2: `crates/desktop/ui/src/components/agents/identity.tsx`
Replace the `OrgBadge` stub with:
```tsx
/** Optional presentation-only organisation tag pill (`org:` in `agents/<name>.md`, design 255). */
export function OrgBadge({ org, className }: { org: string | null | undefined; className?: string }) {
  const label = org?.trim()
  if (!label) return null
  return (
    <Badge
      variant="secondary"
      data-slot="org-badge"
      className={cn('max-w-28 truncate font-normal', className)}
      title={`Org: ${label}`}
    >
      {label}
    </Badge>
  )
}
```

### Step 3: `crates/desktop/ui/src/components/agents/org-groups.ts`
Implement every stubbed export cleanly (no React imports — pure TS):
1. `normalizeOrg(org)`: `if (typeof org !== 'string') return null; const t = org.trim(); return t.length > 0 ? t : null`.
2. `orgKey(org)`: `normalizeOrg(org)?.toLowerCase() ?? UNGROUPED_KEY`.
3. `orgError(org)`:
   - `const trimmed = normalizeOrg(org); if (!trimmed) return null`
   - Control char check: `/[\u0000-\u001F\u007F-\u009F]/u.test(trimmed)` → `ERR_ORG_CONTROL_CHARS`
   - Unicode scalar length check: `[...trimmed].length > ORG_MAX_CHARS` → `ERR_ORG_TOO_LONG`
   - Else `null`.
4. `nodeOrg(node)`: `normalizeOrg(node.agent?.file.org ?? node.remote?.org)`.
5. `hasAnyOrg(agents, remote = [])`: `agents.some((a) => normalizeOrg(a.file.org) !== null) || remote.some((r) => normalizeOrg(r.org) !== null)`.
6. `distinctOrgs(agents, remote = [])`:
   - Map `key = label.toLowerCase()` → canonical display label (pick code-unit smallest trimmed string: `if (!prev || label < prev) map.set(key, label)` so `"GSC"` beats `"gsc"` and `"4aDay"` beats `"4aday"` deterministically).
   - Return values sorted by `(a, b) => a.localeCompare(b, undefined, { sensitivity: 'base', numeric: true }) || (a < b ? -1 : a > b ? 1 : 0)`.
7. `groupNodesByOrg(agents, remote = [], self = null)`:
   - Bucket local `agents` and `remote` agents by `orgKey(...)`.
   - For each bucket, compute canonical `label` (`UNGROUPED_LABEL` if `key === UNGROUPED_KEY`, else code-unit smallest trimmed label among bucket members).
   - Inside each bucket, construct a `Node` for every local agent (`key: a.file.name, name: a.file.name, agent: a, remote: null, on: self, children: []`) and every remote agent (`key: r.key, name: r.name, agent: null, remote: r, on: r.engineName, children: []`).
   - Build the intra-org reporting forest:
     - For a local node `a`: if `a.file.name !== THEUTH`, look up `a.file.reports_to` in the **same bucket's** local nodes; if present and adding does not form a cycle (walk `reports_to` within the bucket with a `seen` set), attach as child of that manager; otherwise push to bucket's top-level `roots`.
     - For a remote node `r`: if `r.name !== THEUTH`, look up `${r.engine}/${r.reportsTo}` (or `${r.engine}/${THEUTH}` if present and `r.reportsTo === THEUTH`) in the **same bucket's** remote nodes; if present and acyclic within the bucket, attach as child; otherwise push to bucket's top-level `roots`.
     - Sort sibling arrays recursively: local `THEUTH` (`n.name === THEUTH && n.remote === null`) always comes first (`-1`), then `x.name.localeCompare(y.name)`, tie-breaking by `x.key.localeCompare(y.key)`.
     - Compute `count` = total local + remote entries in the bucket (equals recursive node count across `roots`).
   - Sort named groups (`key !== UNGROUPED_KEY`) by `a.label.localeCompare(b.label, undefined, { sensitivity: 'base', numeric: true }) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0)`.
   - Append the `UNGROUPED_KEY` group (`isUngrouped: true, label: UNGROUPED_LABEL`) **last**, only if it has `count > 0`.
8. `flattenGroupRows(nodes)`: recursive pre-order DFS returning `{ node, depth }[]` starting at `depth = 0`.
9. `loadCollapsedOrgs()`, `saveCollapsedOrgs(keys)`, `toggleCollapsedOrg(prev, key)`:
   - `loadCollapsedOrgs`: `try { const raw = localStorage.getItem(ORG_COLLAPSED_KEY); if (!raw) return new Set(); const parsed = JSON.parse(raw); return Array.isArray(parsed) ? new Set(parsed.filter((x): x is string => typeof x === 'string')) : new Set(); } catch { return new Set() }`.
   - `saveCollapsedOrgs`: `try { localStorage.setItem(ORG_COLLAPSED_KEY, JSON.stringify([...keys].sort())) } catch { /* ignore */ }`.
   - `toggleCollapsedOrg`: clone `prev` into a new `Set`; delete `key` if present, else add `key`; return it.

### Step 4: `crates/desktop/ui/src/components/agents/OrgChart.tsx`
1. Export `AgentCard` (or keep `Card` and extract a clean shared card component usable in both `OrgChart` canvas with absolute `style` AND `AgentsView` `Groups` grid without `position: absolute`!) — let's make `OrgChart.tsx` export `AgentCardBody` or `AgentCard` with `positioned?: boolean`:
   - In `OrgChart.tsx`, inside BOTH remote card and local card:
     - Compute `const org = nodeOrg(node)`.
     - Render `<OrgBadge org={org} />` inline in the status/activity chip row (right beside `<RemoteChip />` or `<ActivityChip />` / `<PausedChip />`, before the `ml-auto` open-task count) so card height stays within `CARD.h = 112` when `org` is absent and remains crisp when `org` is present!
   - Export `AgentCard` from `OrgChart.tsx` with props `{ node: Node; info: NodeInfo; health: HealthIndex; style?: React.CSSProperties; className?: string }` so `AgentsView.tsx`'s `Groups` card grid reuses the exact same card UI (avatar, status dot, active switch, org badge, activity/paused/remote chip, open count, budget bar, live session strip, health hover/dot) with zero duplication!
   - When `style` is passed (by `OrgChart`), apply `absolute` + `style` (identical to today); when `style` is omitted (by `AgentsView`'s grid), render as `relative` flow card with `min-h-[112px]`.

### Step 5: `crates/desktop/ui/src/components/agents/HiringInbox.tsx`
1. Import `OrgBadge` from `./identity`.
2. On line 40 beside `<b>{a.file.title}</b> <span className="font-mono text-fg-tertiary">{a.file.name}</span>`, render `{a.file.org && <OrgBadge org={a.file.org} className="ml-1.5 align-middle" />}`.

### Step 6: `crates/desktop/ui/src/components/agents/AgentsView.tsx`
1. Import `ChevronDown`, `ChevronRight`, `LayoutGrid` from `lucide-react`; import `AgentCard` from `./OrgChart`; import `OrgBadge` from `./identity`; import `type OrgGroup`, `flattenGroupRows`, `groupNodesByOrg`, `hasAnyOrg`, `loadCollapsedOrgs`, `saveCollapsedOrgs`, `toggleCollapsedOrg` from `./org-groups`.
2. **View mode state**:
   - `type View = 'groups' | 'org' | 'list'`
   - Read initial saved preference from `localStorage.getItem(VIEW_KEY)`: `'groups' | 'org' | 'list' | null` (store `savedView: View | null`).
   - Compute `visible = list.filter((a) => a.status !== 'proposed' && a.file.proposed_by === null)`.
   - Compute `grouped = hasAnyOrg(visible, remote)`.
   - Compute `effectiveView: View`:
     - If `!grouped`: `savedView === 'list' ? 'list' : 'org'` (100% identical to today!).
     - If `grouped`: `savedView ?? 'groups'` (defaults to `'groups'` when user has not explicitly picked `'org'` or `'list'`).
   - In `ToggleGroup`:
     - When `grouped`: render 3 items: `groups` (`aria-label="Groups"`, `<LayoutGrid />`), `org` (`aria-label="Org chart"`, `<Network />`), `list` (`aria-label="List"`, `<List />`).
     - When `!grouped`: render the exact 2 items today: `org` (`aria-label="Org chart"`, `<Network />`), `list` (`aria-label="List"`, `<List />`).
3. **Collapsed org state**:
   - `const [collapsed, setCollapsed] = useState<Set<string>>(loadCollapsedOrgs)`
   - `const onToggleOrg = (key: string) => setCollapsed((prev) => { const next = toggleCollapsedOrg(prev, key); saveCollapsedOrgs(next); return next })`
4. **Reusable collapsible org header (`OrgSectionHeader`)**:
   - Renders a full-width accessible button (`type="button"`, `aria-expanded={!isCollapsed}`, `data-org-toggle={group.key}`):
     - Touch-friendly height: `min-h-11 sm:min-h-9` (44px on iOS/mobile!).
     - Displays `<ChevronRight className="size-4 shrink-0 text-fg-tertiary" />` when collapsed, `<ChevronDown className="size-4 shrink-0 text-fg-tertiary" />` when expanded.
     - Displays org label `<span className="truncate text-xs font-semibold uppercase tracking-wide text-fg-secondary">{group.label}</span>` (or regular casing without forced uppercase so `"4aDay"` stays `"4aDay"`! **IMPORTANT: do NOT apply `uppercase` CSS class to `group.label` so `"4aDay"` and `"GSC"` preserve exact casing!** Use `text-xs font-semibold tracking-wide text-fg-secondary`).
     - Displays count `<span data-org-count className="rounded-full bg-layer-2 px-2 py-0.5 text-xs font-medium text-fg-tertiary tabular-nums">{group.count}</span>`.
5. **Rendering matrix when `agents.data` is ready**:
   - If `!grouped`:
     - Exact existing behavior: `effectiveView === 'org' && !sidebar.isMobile ? <OrgChart root={root} info={info} health={health} /> : <Table root={root} info={info} health={health} />`.
   - If `grouped`:
     - Compute `groups = groupNodesByOrg(visible, remote, mesh.data?.self_name ?? null)`.
     - If `sidebar.isMobile || effectiveView === 'list'`:
       - Render `<GroupedTable groups={groups} collapsed={collapsed} onToggle={onToggleOrg} info={info} health={health} />`.
       - `GroupedTable` renders the same table columns (`Agent`, `Active`, `Activity`, `Reports to`, `Open`, `Budget`) with each `OrgGroup` rendered as a collapsible section (`data-org-group={group.key}`) whose header spans all columns (`<tr className="border-t border-border-subtle bg-layer-1/60"><td colSpan={6} className="p-0"><OrgSectionHeader ... /></td></tr>`) and when expanded renders `flattenGroupRows(group.nodes)` using the existing `<Row />` component!
     - Else if `effectiveView === 'groups'`:
       - Render `<OrgGroupsGrid groups={groups} collapsed={collapsed} onToggle={onToggleOrg} info={info} health={health} />`.
       - `OrgGroupsGrid` renders a scrollable container (`min-h-0 flex-1 overflow-y-auto divide-y divide-border-subtle`) with one `<section key={g.key} data-org-group={g.key}>` per group: `<OrgSectionHeader ... />` followed (when expanded) by `<div className="grid gap-3 p-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">` of `<AgentCard key={node.key} node={node} info={info(node)} health={health} />` (flattened in order via `flattenGroupRows(g.nodes)`).
     - Else (`effectiveView === 'org'`):
       - Render `<OrgChart root={root} info={info} health={health} />` (full pan/zoom `reports_to` tree with `<OrgBadge />` on tagged cards).

---

## 6. Required Tests

### `crates/desktop/ui/src/components/agents/org-groups.test.ts` (new file)
- `normalizeOrg` & `orgKey` trimming, blank/null/undefined handling.
- `orgError` accepts normal/Unicode/64-char names; rejects control chars (`ERR_ORG_CONTROL_CHARS`) and 65 chars (`ERR_ORG_TOO_LONG`).
- `hasAnyOrg` returns `false` when no agent has `org`, `true` when any local or remote agent has `org`.
- `distinctOrgs` deduplicates case-insensitively (`"gsc"` + `"GSC"` → `["GSC"]`, `"4aDay"` + `"4aday"` → `["4aDay"]`) and sorts alphabetically.
- `groupNodesByOrg`:
  - Trae's scenario: `4aDay` (with `cos-4aday` → `eng-4aday`), `GSC`, and `usage-watch` + `theuth` in final `"Ungrouped"` section.
  - Intra-org nesting (`eng-4aday` depth 1 under `cos-4aday`) vs cross-org manager (`cos-4aday` reports to `theuth`, sits at depth 0 of `4aDay`).
  - Cycle inside an org doesn't infinite-loop.
  - Remote agents group into their matching org alongside local agents.
  - `"Ungrouped"` omitted when every agent (hypothetically) has an `org`.
  - `count` counts all descendants, not only top-level roots.
- `loadCollapsedOrgs` / `saveCollapsedOrgs` / `toggleCollapsedOrg` round-trip and corrupt JSON resilience.

### `crates/desktop/ui/src/components/agents/AgentsView.org.test.tsx` (new file)
Follow `HealthPopover.test.tsx`'s Vitest + React 19 `createRoot` + `QueryClientProvider` + mocked `@tanstack/react-router` pattern:
1. **Zero-org fallback**: when no agent has `org`, `AgentsView` renders NO `[data-org-group]`, NO `"Ungrouped"` text, NO `[data-slot="org-badge"]`, and only 2 toggle buttons (`Org chart`, `List`).
2. **Grouped default on desktop**: when agents have `org: "4aDay"` and `org: "GSC"` plus untagged `theuth` & `usage-watch`, `AgentsView` defaults to `Groups` view, renders 3 sections in order (`4aDay` count `2`, `GSC` count `1`, `Ungrouped` count `2`), and shows `[data-slot="org-badge"]` on tagged cards.
3. **Collapse/expand & persistence**: clicking `[data-org-toggle="4aday"]` flips `aria-expanded` to `"false"`, hides `4aDay`'s cards, persists `["4aday"]` in `localStorage['theuth.agents-org-collapsed']`, and a fresh remount starts with `4aDay` collapsed.
4. **List view & Mobile/iOS viewport**:
   - Switching to `List` renders collapsible table sections with indented intra-org rows.
   - Mounting with `useSidebar: () => ({ isMobile: true })` forces the collapsible grouped table view (even when `VIEW_KEY` is unset) with touch-friendly `[data-org-toggle]` headers that collapse/expand rows.
5. **Org chart view**: switching to `Org chart` renders the pan/zoom tree with `[data-slot="org-badge"]` on tagged cards.

---

## 7. Acceptance Criteria

- [ ] No `TODO: L3-ui-agents-view` stubs remain in `org-groups.ts` or `identity.tsx`.
- [ ] Zero visual/behavioral regression when no agent has `org` (`HealthPopover.test.tsx` assumptions preserved).
- [ ] Exact org casing preserved in headings and badges (`"4aDay"`, not forced uppercase).
- [ ] Collapsible headers have `aria-expanded`, counts, and `min-h-11` mobile touch targets.
- [ ] Only the 9 owned files were created/modified.
