import { CircleCheck, CircleX } from 'lucide-react'
import { cn } from '@/lib/utils'
import type { Verdict } from '@/rpc/bindings/method.schedule.output'
import { verdictText } from './helpers'

/** One pre-flight item (wire: `{ item, ok, reason }`). Items: model, effort, cwd, agent, engine, sensor, until, secrets, environments. */
export type Check = { item: string; ok: boolean; reason?: string | null }

/** `test_schedule` / `test_schedule_file` / `preflight_schedule` results carry `checks`; an older engine omits it. */
export type WithChecks = { checks?: Check[] | null }

export function checksOf(v: unknown): Check[] | null {
  const c = (v as WithChecks | null | undefined)?.checks
  return Array.isArray(c) ? c : null
}

/** `All 5 checks passed` / `2 checks failed`. */
export function preflightSummary(checks: Check[]): string {
  const bad = checks.filter((c) => !c.ok).length
  const n = (k: number) => `${k} check${k === 1 ? '' : 's'}`
  return bad === 0 ? `All ${n(checks.length)} passed` : `${n(bad)} failed`
}

/**
 * The toast text for a Test result. A watcher (`isWatcher`: its row names a sensor) with a sensor verdict leads with
 * `verdictText`; any result with checks ends with the count summary. A result with neither says so instead of printing
 * sensor wording for a verdict that has no sensor.
 */
export function testToastText(isWatcher: boolean, v: { sensor?: string | null } | null | undefined, checks: Check[] | null): string {
  const parts: string[] = []
  if (isWatcher && v && isWatcherVerdict(v)) parts.push(verdictText(v as Verdict))
  if (checks) parts.push(preflightSummary(checks))
  return parts.join(' · ') || 'No pre-flight checks reported'
}

/** A routine is a watcher iff its verdict names a sensor; a plain routine's verdict carries `sensor: ""` and zeroed sensor fields. An engine that omits `sensor` also counts as plain. */
export function isWatcherVerdict(v: { sensor?: string | null }): boolean {
  return (v.sensor ?? '') !== ''
}

/** `Pre-flight: all checks passed` / `Pre-flight: 2 checks failed`: the single heading over a plain routine's checklist. */
export function preflightHeading(checks: Check[]): string {
  const bad = checks.filter((c) => !c.ok).length
  return bad === 0 ? 'Pre-flight: all checks passed' : `Pre-flight: ${bad} check${bad === 1 ? '' : 's'} failed`
}

/** The list row's `last_preflight_ok` (`lastPreflightOk` in camelCase engines): only an explicit `false` flags the routine. */
export function preflightFailed(s: unknown): boolean {
  const r = s as { last_preflight_ok?: boolean | null; lastPreflightOk?: boolean | null }
  return (r.last_preflight_ok ?? r.lastPreflightOk) === false
}

export const PREFLIGHT_BADGE_TITLE = 'The last pre-flight check failed; the next fire is skipped. Open the routine and press Test to see why'

/** Red chip on a routine's row when its last pre-flight failed. */
export function PreflightBadge() {
  return (
    <span className="rounded bg-danger/15 px-1.5 py-px text-[11px] font-medium text-danger" title={PREFLIGHT_BADGE_TITLE} aria-label={`Pre-flight failed. ${PREFLIGHT_BADGE_TITLE}`}>
      Pre-flight failed
    </span>
  )
}

/** The pre-flight checklist under the Trigger row: a summary line, then one row per check. A failure fires as `preflight: <item>: <reason>`. */
export function PreflightCard({ checks, heading }: { checks: Check[]; heading?: string }) {
  const failed = checks.some((c) => !c.ok)
  return (
    <div className={cn('rounded-lg border p-2.5 text-xs', failed ? 'border-danger/40' : 'border-border-subtle')}>
      <div className="font-mono text-fg-secondary">{heading ?? preflightSummary(checks)}</div>
      <ul aria-label="Pre-flight checks" className="mt-1.5 flex flex-col gap-1">
        {checks.map((c) => (
          <li key={c.item} className="flex items-start gap-1.5">
            {c.ok ? <CircleCheck aria-hidden className="mt-px size-3.5 shrink-0 text-success" /> : <CircleX aria-hidden className="mt-px size-3.5 shrink-0 text-danger" />}
            <span className="sr-only">{c.ok ? 'passed' : 'failed'}:</span>
            <span className="font-mono text-fg-secondary">{c.item}</span>
            {!c.ok && c.reason && <span className="min-w-0 break-words text-danger">{c.reason}</span>}
          </li>
        ))}
      </ul>
    </div>
  )
}
