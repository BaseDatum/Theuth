// Design 248: pure model helpers for the three-lane, effort-grouped Attention Inbox —
// lane classification (reading engine `lane` with pre-P2 fallback), effort & asker grouping
// that preserves engine order (§3.4), printed order rule, digest aggregation, search (`kind:`),
// selection, keyboard navigation, bulk targets/outcomes, `AttentionChanged` patch, and pointers.
// No React, no fetches.

import type {
  AttentionAsker,
  AttentionEffort,
  AttentionItem,
  AttentionLane,
  AttentionOutcome,
  AttentionResolution,
  ItemOutcome,
  Pointer,
  WaitingAgent,
} from '@/rpc/bindings/method.roster.output'
import type { AttentionTarget } from '@/rpc/bindings/method.roster.input'
import type { AttentionChanged } from '@/rpc/bindings/event.roster_2eattention.output'
import { activeLenses, inLens, type Lens, MAIN_ID } from '@/lib/lens'
import { itemLabel } from './labels'

export type GroupingMode = 'effort' | 'asker' | 'flat'

export const GROUPINGS: readonly { key: GroupingMode; label: string }[] = [
  { key: 'effort', label: 'By effort' },
  { key: 'asker', label: 'By asker' },
  { key: 'flat', label: 'Oldest first' },
]

/** Printed on screen under the grouping control (Design 248 §3.3–§3.4). */
export const ORDER_RULE: Record<GroupingMode, string> = {
  effort: 'Efforts with more agents waiting first, then the longest wait. Inside an effort, longest wait first.',
  asker: 'Grouped by asking agent. Askers waiting longest first; inside each asker, longest wait first.',
  flat: 'Oldest waiting request first within each lane.',
}

export type ProjectFilter = { type: 'all' } | { type: 'none' } | { type: 'project'; name: string }
export type SpaceFilter = { type: 'all' } | { type: 'space'; id: string }
/** Used by the standalone Activity graph (`graph/Region.tsx`, `graph/Window.tsx`). */
export type SubtreeFilter = { session: string; label: string; ids: ReadonlySet<string> }
export type ListFilter = { project: ProjectFilter; space?: SpaceFilter; query: string }

/** Every project, every space, no query. Inbox is never scoped by default. */
export const EMPTY_FILTER: ListFilter = { project: { type: 'all' }, space: { type: 'all' }, query: '' }

const pathOf = (item: AttentionItem): readonly string[] => item.path ?? []
const projectOf = (item: AttentionItem): string | null => item.effort?.project ?? item.project ?? null

/** Deterministic hue slot (`0..10`) matching Rust `score::effort_hue` (FNV-1a 32-bit % 10). */
export function effortHue(id: string): number {
  let h = 0x811c9dc5
  for (let i = 0; i < id.length; i++) {
    h ^= id.charCodeAt(i)
    h = Math.imul(h, 0x01000193) >>> 0
  }
  return h % 10
}

/**
 * Design 248 §3.1: which lane an item belongs to.
 * Reads the engine's `item.lane` directly; falls back to kind/id rules ONLY for pre-P2 items lacking `lane`.
 */
export function laneOf(item: AttentionItem): AttentionLane {
  if (item.lane === 'stopped' || item.lane === 'when_you_can' || item.lane === 'digest') return item.lane
  switch (item.kind) {
    case 'approval':
    case 'ask':
    case 'decision':
    case 'secret':
    case 'handoff':
    case 'contact_first':
      return 'stopped'
    case 'resume':
      return item.id.startsWith('resume:boot:') || item.detail !== null ? 'digest' : 'stopped'
    case 'blocked':
      return item.id.startsWith('autoresearch:launch:') ? 'stopped' : 'when_you_can'
    case 'home':
    case 'node':
      return item.id.startsWith('node:') && item.kind === 'home' ? 'stopped' : 'when_you_can'
    case 'review':
    case 'hire':
    case 'contact_mail':
      return 'when_you_can'
    case 'budget':
      if (item.id.startsWith('guardrail:') || item.id.startsWith('watchdog:')) return 'digest'
      if (item.id.startsWith('limit:')) return 'when_you_can'
      return item.detail?.includes('paused') ? 'when_you_can' : 'digest'
    case 'plugin':
      return item.id.startsWith('plugin-notify:') ? 'digest' : 'when_you_can'
    case 'mail':
      return 'when_you_can'
    case 'finished':
      return item.stop?.outcome === 'failed' || item.stop?.outcome === 'timed_out' ? 'when_you_can' : 'digest'
    case 'show':
    case 'web_view':
    case 'double':
    default:
      return 'digest'
  }
}

/** Count of items in lane 1 (`stopped`) — what the sidebar badge and status bar count (D3). */
export function lane1Count(items: readonly AttentionItem[] | undefined): number {
  if (!items) return 0
  let n = 0
  for (const item of items) if (laneOf(item) === 'stopped') n++
  return n
}

/** Read engine `effort`, with a graceful fallback only when an older engine omitted it. */
export function effortOf(item: AttentionItem): AttentionEffort {
  if (item.effort) return item.effort
  const project = item.project ?? null
  if (item.agent) {
    const id = `desk:${item.agent}`
    return { id, name: `${item.agent} desk`, kind: 'desk', project, hue: effortHue(id) }
  }
  if (item.root_session) {
    const id = `root:${item.root_session}`
    const name = pathOf(item)[0] || item.title
    return { id, name, kind: 'root', project, hue: effortHue(id) }
  }
  const id = item.task ? `item:${item.task}` : `root:${item.id}`
  return { id, name: item.title, kind: 'root', project, hue: effortHue(id) }
}

/** Read engine `asker`, with a graceful fallback only when an older engine omitted it. */
export function askerOf(item: AttentionItem): AttentionAsker {
  if (item.asker) return item.asker
  const role = pathOf(item).at(-1) || item.agent || item.title
  return {
    session: item.session ?? null,
    role,
    harness: null,
    mission: item.context?.request ?? null,
    status: null,
    todo: null,
  }
}

/** Plain-language ask line from the engine (`item.ask_line`), falling back to `item.title`. */
export function askLineOf(item: AttentionItem): string {
  const line = item.ask_line?.trim()
  return line && line.length > 0 ? line : item.title
}

/** Engine-supplied selectable outcomes and their consequences (empty when none supplied). */
export function outcomesOf(item: AttentionItem): readonly ItemOutcome[] {
  return item.outcomes ?? []
}

/** Engine-supplied agents waiting behind this item. */
export function waitingBehindOf(item: AttentionItem): readonly WaitingAgent[] {
  return item.waiting_behind ?? []
}

/** Effective wait start timestamp in ms (matches Rust `score::wait_since`). */
export function waitSinceMs(item: AttentionItem): number {
  return item.waiting_since_ms ?? item.at_ms
}

/** Format an elapsed wait duration concisely (`< 1 min`, `11 min`, `2 h`, `1 d`). */
export function formatWaitSpan(ms: number): string {
  const mins = Math.floor(Math.max(0, ms) / 60_000)
  if (mins < 1) return '< 1 min'
  if (mins < 60) return `${mins} min`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours} h`
  return `${Math.floor(hours / 24)} d`
}

/** Compact age label for mobile / tight rows (`11m`, `2h`, `1d`). */
export function formatWaitCompact(ms: number): string {
  const mins = Math.floor(Math.max(0, ms) / 60_000)
  if (mins < 1) return '<1m'
  if (mins < 60) return `${mins}m`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours}h`
  return `${Math.floor(hours / 24)}d`
}

/** Summary numbers for the Inbox header (`N stopped on you · M agents waiting · longest X min`). */
export function lane1Stats(
  items: readonly AttentionItem[],
  now: number,
): { stopped: number; agentsWaiting: number; longestWaitMs: number | null } {
  const stoppedItems = items.filter((i) => laneOf(i) === 'stopped')
  if (stoppedItems.length === 0) return { stopped: 0, agentsWaiting: 0, longestWaitMs: null }
  const agents = new Set<string>()
  let longest = 0
  for (const item of stoppedItems) {
    const asker = askerOf(item)
    agents.add(asker.session || item.session || `role:${asker.role}:${item.id}`)
    for (const w of waitingBehindOf(item)) agents.add(w.session || `role:${w.role}`)
    // If engine only populated numeric `blocks` (pre-P2 fixture), account for unnamed waiters.
    if (waitingBehindOf(item).length === 0 && (item.blocks ?? 0) > 0) {
      for (let k = 0; k < item.blocks; k++) agents.add(`block:${item.id}:${k}`)
    }
    const elapsed = Math.max(0, now - waitSinceMs(item))
    if (elapsed > longest) longest = elapsed
  }
  return { stopped: stoppedItems.length, agentsWaiting: agents.size, longestWaitMs: longest }
}

/** Owner-rooted chain segments for an effort (`['you', ...]`): deduplicates adjacent names. */
export function effortChain(items: readonly AttentionItem[], effort: AttentionEffort): string[] {
  const segs: string[] = ['you']
  const push = (s: string | null | undefined) => {
    const clean = s?.trim()
    if (!clean) return
    if (segs.at(-1)?.toLowerCase() === clean.toLowerCase()) return
    segs.push(clean)
  }
  const first = items[0]
  if (first) {
    const path = pathOf(first)
    if (path.length > 0) {
      // Root → parent (exclude leaf asker if deeper than 1 so the header names the chain above the askers).
      const chainParts = path.length > 1 ? path.slice(0, -1) : path
      for (const p of chainParts) push(p)
    } else if (first.agent) {
      push(first.agent)
    }
  }
  if (segs.length === 1) push(effort.name)
  return segs
}

/** Lowercased haystack across engine identity, effort, ask, tool, task, project, path and kind label. */
export function searchText(item: AttentionItem): string {
  const effort = effortOf(item)
  const asker = askerOf(item)
  return [
    askLineOf(item),
    item.title,
    item.detail,
    asker.role,
    asker.harness,
    asker.mission,
    asker.status,
    effort.name,
    effort.project,
    item.agent,
    item.tool,
    item.task,
    item.task_key,
    projectOf(item),
    pathOf(item).join(' '),
    item.summary,
    itemLabel(item),
    item.kind,
    item.session?.slice(0, 8),
    ...waitingBehindOf(item).map((w) => w.role),
  ]
    .filter((x): x is string => typeof x === 'string' && x !== '')
    .join('\n')
    .toLowerCase()
}

/**
 * Search matcher (Design 248 §7): supports `kind:<k>` (e.g. `kind:approval`, `kind:ask`, `kind:finished` —
 * multiple `kind:` tokens OR together) plus whitespace-separated free-text terms (all must occur).
 */
export function matchesQuery(item: AttentionItem, query: string): boolean {
  const tokens = query.toLowerCase().split(/\s+/).filter(Boolean)
  if (tokens.length === 0) return true
  const kinds: string[] = []
  const terms: string[] = []
  for (const tok of tokens) {
    if (tok.startsWith('kind:') && tok.length > 5) kinds.push(tok.slice(5))
    else terms.push(tok)
  }
  if (kinds.length > 0) {
    const label = itemLabel(item).toLowerCase()
    const matchesKind = kinds.some((k) => item.kind.toLowerCase() === k || label === k)
    if (!matchesKind) return false
  }
  if (terms.length === 0) return true
  const hay = searchText(item)
  return terms.every((t) => hay.includes(t))
}

/** Active non-Main Spaces whose project set contains `item.project` (for Inbox Space badges). */
export function spacesForItem(item: Pick<AttentionItem, 'project'>, spaces: readonly Lens[]): Lens[] {
  const project = item.project ?? null
  if (!project) return []
  return activeLenses(spaces).filter((s) => s.id !== MAIN_ID && inLens(s, project))
}

/** Active non-Main Spaces with matching item counts. */
export function spaceCounts(items: readonly AttentionItem[], spaces: readonly Lens[]): { id: string; name: string; n: number }[] {
  return activeLenses(spaces)
    .filter((s) => s.id !== MAIN_ID)
    .map((s) => ({
      id: s.id,
      name: s.name,
      n: items.reduce((acc, item) => acc + (inLens(s, projectOf(item)) ? 1 : 0), 0),
    }))
}

/** Project (`none` = project null), Space, and query (`kind:` + free text). */
export function matchesFilter(item: AttentionItem, f: ListFilter, spaces?: readonly Lens[]): boolean {
  const project = projectOf(item)
  if (f.project.type === 'none' && project !== null) return false
  if (f.project.type === 'project' && project !== f.project.name) return false
  if (f.space?.type === 'space' && f.space.id !== MAIN_ID) {
    const spaceId = f.space.id
    const target = spaces?.find((s) => s.id === spaceId)
    if (!target || !inLens(target, project)) return false
  }
  return matchesQuery(item, f.query)
}

export type Entry =
  | { type: 'item'; key: string; item: AttentionItem }
  | { type: 'stack'; key: string; items: AttentionItem[] }

/** `stack:<session>:<tool>` for a generic approval with both, else null (`env_access:` never stacks). */
export function stackKey(item: AttentionItem): string | null {
  if (item.id.startsWith('env_access:')) return null
  return item.kind === 'approval' && item.session && item.tool ? `stack:${item.session}:${item.tool}` : null
}

/** Fold same-tool approvals within a group (Design 248 §4.2: placed inside their effort card). */
export function foldEffortEntries(items: readonly AttentionItem[]): Entry[] {
  const members = new Map<string, AttentionItem[]>()
  for (const item of items) {
    const k = stackKey(item)
    if (k !== null) members.set(k, [...(members.get(k) ?? []), item])
  }
  const out: Entry[] = []
  const placed = new Set<string>()
  for (const item of items) {
    const k = stackKey(item)
    const group = k === null ? undefined : members.get(k)
    if (k === null || !group || group.length < 2) {
      out.push({ type: 'item', key: item.id, item })
    } else if (!placed.has(k)) {
      placed.add(k)
      out.push({ type: 'stack', key: k, items: group })
    }
  }
  return out
}

export type EffortGroup = {
  key: string
  effort: AttentionEffort
  items: AttentionItem[]
  entries: Entry[]
  /** Distinct agents involved in this effort's items (askers + waiting_behind). */
  agentsCount: number
  /** Total stopped agents for the header `stops N agents · X min` reason. */
  stoppedAgents: number
  /** Earliest wait_since_ms across items in this effort. */
  longestWaitSinceMs: number
  /** Owner-rooted chain: `['you', ...]`. */
  chain: string[]
  /** Header reason line (e.g. `stops 2 agents · 11 min`). */
  why: string
  /** Compact mobile reason (e.g. `2 agents · 11m`). */
  whyCompact: string
  /** Earliest deadline in this effort, if any. */
  nearestDeadlineMs: number | null
}

/**
 * Group a lane's items by effort, preserving engine order (first appearance of each effort and item).
 * The UI never overrides the engine's §3.4 order.
 */
export function groupByEffort(items: readonly AttentionItem[], now: number): EffortGroup[] {
  const byId = new Map<string, { effort: AttentionEffort; items: AttentionItem[] }>()
  for (const item of items) {
    const effort = effortOf(item)
    let bucket = byId.get(effort.id)
    if (!bucket) {
      bucket = { effort, items: [] }
      byId.set(effort.id, bucket)
    }
    bucket.items.push(item)
  }
  const groups: EffortGroup[] = []
  for (const [key, { effort, items: groupItems }] of byId) {
    const agents = new Set<string>()
    let longestWaitSinceMs = Infinity
    let nearestDeadlineMs: number | null = null
    for (const item of groupItems) {
      const asker = askerOf(item)
      agents.add(asker.session || item.session || `role:${asker.role}:${item.id}`)
      for (const w of waitingBehindOf(item)) agents.add(w.session || `role:${w.role}`)
      if (waitingBehindOf(item).length === 0 && (item.blocks ?? 0) > 0) {
        for (let k = 0; k < item.blocks; k++) agents.add(`block:${item.id}:${k}`)
      }
      const ws = waitSinceMs(item)
      if (ws < longestWaitSinceMs) longestWaitSinceMs = ws
      if (typeof item.deadline_ms === 'number' && (nearestDeadlineMs === null || item.deadline_ms < nearestDeadlineMs)) {
        nearestDeadlineMs = item.deadline_ms
      }
    }
    if (!Number.isFinite(longestWaitSinceMs)) longestWaitSinceMs = now
    const stoppedAgents = agents.size
    const waitMs = Math.max(0, now - longestWaitSinceMs)
    const isStoppedLane = groupItems.some((i) => laneOf(i) === 'stopped')
    const agentWord = stoppedAgents === 1 ? '1 agent' : `${stoppedAgents} agents`
    const why = isStoppedLane ? `stops ${agentWord} · ${formatWaitSpan(waitMs)}` : formatWaitSpan(waitMs)
    const whyCompact = isStoppedLane ? `${agentWord} · ${formatWaitCompact(waitMs)}` : formatWaitCompact(waitMs)
    groups.push({
      key,
      effort,
      items: groupItems,
      entries: foldEffortEntries(groupItems),
      agentsCount: stoppedAgents,
      stoppedAgents,
      longestWaitSinceMs,
      chain: effortChain(groupItems, effort),
      why,
      whyCompact,
      nearestDeadlineMs,
    })
  }
  return groups
}

export type AskerGroup = {
  key: string
  asker: AttentionAsker
  effort: AttentionEffort
  items: AttentionItem[]
  entries: Entry[]
  longestWaitSinceMs: number
  why: string
  whyCompact: string
}

/** Group a lane's items by asking agent (preserving engine order). */
export function groupByAsker(items: readonly AttentionItem[], now: number): AskerGroup[] {
  const byKey = new Map<string, { asker: AttentionAsker; effort: AttentionEffort; items: AttentionItem[] }>()
  for (const item of items) {
    const asker = askerOf(item)
    const key = asker.session || `role:${asker.role}`
    let bucket = byKey.get(key)
    if (!bucket) {
      bucket = { asker, effort: effortOf(item), items: [] }
      byKey.set(key, bucket)
    }
    bucket.items.push(item)
  }
  const groups: AskerGroup[] = []
  for (const [key, { asker, effort, items: groupItems }] of byKey) {
    const longestWaitSinceMs = Math.min(...groupItems.map(waitSinceMs))
    const waitMs = Math.max(0, now - longestWaitSinceMs)
    const waiting = new Set<string>()
    for (const item of groupItems) {
      for (const w of waitingBehindOf(item)) waiting.add(w.session || w.role)
    }
    const total = 1 + waiting.size
    const agentWord = total === 1 ? '1 agent' : `${total} agents`
    groups.push({
      key,
      asker,
      effort,
      items: groupItems,
      entries: foldEffortEntries(groupItems),
      longestWaitSinceMs,
      why: `stops ${agentWord} · ${formatWaitSpan(waitMs)}`,
      whyCompact: `${agentWord} · ${formatWaitCompact(waitMs)}`,
    })
  }
  return groups
}

/** Order items oldest-waiting-first for the `flat` ("Oldest first") grouping mode. */
export function orderOldestFirst(items: readonly AttentionItem[]): AttentionItem[] {
  return [...items].sort((a, b) => waitSinceMs(a) - waitSinceMs(b) || a.id.localeCompare(b.id))
}

export type DigestSummary = {
  items: AttentionItem[]
  ids: string[]
  finished: AttentionItem[]
  shown: AttentionItem[]
  doubled: AttentionItem[]
  notices: AttentionItem[]
}

/** Aggregate lane-3 (`digest`) items into chip buckets for the DigestCard. */
export function digestSummary(items: readonly AttentionItem[]): DigestSummary {
  const finished: AttentionItem[] = []
  const shown: AttentionItem[] = []
  const doubled: AttentionItem[] = []
  const notices: AttentionItem[] = []
  for (const item of items) {
    if (item.kind === 'finished') finished.push(item)
    else if (item.kind === 'show' || item.kind === 'web_view') shown.push(item)
    else if (item.kind === 'double') doubled.push(item)
    else notices.push(item)
  }
  return { items: [...items], ids: items.map((i) => i.id), finished, shown, doubled, notices }
}

/** Partition filtered, non-expired items into the three Design 248 lanes while keeping engine order. */
export function partitionLanes(
  items: readonly AttentionItem[],
  f: ListFilter,
  now: number,
  spaces?: readonly Lens[],
): { stopped: AttentionItem[]; whenYouCan: AttentionItem[]; digest: AttentionItem[] } {
  const stopped: AttentionItem[] = []
  const whenYouCan: AttentionItem[] = []
  const digest: AttentionItem[] = []
  for (const item of items) {
    if (isExpired(item, now) || !matchesFilter(item, f, spaces)) continue
    const lane = laneOf(item)
    if (lane === 'stopped') stopped.push(item)
    else if (lane === 'when_you_can') whenYouCan.push(item)
    else digest.push(item)
  }
  return { stopped, whenYouCan, digest }
}

export const entryIds = (e: Entry): string[] => (e.type === 'item' ? [e.item.id] : e.items.map((i) => i.id))
export const entryItems = (e: Entry): AttentionItem[] => (e.type === 'item' ? [e.item] : e.items)

/** The item a row shows: the item, or a folded group's first member. */
export function entryHead(e: Entry): AttentionItem {
  return e.type === 'item' ? e.item : (e.items[0] as AttentionItem)
}

/** Selected item ids in entry order. */
export function selectedIds(entries: readonly Entry[], selection: ReadonlySet<string>): string[] {
  return entries.flatMap(entryIds).filter((id) => selection.has(id))
}

/** True when the selection is non-empty and every selected item is a generic approval (never `env_access:`). */
export function allApprovals(entries: readonly Entry[], selection: ReadonlySet<string>): boolean {
  const items = entries.flatMap(entryItems).filter((i) => selection.has(i.id))
  return items.length > 0 && items.every((i) => i.kind === 'approval' && !i.id.startsWith('env_access:'))
}

export function entrySelection(e: Entry, selection: ReadonlySet<string>): 'all' | 'some' | 'none' {
  const ids = entryIds(e)
  const n = ids.filter((id) => selection.has(id)).length
  return n === 0 ? 'none' : n === ids.length ? 'all' : 'some'
}

export function selectEntries(
  selection: ReadonlySet<string>,
  entries: readonly Entry[],
  anchor: string | null,
  key: string,
  mode: 'toggle' | 'range',
): Set<string> {
  const next = new Set(selection)
  const b = entries.findIndex((e) => e.key === key)
  const a = anchor === null ? -1 : entries.findIndex((e) => e.key === anchor)
  if (b < 0) return next
  if (mode === 'range' && a >= 0) {
    for (const e of entries.slice(Math.min(a, b), Math.max(a, b) + 1)) for (const id of entryIds(e)) next.add(id)
    return next
  }
  const e = entries[b] as Entry
  const all = entrySelection(e, selection) === 'all'
  for (const id of entryIds(e)) (all ? next.delete(id) : next.add(id))
  return next
}

const RISK_RANK: Record<string, number> = { destructive: 2, mutating: 1, read_only: 0 }

export function opensFirst(entry: Entry, expanded: ReadonlySet<string>, selecting: boolean): boolean {
  return !selecting && entry.type === 'stack' && !expanded.has(entry.key)
}

export function stackRisk(items: readonly AttentionItem[]): AttentionItem['risk'] {
  let best: AttentionItem['risk'] = null
  for (const i of items) if (i.risk && (best === null || (RISK_RANK[i.risk] ?? 0) > (RISK_RANK[best] ?? 0))) best = i.risk
  return best
}

export function focusAfter(prev: readonly string[], next: readonly string[], key: string | null): string | null {
  if (key !== null && next.includes(key)) return key
  const i = key === null ? -1 : prev.indexOf(key)
  if (i < 0) return next[0] ?? null
  const alive = new Set(next)
  for (let j = i + 1; j < prev.length; j++) if (alive.has(prev[j] as string)) return prev[j] as string
  for (let j = i - 1; j >= 0; j--) if (alive.has(prev[j] as string)) return prev[j] as string
  return null
}

export function nextItemAfter(entries: readonly Entry[], id: string): string | null {
  const mine = entries.find((e) => entryIds(e).includes(id))
  if (!mine) return null
  const sibling = entryIds(mine).find((x) => x !== id)
  if (sibling) return sibling
  const keys = entries.map((e) => e.key)
  const key = focusAfter(keys, keys.filter((k) => k !== mine.key), mine.key)
  const e = entries.find((x) => x.key === key)
  return e ? entryHead(e).id : null
}

export function paneAfter(prev: readonly Entry[], next: readonly Entry[], id: string): string | null {
  const alive = new Set(next.flatMap(entryIds))
  if (alive.has(id)) return id
  const mine = prev.find((e) => entryIds(e).includes(id))
  if (!mine) return null
  const sibling = entryIds(mine).find((x) => x !== id && alive.has(x))
  if (sibling) return sibling
  const ids = prev.flatMap(entryIds)
  const at = ids.indexOf(id)
  for (let j = at + 1; j < ids.length; j++) if (alive.has(ids[j] as string)) return ids[j] as string
  for (let j = at - 1; j >= 0; j--) if (alive.has(ids[j] as string)) return ids[j] as string
  return null
}

export function webViewOf(item: AttentionItem): { id: string; session: string; url: string; title: string } {
  return { id: item.id.replace(/^web_view:/, ''), session: item.session ?? '', url: item.detail ?? '', title: item.title }
}

export function pruneFilter(
  f: ListFilter,
  projects: readonly (string | null)[],
  validSpaceIds?: readonly string[],
): ListFilter {
  const project = f.project.type === 'none' ? projects.includes(null) : f.project.type === 'project' ? projects.includes(f.project.name) : true
  const spaceKept =
    !f.space ||
    f.space.type !== 'space' ||
    validSpaceIds === undefined ||
    validSpaceIds.includes(f.space.id)
  if (project && spaceKept) return f
  return {
    ...f,
    project: project ? f.project : { type: 'all' },
    ...(spaceKept ? {} : { space: { type: 'all' as const } }),
  }
}

export function nextTick(items: readonly AttentionItem[], now: number): number {
  let wait = 30_000
  for (const i of items) {
    if (typeof i.deadline_ms === 'number' && i.deadline_ms > now - 1000) return 1000
    if (typeof i.expires_ms === 'number' && i.expires_ms > now) wait = Math.min(wait, i.expires_ms - now + 50)
  }
  return Math.max(250, wait)
}

const nullsLast = <T>(a: T | null, b: T | null, cmp: (x: T, y: T) => number): number =>
  a === null ? (b === null ? 0 : 1) : b === null ? -1 : cmp(a, b)

export function projectsOf(items: readonly AttentionItem[]): { name: string | null; n: number }[] {
  const n = new Map<string | null, number>()
  for (const i of items) n.set(projectOf(i), (n.get(projectOf(i)) ?? 0) + 1)
  return [...n.entries()].sort(([a], [b]) => nullsLast(a, b, (x, y) => x.localeCompare(y))).map(([name, count]) => ({ name, n: count }))
}

export function countdown(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000))
  const h = Math.floor(s / 3600)
  const mm = String(Math.floor((s % 3600) / 60))
  const ss = String(s % 60).padStart(2, '0')
  return h > 0 ? `${h}:${mm.padStart(2, '0')}:${ss}` : `${mm}:${ss}`
}

export function deadlineText(item: AttentionItem, now: number): string | null {
  const d = item.deadline_ms
  if (typeof d !== 'number') return null
  if (now >= d) return 'due now'
  const verb = item.kind === 'approval' ? 'times out in' : item.kind === 'double' ? 'double answers in' : 'times out in'
  return `${verb} ${countdown(d - now)}`
}

export function pathText(item: AttentionItem): string {
  return [projectOf(item), pathOf(item).join(' › ')].filter(Boolean).join(' · ')
}

export function isExpired(item: AttentionItem, now: number): boolean {
  return typeof item.expires_ms === 'number' && item.expires_ms <= now
}

export function moveFocus(keys: readonly string[], current: string | null, delta: 1 | -1): string | null {
  if (keys.length === 0) return null
  const i = current === null ? -1 : keys.indexOf(current)
  if (i < 0) return keys[0] ?? null
  return keys[Math.min(keys.length - 1, Math.max(0, i + delta))] ?? null
}

export function bulkTarget(ids: readonly string[]): AttentionTarget {
  return { ids: [...ids] }
}

const OUTCOME_WORDS: readonly [AttentionResolution, string][] = [
  ['hidden', 'dismissed'],
  ['snoozed', 'snoozed'],
  ['left_to_agent', 'left to agents'],
  ['left_for_later', 'left for later'],
  ['not_run', 'not run'],
  ['proceed_without', 'told to go without'],
  ['gone', 'already gone'],
  ['failed', 'failed'],
]

export function outcomeSummary(outcomes: readonly AttentionOutcome[]): string {
  return OUTCOME_WORDS.map(([r, words]) => [outcomes.filter((o) => o.resolution === r).length, words] as const)
    .filter(([n]) => n > 0)
    .map(([n, words]) => `${n} ${words}`)
    .join(' · ')
}

export type Cursor = { epoch: number; seq: number }

export function applyChange(
  cache: readonly AttentionItem[] | undefined,
  ev: AttentionChanged,
  cursor: Cursor | null,
): { next: AttentionItem[] | undefined; refetch: boolean; cursor: Cursor | null } {
  const seq = ev.seq ?? 0
  if (seq === 0 || !cache) return { next: cache ? [...cache] : undefined, refetch: true, cursor: seq ? { epoch: ev.epoch_ms, seq } : cursor }
  if (cursor !== null && cursor.epoch === ev.epoch_ms && seq <= cursor.seq) return { next: undefined, refetch: false, cursor }
  const map = new Map(cache.map((i) => [i.id, i]))
  for (const id of ev.ids_removed) map.delete(id)
  for (const item of ev.items ?? []) map.set(item.id, { ...item, alert: map.get(item.id)?.alert ?? null })
  const order = ev.order ?? []
  const missing = order.some((id) => !map.has(id))
  const next = order.flatMap((id) => map.get(id) ?? [])
  const gap = cursor !== null && (cursor.epoch !== ev.epoch_ms || seq !== cursor.seq + 1)
  return { next, refetch: gap || missing || next.length !== ev.count || ev.alerts_changed === true, cursor: { epoch: ev.epoch_ms, seq } }
}

export type PatchState = { cursor: Cursor | null; inflight: boolean; dirty: boolean }
export const PATCH_START: PatchState = { cursor: null, inflight: false, dirty: false }

export function patchEvent(
  state: PatchState,
  cache: readonly AttentionItem[] | undefined,
  ev: AttentionChanged,
): { state: PatchState; next: AttentionItem[] | undefined; refetch: boolean } {
  const r = applyChange(cache, ev, state.cursor)
  const stale = r.next === undefined && !r.refetch && cache !== undefined
  if (stale) return { state, next: undefined, refetch: false }
  if (state.inflight) return { state: { ...state, cursor: r.cursor, dirty: true }, next: r.next, refetch: false }
  return { state: { ...state, cursor: r.cursor, inflight: r.refetch }, next: r.next, refetch: r.refetch }
}

export function patchSettled(state: PatchState): { state: PatchState; refetch: boolean } {
  return state.dirty ? { state: { ...state, inflight: true, dirty: false }, refetch: true } : { state: { ...state, inflight: false }, refetch: false }
}

export type Removed = { item: AttentionItem; index: number }

export function restoreItems(list: readonly AttentionItem[], removed: readonly Removed[]): AttentionItem[] {
  const out = [...list]
  for (const r of [...removed].sort((a, b) => a.index - b.index)) if (!out.some((i) => i.id === r.item.id)) out.splice(Math.min(r.index, out.length), 0, r.item)
  return out
}

export type ResolveOutcome = { id: string; result: 'done' | 'gone' | 'failed'; error: string | null }

export function resolveSummary(outcomes: readonly ResolveOutcome[], decision: 'allow' | 'deny'): string {
  const n = (r: ResolveOutcome['result']) => outcomes.filter((o) => o.result === r).length
  return [
    [n('done'), decision === 'allow' ? 'allowed' : 'denied'],
    [n('gone'), 'already answered'],
    [n('failed'), 'failed, still waiting'],
  ]
    .filter(([k]) => (k as number) > 0)
    .map(([k, w]) => `${k} ${w}`)
    .join(' · ')
}

export type CodeRef = { path: string; start: number; end: number }

export function parseCodeRef(ref: string): CodeRef | null {
  const m = /^(.+?)#L(\d+)(?:-L(\d+))?$/.exec(ref)
  if (!m) return null
  const start = Number(m[2])
  const end = m[3] ? Number(m[3]) : start
  return start >= 1 && end >= start ? { path: m[1] as string, start, end } : null
}

export type PointerRoute =
  | { to: '/artifacts/$callId'; params: { callId: string } }
  | { to: '/notes/$id'; params: { id: string } }
  | { to: '/knowledge/$'; params: { _splat: string } }
  | { to: '/c/$session'; params: { session: string } }
  | { to: '/meetings/$id'; params: { id: string } }
  | { to: '/tasks/$id'; params: { id: string } }

export function pointerRoute(p: Pointer): PointerRoute | null {
  switch (p.kind) {
    case 'artifact':
      return { to: '/artifacts/$callId', params: { callId: p.ref } }
    case 'note':
      return { to: '/notes/$id', params: { id: p.ref } }
    case 'knowledge':
      return { to: '/knowledge/$', params: { _splat: p.ref } }
    case 'session':
      return { to: '/c/$session', params: { session: p.ref } }
    case 'meeting':
      return { to: '/meetings/$id', params: { id: p.ref } }
    case 'task':
      return { to: '/tasks/$id', params: { id: p.ref } }
    default:
      return null
  }
}

export function pointerTarget(p: Pointer): { kind: 'artifact' | 'note' | 'knowledge' | 'session' | 'meeting' | 'task'; id: string; title?: string } | null {
  switch (p.kind) {
    case 'artifact':
    case 'note':
    case 'knowledge':
    case 'session':
    case 'meeting':
    case 'task':
      return { kind: p.kind, id: p.ref, title: p.title }
    default:
      return null
  }
}

export function urlHost(ref: string): string {
  try {
    return new URL(ref).host
  } catch {
    return ref
  }
}
