import { activeLenses, inLens, lastProject, type Lens, MAIN_ID, MAIN_LENS, switchSpace, toOrderedLenses } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { type SpaceSwitchOpts, usePanes } from '@/lib/panes'
import {
  usePeek,
  type CrossSpaceTarget,
  type CrossSpaceTargetKind,
  type PeekEntry,
  type PeekState,
} from '@/lib/peek-store'
import { queryKeys } from '@/lib/rpc'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import { active as activeScope } from '@/store/engine-scope'

export { usePeek, type CrossSpaceTarget, type CrossSpaceTargetKind, type PeekEntry, type PeekState }

export type CrossSpaceDecision =
  | { action: 'open' }
  | { action: 'switch'; space: Lens; previous: Lens }
  | { action: 'peek'; matchingSpaces: Lens[]; previous: Lens }

/** Canonical app route href for a target when callers don't pass an explicit `href`. */
export function targetHref(target: Pick<CrossSpaceTarget, 'kind' | 'id' | 'href'>): string {
  if (target.href) return target.href
  const enc = encodeURIComponent(target.id)
  switch (target.kind) {
    case 'session':
      return `/c/${enc}`
    case 'note':
      return `/notes/${enc}`
    case 'board':
      return `/boards/${enc}`
    case 'whiteboard':
      return `/whiteboards/${enc}`
    case 'deck':
      return `/decks/${enc}`
    case 'notebook':
      return `/notebooks/${enc}`
    case 'source':
      return `/sources/${enc}`
    case 'meeting':
      return `/meetings/${enc}`
    case 'artifact':
      return `/artifacts/${enc}`
    case 'task':
      return `/tasks/${enc}`
    case 'knowledge':
      return `/knowledge/${target.id}`
    case 'terminal':
      return `/terminals/${enc}`
  }
}

/**
 * Resolve a session's root project by walking `parent` links in the cached sessions list.
 * Subagents carry `project: null` on the wire while their root session holds the real project.
 */
export function resolveSessionRootProject(
  sessionId: string,
  sessions?: readonly Pick<SessionSummary, 'id' | 'parent' | 'project'>[],
): string | null | undefined {
  const list =
    sessions ??
    (activeScope().qc.getQueryData<SessionSummary[]>(queryKeys.sessions) ?? [])
  if (list.length === 0) return undefined
  const byId = new Map<string, Pick<SessionSummary, 'id' | 'parent' | 'project'>>()
  for (const s of list) byId.set(s.id, s)
  const visited = new Set<string>()
  let cur = byId.get(sessionId)
  if (!cur) return undefined
  while (cur) {
    if (cur.project) return cur.project
    if (!cur.parent || visited.has(cur.parent)) break
    visited.add(cur.id)
    cur = byId.get(cur.parent)
  }
  return null
}

/**
 * Best-effort synchronous project lookup from the active engine's React Query caches.
 * Returns `null` for known Unfiled / unknown items (which only match Main).
 */
export function resolveTargetProject(kind: CrossSpaceTargetKind, id: string): string | null {
  if (kind === 'knowledge') return null
  const qc = activeScope().qc
  if (kind === 'session') {
    const resolved = resolveSessionRootProject(id)
    if (resolved !== undefined) return resolved
    const single = qc.getQueryData<SessionSummary>(queryKeys.session(id))
    return single?.project ?? null
  }
  if (kind === 'note' || kind === 'board') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['docs'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
    const direct = qc.getQueryData<{ project?: string | null }>(['doc', id])
    if (direct && 'project' in direct) return direct.project ?? null
  }
  if (kind === 'whiteboard') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['whiteboards'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
  }
  if (kind === 'deck') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['decks'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
  }
  if (kind === 'notebook') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['notebooks'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
  }
  if (kind === 'meeting') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['meetings'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
  }
  if (kind === 'artifact') {
    const single = qc.getQueryData<{ project?: string | null; session?: string }>(queryKeys.artifact(id))
    if (single?.project) return single.project
    if (single?.session) return resolveSessionRootProject(single.session) ?? null
  }
  if (kind === 'task') {
    const entries = qc.getQueriesData<unknown>({ queryKey: ['tasks'] })
    for (const [, data] of entries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; project?: string | null } => Boolean(d && typeof d === 'object' && (d as { id?: string }).id === id))
        if (hit && 'project' in hit) return hit.project ?? null
      }
    }
    const itemEntries = qc.getQueriesData<unknown>({ queryKey: ['items'] })
    for (const [, data] of itemEntries) {
      if (Array.isArray(data)) {
        const hit = data.find((d): d is { id?: string; key?: string | null; project?: string | null } =>
          Boolean(d && typeof d === 'object' && ((d as { id?: string }).id === id || (d as { key?: string | null }).key === id)),
        )
        if (hit && 'project' in hit) return hit.project ?? null
      } else if (
        data &&
        typeof data === 'object' &&
        ((data as { id?: string }).id === id || (data as { key?: string | null }).key === id) &&
        'project' in data
      ) {
        return (data as { project?: string | null }).project ?? null
      }
    }
  }
  return null
}

/**
 * Pure decision function for §5.1 cross-Space opens:
 * - Knowledge (harness-wide), Main active, or `project ∈ activeSpace` → `'open'`
 * - Exactly 1 active non-Main Space holds `project` → `'switch'` to that Space
 * - 0 (Unfiled / unassigned / archived) or ≥ 2 active Spaces hold `project` → `'peek'` (layout untouched)
 */
export function decideCrossSpaceOpen(
  spaces: readonly Lens[],
  activeId: string,
  target: Pick<CrossSpaceTarget, 'kind' | 'project'>,
): CrossSpaceDecision {
  if (target.kind === 'knowledge') return { action: 'open' }
  const active = spaces.find((s) => s.id === activeId) ?? spaces[0] ?? MAIN_LENS
  if (active.id === MAIN_ID || inLens(active, target.project)) {
    return { action: 'open' }
  }
  const project = target.project ?? null
  const matching =
    project !== null
      ? activeLenses(spaces).filter((s) => s.id !== MAIN_ID && inLens(s, project))
      : []
  if (matching.length === 1) {
    return { action: 'switch', space: matching[0]!, previous: active }
  }
  return { action: 'peek', matchingSpaces: matching, previous: active }
}

/** Return to the Space active before the last cross-Space auto-switch (also wired to the notice's Back button): the same
 * single action as picking that Space, so the view lands on its target (saved route, else its chat, else empty). */
export function backToPreviousSpace(): boolean {
  const { previousSpaceId, setPreviousSpace, closePeek } = usePeek.getState()
  if (!previousSpaceId) return false
  closePeek()
  setPreviousSpace(null, null)
  switchSpace(previousSpaceId)
  return true
}

export type OpenAcrossLensesOptions = {
  navigate?: (href: string) => unknown
  spaces?: readonly Lens[]
  activeId?: string
  /** Override switching/notifying in unit tests if needed. */
  switchFn?: (id: string, opts?: SpaceSwitchOpts) => void
}

/**
 * Open any item respecting Space boundaries (§5.1):
 * - In active Space (or Main) → opens normally.
 * - Sole active Space holds its project → switches Space, opens it, and posts a status-bar notice with Back.
 * - Zero or multiple active Spaces hold it → opens temporary full-area Peek without touching the current layout.
 */
export function openAcrossLenses(
  target: CrossSpaceTarget,
  opts: OpenAcrossLensesOptions = {},
): CrossSpaceDecision {
  const panes = usePanes.getState()
  const spaces = opts.spaces ?? toOrderedLenses(panes.workspaces)
  const activeId = opts.activeId ?? panes.activeWorkspaceId
  const project = target.project !== undefined ? target.project : resolveTargetProject(target.kind, target.id)
  const href = targetHref(target)
  const decision = decideCrossSpaceOpen(spaces, activeId, { kind: target.kind, project })
  const doSwitch = opts.switchFn ?? switchSpace

  const performOpen = (): unknown => (target.open ? target.open() : opts.navigate?.(href))

  if (decision.action === 'open') {
    if (usePeek.getState().peek) usePeek.getState().closePeek()
    performOpen()
    return decision
  }

  if (decision.action === 'switch') {
    usePeek.getState().closePeek()
    usePeek.getState().setPreviousSpace(decision.previous.id, decision.previous.name)
    // The link names where the view goes: switch and open in one step, so the route being left is never read as a link.
    doSwitch(decision.space.id, { open: performOpen })
    notify.info(`Switched to ${decision.space.name} · ← Back to ${decision.previous.name}`, {
      id: 'cross-space-switch',
      action: {
        label: `← Back to ${decision.previous.name}`,
        onClick: () => {
          backToPreviousSpace()
        },
      },
    })
    return decision
  }

  // Peek: never touch usePanes layout or navigate outer router.
  usePeek.getState().openPeek({
    target: { ...target, project: project ?? null },
    href,
    previousSpace: decision.previous,
    matchingSpaces: decision.matchingSpaces,
  })
  return decision
}

/** Commit from an open Peek overlay into `spaceId` (a matching Space or Main), then open the peeked target there. */
export function switchFromPeek(spaceId: string, navigate?: (href: string) => unknown): boolean {
  const entry = usePeek.getState().peek
  if (!entry) return false
  const spaces = toOrderedLenses(usePanes.getState().workspaces)
  const dest = spaces.find((s) => s.id === spaceId) ?? MAIN_LENS
  usePeek.getState().closePeek()
  usePeek.getState().setPreviousSpace(entry.previousSpace.id, entry.previousSpace.name)
  switchSpace(dest.id, { open: () => (entry.target.open ? entry.target.open() : navigate?.(entry.href)) })
  notify.info(`Switched to ${dest.name} · ← Back to ${entry.previousSpace.name}`, {
    id: 'cross-space-switch',
    action: {
      label: `← Back to ${entry.previousSpace.name}`,
      onClick: () => {
        backToPreviousSpace()
      },
    },
  })
  return true
}

/** Whether `sessionId` is permitted to mutate the active Space's layout via agent layout ops. */
export function isSessionInActiveSpace(
  sessionId: string,
  opts?: {
    spaces?: readonly Lens[]
    activeId?: string
    leaves?: readonly string[]
    project?: string | null
  },
): boolean {
  const panes = usePanes.getState()
  const spaces = opts?.spaces ?? toOrderedLenses(panes.workspaces)
  const activeId = opts?.activeId ?? panes.activeWorkspaceId
  const leaves = opts?.leaves ?? panes.leaves
  const active = spaces.find((s) => s.id === activeId) ?? MAIN_LENS
  if (active.id === MAIN_ID) return true
  if (leaves.includes(sessionId)) return true
  const project = opts?.project !== undefined ? opts.project : resolveSessionRootProject(sessionId)
  return inLens(active, project ?? null)
}

/** Label of the owning Space(s) for a project (for notices like "Opened in <Space>"). */
export function spaceLabelForProject(
  project: string | null | undefined,
  spaces?: readonly Lens[],
): { label: string; spaceId: string | null } {
  const list = spaces ?? toOrderedLenses(usePanes.getState().workspaces)
  if (!project) return { label: MAIN_LENS.name, spaceId: MAIN_ID }
  const matching = activeLenses(list).filter((s) => s.id !== MAIN_ID && inLens(s, project))
  if (matching.length === 1) return { label: matching[0]!.name, spaceId: matching[0]!.id }
  if (matching.length > 1) return { label: matching.map((s) => s.name).join(', '), spaceId: null }
  return { label: MAIN_LENS.name, spaceId: MAIN_ID }
}

/**
 * 233 m12a: an agent's background `BrowserShowLive` event must never switch the user's Space
 * or open a peek; when the session isn't visible, post a status-bar notice naming its Space (or Main).
 */
export function notifyBackgroundLiveBrowser(sessionId: string): void {
  const project = resolveTargetProject('session', sessionId)
  const { label } = spaceLabelForProject(project)
  notify.info(`Live browser in ${label} · open it from there`, {
    id: `live-browser:${sessionId}`,
  })
}

// ---------------------------------------------------------------------------
// Pending agent tile arrivals for hidden / out-of-Space chats
// ---------------------------------------------------------------------------

type QueuedArrival = {
  key: string
  replay: () => void
}

const MAX_PENDING_PER_SESSION = 16
const pendingArrivals = new Map<string, QueuedArrival[]>()
let watcherInstalled = false

function ensureArrivalWatcher(): void {
  if (watcherInstalled) return
  watcherInstalled = true
  usePanes.subscribe((state, prev) => {
    if (state.leaves === prev.leaves || pendingArrivals.size === 0) return
    for (const leaf of state.leaves) {
      if (pendingArrivals.has(leaf)) {
        flushPendingTileArrivals(leaf)
      }
    }
  })
}

/**
 * Queue an agent tile arrival whose owning chat isn't currently visible, so it opens once the user switches back
 * to that chat/Space, and post a status-bar notice ("Opened in <Space>") with a Switch action.
 */
export function queuePendingTileArrival(
  session: string,
  key: string,
  replay: () => void,
  opts?: { title?: string; navigate?: (href: string) => void; notifyUser?: boolean },
): void {
  ensureArrivalWatcher()
  const list = pendingArrivals.get(session) ?? []
  const filtered = list.filter((entry) => entry.key !== key)
  filtered.push({ key, replay })
  if (filtered.length > MAX_PENDING_PER_SESSION) {
    filtered.splice(0, filtered.length - MAX_PENDING_PER_SESSION)
  }
  pendingArrivals.set(session, filtered)

  if (opts?.notifyUser === false) return
  const project = resolveSessionRootProject(session) ?? null
  const { label } = spaceLabelForProject(project)
  const panes = usePanes.getState()
  const active = toOrderedLenses(panes.workspaces).find((s) => s.id === panes.activeWorkspaceId) ?? MAIN_LENS
  const isOtherSpace = active.id !== MAIN_ID && !inLens(active, project)
  const text = opts?.title
    ? isOtherSpace
      ? `Opened “${opts.title}” in ${label}`
      : `Opened “${opts.title}” in hidden chat`
    : isOtherSpace
      ? `Opened in ${label}`
      : `Opened in hidden chat`
  notify.info(text, {
    id: `tile-arrival:${session}`,
    action: {
      label: isOtherSpace ? `Open in ${label}` : 'Open chat',
      onClick: () => {
        openAcrossLenses(
          { kind: 'session', id: session, project },
          { navigate: opts?.navigate },
        )
      },
    },
  })
}

/** Replay and clear any queued tile arrivals for `session` once it is visible. */
export function flushPendingTileArrivals(session: string): number {
  const list = pendingArrivals.get(session)
  if (!list || list.length === 0) return 0
  pendingArrivals.delete(session)
  for (const item of list) {
    try {
      item.replay()
    } catch {
      // Best-effort replay; transcript card remains available.
    }
  }
  return list.length
}

/** Count of queued tile arrivals for a session (or total when omitted). */
export function pendingTileArrivalCount(session?: string): number {
  if (session !== undefined) return pendingArrivals.get(session)?.length ?? 0
  let total = 0
  for (const list of pendingArrivals.values()) total += list.length
  return total
}

/** Clear queued tile arrivals (for session deletion or tests). */
export function clearPendingTileArrivals(session?: string): void {
  if (session !== undefined) pendingArrivals.delete(session)
  else pendingArrivals.clear()
}

// ---------------------------------------------------------------------------
// New-item default project resolution helper (reused across UI creation paths)
// ---------------------------------------------------------------------------

/**
 * Resolve the default project for a newly created item in `lens`:
 * - Explicit `hostProject` (if non-empty and not archived) always wins.
 * - Main (`projects === null`) → `null` (Unfiled).
 * - Non-Main Space → `lastProj` if present in `lens.projects` and not archived,
 *   else the first non-archived project in `lens.projects`, else `null`.
 */
export function resolveDefaultProject(
  lens: Lens,
  opts?: {
    hostProject?: string | null
    lastProject?: string | null
    archivedProjects?: ReadonlySet<string>
  },
): string | null {
  const isArchived = (p: string) => Boolean(opts?.archivedProjects?.has(p))
  const host = opts?.hostProject?.trim() || null
  if (host && !isArchived(host)) return host
  if (lens.id === MAIN_ID || lens.projects === null) return null
  const activeProjects = lens.projects.filter((p) => !isArchived(p))
  if (activeProjects.length === 0) return null
  const last = opts?.lastProject?.trim() || null
  if (last && activeProjects.includes(last)) return last
  return activeProjects[0] ?? null
}

/**
 * Resolve the default project for a newly created item from the currently active Space (non-React helper for
 * imperative creation paths like `openDraftSession`, `startRoutineChat`, `startSetupChat`, and slash commands).
 */
export function activeSpaceDefaultProject(opts?: {
  hostProject?: string | null
  archivedProjects?: ReadonlySet<string>
}): string | null {
  const panes = usePanes.getState()
  const spaces = toOrderedLenses(panes.workspaces)
  const active = spaces.find((s) => s.id === panes.activeWorkspaceId) ?? MAIN_LENS
  return resolveDefaultProject(active, {
    hostProject: opts?.hostProject,
    lastProject: lastProject(active.id),
    archivedProjects: opts?.archivedProjects,
  })
}
