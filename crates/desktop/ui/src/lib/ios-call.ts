// Native iOS CallKit bridge (`crates/desktop/src/ios_call.rs` + `crates/tauri-plugin-call`).
// CallKit ONLY on iOS: zero CN detection, zero LiveCommunicationKit, zero web-audio fallback.

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type { Sink, TalkEvent } from '@/rpc/bindings/event.talk_2eevents.output'
import type { FinishReason } from '@/rpc/bindings/event.voice_2eevents.output'
import type { State } from '@/rpc/bindings/method.talk.output'
import type { CueMode } from '@/lib/talk-settings'

/** Tauri event emitted by `ios_call.rs` when foregrounded (best-effort UI mirror). */
export const IOS_CALL_EVENT = 'ios-call-event'

/** Native capture rate streamed by `CallAudioEngine.swift` (16 kHz mono i16). */
export const IOS_CALL_SAMPLE_RATE = 16_000

/** Optional opening context passed to `talk_start` when answering a `theuth.needs_you` push ("Call me"). */
export interface TalkOpenWith {
  kind: 'needs_you'
  attention: string
}

/** Parameters handed to Rust `call_start` so the native CallSession owns the Noise WebSocket. */
export interface CallLinkConfig {
  relayUrl: string
  engineId: string
  engineName: string
  sessionId: string
  sampleRate: number
  devicePrivateB64: string
  deviceMlkemSeedB64?: string
  deviceMldsaSeedB64?: string
  engineMlkemPubB64?: string
  engineMldsaPubB64?: string
  cueMode?: CueMode
  cueVolumeDb?: number
  openWith?: TalkOpenWith
}

/** Snapshot returned by `call_status` (for foreground `visibilitychange` re-sync). */
export interface CallSnapshot {
  active: boolean
  talkId: string | null
  sessionId: string | null
  engineName: string | null
  state: State
  muted: boolean
  reconnecting: boolean
  agentSubtitle: string
  userSubtitle: string
}

/** Discriminated native events delivered over `IOS_CALL_EVENT`. */
export type IosCallEvent =
  | { kind: 'connected'; talkId: string; sessionId: string; state: State }
  | { kind: 'reconnecting'; attempt: number }
  | { kind: 'reattached'; talkId: string; state: State }
  | { kind: 'talk_event'; event: TalkEvent }
  | { kind: 'speech_started'; id: string; session: string; sink: Sink }
  | { kind: 'speech_finished'; id: string; session: string; reason: FinishReason; sink: Sink }
  | { kind: 'playing'; speech: string | null; cut: boolean }
  | { kind: 'mute_changed'; muted: boolean }
  | { kind: 'hold_changed'; held: boolean }
  | { kind: 'audio_activated' }
  | { kind: 'audio_deactivated' }
  | { kind: 'ended'; reason: string }

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null
}

/** Validate a wire `State` string from native Rust without casts. */
export function parseTalkState(v: unknown): State {
  switch (v) {
    case 'idle':
    case 'listening':
    case 'thinking':
    case 'working':
    case 'speaking':
    case 'holding':
    case 'interrupted':
      return v
    default:
      return 'idle'
  }
}

function parseSink(v: unknown): Sink {
  return v === 'device' ? 'device' : 'client'
}

function parseFinishReason(v: unknown): FinishReason {
  if (!isRecord(v)) return { reason: 'done' }
  if (v.reason === 'done' || v.reason === 'stopped') return { reason: v.reason }
  if (v.reason === 'error' && typeof v.message === 'string') return { reason: 'error', message: v.message }
  return { reason: 'done' }
}

function parseEndReason(v: unknown): Extract<TalkEvent, { type: 'TalkFinished' }>['reason'] {
  if (!isRecord(v)) return { reason: 'stopped' }
  if (v.reason === 'stopped' || v.reason === 'disconnected' || v.reason === 'session_closed') {
    return { reason: v.reason }
  }
  if (v.reason === 'error' && typeof v.message === 'string') {
    return { reason: 'error', message: v.message }
  }
  return { reason: 'stopped' }
}

function parseAec(v: unknown): 'vpio' | 'none' {
  return v === 'vpio' ? 'vpio' : 'none'
}

function parseResumeReason(v: unknown): 'backchannel' | 'echo' | 'noise' {
  if (v === 'backchannel' || v === 'echo' || v === 'noise') return v
  return 'noise'
}

/** Runtime parser for raw `TalkEvent` JSON forwarded from `ios_call.rs` (zero casts). */
export function parseTalkEvent(raw: unknown): TalkEvent | null {
  if (!isRecord(raw) || typeof raw.type !== 'string' || typeof raw.id !== 'string') return null
  switch (raw.type) {
    case 'TalkStarted':
      if (typeof raw.session !== 'string' || typeof raw.since_ms !== 'number') return null
      return {
        type: 'TalkStarted',
        id: raw.id,
        session: raw.session,
        sink: parseSink(raw.sink),
        aec: parseAec(raw.aec),
        since_ms: raw.since_ms,
      }
    case 'TalkState':
      return { type: 'TalkState', id: raw.id, state: parseTalkState(raw.state) }
    case 'TalkLevel':
      if (
        Array.isArray(raw.rms) &&
        raw.rms.length === 8 &&
        raw.rms.every((n): n is number => typeof n === 'number')
      ) {
        return {
          type: 'TalkLevel',
          id: raw.id,
          rms: [
            raw.rms[0]!,
            raw.rms[1]!,
            raw.rms[2]!,
            raw.rms[3]!,
            raw.rms[4]!,
            raw.rms[5]!,
            raw.rms[6]!,
            raw.rms[7]!,
          ],
        }
      }
      return null
    case 'Heard':
      if (typeof raw.utterance !== 'number' || typeof raw.text !== 'string' || typeof raw.final !== 'boolean') {
        return null
      }
      return { type: 'Heard', id: raw.id, utterance: raw.utterance, text: raw.text, final: raw.final }
    case 'Saying':
      if (typeof raw.speech !== 'string' || typeof raw.text !== 'string') return null
      return { type: 'Saying', id: raw.id, speech: raw.speech, text: raw.text }
    case 'Submitted':
      if (typeof raw.text !== 'string' || typeof raw.interrupted !== 'boolean') return null
      return { type: 'Submitted', id: raw.id, text: raw.text, interrupted: raw.interrupted }
    case 'Holding':
      if (typeof raw.since_speech_ms !== 'number') return null
      return { type: 'Holding', id: raw.id, since_speech_ms: raw.since_speech_ms }
    case 'Resumed':
      return { type: 'Resumed', id: raw.id, reason: parseResumeReason(raw.reason) }
    case 'Interrupted':
      if (typeof raw.heard_sentences !== 'number' || typeof raw.dropped_sentences !== 'number') return null
      return {
        type: 'Interrupted',
        id: raw.id,
        heard_sentences: raw.heard_sentences,
        dropped_sentences: raw.dropped_sentences,
      }
    case 'Flush':
      return { type: 'Flush', id: raw.id }
    case 'Degraded':
      return { type: 'Degraded', id: raw.id, degradation: 'mic_no_aec' }
    case 'TalkFinished':
      return { type: 'TalkFinished', id: raw.id, reason: parseEndReason(raw.reason) }
    case 'Announced':
      if (typeof raw.text !== 'string') return null
      return { type: 'Announced', id: raw.id, text: raw.text }
    default:
      return null
  }
}

/** Parse a raw Tauri `ios-call-event` payload into a typed `IosCallEvent` (zero casts). */
export function parseIosCallEvent(raw: unknown): IosCallEvent | null {
  if (!isRecord(raw) || typeof raw.kind !== 'string') return null
  switch (raw.kind) {
    case 'connected':
      if (typeof raw.talkId !== 'string' || typeof raw.sessionId !== 'string') return null
      return { kind: 'connected', talkId: raw.talkId, sessionId: raw.sessionId, state: parseTalkState(raw.state) }
    case 'reconnecting':
      if (typeof raw.attempt !== 'number') return null
      return { kind: 'reconnecting', attempt: raw.attempt }
    case 'reattached':
      if (typeof raw.talkId !== 'string') return null
      return { kind: 'reattached', talkId: raw.talkId, state: parseTalkState(raw.state) }
    case 'talk_event': {
      const event = parseTalkEvent(raw.event)
      return event ? { kind: 'talk_event', event } : null
    }
    case 'speech_started':
      if (typeof raw.id !== 'string' || typeof raw.session !== 'string') return null
      return { kind: 'speech_started', id: raw.id, session: raw.session, sink: parseSink(raw.sink) }
    case 'speech_finished':
      if (typeof raw.id !== 'string' || typeof raw.session !== 'string') return null
      return {
        kind: 'speech_finished',
        id: raw.id,
        session: raw.session,
        reason: parseFinishReason(raw.reason),
        sink: parseSink(raw.sink),
      }
    case 'playing':
      if (raw.speech !== null && typeof raw.speech !== 'string') return null
      return { kind: 'playing', speech: raw.speech, cut: raw.cut === true }
    case 'mute_changed':
      return { kind: 'mute_changed', muted: raw.muted === true }
    case 'hold_changed':
      return { kind: 'hold_changed', held: raw.held === true }
    case 'audio_activated':
      return { kind: 'audio_activated' }
    case 'audio_deactivated':
      return { kind: 'audio_deactivated' }
    case 'ended':
      return { kind: 'ended', reason: typeof raw.reason === 'string' ? raw.reason : 'stopped' }
    default:
      return null
  }
}

function parseSnapshot(raw: unknown): CallSnapshot {
  if (!isRecord(raw)) {
    return {
      active: false,
      talkId: null,
      sessionId: null,
      engineName: null,
      state: 'idle',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    }
  }
  return {
    active: raw.active === true,
    talkId: typeof raw.talkId === 'string' ? raw.talkId : null,
    sessionId: typeof raw.sessionId === 'string' ? raw.sessionId : null,
    engineName: typeof raw.engineName === 'string' ? raw.engineName : null,
    state: parseTalkState(raw.state),
    muted: raw.muted === true,
    reconnecting: raw.reconnecting === true,
    agentSubtitle: typeof raw.agentSubtitle === 'string' ? raw.agentSubtitle : '',
    userSubtitle: typeof raw.userSubtitle === 'string' ? raw.userSubtitle : '',
  }
}

/** Start a native iOS CallKit Talk call against the active paired remote engine. */
export async function startNativeCall(config: CallLinkConfig): Promise<CallSnapshot> {
  const res = await invoke<unknown>('call_start', { config })
  return parseSnapshot(res)
}

/** End the active native iOS CallKit call (`CXEndCallAction` + `talk_stop`). */
export async function stopNativeCall(): Promise<void> {
  await invoke<void>('call_stop')
}

/** Sync mute state with CallKit (`CXSetMutedCallAction`). */
export async function muteNativeCall(muted: boolean): Promise<void> {
  await invoke<void>('call_mute', { muted })
}

/** Fetch live native call state for foreground `visibilitychange` re-sync. */
export async function getNativeCallStatus(): Promise<CallSnapshot> {
  const res = await invoke<unknown>('call_status')
  return parseSnapshot(res)
}

/** Subscribe to native `ios-call-event` broadcasts. Returns an unsubscribe function. */
export function onNativeCallEvent(cb: (event: IosCallEvent) => void): () => void {
  let active = true
  let unlisten: (() => void) | null = null
  void listen<unknown>(IOS_CALL_EVENT, (ev) => {
    if (!active) return
    const parsed = parseIosCallEvent(ev.payload)
    if (parsed) cb(parsed)
  }).then((fn) => {
    if (active) unlisten = fn
    else fn()
  })
  return () => {
    active = false
    unlisten?.()
    unlisten = null
  }
}
