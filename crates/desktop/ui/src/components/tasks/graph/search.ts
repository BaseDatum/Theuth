/** The route's `project` search value: TanStack JSON-decodes search, so `?project=2026` arrives as a number. */
export function searchProject(v: unknown): string | undefined {
  if (typeof v === 'string') return v
  if (typeof v === 'number' || typeof v === 'boolean') return String(v)
  return undefined
}
