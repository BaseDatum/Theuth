import type { GroupState, Profile } from '@/rpc/bindings/method.agent.input'

/**
 * Pure preview of what an agent's next session gets from `profiles` + `tools_extra` + `never`. It mirrors the engine's
 * resolver (`crates/tools/src/profiles.rs`: `resolve_profiles` and `resolve_for_subject`) so the owner sees the result
 * before saving; the engine resolves it again, from the files on disk, when the session starts. Token sizes are NOT
 * stacked here: the engine measures them per profile, never per stack.
 *
 * The rule, step by step (engine line numbers in parentheses):
 *  0. `profiles` absent/null = Everything: every group Included, every skill, every MCP server; `never` is then
 *     subtracted (`resolve_for_subject`, `None` branch). `profiles: []` is NOT Everything: it is the base tools only.
 *  1. Stacking: per group the MOST permissive state across the profiles wins (Off < OnRequest < Included, `max`);
 *     a group no profile lists is Off. Skills, MCP servers and single tools are the UNION of the profiles; `*` = all.
 *  2. `tools_extra` is added on top: a group entry is raised to Included (whatever the profiles said), `mcp:<server>` /
 *     `mcp:*` adds a server / all servers, anything else is a single tool.
 *  3. `never` wins over everything: a group becomes Off, an `mcp:<server>` is removed (`mcp:*` removes them all),
 *     a single tool is removed, and extra tools of a never group go with it. An extra tool `<server>__<tool>` is MCP: a
 *     never server (or `mcp:*`) blocks it and a never group does not; any other tool the inventory does not know is in
 *     group `other`. The base tool floor (`BASE_TOOLS`) can not be removed by `never`, not by name and not by its group.
 *  Entry kinds (`parse_target_entry`): `cat:<id>`, a known group id or a legacy alias (`CATEGORY_ALIASES`, expands to
 *  several groups) = group, `mcp:*` / `mcp:<server>` = MCP, `tool:<name>` or any other text = single tool.
 */

/**
 * Legacy `cat:<id>` aliases, each expanding to several canonical groups: `CATEGORY_ALIASES` in
 * `crates/tools/src/builtins.rs` (515-543, expanded by `expand_group_entry`, `profiles.rs` 787-799). A live group id wins
 * over an alias, so the engine table's `other` entry (`builtins.rs` 515, groups decks..shares + other) is never reached:
 * `other` is a live group (`builtins.rs` 485) and is left out here. The two entries below migrate no single tools.
 */
export const CATEGORY_ALIASES: Readonly<Record<string, readonly string[]>> = {
  output: ['display', 'apps', 'svg-image', 'media', 'interaction'],
  agents: ['subagents', 'peers', 'roster'],
}

/**
 * The tool floor `never` can not remove: `BASE_TOOLS` in `crates/tools/src/profiles.rs` (28-46). The engine keeps these
 * callable under a never entry for the tool, for its group or for `mcp:*`.
 */
export const BASE_TOOLS: ReadonlySet<string> = new Set([
  'python',
  'todo',
  'set_status',
  'log_describe',
  'log_query',
  'log_read',
  'log_search',
  'ledger',
  'search_web',
  'read_url',
  'load_skill',
  'knowledge_search',
  'knowledge_get',
  'ask_user',
  'show',
])

/** The group of a builtin no inventory lists: `builtins::category_of` falls back to `OTHER` (`builtins.rs` 611-621). */
const OTHER = 'other'

/** One profile as `profiles_list` returns it, reduced to what stacking reads. */
export type StackProfile = {
  name: string
  /** Resolved state per canonical group; a group not listed is Off. */
  groups: Readonly<Record<string, GroupState>>
  skills: readonly string[]
  /** `mcp:<server>` entries or `*`. */
  mcp: readonly string[]
  tools: readonly string[]
}

/** What decided a group's state or put a tool in the result. */
export type Source = { kind: 'profile'; name: string } | { kind: 'extra' } | { kind: 'never' } | { kind: 'everything' }

export type GroupRow = {
  id: string
  state: GroupState
  /** `never` forced it Off (also true when it would have been Off anyway: the owner forbade it). */
  never: boolean
  /** Who decided `state`; empty only for a group nothing turns on. */
  why: Source[]
}

export type StackedTool = { name: string; why: Source[]; /** Removed by `never` (itself, or its group). */ blocked: boolean }

export type Stacked = {
  /** No profiles and no `never`: the agent just runs on Everything, nothing to subtract. */
  everything: boolean
  groups: GroupRow[]
  skills: { all: boolean; names: string[] }
  mcp: { all: boolean; servers: string[]; neverServers: string[]; neverAll: boolean }
  tools: StackedTool[]
  neverTools: string[]
}

export type StackInput = {
  /** `null` = no profiles configured = Everything. `[]` = base tools only. */
  profiles: readonly StackProfile[] | null
  /** Raw `tools_extra` entries. */
  extra: readonly string[]
  /** Raw `never` entries. */
  never: readonly string[]
  /** Canonical group ids in display order; ids seen in profiles or entries and missing here are appended. */
  groupIds: readonly string[]
  /** Installed skill names: a stack whose skills cover all of them reads "all skills" (a `*` profile lists them all). */
  installedSkills?: readonly string[]
  /**
   * The group a tool belongs to, to drop extra tools of a never group. A tool it does not know is in group `other` (as
   * `category_of`); leave it out when the inventory is not loaded, then no extra tool is blocked by its group.
   */
  groupOfTool?: (tool: string) => string | undefined
}

const STATE_RANK: Record<GroupState, number> = { off: 0, on_request: 1, included: 2 }
const CAT = 'cat:'
const MCP = 'mcp:'
const TOOL = 'tool:'

/** The more permissive of two states. */
export const morePermissive = (a: GroupState, b: GroupState): GroupState => (STATE_RANK[a] >= STATE_RANK[b] ? a : b)

export type Entry = { kind: 'group'; id: string; /** The canonical groups a legacy alias expands to; absent for a plain group. */ expands?: readonly string[] } | { kind: 'mcp'; server: string | '*' } | { kind: 'tool'; name: string }

/** How the engine reads one `tools_extra` / `never` entry (`parse_target_entry`). `groupIds` are the canonical group ids. */
export function classifyEntry(raw: string, groupIds: readonly string[]): Entry | null {
  const s = raw.trim()
  if (!s) return null
  if (s.startsWith(CAT)) return groupEntry(s.slice(CAT.length).trim(), groupIds)
  if (s.startsWith(MCP)) {
    const server = s.slice(MCP.length).trim()
    return server ? { kind: 'mcp', server } : null
  }
  if (s.startsWith(TOOL)) {
    const name = s.slice(TOOL.length).trim()
    return name ? { kind: 'tool', name } : null
  }
  return groupIds.includes(s) || Object.hasOwn(CATEGORY_ALIASES, s) ? groupEntry(s, groupIds) : { kind: 'tool', name: s }
}

/** A live group id first, then a legacy alias (`expand_group_entry`); an unknown id stays a group row of its own. */
function groupEntry(id: string, groupIds: readonly string[]): Entry {
  const alias = !groupIds.includes(id) && Object.hasOwn(CATEGORY_ALIASES, id) ? CATEGORY_ALIASES[id] : undefined
  return alias ? { kind: 'group', id, expands: alias } : { kind: 'group', id }
}

const groupsOf = (entries: readonly string[], ids: readonly string[]): string[] =>
  entries.flatMap((e) => {
    const c = classifyEntry(e, ids)
    return c?.kind === 'group' ? (c.expands ?? [c.id]) : []
  })

/**
 * The effective state of every group. Most permissive profile wins, `extra` raises a group to Included, `never` forces
 * it Off. `profiles === null` means Everything (all Included). Group ids no list knows are tolerated: they get a row.
 * Rows keep `ids` order, then the unknown ids in the order first seen.
 */
export function stackStates(profiles: readonly StackProfile[] | null, ids: readonly string[], extra: readonly string[] = [], never: readonly string[] = []): GroupRow[] {
  const extraGroups = new Set(groupsOf(extra, ids))
  const neverGroups = new Set(groupsOf(never, ids))
  const order = [...new Set([...ids, ...(profiles ?? []).flatMap((p) => Object.keys(p.groups)), ...extraGroups, ...neverGroups])]
  return order.map((id): GroupRow => {
    if (neverGroups.has(id)) return { id, state: 'off', never: true, why: [{ kind: 'never' }] }
    if (profiles === null) return { id, state: 'included', never: false, why: [{ kind: 'everything' }] }
    let top: GroupState = 'off'
    for (const p of profiles) top = morePermissive(top, p.groups[id] ?? 'off')
    const deciding: Source[] = top === 'off' ? [] : profiles.filter((p) => (p.groups[id] ?? 'off') === top).map((p) => ({ kind: 'profile', name: p.name }))
    if (extraGroups.has(id)) return { id, state: 'included', never: false, why: top === 'included' ? [...deciding, { kind: 'extra' }] : [{ kind: 'extra' }] }
    return { id, state: top, never: false, why: deciding }
  })
}

const sortedUnique = (xs: Iterable<string>): string[] => [...new Set(xs)].sort((a, b) => a.localeCompare(b))
const bareServer = (m: string): string => (m.startsWith(MCP) ? m.slice(MCP.length).trim() : m.trim())
/** `parse_mcp_prefixed_server`: the `<server>` of `<server>__<tool>`, both parts non-empty. */
const mcpServerOf = (tool: string): string | undefined => {
  const at = tool.indexOf('__')
  return at > 0 && at + 2 < tool.length ? tool.slice(0, at) : undefined
}
const isAllMcp = (m: string): boolean => m.trim() === '*' || m.trim() === `${MCP}*`

/** The whole preview: groups, skills, MCP servers and single tools. See the rule at the top of this file. */
export function stackLoadout(input: StackInput): Stacked {
  const { profiles, extra, never, groupIds, installedSkills = [], groupOfTool } = input
  const everything = profiles === null && never.every((n) => !n.trim())
  const groups = stackStates(profiles, groupIds, extra, never)
  const neverGroups = new Set(groups.filter((g) => g.never).map((g) => g.id))
  const extraEntries = extra.map((e) => classifyEntry(e, groupIds)).filter((e): e is Entry => e !== null)
  const neverEntries = never.map((e) => classifyEntry(e, groupIds)).filter((e): e is Entry => e !== null)

  // Skills: union, `*` = all. A profile stored as `*` lists every installed skill, so covering them all reads as all.
  const names = new Set((profiles ?? []).flatMap((p) => p.skills))
  const covers = installedSkills.length > 0 && installedSkills.every((n) => names.has(n))
  const skills = profiles === null ? { all: true, names: [] } : { all: names.has('*') || covers, names: sortedUnique([...names].filter((n) => n !== '*')) }

  // MCP: union of the profiles and `mcp:` extras, minus `never` (`mcp:*` removes every server).
  const neverAll = neverEntries.some((e) => e.kind === 'mcp' && e.server === '*')
  const neverServers = sortedUnique(neverEntries.flatMap((e) => (e.kind === 'mcp' && e.server !== '*' ? [e.server] : [])))
  let allMcp = profiles === null || (profiles ?? []).some((p) => p.mcp.some(isAllMcp)) || extraEntries.some((e) => e.kind === 'mcp' && e.server === '*')
  const servers = new Set([
    ...(profiles ?? []).flatMap((p) => p.mcp.filter((m) => !isAllMcp(m)).map(bareServer)),
    ...extraEntries.flatMap((e) => (e.kind === 'mcp' && e.server !== '*' ? [e.server] : [])),
  ])
  let shown = sortedUnique([...servers].filter((s) => !neverServers.includes(s)))
  if (neverAll) {
    allMcp = false
    shown = []
  }
  const mcp = { all: allMcp, servers: shown, neverServers, neverAll }

  // Single tools: profiles' `tools` and `tools_extra`, each kept with its source; `never` marks them blocked.
  const neverTools = sortedUnique(neverEntries.flatMap((e) => (e.kind === 'tool' && !BASE_TOOLS.has(e.name) ? [e.name] : [])))
  const tools = new Map<string, Source[]>()
  const add = (name: string, why: Source) => tools.set(name, [...(tools.get(name) ?? []), why])
  for (const p of profiles ?? []) for (const t of p.tools) if (t.trim()) add(t.trim(), { kind: 'profile', name: p.name })
  for (const e of extraEntries) if (e.kind === 'tool') add(e.name, { kind: 'extra' })
  // Engine order (`resolve_profiles`, extra_tools.retain): base floor, never tool, then `<server>__<tool>` by its server
  // alone, else the group `category_of` gives (unknown = `other`).
  const isBlocked = (name: string): boolean => {
    if (BASE_TOOLS.has(name)) return false
    if (neverTools.includes(name)) return true
    const server = mcpServerOf(name)
    if (server !== undefined) return neverAll || neverServers.includes(bareServer(server))
    return groupOfTool !== undefined && neverGroups.has(groupOfTool(name) ?? OTHER)
  }
  const stackedTools = [...tools]
    .map(([name, why]): StackedTool => ({ name, why, blocked: isBlocked(name) }))
    .sort((a, b) => a.name.localeCompare(b.name))

  // Engine: with no profiles and nothing in `never` the session is simply Everything and extras are not read.
  return { everything, groups, skills, mcp, tools: everything ? [] : stackedTools, neverTools }
}

/** Extra provenance for a group row: what `never` overrode, or what `extra` raised from a lower state. */
export type GroupSourceDetail = {
  overriddenByNever: Source[]
  raisedFrom: { state: GroupState; sources: Source[] } | null
}

/**
 * Compute per-group override/raise details for `extra` and `never` without altering `GroupRow`'s wire-mirrored shape.
 */
export function groupSourceDetail(
  id: string,
  profiles: readonly StackProfile[] | null,
  extra: readonly string[],
  never: readonly string[],
  ids: readonly string[],
): GroupSourceDetail {
  const extraGroups = new Set(groupsOf(extra, ids))
  const neverGroups = new Set(groupsOf(never, ids))
  const hasExtra = extraGroups.has(id)
  if (neverGroups.has(id)) {
    if (profiles === null) return { overriddenByNever: [{ kind: 'everything' }], raisedFrom: null }
    let top: GroupState = 'off'
    for (const p of profiles) top = morePermissive(top, p.groups[id] ?? 'off')
    const fromProfiles: Source[] = top === 'off' ? [] : profiles.filter((p) => (p.groups[id] ?? 'off') === top).map((p) => ({ kind: 'profile', name: p.name }))
    const overridden: Source[] = hasExtra ? [...fromProfiles, { kind: 'extra' }] : fromProfiles
    return { overriddenByNever: overridden, raisedFrom: null }
  }
  if (hasExtra && profiles !== null) {
    let top: GroupState = 'off'
    for (const p of profiles) top = morePermissive(top, p.groups[id] ?? 'off')
    if (top === 'on_request') {
      const sources: Source[] = profiles.filter((p) => (p.groups[id] ?? 'off') === 'on_request').map((p) => ({ kind: 'profile', name: p.name }))
      return { overriddenByNever: [], raisedFrom: { state: 'on_request', sources } }
    }
  }
  return { overriddenByNever: [], raisedFrom: null }
}

export type StackMeasurePlan = {
  base: Profile
  /** Merged chosen profiles (before `extra`, respecting representable `never` rules); `null` for Everything or base-only. */
  profilesOnly: Profile | null
  /** Merged chosen profiles + `extra` (respecting representable `never` rules); `null` when no extras apply. */
  withExtras: Profile | null
  /** When `profiles === null` and `never` has entries: Everything minus `never` groups/MCP where representable. */
  everythingCut: Profile | null
  /** True when `never` includes single tools or per-server MCP exclusions under `*` that `Profile` cannot express. */
  hasUnmeasuredNever: boolean
}

function toProfilePayload(name: string, s: Stacked): Profile {
  const groups: Record<string, GroupState> = {}
  for (const g of s.groups) if (g.state !== 'off') groups[g.id] = g.state
  const skills = s.skills.all ? ['*'] : [...s.skills.names]
  const mcp = s.mcp.neverAll ? [] : s.mcp.all ? ['*'] : s.mcp.servers.map((srv) => `${MCP}${srv}`)
  const tools = s.tools.filter((t) => !t.blocked).map((t) => t.name)
  return { name, description: null, groups, skills, mcp, tools }
}

/**
 * Build the exact `Profile` payloads needed to measure Base, Profiles, and Extras against Everything via `profile_measure`.
 * Every number displayed comes from the engine's assembled-request measurement, never estimated in the UI.
 */
export function buildStackMeasurePlan(input: StackInput): StackMeasurePlan {
  const base: Profile = { name: 'base', description: null, groups: {}, skills: [], mcp: [], tools: [] }
  const full = stackLoadout(input)
  const hasUnmeasuredNever =
    full.neverTools.length > 0 || (full.mcp.all && full.mcp.neverServers.length > 0)

  if (input.profiles === null) {
    const everythingCut = full.everything ? null : toProfilePayload('everything-cut', full)
    return { base, profilesOnly: null, withExtras: null, everythingCut, hasUnmeasuredNever }
  }

  const profilesStacked = stackLoadout({ ...input, extra: [] })
  const profilesPayload = toProfilePayload('profiles', profilesStacked)
  const isBaseOnly =
    Object.keys(profilesPayload.groups ?? {}).length === 0 &&
    (profilesPayload.skills?.length ?? 0) === 0 &&
    (profilesPayload.mcp?.length ?? 0) === 0 &&
    (profilesPayload.tools?.length ?? 0) === 0
  const profilesOnly = isBaseOnly ? null : profilesPayload

  const withExtrasPayload = toProfilePayload('with-extras', full)
  const extrasChanged = JSON.stringify({ ...withExtrasPayload, name: '' }) !== JSON.stringify({ ...profilesPayload, name: '' })
  const withExtras = extrasChanged ? withExtrasPayload : null

  return { base, profilesOnly, withExtras, everythingCut: null, hasUnmeasuredNever }
}
