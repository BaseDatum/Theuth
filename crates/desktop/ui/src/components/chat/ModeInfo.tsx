import { ChevronDown, Info } from 'lucide-react'
import { type ReactNode, useId, useState } from 'react'
import { MEMORY_MODE_LABELS, MEMORY_MODE_SUMMARIES } from '@/components/chat/ModePicker'
import { cn } from '@/lib/utils'
import type { MemoryMode } from '@/rpc/bindings/method.agent.output'

export type ModeInfoProps = {
  mode: MemoryMode
  compactor?: string
  priv?: boolean
  logSupported?: boolean
  className?: string
}

const EPOCH_W1_SLOTS = [0, 1, 2, 3, 4, 5, 6] as const
const EPOCH_W2_SLOTS = [0, 1] as const
const FRACTAL_FINE_SLOTS = [0, 1, 2, 3] as const
const FRACTAL_VERBATIM_SLOTS = [0, 1, 2, 3, 4] as const
const LOG_MARKER_SLOTS = [0, 1, 2] as const
const LOG_VERBATIM_SLOTS = [0, 1, 2, 3, 4, 5] as const

const DIAGRAM_CLASS = 'h-auto w-[250px] max-w-full shrink-0 justify-self-center font-mono text-[10px] md:justify-self-end'

function EpochsDiagram() {
  return (
    <svg aria-hidden="true" className={DIAGRAM_CLASS} width={250} height={120} viewBox="0 0 250 120">
      <rect x={4} y={14} width={100} height={34} rx={5} fill="none" stroke="var(--fg-tertiary)" />
      {EPOCH_W1_SLOTS.map((i) => (
        <rect key={i} x={9 + i * 13.5} y={20} width={10} height={22} rx={2} fill="var(--chart-3)" opacity={0.55} />
      ))}
      <text x={4} y={62} fill="var(--fg-secondary)">
        window 1 · full
      </text>
      <path d="M110 31 C135 31 130 85 150 85" stroke="var(--chart-2)" fill="none" strokeDasharray="3 3" />
      <text x={114} y={58} fill="var(--chart-2)">
        fold
      </text>
      <rect x={146} y={70} width={100} height={34} rx={5} fill="none" stroke="var(--fg-tertiary)" />
      <rect x={151} y={76} width={22} height={22} rx={3} fill="var(--chart-2)" opacity={0.75} />
      {EPOCH_W2_SLOTS.map((i) => (
        <rect key={i} x={178 + i * 13.5} y={76} width={10} height={22} rx={2} fill="var(--chart-3)" opacity={0.55} />
      ))}
      <text x={146} y={117} fill="var(--fg-secondary)">
        summary + window 2
      </text>
    </svg>
  )
}

function FractalDiagram() {
  return (
    <svg aria-hidden="true" className={DIAGRAM_CLASS} width={250} height={120} viewBox="0 0 250 120">
      <rect x={4} y={30} width={56} height={40} rx={5} fill="var(--chart-5)" opacity={0.35} />
      <rect x={66} y={30} width={30} height={40} rx={4} fill="var(--chart-5)" opacity={0.5} />
      <rect x={100} y={30} width={30} height={40} rx={4} fill="var(--chart-5)" opacity={0.5} />
      {FRACTAL_FINE_SLOTS.map((i) => (
        <rect key={i} x={135 + i * 15} y={30} width={12} height={40} rx={3} fill="var(--chart-5)" opacity={0.7} />
      ))}
      {FRACTAL_VERBATIM_SLOTS.map((i) => (
        <rect key={i} x={197 + i * 10} y={30} width={7} height={40} rx={2} fill="var(--chart-3)" opacity={0.8} />
      ))}
      <path d="M32 74 v8 M81 74 v8 M115 74 v8" stroke="var(--fg-tertiary)" />
      <text x={6} y={24} fill="var(--fg-secondary)">
        coarse
      </text>
      <text x={104} y={24} fill="var(--fg-secondary)">
        finer
      </text>
      <text x={196} y={24} fill="var(--fg-secondary)">
        verbatim
      </text>
      <text x={4} y={96} fill="var(--fg-secondary)">
        ↕ zoom any summary back
      </text>
      <text x={16} y={110} fill="var(--fg-secondary)">
        to the exact messages
      </text>
    </svg>
  )
}

function LogDiagram() {
  const arrowId = useId()
  return (
    <svg aria-hidden="true" className={DIAGRAM_CLASS} width={250} height={120} viewBox="0 0 250 120">
      <defs>
        <marker id={arrowId} viewBox="0 0 6 6" refX={5} refY={3} markerWidth={6} markerHeight={6} orient="auto">
          <path d="M0 0L6 3L0 6z" fill="var(--fg-tertiary)" />
        </marker>
      </defs>
      <rect x={120} y={14} width={126} height={44} rx={5} fill="none" stroke="var(--fg-tertiary)" />
      {LOG_MARKER_SLOTS.map((i) => (
        <rect key={i} x={126 + i * 9} y={22} width={5} height={28} rx={1.5} fill="var(--chart-2)" opacity={0.8} />
      ))}
      {LOG_VERBATIM_SLOTS.map((i) => (
        <rect key={i} x={158 + i * 14} y={22} width={10} height={28} rx={2} fill="var(--chart-3)" opacity={0.7} />
      ))}
      <text x={122} y={72} fill="var(--fg-secondary)">
        markers + verbatim tail
      </text>
      <ellipse cx={44} cy={30} rx={34} ry={8} fill="none" stroke="var(--chart-4)" />
      <path d="M10 30 v44 a34 8 0 0 0 68 0 v-44" fill="var(--chart-4)" fillOpacity={0.12} stroke="var(--chart-4)" />
      <text x={22} y={58} fill="var(--chart-4)">
        event log
      </text>
      <path d="M118 30 H84" stroke="var(--fg-tertiary)" markerEnd={`url(#${arrowId})`} />
      <text x={88} y={24} fill="var(--fg-secondary)">
        move out
      </text>
      <path d="M84 70 H130 V62" stroke="var(--chart-4)" strokeDasharray="3 3" fill="none" />
      <text x={88} y={84} fill="var(--chart-4)">
        search · read
      </text>
    </svg>
  )
}

function modeDescription(mode: MemoryMode): ReactNode {
  switch (mode) {
    case 'epochs':
      return (
        <>
          <strong className="font-semibold text-foreground">Epochs</strong> works like a classic chat: every message goes straight into the model’s context window. When the window fills up, the whole conversation so far is folded into one summary, and a fresh window starts with that summary at its head. It’s simple and predictable, but detail from before each fold is gone for good.
        </>
      )
    case 'endless':
      return (
        <>
          <strong className="font-semibold text-foreground">Fractal</strong> starts every turn from a compressed view of the whole chat. Recent turns stay word for word, older turns are summarised, and the oldest are summarised again in larger chunks. Nothing is deleted: the distant past just gets coarser, and the agent can zoom back in to any message.
        </>
      )
    case 'log':
      return (
        <>
          <strong className="font-semibold text-foreground">Log</strong> keeps recent turns in the context word for word. Older turns move out to a local event log on this machine, and short markers stay behind as an index. When the agent needs something from earlier, it searches the log and reads the exact messages back. Nothing is summarised.
        </>
      )
  }
}

function modeFooter(mode: MemoryMode, compactor: string | undefined, logSupported: boolean | undefined): string {
  switch (mode) {
    case 'epochs':
      return 'Best for short, focused chats.'
    case 'endless':
      return compactor ? `Best for long-running work. Compactor: ${compactor}` : 'Best for long-running work.'
    case 'log':
      return logSupported === false
        ? 'Best when exact wording matters. Not supported by this engine.'
        : 'Best when exact wording matters. Not available in private chats.'
  }
}

function ModeDiagram({ mode }: { mode: MemoryMode }) {
  switch (mode) {
    case 'epochs':
      return <EpochsDiagram />
    case 'endless':
      return <FractalDiagram />
    case 'log':
      return <LogDiagram />
  }
}

/**
 * Collapsible explanation and inline diagram for the active context mode (`Epochs | Fractal | Log`), rendered under
 * `ModePicker` in `NewChatPane`. Starts collapsed; stays open across mode switches for the current session.
 */
export function ModeInfo({ mode, compactor, priv = false, logSupported = true, className }: ModeInfoProps) {
  const [open, setOpen] = useState(false)
  const panelId = useId()
  const activeMode: MemoryMode = priv && mode === 'log' ? 'epochs' : mode
  const label = MEMORY_MODE_LABELS[activeMode]
  const summary = MEMORY_MODE_SUMMARIES[activeMode]

  return (
    <div className={cn('mt-2.5', className)}>
      <div className="flex justify-center">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={panelId}
          onClick={() => setOpen((v) => !v)}
          className="inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-md px-1.5 py-1 text-center text-[12.5px] leading-snug text-fg-tertiary transition-colors hover:text-fg-secondary focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
        >
          <Info className="size-3.5 shrink-0" aria-hidden="true" />
          <span>{summary}</span>
          <ChevronDown
            className={cn(
              'size-3 shrink-0 transition-transform duration-200 motion-reduce:transition-none',
              open && 'rotate-180',
            )}
            aria-hidden="true"
          />
        </button>
      </div>
      <div
        id={panelId}
        role="region"
        aria-label={`${label} mode details`}
        aria-hidden={!open}
        inert={!open || undefined}
        data-state={open ? 'open' : 'closed'}
        className={cn(
          'grid transition-[grid-template-rows,opacity] duration-250 ease-out motion-reduce:transition-none',
          open ? 'grid-rows-[1fr] opacity-100' : 'grid-rows-[0fr] opacity-0',
        )}
      >
        <div className="min-h-0 overflow-hidden">
          <div className="mt-2 rounded-xl border border-border-subtle bg-muted/40 p-3.5">
            <div key={activeMode} className="mode-info-fade grid grid-cols-1 items-center gap-4 md:grid-cols-[1fr_250px]">
              <div>
                <p className="text-[13px] leading-relaxed text-fg-secondary">{modeDescription(activeMode)}</p>
                <p className="mt-2 text-xs text-fg-tertiary">{modeFooter(activeMode, compactor, logSupported)}</p>
              </div>
              <ModeDiagram mode={activeMode} />
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
