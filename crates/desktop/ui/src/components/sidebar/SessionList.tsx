import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDown, ChevronRight, MoreHorizontal, Plus, X } from 'lucide-react'
import { useNavigate } from '@tanstack/react-router'
import { type VirtualItem, useVirtualizer } from '@tanstack/react-virtual'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { notify as toast } from '@/lib/notify'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { SidebarMenuAction, useSidebarIsMobile } from '@/components/ui/sidebar'
import { openNewChat } from '@/components/chat/NewChatPane'
import { openAcrossLenses } from '@/lib/cross-space'
import { inLens, type Lens, MAIN_ID, useActiveLens } from '@/lib/lens'
import { chatLeaves, usePanes } from '@/lib/panes'
import { routed } from '@/lib/owner'
import { queryKeys, useApi } from '@/lib/rpc'
import { useLinger } from '@/lib/sidebar-linger'
import { takeReveal, useSidebarReveal } from '@/lib/sidebar-reveal'
import { cn } from '@/lib/utils'
import { isRootChat } from '@/lib/remote-roots'
import { notAdvisor, notStudy, rootOf, subtrees } from '@/lib/session-tree'
import { nextSelection, type SelectMode, type Ticks } from '@/lib/selection'
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { toggleIn, useSidebarMemory } from '@/lib/sidebar-memory'
import { useScope } from '@/store/engine-scope'
import { setProtectedSessionsProvider, useSessions } from '@/store/sessions'
import { useApprovals, useAsks, useSecretRequests } from '@/store/approvals'
import { useElementForms } from '@/store/element-forms'
import { AgentTree } from './AgentTree'
import { ProjectIcon, ProjectStyleDialog } from './ProjectStyle'
import { activeRoots, SessionItem } from './SessionItem'

// Installed on first render, not at module init: the provider's slot lives in `store/sessions` (release chunk order).
let protectedInstalled = false
function installProtectedSessions(): void {
  if (protectedInstalled) return
  protectedInstalled = true
  setProtectedSessionsProvider(() => {
    const panes = usePanes.getState()
    const open = chatLeaves(panes.leaves)
    return panes.focused ? [...open, panes.focused] : open
  })
}

export type Row =
  | { key: string; label: string }
  | { key: string; project: string | null; collapsed: boolean }
  | { key: string; archived: number; collapsed: boolean }
  | { key: string; session: SessionSummary; recent?: true }
  | { key: string; tree: string }

const HOUR = 3_600_000
const NO_RECENT: ReadonlyMap<string, number> = new Map()

/**
 * LINGER: the roots that stopped being `active` less than `windowMs` ago, id → when they were last active (epoch
 * ms), most recent first. "Last active" is the newest persisted turn end in the root's tree (`finished_at`, so it
 * survives a reload and never moves on an edit or rename), or `seen` — when this client watched the root leave
 * `active` (a job or terminal ending has no turn end) — whichever is later. `windowMs <= 0` is off.
 */
export function lingeringRoots(
  roots: readonly SessionSummary[],
  subs: ReadonlyMap<string, readonly SessionSummary[]>,
  active: ReadonlySet<string>,
  seen: ReadonlyMap<string, number>,
  now: number,
  windowMs: number,
): ReadonlyMap<string, number> {
  if (windowMs <= 0) return NO_RECENT
  const out: [string, number][] = []
  for (const r of roots) {
    if (active.has(r.id)) continue
    const finished = [r, ...(subs.get(r.id) ?? [])].reduce((max, d) => (d.finished_at ? Math.max(max, Date.parse(d.finished_at)) : max), 0)
    const last = Math.max(finished, seen.get(r.id) ?? 0)
    if (last > 0 && now - last < windowMs) out.push([r.id, last])
  }
  return out.length ? new Map(out.sort((a, b) => b[1] - a[1])) : NO_RECENT
}

/** When the first of `recent` leaves its linger window (epoch ms), `null` when none lingers. */
export const lingerExpiry = (recent: ReadonlyMap<string, number>, windowMs: number): number | null =>
  recent.size ? Math.min(...recent.values()) + windowMs : null

/** Sidebar name of the `null` project bucket (51 §3). */
export const UNGROUPED = 'Ungrouped'

/** Menu label of the project header's new-chat action; `null` is the ungrouped bucket. */
export const newChatLabel = (project: string | null) => (project === null ? 'New chat (no project)' : `New chat in “${project}”`)

/**
 * A collapsible project header (51 §3): the row toggles collapse; the hover `+` opens a new chat in the project, and
 * right-click or the hover `…` (both always shown where the pointer is a finger — phones and iPads — like
 * `SessionItem`'s) opens a menu whose "New chat in <project>" does the same (`openNewChat`: the focused pane when
 * split, else `/?project=`) and whose "Icon & colour…" opens the style dialog (not for Ungrouped). The project's glyph
 * sits left of the name. `create` replaces the new-chat action (the notes list: "New note in <project>").
 */
export function ProjectHeader({
  project,
  collapsed,
  toggle,
  create,
}: {
  project: string | null
  collapsed: boolean
  toggle(): void
  create?: { label: string; run(): void }
}) {
  const navigate = useNavigate()
  const [open, setOpen] = useState(false)
  const newLabel = create?.label ?? newChatLabel(project)
  const onNew = () => (create ? create.run() : openNewChat(navigate, project))
  return (
    <div className="group/menu-item relative min-w-0">
      <button
        type="button"
        className="flex w-full min-w-0 items-center gap-1 overflow-hidden px-2.5 pt-4 pb-1.5 text-xs font-semibold text-fg-secondary pointer-coarse:pr-16"
        aria-expanded={!collapsed}
        onClick={toggle}
        onContextMenu={(e) => {
          e.preventDefault()
          setOpen(true)
        }}
      >
        {collapsed ? <ChevronRight className="size-3 shrink-0" /> : <ChevronDown className="size-3 shrink-0" />}
        <ProjectIcon project={project} className="size-4 shrink-0" />
        <span className="min-w-0 truncate">{project ?? UNGROUPED}</span>
      </button>
      <SidebarMenuAction
        showOnHover
        // A finger's hit area (`after:-inset-2`) is wider: keep the two targets from overlapping.
        className="top-3.5 right-8 pointer-coarse:right-11"
        aria-label={newLabel}
        title={newLabel}
        onClick={(e) => {
          e.stopPropagation()
          onNew()
        }}
      >
        <Plus />
      </SidebarMenuAction>
      <ProjectMenu
        project={project}
        newLabel={newLabel}
        onNew={onNew}
        open={open}
        onOpenChange={setOpen}
        fold={{ collapsed, toggle }}
        trigger={
          <SidebarMenuAction showOnHover className="top-3.5 right-2" aria-label="Project options">
            <MoreHorizontal />
          </SidebarMenuAction>
        }
      />
    </div>
  )
}

/**
 * A project's ⋯ menu (the list's project header, the rail popover's header): new chat in it, "Icon & colour…" (not
 * for Ungrouped) with its dialog, and, where the project folds (`fold`), Expand / Collapse. Controlled, so a
 * right-click can open it; `onOpenChange` also hears the style dialog (open while it is).
 */
export function ProjectMenu({
  project,
  newLabel,
  onNew,
  open,
  onOpenChange,
  fold,
  trigger,
}: {
  project: string | null
  newLabel: string
  onNew(): void
  open: boolean
  onOpenChange(open: boolean): void
  fold?: { collapsed: boolean; toggle(): void }
  trigger: ReactNode
}) {
  const [styling, setStyling] = useState(false)
  return (
    <>
      <DropdownMenu open={open} onOpenChange={onOpenChange}>
        <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
        <DropdownMenuContent side="right" align="start" className="w-48">
          <DropdownMenuItem onSelect={onNew}>{newLabel}</DropdownMenuItem>
          {project !== null && <DropdownMenuItem onSelect={() => setStyling(true)}>Icon &amp; colour…</DropdownMenuItem>}
          {fold && <DropdownMenuItem onSelect={fold.toggle}>{fold.collapsed ? 'Expand' : 'Collapse'}</DropdownMenuItem>}
        </DropdownMenuContent>
      </DropdownMenu>
      {project !== null && <ProjectStyleDialog project={project} open={styling} onOpenChange={setStyling} />}
    </>
  )
}

const DAY = 86_400_000

/** Today / Yesterday / Previous 7 days / Older, by local calendar day of `updated_at`. */
function group(iso: string, now: number): string {
  const start = new Date(now).setHours(0, 0, 0, 0)
  const t = Date.parse(iso)
  if (t >= start) return 'Today'
  if (t >= start - DAY) return 'Yesterday'
  if (t >= start - 7 * DAY) return 'Previous 7 days'
  return 'Older'
}

/**
 * ACTIVE-TOP: every root in `active` first under one `Active` header, wherever it would sit otherwise (pinned, in a
 * collapsed project, archived), and only there. Then pinned top-level sessions under one `Pinned` header, then the
 * rest newest first with day-group headers; the root of every open chat (the URL's and each split pane's) is followed
 * by its agent tree. With any project set (51 §3), unpinned roots are bucketed by project in first-seen order of that
 * ordering, `Ungrouped` last, under collapsible project headers (`collapsed` holds project labels, `''` = ungrouped).
 * Archived roots (51 §3) leave all of that for one `Archived (N)` header at the very bottom, collapsed unless
 * `archivedOpen`; their children only ever render under them (as the tree of an open chat), never as orphans above.
 * LINGER: `recent` (id → last active, from `lingeringRoots`) roots that are no longer active stay in the same `Active`
 * section below the active ones, most recently active first and marked `recent`, and likewise only there; the
 * section's header shows when either set has a row.
 */
export function buildRows(
  sessions: SessionSummary[],
  open: readonly string[],
  collapsed: ReadonlySet<string> = new Set(),
  archivedOpen = false,
  active: ReadonlySet<string> = new Set(),
  recent: ReadonlyMap<string, number> = NO_RECENT,
): Row[] {
  const now = Date.now()
  const roots = new Set(open.map((id) => rootOf(sessions, id)))
  const rows: Row[] = []
  const push = (s: SessionSummary, lingering = false) => {
    rows.push(lingering ? { key: s.id, session: s, recent: true } : { key: s.id, session: s })
    if (roots.has(s.id)) rows.push({ key: `t:${s.id}`, tree: s.id })
  }
  // A roster desk (`desk` set) is never a chat row — pinned, archived or in a project; the Desks group is its place. Nor is an
  // advisor (125 §8.5), nor an autoresearch study session (140 §13 Revision 2: the Study view is its place).
  const all = sessions.filter((s) => isRootChat(s, sessions) && s.desk == null && notAdvisor(s) && notStudy(s)).sort((a, b) => b.updated_at.localeCompare(a.updated_at))
  const hot = all.filter((s) => active.has(s.id))
  const warm = all.filter((s) => !active.has(s.id) && recent.has(s.id)).sort((a, b) => recent.get(b.id)! - recent.get(a.id)!)
  if (hot.length || warm.length) {
    rows.push({ key: 'h:active', label: 'Active' })
    hot.forEach((s) => push(s))
    warm.forEach((s) => push(s, true))
  }
  const rest = all.filter((s) => !active.has(s.id) && !recent.has(s.id))
  const top = rest.filter((s) => !s.archived)
  const pinned = top.filter((s) => s.pinned)
  if (pinned.length) {
    rows.push({ key: 'h:pinned', label: 'Pinned' })
    pinned.forEach((s) => push(s))
  }
  const buckets = new Map<string | null, SessionSummary[]>()
  for (const s of top) {
    if (s.pinned) continue
    const list = buckets.get(s.project)
    if (list) list.push(s)
    else buckets.set(s.project, [s])
  }
  const ungrouped = buckets.get(null)
  buckets.delete(null)
  if (ungrouped) buckets.set(null, ungrouped)
  const grouped = buckets.size > 1 || (!ungrouped && buckets.size > 0)
  for (const [project, list] of buckets) {
    if (grouped) {
      const isCollapsed = collapsed.has(project ?? '')
      rows.push({ key: `p:${project ?? ''}`, project, collapsed: isCollapsed })
      if (isCollapsed) continue
    }
    let label = ''
    for (const s of list) {
      const g = group(s.updated_at, now)
      if (g !== label) rows.push({ key: `h:${project ?? ''}:${g}`, label: (label = g) })
      push(s)
    }
  }
  const archived = rest.filter((s) => s.archived)
  if (archived.length) {
    rows.push({ key: 'p:archived', archived: archived.length, collapsed: !archivedOpen })
    if (archivedOpen) archived.forEach((s) => push(s))
  }
  return rows
}

type Box = { getBoundingClientRect(): { top: number } }

/** Where the list starts inside its scroll container, in scroll coordinates: the height of everything above it. */
export const listOffset = (scrollEl: Box & { scrollTop: number }, list: Box): number =>
  Math.max(0, Math.round(list.getBoundingClientRect().top - scrollEl.getBoundingClientRect().top + scrollEl.scrollTop))

/**
 * Feed `onChange` the list's offset now and whenever the content above it changes height — Desks filling in once
 * the agents query resolves, a group collapsing, a resize rewrapping labels — by observing every sibling before the
 * list. The virtualizer's `scrollMargin` must track this: it culls rows from the scroll offset, and a list that
 * starts `offset` px down the scroller has its first `offset` px of visible rows below the window otherwise.
 */
export function watchListOffset(
  scrollEl: Box & { scrollTop: number; children: ArrayLike<Element> },
  list: Element & Box,
  onChange: (offset: number) => void,
  Observer: typeof ResizeObserver = ResizeObserver,
): () => void {
  const ro = new Observer(() => onChange(listOffset(scrollEl, list)))
  for (let i = 0; i < scrollEl.children.length; i++) {
    const el = scrollEl.children[i]
    if (!el || el === list) break
    ro.observe(el)
  }
  onChange(listOffset(scrollEl, list))
  return () => ro.disconnect()
}

/** Filter `sessions` to those whose root session belongs to `lens` (Main includes everything incl. Unfiled). */
export function filterSessionsByLens(sessions: readonly SessionSummary[], lens: Lens): SessionSummary[] {
  const visible = sessions.filter((s) => s.kind !== 'system')
  if (lens.id === MAIN_ID || lens.projects === null) return visible
  const byId = new Map(visible.map((s) => [s.id, s]))
  const rootProject = (s: SessionSummary): string | null => {
    const visited = new Set<string>()
    let cur: SessionSummary | undefined = s
    while (cur) {
      if (cur.project) return cur.project
      if (!cur.parent || visited.has(cur.parent)) break
      visited.add(cur.id)
      cur = byId.get(cur.parent)
    }
    return null
  }
  return visible.filter((s) => inLens(lens, rootProject(s)))
}

/** Running root sessions outside `lens` (for the `"N running elsewhere"` pill in sidebar & rail). */
export function runningOutsideLens(
  roots: readonly SessionSummary[],
  activeSet: ReadonlySet<string>,
  lens: Lens,
): SessionSummary[] {
  if (lens.id === MAIN_ID || lens.projects === null || activeSet.size === 0) return []
  return roots.filter(
    (s) =>
      activeSet.has(s.id) &&
      s.desk == null &&
      notAdvisor(s) &&
      notStudy(s) &&
      !inLens(lens, s.project),
  )
}

/**
 * What the chat list and the collapsed rail's sections are built from: `list_sessions`, its subtrees, the roots in
 * `Active` (ACTIVE-TOP) and those lingering there (LINGER), and which sessions wait on the user (`prompting`).
 * Scoped to the active Space lens; running chats outside the Space are returned in `runningElsewhere`.
 */
export function useSidebarSessions() {
  const canQuery1 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const activeLens = useActiveLens()
  const { data: allSessions = [] } = useQuery({ enabled: canQuery1, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const allSubs = useMemo(() => subtrees(allSessions), [allSessions])
  const allRoots = useMemo(() => allSessions.filter((s) => isRootChat(s, allSessions)), [allSessions])
  const approvals = useApprovals((s) => s.pending)
  const asks = useAsks((s) => s.pending)
  const secrets = useSecretRequests((s) => s.pending)
  // 209 §4.10: a form card waits on the user like a prompt does.
  const forms = useElementForms((s) => s.pending)
  const prompting = useMemo(
    () => new Set([...approvals, ...asks, ...secrets, ...Object.values(forms)].map((p) => p.session)),
    [approvals, asks, secrets, forms],
  )
  const { sessions: sessionsStore } = useScope()
  const activeSessionsKey = useSessions((s) => s.activeSessionsKey)
  // Driven by O(1) `activeSessionsKey` so 60 Hz streaming deltas never re-scan 1,500+ sessions.
  const hot = useMemo(
    () => activeRoots(allRoots, allSubs, sessionsStore.getState().sessions, prompting).join('\n'),
    [allRoots, allSubs, prompting, activeSessionsKey, sessionsStore],
  )
  const allActiveSet = useMemo(() => new Set(hot ? hot.split('\n') : []), [hot])
  // LINGER: when this client watched each root leave `active` (a job or terminal ends with no persisted turn end).
  const [seen, setSeen] = useState<ReadonlyMap<string, number>>(() => new Map())
  const [now, setNow] = useState(() => Date.now())
  const wasActive = useRef(allActiveSet)
  useEffect(() => {
    const left = [...wasActive.current].filter((id) => !allActiveSet.has(id))
    wasActive.current = allActiveSet
    if (!left.length) return
    const t = Date.now()
    setSeen((prev) => new Map([...prev, ...left.map((id): [string, number] => [id, t])]))
    setNow(t)
  }, [allActiveSet])
  const windowMs = useLinger((s) => s.hours) * HOUR
  // Keyed by a joined string like `hot`, so the map (and the rows) stay the same object until a root enters or leaves.
  const recentKey = useMemo(
    () => [...lingeringRoots(allRoots, allSubs, allActiveSet, seen, now, windowMs)].map(([id, t]) => `${id} ${t}`).join('\n'),
    [allRoots, allSubs, allActiveSet, seen, now, windowMs],
  )
  const allRecent = useMemo(
    (): ReadonlyMap<string, number> => new Map(recentKey ? recentKey.split('\n').map((l): [string, number] => { const [id = '', t = '0'] = l.split(' '); return [id, Number(t)] }) : []),
    [recentKey],
  )
  // Re-evaluate when the first lingering root's window ends, so it files back into its place on time.
  useEffect(() => {
    const at = lingerExpiry(allRecent, windowMs)
    if (at === null) return
    const timer = setTimeout(() => setNow(Date.now()), Math.max(0, at - Date.now()) + 250)
    return () => clearTimeout(timer)
  }, [allRecent, windowMs])

  const sessions = useMemo(() => filterSessionsByLens(allSessions, activeLens), [allSessions, activeLens])
  const visibleIds = useMemo(() => new Set(sessions.map((s) => s.id)), [sessions])
  const subs = useMemo(() => (activeLens.id === MAIN_ID ? allSubs : subtrees(sessions)), [activeLens.id, allSubs, sessions])
  const activeSet = useMemo(() => {
    if (activeLens.id === MAIN_ID) return allActiveSet
    const scoped = new Set<string>()
    for (const id of allActiveSet) if (visibleIds.has(id)) scoped.add(id)
    return scoped
  }, [activeLens.id, allActiveSet, visibleIds])
  const recent = useMemo(() => {
    if (activeLens.id === MAIN_ID) return allRecent
    const scoped = new Map<string, number>()
    for (const [id, t] of allRecent) if (visibleIds.has(id)) scoped.set(id, t)
    return scoped
  }, [activeLens.id, allRecent, visibleIds])
  const runningElsewhere = useMemo(
    () => runningOutsideLens(allRoots, allActiveSet, activeLens),
    [allRoots, allActiveSet, activeLens],
  )
  return { sessions, subs, activeSet, recent, prompting, runningElsewhere }
}

/** The row heights the sidebar's list last measured (`takeSnapshot`), for its next mount. */
let remembered: VirtualItem[] = []

/** Which chat-list groups are folded and whether Archived is open: the sidebar's (remembered, `persist`) or a private copy. */
function useFolds(persist: boolean) {
  const stored = useSidebarMemory((s) => s.folded)
  const storedArchived = useSidebarMemory((s) => s.archivedOpen)
  const [local, setLocal] = useState<readonly string[]>([])
  const [localArchived, setLocalArchived] = useState(false)
  const folded = persist ? stored : local
  const collapsed = useMemo((): ReadonlySet<string> => new Set(folded), [folded])
  const toggleFold = useCallback(
    (key: string) => (persist ? useSidebarMemory.getState().toggleFolded(key) : setLocal((prev) => toggleIn(prev, key))),
    [persist],
  )
  const unfold = useCallback(
    (key: string) => (persist ? useSidebarMemory.getState().unfold(key) : setLocal((prev) => prev.filter((k) => k !== key))),
    [persist],
  )
  const toggleArchived = useCallback(
    () => (persist ? useSidebarMemory.getState().toggleArchived() : setLocalArchived((prev) => !prev)),
    [persist],
  )
  return { collapsed, archivedOpen: persist ? storedArchived : localArchived, toggleFold, unfold, toggleArchived }
}

/**
 * The chat list (`list_sessions`), virtualized on the sidebar's scroll container.
 * ⌘-click toggles a chat into a selection, ⇧-click extends it from the last one
 * (Finder rules); a bar deletes or archives them together. Esc clears. The bar is
 * portaled into `barEl`, the sidebar's slot below the scroll container, so it stays
 * visible while the list scrolls. (It used to be a `sticky bottom-0` child of the
 * scroller, which is a flex column: the `<ul>` is a shrinkable flex item whose only
 * content is absolutely positioned, so past the viewport its virtualizer height
 * collapsed to the leftover space, the bar's static position landed right under it
 * and sticky — a one-sided constraint — let it scroll away with the list.)
 * `tick` (the broadcast picker, with `barEl` null): the same rows, each session a checkbox (`Ticks`); the rail's
 * reveal stays the sidebar's.
 */
export function SessionList({
  scrollEl,
  barEl,
  active,
  tick,
}: {
  scrollEl: HTMLDivElement | null
  barEl: HTMLDivElement | null
  active: string | undefined
  tick?: Ticks
}) {
  installProtectedSessions()
  const { sessions, subs, activeSet, recent, runningElsewhere = [] } = useSidebarSessions()
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  // The sidebar remembers its folds across a close (a phone's Sheet unmounts); the broadcast picker's (`tick`) are its own.
  const { collapsed, archivedOpen, toggleFold, unfold, toggleArchived } = useFolds(!tick)
  const isMobile = useSidebarIsMobile()
  const leaves = usePanes((s) => s.leaves)
  const open = useMemo(() => (!isMobile && leaves.length ? chatLeaves(leaves) : active ? [active] : []), [isMobile, leaves, active])
  const openSet = useMemo(() => new Set(open), [open])
  const rows = useMemo(
    () => buildRows(sessions, open, collapsed, archivedOpen, activeSet, recent),
    [sessions, open, collapsed, archivedOpen, activeSet, recent],
  )
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set())
  const [confirming, setConfirming] = useState(false)
  // Every selected row is archived: the bar offers Unarchive instead of Archive.
  const allArchived = useMemo(() => {
    if (selected.size === 0) return false
    const byId = new Map(sessions.map((s) => [s.id, s]))
    for (const id of selected) if (!byId.get(id)?.archived) return false
    return true
  }, [selected, sessions])
  // Visible top-level order for ⇧-click ranges, and the range's start; refs so
  // `select` stays stable and the memoized items do not re-render per list change.
  const orderList = useMemo(() => rows.flatMap((r) => ('session' in r ? [r.session.id] : [])), [rows])
  const order = useRef<string[]>(orderList)
  order.current = orderList
  const anchor = useRef<string | null>(null)

  const select = useCallback((id: string, mode: SelectMode) => {
    if (mode === 'toggle') anchor.current = id
    setSelected((prev) => nextSelection(prev, order.current, anchor.current, id, mode))
  }, [])

  useEffect(() => {
    if (!selected.size) return
    // Radix prevents default when Esc closes the confirm dialog: that press must not also drop the selection.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.defaultPrevented) select('', 'clear')
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [selected.size > 0, select])

  const remove = async () => {
    const ids = [...selected]
    // 183 §4.4: one routed call per session; one whose owner is unreachable parks behind its chat's card (fulfils
    // `undefined`): it stays selected, and is no error.
    const results = await Promise.allSettled(ids.map((id) => routed(id, async () => (await api.delete_session(id), true))))
    const failed = ids.filter((_, i) => results[i]?.status !== 'fulfilled' || !results[i].value)
    setSelected(new Set(failed))
    const rejected = results.filter((r) => r.status === 'rejected')
    if (rejected.length) {
      const first = rejected[0]?.reason
      toast.error(`${rejected.length} of ${ids.length} not deleted: ${first instanceof Error ? first.message : String(first)}`)
    }
    const root = rootOf(sessions, active)
    if (root && ids.includes(root) && !failed.includes(root)) void navigate({ to: '/' })
  }

  const archive = async () => {
    const ids = [...selected]
    const results = await Promise.allSettled(ids.map((id) => routed(id, async () => (await api.archive_session(id, !allArchived), true))))
    const failed = ids.filter((_, i) => results[i]?.status !== 'fulfilled' || !results[i].value)
    setSelected(new Set(failed))
    const rejected = results.filter((r) => r.status === 'rejected')
    if (rejected.length) {
      const first = rejected[0]?.reason
      toast.error(`${rejected.length} of ${ids.length} not ${allArchived ? 'unarchived' : 'archived'}: ${first instanceof Error ? first.message : String(first)}`)
    }
    void qc.invalidateQueries({ queryKey: queryKeys.sessions })
  }

  // The list sits under the sidebar's menu (Chat · Inbox · … · Costs · Desks) in the same
  // scroller: `scrollMargin` is that content's height, tracked live (`watchListOffset`), so the virtual window
  // is culled from where the list really starts. Item starts include it; the translate takes it back out.
  const list = useRef<HTMLUListElement>(null)
  const [offset, setOffset] = useState(0)
  useLayoutEffect(() => {
    if (!scrollEl || !list.current) return
    return watchListOffset(scrollEl, list.current, setOffset)
  }, [scrollEl])
  const getScrollElement = useCallback(() => scrollEl, [scrollEl])
  // Depend on `rows`: `@tanstack/virtual-core` memoizes measurements on `[count, getItemKey, ...]`, so a
  // ref-backed `getItemKey` with `[]` deps leaves stale keys, sizes and `start` offsets whenever `rows`
  // reorders or swaps entries at the same length (Active reordering, open chat switching).
  const estimateSize = useCallback(
    (i: number) => {
      const row = rows[i]
      if (!row) return 36
      if ('session' in row) {
        const s = row.session
        return s.pinned || openSet.has(s.id) || s.id === active || activeSet.has(s.id) || Boolean(row.recent) || s.running ? 56 : 40
      }
      return 'tree' in row ? 40 : 36
    },
    [rows, openSet, active, activeSet],
  )
  const getItemKey = useCallback((i: number) => rows[i]?.key ?? i, [rows])
  // Measure live DOM height on ref mount/remount instead of virtual-core's default `!entry` cache hit, so an
  // `AgentTree` whose children changed while unmounted never paints with its old height.
  const measureElement = useCallback(
    (el: Element, entry: ResizeObserverEntry | undefined) =>
      Math.round(entry?.borderBoxSize?.[0]?.blockSize ?? (el as HTMLElement).offsetHeight),
    [],
  )
  const v = useVirtualizer({
    initialMeasurementsCache: remembered,
    count: rows.length,
    getScrollElement,
    scrollMargin: offset,
    estimateSize,
    measureElement,
    overscan: 8,
    getItemKey,
  })
  // Closing the sidebar (a phone's Sheet unmounts) keeps the row heights measured so far: a remount that starts from the
  // estimates would lay the rows above the remembered scroll offset out differently, and the same offset shows other rows.
  useEffect(
    () => () => {
      if (!tick) remembered = v.takeSnapshot()
    },
    [v, tick],
  )
  // The rail's "Show all N →" expanded the sidebar for one section: open it if collapsed (the rows rebuild and this runs
  // again), then scroll its header to the top. `p:` without a header row (no projects) is the plain list's first day.
  const reveal = useSidebarReveal((s) => s.key)
  useEffect(() => {
    if (tick || (!reveal?.startsWith('h:') && !reveal?.startsWith('p:'))) return
    if (!scrollEl) return
    const project = reveal.slice(2)
    if (reveal.startsWith('p:') && collapsed.has(project)) {
      unfold(project)
      return
    }
    const i = rows.findIndex((r) => r.key === reveal)
    const at = i >= 0 || reveal !== 'p:' ? i : rows.findIndex((r) => r.key.startsWith('h::'))
    if (at < 0) return takeReveal()
    // A frame later: the list's offset (`scrollMargin`) is measured by then.
    const frame = requestAnimationFrame(() => {
      v.scrollToIndex(at, { align: 'start' })
      takeReveal()
    })
    return () => cancelAnimationFrame(frame)
  }, [reveal, scrollEl, rows, collapsed, unfold, v, tick])
  return (
    <>
      {runningElsewhere.length > 0 && !tick && (
        <div className="shrink-0 px-2.5 pt-2 pb-1">
          {runningElsewhere.length === 1 ? (
            <button
              type="button"
              data-testid="running-elsewhere-pill"
              onClick={() => {
                const s = runningElsewhere[0]!
                openAcrossLenses(
                  { kind: 'session', id: s.id, project: s.project, title: s.title ?? undefined },
                  { navigate: (href) => navigate({ href }) },
                )
              }}
              className="inline-flex max-w-full items-center gap-1.5 rounded-full border border-border-subtle bg-layer-2 px-2.5 py-0.5 text-[11px] text-fg-secondary transition-colors hover:bg-accent hover:text-foreground"
            >
              <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden />
              <span className="truncate">1 running elsewhere</span>
            </button>
          ) : (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  data-testid="running-elsewhere-pill"
                  className="inline-flex max-w-full items-center gap-1.5 rounded-full border border-border-subtle bg-layer-2 px-2.5 py-0.5 text-[11px] text-fg-secondary transition-colors hover:bg-accent hover:text-foreground"
                >
                  <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden />
                  <span className="truncate">{runningElsewhere.length} running elsewhere</span>
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-64">
                {runningElsewhere.map((s) => (
                  <DropdownMenuItem
                    key={s.id}
                    onSelect={() =>
                      openAcrossLenses(
                        { kind: 'session', id: s.id, project: s.project, title: s.title ?? undefined },
                        { navigate: (href) => navigate({ href }) },
                      )
                    }
                  >
                    <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden />
                    <span className="min-w-0 flex-1 truncate">{s.title?.trim() || 'Untitled chat'}</span>
                    <span className="shrink-0 text-[10px] text-fg-tertiary">{s.project ?? 'Unfiled'}</span>
                  </DropdownMenuItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      )}
      {/* `shrink-0`: a flex item of the scroller; without it the column layout squeezes the measured height away. */}
      <ul ref={list} className="relative block w-full min-w-0 shrink-0" style={{ height: v.getTotalSize() }}>
        {v.getVirtualItems().map((item) => {
          const row = rows[item.index]
          if (!row) return null
          return (
            <li
              key={item.key}
              data-index={item.index}
              ref={v.measureElement}
              // A lingering root (no longer active) sits a little quieter below the working ones.
              // `px-1.5` lives on the `<li>` (not `<ul>`): `absolute left-0 w-full` ignores the containing block's padding.
              className={cn('absolute top-0 left-0 w-full min-w-0 px-1.5', 'recent' in row && row.recent && 'opacity-70')}
              style={{ transform: `translateY(${item.start - offset}px)` }}
            >
              {'project' in row ? (
                <ProjectHeader
                  project={row.project}
                  collapsed={row.collapsed}
                  toggle={() => toggleFold(row.project ?? '')}
                />
              ) : 'archived' in row ? (
                <button
                  type="button"
                  className="flex w-full min-w-0 items-center gap-1 overflow-hidden px-2.5 pt-4 pb-1.5 text-xs font-semibold text-fg-tertiary"
                  aria-expanded={!row.collapsed}
                  onClick={toggleArchived}
                >
                  {row.collapsed ? <ChevronRight className="size-3 shrink-0" /> : <ChevronDown className="size-3 shrink-0" />}
                  <span className="min-w-0 truncate">Archived ({row.archived})</span>
                </button>
              ) : 'label' in row ? (
                <div className="truncate px-2.5 pt-4 pb-1.5 text-xs font-medium text-fg-tertiary">{row.label}</div>
              ) : 'session' in row ? (
                <SessionItem
                  id={row.session.id}
                  title={row.session.title}
                  created={row.session.created_at}
                  updatedAt={row.session.updated_at}
                  finishedAt={row.session.finished_at}
                  tags={row.session.tags}
                  pinned={row.session.pinned}
                  archived={row.session.archived}
                  project={row.session.project}
                  owner={row.session.owner}
                  epoch={row.session.epoch}
                  here={row.session.here}
                  remoteEngine={row.session.remote_engine}
                  meshId={row.session.mesh_id ?? null}
                  running={row.session.running}
                  endless={row.session.memory === 'endless'}
                  log={row.session.memory === 'log'}
                  memory={row.session.memory}
                  agent={row.session.agent}
                  model={row.session.model}
                  harnessModel={row.session.harness_model}
                  subagents={subs.get(row.session.id)}
                  active={row.session.id === active}
                  inActiveSection={activeSet.has(row.session.id) || Boolean(row.recent)}
                  openInPane={openSet.has(row.session.id)}
                  selected={selected.has(row.session.id)}
                  selecting={selected.size > 0}
                  select={select}
                  ticked={tick?.ids.has(row.session.id)}
                  tick={tick?.toggle}
                />
              ) : (
                <AgentTree session={row.tree} active={active} tick={tick} />
              )}
            </li>
          )
        })}
      </ul>
      {selected.size > 0 &&
        barEl &&
        createPortal(
          <div data-sidebar="select-bar" className="flex items-center gap-0.5 border-t border-border-subtle bg-sidebar px-2 py-2 text-sm">
            <span className="flex-1 truncate pl-1">{selected.size} selected</span>
            <Button variant="ghost" size="icon-sm" aria-label="Clear selection" title="Clear selection" onClick={() => select('', 'clear')}>
              <X />
            </Button>
            <Button variant="ghost" size="sm" onClick={() => void archive()}>
              {allArchived ? 'Unarchive' : 'Archive'}
            </Button>
            <Button variant="destructive" size="sm" onClick={() => setConfirming(true)}>
              Delete
            </Button>
          </div>,
          barEl,
        )}
      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete {selected.size === 1 ? 'this chat' : `${selected.size} chats`}?</AlertDialogTitle>
            <AlertDialogDescription>Any subagent chats under them go too. This cannot be undone.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => void remove()}>Delete</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
