// Design 248: three-lane, effort-grouped Attention Inbox (desktop + phone) with printed order rule,
// right peek pane, digest lane with Mark seen, and NO GraphRegion (graph moved to `/activity`).
// Theme tokens only — zero hex literals.
import { Link, Outlet, useNavigate, useParams, useSearch } from '@tanstack/react-router'
import { createContext, type FocusEvent, type KeyboardEvent, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { ChevronLeft, Plus, Search, X } from 'lucide-react'
import { LiveSession } from '@/components/chat/LiveSession'
import { BriefMeButton, BriefingDock } from '@/components/briefing/BriefingDock'
import { PhoneBriefMeButton, PhoneBriefingSheet } from '@/components/briefing/phone/PhoneBriefingSheet'
import { briefItemInfo } from '@/components/briefing/model'
import { NewChat } from '@/components/chat/NewChatPane'
import { snoozeUntil } from '@/components/hud/model'
import { SEEN_ON_SCREEN, useAttention } from '@/components/hud/queries'
import { SidebarLead } from '@/components/nav/SectionBand'
import { useProfileOffers } from '@/components/profiles/queries'
import { useInsideTile } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { SafeChrome } from '@/components/ui/safe-chrome'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { useSidebar } from '@/components/ui/sidebar'
import { Skeleton } from '@/components/ui/skeleton'
import { useIsMobile } from '@/hooks/use-mobile'
import { isMacDesktop } from '@/lib/hotkeys'
import { useSpaces } from '@/lib/lens'
import { useOnboarding } from '@/lib/onboarding/state'
import { cornerPad } from '@/lib/sidebar-corner'
import { cn } from '@/lib/utils'
import type { AttentionItem, AttentionLane } from '@/rpc/bindings/method.roster.output'
import { BulkBar } from './BulkBar'
import { DigestCard, EffortCard, RequestRow, WhenYouCanCard } from './EffortCard'
import { effortBgClass, effortColorVar, effortGlyph } from './effort-style'
import { Offers } from './Offers'
import {
  EMPTY_FILTER,
  GROUPINGS,
  ORDER_RULE,
  type Entry,
  type GroupingMode,
  type ListFilter,
  type ProjectFilter,
  type SpaceFilter,
  allApprovals,
  digestSummary,
  entryHead,
  entryIds,
  entryItems,
  focusAfter,
  formatWaitSpan,
  groupByAsker,
  groupByEffort,
  lane1Stats,
  moveFocus,
  nextTick,
  opensFirst,
  orderOldestFirst,
  paneAfter,
  partitionLanes,
  projectsOf,
  pruneFilter,
  selectEntries,
  selectedIds,
  spaceCounts,
} from './model'
import { useAttentionBulk, useInboxActions } from './queries'

/** Design 248 §8: grouping mode persisted under `attention.view.grouping`. */
const GROUPING_KEY = 'attention.view.grouping'
const FILTER_KEY = 'attention.view.filter'

function readGrouping(): GroupingMode {
  try {
    const raw = localStorage.getItem(GROUPING_KEY)
    if (raw === 'effort' || raw === 'asker' || raw === 'flat') return raw
  } catch {
    // Storage unavailable.
  }
  return 'effort'
}

function saveGrouping(g: GroupingMode) {
  try {
    localStorage.setItem(GROUPING_KEY, g)
  } catch {
    // Ignore quota / private mode.
  }
}

function readFilter(): ListFilter {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(FILTER_KEY) ?? 'null')
    if (typeof v !== 'object' || v === null) return EMPTY_FILTER
    const o = v as { project?: unknown; space?: unknown }
    const p = o.project as { type?: unknown; name?: unknown } | undefined
    const project: ProjectFilter =
      p?.type === 'none' ? { type: 'none' } : p?.type === 'project' && typeof p.name === 'string' ? { type: 'project', name: p.name } : { type: 'all' }
    const sp = o.space as { type?: unknown; id?: unknown } | undefined
    const space: SpaceFilter = sp?.type === 'space' && typeof sp.id === 'string' ? { type: 'space', id: sp.id } : { type: 'all' }
    return { project, space, query: '' }
  } catch {
    return EMPTY_FILTER
  }
}

function saveFilter(f: ListFilter) {
  try {
    localStorage.setItem(FILTER_KEY, JSON.stringify({ project: f.project, space: f.space ?? { type: 'all' } }))
  } catch {
    // Ignore quota / private mode.
  }
}

/** Shared context so `/attention` index & detail routes read the visible entry order and live clock. */
const ViewContext = createContext<{ entries: readonly Entry[]; now: number } | null>(null)
export const useAttentionView = () => useContext(ViewContext)

/** Keys stay out of the way of interactive controls. */
export const CONTROL =
  'button,a,input,textarea,select,[contenteditable="true"],[role="menu"],[role="menuitem"],[role="dialog"],[role="combobox"],[role="listbox"],[role="option"],[role="checkbox"]'

const projectValue = (p: ProjectFilter): string => (p.type === 'project' ? `p:${p.name}` : p.type)
const projectFrom = (v: string): ProjectFilter => (v === 'all' ? { type: 'all' } : v === 'none' ? { type: 'none' } : { type: 'project', name: v.slice(2) })
const spaceValue = (s: SpaceFilter | undefined): string => (s?.type === 'space' ? `s:${s.id}` : 'all')
const spaceFrom = (v: string): SpaceFilter => (v === 'all' ? { type: 'all' } : { type: 'space', id: v.slice(2) })

function PaneBar({ onBack }: { onBack: () => void }) {
  return (
    <div className="flex h-9 shrink-0 items-center border-b border-border-subtle px-2">
      <Button size="xs" variant="ghost" onClick={onBack}>
        <ChevronLeft />
        Inbox
      </Button>
    </div>
  )
}

function LaneHeading({
  tone,
  title,
  count,
  subtitle,
}: {
  tone: 'danger' | 'warning' | 'muted'
  title: string
  count: number
  subtitle?: string
}) {
  return (
    <div className="mt-5 mb-2.5 flex items-baseline gap-2 first:mt-3">
      <span
        aria-hidden
        className={cn(
          'size-2 shrink-0 self-center rounded-full',
          tone === 'danger' ? 'bg-danger' : tone === 'warning' ? 'bg-warning' : 'bg-fg-tertiary',
        )}
      />
      <h2 className="text-[13px] font-semibold tracking-[0.01em] text-foreground">{title}</h2>
      <span className="text-[13px] font-semibold tabular-nums text-fg-tertiary">{count}</span>
      {subtitle && <span className="text-[11.5px] text-fg-tertiary">— {subtitle}</span>}
    </div>
  )
}

/** Design 248 §4.6: First-run empty state (zero items across all lanes). */
function FirstRunEmpty() {
  return (
    <div className="mt-4 rounded-[10px] border border-border-subtle bg-layer-1 px-5 py-5">
      <p className="text-sm font-semibold text-foreground">Nothing is stopped on you.</p>
      <p className="mt-1.5 text-[13px] leading-relaxed text-fg-secondary">
        Agents keep working on their own and appear here only when they need your answer — approvals, questions, decisions,
        or secrets that require your screen. Finished work and notices collect quietly in the digest below.
      </p>
      <p className="mt-2.5 text-xs text-fg-tertiary">
        Want theuth to answer routine requests for you?{' '}
        <Link to="/settings/$tab" params={{ tab: 'double' }} className="font-medium text-foreground underline underline-offset-2">
          Teach theuth in Settings › Double
        </Link>
        .
      </p>
    </div>
  )
}

/** Design 248 §4.6: Zero items in lane 1 while lane 2 or digest still has items. */
function Lane1Clear() {
  return (
    <div
      data-testid="lane1-empty"
      className="mb-3 rounded-[10px] border border-border-subtle bg-layer-1 px-4 py-3 text-[13px] text-fg-secondary"
    >
      Nothing is stopped on you.
    </div>
  )
}

export function Page() {
  useEffect(() => useOnboarding.getState().markVisited('inbox'), [])
  const sidebar = useSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  const mobile = useIsMobile()
  const attention = useAttention()
  const offerCount = useProfileOffers().data?.length ?? 0
  const bulk = useAttentionBulk()
  const act = useInboxActions()
  const navigate = useNavigate()
  const { id: active } = useParams({ strict: false })
  const search = useSearch({ strict: false }) as { chat?: string; new?: true }
  const items = attention.data

  const [grouping, setGroupingState] = useState<GroupingMode>(readGrouping)
  const [filter, setFilterState] = useState<ListFilter>(readFilter)
  const [mobileLane, setMobileLane] = useState<AttentionLane>('stopped')
  const [selection, setSelection] = useState<ReadonlySet<string>>(() => new Set())
  const [anchor, setAnchor] = useState<string | null>(null)
  const [focus, setFocus] = useState<string | null>(null)
  const [expandedStacks, setExpandedStacks] = useState<ReadonlySet<string>>(() => new Set())
  const [replyKey, setReplyKey] = useState<string | null>(null)
  const [now, setNow] = useState(Date.now)

  const setGrouping = useCallback((next: GroupingMode) => {
    setGroupingState(next)
    saveGrouping(next)
  }, [])
  const setFilter = useCallback((next: ListFilter) => {
    setFilterState(next)
    saveFilter(next)
  }, [])

  const { spaces } = useSpaces()
  const live = useMemo(() => (items ?? []).filter((i) => typeof i.expires_ms !== 'number' || i.expires_ms > now), [items, now])
  const lanes = useMemo(() => partitionLanes(items ?? [], filter, now, spaces), [items, filter, now, spaces])

  // Same input → same order on desktop & phone.
  const stoppedEfforts = useMemo(() => groupByEffort(lanes.stopped, now), [lanes.stopped, now])
  const stoppedAskers = useMemo(() => groupByAsker(lanes.stopped, now), [lanes.stopped, now])
  const stoppedFlat = useMemo(() => orderOldestFirst(lanes.stopped), [lanes.stopped])
  const digest = useMemo(() => digestSummary(lanes.digest), [lanes.digest])

  // Flat ordered entries across lanes (for keyboard J/K, selection, and peek pane advancement).
  const entries: Entry[] = useMemo(() => {
    const lane1Entries: Entry[] =
      grouping === 'effort'
        ? stoppedEfforts.flatMap((g) => g.entries)
        : grouping === 'asker'
          ? stoppedAskers.flatMap((g) => g.entries)
          : stoppedFlat.map((item) => ({ type: 'item', key: item.id, item }))
    const lane2Entries: Entry[] = lanes.whenYouCan.map((item) => ({ type: 'item', key: item.id, item }))
    const lane3Entries: Entry[] = digest.items.map((item) => ({ type: 'item', key: item.id, item }))
    return [...lane1Entries, ...lane2Entries, ...lane3Entries]
  }, [grouping, stoppedEfforts, stoppedAskers, stoppedFlat, lanes.whenYouCan, digest.items])

  const keys = useMemo(() => entries.map((e) => e.key), [entries])
  const shownIds = useMemo(() => entries.flatMap(entryIds), [entries])
  const stats = useMemo(() => lane1Stats(live, now), [live, now])
  const projects = useMemo(() => projectsOf(live), [live])
  const spaceOpts = useMemo(() => spaceCounts(live, spaces), [live, spaces])
  const validSpaceIds = useMemo(() => spaces.map((s) => s.id), [spaces])
  const activeSpaceId = filter.space?.type === 'space' ? filter.space.id : null
  const activeSpaceFilter = activeSpaceId ? (spaces.find((s) => s.id === activeSpaceId) ?? null) : null
  const filtered = filter.project.type !== 'all' || filter.space?.type === 'space' || filter.query !== ''

  const searchRef = useRef<HTMLInputElement>(null)
  const scrollRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const t = setTimeout(() => setNow(Date.now()), nextTick(entries.flatMap(entryItems), now))
    return () => clearTimeout(t)
  }, [entries, now])

  useEffect(() => {
    if (!items) return
    const pruned = pruneFilter(
      filter,
      projects.map((p) => p.name),
      validSpaceIds,
    )
    if (pruned !== filter) setFilter(pruned)
  }, [items, filter, projects, validSpaceIds, setFilter])

  useEffect(() => {
    const present = new Set(shownIds)
    setSelection((prev) => {
      const kept = [...prev].filter((id) => present.has(id))
      return kept.length === prev.size ? prev : new Set(kept)
    })
  }, [shownIds])

  const prevEntries = useRef(entries)
  useEffect(() => {
    const prev = prevEntries.current
    prevEntries.current = entries
    if (!active || !items || SEEN_ON_SCREEN.has(active)) return
    if (items.some((i) => i.id === active) || !prev.some((e) => entryIds(e).includes(active))) return
    const next = mobile ? null : paneAfter(prev, entries, active)
    void (next ? navigate({ to: '/attention/$id', params: { id: next }, search: true }) : navigate({ to: '/attention', search: true }))
  }, [entries, items, active, mobile, navigate])

  const prevKeys = useRef(keys)
  useEffect(() => {
    const prev = prevKeys.current
    prevKeys.current = keys
    if (focus === null || keys.includes(focus)) return
    setFocus(focusAfter(prev, keys, focus))
  }, [keys, focus])

  const select = (key: string, mode: 'toggle' | 'range') => {
    setSelection((prev) => selectEntries(prev, entries, anchor, key, mode))
    setAnchor(key)
    setFocus(key)
  }
  const onSelectRow = (mode: 'toggle' | 'range', key: string) => select(key, mode)
  const keepFailed = (failed: readonly string[]) => {
    setSelection(new Set(failed))
    if (failed.length === 0) setAnchor(null)
  }
  const clearSelection = () => keepFailed([])

  const open = (key: string) => {
    const e = entries.find((x) => x.key === key)
    if (!e) return
    const headId = entryHead(e).id
    setFocus(key)
    void navigate({ to: '/attention/$id', params: { id: headId }, search: {} })
  }

  const expandStack = (key: string, on: boolean) =>
    setExpandedStacks((prev) => {
      const next = new Set(prev)
      if (on) next.add(key)
      else next.delete(key)
      return next
    })

  const pane = search.new ? 'new' : search.chat ? 'chat' : 'attention'
  const paneSearch = (s: { chat: string } | { new: true } | Record<string, never>) =>
    void navigate({ to: active ? '/attention/$id' : '/attention', params: active ? { id: active } : undefined, search: s })
  const openChat = (session: string) => paneSearch({ chat: session })
  const openNew = () => paneSearch({ new: true })
  const closePane = () => paneSearch({})

  const activeItemId = active ?? null
  const focused = entries.find((e) => e.key === focus) ?? entries[0]
  const approvalsOf = (xs: readonly AttentionItem[]) => xs.flatMap((i) => (i.kind === 'approval' && i.approval ? [i.approval] : []))
  const selected = selectedIds(entries, selection)
  const selectedItems = entries.flatMap(entryItems).filter((i) => selection.has(i.id))

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return
    const target = e.target as Element
    if (target !== e.currentTarget && target.closest(CONTROL)) return
    if (bulk.pending) return
    const key = e.key.length === 1 ? e.key.toLowerCase() : e.key
    const handled = () => e.preventDefault()
    switch (key) {
      case 'j':
      case 'k':
        handled()
        setFocus(moveFocus(keys, focus, key === 'j' ? 1 : -1))
        return
      case 'Enter':
      case ' ':
        if (focused) {
          handled()
          open(focused.key)
        }
        return
      case 'a':
      case 'd': {
        if (!focused) return
        const approvals = approvalsOf(entryItems(focused))
        if (approvals.length > 0) {
          handled()
          if (opensFirst(focused, expandedStacks, false)) expandStack(focused.key, true)
          else void bulk.resolve(approvals, key === 'a' ? 'allow' : 'deny')
          return
        }
        if (key === 'a' && focused.type === 'item' && focused.item.kind === 'ask' && focused.item.ask?.questions.length === 1) {
          const q = focused.item.ask.questions[0]
          if (q && q.options.length > 0) {
            handled()
            void act.ask.mutateAsync({ id: focused.item.ask.id, answers: [{ kind: 'choice', index: q.recommended ?? 0 }] }).catch(() => undefined)
          }
        }
        return
      }
      case '1':
      case '2':
      case '3':
      case '4': {
        if (!focused || focused.type !== 'item') return
        const idx = Number(key) - 1
        if (focused.item.kind === 'ask' && focused.item.ask?.questions.length === 1) {
          const q = focused.item.ask.questions[0]
          if (q && idx < q.options.length) {
            handled()
            void act.ask.mutateAsync({ id: focused.item.ask.id, answers: [{ kind: 'choice', index: idx }] }).catch(() => undefined)
          }
        }
        return
      }
      case 'r':
        if (focused && focused.type === 'item' && focused.item.session) {
          handled()
          setReplyKey(focused.key)
        }
        return
      case 'l':
      case 's':
      case 'e': {
        const ids = selection.size > 0 ? selected : focused ? entryIds(focused) : []
        if (ids.length === 0) return
        handled()
        if (focused && opensFirst(focused, expandedStacks, selection.size > 0)) {
          expandStack(focused.key, true)
          return
        }
        const call = key === 'e' ? bulk.dismiss(ids) : bulk.snooze(ids, snoozeUntil('tomorrow'))
        if (selection.size > 0) void call.then((outs) => keepFailed(outs.filter((o) => o.resolution === 'failed').map((o) => o.id)))
        return
      }
      case 'x':
        if (focus !== null && keys.includes(focus)) {
          handled()
          select(focus, e.shiftKey ? 'range' : 'toggle')
        }
        return
      case '/':
        handled()
        searchRef.current?.focus()
        return
      case 'Escape':
        if (e.shiftKey) return
        if (replyKey !== null) {
          handled()
          setReplyKey(null)
        } else if (filter.query) {
          handled()
          setFilter({ ...filter, query: '' })
        } else if (selection.size > 0) {
          handled()
          clearSelection()
        }
        return
    }
  }

  const onFocus = (e: FocusEvent<HTMLDivElement>) => {
    const k = (e.target as Element).closest('[data-entry-key]')?.getAttribute('data-entry-key')
    if (k) setFocus(k)
    else if (focus === null) setFocus(keys[0] ?? null)
  }

  // 248 §5.5: a transcript sentence names its item — focus that card and bring it into view.
  const focusItem = (id: string) => {
    const e = entries.find((x) => entryIds(x).includes(id))
    if (!e) return
    setFocus(e.key)
    requestAnimationFrame(() =>
      scrollRef.current?.querySelector(`[data-entry-key="${CSS.escape(e.key)}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' }),
    )
  }
  const describeItem = (id: string) => {
    const it = live.find((i) => i.id === id)
    return it ? briefItemInfo(it) : undefined
  }

  const markDigestSeen = () => {
    if (digest.ids.length > 0) void bulk.dismiss(digest.ids)
  }

  const viewContextValue = useMemo(() => ({ entries, now }), [entries, now])
  const showProjects = projects.length > 1 || (projects.length === 1 && projects[0]?.name !== null)
  const showSpaces = spaceOpts.length > 0 || filter.space?.type === 'space'

  const renderStoppedLane = (isMobileLayout: boolean) => {
    if (lanes.stopped.length === 0) return <Lane1Clear />
    if (grouping === 'effort') {
      return stoppedEfforts.map((group) => (
        <EffortCard
          key={group.key}
          group={group}
          now={now}
          activeId={activeItemId}
          focusedKey={focus}
          selection={selection}
          expandedStacks={expandedStacks}
          replyKey={replyKey}
          mobile={isMobileLayout}
          onSelect={isMobileLayout ? undefined : onSelectRow}
          onOpen={open}
          onExpandStack={expandStack}
          onReplyOpenChange={setReplyKey}
        />
      ))
    }
    if (grouping === 'asker') {
      return stoppedAskers.map((g) => (
        <section key={g.key} className="relative mb-3 overflow-hidden rounded-[10px] border border-border-subtle bg-card">
          <span
            aria-hidden
            className="pointer-events-none absolute inset-y-0 left-0 w-[3px]"
            style={{ backgroundColor: effortColorVar(g.effort.hue) }}
          />
          <header className="flex items-center gap-2 border-b border-border-subtle bg-layer-1 py-2 pr-3.5 pl-4">
            <span
              aria-hidden
              className={cn(
                'inline-flex size-5 shrink-0 items-center justify-center rounded-[5px] text-[10px] font-bold text-primary-foreground',
                effortBgClass(g.effort.hue),
              )}
            >
              {effortGlyph(g.effort.hue)}
            </span>
            <span className="truncate text-[13.5px] font-semibold text-foreground">{g.asker.role}</span>
            <span className="truncate text-xs text-fg-tertiary">{g.effort.name}</span>
            <span className="ml-auto shrink-0 text-[11.5px] font-semibold tabular-nums text-danger">
              {isMobileLayout ? g.whyCompact : g.why}
            </span>
          </header>
          {g.entries.map((entry) =>
            entry.type === 'item' ? (
              <RequestRow
                key={entry.key}
                item={entry.item}
                now={now}
                entryKey={entry.key}
                active={entry.item.id === activeItemId}
                focused={entry.key === focus}
                selected={selection.has(entry.item.id)}
                selecting={selection.size > 0}
                mobile={isMobileLayout}
                replyOpen={replyKey === entry.key}
                onReplyOpenChange={(o) => setReplyKey(o ? entry.key : null)}
                onSelect={isMobileLayout ? undefined : onSelectRow}
                onOpen={open}
              />
            ) : null,
          )}
        </section>
      ))
    }
    return (
      <section className="mb-3 overflow-hidden rounded-[10px] border border-border-subtle bg-card">
        {stoppedFlat.map((item) => (
          <RequestRow
            key={item.id}
            item={item}
            now={now}
            entryKey={item.id}
            active={item.id === activeItemId}
            focused={item.id === focus}
            selected={selection.has(item.id)}
            selecting={selection.size > 0}
            mobile={isMobileLayout}
            replyOpen={replyKey === item.id}
            onReplyOpenChange={(o) => setReplyKey(o ? item.id : null)}
            onSelect={isMobileLayout ? undefined : onSelectRow}
            onOpen={open}
          />
        ))}
      </section>
    )
  }

  const detailOpen = Boolean(active) || pane !== 'attention'

  // T-815 Variant B: Unified full-width reading view on desktop, iPad, and phone — zero dead zone at 768–1023 px
  // and full-page SafeChrome layout on phone (eliminating the auto-height bottom-sheet body collapse).
  if (detailOpen) {
    const stage =
      pane === 'chat' && search.chat ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <PaneBar onBack={closePane} />
          <LiveSession key={search.chat} session={search.chat} first={false} />
        </div>
      ) : pane === 'new' ? (
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          <PaneBar onBack={closePane} />
          <NewChat first={false} onCreated={openChat} />
        </div>
      ) : (
        <Outlet />
      )

    if (mobile) {
      return (
        <ViewContext.Provider value={viewContextValue}>
          <SafeChrome
            as="article"
            edges={['top', 'bottom', 'left', 'right']}
            className="flex min-h-0 w-full max-w-full min-w-0 flex-1 flex-col overflow-hidden bg-background"
          >
            {stage}
          </SafeChrome>
        </ViewContext.Provider>
      )
    }

    return (
      <ViewContext.Provider value={viewContextValue}>
        <article className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">{stage}</article>
      </ViewContext.Provider>
    )
  }

  // Design 248 §4.4: Phone queue layout — SafeChrome, three-segment lane control, full-width effort cards.
  if (mobile) {
    return (
      <ViewContext.Provider value={viewContextValue}>
        <SafeChrome
          as="article"
          edges={['top', 'bottom', 'left', 'right']}
          className="flex min-h-0 w-full max-w-full min-w-0 flex-1 flex-col overflow-x-hidden bg-background"
        >
          <header className="flex min-w-0 shrink-0 items-center gap-2 px-3.5 pt-2 pb-2">
            {!insideTile && <SidebarLead />}
            <h1 className="min-w-0 truncate text-[24px] leading-tight font-bold tracking-[-0.02em] text-foreground">Needs you</h1>
            <span className="ml-auto shrink-0 text-xs font-medium whitespace-nowrap tabular-nums text-fg-tertiary">
              {stats.agentsWaiting > 0
                ? `${stats.agentsWaiting} ${stats.agentsWaiting === 1 ? 'agent' : 'agents'} waiting`
                : offerCount > 0
                  ? `${offerCount} suggested`
                  : 'All clear'}
            </span>
          </header>

          <div className="min-w-0 shrink-0 px-3.5 pb-2">
            <div
              role="tablist"
              aria-label="Inbox lanes"
              className="grid w-full grid-cols-3 rounded-[10px] border border-border-subtle bg-layer-2 p-0.5"
            >
              {(
                [
                  ['stopped', `Stopped · ${lanes.stopped.length}`],
                  ['when_you_can', `When you can · ${lanes.whenYouCan.length}`],
                  ['digest', `Digest · ${digest.items.length}`],
                ] as const
              ).map(([laneKey, label]) => {
                const on = mobileLane === laneKey
                return (
                  <button
                    key={laneKey}
                    type="button"
                    role="tab"
                    aria-selected={on}
                    onClick={() => setMobileLane(laneKey)}
                    className={cn(
                      'min-h-8 min-w-0 truncate rounded-[8px] px-1 py-1.5 text-center text-[11.5px] font-semibold transition-colors pointer-coarse:min-h-10',
                      on ? 'bg-card text-foreground shadow-xs' : 'text-fg-tertiary',
                    )}
                  >
                    {label}
                  </button>
                )
              })}
            </div>
            <p className="mt-1.5 text-[11px] leading-snug text-fg-tertiary">{ORDER_RULE[grouping]}</p>
          </div>

          <div className="min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-3.5 pb-6">
            <Offers />
            {attention.isPending ? (
              <div className="flex flex-col gap-3">
                <Skeleton className="h-32 w-full rounded-[10px]" />
                <Skeleton className="h-28 w-full rounded-[10px]" />
              </div>
            ) : attention.isError ? (
              <p className="py-3 text-sm text-danger">{attention.error.message}</p>
            ) : live.length === 0 ? (
              <FirstRunEmpty />
            ) : mobileLane === 'stopped' ? (
              renderStoppedLane(true)
            ) : mobileLane === 'when_you_can' ? (
              lanes.whenYouCan.length > 0 ? (
                <WhenYouCanCard
                  items={lanes.whenYouCan}
                  now={now}
                  activeId={activeItemId}
                  focusedKey={focus}
                  mobile
                  onOpen={open}
                />
              ) : (
                <div className="rounded-[10px] border border-border-subtle bg-layer-1 px-4 py-3 text-[13px] text-fg-secondary">
                  Nothing waiting in When you can.
                </div>
              )
            ) : digest.items.length > 0 ? (
              <DigestCard digest={digest} now={now} onOpen={open} onMarkSeen={markDigestSeen} pending={bulk.pending} />
            ) : (
              <div className="rounded-[10px] border border-border-subtle bg-layer-1 px-4 py-3 text-[13px] text-fg-secondary">
                Digest is clear.
              </div>
            )}
          </div>
        </SafeChrome>
      </ViewContext.Provider>
    )
  }

  // Design 248 §4.1: Desktop & iPad queue layout — full-width three-lane list (no 372 px aside).
  return (
    <ViewContext.Provider value={viewContextValue}>
      <article className="flex min-h-0 min-w-0 flex-1 overflow-hidden bg-background">
        <div
          ref={scrollRef}
          tabIndex={0}
          role="region"
          aria-label="Inbox items"
          aria-keyshortcuts="J K Enter Space A D R L E X Shift+X / Escape"
          onKeyDown={onKeyDown}
          onFocus={onFocus}
          className="flex min-h-0 min-w-0 flex-1 flex-col outline-none"
        >
          {/* Top header bar — wraps cleanly at 820–1024 px so inbox-summary never truncates */}
          <header
            data-tauri-drag-region={(!insideTile && mac) || undefined}
            className={cn(
              'shrink-0 border-b border-border-subtle px-5 pt-3.5 pb-2.5 md:px-7',
              !insideTile && mac && cornerPad(sidebar),
            )}
          >
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <div className="flex min-w-0 flex-wrap items-baseline gap-x-3 gap-y-0.5">
                {!insideTile && <SidebarLead />}
                <h1 className="shrink-0 text-[19px] font-bold tracking-[-0.01em] text-foreground">Needs you</h1>
                <span data-testid="inbox-summary" className="text-[12.5px] whitespace-nowrap text-fg-tertiary tabular-nums">
                  <strong className="font-semibold text-foreground">
                    {stats.stopped + offerCount} stopped on you
                  </strong>
                  {stats.agentsWaiting > 0 && (
                    <>
                      {' '}
                      · {stats.agentsWaiting} {stats.agentsWaiting === 1 ? 'agent' : 'agents'} waiting
                    </>
                  )}
                  {stats.longestWaitMs !== null && <> · longest {formatWaitSpan(stats.longestWaitMs)}</>}
                </span>
              </div>
              <div className="ml-auto flex shrink-0 flex-wrap items-center gap-2">
                <div className="relative w-40 shrink-0">
                  <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-tertiary" aria-hidden />
                  <Input
                    ref={searchRef}
                    dictate={false}
                    value={filter.query}
                    placeholder="Search"
                    aria-label="Search inbox"
                    title="Search asker, effort, ask, or kind:approval ( / )"
                    className="h-7 rounded-[7px] bg-layer-1 pr-7 pl-7.5 text-xs"
                    onChange={(e) => setFilter({ ...filter, query: e.target.value })}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape' && filter.query) {
                        e.stopPropagation()
                        setFilter({ ...filter, query: '' })
                      }
                    }}
                  />
                  {filter.query ? (
                    <button
                      type="button"
                      aria-label="Clear search"
                      onClick={() => setFilter({ ...filter, query: '' })}
                      className="absolute top-1/2 right-1.5 -translate-y-1/2 rounded p-0.5 text-fg-tertiary hover:text-foreground"
                    >
                      <X className="size-3" />
                    </button>
                  ) : (
                    <kbd
                      aria-hidden
                      className="pointer-events-none absolute top-1/2 right-2 -translate-y-1/2 rounded border border-b-2 border-border-subtle px-1 font-mono text-[10px] text-fg-tertiary"
                    >
                      /
                    </kbd>
                  )}
                </div>
                {showSpaces && (
                  <Select value={spaceValue(filter.space)} onValueChange={(v) => setFilter({ ...filter, space: spaceFrom(v) })}>
                    <SelectTrigger size="sm" aria-label="Space" className="h-7 w-auto shrink-0 gap-1 rounded-[7px] px-2 text-xs">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent align="end">
                      <SelectItem value="all">All spaces</SelectItem>
                      {spaceOpts.map((s) => (
                        <SelectItem key={s.id} value={`s:${s.id}`}>
                          {s.name} <span className="tabular-nums text-fg-tertiary">{s.n}</span>
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
                {showProjects && (
                  <Select value={projectValue(filter.project)} onValueChange={(v) => setFilter({ ...filter, project: projectFrom(v) })}>
                    <SelectTrigger size="sm" aria-label="Project" className="h-7 w-auto shrink-0 gap-1 rounded-[7px] px-2 text-xs">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent align="end">
                      <SelectItem value="all">All projects</SelectItem>
                      {projects.map((p) =>
                        p.name === null ? (
                          <SelectItem key="none" value="none">
                            No project <span className="tabular-nums text-fg-tertiary">{p.n}</span>
                          </SelectItem>
                        ) : (
                          <SelectItem key={p.name} value={`p:${p.name}`}>
                            {p.name} <span className="tabular-nums text-fg-tertiary">{p.n}</span>
                          </SelectItem>
                        ),
                      )}
                    </SelectContent>
                  </Select>
                )}
                {mobile ? <PhoneBriefMeButton /> : <BriefMeButton />}
                <Button size="xs" variant="outline" className="shrink-0 rounded-[7px]" onClick={openNew} title="Start a new session">
                  <Plus />
                  New
                </Button>
              </div>
            </div>

            {/* Grouping segmented control + printed order rule (Design 248 §3.3–§3.4) */}
            <div className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1">
              <div
                role="radiogroup"
                aria-label="Group requests"
                className="inline-flex shrink-0 rounded-[8px] border border-border-subtle bg-layer-2 p-0.5"
              >
                {GROUPINGS.map((g) => {
                  const on = grouping === g.key
                  return (
                    <button
                      key={g.key}
                      type="button"
                      role="radio"
                      aria-checked={on}
                      onClick={() => setGrouping(g.key)}
                      className={cn(
                        'rounded-[6px] px-2.5 py-0.5 text-xs font-medium transition-colors',
                        on ? 'bg-card text-foreground shadow-xs' : 'text-fg-tertiary hover:text-foreground',
                      )}
                    >
                      {g.label}
                    </button>
                  )
                })}
              </div>
              <p data-testid="order-rule" className="text-[11.5px] text-fg-tertiary">
                {ORDER_RULE[grouping]}
              </p>
              {filtered && (
                <Button size="xs" variant="ghost" className="ml-auto" onClick={() => setFilter(EMPTY_FILTER)}>
                  Clear filters
                </Button>
              )}
            </div>
          </header>

          {/* Main scrollable three-lane list */}
          <div className="min-h-0 flex-1 overflow-y-auto px-5 pb-8 md:px-7">
            <Offers />
            {attention.isPending ? (
              <div className="mt-4 flex flex-col gap-3">
                <Skeleton className="h-32 w-full rounded-[10px]" />
                <Skeleton className="h-28 w-full rounded-[10px]" />
                <Skeleton className="h-20 w-full rounded-[10px]" />
              </div>
            ) : attention.isError ? (
              <p className="mt-4 text-sm text-danger">{attention.error.message}</p>
            ) : live.length === 0 && !activeSpaceFilter ? (
              <FirstRunEmpty />
            ) : entries.length === 0 && filtered ? (
              <div
                data-testid={activeSpaceFilter ? 'attention-all-clear-space' : undefined}
                className="mt-4 flex flex-col items-start gap-2 rounded-[10px] border border-dashed border-border-subtle px-4 py-4 text-sm text-fg-tertiary"
              >
                <p>{activeSpaceFilter ? `All clear in ${activeSpaceFilter.name}` : 'Nothing matches.'}</p>
                <Button size="xs" variant="outline" onClick={() => setFilter(EMPTY_FILTER)}>
                  {activeSpaceFilter ? 'Show all' : 'Clear filters'}
                </Button>
              </div>
            ) : (
              <>
                {/* Lane 1: Stopped on you */}
                <LaneHeading
                  tone="danger"
                  title="Stopped on you"
                  count={lanes.stopped.length}
                  subtitle="an agent is idle until you answer"
                />
                {renderStoppedLane(false)}

                {/* Lane 2: When you can */}
                {lanes.whenYouCan.length > 0 && (
                  <>
                    <LaneHeading
                      tone="warning"
                      title="When you can"
                      count={lanes.whenYouCan.length}
                      subtitle="yours, nobody idle behind it"
                    />
                    <WhenYouCanCard
                      items={lanes.whenYouCan}
                      now={now}
                      activeId={activeItemId}
                      focusedKey={focus}
                      onOpen={open}
                    />
                  </>
                )}

                {/* Lane 3: Since you looked */}
                {digest.items.length > 0 && (
                  <>
                    <LaneHeading tone="muted" title="Since you looked" count={digest.items.length} />
                    <DigestCard
                      digest={digest}
                      now={now}
                      onOpen={open}
                      onMarkSeen={markDigestSeen}
                      pending={bulk.pending}
                    />
                  </>
                )}
              </>
            )}
          </div>

          {selected.length > 0 && (
            <BulkBar
              count={selected.length}
              approvals={allApprovals(entries, selection)}
              pending={bulk.pending}
              onDismiss={() =>
                void bulk.dismiss(selected).then((outs) => keepFailed(outs.filter((o) => o.resolution === 'failed').map((o) => o.id)))
              }
              onSnooze={(until) =>
                void bulk.snooze(selected, until).then((outs) => keepFailed(outs.filter((o) => o.resolution === 'failed').map((o) => o.id)))
              }
              onResolve={(decision) =>
                void bulk
                  .resolve(approvalsOf(selectedItems), decision)
                  .then((outs) => keepFailed(outs.filter((o) => o.result === 'failed').map((o) => o.id)))
              }
              onClear={clearSelection}
            />
          )}
        </div>
        {mobile ? (
          <PhoneBriefingSheet describe={describeItem} onFocusItem={focusItem} />
        ) : (
          <BriefingDock describe={describeItem} onFocusItem={focusItem} />
        )}
      </article>
    </ViewContext.Provider>
  )
}
