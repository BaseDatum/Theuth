import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { laneOf } from './model'

/**
 * Design 248 §6.1: replaces the old hidden score + points breakdown with the engine's one-line `why_here`
 * explanation (e.g. `"stops 2 agents · 11 min"`).
 */
export function Why({ item }: { item: AttentionItem }) {
  const text = item.why_here?.trim()
  if (!text) return null
  const stopped = laneOf(item) === 'stopped'
  return (
    <section aria-label="Why here" className="shrink-0 border-b border-border-subtle px-4 py-2 md:px-6">
      <div className="mx-auto flex w-full max-w-[720px] flex-wrap items-baseline gap-x-2 text-xs text-fg-tertiary">
        <span className="font-semibold tracking-wide uppercase">Why here</span>
        <span className={stopped ? 'font-semibold text-danger tabular-nums' : 'font-medium text-fg-secondary tabular-nums'}>{text}</span>
      </div>
    </section>
  )
}
