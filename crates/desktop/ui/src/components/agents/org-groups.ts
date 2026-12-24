// Design 255: Pure presentation-only org grouping, validation, and collapse persistence for the Agents view.

import { THEUTH } from '@/components/tasks/helpers'
import type { RemoteAgent } from '@/components/tasks/home'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import type { Node } from './tree'

/** Canonical group key for agents without an `org` tag. */
export const UNGROUPED_KEY = ''

/** Display label for the final section holding agents without an `org` tag. */
export const UNGROUPED_LABEL = 'Ungrouped'

/** `localStorage` key storing the JSON array of collapsed org group keys (`string[]`). */
export const ORG_COLLAPSED_KEY = 'theuth.agents-org-collapsed'

/** Maximum length of an `org` tag in Unicode scalar values (matches `roster::ORG_MAX_CHARS`). */
export const ORG_MAX_CHARS = 64

/** UI validation error when `org` contains ASCII or Unicode control characters. */
export const ERR_ORG_CONTROL_CHARS = 'Organisation cannot contain control characters.'

/** UI validation error when `org` exceeds `ORG_MAX_CHARS`. */
export const ERR_ORG_TOO_LONG = 'Organisation must be 64 characters or fewer.'

/** One collapsible section in the Agents view. */
export interface OrgGroup {
  /** Lowercase canonical key (`UNGROUPED_KEY` = `""` for Ungrouped). */
  key: string
  /** Display heading (`UNGROUPED_LABEL` = `"Ungrouped"`, or canonical org name). */
  label: string
  /** `true` only for the final Ungrouped section. */
  isUngrouped: boolean
  /** Intra-org reporting forest (depth-0 roots within this group). */
  nodes: Node[]
  /** Total number of agents in this group (recursively across `nodes`). */
  count: number
}

const CONTROL_CHARS_RE = /[\u0000-\u001F\u007F-\u009F]/u

const compareLabels = (a: string, b: string): number =>
  a.localeCompare(b, undefined, { sensitivity: 'base', numeric: true }) || (a < b ? -1 : a > b ? 1 : 0)

const isLocalTheuth = (n: Node): boolean => n.name === THEUTH && n.remote === null

const compareNodes = (x: Node, y: Node): number => {
  const xt = isLocalTheuth(x)
  const yt = isLocalTheuth(y)
  if (xt !== yt) return xt ? -1 : 1
  return x.name.localeCompare(y.name) || x.key.localeCompare(y.key)
}

const sortNodes = (nodes: Node[]): void => {
  nodes.sort(compareNodes)
  for (const n of nodes) sortNodes(n.children)
}

const countNodes = (nodes: readonly Node[]): number =>
  nodes.reduce((sum, n) => sum + 1 + countNodes(n.children), 0)

/** Trim whitespace; empty/null/undefined returns `null`. */
export function normalizeOrg(org: string | null | undefined): string | null {
  if (typeof org !== 'string') return null
  const t = org.trim()
  return t.length > 0 ? t : null
}

/** Lowercase grouping key (`UNGROUPED_KEY` when absent or blank). */
export function orgKey(org: string | null | undefined): string {
  return normalizeOrg(org)?.toLowerCase() ?? UNGROUPED_KEY
}

/** Client-side validation mirroring `roster::normalize_org`; returns `null` when valid or empty. */
export function orgError(org: string | null | undefined): string | null {
  const trimmed = normalizeOrg(org)
  if (!trimmed) return null
  if (CONTROL_CHARS_RE.test(trimmed)) return ERR_ORG_CONTROL_CHARS
  if ([...trimmed].length > ORG_MAX_CHARS) return ERR_ORG_TOO_LONG
  return null
}

/** Normalized display org of a local or remote `Node`, or `null`. */
export function nodeOrg(node: Node): string | null {
  return normalizeOrg(node.agent?.file.org ?? node.remote?.org)
}

/** `true` when at least one local or remote agent carries a non-empty `org` tag. */
export function hasAnyOrg(agents: readonly AgentSummary[], remote: readonly RemoteAgent[] = []): boolean {
  return agents.some((a) => normalizeOrg(a.file.org) !== null) || remote.some((r) => normalizeOrg(r.org) !== null)
}

/** Sorted canonical org labels across local and remote agents (for form `<datalist>` suggestions). */
export function distinctOrgs(agents: readonly AgentSummary[], remote: readonly RemoteAgent[] = []): string[] {
  const byKey = new Map<string, string>()
  const add = (raw: string | null | undefined) => {
    const label = normalizeOrg(raw)
    if (!label) return
    const key = label.toLowerCase()
    const prev = byKey.get(key)
    if (!prev || label < prev) byKey.set(key, label)
  }
  for (const a of agents) add(a.file.org)
  for (const r of remote) add(r.org)
  return [...byKey.values()].sort(compareLabels)
}

/**
 * Group local + remote agents by case-insensitive `org` tag, preserving intra-org `reports_to` hierarchy.
 * Named org groups sort alphabetically (case-insensitive, numeric); agents without `org` land in a final
 * `"Ungrouped"` section (omitted if empty).
 */
export function groupNodesByOrg(
  agents: readonly AgentSummary[],
  remote: readonly RemoteAgent[] = [],
  self: string | null = null,
): OrgGroup[] {
  type Bucket = {
    label: string | null
    locals: AgentSummary[]
    remotes: RemoteAgent[]
  }
  const buckets = new Map<string, Bucket>()
  const ensure = (key: string): Bucket => {
    let b = buckets.get(key)
    if (!b) {
      b = { label: null, locals: [], remotes: [] }
      buckets.set(key, b)
    }
    return b
  }
  const trackLabel = (b: Bucket, raw: string | null | undefined) => {
    const label = normalizeOrg(raw)
    if (label && (!b.label || label < b.label)) b.label = label
  }

  for (const a of agents) {
    const key = orgKey(a.file.org)
    const b = ensure(key)
    trackLabel(b, a.file.org)
    b.locals.push(a)
  }
  for (const r of remote) {
    const key = orgKey(r.org)
    const b = ensure(key)
    trackLabel(b, r.org)
    b.remotes.push(r)
  }

  const named: OrgGroup[] = []
  let ungrouped: OrgGroup | null = null

  for (const [key, bucket] of buckets) {
    const isUngrouped = key === UNGROUPED_KEY
    const label = isUngrouped ? UNGROUPED_LABEL : (bucket.label ?? UNGROUPED_LABEL)
    const roots: Node[] = []

    // Local intra-org forest
    const localByName = new Map<string, Node>()
    for (const a of bucket.locals) {
      localByName.set(a.file.name, {
        name: a.file.name,
        key: a.file.name,
        agent: a,
        remote: null,
        on: self,
        children: [],
      })
    }
    const localLoops = (from: string, target: string): boolean => {
      const seen = new Set<string>()
      let cur: Node | undefined = localByName.get(from)
      while (cur?.agent && !seen.has(cur.name)) {
        if (cur.name === target) return true
        seen.add(cur.name)
        if (cur.name === THEUTH) break
        cur = localByName.get(cur.agent.file.reports_to)
      }
      return false
    }
    for (const node of localByName.values()) {
      const rt = node.agent?.file.reports_to
      const parent = node.name !== THEUTH && rt && !localLoops(rt, node.name) ? localByName.get(rt) : undefined
      if (parent) parent.children.push(node)
      else roots.push(node)
    }

    // Remote intra-org forest
    const remoteByKey = new Map<string, Node>()
    for (const r of bucket.remotes) {
      remoteByKey.set(r.key, {
        name: r.name,
        key: r.key,
        agent: null,
        remote: r,
        on: r.engineName,
        children: [],
      })
    }
    const remoteParentOf = (r: RemoteAgent): Node | undefined => {
      if (r.name === THEUTH) return undefined
      const direct = remoteByKey.get(`${r.engine}/${r.reportsTo}`)
      if (direct) return direct
      if (r.reportsTo === THEUTH) return remoteByKey.get(`${r.engine}/${THEUTH}`)
      return undefined
    }
    const remoteLoops = (start: Node, targetKey: string): boolean => {
      const seen = new Set<string>()
      let cur: Node | undefined = start
      while (cur?.remote && !seen.has(cur.key)) {
        if (cur.key === targetKey) return true
        seen.add(cur.key)
        cur = remoteParentOf(cur.remote)
      }
      return false
    }
    for (const node of remoteByKey.values()) {
      const parent = node.remote ? remoteParentOf(node.remote) : undefined
      if (parent && !remoteLoops(parent, node.key)) parent.children.push(node)
      else roots.push(node)
    }

    sortNodes(roots)
    const count = countNodes(roots)
    if (count === 0) continue

    const group: OrgGroup = { key, label, isUngrouped, nodes: roots, count }
    if (isUngrouped) ungrouped = group
    else named.push(group)
  }

  named.sort(
    (a, b) =>
      a.label.localeCompare(b.label, undefined, { sensitivity: 'base', numeric: true }) ||
      (a.key < b.key ? -1 : a.key > b.key ? 1 : 0),
  )

  return ungrouped ? [...named, ungrouped] : named
}

/** Flatten an `OrgGroup['nodes']` forest in pre-order DFS with indentation depth for table rendering. */
export function flattenGroupRows(nodes: readonly Node[]): { node: Node; depth: number }[] {
  const rows: { node: Node; depth: number }[] = []
  const walk = (ns: readonly Node[], depth: number) => {
    for (const node of ns) {
      rows.push({ node, depth })
      walk(node.children, depth + 1)
    }
  }
  walk(nodes, 0)
  return rows
}

/** Read persisted collapsed group keys from `localStorage`; fails safe to an empty set. */
export function loadCollapsedOrgs(): Set<string> {
  try {
    const raw = localStorage.getItem(ORG_COLLAPSED_KEY)
    if (!raw) return new Set()
    const parsed: unknown = JSON.parse(raw)
    return Array.isArray(parsed) ? new Set(parsed.filter((x): x is string => typeof x === 'string')) : new Set()
  } catch {
    return new Set()
  }
}

/** Persist collapsed group keys to `localStorage`; fails safe if storage is unavailable. */
export function saveCollapsedOrgs(keys: ReadonlySet<string>): void {
  try {
    localStorage.setItem(ORG_COLLAPSED_KEY, JSON.stringify([...keys].sort()))
  } catch {
    // ignore storage errors
  }
}

/** Return a new `Set<string>` with `key` toggled. */
export function toggleCollapsedOrg(prev: ReadonlySet<string>, key: string): Set<string> {
  const next = new Set(prev)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  return next
}
