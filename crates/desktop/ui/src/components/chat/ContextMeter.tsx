import { useQuerySupport } from '@/rpc/capabilities'
import NumberFlow, { NumberFlowGroup } from '@number-flow/react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Gauge } from 'lucide-react'
import { useEffect } from 'react'
import { ENDLESS_DEFAULTS } from '@/lib/endless'
import { type LogIndexStatus, stripLogHits, useLogIndexStatus } from '@/lib/logIndex'
import { queryKeys, useApi } from '@/lib/rpc'
import { detailOf } from '@/lib/session-tree'
import { cn } from '@/lib/utils'
import type { EndlessConfig, SessionMemory, SessionSummary, ViewLine } from '@/rpc/bindings/method.agent.output'
import { on, useSessionField } from '@/store/sessions'
import { MenuRow } from './HeaderMenu'

/** Rounded thousands, no grouping (`1000k`, never `1,000k`). */
const K = { maximumFractionDigits: 0, useGrouping: false }
/** `${Math.round(n / 1000)}k`, digits rolling; the group makes every number in the pill roll together. */
const k = (n: number) => <NumberFlow value={n / 1000} suffix="k" format={K} />

/** 75 §5 bands: < 75 % normal, 75–90 warning, 90–95 danger, > 95 critical (danger, pulsing). */
export function band(pct: number | null): 'normal' | 'warning' | 'danger' | 'critical' {
  if (pct === null || pct < 75) return 'normal'
  if (pct < 90) return 'warning'
  return pct > 95 ? 'critical' : 'danger'
}

const BAND = {
  normal: ['border-border-subtle text-fg-secondary', ''],
  warning: ['border-warning-border bg-warning-bg text-warning', ' · context filling up'],
  danger: ['border-danger-border bg-danger-bg text-danger', ' · start a new session or summarise'],
  critical: ['border-danger-border bg-danger-bg text-danger animate-pulse', ' · next prompt may fail'],
} as const

/**
 * `used/limit k · pct% · cache` pill (bands at 75 / 90 / 95 %, 75 §5). `limit` is the harness's window when it
 * reported one, the catalog's otherwise. `compact`: the percent alone, for the narrow header;
 * the pane's own width decides that, not the viewport, so no `md:` gating here. `row`: the compact menu's line.
 * Nothing for an `endless` (autocontext) session, chat or desk (Sky 2026-11-17).
 */
/**
 * 141 R3 T14 (Q3): what the meter reads — a watch-only omp child's own `contextTokens/contextWindow` when the harness
 * reported them (a real figure, never `≈`), else the session's context, estimate flag and stored size.
 */
export function meterSource(
  observed: Parameters<typeof detailOf>[0],
  context: number | undefined,
  estimated: boolean | undefined,
  size: number | undefined,
): { used: number | undefined; estimated: boolean; limit: number | undefined } {
  const d = detailOf(observed)
  if (d.contextTokens !== undefined) return { used: d.contextTokens, estimated: false, limit: d.contextWindow ?? size }
  return { used: context, estimated: !!estimated, limit: size }
}

/** What the context meter shows for an epochs session: used/limit tokens, percent, cache hit rate. */
export type EpochsContextReading = {
  mode?: 'epochs'
  used: number
  limit: number
  pct: number | null
  cache: number | null
  estimated: boolean
}

/** What the composer's context ring shows for a Fractal (`endless`) or Log (`log`) session: verbatim tail fill toward the trim mark. */
export type TailContextReading = {
  mode: 'endless' | 'log'
  tailBytes: number
  tailLow: number | null
  tailHigh: number | null
  pct: number | null
  generation: number
  viewLines: number
  viewBytes: number
  logStatus?: LogIndexStatus | null
}

/** What the context reading carries across all modes (`null` before the first reading). */
export type ContextReading = EpochsContextReading | TailContextReading

/** Narrow a `ContextReading` to the verbatim-tail reading (`endless` / `log`). */
export function isTailReading(reading: ContextReading | null | undefined): reading is TailContextReading {
  return !!reading && (reading.mode === 'endless' || reading.mode === 'log')
}

/** Bytes of a rendered view (`id+n|text\n` per line, 137 §7.2). */
function renderedViewBytes(view: readonly ViewLine[]): number {
  return view.reduce((n, l) => n + new TextEncoder().encode(l.text).length + `${l.id}+${l.n}`.length + 2, 0)
}

/**
 * Resolve the verbatim tail's low/high marks in bytes for a Fractal/Log session:
 * 1. Use `SessionMemory`'s resolved `tail_low`/`tail_high` whenever `tail_high > 0`.
 * 2. Otherwise inspect `tail_override` / `tail_mode` / `EndlessConfig`:
 *    - `scaled` without resolved marks returns `{ low: null, high: null }` (show `tail_bytes` only).
 *    - `fixed` uses `tail_override` when fixed, else `settings.tail_low_bytes` / `settings.tail_high_bytes`.
 */
export function resolveTailMarks(
  memory: Pick<SessionMemory, 'tail_low' | 'tail_high' | 'tail_mode' | 'tail_override'>,
  settings?: Pick<EndlessConfig, 'tail_mode' | 'tail_low_bytes' | 'tail_high_bytes'> | null,
): { low: number | null; high: number | null } {
  if (memory.tail_high > 0) {
    return { low: memory.tail_low > 0 ? memory.tail_low : 0, high: memory.tail_high }
  }
  const effectiveMode = memory.tail_override?.mode ?? memory.tail_mode ?? settings?.tail_mode ?? null
  if (effectiveMode === 'scaled') return { low: null, high: null }
  if (memory.tail_override?.mode === 'fixed' && memory.tail_override.high > 0) {
    return { low: memory.tail_override.low, high: memory.tail_override.high }
  }
  if (settings) {
    if ((settings.tail_mode ?? ENDLESS_DEFAULTS.tail_mode) === 'scaled') return { low: null, high: null }
    const high = settings.tail_high_bytes ?? ENDLESS_DEFAULTS.tail_high_bytes
    const low = settings.tail_low_bytes ?? ENDLESS_DEFAULTS.tail_low_bytes
    return high > 0 ? { low, high } : { low: null, high: null }
  }
  return { low: null, high: null }
}

/** Build a `TailContextReading` from `SessionMemory` (+ optional `EndlessConfig` fallback and `LogIndexStatus`). */
export function tailReading(
  mode: 'endless' | 'log',
  memory: SessionMemory,
  settings?: Pick<EndlessConfig, 'tail_mode' | 'tail_low_bytes' | 'tail_high_bytes'> | null,
  logStatus?: LogIndexStatus | null,
): TailContextReading {
  const tailBytes = memory.tail_bytes ?? 0
  const { low: tailLow, high: tailHigh } = resolveTailMarks(memory, settings)
  const pct = tailHigh !== null && tailHigh > 0 ? Math.round((tailBytes / tailHigh) * 100) : null
  const view = memory.view ?? []
  const viewLines = mode === 'log' ? view.filter((l) => stripLogHits(l.text).length > 0).length : view.length
  return {
    mode,
    tailBytes,
    tailLow,
    tailHigh,
    pct,
    generation: memory.generation ?? 0,
    viewLines,
    viewBytes: renderedViewBytes(view),
    ...(mode === 'log' ? { logStatus: logStatus ?? null } : {}),
  }
}

/** The meter's reading of `session`: tokens/window for epochs, verbatim tail fill for Fractal (`endless`) and Log (`log`). */
export function useContextReading(session: string, memory?: SessionSummary['memory']): ContextReading | null {
  const isTail = memory === 'endless' || memory === 'log'
  const canModels = useQuerySupport(['list_models'])
  const canMemory = useQuerySupport(['session_memory'])
  const canEndlessSettings = useQuerySupport(['endless_settings_get'])
  const api = useApi()
  const qc = useQueryClient()
  const context = useSessionField(session, 'context')
  const contextEstimated = useSessionField(session, 'contextEstimated')
  const usage = useSessionField(session, 'usage')
  const model = useSessionField(session, 'model')
  const size = useSessionField(session, 'contextSize')
  const observed = useSessionField(session, 'observed')

  const { data: models } = useQuery({
    enabled: canModels && !isTail,
    queryKey: queryKeys.models,
    queryFn: () => api.list_models(),
  })
  const sessionMemory = useQuery({
    enabled: canMemory && isTail && !!session && typeof api.session_memory === 'function',
    queryKey: queryKeys.sessionMemory(session),
    queryFn: () => api.session_memory(session),
  })
  const needsSettings =
    isTail &&
    !!sessionMemory.data &&
    !(sessionMemory.data.tail_high > 0) &&
    (sessionMemory.data.tail_override?.mode ?? sessionMemory.data.tail_mode) !== 'scaled'
  const endlessSettings = useQuery({
    enabled: canEndlessSettings && needsSettings && typeof api.endless_settings_get === 'function',
    queryKey: queryKeys.endlessSettings,
    queryFn: () => api.endless_settings_get(),
  })
  const logStatus = useLogIndexStatus(memory === 'log' && !!session)

  useEffect(() => {
    if (!session || !isTail) return
    const refresh = (e: { session: string }) => {
      if (e.session === session) void qc.invalidateQueries({ queryKey: queryKeys.sessionMemory(session) })
    }
    const offs = [on('agent.events@1', 'TurnFinished', refresh), on('agent.events@1', 'Compacted', refresh)]
    return () => offs.forEach((off) => off())
  }, [session, isTail, qc])

  if (isTail) {
    if (!session || !sessionMemory.data) return null
    return tailReading(memory, sessionMemory.data, endlessSettings.data, logStatus.data)
  }

  const { used, estimated, limit: own } = meterSource(observed, context, contextEstimated, size ?? undefined)
  if (used === undefined) return null
  const limit = own ?? models?.find((m) => m.id === model)?.context ?? 0
  const pct = limit > 0 ? Math.round((used / limit) * 100) : null
  const cache = usage && usage.prompt > 0 ? Math.round((usage.cached / usage.prompt) * 100) : null
  return { used, limit, pct, cache, estimated }
}

export function ContextMeter({ session, memory, compact, row }: { session: string; memory?: SessionSummary['memory']; compact?: boolean; row?: boolean }) {
  const reading = useContextReading(session, memory)
  if (!reading || isTailReading(reading)) return null
  const { used, limit, pct, cache, estimated } = reading
  const [tone, warn] = BAND[band(pct)]
  const pill = (
    <NumberFlowGroup>
      <span
        data-tour={row ? undefined : 'chat-context'}
        className={cn('rounded-full border px-2.5 py-0.5 text-xs whitespace-nowrap tabular-nums', tone)}
        title={`${estimated ? 'Estimated context (≈) until the provider reports' : 'Context window used'}${compact ? '' : ' · last turn prefix cache hit rate'}${warn}`}
      >
        {estimated && '≈'}
        {pct === null ? (
          k(used)
        ) : compact ? (
          <NumberFlow value={pct} suffix="%" />
        ) : (
          <>
            {k(used)}/{k(limit)}
            {' · '}
            <NumberFlow value={pct} suffix="%" />
          </>
        )}
        {cache !== null && !compact && (
          <>
            {' · cache '}
            <NumberFlow value={cache} suffix="%" />
          </>
        )}
      </span>
    </NumberFlowGroup>
  )
  return row ? <MenuRow icon={Gauge} label="Context" detail={pill} /> : pill
}
