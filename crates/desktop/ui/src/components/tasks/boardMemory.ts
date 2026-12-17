// 118: what the Tasks board remembers between visits. Filters per device (localStorage; the URL stays the source of
// truth while the board is open), the horizontal position and the last opened card per window (module memory, gone
// on reload). Pure functions, no React, so the rules are unit-tested in node.

import type { Priority, Task, TaskState } from "@/rpc/bindings/method.roster.output"
import { PRIORITIES, STATES, needsYou, ownerText } from './helpers'
import { onMachine } from './home'

/** Board filters live in the URL so a board survives reload and can be linked. `project: ''` = all projects. */
export type BoardView = 'items' | 'board' | 'list'
export type BoardSearch = {
  project?: string
  engine?: string
  machine?: string
  cancelled?: boolean
  view?: BoardView
  /**
   * Filters that SELECT WHAT TO SHOW, all dropped when empty (= everything): the states to show, the owners to show
   * ('user' / 'agent:<name>', as `ownerText` writes them), the projects to show (only while the view spans projects).
   */
  states?: TaskState[]
  owners?: string[]
  projects?: string[]
  /** Item scope/filter (item UUID or key, e.g. from `theuth://items/<id>` or `?item=<id>`). */
  item?: string
  /** Show only blocked tasks (state `blocked` or waiting on an open blocker). */
  blocked?: true
  /** 242 filters, all dropped when empty: hide tasks with open blockers, title text, priorities to keep, what the queue counts. */
  unblocked?: true
  q?: string
  prio?: Priority[]
  needsYou?: true
}

const CANONICAL_BOARD_KEYS = new Set<string>([
  'project',
  'engine',
  'machine',
  'cancelled',
  'view',
  'states',
  'owners',
  'projects',
  'item',
  'blocked',
  'unblocked',
  'q',
  'prio',
  'needsYou',
])

const ALIAS_BOARD_KEYS = new Set<string>([
  'state',
  'hide',
  'owner',
  'agent',
  'include-done',
  'include_done',
  'includeDone',
  'include-cancelled',
  'include_cancelled',
  'includeCancelled',
])

const OPEN_STATES: readonly TaskState[] = ['backlog', 'todo', 'doing', 'review', 'blocked']

/** Parse a boolean query flag (`true`/`false`/`1`/`0`, or their string forms). */
function parseBoolFlag(v: unknown): boolean | undefined {
  if (v === true || v === 1) return true
  if (v === false || v === 0) return false
  if (typeof v === 'string') {
    const lower = v.trim().toLowerCase()
    if (lower === 'true' || lower === '1') return true
    if (lower === 'false' || lower === '0') return false
  }
  return undefined
}

/** Split a string or string array (with optional comma-separated entries) into trimmed non-empty tokens. */
function splitList(v: unknown): string[] {
  if (typeof v === 'string') {
    return v
      .split(',')
      .map((x) => x.trim())
      .filter((x) => x !== '')
  }
  if (Array.isArray(v)) {
    const out: string[] = []
    for (const entry of v) {
      if (typeof entry !== 'string') continue
      for (const part of entry.split(',')) {
        const trimmed = part.trim()
        if (trimmed !== '') out.push(trimmed)
      }
    }
    return out
  }
  return []
}

/** Normalize an `owner` deep-link value into `ownerText` format (`user`, `system`, `agent:<name>`). */
function normalizeOwner(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  const lower = trimmed.toLowerCase()
  if (lower === 'user' || lower === 'you' || lower === 'me') return 'user'
  if (lower === 'system') return 'system'
  if (trimmed.startsWith('agent:')) {
    const name = trimmed.slice(6).trim()
    return name ? `agent:${name}` : null
  }
  return `agent:${trimmed}`
}

/** The members of `all` named in `v` (an array), once each, in `all`'s order; undefined when none, so the key is dropped. */
const known = <T extends string>(v: unknown, all: readonly T[]): T[] | undefined => {
  if (!Array.isArray(v)) return undefined
  const kept = all.filter((x) => v.includes(x))
  return kept.length > 0 ? kept : undefined
}
/** Title search text: trimmed, undefined when blank. A number is a hand-typed `?q=404` the router parsed as JSON. */
const text = (v: unknown): string | undefined => {
  const t = (typeof v === 'number' ? String(v) : typeof v === 'string' ? v : '').trim()
  return t === '' ? undefined : t
}

/** Non-empty strings of `v` (an array) followed by `extra` (string) and normalized `owner` deep-link values, once each. */
const ownerNames = (v: unknown, extra: unknown, ownerParam: unknown): string[] | undefined => {
  const explicit = [
    ...(Array.isArray(v) ? v : []),
    ...(typeof extra === 'string' ? [extra] : []),
  ].filter((x): x is string => typeof x === 'string' && x !== '')
  const normalized = splitList(ownerParam)
    .map(normalizeOwner)
    .filter((x): x is string => x !== null)
  const all = [...explicit, ...normalized]
  return all.length > 0 ? [...new Set(all)] : undefined
}

/** Non-empty strings of `v` (an array), once each, in order; undefined when none, so the key is dropped. */
const names = (v: unknown, extra: unknown): string[] | undefined => {
  const all = [...(Array.isArray(v) ? v : []), ...(typeof extra === 'string' ? [extra] : [])].filter((x): x is string => typeof x === 'string' && x !== '')
  return all.length > 0 ? [...new Set(all)] : undefined
}

/**
 * The states to show. `states`, repeated/comma-separated `state=`, legacy `hide=`, and `include-done`/`include-cancelled`
 * all compose into the single canonical `states` list in column order.
 */
function shownStates(
  s: Record<string, unknown>,
  includeDone: boolean | undefined,
  includeCancelled: boolean | undefined,
  cancelledOn: boolean,
): TaskState[] | undefined {
  const fromStates = Array.isArray(s.states) ? s.states : []
  const fromState = splitList(s.state).map((x) => x.toLowerCase())
  const shown = known([...fromStates, ...fromState], STATES)
  const hidden = known(s.hide, STATES)
  const rest = hidden && hidden.length < STATES.length ? STATES.filter((x) => !hidden.includes(x)) : undefined
  let result = shown && rest ? shown.filter((x) => rest.includes(x)) : (shown ?? rest)

  if (includeDone === false) {
    result = result
      ? result.filter((x) => x !== 'done')
      : [...OPEN_STATES, ...(cancelledOn ? (['cancelled'] as const) : [])]
  } else if (includeDone === true && result && !result.includes('done')) {
    result = STATES.filter((x) => result!.includes(x) || x === 'done')
  }

  if (includeCancelled === true && result && !result.includes('cancelled')) {
    result = STATES.filter((x) => result!.includes(x) || x === 'cancelled')
  } else if (includeCancelled === false && result) {
    result = result.filter((x) => x !== 'cancelled')
  }

  return result && result.length > 0 ? result : undefined
}

export type ParseBoardSearchOptions = {
  /** Keep unknown query params in the returned search (and warn via `console.warn`). Defaults to `true` for route URLs. */
  preserveUnknown?: boolean
}

/**
 * The one set of rules behind the route's `validateSearch` and `recallBoard`: known keys, no empty node/owner/project,
 * real states. Deep-link aliases (`state`, `owner`, `blocked`, `include-done`, `include-cancelled`, plus legacy `agent`
 * and `hide`) map into the canonical filter model. Unknown query params are warned and preserved in the URL unless
 * `preserveUnknown: false` (storage recall).
 */
export function parseBoardSearch(s: Record<string, unknown>, opts: ParseBoardSearchOptions = {}): BoardSearch {
  const preserveUnknown = opts.preserveUnknown ?? true
  const includeDone = parseBoolFlag(s['include-done'] ?? s.include_done ?? s.includeDone)
  const includeCancelled = parseBoolFlag(s['include-cancelled'] ?? s.include_cancelled ?? s.includeCancelled)
  const cancelledOn = includeCancelled !== undefined ? includeCancelled : s.cancelled === true
  const states = shownStates(s, includeDone, includeCancelled, cancelledOn)
  const owners = ownerNames(s.owners, s.agent, s.owner)
  const projects = names(s.projects, undefined)
  const item = text(s.item)
  const blockedParam = parseBoolFlag(s.blocked)
  const blocked = blockedParam === true ? (true as const) : undefined
  const unblocked = blockedParam === false ? (true as const) : blocked ? undefined : s.unblocked === true ? (true as const) : undefined
  const q = text(s.q)
  const prio = known(s.prio, PRIORITIES)

  const out: Record<string, unknown> = {
    ...(typeof s.project === 'string' && { project: s.project }),
    ...(typeof s.engine === 'string' && s.engine !== '' && { engine: s.engine }),
    ...(typeof s.machine === 'string' && s.machine !== '' && { machine: s.machine }),
    ...(cancelledOn && { cancelled: true }),
    ...((s.view === 'items' || s.view === 'board' || s.view === 'list') && { view: s.view }),
    ...(states && { states }),
    ...(owners && { owners }),
    ...(projects && { projects }),
    ...(item && { item }),
    ...(blocked && { blocked }),
    ...(unblocked && { unblocked }),
    ...(q && { q }),
    ...(prio && { prio }),
    ...(s.needsYou === true && { needsYou: true as const }),
  }

  if (preserveUnknown) {
    for (const [k, v] of Object.entries(s)) {
      if (v === undefined || CANONICAL_BOARD_KEYS.has(k) || ALIAS_BOARD_KEYS.has(k)) continue
      console.warn(`[tasks] Unknown query param "${k}" on /tasks; keeping it in the URL.`, v)
      out[k] = v
    }
  }

  return out as BoardSearch
}

/** The filter fields a preset owns; `q` and `item` are not presets. */
type FilterFields = Pick<BoardSearch, 'states' | 'blocked' | 'unblocked' | 'prio' | 'needsYou'>
export type PresetId = 'active' | 'not-blocked' | 'needs-you'
export const PRESETS: readonly { id: PresetId; label: string; fields: FilterFields }[] = [
  // todo, doing, review: everything that is neither parked, finished nor stuck.
  { id: 'active', label: 'Active', fields: { states: ['todo', 'doing', 'review'] } },
  { id: 'not-blocked', label: 'Not blocked', fields: { states: ['backlog', 'todo', 'doing', 'review', 'done', 'cancelled'], unblocked: true } },
  // The queue's own predicate (`needsYou`, helpers.ts) cannot be said as states/prio, so it has its flag.
  { id: 'needs-you', label: 'Needs you', fields: { needsYou: true } },
]

const key = (f: FilterFields) => JSON.stringify([[...(f.states ?? [])].sort(), !!f.blocked, !!f.unblocked, [...(f.prio ?? [])].sort(), !!f.needsYou])
const sameFields = (a: FilterFields, b: FilterFields): boolean => key(a) === key(b)

/** `search` with the preset's filter fields in place of its own (the other filters, `q` included, stay). */
export function applyPreset(search: BoardSearch, id: PresetId): BoardSearch {
  const { states: _s, blocked: _b, unblocked: _u, prio: _p, needsYou: _n, ...rest } = search
  return { ...rest, ...PRESETS.find((p) => p.id === id)?.fields }
}

/** The preset whose fields the search carries exactly (and no other filter field), else null. */
export const activePreset = (search: BoardSearch): PresetId | null => PRESETS.find((p) => sameFields(p.fields, search))?.id ?? null

/** How many chips the filters make: one each for the states, owners, projects, item, blocked, unblocked, text, priorities, needs-you. */
export const filterCount = (s: BoardSearch): number =>
  (s.states ? 1 : 0) +
  (s.owners ? 1 : 0) +
  (s.projects ? 1 : 0) +
  (s.item ? 1 : 0) +
  (s.blocked ? 1 : 0) +
  (s.unblocked ? 1 : 0) +
  (s.q ? 1 : 0) +
  (s.prio ? 1 : 0) +
  (s.needsYou ? 1 : 0)

/**
 * The tasks the bar's scope lets through (machine, the Cancelled switch): the "M" of "N of M". The engine already
 * narrowed engine/project; the machine and the switch are applied here so one array is the truth for both views.
 * The Cancelled switch comes first: `states` holding 'cancelled' does not show cancelled tasks while it is off.
 */
export const applyBaseFilters = (tasks: readonly Task[], s: BoardSearch): Task[] =>
  tasks.filter(
    (t) =>
      onMachine(t, s.machine) &&
      (s.cancelled === true || t.state !== 'cancelled'),
  )

/**
 * What the engine's `closed_task` (ledger.rs) accepts as a task id: `Uuid::parse_str` (uuid 1.x) takes the hyphenated
 * 8-4-4-4-12 form (either case), the 32-hex simple form and the `{…}` braced form (the `urn:uuid:` form has a ':' and
 * is open before parsing is tried). Task ids are minted hyphenated, so the other two forms never name a stored task.
 */
const UUID_RE = /^(?:[0-9a-f]{32}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\{[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\})$/i

/**
 * Whether `t` has a blocker that still holds, as the engine's ledger decides it (`any_open`/`closed_task`): a blocker
 * is closed only when it contains no ':' AND parses as a UUID AND that task is done/cancelled or gone; everything else
 * is open: `person:`/`decision:` refs, free text from `blocked {on}`, the harness's `no continuation`. `byId` must be
 * the FULL task map, not the filtered rows, so a blocker the bar hides still blocks; a UUID missing from it is a
 * deleted task, hence closed (the engine's `is_none_or`). The engine does not consult `resolved_blockers` here, nor
 * does it prune closed or deleted blockers from `blockers`, so the raw list is no answer either.
 */
export function hasOpenBlocker(t: Task, byId: ReadonlyMap<string, Task>): boolean {
  return t.blockers.some((b) => {
    if (b.includes(':') || !UUID_RE.test(b)) return true
    const blocker = byId.get(b)
    return blocker !== undefined && blocker.state !== 'done' && blocker.state !== 'cancelled'
  })
}

/** Whether `t` is blocked: either in state `blocked`, or an open task waiting on an open blocker. */
export function isBlockedTask(t: Task, byId: ReadonlyMap<string, Task>): boolean {
  return t.state === 'blocked' || (t.state !== 'done' && t.state !== 'cancelled' && hasOpenBlocker(t, byId))
}

/** The filters on top of `applyBaseFilters`: the states, owners, projects, item, blocked, then the 242 ones. `byId`: every task, for `hasOpenBlocker`. */
export function applyFilters(tasks: readonly Task[], s: BoardSearch, byId: ReadonlyMap<string, Task>, resolvedItemId?: string): Task[] {
  const q = s.q?.trim().toLowerCase()
  return applyBaseFilters(tasks, s).filter(
    (t) =>
      (!s.states || s.states.includes(t.state)) &&
      (!s.owners || s.owners.includes(ownerText(t.owner))) &&
      (!s.projects || s.projects.includes(t.project ?? '')) &&
      (!s.item || t.item === s.item || (resolvedItemId !== undefined && t.item === resolvedItemId)) &&
      (!s.blocked || isBlockedTask(t, byId)) &&
      !(s.unblocked && hasOpenBlocker(t, byId)) &&
      (!q || t.title.toLowerCase().includes(q) || (t.key !== null && t.key !== undefined && t.key.toLowerCase().includes(q))) &&
      (!s.prio || s.prio.includes(t.priority)) &&
      (!s.needsYou || needsYou(t)),
  )
}

/**
 * Items, board or list: the URL's choice, else the remembered one, else items on every device (the owner's ruling: the
 * page opens on items on a phone and a desktop alike). Only an explicit toggle is remembered, and a device that already
 * remembers `board` or `list` keeps it.
 */
export const resolveView = (search: BoardSearch, recalled: BoardSearch): BoardView => search.view ?? recalled.view ?? 'items'

export const BOARD_KEY = 'theuth_tasks_board'

/** Storage key scoped by Space id (`main` / omitted keeps `BOARD_KEY` so existing devices stay compatible). */
export const boardStorageKey = (spaceId?: string | null): string =>
  spaceId && spaceId !== 'main' ? `${BOARD_KEY}:${spaceId}` : BOARD_KEY

/** The slice of Web Storage the board uses; tests pass a Map-backed one. */
export type BoardStore = { getItem(key: string): string | null; setItem(key: string, value: string): void }

const device = (): BoardStore | null => {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

/** Keep only canonical `BoardSearch` fields when persisting to localStorage (unknown URL params stay in the URL, not storage). */
function canonicalOnly(search: BoardSearch): BoardSearch {
  const clean: Record<string, unknown> = {}
  for (const [k, v] of Object.entries(search)) {
    if (CANONICAL_BOARD_KEYS.has(k) && v !== undefined) clean[k] = v
  }
  return clean as BoardSearch
}

/** Keep the board's RAW URL search per Space: `{}` is a legitimate "no filters" and a never-picked project stays "first project". */
export function rememberBoard(search: BoardSearch, storage = device(), spaceId?: string | null): void {
  try {
    storage?.setItem(boardStorageKey(spaceId), JSON.stringify(canonicalOnly(search)))
  } catch {
    // Private mode or a full quota: the board simply forgets.
  }
}

/** The remembered filters for `spaceId`, re-validated by `parseBoardSearch`; `{}` for anything missing or unreadable. */
export function recallBoard(storage = device(), spaceId?: string | null): BoardSearch {
  try {
    const raw = storage?.getItem(boardStorageKey(spaceId))
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    return parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)
      ? parseBoardSearch(parsed as Record<string, unknown>, { preserveUnknown: false })
      : {}
  } catch {
    return {}
  }
}

/** The router's `beforeLoad` cause: a new match, the same match with other search/params, or a hover preload. */
export type EntryCause = 'preload' | 'enter' | 'stay'

/**
 * Where a bare entry to `/tasks` should land: the remembered filters when the board is being ENTERED with no search
 * of its own and there is something to restore; otherwise nowhere. Explicit entries (AgentDetail's `agent`, the Hud's
 * `state`) keep their search, in-place filter edits (`stay`) never snap back — clearing the last filter is `{}` with
 * `stay` — and preloads do not redirect. When `allowedProjects` is supplied (a non-Main Space), a remembered `project`
 * outside that Space is dropped so switching Spaces never redirects to a globally remembered project.
 */
export function boardEntryRedirect(
  cause: EntryCause,
  search: BoardSearch,
  remembered: BoardSearch,
  allowedProjects?: readonly string[] | null,
): BoardSearch | null {
  if (cause !== 'enter' || Object.keys(search).length > 0) return null
  const sanitized: BoardSearch = { ...remembered }
  if (
    allowedProjects !== undefined &&
    allowedProjects !== null &&
    sanitized.project &&
    !allowedProjects.includes(sanitized.project)
  ) {
    delete sanitized.project
  }
  return Object.keys(sanitized).length > 0 ? sanitized : null
}

// Per window, never persisted: a reload or a new window starts at the left like any fresh visit.
const boardScroll: { left: number } = { left: 0 }
let lastOpenedTask: string | null = null

export const rememberBoardScroll = (left: number): void => {
  boardScroll.left = left
}
export const recallBoardScroll = (): number => boardScroll.left
export const rememberOpenedTask = (id: string): void => {
  lastOpenedTask = id
}
/** The task page the user came from, once: the board reads it on its first render and the memory is cleared. */
export function takeOpenedTask(): string | null {
  const id = lastOpenedTask
  lastOpenedTask = null
  return id
}
