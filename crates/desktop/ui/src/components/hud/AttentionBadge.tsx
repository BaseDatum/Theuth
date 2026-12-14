import { cn } from '@/lib/utils'
import { useProfileOffers } from '@/components/profiles/queries'
import { badgeCount } from './model'
import { useAttention } from './queries'

/** The sidebar's Attention count: undismissed, unsnoozed items; hidden at zero (70 HUD). */
export function AttentionBadge({ className }: { className?: string }) {
  const n = badgeCount(useAttention().data, useProfileOffers().data?.length)
  if (n === null) return null
  return (
    <span className={cn('ml-auto rounded-full bg-warning px-1.5 text-[11px] font-semibold tabular-nums text-primary-foreground', className)} aria-label={`${n} items in the inbox`}>
      {n}
    </span>
  )
}
