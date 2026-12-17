import type { SessionSummary } from '@/rpc/bindings/method.agent.output'

/** What the mirror check reads of a `list_sessions` row. */
export type MirrorRow = Pick<SessionSummary, 'id' | 'parent' | 'remote_session'>

/**
 * A subagent spawned on another mesh node is two sessions: a proxy on the calling engine (a child of the parent,
 * `remote_session` = the remote root's id) and the remote root itself (`parent` null, replicated here as an apparently
 * independent chat). The user sees the child once, nested under the parent, so a root that some proxy points at is a
 * *mirrored root*: hidden from every root filter, and the proxy's row opens it (it is the full live transcript).
 *
 * A remote root with no proxy in the list (the proxy's engine is unreachable, an older engine, …) stays a root: the
 * list shows it top level, once. It is deliberately not nested under its `remote_parent` even when that row is listed
 * — the proxy is the one nesting, and two rows for one child is the bug this module exists to prevent.
 * The remote root's own `parent` is never rewritten: that would show it twice (proxy under parent, root under proxy).
 */
export interface Mirrors<T extends MirrorRow = SessionSummary> {
  /** Mirrored remote root id → the proxy row that stands for it. */
  readonly roots: ReadonlyMap<string, T>
  /** Proxy id → the mirrored remote root its row opens. */
  readonly opens: ReadonlyMap<string, string>
  readonly byId: ReadonlyMap<string, T>
}

const memo = new WeakMap<readonly MirrorRow[], Mirrors<MirrorRow>>()

/** The list's mirrored roots, computed once per list identity: O(n) per list, O(1) per row. */
export function mirrorsOf<T extends MirrorRow>(sessions: readonly T[]): Mirrors<T> {
  const hit = memo.get(sessions) as Mirrors<T> | undefined
  if (hit) return hit
  const byId = new Map<string, T>()
  for (const s of sessions) byId.set(s.id, s)
  const roots = new Map<string, T>()
  const opens = new Map<string, string>()
  for (const p of sessions) {
    const r = p.remote_session ? byId.get(p.remote_session) : undefined
    // The proxy is a child (it nests under its parent) and the remote root a root; the first proxy claims a root.
    if (!r || r.id === p.id || p.parent === null || r.parent !== null || roots.has(r.id)) continue
    roots.set(r.id, p)
    opens.set(p.id, r.id)
  }
  const out: Mirrors<T> = { roots, opens, byId }
  memo.set(sessions, out)
  return out
}

/** A top-level chat of `sessions`: no parent, and not the remote root a listed proxy already shows under its parent. */
export const isRootChat = (s: Pick<SessionSummary, 'id' | 'parent'>, sessions: readonly MirrorRow[]): boolean =>
  s.parent === null && !mirrorsOf(sessions).roots.has(s.id)

/** The parent chat a mirrored remote root nests under (its proxy's parent); `null` when `id` is not a mirrored root. */
export const mirroredParent = (id: string, sessions: readonly MirrorRow[]): string | null => mirrorsOf(sessions).roots.get(id)?.parent ?? null

/** The session a click on `id`'s row opens: the mirrored remote root when `id` is a proxy and the root is listed, else `id`. */
export const openTarget = (id: string, sessions: readonly SessionSummary[]): string => mirrorsOf(sessions).opens.get(id) ?? id

/** `id`, or the proxy that stands for it when it is a mirrored remote root: the row of the tree it lives in. */
export const treeRowOf = (id: string, sessions: readonly SessionSummary[]): string => mirrorsOf(sessions).roots.get(id)?.id ?? id

/**
 * `byParent` (children keyed by parent id) with each mirrored root's children moved under its proxy — they were spawned
 * by the remote root and hang under the one visible row. Mutates and returns `byParent`.
 */
export function foldMirrored<T extends { id: string }>(byParent: Map<string, T[]>, sessions: readonly SessionSummary[]): Map<string, T[]> {
  for (const [root, proxy] of mirrorsOf(sessions).roots) {
    const kids = byParent.get(root)
    if (!kids) continue
    byParent.delete(root)
    const under = byParent.get(proxy.id)
    if (under) under.push(...kids)
    else byParent.set(proxy.id, kids)
  }
  return byParent
}
