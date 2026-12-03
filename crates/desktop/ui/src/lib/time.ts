/**
 * Wall-clock helpers for the transcript (74 §5): the hover timestamp on a message, the gap divider between
 * distant entries, and the `<time …/>` line the engine prepends to inputs the model sees (never shown as text).
 */
import { humanSecs, parseRestart, type RestartNote } from './injected'

const DAY = 86_400_000
/** Entries this far apart get a divider between them. */
export const GAP_MS = 3_600_000

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']

/** `14:03` today, `Mon 14:03` within the last week, `28 Sep 14:03` older. Local time. */
export function formatAt(ms: number, now = Date.now()): string {
  const d = new Date(ms)
  const n = new Date(now)
  const time = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
  if (d.getFullYear() === n.getFullYear() && d.getMonth() === n.getMonth() && d.getDate() === n.getDate()) return time
  if (now - ms < 7 * DAY) return `${DAYS[d.getDay()]} ${time}`
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${time}`
}

const FULL_AT_FMT = new Intl.DateTimeFormat(undefined, { dateStyle: 'full', timeStyle: 'short' })

/** The full local date-time, for a `title`. */
export const fullAt = (ms: number): string => FULL_AT_FMT.format(ms)

/** `1 h 12 min later · Mon 15:15` when `next` is at least {@link GAP_MS} after `prev`; `null` otherwise. */
export function gapLabel(prev: number | undefined, next: number | undefined, now = Date.now()): string | null {
  if (prev === undefined || next === undefined || next - prev < GAP_MS) return null
  return `${humanSecs(Math.floor((next - prev) / 1000))} later · ${formatAt(next, now)}`
}

/** `rows` with a `{ key, gap }` divider before every row at least {@link GAP_MS} after the previous timed one; derived at
 * render time, never stored. */
export function withGaps<R extends { key: string }>(rows: R[], at: (row: R) => number | undefined, now = Date.now()): (R | { key: string; gap: string })[] {
  const out: (R | { key: string; gap: string })[] = []
  let prev: number | undefined
  for (const row of rows) {
    const t = at(row)
    const gap = gapLabel(prev, t, now)
    if (gap) out.push({ key: `gap:${row.key}`, gap })
    out.push(row)
    if (t !== undefined) prev = t
  }
  return out
}

/** The engine's leading `<time now="2026-09-28 14:03 -07:00 (Mon)" …/>` line split off `text` (74 §3): `text` is the rest,
 * never shown with the stamp; `at` (ms) is the stamp's instant, the hover time when the row has no `messages.at`. Every
 * user text a frontend renders — live `TurnStarted`/`InputInjected`, history rows — passes through here. */
export function splitTime(text: string): { text: string; at?: number } {
  const t = text.trimStart()
  if (!t.startsWith('<time ')) return { text }
  const end = t.indexOf('/>')
  if (end < 0) return { text }
  const rest = t.slice(end + 2)
  const now = /^<time now="(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}) ([+-]\d{2}:\d{2})/.exec(t)
  const at = now ? Date.parse(`${now[1]}T${now[2]}${now[3]}`) : NaN
  return { text: rest.startsWith('\n') ? rest.slice(1) : rest, ...(Number.isNaN(at) ? {} : { at }) }
}

/** 183 §12.4: a resumed batch's first tool result opens with `<engine_restart …/>` (109 §4.3), around the `<time/>`
 * stamp either way; `text` is the output without both, `restart` the note for the EngineRestartCard. Never shown raw. */
export function splitRestart(output: string): { text: string; restart?: RestartNote & { text: string } } {
  const t = splitTime(output).text
  if (!t.startsWith('<engine_restart ')) return { text: t }
  const end = t.indexOf('/>')
  if (end < 0) return { text: t }
  const { kind: _, ...restart } = parseRestart(t.slice(0, end + 2))
  const rest = t.slice(end + 2)
  return { text: splitTime(rest.startsWith('\n') ? rest.slice(1) : rest).text, restart }
}

/** The thinking time behind "Thought" (91): `undefined` under a second, `9s` (nearest second) under a minute,
 * `1m 12s` / `2m` under an hour, `1h 2m` beyond. */
export function fmtThought(ms: number): string | undefined {
  if (!(ms >= 1000)) return undefined
  const total = Math.round(ms / 1000)
  if (total < 60) return `${total}s`
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60
  if (h > 0) return m > 0 ? `${h}h ${m}m` : `${h}h`
  return s > 0 ? `${m}m ${s}s` : `${m}m`
}
