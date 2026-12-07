// What a task cost: the engine's per-task rollup (`cost`) and its outlier flag (`cost_flag`), read from the Task record
// and formatted. The generated `Task` does not carry these two optional fields until the engine half lands, so they are
// declared here and read through `taskCost` / `taskCostFlag`; once the bindings have them the same code reads them.
// The UI never decides what is costly: `cost_flag` is the engine's verdict (> 5x the median done task of the owner).
import type { Task } from '@/rpc/bindings/method.roster.output'

/** Model calls, tokens and spawned children attributed to a task: its checkout sessions plus their descendants. */
export type TaskCostRollup = { calls: number; input_tokens: number; output_tokens: number; children: number; sessions: number }

/** The engine's outlier flag: `ratio` = this task's cost / the median done task of the same owner, `basis` what was compared. */
export type TaskCostFlag = { ratio: number; median: number; basis: 'tokens' | 'calls' | (string & {}) }

type WireCost = { cost?: unknown; cost_flag?: unknown }

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null
const isCount = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0

/** The task's cost rollup; null when the engine sent none (no sessions yet, an older engine) or sent something unreadable. */
export function taskCost(t: Task): TaskCostRollup | null {
  const c = (t as Task & WireCost).cost
  if (!isObject(c)) return null
  const { calls, input_tokens, output_tokens, children, sessions } = c
  if (!isCount(calls) || !isCount(input_tokens) || !isCount(output_tokens) || !isCount(children) || !isCount(sessions)) return null
  return { calls, input_tokens, output_tokens, children, sessions }
}

/** The engine's flag for this task, or null. Shown as sent: the ratio is never recomputed here. */
export function taskCostFlag(t: Task): TaskCostFlag | null {
  const f = (t as Task & WireCost).cost_flag
  if (!isObject(f)) return null
  const { ratio, median, basis } = f
  if (!isCount(ratio) || !isCount(median) || typeof basis !== 'string') return null
  return { ratio, median, basis }
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`
const totalTokens = (c: TaskCostRollup) => c.input_tokens + c.output_tokens

/** 999, 1.2k, 12.3k, 182k, 3.4M: one decimal below 100 of the unit, none above; 999.96k reads 1M, never 1000k. */
export function fmtTokens(n: number): string {
  if (n < 1000) return String(Math.round(n))
  const scaled = (v: number) => (v >= 100 ? Math.round(v) : Math.round(v * 10) / 10)
  const k = scaled(n / 1e3)
  return k < 1000 ? `${k}k` : `${scaled(n / 1e6)}M`
}

/** The exact total, grouped, for tooltips and the modal. */
export const fmtTokensExact = (n: number): string => Math.round(n).toLocaleString('en-US')

/** `182k tok · 14 calls · 2 children` for the card chip (no children, no third part); null without a cost or before the first call. */
export function costChipText(c: TaskCostRollup | null): string | null {
  if (!c || c.calls <= 0) return null
  const parts = [`${fmtTokens(totalTokens(c))} tok`, plural(c.calls, 'call', 'calls')]
  if (c.children > 0) parts.push(plural(c.children, 'child', 'children'))
  return parts.join(' · ')
}

/** `14 calls · 182k tokens · 2 children`; no children, no third part; null without a cost. */
export function costLine(c: TaskCostRollup | null): string | null {
  if (!c) return null
  const parts = [plural(c.calls, 'call', 'calls'), `${fmtTokens(totalTokens(c))} ${totalTokens(c) === 1 ? 'token' : 'tokens'}`]
  if (c.children > 0) parts.push(plural(c.children, 'child', 'children'))
  return parts.join(' · ')
}

/** The chip's tooltip: the line, then the exact token split. */
export function costTitle(c: TaskCostRollup | null): string | null {
  const line = costLine(c)
  if (!c || !line) return null
  return `${line} (${fmtTokensExact(totalTokens(c))} tokens: ${fmtTokensExact(c.input_tokens)} in, ${fmtTokensExact(c.output_tokens)} out)`
}

/** `7.2x the median token use of this owner's done tasks (median 75k tokens)`; `calls` names model calls, an unknown basis reads `model use`. */
export function flagText(f: TaskCostFlag): string {
  const what = f.basis === 'tokens' ? 'token use' : f.basis === 'calls' ? 'model calls' : 'model use'
  const median = f.basis === 'tokens' ? `${fmtTokens(f.median)} tokens` : f.basis === 'calls' ? plural(Math.round(f.median), 'call', 'calls') : fmtTokens(f.median)
  return `${f.ratio.toFixed(1)}x the median ${what} of this owner's done tasks (median ${median})`
}

/** The badge: text, not colour alone. */
export const flagBadgeText = (f: TaskCostFlag): string => `Costly ${f.ratio.toFixed(1)}x`
