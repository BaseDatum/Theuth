// 248 §5 / briefme contract §2–§5: the "Brief me" client. The engine (`crates/briefing`) owns the queue, the
// script, the classifier and the actions; Talk (`crates/talk`, responder mode) owns the audio. This module keeps
// every briefing this client has seen — from each RPC's `BriefingStep` and from the `briefing` wire events (a
// second screen watching a phone briefing) — and exposes the typed RPCs and `useBriefing()`.
//
// The wire types below mirror contract §2 by hand until the generated bindings carry them; names and shapes are
// the contract's (snake_case on the wire).

import { useEffect, useSyncExternalStore } from 'react'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'

// ---- wire types (contract §2) ------------------------------------------------------------------------------

export type BriefingId = string
export type BriefingSurface = 'desktop' | 'phone' | 'telegram' | 'signal' | 'whatsapp' | 'slack' | 'test'
export type UtteranceKind = 'overview' | 'item' | 'more' | 'read_back' | 'confirm' | 'boundary' | 'recap' | 'notice'
export type Earcon = 'done' | 'declined' | 'error'
export type AttentionLane = 'stopped' | 'when_you_can' | 'digest'

/** One spoken sentence and where every word of it came from: `refs` are `"<item_id>.<field>"`. */
export type BriefingSentence = { text: string; refs: string[]; item?: string | null }

export type BriefingUtterance = {
  seq: number
  kind: UtteranceKind
  item?: string | null
  sentences: BriefingSentence[]
  earcon?: Earcon | null
  expects_answer: boolean
  /** Answer chips; clicking one is `AnswerSource` `button` with `label`. */
  labels?: string[]
  words: number
  polished?: boolean
}

export type BriefingListEntry = { n: number; item: string; line: string; labels: string[] }
export type AnswerSource = 'voice' | 'text' | 'button'

export type BriefingAnswer = {
  briefing: BriefingId
  transcript: string
  source: AnswerSource
  item?: string | null
  label?: string | null
}

export type MappedAnswer = {
  label: string
  action?: string | null
  /** The decision model's raw margin. */
  confidence: number
  note?: string | null
  /** `"decision:<checkpoint>" | "keywords" | "button"`. */
  classifier: string
}

export type AnswerOutcome =
  | { kind: 'acted'; action: string; undo_until_ms: number }
  | { kind: 'read_back' }
  | { kind: 'forwarded'; session: string }
  | { kind: 'moved' }
  | { kind: 'undone'; action: string }
  | { kind: 'paused' }
  | { kind: 'ignored'; reason: string }
  | { kind: 'needs_screen'; reason: string }
  | { kind: 'failed'; error: string }

export type BriefingStatus = 'running' | 'awaiting_read_back' | 'paused' | 'done'
export type ItemBriefState =
  | 'pending'
  | 'current'
  | 'acted'
  | 'skipped'
  | 'later'
  | 'forwarded'
  | 'needs_screen'
  | 'answered_elsewhere'
  | 'failed'

export type BriefingItem = { item: string; lane: AttentionLane; state: ItemBriefState; action?: string | null }

export type BriefingRecap = {
  acted: number
  forwarded: number
  later: number
  skipped: number
  needs_screen: number
  answered_elsewhere: number
  failed: number
  text: string
}

export type BriefingHeard = {
  after_seq: number
  transcript: string
  answer: MappedAnswer | null
  outcome: AnswerOutcome
  at_ms: number
}

export type BriefingState = {
  id: BriefingId
  surface: BriefingSurface
  status: BriefingStatus
  started_ms: number
  cursor: number
  items: BriefingItem[]
  said: BriefingUtterance[]
  heard: BriefingHeard[]
  undo_until_ms?: number | null
  recap?: BriefingRecap | null
  push_to_talk: boolean
}

/** What every call returns: the new state and what to say now, in order. */
export type BriefingStep = { state: BriefingState; say: BriefingUtterance[]; list?: BriefingListEntry[] }

export type BriefingStart = {
  surface: BriefingSurface
  /** Resume a paused briefing < 30 min old (engine default `true`). */
  resume?: boolean
  skip_overview?: boolean | null
  /** The surface reports echo cancellation; `false` → `push_to_talk`. */
  aec?: boolean | null
  /** The `TalkId` driving it, if any. */
  talk?: string | null
}

/** One row of the briefing log; `validator` is `"template" | "accepted" | "rejected:<reason>"`. */
export type BriefingLogRow = {
  seq: number
  item: string | null
  text: string
  refs: string[]
  model: string | null
  validator: string
  at_ms: number
}

export type BriefingEventKind =
  | { kind: 'started' }
  | { kind: 'said'; utterance: BriefingUtterance }
  | { kind: 'answered'; heard: BriefingHeard }
  | { kind: 'undone'; action: string }
  | { kind: 'paused' }
  | { kind: 'resumed' }
  | { kind: 'ended'; recap: BriefingRecap }

export type BriefingEvent = { briefing: BriefingId; surface: BriefingSurface; event: BriefingEventKind }

/** The wire topic `WireEvent::Briefing` rides (lane 1 names it; `briefing.events@1` until bindings say otherwise). */
export const BRIEFING_TOPIC = 'briefing.events@1'

// ---- RPCs (contract §4) ------------------------------------------------------------------------------------

export type BriefingApi = {
  start(start: BriefingStart): Promise<BriefingStep>
  next(id: BriefingId): Promise<BriefingStep>
  answer(answer: BriefingAnswer): Promise<BriefingStep>
  undo(id: BriefingId): Promise<BriefingStep>
  stop(id: BriefingId): Promise<BriefingState>
  /** `null` id = the newest running/paused briefing. */
  state(id?: BriefingId | null): Promise<BriefingState | null>
  /** The client finished playing utterance `seq` (echo guard + undo clock). */
  heard(id: BriefingId, seq: number): Promise<void>
  log(id: BriefingId): Promise<BriefingLogRow[]>
}

/** Anything with the generic JSON-RPC `call` (`RpcClient`, a test double). */
export type BriefingCaller = { call<T>(method: string, params: unknown[]): Promise<T> }

/** The `briefing_*` methods over `c`, positional params as the engine declares them. */
export function briefingApi(c: BriefingCaller): BriefingApi {
  return {
    start: (start) => c.call('briefing_start', [start]),
    next: (id) => c.call('briefing_next', [id]),
    answer: (answer) => c.call('briefing_answer', [answer]),
    undo: (id) => c.call('briefing_undo', [id]),
    stop: (id) => c.call('briefing_stop', [id]),
    state: (id) => c.call('briefing_state', [id ?? null]),
    heard: (id, seq) => c.call('briefing_heard', [id, seq]),
    log: (id) => c.call('briefing_log', [id]),
  }
}

// ---- store -------------------------------------------------------------------------------------------------

export type Briefings = {
  /** Every briefing this client has a state for. */
  byId: Record<BriefingId, BriefingState>
  /** The newest briefing a step or event named. */
  current: BriefingId | null
  /** Briefings an event named before any state arrived: `briefing_state(id)` fills them. */
  stale: BriefingId[]
  /** The newest step's `say`/`list`, for surfaces that render the queue (channels, the phone list). */
  lastSay: BriefingUtterance[]
  lastList: BriefingListEntry[]
}

export const EMPTY: Briefings = { byId: {}, current: null, stale: [], lastSay: [], lastList: [] }

const withState = (s: Briefings, st: BriefingState): Briefings => ({
  ...s,
  byId: { ...s.byId, [st.id]: st },
  current: st.id,
  stale: s.stale.filter((id) => id !== st.id),
})

/** A `BriefingStep` (any RPC's reply) replaces its briefing's state. */
export function applyStep(s: Briefings, step: BriefingStep): Briefings {
  return { ...withState(s, step.state), lastSay: step.say, lastList: step.list ?? [] }
}

/** A `BriefingState` alone (`briefing_stop`, `briefing_state`). */
export function applyState(s: Briefings, st: BriefingState | null): Briefings {
  return st ? withState(s, st) : s
}

/** One wire event; idempotent with the step that produced it. */
export function applyEvent(s: Briefings, e: BriefingEvent): Briefings {
  const cur = s.byId[e.briefing]
  if (!cur) {
    if (e.event.kind === 'ended') return s
    return s.stale.includes(e.briefing) ? s : { ...s, stale: [...s.stale, e.briefing] }
  }
  const put = (st: BriefingState): Briefings => ({ ...s, byId: { ...s.byId, [st.id]: st }, current: st.id })
  const ev = e.event
  switch (ev.kind) {
    case 'started':
      return put({ ...cur, status: 'running' })
    case 'said':
      return cur.said.some((u) => u.seq === ev.utterance.seq)
        ? s
        : put({ ...cur, said: [...cur.said, ev.utterance].sort((a, b) => a.seq - b.seq) })
    case 'answered': {
      const h = ev.heard
      if (cur.heard.some((x) => x.after_seq === h.after_seq && x.at_ms === h.at_ms && x.transcript === h.transcript)) return s
      const undo = h.outcome.kind === 'acted' ? h.outcome.undo_until_ms : cur.undo_until_ms
      const status: BriefingStatus = h.outcome.kind === 'read_back' ? 'awaiting_read_back' : cur.status === 'awaiting_read_back' ? 'running' : cur.status
      return put({ ...cur, heard: [...cur.heard, h], undo_until_ms: undo ?? null, status })
    }
    case 'undone':
      return put({ ...cur, undo_until_ms: null })
    case 'paused':
      return put({ ...cur, status: 'paused' })
    case 'resumed':
      return put({ ...cur, status: 'running' })
    case 'ended':
      return put({ ...cur, status: 'done', recap: ev.recap, undo_until_ms: null })
  }
}

/** Milliseconds of the undo window left at `now` (0 = no Undo button). */
export function undoLeftMs(st: BriefingState, now: number): number {
  return st.undo_until_ms ? Math.max(0, st.undo_until_ms - now) : 0
}

/** The utterance a sentence belongs to and the item it speaks about. */
export const currentUtterance = (st: BriefingState): BriefingUtterance | undefined => st.said[st.said.length - 1]

/** The newest answer still waiting for "yes"/"no" (status `awaiting_read_back`). */
export const pendingReadBack = (st: BriefingState): BriefingHeard | undefined =>
  st.status === 'awaiting_read_back' ? [...st.heard].reverse().find((h) => h.outcome.kind === 'read_back') : undefined

let store: Briefings = EMPTY
const subs = new Set<() => void>()

function set(next: Briefings): void {
  if (next === store) return
  store = next
  for (const cb of subs) cb()
}

/** The store now, outside React. */
export const currentBriefings = (): Briefings => store
/** Feed a step (exported for fixtures and Talk's responder echo). */
export const ingestStep = (step: BriefingStep): void => set(applyStep(store, step))
export const ingestState = (st: BriefingState | null): void => set(applyState(store, st))
export const ingestEvent = (e: BriefingEvent): void => set(applyEvent(store, e))
/** Tests and the dev fixture start from a known store. */
export const resetBriefings = (next: Briefings = EMPTY): void => set(next)

const subscribe = (cb: () => void) => {
  subs.add(cb)
  return () => void subs.delete(cb)
}
const snapshot = () => store

/** Subscribe the store to the wire events; once per app boot. Returns the unsubscribe. */
export function installBriefingListeners(): () => void {
  return onTopic(BRIEFING_TOPIC as unknown as Parameters<typeof onTopic>[0], (e) => ingestEvent(e as unknown as BriefingEvent))
}

export type UseBriefing = {
  /** The current briefing, `null` before any. */
  state: BriefingState | null
  /** The newest step's utterances (what is being said now). */
  say: BriefingUtterance[]
  list: BriefingListEntry[]
  /** `null` while not connected (the dev fixture). */
  api: BriefingApi | null
  start(opts?: Partial<BriefingStart>): Promise<void>
  /** Typed or spoken text (`source` text/voice) or a chip (`label`, source `button`). */
  answer(transcript: string, opts?: { source?: AnswerSource; label?: string; item?: string }): Promise<void>
  undo(): Promise<void>
  next(): Promise<void>
  stop(): Promise<void>
  log(): Promise<BriefingLogRow[]>
}

/**
 * The current briefing plus its actions. `surface` defaults to `desktop`. When an engine connection exists, the
 * hook also fetches `briefing_state` once for a briefing an event named but this client has not seen (`stale`).
 */
export function useBriefing(surface: BriefingSurface = 'desktop'): UseBriefing {
  const s = useSyncExternalStore(subscribe, snapshot, snapshot)
  const client = useConnection((c) => c.client)
  const api = client ? briefingApi(client) : null
  const st = s.current ? (s.byId[s.current] ?? null) : null
  const staleKey = s.stale.join(',')
  useEffect(() => {
    if (!api || !staleKey) return
    for (const id of staleKey.split(',')) void api.state(id).then(ingestState, () => undefined)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, staleKey])
  const need = (): BriefingApi => {
    if (!api) throw new Error('not connected')
    return api
  }
  const id = (): BriefingId => {
    if (!st) throw new Error('no briefing')
    return st.id
  }
  return {
    state: st,
    say: s.lastSay,
    list: s.lastList,
    api,
    start: async (opts) => ingestStep(await need().start({ surface, resume: true, ...opts })),
    answer: async (transcript, opts) =>
      ingestStep(
        await need().answer({
          briefing: id(),
          transcript,
          source: opts?.source ?? (opts?.label ? 'button' : 'text'),
          ...(opts?.label !== undefined ? { label: opts.label } : {}),
          ...(opts?.item !== undefined ? { item: opts.item } : {}),
        }),
      ),
    undo: async () => ingestStep(await need().undo(id())),
    next: async () => ingestStep(await need().next(id())),
    stop: async () => ingestState(await need().stop(id())),
    log: async () => need().log(id()),
  }
}
