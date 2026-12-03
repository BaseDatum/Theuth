/** Parse an ISO timestamp string into Unix ms, returning `0` when missing or invalid. */
export function parseDateMs(value: string | null | undefined): number {
  if (!value) return 0
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? parsed : 0
}
