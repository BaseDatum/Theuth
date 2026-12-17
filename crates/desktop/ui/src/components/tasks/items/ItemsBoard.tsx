import { ArrowRight, ChevronRight, MoreHorizontal } from 'lucide-react'
import { type DragEvent, type HTMLAttributes, type ReactNode, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { type Lens, inLens } from '@/lib/lens'
import { cn } from '@/lib/utils'
import type { Item, ItemCounts, ItemDep, Task } from '@/rpc/bindings/method.tasks.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { type BoardSearch } from '../boardMemory'
import { ITEM_STATUS, SEGMENTS, countLine, segments, splitItems, tint } from './item-status'
import { type ItemRow, itemRows, matchesItemTarget, openTasks } from './item-view'
import { useItems, useLiveItems, useMoveTaskToItem } from './useItems'

/** What the board hands the task renderer for one task: the HTML5 drag handlers for its `<li>` and its "Move to item" menu. */
export type TaskExtras = { liProps: HTMLAttributes<HTMLLIElement>; actions: ReactNode }

/** A task being dragged: which task, and the item it leaves. */
type Drag = { task: string; from: string }

/** The segmented bar of an item: one piece per non-empty open state, widths a share of the drawn states. */
function Bar({ counts }: { counts: ItemCounts }) {
  return (
    <div role="presentation" className="flex h-2 overflow-hidden rounded-[4px] bg-border-subtle">
      {segments(counts).map((s) => (
        <i key={s.key} data-segment={s.key} className="block" style={{ width: `${s.pct}%`, background: SEGMENTS.find((x) => x.key === s.key)?.colour }} />
      ))}
    </div>
  )
}

/**
 * A task's "Move to item" menu: the other open items, Upkeep included. The keyboard and touch way of what the drag does,
 * through the same mutation. Its pointer events stay off the card around it (drag, open), like the card's own ⋯ menu.
 */
function MoveToItem({ task, from, targets, onMove }: { task: Task; from: string; targets: readonly Item[]; onMove: (task: string, item: string) => void }) {
  const others = targets.filter((i) => i.id !== from)
  if (others.length === 0) return null
  return (
    <span className="absolute top-1.5 right-8" onPointerDown={(e) => e.stopPropagation()} onClick={(e) => e.stopPropagation()}>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="icon-xs" aria-label={`Move to item: ${task.title}`} title="Move to item" className="pointer-coarse:size-11">
            <MoreHorizontal />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-64">
          <DropdownMenuLabel className="text-xs font-normal text-fg-tertiary">Move to item</DropdownMenuLabel>
          {others.map((i) => (
            <DropdownMenuItem key={i.id} onSelect={() => onMove(task.id, i.id)} title={i.outcome || undefined}>
              {i.key && <span className="mr-1.5 shrink-0 font-mono text-[11px] text-fg-tertiary">{i.key}</span>}
              <span className="truncate">{i.name}</span>
              {i.is_upkeep && <span className="text-fg-tertiary"> · always open</span>}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </span>
  )
}

/** A clickable item dependency chip used in the card's "Waiting on" strip and expanded detail row. */
function DepLink({ dep, prefix, slot, onOpen }: { dep: ItemDep; prefix?: string; slot?: string; onOpen: (id: string) => void }) {
  return (
    <a
      href={`#item-${dep.item}`}
      data-slot={slot}
      data-dep-item={dep.item}
      onClick={(e) => {
        e.preventDefault()
        onOpen(dep.item)
      }}
      className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-medium text-warning underline decoration-warning/40 underline-offset-2 hover:bg-warning-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-11"
    >
      <ArrowRight className="size-3 shrink-0" aria-hidden />
      <span>
        {prefix ? `${prefix} ` : ''}
        {dep.name} · {dep.count}
      </span>
    </a>
  )
}

/**
 * One item: a collapsed row (name and outcome, the bar and its count line, the status pill, a "waiting on you" badge,
 * and any cross-item "Waiting on <item> · N" link) whose button opens the item's detail and tasks. The whole block is a
 * drop target for a dragged task.
 */
function ItemBlock({
  row,
  open,
  selected,
  onToggle,
  onOpenItem,
  over,
  dropProps,
  sectionRef,
  children,
}: {
  row: ItemRow
  open: boolean
  selected?: boolean
  onToggle: () => void
  onOpenItem: (id: string) => void
  over: boolean
  dropProps: HTMLAttributes<HTMLElement>
  sectionRef: (el: HTMLElement | null) => void
  children: ReactNode
}) {
  const { item, counts } = row
  const status = ITEM_STATUS[item.status]
  const panel = useId()
  const waiting = item.waiting_on_you.length
  const firstDep = item.depends_on[0]
  const extraDeps = item.depends_on.length > 1 ? item.depends_on.length - 1 : 0
  const hasDepsDetail = item.depends_on.length > 0 || item.blocks.length > 0
  return (
    <section
      ref={sectionRef}
      data-item-id={item.id}
      data-selected={selected || undefined}
      data-drop-over={over || undefined}
      {...dropProps}
      className={cn(
        'mb-2 rounded-[10px] border border-border-subtle bg-layer-1',
        selected && 'border-primary/50 ring-2 ring-primary/30',
        over && 'border-primary bg-primary/10 ring-2 ring-primary',
      )}
    >
      <button
        type="button"
        aria-expanded={open}
        aria-controls={panel}
        onClick={onToggle}
        className="grid w-full cursor-pointer grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-2 rounded-[10px] px-3.5 py-3 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring/50 md:grid-cols-[minmax(0,1fr)_240px_100px] md:gap-3 pointer-coarse:min-h-11"
      >
        <span className="flex min-w-0 items-start gap-2">
          <ChevronRight className={cn('mt-0.5 size-4 shrink-0 text-fg-tertiary transition-transform', open && 'rotate-90')} aria-hidden />
          <span className="min-w-0">
            <span className="block font-semibold wrap-anywhere">
              {item.key && (
                <span data-slot="item-key" className="mr-2 font-mono text-xs font-medium text-fg-tertiary">
                  {item.key}
                </span>
              )}
              <span data-slot="name">{item.name}</span>
              {waiting > 0 && (
                <span data-slot="waiting-on-you" className="ml-2 inline-block rounded-full border border-warning-border bg-warning-bg px-[7px] py-px align-middle text-[11px] font-semibold text-warning">
                  {waiting} waiting on you
                </span>
              )}
            </span>
            {item.outcome && (
              <span data-slot="outcome" className="mt-0.5 block text-[12.5px] text-fg-tertiary">
                {item.outcome}
              </span>
            )}
          </span>
        </span>
        <span className="order-3 col-span-2 block md:order-2 md:col-span-1">
          <Bar counts={counts} />
          <span data-slot="counts" className="mt-1 block text-[11.5px] text-fg-tertiary">
            {countLine(counts)}
          </span>
        </span>
        <span
          data-slot="status"
          data-status={item.status}
          className="order-2 justify-self-end rounded-full border px-[9px] py-[3px] text-xs whitespace-nowrap md:order-3"
          style={{ color: status.colour, borderColor: tint(status.colour, 45), background: tint(status.colour, 12) }}
        >
          {status.label}
        </span>
      </button>
      {firstDep && (
        <div data-slot="waiting-on-dep" className="-mt-1 flex flex-wrap items-center gap-1.5 pr-3.5 pb-2.5 pl-8.5 text-xs text-fg-secondary">
          <DepLink dep={firstDep} prefix="Waiting on" slot="waiting-on-dep-link" onOpen={onOpenItem} />
          {extraDeps > 0 && (
            <span data-slot="waiting-on-dep-more" className="rounded-full border border-border-subtle bg-layer-2 px-1.5 py-px text-[11px] font-medium text-fg-tertiary">
              +{extraDeps}
            </span>
          )}
        </div>
      )}
      {open && (
        <div id={panel} className="px-3.5 pb-3">
          {hasDepsDetail && (
            <div data-slot="item-deps" className="mb-2.5 flex flex-wrap items-center gap-x-4 gap-y-1.5 rounded-md border border-border-subtle bg-layer-2/50 px-2.5 py-1.5 text-xs">
              {item.depends_on.length > 0 && (
                <div data-slot="item-depends-on" className="flex flex-wrap items-center gap-1">
                  <span className="font-medium text-fg-tertiary">Depends on:</span>
                  {item.depends_on.map((dep) => (
                    <DepLink key={dep.item} dep={dep} onOpen={onOpenItem} />
                  ))}
                </div>
              )}
              {item.blocks.length > 0 && (
                <div data-slot="item-blocks" className="flex flex-wrap items-center gap-1">
                  <span className="font-medium text-fg-tertiary">Blocks:</span>
                  {item.blocks.map((dep) => (
                    <DepLink key={dep.item} dep={dep} onOpen={onOpenItem} />
                  ))}
                </div>
              )}
            </div>
          )}
          {children}
        </div>
      )}
    </section>
  )
}

/**
 * The Tasks page's first face: one row per item, the item being the level above tasks. The page's filters apply inside the
 * items (`itemRows`); the item list is the engine's (`item_list`, narrowed by project), its status the engine's too.
 * Dragging a task row onto another item's row moves it (`task_update { item }`); each task also has a "Move to item" menu.
 * `renderTask` draws a task exactly as the board draws a card: it must render an `<li>` carrying `extras.liProps` and `extras.actions`.
 */
export function ItemsBoard({
  search,
  project,
  byId,
  lens,
  itemNotFound = false,
  renderTask,
}: {
  /** The board's filters, as the other views take them. */
  search: BoardSearch
  /** The selected project; `''` spans every project. */
  project: string
  /** Every task, for the "open blocker" rule. */
  byId: ReadonlyMap<string, Task>
  lens?: Lens
  /** True when `item_get(search.item)` already confirmed the deep-linked item does not exist. */
  itemNotFound?: boolean
  renderTask: (task: Task, extras: TaskExtras) => ReactNode
}) {
  // Owners narrow tasks, not items (an item's owner is not its tasks' owners), so only the project goes to the engine.
  const filter = useMemo(() => ({ include_closed: true, project: project === '' ? null : project }), [project])
  const supported = useQuerySupport(['item_list'])
  const items = useItems(filter)
  useLiveItems()
  const move = useMoveTaskToItem()
  const [openIds, setOpenIds] = useState<ReadonlySet<string>>(new Set())
  const [foldOpen, setFoldOpen] = useState(false)
  const [over, setOver] = useState<string | null>(null)
  const dragRef = useRef<Drag | null>(null)
  const sectionRefs = useRef<Map<string, HTMLElement>>(new Map())
  const doneId = useId()

  const scoped = useMemo(() => (items.data ?? []).filter((i) => !lens || inLens(lens, i.project ?? null)), [items.data, lens])
  const rows = useMemo(() => itemRows(scoped, search, byId), [scoped, search, byId])
  const { open, done } = useMemo(() => splitItems(rows.map((r) => r.item)), [rows])
  const byItem = useMemo(() => new Map(rows.map((r) => [r.item.id, r])), [rows])
  // Where a task can go: every open item of the list, whatever the filters hid.
  const targets = useMemo(() => splitItems(scoped).open, [scoped])
  const openRows = open.flatMap((i) => byItem.get(i.id) ?? [])
  const doneRows = done.flatMap((i) => byItem.get(i.id) ?? [])
  const total = openRows.reduce((n, r) => n + openTasks(r.counts), 0)

  const openItem = useCallback(
    (id: string) => {
      if (doneRows.some((r) => r.item.id === id)) setFoldOpen(true)
      setOpenIds((s) => {
        if (s.has(id)) return s
        const next = new Set(s)
        next.add(id)
        return next
      })
      queueMicrotask(() => {
        const el = sectionRefs.current.get(id)
        el?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' })
        el?.querySelector<HTMLButtonElement>('button[aria-expanded]')?.focus()
      })
    },
    [doneRows],
  )

  // Deep-linking to an item (`?item=<id|key>`, `theuth://items/<id>`, or legacy `?q=<key>`) auto-expands it.
  useEffect(() => {
    const target = search.item?.trim()
    if (target) {
      const exact = rows.find((r) => matchesItemTarget(r.item, target))
      if (exact) openItem(exact.item.id)
      return
    }
    const q = search.q?.trim().toLowerCase()
    if (!q) return
    const exact = rows.find(
      (r) => r.item.id.toLowerCase() === q || (r.item.key !== null && r.item.key !== undefined && r.item.key.toLowerCase() === q),
    )
    if (exact) openItem(exact.item.id)
  }, [search.item, search.q, rows, openItem])

  // If the filter explicitly asks for done tasks and only done items match, unfold Done so they are visible immediately.
  useEffect(() => {
    if (search.states?.includes('done') && openRows.length === 0 && doneRows.length > 0) {
      setFoldOpen(true)
    }
  }, [search.states, openRows.length, doneRows.length])

  if (!supported) return <p role="status" className="p-6 text-center text-sm text-fg-tertiary">Items are not available on this engine.</p>
  if (search.item && itemNotFound) {
    return (
      <p role="status" data-slot="item-not-found" className="p-6 text-center text-sm text-fg-tertiary">
        Item “{search.item}” was not found.
      </p>
    )
  }
  if (items.isPending) return <p role="status" className="p-6 text-center text-sm text-fg-tertiary">Loading items…</p>
  if (items.isError) return <p role="status" className="p-6 text-center text-sm text-fg-tertiary">Items could not be loaded: {items.error.message}</p>
  if (search.item && !scoped.some((i) => matchesItemTarget(i, search.item!))) {
    return (
      <p role="status" data-slot="item-not-found" className="p-6 text-center text-sm text-fg-tertiary">
        Item “{search.item}” was not found.
      </p>
    )
  }
  if (scoped.length === 0) return <p role="status" className="p-6 text-center text-sm text-fg-tertiary">No items yet. An item groups the tasks that deliver one outcome.</p>
  if (rows.length === 0) return <p role="status" className="p-6 text-center text-sm text-fg-tertiary">No item has a task matching these filters.</p>

  const toggle = (id: string) =>
    setOpenIds((s) => {
      const next = new Set(s)
      if (!next.delete(id)) next.add(id)
      return next
    })
  const drop = (id: string): HTMLAttributes<HTMLElement> => ({
    onDragOver: (e: DragEvent) => {
      const d = dragRef.current
      if (!d || d.from === id) return
      e.preventDefault()
      if (e.dataTransfer) e.dataTransfer.dropEffect = 'move'
      setOver(id)
    },
    onDragLeave: (e: DragEvent) => {
      if (!(e.relatedTarget instanceof Node) || !e.currentTarget.contains(e.relatedTarget)) setOver((o) => (o === id ? null : o))
    },
    onDrop: (e: DragEvent) => {
      const d = dragRef.current
      dragRef.current = null
      setOver(null)
      if (!d || d.from === id) return
      e.preventDefault()
      move.mutate({ id: d.task, item: id })
    },
  })
  const extrasFor = (t: Task, from: string): TaskExtras => ({
    liProps: {
      draggable: true,
      onDragStart: (e) => {
        dragRef.current = { task: t.id, from }
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move'
          e.dataTransfer.setData('text/plain', t.id)
        }
      },
      onDragEnd: () => {
        dragRef.current = null
        setOver(null)
      },
    },
    actions: <MoveToItem task={t} from={from} targets={targets} onMove={(id, item) => move.mutate({ id, item })} />,
  })
  const block = (row: ItemRow) => (
    <ItemBlock
      key={row.item.id}
      row={row}
      open={openIds.has(row.item.id)}
      selected={Boolean(search.item && matchesItemTarget(row.item, search.item))}
      onToggle={() => toggle(row.item.id)}
      onOpenItem={openItem}
      over={over === row.item.id}
      dropProps={drop(row.item.id)}
      sectionRef={(el) => {
        if (el) sectionRefs.current.set(row.item.id, el)
        else sectionRefs.current.delete(row.item.id)
      }}
    >
      {row.tasks.length === 0 ? (
        <p className="py-2 text-sm text-fg-tertiary">No tasks in this item.</p>
      ) : (
        <ul aria-label={`Tasks of ${row.item.name}`} className="flex flex-col gap-2">
          {row.tasks.map((t) => renderTask(t, extrasFor(t, row.item.id)))}
        </ul>
      )}
    </ItemBlock>
  )

  return (
    <div className="p-3">
      <p data-slot="header" className="mb-2 text-xs text-fg-tertiary">
        {openRows.length} {openRows.length === 1 ? 'item' : 'items'} · {total} open {total === 1 ? 'task' : 'tasks'}
      </p>
      {openRows.map(block)}
      {doneRows.length > 0 && (
        <section data-section="done" className="mt-4">
          <button
            type="button"
            aria-expanded={foldOpen}
            aria-controls={doneId}
            onClick={() => setFoldOpen((o) => !o)}
            className="flex w-full items-center gap-1.5 rounded-md py-1 text-left text-xs font-semibold tracking-wide text-fg-secondary uppercase outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-11"
          >
            <ChevronRight className={cn('size-4 text-fg-tertiary transition-transform', foldOpen && 'rotate-90')} aria-hidden />
            Done
            <span className="font-normal text-fg-tertiary tabular-nums">{doneRows.length}</span>
          </button>
          <div id={doneId} hidden={!foldOpen} className="mt-1">
            {foldOpen && doneRows.map(block)}
          </div>
        </section>
      )}
    </div>
  )
}
