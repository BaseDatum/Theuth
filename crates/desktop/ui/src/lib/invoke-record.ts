// `invoke` display record: the engine appends one `InvokeCallRecord` to a finished `invoke` call's output, at the very end,
// as "\n<theuth-invoke-record>\n{one-line json}\n</theuth-invoke-record>". It is display-only and rides in the output
// string (no wire change). This mirrors the engine's `split_invoke_record` (crates/agent/src/diff_output.rs): only the
// LAST record, anchored at the end of the output, ever counts. Model text cannot spoof one: the engine neutralises
// carrier tags in it (`&lt;theuth-invoke-record>`), and an earlier or unclosed opener is never read.

/** What one `invoke` call reports about itself. Optional fields are absent when unknown (unpriced provider, no usage). */
export type InvokeRecord = {
  instructionHead: string
  varNames: string[]
  model: string
  latencyMs: number
  tokensIn?: number
  tokensOut?: number
  costUsd?: number
  /** Schema-validation retries performed (0 or 1). */
  retries: number
  error?: string
}

const START = '\n<theuth-invoke-record>\n'
const END = '\n</theuth-invoke-record>'
/** An output that is nothing but the record has no leading newline. */
const BARE_START = '<theuth-invoke-record>\n'

const isCount = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0

function parseRecord(json: string): InvokeRecord | null {
  let raw: unknown
  try {
    raw = JSON.parse(json)
  } catch {
    return null
  }
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null
  const r = raw as Record<string, unknown>
  const names = r.var_names
  if (typeof r.instruction_head !== 'string' || typeof r.model !== 'string') return null
  if (!Array.isArray(names) || !names.every((n) => typeof n === 'string')) return null
  if (!isCount(r.latency_ms)) return null
  if (typeof r.retries !== 'number' || !Number.isInteger(r.retries) || r.retries < 0) return null
  for (const k of ['tokens_in', 'tokens_out', 'cost_usd'] as const) if (r[k] != null && !isCount(r[k])) return null
  if (r.error != null && typeof r.error !== 'string') return null
  return {
    instructionHead: r.instruction_head,
    varNames: names as string[],
    model: r.model,
    latencyMs: r.latency_ms,
    retries: r.retries,
    ...(typeof r.tokens_in === 'number' && { tokensIn: r.tokens_in }),
    ...(typeof r.tokens_out === 'number' && { tokensOut: r.tokens_out }),
    ...(typeof r.cost_usd === 'number' && { costUsd: r.cost_usd }),
    ...(typeof r.error === 'string' && { error: r.error }),
  }
}

/** The visible text (the output without the carrier) and the record, or null when `output` does not end in exactly one
 * valid record: the output must end with `\n</theuth-invoke-record>`, the opener is the last `\n<theuth-invoke-record>\n`
 * (or the very start of the output), and the json between them is one line that parses as an `InvokeRecord`. */
export function splitInvokeRecord(output: string): { visible: string; record: InvokeRecord } | null {
  if (!output.endsWith(END)) return null
  const body = output.slice(0, output.length - END.length)
  const at = body.lastIndexOf(START)
  let from: number
  let json: string
  if (at >= 0) {
    from = at
    json = body.slice(at + START.length)
  } else if (body.startsWith(BARE_START)) {
    from = 0
    json = body.slice(BARE_START.length)
  } else return null
  if (json.includes('\n')) return null
  const record = parseRecord(json)
  return record && { visible: output.slice(0, from), record }
}

/** The output as the cell saw it: without the display record when there is a valid one, else unchanged. */
export const invokeVisible = (output: string): string => splitInvokeRecord(output)?.visible ?? output
