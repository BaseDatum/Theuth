// 76 §5: the live spoken conversation as the desktop sees it. The engine (`crates/talk`) owns the loop; this
// module keeps the one talk's state and subtitles from `TalkEvent`s, starts/stops it over RPC, and — for a
// relay-linked client (§5.3) — streams the mic in and plays the Opus leg out through `speech.ts`.

import { useSyncExternalStore } from 'react'
import { notify as toast } from '@/lib/notify'
import { talkCues } from '@/lib/cue'
import {
  IOS_CALL_SAMPLE_RATE,
  type IosCallEvent,
  type TalkOpenWith,
  getNativeCallStatus,
  onNativeCallEvent,
  startNativeCall,
  stopNativeCall,
} from '@/lib/ios-call'
import { onAudioStop } from '@/lib/ios-live-activity'
import { closeTap, openTap, type Tap, wireTap } from '@/lib/mic-tap'
import { isIos } from '@/lib/platform'
import * as speech from '@/lib/speech'
import { useTalkSettings } from '@/lib/talk-settings'
import { LOCAL, useEngines } from '@/link/engines'
import { exportIdentitySecrets } from '@/link/keys'
import type { Api } from '@/rpc/bindings/client'
import type { Aec } from "@/rpc/bindings/method.talk.output"
import type { State } from "@/rpc/bindings/method.talk.output"
import type { TalkEvent } from "@/rpc/bindings/event.talk_2eevents.output"
import type { VoiceEvent } from "@/rpc/bindings/event.voice_2eevents.output"
import { useConnection } from '@/store/connection'
import { on, useSessions } from '@/store/sessions'
import { openDraftSession, useDrafts } from '@/lib/drafts'
import { sessionCap } from '@/lib/sessionCaps'

/** The orb's three looks (§0.12). */
export type OrbState = 'idle' | 'thinking' | 'speaking'

/**
 * `TalkState` → orb: `Working` (a tool call runs, 145 §0.8) keeps the thinking look; `Holding` keeps the speaking
 * look (paused, not stopped); `Interrupted` drops to idle.
 */
export const orbState = (s: State): OrbState =>
  s === 'thinking' || s === 'working' ? 'thinking' : s === 'speaking' || s === 'holding' ? 'speaking' : 'idle'

/**
 * TALK-UI-A A2: the muted line above the orb, mirroring the talk state. `Thinking…` = the turn started, no speech
 * yet; `Working…` = a tool call is running — from the state (`working`, 145 §0.8) or, while `thinking`/between
 * spoken sentences, from the session's `activity`; `Holding` (a paused barge-in) keeps `Speaking` — nothing new.
 */
export function phaseLine(s: State, tool: boolean, saying: boolean): string {
  switch (s) {
    case 'listening':
      return 'Listening'
    case 'thinking':
      return tool ? 'Working…' : 'Thinking…'
    case 'working':
      return 'Working…'
    case 'speaking':
      return tool && !saying ? 'Working…' : 'Speaking'
    case 'holding':
      return 'Speaking'
    default:
      return ''
  }
}

/**
 * TALK-UI-A A4: the muted hint under the orb — what a tap does now (`idle` also = no talk on this session). While
 * `working` a tap stops the work (145 §2.4).
 */
export function orbHint(s: State): string {
  return s === 'idle' ? 'Tap the orb to speak' : s === 'listening' || s === 'interrupted' ? 'Tap the orb to stop listening' : 'Tap the orb to stop'
}

/**
 * The two subtitle lines. `speech`: the utterance the agent line shows. `said`: every `Saying` of the talk by
 * utterance, for a client that plays the audio itself. `plays`: this client reported playback (`Playing`), so the
 * agent line follows what its speaker plays, not the engine's synthesis. `cut`: the sentence on the line was
 * stopped mid-way (a `Flush` or a non-`done` `SpeechFinished`), so the line waits for `Interrupted` or the next
 * `TalkState` instead of blanking. `frozen`: `Interrupted` — the line holds the sentence that was cut until the talk
 * leaves `listening` (the next turn) or ends.
 */
export type Subtitles = {
  agent: string
  speech: string | null
  user: string
  utts: string[]
  said: Record<string, string>
  plays: boolean
  cut: boolean
  frozen: boolean
}

export const NO_SUBTITLES: Subtitles = { agent: '', speech: null, user: '', utts: [], said: {}, plays: false, cut: false, frozen: false }

/** The string 53 shows and `Degraded { mic_no_aec }` means. */
export const NO_AEC = 'No echo cancellation; headphones recommended'

/**
 * `speech.ts` reports the utterance its speaker plays now; `null` = nothing (76 §5.3, client sink). `cut`: the
 * `null` is a `Flush`/stop, not the tail running out.
 */
export type Playing = { type: 'Playing'; speech: string | null; cut?: boolean }

export type SubEvent = TalkEvent | Extract<VoiceEvent, { type: 'SpeechFinished' }> | Playing

/**
 * Subtitle reducer (§4 of the brief; TALK-UI-A A1). Agent: the sentence being PLAYED, never streamed text that has
 * not been spoken. Engine speaker (device sink, ≤ 200 ms of ring ahead): `Saying` text until the matching
 * `SpeechFinished` or `Interrupted`. This client's speaker (client sink, synthesis seconds ahead): once a `Playing`
 * arrived, `Saying` only records the text and the line follows `Playing` (`null` clears); `SpeechFinished` —
 * synthesis done, not playback — is ignored. A cut (barge-in): the line freezes on the sentence that was cut and
 * clears with the state — when the talk leaves `listening` for the next turn, or ends.
 * User: `Heard` partials per utterance, append-only (a shorter partial never replaces a longer one, so the line
 * never flickers), the final replaces, `Submitted` clears the turn.
 */
export function applySubtitles(s: Subtitles, e: SubEvent): Subtitles {
  switch (e.type) {
    case 'Saying': {
      const said = { ...s.said, [e.speech]: e.text }
      if (s.frozen) return { ...s, said }
      if (!s.plays) return { ...s, said, agent: e.text, speech: e.speech, cut: false }
      // The text for the sentence already playing (its first packet beat the `Saying`).
      return s.speech === e.speech ? { ...s, said, agent: e.text } : { ...s, said }
    }
    case 'Announced':
      // 145 §0.6: harness speech (an approval announce) on the agent line; its `Saying` follows with the speech id.
      return s.frozen ? s : { ...s, agent: e.text, cut: false }
    case 'Playing':
      if (s.frozen) return { ...s, plays: true }
      if (e.speech === null) return e.cut ? { ...s, plays: true, speech: null, cut: true } : { ...s, plays: true, agent: '', speech: null, cut: false }
      return { ...s, plays: true, agent: s.said[e.speech] ?? '', speech: e.speech, cut: false }
    case 'SpeechFinished':
      if (s.frozen || s.plays || s.speech !== e.id) return s
      return e.reason.reason === 'done' ? { ...s, agent: '', speech: null } : { ...s, speech: null, cut: true }
    case 'Interrupted':
      return { ...s, speech: null, said: {}, cut: false, frozen: true }
    case 'TalkState':
      // The frozen line goes when the next turn starts; a cut that no `Interrupted` claimed (an Esc elsewhere) goes now.
      if (s.frozen) return e.state === 'listening' || e.state === 'holding' || e.state === 'interrupted' ? s : { ...s, agent: '', speech: null, frozen: false }
      return s.cut ? { ...s, agent: '', speech: null, cut: false } : s
    case 'Heard': {
      const utts = s.utts.slice()
      while (utts.length <= e.utterance) utts.push('')
      const cur = utts[e.utterance] ?? ''
      if (e.final || e.text.length >= cur.length || !cur.startsWith(e.text)) utts[e.utterance] = e.text
      return { ...s, utts, user: utts.filter(Boolean).join(' ') }
    }
    case 'Submitted':
      return { ...s, user: '', utts: [] }
    default:
      return s
  }
}

/** The one talk per daemon as this client knows it; `mine` = this client started it and owns its audio leg. */
export type Talk = {
  phase: 'off' | 'starting' | 'on' | 'stopping'
  id: string | null
  session: string | null
  state: State
  aec: Aec | null
  /** The quiet caption under the subtitles (`Degraded`), else `null`. */
  degraded: string | null
  subs: Subtitles
  mine: boolean
}

export const OFF: Talk = { phase: 'off', id: null, session: null, state: 'idle', aec: null, degraded: null, subs: NO_SUBTITLES, mine: false }

let talk: Talk = OFF
const subs = new Set<() => void>()
/** The relay client's mic graph while a `client`-sink talk of ours runs. */
let tap: Tap | null = null
/** 82 §D: raw `TalkLevel` packets of the talk, for the waveform when there is no `tap` (local engine). */
const levelSubs = new Set<(levels: number[]) => void>()

/** The mic graph of the running talk, if this browser captures it (relay client); else `null`. */
export const currentTap = (): Tap | null => tap

/** The talk now, outside React (`useTalk` inside). */
export const currentTalk = (): Talk => talk

/** Each level packet (eight 20 ms RMS values, oldest first) of the talk. Returns the unsubscribe. */
export function onLevels(cb: (levels: number[]) => void): () => void {
  levelSubs.add(cb)
  return () => {
    levelSubs.delete(cb)
  }
}
/** True while an iOS native CallKit call owns the live audio and Noise link. */
let nativeCall = false
/** Monotonic token incremented on every start/stop so a cancelled `start()` aborts cleanly across awaits. */
let startEpoch = 0
/** Deferred `speech.release('talk')` timer so a terminal `ended`/`error` cue finishes playing before suspend. */
let releaseTimer: ReturnType<typeof setTimeout> | null = null

function clearReleaseTimer(): void {
  if (releaseTimer !== null) {
    clearTimeout(releaseTimer)
    releaseTimer = null
  }
}

function cueTarget() {
  const ctx = speech.unlock('talk')
  return { ctx, dest: speech.outputNode() ?? undefined }
}

function readCueSettings() {
  const { cueMode, cueVolumeDb } = useTalkSettings.getState()
  return { cueMode, cueVolumeDb }
}

function setNativeCall(active: boolean): void {
  if (nativeCall === active) return
  nativeCall = active
  speech.setNativeCallActive(active)
}

function set(next: Talk): void {
  if (next === talk) return
  talk = next
  for (const cb of subs) cb()
}

const snapshot = () => talk
const subscribe = (cb: () => void) => {
  subs.add(cb)
  return () => {
    subs.delete(cb)
  }
}

/** The store, re-rendering on change. */
export function useTalk(): Talk {
  return useSyncExternalStore(subscribe, snapshot, snapshot)
}

/** The store's change feed outside React (`briefing-talk.ts` waits on a fresh talk's id). Returns the unsubscribe. */
export const subscribeTalk = subscribe

function endAudio(delayReleaseMs = 0): void {
  clearReleaseTimer()
  if (tap) {
    closeTap(tap)
    tap = null
  }
  speech.setTalk(null)
  if (delayReleaseMs > 0) {
    releaseTimer = setTimeout(() => {
      releaseTimer = null
      void speech.release('talk')
    }, delayReleaseMs)
  } else {
    void speech.release('talk')
  }
}

/** Reducer over the events; exported for the simulator, which feeds the same path the bus does. */
export function handle(e: SubEvent): void {
  if (e.type === 'SpeechFinished' || e.type === 'Playing') {
    if (e.type === 'Playing' && talk.mine && !nativeCall) {
      talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
    }
    set({ ...talk, subs: applySubtitles(talk.subs, e) })
    return
  }
  // Not ours: another client started one, or `TalkFinished` for a talk we never saw.
  if (talk.id !== null && e.id !== talk.id && e.type !== 'TalkStarted') return
  const fireCues = talk.mine && !nativeCall
  switch (e.type) {
    case 'TalkStarted':
      if (fireCues) talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
      set({ ...talk, phase: 'on', id: e.id, session: e.session, aec: e.aec, state: 'listening', subs: NO_SUBTITLES })
      return
    case 'TalkState':
      if (fireCues) talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
      set({ ...talk, state: e.state, subs: applySubtitles(talk.subs, e) })
      return
    case 'TalkLevel':
      for (const cb of levelSubs) cb(e.rms)
      return
    case 'Degraded':
      set({ ...talk, degraded: NO_AEC })
      return
    case 'Flush':
      if (fireCues) {
        talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
        speech.stop()
      }
      return
    case 'Submitted':
      if (fireCues) talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
      set({ ...talk, subs: applySubtitles(talk.subs, e) })
      return
    case 'TalkFinished': {
      const wasNative = nativeCall
      const playedTerminal = fireCues ? talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings) : false
      talkCues.reset()
      setNativeCall(false)
      if (!wasNative) endAudio(playedTerminal ? 260 : 0)
      set(OFF)
      if (e.reason.reason === 'error') toast.error(e.reason.message)
      return
    }
    default:
      if (fireCues) talkCues.handle(e, readCueSettings(), cueTarget, readCueSettings)
      set({ ...talk, subs: applySubtitles(talk.subs, e) })
  }
}

/** Mirror one native iOS CallKit event into the Talk store (exported for unit tests). */
export function handleNativeCallEvent(ev: IosCallEvent): void {
  switch (ev.kind) {
    case 'connected':
      setNativeCall(true)
      set({
        ...talk,
        phase: 'on',
        id: ev.talkId,
        session: ev.sessionId,
        state: ev.state,
        mine: true,
        subs: talk.id === ev.talkId ? talk.subs : NO_SUBTITLES,
      })
      return
    case 'reattached':
      setNativeCall(true)
      set({ ...talk, phase: 'on', id: ev.talkId, state: ev.state, mine: true })
      return
    case 'talk_event':
      handle(ev.event)
      return
    case 'speech_finished':
      handle({
        type: 'SpeechFinished',
        id: ev.id,
        session: ev.session,
        reason: ev.reason,
        sink: ev.sink,
      })
      return
    case 'playing':
      handle({ type: 'Playing', speech: ev.speech, cut: ev.cut })
      return
    case 'audio_activated':
    case 'audio_deactivated':
    case 'mute_changed':
    case 'hold_changed':
    case 'reconnecting':
    case 'speech_started':
      // Lifecycle / audio-session notifications MUST NEVER end the call; only `ended` / `TalkFinished` does.
      return
    case 'ended':
      startEpoch++
      setNativeCall(false)
      set(OFF)
      if (ev.reason !== 'stopped' && ev.reason !== 'user_ended') {
        toast.error(ev.reason)
      }
      return
  }
}

/** Re-sync the Talk store from native iOS CallKit state (e.g. after unlocking or returning to the app). */
export async function syncNativeCallStatus(): Promise<void> {
  const snap = await getNativeCallStatus()
  if (!snap.active) {
    // A call start is still in flight (e.g. exporting secrets or awaiting `call_start` when a CallKit
    // overlay / permission dialog triggers `visibilitychange`): do NOT clobber the starting call to OFF.
    if (talk.phase === 'starting') return
    if (nativeCall || talk.mine) {
      setNativeCall(false)
      set(OFF)
    }
    return
  }
  setNativeCall(true)
  const sameTalk = snap.talkId !== null && talk.id === snap.talkId
  const baseSubs = sameTalk ? talk.subs : NO_SUBTITLES
  const connecting = snap.talkId === null && snap.state === 'idle'
  set({
    ...talk,
    phase: connecting ? 'starting' : 'on',
    id: snap.talkId,
    session: snap.sessionId ?? talk.session,
    state: snap.state,
    mine: true,
    subs: {
      ...baseSubs,
      agent: snap.agentSubtitle || baseSubs.agent,
      user: snap.userSubtitle,
    },
  })
}

/** Wire `TalkEvent`s (and `SpeechFinished` for the agent line) to the store; once per app boot. Returns the unsubscribe. */
export function installTalkListeners(): () => void {
  const busHandle = (e: SubEvent) => {
    // While an iOS CallKit call owns the live session, native `ios-call-event` is the single event source.
    if (nativeCall) return
    handle(e)
  }
  const offs = [
    on("talk.events@1", 'TalkStarted', busHandle),
    on("talk.events@1", 'TalkState', busHandle),
    on("talk.events@1", 'Heard', busHandle),
    on("talk.events@1", 'TalkLevel', busHandle),
    on("talk.events@1", 'Saying', busHandle),
    on("talk.events@1", 'Submitted', busHandle),
    on("talk.events@1", 'Interrupted', busHandle),
    on("talk.events@1", 'Flush', busHandle),
    on("talk.events@1", 'Degraded', busHandle),
    on("talk.events@1", 'TalkFinished', busHandle),
    on("voice.events@1", 'SpeechFinished', busHandle),
  ]
  if (isIos()) {
    offs.push(onNativeCallEvent(handleNativeCallEvent))
    // The audio Live Activity's Stop button ends the talk (a native call is also ended natively).
    offs.push(
      onAudioStop(() => {
        const api = useConnection.getState().api
        if (api && talk.phase !== 'off') void stop(api)
      }),
    )
    if (typeof document !== 'undefined') {
      const onVisibility = () => {
        if (document.visibilityState === 'visible') {
          void syncNativeCallStatus().catch(() => undefined)
        }
      }
      document.addEventListener('visibilitychange', onVisibility)
      offs.push(() => document.removeEventListener('visibilitychange', onVisibility))
    }
    void syncNativeCallStatus().catch(() => undefined)
  }
  return () => {
    for (const off of offs) off()
  }
}

/** `talk_status` → attach to a talk another window (or this one, before a reload) is running; ours no longer. */
export async function refreshStatus(api: Api): Promise<void> {
  if (isIos()) {
    await syncNativeCallStatus().catch(() => undefined)
    if (nativeCall) return
  }
  const st = await api.talk_status()
  if (!st.active) {
    if (!talk.mine) set(OFF)
    return
  }
  if (talk.id === st.active.id) {
    set({ ...talk, phase: 'on', state: st.active.state, aec: st.active.aec })
    return
  }
  set({ ...OFF, phase: 'on', id: st.active.id, session: st.active.session, state: st.active.state, aec: st.active.aec })
}

/**
 * Start a talk on `session` (§5.1). On iOS, ALWAYS runs as a native CallKit system call against the
 * paired remote engine (zero WKWebView/web-audio dependency). On desktop/web, a local peer hands the
 * daemon the devices (`sink: device`) and a relay client taps its mic and plays Opus through `speech.ts`.
 */
export type { TalkOpenWith }

export async function start(api: Api, session: string, options?: { openWith?: TalkOpenWith }): Promise<void> {
  if (talk.phase !== 'off') return
  const epoch = ++startEpoch
  set({ ...OFF, phase: 'starting', session, mine: true })
  if (isIos()) {
    try {
      const { active, engines } = useEngines.getState()
      const engine = active !== LOCAL ? engines.find((e) => e.id === active) : undefined
      if (!engine) {
        throw new Error('Select a paired remote engine to use Talk on iPhone.')
      }
      const secrets = await exportIdentitySecrets(engine.kind === 'mesh' ? engine.id : undefined)
      // If the user explicitly cancelled while reading IndexedDB secrets, abort before dialing CallKit.
      if (epoch !== startEpoch || snapshot().phase !== 'starting') return
      const relayUrl = `${engine.secure ? 'wss' : 'ws'}://${engine.relayHost}`
      const { cueMode, cueVolumeDb } = useTalkSettings.getState()
      setNativeCall(true)
      const snap = await startNativeCall({
        relayUrl,
        engineId: engine.id,
        engineName: engine.meshName ?? engine.name,
        sessionId: session,
        sampleRate: IOS_CALL_SAMPLE_RATE,
        devicePrivateB64: secrets.devicePrivateB64,
        deviceMlkemSeedB64: secrets.deviceMlkemSeedB64,
        deviceMldsaSeedB64: secrets.deviceMldsaSeedB64,
        ...(engine.mlkemPub !== undefined ? { engineMlkemPubB64: engine.mlkemPub } : {}),
        ...(engine.mldsaPub !== undefined ? { engineMldsaPubB64: engine.mldsaPub } : {}),
        cueMode,
        cueVolumeDb,
        ...(options?.openWith !== undefined ? { openWith: options.openWith } : {}),
      })
      if (epoch !== startEpoch) return
      // `call_start` returns immediately with `{ talkId: null, state: 'idle' }` while the Noise WS connects.
      // Keep `phase: 'starting'` until `connected` (or a non-idle snapshot) arrives so the Talk orb never
      // shows "Tap the orb to speak" while its click handler stops the call.
      if (snapshot().phase === 'starting') {
        const connected = snap.talkId !== null || snap.state !== 'idle'
        set({
          ...snapshot(),
          phase: connected ? 'on' : 'starting',
          id: snap.talkId,
          session: snap.sessionId ?? session,
          state: snap.state,
          mine: true,
        })
      }
    } catch (e) {
      if (epoch !== startEpoch) return
      setNativeCall(false)
      set(OFF)
      toast.error(e instanceof Error ? e.message : String(e))
    }
    return
  }
  const remote = useEngines.getState().active !== LOCAL
  // Inside the gesture: unlock the context and preload Set C cue WAV buffers.
  clearReleaseTimer()
  talkCues.reset()
  const audioCtx = speech.unlock('talk')
  talkCues.preload(audioCtx)
  let id: string | null = null
  try {
    const t = remote ? await openTap('talk') : null
    tap = t
    if (t) speech.setTalk(session, (playing, cut) => handle({ type: 'Playing', speech: playing, cut: cut === true }))
    const tid = options?.openWith
      ? await (api.talk_start as unknown as (...args: unknown[]) => Promise<string>)(
          session,
          t ? 'client' : 'device',
          t ? t.ctx.sampleRate : null,
          options.openWith,
        )
      : await api.talk_start(session, t ? 'client' : 'device', t ? t.ctx.sampleRate : null)
    id = tid
    // `talk` was narrowed above and TS keeps that across awaits; read it fresh. `TalkStarted` may have beaten the reply.
    if (snapshot().phase === 'starting') set({ ...snapshot(), phase: 'on', id: tid })
    if (t) await wireTap(t, (b64) => {
      const at = speech.playedPosition()
      void api.talk_audio(tid, b64, at?.seq ?? null, at?.speech).catch(() => undefined)
    }, () => tap === t)
  } catch (e) {
    endAudio()
    if (id !== null) void api.talk_stop(id).catch(() => undefined)
    set(OFF)
    toast.error(e instanceof Error ? e.message : String(e))
    void refreshStatus(api).catch(() => undefined)
  }
}

/**
 * The sidebar's Talk and the composer's Talk button: `session ?? openDraftSession()` (148 R1: a draft pick rides
 * along), then start (inside the user's gesture — a relay client's mic needs it). Returns the session to navigate
 * to; a talk already running on another session is left alone (the daemon holds one) and that session comes back
 * instead.
 */
export async function open(api: Api, session: string | null): Promise<string> {
  if (talk.phase !== 'off' && talk.session) return talk.session
  const agent = session ? useSessions.getState().sessions[session]?.agent : useDrafts.getState().settings.create?.harness
  const cap = sessionCap(agent, 'talk')
  if (!cap.allowed) throw new Error(cap.reason!)
  const target = session ?? (await openDraftSession(api)).id
  void start(api, target)
  return target
}

/** Stop the running talk (the orb's click, Ctrl/Cmd+T); `TalkFinished` completes the transition. */
export async function stop(api: Api): Promise<void> {
  if (isIos() && (nativeCall || talk.mine)) {
    if (talk.phase === 'off' || talk.phase === 'stopping') return
    startEpoch++
    set({ ...talk, phase: 'stopping' })
    try {
      await stopNativeCall()
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setNativeCall(false)
      set(OFF)
    }
    return
  }
  if (talk.id === null || talk.phase === 'stopping') return
  set({ ...talk, phase: 'stopping' })
  tap?.batcher?.flush()
  await api.talk_stop(talk.id).catch((e: unknown) => {
    endAudio()
    set(OFF)
    toast.error(e instanceof Error ? e.message : String(e))
  })
}
