// 218 §8.2–§8.7: the whiteboard canvas — React Flow viewport, cards, frames, links, the ink layer and pointer ink.
// The only importer of `@xyflow/react` and its CSS in the whiteboard (B4 lazy-loads this file).
import '@xyflow/react/dist/style.css'
import './canvas.css'
import {
  Background, BackgroundVariant, ConnectionMode, MarkerType, Panel, ReactFlow, ReactFlowProvider, SelectionMode,
  useReactFlow, useViewport, ViewportPortal,
  type Edge, type FinalConnectionState, type Node, type OnConnect, type OnEdgesChange, type OnNodesChange, type Viewport,
} from '@xyflow/react'
import { forwardRef, memo, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useStore as useZustand } from 'zustand'
import { MENU_EDIT_EVENT } from '@/lib/menuEditRouter'
import { useActiveLens } from '@/lib/lens'
import { useDark } from '@/lib/theme'
import { inkCss } from '../ink/colour'
import { freshStrokes } from '../ink/marks'
import { pointsPath } from '../ink/render'
import { unpack, type Pt } from '../ink/pack'
import { buildStrokes } from '../ink/stroke'
import { lookOf } from '../ink/life'
import type { CapturedStroke, View, WhiteboardCanvasHandle, WhiteboardCanvasProps } from './api'
import { dragEnd, edgesOf, nodesOf, type FlowEdge, type FlowNode } from './binding'
import { CardNode } from './CardNode'
import { pagePoint, pageViewport } from './cards/PageCard'
import type { PenMessage } from './penRelay'
import { composeImage } from './compose'
import { createCanvasLiveStore, Ctx, useCanvas, type CanvasCtx } from './context'
import { FrameNode } from './FrameNode'
import { contains, intersects, pad, scaleOf, shownCards, strokeWorldBox, union } from './geom'
import { FreeInk, indexCardMarks, indexInk, indexPinnedMarks } from './InkLayer'
import { ERASER_PX, HOVER_IDLE_MS, hoverLook } from './hover'
import { menuOpens, MultiTap, PALM_MS, palmActive, penPoints, pointerKind, routePointer, StrokeSamples, type PointerKind } from './input'
import { LinkEdge } from './LinkEdge'
import { assignLod, BUDGETED, CHEAP, culled, emptyLodState, reach, stepCullBatch } from './lod'
import { beside } from './beside'
import { WB_SCHEMA, type Board, type Box, type Card, type Id, type Port, type Stroke } from './model'
import { addCard, addFrame, addLink, addStrokes, eraseStrokes, holdGroup, moveItems, pinMark, raise, setSnap, setSnaps, archive, removeLink, removeFrame, dim } from './ops'
import { lassoSelect } from './lasso'
import { InkSelection, LassoPath, Offscreen, SelectionBar } from './Overlays'
import { CARD_HEADER, commitSend as writeSend, headerOf, planSend as plan, type Caption } from './send'
import { createUndo } from './undo'
import { sourceOf } from './useBoard'
import { availableGraphRect, type RectLike, viewportToCenterBox } from '../outline-layout'

// Built on first use, not at module init: the node/edge components are imported consts (release chunk order).
const buildNodeTypes = () => ({ card: CardNode, frame: FrameNode })
let nodeTypesCache: ReturnType<typeof buildNodeTypes> | undefined
const nodeTypesFn = () => (nodeTypesCache ??= buildNodeTypes())
// Built on first use, not at module init: the node/edge components are imported consts (release chunk order).
const buildEdgeTypes = () => ({ link: LinkEdge })
let edgeTypesCache: ReturnType<typeof buildEdgeTypes> | undefined
const edgeTypesFn = () => (edgeTypesCache ??= buildEdgeTypes())
const LINK_MARKER = { type: MarkerType.ArrowClosed, width: 16, height: 16, color: 'var(--wb-link)' }
const FIT_VIEW_OPTIONS = { padding: 0.1, maxZoom: 1 }
const PRO_OPTIONS = { hideAttribution: true }
const PAN_ON_DRAG_MIDDLE = [1]
const BG_DOTS_COLOR = 'color-mix(in oklab, var(--fg-tertiary) 42%, transparent)'
const BG_GRID_COLOR = 'color-mix(in oklab, var(--fg-tertiary) 18%, transparent)'
const SNAP_SETTLE_MS = 500
const SNAP_MAX = 1024
const LOD_TICK_MS = 5000
const STICKY = { w: 220, h: 150 }
const LONG_PRESS_MS = 550
/** The pointer id of a stroke relayed from an entered page (real pointer ids are ≥ 0). */
const PAGE_PEN = -1
/** Controls that a Pencil may tap without inking (toolbars, scrubbers, fields). */
const CONTROL = '.wb-tools, .wb-scrub, .wb-menu, button, input, textarea, select, a, [contenteditable="true"]'

const reducedMotion = () => typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
const scheduleIdle = (cb: () => void): (() => void) => {
  if (typeof requestIdleCallback === 'function') {
    const id = requestIdleCallback(() => cb(), { timeout: 2000 })
    return () => cancelIdleCallback(id)
  }
  const id = setTimeout(cb, 0)
  return () => clearTimeout(id)
}
const nextFrame = () => {
  const { promise, resolve } = Promise.withResolvers<void>()
  requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
  return promise
}
const portOf = (h: string | null | undefined): Port | undefined => {
  const p = h?.replace(/^[st]-/, '')
  return p === 'top' || p === 'right' || p === 'bottom' || p === 'left' ? p : undefined
}

/** The stroke in flight. `predicted`: the platform's guess ahead of the pen for the next frame, drawn, never committed. */
type Wet = { id: number; kind: PointerKind; erase: boolean; pts: Pt[]; predicted: Pt[]; t0: number; hasPressure: boolean; samples: StrokeSamples }
type Rubber = { id: number; x0: number; y0: number; x1: number; y1: number }

const NO_PLACEHOLDERS: readonly Card[] = []

function placeholdersOf(cards: Board['cards'], prev: readonly Card[]): readonly Card[] {
  const out: Card[] = []
  for (const c of Object.values(cards)) {
    if (c.placeholder !== undefined && c.state !== 'archived') out.push(c)
  }
  if (out.length === 0) return NO_PLACEHOLDERS
  if (out.length === prev.length && out.every((c, i) => c === prev[i])) return prev
  return out
}

/** Single pass over `cards` classifying whether LOD/culling or React Flow node layout changed. */
export function cardsDiff(prev: Board['cards'], next: Board['cards']): { lod: boolean; layout: boolean } {
  if (prev === next) return { lod: false, layout: false }
  const prevKeys = Object.keys(prev)
  const nextKeys = Object.keys(next)
  if (prevKeys.length !== nextKeys.length) return { lod: true, layout: true }
  let lod = false
  let layout = false
  for (const k of nextKeys) {
    const a = prev[k]
    const b = next[k]
    if (a === b) continue
    if (!a || !b) return { lod: true, layout: true }
    if (a.x !== b.x || a.y !== b.y || a.w !== b.w || a.h !== b.h || a.state !== b.state) {
      lod = true
      layout = true
      return { lod, layout }
    }
    if (a.z !== b.z || a.frame !== b.frame) layout = true
    if (a.kind !== b.kind || a.pin !== b.pin || a.fit !== b.fit || a.placeholder !== b.placeholder || a.snap !== b.snap) {
      lod = true
    }
    if (lod && layout) return { lod, layout }
  }
  return { lod, layout }
}

/** True when a board update only touched card content (versions/title/source/dim), not geometry,
 *  frames, links, ink, marks, or meta — safe to coalesce until an active pan/zoom gesture settles. */
export function isContentOnlyBoardChange(prev: Board, next: Board, diff: { lod: boolean; layout: boolean }): boolean {
  return (
    !diff.lod &&
    !diff.layout &&
    prev.frames === next.frames &&
    prev.links === next.links &&
    prev.ink === next.ink &&
    prev.marks === next.marks &&
    prev.meta === next.meta
  )
}

/** B4's anchored nodes (the reply bubble, 262 px wide): beside a card in screen space, on the first side that stays
 *  in the frame (minus `right`, the raised cluster) and covers no other card (`beside.ts`). */
function Anchored({ items, size, right }: { items: NonNullable<WhiteboardCanvasProps['anchored']>; size: { w: number; h: number }; right: number }) {
  const { live } = useCanvas()
  const board = useZustand(live, (s) => s.board)
  const valid = useMemo(
    () =>
      items.filter((a) => {
        const c = a.card ? board.cards[a.card] : undefined
        return !!c && c.state !== 'archived'
      }),
    [items, board.cards],
  )
  if (valid.length === 0) return null
  return <AnchoredInner items={valid} board={board} size={size} right={right} />
}

function AnchoredInner({ items, board, size, right }: { items: NonNullable<WhiteboardCanvasProps['anchored']>; board: Board; size: { w: number; h: number }; right: number }) {
  const { x, y, zoom } = useViewport()
  const activeCards = useMemo(() => Object.values(board.cards).filter((o) => o.state !== 'archived'), [board.cards])
  const screen = (c: { x: number; y: number; w: number; h: number }) => ({ x: c.x * zoom + x, y: c.y * zoom + y, w: c.w * zoom, h: c.h * zoom })
  return (
    <>
      {items.map((a) => {
        const c = a.card ? board.cards[a.card] : undefined
        if (!c || c.state === 'archived') return null
        const others = activeCards.filter((o) => o.id !== c.id).map(screen)
        const at = beside(screen(c), { w: 262, h: 120 }, others, { ...size, right })
        return (
          <div key={a.key} className="absolute z-10" style={{ left: at.x, top: at.y }}>
            {a.node}
          </div>
        )
      })}
    </>
  )
}

/** Hit test for the eraser: does world point (x, y) touch the stroke's centre line within `tol`? */
function touches(s: Stroke, board: Board, x: number, y: number, tol: number): boolean {
  const wb = strokeWorldBox(s, board.cards)
  if (!wb || !intersects(pad(wb, tol), [x, y, 0, 0])) return false
  let ox = 0
  let oy = 0
  let sx = 1
  let sy = 1
  if (s.card) {
    const c = board.cards[s.card]!
    ;[sx, sy] = scaleOf(s, c)
    ox = c.x
    oy = c.y
  }
  const pts = unpack(s.o, s.pts)
  const r = s.width / 2 + tol
  for (let i = 0; i < pts.length; i++) {
    const ax = ox + pts[i]![0] * sx
    const ay = oy + pts[i]![1] * sy
    const b = pts[i + 1]
    if (!b) return Math.hypot(x - ax, y - ay) <= r
    const bx = ox + b[0] * sx
    const by = oy + b[1] * sy
    const dx = bx - ax
    const dy = by - ay
    const len = dx * dx + dy * dy
    const t = len === 0 ? 0 : Math.max(0, Math.min(1, ((x - ax) * dx + (y - ay) * dy) / len))
    if (Math.hypot(x - (ax + t * dx), y - (ay + t * dy)) <= r) return true
  }
  return false
}

function Inner(props: WhiteboardCanvasProps & { handle: React.ForwardedRef<WhiteboardCanvasHandle> }) {
  const { provider, store, host, embedded, className, outlineWidth = 0, frameRef, anchored, onCanvasTap, onPenActivity, onViewChange, onCardOpen, handle } = props
  const doc = provider.doc
  const src = sourceOf(doc)
  const dark = useDark()
  const activeLens = useActiveLens()
  const rf = useReactFlow()
  const wrap = useRef<HTMLDivElement>(null)
  const wetCanvas = useRef<HTMLCanvasElement>(null)
  const undo = useMemo(() => createUndo(doc), [doc])
  useEffect(() => () => undo.destroy(), [undo])

  const mode = useZustand(store, (s) => s.mode)
  const selection = useZustand(store, (s) => s.selection)
  const entered = useZustand(store, (s) => s.entered)
  const clusterOpen = useZustand(store, (s) => s.clusterOpen)
  const present = useZustand(store, (s) => s.present)

  const live = useMemo(() => {
    const initial = src.get()
    return createCanvasLiveStore({
      board: initial,
      hasCards: Object.keys(initial.cards).length > 0,
      placeholders: placeholdersOf(initial.cards, NO_PLACEHOLDERS),
      lod: {},
      culled: {},
      anchored: {},
      spot: null,
      inkByCard: indexInk(initial.ink),
      marksByCard: indexCardMarks(initial.marks),
      pinnedByCard: indexPinnedMarks(initial.marks),
      viewReach: null,
    })
  }, [src])
  const schemaReadOnly = useZustand(live, (s) => s.board.meta.v > WB_SCHEMA)
  const bg = useZustand(live, (s) => s.board.meta.bg)
  const focusAt = useZustand(live, (s) => s.board.meta.focus?.at)
  const hasCards = useZustand(live, (s) => s.hasCards)
  const readOnly = !!props.readOnly || schemaReadOnly

  const pendingBoardSync = useRef(false)
  const syncBoardRef = useRef<() => void>(() => {})
  const boardRef = useRef<Board>(live.getState().board)
  if (!pendingBoardSync.current) boardRef.current = live.getState().board
  const viewRef = useRef<View>({ x: 0, y: 0, zoom: 1 })
  const captions = useRef(new Map<Id, Caption>()).current
  const frames = useRef(new Map<Id, HTMLIFrameElement>()).current
  useLayoutEffect(() => {
    const next: Record<Id, true> = {}
    if (anchored) {
      for (const a of anchored) if (a.card) next[a.card] = true
    }
    const prev = live.getState().anchored
    const nextKeys = Object.keys(next)
    if (nextKeys.length !== Object.keys(prev).length || nextKeys.some((k) => !prev[k])) {
      live.setState({ anchored: next })
    }
  }, [anchored, live])
  const lodState = useRef(emptyLodState())
  const [size, setSize] = useState({ w: 0, h: 0 })
  const [rubber, setRubber] = useState<Rubber | null>(null)
  const [menu, setMenu] = useState<{ x: number; y: number; world: { x: number; y: number }; from: Id; port?: Port } | null>(null)
  const menuOpen = useRef(false)
  menuOpen.current = menu !== null
  const linkFrom = useRef<Id | null>(null)
  /** Strokes taken by the lasso (ink has no React Flow node; the store's selection holds their marks). */
  const [inkSel, setInkSel] = useState<Id[]>([])
  const inkSelRef = useRef(inkSel)
  inkSelRef.current = inkSel
  const [lasso, setLasso] = useState<{ id: number; pts: [number, number][] } | null>(null)
  const lassoRef = useRef(lasso)
  const [markMenu, setMarkMenu] = useState<{ x: number; y: number; mark: Id } | null>(null)

  /** One eraser drag is one undo step (its writes stay separate, bounded transactions). */
  const releaseErase = useRef<(() => void) | null>(null)
  /** Delete = archive cards, remove links and frames (their cards stay), erase lassoed ink. One undo step. */
  const deleteSelection = useCallback(() => {
    const s = store.getState()
    const b = boardRef.current
    const release = holdGroup()
    try {
      const cards = s.selection.filter((id) => b.cards[id])
      if (cards.length) archive(doc, cards)
      for (const id of s.selection) {
        if (b.links[id]) removeLink(doc, id)
        if (b.frames[id]) removeFrame(doc, id)
      }
      if (inkSelRef.current.length) eraseStrokes(doc, inkSelRef.current)
    } finally {
      release()
    }
    s.set({ selection: [] })
    setInkSel([])
  }, [doc, store])

  // ---- geometry ----
  const wrapRect = useRef<DOMRect | null>(null)
  const outlineWidthRef = useRef(outlineWidth)
  outlineWidthRef.current = outlineWidth
  useLayoutEffect(() => {
    wrapRect.current = null
  }, [outlineWidth])
  const getWrapRect = useCallback((): DOMRect => {
    const el = wrap.current
    if (!el) return new DOMRect()
    if (!wrapRect.current) wrapRect.current = el.getBoundingClientRect()
    return wrapRect.current
  }, [])
  const liveAvailableRect = useCallback(() => {
    const el = wrap.current
    const cr = el ? el.getBoundingClientRect() : null
    const fr = frameRef?.current ? frameRef.current.getBoundingClientRect() : null
    const canvasRect: RectLike =
      cr && cr.width > 0 && cr.height > 0
        ? { left: cr.left, width: cr.width, height: cr.height }
        : { left: el?.offsetLeft ?? 0, width: el?.clientWidth ?? 0, height: el?.clientHeight ?? 0 }
    const containerRect: RectLike | null =
      fr && fr.width > 0 && fr.height > 0 ? { left: fr.left, width: fr.width, height: fr.height } : null
    return availableGraphRect(canvasRect, outlineWidthRef.current, containerRect)
  }, [frameRef])
  const worldView = useCallback((): Box => {
    const v = viewRef.current
    const el = wrap.current
    const w = el?.clientWidth ?? 0
    const h = el?.clientHeight ?? 0
    return [-v.x / v.zoom, -v.y / v.zoom, w / v.zoom, h / v.zoom]
  }, [])
  const toWorld = useCallback((clientX: number, clientY: number) => {
    const r = getWrapRect()
    const v = viewRef.current
    return { x: (clientX - r.left - v.x) / v.zoom, y: (clientY - r.top - v.y) / v.zoom }
  }, [getWrapRect])
  const windowRect = useCallback((b: Box, full = true): DOMRect | null => {
    const el = wrap.current
    if (!el) return null
    const r = getWrapRect()
    const v = viewRef.current
    const rect = new DOMRect(r.left + b[0] * v.zoom + v.x, r.top + b[1] * v.zoom + v.y, b[2] * v.zoom, b[3] * v.zoom)
    if (!full) return rect
    return rect.left >= r.left - 0.5 && rect.top >= r.top - 0.5 && rect.right <= r.right + 0.5 && rect.bottom <= r.bottom + 0.5 ? rect : null
  }, [getWrapRect])
  const boxOf = useCallback((id: Id): Box | null => {
    const b = boardRef.current
    const c = b.cards[id]
    if (c && c.state !== 'archived') return [c.x, c.y, c.w, c.h]
    const f = b.frames[id]
    if (f) return [f.x, f.y, f.w, f.h]
    const m = b.marks[id]
    if (m) {
      let u: Box | null = null
      for (const s of m.strokes) {
        const st = b.ink[s]
        const w = st && strokeWorldBox(st, b.cards)
        if (w) u = union(u, w)
      }
      return u
    }
    return null
  }, [])

  // ---- snapshots (§8.5): 500 ms after a live card settles fully on screen, again when the theme changed (A1), and
  // once more just before a demotion. Non-budgeted CHEAP kinds (sticky, excerpt, image) are skipped; idle-scheduled
  // captures batch their `setSnap` writes into one local Yjs transaction. ----
  const theme: 'light' | 'dark' = dark ? 'dark' : 'light'
  const themeRef = useRef(theme)
  themeRef.current = theme
  const snapping = useRef(new Set<string>())
  const noCapture = useRef(false)
  const stale = (c: Board['cards'][string]) =>
    !(CHEAP.includes(c.kind) && !BUDGETED.includes(c.kind)) &&
    c.placeholder === undefined &&
    c.versions.length > 0 &&
    !(c.snap && c.snap.v === c.versions.length && c.snap.theme === themeRef.current)
  /** Captures a live card's body to blob storage and returns its snap metadata without writing to Yjs. Never throws. */
  const captureCardBlob = useCallback(async (id: Id): Promise<{ id: Id; snap: { v: number; at: number; theme: 'light' | 'dark' } } | null> => {
    const c = boardRef.current.cards[id]
    if (!c || noCapture.current || !stale(c) || store.getState().scrub[id] !== undefined) return null
    const v = c.versions.length
    const th = themeRef.current
    const key = `snap/${c.id}/${v}`
    if (snapping.current.has(key + th)) return null
    const head = headerOf(c)
    const rect = windowRect([c.x, c.y + head, c.w, c.h - head])
    if (!rect || rect.width < 8 || rect.height < 8) return null
    snapping.current.add(key + th)
    try {
      const blob = await host.capture({ x: rect.x, y: rect.y, width: rect.width, height: rect.height }, SNAP_MAX)
      if (!blob) {
        noCapture.current = true // no native capture on this client (web, relay): cards stay chips when not live
        return null
      }
      await host.blobPut(key, blob)
      return { id: c.id, snap: { v, at: Date.now(), theme: th } }
    } catch {
      snapping.current.delete(key + th)
      return null
    }
  }, [host, store, windowRect])
  const captureCard = useCallback(async (id: Id): Promise<void> => {
    const res = await captureCardBlob(id)
    if (res) setSnap(doc, res.id, res.snap)
  }, [captureCardBlob, doc])

  // ---- LOD (re-assigned on view end, board change, enter, and a slow tick for the 30 s demotion) ----
  const snapTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const snapIdleCancel = useRef<(() => void) | null>(null)
  const snapGen = useRef(0)
  const cancelSnapshots = useCallback(() => {
    snapGen.current++
    clearTimeout(snapTimer.current)
    snapIdleCancel.current?.()
    snapIdleCancel.current = null
  }, [])
  const scheduleSnapshots = useCallback(() => {
    cancelSnapshots()
    const gen = snapGen.current
    snapTimer.current = setTimeout(() => {
      if (gen !== snapGen.current || noCapture.current) return
      snapIdleCancel.current = scheduleIdle(() => {
        snapIdleCancel.current = null
        if (gen !== snapGen.current || noCapture.current) return
        void (async () => {
          const batch: { id: Id; snap: { v: number; at: number; theme: 'light' | 'dark' } }[] = []
          for (const [id, l] of Object.entries(live.getState().lod)) {
            if (gen !== snapGen.current || noCapture.current || movingRef.current) break
            if (l !== 'live') continue
            const res = await captureCardBlob(id)
            if (res) batch.push(res)
          }
          if (batch.length > 0 && gen === snapGen.current && !movingRef.current) setSnaps(doc, batch)
        })()
      })
    }, SNAP_SETTLE_MS)
  }, [cancelSnapshots, captureCardBlob, doc, live])
  useEffect(() => {
    scheduleSnapshots()
    return cancelSnapshots
  }, [cancelSnapshots, scheduleSnapshots, theme])

  const holding = useRef(new Set<Id>())
  const initDone = useRef(false)
  const movingRef = useRef(false)
  const lodTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const cullRaf = useRef(0)
  useEffect(() => () => {
    clearTimeout(lodTimer.current)
    cancelAnimationFrame(cullRaf.current)
  }, [])
  const recomputeLod = useCallback((urgent = false) => {
    cancelAnimationFrame(cullRaf.current)
    cullRaf.current = 0
    const v = viewRef.current
    const b = boardRef.current
    const view = worldView()
    const st = store.getState()
    const cards = shownCards(b)
    const r = assignLod(cards, {
      zoom: v.zoom, view, budget: host.liveBudget, entered: st.entered, now: Date.now(), state: lodState.current,
    })
    lodState.current = r.state
    const next = { ...r.lod }
    const prevState = live.getState()
    const prevLod = prevState.lod
    // A card about to be demoted with a stale snapshot stays live for one capture first.
    for (const [id, was] of Object.entries(prevLod)) {
      const c = b.cards[id]
      if (was !== 'live' || next[id] === 'live' || !c || !stale(c) || noCapture.current || holding.current.has(id)) continue
      holding.current.add(id)
      next[id] = 'live'
      void captureCard(id).finally(() => {
        setTimeout(() => {
          holding.current.delete(id)
          if (!movingRef.current) recomputeLod(false)
        }, 0)
      })
    }
    const selSet = new Set(st.selection)
    const nextCulled: Record<Id, true> = {}
    const urgentIds = new Set<Id>()
    for (const c of cards) {
      const cardLod = next[c.id] ?? 'chip'
      const isUrgent =
        cardLod === 'live' ||
        c.id === st.entered ||
        selSet.has(c.id) ||
        c.id === prevState.spot ||
        prevState.anchored[c.id] === true ||
        c.fit === true ||
        c.placeholder !== undefined
      if (isUrgent) urgentIds.add(c.id)
      if (
        culled(c, view, {
          lod: cardLod,
          entered: c.id === st.entered,
          selected: selSet.has(c.id),
          spot: c.id === prevState.spot,
          anchored: prevState.anchored[c.id] === true,
        })
      ) {
        nextCulled[c.id] = true
      }
    }
    const lodKeys = Object.keys(next)
    const lodChanged = lodKeys.length !== Object.keys(prevLod).length || lodKeys.some((k) => prevLod[k] !== next[k])
    const culledKeys = Object.keys(nextCulled)
    const culledChanged = culledKeys.length !== Object.keys(prevState.culled).length || culledKeys.some((k) => prevState.culled[k] !== nextCulled[k])
    const nextReach = view[2] > 0 && view[3] > 0 ? reach(view) : null
    const prevReach = prevState.viewReach
    const reachChanged =
      (nextReach === null) !== (prevReach === null) ||
      (nextReach !== null &&
        prevReach !== null &&
        (Math.abs(nextReach[0] - prevReach[0]) > 4 ||
          Math.abs(nextReach[1] - prevReach[1]) > 4 ||
          Math.abs(nextReach[2] - prevReach[2]) > 4 ||
          Math.abs(nextReach[3] - prevReach[3]) > 4))

    if (lodChanged || culledChanged || reachChanged) {
      if (culledChanged && !urgent && Object.keys(nextCulled).length + Object.keys(prevState.culled).length > 0) {
        // Chunk large uncull bursts so zooming out across hundreds of cards never exceeds the 50 ms long-task budget.
        const firstStep = stepCullBatch(prevState.culled, nextCulled, cards, view, urgentIds, 64)
        live.setState({
          ...(lodChanged ? { lod: next } : {}),
          ...(reachChanged ? { viewReach: nextReach } : {}),
          culled: firstStep.next,
        })
        if (!firstStep.done) {
          const pump = () => {
            cullRaf.current = 0
            if (movingRef.current) return
            const cur = live.getState().culled
            const step = stepCullBatch(cur, nextCulled, cards, view, urgentIds, 64)
            live.setState({ culled: step.next })
            if (!step.done) cullRaf.current = requestAnimationFrame(pump)
          }
          cullRaf.current = requestAnimationFrame(pump)
        }
      } else {
        live.setState({
          ...(lodChanged ? { lod: next } : {}),
          ...(culledChanged ? { culled: nextCulled } : {}),
          ...(reachChanged ? { viewReach: nextReach } : {}),
        })
      }
      if (lodChanged) scheduleSnapshots()
    }
  }, [captureCard, host.liveBudget, live, scheduleSnapshots, store, worldView])
  const scheduleLod = useCallback(() => {
    clearTimeout(lodTimer.current)
    lodTimer.current = setTimeout(() => {
      movingRef.current = false
      if (pendingBoardSync.current) {
        pendingBoardSync.current = false
        syncBoardRef.current()
      }
      recomputeLod(false)
    }, 180)
  }, [recomputeLod])
  useEffect(() => {
    if (!initDone.current) return
    if (entered !== null && pendingBoardSync.current) {
      movingRef.current = false
      pendingBoardSync.current = false
      syncBoardRef.current()
    }
    recomputeLod(entered !== null)
  }, [entered, size, recomputeLod])
  useEffect(() => {
    const t = setInterval(() => {
      if (initDone.current && !movingRef.current) recomputeLod(false)
    }, LOD_TICK_MS)
    return () => clearInterval(t)
  }, [recomputeLod])

  // ---- nodes and edges: derived from the board; React Flow keeps measurements and in-flight drag positions ----
  /** Space held: a mouse drag pans (the grab cursor), whatever the tool and wherever it starts. */
  const [spaceHeld, setSpaceHeld] = useState(false)
  // Space or Hand: a drag pans everywhere, so nothing drags (input.ts `dragIntent`).
  const panAll = spaceHeld || mode === 'hand'
  const prevFlowNodesRef = useRef<Map<Id, FlowNode>>(new Map())
  const prevDerivedNodesRef = useRef<Node[]>([])
  const dragging = useRef(new Set<Id>())
  const prevFlowEdgesRef = useRef<Map<Id, FlowEdge>>(new Map())
  const prevRfEdgesRef = useRef<Map<Id, Edge>>(new Map())
  const prevDerivedEdgesRef = useRef<Edge[]>([])

  const computeNodes = useCallback(
    (b: Board, opts: { selection: readonly Id[]; readOnly: boolean; entered: Id | null; pan: boolean }): Node[] => {
      const list = nodesOf(b, opts, prevFlowNodesRef.current)
      const map = new Map<Id, FlowNode>()
      for (const n of list) map.set(n.id, n)
      prevFlowNodesRef.current = map
      return list as unknown as Node[]
    },
    [],
  )

  const computeEdges = useCallback((b: Board, sel: readonly Id[]): Edge[] => {
    const raw = edgesOf(b, sel, prevFlowEdgesRef.current)
    const rawMap = new Map<Id, FlowEdge>()
    const rfMap = new Map<Id, Edge>()
    const out = raw.map((e): Edge => {
      rawMap.set(e.id, e)
      const arrow = e.data.link.arrow
      const markerEnd = arrow === 'none' ? undefined : LINK_MARKER
      const markerStart = arrow === 'both' ? LINK_MARKER : undefined
      const old = prevRfEdgesRef.current.get(e.id)
      if (
        old &&
        old.data === e.data &&
        old.selected === e.selected &&
        old.sourceHandle === e.sourceHandle &&
        old.targetHandle === e.targetHandle &&
        old.markerEnd === markerEnd &&
        old.markerStart === markerStart
      ) {
        rfMap.set(e.id, old)
        return old
      }
      const next: Edge = { ...e, markerEnd, markerStart }
      rfMap.set(e.id, next)
      return next
    })
    prevFlowEdgesRef.current = rawMap
    prevRfEdgesRef.current = rfMap
    return out
  }, [])

  const [nodes, setNodes] = useState<Node[]>(() => {
    const init = computeNodes(boardRef.current, { selection, readOnly, entered, pan: panAll })
    prevDerivedNodesRef.current = init
    return init
  })
  // Edges are controlled as nodes are: React Flow's select changes (a click on a link) must land, or the click selects
  // nothing and `onSelectionChange` never sees the link.
  const [edges, setEdges] = useState<Edge[]>(() => {
    const init = computeEdges(boardRef.current, selection)
    prevDerivedEdgesRef.current = init
    return init
  })

  const applyDerivedNodes = useCallback((derived: Node[]) => {
    const prevDerived = prevDerivedNodesRef.current
    if (prevDerived.length === derived.length && prevDerived.every((n, i) => n === derived[i])) return
    prevDerivedNodesRef.current = derived
    setNodes((prev) => {
      const old = new Map(prev.map((n) => [n.id, n]))
      let same = prev.length === derived.length
      const next = derived.map((n, i) => {
        const o = old.get(n.id)
        if (!o) {
          same = false
          return n
        }
        const isDragging = dragging.current.has(n.id)
        if (
          !isDragging &&
          !o.dragging &&
          o.type === n.type &&
          o.data === n.data &&
          o.parentId === n.parentId &&
          o.selected === n.selected &&
          o.draggable === n.draggable &&
          o.dragHandle === n.dragHandle &&
          o.zIndex === n.zIndex &&
          o.width === n.width &&
          o.height === n.height &&
          o.position.x === n.position.x &&
          o.position.y === n.position.y
        ) {
          if (same && prev[i] !== o) same = false
          return o
        }
        same = false
        return { ...n, measured: o.measured, ...(isDragging ? { position: o.position, dragging: true } : {}) }
      })
      return same ? prev : next
    })
  }, [])

  const applyDerivedEdges = useCallback((derived: Edge[]) => {
    const prevDerived = prevDerivedEdgesRef.current
    if (prevDerived.length === derived.length && prevDerived.every((e, i) => e === derived[i])) return
    prevDerivedEdgesRef.current = derived
    setEdges((prev) => (prev.length === derived.length && prev.every((e, i) => e === derived[i]) ? prev : derived))
  }, [])

  const rfOptsRef = useRef({ selection, readOnly, entered, pan: panAll })
  rfOptsRef.current = { selection, readOnly, entered, pan: panAll }
  const recomputeLodRef = useRef(recomputeLod)
  recomputeLodRef.current = recomputeLod
  const setZoomVarRef = useRef<(z: number, exact?: boolean) => void>(() => {})

  // Sync nodes & edges when view-side options (selection, readOnly, entered, panAll) change.
  const firstOpts = useRef(true)
  useLayoutEffect(() => {
    if (firstOpts.current) {
      firstOpts.current = false
      return
    }
    const b = boardRef.current
    applyDerivedNodes(computeNodes(b, { selection, readOnly, entered, pan: panAll }))
    applyDerivedEdges(computeEdges(b, selection))
  }, [selection, readOnly, entered, panAll, computeNodes, computeEdges, applyDerivedNodes, applyDerivedEdges])

  // Single Yjs board subscription: updates `live` store (re-rendering ONLY the touched card/frame), and rebuilds React Flow
  // nodes/edges/LOD ONLY when structural or geometric fields actually changed — content-only card edits never re-render `Inner`.
  // During active pan/zoom gestures (`movingRef`), background content-only updates coalesce until gesture settle so
  // live agent streams cannot force a synchronous React commit mid-wheel/pan.
  useLayoutEffect(() => {
    const sync = () => {
      const next = src.get()
      const prev = live.getState()
      if (next === prev.board) return
      const prevBoard = prev.board
      boardRef.current = next
      const diff = next.cards !== prevBoard.cards ? cardsDiff(prevBoard.cards, next.cards) : { lod: false, layout: false }
      if (movingRef.current && isContentOnlyBoardChange(prevBoard, next, diff)) {
        pendingBoardSync.current = true
        return
      }
      pendingBoardSync.current = false
      live.setState({
        board: next,
        hasCards: next.cards === prevBoard.cards ? prev.hasCards : Object.keys(next.cards).length > 0,
        placeholders: next.cards === prevBoard.cards ? prev.placeholders : placeholdersOf(next.cards, prev.placeholders),
        inkByCard: next.ink === prevBoard.ink ? prev.inkByCard : indexInk(next.ink, prev.inkByCard),
        marksByCard: next.marks === prevBoard.marks ? prev.marksByCard : indexCardMarks(next.marks, prev.marksByCard),
        pinnedByCard: next.marks === prevBoard.marks ? prev.pinnedByCard : indexPinnedMarks(next.marks, prev.pinnedByCard),
      })
      if (diff.layout || next.frames !== prevBoard.frames) {
        applyDerivedNodes(computeNodes(next, rfOptsRef.current))
        if (next.frames !== prevBoard.frames) {
          requestAnimationFrame(() => setZoomVarRef.current(viewRef.current.zoom, true))
        }
      }
      if (next.links !== prevBoard.links || diff.lod) {
        applyDerivedEdges(computeEdges(next, rfOptsRef.current.selection))
      }
      if (diff.lod && !movingRef.current) {
        recomputeLodRef.current()
      }
    }
    syncBoardRef.current = sync
    sync()
    return src.subscribe(sync)
  }, [src, live, computeNodes, computeEdges, applyDerivedNodes, applyDerivedEdges])

  // `deleteKeyCode` is off, so no remove changes arrive: deletion is the owner's archive (keyboard/toolbar).
  const onNodesChange: OnNodesChange = useCallback((changes) => setNodes((ns) => changes.applyTo(ns)), [])
  const onEdgesChange: OnEdgesChange = useCallback((changes) => setEdges((es) => changes.applyTo(es)), [])

  // ---- owner actions shared with nodes ----
  const propsRef = useRef({ onPenActivity, onCanvasTap, onCardOpen, readOnly })
  propsRef.current = { onPenActivity, onCanvasTap, onCardOpen, readOnly }
  const getBoard = useCallback(() => boardRef.current, [])
  const enter = useCallback((id: Id | null) => {
    store.getState().set({ entered: id, ...(id ? { selection: [id] } : {}) })
  }, [store])
  const openCard = useCallback((id: Id) => propsRef.current.onCardOpen?.(id), [])
  const stopCapturing = useCallback(() => undo.stopCapturing(), [undo])
  const penRef = useRef<(card: Id, m: PenMessage) => void>(() => {})
  const penFromPage = useCallback((card: Id, m: PenMessage) => penRef.current(card, m), [])
  const ctx: CanvasCtx = useMemo(
    () => ({
      doc, store, host, dark, readOnly, activeLens, frames, live, getBoard, enter, open: openCard, stopCapturing, penFromPage,
    }),
    [doc, store, host, dark, readOnly, activeLens, frames, live, getBoard, enter, openCard, stopCapturing, penFromPage],
  )

  const focus = useCallback((id: Id, opts?: { spotlight?: boolean; animate?: boolean }) => {
    const b = boxOf(id)
    if (!b) return
    const duration = opts?.animate === false || reducedMotion() ? 0 : 450
    const vp = viewportToCenterBox(b, liveAvailableRect(), { padding: 0.25, minZoom: 0.1, maxZoom: 1 })
    void rf.setViewport(vp, { duration })
    if (opts?.spotlight) {
      live.setState({ spot: id })
      setTimeout(() => {
        if (live.getState().spot === id) live.setState({ spot: null })
      }, 1800)
    }
  }, [boxOf, live, liveAvailableRect, rf])

  // Follow (P4 stretch): when on, the agent's `wb_focus` moves this viewport.
  useEffect(() => {
    const f = boardRef.current.meta.focus
    if (!f || !store.getState().follow) return
    focus(f.target, { spotlight: f.spotlight, animate: true })
  }, [focusAt, focus, store])

  // ---- pointer ink, eraser, frame rubber band, palm rule, multi-finger taps (§8.4, §8.6) ----
  const wet = useRef<Wet | null>(null)
  const palmUntil = useRef(0)
  const lastKind = useRef<PointerKind>('mouse')
  const suppressClick = useRef(false)
  const press = useRef<{ id: number; x: number; y: number; timer: ReturnType<typeof setTimeout> } | null>(null)
  /** The last press (any pointer, any button) and whether it has since moved past MENU_SLOP: a drag, never a menu. */
  const held = useRef<{ x: number; y: number; far: boolean } | null>(null)
  const taps = useRef(new MultiTap()).current
  const rubberRef = useRef<Rubber | null>(null)

  const drawWet = useCallback(() => {
    const cv = wetCanvas.current
    const w = wet.current
    if (!cv) return
    const ctx2 = cv.getContext('2d')
    if (!ctx2) return
    const dpr = window.devicePixelRatio || 1
    if (cv.width !== cv.clientWidth * dpr || cv.height !== cv.clientHeight * dpr) {
      cv.width = cv.clientWidth * dpr
      cv.height = cv.clientHeight * dpr
    }
    ctx2.setTransform(1, 0, 0, 1, 0, 0)
    ctx2.clearRect(0, 0, cv.width, cv.height)
    if (!w || w.erase) return
    const { tool, colour, width } = store.getState()
    const v = viewRef.current
    ctx2.setTransform(dpr, 0, 0, dpr, 0, 0)
    const pts = w.predicted.length ? w.pts.concat(w.predicted) : w.pts
    const screen = pts.map(([x, y, p, t]) => [x * v.zoom + v.x, y * v.zoom + v.y, p, t] as Pt)
    ctx2.globalAlpha = tool === 'marker' ? 0.45 : 1
    ctx2.fillStyle = inkCss(colour, dark)
    ctx2.fill(new Path2D(pointsPath(screen, tool, width * v.zoom, w.hasPressure, false)))
  }, [dark, store])
  /** One wet draw per animation frame, however many moves arrive (iPadOS WebKit sends each Pencil sample twice). */
  const wetFrame = useRef(0)
  const scheduleWet = useCallback(() => {
    if (wetFrame.current) return
    wetFrame.current = requestAnimationFrame(() => {
      wetFrame.current = 0
      drawWet()
    })
  }, [drawWet])
  useEffect(() => () => cancelAnimationFrame(wetFrame.current), [])
  /** A pen came down: a palm resting before it (a finger that passed) neither opens the mark menu nor counts as a tap. */
  const penDownCancelsPalm = useCallback(() => {
    clearTimeout(press.current?.timer)
    press.current = null
    taps.cancel()
  }, [taps])

  const eraseAt = useCallback((x: number, y: number) => {
    const b = boardRef.current
    const st = store.getState()
    const tol = ERASER_PX / 2 / viewRef.current.zoom
    const hit: Id[] = []
    for (const s of Object.values(b.ink)) {
      if (lookOf(b, s, st).opacity === 0) continue
      if (touches(s, b, x, y, tol)) hit.push(s.id)
    }
    if (hit.length) eraseStrokes(doc, hit)
  }, [doc, store])

  /** The mark whose visible ink passes under a world point, if any. */
  const markAt = useCallback((x: number, y: number): Id | null => {
    const b = boardRef.current
    const st = store.getState()
    const tol = 10 / viewRef.current.zoom
    for (const s of Object.values(b.ink)) {
      const m = b.markOf[s.id]
      if (!m || lookOf(b, s, st).opacity === 0) continue
      if (touches(s, b, x, y, tol)) return m
    }
    return null
  }, [store])

  const askCaption = useCallback((s: Stroke) => {
    const b = boardRef.current
    const c = s.card ? b.cards[s.card] : undefined
    if (!c || c.kind !== 'page') return
    const frame = frames.get(c.id)
    if (!frame) return
    const pts = unpack(s.o, s.pts)
    const lx = pts.reduce((a, p) => a + p[0], 0) / pts.length
    const ly = pts.reduce((a, p) => a + p[1], 0) / pts.length
    const [fx, fy] = pagePoint(c, c.frame ? b.frames[c.frame]?.preset : undefined, lx, ly)
    void host.describePoint(frame, fx, fy).then((d) => {
      if (d) captions.set(s.id, { ...d, at: [lx, ly] })
    })
  }, [captions, frames, host])

  const commit = useCallback((c: CapturedStroke): Id[] => {
    const { strokes } = buildStrokes(c, viewRef.current.zoom, shownCards(boardRef.current))
    if (strokes.length === 0) return []
    addStrokes(doc, strokes)
    undo.stopCapturing()
    for (const s of strokes) askCaption(s)
    return strokes.map((s) => s.id)
  }, [askCaption, doc, undo])

  // ---- Pencil over an entered live page (pointer path): the page relays pen events (canvas/penRelay.ts) ----
  penRef.current = (cardId, m) => {
    const b = boardRef.current
    const c = b.cards[cardId]
    if (!c) return
    if (m.phase === 'down') {
      const s = store.getState()
      const r = routePointer('pen', { mode: s.mode, fingerInk: s.fingerInk, readOnly: propsRef.current.readOnly, penDown: false, palmUntil: 0, now: 0 })
      if (r !== 'ink' && r !== 'erase') return
    }
    const vp = pageViewport(c, c.frame ? b.frames[c.frame]?.preset : undefined)
    const scale = Math.min(c.w / vp.w, (c.h - CARD_HEADER) / vp.h)
    const pts = m.pts.map(([x, y, p, t]) => [c.x + x * scale, c.y + CARD_HEADER + y * scale, p, t] as Pt)
    if (m.phase === 'down') {
      if (wet.current) return
      penDownCancelsPalm()
      const [x, y, p, t] = pts[0]!
      const erase = store.getState().mode === 'erase'
      const hasPressure = p > 0 && p !== 0.5
      const samples = new StrokeSamples()
      samples.take(x, y, t)
      wet.current = { id: PAGE_PEN, kind: 'pen', erase, pts: [[x, y, hasPressure ? p : 0.5, 0]], predicted: [], t0: t, hasPressure, samples }
      store.getState().set({ penDown: true })
      onPenActivity?.(true)
      if (erase) {
        releaseErase.current?.()
        releaseErase.current = holdGroup()
        eraseAt(x, y)
      } else scheduleWet()
      return
    }
    const w = wet.current
    if (!w || w.id !== PAGE_PEN) return
    for (const [x, y, p, t] of m.phase === 'move' ? pts : pts.slice(-1)) {
      if (m.phase === 'move' && !w.samples.take(x, y, t)) continue
      if (w.erase) eraseAt(x, y)
      else if (m.phase === 'move') w.pts.push([x, y, w.hasPressure ? p : 0.5, Math.max(0, t - w.t0)])
    }
    if (m.phase === 'move') {
      if (!w.erase) scheduleWet()
      return
    }
    wet.current = null
    palmUntil.current = performance.now() + PALM_MS
    store.getState().set({ penDown: false })
    onPenActivity?.(false)
    if (w.erase) {
      releaseErase.current?.()
      releaseErase.current = null
      return
    }
    if (m.phase === 'cancel' && w.pts.length < 2) {
      drawWet()
      return
    }
    const s = store.getState()
    commit({ pts: w.pts.map((p) => [...p] as [number, number, number, number]), tool: s.tool, colour: s.colour, width: s.width, hasPressure: w.hasPressure, at: Date.now() })
    void nextFrame().then(() => {
      if (!wet.current) drawWet()
    })
  }

  useEffect(() => {
    const el = wrap.current
    if (!el) return
    // Space held: a mouse drag pans even with the pen tool (React Flow's `panActivationKeyCode`).
    let space = false
    const onKey = (e: KeyboardEvent) => {
      if (e.code !== 'Space') return
      const t = e.target as HTMLElement | null
      space = e.type === 'keydown' && !(t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName)))
      setSpaceHeld(space)
    }
    const release = () => {
      space = false
      setSpaceHeld(false)
    }
    const stateNow = (e?: PointerEvent) => {
      const s = store.getState()
      const pan = !!e && e.pointerType === 'mouse' && (space || e.button !== 0)
      return { mode: s.mode, fingerInk: s.fingerInk, readOnly: propsRef.current.readOnly, penDown: s.penDown, palmUntil: palmUntil.current, now: performance.now(), pan }
    }
    const isControl = (t: EventTarget | null) => t instanceof Element && t.closest(CONTROL) !== null
    const onPane = (t: EventTarget | null) => t instanceof Element && t.closest('.react-flow__node, .react-flow__edge, .react-flow__handle, .react-flow__nodesselection') === null
    const penUp = () => {
      palmUntil.current = performance.now() + PALM_MS
      store.getState().set({ penDown: false })
      propsRef.current.onPenActivity?.(false)
    }

    const down = (e: PointerEvent) => {
      const kind = pointerKind(e.pointerType)
      lastKind.current = kind
      suppressClick.current = false
      held.current = { x: e.clientX, y: e.clientY, far: false }
      if (kind === 'pen') penDownCancelsPalm()
      else if (kind === 'touch' && !palmActive(stateNow())) taps.down(e.pointerId, e.clientX, e.clientY, e.timeStamp)
      if (isControl(e.target) && kind !== 'touch') return
      const route = routePointer(kind, stateNow(e))
      const s = store.getState()
      // A pan gesture (Space held, a non-primary button) never starts the frame tool's band or the select tool's lasso.
      const pan = stateNow(e).pan
      if (s.mode === 'frame' && kind !== 'pen' && route === 'pass' && !pan && onPane(e.target) && !propsRef.current.readOnly) {
        e.preventDefault()
        e.stopPropagation()
        el.setPointerCapture(e.pointerId)
        const p = toWorld(e.clientX, e.clientY)
        rubberRef.current = { id: e.pointerId, x0: p.x, y0: p.y, x1: p.x, y1: p.y }
        setRubber(rubberRef.current)
        return
      }
      if (s.mode === 'select' && kind !== 'pen' && route === 'pass' && !pan && onPane(e.target) && !isControl(e.target)) {
        e.preventDefault()
        e.stopPropagation()
        el.setPointerCapture(e.pointerId)
        const p = toWorld(e.clientX, e.clientY)
        lassoRef.current = { id: e.pointerId, pts: [[p.x, p.y]] }
        setLasso(lassoRef.current)
        return
      }
      if (route === 'pass') {
        // Long-press on a mark's ink (finger or mouse) → Pin / Unpin.
        clearTimeout(press.current?.timer)
        const cx = e.clientX
        const cy = e.clientY
        press.current = {
          id: e.pointerId, x: cx, y: cy,
          timer: setTimeout(() => {
            press.current = null
            const p = toWorld(cx, cy)
            const mark = markAt(p.x, p.y)
            if (!mark || propsRef.current.readOnly) return
            suppressClick.current = true
            const r = getWrapRect()
            setMarkMenu({ x: cx - r.left, y: cy - r.top, mark })
          }, LONG_PRESS_MS),
        }
        return
      }
      e.preventDefault()
      e.stopPropagation()
      if (route === 'ignore' || route === 'swallow') {
        if (kind === 'pen' && route === 'swallow') {
          // A read-only pen: nothing is drawn, but the palm rule and the cluster still follow the pen.
          store.getState().set({ penDown: true })
          propsRef.current.onPenActivity?.(true)
        }
        return
      }
      if (wet.current) return
      el.setPointerCapture(e.pointerId)
      const p = toWorld(e.clientX, e.clientY)
      const hasPressure = kind === 'pen' && e.pressure > 0 && e.pressure !== 0.5
      const samples = new StrokeSamples()
      samples.take(e.clientX, e.clientY, e.timeStamp)
      wet.current = { id: e.pointerId, kind, erase: route === 'erase', pts: [[p.x, p.y, hasPressure ? e.pressure : 0.5, 0]], predicted: [], t0: e.timeStamp, hasPressure, samples }
      if (kind === 'pen') {
        store.getState().set({ penDown: true })
        propsRef.current.onPenActivity?.(true)
      }
      if (route === 'erase') {
        releaseErase.current?.()
        releaseErase.current = holdGroup()
        eraseAt(p.x, p.y)
      } else scheduleWet()
    }

    const move = (e: PointerEvent) => {
      if (e.pointerType === 'touch') taps.move(e.pointerId, e.clientX, e.clientY)
      const hd = held.current
      if (hd && !hd.far && !menuOpens(e.clientX - hd.x, e.clientY - hd.y)) hd.far = true
      const pr = press.current
      // A held press that moved past MENU_SLOP is a drag: its long-press menu is cancelled for good.
      if (pr && pr.id === e.pointerId && !menuOpens(e.clientX - pr.x, e.clientY - pr.y)) {
        clearTimeout(pr.timer)
        press.current = null
      }
      const ls = lassoRef.current
      if (ls && ls.id === e.pointerId) {
        e.stopPropagation()
        const p = toWorld(e.clientX, e.clientY)
        const last = ls.pts[ls.pts.length - 1]!
        if (Math.hypot(p.x - last[0], p.y - last[1]) * viewRef.current.zoom >= 3) {
          lassoRef.current = { ...ls, pts: [...ls.pts, [p.x, p.y]] }
          setLasso(lassoRef.current)
        }
        return
      }
      const rb = rubberRef.current
      if (rb && rb.id === e.pointerId) {
        e.stopPropagation()
        const p = toWorld(e.clientX, e.clientY)
        rubberRef.current = { ...rb, x1: p.x, y1: p.y }
        setRubber(rubberRef.current)
        return
      }
      const w = wet.current
      if (!w || w.id !== e.pointerId) return
      e.preventDefault()
      e.stopPropagation()
      const events = typeof e.getCoalescedEvents === 'function' ? e.getCoalescedEvents() : []
      for (const ev of events.length ? events : [e]) {
        if (!w.samples.take(ev.clientX, ev.clientY, ev.timeStamp)) continue
        const p = toWorld(ev.clientX, ev.clientY)
        if (w.erase) eraseAt(p.x, p.y)
        else w.pts.push([p.x, p.y, w.hasPressure ? ev.pressure : 0.5, Math.max(0, ev.timeStamp - w.t0)])
      }
      if (!w.erase) {
        // Predicted points draw ahead of the finger/pen for the next frame only; they are never committed.
        const predicted = typeof e.getPredictedEvents === 'function' ? e.getPredictedEvents() : []
        w.predicted = predicted.map((ev) => {
          const p = toWorld(ev.clientX, ev.clientY)
          return [p.x, p.y, w.hasPressure ? ev.pressure : 0.5, Math.max(0, ev.timeStamp - w.t0)] as Pt
        })
        scheduleWet()
      }
    }

    const up = (e: PointerEvent) => {
      if (e.pointerType === 'touch') {
        // A tap that began or ends in the palm window is a palm, not an undo.
        const n = taps.up(e.pointerId, e.timeStamp)
        if (!propsRef.current.readOnly && !palmActive(stateNow())) {
          if (n === 2) undo.undo()
          if (n === 3) undo.redo()
        }
      }
      if (press.current?.id === e.pointerId) {
        clearTimeout(press.current.timer)
        press.current = null
      }
      const ls = lassoRef.current
      if (ls && ls.id === e.pointerId) {
        e.stopPropagation()
        suppressClick.current = true
        lassoRef.current = null
        setLasso(null)
        if (e.type !== 'pointerup' || ls.pts.length < 3) return
        const st = store.getState()
        const hit = lassoSelect(boardRef.current, ls.pts, st)
        st.set({ selection: [...hit.frames, ...hit.cards, ...hit.links, ...hit.marks], entered: null })
        setInkSel(hit.strokes)
        return
      }
      const rb = rubberRef.current
      if (rb && rb.id === e.pointerId) {
        e.stopPropagation()
        suppressClick.current = true
        rubberRef.current = null
        setRubber(null)
        const x = Math.min(rb.x0, rb.x1)
        const y = Math.min(rb.y0, rb.y1)
        const w = Math.abs(rb.x1 - rb.x0)
        const h = Math.abs(rb.y1 - rb.y0)
        if (w >= 40 && h >= 40 && e.type === 'pointerup') {
          // The drawn frame takes every card whose centre it encloses (from a larger frame too: the innermost wins, as on drop).
          const inside = shownCards(boardRef.current).filter((c) => contains([x, y, w, h], [c.x + c.w / 2, c.y + c.h / 2, 0, 0])).map((c) => c.id)
          const id = addFrame(doc, { title: 'Frame', x: Math.round(x), y: Math.round(y), w: Math.round(w), h: Math.round(h), cards: inside })
          undo.stopCapturing()
          store.getState().set({ mode: 'idle', selection: [id] })
        }
        return
      }
      const wt = wet.current
      if (!wt || wt.id !== e.pointerId) return
      e.stopPropagation()
      wet.current = null
      suppressClick.current = true // the click that follows a stroke is not a tap on the canvas
      if (wt.kind === 'pen') penUp()
      if (wt.erase) {
        releaseErase.current?.()
        releaseErase.current = null
        return
      }
      if (e.type === 'pointercancel' && wt.pts.length < 2) {
        drawWet()
        return
      }
      const s = store.getState()
      commit({ pts: wt.pts.map((p) => [...p] as [number, number, number, number]), tool: s.tool, colour: s.colour, width: s.width, hasPressure: wt.hasPressure, at: Date.now() })
      // Clear the wet stroke after the committed one has painted.
      void nextFrame().then(() => {
        if (!wet.current) drawWet()
      })
    }

    const swallowSwallowedPenUp = (e: PointerEvent) => {
      if (e.pointerType === 'pen' && store.getState().penDown && !wet.current) penUp()
    }

    // iOS sends touch events for the Pencil (touchType 'stylus') beside pointer events; d3-zoom listens to touches.
    const touch = (e: TouchEvent) => {
      const stylus = Array.from(e.changedTouches).some((t) => (t as Touch & { touchType?: string }).touchType === 'stylus')
      const s = stateNow()
      // In hand and link mode the Pencil is a pointer: its touches reach React Flow (pan, node taps and drags, handles).
      const pencilInk = stylus && !penPoints(s.mode)
      const palm = !stylus && (s.penDown || s.now < s.palmUntil)
      const fingerInking = wet.current !== null && wet.current.kind === 'touch'
      if (pencilInk || palm || fingerInking || rubberRef.current || lassoRef.current) {
        e.stopPropagation()
        if (e.cancelable && !isControl(e.target)) e.preventDefault()
      }
    }
    // A press that became a drag (a right- or ctrl-drag, a long touch that moved) never ends in a context menu.
    const menu = (e: MouseEvent) => {
      if (!held.current?.far) return
      e.preventDefault()
      e.stopPropagation()
    }
    const mouse = (e: MouseEvent) => {
      if (wet.current || rubberRef.current || lassoRef.current) e.stopPropagation()
    }

    el.addEventListener('pointerdown', down, { capture: true })
    el.addEventListener('pointermove', move, { capture: true })
    el.addEventListener('pointerup', up, { capture: true })
    el.addEventListener('pointercancel', up, { capture: true })
    el.addEventListener('pointerup', swallowSwallowedPenUp)
    el.addEventListener('touchstart', touch, { capture: true, passive: false })
    el.addEventListener('touchmove', touch, { capture: true, passive: false })
    el.addEventListener('mousedown', mouse, { capture: true })
    el.addEventListener('contextmenu', menu, { capture: true })
    window.addEventListener('keydown', onKey)
    window.addEventListener('keyup', onKey)
    window.addEventListener('blur', release)
    return () => {
      el.removeEventListener('pointerdown', down, { capture: true })
      el.removeEventListener('pointermove', move, { capture: true })
      el.removeEventListener('pointerup', up, { capture: true })
      el.removeEventListener('pointercancel', up, { capture: true })
      el.removeEventListener('pointerup', swallowSwallowedPenUp)
      el.removeEventListener('touchstart', touch, { capture: true })
      el.removeEventListener('touchmove', touch, { capture: true })
      el.removeEventListener('mousedown', mouse, { capture: true })
      el.removeEventListener('contextmenu', menu, { capture: true })
      window.removeEventListener('keydown', onKey)
      window.removeEventListener('keyup', onKey)
      window.removeEventListener('blur', release)
    }
  }, [commit, doc, drawWet, eraseAt, markAt, penDownCancelsPalm, scheduleWet, store, taps, toWorld, undo])

  // ---- hover preview (218): where the mark lands while the Pencil hovers, or the mouse moves with an ink tool. One
  // style write per frame on an overlay that takes no pointer and is never ink; hidden on leave, pen-down, a tool with
  // nothing to show, and (the Pencil) after HOVER_IDLE_MS without a hover move. ----
  const hoverDot = useRef<HTMLDivElement>(null)
  const hoverRepaint = useRef<() => void>(() => {})
  const darkRef = useRef(dark)
  darkRef.current = dark
  const spaceRef = useRef(spaceHeld)
  spaceRef.current = spaceHeld
  useEffect(() => {
    const el = wrap.current
    const dot = hoverDot.current
    if (!el || !dot) return
    let at: { x: number; y: number; kind: PointerKind } | null = null
    let frame = 0
    let idle: ReturnType<typeof setTimeout> | undefined
    const hide = () => {
      at = null
      cancelAnimationFrame(frame)
      frame = 0
      clearTimeout(idle)
      dot.hidden = true
    }
    const paint = () => {
      frame = 0
      if (!at) return
      const s = store.getState()
      const v = viewRef.current
      const route = { mode: s.mode, fingerInk: s.fingerInk, readOnly: propsRef.current.readOnly, penDown: s.penDown, palmUntil: palmUntil.current, now: performance.now(), pan: at.kind === 'mouse' && spaceRef.current }
      const look = hoverLook(at.kind, route, s, v.zoom, darkRef.current)
      // The mouse's eraser is its cursor already (`data-cursor`).
      if (!look || (at.kind === 'mouse' && look.ring)) {
        dot.hidden = true
        return
      }
      const r = getWrapRect()
      const x = at.x - r.left
      const y = at.y - r.top
      dot.hidden = false
      dot.style.width = dot.style.height = `${look.size}px`
      dot.style.transform = `translate(${x - look.size / 2}px, ${y - look.size / 2}px)`
      dot.style.background = look.fill ?? 'transparent'
      dot.style.boxShadow = look.ring ? `inset 0 0 0 1.5px ${look.ring}` : ''
      dot.style.opacity = String(look.opacity)
      dot.dataset.world = `${(x - v.x) / v.zoom},${(y - v.y) / v.zoom}`
    }
    const schedule = () => {
      if (at && !frame) frame = requestAnimationFrame(paint)
    }
    const move = (e: PointerEvent) => {
      const kind = pointerKind(e.pointerType)
      if (kind === 'touch' || e.buttons !== 0 || wet.current) return hide()
      at = { x: e.clientX, y: e.clientY, kind }
      schedule()
      clearTimeout(idle)
      if (kind === 'pen') idle = setTimeout(hide, HOVER_IDLE_MS)
    }
    const out = (e: PointerEvent) => !(e.relatedTarget instanceof Node && el.contains(e.relatedTarget)) && hide()
    hoverRepaint.current = schedule
    const off = store.subscribe((s, p) => (s.mode !== p.mode || s.tool !== p.tool || s.colour !== p.colour || s.width !== p.width) && schedule())
    el.addEventListener('pointermove', move, { capture: true })
    el.addEventListener('pointerdown', hide, { capture: true })
    el.addEventListener('pointerleave', hide)
    el.addEventListener('pointerout', out)
    return () => {
      hide()
      off()
      hoverRepaint.current = () => {}
      el.removeEventListener('pointermove', move, { capture: true })
      el.removeEventListener('pointerdown', hide, { capture: true })
      el.removeEventListener('pointerleave', hide)
      el.removeEventListener('pointerout', out)
    }
  }, [store])

  // Wrapper size and cached bounding rect (for LOD, hover preview, pointer geometry, and the wet canvas).
  useEffect(() => {
    const el = wrap.current
    if (!el) return
    const invalidate = () => {
      wrapRect.current = null
    }
    const ro = new ResizeObserver(() => {
      wrapRect.current = null
      setSize({ w: el.clientWidth, h: el.clientHeight })
    })
    ro.observe(el)
    window.addEventListener('resize', invalidate)
    window.addEventListener('scroll', invalidate, { capture: true, passive: true })
    return () => {
      wrapRect.current = null
      ro.disconnect()
      window.removeEventListener('resize', invalidate)
      window.removeEventListener('scroll', invalidate, { capture: true })
    }
  }, [])

  // ---- keyboard (full window; a tile only while focused). The shell owns V P E L F N O, ⌘0, ⌘↵ and Esc for
  // cards/composer/cluster (and, first, in a capture listener, Shift+P and Esc for Present: this never sees them while
  // presenting); the canvas owns undo/redo, Enter (enter the selected card), Delete (archive cards, remove frames and
  // links, erase ink) and Esc for its own modes and selection. ----
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // A tile (embedded) shares the window with other tiles: its keys work only while the focus is on this canvas.
      if (embedded && !wrap.current?.contains(document.activeElement)) return
      const t = e.target
      if (t instanceof HTMLElement && (t.isContentEditable || t.closest('input, textarea, select, [role="dialog"]'))) return
      const s = store.getState()
      const mod = e.metaKey || e.ctrlKey
      if (e.key === 'Escape') {
        if (s.entered) return // the shell leaves the card
        if (menuOpen.current) setMenu(null)
        // Esc puts down an ink tool as Hand does (it latches through every pick and pen-up otherwise): the Pencil
        // then navigates. Link, select and frame go back to idle.
        if (s.mode === 'draw' || s.mode === 'erase') s.set({ mode: 'hand' })
        else if (s.mode === 'link' || s.mode === 'select' || s.mode === 'frame') s.set({ mode: 'idle' })
        else if (s.selection.length || inkSelRef.current.length) {
          s.set({ selection: [] })
          setInkSel([])
        }
        linkFrom.current = null
        return
      }
      if (mod && e.key.toLowerCase() === 'z') {
        e.preventDefault()
        if (readOnly) return
        if (e.shiftKey) undo.redo()
        else undo.undo()
        return
      }
      if (mod && e.key.toLowerCase() === 'y') {
        e.preventDefault()
        if (!readOnly) undo.redo()
        return
      }
      if (mod || e.altKey) return
      if (e.key === 'Enter' && s.selection.length === 1 && boardRef.current.cards[s.selection[0]!]) {
        e.preventDefault()
        enter(s.selection[0]!)
        return
      }
      if ((e.key === 'Delete' || e.key === 'Backspace') && (s.selection.length || inkSelRef.current.length) && !readOnly && !s.present) {
        e.preventDefault()
        deleteSelection()
      }
    }
    const onMenuEdit = (event: Event) => {
      if (event.defaultPrevented) return
      const action = (event as CustomEvent<string>).detail
      if (action !== 'undo' && action !== 'redo') return
      const active = document.activeElement
      if (embedded && !wrap.current?.contains(active)) return
      if (
        active instanceof HTMLElement &&
        (active.isContentEditable ||
          active.closest('input, textarea, select, [role="dialog"], [contenteditable="true"], .bn-editor, .ProseMirror, .cm-editor, .xterm'))
      ) {
        return
      }
      event.preventDefault()
      if (readOnly) return
      if (action === 'redo') undo.redo()
      else undo.undo()
    }
    window.addEventListener('keydown', onKey)
    window.addEventListener(MENU_EDIT_EVENT, onMenuEdit)
    return () => {
      window.removeEventListener('keydown', onKey)
      window.removeEventListener(MENU_EDIT_EVENT, onMenuEdit)
    }
  }, [deleteSelection, embedded, enter, readOnly, store, undo])

  // ---- the handle (§8.2) ----
  const freeSpot = useCallback((w: number, h: number) => {
    const b = boardRef.current
    const [vx, vy, vw, vh] = worldView()
    const cx = vx + vw / 2 - w / 2
    const cy = vy + vh / 2 - h / 2
    const blocked: Box[] = [
      ...shownCards(b).map((c) => pad([c.x, c.y, c.w, c.h], 16)),
      ...Object.values(b.ink).map((s) => strokeWorldBox(s, b.cards)).filter((x): x is Box => x !== null),
    ]
    const free = (x: number, y: number) => !blocked.some((r) => intersects(r, [x, y, w, h]))
    const step = 24
    for (let ring = 0; ring < 80; ring++) {
      for (let i = -ring; i <= ring; i++) {
        for (const [dx, dy] of [[i, -ring], [i, ring], [-ring, i], [ring, i]] as const) {
          const x = Math.round(cx + dx * step)
          const y = Math.round(cy + dy * step)
          if (free(x, y)) return { x, y }
        }
      }
    }
    return { x: Math.round(cx), y: Math.round(cy) }
  }, [worldView])
  const freeSpotRef = useRef(freeSpot)
  freeSpotRef.current = freeSpot

  useImperativeHandle(handle, (): WhiteboardCanvasHandle => ({
    fit(target = 'all') {
      const duration = reducedMotion() ? 0 : 350
      if (target === 'all') {
        const b = boardRef.current
        let u: Box | null = null
        for (const c of shownCards(b)) u = union(u, [c.x, c.y, c.w, c.h])
        for (const f of Object.values(b.frames)) u = union(u, [f.x, f.y, f.w, f.h])
        if (u) {
          const vp = viewportToCenterBox(u, liveAvailableRect(), { padding: 0.1, minZoom: 0.1, maxZoom: 1 })
          void rf.setViewport(vp, { duration })
        } else {
          void rf.fitView({ padding: 0.1, duration })
        }
        return
      }
      const ids = target === 'selection' ? store.getState().selection : target.ids
      let u: Box | null = null
      for (const id of ids) {
        const b = boxOf(id)
        if (b) u = union(u, b)
      }
      if (!u) return
      // Cap at 100 % and center in the live available graph space on the right of the outline panel.
      const vp = viewportToCenterBox(u, liveAvailableRect(), { padding: 0.15, minZoom: 0.1, maxZoom: 1 })
      void rf.setViewport(vp, { duration })
    },
    focus,
    view: () => ({ ...viewRef.current }),
    setView(v, opts) {
      void rf.setViewport({ x: v.x, y: v.y, zoom: v.zoom }, { duration: opts?.animate && !reducedMotion() ? 350 : 0 })
    },
    frameRect: () => getWrapRect(),
    screenRectOf(id) {
      const b = boxOf(id)
      return b ? windowRect(b, false) : null
    },
    visible() {
      const b = boardRef.current
      const view = worldView()
      const fr = Object.values(b.frames).filter((f) => contains(view, [f.x, f.y, f.w, f.h])).sort((a, c) => a.y - c.y || a.x - c.x)
      const inFrame = new Set(fr.map((f) => f.id))
      const cards = shownCards(b)
        .filter((c) => !(c.frame && b.frames[c.frame]) && intersects(view, [c.x, c.y, c.w, c.h]))
        .sort((a, c) => a.y - c.y || a.x - c.x)
        .slice(0, 12)
      return { frames: [...inFrame], cards: cards.map((c) => c.id) }
    },
    freeSpot,
    undo: () => undo.undo(),
    redo: () => undo.redo(),
    canUndo: () => undo.canUndo(),
    canRedo: () => undo.canRedo(),
    inkStats() {
      const b = boardRef.current
      const f = freshStrokes(b, worldView())
      const cards = new Set<Id>()
      for (const s of f.inView) if (s.card) cards.add(s.card)
      return { fresh: f.inView.length + f.offScreen.length, freshInView: f.inView.length, inkedCards: [...cards] }
    },
    planSend: (opts) => plan(boardRef.current, { view: worldView(), offScreen: opts?.offScreen, captions, windowRect: (w) => windowRect(w) }),
    composeImage: (image, maxSide) => {
      const s = store.getState()
      return composeImage(boardRef.current, image, maxSide, { dark, blobUrl: (k) => host.blobUrl(k), showAnswered: s.showAnswered, scrub: s.scrub })
    },
    commitSend(p, extra) {
      writeSend(doc, boardRef.current, p, extra)
    },
  }), [boxOf, captions, commit, dark, doc, focus, freeSpot, host, liveAvailableRect, rf, store, undo, windowRect, worldView])

  // ---- React Flow callbacks ----
  /** `--wb-zoom` on frame nodes and edge layers only (never `.wb-canvas`): frame bands, link hit strokes, and the
   *  selected link toolbar keep a constant screen size without invalidating style across hundreds of cards. */
  const zoomVar = useRef(0)
  const setZoomVar = useCallback((z: number, exact = false) => {
    const el = wrap.current
    if (!el) return
    const prev = zoomVar.current
    if (z === prev) return
    if (!exact && prev > 0 && Math.abs(z - prev) / prev <= 0.15) return
    zoomVar.current = z
    const s = String(z)
    el.querySelector<HTMLElement>('.react-flow__edges')?.style.setProperty('--wb-zoom', s)
    el.querySelector<HTMLElement>('.react-flow__edgelabel-renderer')?.style.setProperty('--wb-zoom', s)
    for (const frameEl of el.querySelectorAll<HTMLElement>('.react-flow__node-frame')) {
      frameEl.style.setProperty('--wb-zoom', s)
    }
  }, [])
  setZoomVarRef.current = (z, exact) => {
    zoomVar.current = 0
    setZoomVar(z, exact)
  }
  const onMoveStart = useCallback(() => {
    movingRef.current = true
    clearTimeout(lodTimer.current)
    cancelAnimationFrame(cullRaf.current)
    cullRaf.current = 0
    cancelSnapshots()
  }, [cancelSnapshots])
  const onMove = useCallback((ev: unknown, v: Viewport) => {
    if (ev) fitted.current = true // the owner moved: no late fit
    movingRef.current = true
    clearTimeout(lodTimer.current)
    cancelAnimationFrame(cullRaf.current)
    cullRaf.current = 0
    cancelSnapshots()
    viewRef.current = { x: v.x, y: v.y, zoom: v.zoom }
    hoverRepaint.current()
    onViewChange?.(viewRef.current, 'move')
  }, [cancelSnapshots, onViewChange])
  const onMoveEnd = useCallback((_: unknown, v: Viewport) => {
    viewRef.current = { x: v.x, y: v.y, zoom: v.zoom }
    setZoomVar(v.zoom, true)
    onViewChange?.(viewRef.current, 'end')
    scheduleLod()
    scheduleSnapshots()
  }, [onViewChange, scheduleLod, scheduleSnapshots, setZoomVar])
  const onInit = useCallback(() => {
    initDone.current = true
    const v = rf.getViewport()
    viewRef.current = { x: v.x, y: v.y, zoom: v.zoom }
    setZoomVar(v.zoom, true)
    onViewChange?.(viewRef.current, 'end')
    recomputeLod(true)
  }, [onViewChange, recomputeLod, rf, setZoomVar])
  // The document often arrives after mount (engine sync): fit once when the first cards show up, unless the owner moved.
  const fitted = useRef(hasCards)
  useEffect(() => {
    if (fitted.current || !hasCards) return
    fitted.current = true
    const t = setTimeout(() => void rf.fitView({ padding: 0.1, maxZoom: 1 }), 50)
    return () => clearTimeout(t)
  }, [hasCards, rf])

  const onConnect: OnConnect = useCallback((c) => {
    if (!c.source || !c.target || c.source === c.target) return
    addLink(doc, { from: c.source, to: c.target, from_port: portOf(c.sourceHandle), to_port: portOf(c.targetHandle) })
    undo.stopCapturing()
  }, [doc, undo])
  const onConnectEnd = useCallback((e: MouseEvent | TouchEvent, st: FinalConnectionState) => {
    if (st.isValid || !st.fromNode || st.toNode) return
    const pt = 'changedTouches' in e ? e.changedTouches[0] : e
    if (!pt || !wrap.current) return
    const r = getWrapRect()
    setMenu({ x: pt.clientX - r.left, y: pt.clientY - r.top, world: toWorld(pt.clientX, pt.clientY), from: st.fromNode.id, port: portOf(st.fromHandle?.id) })
  }, [getWrapRect, toWorld])

  const onNodeClick = useCallback((_: unknown, n: Node) => {
    const s = store.getState()
    if (s.mode !== 'link' || readOnly || !boardRef.current.cards[n.id]) return
    if (!linkFrom.current) {
      linkFrom.current = n.id
      s.set({ selection: [n.id] })
    } else if (linkFrom.current !== n.id) {
      addLink(doc, { from: linkFrom.current, to: n.id })
      undo.stopCapturing()
      linkFrom.current = null
      s.set({ selection: [] })
    }
  }, [doc, readOnly, store, undo])
  const onPaneClick = useCallback(() => {
    const kind = lastKind.current
    // A Pencil tap is a tap only where the Pencil is a pointer (hand, link); elsewhere it was ink.
    if ((kind === 'pen' && !penPoints(store.getState().mode)) || suppressClick.current) {
      suppressClick.current = false
      return
    }
    const s = store.getState()
    setMenu(null)
    linkFrom.current = null
    s.set({ entered: null, selection: [], ...(s.mode === 'link' ? { mode: 'idle' } : {}) })
    setInkSel([])
    setMarkMenu(null)
    propsRef.current.onCanvasTap?.({ pointerType: kind === 'touch' ? 'touch' : 'mouse' })
  }, [store])
  const onSelectionChange = useCallback(({ nodes: ns, edges: es }: { nodes: Node[]; edges: Edge[] }) => {
    // Marks ride in the selection beside nodes and edges (the lasso puts them there); React Flow does not know them.
    const marks = store.getState().selection.filter((id) => boardRef.current.marks[id])
    const next = [...ns.map((n) => n.id), ...es.map((e) => e.id), ...marks]
    const s = store.getState()
    if (next.length === s.selection.length && next.every((id, i) => s.selection[i] === id)) return
    s.set({ selection: next, ...(s.entered && !next.includes(s.entered) ? { entered: null } : {}) })
  }, [store])
  const onNodeDragStart = useCallback((_: unknown, __: Node, ns: Node[]) => {
    for (const n of ns) dragging.current.add(n.id)
  }, [])
  const onNodeDragStop = useCallback((_: unknown, node: Node, ns: Node[]) => {
    const b = boardRef.current
    const dropped = (ns.length ? ns : [node]).map((n) => ({ id: n.id, position: n.position }))
    dragging.current.clear()
    if (readOnly) return
    moveItems(doc, b, dragEnd(b, dropped))
    if (dropped.length === 1 && b.cards[dropped[0]!.id]) raise(doc, dropped[0]!.id)
    undo.stopCapturing()
  }, [doc, readOnly, undo])

  const focusAnimated = useCallback((id: Id) => focus(id, { animate: true }), [focus])
  const markMenuMark = useZustand(live, (s) => (markMenu ? s.board.marks[markMenu.mark] : undefined))
  const cls = ['wb-canvas relative size-full', mode === 'link' && 'link-mode', className].filter(Boolean).join(' ')
  // The pointer's cursor follows the latched tool: React Flow's grab hand only to pan (no ink tool, Space held, a drag).
  const cursor = readOnly || spaceHeld ? undefined : mode === 'draw' ? 'ink' : mode === 'erase' ? 'erase' : undefined
  return (
    <Ctx.Provider value={ctx}>
      <div ref={wrap} className={cls} data-mode={mode} data-cursor={cursor} data-pinch-zoom="exempt">
        <ReactFlow
          nodes={nodes}
          edges={edges}
          nodeTypes={nodeTypesFn()}
          edgeTypes={edgeTypesFn()}
          onNodesChange={onNodesChange}
          onEdgesChange={onEdgesChange}
          onInit={onInit}
          onMoveStart={onMoveStart}
          onMove={onMove}
          onMoveEnd={onMoveEnd}
          onConnect={onConnect}
          onConnectEnd={onConnectEnd}
          onNodeClick={onNodeClick}
          onPaneClick={onPaneClick}
          onSelectionChange={onSelectionChange}
          onNodeDragStart={onNodeDragStart}
          onNodeDragStop={onNodeDragStop}
          // Present: pan and zoom only — nothing selects, drags or links.
          nodesDraggable={!readOnly && !present}
          nodesConnectable={!readOnly && !present}
          elementsSelectable={!present}
          connectionMode={ConnectionMode.Loose}
          // A plain drag pans (on a card's body too, unless selected: binding `dragHandle`); the select and frame tools
          // keep their drag, and the middle button pans in every tool.
          panOnDrag={mode !== 'select' && mode !== 'frame' ? true : PAN_ON_DRAG_MIDDLE}
          // With an ink tool the mouse drag draws: a two-finger trackpad scroll pans instead of zooming (pinch, ⌘-scroll zoom).
          panOnScroll={mode === 'draw' || mode === 'erase'}
          selectionOnDrag={mode === 'select'}
          selectionMode={SelectionMode.Partial}
          panActivationKeyCode="Space"
          zoomOnDoubleClick={false}
          deleteKeyCode={null}
          // Keep false: React Flow culls at the exact viewport edge and would unmount live cards inside lod's 1.5× reach;
          // off-reach non-live cards instead collapse to a lightweight shell in CardNode.
          onlyRenderVisibleElements={false}
          minZoom={0.1}
          maxZoom={4}
          fitView={hasCards}
          fitViewOptions={FIT_VIEW_OPTIONS}
          proOptions={PRO_OPTIONS}
          forceColorMode={dark ? 'dark' : 'light'}
          aria-label="Whiteboard canvas"
        >
          {bg === 'dots' && <Background variant={BackgroundVariant.Dots} gap={22} size={1.4} color={BG_DOTS_COLOR} />}
          {bg === 'grid' && <Background variant={BackgroundVariant.Lines} gap={44} color={BG_GRID_COLOR} />}
          <ViewportPortal>
            <FreeInk />
            {inkSel.length > 0 && !present && <InkSelection ids={inkSel} />}
          </ViewportPortal>
          {clusterOpen && !present && (
            <Panel position="top-left" className="wb-attribution">
              <a href="https://reactflow.dev" target="_blank" rel="noreferrer">
                React Flow
              </a>
            </Panel>
          )}
          {anchored && anchored.length > 0 && !present && <Anchored items={anchored} size={size} right={clusterOpen ? 94 : 24} />}
        </ReactFlow>
        <canvas ref={wetCanvas} className="wb-wet" aria-hidden />
        <div ref={hoverDot} className="wb-hover" data-hover-preview="" hidden aria-hidden />
        {rubber && <RubberBand r={rubber} />}
        {lasso && <LassoPath pts={lasso.pts} />}
        {!present && <Offscreen width={size.w} height={size.h} onGo={focusAnimated} />}
        {markMenu && !present && markMenuMark && (
          <Menu x={markMenu.x} y={markMenu.y}>
            {markMenuMark.state === 'pinned' ? (
              <button type="button" onClick={() => { pinMark(doc, markMenu.mark, false); undo.stopCapturing(); setMarkMenu(null) }}>
                Unpin mark
              </button>
            ) : (
              <button type="button" onClick={() => { pinMark(doc, markMenu.mark, true); undo.stopCapturing(); setMarkMenu(null) }}>
                Pin mark as an annotation
              </button>
            )}
            <button type="button" onClick={() => setMarkMenu(null)}>
              Cancel
            </button>
          </Menu>
        )}
        {!readOnly && !present && (inkSel.length > 0 || selection.length > 1) && (
          <SelectionBar
            selection={selection}
            ink={inkSel}
            onDim={(tag) => { dim(doc, selection.filter((id) => boardRef.current.cards[id]), tag); undo.stopCapturing() }}
            onPin={(pinned) => { for (const id of selection) if (boardRef.current.marks[id]) pinMark(doc, id, pinned); undo.stopCapturing() }}
            onDelete={deleteSelection}
            onClear={() => { store.getState().set({ selection: [] }); setInkSel([]) }}
          />
        )}
        {menu && !present && (
          <Menu x={menu.x} y={menu.y}>
            <button
              type="button"
              onClick={() => {
                const id = addCard(doc, { kind: 'sticky', title: 'Sticky', x: Math.round(menu.world.x - STICKY.w / 2), y: Math.round(menu.world.y - STICKY.h / 2), ...STICKY, source: { t: 'sticky', text: '' } })
                addLink(doc, { from: menu.from, to: id, from_port: menu.port })
                undo.stopCapturing()
                setMenu(null)
                store.getState().set({ selection: [id], entered: id })
              }}
            >
              New sticky linked here
            </button>
            <button type="button" onClick={() => setMenu(null)}>
              Cancel
            </button>
          </Menu>
        )}
      </div>
    </Ctx.Provider>
  )
}

function RubberBand({ r }: { r: Rubber }) {
  const { x, y, zoom } = useViewport()
  const left = Math.min(r.x0, r.x1) * zoom + x
  const top = Math.min(r.y0, r.y1) * zoom + y
  return <div className="wb-rubber" style={{ left, top, width: Math.abs(r.x1 - r.x0) * zoom, height: Math.abs(r.y1 - r.y0) * zoom }} />
}

function Menu({ x, y, children }: { x: number; y: number; children: ReactNode }) {
  return (
    <div className="wb-menu" style={{ left: x, top: y }}>
      <div className="wb-tools" role="menu">
        {children}
      </div>
    </div>
  )
}

const Canvas = memo(
  forwardRef<WhiteboardCanvasHandle, WhiteboardCanvasProps>(function Canvas(props, ref) {
    return (
      <ReactFlowProvider>
        <Inner {...props} handle={ref} />
      </ReactFlowProvider>
    )
  }),
)

export default Canvas
