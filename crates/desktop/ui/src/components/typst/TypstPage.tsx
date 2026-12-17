// Design 250 §7: one compiled page — its sanitised SVG as an `<img>` in a box of the page's aspect ratio (no layout
// shift while a page is replaced), white paper under it. A click reports the point in pt from the page's top-left.
import { memo, useMemo } from 'react'
import type { Page } from '@/lib/typst-types'
import { cn } from '@/lib/utils'
import { svgDataUrl } from './sanitize-svg'

/** CSS px per typographic point. */
export const PX_PER_PT = 96 / 72

type Props = {
  page: Page
  /** Width in CSS px at 100%; the page never grows past it and shrinks to its column. */
  maxWidth?: number
  className?: string
  /** A click at (`xPt`, `yPt`) on the page. */
  onPoint?: (page: number, xPt: number, yPt: number) => void
}

export const TypstPage = memo(function TypstPage({ page, maxWidth = page.widthPt * PX_PER_PT, className, onPoint }: Props) {
  const src = useMemo(() => (page.svg ? svgDataUrl(page.svg) : ''), [page.svg])
  return (
    <div
      data-page={page.index}
      className={cn('relative w-full overflow-hidden bg-white shadow-sm ring-1 ring-black/10', className)}
      style={{ aspectRatio: `${page.widthPt} / ${page.heightPt}`, maxWidth }}
    >
      {src ? (
        <img
          src={src}
          alt={`Page ${page.index + 1}`}
          draggable={false}
          className={cn('block size-full select-none', onPoint && 'cursor-text')}
          onClick={
            onPoint &&
            ((e) => {
              const r = e.currentTarget.getBoundingClientRect()
              if (r.width <= 0 || r.height <= 0) return
              onPoint(page.index, ((e.clientX - r.left) / r.width) * page.widthPt, ((e.clientY - r.top) / r.height) * page.heightPt)
            })
          }
        />
      ) : (
        <div className="size-full animate-pulse bg-neutral-100" />
      )}
    </div>
  )
})
