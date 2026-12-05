// The `show_time` receipt (v1), parsed for its card. Pure: no React, no storage, no clock unless a caller leaves `now` out.
//
//   show_time v1 | <label>=<instant> | …            line 1: one cell per input, in input order; <instant> is UTC RFC 3339 or `ERR`
//   <label>: <input> → <instant> (<format>[; assumed <what>])   lines 2..n: the human rows
//   <label>: <input> → error: <reason>
//
// The card takes its instants from line 1 and never re-parses an input; the human rows only add format, assumed note, input and reason.

export type ReceiptRow = {
  label: string
  /** Epoch milliseconds; `null` for an `ERR` cell. */
  instant: number | null
  format?: string
  /** What the parser assumed (`year 2026, zone UTC`). */
  assumed?: string
  input?: string
  error?: string
}
export type Receipt = { ok: true; rows: ReceiptRow[] } | { ok: false }

const HEADER = 'show_time v1'
const OK_ROW = /^(.*) → (\S+) \((\w+)(?:; assumed ([^)]*))?\)$/
const ERR_ROW = /^(.*?) → error: (.*)$/

export function parseReceipt(text: string): Receipt {
  const [head = '', ...rest] = text.split('\n').map((l) => l.replace(/\r$/, ''))
  const cells = head.split('|').map((c) => c.trim())
  if (cells[0] !== HEADER) return { ok: false }
  const used = new Set<number>()
  const rows: ReceiptRow[] = []
  for (const cell of cells.slice(1)) {
    const eq = cell.lastIndexOf('=')
    if (eq <= 0) continue
    const label = cell.slice(0, eq)
    const raw = cell.slice(eq + 1)
    const row: ReceiptRow = { label, instant: raw === 'ERR' ? null : Date.parse(raw) }
    if (row.instant !== null && Number.isNaN(row.instant)) {
      row.instant = null
      row.error = `unreadable instant ${raw}`
    }
    const at = rest.findIndex((l, i) => !used.has(i) && l.startsWith(`${label}: `))
    if (at >= 0) {
      used.add(at)
      const body = (rest[at] as string).slice(label.length + 2)
      const ok = OK_ROW.exec(body)
      const err = ok ? null : ERR_ROW.exec(body)
      if (ok) {
        row.input = ok[1]
        row.format = ok[3]
        if (ok[4]) row.assumed = ok[4]
      } else if (err) {
        row.input = err[1]
        row.error = err[2]
      }
    }
    if (row.instant === null && row.error === undefined) row.error = 'not parsed'
    rows.push(row)
  }
  return rows.length > 0 ? { ok: true, rows } : { ok: false }
}

const formatters = new Map<string, Intl.DateTimeFormat>()
function formatter(zone: string): Intl.DateTimeFormat {
  let f = formatters.get(zone)
  if (!f) {
    f = new Intl.DateTimeFormat('en-GB', { timeZone: zone, weekday: 'short', day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })
    formatters.set(zone, f)
  }
  return f
}
function parts(ms: number, zone: string): Record<string, string> {
  const out: Record<string, string> = {}
  for (const p of formatter(zone).formatToParts(ms)) out[p.type] = p.value
  return out
}

/** `Sat 5 Dec, 18:09:01` in `zone`: the year only when it is not the current one there, milliseconds only when nonzero. */
export function formatInZone(ms: number, zone: string, now: number = Date.now()): string {
  const p = parts(ms, zone)
  const year = p.year === parts(now, zone).year ? '' : ` ${p.year}`
  const frac = ((ms % 1000) + 1000) % 1000
  return `${p.weekday} ${p.day} ${p.month}${year}, ${p.hour}:${p.minute}:${p.second}${frac ? `.${String(frac).padStart(3, '0')}` : ''}`
}

const tidy = (n: number) => String(Number(n.toFixed(1)))

/** A signed gap in the most compact unit: `+0 s`, `+250 ms`, `+3.2 s`, `+1.5 min`, `-2 h`, `+3 d`. */
export function formatDelta(ms: number): string {
  const sign = ms < 0 ? '-' : '+'
  const a = Math.abs(ms)
  if (a === 0) return '+0 s'
  if (a < 1000) return `${sign}${Math.round(a)} ms`
  for (const [size, unit, limit] of [[1000, 's', 60], [60_000, 'min', 60], [3_600_000, 'h', 24]] as const) {
    const v = a / size
    if (Number(v.toFixed(1)) < limit) return `${sign}${tidy(v)} ${unit}`
  }
  return `${sign}${tidy(a / 86_400_000)} d`
}

/** `14 min ago`, `in 5 s`, `2 h ago`, `just now` within a second; whole units. */
export function formatRelative(ms: number, now: number = Date.now()): string {
  const diff = now - ms
  const a = Math.abs(diff)
  if (a < 1000) return 'just now'
  const s = Math.round(a / 1000)
  const min = Math.round(s / 60)
  const h = Math.round(min / 60)
  const d = Math.round(h / 24)
  const text = s < 60 ? `${s} s` : min < 60 ? `${min} min` : h < 24 ? `${h} h` : d < 365 ? `${d} d` : `${Math.round(d / 365)} y`
  return diff >= 0 ? `${text} ago` : `in ${text}`
}
