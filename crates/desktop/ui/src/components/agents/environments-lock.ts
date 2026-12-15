import type { EnvironmentSummary } from '@/components/environments/types'

/** Why a configured environment would be skipped when a session starts; `null` = it activates. */
export type SkipReason = 'not found' | 'not approved'

/**
 * The engine skips an environment that was deleted (`not found`) or is no longer approved (`not approved`: draft,
 * archived). While the list is loading or failed to load (`rows` undefined) nothing is known, so nothing is flagged.
 */
export function skipReason(name: string, rows: readonly EnvironmentSummary[] | undefined): SkipReason | null {
  if (!rows) return null
  const row = rows.find((r) => r.name === name)
  if (!row) return 'not found'
  return row.status === 'approved' && !row.archived ? null : 'not approved'
}

/** What the picker offers: approved, unarchived environments the agent does not list yet (the engine refuses anything else). */
export function pickable(rows: readonly EnvironmentSummary[] | undefined, chosen: readonly string[]): EnvironmentSummary[] {
  return (rows ?? []).filter((r) => r.status === 'approved' && !r.archived && !chosen.includes(r.name))
}

/**
 * The engine's own words when `agent_put` refused the environments list (an unknown, draft or archived environment, or a
 * widening without an owner press), else `undefined`. Every such refusal names "environment(s)".
 */
export function environmentsRefusal(error: unknown): string | undefined {
  const message = error instanceof Error ? error.message : String(error)
  return /\benvironments?\b/i.test(message) ? message : undefined
}

/**
 * The list to put in the draft. A file saved without the key stays without it when the user ends up with no
 * environment, so an untouched agent never starts sending `environments: []`.
 */
export function draftEnvironments(saved: readonly string[] | undefined, next: string[]): string[] | undefined {
  return next.length === 0 && saved === undefined ? undefined : next
}
