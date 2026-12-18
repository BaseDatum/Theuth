// 248 §5 / briefme contract §2: the pure parts of the desktop briefing panel — ref → item + field, progress, the
// undo countdown, answer chips, the heard/outcome lines, the queue tags and the log verdicts.

import type { AnswerOutcome, AnswerSource, BriefingHeard, BriefingState, ItemBriefState } from '@/lib/briefing'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'

export type Tone = 'ok' | 'warn' | 'danger' | 'muted' | 'accent'

/**
 * `"<item_id>.<field>"` → its parts. Item ids may hold dots (`contact_first:<c>:<email>`), so the longest known id
 * that prefixes the ref wins; unknown refs split at the first dot after an id-looking (`kind:…`) head, and a ref
 * without `:` is a bare field ("lane_counts").
 */
export function splitRef(ref: string, items: readonly string[]): { item: string | null; field: string } {
  let best: string | null = null
  for (const id of items) {
    if ((ref === id || ref.startsWith(`${id}.`)) && (best === null || id.length > best.length)) best = id
  }
  if (best !== null) return { item: best, field: ref.slice(best.length + 1) }
  const colon = ref.indexOf(':')
  if (colon < 0) return { item: null, field: ref }
  const dot = ref.indexOf('.', colon)
  return dot < 0 ? { item: ref, field: '' } : { item: ref.slice(0, dot), field: ref.slice(dot + 1) }
}

const FIELD_NAMES: Record<string, string> = { double: "double's guess", outcomes: 'outcomes' }

/** A field path for people: `asker.role` → "asker role", `outcomes[0].label` → "outcome 1 label". */
export function fieldLabel(field: string): string {
  if (!field) return 'whole item'
  const named = FIELD_NAMES[field]
  if (named) return named
  return field
    .replace(/s\[(\d+)\]/g, (_m, n: string) => ` ${Number(n) + 1}`)
    .replace(/\[(\d+)\]/g, (_m, n: string) => ` ${Number(n) + 1}`)
    .replace(/[._]+/g, ' ')
    .trim()
}

const SETTLED: Record<ItemBriefState, boolean> = {
  pending: false,
  current: false,
  acted: true,
  skipped: true,
  later: true,
  forwarded: true,
  needs_screen: true,
  answered_elsewhere: true,
  failed: true,
}

/** Items settled out of the queue. */
export function progress(st: BriefingState): { done: number; total: number } {
  return { done: st.items.filter((i) => SETTLED[i.state]).length, total: st.items.length }
}

const STATUS: Record<BriefingState['status'], string> = {
  running: 'Running',
  awaiting_read_back: 'Awaiting read-back',
  paused: 'Paused',
  done: 'Done',
}
export const statusLine = (st: BriefingState): string => STATUS[st.status]

/** Elapsed `m:ss` from `start` to `now`. */
export function clock(start: number, now: number): string {
  const s = Math.max(0, Math.floor((now - start) / 1000))
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`
}

/** "Item n of m" for `item`, `null` when it is not in the queue. */
export function itemOrdinal(st: BriefingState, item: string): { n: number; of: number } | null {
  const i = st.items.findIndex((x) => x.item === item)
  return i < 0 ? null : { n: i + 1, of: st.items.length }
}

/** The engine's undo window (`briefing.undo_ms` default); the bar is drawn against it. */
export const UNDO_WINDOW_MS = 5000
/** Whole seconds shown on the Undo button. */
export const undoSeconds = (leftMs: number): number => (leftMs > 0 ? Math.ceil(leftMs / 1000) : 0)
export const undoFraction = (leftMs: number): number => Math.min(1, Math.max(0, leftMs / UNDO_WINDOW_MS))

/** A chip (or read-back yes/no) press: the `useBriefing().answer` arguments. */
export const chipAnswer = (label: string): [string, { source: AnswerSource; label: string }] => [
  label,
  { source: 'button', label },
]

/** The answer chips on screen: the newest utterance's labels while it waits for an answer. */
export function currentChips(st: BriefingState): string[] {
  if (st.status !== 'running') return []
  const u = st.said[st.said.length - 1]
  return u?.expects_answer ? (u.labels ?? []) : []
}

/** What was heard after utterance `seq`, oldest first. */
export const heardAfter = (st: BriefingState, seq: number): BriefingHeard[] =>
  st.heard.filter((h) => h.after_seq === seq).sort((a, b) => a.at_ms - b.at_ms)

/** `"decision:<checkpoint>" | "keywords" | "button"` for people. */
export function classifierLabel(c: string): string {
  return c.startsWith('decision:') ? `decision model · ${c.slice('decision:'.length)}` : c
}

export function outcomeLine(o: AnswerOutcome): { text: string; tone: Tone } {
  switch (o.kind) {
    case 'acted':
      return { text: `Acted: ${o.action}`, tone: 'ok' }
    case 'read_back':
      return { text: 'Read-back', tone: 'warn' }
    case 'forwarded':
      return { text: 'Sent to the agent', tone: 'ok' }
    case 'moved':
      return { text: 'Moved on', tone: 'muted' }
    case 'undone':
      return { text: `Undone: ${o.action}`, tone: 'muted' }
    case 'paused':
      return { text: 'Paused', tone: 'muted' }
    case 'ignored':
      return { text: `Ignored (${o.reason})`, tone: 'muted' }
    case 'needs_screen':
      return { text: `Needs your screen (${o.reason})`, tone: 'warn' }
    case 'failed':
      return { text: `Failed: ${o.error}`, tone: 'danger' }
  }
}

const QUEUE: Record<ItemBriefState, { text: string; tone: Tone }> = {
  pending: { text: 'Next', tone: 'muted' },
  current: { text: 'Now', tone: 'accent' },
  acted: { text: 'Done', tone: 'ok' },
  skipped: { text: 'Skipped', tone: 'muted' },
  later: { text: 'Later', tone: 'muted' },
  forwarded: { text: 'Sent', tone: 'ok' },
  needs_screen: { text: 'Screen', tone: 'warn' },
  answered_elsewhere: { text: 'On screen', tone: 'muted' },
  failed: { text: 'Failed', tone: 'danger' },
}
export const queueTag = (s: ItemBriefState): { text: string; tone: Tone } => QUEUE[s]

/** A log row's validator: `"template" | "accepted" | "rejected:<reason>"`. */
export function validatorVerdict(v: string): { text: string; tone: Tone } {
  if (v === 'accepted') return { text: 'polish accepted', tone: 'ok' }
  if (v.startsWith('rejected')) {
    const reason = v.slice('rejected'.length).replace(/^:/, '')
    return { text: reason ? `rejected: ${reason}` : 'rejected', tone: 'danger' }
  }
  return { text: v, tone: 'muted' }
}

/** The fixture's `?hover=<seq>.<sentence>`: force one sentence's source tooltip open. */
export function parseHover(v: string | null | undefined): { seq: number; sentence: number } | null {
  const m = v ? /^(\d+)\.(\d+)$/.exec(v) : null
  return m ? { seq: Number(m[1]), sentence: Number(m[2]) } : null
}

/** How an item reads in the panel (queue rows, transcript headers, source tooltips). */
export type BriefItemInfo = { title: string; detail?: string; hue?: number }

/** The Inbox's `AttentionItem` → its panel name: the asker's role (else the agent, else the title) and the ask. */
export function briefItemInfo(i: AttentionItem): BriefItemInfo {
  const who = i.asker?.role ?? i.agent ?? null
  const detail = i.ask_line ?? (who ? i.title : null)
  return {
    title: who ?? i.title,
    ...(detail ? { detail } : {}),
    ...(i.effort ? { hue: i.effort.hue } : {}),
  }
}
