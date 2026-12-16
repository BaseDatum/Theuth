import { cn } from '@/lib/utils'
import { useProfileOffers } from '@/components/profiles/queries'
import { badgeCount } from './model'
import { useAttention } from './queries'

/** The sidebar's Attention count: lane-1 (stopped on you) items only; hidden at zero (Design 248 D3). */
export function AttentionBadge({ className }: { className?: string }) {
  const n = badgeCount(useAttention().data, useProfileOffers().data?.length)
  if (n === null) return null
  return (
    <span className={cn('ml-auto rounded-full bg-danger px-1.5 text-[11px] font-semibold tabular-nums text-primary-foreground', className)} aria-label={`${n} stopped on you`}>
      {n}
    </span>
  )
}
