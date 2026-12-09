import { ChevronRight } from 'lucide-react'
import { resultLine } from '@/lib/describe'
import { compact, usd } from '@/lib/costs/format'
import { type InvokeRecord, splitInvokeRecord } from '@/lib/invoke-record'
import { disclosureKey, useDisclosure } from '@/lib/tool-runs'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'
import { ToolSpinner } from './Indicators'
import { toolCardFill } from './tool-card'

type Tool = Extract<Entry, { kind: 'tool' }>

/** One `invoke` call of a cell, as the card shows it. `record` is null while the call runs and for an output that carries
 * no valid display record; such a call counts in `invoke ×N` and nothing else (except a failed tool result). */
export type InvokeRow = {
  id: string
  /** The instruction as far as it is known: the record's head, else the call's `instruction` argument. */
  head: string
  running: boolean
  record: InvokeRecord | null
  /** The failure text, when the call failed. */
  error: string | null
  /** The output as the cell saw it (without the display record). */
  visible: string
}

const HEAD_MAX = 120

/** The call's row: the record parsed from its output. A finished call whose tool result is an error is a failure even
 * without a record (its first output line is the error). */
export function invokeRow(tool: Tool): InvokeRow {
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const split = tool.result ? splitInvokeRecord(tool.result.output) : null
  const instruction = (tool.args as Record<string, unknown> | undefined)?.instruction
  const visible = split ? split.visible : (tool.result?.output ?? '')
  const record = split?.record ?? null
  const error = record?.error ?? (!running && tool.result?.isError ? resultLine(visible) || 'failed' : null)
  const head = record?.instructionHead ?? (typeof instruction === 'string' ? instruction.slice(0, HEAD_MAX) : '')
  return { id: tool.id, head, running, record, error, visible }
}

export type InvokeSummary = {
  calls: number
  running: number
  failed: number
  /** Distinct models the records name. */
  models: string[]
  /** Sums over the calls that report them; null when no call does. */
  tokensIn: number | null
  tokensOut: number | null
  costUsd: number | null
}

function sum(rows: InvokeRow[], pick: (r: InvokeRecord) => number | undefined): number | null {
  const known = rows.flatMap((r) => {
    const v = r.record && pick(r.record)
    return v === undefined || v === null ? [] : [v]
  })
  return known.length ? known.reduce((a, b) => a + b, 0) : null
}

export function summarizeInvoke(rows: InvokeRow[]): InvokeSummary {
  return {
    calls: rows.length,
    running: rows.filter((r) => r.running).length,
    failed: rows.filter((r) => r.error !== null).length,
    models: [...new Set(rows.flatMap((r) => (r.record?.model ? [r.record.model] : [])))],
    tokensIn: sum(rows, (r) => r.tokensIn),
    tokensOut: sum(rows, (r) => r.tokensOut),
    costUsd: sum(rows, (r) => r.costUsd),
  }
}

const tokens = (tin: number | undefined | null, tout: number | undefined | null): string => `${compact(tin ?? 0)}/${compact(tout ?? 0)} tok`

/** Header parts: `invoke ×6`, the model (or `3 models`), `1.2k/340 tok`, `$0.0042`, `1 running`, `1 failed`; unknown parts are left out. */
export function invokeParts(s: InvokeSummary): { text: string; danger?: boolean }[] {
  const parts: { text: string; danger?: boolean }[] = [{ text: `invoke ×${s.calls}` }]
  if (s.models.length) parts.push({ text: s.models.length === 1 ? (s.models[0] as string) : `${s.models.length} models` })
  if (s.tokensIn !== null || s.tokensOut !== null) parts.push({ text: tokens(s.tokensIn, s.tokensOut) })
  if (s.costUsd !== null) parts.push({ text: usd(s.costUsd) })
  if (s.running) parts.push({ text: `${s.running} running` })
  if (s.failed) parts.push({ text: `${s.failed} failed`, danger: true })
  return parts
}

/** `840 ms`, `2.4 s`, `3 min`. */
const latency = (ms: number): string => (ms < 1000 ? `${Math.round(ms)} ms` : ms < 60_000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms / 60_000)} min`)

/** One card for every `invoke` call a python cell made: `invoke ×N · model · tokens in/out · $ · failures`, expanding to a
 * row per call (instruction head, variable names, latency, tokens, retry, error). Open state lives in the disclosure store
 * (`invoke|<first call id>`). The header wraps and the rows stack, so nothing overflows a phone. */
export function InvokeCard({ calls }: { calls: Tool[] }) {
  const first = calls[0] as Tool
  const [open, setOpen] = useDisclosure(disclosureKey('invoke', first.callId))
  const rows = calls.map(invokeRow)
  const summary = summarizeInvoke(rows)
  return (
    <div className={cn('my-2 min-w-0 rounded-xl border border-border-subtle px-4 py-3 text-sm', toolCardFill)}>
      <button
        type="button"
        className="flex w-full min-w-0 items-center gap-2 text-left font-medium pointer-coarse:min-h-11"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <ChevronRight className={cn('size-4 shrink-0 transition-transform duration-200', open && 'rotate-90')} />
        <span className="shrink-0 text-fg-secondary">↳</span>
        <span className="min-w-0 wrap-anywhere">
          {invokeParts(summary).map((p, i) => (
            <span key={p.text} className={p.danger ? 'text-danger' : undefined}>{i ? ` · ${p.text}` : p.text}</span>
          ))}
        </span>
        {summary.running > 0 && <ToolSpinner />}
      </button>
      {open && (
        <ul className="mt-2 flex min-w-0 flex-col divide-y divide-border-subtle">
          {rows.map((row) => (
            <InvokeRowView key={row.id} row={row} />
          ))}
        </ul>
      )}
    </div>
  )
}

function InvokeRowView({ row }: { row: InvokeRow }) {
  const { record } = row
  const meta = [
    record?.model,
    record && latency(record.latencyMs),
    record && (record.tokensIn !== undefined || record.tokensOut !== undefined) ? tokens(record.tokensIn, record.tokensOut) : null,
    record?.costUsd !== undefined ? usd(record.costUsd) : null,
    record && record.retries > 0 ? 'retried once' : null,
    row.running ? 'running' : null,
  ].filter((m): m is string => !!m)
  return (
    <li className="flex min-w-0 flex-col gap-1 py-2 first:pt-0 last:pb-0">
      <div className="wrap-anywhere">{row.head || resultLine(row.visible) || 'invoke'}</div>
      {record && record.varNames.length > 0 && (
        <ul className="flex flex-wrap gap-1" aria-label="variables">
          {record.varNames.map((v) => (
            <li key={v} className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs text-fg-secondary wrap-anywhere">{v}</li>
          ))}
        </ul>
      )}
      {meta.length > 0 && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-xs tabular-nums text-fg-secondary">
          {meta.map((m) => (
            <span key={m} className="wrap-anywhere">{m}</span>
          ))}
        </div>
      )}
      {row.error !== null && <div className="font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap" title={row.error}>{`✗ ${row.error}`}</div>}
    </li>
  )
}
