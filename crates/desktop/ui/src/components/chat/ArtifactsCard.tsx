// The Artifacts card: a long session's artifacts as one full-width tray card — names, not files (a lineage's versions
// collapse to its newest, `groupArtifacts`), under day headers, the newest one tap away, the rows virtualised.
import { useVirtualizer } from '@tanstack/react-virtual'
import { type KeyboardEvent, memo, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { ago } from '@/components/sidebar/AgentTree'
import { showArtifact } from '@/components/tiles/open'
import { backgroundColors } from '@/lib/background-colors'
import { cn } from '@/lib/utils'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { useScope } from '@/store/engine-scope'
import { useSessionField } from '@/store/sessions'
import { GLYPH } from './ArtifactCard'
import { type ArtifactRow, artifactCounts, groupArtifacts } from './artifactGroups'
import { BackgroundCard } from './BackgroundCard'
import { usePayloadDrag } from './Panes'
import { artifactDrag } from './tray-drag'

/** The filter shows above this many names. */
export const FILTER_OVER = 8
/** The list's height cap: 7 rows, or a quarter of the visible band where that is less (the tray itself scrolls past half of it). */
const LIST_MAX = 252
const LIST_CAP = `min(${LIST_MAX}px, calc(var(--visible-band, 100dvh) / 4))`
const ROW = 36
const ROW_COARSE = 44
const DAY = 28

export const artifactsCardId = (session: string) => `artifacts-${session}`

type Item = { key: string; day: string } | { key: string; row: ArtifactRow; ordinal: number }

const coarseQuery = '(pointer: coarse)'
const subscribeCoarse = (onChange: () => void) => {
  const m = window.matchMedia?.(coarseQuery)
  m?.addEventListener('change', onChange)
  return () => m?.removeEventListener('change', onChange)
}
const useCoarse = () => useSyncExternalStore(subscribeCoarse, () => window.matchMedia?.(coarseQuery).matches ?? false, () => false)

function useNow(active: boolean): number {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (!active) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 30_000)
    return () => clearInterval(timer)
  }, [active])
  return now
}

/** `now`, `3m`, `2h`, `5d`. */
const since = (a: Artifact, now: number): string => {
  const t = ago(new Date(a.created_at * 1000).toISOString(), now)
  return t.endsWith('s') ? 'now' : t
}

const chip = 'shrink-0 rounded-md bg-layer-2 px-1.5 text-[11px] text-fg-secondary tabular-nums'

/**
 * The Artifacts section of the tray. `artifacts` is the session's whole list (newest first or not: it is regrouped);
 * `now` pins the clock (default: live). Past `FILTER_OVER` names a filter appears. `settled`: the tray finished opening —
 * an expanded card then scrolls itself into view.
 */
export function ArtifactsCard({ session, artifacts, settled, now: pinned }: { session: string; artifacts: Artifact[]; settled: boolean; now?: number }) {
  const { sessions: store } = useScope()
  const expanded = useSessionField(session, 'artifactsExpanded') ?? false
  const [query, setQuery] = useState('')
  const ref = useRef<HTMLDivElement>(null)
  const live = useNow(expanded && pinned === undefined)
  const now = pinned ?? live
  useEffect(() => {
    if (expanded && settled) ref.current?.scrollIntoView({ block: 'nearest' })
  }, [expanded, settled])

  const groups = useMemo(() => {
    const all = groupArtifacts(artifacts, now)
    return query.trim() && all.names > FILTER_OVER ? groupArtifacts(artifacts, now, query) : all
  }, [artifacts, now, query])
  const filtering = groups.names > FILTER_OVER && query.trim() !== ''
  const items = useMemo(() => {
    const out: Item[] = []
    let ordinal = 0
    for (const day of groups.days) {
      out.push({ key: `day:${day.label}`, day: day.label })
      for (const row of day.rows) out.push({ key: row.name, row, ordinal: ordinal++ })
    }
    return out
  }, [groups])
  const rows = items.reduce((n, i) => n + ('row' in i ? 1 : 0), 0)

  return (
    <div ref={ref} id={artifactsCardId(session)} data-artifacts-card="" className="shrink-0">
      <BackgroundCard
        title="Artifacts"
        color={backgroundColors.artifacts.bg}
        summary={artifactCounts(groups.names, groups.total)}
        expanded={expanded}
        onExpanded={(open) => store.getState().setBackgroundExpanded(session, 'artifacts', open)}
        bodyScroll=""
      >
        {groups.newest && !filtering && <NewestRow session={session} a={groups.newest} />}
        {groups.names > FILTER_OVER && (
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter artifacts"
            aria-label="Filter artifacts"
            className="mb-1 h-9 w-full rounded-md border bg-transparent px-2 text-base outline-none placeholder:text-fg-tertiary focus-visible:ring-2 focus-visible:ring-ring md:h-7 md:text-xs"
          />
        )}
        {rows > 0 ? <ArtifactList session={session} items={items} rows={rows} now={now} /> : <p role="status" className="py-1 text-fg-tertiary">{groups.total ? 'No artifact matches.' : 'No artifacts.'}</p>}
      </BackgroundCard>
    </div>
  )
}

/** The newest artifact of the session, one tap from open: highlighted above the list. */
function NewestRow({ session, a }: { session: string; a: Artifact }) {
  const drag = artifactDrag(session, a.call_id, a.title)
  const dragProps = usePayloadDrag(drag.payload, drag.title)
  return (
    <button
      type="button"
      data-newest=""
      title={a.name}
      className="mb-1 flex min-h-9 w-full items-center gap-2 rounded-md bg-layer-2 px-2 py-1 text-left outline-none hover:bg-layer-3 focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11"
      onClick={() => showArtifact(session, a.call_id)}
      {...dragProps}
    >
      <span className="shrink-0 text-[11px] font-medium uppercase tracking-wide text-fg-tertiary">Newest:</span>
      <span className="min-w-0 flex-1 truncate font-medium">{a.title}</span>
      {a.version > 1 && <span className={chip}>v{a.version}</span>}
      <span className="shrink-0 text-fg-secondary">· open</span>
    </button>
  )
}

/** Day headers and name rows as one flat, windowed list: only what is on screen (and a few rows around it) is mounted. */
function ArtifactList({ session, items, rows, now }: { session: string; items: Item[]; rows: number; now: number }) {
  const coarse = useCoarse()
  const box = useRef<HTMLDivElement>(null)
  const rowSize = coarse ? ROW_COARSE : ROW
  const v = useVirtualizer({
    count: items.length,
    getScrollElement: () => box.current,
    estimateSize: (i) => ('row' in items[i]! ? rowSize : DAY),
    getItemKey: (i) => items[i]!.key,
    overscan: 8,
    initialRect: { width: 0, height: LIST_MAX },
  })
  const rowIndex = useMemo(() => items.flatMap((item, i) => ('row' in item ? [i] : [])), [items])

  const focusAt = (index: number, tries = 6) => {
    v.scrollToIndex(index)
    const attempt = (left: number) => {
      const el = box.current?.querySelector<HTMLElement>(`[data-index="${index}"] button`)
      if (el) el.focus()
      else if (left > 0) requestAnimationFrame(() => attempt(left - 1))
    }
    requestAnimationFrame(() => attempt(tries))
  }
  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return
    const at = (e.target as HTMLElement).closest<HTMLElement>('[data-index]')
    const item = at ? items[Number(at.dataset.index)] : undefined
    if (!item || !('row' in item)) return
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? rows - 1 : item.ordinal + (e.key === 'ArrowDown' ? 1 : -1)
    const target = rowIndex[next]
    if (target === undefined) return
    e.preventDefault()
    focusAt(target)
  }

  const total = v.getTotalSize()
  return (
    <div ref={box} className="overflow-y-auto overscroll-contain" style={{ height: total, maxHeight: LIST_CAP }}>
      <ul role="list" aria-label="Artifacts" className="relative w-full" style={{ height: total }} onKeyDown={onKeyDown}>
        {v.getVirtualItems().map((vi) => {
          const item = items[vi.index]!
          const place = { height: vi.size, transform: `translateY(${vi.start}px)` }
          return 'row' in item ? (
            <li key={vi.key} data-index={vi.index} role="listitem" aria-posinset={item.ordinal + 1} aria-setsize={rows} className="absolute top-0 left-0 w-full" style={place}>
              <ArtifactRowButton session={session} row={item.row} now={now} />
            </li>
          ) : (
            <li key={vi.key} data-index={vi.index} role="presentation" className="absolute top-0 left-0 flex w-full items-end px-2 pb-1 text-[11px] font-medium uppercase tracking-wide text-fg-tertiary" style={place}>
              {item.day}
            </li>
          )
        })}
      </ul>
    </div>
  )
}

const ArtifactRowButton = memo(function ArtifactRowButton({ session, row, now }: { session: string; row: ArtifactRow; now: number }) {
  const { head } = row
  const drag = artifactDrag(session, head.call_id, head.title)
  const dragProps = usePayloadDrag(drag.payload, drag.title)
  const Glyph = GLYPH[head.kind]
  return (
    <button
      type="button"
      title={head.name}
      className={cn('flex h-full w-full items-center gap-2 rounded px-2 text-left outline-none hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring')}
      onClick={() => showArtifact(session, head.call_id)}
      {...dragProps}
    >
      <Glyph aria-hidden className="size-4 shrink-0 text-fg-tertiary" />
      <span className="min-w-0 flex-1 truncate font-medium">{head.title}</span>
      {row.versions > 1 && <span className={chip}>v{row.versions}</span>}
      <span className="shrink-0 text-fg-tertiary tabular-nums">{since(head, now)}</span>
    </button>
  )
})
