import { Clock } from 'lucide-react'
import { useSyncExternalStore } from 'react'
import { cn } from 'cn'
import { formatDelta, formatInZone, formatRelative, parseReceipt, type ReceiptRow } from '@/lib/showTime'
import { usePreferredZones } from '@/lib/timezones'
import type { Entry } from '@/store/sessions'
import { ToolSpinner } from './Indicators'
import { toolCardFill } from './tool-card'

type Tool = Extract<Entry, { kind: 'tool' }>

// One interval for every mounted card: relative times refresh every 30 s; it runs while a card is mounted.
const TICK_MS = 30_000
const clock = new Set<() => void>()
let now = Date.now()
let timer: ReturnType<typeof setInterval> | undefined
function subscribeClock(cb: () => void): () => void {
  if (clock.size === 0) {
    now = Date.now()
    timer = setInterval(() => {
      now = Date.now()
      for (const l of [...clock]) l()
    }, TICK_MS)
  }
  clock.add(cb)
  return () => {
    clock.delete(cb)
    if (clock.size === 0) clearInterval(timer)
  }
}
function clockNow(): number {
  // Nobody is ticking it: take a fresh reading, but stay stable within one render pass.
  if (clock.size === 0 && Date.now() - now > 1000) now = Date.now()
  return now
}

/** The labels the call asked for (`label`, else `t1`, `t2`, …), spelled as the receipt spells them. */
function argLabels(args: unknown): string[] {
  const times = (args as { times?: unknown } | null | undefined)?.times
  if (!Array.isArray(times)) return []
  return times.map((t, i) => {
    const label = t && typeof t === 'object' && typeof (t as { label?: unknown }).label === 'string' ? (t as { label: string }).label : ''
    return (label || `t${i + 1}`).replace(/[|=\n\r]/g, '_')
  })
}

/** Whether `ShowTimeCard` is the right card: the call is still running, or its result is a v1 receipt; anything else is the plain tool card. */
export function isShowTimeCard(tool: Pick<Tool, 'result' | 'pending' | 'interrupted'>): boolean {
  return !tool.result ? true : !tool.result.isError && parseReceipt(tool.result.output).ok
}

const chip = 'rounded-full border px-2 py-px text-[11px] leading-4'

/**
 * The transcript card of a `show_time` call: each parsed instant in the preferred zones (`lib/timezones`) and the device's,
 * with its relative time, and the gap to the previous instant between rows. Reads the receipt's line 1 and human rows;
 * never parses an input itself.
 */
export function ShowTimeCard({ tool }: { tool: Tool }) {
  const { zones, local } = usePreferredZones()
  const at = useSyncExternalStore(subscribeClock, clockNow, clockNow)
  const result = tool.result
  const receipt = result && !result.isError ? parseReceipt(result.output) : { ok: false as const }
  const running = !result && !tool.interrupted
  const rows = receipt.ok ? receipt.rows : []
  const labels = argLabels(tool.args)

  const lines: [string, string][] = [...zones.map((z): [string, string] => [z, z]), ['Local', local]]
  let previous: { label: string; instant: number } | null = null
  const body = rows.map((row, i) => {
    const gap = row.instant !== null && previous ? row.instant - previous.instant : null
    const strip = gap !== null && previous ? (
      <div data-time-delta className="border-t border-border-subtle bg-layer-1/60 px-4 py-1.5 text-xs text-fg-secondary tabular-nums wrap-anywhere">
        {row.label}: {formatDelta(gap)} {gap < 0 ? 'before' : 'after'} {previous.label}
      </div>
    ) : null
    if (row.instant !== null) previous = { label: row.label, instant: row.instant }
    return (
      <div key={i}>
        {strip}
        <TimeRow row={row} lines={lines} now={at} />
      </div>
    )
  })

  return (
    <div className={cn('my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle text-sm', toolCardFill)} data-show-time-card>
      <div className="flex min-w-0 items-center gap-2 px-4 py-2.5 text-fg-secondary">
        <Clock className="size-4 shrink-0" />
        <span className="shrink-0 font-mono text-xs font-medium text-foreground">show_time</span>
        {receipt.ok ? (
          <span className="min-w-0 truncate text-xs">{rows.length === 1 ? '1 value' : `${rows.length} values`}</span>
        ) : running ? (
          <>
            <span className="min-w-0 truncate text-xs">parsing times…{labels.length > 0 && ` ${labels.join(', ')}`}</span>
            <ToolSpinner />
          </>
        ) : null}
      </div>
      {!receipt.ok && result && (
        <pre className={cn('border-t border-border-subtle px-4 py-2.5 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap', result.isError ? 'text-danger' : 'text-fg-secondary')}>{result.output}</pre>
      )}
      {!receipt.ok && !result && tool.interrupted && <div className="border-t border-border-subtle px-4 py-2.5 font-mono text-xs text-fg-tertiary">interrupted by restart</div>}
      {body.length > 0 && <div className="border-t border-border-subtle">{body}</div>}
    </div>
  )
}

function TimeRow({ row, lines, now }: { row: ReceiptRow; lines: [string, string][]; now: number }) {
  const instant = row.instant
  const failed = instant === null
  return (
    <div className="px-4 py-3" data-time-row={row.label}>
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-1">
        <span className="font-semibold wrap-anywhere">{row.label}</span>
        {failed ? (
          <span className={cn(chip, 'border-danger/40 text-danger')}>error</span>
        ) : (
          <>
            {row.format && <span className={cn(chip, 'border-dashed border-border text-fg-secondary')}>{row.format}</span>}
            {row.assumed && <span className={cn(chip, 'border-border-subtle bg-primary/10 text-fg-secondary')}>assumed {row.assumed}</span>}
            <span className="text-xs text-fg-secondary tabular-nums">{formatRelative(instant, now)}</span>
          </>
        )}
      </div>
      {failed ? (
        <dl className="mt-2 grid grid-cols-[fit-content(7.5rem)_1fr] gap-x-3 gap-y-0.5">
          {row.input !== undefined && <Pair k="input" v={row.input} />}
          <Pair k="reason" v={row.error ?? 'not parsed'} danger />
        </dl>
      ) : (
        <dl className="mt-2 grid grid-cols-[fit-content(7.5rem)_1fr] gap-x-3 gap-y-0.5">
          {lines.map(([name, zone], i) => (
            <Pair key={`${name}:${i}`} k={name} title={name === 'Local' ? zone : undefined} v={formatInZone(instant, zone, now)} />
          ))}
        </dl>
      )}
    </div>
  )
}

function Pair({ k, v, title, danger }: { k: string; v: string; title?: string; danger?: boolean }) {
  return (
    <>
      <dt className="text-[13px] leading-5 text-fg-secondary wrap-anywhere" title={title}>
        {k}
      </dt>
      <dd className={cn('min-w-0 text-[13px] leading-5 tabular-nums wrap-anywhere', danger && 'text-danger')}>{v}</dd>
    </>
  )
}
