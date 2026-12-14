import { Copy, FileDown, ImageDown, type LucideIcon, Maximize2, RotateCcw, X } from 'lucide-react'
import { type PointerEvent as ReactPointerEvent, type ReactNode, useContext, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { notify as toast } from '@/lib/notify'
import { useTileHost } from '@/components/tiles/host'
import { openDiagramTile } from '@/components/tiles/open'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogTitle } from '@/components/ui/dialog'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { rasterize, standalone } from '@/lib/diagram-export'
import { isApple } from '@/lib/chord'
import { diagramTokens } from '@/lib/diagram-theme'
import { isLocal, saveBlob } from '@/lib/files'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { container } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { useSnapshot } from '@/lib/snapshot-mode'
import { subscribeDark } from '@/lib/theme'
import { cn } from '@/lib/utils'
import { useEngines } from '@/link/engines'
import { Reserve } from './Reserve'
import { useScopedDisclosure } from './disclosure'
import { FenceContext } from './surface/FenceContext'
import { useBare } from './surface/bare'
import { useScrollZoomNeedsModifier } from './surface/scroll-zoom'

// Design 30 §8.3, 65 §3.4: the frame every diagram card shares — pan/zoom surface, hover toolbar (Copy PNG · Save PNG… ·
// Save SVG… · Fullscreen) and the fullscreen dialog (a `diagram` tile in a tiling chat pane, `kinds/diagram`). The content
// is either an svg markup string (mermaid, injected as HTML) or React children that render an `<svg>` (Graph); export
// reads whichever is mounted.

export type View = { x: number; y: number; s: number }
export const HOME: View = { x: 0, y: 0, s: 1 }
const MIN = 0.25
const MAX = 8

/** `view` zoomed by `k` about the surface point `p`: the content under `p` stays under `p` (`t' = p − (p − t)·k`). */
function zoomAt(view: View, p: { x: number; y: number }, k: number): View {
  const s = Math.min(MAX, Math.max(MIN, view.s * k))
  k = s / view.s
  return { s, x: p.x - (p.x - view.x) * k, y: p.y - (p.y - view.y) * k }
}

/** What a frame draws: mermaid's sanitised markup, or a React-rendered svg. */
type Content = { svg: string; children?: undefined } | { svg?: undefined; children: ReactNode }

/** The zoom gesture as the platform spells it, for the surface's label: ⌘ on Apple, Ctrl elsewhere. */
const zoomGesture = (): string => (typeof navigator !== 'undefined' && isApple() ? '⌘+scroll' : 'Ctrl+scroll')

/**
 * Pan/zoom surface (30 §8.3): wheel zooms about the cursor, one pointer drags, two pointers pinch about their
 * midpoint (pointer events, so the same code serves mouse, trackpad and fingers), double-click goes home.
 * The content box is the surface's own box with `transform-origin: 0 0`, so surface coordinates are content
 * coordinates at `HOME`. `fill` sizes the svg to the surface (fullscreen); inline it keeps its natural height.
 * `wheelZoom` is the owner's 2026-12-11 rule for the session view: read there, a plain wheel scrolls the transcript
 * and only the platform's zoom gesture (or a pinch) zooms the diagram; every other host keeps `always`.
 */
export function Surface({
  content,
  view,
  onView,
  fill,
  contentRef,
  wheelZoom = 'always',
}: {
  content: Content
  view: View
  onView: (f: (v: View) => View) => void
  fill?: boolean
  contentRef?: React.RefObject<HTMLDivElement | null>
  /** `always`: any wheel over the surface zooms it (a tile, a popped window, a whiteboard card, fullscreen, an artifact
   * view). `modifier`: only ⌘+scroll on Apple / Ctrl+scroll elsewhere zooms; a plain wheel scrolls the page. A trackpad
   * pinch arrives as a wheel with `ctrlKey`, so it zooms under both — fingers on a touch screen pinch through the
   * pointer handlers either way. */
  wheelZoom?: 'always' | 'modifier'
}) {
  const ref = useRef<HTMLDivElement>(null)
  /** Active pointers by id, in surface coordinates. */
  const pointers = useRef(new Map<number, { x: number; y: number }>())
  /** Last single-pointer down, for the double-tap reset (pointer capture swallows `dblclick`; iOS never sends one). */
  const lastDown = useRef({ t: 0, x: 0, y: 0 })
  const local = (e: { clientX: number; clientY: number }) => {
    const r = ref.current!.getBoundingClientRect()
    return { x: e.clientX - r.left, y: e.clientY - r.top }
  }
  const centroid = () => {
    const pts = [...pointers.current.values()]
    const c = { x: 0, y: 0, d: 0 }
    for (const p of pts) {
      c.x += p.x / pts.length
      c.y += p.y / pts.length
    }
    if (pts.length === 2) c.d = Math.hypot(pts[0]!.x - pts[1]!.x, pts[0]!.y - pts[1]!.y)
    return c
  }

  useEffect(() => {
    const el = ref.current!
    const wheel = (e: WheelEvent) => {
      // A plain wheel over a diagram in the session view belongs to the transcript (owner, 2026-12-11): let it bubble
      // and scroll. The zoom gesture — ⌘ on Apple, Ctrl elsewhere, which is also what a trackpad pinch sends — zooms.
      if (wheelZoom === 'modifier' && !e.ctrlKey && !e.metaKey) return
      e.preventDefault()
      const dy = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaY
      onView((v) => zoomAt(v, local(e), Math.exp(-dy * 0.0025)))
    }
    // Two fingers on the diagram must not zoom the page (the viewport is not scale-locked, index.html).
    const touch = (e: TouchEvent) => e.touches.length > 1 && e.preventDefault()
    el.addEventListener('wheel', wheel, { passive: false })
    el.addEventListener('touchmove', touch, { passive: false })
    return () => {
      el.removeEventListener('wheel', wheel)
      el.removeEventListener('touchmove', touch)
    }
  }, [onView, wheelZoom])

  const down = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    e.currentTarget.setPointerCapture(e.pointerId)
    const p = local(e)
    pointers.current.set(e.pointerId, p)
    const prev = lastDown.current
    lastDown.current = pointers.current.size === 1 ? { t: e.timeStamp, ...p } : { t: 0, x: 0, y: 0 }
    if (e.timeStamp - prev.t < 350 && Math.hypot(p.x - prev.x, p.y - prev.y) < 24) onView(() => HOME)
  }
  const move = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!pointers.current.has(e.pointerId)) return
    const before = centroid()
    pointers.current.set(e.pointerId, local(e))
    const after = centroid()
    const k = before.d > 0 && after.d > 0 ? after.d / before.d : 1
    onView((v) => zoomAt({ ...v, x: v.x + after.x - before.x, y: v.y + after.y - before.y }, after, k))
  }
  const up = (e: ReactPointerEvent<HTMLDivElement>) => pointers.current.delete(e.pointerId)

  const className = cn('flex w-full items-center justify-center [&_svg]:max-w-full', fill ? 'h-full [&_svg]:h-full [&_svg]:w-full' : 'p-2')
  const style = { transform: `translate(${view.x}px, ${view.y}px) scale(${view.s})`, transformOrigin: '0 0' }
  return (
    <div
      ref={ref}
      data-pinch-zoom="exempt"
      data-wheel-zoom={wheelZoom === 'modifier' ? 'modifier' : undefined}
      role="application"
      {...noSidebarSwipe}
      aria-label={
        wheelZoom === 'modifier'
          ? `Diagram; drag to pan, ${zoomGesture()} or pinch to zoom, double-click to reset`
          : 'Diagram; drag to pan, scroll or pinch to zoom, double-click to reset'
      }
      className={cn('relative cursor-grab overflow-hidden select-none active:cursor-grabbing', fill ? 'h-full' : 'min-h-28')}
      style={{ touchAction: 'none' }}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={up}
      onPointerCancel={up}
      onLostPointerCapture={up}
    >
      {content.svg !== undefined ? (
        // Mermaid's output is already DOMPurify'd under `securityLevel: 'strict'` (30 §11).
        <div ref={contentRef} className={className} style={style} dangerouslySetInnerHTML={{ __html: content.svg }} />
      ) : (
        <div ref={contentRef} className={className} style={style}>
          {content.children}
        </div>
      )}
    </div>
  )
}

export function Tool({ icon: Icon, label, onClick, size = 'icon-sm' }: { icon: LucideIcon; label: string; onClick: () => void; size?: 'icon-sm' | 'icon' }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant="ghost" size={size} className="text-fg-secondary" aria-label={label} onClick={onClick}>
          <Icon />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  )
}

const fail = (e: unknown) => toast.error(e instanceof Error ? e.message : String(e))
const defaultBackground = () => diagramTokens().background
const isDark = () => document.documentElement.classList.contains('dark')

/** Copy PNG · Save PNG… · Save SVG… (the latter two only where `saveBlob` has a sink), then `extra`. */
export function Tools({
  markup,
  background = defaultBackground,
  name,
  size,
  extra,
}: {
  markup: () => string
  /** Opaque page colour matching `markup()`; defaults to the live theme's `--background`, read inside the click. */
  background?: string | (() => string)
  name: string
  size?: 'icon-sm' | 'icon'
  extra?: ReactNode
}) {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const resolveBg = () => (typeof background === 'function' ? background() : background) || diagramTokens().background
  const doc = () => standalone(markup(), resolveBg())
  const png = () => rasterize(doc())
  const copy = () =>
    // The blob is promised, not awaited: Safari only honours a write that is still inside the click's user activation.
    navigator.clipboard.write([new ClipboardItem({ 'image/png': png() })]).then(() => toast('Copied PNG'), fail)
  return (
    <>
      <Tool icon={Copy} label="Copy PNG" onClick={copy} size={size} />
      {(container() === 'web' || isLocal(active)) && (
        <>
          <Tool icon={ImageDown} label="Save PNG…" onClick={() => png().then((b) => saveBlob(api, b, name, 'png')).catch(fail)} size={size} />
          <Tool
            icon={FileDown}
            label="Save SVG…"
            onClick={() => saveBlob(api, new Blob([doc().svg], { type: 'image/svg+xml' }), name, 'svg').catch(fail)}
            size={size}
          />
        </>
      )}
      {extra}
    </>
  )
}

/**
 * Full-bleed Radix dialog: it nests under the artifact panel's Sheet (also a Radix modal, which puts
 * `pointer-events: none` on `body`, the reason streamdown's own body portal went dead — see the report),
 * so the layer stack, Esc and focus are handled; no scroll container, so wheel and fingers reach the surface.
 * Controls are `icon` (36 px; 44 px on coarse pointers through the Button variant) and clear the safe areas.
 */
function Fullscreen({
  content,
  markup,
  background,
  name,
  onClose,
}: {
  content: Content
  markup: () => string
  background?: string | (() => string)
  name: string
  onClose: () => void
}) {
  const [view, setView] = useState(HOME)
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        onOpenAutoFocus={(e) => e.preventDefault()}
        className="inset-0 top-0 left-0 block h-full w-full max-w-none translate-x-0 translate-y-0 gap-0 rounded-none border-0 p-0 shadow-none sm:max-w-none"
      >
        <DialogTitle className="sr-only">Diagram</DialogTitle>
        <Surface content={content} view={view} onView={setView} fill />
        <div
          className="absolute flex items-center gap-1 rounded-lg bg-background/80 p-1 backdrop-blur-sm"
          style={{ top: 'calc(0.5rem + var(--safe-top))', right: 'calc(0.5rem + var(--safe-right))' }}
        >
          <Tools
            markup={markup}
            background={background}
            name={name}
            size="icon"
            extra={
              <>
                <Tool icon={RotateCcw} label="Reset view" onClick={() => setView(HOME)} size="icon" />
                <Tool icon={X} label="Close" onClick={onClose} size="icon" />
              </>
            }
          />
        </div>
      </DialogContent>
    </Dialog>
  )
}

/**
 * The diagram card: `label` in the header, the content behind pan/zoom, the toolbar on hover, fullscreen on demand (a
 * tile beside the chat where the layout tiles, which takes the markup as it is now and follows a re-render of it).
 * `svg` is mermaid's markup (`null` while the first render is pending); `children` is a React-rendered `<svg>`
 * (Graph). `background` overrides the live theme background when `svg` was captured under an earlier palette (e.g.
 * mermaid while re-rendering after a theme flip). `name` is the export file stem — a content hash in every caller, so
 * with the fence's entry id it is also the card's remembered-height key (135 §2): the placeholder takes the last
 * measured height while the content renders.
 * `title` is the card's tooltip (a mid-stream error, "JSON repaired").
 * `fill` (the `.mmd` artifact view, 35 §3.2) sizes the card and the diagram to the parent instead of inline height.
 */
export function DiagramFrame({
  svg,
  background,
  children,
  name,
  label,
  title,
  kind,
  fill,
}: {
  svg?: string | null
  background?: string
  children?: ReactNode
  name: string
  label: string
  title?: string
  kind: string
  fill?: boolean
}) {
  const [view, setView] = useState(HOME)
  // ponytail: keyed by `kind` — two same-kind diagrams in one fence share it (both open); an element id would split them.
  const [full, setFull] = useScopedDisclosure(`fullscreen|${kind}`)
  const inline = useRef<HTMLDivElement>(null)
  const { entry } = useContext(FenceContext)
  // 164 D3: a channel picture carries no toolbar; its placeholder tells the snapshot the layout is still pending.
  const snap = useSnapshot()
  // A whiteboard card is the frame: no border, label or inline height of ours; the diagram fills the card.
  const bare = useBare()
  // Read in the session view, an inline diagram leaves a plain wheel to the transcript (owner, 2026-12-11); a `fill` host
  // (the artifact view, a panel) and the fullscreen view keep zooming on any wheel, as a tile or a window does.
  const scrollZoomNeedsModifier = useScrollZoomNeedsModifier()
  fill ||= bare
  const content: Content | null = svg ? { svg } : children ? { children } : null
  /** The markup to export: mermaid's string, or the mounted `<svg>` of the React content. */
  const markup = () => svg ?? inline.current?.querySelector('svg')?.outerHTML ?? ''
  const host = useTileHost()
  const dark = useSyncExternalStore(subscribeDark, isDark, () => false)
  const tileBackground = () => background ?? diagramTokens().background
  // An open tile follows a re-render of the same diagram (a theme switch redraws mermaid and React svgs under the same name).
  useEffect(() => {
    if (!host || !content) return
    const m = markup()
    if (m) openDiagramTile(host, { svg: m, background: tileBackground(), name, label }, true)
  }, [host, svg, background, dark, name, label])
  // An inline block draws straight on the session surface: no card fill, no outline, controls on hover or focus. A `fill`
  // host (a panel, the `.mmd` artifact view) keeps its card to set the canvas apart; a whiteboard card is the frame.
  const flat = !bare && !fill
  return (
    <div
      className={cn('group relative', bare ? 'flex h-full min-h-0 flex-1 flex-col' : fill ? 'flex h-full flex-col rounded-xl border bg-layer-1 p-2' : 'my-4')}
      data-streamdown={kind}
      data-bare={bare || undefined}
      data-flat={flat || undefined}
      title={title}
    >
      {!bare && <div className={cn('flex h-8 items-center font-mono text-xs text-fg-tertiary', !flat && 'px-1')}>{label}</div>}
      {content && !snap && (
        <div
          className={cn(
            'absolute flex items-center gap-0.5 rounded-md opacity-0 backdrop-blur-sm transition-opacity group-hover:opacity-100 focus-within:opacity-100',
            flat ? 'top-0.5 right-0 bg-background/80' : 'top-2 right-2 bg-layer-1/80',
            !bare && 'pointer-coarse:opacity-100',
          )}
        >
          <Tools
            markup={markup}
            background={background}
            name={name}
            extra={
              <Tool
                icon={Maximize2}
                label="Fullscreen"
                onClick={() => (host ? openDiagramTile(host, { svg: markup(), background: tileBackground(), name, label }) : setFull(true))}
              />
            }
          />
        </div>
      )}
      <Reserve id={entry && !fill ? `${entry}/${name}` : null} ready={content !== null} className={bare ? 'min-h-0 flex-1' : fill ? 'min-h-0 flex-1 rounded-md border bg-background' : undefined}>
        {content ? (
          <Surface
            content={content}
            view={view}
            onView={setView}
            fill={fill}
            contentRef={inline}
            wheelZoom={!fill && scrollZoomNeedsModifier ? 'modifier' : 'always'}
          />
        ) : (
          <div className="flex min-h-28 items-center justify-center text-xs text-fg-tertiary" data-snapshot-pending={snap ? '' : undefined}>
            Rendering diagram…
          </div>
        )}
      </Reserve>
      {full && content && <Fullscreen content={content} markup={markup} background={background} name={name} onClose={() => setFull(false)} />}
    </div>
  )
}
