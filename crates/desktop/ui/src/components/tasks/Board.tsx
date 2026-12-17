import { Link, getRouteApi } from '@tanstack/react-router'
import { Blocks, Circle, Columns3, CornerLeftUp, Hourglass, Layers, List, ListTree, Network, Play, Plus, Pyramid } from 'lucide-react'
import { type HTMLAttributes, type MutableRefObject, type ReactNode, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { requirements as projectsRequirements } from '@/components/projects/requirements'
import { useSupported } from '@/rpc/capabilities'
import { ProjectIcon } from '@/components/sidebar/ProjectStyle'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent } from '@/components/ui/collapsible'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectSeparator, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { useIsMobile } from '@/hooks/use-mobile'
import { edgeScroll, usePressDrag } from '@/hooks/use-press-drag'
import { inLens, MAIN_ID, rememberProject, useActiveLens } from '@/lib/lens'
import { cn } from '@/lib/utils'
import type { Task } from "@/rpc/bindings/method.roster.output"
import type { TaskState } from "@/rpc/bindings/method.roster.output"
import { AttachmentCount } from './Attachments'
import { NewTaskSheet } from './NewTaskSheet'
import { StageChip } from './StageChip'
import { CostChip, CostFlag } from './TaskCost'
import { type BoardView, applyBaseFilters, applyFilters, recallBoard, recallBoardScroll, rememberBoard, rememberBoardScroll, resolveView, takeOpenedTask } from './boardMemory'
import { TaskList } from './TaskList'
import { ItemsBoard } from './items/ItemsBoard'
import { useItem } from './items/useItem'
import { QueueBar, QueueList, useQueue, useQueueOpen } from './Queue'
import { CardMenu } from './MoveHome'
import { FilterRow, chipsRowOpen } from './FilterChips'
import { type Choices, FilterMenu, SearchBox, ShowOnly, ownerChoices, projectChoices } from './FilterMenu'
import { engines, homeEngine, isMuted, mutedTitle } from './home'
import { age, canDrag, columns, listOrder, nodesOf, ownerLabel, parseBlocker, stateChip } from './helpers'
import { useAgents, useBoardProjects, useLiveTasks, useMesh, useMoveTask, useTasks } from './queries'
import { accentColor, type ChildStats, childStats, isAccent, waitingOnChildren } from './hierarchy'

const route = getRouteApi('/tasks/')
// Radix Select refuses '' as a value: `any` stands for no filter, `all` for every project, labels get a prefix.
const ANY = 'any'
const ALL = 'all'
// The two machine pickers: `machine` filters on a task's HOME (the machine that keeps and edits it, `Task.home`), `engine` on
// where its work session RUNS (`Task.where`, the machine the agent works on). One word for both: machine.
const HOMED_ON = 'Homed on'
const RUNNING_ON = 'Running on'
const HOMED_ON_HINT = 'Tasks that live on this machine: where the task is kept and edited'
const RUNNING_ON_HINT = 'Tasks whose agent session is working on this machine right now'
const MACHINE_HINT = 'Homed on: where a task lives. Running on: the machine its agent is working it on.'

/** A card drag in flight: the task, the pointer, the column under it, and the source card's way out (Escape). */
type Drag = { task: Task; x: number; y: number; over: TaskState | null; cancel(): void }
/** What the board hands a draggable card: the shared drag (ref for handlers, setter for renders) and the drop. */
type DragProps = { ref: MutableRefObject<Drag | null>; set(d: Drag | null): void; onDrop(to: TaskState): void }

/** The column under the pointer: columns carry `data-state`. */
function columnAt(x: number, y: number): TaskState | null {
  const s = document.elementFromPoint(x, y)?.closest('[data-state]')?.getAttribute('data-state')
  return s ? (s as TaskState) : null
}

/**
 * Drag a card onto a column: `usePressDrag` (the sidebar's gesture — mouse: move; finger: hold, then move — and its
 * DOM glue, including the cancelled `dragstart` on the card's `<a>`, UI-FIXES-3). Spread on the card's `<li>`; a press
 * that became a drag never follows the card's link, a quick tap still does. Without `drag` (a card on a page that
 * does not move tasks) there are no handlers.
 */
function useCardDrag(task: Task, drag?: DragProps) {
  const { props, cancel } = usePressDrag({
    onStart: (x, y) => drag?.set({ task, x, y, over: null, cancel }),
    onMove(x, y) {
      const d = drag?.ref.current
      if (d) drag.set({ ...d, x, y, over: columnAt(x, y) })
    },
    onEnd(drop) {
      const d = drag?.ref.current
      if (!drag || !d) return
      drag.set(null)
      if (drop && d.over && canDrag(d.task.state, d.over)) drag.onDrop(d.over)
    },
  })
  return drag ? props : {}
}

/**
 * `/tasks` (67 §12, 69): one board per project — the palette picks it, "All projects" is the extra click at the bottom —
 * columns by state (Backlog first), filters by agent, node and state. Cards move to any column by drag; Backlog → Todo
 * is also the card's Start button.
 */
export function Board() {
  const search = route.useSearch()
  const navigate = route.useNavigate()
  const activeLens = useActiveLens()
  const allProjects = useBoardProjects()
  const projects = useMemo(() => allProjects.filter((p) => inLens(activeLens, p)), [allProjects, activeLens])
  const agents = useAgents()
  const mesh = useMesh()
  const move = useMoveTask()
  // 214 D5: the board follows task changes made anywhere (an agent, another window).
  useLiveTasks()
  const [creating, setCreating] = useState(false)
  // 223: the selected project's page, on an engine with the project methods.
  const projectPage = useSupported(projectsRequirements)
  // 115: the "does it need me" queue — collapsed by default, the choice kept per device.
  const queue = useQueue()
  const [queueOpen, setQueueOpen] = useQueueOpen()
  const [drag, setDragState] = useState<Drag | null>(null)
  // Handlers read the latest drag without re-binding per render.
  const dragRef = useRef<Drag | null>(null)
  const setDrag = (d: Drag | null) => {
    dragRef.current = d
    setDragState(d)
  }
  const dragging = drag !== null
  const scroller = useRef<HTMLDivElement>(null)
  // The list view scrolls vertically in the pane around the board's container: its virtual rows read that element.
  const [pane, setPane] = useState<HTMLDivElement | null>(null)
  useEffect(() => {
    if (!dragging) return
    // Escape ends the gesture at its source, which releases capture and the finger's touchmove blocker too.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') dragRef.current?.cancel()
    }
    window.addEventListener('keydown', onKey)
    // The board scrolls sideways (a phone shows one column and a sliver): a pointer near either edge scrolls it, and
    // the column that slid under a still pointer becomes the target.
    let frame = requestAnimationFrame(function tick() {
      const d = dragRef.current
      const el = scroller.current
      if (d && el) {
        const { left, right } = el.getBoundingClientRect()
        const before = el.scrollLeft
        el.scrollLeft += edgeScroll(d.x, left, right)
        if (el.scrollLeft !== before) setDrag({ ...d, over: columnAt(d.x, d.y) })
      }
      frame = requestAnimationFrame(tick)
    })
    return () => {
      window.removeEventListener('keydown', onKey)
      cancelAnimationFrame(frame)
    }
  }, [dragging])
  // Resolve `?item=<id|key>` (e.g. from `theuth://items/<id>`) so we can scope the board to the item's own project
  // and distinguish a missing item ("Item not found") from an empty filter result.
  const resolvedItem = useItem(search.item)
  const resolvingItem = Boolean(search.item) && search.project === undefined && resolvedItem.enabled && resolvedItem.isPending
  const itemNotFound = Boolean(search.item) && resolvedItem.enabled && resolvedItem.isError
  const resolvedItemProject =
    search.project === undefined && resolvedItem.data !== undefined ? (resolvedItem.data.project ?? '') : undefined
  const effectiveProjectSearch = search.project !== undefined ? search.project : resolvedItemProject
  // In a custom Space, default to '' (all projects in this Space's set) when no in-Space project is selected;
  // in Main, keep the historical first-project default unless explicitly '' ("All projects").
  const rawProject = effectiveProjectSearch && inLens(activeLens, effectiveProjectSearch) ? effectiveProjectSearch : undefined
  const project =
    effectiveProjectSearch === ''
      ? ''
      : rawProject ?? (activeLens.id !== MAIN_ID ? '' : (projects[0] ?? ''))
  // Sync resolved item's project into the URL when the deep link omitted `?project=` so reloads and `pane_list` reflect it.
  useEffect(() => {
    if (!search.item || search.project !== undefined || !resolvedItem.data) return
    const nextProject = resolvedItem.data.project ?? ''
    if (nextProject !== '' && !inLens(activeLens, nextProject)) return
    void navigate({ search: (s) => (s.project === undefined ? { ...s, project: nextProject } : s), replace: true })
  }, [search.item, search.project, resolvedItem.data, activeLens, navigate])
  // The engine narrows only by engine and project (single values). States and owners are lists, filtered below by
  // `applyFilters` so one rule serves both views; the engine could take a state list, never an owner list.
  const tasks = useTasks(
    {
      owner: null,
      state: null,
      engine: search.engine ?? null,
      project: project === '' ? null : project,
    },
    activeLens,
  )
  // The hierarchy reads every task (the filters above may hide a card's parent or children).
  const everyTask = useTasks().data
  const hierarchy = useMemo(() => {
    const all = everyTask ?? []
    return { kids: childStats(all), titles: new Map(all.map((t) => [t.id, t.title])) }
  }, [everyTask])
  const set = (patch: Partial<typeof search>) =>
    void navigate({ search: (s) => ({ ...s, ...patch }), replace: true })
  // The project list filters only while the view spans projects; one project is a scope, not a list.
  const shownSearch = useMemo(() => (project !== '' && search.projects ? { ...search, projects: undefined } : search), [search, project])
  const choices: Choices = useMemo(
    () => ({
      owners: ownerChoices(agents.data?.map((a) => a.file.name) ?? [], tasks.data ?? []),
      projects: project === '' ? projectChoices(projects, tasks.data ?? []) : null,
    }),
    [agents.data, tasks.data, projects, project],
  )
  // 118: the device remembers the RAW url search (a never-picked project stays "first project", `{}` is "no filters");
  // the route's `beforeLoad` brings it back on the next bare entry to `/tasks`.
  // The view is kept even when this visit's URL has none (a link from an agent's page): only the toggle changes it.
  useEffect(() => {
    const kept = recallBoard(undefined, activeLens.id).view
    rememberBoard(search.view || !kept ? search : { ...search, view: kept }, undefined, activeLens.id)
  }, [search, activeLens.id])
  const phone = useIsMobile()
  // 882: the phone's chips row is collapsible: open by default when a filter is on, closed when none; a tap on the chevron wins.
  const [chipsToggled, setChipsToggled] = useState<boolean | null>(null)
  const chipsOpen = chipsRowOpen(shownSearch, chipsToggled)
  // The URL's view, else the remembered one, else items (on a phone too).
  const view = useMemo(() => resolveView(search, recallBoard(undefined, activeLens.id)), [search, activeLens.id])
  // Both views show the same tasks (`applyFilters`): the engine's rows through the bar's filters and the 242 ones.
  // `total` is the count before the 242 filters (the "M" of "N of M tasks").
  // "Open blocker" is judged against every task (`everyTask`; the rows above may not hold the blocker), until it loads the rows.
  const byId = useMemo(() => new Map((everyTask ?? tasks.data ?? []).map((t) => [t.id, t])), [everyTask, tasks.data])
  const resolvedItemId = resolvedItem.data?.id
  const resolvedItemLabel = resolvedItem.data ? (resolvedItem.data.name || resolvedItem.data.key || resolvedItem.data.id) : undefined
  const visible = useMemo(() => tasks.data && applyFilters(tasks.data, shownSearch, byId, resolvedItemId), [tasks.data, shownSearch, byId, resolvedItemId])
  const total = useMemo(() => (tasks.data ? applyBaseFilters(tasks.data, shownSearch).length : 0), [tasks.data, shownSearch])
  // 118: coming back, show where the user was — the card they opened (scrolled into view, ringed for a moment) or,
  // without one on this board, the horizontal position they left. Once per mount, on the first render with columns.
  const [returned, setReturned] = useState<string | null>(null)
  const listed = useMemo(() => (visible ? listOrder(visible, search.cancelled === true) : []), [visible, search.cancelled])
  const placed = useRef(false)
  const loaded = tasks.data !== undefined
  useLayoutEffect(() => {
    const el = scroller.current
    if (!loaded || placed.current || !el) return
    placed.current = true
    const id = takeOpenedTask()
    // The list virtualises its rows: its task may be out of the DOM, and the list scrolls it in itself.
    const inList = !!id && view === 'list' && !!visible?.some((t) => t.id === id)
    const card = id && !inList ? Array.from(el.querySelectorAll<HTMLElement>('[data-task-id]')).find((c) => c.dataset.taskId === id) : undefined
    if (id && (card || inList)) {
      card?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
      setReturned(id)
    } else {
      el.scrollLeft = recallBoardScroll()
    }
  }, [loaded])
  // The ring lasts 1.5 s; owning the timer here (not in the layout effect) survives StrictMode's effect replay.
  useEffect(() => {
    if (returned === null) return
    const timer = setTimeout(() => setReturned(null), 1500)
    return () => clearTimeout(timer)
  }, [returned])

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="projects" />
      {/* 97b: the filters are the page's row; on a phone the selects wrap, so the row grows past 44 px (`min-h-11`). */}
      <SectionRow className="h-auto min-h-11 flex-wrap gap-2 py-1">
        <Select
          value={project === '' ? ALL : `p:${project}`}
          onValueChange={(v) => {
            const next = v === ALL ? '' : v.slice(2)
            if (next) rememberProject(activeLens.id, next)
            set({ project: next, projects: undefined, ...(search.item ? { item: undefined } : {}) })
          }}
        >
          <SelectTrigger size="sm" className="w-44" aria-label="Project">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {project !== '' && !projects.includes(project) && (
              <SelectItem key={project} value={`p:${project}`}>
                {project}
              </SelectItem>
            )}
            {projects.map((p) => (
              <SelectItem key={p} value={`p:${p}`}>
                <ProjectIcon project={p} className="size-3.5" />
                {p}
              </SelectItem>
            ))}
            {(projects.length > 0 || project !== '') && <SelectSeparator />}
            <SelectItem value={ALL}>All projects</SelectItem>
          </SelectContent>
        </Select>
        {project !== '' && projectPage && (
          <Button asChild variant="ghost" size="icon-sm" aria-label={`Open project ${project}`} title="Project page">
            <Link to="/projects/$name" params={{ name: project }}>
              <Pyramid />
            </Link>
          </Button>
        )}
        {!phone && <ShowOnly search={shownSearch} choices={choices} onChange={set} inline={false} />}
        {/* Two machine filters that read alike but filter different things; both say what, in the same word (machine). */}
        <Select value={search.machine ?? ANY} onValueChange={(v) => set({ machine: v === ANY ? undefined : v })}>
          <SelectTrigger size="sm" className={phone ? 'h-11 w-full' : 'w-52'} aria-label={HOMED_ON} title={HOMED_ON_HINT}>
            <SelectValue placeholder={`${HOMED_ON}: any machine`}>{`${HOMED_ON}: ${search.machine === undefined ? 'any machine' : (engines(mesh.data).find((e) => e.id === search.machine)?.name ?? 'unknown machine')}`}</SelectValue>
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ANY}>Any machine</SelectItem>
            {engines(mesh.data).map((e) => (
              <SelectItem key={e.id} value={e.id}>
                {e.name}
                {e.here && <span className="text-fg-tertiary"> · this machine</span>}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Select value={search.engine ?? ANY} onValueChange={(v) => set({ engine: v === ANY ? undefined : v })}>
          <SelectTrigger size="sm" className={phone ? 'h-11 w-full' : 'w-56'} aria-label={RUNNING_ON} title={RUNNING_ON_HINT}>
            <SelectValue placeholder={`${RUNNING_ON}: any machine`}>{`${RUNNING_ON}: ${search.engine ?? 'any machine'}`}</SelectValue>
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ANY}>Any machine</SelectItem>
            {nodesOf(mesh.data).map((n) => (
              <SelectItem key={n.name} value={n.name}>
                {n.name}
                {n.here && <span className="text-fg-tertiary"> · this machine</span>}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {phone && <p className="basis-full text-xs text-fg-tertiary">{MACHINE_HINT}</p>}
        <Label className="flex items-center gap-2 text-[13px] text-fg-secondary">
          <Switch checked={search.cancelled === true} onCheckedChange={(v) => set({ cancelled: v || undefined })} />
          Cancelled
        </Label>
        {!phone && <SearchBox value={search.q} onCommit={(q) => set({ q })} />}
        <FilterMenu search={shownSearch} phone={phone} choices={choices} onChange={set} chipsOpen={chipsOpen} onChipsOpenChange={setChipsToggled} />
        <ToggleGroup
          type="single"
          variant="outline"
          size="sm"
          value={view}
          onValueChange={(v) => {
            if (v) set({ view: v as BoardView })
          }}
          aria-label="Tasks view"
          className="ml-auto"
        >
          <ToggleGroupItem value="items" aria-label="Items view">
            <Layers /> Items
          </ToggleGroupItem>
          <ToggleGroupItem value="board" aria-label="Board view">
            <Columns3 /> Board
          </ToggleGroupItem>
          <ToggleGroupItem value="list" aria-label="List view">
            <List /> List
          </ToggleGroupItem>
        </ToggleGroup>
        <Button asChild variant="ghost" size="sm">
          <Link to="/tasks/graph" search={{ project }}>
            <Network /> Graph
          </Link>
        </Button>
        <Button variant="ghost" size="sm" onClick={() => setCreating(true)}>
          <Plus /> New task
        </Button>
      </SectionRow>
      <FilterRow search={shownSearch} shown={visible?.length ?? 0} total={total} onChange={set} itemLabel={resolvedItemLabel} phone={phone} toggled={chipsToggled} />
      {/*
       * 115: the queue bar is pinned under the filters; below it one vertical scroller holds the queue's rows (when open)
       * and then the board, which is never shorter than the scroller (`min-h-full`): closed, nothing scrolls and the
       * columns get the whole height as before; open, the page scrolls past the rows and the board fills the screen
       * after them. The Radix root is the flex column so the height chain stays definite down to the columns' `h-full`.
       */}
      <Collapsible open={queueOpen} onOpenChange={setQueueOpen} className="flex min-h-0 flex-1 flex-col">
        <QueueBar items={queue} />
        <div ref={setPane} className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          {queue.total > 0 && (
            <CollapsibleContent className="shrink-0">
              <QueueList items={queue} />
            </CollapsibleContent>
          )}
          <div
            ref={scroller}
            className={cn('min-h-full flex-1', view === 'board' && 'overflow-x-auto overflow-y-hidden')}
            onScroll={(e) => rememberBoardScroll(e.currentTarget.scrollLeft)}
          >
            {resolvingItem && <p role="status" className="p-6 text-center text-sm text-fg-tertiary">Loading item…</p>}
            {!resolvingItem && view !== 'items' && itemNotFound && (
              <p role="status" data-slot="item-not-found" className="p-6 text-center text-sm text-fg-tertiary">
                Item “{search.item}” was not found.
              </p>
            )}
            {!resolvingItem && !itemNotFound && view !== 'items' && tasks.isPending && (
              <div className="flex gap-3 p-3">
                <Skeleton className="h-40 w-64" />
                <Skeleton className="h-40 w-64" />
              </div>
            )}
            {!resolvingItem && !itemNotFound && view !== 'items' && tasks.isError && <p className="p-6 text-center text-sm text-fg-tertiary">{tasks.error.message}</p>}
            {!resolvingItem && view === 'items' && (
              <ItemsBoard
                search={shownSearch}
                project={project}
                byId={byId}
                lens={activeLens}
                itemNotFound={itemNotFound}
                renderTask={(t, extras) => (
                  <TaskCard
                    key={t.id}
                    task={t}
                    hierarchy={{ parentTitle: t.parent ? (hierarchy.titles.get(t.parent) ?? null) : null, children: hierarchy.kids.get(t.id) ?? null }}
                    {...extras}
                  />
                )}
              />
            )}
            {!resolvingItem && !itemNotFound && visible && view === 'list' && (
              <TaskList
                tasks={listed}
                parentTitles={hierarchy.titles}
                kids={hierarchy.kids}
                mesh={mesh.data}
                returned={returned}
                onMove={(t, state) => move.mutate({ id: t.id, state })}
                scrollEl={pane}
              />
            )}
            {!resolvingItem && !itemNotFound && visible && view === 'board' && (
              <div className="flex h-full snap-x gap-3 p-3">
                {columns(visible, search.cancelled === true).filter(({ state }) => !search.states || search.states.includes(state)).map(({ state, tasks: col }) => {
                  const droppable = drag !== null && canDrag(drag.task.state, state)
                  return (
                    <section
                      key={state}
                      data-state={state}
                      className={cn(
                        'flex h-full w-64 shrink-0 snap-start flex-col rounded-[10px] bg-layer-1',
                        droppable && 'ring-2 ring-primary/40',
                        droppable && drag.over === state && 'bg-primary/10 ring-primary',
                      )}
                    >
                      <h3 className="flex items-center gap-2 px-3 py-2 text-xs font-semibold uppercase tracking-wide text-fg-secondary">
                        {state}
                        <span className="font-normal text-fg-tertiary tabular-nums">{col.length}</span>
                      </h3>
                      <ul className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-2 pb-2">
                        {col.map((t) => (
                          <TaskCard
                            key={t.id}
                            task={t}
                            returned={t.id === returned}
                            hierarchy={{ parentTitle: t.parent ? (hierarchy.titles.get(t.parent) ?? null) : null, children: hierarchy.kids.get(t.id) ?? null }}
                            drag={{ ref: dragRef, set: setDrag, onDrop: (to) => move.mutate({ id: t.id, state: to }) }}
                            onStart={t.state === 'backlog' ? () => move.mutate({ id: t.id, state: 'todo' }) : undefined}
                          />
                        ))}
                      </ul>
                    </section>
                  )
                })}
              </div>
            )}
            {drag && (
              <div
                className="pointer-events-none fixed z-50 max-w-56 truncate rounded-lg border border-border-subtle bg-background px-2.5 py-1.5 text-sm shadow-md"
                style={{ left: drag.x + 12, top: drag.y + 12 }}
              >
                {drag.task.title}
              </div>
            )}
          </div>
        </div>
      </Collapsible>
      <NewTaskSheet open={creating} onOpenChange={setCreating} project={project === '' ? null : project} />
    </article>
  )
}

/** What a card shows of the hierarchy: its parent's title (a small chip) and its children's progress. */
export type CardHierarchy = { parentTitle: string | null; children: ChildStats | null }

/**
 * One card: title, state chip ("not started", "queued for ops's desk", "at ops's desk · open session"), owner and
 * reviewer chips, node, age, blocked/waiting badges, a progress dot while checked out. `onStart` renders the Start
 * button (backlog → todo, the keyboard's way); `drag` makes the card a pointer-drag source between Backlog and Todo.
 * `returned` (118) rings the card the user just came back from; the ring fades out when the prop drops.
 */
export function TaskCard({
  task: t,
  onStart,
  drag,
  returned,
  hierarchy,
  liProps,
  actions,
}: {
  task: Task
  onStart?: () => void
  drag?: DragProps
  returned?: boolean
  hierarchy?: CardHierarchy
  /** Extra attributes for the card's `<li>` (the items board's HTML5 drag handlers). */
  liProps?: HTMLAttributes<HTMLLIElement>
  /** Extra controls beside the card's ⋯ menu (the items board's "Move to item"). */
  actions?: ReactNode
}) {
  const first = t.blockers[0] ? parseBlocker(t.blockers[0]) : null
  const handlers = useCardDrag(t, drag)
  const mesh = useMesh().data
  const home = homeEngine(t, mesh)
  const muted = isMuted(t, mesh)
  const accent = isAccent(t.accent) ? accentColor(t.accent) : null
  const children = hierarchy?.children ?? null
  // A parent with open children counts as waiting for display only.
  const kids = t.state === 'done' || t.state === 'cancelled' ? null : waitingOnChildren(children ?? undefined)
  return (
    <li
      {...handlers}
      {...liProps}
      data-task-id={t.id}
      title={mutedTitle(t, mesh)}
      className={cn('relative', drag && 'cursor-grab select-none active:cursor-grabbing', muted && 'opacity-[.72] transition-opacity hover:opacity-100')}
    >
      <Link
        to="/tasks/$id"
        params={{ id: t.id }}
        draggable={false}
        className={cn(
          'relative block overflow-hidden rounded-lg border border-border-subtle bg-background p-2.5 text-sm transition-shadow duration-700 hover:bg-layer-2',
          returned && 'ring-2 ring-primary/60',
          accent && 'pl-3.5',
        )}
      >
        {accent && (
          <>
            <span aria-hidden className="pointer-events-none absolute inset-x-0 top-0 h-9" style={{ background: `linear-gradient(color-mix(in oklab, ${accent} 16%, transparent), transparent)` }} />
            <span aria-hidden className="absolute inset-y-0 left-0 w-1" style={{ background: accent }} />
          </>
        )}
        {t.parent && (
          <div className="relative mb-1 flex min-w-0 items-center gap-1 pr-5 text-[11px] text-fg-tertiary" title="Parent task">
            <CornerLeftUp className="size-3 shrink-0" aria-hidden />
            <span className="truncate">{hierarchy?.parentTitle ?? `task ${t.parent.slice(-6)}`}</span>
          </div>
        )}
        <div className="relative flex items-start gap-1.5">
          {t.checkout && <Circle className="mt-1 size-2 shrink-0 fill-success text-success" aria-label="in progress" />}
          {t.key && (
            <span data-slot="task-key" className="mt-0.5 shrink-0 font-mono text-[11px] font-medium text-fg-tertiary">
              {t.key}
            </span>
          )}
          <span className="min-w-0 flex-1 wrap-anywhere pr-5">{t.title}</span>
        </div>
        <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs">
          <Badge variant={t.state === 'doing' ? 'default' : 'outline'} className="max-w-full">
            <span className="truncate">{stateChip(t)}</span>
          </Badge>
          <StageChip task={t} />
          {onStart && (
            <Button
              size="sm"
              variant="outline"
              className="ml-auto h-6 px-2"
              onClick={(e) => {
                e.preventDefault()
                e.stopPropagation()
                onStart()
              }}
            >
              <Play /> Start
            </Button>
          )}
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-1 text-xs text-fg-secondary">
          <Badge variant="secondary">{ownerLabel(t.owner)}</Badge>
          {t.reviewer && <span className="text-fg-tertiary">→ {ownerLabel(t.reviewer)}</span>}
          {home && (
            <Badge variant="outline" className={cn('gap-1', muted && 'border-dashed')}>
              <span className={cn('size-1.5 rounded-full', home.online ? 'bg-success' : 'bg-fg-tertiary')} aria-hidden />
              on {home.name}
            </Badge>
          )}
          {t.where && <Badge variant="outline">{t.where}</Badge>}
          {t.harness && <Badge variant="outline">{t.harness}</Badge>}
          <AttachmentCount items={t.attachments} />
          {children && children.total > 0 && (
            <span className="flex items-center gap-0.5 tabular-nums" title={`${children.done} of ${children.total} children done`}>
              <ListTree className="size-3" aria-hidden />
              {children.done}/{children.total}
            </span>
          )}
          <CostFlag task={t} />
          <CostChip task={t} className="max-w-full whitespace-normal" />
          <span className="ml-auto text-fg-tertiary tabular-nums">{age(t.updated_ms)}</span>
        </div>
        {(t.blockers.length > 0 || kids) && (
          <div className="mt-1.5 flex flex-wrap items-center gap-1 text-xs">
            {t.state === 'blocked' && first && (
              <Badge variant="destructive" className="max-w-full">
                <span className="truncate">blocked: {first.kind === 'task' ? `task ${first.id.slice(-6)}` : first.raw}</span>
              </Badge>
            )}
            {t.blockers.length > 0 && (
              <Badge variant="outline" className="text-fg-secondary">
                <Blocks /> waiting on {t.blockers.length}
              </Badge>
            )}
            {/* Derived from the children, never a stored blocker: no state changes with it. */}
            {kids && (
              <Badge variant="outline" className="border-danger-border text-fg-secondary">
                <Hourglass /> {kids}
              </Badge>
            )}
          </div>
        )}
      </Link>
      <CardMenu task={t} />
      {actions}
    </li>
  )
}