import {
  ReactCompareSlider,
  ReactCompareSliderHandle,
  ReactCompareSliderImage,
  useReactCompareSliderContext,
} from 'react-compare-slider'
import { useEffect, useRef } from 'react'
import { cn } from '@/lib/utils'

export interface ImageCompareCardProps {
  /** Primary ("after") image URL. */
  afterSrc: string
  /** Comparison ("before") image URL. */
  beforeSrc: string
  afterLabel?: string
  beforeLabel?: string
  /** Controlled slider position in `0..1` (contract §2). */
  position: number
  /** Callback when user drags or keyboard-moves the slider (`0..1`). */
  onPositionChange?: (position: number) => void
  /** Highlight when driven by agent control. */
  agentDriven?: boolean
  /** Compact height inside chat cards vs full viewer height. */
  compact?: boolean
  className?: string
  beforeImgRef?: React.RefObject<HTMLImageElement | null>
  afterImgRef?: React.RefObject<HTMLImageElement | null>
}

function clamp01(n: number): number {
  if (!Number.isFinite(n)) return 0.5
  return Math.min(1, Math.max(0, n))
}

/**
 * Custom handle that bridges external `0..1` position changes (e.g. from `media:control compare{position}`)
 * into `react-compare-slider` v4's internal context (`setPosition`), while preserving smooth user drag.
 */
function ControlledCompareHandle({
  targetPct,
  agentDriven,
}: {
  targetPct: number
  agentDriven?: boolean
}) {
  const { setPosition, isDragging, position } = useReactCompareSliderContext()
  const lastApplied = useRef<number>(targetPct)

  useEffect(() => {
    if (isDragging) return
    if (Math.abs(targetPct - lastApplied.current) < 0.01 && Math.abs(targetPct - position.current) < 0.25) {
      return
    }
    lastApplied.current = targetPct
    setPosition(targetPct)
  }, [targetPct, isDragging, position, setPosition])

  return (
    <ReactCompareSliderHandle
      buttonStyle={{
        backdropFilter: 'blur(6px)',
        backgroundColor: 'var(--bg-elevated)',
        border: `2px solid ${agentDriven ? 'var(--share-amber)' : 'var(--fg-accent)'}`,
        color: agentDriven ? 'var(--share-amber)' : 'var(--fg-accent)',
        boxShadow: '0 2px 10px rgba(0, 0, 0, 0.25)',
        width: 34,
        height: 34,
      }}
      linesStyle={{
        backgroundColor: agentDriven ? 'var(--share-amber)' : 'var(--fg-accent)',
        width: 2,
      }}
    />
  )
}

/**
 * Before/after comparison card backed by `react-compare-slider`, themed with theuth CSS variables.
 */
export function ImageCompareCard({
  afterSrc,
  beforeSrc,
  afterLabel = 'After',
  beforeLabel = 'Before',
  position,
  onPositionChange,
  agentDriven = false,
  compact = true,
  className,
  beforeImgRef,
  afterImgRef,
}: ImageCompareCardProps) {
  const clamped = clamp01(position)
  const pct = Math.round(clamped * 1000) / 10

  return (
    <div
      className={cn(
        'relative overflow-hidden rounded-lg border border-border-subtle bg-layer-2/60',
        agentDriven && 'ring-2 ring-[var(--share-amber)]/70 transition-shadow',
        className,
      )}
      onClick={(e) => e.stopPropagation()}
    >
      <ReactCompareSlider
        defaultPosition={pct}
        transition="120ms ease-out"
        onPositionChange={(nextPct) => {
          const next = clamp01(nextPct / 100)
          if (Math.abs(next - clamped) > 0.002) {
            onPositionChange?.(next)
          }
        }}
        handle={<ControlledCompareHandle targetPct={pct} agentDriven={agentDriven} />}
        itemOne={
          <ReactCompareSliderImage
            ref={beforeImgRef}
            src={beforeSrc}
            alt={beforeLabel}
            style={{
              objectFit: 'contain',
              maxHeight: compact ? '20rem' : '75vh',
              background: 'var(--bg-layer-2)',
            }}
          />
        }
        itemTwo={
          <ReactCompareSliderImage
            ref={afterImgRef}
            src={afterSrc}
            alt={afterLabel}
            style={{
              objectFit: 'contain',
              maxHeight: compact ? '20rem' : '75vh',
              background: 'var(--bg-layer-2)',
            }}
          />
        }
        className={cn('w-full', compact ? 'max-h-80' : 'max-h-[75vh]')}
      />

      {/* Corner labels & live percentage readout */}
      <div className="pointer-events-none absolute top-2 left-2 rounded-md border border-border-subtle bg-elevated/85 px-2 py-0.5 text-[10px] font-medium text-foreground shadow-sm backdrop-blur-sm">
        {beforeLabel}
      </div>
      <div className="pointer-events-none absolute top-2 right-2 rounded-md border border-border-subtle bg-elevated/85 px-2 py-0.5 text-[10px] font-medium text-foreground shadow-sm backdrop-blur-sm">
        {afterLabel}
      </div>
      <div className="pointer-events-none absolute bottom-2 left-1/2 -translate-x-1/2 rounded-full border border-border-subtle bg-elevated/90 px-2 py-0.5 font-mono text-[10px] tabular-nums text-fg-secondary shadow-sm backdrop-blur-sm">
        {Math.round(pct)}%
      </div>
    </div>
  )
}
