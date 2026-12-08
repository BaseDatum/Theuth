import 'yet-another-react-lightbox/styles.css'
import 'yet-another-react-lightbox/plugins/thumbnails.css'
import Lightbox, { type ZoomRef } from 'yet-another-react-lightbox'
import Download from 'yet-another-react-lightbox/plugins/download'
import Fullscreen from 'yet-another-react-lightbox/plugins/fullscreen'
import Thumbnails from 'yet-another-react-lightbox/plugins/thumbnails'
import Zoom from 'yet-another-react-lightbox/plugins/zoom'
import { useEffect, useMemo, useRef } from 'react'
import { downloadImage } from '@/components/editor/ImageLightbox'
import { notify as toast } from '@/lib/notify'
import { lightboxSafeAreaStyles } from './lightboxSafeArea'

export interface LightboxSlideItem {
  src: string
  alt?: string
  title?: string
  filename?: string
}

export interface ImageGalleryLightboxProps {
  open: boolean
  index: number
  slides: readonly LightboxSlideItem[]
  /** Optional zoom factor synced from agent `zoom{factor}` commands. */
  zoomFactor?: number
  onClose: () => void
  onIndexChange?: (index: number) => void
  onZoomChange?: (factor: number) => void
}

/**
 * Multi-image lightbox built on `yet-another-react-lightbox` with Zoom, Pan, Thumbnails,
 * Fullscreen, and Tauri-safe Download (reusing `downloadImage` from `components/editor/ImageLightbox.tsx`).
 */
export function ImageGalleryLightbox({
  open,
  index,
  slides,
  zoomFactor,
  onClose,
  onIndexChange,
  onZoomChange,
}: ImageGalleryLightboxProps) {
  const zoomRef = useRef<ZoomRef>(null)

  // Apply agent-driven zoom changes live when the lightbox is open.
  useEffect(() => {
    if (!open || typeof zoomFactor !== 'number' || !Number.isFinite(zoomFactor)) return
    const timer = window.setTimeout(() => {
      const zr = zoomRef.current
      if (!zr || zr.disabled) return
      const clamped = Math.min(zr.maxZoom, Math.max(zr.minZoom, zoomFactor))
      if (Math.abs(zr.zoom - clamped) > 0.02) {
        zr.changeZoom(clamped, false)
      }
    }, 60)
    return () => clearTimeout(timer)
  }, [open, zoomFactor, index])

  const yarlSlides = useMemo(
    () =>
      slides.map((s) => ({
        src: s.src,
        alt: s.alt ?? s.title ?? s.filename ?? '',
        download: {
          url: s.src,
          filename: s.filename ?? s.title ?? 'image.png',
        },
      })),
    [slides],
  )

  const safeArea = useMemo(lightboxSafeAreaStyles, [])

  const plugins = useMemo(
    () => (slides.length > 1 ? [Zoom, Thumbnails, Fullscreen, Download] : [Zoom, Fullscreen, Download]),
    [slides.length],
  )

  return (
    <Lightbox
      open={open}
      close={onClose}
      index={Math.min(Math.max(0, index), Math.max(0, yarlSlides.length - 1))}
      slides={yarlSlides}
      plugins={plugins}
      // Two slides loop onto each other, and the thumbnail strip then draws the neighbour on both sides (after, before, after).
      carousel={{ finite: yarlSlides.length <= 2 }}
      zoom={{
        ref: zoomRef,
        minZoom: 0.5,
        maxZoomPixelRatio: 5,
        scrollToZoom: true,
      }}
      thumbnails={{
        position: 'bottom',
        width: 72,
        height: 54,
        borderRadius: 6,
        padding: 2,
        gap: 8,
      }}
      download={{
        download: ({ slide }) => {
          const filename =
            (typeof slide.download === 'object' && slide.download?.filename) || slide.alt || 'image.png'
          void downloadImage(slide.src, filename).catch((err: unknown) => {
            toast.error(err instanceof Error ? err.message : 'Could not download image')
          })
        },
      }}
      on={{
        view: ({ index: nextIdx }) => onIndexChange?.(nextIdx),
        zoom: ({ zoom }) => onZoomChange?.(zoom),
      }}
      styles={{
        ...safeArea,
        container: {
          backgroundColor: 'rgba(18, 16, 14, 0.88)',
          backdropFilter: 'blur(8px)',
        },
        thumbnailsContainer: {
          backgroundColor: 'rgba(28, 25, 21, 0.92)',
        },
      }}
    />
  )
}
