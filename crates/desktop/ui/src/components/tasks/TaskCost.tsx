import { Gauge, TriangleAlert } from 'lucide-react'
import { cn } from '@/lib/utils'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { costChipText, costTitle, fmtTokensExact, flagBadgeText, flagText, taskCost, taskCostFlag } from './cost'

/** Counts in the block read exact and grouped: 4,000, never 4k. */
const num = fmtTokensExact

/** A muted `182k tok · 14 calls` chip with the full line as its tooltip; nothing at all without a cost or before the first call. */
export function CostChip({ task, className }: { task: Task; className?: string }) {
  const cost = taskCost(task)
  const text = costChipText(cost)
  if (!text) return null
  return (
    <span data-slot="cost-chip" title={costTitle(cost) ?? undefined} className={cn('inline-flex shrink-0 items-center gap-1 whitespace-nowrap text-fg-tertiary tabular-nums', className)}>
      <Gauge className="size-3 shrink-0" aria-hidden />
      {text}
    </span>
  )
}

/**
 * `Costly 7.2x`: only when the engine set `cost_flag`. Icon and words, never colour alone; the full sentence is the
 * tooltip and the accessible name. `compact` drops the word on a phone, where a 32 px row has no room for it.
 */
export function CostFlag({ task, compact, className }: { task: Task; compact?: boolean; className?: string }) {
  const flag = taskCostFlag(task)
  if (!flag) return null
  const text = flagText(flag)
  const badge = flagBadgeText(flag)
  return (
    <span
      data-slot="cost-flag"
      role="note"
      title={text}
      aria-label={text}
      className={cn('inline-flex shrink-0 items-center gap-1 rounded-full border border-warning-border bg-warning-bg px-1.5 py-px text-[11px] font-medium whitespace-nowrap text-warning tabular-nums', className)}
    >
      <TriangleAlert className="size-3 shrink-0" aria-hidden />
      {compact ? (
        <>
          <span className="max-sm:hidden">Costly </span>
          {badge.slice('Costly '.length)}
        </>
      ) : (
        badge
      )}
    </span>
  )
}

/**
 * The task-level rollup: the engine's flag first (an alert line), then model calls, input and output tokens, children
 * and sessions. Empty without either. The per-session cost of `/tasks/$id` is a separate section.
 */
export function TaskCostBlock({ task, title = 'Cost', className }: { task: Task; title?: string; className?: string }) {
  const cost = taskCost(task)
  const flag = taskCostFlag(task)
  if (!cost && !flag) return null
  return (
    <section data-slot="cost-block" className={cn('min-w-0', className)}>
      <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-fg-secondary">{title}</h3>
      {flag && (
        <div data-slot="cost-flag-callout" role="alert" className="mb-2 flex items-start gap-2 rounded-xl border border-warning-border/40 bg-warning-bg p-2.5 text-[13px]">
          <TriangleAlert className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden />
          <p className="min-w-0 wrap-anywhere">{flagText(flag)}</p>
        </div>
      )}
      {cost && (
        <dl className="flex flex-col gap-y-1 text-[13px] tabular-nums sm:flex-row sm:flex-wrap sm:gap-x-8">
          {(
            [
              ['Model calls', cost.calls],
              ['Input tokens', cost.input_tokens],
              ['Output tokens', cost.output_tokens],
              ['Children', cost.children],
              ['Sessions', cost.sessions],
            ] as const
          ).map(([label, value]) => (
            // A row (label left, value right) on a phone; a small stat (label above value) from `sm`.
            <div key={label} className="flex min-w-0 items-baseline justify-between gap-3 sm:flex-col sm:justify-start sm:gap-0">
              <dt className="text-fg-tertiary sm:text-xs">{label}</dt>
              <dd className="sm:text-sm">{num(value)}</dd>
            </div>
          ))}
        </dl>
      )}
    </section>
  )
}
