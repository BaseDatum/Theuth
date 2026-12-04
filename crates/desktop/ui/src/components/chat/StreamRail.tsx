import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { buildRailGeometry, type DeskStream, streamTaskLabel } from '@/lib/streams'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'

export type StreamRailProps = {
  deskId: string
  deskRunning: boolean
  /** All desk streams (live + recently finished); the rail hides completely when 0 streams are live. */
  streams: readonly DeskStream[]
  entries: readonly Entry[]
  rowOffsets?: ReadonlyMap<string, number> | Readonly<Record<string, number>> | null
  selectedId: string | null
  onSelect(streamId: string | null): void
  /** Explicit height override (useful in tests); otherwise measured from the container. */
  height?: number
  className?: string
}

/**
 * Slim vertical lane rail beside a desk chat transcript (`s0` trunk + parallel streams).
 *
 * Owner design invariants:
 * - Zero background, tint, border box, or card: sits directly on the session/transcript's own background; only its
 *   lines, dots, and labels are drawn.
 * - Finished streams stay on the rail as a curved join into their `<stream sN done>` row while ≥ 1 other stream is
 *   live. When 0 streams are live, the entire rail returns `null`.
 */
export function StreamRail({
  deskId,
  deskRunning,
  streams,
  entries,
  rowOffsets,
  selectedId,
  onSelect,
  height: explicitHeight,
  className,
}: StreamRailProps) {
  const containerRef = useRef<HTMLDivElement>(null)
  const [measuredHeight, setMeasuredHeight] = useState<number>(explicitHeight ?? 480)

  useLayoutEffect(() => {
    if (explicitHeight !== undefined) {
      setMeasuredHeight(explicitHeight)
      return
    }
    const el = containerRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const update = () => {
      const h = Math.round(el.clientHeight)
      if (h > 64) setMeasuredHeight(h - 24)
    }
    update()
    const ro = new ResizeObserver(update)
    ro.observe(el)
    return () => ro.disconnect()
  }, [explicitHeight])

  const geo = useMemo(
    () =>
      buildRailGeometry(streams, entries, rowOffsets, {
        height: explicitHeight ?? measuredHeight,
        deskRunning,
        deskId,
      }),
    [streams, entries, rowOffsets, explicitHeight, measuredHeight, deskRunning, deskId],
  )

  if (!geo) return null

  return (
    <div
      ref={containerRef}
      aria-label="Stream lane rail"
      data-stream-rail=""
      className={cn(
        // Explicitly transparent — NO background tint, border box, or card behind the rail.
        'hidden shrink-0 flex-col items-start pt-2 select-none sm:flex',
        className,
      )}
      style={{ width: geo.width }}
    >
      {/* Lane labels aligned directly above their vertical tracks */}
      <div className="relative h-4 w-full shrink-0 font-mono text-[10px] font-semibold">
        {geo.lanes.map((lane) => {
          const isTrunk = lane.lane === 0
          const isSelected = isTrunk ? selectedId === null : selectedId === lane.id
          return (
            <button
              key={lane.id}
              type="button"
              onClick={() => onSelect(isTrunk ? null : lane.id)}
              style={{ left: lane.x, color: lane.color }}
              className={cn(
                'absolute top-0 -translate-x-1/2 cursor-pointer leading-4 transition-opacity hover:opacity-100 focus-visible:outline-2 focus-visible:outline-ring',
                isSelected ? 'opacity-100' : 'opacity-75',
              )}
              title={
                isTrunk
                  ? 's0 · desk trunk (click to close drawer)'
                  : `${lane.label}${lane.stream?.task ? ` · ${streamTaskLabel(lane.stream.task)}` : ''} (${lane.live ? 'live' : 'done'})`
              }
            >
              {lane.label}
            </button>
          )
        })}
      </div>

      <svg
        className="block flex-1 overflow-visible"
        width={geo.width}
        height={geo.height}
        viewBox={`0 0 ${geo.width} ${geo.height}`}
        role="group"
        aria-label="Desk stream lanes"
      >
        {geo.lanes.map((lane) => {
          const isTrunk = lane.lane === 0
          const isSelected = isTrunk ? selectedId === null : selectedId === lane.id
          const taskText = lane.stream?.task ? ` · ${streamTaskLabel(lane.stream.task)}` : ''
          const statusText = isTrunk
            ? 'desk trunk (click to close drawer)'
            : lane.live
              ? 'live — click to inspect'
              : 'done — click to inspect'
          const label = `${lane.label}${taskText} (${statusText})`

          const handleActivate = () => onSelect(isTrunk ? null : lane.id)

          return (
            <g
              key={lane.id}
              role="button"
              tabIndex={0}
              aria-label={label}
              aria-pressed={isSelected}
              data-rail-lane={lane.label}
              data-rail-live={lane.live ? 'true' : 'false'}
              data-rail-done={lane.doneJoined ? 'true' : 'false'}
              className="group/lane cursor-pointer outline-none"
              onClick={handleActivate}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault()
                  handleActivate()
                }
              }}
            >
              <title>{label}</title>
              {/* Wide transparent hit target */}
              <path d={lane.path} fill="none" stroke="transparent" strokeWidth={14} />
              {/* Visible lane stroke */}
              <path
                d={lane.path}
                fill="none"
                stroke={lane.color}
                strokeWidth={isSelected ? 2.6 : lane.live ? 2.2 : 1.9}
                strokeLinecap="round"
                opacity={lane.live ? 1 : 0.85}
                className="transition-[stroke-width] group-hover/lane:[stroke-width:3.2]"
              />
              {isTrunk ? (
                <>
                  <circle cx={lane.x} cy={lane.forkY} r={3.5} fill={lane.color} />
                  <circle
                    cx={lane.x}
                    cy={lane.endY}
                    r={4}
                    fill={lane.color}
                    className={lane.running ? 'motion-safe:animate-pulse' : undefined}
                  />
                </>
              ) : lane.live ? (
                <>
                  {/* Fork dot on trunk */}
                  <circle cx={geo.trunkX} cy={lane.forkY} r={3.5} fill={lane.color} />
                  {/* Selection halo on live tip */}
                  {isSelected && <circle cx={lane.x} cy={lane.endY} r={7.5} fill={lane.color} opacity={0.22} />}
                  {/* Live tip dot */}
                  <circle
                    cx={lane.x}
                    cy={lane.endY}
                    r={4}
                    fill={lane.color}
                    className={lane.running ? 'motion-safe:animate-pulse' : undefined}
                  />
                </>
              ) : (
                <>
                  {/* Fork dot on trunk */}
                  <circle cx={geo.trunkX} cy={lane.forkY} r={3.2} fill={lane.color} />
                  {/* Done-join ring back into trunk */}
                  {isSelected && <circle cx={geo.trunkX} cy={lane.endY} r={7.5} fill={lane.color} opacity={0.22} />}
                  <circle
                    cx={geo.trunkX}
                    cy={lane.endY}
                    r={4.5}
                    fill="var(--bg-page)"
                    stroke={lane.color}
                    strokeWidth={2.1}
                  />
                </>
              )}
            </g>
          )
        })}
      </svg>
    </div>
  )
}
