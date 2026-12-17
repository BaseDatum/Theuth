// 248 §5.4 / briefme contract §7: a desktop briefing rides a Talk in responder mode. `briefMe` (the Inbox's Brief me)
// makes sure a talk runs, starts or resumes the briefing on it and hands the talk to it (`talk_set_responder`);
// `endBriefing` hands it back. Push-to-talk (the voice key) lives in `briefing-ptt.ts`.
//
// `talk_set_responder` is not in the generated bindings yet; it goes through the raw JSON-RPC client.

import { type BriefingCaller, type BriefingState, type BriefingStep, type BriefingSurface, briefingApi, ingestState, ingestStep } from '@/lib/briefing'
import * as talk from '@/lib/talk'
import type { Api } from '@/rpc/bindings/client'
import type { Aec } from '@/rpc/bindings/method.talk.output'
import { useConnection } from '@/store/connection'

/** The talk a briefing runs on. */
export type TalkHandle = { id: string; aec: Aec | null }

export type TalkResponder = { kind: 'briefing'; id: string }

/** How long `briefMe` waits for a fresh talk's id. */
export const TALK_START_MS = 20_000

/**
 * Start (or resume) the briefing on the talk `deps.talk()` yields, then make that talk speak and hear it. `phone`
 * (the iOS CallKit call, 248 §5.4) always has echo cancellation from CallKit's voice processing, so barge-in stays on.
 */
export async function runBriefMe(
  deps: { talk(): Promise<TalkHandle>; call: BriefingCaller['call'] },
  surface: Extract<BriefingSurface, 'desktop' | 'phone'> = 'desktop',
): Promise<BriefingStep> {
  const t = await deps.talk()
  const aec = surface === 'phone' || t.aec === 'vpio'
  const step = await briefingApi(deps).start({ surface, resume: true, aec, talk: t.id })
  ingestStep(step)
  const responder: TalkResponder = { kind: 'briefing', id: step.state.id }
  await deps.call<null>('talk_set_responder', [t.id, responder])
  return step
}

/**
 * Resolves with the talk once `get()` is `on` with an id; rejects when it falls back to `off` or after `timeoutMs`.
 * `get`/`subscribe` are the talk store's (`currentTalk`, `subscribeTalk`).
 */
export function waitTalkOn(
  get: () => { phase: string; id: string | null; aec?: Aec | null },
  subscribe: (cb: () => void) => () => void,
  timeoutMs: number,
): Promise<TalkHandle> {
  const { promise, resolve, reject } = Promise.withResolvers<TalkHandle>()
  const settle = (): boolean => {
    const t = get()
    if (t.phase === 'on' && t.id) resolve({ id: t.id, aec: t.aec ?? null })
    else if (t.phase === 'off') reject(new Error('Talk did not start'))
    else return false
    return true
  }
  if (settle()) return promise
  const off = subscribe(() => {
    if (settle()) stop()
  })
  const timer = setTimeout(() => {
    stop()
    reject(new Error('Talk did not start'))
  }, timeoutMs)
  const stop = () => {
    off()
    clearTimeout(timer)
  }
  return promise
}

/** The talk this client opened for the briefing (ended with it); `null` when it rode an existing talk. */
let ownTalk: string | null = null

/** A running talk, or a new one on `session` (the talk's own session when on; else `session`; else a draft). */
async function ensureTalk(api: Api, session: string | null): Promise<TalkHandle> {
  const now = talk.currentTalk()
  if (now.phase === 'off') {
    await talk.open(api, session)
    const t = await waitTalkOn(talk.currentTalk, talk.subscribeTalk, TALK_START_MS)
    ownTalk = t.id
    return t
  }
  return waitTalkOn(talk.currentTalk, talk.subscribeTalk, TALK_START_MS)
}

const client = (): BriefingCaller => {
  const c = useConnection.getState().client
  if (!c) throw new Error('Not connected')
  return c
}

/** The Inbox's Brief me (and Resume): talk → `briefing_start` → `talk_set_responder`. */
export async function briefMe(
  api: Api,
  session: string | null = null,
  surface: Extract<BriefingSurface, 'desktop' | 'phone'> = 'desktop',
): Promise<BriefingStep> {
  const c = client()
  return runBriefMe({ talk: () => ensureTalk(api, session), call: (m, p) => c.call(m, p) }, surface)
}

/** End: the briefing pauses engine-side (resumable 30 min); the talk goes back to its session, or stops if ours. */
export async function endBriefing(api: Api, st: BriefingState): Promise<void> {
  const c = client()
  if (st.status !== 'done') ingestState(await briefingApi(c).stop(st.id))
  const t = talk.currentTalk()
  if (t.id && t.id === ownTalk) {
    ownTalk = null
    await talk.stop(api)
  } else if (t.id) {
    await c.call<null>('talk_set_responder', [t.id, null])
  }
}
