import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { Link, getRouteApi, useNavigate } from '@tanstack/react-router'
import { ChevronLeft, Copy, Download, MessageSquare, PanelRight, RefreshCw } from 'lucide-react'
import { type MouseEvent, type ReactNode, Suspense, lazy, memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { openLink } from '@/lib/open-link'
import { Streamdown } from 'streamdown'
import { AppView } from '@/components/apps/AppView'
import { ArchiveView } from '@/components/artifacts/ArchiveView'
import { WebArchiveViewer } from '@/components/webarchive/WebArchiveViewer'
import { sessionLabel } from '@/components/artifacts/sessionLabel'
import { MermaidView } from '@/components/artifacts/MermaidView'
import { Model3DView } from '@/components/model3d/Model3DView'
import { classifyArtifactRoute } from '@/components/model3d/rpc'
import { MediaPlayerCard } from '@/components/media/player/MediaPlayerCard'
import { classifyMediaArtifact } from '@/components/media/player/types'
import type { Scene3d } from '@/components/model3d/useScene'
import { binaryClass } from '@/components/disasm/detect'

const LazyScene3DView = lazy(() => import('@/components/model3d/Scene3DView'))
const LazyBinaryBody = lazy(() => import('@/components/disasm/BinaryBody').then((m) => ({ default: m.BinaryBody })))
const LazyImageMediaCard = lazy(() =>
  import('@/components/media/image/ImageMediaCard').then((m) => ({ default: m.ImageMediaCard })),
)
const LazyTypstDocPane = lazy(() => import('@/components/typst/TypstDocPane'))
import { PresentButton } from '@/components/typst/PresentButton'
import { ArtifactMenu, PopoutButton, RevealButton, TEXT_KINDS, metaLine, saveAs, useText } from '@/components/chat/ArtifactCard'
import { Img, useDocumentUrl, useFileUrl } from '@/components/chat/Attachments'
import { HtmlPage } from '@/components/chat/HtmlPage'
import { CitationsProvider, References } from '@/components/chat/Citations'
import { fenced, markdownComponents, plugins, rehypePlugins, shikiTheme } from '@/components/chat/MessageAssistant'
import { useOriginBandShown } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { SearchReturn } from '@/components/sidebar/SearchReturn'
import { SearchTrigger } from '@/components/sidebar/SearchTrigger'
import { Button } from '@/components/ui/button'
import { DOUBLE_TAP_DIST, DOUBLE_TAP_MS, DOUBLE_TAP_SCALE, MAX_SCALE, PinchZoom } from '@/components/ui/pinch-zoom'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Skeleton } from '@/components/ui/skeleton'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useIsMobile } from '@/hooks/use-mobile'
import { useSearchFocus } from '@/hooks/use-search-focus'
import { parseCsv } from '@/lib/csv'
import { extOf, fmtBytes, isLocal, readBytes, saveLabel } from '@/lib/files'
import { touch } from '@/lib/platform'
import { isIosDevice } from '@/lib/ios-zoom-guard'
import { isMacDesktop } from '@/lib/hotkeys'
import { PopoutLoadingPhase } from '@/components/launch/PopoutLoadingScreen'
import { POPOUT, isSoloPopout, openPopout } from '@/lib/popout'
import { privateOwner } from '@/lib/private'
import { queryKeys, useApi } from '@/lib/rpc'
import { keepLibraryOrigin, libraryBackTarget, useLibraryOrigin } from '@/components/library/origin'
import { isSearchDestination, useSearchOrigin } from '@/lib/search'
import { cn } from '@/lib/utils'
import { useEngines } from '@/link/engines'
import type { MatchRange } from "@/rpc/bindings/method.artifact.output"
import type { Artifact } from "@/rpc/bindings/method.artifact.output"
import type { PDFDocumentLoadingTask, PDFPageProxy, RenderTask } from 'pdfjs-dist'

/** Non-page HTML-ish bytes (unreachable for `html`, which is a live page now — 120 §3): web images only; CSP blocks scripts/fetch/fonts/frames, the sandbox blocks forms and same-origin access (35 §9). */
const CSP = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; img-src data: https: http:">'

const MD_CLASS =
  '[&_h1]:mb-2 [&_h1]:text-2xl [&_h1]:font-semibold [&_h2]:mb-2 [&_h2]:mt-6 [&_h2]:text-xl [&_h2]:font-semibold [&_h3]:mt-4 [&_h3]:font-semibold [&_p]:my-1 [&_p]:leading-[26px] [&_li]:pt-2 [&_a]:underline [&_a]:underline-offset-2 [&_pre]:rounded-2xl [&_table_th]:font-semibold'

const fail = (e: unknown) => toast.error(e instanceof Error ? e.message : String(e))

/**
 * Committed markdown through streamdown; `http(s)` links open with the OS. 144 wave 2 (Z2): a notebook overview is a
 * markdown artifact whose every claim carries a `theuth://` chip — rendered with the chat's citation components
 * (`CitationLink` + References) instead of streamdown's `[blocked]`.
 */
function Markdown({ text }: { text: string }) {
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const href = e.target instanceof Element ? e.target.closest('a')?.getAttribute('href') : null
    if (!href || href.startsWith('#') || href.startsWith('theuth://')) return
    e.preventDefault()
    if (!/^https?:/.test(href)) return
    // Once: the chat's link component under this wrapper would open it again.
    e.stopPropagation()
    openLink(href, { event: e, strict: true }).catch(fail)
  }
  return (
    <div onClickCapture={onClick} className="px-6 py-4">
      <CitationsProvider text={text}>
        <Streamdown mode="static" plugins={plugins} rehypePlugins={rehypePlugins} components={markdownComponents} shikiTheme={shikiTheme} linkSafety={{ enabled: false }} className={MD_CLASS}>
          {text}
        </Streamdown>
        <References />
      </CitationsProvider>
    </div>
  )
}

/** The parsed CSV as a table: sticky header, first 500 rows. */
function Csv({ text, tsv }: { text: string; tsv: boolean }) {
  const table = useMemo(() => parseCsv(text, tsv), [text, tsv])
  return (
    <div className="flex h-full flex-col">
      <div className="min-h-0 flex-1 overflow-auto">
        <table className="w-full border-collapse font-mono text-xs">
          <thead className="sticky top-0 bg-elevated shadow-[inset_0_-1px_0_var(--border-default)]">
            <tr>
              {table.header.map((h, i) => (
                <th key={i} className="px-3 py-2 text-left font-semibold whitespace-nowrap">
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {table.rows.map((row, r) => (
              <tr key={r} className="border-t border-border-subtle">
                {row.map((cell, c) => (
                  <td key={c} className="px-3 py-1.5 whitespace-nowrap">
                    {cell}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <div className="border-t border-border-subtle px-4 py-2 text-xs text-fg-tertiary">
        {table.rows.length < table.total ? `showing ${table.rows.length} of ${table.total} rows` : `${table.total} rows`}
      </div>
    </div>
  )
}

const DESKTOP_MAX_ZOOM = 5

/**
 * Scroll area whose child is laid out at `scale × 100%` width: two fingers pinch, one finger
 * scrolls natively, `⌃`/trackpad wheel zooms on desktop. On iOS/iPadOS this additionally marks
 * `data-pinch-zoom="scroll"` for the iOS zoom guard, supports double-tap 1×/2×, Safari `gesture*`
 * events, 6× max zoom, and resets on `resetKey` change; desktop keeps pre-branch behaviour exactly.
 */
function Zoom({ className, resetKey, children }: { className?: string; resetKey?: string; children: (scale: number) => ReactNode }) {
  const ios = isIosDevice()
  const maxZoom = ios ? MAX_SCALE : DESKTOP_MAX_ZOOM
  const ref = useRef<HTMLDivElement>(null)
  const [scale, setScale] = useState(1)
  const live = useRef(1)
  /** Focal point (container-relative) and ratio of the pending scale change, applied once the child has its new width. */
  const focal = useRef<{ x: number; y: number; r: number } | null>(null)

  const zoomTo = (next: number, x: number, y: number) => {
    next = Math.min(maxZoom, Math.max(1, next))
    if (next === live.current) return
    focal.current = { x, y, r: next / live.current }
    live.current = next
    setScale(next)
  }

  const prevReset = useRef(resetKey)
  useEffect(() => {
    if (!ios) return
    if (prevReset.current !== resetKey) {
      prevReset.current = resetKey
      focal.current = null
      live.current = 1
      setScale(1)
    }
  }, [ios, resetKey])

  useLayoutEffect(() => {
    const el = ref.current
    const f = focal.current
    if (!el || !f) return
    focal.current = null
    el.scrollLeft = (el.scrollLeft + f.x) * f.r - f.x
    el.scrollTop = (el.scrollTop + f.y) * f.r - f.y
  }, [scale])

  useEffect(() => {
    const el = ref.current
    if (!el) return
    // React registers touch/wheel listeners passive; `preventDefault` needs our own.
    let start: { dist: number; scale: number } | null = null
    let gestureStartScale: number | null = null
    let lastTap = { t: 0, x: 0, y: 0 }
    const pair = (t: TouchList): [Touch, Touch] => [t.item(0) as Touch, t.item(1) as Touch]
    const dist = (t: TouchList) => {
      const [a, b] = pair(t)
      return Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY)
    }
    const mid = (t: TouchList) => {
      const [a, b] = pair(t)
      const r = el.getBoundingClientRect()
      return { x: (a.clientX + b.clientX) / 2 - r.left, y: (a.clientY + b.clientY) / 2 - r.top }
    }
    const onStart = (e: TouchEvent) => {
      if (ios && e.touches.length === 1) {
        const t0 = e.touches.item(0)!
        if (lastTap.t > 0 && e.timeStamp - lastTap.t < DOUBLE_TAP_MS && Math.hypot(t0.clientX - lastTap.x, t0.clientY - lastTap.y) < DOUBLE_TAP_DIST) {
          e.preventDefault()
          lastTap = { t: 0, x: 0, y: 0 }
          const r = el.getBoundingClientRect()
          zoomTo(live.current > 1.01 ? 1 : DOUBLE_TAP_SCALE, t0.clientX - r.left, t0.clientY - r.top)
        } else {
          lastTap = { t: e.timeStamp, x: t0.clientX, y: t0.clientY }
        }
        return
      }
      if (e.touches.length !== 2) return
      e.preventDefault()
      lastTap = { t: 0, x: 0, y: 0 }
      gestureStartScale = null
      start = { dist: dist(e.touches), scale: live.current }
    }
    const onMove = (e: TouchEvent) => {
      if (ios && e.touches.length === 1) {
        const t0 = e.touches.item(0)!
        if (Math.hypot(t0.clientX - lastTap.x, t0.clientY - lastTap.y) > 8) lastTap = { t: 0, x: 0, y: 0 }
        return
      }
      if (!start || e.touches.length !== 2) return
      e.preventDefault()
      const m = mid(e.touches)
      zoomTo((start.scale * dist(e.touches)) / start.dist, m.x, m.y)
    }
    const onEnd = () => {
      start = null
    }
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return
      e.preventDefault()
      const b = el.getBoundingClientRect()
      zoomTo(live.current * Math.exp(-e.deltaY / 100), e.clientX - b.left, e.clientY - b.top)
    }
    const onGestureStart = (e: Event) => {
      e.preventDefault()
      if (!start) gestureStartScale = live.current
    }
    const onGestureChange = (e: Event) => {
      e.preventDefault()
      if (gestureStartScale === null || start) return
      const ge = e as Event & { scale?: number; clientX?: number; clientY?: number }
      if (typeof ge.scale !== 'number') return
      const b = el.getBoundingClientRect()
      const x = typeof ge.clientX === 'number' && Number.isFinite(ge.clientX) ? ge.clientX - b.left : b.width / 2
      const y = typeof ge.clientY === 'number' && Number.isFinite(ge.clientY) ? ge.clientY - b.top : b.height / 2
      zoomTo(gestureStartScale * ge.scale, x, y)
    }
    const onGestureEnd = (e: Event) => {
      e.preventDefault()
      gestureStartScale = null
    }
    el.addEventListener('touchstart', onStart, { passive: false })
    el.addEventListener('touchmove', onMove, { passive: false })
    el.addEventListener('touchend', onEnd)
    el.addEventListener('touchcancel', onEnd)
    el.addEventListener('wheel', onWheel, { passive: false })
    if (ios) {
      el.addEventListener('gesturestart', onGestureStart, { passive: false })
      el.addEventListener('gesturechange', onGestureChange, { passive: false })
      el.addEventListener('gestureend', onGestureEnd, { passive: false })
    }
    return () => {
      el.removeEventListener('touchstart', onStart)
      el.removeEventListener('touchmove', onMove)
      el.removeEventListener('touchend', onEnd)
      el.removeEventListener('touchcancel', onEnd)
      el.removeEventListener('wheel', onWheel)
      if (ios) {
        el.removeEventListener('gesturestart', onGestureStart)
        el.removeEventListener('gesturechange', onGestureChange)
        el.removeEventListener('gestureend', onGestureEnd)
      }
    }
  }, [ios])

  return (
    <div ref={ref} data-pinch-zoom={ios ? 'scroll' : undefined} className={cn('h-full overflow-auto', className)}>
      {children(scale)}
    </div>
  )
}

/** Largest canvas edge we ask pdf.js for: keeps a letter page under iOS's 16 M-pixel canvas cap. */
const MAX_PAGE_PX = 3000

/** One page, rendered when it scrolls near and re-rendered at the new density after a zoom. */
const Page = memo(function Page({ page, scale }: { page: PDFPageProxy; scale: number }) {
  const ref = useRef<HTMLCanvasElement>(null)
  const [near, setNear] = useState(false)
  const { width, height } = page.getViewport({ scale: 1 })

  useEffect(() => {
    const canvas = ref.current
    if (!canvas) return
    const io = new IntersectionObserver((es) => setNear(es.some((e) => e.isIntersecting)), { rootMargin: '100%' })
    io.observe(canvas)
    return () => io.disconnect()
  }, [])

  useEffect(() => {
    const canvas = ref.current
    if (!near || !canvas) return
    let task: RenderTask | undefined
    // Settle 150 ms after the last zoom step so a pinch does not re-render every frame.
    const t = setTimeout(() => {
      const px = Math.min((canvas.clientWidth * devicePixelRatio) / width, MAX_PAGE_PX / width)
      const viewport = page.getViewport({ scale: px })
      canvas.width = viewport.width
      canvas.height = viewport.height
      task = page.render({ canvas, viewport })
      task.promise.catch(() => {}) // cancelled by a newer render
    }, 150)
    return () => {
      clearTimeout(t)
      task?.cancel()
    }
  }, [near, scale, page, width])

  return <canvas ref={ref} className="block w-full bg-white shadow-sm" style={{ aspectRatio: `${width} / ${height}` }} />
})

/**
 * pdf.js pages in a pinch-zoomable column (35 §7.2's `ponytail:` path): iOS
 * WKWebView draws only page 1 of a PDF in an `<iframe>` and Android has no
 * inline viewer at all. Bytes over RPC, not a blob URL: pdf.js loads non-http
 * URLs by XHR, which WKWebView answers with status 0 for `blob:tauri://`.
 */
function PdfPages({ path, session }: { path: string; session?: string }) {
  const api = useApi()
  const [pages, setPages] = useState<PDFPageProxy[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    let task: PDFDocumentLoadingTask | undefined
    let live = true
    setPages(null)
    setError(null)
    Promise.all([import('pdfjs-dist'), readBytes(api, path, session)])
      .then(async ([pdfjs, data]) => {
        if (!live) return
        pdfjs.GlobalWorkerOptions.workerSrc ||= new URL('pdfjs-dist/build/pdf.worker.min.mjs', import.meta.url).href
        task = pdfjs.getDocument({ data })
        const doc = await task.promise
        const all = await Promise.all(Array.from({ length: doc.numPages }, (_, i) => doc.getPage(i + 1)))
        if (live) setPages(all)
      })
      .catch((e: unknown) => live && setError(e instanceof Error ? e.message : String(e)))
    return () => {
      live = false
      void task?.destroy()
    }
  }, [api, path, session])
  if (error) return <div className="p-6 text-sm text-danger">{error}</div>
  if (!pages) return <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
  return (
    <Zoom resetKey={path} className="bg-layer-1">
      {(scale) => (
        <div className="flex flex-col gap-3 p-3" style={{ width: `${scale * 100}%` }}>
          {pages.map((p) => (
            <Page key={p.pageNumber} page={p} scale={scale} />
          ))}
        </div>
      )}
    </Zoom>
  )
}

/** `<iframe src={url}>` of the blob — WKWebView's own PDF viewer — where a mouse drives it. 120 §9b: a typed `blob:`, never `asset:`. */
function PdfFrame({ a }: { a: Artifact }) {
  const url = useDocumentUrl(a.path, privateOwner(a.session))
  if (url === null) return <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
  if (url === '') return <div className="p-6 text-sm text-danger">could not load {a.name}</div>
  return <iframe src={url} title={a.name} className="h-full w-full border-0" />
}

/** pdf.js pages under a finger, the native viewer under a mouse. */
const Pdf = ({ a }: { a: Artifact }) => (touch() ? <PdfPages path={a.path} session={privateOwner(a.session)} /> : <PdfFrame a={a} />)

/** The viewer for one artifact by kind (35 §3.2); the panel and the explorer both render through it. `fill`: the view is a tile, sheet or window body of definite height, so a `text` artifact's code block fills it and
 * scrolls inside instead of keeping streamdown's 400 px cap (an inline card or preview leaves it off). */
export function ArtifactView({ artifact, className, fill = false, popped = false }: { artifact: Artifact; className?: string; fill?: boolean; popped?: boolean }) {
  return (
    <div className={className}>
      <Body a={artifact} fill={fill} popped={popped} />
    </div>
  )
}

/** The `fill` chain: streamdown's root → its code block → the block's body, each a flex column filling the rest. */
const FILL =
  'flex min-h-0 flex-1 flex-col [&>[data-streamdown=code-block]]:my-0 [&>[data-streamdown=code-block]]:min-h-0 [&>[data-streamdown=code-block]]:flex-1 [&_[data-streamdown=code-block-body]]:min-h-0 [&_[data-streamdown=code-block-body]]:flex-1 [&_[data-streamdown=code-block-body]]:overflow-y-auto'

/** The stored bytes fenced for Streamdown: the `text` kind's view, and a page's `Source`. `fill` drops streamdown's
 * code-block height cap and stretches the block over the parent's height (`ArtifactView`'s `fill`). */
const Fenced = ({ text, lang, fill = false }: { text: string; lang: string; fill?: boolean }) => (
  <div className={cn('p-4 [&_pre]:text-xs', fill && 'flex h-full min-h-0 flex-col')}>
    <Streamdown mode="static" plugins={plugins} shikiTheme={shikiTheme} {...(fill && { codeBlockMaxHeight: 'none', className: FILL })}>
      {fenced(text, lang)}
    </Streamdown>
  </div>
)

/** 144 §10: `<audio controls>` over the bytes (`asset://` locally, else `get_attachment` → blob, 31 §9); the name and size under it. */
function AudioBody({ a }: { a: Artifact }) {
  const src = useFileUrl(a.path, privateOwner(a.session))
  return (
    <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-fg-secondary">
      {src === null ? <div className="h-10 w-full max-w-xl animate-pulse rounded-full bg-layer-2" /> : src === '' ? <span className="text-sm text-danger">could not load {a.name}</span> : <audio controls preload="metadata" src={src} className="w-full max-w-xl" />}
      <span className="text-sm">
        {a.name} · {a.mime}
      </span>
    </div>
  )
}

/** 120 §3: the live page at the pane's full size, uncapped, with the `Page | Source` toggle; Source is the pristine bytes fenced. */
function HtmlBody({ a, text }: { a: Artifact; text: string | null }) {
  const [view, setView] = useState<'page' | 'source'>('page')
  return (
    <div className="flex flex-col">
      <ToggleGroup type="single" size="sm" variant="outline" value={view} onValueChange={(v) => v && setView(v as 'page' | 'source')} className="m-2 self-end" aria-label="View">
        <ToggleGroupItem value="page" className="h-7 text-xs">
          Page
        </ToggleGroupItem>
        <ToggleGroupItem value="source" className="h-7 text-xs">
          Source
        </ToggleGroupItem>
      </ToggleGroup>
      {view === 'page' ? (
        <HtmlPage callId={a.call_id} html={text} title={a.title} cap="none" />
      ) : text === null ? (
        <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
      ) : text === '' ? (
        <div className="p-6 text-sm text-danger">could not load {a.name}</div>
      ) : (
        <Fenced text={text} lang="html" />
      )}
    </div>
  )
}

/** 236 §6.2: interactive 3D model stage with an optional `Model | Source` toggle when a `.source.forma` sidecar exists. */
function ModelBody({ a, fill, owner }: { a: Artifact; fill: boolean; owner?: string }) {
  const [tab, setTab] = useState<'model' | 'source'>('model')
  const sourceText = useText(tab === 'source' && a.source ? a.source : null, owner)

  return (
    <div className={cn('flex flex-col', fill && 'h-full min-h-0')}>
      {a.source && (
        <ToggleGroup
          type="single"
          size="sm"
          variant="outline"
          value={tab}
          onValueChange={(v) => v && setTab(v as 'model' | 'source')}
          className="m-2 self-end"
          aria-label="View"
        >
          <ToggleGroupItem value="model" className="h-7 text-xs">
            Model
          </ToggleGroupItem>
          <ToggleGroupItem value="source" className="h-7 text-xs">
            Source
          </ToggleGroupItem>
        </ToggleGroup>
      )}
      {tab === 'model' ? (
        <div className={cn(fill ? 'min-h-0 flex-1' : 'p-4')}>
          <Model3DView
            artifact={a.path}
            preview={a.preview}
            session={owner}
            name={a.name}
            bare={fill}
            height={fill ? undefined : 460}
            className={fill ? 'h-full' : undefined}
          />
        </div>
      ) : sourceText === null ? (
        <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
      ) : sourceText === '' ? (
        <div className="p-6 text-sm text-danger">could not load source for {a.name}</div>
      ) : (
        <Fenced text={sourceText} lang="text" fill={fill} />
      )}
    </div>
  )
}

/** 236 §6.2: interactive `.scene3d` data-visualization stage with a `Scene | Source` toggle. */
function SceneBody({ a, fill, owner }: { a: Artifact; fill: boolean; owner?: string }) {
  const [tab, setTab] = useState<'scene' | 'source'>('scene')
  const rawText = useText(a.path, owner)

  const parsed = useMemo((): { ok: true; spec: Scene3d } | { ok: false; error: string } | null => {
    if (rawText === null) return null
    if (rawText === '') return { ok: false, error: `could not load ${a.name}` }
    try {
      const json = JSON.parse(rawText) as unknown
      if (typeof json !== 'object' || json === null || (json as { v?: unknown }).v !== 1) {
        return { ok: false, error: 'invalid .scene3d spec (expected JSON object with v: 1)' }
      }
      return { ok: true, spec: json as Scene3d }
    } catch (e) {
      return { ok: false, error: `invalid .scene3d JSON: ${e instanceof Error ? e.message : String(e)}` }
    }
  }, [rawText, a.name])

  return (
    <div className={cn('flex flex-col', fill && 'h-full min-h-0')}>
      <ToggleGroup
        type="single"
        size="sm"
        variant="outline"
        value={tab}
        onValueChange={(v) => v && setTab(v as 'scene' | 'source')}
        className="m-2 self-end"
        aria-label="View"
      >
        <ToggleGroupItem value="scene" className="h-7 text-xs">
          Scene
        </ToggleGroupItem>
        <ToggleGroupItem value="source" className="h-7 text-xs">
          Source
        </ToggleGroupItem>
      </ToggleGroup>
      {tab === 'scene' ? (
        parsed === null ? (
          <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
        ) : !parsed.ok ? (
          <div className="p-6 text-sm text-danger">{parsed.error}</div>
        ) : (
          <div className={cn(fill ? 'min-h-0 flex-1' : 'p-4')}>
            <Suspense
              fallback={
                <div className="flex min-h-[240px] h-full w-full animate-pulse items-center justify-center rounded-xl bg-layer-1 text-xs text-fg-tertiary">
                  Loading 3D scene…
                </div>
              }
            >
              <LazyScene3DView
                spec={parsed.spec}
                preview={a.preview}
                session={owner}
                name={a.title || a.name}
                bare={fill}
                height={fill ? undefined : 460}
                className={fill ? 'h-full' : undefined}
              />
            </Suspense>
          </div>
        )
      ) : rawText === null ? (
        <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
      ) : rawText === '' ? (
        <div className="p-6 text-sm text-danger">could not load {a.name}</div>
      ) : (
        <Fenced text={rawText} lang="json" fill={fill} />
      )}
    </div>
  )
}

function Body({ a, fill, popped }: { a: Artifact; fill: boolean; popped: boolean }) {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const owner = privateOwner(a.session)
  const [textRetry, setTextRetry] = useState(0)
  const text = useText(TEXT_KINDS[a.kind] && a.kind !== 'app' ? a.path : null, owner, textRetry)
  // The explorer addresses one version: the view is pinned to it (46 §3.3), unlike the chat panel's latest mode.
  if (a.kind === 'app') return <AppView session={a.session} artifact={a} className="h-full" />
  // 250 §7: the live document (editor + paged preview); it opens its own engine session for the source.
  if (a.kind === 'typst') {
    return (
      <Suspense fallback={<div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />}>
        <LazyTypstDocPane
          artifact={a}
          fill={fill}
          toolbarExtra={({ view, current }) => <PresentButton output={view} artifact={view.name} start={current} />}
        />
      </Suspense>
    )
  }
  if (a.kind === 'image') {
    return (
      <Suspense fallback={<div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />}>
        <LazyImageMediaCard artifact={a} fill={fill} />
      </Suspense>
    )
  }
  if (a.kind === 'svg') {
    if (isIosDevice()) {
      return (
        <PinchZoom
          resetKey={a.path}
          className={cn('flex items-center justify-center p-6', fill && 'h-full')}
          contentClassName={fill ? 'flex size-full items-center justify-center' : 'flex w-full items-center justify-center'}
        >
          <Img path={a.path} session={owner} className={cn('max-w-full rounded-lg object-contain', fill && 'max-h-full')} />
        </PinchZoom>
      )
    }
    return (
      <Zoom>
        {(scale) => (
          <div className="flex items-start justify-center p-6" style={scale > 1 ? { width: `${scale * 100}%` } : undefined}>
            <Img path={a.path} session={owner} className={scale > 1 ? 'w-full rounded-lg' : 'max-w-full rounded-lg'} />
          </div>
        )}
      </Zoom>
    )
  }
  if (a.kind === 'pdf') return <Pdf a={a} />
  if (a.kind === 'html') return <HtmlBody a={a} text={text} />
  if (a.kind === 'archive') return <ArchiveView a={a} />
  if ((a.kind as string) === 'webarchive') return <WebArchiveViewer archiveId={a.call_id} />
  if (classifyArtifactRoute(a.kind) === 'model') return <ModelBody a={a} fill={fill} owner={owner} />
  if (classifyArtifactRoute(a.kind) === 'scene') return <SceneBody a={a} fill={fill} owner={owner} />
  if (classifyMediaArtifact(a)) {
    return (
      <div className={cn(fill ? 'flex h-full min-h-0 flex-col p-3' : 'p-4')}>
        <MediaPlayerCard artifact={a} fill={fill} />
      </div>
    )
  }
  // 144 §10: an audio overview (`overview.mp3`, `audio/mpeg`) is a `file` with an audio mime — a player, not a download button.
  if (a.kind === 'file' && a.mime.startsWith('audio/')) return <AudioBody a={a} />
  if (a.kind === 'file') {
    const download = (
      <div className="flex h-full flex-col items-center justify-center gap-3 text-fg-secondary">
        <span className="text-sm">{a.mime}</span>
        <Button variant="outline" onClick={() => saveAs(api, a, isLocal(active)).catch(fail)}>
          <Download />
          {isLocal(active) ? 'Save as…' : saveLabel()}
        </Button>
      </div>
    )
    // T-856: an executable or library opens in the disassembly view (an extensionless name only when it parses).
    const binary = binaryClass(a.name, a.mime)
    if (binary === 'no') return download
    return (
      <Suspense fallback={<div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />}>
        <LazyBinaryBody session={a.session} path={a.path} probe={binary === 'probe'} fallback={download} className={fill ? 'h-full' : 'h-[560px]'} />
      </Suspense>
    )
  }
  const subject = a.kind === 'mermaid' ? 'diagram' : a.title || 'artifact'
  if (text === null) {
    if (popped) return <PopoutLoadingPhase target={POPOUT} subject={subject} onRetry={() => setTextRetry((n) => n + 1)} />
    return <div className="m-6 h-64 animate-pulse rounded-xl bg-layer-2" />
  }
  if (text === '') {
    if (popped) {
      return (
        <PopoutLoadingPhase
          target={POPOUT}
          subject={subject}
          error={`Could not load ${a.name}`}
          onRetry={() => setTextRetry((n) => n + 1)}
        />
      )
    }
    return <div className="p-6 text-sm text-danger">could not load {a.name}</div>
  }
  switch (a.kind) {
    case 'markdown':
      return <Markdown text={text} />
    case 'mermaid':
      return <MermaidView text={text} />
    case 'text':
      return <Fenced text={text} lang={extOf(a.name)} fill={fill} />
    case 'csv':
      return <Csv text={text} tsv={extOf(a.name) === 'tsv'} />
    default:
      return <iframe sandbox="" srcDoc={CSP + text} title={a.name} className="h-full w-full border-0 bg-white" />
  }
}

const route = getRouteApi('/artifacts/$callId')

/**
 * `/artifacts/$callId`: the exact record by `call_id` (49 §7); a version `Select` walks the same-name artifacts of
 * its session from the list, newest first. Markdown renders read-only through `Markdown` like every other kind
 * (59 §7.2 as built: the bound document is storage, not the view).
 */
export function Viewer() {
  const canQuery1 = useQuerySupport(["get_artifact"])
  const canList = useQuerySupport(["list_artifacts"])
  const { callId } = route.useParams()
  const api = useApi()
  const record = useQuery({ enabled: canQuery1, queryKey: queryKeys.artifact(callId), queryFn: () => api.get_artifact(callId) })
  // Its own window: the details rail starts closed and there is no popout button (it is one); the window carries the title.
  const popped = isSoloPopout()
  // In a solo pop-out, defer `list_artifacts` (all sessions) until the user opens the version menu.
  const [versionsRequested, setVersionsRequested] = useState(false)
  const list = useQuery({
    enabled: canList && (!popped || versionsRequested),
    queryKey: queryKeys.artifacts,
    queryFn: () => api.list_artifacts(null, null),
  })
  const navigate = useNavigate()
  const mobile = useIsMobile()
  const origin = useSearchOrigin()
  const fromLibrary = useLibraryOrigin()
  const [railOpen, setRailOpen] = useState(!popped)
  useEffect(() => {
    if (popped && record.data) document.title = record.data.title
  }, [popped, record.data])

  // Under `md` the viewer is the only pane; `Esc` is the back chevron (to the Library when opened from it).
  useEffect(() => {
    if (!mobile) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      void navigate(libraryBackTarget(fromLibrary))
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [mobile, navigate, fromLibrary])

  // Hooks run before the status branches, so this memo sees `data` unnarrowed; the render below reads `record.data` after them.
  const hit = record.data
  const versions = useMemo(
    () => (hit && list.data ? list.data.filter((x) => x.session === hit.session && x.name === hit.name).sort((x, y) => y.version - x.version) : []),
    [list.data, hit],
  )
  const matched = isSearchDestination(origin, { category: 'artifacts', callId }) ? origin : null
  // The activation lands on the title once the exact record rendered (49 §7); a refetch or a later ordinary visit leaves focus alone.
  const heading = useSearchFocus<HTMLHeadingElement>(matched, record.isSuccess)

  if (record.isPending) {
    if (popped) return <PopoutLoadingPhase target={POPOUT} onRetry={() => void record.refetch()} />
    return (
      <Frame>
        <div className="mx-auto w-full max-w-[768px] space-y-3 p-6">
          <Skeleton className="h-8 w-1/2" />
          <Skeleton className="h-4 w-3/4" />
          <Skeleton className="h-4 w-2/3" />
        </div>
      </Frame>
    )
  }
  if (record.isError) {
    // The exact record or nothing: no sibling version or same-name artifact stands in (49 §7).
    if (popped) {
      return <PopoutLoadingPhase target={POPOUT} error={record.error.message} onRetry={() => void record.refetch()} />
    }
    return (
      <Frame>
        <div className="m-auto flex flex-col items-center gap-3 p-6 text-center">
          <p className="text-sm text-danger">{record.error.message}</p>
          <SearchReturn />
        </div>
      </Frame>
    )
  }
  const a = record.data
  const textual = a.kind === 'markdown' || a.kind === 'text'
  const showVersionSelect = versions.length > 1 || (popped && canList && a.version > 1)
  const versionOptions = versions.length > 0 ? versions : [a]
  return (
    <Frame
      title={
        <div className="min-w-0 flex-1">
          <h1 ref={heading} tabIndex={-1} className="truncate text-sm font-semibold outline-none">
            {a.title}
          </h1>
          <p className="truncate text-xs text-fg-tertiary">{metaLine(a)}</p>
        </div>
      }
      actions={
        <>
          <SearchReturn className="hidden md:inline-flex" />
          {showVersionSelect && (
            <Select
              value={a.call_id}
              onOpenChange={(open) => {
                if (open) setVersionsRequested(true)
              }}
              onValueChange={(id) => void navigate({ to: '/artifacts/$callId', params: { callId: id }, search: (prev) => keepLibraryOrigin(prev) })}
            >
              <SelectTrigger size="sm" className="h-8 shrink-0 text-xs" aria-label="Version">
                <SelectValue />
              </SelectTrigger>
              <SelectContent align="end">
                {versionOptions.map((v) => (
                  <SelectItem key={v.call_id} value={v.call_id} className="text-xs">
                    v{v.version}
                  </SelectItem>
                ))}
                {popped && versionsRequested && list.isPending && (
                  <div className="px-2 py-1 text-xs text-fg-tertiary">Loading versions…</div>
                )}
              </SelectContent>
            </Select>
          )}
          <RevealButton artifact={a} />
          <Action
            label="Open chat"
            icon={MessageSquare}
            onClick={() => void (popped ? openPopout({ kind: 'chat', session: a.session }) : navigate({ to: '/c/$session', params: { session: a.session } }))}
          />
          {!popped && <PopoutButton artifact={a} />}
          <ArtifactMenu artifact={a} explorer />
          <Action
            label={railOpen ? 'Hide details' : 'Show details'}
            icon={PanelRight}
            pressed={railOpen}
            onClick={() => setRailOpen((v) => !v)}
          />
        </>
      }
    >
      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col overflow-auto">
          {matched && <Matched a={a} query={matched.query} />}
          <ArtifactView artifact={a} fill popped={popped} className={textual ? cn('mx-auto w-full max-w-[768px]', a.kind === 'text' && 'min-h-0 flex-1') : 'min-h-0 flex-1'} />
          {/* Under `lg` the details have no room beside the body; they follow it instead, toggled by the same action. */}
          {railOpen && (
            <section className="border-t border-border-subtle lg:hidden">
              <Details a={a} />
            </section>
          )}
        </div>
        {railOpen && (
          <aside className="hidden w-[260px] shrink-0 overflow-y-auto border-l border-border-subtle lg:block">
            <Details a={a} />
          </aside>
        )}
      </div>
    </Frame>
  )
}

/**
 * The bar over the pane body. In the shell (97b) it is the 44 px `SectionRow`; a popped window keeps the 52 px drag bar
 * (back chevron and search trigger under `md`, 49 §5.1). Back is the Library: its saved filter when this page was opened
 * from it, else its Artifacts chip. Where the shell already draws the Library band (opened from the Library, main window)
 * the row has no second back control.
 */
function Frame({ title, actions, children }: { title?: ReactNode; actions?: ReactNode; children: ReactNode }) {
  const back = libraryBackTarget(useLibraryOrigin())
  const bandShown = useOriginBandShown()
  const backLabel = 'Back to Library'
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      {isSoloPopout() ? (
        <header
          data-tauri-drag-region={isMacDesktop() || undefined}
          className="flex h-[52px] shrink-0 items-center gap-1 border-b border-border-subtle px-3"
        >
          <Button asChild variant="ghost" size="icon-sm" className="md:hidden" aria-label={backLabel}>
            <Link to={back.to} search={back.search}>
              <ChevronLeft />
            </Link>
          </Button>
          {title ?? <span className="flex-1" />}
          {actions}
          <SearchTrigger className="md:hidden" />
        </header>
      ) : (
        <SectionRow back={bandShown ? undefined : { to: back.to, label: backLabel, search: back.search }}>
          {title ?? <span className="flex-1" />}
          {actions}
        </SectionRow>
      )}
      {children}
    </article>
  )
}

const FIELD_LABEL: Record<string, string> = {
  name: 'Name match',
  title: 'Title match',
  kind: 'Kind match',
  content: 'Content match',
  source: 'Source match',
}

/**
 * 49 §7 Matched text: the exact indexed projection around the hit, fetched by `call_id` and the search's query
 * (up to 2000 chars server-side). Plain text nodes with `<mark>`s over char ranges; nothing is injected into
 * the rendered HTML/PDF, and source offsets are never claimed to be rendered positions.
 */
function Matched({ a, query }: { a: Artifact; query: string }) {
  const canQuery2 = useQuerySupport(["artifact_search_match"])
  const api = useApi()
  const ctx = useQuery({ enabled: canQuery2,
    queryKey: queryKeys.artifactSearchMatch(a.call_id, query),
    queryFn: () => api.artifact_search_match(a.call_id, query),
    retry: false,
  })
  const m = ctx.data
  let note: string | null = null
  if (m?.content_coverage === 'metadata_only') note = 'Content not searchable — only the name, title and kind were indexed.'
  else if (m?.match.field === 'source') {
    note = a.kind === 'pdf' ? 'Matched in the saved source, not the compiled pages.' : 'Matched in the saved source, not the rendered page.'
  }
  return (
    <section aria-label="Matched text" className="shrink-0 border-b border-border-subtle bg-layer-1 px-4 py-3">
      <div className="flex items-center gap-2">
        <h2 className="text-xs font-semibold text-fg-secondary">Matched text</h2>
        {m && <span className="text-xs text-fg-tertiary">{FIELD_LABEL[m.match.field] ?? m.match.field}</span>}
        <span className="flex-1" />
        {ctx.isError && (
          <Button variant="ghost" size="xs" onClick={() => void ctx.refetch()} disabled={ctx.isFetching}>
            <RefreshCw className={cn(ctx.isFetching && 'animate-spin')} />
            Retry
          </Button>
        )}
        <SearchReturn className="md:hidden" />
      </div>
      {ctx.isPending ? (
        <Skeleton className="mt-2 h-12 w-full" />
      ) : ctx.isError ? (
        <p className="mt-2 text-sm text-danger">{ctx.error.message}</p>
      ) : (
        <>
          {note && <p className="mt-1 text-xs text-fg-tertiary">{note}</p>}
          <pre className="mt-2 max-h-64 overflow-auto rounded-lg bg-layer-2 p-3 font-sans text-[13px] leading-6 wrap-anywhere whitespace-pre-wrap">
            <Marked text={ctx.data.match.snippet} ranges={ctx.data.match.ranges} />
          </pre>
        </>
      )}
    </section>
  )
}

/** `ranges` are `[start, end)` char offsets (not UTF-16 units), so slice the code-point array. */
function Marked({ text, ranges }: { text: string; ranges: MatchRange[] }) {
  const chars = Array.from(text)
  const out: ReactNode[] = []
  let i = 0
  for (const r of ranges) {
    if (r.start > i) out.push(chars.slice(i, r.start).join(''))
    out.push(
      <mark key={r.start} className="rounded-sm bg-accent text-foreground">
        {chars.slice(r.start, r.end).join('')}
      </mark>,
    )
    i = r.end
  }
  if (i < chars.length) out.push(chars.slice(i).join(''))
  return <>{out}</>
}

function Action({
  label,
  icon: Icon,
  onClick,
  pressed,
}: {
  label: string
  icon: typeof Copy
  onClick: () => void
  pressed?: boolean
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant="ghost" size="icon-sm" className="text-fg-secondary" aria-label={label} aria-pressed={pressed} onClick={onClick}>
          <Icon className={cn('size-4', pressed === false && 'text-fg-tertiary')} />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  )
}

/** The details table: what the record carries, with the paths copyable. */
function Details({ a }: { a: Artifact }) {
  const canQuery3 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const sessions = useQuery({ enabled: canQuery3, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const rows: [string, ReactNode][] = [
    ['Name', a.name],
    ['Kind', a.kind],
    ['MIME', a.mime],
    ['Size', fmtBytes(a.bytes)],
    ['Version', `v${a.version}`],
    ['Created', new Date(a.created_at * 1000).toLocaleString()],
    [
      'Session',
      <Link key="s" to="/c/$session" params={{ session: a.session }} className="underline underline-offset-2">
        {sessionLabel(a.session, sessions.data)}
      </Link>,
    ],
  ]
  if (a.pages != null) rows.splice(4, 0, ['Pages', a.pages])
  if (a.source) rows.push(['Source', <Path key="src" path={a.source} />])
  if (a.origin) rows.push(['Origin', <Path key="org" path={a.origin} />])
  rows.push(['Blob', <Path key="blob" path={a.path} />])
  return (
    <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2 px-4 py-3 text-xs">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-fg-tertiary">{k}</dt>
          <dd className="min-w-0 wrap-anywhere">{v}</dd>
        </div>
      ))}
    </dl>
  )
}

function Path({ path }: { path: string }) {
  return (
    <span className="flex items-start gap-1">
      <code className="min-w-0 flex-1 font-mono">{path}</code>
      <button
        type="button"
        className="shrink-0 text-fg-tertiary hover:text-fg-secondary"
        aria-label="Copy path"
        onClick={() => navigator.clipboard.writeText(path).then(() => toast('Copied'), fail)}
      >
        <Copy className="size-3.5" />
      </button>
    </span>
  )
}
