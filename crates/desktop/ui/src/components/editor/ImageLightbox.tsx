import { Check, Copy, Download, RotateCcw, X, ZoomIn, ZoomOut } from 'lucide-react'
import { type PointerEvent as ReactPointerEvent, useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { createRoot, type Root } from 'react-dom/client'
import { openLink } from '@/lib/open-link'
import { blobOfUrl, extOf, peekBlob, saveBlob, saveLabel, saveOrOfferShare, sharesFiles, triggerDownload } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { isDesktop } from '@/lib/platform'
import { useConnection } from '@/store/connection'
import { cn } from 'cn'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { safeChromeStyle } from '@/components/ui/safe-chrome'

export type ImageLightboxProps = {
  open: boolean
  /** Resolved image URL (may start empty while `resolveSrc` is pending). */
  src: string
  /** Optional async resolver when the block's `<img>` has not finished resolving yet. */
  resolveSrc?: () => Promise<string>
  /** Original filename or alt text. */
  name?: string
  /** Optional caption shown below the image. */
  caption?: string
  onClose: () => void
}

const MIN_ZOOM = 0.5
const MAX_ZOOM = 5
const ZOOM_STEP = 0.25

const clampZoom = (z: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Math.round(z * 100) / 100))

function inferFilename(name: string | undefined, src: string): string {
  const trimmed = name?.trim()
  if (trimmed) return trimmed
  try {
    const u = new URL(src, 'http://localhost')
    const seg = u.pathname.split('/').pop()
    if (seg && seg.includes('.')) return decodeURIComponent(seg)
  } catch {
    // ignore malformed URLs
  }
  return 'image.png'
}

/**
 * Convert a loaded image (or fetchable URL) into a `image/png` Blob for `ClipboardItem`.
 * Invoked synchronously inside the click handler so the returned Promise is handed directly to
 * `navigator.clipboard.write([new ClipboardItem({ 'image/png': ... })])` before WebKit's user gesture expires.
 */
export function imageToPngBlob(src: string, imgEl?: HTMLImageElement | null): Promise<Blob> {
  const drawToPng = (el: HTMLImageElement): Promise<Blob> => {
    const w = el.naturalWidth || el.width
    const h = el.naturalHeight || el.height
    if (!w || !h) return Promise.reject(new Error('Image has not finished loading'))
    const canvas = document.createElement('canvas')
    canvas.width = w
    canvas.height = h
    const ctx = canvas.getContext('2d')
    if (!ctx) return Promise.reject(new Error('Canvas unavailable'))
    ctx.drawImage(el, 0, 0, w, h)
    return new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new Error('Could not encode PNG'))), 'image/png')
    })
  }

  return (async () => {
    if (imgEl && imgEl.complete && imgEl.naturalWidth > 0) {
      try {
        return await drawToPng(imgEl)
      } catch {
        // Cross-origin tainted canvas or unsupported format: fall back to fetch.
      }
    }
    const res = await fetch(src)
    if (!res.ok) throw new Error(`Could not load image (${res.status})`)
    const blob = await res.blob()
    if (blob.type === 'image/png') return blob
    if (typeof URL.createObjectURL !== 'function') return blob
    const objUrl = URL.createObjectURL(blob)
    try {
      const img = new Image()
      await new Promise<void>((resolve, reject) => {
        img.onload = () => resolve()
        img.onerror = () => reject(new Error('Could not decode image'))
        img.src = objUrl
      })
      return await drawToPng(img)
    } finally {
      URL.revokeObjectURL(objUrl)
    }
  })()
}

/**
 * Tauri-safe image download: on desktop shells, persists via `saveBlob` (attachment store + Finder reveal);
 * on iOS, opens the share sheet (`saveOrOfferShare`: in the tap when `src` is a cached blob, else after a "Share" toast);
 * on web/mobile (or when disconnected), triggers a standard `<a download>` (or external open for cross-origin URLs).
 */
export async function downloadImage(src: string, filename: string): Promise<void> {
  if (!src) return
  if (sharesFiles()) {
    try {
      await saveOrOfferShare(filename, peekBlob(src), () => blobOfUrl(src))
    } catch (err) {
      if (!/^https?:/i.test(src)) throw err
      void openLink(src, { forceSystem: true })
    }
    return
  }
  if (isDesktop()) {
    const api = useConnection.getState().api
    if (api) {
      try {
        const res = await fetch(src)
        if (!res.ok) throw new Error(`HTTP ${res.status}`)
        const blob = await res.blob()
        const ext = extOf(filename) || (blob.type.split(/[/;]/)[1] ?? 'png').replace('jpeg', 'jpg')
        const stem = ext && filename.toLowerCase().endsWith(`.${ext}`) ? filename.slice(0, -(ext.length + 1)) : filename
        await saveBlob(api, blob, stem || 'image', ext || 'png')
        return
      } catch (err) {
        if (/^https?:/i.test(src)) {
          void openLink(src, { forceSystem: true })
          return
        }
        throw err
      }
    }
  }
  if (/^https?:/i.test(src)) {
    try {
      const res = await fetch(src)
      if (!res.ok) throw new Error(`HTTP ${res.status}`)
      const blob = await res.blob()
      const objUrl = URL.createObjectURL(blob)
      triggerDownload(objUrl, filename)
      setTimeout(() => URL.revokeObjectURL(objUrl), 1000)
      return
    } catch {
      void openLink(src, { forceSystem: true })
      return
    }
  }
  triggerDownload(src, filename)
}

function getFocusable(root: HTMLElement): HTMLElement[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>(
      'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
    ),
  )
}

/**
 * Full-window image lightbox portaled to `document.body`: dimmed blurred backdrop, viewport-fit image,
 * wheel/pinch/button zoom + pan, synchronous ClipboardItem PNG copy, Tauri-safe download, caption,
 * keyboard shortcuts (Esc, +/-, 0), and focus trap (`aria-modal="true"`).
 */
export function ImageLightbox({ open, src: initialSrc, resolveSrc, name, caption, onClose }: ImageLightboxProps) {
  const [resolvedSrc, setResolvedSrc] = useState(initialSrc)
  const [loadError, setLoadError] = useState(false)
  const [zoom, setZoom] = useState(1)
  const [pan, setPan] = useState({ x: 0, y: 0 })
  const [dragging, setDragging] = useState(false)
  const [copied, setCopied] = useState(false)

  const dialogRef = useRef<HTMLDivElement>(null)
  const stageRef = useRef<HTMLDivElement>(null)
  const closeBtnRef = useRef<HTMLButtonElement>(null)
  const imgRef = useRef<HTMLImageElement>(null)
  const copiedTimer = useRef<number | undefined>(undefined)

  // Active pointers for pan (1 pointer when zoomed) and pinch (2 pointers).
  const pointers = useRef(new Map<number, { x: number; y: number }>())
  const dragStart = useRef<{ x: number; y: number; panX: number; panY: number; moved: boolean } | null>(null)
  const pinchStart = useRef<{ dist: number; zoom: number } | null>(null)
  const suppressBackdropClick = useRef(false)

  useEffect(() => {
    setResolvedSrc(initialSrc)
    setLoadError(false)
    setZoom(1)
    setPan({ x: 0, y: 0 })
  }, [initialSrc, open])

  useEffect(() => {
    if (!open || resolvedSrc || !resolveSrc) return
    let active = true
    void resolveSrc()
      .then((next) => {
        if (active && next) setResolvedSrc(next)
      })
      .catch(() => {
        if (active) setLoadError(true)
      })
    return () => {
      active = false
    }
  }, [open, resolvedSrc, resolveSrc])

  // Focus trap + restore focus on close + keyboard shortcuts (Esc, +/-, 0).
  useEffect(() => {
    if (!open) return
    const previouslyFocused = document.activeElement instanceof HTMLElement ? document.activeElement : null
    closeBtnRef.current?.focus()

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        e.stopPropagation()
        onClose()
        return
      }
      if (e.key === '+' || e.key === '=') {
        e.preventDefault()
        setZoom((z) => clampZoom(z + ZOOM_STEP))
        return
      }
      if (e.key === '-' || e.key === '_') {
        e.preventDefault()
        setZoom((z) => {
          const next = clampZoom(z - ZOOM_STEP)
          if (next <= 1) setPan({ x: 0, y: 0 })
          return next
        })
        return
      }
      if (e.key === '0') {
        e.preventDefault()
        setZoom(1)
        setPan({ x: 0, y: 0 })
        return
      }
      if (e.key === 'Tab' && dialogRef.current) {
        const focusable = getFocusable(dialogRef.current)
        if (focusable.length === 0) {
          e.preventDefault()
          return
        }
        const first = focusable[0]!
        const last = focusable[focusable.length - 1]!
        const current = document.activeElement
        if (e.shiftKey) {
          if (current === first || !dialogRef.current.contains(current)) {
            e.preventDefault()
            last.focus()
          }
        } else {
          if (current === last || !dialogRef.current.contains(current)) {
            e.preventDefault()
            first.focus()
          }
        }
      }
    }

    document.addEventListener('keydown', onKeyDown, true)
    return () => {
      document.removeEventListener('keydown', onKeyDown, true)
      clearTimeout(copiedTimer.current)
      previouslyFocused?.focus?.()
    }
  }, [open, onClose])

  // Non-passive wheel listener so scroll / trackpad pinch zooms smoothly without scrolling the note behind it.
  useEffect(() => {
    if (!open) return
    const el = stageRef.current
    if (!el) return
    const onWheel = (e: WheelEvent) => {
      e.preventDefault()
      const factor = e.ctrlKey ? -e.deltaY * 0.01 : -e.deltaY * 0.0025
      setZoom((z) => {
        const next = clampZoom(z * (1 + factor))
        if (next <= 1) setPan({ x: 0, y: 0 })
        return next
      })
    }
    el.addEventListener('wheel', onWheel, { passive: false })
    return () => el.removeEventListener('wheel', onWheel)
  }, [open])

  const resetView = useCallback(() => {
    setZoom(1)
    setPan({ x: 0, y: 0 })
  }, [])

  const zoomIn = useCallback(() => setZoom((z) => clampZoom(z + ZOOM_STEP)), [])
  const zoomOut = useCallback(() => {
    setZoom((z) => {
      const next = clampZoom(z - ZOOM_STEP)
      if (next <= 1) setPan({ x: 0, y: 0 })
      return next
    })
  }, [])

  const handleCopy = () => {
    if (!resolvedSrc) return
    const { clipboard } = navigator
    if (typeof ClipboardItem === 'undefined' || !clipboard?.write) {
      toast.error('Copying images is not supported here')
      return
    }
    // Start the clipboard write synchronously inside the click gesture (required by WebKit/WKWebView).
    const pngPromise = imageToPngBlob(resolvedSrc, imgRef.current)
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
    if (!resolvedSrc) return
    const filename = inferFilename(name, resolvedSrc)
    void downloadImage(resolvedSrc, filename).catch((err: unknown) => {
      toast.error(err instanceof Error ? err.message : 'Could not download image')
    })
  }

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 && e.pointerType === 'mouse') return
    pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY })
    if (pointers.current.size === 2) {
      const [a, b] = Array.from(pointers.current.values())
      if (a && b) {
        pinchStart.current = { dist: Math.hypot(b.x - a.x, b.y - a.y) || 1, zoom }
      }
      dragStart.current = null
      setDragging(false)
      return
    }
    if (zoom > 1) {
      e.currentTarget.setPointerCapture?.(e.pointerId)
      dragStart.current = { x: e.clientX, y: e.clientY, panX: pan.x, panY: pan.y, moved: false }
      setDragging(true)
    }
  }

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!pointers.current.has(e.pointerId)) return
    pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY })
    if (pointers.current.size === 2 && pinchStart.current) {
      const [a, b] = Array.from(pointers.current.values())
      if (a && b) {
        const dist = Math.hypot(b.x - a.x, b.y - a.y)
        const next = clampZoom(pinchStart.current.zoom * (dist / pinchStart.current.dist))
        setZoom(next)
        if (next <= 1) setPan({ x: 0, y: 0 })
      }
      return
    }
    if (dragStart.current) {
      const dx = e.clientX - dragStart.current.x
      const dy = e.clientY - dragStart.current.y
      if (Math.hypot(dx, dy) > 4) dragStart.current.moved = true
      setPan({ x: dragStart.current.panX + dx, y: dragStart.current.panY + dy })
    }
  }

  const onPointerEnd = (e: ReactPointerEvent<HTMLDivElement>) => {
    pointers.current.delete(e.pointerId)
    if (pointers.current.size < 2) pinchStart.current = null
    if (dragStart.current) {
      if (dragStart.current.moved) {
        suppressBackdropClick.current = true
        setTimeout(() => {
          suppressBackdropClick.current = false
        }, 0)
      }
      dragStart.current = null
      setDragging(false)
    }
  }

  if (!open || typeof document === 'undefined') return null

  const label = caption?.trim() || name?.trim() || 'Image preview'
  const isDefaultView = zoom === 1 && pan.x === 0 && pan.y === 0

  const iconBtn =
    'inline-flex size-8 items-center justify-center rounded-md text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-accent disabled:pointer-events-none disabled:opacity-40 pointer-coarse:size-10'

  return createPortal(
    <div
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label={label}
      data-image-lightbox
      className="note-lightbox-backdrop fixed inset-0 z-50 flex flex-col bg-black/75 backdrop-blur-md"
      style={safeChromeStyle(undefined, undefined)}
      onClick={(e) => {
        if (suppressBackdropClick.current) return
        if (e.target === e.currentTarget || e.target === stageRef.current) onClose()
      }}
    >
      {/* Top chrome: filename on the left, controls pill on the right. */}
      <div className="pointer-events-none z-10 flex items-center justify-between gap-3 px-4 pt-3 pb-2">
        {name?.trim() ? (
          <div className="pointer-events-auto max-w-[45vw] truncate rounded-lg border border-border-subtle bg-elevated/90 px-3 py-1.5 text-xs font-medium text-foreground shadow-sm backdrop-blur-md">
            {name}
          </div>
        ) : (
          <span />
        )}
        <div
          role="toolbar"
          aria-label="Image controls"
          className="pointer-events-auto flex items-center gap-0.5 rounded-xl border border-border-subtle bg-elevated/90 p-1 text-foreground shadow-lg backdrop-blur-md"
        >
          <button type="button" className={iconBtn} aria-label="Zoom out" title="Zoom out (-)" disabled={zoom <= MIN_ZOOM} onClick={zoomOut}>
            <ZoomOut className="size-4" />
          </button>
          <button
            type="button"
            className="inline-flex h-8 min-w-[3.25rem] items-center justify-center rounded-md px-1.5 font-mono text-xs tabular-nums text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-accent disabled:pointer-events-none disabled:opacity-60 pointer-coarse:h-10"
            aria-label="Reset zoom"
            title="Reset zoom (0)"
            disabled={isDefaultView}
            onClick={resetView}
          >
            {Math.round(zoom * 100)}%
          </button>
          <button type="button" className={iconBtn} aria-label="Zoom in" title="Zoom in (+)" disabled={zoom >= MAX_ZOOM} onClick={zoomIn}>
            <ZoomIn className="size-4" />
          </button>
          {!isDefaultView && (
            <button type="button" className={iconBtn} aria-label="Fit to viewport" title="Fit to viewport (0)" onClick={resetView}>
              <RotateCcw className="size-3.5" />
            </button>
          )}
          <span className="mx-1 h-4 w-px bg-border-subtle" aria-hidden />
          <button type="button" className={iconBtn} aria-label="Copy image" title="Copy image" disabled={!resolvedSrc || loadError} onClick={handleCopy}>
            {copied ? <Check className="size-4 text-success" /> : <Copy className="size-4" />}
          </button>
          <button type="button" className={iconBtn} aria-label={saveLabel('image')} title={saveLabel()} disabled={!resolvedSrc || loadError} onClick={handleDownload}>
            <Download className="size-4" />
          </button>
          <span className="mx-1 h-4 w-px bg-border-subtle" aria-hidden />
          <button ref={closeBtnRef} type="button" className={iconBtn} aria-label="Close" title="Close (Esc)" onClick={onClose}>
            <X className="size-4" />
          </button>
        </div>
      </div>

      {/* Main viewport-fit stage */}
      <div
        ref={stageRef}
        data-pinch-zoom=""
        {...noSidebarSwipe}
        className="note-lightbox-stage relative flex min-h-0 flex-1 items-center justify-center overflow-hidden px-4 py-2"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerEnd}
        onPointerCancel={onPointerEnd}
      >
        {!resolvedSrc && !loadError && <div className="h-64 w-96 max-w-full animate-pulse rounded-xl bg-layer-2/80" aria-label="Loading image" />}
        {loadError && (
          <div className="rounded-xl border border-border-subtle bg-elevated px-4 py-3 text-sm text-fg-secondary shadow-md">
            Could not load image{name ? `: ${name}` : ''}
          </div>
        )}
        {resolvedSrc && !loadError && (
          <img
            ref={imgRef}
            src={resolvedSrc}
            alt={label}
            draggable={false}
            onError={() => setLoadError(true)}
            onDoubleClick={(e) => {
              e.stopPropagation()
              if (zoom > 1) resetView()
              else setZoom(2)
            }}
            className={cn(
              'max-h-[calc(100dvh-7.5rem)] max-w-[calc(100vw-3rem)] rounded-lg object-contain shadow-2xl select-none',
              zoom > 1 ? (dragging ? 'cursor-grabbing' : 'cursor-grab') : 'cursor-zoom-in',
              !dragging && 'transition-transform duration-150 ease-out',
            )}
            style={{
              transform: `translate3d(${pan.x}px, ${pan.y}px, 0) scale(${zoom})`,
            }}
          />
        )}
      </div>

      {/* Caption below the image */}
      {caption?.trim() && (
        <div className="pointer-events-none z-10 flex justify-center px-4 pt-1 pb-4">
          <p
            data-lightbox-caption
            className="pointer-events-auto m-0 max-w-2xl rounded-lg border border-border-subtle bg-elevated/90 px-3.5 py-1.5 text-center text-sm text-foreground shadow-sm backdrop-blur-md"
          >
            {caption}
          </p>
        </div>
      )}
    </div>,
    document.body,
  )
}

let activeClose: (() => void) | null = null

/**
 * Self-contained imperative launcher for DOM block renderers (`ImageBlock.ts`): mounts `ImageLightbox`
 * in a dedicated `document.body` container without needing any host state in `Editor.tsx`.
 */
export function openImageLightbox(props: Omit<ImageLightboxProps, 'open' | 'onClose'>): () => void {
  activeClose?.()
  const host = document.createElement('div')
  host.dataset.imageLightboxHost = ''
  document.body.appendChild(host)
  const root: Root = createRoot(host)
  let closed = false

  const close = () => {
    if (closed) return
    closed = true
    if (activeClose === close) activeClose = null
    root.unmount()
    host.remove()
  }

  activeClose = close
  root.render(<ImageLightbox {...props} open onClose={close} />)
  return close
}
