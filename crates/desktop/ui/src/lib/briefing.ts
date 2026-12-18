// 248 §5 / briefme contract §2–§5: the "Brief me" client. The engine (`crates/briefing`) owns the queue, the
// script, the classifier and the actions; Talk (`crates/talk`, responder mode) owns the audio. This module keeps
// every briefing this client has seen — from each RPC's `BriefingStep` and from the `briefing` wire events (a
// second screen watching a phone briefing) — and exposes the typed RPCs and `useBriefing()`.
//
// The wire types are the generated bindings' (`just ts-desktop`, from the engine's OpenRPC schema).

import { useEffect, useSyncExternalStore } from 'react'
import { makeApi } from '@/rpc/bindings/client'
import type * as Ev from '@/rpc/bindings/event.briefing_2eevents.output'
import type * as In from '@/rpc/bindings/method.briefing.input'
import type * as Out from '@/rpc/bindings/method.briefing.output'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'

// ---- wire types (contract §2, generated) -------------------------------------------------------------------

export type BriefingId = Out.BriefingId
export type BriefingSurface = Out.BriefingSurface
export type UtteranceKind = Out.UtteranceKind
export type Earcon = Out.Earcon
export type AttentionLane = Out.AttentionLane
/** One spoken sentence and where every word of it came from: `refs` are `"<item_id>.<field>"`. */
export type BriefingSentence = Out.BriefingSentence
export type BriefingUtterance = Out.BriefingUtterance
export type BriefingListEntry = Out.BriefingListEntry
export type AnswerSource = In.AnswerSource
export type BriefingAnswer = In.BriefingAnswer
export type MappedAnswer = Out.MappedAnswer
export type AnswerOutcome = Out.AnswerOutcome
export type BriefingStatus = Out.BriefingStatus
export type ItemBriefState = Out.ItemBriefState
export type BriefingItem = Out.BriefingItem
export type BriefingRecap = Out.BriefingRecap
export type BriefingHeard = Out.BriefingHeard
export type BriefingState = Out.BriefingState
/** What every call returns: the new state and what to say now, in order. */
export type BriefingStep = Out.BriefingStep
export type BriefingStart = In.BriefingStart
/** One row of the briefing log; `validator` is `"template" | "accepted" | "rejected:<reason>"`. */
export type BriefingLogRow = Out.BriefingLogRow
export type BriefingEventKind = Ev.BriefingEventKind
export type BriefingEvent = Ev.BriefingEvent

/** The wire topic `WireEvent::Briefing` rides. */
export const BRIEFING_TOPIC = 'briefing.events@1' as const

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

/** The `briefing_*` methods over `c`, through the generated client. */
export function briefingApi(c: BriefingCaller): BriefingApi {
  const api = makeApi(c)
  return {
    start: (start) => api.briefing_start(start),
    next: (id) => api.briefing_next(id),
    answer: (answer) => api.briefing_answer(answer),
    undo: (id) => api.briefing_undo(id),
    stop: (id) => api.briefing_stop(id),
    state: (id) => api.briefing_state(id ?? null),
    heard: async (id, seq) => void (await api.briefing_heard(id, seq)),
    log: (id) => api.briefing_log(id),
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
      if (cur.heard.some((x) => x.after_seq === h.after_seq && x.at_ms === h.at_ms && x.transcript === h.transcript))
        return s
      const undo = h.outcome.kind === 'acted' ? h.outcome.undo_until_ms : cur.undo_until_ms
      const status: BriefingStatus =
        h.outcome.kind === 'read_back'
          ? 'awaiting_read_back'
          : cur.status === 'awaiting_read_back'
            ? 'running'
            : cur.status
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
  return onTopic(BRIEFING_TOPIC, ingestEvent)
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
