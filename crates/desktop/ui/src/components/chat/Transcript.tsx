import { defaultRangeExtractor, type Range, type VirtualItem, type Virtualizer, useVirtualizer } from '@tanstack/react-virtual'
import { ArrowDown, ChevronDown, ChevronUp } from 'lucide-react'
import { useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { Button } from '@/components/ui/button'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { bucket, counters, estimateRow, heights, MeasuredContext, persist, remember } from '@/lib/measured'
import { useNudges } from '@/lib/nudges'
import { markStartup, snapshotStale } from '@/lib/startup-marks'
import { useApi } from '@/lib/rpc'
import { useToolRuns } from '@/lib/tool-runs'
import { useTranscriptWidth } from '@/lib/transcript-width'
import { cn } from '@/lib/utils'
import { type Prompt, useApprovals, useAsks, useSecretRequests } from '@/store/approvals'
import { useElementForms } from '@/store/element-forms'
import { useScope } from '@/store/engine-scope'
import { useApprovalGroups } from '@/store/approval-groups'
import { useSecretApprovalBatches } from '@/store/secret-batch'
import {
  type Activity,
  freshness,
  shownActivity,
  statusLine,
  useEntries,
  useSessionField,
} from '@/store/sessions'
import { ApprovalGroupCard } from './ApprovalGroupCard'
import { BatchApprovalCard } from './BatchApprovalCard'
import { FormPromptCard, Message, PromptCard, ReadOnlyContext } from './Message'
import { entrySeq } from '@/lib/streams'
import { ActivityIndicator } from './Indicators'
import { window as reach } from './lookahead'
import { type Row, buildRows } from './rows'
import { type Anchor, step } from './scroll-anchor'
import { motionAllowed } from '@/lib/animations'
import { LiveRowTracker } from './entrance'
import { ActivityGroupCard, firstEntry } from './ActivityGroupCard'
import { ToolRunCard } from './ToolRunCard'
import { useTranscriptFollow } from './follow'
import { settleOn, takeJump, useTranscriptJump } from './jump'
import { followContent, followViewport } from './viewport-follow'
import { NextSteps, useNextPick, useNextSteps } from './NextSteps'
import { notesFor, usePendingNotes } from '@/lib/voice-pending'
import { PendingNoteBubble } from './PendingNote'

const PAGE = 60
/** Distance from the bottom (px) within which a downward user scroll re-pins the view. */
export const REPIN_GAP = 24
/** Distance from the top (px) at which the previous page loads. */
const TOP = 200
/** Ms without a scroll event (and after `touchend`) before the scroller counts as at rest (135 §3.3). */
const REST = 200
/** Upper bound of the slack (px). */
const SLACK_MAX = 40_000
/** Content width (px) assumed before the column is measured: the `md:max-w-[768px]` (or wide `md:max-w-[1229px]`) column minus `px-4`. */
const DEFAULT_WIDTH = 736
const WIDE_DEFAULT_WIDTH = 1197

type Scroller = Virtualizer<HTMLDivElement, Element>

/**
 * Pure pin transition on a non-programmatic scroll event:
 * - upward scroll unsticks immediately, EXCEPT when the browser clamped a pinned view downward because
 *   `maxTop = scrollHeight - clientHeight` shrank (e.g. NextSteps unmounting, an over-estimated bubble measuring
 *   shorter, or the composer shrinking after send) and the view is still at the new bottom (`gap <= 2`);
 * - downward scroll re-pins only within `repinGap`;
 * - unchanged `scrollTop` (layout growth / viewport shrink) never unsticks.
 */
export function nextStuckOnScroll(
  stuck: boolean,
  prevTop: number,
  top: number,
  gap: number,
  repinGap = REPIN_GAP,
  prevMaxTop?: number,
  maxTop?: number,
): boolean {
  if (top < prevTop) {
    if (stuck && prevMaxTop !== undefined && maxTop !== undefined && maxTop < prevMaxTop && gap <= 2) return true
    return false
  }
  if (top > prevTop && gap <= repinGap) return true
  return stuck
}

/** Prepend height that could not be absorbed by existing slack. */
export function computePrependOverflow(estimated: number, prevSlack: number): number {
  return Math.max(0, estimated - prevSlack)
}

/** Merge urgent `[lo..hi]` items and `deferred` lookahead keys into ONE sorted keyed array so rows crossing into the viewport never unmount/remount across sibling React slots. */
export function mergeVisibleAndDeferred(
  items: readonly VirtualItem[],
  lo: number,
  hi: number,
  deferred: readonly string[],
  indexOf: ReadonlyMap<string, number>,
  cache: readonly VirtualItem[],
): VirtualItem[] {
  const byIndex = new Map<number, VirtualItem>()
  for (const item of items) {
    if (item.index >= lo && item.index <= hi) byIndex.set(item.index, item)
  }
  for (const key of deferred) {
    const i = indexOf.get(key)
    if (i === undefined || byIndex.has(i)) continue
    const item = cache[i]
    if (item) byIndex.set(i, item)
  }
  return [...byIndex.values()].sort((a, b) => a.index - b.index)
}

/** What a row is anchored by across re-keying: its (first) entry id; a prompt or gap row has only its key. */
const rowEntry = (row: Row): string =>
  'entry' in row
    ? row.entry.id
    : 'run' in row
      ? (row.run[0]?.id ?? row.key)
      : 'activity' in row
        ? (firstEntry(row.activity[0])?.id ?? row.key)
        : row.key
const rowHas = (row: Row | undefined, id: string): boolean =>
  row !== undefined &&
  ('run' in row
    ? row.run.some((e) => e.id === id)
    : 'activity' in row
      ? row.activity.some((item) => (Array.isArray(item) ? item.some((e) => e.id === id) : item.id === id))
      : rowEntry(row) === id)

/**
 * The anchor element: inside `root` (the anchor row's element), the deepest descendant whose box straddles the
 * scroller's top `edge` (depth ≤ 8, zero-height nodes skipped) — what the reader is actually looking at.
 */
function anchorElement(root: Element, edge: number): Element {
  let node = root
  for (let depth = 0; depth < 8; depth++) {
    let next: Element | null = null
    for (const child of node.children) {
      const r = child.getBoundingClientRect()
      if (r.height > 0 && r.top <= edge && r.bottom > edge) {
        next = child
        break
      }
    }
    if (!next) break
    node = next
  }
  return node
}

/**
 * Batch-read live DOM heights of every connected mounted row before `v.measure()` clears `itemSizeCache`, then
 * write those live heights back so already-mounted rows whose own ResizeObserver does not fire never regress to
 * `estimateRow()` (causing blank gaps on overestimates or overlapping bubbles on underestimates).
 */
export function reseedMountedHeights(
  v: Pick<Scroller, 'elementsCache' | 'indexFromElement' | 'itemSizeCache' | 'measure'>,
  rows: readonly Pick<Row, 'key'>[],
  fresh: Set<string>,
): number {
  const live: Array<[string, number]> = []
  for (const el of v.elementsCache.values()) {
    if (!el.isConnected) continue
    const idx = v.indexFromElement(el)
    const row = rows[idx]
    if (!row) continue
    const h = Math.round((el as HTMLElement).offsetHeight)
    if (h > 0) live.push([row.key, h])
  }
  v.measure()
  for (const [key, h] of live) {
    v.itemSizeCache.set(key, h)
    fresh.add(key)
  }
  return live.length
}

/** `paddingStart := px` applied now, with the positions recomputed in full (not from the row that just resized). */
function setSlack(v: Scroller, px: number): void {
  // `getMeasurements` is incremental from the lowest resized row: drain a pending partial pass at the old padding,
  // change it, then force the full pass so every row's start carries the new padding. Both reads are memoised.
  v.getTotalSize()
  v.setOptions({ ...v.options, paddingStart: px })
  v.getTotalSize()
}

const WORD: Record<Activity, string> = {
  idle: '',
  thinking: 'thinking…',
  reasoning: 'thinking…',
  streaming: 'streaming…',
  tool: 'running tool…',
  compacting: 'compacting…',
  harvesting: 'harvesting…',
  vision: 'inspecting images…',
}

type Tick = { index: number; ask: string; reply: string }

/** One tick per turn opener: its row index, the question and the first reply text. */
function ticksOf(rows: Row[]): Tick[] {
  const out: Tick[] = []
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i]
    if (!row || !('entry' in row)) continue
    const e = row.entry
    const last = out[out.length - 1]
    if (e.kind === 'user' && e.turn !== undefined) out.push({ index: i, ask: e.text, reply: '' })
    else if (e.kind === 'assistant' && last && !last.reply) last.reply = e.text
  }
  return out
}

/**
 * Grok-style ruler on the right: one muted line per turn, the turn at `at`
 * highlighted; hovering shows prev/next chevrons and a preview per line.
 * Pointer-only: hidden below `md`.
 */
function Ruler({ ticks, at, onJump }: { ticks: Tick[]; at: number; onJump(index: number): void }) {
  if (ticks.length < 2) return null
  const cur = ticks.findLastIndex((t) => t.index <= at)
  const prev = ticks[cur - 1]
  const next = ticks[cur + 1]
  const chevron = 'size-5 rounded text-fg-tertiary opacity-0 transition-opacity group-hover:opacity-100 hover:text-foreground disabled:invisible'
  return (
    <div className="group absolute inset-y-3 right-4 hidden w-6 flex-col items-center justify-center md:flex">
      <button type="button" className={chevron} aria-label="Previous turn" disabled={!prev} onClick={() => prev && onJump(prev.index)}>
        <ChevronUp className="size-5" />
      </button>
      <div className="flex min-h-0 w-full shrink flex-col items-end py-1">
        {ticks.map((t, i) => (
          <Tooltip key={t.index}>
            <TooltipTrigger asChild>
              <button
                type="button"
                className="flex h-2.5 min-h-0 w-full shrink items-center justify-end"
                aria-label={`Turn ${i + 1}`}
                onClick={() => onJump(t.index)}
              >
                <span
                  className={cn(
                    'h-px rounded-full transition-all',
                    i === cur ? 'w-4 bg-foreground' : 'w-2.5 bg-fg-tertiary/50 group-hover:w-3 hover:bg-foreground',
                  )}
                />
              </button>
            </TooltipTrigger>
            <TooltipContent side="left" sideOffset={4} className="max-w-xs text-left text-wrap">
              <div className="line-clamp-1 font-medium">{t.ask}</div>
              {t.reply && <div className="line-clamp-3 opacity-80">{t.reply}</div>}
            </TooltipContent>
          </Tooltip>
        ))}
      </div>
      <button type="button" className={chevron} aria-label="Next turn" disabled={!next} onClick={() => next && onJump(next.index)}>
        <ChevronDown className="size-5" />
      </button>
    </div>
  )
}

/** The session's transcript: virtualized, pinned to the bottom until the user scrolls up, paged backwards from the top.
 * `compact` (59 §7.3, the panel under a note): no ruler, no centred column, tighter padding. `next`: the chat view's
 * "Next:" suggestions, the scrolling content's last item (they scroll away with the chat; a pick is sent by the composer).
 * `readOnly` (238 P4): drops turn/context-edit controls (used by `StreamDrawer`). `forkSeq`: renders a compact
 * `"Forked from s0 · seq N"` divider before the first row with `seq > forkSeq`. */
export function Transcript({
  session,
  compact = false,
  next: suggest = false,
  readOnly = false,
  forkSeq = null,
  onRowOffsets,
}: {
  session: string
  compact?: boolean
  next?: boolean
  readOnly?: boolean
  forkSeq?: number | null
  onRowOffsets?: (offsets: Map<string, number>) => void
}) {
  const api = useApi()
  const all = useEntries(session)
  const showNudges = useNudges((s) => s.show)
  // Display-only: hidden nudges remain in the session and its context.
  const entries = useMemo(() => (showNudges ? all : all.filter((e) => e.kind !== 'engine')), [all, showNudges])
  // 254 §7: the last session's tail is in the DOM (from the boot snapshot, or live).
  const hasEntries = entries.length > 0
  useEffect(() => {
    if (hasEntries) markStartup('last-session-visible', snapshotStale() ? 'stale' : 'live')
  }, [hasEntries])
  const approvals = useApprovals((s) => s.pending)
  const asks = useAsks((s) => s.pending)
  const secrets = useSecretRequests((s) => s.pending)
  const pending = useMemo<Prompt[]>(() => [...approvals, ...asks, ...secrets], [approvals, asks, secrets])
  const more = useSessionField(session, 'more')
  const firstSeq = useSessionField(session, 'firstSeq')
  const running = useSessionField(session, 'running')
  const activity = shownActivity(useSessionField(session, 'activity'), useSessionField(session, 'harvesting'))
  const visionStatus = useSessionField(session, 'visionStatus')
  const statusText = useSessionField(session, 'statusText')
  const children = useSessionField(session, 'children')
  const suggestions = useNextSteps(session, !suggest)
  // 45 §7.2: voice notes on their way into this chat (upload → transcribe) — read here so their arrival re-pins the view.
  const notesBy = usePendingNotes((s) => s.by)
  const notes = useMemo(() => notesFor(notesBy, session), [notesBy, session])
  // This engine's store, read after the await: a page landing after a switch must not touch another engine's slice.
  const { sessions: store } = useScope()
  const ref = useRef<HTMLDivElement>(null)
  const stuck = useRef(true)
  const height = useRef(0)
  const paging = useRef(false)
  const [unstuck, setUnstuck] = useState(false)
  /** Row at the viewport's midpoint: the ruler's active turn while scrolled up. */
  const [at, setAt] = useState(0)
  const [tick, bump] = useReducer((x: number) => x + 1, 0)

  // 135 §2: the content column's width bucket; heights are remembered and recalled per session at this bucket.
  const column = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const wide = useTranscriptWidth((s) => s.by[session] === true)
  const [width, setWidth] = useState(0)
  const widthRef = useRef(0)
  /** Row keys resized since the last remember pass (every size change passes through the predicate). */
  const fresh = useRef(new Set<string>())

  // 135 §3: the slack is the virtualizer's `paddingStart`; a ref so the hook's and the predicate's `setOptions` agree.
  const slack = useRef(0)
  const anchor = useRef<(Anchor & { entry: string }) | null>(null)
  /** The instance of the previous render, for the prepend arithmetic that runs before the hook. */
  const vRef = useRef<Scroller | null>(null)
  const anchorEl = useRef<Element | null>(null)
  const restTimer = useRef(0)
  /** A width bucket changed since the last settled re-measure: the next rest re-reads the mounted rows once more. */
  const settle = useRef(false)
  const touching = useRef(false)
  const touchEnd = useRef(0)
  const touchY = useRef<number | null>(null)
  /** Absolute `scrollTop` owed to the next commit (positive rest write or prepend overflow). */
  const pendingTop = useRef<number | null>(null)
  /** Coalesces multiple ResizeObserver microtask `flushSync(bump)` calls in one turn. */
  const flushScheduled = useRef(false)
  /** Guards `onScroll` against programmatic `scrollTop` writes so they never flip `stuck` or re-arm `rest`. */
  const programmatic = useRef<{ target: number; seq: number } | null>(null)
  const progSeq = useRef(0)
  const lastScrollTop = useRef(0)
  const lastMaxTop = useRef(0)
  const stats = useRef({ absorbed: 0, wrote: 0, renders: 0 })

  const setPinned = useCallback((next: boolean) => {
    stuck.current = next
    if (next) {
      anchor.current = null
      anchorEl.current = null
    }
    setUnstuck(!next)
  }, [])

  const writeScrollTop = useCallback((el: HTMLDivElement, top: number) => {
    const maxTop = Math.max(0, el.scrollHeight - el.clientHeight)
    const clamped = Math.max(0, Math.min(top, maxTop))
    if (Math.abs(el.scrollTop - clamped) < 0.5) {
      lastScrollTop.current = el.scrollTop
      lastMaxTop.current = maxTop
      return
    }
    const seq = ++progSeq.current
    programmatic.current = { target: clamped, seq }
    el.scrollTop = clamped
    lastScrollTop.current = el.scrollTop
    lastMaxTop.current = maxTop
    requestAnimationFrame(() => {
      if (programmatic.current?.seq === seq) programmatic.current = null
    })
  }, [])

  const pinToBottom = useCallback(() => {
    setPinned(true)
    const el = ref.current
    if (!el) return
    writeScrollTop(el, el.scrollHeight)
    height.current = el.scrollHeight
  }, [setPinned, writeScrollTop])

  const collapse = useToolRuns((s) => s.collapse)
  const pinnedThinking = useToolRuns((s) => s.pinned)
  const formsById = useElementForms((s) => s.pending)
  const forms = useMemo(() => Object.values(formsById), [formsById])
  const { batches, now: batchNow, sealBatch, settings: secretUx } = useSecretApprovalBatches(session, children)
  const { groups, now: groupNow, settings: approvalUx } = useApprovalGroups(session, children)
  const rows = useMemo(
    () => buildRows(entries, pending, session, children, collapse, pinnedThinking, forms, batches, groups),
    [entries, pending, session, children, collapse, pinnedThinking, forms, batches, groups],
  )
  const rowsRef = useRef(rows)
  rowsRef.current = rows
  const entrance = useRef<LiveRowTracker | null>(null)
  if (!entrance.current) entrance.current = new LiveRowTracker()
  entrance.current.sync(session, rows, !!running)
  const keysRef = useRef<string[]>([])
  const keysVersionRef = useRef(0)
  if (rows.length !== keysRef.current.length || rows.some((r, i) => r.key !== keysRef.current[i])) {
    keysRef.current = rows.map((r) => r.key)
    keysVersionRef.current++
  }
  const keysVersion = keysVersionRef.current
  // R1.2: the library's measurement memo keys on `getItemKey`'s identity — keep it stable across streaming deltas
  // that leave the key list unchanged, while bumping on width-bucket or key-list changes (including same-length swaps)
  // so virtual-core never keeps stale measurements across swapped keys.
  const getItemKey = useCallback((i: number) => rowsRef.current[i]?.key ?? i, [width, keysVersion])
  // Measure live DOM height on ref mount/remount instead of virtual-core's default `!entry` cache hit;
  // when hidden or unlaid-out (`<= 0`), fall back to the cached or estimated size instead of collapsing to 0.
  const measureElement = useCallback(
    (el: Element, entry: ResizeObserverEntry | undefined, inst: Scroller): number => {
      const measured = Math.round(entry?.borderBoxSize?.[0]?.blockSize ?? (el as HTMLElement).offsetHeight)
      if (measured > 0) return measured
      const idx = inst.indexFromElement(el)
      const key = inst.options.getItemKey(idx)
      return inst.itemSizeCache.get(key) ?? inst.options.estimateSize(idx)
    },
    [],
  )
  const known = useMemo(() => (width ? heights(session, width).h : null), [session, width])
  const defaultWidth = !compact && wide ? WIDE_DEFAULT_WIDTH : DEFAULT_WIDTH
  const estimateSize = useCallback(
    (i: number): number => {
      const row = rowsRef.current[i]
      if (!row) return 96
      const w = widthRef.current || width
      const h = w && w !== width ? heights(session, w).h : known
      return h?.get(row.key) ?? estimateRow(row, (w || defaultWidth) - 32)
    },
    [session, width, known, defaultWidth],
  )
  const getScrollElement = useCallback(() => ref.current, [])
  if (import.meta.env.DEV) stats.current.renders++

  // Rows may move or be re-keyed (a prepend, a gap row, a loose prompt, a run refolded with the page before it):
  // the anchor follows the entry it was on.
  const a = anchor.current
  if (a && !rowHas(rows[a.index], a.entry)) {
    const i = rows.findIndex((r) => rowHas(r, a.entry))
    if (i >= 0) a.index = i
    else anchor.current = null
  }
  // Prepend (§3.3): the new leading rows land in the slack, so the rows the reader sees keep their starts and the
  // same `setOptions` below carries the new count and the reduced `paddingStart`. Tracked by the first entry (row keys
  // change when the page's last tool calls fold into the first row's run); a refolded first row counts as grown by
  // its new estimate over its old measured size.
  const firstEntry = useRef<{ id: string; key: string } | null>(null)
  const head = rows[0] ? { id: rowEntry(rows[0]), key: rows[0].key } : null
  const prev = firstEntry.current
  if (prev && head && head.id !== prev.id) {
    const k = rows.findIndex((r) => rowHas(r, prev.id))
    if (k > 0) {
      let estimated = 0
      for (let i = 0; i < k; i++) estimated += estimateSize(i)
      if (rows[k]!.key !== prev.key) estimated += estimateSize(k) - (vRef.current?.itemSizeCache.get(prev.key) ?? estimateSize(k))
      const prevSlack = slack.current
      slack.current = step({ slack: prevSlack, target: 0, anchor: null }, { kind: 'prepend', estimated })[0].slack
      const remainder = computePrependOverflow(estimated, prevSlack)
      if (remainder > 0 && !stuck.current) {
        const el = ref.current
        const prevScrollTop = el ? el.scrollTop : (vRef.current?.scrollOffset ?? 0)
        const targetTop = prevScrollTop + remainder
        if (vRef.current) vRef.current.scrollOffset = targetTop
        pendingTop.current = targetTop
      }
    }
  }
  firstEntry.current = head

  /** §3.3: every size change comes here before the library decides whether to write `scrollTop`. */
  const predicate = (item: VirtualItem, delta: number, inst: Scroller): boolean => {
    fresh.current.add(String(item.key))
    // While pinned at bottom, bottom-following owns `scrollTop`; never let a stale top anchor mutate slack or scrollTop.
    if (stuck.current) return false
    const a = anchor.current
    let moved = 0
    const rowEl = inst.elementsCache.get(item.key)
    const animating =
      (entrance.current?.isEntering(String(item.key)) ?? false) ||
      Boolean(rowEl?.querySelector('.paper-enter'))
    if (!animating && a && item.index === a.index && anchorEl.current?.isConnected && rowEl?.isConnected) {
      moved = anchorEl.current.getBoundingClientRect().top - rowEl.getBoundingClientRect().top - a.offset
    }
    const [s, e] = step({ slack: slack.current, target: 0, anchor: a }, { kind: 'grow', index: item.index, delta, moved })
    if (a && s.anchor && s.anchor.offset !== a.offset) a.offset = s.anchor.offset
    if (e.slack !== slack.current) {
      if (import.meta.env.DEV) stats.current.absorbed += Math.abs(slack.current - e.slack)
      slack.current = e.slack
      setSlack(inst, e.slack)
      // Commit before paint: coalesce multiple ResizeObserver hits into a single synchronous flush per microtask.
      if (!flushScheduled.current) {
        flushScheduled.current = true
        queueMicrotask(() => {
          flushScheduled.current = false
          flushSync(bump)
        })
      }
    }
    return e.library
  }

  /** R2.1: the mounted window in viewports around the visible range, biased toward the scroll direction (`lookahead.ts`).
   * Stable (the library memoises on its identity); reads the instance through the ref. Re-run on every visible-range
   * change, so the rest window applies from the next range change after a stop (a mount, a jump, a resize). */
  const rangeExtractor = useCallback((r: Range): number[] => {
    const inst = vRef.current
    if (!inst) return defaultRangeExtractor(r)
    const [from, to] = reach(inst.scrollOffset ?? 0, inst.scrollRect?.height ?? 0, inst.scrollDirection, inst.getTotalSize())
    const lo = Math.min(r.startIndex, inst.getVirtualItemForOffset(from)?.index ?? r.startIndex)
    const hi = Math.max(r.endIndex, inst.getVirtualItemForOffset(to)?.index ?? r.endIndex)
    const out: number[] = []
    for (let i = lo; i <= hi; i++) out.push(i)
    return out
  }, [])

  const v = useVirtualizer({
    count: rows.length,
    getScrollElement,
    estimateSize,
    measureElement,
    overscan: 0,
    rangeExtractor,
    getItemKey,
    paddingStart: slack.current,
  })
  vRef.current = v
  // An instance field, not an option (3.17.11): reassigned every render so it closes over the current rows and anchor.
  v.shouldAdjustScrollPositionOnItemSizeChange = predicate
  const totalSize = v.getTotalSize()

  /** Re-read every connected row's live height through the library (a no-op for rows whose size is unchanged). */
  const remeasureMounted = () => {
    for (const el of [...v.elementsCache.values()]) if (el.isConnected) v.measureElement(el)
  }

  // The in-flow footer (notes, "Next:", activity) follows the column, whose height is the cached `totalSize`. A mounted
  // last row that outgrew its cached height (reflow without an observer entry) must never spill over the footer:
  // lift the column to the row's real bottom edge until the cache catches up. Imperative (React never owns `min-height`).
  useLayoutEffect(() => {
    const col = column.current
    if (!col) return
    const last = rows.length - 1
    const el = last >= 0 ? v.elementsCache.get(v.options.getItemKey(last)) : undefined
    const start = v.measurementsCache[last]?.start
    const bottom = el?.isConnected && start !== undefined ? start + (el as HTMLElement).offsetHeight : 0
    col.style.minHeight = bottom > totalSize ? `${bottom}px` : ''
  })

  // Re-pin to bottom when the user sends a message from any composer for this session (explicit signal, plus
  // fallback detection for a newly appended user message or voice note). Runs before `followContent` so the
  // same commit immediately pins and follows.
  const followNonce = useTranscriptFollow((s) => s.by[session] ?? 0)
  const tailEntry = entries[entries.length - 1]
  const prevSendRef = useRef<{ session: string; followNonce: number; id: string | null; count: number; notes: number }>({
    session,
    followNonce,
    id: tailEntry?.id ?? null,
    count: entries.length,
    notes: notes.length,
  })
  useLayoutEffect(() => {
    const prev = prevSendRef.current
    const tailId = tailEntry?.id ?? null
    const sameSession = prev.session === session
    const requested = sameSession && followNonce !== prev.followNonce
    const sentUser = sameSession && tailEntry?.kind === 'user' && tailId !== prev.id && entries.length > prev.count && prev.count > 0
    const sentNote = sameSession && notes.length > prev.notes
    prevSendRef.current = { session, followNonce, id: tailId, count: entries.length, notes: notes.length }
    if (requested || sentUser || sentNote) pinToBottom()
  }, [session, followNonce, tailEntry?.id, tailEntry?.kind, entries.length, notes.length, pinToBottom])

  // Pinned: whenever the content grows (deltas, measurements) the view lands at the bottom.
  // Scroll-only renders leave it alone so a small upward scroll is not undone.
  // The "Next:" suggestions are content too (the last item, read by this component so their arrival re-renders it).
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const prevTop = el.scrollTop
    height.current = followContent(el, stuck.current, height.current)
    if (el.scrollTop !== prevTop) {
      const seq = ++progSeq.current
      const maxTop = Math.max(0, el.scrollHeight - el.clientHeight)
      const clampedTop = Math.min(el.scrollTop, maxTop)
      programmatic.current = { target: clampedTop, seq }
      lastScrollTop.current = clampedTop
      lastMaxTop.current = maxTop
      requestAnimationFrame(() => {
        if (programmatic.current?.seq === seq) programmatic.current = null
      })
    }
  }, [totalSize, rows, suggestions, notes, running, activity, statusText, visionStatus])
  // Observe the inner content wrapper (column + PendingNoteBubble + NextSteps + ActivityIndicator) so async child
  // growth keeps the viewport pinned to bottom when `stuck.current === true`.
  useLayoutEffect(() => {
    const el = ref.current
    const content = contentRef.current
    if (!el || !content) return
    const ro = new ResizeObserver(() => {
      if (stuck.current) {
        writeScrollTop(el, el.scrollHeight)
        height.current = el.scrollHeight
      }
    })
    ro.observe(content)
    return () => ro.disconnect()
  }, [writeScrollTop])
  // The viewport itself changed height with the content unchanged — the dash row or the composer below took or gave
  // back room — so the effect above never runs: re-pin when the view was at the bottom, before paint.
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    let last = el.clientHeight
    const ro = new ResizeObserver(() => {
      const prevTop = el.scrollTop
      last = followViewport(el, stuck.current, last)
      if (el.scrollTop !== prevTop) {
        const seq = ++progSeq.current
        const maxTop = Math.max(0, el.scrollHeight - el.clientHeight)
        const clampedTop = Math.min(el.scrollTop, maxTop)
        programmatic.current = { target: clampedTop, seq }
        lastScrollTop.current = clampedTop
        lastMaxTop.current = maxTop
        requestAnimationFrame(() => {
          if (programmatic.current?.seq === seq) programmatic.current = null
        })
      }
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  // Apply pending absolute `scrollTop` (positive rest write or prepend overflow) in the same commit as moved positions.
  useLayoutEffect(() => {
    const el = ref.current
    const top = pendingTop.current
    if (!el || top === null) return
    pendingTop.current = null
    if (!stuck.current) writeScrollTop(el, top)
  }, [tick, head?.id, writeScrollTop])

  /** §3.3 anchor: the row under the viewport's top edge, once per frame, from virtual coordinates (no layout). R1.4: the
   * element walk (`getBoundingClientRect`) only on a slow frame — the scroller moved < `clientHeight / 4` since the
   * last tracked one — and at rest (`settled`), and skipped completely while pinned (`stuck.current`); mid-fling or
   * while pinned the anchor element is `null` and its row's growth counts as `moved: 0`. */
  const tracking = useRef(0)
  const tracked = useRef(0)
  const track = (settled = false) => {
    tracking.current = 0
    const el = ref.current
    if (!el) return
    const top = el.scrollTop
    const slow = settled || Math.abs(top - tracked.current) < el.clientHeight / 4
    tracked.current = top
    const item = v.getVirtualItemForOffset(top)
    const row = item && rowsRef.current[item.index]
    if (!item || !row) {
      anchor.current = null
      anchorEl.current = null
      return
    }
    const rowEl = !stuck.current && slow ? v.elementsCache.get(item.key) : undefined
    const edge = rowEl ? el.getBoundingClientRect().top : 0
    const node = rowEl ? anchorElement(rowEl, edge) : null
    anchorEl.current = node
    anchor.current = {
      index: item.index,
      entry: rowEntry(row),
      offset: node && rowEl ? node.getBoundingClientRect().top - rowEl.getBoundingClientRect().top : 0,
    }
  }

  /** §3.3 rest: remember what was measured, then rebase the slack toward its target with one compensated write.
   * R1.3: no synchronous `persist` — `remember` arms the ≥ 1 s debounce; unmount persists once. */
  const rest = () => {
    const el = ref.current
    if (!el) return
    if (v.isScrolling || touching.current || Date.now() - touchEnd.current < 100) return armRest()
    if (settle.current) {
      settle.current = false
      remeasureMounted()
    }
    track(true)
    if (width) for (const key of fresh.current) {
      const h = v.itemSizeCache.get(key)
      if (h !== undefined) remember(session, width, key, h)
    }
    fresh.current.clear()
    // Never rebase slack while pinned at bottom (avoids 200 ms post-load unmount jump).
    if (stuck.current) return
    const content = v.getTotalSize() - slack.current
    // §3.1: a page's worth of average rows, at least two viewports, only while there is more to load and it scrolls.
    const target = more && rows.length && content > el.clientHeight ? Math.min(SLACK_MAX, Math.max(2 * el.clientHeight, (PAGE * content) / rows.length)) : 0
    const [s, e] = step({ slack: slack.current, target, anchor: anchor.current }, { kind: 'rest', scrollTop: el.scrollTop })
    if (import.meta.env.DEV) {
      stats.current.wrote += Math.abs(e.write)
      const { absorbed, wrote, renders } = stats.current
      console.debug(`steady-scroll: absorbed ${Math.round(absorbed)} px / wrote ${Math.round(wrote)} · estimates ${counters.estimates} · renders ${renders}`)
    }
    if (e.write === 0 && s.slack === slack.current) return
    const targetTop = Math.max(0, el.scrollTop + e.write)
    if (e.write < 0) {
      // Negative write: move scrollTop and virtualizer offset UP before shrinking slack so column shrink never double-clamps scrollTop.
      writeScrollTop(el, targetTop)
      v.scrollOffset = targetTop
      slack.current = s.slack
      setSlack(v, s.slack)
      flushSync(bump)
    } else if (e.write > 0) {
      // Positive write: sync virtualizer offset before flushSync so visible rows never unmount, then write scrollTop in useLayoutEffect.
      slack.current = s.slack
      setSlack(v, s.slack)
      v.scrollOffset = targetTop
      pendingTop.current = targetTop
      flushSync(bump)
    } else {
      slack.current = s.slack
      setSlack(v, s.slack)
      flushSync(bump)
    }
  }
  const latest = useRef(rest)
  latest.current = rest
  const armRest = () => {
    clearTimeout(restTimer.current)
    restTimer.current = window.setTimeout(() => latest.current(), REST)
  }

  // Column width (bucketed) and viewport size: a new bucket forgets unmounted rows from the old bucket while
  // reseeding already-mounted rows from their live reflowed heights; ignore 0-width hidden tabs; re-arm rest.
  useLayoutEffect(() => {
    const col = column.current
    if (!col) return
    const measure = () => {
      const b = bucket(col.clientWidth)
      if (!b) return
      if (b !== widthRef.current) {
        widthRef.current = b
        fresh.current.clear()
        reseedMountedHeights(v, rowsRef.current, fresh.current)
        setWidth(b)
        settle.current = true
      }
      armRest()
    }
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(col)
    return () => ro.disconnect()
  }, [])
  // A new bucket reseeds from rows that are still reflowing (panel animation, markdown, code): measure again once
  // the commit at the new width has painted its layout. `rest` measures a last time when the width stops changing.
  useLayoutEffect(() => {
    if (!width) return
    const frame = requestAnimationFrame(remeasureMounted)
    return () => cancelAnimationFrame(frame)
  }, [width])
  // User scroll intent + touch state: any upward user gesture immediately unsticks (even within 80 px),
  // clears programmatic-scroll suppression, and re-arms rest on touchend.
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const onWheel = (ev: WheelEvent) => {
      programmatic.current = null
      if (ev.deltaY < 0 && stuck.current) setPinned(false)
    }
    const onTouchStart = (ev: TouchEvent) => {
      touching.current = true
      programmatic.current = null
      touchY.current = ev.touches[0]?.clientY ?? null
    }
    const onTouchMove = (ev: TouchEvent) => {
      programmatic.current = null
      const y = ev.touches[0]?.clientY
      if (y !== undefined && touchY.current !== null) {
        if (y > touchY.current + 2 && stuck.current) setPinned(false)
        touchY.current = y
      }
    }
    const onTouchEnd = () => {
      touching.current = false
      touchY.current = null
      touchEnd.current = Date.now()
      armRest()
    }
    const onPointerDown = () => {
      programmatic.current = null
    }
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'ArrowUp' || ev.key === 'PageUp' || ev.key === 'Home' || (ev.key === ' ' && ev.shiftKey)) {
        programmatic.current = null
        if (stuck.current) setPinned(false)
      } else if (ev.key === 'ArrowDown' || ev.key === 'PageDown' || ev.key === 'End' || ev.key === ' ') {
        programmatic.current = null
      }
    }
    el.addEventListener('wheel', onWheel, { passive: true })
    el.addEventListener('touchstart', onTouchStart, { passive: true })
    el.addEventListener('touchmove', onTouchMove, { passive: true })
    el.addEventListener('touchend', onTouchEnd, { passive: true })
    el.addEventListener('touchcancel', onTouchEnd, { passive: true })
    el.addEventListener('pointerdown', onPointerDown, { passive: true })
    el.addEventListener('keydown', onKeyDown, { passive: true })
    return () => {
      el.removeEventListener('wheel', onWheel)
      el.removeEventListener('touchstart', onTouchStart)
      el.removeEventListener('touchmove', onTouchMove)
      el.removeEventListener('touchend', onTouchEnd)
      el.removeEventListener('touchcancel', onTouchEnd)
      el.removeEventListener('pointerdown', onPointerDown)
      el.removeEventListener('keydown', onKeyDown)
    }
  }, [setPinned])
  // `more` flipping and a prepend landing both change the target; persist on unmount.
  useEffect(armRest, [more, head?.id])
  useEffect(() => store.getState().pin(session), [session, store])
  useEffect(
    () => () => {
      clearTimeout(restTimer.current)
      persist(session)
    },
    [session],
  )

  // Guarded by the slice's freshness at request time (48 §5): a page read before a context edit
  // (or before a snapshot replaced the transcript) is dropped rather than reintroducing removed rows.
  const page = async () => {
    if (paging.current || !more || firstSeq === null || firstSeq === undefined) return
    const s = store.getState().sessions[session]
    if (!s) return
    paging.current = true
    try {
      const older = await api.load_session(session, firstSeq, PAGE)
      store.getState().loadHistory(session, older, 'prepend', freshness(s))
    } finally {
      paging.current = false
    }
  }

  // A first page shorter than the viewport never scrolls: fetch until it does or history ends.
  useEffect(() => {
    const el = ref.current
    if (el && more && el.scrollHeight - slack.current <= el.clientHeight) void page()
  }, [more, firstSeq, rows.length, totalSize, session])

  const onScroll = () => {
    const el = ref.current
    if (!el) return
    const top = el.scrollTop
    const maxTop = Math.max(0, el.scrollHeight - el.clientHeight)
    const gap = maxTop - top
    if (programmatic.current !== null && (Math.abs(top - programmatic.current.target) <= 2 || (stuck.current && gap <= REPIN_GAP))) {
      programmatic.current = null
      lastScrollTop.current = top
      lastMaxTop.current = maxTop
      setAt(v.getVirtualItemForOffset(top + el.clientHeight / 2)?.index ?? 0)
      return
    }
    const prevTop = lastScrollTop.current
    const prevMaxTop = lastMaxTop.current
    lastScrollTop.current = top
    lastMaxTop.current = maxTop
    const nextStuck = nextStuckOnScroll(stuck.current, prevTop, top, gap, REPIN_GAP, prevMaxTop, maxTop)
    if (nextStuck !== stuck.current) setPinned(nextStuck)
    setAt(v.getVirtualItemForOffset(top + el.clientHeight / 2)?.index ?? 0)
    if (!tracking.current) tracking.current = requestAnimationFrame(() => track())
    armRest()
    if (top < slack.current + TOP) void page()
  }

  const ticks = useMemo(() => ticksOf(rows), [rows])
  const pinned = !unstuck
  const jump = (index: number) => {
    stuck.current = false
    setUnstuck(true)
    v.scrollToIndex(index, { align: 'start' })
  }
  // "jump to message" (SendCard → `useTranscriptJump`): this transcript's virtualiser brings the row into range, then
  // the card is centred and flashed once mounted. Nothing depends on the send card staying mounted; leaving the
  // session drops a request still pending for it.
  // The nonce alone: `takeJump` clearing the request must not re-run this effect (its cleanup would cancel the fine-tune).
  const jumpNonce = useTranscriptJump((s) => s.nonce)
  useEffect(() => {
    const target = takeJump(session, rows)
    if (!target) return
    stuck.current = false
    setUnstuck(true)
    v.scrollToIndex(target.index, { align: 'center' })
    const e = target.entry
    const id = e.kind === 'peer' && e.origin ? `peer-msg-${e.origin.id}` : null
    return settleOn(ref.current, () => (id ? document.getElementById(id) : null) ?? ref.current?.querySelector(`[data-index="${target.index}"]`) ?? null)
  }, [jumpNonce]) // eslint-disable-line react-hooks/exhaustive-deps -- one run per request; `rows`/`v` as of it
  useEffect(
    () => () => {
      const j = useTranscriptJump.getState()
      if (j.session === session) j.clear()
    },
    [session],
  )

  const items = v.getVirtualItems()
  // R2.2: the rows the library reports visible (± 1) render now; the rest of the window one priority lower through
  // `useDeferredValue`, so a heavy mount two viewports ahead never blocks a scroll frame. The deferred value is the
  // list of keys (identity kept while the content is unchanged); each is looked up by key at render time, so a
  // deferred row never carries a stale index or position. A key that reached the visible set renders urgently instead.
  const lo = (v.range?.startIndex ?? 0) - 1
  const hi = (v.range?.endIndex ?? -1) + 1
  const aheadRef = useRef<string[]>([])
  const next = items.filter((it) => it.index < lo || it.index > hi).map((it) => String(it.key))
  const ahead = next.length === aheadRef.current.length && next.every((k, i) => k === aheadRef.current[i]) ? aheadRef.current : (aheadRef.current = next)
  const deferred = useDeferredValue(ahead)
  const indexOf = useMemo(() => new Map(rows.map((r, i) => [r.key, i])), [rows])
  const forkRowIndex = useMemo(() => {
    if (forkSeq == null) return -1
    for (let i = 0; i < rows.length; i++) {
      const r = rows[i]!
      const e = 'entry' in r ? r.entry : 'run' in r ? r.run[0] : undefined
      if (!e) continue
      const seq = entrySeq(e)
      if (seq !== undefined && seq > forkSeq) return i
    }
    return -1
  }, [rows, forkSeq])

  // Report visible entry Y offsets relative to the transcript viewport when `StreamRail` requests alignment.
  const offsetsCallbackRef = useRef(onRowOffsets)
  offsetsCallbackRef.current = onRowOffsets
  useLayoutEffect(() => {
    const cb = offsetsCallbackRef.current
    if (!cb) return
    const scrollTop = ref.current?.scrollTop ?? 0
    const nextOffsets = new Map<string, number>()
    for (const item of items) {
      const row = rows[item.index]
      if (!row) continue
      const y = Math.round(item.start - scrollTop + item.size / 2)
      if ('entry' in row) {
        nextOffsets.set(row.entry.id, y)
      } else if ('run' in row) {
        for (const e of row.run) nextOffsets.set(e.id, y)
      }
    }
    cb(nextOffsets)
  }, [items, rows, totalSize, at])

  const liveTurnStart = useMemo(() => {
    for (let i = rows.length - 1; i >= 0; i--) {
      const r = rows[i]!
      if ('entry' in r && r.entry.kind === 'user' && r.entry.turn !== undefined) return i
    }
    return 0
  }, [rows])

  const cell = (item: VirtualItem, row: Row) => {
    const entering = motionAllowed() && (entrance.current?.isEntering(row.key) ?? false)
    const rowLive = running && item.index >= liveTurnStart
    const inner = 'entry' in row ? (
      <Message entry={row.entry} prompts={row.prompts} session={session} readOnly={readOnly} />
    ) : 'run' in row ? (
      <ToolRunCard run={row.run} prompts={row.prompts} session={session} live={rowLive} />
    ) : 'activity' in row ? (
      <ActivityGroupCard items={row.activity} prompts={row.prompts} session={session} live={rowLive} />
    ) : 'gap' in row ? (
      <div className="flex items-center gap-3 py-2 text-xs text-fg-tertiary">
        <span className="h-px flex-1 bg-border-subtle" />
        <span className="tabular-nums">{row.gap}</span>
        <span className="h-px flex-1 bg-border-subtle" />
      </div>
    ) : 'form' in row ? (
      <FormPromptCard form={row.form} from={row.from} />
    ) : 'batch' in row ? (
      <BatchApprovalCard
        batch={row.batch}
        now={batchNow}
        agents={children}
        allowSessionRemember={secretUx.allow_session_remember}
        onSeal={sealBatch}
      />
    ) : 'group' in row ? (
      <ApprovalGroupCard
        group={row.group}
        now={groupNow}
        agents={children}
        collapseAfter={approvalUx.collapse_after}
      />
    ) : (
      <PromptCard prompt={row.prompt} from={row.from} />
    )
    const content =
      forkSeq != null && item.index === forkRowIndex ? (
        <>
          <div
            data-fork-divider=""
            className="my-2 flex items-center gap-2 font-mono text-[10.5px] text-fg-tertiary"
          >
            <span className="h-px flex-1 bg-border-default" />
            <span>Forked from s0 · seq {forkSeq}</span>
            <span className="h-px flex-1 bg-border-default" />
          </div>
          {inner}
        </>
      ) : (
        inner
      )
    return (
      <div key={item.key} data-index={item.index} ref={v.measureElement} className="absolute top-0 left-0 w-full" style={{ transform: `translateY(${item.start}px)` }}>
        {entering ? (
          <div className="paper-enter" onAnimationEnd={(e) => { if (e.target === e.currentTarget) entrance.current?.finish(row.key) }}>
            {content}
          </div>
        ) : content}
      </div>
    )
  }
  const measured = useMemo(() => (width ? { session, width } : null), [session, width])
  const widthCap = wide ? 'md:max-w-[1229px]' : 'md:max-w-[768px]'
  return (
    // `min-w-0`: this is a flex item of the pane's row (LiveSession), whose automatic minimum is its content's min-content
    // width. A wide table or code block (`w-max`) would size the whole column past a phone viewport, and every paragraph
    // would wrap at that width; with 0 the column is the pane's width and the table scrolls inside its own wrapper.
    <div data-composer-above="" className="relative min-h-0 min-w-0 flex-1">
      {/* Never a page-wide horizontal scroll: long words wrap (inherited; `pre` and `nowrap` cells keep scrolling inside their own boxes). */}
      <div ref={ref} onScroll={onScroll} className="h-full overflow-x-hidden overflow-y-auto wrap-anywhere [overflow-anchor:none]">
        <div ref={contentRef}>
          <div
            ref={column}
            className={cn('relative w-full', compact ? 'px-2' : 'mx-auto px-4', !compact && widthCap)}
            style={{ height: totalSize }}
          >
            <ReadOnlyContext value={readOnly}>
              <MeasuredContext value={measured}>
                <div className="relative h-full w-full">
                  {mergeVisibleAndDeferred(items, lo, hi, deferred, indexOf, v.measurementsCache).map((item) => {
                    const row = rows[item.index]
                    return row ? cell(item, row) : null
                  })}
                </div>
              </MeasuredContext>
            </ReadOnlyContext>
          </div>
          {!readOnly && notes.map(([key, n]) => (
            <PendingNoteBubble key={n.id} noteKey={key} note={n} className={cn('w-full', compact ? 'px-2' : 'mx-auto px-4', !compact && widthCap)} />
          ))}
          {!readOnly && suggestions && (
            <div data-next-slot="" className={cn('w-full pt-1 pb-3', compact ? 'px-2' : 'mx-auto px-4', !compact && widthCap)}>
              <NextSteps items={suggestions} onPick={(text) => useNextPick.getState().pick(session, text)} />
            </div>
          )}
          {(running || activity !== 'idle') && (
            <div className={cn('flex w-full items-center gap-2 py-3 text-sm text-fg-secondary', compact ? 'px-4' : 'mx-auto px-8', !compact && widthCap)}>
              <ActivityIndicator activity={activity} />
              {statusLine(activity, statusText, visionStatus) || WORD[activity]}
            </div>
          )}
        </div>
      </div>
      {!compact && <Ruler ticks={ticks} at={pinned ? Number.POSITIVE_INFINITY : at} onJump={jump} />}
      {unstuck && (
        <Button
          variant="outline"
          className="absolute bottom-3 left-1/2 size-9 -translate-x-1/2 rounded-full shadow-sm"
          aria-label="Scroll to bottom"
          onClick={pinToBottom}
        >
          <ArrowDown />
        </Button>
      )}
    </div>
  )
}
