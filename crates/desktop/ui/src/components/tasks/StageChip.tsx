import { Workflow } from 'lucide-react'
import { stageChipModel } from '@/components/graphs/format'
import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import type { Task } from '@/rpc/bindings/method.roster.output'

const TONE_CLASS = {
  active: 'border-info/40 bg-info/10 text-info',
  manager: 'border-warning/50 bg-warning-bg text-warning',
  end: 'border-success/40 bg-success-bg text-success',
  pending: 'border-border-subtle bg-layer-2 text-fg-secondary',
} as const

/**
 * Compact stage chip for graph tasks on board cards, list rows, and 214 task graph nodes (243 D18).
 * Returns `null` for freeform tasks so freeform UI stays unchanged.
 */
export function StageChip({
  task,
  compact = false,
  className,
}: {
  task: Pick<Task, 'graph' | 'stage' | 'rounds'>
  compact?: boolean
  className?: string
}) {
  const chip = stageChipModel(task)
  if (!chip) return null

  if (compact) {
    return (
      <span
        data-slot="stage-chip"
        data-stage={chip.stage ?? ''}
        title={chip.title}
        className={cn(
          'inline-flex max-w-28 shrink-0 items-center gap-1 rounded-full border px-1.5 font-mono text-[10.5px] leading-4 font-medium',
          TONE_CLASS[chip.tone],
          className,
        )}
      >
        <Workflow className="size-2.5 shrink-0" aria-hidden />
        <span className="truncate">{chip.text}</span>
      </span>
    )
  }

  return (
    <Badge
      variant="outline"
      data-slot="stage-chip"
      data-stage={chip.stage ?? ''}
      title={chip.title}
      className={cn('max-w-full gap-1 font-mono text-[11px] font-medium', TONE_CLASS[chip.tone], className)}
    >
      <Workflow className="size-3 shrink-0" aria-hidden />
      <span className="truncate">{chip.text}</span>
    </Badge>
  )
}
