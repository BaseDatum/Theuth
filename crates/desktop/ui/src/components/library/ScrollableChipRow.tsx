import { ChevronLeft, ChevronRight } from 'lucide-react'
import { type ReactNode, type WheelEvent, useCallback, useEffect, useRef, useState } from 'react'
import { cn } from '@/lib/utils'

/** Tolerance in CSS pixels for sub-pixel rounding of `scrollLeft + clientWidth` vs `scrollWidth`. */
export const OVERFLOW_EPSILON = 2

export interface ChipRowScrollMetrics {
  scrollLeft: number
  clientWidth: number
  scrollWidth: number
}

export interface ChipRowOverflow {
  canScrollLeft: boolean
  canScrollRight: boolean
  /** Smooth-scroll step (~80% of visible width) when clicking a chevron button. */
  scrollStep: number
}

const NO_OVERFLOW: ChipRowOverflow = {
  canScrollLeft: false,
  canScrollRight: false,
  scrollStep: 0,
}

/**
 * Pure overflow calculation for a horizontally scrollable chip strip.
 * Factored out so show/hide indicator logic is unit-testable without DOM layout (jsdom).
 */
export function computeChipRowOverflow(metrics: ChipRowScrollMetrics): ChipRowOverflow {
  const { scrollLeft, clientWidth, scrollWidth } = metrics
  if (
    !Number.isFinite(clientWidth) ||
    !Number.isFinite(scrollWidth) ||
    clientWidth <= 0 ||
    scrollWidth <= clientWidth + OVERFLOW_EPSILON
  ) {
    return NO_OVERFLOW
  }
  const maxScroll = scrollWidth - clientWidth
  const clampedLeft = Math.max(0, Math.min(Number.isFinite(scrollLeft) ? scrollLeft : 0, maxScroll))
  return {
    canScrollLeft: clampedLeft > OVERFLOW_EPSILON,
    canScrollRight: clampedLeft < maxScroll - OVERFLOW_EPSILON,
    scrollStep: Math.max(1, Math.round(clientWidth * 0.8)),
  }
}

export interface ScrollableChipRowProps {
  children: ReactNode
  role?: string
  'aria-label'?: string
  /** Outer relative wrapper classes (borders, background, layout). */
  className?: string
  /** Inner scrollable track classes (padding, gap). */
  trackClassName?: string
  /** Theme CSS variable/color used for the edge fade gradients (defaults to `var(--bg-page)`). */
  fadeColor?: string
  /** Optional `data-*` attribute key placed on the inner scrollable track for testing/hooks. */
  dataAttr?: 'data-library-type-chips' | 'data-library-sub-chips'
  /** Optional compact chevron button size for tighter secondary strips. */
  compact?: boolean
}

/**
 * Horizontally scrollable chip strip with scrollbar hidden, theme-aware left/right fade gradients,
 * clickable chevron scroll buttons (~80% visible width), ResizeObserver recomputation, and
 * Shift+wheel / trackpad horizontal scroll support.
 */
export function ScrollableChipRow({
  children,
  role = 'group',
  'aria-label': ariaLabel,
  className,
  trackClassName,
  fadeColor = 'var(--bg-page)',
  dataAttr,
  compact = false,
}: ScrollableChipRowProps) {
  const scrollRef = useRef<HTMLDivElement | null>(null)
  const contentRef = useRef<HTMLDivElement | null>(null)
  const [overflow, setOverflow] = useState<ChipRowOverflow>(NO_OVERFLOW)

  const recompute = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    const next = computeChipRowOverflow({
      scrollLeft: el.scrollLeft,
      clientWidth: el.clientWidth,
      scrollWidth: el.scrollWidth,
    })
    setOverflow((prev) =>
      prev.canScrollLeft === next.canScrollLeft &&
      prev.canScrollRight === next.canScrollRight &&
      prev.scrollStep === next.scrollStep
        ? prev
        : next,
    )
  }, [])

  useEffect(() => {
    recompute()
    const el = scrollRef.current
    const content = contentRef.current
    if (!el) return

    const onScroll = () => recompute()
    el.addEventListener('scroll', onScroll, { passive: true })

    let ro: ResizeObserver | null = null
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(() => recompute())
      ro.observe(el)
      if (content) ro.observe(content)
    }

    return () => {
      el.removeEventListener('scroll', onScroll)
      ro?.disconnect()
    }
  }, [recompute])

  // Re-evaluate whenever children change (e.g. async sources arriving or sub-types appearing).
  useEffect(() => {
    recompute()
  }, [children, recompute])

  const scrollByDirection = (dir: -1 | 1) => {
    const el = scrollRef.current
    if (!el) return
    const step = overflow.scrollStep || Math.max(1, Math.round(el.clientWidth * 0.8))
    if (typeof el.scrollBy === 'function') {
      el.scrollBy({ left: dir * step, behavior: 'smooth' })
    } else {
      el.scrollLeft += dir * step
    }
  }

  const handleWheel = (e: WheelEvent<HTMLDivElement>) => {
    const el = scrollRef.current
    if (!el) return
    // Trackpad horizontal gestures carry `deltaX` natively; map Shift+vertical wheel for mice.
    if (e.shiftKey && e.deltaX === 0 && e.deltaY !== 0 && el.scrollWidth > el.clientWidth + OVERFLOW_EPSILON) {
      e.preventDefault()
      el.scrollLeft += e.deltaY
    }
  }

  const trackData = dataAttr ? { [dataAttr]: '' } : undefined
  const btnSize = compact ? 'size-5' : 'size-6'
  const iconSize = compact ? 'size-3' : 'size-3.5'

  return (
    <div className={cn('relative min-w-0', className)}>
      <div
        ref={scrollRef}
        role={role}
        aria-label={ariaLabel}
        onWheel={handleWheel}
        {...trackData}
        className="overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
      >
        <div ref={contentRef} className={cn('flex w-max items-center', trackClassName)}>
          {children}
        </div>
      </div>

      {overflow.canScrollLeft && (
        <div
          data-chip-overflow="left"
          className="pointer-events-none absolute inset-y-0 left-0 z-10 flex items-center pl-1.5 pr-5"
          style={{
            background: `linear-gradient(to right, ${fadeColor} 58%, transparent)`,
          }}
        >
          <button
            type="button"
            data-chip-scroll="left"
            aria-label="Scroll chips left"
            onClick={() => scrollByDirection(-1)}
            className={cn(
              'pointer-events-auto inline-flex items-center justify-center rounded-full border border-border-default bg-layer-1 text-fg-secondary shadow-xs hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
              btnSize,
            )}
          >
            <ChevronLeft className={iconSize} aria-hidden />
          </button>
        </div>
      )}

      {overflow.canScrollRight && (
        <div
          data-chip-overflow="right"
          className="pointer-events-none absolute inset-y-0 right-0 z-10 flex items-center pl-5 pr-1.5"
          style={{
            background: `linear-gradient(to left, ${fadeColor} 58%, transparent)`,
          }}
        >
          <button
            type="button"
            data-chip-scroll="right"
            aria-label="Scroll chips right"
            onClick={() => scrollByDirection(1)}
            className={cn(
              'pointer-events-auto inline-flex items-center justify-center rounded-full border border-border-default bg-layer-1 text-fg-secondary shadow-xs hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
              btnSize,
            )}
          >
            <ChevronRight className={iconSize} aria-hidden />
          </button>
        </div>
      )}
    </div>
  )
}
