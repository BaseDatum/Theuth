import { Link } from '@tanstack/react-router'
import { useVirtualizer } from '@tanstack/react-virtual'
import { Check, ChevronDown, Circle, CornerLeftUp, ListTree } from 'lucide-react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { cn } from '@/lib/utils'
import type { Task, TaskState } from '@/rpc/bindings/method.roster.output'
import { age, ownerLabel, STATES } from './helpers'
import { accentColor, type ChildStats, isAccent, waitingOnChildren } from './hierarchy'
import { StageChip } from './StageChip'
import { CostChip, CostFlag } from './TaskCost'
import { isMuted, mutedTitle } from './home'
import type { useMesh } from './queries'

const PRIORITY: Record<Task['priority'], string> = {
  urgent: 'border-danger-border text-danger',
  high: 'border-warning text-warning',
  medium: 'border-border-subtle text-fg-tertiary',
  low: 'border-border-subtle text-fg-tertiary',
}

/** The row is 32 px on desktop; a phone row with a project or children grows by its sub-row (measured, so this is the estimate). */
const ROW = 32

/**
 * The state cell: the current state as a button beside the row's link (never inside it, so a click cannot open the
 * task) that opens the 7 states. The same `move` the board's drag uses runs behind `onMove`; the engine's refusal is
 * toasted by the mutation and the row keeps its state because the list re-renders from the query. A task homed on
 * another machine is read-only here, like its card.
 */
function StateMenu({ task: t, muted, title, onMove }: { task: Task; muted: boolean; title?: string; onMove: (task: Task, state: TaskState) => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild disabled={muted}>
        <button
          type="button"
          data-slot="state-trigger"
          title={title}
          aria-label={`Change state of ${t.title} (now ${t.state})`}
          className="group/state flex h-8 w-20 shrink-0 items-center gap-0.5 rounded-sm pr-1 pl-3 text-left text-xs text-fg-tertiary outline-none enabled:hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset disabled:cursor-default pointer-coarse:h-11 pointer-coarse:min-w-11"
        >
          <span className="truncate" data-slot="state">
            {t.state}
          </span>
          {!muted && (
            <ChevronDown
              className="size-3 shrink-0 pointer-fine:opacity-0 pointer-fine:group-hover/state:opacity-100 pointer-fine:group-focus-visible/state:opacity-100 pointer-fine:group-data-[state=open]/state:opacity-100"
              aria-hidden
            />
          )}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-40">
        {STATES.map((s) => (
          <DropdownMenuItem key={s} disabled={s === t.state} onSelect={() => onMove(t, s)}>
            <Check className={cn('size-3.5', s !== t.state && 'invisible')} aria-hidden />
            {s}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The project's name as a chip, with its accent colour as a dot when the task has one. */
function ProjectChip({ project, accent }: { project: string; accent: Task['accent'] }) {
  return (
    <Badge variant="outline" data-slot="project" title={`Project ${project}`} className="max-w-full gap-1 px-1.5 text-[11px] leading-4 font-normal text-fg-secondary">
      {isAccent(accent) && <span aria-hidden className="size-1.5 shrink-0 rounded-full" style={{ background: accentColor(accent) }} />}
      <span className="truncate">{project}</span>
    </Badge>
  )
}

/** `2/5` with a small bar: the parent's children done of all (cancelled ones leave out), as the card counts them. */
function ProgressChip({ stats, state }: { stats: ChildStats; state: TaskState }) {
  const waiting = state === 'done' || state === 'cancelled' ? null : waitingOnChildren(stats)
  const title = `${stats.done} of ${stats.total} children done${waiting ? ` · ${waiting}` : ''}`
  return (
    <span data-slot="progress" title={title} className="flex shrink-0 items-center gap-1 text-[11px] text-fg-tertiary tabular-nums">
      <ListTree className="size-3" aria-hidden />
      {stats.done}/{stats.total}
      <span aria-hidden className="h-1 w-5 overflow-hidden rounded-full bg-border-subtle">
        <span className="block h-full bg-success" style={{ width: `${(stats.done / stats.total) * 100}%` }} />
      </span>
    </span>
  )
}

/**
 * Where the list starts inside the scroller, in scroll coordinates (the queue rows sit above it), kept live: the
 * virtualizer culls rows from the scroll offset, so its `scrollMargin` must follow whatever changes the height above.
 */
function useListOffset(scrollEl: HTMLElement | null, list: React.RefObject<HTMLUListElement | null>): number {
  const [offset, setOffset] = useState(0)
  useLayoutEffect(() => {
    const ul = list.current
    if (!scrollEl || !ul) return
    const measure = () => setOffset(Math.max(0, Math.round(ul.getBoundingClientRect().top - scrollEl.getBoundingClientRect().top + scrollEl.scrollTop)))
    measure()
    const ro = new ResizeObserver(measure)
    for (const el of Array.from(scrollEl.children)) {
      if (el.contains(ul)) break
      ro.observe(el)
    }
    return () => ro.disconnect()
  }, [scrollEl, list])
  return offset
}

/**
 * The board's other face: every task the board filters let through, one 32 px row each (the QueueList's rows), in the
 * order `listOrder` gave: state, priority, newest update. Rows are virtualised against `scrollEl`, the Board's vertical
 * scroller, so 500 tasks put only a window in the DOM. One link per row, so Tab reaches it and Enter opens the task
 * exactly like a card does; the state cell before it is a menu (`onMove`), the one way to move a task from here (no drag).
 * Below `sm` a task's project and children progress drop to a second line under the title; the rows truncate, so a
 * 360 px phone scrolls vertically only.
 */
export function TaskList({
  tasks,
  parentTitles,
  kids,
  mesh,
  returned,
  onMove,
  scrollEl,
}: {
  tasks: readonly Task[]
  parentTitles: ReadonlyMap<string, string>
  /** Children's progress per parent id (`childStats` over every task). */
  kids: ReadonlyMap<string, ChildStats>
  mesh: ReturnType<typeof useMesh>['data']
  /** 118: the task the user just came back from, ringed for a moment and scrolled into view. */
  returned?: string | null
  /** The state menu's choice; the Board runs its `move` mutation. */
  onMove: (task: Task, state: TaskState) => void
  /** The element that scrolls the list vertically. */
  scrollEl: HTMLElement | null
}) {
  const list = useRef<HTMLUListElement>(null)
  const offset = useListOffset(scrollEl, list)
  const getScrollElement = useCallback(() => scrollEl, [scrollEl])
  const getItemKey = useCallback((i: number) => tasks[i]?.id ?? i, [tasks])
  const estimateSize = useCallback(() => ROW, [])
  const measureElement = useCallback((el: Element, entry: ResizeObserverEntry | undefined) => Math.round(entry?.borderBoxSize?.[0]?.blockSize ?? (el as HTMLElement).offsetHeight), [])
  const v = useVirtualizer({ count: tasks.length, getScrollElement, scrollMargin: offset, estimateSize, measureElement, overscan: 8, getItemKey })
  // 118: coming back, the task may be outside the window.
  useEffect(() => {
    const at = returned && scrollEl ? tasks.findIndex((t) => t.id === returned) : -1
    if (at >= 0) v.scrollToIndex(at, { align: 'auto' })
    // Only a new `returned` (or the scroller arriving) moves the list; a refetch must not.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [returned, scrollEl])
  if (tasks.length === 0) return <p className="p-6 text-center text-sm text-fg-tertiary">No tasks match these filters.</p>
  return (
    // `shrink-0`: a flex item of the scroller; without it the column layout squeezes the measured height away.
    <ul ref={list} aria-label="Tasks" className="relative block shrink-0 text-[13px]" style={{ height: v.getTotalSize() }}>
      {v.getVirtualItems().map((item) => {
        const t = tasks[item.index]
        if (!t) return null
        const muted = isMuted(t, mesh)
        const title = mutedTitle(t, mesh)
        const stats = kids.get(t.id)
        const children = stats && stats.total > 0 ? stats : null
        return (
          <li
            key={item.key}
            data-index={item.index}
            data-task-id={t.id}
            aria-setsize={tasks.length}
            aria-posinset={item.index + 1}
            ref={v.measureElement}
            title={title}
            className={cn('absolute top-0 left-0 w-full border-b border-border-subtle', muted && 'opacity-[.72] transition-opacity hover:opacity-100')}
            style={{ transform: `translateY(${item.start - offset}px)` }}
          >
            <div className={cn('flex items-start hover:bg-layer-2 focus-within:bg-layer-2', t.id === returned && 'bg-layer-2 ring-2 ring-primary/60 ring-inset')}>
              <StateMenu task={t} muted={muted} title={title} onMove={onMove} />
              <Link
                to="/tasks/$id"
                params={{ id: t.id }}
                className="flex min-w-0 flex-1 flex-col outline-none focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset"
              >
                <span className="flex h-8 min-w-0 items-center gap-2 pr-3 pointer-coarse:h-11">
                  {t.checkout && <Circle className="size-2 shrink-0 fill-success text-success" aria-label="in progress" />}
                  {/* The cost rides right after the title, so the fixed columns to its right stay put; nothing renders without a cost, and a phone keeps only the flag (`Costly` → `7.2x`). */}
                  <span className="flex min-w-0 flex-1 items-center gap-2">
                    {t.key && (
                      <span data-slot="task-key" className="shrink-0 font-mono text-xs text-fg-tertiary">
                        {t.key}
                      </span>
                    )}
                    <span className="truncate">{t.title}</span>
                    <StageChip task={t} compact />
                    <CostFlag task={t} compact />
                    <CostChip task={t} className="max-sm:hidden text-xs" />
                  </span>
                  <span data-slot="project-cell" className="hidden w-24 shrink-0 items-center sm:flex">
                    {t.project && <ProjectChip project={t.project} accent={t.accent} />}
                  </span>
                  <span data-slot="progress-cell" className="hidden w-20 shrink-0 items-center sm:flex">
                    {children && <ProgressChip stats={children} state={t.state} />}
                  </span>
                  {t.parent && (
                    <span className="hidden max-w-40 min-w-0 shrink items-center gap-1 text-[11px] text-fg-tertiary md:flex" title="Parent task">
                      <CornerLeftUp className="size-3 shrink-0" aria-hidden />
                      <span className="truncate">{parentTitles.get(t.parent) ?? `task ${t.parent.slice(-6)}`}</span>
                    </span>
                  )}
                  <span className="flex w-16 shrink-0 sm:w-28">
                    <Badge variant="secondary" className="max-w-full">
                      <span className="truncate">{ownerLabel(t.owner)}</span>
                    </Badge>
                  </span>
                  <span className="flex shrink-0 justify-end sm:w-16">
                    {/* A phone has no room for the everyday priorities: only the ones that ask for attention show. */}
                    <span className={cn('rounded-full border px-1.5 text-[10px] font-medium uppercase tracking-wide', PRIORITY[t.priority], (t.priority === 'medium' || t.priority === 'low') && 'hidden sm:inline')}>{t.priority}</span>
                  </span>
                  <span className="hidden w-8 shrink-0 text-right text-xs text-fg-tertiary tabular-nums sm:inline">{age(t.updated_ms)}</span>
                </span>
                {(t.project || children) && (
                  <span data-slot="narrow" className="flex flex-wrap items-center gap-1 pr-3 pb-1 sm:hidden">
                    {t.project && <ProjectChip project={t.project} accent={t.accent} />}
                    {children && <ProgressChip stats={children} state={t.state} />}
                  </span>
                )}
              </Link>
            </div>
          </li>
        )
      })}
    </ul>
  )
}
