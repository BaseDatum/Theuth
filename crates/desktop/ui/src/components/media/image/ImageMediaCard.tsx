import {
  Check,
  Copy,
  Download,
  Expand,
  Images,
  MessageSquarePlus,
  RotateCcw,
  SlidersHorizontal,
  Sparkles,
  ZoomIn,
  ZoomOut,
} from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { downloadImage, imageToPngBlob } from '@/components/editor/ImageLightbox'
import { pin, putAttachment, resolveFile, saveLabel, unpin } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { privateOwner } from '@/lib/private'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { useEngines } from '@/link/engines'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { AnnotationLayer } from './AnnotationLayer'
import { useMediaImageControl } from './controlBus'
import { ImageCompareCard } from './ImageCompareCard'
import { ImageGalleryLightbox, type LightboxSlideItem } from './ImageGalleryLightbox'
import { loadCardNotes, subscribeCardNotes } from './notesAdapter'
import { extractImageMediaSpec, type MediaArtifact, type MediaImageState, type MediaNote } from './types'

const MIN_ZOOM = 0.5
const MAX_ZOOM = 5
const clampZoom = (z: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Math.round(z * 100) / 100))

/**
 * Resolve multiple engine file paths to display URLs (reusing `resolveFile` + `pin`/`unpin`
 * from `@/lib/files`, supporting arbitrary list lengths without hook-order violations).
 */
function useResolvedFileUrls(paths: readonly string[], session?: string): Record<string, string | null> {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const key = paths.join('\0')

  const [urls, setUrls] = useState<Record<string, string | null>>(() => {
    const initial: Record<string, string | null> = {}
    for (const p of paths) {
      if (!p) continue
      const r = resolveFile(api, p, active, session)
      initial[p] = typeof r === 'string' ? r : null
    }
    return initial
  })

  useEffect(() => {
    const unique = Array.from(new Set(key ? key.split('\0').filter(Boolean) : []))
    if (unique.length === 0) return

    let live = true
    const pinned: string[] = []
    const syncPatch: Record<string, string | null> = {}

    for (const p of unique) {
      const r = resolveFile(api, p, active, session)
      if (typeof r === 'string') {
        syncPatch[p] = r
      } else {
        syncPatch[p] = null
        pin(p)
        pinned.push(p)
        void r.then(
          (resolved) => {
            if (live) setUrls((prev) => (prev[p] === resolved ? prev : { ...prev, [p]: resolved }))
          },
          () => {
            if (live) setUrls((prev) => (prev[p] === '' ? prev : { ...prev, [p]: '' }))
          },
        )
      }
    }

    setUrls((prev) => ({ ...prev, ...syncPatch }))

    return () => {
      live = false
      for (const p of pinned) unpin(p)
    }
  }, [api, active, session, key])

  return urls
}

async function renderCompareSnapshotBlob(
  beforeImg: HTMLImageElement | null,
  afterImg: HTMLImageElement | null,
  beforeSrc: string,
  afterSrc: string,
  position01: number,
): Promise<{ blob: Blob; width: number; height: number }> {
  const loadEl = async (el: HTMLImageElement | null, src: string): Promise<HTMLImageElement> => {
    if (el && el.complete && el.naturalWidth > 0) return el
    const img = new Image()
    img.crossOrigin = 'anonymous'
    await new Promise<void>((resolve, reject) => {
      img.onload = () => resolve()
      img.onerror = () => reject(new Error('Could not load image for snapshot'))
      img.src = src
    })
    return img
  }

  const [b, a] = await Promise.all([loadEl(beforeImg, beforeSrc), loadEl(afterImg, afterSrc)])
  const width = Math.max(b.naturalWidth, a.naturalWidth, 1)
  const height = Math.max(b.naturalHeight, a.naturalHeight, 1)
  const canvas = document.createElement('canvas')
  canvas.width = width
  canvas.height = height
  const ctx = canvas.getContext('2d')
  if (!ctx) throw new Error('Canvas unavailable')

  // Right side: after; Left side clipped at splitX: before (matching react-compare-slider)
  ctx.drawImage(a, 0, 0, width, height)
  const splitX = Math.round(width * Math.min(1, Math.max(0, position01)))
  ctx.save()
  ctx.beginPath()
  ctx.rect(0, 0, splitX, height)
  ctx.clip()
  ctx.drawImage(b, 0, 0, width, height)
  ctx.restore()

  // Subtle divider line so the snapshot reflects the slider position
  ctx.fillStyle = '#1d5f82'
  ctx.fillRect(Math.max(0, splitX - 1), 0, 2, height)

  const blob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((out) => (out ? resolve(out) : reject(new Error('Could not encode PNG'))), 'image/png')
  })
  return { blob, width, height }
}

export interface ImageMediaCardProps {
  artifact: Artifact
  /** Optional `show` tool arguments (`paths`, `compare_to`, `group`, etc.). */
  toolArgs?: unknown
  /** Fill available viewer height (`artifacts/Viewer`) vs compact chat card (`ArtifactCard`). */
  fill?: boolean
  /** Disable feedback editing (e.g. read-only transcript preview). */
  readOnly?: boolean
  /** Optional right-side toolbar actions from `ArtifactCard` (Reveal, Panel, Popout, Menu). */
  toolbar?: ReactNode
  className?: string
}

/**
 * Unified image viewer card supporting:
 * - Single image with inline zoom, copy, download, annotations, and lightbox
 * - Multi-image gallery (`MediaMeta.group` or `show{paths}`) with `yet-another-react-lightbox`
 * - Before/after compare slider (`compare_to`) with `react-compare-slider`
 * - Shared `AnnotationLayer` with W3C normalized notes & "Send feedback to agent"
 * - Full agent control (`media:control` -> `media:reply`: open, compare, zoom, snapshot, state)
 */
export function ImageMediaCard({
  artifact,
  toolArgs,
  fill = false,
  readOnly = false,
  toolbar,
  className,
}: ImageMediaCardProps) {
  const owner = privateOwner(artifact.session)
  const sessionArtifacts = useSessions((s) => s.sessions[artifact.session]?.artifacts)

  const spec = useMemo(
    () => extractImageMediaSpec(artifact as MediaArtifact, toolArgs, sessionArtifacts?.values()),
    [artifact, toolArgs, sessionArtifacts],
  )

  const allPaths = useMemo(() => {
    const list = spec.items.map((item) => item.path)
    if (spec.compareTo) list.push(spec.compareTo.path)
    return list
  }, [spec])

  const urls = useResolvedFileUrls(allPaths, owner)

  const [activeIndex, setActiveIndex] = useState(spec.initialIndex)
  const [lightboxOpen, setLightboxOpen] = useState(false)
  const [zoomFactor, setZoomFactor] = useState(1)
  const [comparePosition, setComparePosition] = useState(0.5)
  const [annotateOpen, setAnnotateOpen] = useState(false)
  const [notes, setNotes] = useState<MediaNote[]>([])
  const [copied, setCopied] = useState(false)
  const [agentNotice, setAgentNotice] = useState<string | null>(null)

  const activeImgRef = useRef<HTMLImageElement | null>(null)
  const beforeImgRef = useRef<HTMLImageElement | null>(null)
  const afterImgRef = useRef<HTMLImageElement | null>(null)
  const agentNoticeTimer = useRef<number | undefined>(undefined)
  const copiedTimer = useRef<number | undefined>(undefined)

  // Keep latest state in refs for synchronous `state{}` / `snapshot{}` agent control replies.
  const stateRef = useRef({
    activeIndex,
    lightboxOpen,
    zoomFactor,
    comparePosition,
    notes,
  })
  stateRef.current = { activeIndex, lightboxOpen, zoomFactor, comparePosition, notes }

  // Clamp activeIndex if gallery shrinks
  useEffect(() => {
    setActiveIndex((prev) => Math.min(Math.max(0, prev), Math.max(0, spec.items.length - 1)))
  }, [spec.items.length])

  // Preload notes on mount and subscribe to live `media:notes@1` updates (e.g. agent `media_notes_add`).
  useEffect(() => {
    let live = true
    void loadCardNotes(artifact.call_id, { session: artifact.session, artifactPath: artifact.path }).then((loaded) => {
      if (!live) return
      setNotes(loaded)
      if (loaded.length > 0) setAnnotateOpen(true)
    })
    const off = subscribeCardNotes(artifact.call_id, (updated) => {
      if (!live) return
      setNotes(updated)
      if (updated.length > 0) setAnnotateOpen(true)
    })
    return () => {
      live = false
      off()
    }
  }, [artifact.call_id, artifact.session, artifact.path])

  useEffect(() => {
    return () => {
      clearTimeout(agentNoticeTimer.current)
      clearTimeout(copiedTimer.current)
    }
  }, [])

  const flashAgentNotice = useCallback((label: string) => {
    setAgentNotice(label)
    clearTimeout(agentNoticeTimer.current)
    agentNoticeTimer.current = window.setTimeout(() => setAgentNotice(null), 2600)
  }, [])

  const activeItem = spec.items[activeIndex] ?? spec.items[0]!
  const activeSrc = urls[activeItem.path] ?? null
  const compareBeforeSrc = spec.compareTo ? (urls[spec.compareTo.path] ?? null) : null

  const lightboxSlides = useMemo<LightboxSlideItem[]>(() => {
    if (spec.mode === 'compare' && spec.compareTo) {
      const list: LightboxSlideItem[] = []
      if (compareBeforeSrc) {
        list.push({
          src: compareBeforeSrc,
          title: `Before · ${spec.compareTo.name}`,
          filename: spec.compareTo.name,
        })
      }
      if (activeSrc) {
        list.push({
          src: activeSrc,
          title: `After · ${activeItem.name}`,
          filename: activeItem.name,
        })
      }
      return list
    }
    return spec.items
      .map((item) => ({
        src: urls[item.path] ?? '',
        alt: item.title ?? item.name,
        title: item.title ?? item.name,
        filename: item.name,
      }))
      .filter((s) => s.src.length > 0)
  }, [spec, urls, compareBeforeSrc, activeSrc, activeItem])

  // Agent control handlers (`media:control` -> `media:reply`)
  const handleControlOpen = useCallback(
    (index: number) => {
      const count = spec.mode === 'compare' ? lightboxSlides.length : spec.items.length
      if (count === 0) throw new Error('No images available to open')
      if (index < 0 || index >= count) {
        throw new Error(`Slide index ${index} out of range (0..${count - 1})`)
      }
      setActiveIndex(Math.min(index, Math.max(0, spec.items.length - 1)))
      setLightboxOpen(true)
      flashAgentNotice(`Agent opened image ${index + 1}/${count}`)
      return { index, count, opened: true }
    },
    [spec.mode, spec.items.length, lightboxSlides.length, flashAgentNotice],
  )

  const handleControlCompare = useCallback(
    (position: number) => {
      const clamped = Math.min(1, Math.max(0, position))
      setComparePosition(clamped)
      flashAgentNotice(`Agent set compare to ${Math.round(clamped * 100)}%`)
      return { position: clamped }
    },
    [flashAgentNotice],
  )

  const handleControlZoom = useCallback(
    (factor: number) => {
      const next = clampZoom(factor)
      setZoomFactor(next)
      flashAgentNotice(`Agent zoomed to ${Math.round(next * 100)}%`)
      return { factor: next }
    },
    [flashAgentNotice],
  )

  const handleControlSnapshot = useCallback(async () => {
    const api = useConnection.getState().api
    let pngBlob: Blob
    let width: number | undefined
    let height: number | undefined

    if (spec.mode === 'compare' && compareBeforeSrc && activeSrc) {
      const rendered = await renderCompareSnapshotBlob(
        beforeImgRef.current,
        afterImgRef.current,
        compareBeforeSrc,
        activeSrc,
        stateRef.current.comparePosition,
      )
      pngBlob = rendered.blob
      width = rendered.width
      height = rendered.height
    } else if (activeSrc) {
      pngBlob = await imageToPngBlob(activeSrc, activeImgRef.current)
      width = activeImgRef.current?.naturalWidth || activeItem.width
      height = activeImgRef.current?.naturalHeight || activeItem.height
    } else {
      return { path: activeItem.path }
    }

    if (api) {
      const savedPath = await putAttachment(api, pngBlob, 'png', owner)
      return { path: savedPath, ...(width ? { width } : {}), ...(height ? { height } : {}) }
    }
    return { path: activeItem.path, ...(width ? { width } : {}), ...(height ? { height } : {}) }
  }, [spec.mode, compareBeforeSrc, activeSrc, activeItem, owner])

  const handleControlState = useCallback((): MediaImageState => {
    const s = stateRef.current
    return {
      time_ms: 0,
      playing: false,
      rate: 1,
      loop: null,
      regions: [],
      annotations: s.notes,
      index: s.activeIndex,
      count: spec.items.length,
      lightbox_open: s.lightboxOpen,
      zoom: s.zoomFactor,
      ...(spec.mode === 'compare' ? { compare_position: s.comparePosition } : {}),
    }
  }, [spec.items.length, spec.mode])

  useMediaImageControl(
    [artifact.call_id, artifact.id],
    useMemo(
      () => ({
        open: handleControlOpen,
        ...(spec.mode === 'compare' ? { compare: handleControlCompare } : {}),
        zoom: handleControlZoom,
        snapshot: handleControlSnapshot,
        state: handleControlState,
      }),
      [
        spec.mode,
        handleControlOpen,
        handleControlCompare,
        handleControlZoom,
        handleControlSnapshot,
        handleControlState,
      ],
    ),
  )

  const handleCopy = () => {
    if (!activeSrc) return
    const { clipboard } = navigator
    if (typeof ClipboardItem === 'undefined' || !clipboard?.write) {
      toast.error('Copying images is not supported here')
      return
    }
    const pngPromise = imageToPngBlob(activeSrc, activeImgRef.current)
    void clipboard
      .write([new ClipboardItem({ 'image/png': pngPromise })])
      .then(() => {
        setCopied(true)
        toast.message('Copied image')
        clearTimeout(copiedTimer.current)
        copiedTimer.current = window.setTimeout(() => setCopied(false), 1800)
      })
      .catch((err: unknown) => {
        toast.error(err instanceof Error ? err.message : 'Could not copy image')
      })
  }

  const handleDownload = () => {
    if (!activeSrc) return
    void downloadImage(activeSrc, activeItem.name || 'image.png').catch((err: unknown) => {
      toast.error(err instanceof Error ? err.message : 'Could not download image')
    })
  }

  const iconBtn =
    'inline-flex size-7 items-center justify-center rounded-md text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-40'

  const compact = !fill

  return (
    <div
      className={cn(
        'flex min-w-0 flex-col gap-2 rounded-xl border border-border-subtle bg-layer-1/80 p-2.5 text-sm',
        fill && 'h-full rounded-none border-0 bg-transparent p-4',
        className,
      )}
      data-media-image-card={artifact.call_id}
    >
      {/* Top action strip */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          {spec.mode === 'compare' && (
            <span className="inline-flex shrink-0 items-center gap-1 rounded-md bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary">
              <SlidersHorizontal className="size-3" />
              Compare
            </span>
          )}
          {spec.mode === 'gallery' && (
            <span className="inline-flex shrink-0 items-center gap-1 rounded-md bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary tabular-nums">
              <Images className="size-3" />
              {activeIndex + 1}/{spec.items.length}
            </span>
          )}
          <span className="truncate text-xs font-medium text-foreground">
            {activeItem.title || artifact.title || activeItem.name}
          </span>
          {agentNotice && (
            <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[var(--share-amber)]/40 bg-[var(--share-amber)]/15 px-2 py-0.5 text-[10px] font-medium text-[var(--share-amber)]">
              <Sparkles className="size-2.5" />
              {agentNotice}
            </span>
          )}
        </div>

        <div className="flex items-center gap-0.5">
          {/* Zoom controls */}
          {spec.mode !== 'compare' && (
            <>
              <button
                type="button"
                className={iconBtn}
                title="Zoom out"
                aria-label="Zoom out"
                disabled={zoomFactor <= MIN_ZOOM}
                onClick={() => setZoomFactor((z) => clampZoom(z - 0.25))}
              >
                <ZoomOut className="size-3.5" />
              </button>
              {zoomFactor !== 1 && (
                <button
                  type="button"
                  className="inline-flex h-7 items-center gap-0.5 rounded-md px-1.5 font-mono text-[11px] tabular-nums text-fg-secondary hover:bg-layer-2 hover:text-foreground"
                  title="Reset zoom"
                  onClick={() => setZoomFactor(1)}
                >
                  {Math.round(zoomFactor * 100)}%
                  <RotateCcw className="size-3" />
                </button>
              )}
              <button
                type="button"
                className={iconBtn}
                title="Zoom in"
                aria-label="Zoom in"
                disabled={zoomFactor >= MAX_ZOOM}
                onClick={() => setZoomFactor((z) => clampZoom(z + 0.25))}
              >
                <ZoomIn className="size-3.5" />
              </button>
            </>
          )}

          {/* Annotate toggle */}
          <button
            type="button"
            className={cn(
              'inline-flex h-7 items-center gap-1 rounded-md px-2 text-xs transition-colors',
              annotateOpen
                ? 'bg-fg-accent text-fg-inverse'
                : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
            )}
            aria-pressed={annotateOpen}
            title={annotateOpen ? 'Hide annotation tools' : 'Annotate image'}
            onClick={() => setAnnotateOpen((v) => !v)}
          >
            <MessageSquarePlus className="size-3.5" />
            <span className="hidden sm:inline">Annotate</span>
            {notes.length > 0 && (
              <span
                className={cn(
                  'rounded-full px-1 font-mono text-[10px] tabular-nums',
                  annotateOpen ? 'bg-fg-inverse/20 text-fg-inverse' : 'bg-layer-2 text-fg-secondary',
                )}
              >
                {notes.length}
              </span>
            )}
          </button>

          <button
            type="button"
            className={iconBtn}
            title="Open lightbox"
            aria-label="Open lightbox"
            disabled={lightboxSlides.length === 0}
            onClick={() => setLightboxOpen(true)}
          >
            <Expand className="size-3.5" />
          </button>
          <button
            type="button"
            className={iconBtn}
            title="Copy image"
            aria-label="Copy image"
            disabled={!activeSrc}
            onClick={handleCopy}
          >
            {copied ? <Check className="size-3.5 text-success" /> : <Copy className="size-3.5" />}
          </button>
          <button
            type="button"
            className={iconBtn}
            title={saveLabel('image')}
            aria-label={saveLabel('image')}
            disabled={!activeSrc}
            onClick={handleDownload}
          >
            <Download className="size-3.5" />
          </button>
          {toolbar}
        </div>
      </div>

      {/* Main visual stage */}
      {spec.mode === 'compare' && !annotateOpen ? (
        compareBeforeSrc === null || activeSrc === null ? (
          <div className={cn('w-full animate-pulse rounded-lg bg-layer-2', compact ? 'h-48' : 'h-80')} />
        ) : compareBeforeSrc === '' || activeSrc === '' ? (
          <div className="rounded-lg bg-layer-2 px-3 py-4 text-center text-xs text-danger">
            Could not load comparison images
          </div>
        ) : (
          <ImageCompareCard
            beforeSrc={compareBeforeSrc}
            afterSrc={activeSrc}
            beforeLabel={spec.compareTo?.name ?? 'Before'}
            afterLabel={activeItem.name || 'After'}
            position={comparePosition}
            onPositionChange={setComparePosition}
            agentDriven={Boolean(agentNotice)}
            compact={compact}
            beforeImgRef={beforeImgRef}
            afterImgRef={afterImgRef}
          />
        )
      ) : (
        <>
          {/* Active image stage (single or selected gallery item, optionally wrapped in AnnotationLayer) */}
          <div
            className={cn(
              'relative flex items-center justify-center overflow-auto rounded-lg bg-layer-2/50',
              compact ? 'max-h-72' : 'min-h-0 flex-1',
            )}
          >
            {activeSrc === null ? (
              <div className={cn('w-full animate-pulse rounded-lg bg-layer-2', compact ? 'h-44' : 'h-80')} />
            ) : activeSrc === '' ? (
              <div className="px-3 py-6 text-xs text-danger">Could not load {activeItem.name}</div>
            ) : annotateOpen ? (
              <div className="w-full p-1.5">
                <AnnotationLayer
                  card={artifact.call_id}
                  session={artifact.session}
                  artifactPath={artifact.path}
                  notes={notes}
                  onNotesChange={setNotes}
                  enabled
                  readOnly={readOnly}
                  compact={compact}
                >
                  <img
                    ref={activeImgRef}
                    src={activeSrc}
                    alt={activeItem.title ?? activeItem.name}
                    draggable={false}
                    className={cn(
                      'mx-auto block max-w-full select-none rounded-lg object-contain transition-transform duration-150',
                      compact ? 'max-h-56' : 'max-h-[65vh]',
                    )}
                    style={zoomFactor !== 1 ? { transform: `scale(${zoomFactor})`, transformOrigin: 'center top' } : undefined}
                  />
                </AnnotationLayer>
              </div>
            ) : (
              <button
                type="button"
                className="group relative flex w-full cursor-zoom-in items-center justify-center p-1"
                aria-label={`Open ${activeItem.name} in lightbox`}
                onClick={() => setLightboxOpen(true)}
              >
                <img
                  ref={activeImgRef}
                  src={activeSrc}
                  alt={activeItem.title ?? activeItem.name}
                  draggable={false}
                  className={cn(
                    'block max-w-full rounded-lg object-contain transition-transform duration-150',
                    compact ? 'max-h-68' : 'max-h-[72vh]',
                  )}
                  style={zoomFactor !== 1 ? { transform: `scale(${zoomFactor})`, transformOrigin: 'center center' } : undefined}
                />
              </button>
            )}
          </div>

          {/* Gallery thumbnail strip when multiple images are present */}
          {spec.mode === 'gallery' && (
            <div
              className="grid grid-cols-4 gap-1.5 sm:grid-cols-6"
              role="listbox"
              aria-label="Gallery images"
            >
              {spec.items.map((item, idx) => {
                const thumbSrc = urls[item.path] ?? null
                const selected = idx === activeIndex
                return (
                  <button
                    key={`${item.path}-${idx}`}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    title={item.title ?? item.name}
                    onClick={() => setActiveIndex(idx)}
                    onDoubleClick={() => {
                      setActiveIndex(idx)
                      setLightboxOpen(true)
                    }}
                    className={cn(
                      'relative aspect-[4/3] overflow-hidden rounded-md border bg-layer-2 transition-all',
                      selected
                        ? 'border-fg-accent ring-2 ring-fg-accent/50'
                        : 'border-border-subtle opacity-80 hover:opacity-100',
                    )}
                  >
                    {thumbSrc === null ? (
                      <div className="size-full animate-pulse bg-layer-2" />
                    ) : thumbSrc === '' ? (
                      <div className="flex size-full items-center justify-center text-[10px] text-fg-tertiary">
                        {idx + 1}
                      </div>
                    ) : (
                      <img src={thumbSrc} alt={item.name} className="size-full object-cover" />
                    )}
                    <span className="absolute right-1 bottom-1 rounded bg-black/60 px-1 font-mono text-[9px] text-white tabular-nums">
                      {idx + 1}
                    </span>
                  </button>
                )
              })}
            </div>
          )}
        </>
      )}

      {/* Full-featured lightbox (yet-another-react-lightbox: zoom, pan, thumbnails, fullscreen, download) */}
      <ImageGalleryLightbox
        open={lightboxOpen}
        index={spec.mode === 'compare' ? Math.min(activeIndex, Math.max(0, lightboxSlides.length - 1)) : activeIndex}
        slides={lightboxSlides}
        zoomFactor={zoomFactor}
        onClose={() => setLightboxOpen(false)}
        onIndexChange={(nextIdx) => {
          if (spec.mode === 'gallery') setActiveIndex(nextIdx)
        }}
        onZoomChange={(nextZoom) => setZoomFactor(clampZoom(nextZoom))}
      />
    </div>
  )
}
