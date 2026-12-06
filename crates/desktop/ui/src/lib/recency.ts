export const DAY_MS = 86_400_000

/** Today / Yesterday / Previous 7 days / Older, by local calendar day of `ms` (matches SessionList). */
export function recencyBucket(ms: number, now: number): string {
  const d = new Date(now)
  const start = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  if (ms >= start) return 'Today'
  if (ms >= start - DAY_MS) return 'Yesterday'
  if (ms >= start - 7 * DAY_MS) return 'Previous 7 days'
  return 'Older'
}
