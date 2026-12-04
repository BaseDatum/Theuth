import { GitFork } from 'lucide-react'
import type { Mode } from '@/lib/header'
import { type DeskStream, streamColor, streamTaskLabel } from '@/lib/streams'
import { cn } from '@/lib/utils'
import { MenuRow } from './HeaderMenu'

export type StreamHeaderPillsProps = {
  mode: Mode
  deskRunning: boolean
  deskTaskLabel?: string
  /** Live streams only; returns `null` when empty (zero-stream collapse invariant). */
  streams: readonly DeskStream[]
  selectedId: string | null
  onSelect(streamId: string | null): void
}

/**
 * Header stream pills for a desk with ≥ 1 live stream (`Header.tsx` `'streams'` slot, `slot: 'both'`).
 * - `full`: `s0` pill + one pill per live stream with status dot, mono label, and truncated task title.
 * - `bar` (compact): single `⑂ N` chip.
 * - `row` (chevron menu): one `MenuRow` for `s0` and one per live stream.
 */
export function StreamHeaderPills({
  mode,
  deskRunning,
  deskTaskLabel,
  streams,
  selectedId,
  onSelect,
}: StreamHeaderPillsProps) {
  if (streams.length === 0) return null

  const trunkColor = streamColor('s0')

  if (mode === 'bar') {
    const first = streams[0]!
    return (
      <button
        type="button"
        onClick={() => onSelect(selectedId ? null : first.id)}
        aria-label={`${streams.length} live ${streams.length === 1 ? 'stream' : 'streams'}`}
        title={`${streams.length} live ${streams.length === 1 ? 'stream' : 'streams'} — click to inspect`}
        className={cn(
          'inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-full border border-border-default bg-layer-1 px-2 font-mono text-[11px] font-semibold text-foreground transition-colors hover:bg-layer-2 focus-visible:outline-2 focus-visible:outline-ring',
          selectedId !== null && 'border-fg-accent ring-1 ring-fg-accent/35',
        )}
      >
        <GitFork className="size-3 shrink-0 text-fg-accent" aria-hidden="true" />
        <span className="tabular-nums">{streams.length}</span>
      </button>
    )
  }

  if (mode === 'row') {
    return (
      <>
        <MenuRow
          icon={
            <span className="flex size-4 shrink-0 items-center justify-center">
              <span
                className={cn('size-2 rounded-full', deskRunning && 'motion-safe:animate-pulse')}
                style={{ backgroundColor: trunkColor }}
              />
            </span>
          }
          label={<span className="font-mono text-xs font-semibold">s0</span>}
          detail={deskTaskLabel || (deskRunning ? 'working' : 'desk')}
          onSelect={() => onSelect(null)}
        />
        {streams.map((s) => {
          const detail = streamTaskLabel(s.task, s.running ? 'live' : 'idle')
          return (
            <MenuRow
              key={s.id}
              icon={
                <span className="flex size-4 shrink-0 items-center justify-center">
                  <span
                    className={cn('size-2 rounded-full', s.running && 'motion-safe:animate-pulse')}
                    style={
                      s.running
                        ? { backgroundColor: s.color }
                        : { border: `1.5px solid ${s.color}`, backgroundColor: 'transparent' }
                    }
                  />
                </span>
              }
              label={<span className="font-mono text-xs font-semibold">{s.label}</span>}
              detail={detail}
              onSelect={() => onSelect(selectedId === s.id ? null : s.id)}
            />
          )
        })}
      </>
    )
  }

  // `mode === 'full'`
  return (
    <div className="flex min-w-0 shrink-0 items-center gap-1.5" role="group" aria-label="Desk streams">
      <button
        type="button"
        onClick={() => onSelect(null)}
        aria-pressed={selectedId === null}
        title={`s0 · desk trunk (${deskRunning ? 'working' : 'idle'})`}
        className={cn(
          'inline-flex h-[26px] max-w-[180px] shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-border-default bg-layer-1 pr-2.5 pl-2 text-[11.5px] text-foreground transition-colors hover:bg-layer-2 focus-visible:outline-2 focus-visible:outline-ring',
          selectedId === null && 'border-border-strong',
        )}
      >
        <span
          className={cn('size-[7px] shrink-0 rounded-full', deskRunning && 'motion-safe:animate-pulse')}
          style={{ backgroundColor: trunkColor }}
          aria-hidden="true"
        />
        <span className="font-mono text-[11px] font-semibold">s0</span>
        {deskTaskLabel && <span className="truncate text-fg-secondary">{deskTaskLabel}</span>}
      </button>

      {streams.map((s) => {
        const active = selectedId === s.id
        const taskText = streamTaskLabel(s.task, s.title !== s.label ? s.title : '')
        return (
          <button
            key={s.id}
            type="button"
            onClick={() => onSelect(active ? null : s.id)}
            aria-pressed={active}
            title={`${s.label}${taskText ? ` · ${taskText}` : ''} (${s.running ? 'live' : 'idle'} — click to toggle drawer)`}
            className={cn(
              'inline-flex h-[26px] max-w-[215px] shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-border-default bg-layer-1 pr-2.5 pl-2 text-[11.5px] text-foreground transition-colors hover:bg-layer-2 focus-visible:outline-2 focus-visible:outline-ring',
              active && 'border-fg-accent ring-1 ring-fg-accent/35',
            )}
          >
            <span
              className={cn('size-[7px] shrink-0 rounded-full', s.running && 'motion-safe:animate-pulse')}
              style={
                s.running
                  ? { backgroundColor: s.color }
                  : { border: `1.5px solid ${s.color}`, backgroundColor: 'transparent' }
              }
              aria-hidden="true"
            />
            <span className="font-mono text-[11px] font-semibold">{s.label}</span>
            {taskText && <span className="truncate text-fg-secondary">{taskText}</span>}
          </button>
        )
      })}
    </div>
  )
}
