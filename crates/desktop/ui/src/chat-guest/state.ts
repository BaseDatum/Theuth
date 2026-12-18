// Design 251 §3/§4: the guest transcript as a pure reducer over server frames plus the page's own sends, so the
// projection rules (upsert by id, resume dedupe by seq, pending sends) are testable without a socket or React.

import type { Author, ChatShareMode, FileRef, GuestEntry, GuestEvent, PresenceViewer, SentState, ServerFrame, ToolStatus } from './types'

export type Row =
  | { kind: 'user'; key: string; text: string; author: Author; files: FileRef[]; at: number }
  | { kind: 'assistant'; key: string; text: string; streaming: boolean; at?: number }
  | { kind: 'tool'; key: string; name: string; title: string; status: ToolStatus; args: unknown; result: string | null; files: FileRef[] }
  | { kind: 'redacted'; key: string; label: string }
  | { kind: 'placeholder'; key: string; what: string }
  | { kind: 'approval'; key: string; tool: string; state: 'waiting' | 'allowed' | 'denied' }
  | { kind: 'note'; key: string; note: 'compacted' | 'interrupted' | 'error' | 'subagent'; text: string }
  | { kind: 'pending'; key: string; id: string; text: string; state: 'sending' | SentState; reason: string | null }

export type GuestState = {
  rows: Row[]
  /** Cursor for the next older history page; `null` when the start is loaded, `undefined` before the first page. */
  older: string | null | undefined
  /** Last event seq applied; resume sends it as `after`. */
  seq: number | null
  guest: string | null
  mode: ChatShareMode | null
  title: string
  expires: number
  running: boolean
  thinking: boolean
  queue: number
  count: number
  viewers: PresenceViewer[]
}

export type Action = ServerFrame | { t: 'local_send'; id: string; text: string }

export const initialState = (): GuestState => ({
  rows: [],
  older: undefined,
  seq: null,
  guest: null,
  mode: null,
  title: '',
  expires: 0,
  running: false,
  thinking: false,
  queue: 0,
  count: 0,
  viewers: [],
})

let notes = 0

/** The row a history entry or live event becomes; `null` for events that only change header state. */
function rowOf(e: GuestEntry | GuestEvent): Row | null {
  switch (e.kind) {
    case 'user':
      return { kind: 'user', key: `u:${e.id}`, text: e.text, author: e.author, files: e.files ?? [], at: e.at }
    case 'assistant':
      return { kind: 'assistant', key: `a:${e.id}`, text: e.text, streaming: false, at: e.at }
    case 'assistant_text':
      return { kind: 'assistant', key: `a:${e.id}`, text: e.text, streaming: true }
    case 'tool':
      return { kind: 'tool', key: `t:${e.call_id}`, name: e.name, title: e.title, status: e.status, args: e.args, result: e.result, files: e.files ?? [] }
    case 'redacted':
      return { kind: 'redacted', key: `t:${e.call_id}`, label: e.label }
    case 'placeholder':
      return { kind: 'placeholder', key: e.call_id ? `t:${e.call_id}` : `p:${++notes}`, what: e.what }
    case 'approval_wait':
      return { kind: 'approval', key: `ap:${e.call_id}`, tool: e.tool, state: 'waiting' }
    case 'compacted':
      return { kind: 'note', key: `n:${++notes}`, note: 'compacted', text: 'Earlier messages were summarised for the agent.' }
    case 'interrupted':
      return { kind: 'note', key: `n:${++notes}`, note: 'interrupted', text: 'Stopped.' }
    case 'error':
      return { kind: 'note', key: `n:${++notes}`, note: 'error', text: e.text }
    case 'subagent':
      return { kind: 'note', key: `n:${++notes}`, note: 'subagent', text: e.name }
    default:
      return null
  }
}

function upsert(rows: Row[], row: Row): Row[] {
  const i = rows.findIndex((r) => r.key === row.key)
  if (i < 0) return [...rows, row]
  const next = rows.slice()
  next[i] = row
  return next
}

/** The echoed user row of one of this page's own sends replaces its pending bubble (matched by author and text). */
function settlePending(rows: Row[], row: Row, me: string | null): Row[] {
  if (row.kind !== 'user' || row.author.kind !== 'guest' || row.author.guest !== me) return rows
  const i = rows.findIndex((r) => r.kind === 'pending' && r.state !== 'rejected' && r.text === row.text)
  return i < 0 ? rows : rows.filter((_, j) => j !== i)
}

function applyEvent(s: GuestState, ev: GuestEvent): GuestState {
  switch (ev.kind) {
    case 'turn_started':
      return { ...s, running: true, thinking: false }
    case 'status':
      return { ...s, thinking: true }
    case 'turn_finished':
      return {
        ...s,
        running: false,
        thinking: false,
        rows: s.rows.map((r) => (r.kind === 'assistant' && r.streaming ? { ...r, streaming: false } : r)),
      }
    case 'queue':
      return { ...s, queue: ev.count }
    case 'title':
      return { ...s, title: ev.title }
    case 'approval_done':
      return {
        ...s,
        rows: s.rows.map((r) => (r.kind === 'approval' && r.key === `ap:${ev.call_id}` ? { ...r, state: ev.allowed ? 'allowed' : 'denied' } : r)),
      }
    default: {
      const row = rowOf(ev)
      if (!row) return s
      const thinking = row.kind === 'assistant' || row.kind === 'tool' ? false : s.thinking
      return { ...s, thinking, rows: upsert(settlePending(s.rows, row, s.guest), row) }
    }
  }
}

export function reduce(s: GuestState, a: Action): GuestState {
  switch (a.t) {
    case 'welcome':
      return {
        ...s,
        guest: a.guest,
        mode: a.mode,
        title: a.title,
        expires: a.expires_ms,
        running: a.running,
        count: a.viewers,
        seq: Math.max(s.seq ?? a.seq, a.seq),
      }
    case 'history': {
      const have = new Set(s.rows.map((r) => r.key))
      const older = a.entries.map(rowOf).filter((r): r is Row => r !== null && !have.has(r.key))
      return { ...s, rows: [...older, ...s.rows], older: a.before }
    }
    case 'event':
      if (s.seq !== null && a.seq <= s.seq) return s
      return { ...applyEvent(s, a.ev), seq: a.seq }
    case 'presence':
      return { ...s, count: a.count, viewers: a.viewers }
    case 'sent':
      return {
        ...s,
        rows: s.rows.map((r) => (r.kind === 'pending' && r.id === a.id ? { ...r, state: a.state, reason: a.reason } : r)),
      }
    case 'local_send':
      return { ...s, rows: [...s.rows, { kind: 'pending', key: `s:${a.id}`, id: a.id, text: a.text, state: 'sending', reason: null }] }
    case 'error':
    case 'closed':
    case 'pong':
      return s
  }
}
