// §8.5 card chrome: title bar (title + kind), stacked edge and the `v2 of 3` scrubber, dimmed + tag chip, placeholder
// shimmer, selected outline + four handles, entered border; a shield over every live body until the card is entered.
import { Handle, NodeResizer, NodeToolbar, Position, type Node, type NodeProps } from '@xyflow/react'
import { useNavigate, useRouter } from '@tanstack/react-router'
import { ChevronLeft, ChevronRight, ExternalLink, EyeOff, Eye, Archive, Maximize2, PanelRight, Pin, PinOff, RefreshCw, RotateCcw } from 'lucide-react'
import { lazy, memo, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { openViewFromCard } from '@/components/tiles/open'
import { useStore as useZustand } from 'zustand'
import { CardBoundary, Chip, hostOf, KIND_NAME, LiveBody, Snapshot } from './cards/bodies'
import { pageViewport } from './cards/PageCard'
import { useWebPreview, WebFavicon } from './cards/WebCard'
import { useBoardCard, useCanvas, useCardCulled, useCardLod, useIsAnchored, useIsSpot } from './context'
import type { Lod } from './lod'
import { LOCAL, OWNER, versionOf, type Card } from './model'
import { archive, dim, patchCard, restore } from './ops'
import { IN_PLACE } from './ops'
import { CardInk } from './InkLayer'
import { toAbsolute, type CardNodeData } from './binding'
import { headerOf, isBare } from './send'
import { applyFit, fitSize, fitsContent, measureBody } from './fit'
import { hidesOverflow, scrollChain, wheelRoute, ZOOM_SURFACE } from './scroll'
import { useResizeEnd } from './resize'
import { viewCardPath } from '../view-card'
import { deckRoutePath } from '@/components/decks/types'
import { resolveTargetProject } from '@/lib/cross-space'
import { inLens, MAIN_ID } from '@/lib/lens'
import { openTaskPane, taskOf } from '../task-cards'

// Lazy: the task card's tools pull the task store and its queries.
const TaskTools = lazy(() => import('./cards/TaskCard').then((m) => ({ default: m.TaskTools })))
/** A press that moves less than this (screen px) before it lifts is a click: on a task card's body, it opens the task. */
const CLICK_SLOP = 6

export type CardNodeType = Node<CardNodeData, 'card'>

const PORTS = [
  ['top', Position.Top],
  ['right', Position.Right],
  ['bottom', Position.Bottom],
  ['left', Position.Left],
] as const

function Scrubber({ card }: { card: Card }) {
  const { store } = useCanvas()
  const shown = useZustand(store, (s) => s.scrub[card.id]) ?? card.versions.length
  const n = card.versions.length
  const go = (v: number) => {
    const scrub = { ...store.getState().scrub }
    if (v >= n) delete scrub[card.id]
    else scrub[card.id] = v
    store.getState().set({ scrub })
  }
  return (
    <div className="wb-scrub nodrag nopan" role="group" aria-label="Versions">
      <button type="button" aria-label="Previous version" disabled={shown <= 1} onClick={() => go(shown - 1)}>
        <ChevronLeft className="size-3.5" />
      </button>
      <span>
        v{shown} of {n}
      </span>
      <button type="button" aria-label="Next version" disabled={shown >= n} onClick={() => go(shown + 1)}>
        <ChevronRight className="size-3.5" />
      </button>
    </div>
  )
}

/** A view card's route in a pane (on a phone: the route itself). Only view cards mount it: it needs the app router. */
function OpenInPane({ path, title }: { path: string; title: string }) {
  const navigate = useNavigate()
  return (
    <button type="button" onClick={() => openViewFromCard({ path, title: title || undefined }, { navigate: (href) => void navigate({ href }) })}>
      <PanelRight className="size-4" /> Open in pane
    </button>
  )
}

function Toolbar({ card, refreshPreview, fitNow, resetView }: { card: Card; refreshPreview: (() => void) | null; fitNow: (() => void) | null; resetView: (() => void) | null }) {
  const { doc, open, stopCapturing, readOnly } = useCanvas()
  const [tagging, setTagging] = useState(false)
  const [tag, setTag] = useState('')
  const source = card.kind === 'view' || card.kind === 'deck' ? versionOf(card)?.source : undefined
  const panePath =
    source?.t === 'view'
      ? viewCardPath(source.path)
      : source?.t === 'deck'
        ? deckRoutePath(source.deck, source.section, source.snapshot_id)
        : null
  const archiveLabel =
    card.kind === 'task'
      ? 'Remove from board (the task stays)'
      : card.kind === 'deck'
        ? 'Remove from board (the deck stays)'
        : 'Archive'
  if (tagging) {
    return (
      <form
        className="wb-tools nodrag nopan"
        onSubmit={(e) => {
          e.preventDefault()
          dim(doc, [card.id], tag)
          stopCapturing()
          setTagging(false)
          setTag('')
        }}
      >
        <input autoFocus aria-label="Why is it dimmed?" placeholder="Why? (shown under the card)" value={tag} maxLength={120} onChange={(e) => setTag(e.target.value)} onKeyDown={(e) => e.stopPropagation()} />
        <button type="submit">Dim</button>
        <button type="button" onClick={() => setTagging(false)}>
          Cancel
        </button>
      </form>
    )
  }
  return (
    <div className="wb-tools nodrag nopan" role="toolbar" aria-label={`${card.title || 'Card'} actions`}>
      <button type="button" onClick={() => open(card.id)}>
        <ExternalLink className="size-4" /> Open
      </button>
      {panePath && <OpenInPane path={panePath} title={card.title} />}
      {card.kind === 'task' && (
        <Suspense fallback={null}>
          <TaskTools card={card} />
        </Suspense>
      )}
      {refreshPreview && (
        <button type="button" aria-label="Refresh preview" onClick={refreshPreview}>
          <RefreshCw className="size-4" />
        </button>
      )}
      {resetView && (
        <button type="button" aria-label="Reset view" title="Reset the diagram's view (fit)" onClick={resetView}>
          <RotateCcw className="size-4" />
        </button>
      )}
      {!readOnly && fitNow && (
        <button type="button" aria-label="Fit to content" title="Fit to content" onClick={fitNow}>
          <Maximize2 className="size-4" />
        </button>
      )}
      {!readOnly && (
        <>
          <span className="sep" />
          {card.state === 'dimmed' ? (
            <button type="button" aria-label="Undim" onClick={() => { restore(doc, [card.id]); stopCapturing() }}>
              <Eye className="size-4" />
            </button>
          ) : (
            <button type="button" aria-label="Dim with a reason" onClick={() => setTagging(true)}>
              <EyeOff className="size-4" />
            </button>
          )}
          {card.kind === 'page' && (
            <button
              type="button"
              aria-label={card.pin ? 'Unpin live' : 'Pin live (never demoted to its snapshot; demotion loses the page state)'}
              aria-pressed={card.pin === true}
              onClick={() => { patchCard(doc, card.id, { pin: card.pin ? undefined : true }); stopCapturing() }}
            >
              {card.pin ? <PinOff className="size-4" /> : <Pin className="size-4" />}
            </button>
          )}
          <button
            type="button"
            aria-label={archiveLabel}
            title={card.kind === 'task' || card.kind === 'deck' ? archiveLabel : undefined}
            onClick={() => { archive(doc, [card.id]); stopCapturing() }}
          >
            <Archive className="size-4" />
          </button>
        </>
      )}
    </div>
  )
}

function WebCardToolbarRefresh({ card, onReady }: { card: Card; onReady(fn: (() => void) | null): void }) {
  const refresh = useWebPreview(card)
  useEffect(() => {
    onReady(refresh)
    return () => onReady(null)
  }, [refresh, onReady])
  return null
}

/** Lightweight chip card for zoomed-out non-selected cards: identical visual chrome, chip body, ink, and double-click
 *  entry, without mounting Router, ResizeObserver, wheel listeners, fit timers, or resize hooks on hundreds of cards. */
function CardChip({ card, hovered, lastTap }: { card: Card; hovered: boolean; lastTap: React.MutableRefObject<number> }) {
  const { readOnly, enter, activeLens } = useCanvas()
  const bare = isBare(card)
  const versioned = !IN_PLACE.includes(card.kind)
  const stacked = versioned && card.versions.length > 1
  const outOfSpace = (() => {
    if (activeLens.id === MAIN_ID) return false
    const source = versionOf(card)?.source
    const ref = sourceProject(source)
    return ref !== undefined && !inLens(activeLens, ref)
  })()
  const cls = [
    'wb-card',
    card.kind === 'sticky' && 'sticky',
    bare && 'bare',
    stacked && 'stacked',
    card.state === 'dimmed' && 'dimmed',
    hovered && 'hover',
  ].filter(Boolean).join(' ')
  return (
    <>
      <div className={cls} data-card={card.id} aria-label={`${KIND_NAME[card.kind]}: ${card.title}`}>
        {bare ? (
          card.title && <div className="wb-caption">{card.title}</div>
        ) : (
          <div className="wb-head">
            <span className="wb-title">{card.title || 'Untitled'}</span>
            {outOfSpace && (
              <span
                className="shrink-0 rounded-md border border-border-subtle bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary"
                title={`Outside ${activeLens.name}`}
                data-testid="out-of-space-badge"
              >
                {sourceProject(versionOf(card)?.source) ?? 'Unfiled'}
              </span>
            )}
            <span className="wb-kind">
              {KIND_NAME[card.kind]}
              {versioned && card.versions.length > 0 ? ` · v${card.versions.length}` : ''}
            </span>
          </div>
        )}
        <div
          className="wb-clip"
          data-body
          onPointerUp={(e) => {
            if (e.pointerType === 'pen' || (readOnly && card.kind === 'sticky')) return
            if (e.timeStamp - lastTap.current < 320) {
              lastTap.current = 0
              enter(card.id)
            } else lastTap.current = e.timeStamp
          }}
        >
          <Chip card={card} />
        </div>
        <CardInk card={card} />
        {stacked && <Scrubber card={card} />}
        {card.state === 'dimmed' && card.tag && <div className="wb-tag">{card.tag}</div>}
      </div>
      {PORTS.map(([name, pos]) => (
        <Handle key={name} id={`s-${name}`} type="source" position={pos} className="wb-handle" isConnectable={!readOnly} />
      ))}
    </>
  )
}

function sourceProject(source: ReturnType<typeof versionOf> extends infer V ? (V extends { source: infer S } ? S | undefined : never) : never): string | null | undefined {
  if (!source) return undefined
  switch (source.t) {
    case 'note':
      return resolveTargetProject('note', source.doc)
    case 'task':
      return resolveTargetProject('task', source.task)
    case 'deck':
      return resolveTargetProject('deck', source.deck)
    case 'session':
      return resolveTargetProject('session', source.session)
    case 'page':
      return resolveTargetProject('artifact', source.call_id) ?? resolveTargetProject('session', source.session)
    case 'diff':
    case 'terminal':
      return resolveTargetProject('session', source.session)
    case 'image':
      return source.call_id
        ? resolveTargetProject('artifact', source.call_id)
        : source.session
          ? resolveTargetProject('session', source.session)
          : undefined
    default:
      return undefined
  }
}

export const CardNode = memo(function CardNode({ data, selected }: NodeProps<CardNodeType>) {
  const card = useBoardCard(data.card.id) ?? data.card
  const { store, readOnly } = useCanvas()
  const lastTap = useRef(0)
  const entered = useZustand(store, (s) => s.entered === card.id)
  const hovered = useZustand(store, (s) => s.hover === card.id)
  const level = useCardLod(card.id)
  const isSpot = useIsSpot(card.id)
  const isAnchored = useIsAnchored(card.id)
  const isCulled = useCardCulled(card.id)
  const bare = isBare(card)
  // Off-reach non-live cards render a lightweight shell (frame + title + handles only — no body, ResizeObserver, or snapshot image).
  if (isCulled && level !== 'live' && !entered && !selected && !isSpot && !isAnchored && !card.fit && card.placeholder === undefined) {
    const cls = ['wb-card', card.kind === 'sticky' && 'sticky', bare && 'bare', card.state === 'dimmed' && 'dimmed', hovered && 'hover'].filter(Boolean).join(' ')
    return (
      <>
        <div className={cls} data-card={card.id} data-culled="" aria-label={`${KIND_NAME[card.kind]}: ${card.title}`}>
          {bare ? (
            card.title && <div className="wb-caption">{card.title}</div>
          ) : (
            <div className="wb-head">
              <span className="wb-title">{card.title || 'Untitled'}</span>
              <span className="wb-kind">{KIND_NAME[card.kind]}</span>
            </div>
          )}
        </div>
        {PORTS.map(([name, pos]) => (
          <Handle key={name} id={`s-${name}`} type="source" position={pos} className="wb-handle" isConnectable={!readOnly} />
        ))}
      </>
    )
  }
  // Zoomed-out chip cards (<60 px) skip heavy live/editor/resizer hooks while keeping identical chip visuals and double-click entry.
  if (
    level === 'chip' &&
    !entered &&
    !selected &&
    !isSpot &&
    !card.fit &&
    card.placeholder === undefined &&
    card.kind !== 'web' &&
    card.kind !== 'task'
  ) {
    return <CardChip card={card} hovered={hovered} lastTap={lastTap} />
  }
  return <CardFull card={card} selected={!!selected} level={level} entered={entered} hovered={hovered} isSpot={isSpot} lastTap={lastTap} />
})

function CardFull({
  card,
  selected,
  level,
  entered,
  hovered,
  isSpot,
  lastTap,
}: {
  card: Card
  selected: boolean
  level: Lod
  entered: boolean
  hovered: boolean
  isSpot: boolean
  lastTap: React.MutableRefObject<number>
}) {
  const { store, readOnly, enter, doc, stopCapturing, getBoard, activeLens } = useCanvas()
  // Hand (and Present, which locks it) pans: no card chrome there, a click-selected card included.
  const hand = useZustand(store, (s) => s.mode === 'hand')
  const scrub = useZustand(store, (s) => s.scrub[card.id])
  const source = versionOf(card, scrub)?.source
  const web = source?.t === 'web' ? source.url : null
  const [refreshPreview, setRefreshPreview] = useState<(() => void) | null>(null)
  const setRefreshStable = useCallback((fn: (() => void) | null) => setRefreshPreview(() => fn), [])
  // A task card's body: a click (no drag: a drag there pans the board) opens the task in a pane.
  const router = useRouter({ warn: false })
  const press = useRef<{ x: number; y: number } | null>(null)
  const task = taskOf(card)
  const versioned = !IN_PLACE.includes(card.kind)
  const stacked = versioned && card.versions.length > 1
  const placeholder = card.placeholder !== undefined
  // A diagram is just the diagram: no title bar; its title (if any) is a small caption on hover or selection.
  const bare = isBare(card)
  const live = (level === 'live' || entered) && !placeholder

  // Size to content (fit.ts): a card with `fit` pending is measured once its live body settles (the same size three
  // reads in a row, 250 ms apart; given up after 10 s), then sized. Pages size to their device viewport.
  const fitBox = useRef<HTMLDivElement>(null)
  const latest = useRef({ card, live })
  latest.current = { card, live }
  const naturalOf = useCallback((): { w: number; h: number } | null => {
    const { card: c, live: l } = latest.current
    const b = getBoard()
    if (c.kind === 'page') return pageViewport(c, c.frame ? b.frames[c.frame]?.preset : undefined)
    return l && fitBox.current ? measureBody(fitBox.current) : null
  }, [getBoard])
  const canFit = fitsContent(card)
  useEffect(() => {
    if (!card.fit || !canFit || readOnly || !live) return
    const t0 = performance.now()
    let last = ''
    let same = 0
    const timer = setInterval(() => {
      const n = naturalOf()
      if (performance.now() - t0 > 10_000) clearInterval(timer)
      if (!n) return
      const k = `${n.w}×${n.h}`
      same = k === last ? same + 1 : 0
      last = k
      if (same < 2) return
      clearInterval(timer)
      const { card: c } = latest.current
      applyFit(doc, getBoard(), c.id, fitSize(n, headerOf(c)), LOCAL, false)
    }, 250)
    return () => clearInterval(timer)
  }, [card.fit, canFit, readOnly, live, doc, getBoard, naturalOf])
  const fitNow = canFit
    ? () => {
        const n = naturalOf()
        if (n) applyFit(doc, getBoard(), card.id, fitSize(n, headerOf(card)), OWNER, true)
        else patchCard(doc, card.id, { fit: true, sized: undefined }) // not live here: sized when it next renders
        stopCapturing()
      }
    : null

  // Wheel and pinch over the body (scroll.ts `wheelRoute`): only entered cards can ever consume wheel events.
  const clip = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const el = clip.current
    if (!el || !entered) return
    const onWheel = (e: WheelEvent) => {
      if (!(e.target instanceof Element)) return
      const zoomSurface = e.target.closest(ZOOM_SURFACE) !== null
      const chain = scrollChain(e.target, el.parentElement ?? el)
      if (wheelRoute(true, { zoomSurface, pinch: e.ctrlKey, chain, dx: e.deltaX, dy: e.deltaY }) === 'inner') e.stopPropagation()
    }
    el.addEventListener('wheel', onWheel, { passive: true })
    return () => el.removeEventListener('wheel', onWheel)
  }, [entered])
  // A diagram's inner pan/zoom is never kept on the board: it starts fitted, and leaving the card or "Reset view"
  // remounts it fitted (its double-click/tap also fits, inside DiagramFrame).
  const [viewEpoch, setViewEpoch] = useState(0)
  const wasEntered = useRef(entered)
  useEffect(() => {
    if (wasEntered.current && !entered && card.kind === 'diagram') setViewEpoch((n) => n + 1)
    wasEntered.current = entered
  }, [entered, card.kind])
  const resetView = card.kind === 'diagram' && live ? () => setViewEpoch((n) => n + 1) : null
  // A live body that hides content behind a scroll shows a fade and a "scroll ↓" hint until the card is entered.
  const [more, setMore] = useState(false)
  const checkMoreRef = useRef<(() => void) | null>(null)
  useEffect(() => {
    const el = fitBox.current
    if (!el || entered || !live) {
      checkMoreRef.current = null
      setMore((m) => (m ? false : m))
      return
    }
    let raf = 0
    const check = () => {
      cancelAnimationFrame(raf)
      raf = requestAnimationFrame(() => setMore((prev) => {
        const next = hidesOverflow(el)
        return prev === next ? prev : next
      }))
    }
    checkMoreRef.current = check
    const t = setTimeout(check, 600)
    const ro = new ResizeObserver(check)
    ro.observe(el)
    return () => {
      checkMoreRef.current = null
      clearTimeout(t)
      cancelAnimationFrame(raf)
      ro.disconnect()
    }
  }, [entered, live])
  const firstSource = useRef(true)
  useEffect(() => {
    if (firstSource.current) {
      firstSource.current = false
      return
    }
    checkMoreRef.current?.()
  }, [source])

  const cls = [
    'wb-card',
    card.kind === 'sticky' && 'sticky',
    bare && 'bare',
    stacked && 'stacked',
    card.state === 'dimmed' && 'dimmed',
    placeholder && 'placeholder',
    selected && !entered && 'selected',
    entered && 'entered',
    isSpot && 'spot',
    hovered && 'hover',
  ].filter(Boolean).join(' ')
  const onResizeEnd = useResizeEnd((_, p) => {
    const at = toAbsolute(getBoard(), card.id, { x: p.x, y: p.y })
    // The owner sized it: never sized to content on its own again (its toolbar's "Fit to content" still does).
    patchCard(doc, card.id, { x: Math.round(at.x), y: Math.round(at.y), w: Math.round(p.width), h: Math.round(p.height), sized: true })
    stopCapturing()
  })

  const referencedProject = activeLens.id === MAIN_ID ? undefined : sourceProject(source)
  const outOfSpace =
    activeLens.id !== MAIN_ID &&
    referencedProject !== undefined &&
    !inLens(activeLens, referencedProject)

  return (
    <>
      {card.kind === 'web' && <WebCardToolbarRefresh card={card} onReady={setRefreshStable} />}
      {selected && !readOnly && !entered && !hand && (
        <NodeResizer
          minWidth={80}
          minHeight={60}
          color="var(--fg-accent)"
          lineStyle={{ borderColor: 'transparent' }}
          onResizeEnd={onResizeEnd}
        />
      )}
      {selected && !entered && !hand && (
        <NodeToolbar position={Position.Top} offset={14}>
          <Toolbar card={card} refreshPreview={refreshPreview} fitNow={fitNow} resetView={resetView} />
        </NodeToolbar>
      )}
      <div className={cls} data-card={card.id} aria-label={`${KIND_NAME[card.kind]}: ${card.title}`}>
        {bare ? (
          card.title && <div className="wb-caption">{card.title}</div>
        ) : (
          <div className="wb-head">
            {web !== null && <WebFavicon url={web} />}
            <span className="wb-title">{card.title || 'Untitled'}</span>
            {outOfSpace && (
              <span
                className="shrink-0 rounded-md border border-border-subtle bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary"
                title={`Outside ${activeLens.name}`}
                data-testid="out-of-space-badge"
              >
                {referencedProject ?? 'Unfiled'}
              </span>
            )}
            <span className="wb-kind">
              {web !== null ? hostOf(web) : KIND_NAME[card.kind]}
              {versioned && card.versions.length > 0 ? ` · v${scrub ?? card.versions.length}` : ''}
            </span>
          </div>
        )}
        <div
          ref={clip}
          // Entered, a drag inside the body is the content's (scroll, select), not a board pan.
          className={entered ? 'wb-clip nopan' : 'wb-clip'}
          data-body
          onPointerDown={(e) => {
            press.current = { x: e.clientX, y: e.clientY }
          }}
          onPointerUp={(e) => {
            const p = press.current
            press.current = null
            if (task && !entered && e.pointerType !== 'pen' && p && Math.hypot(e.clientX - p.x, e.clientY - p.y) < CLICK_SLOP) {
              const mode = store.getState().mode
              if (mode === 'idle' || mode === 'hand') openTaskPane(task, card.title, router ? (href) => void router.navigate({ href }) : undefined)
              return
            }
            // Double-tap (finger) or double-click enters the card; a pen never reaches here (the ink filter takes it).
            if (entered || placeholder || e.pointerType === 'pen' || (readOnly && card.kind === 'sticky')) return
            if (e.timeStamp - lastTap.current < 320) {
              lastTap.current = 0
              enter(card.id)
            } else lastTap.current = e.timeStamp
          }}
        >
          {placeholder ? (
            <div className="wb-shimmer">{card.placeholder || 'building…'}</div>
          ) : live ? (
            // Content past the biggest fitted size renders at 1/scale and is scaled down whole (fit.ts), never cropped.
            <div
              ref={fitBox}
              className="absolute top-0 left-0 size-full origin-top-left"
              // Not entered, the body takes no pointer: the shield and the board get every press, wheel and pinch.
              style={{
                pointerEvents: entered ? undefined : 'none',
                ...(card.scale ? { width: `${100 / card.scale}%`, height: `${100 / card.scale}%`, transform: `scale(${card.scale})` } : {}),
              }}
            >
              <CardBoundary key={viewEpoch} card={card}>
                <LiveBody card={card} source={source} editing={entered} />
              </CardBoundary>
            </div>
          ) : level === 'snapshot' && !scrub ? (
            <Snapshot card={card} />
          ) : (
            <Chip card={card} />
          )}
          {!entered && level === 'live' && !placeholder && <div className="wb-shield" />}
          {more && !entered && (
            <div className="wb-more" aria-hidden>
              <span>scroll ↓</span>
            </div>
          )}
        </div>
        <CardInk card={card} />
        {stacked && <Scrubber card={card} />}
        {card.state === 'dimmed' && card.tag && <div className="wb-tag">{card.tag}</div>}
      </div>
      {/* ConnectionMode.Loose: every handle is a source and a target; ids are `s-<port>`. */}
      {PORTS.map(([name, pos]) => (
        <Handle key={name} id={`s-${name}`} type="source" position={pos} className="wb-handle" isConnectable={!readOnly} />
      ))}
    </>
  )
}
