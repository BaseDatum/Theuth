import { useQuerySupport } from '@/rpc/capabilities'
// 43 §7: read a reply aloud. The engine synthesizes and streams one Opus packet per
// `SpeechAudio` event; this module decodes (libopus as wasm) and schedules each packet
// back-to-back on one `AudioContext`, gapless as long as packets arrive before `next`.
// 117: the session is held `TAIL_MS` past the last `onended` (what is rendered is not yet
// out of the speaker), and a context iOS left non-running is cut before `unlock` resumes it.

import { useQuery } from '@tanstack/react-query'
import { OpusDecoder, type OpusDecoderSampleRate } from 'opus-decoder'
import { useSyncExternalStore } from 'react'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { UnsupportedCapability } from '@/rpc/discovery'
import type { FinishReason } from "@/rpc/bindings/event.voice_2eevents.output"
import type { ModelState } from "@/rpc/bindings/method.talk.output"
import { useConnection } from '@/store/connection'
import { on, useSessions } from '@/store/sessions'
import { createFrameRelay } from '@/lib/audio/frame-source'
import {
  type ActivityMode,
  buildReport,
  installLiveActivityListener,
  onAudioStop,
  send as sendActivity,
} from '@/lib/ios-live-activity'
import { isPrivate } from '@/lib/private'
import type { VisualFrame } from '@/lib/audio/types'
import { type VisualSource, analyserNodeSource } from '@/lib/visual-source'
import { decode } from './base64'

/** PCM rate `ptts` produces and the packets decode to (43 §0.5). */
const SAMPLE_RATE = 24_000

/**
 * The module's one context, at the hardware rate, made and resumed inside a user gesture and never closed:
 * iOS WKWebView will not start one made outside a gesture, and one built at a forced `sampleRate` ran
 * silent there while reporting `running`. Packets go in as 24 kHz buffers and the graph resamples.
 */
let ctx: AudioContext | null = null
/**
 * 83 §1: the one output node. Every scheduled source connects here, not to `destination`, so a view can put an
 * analyser on the agent's voice (the talk band). Gain stays 1: a tap point, not a volume control.
 */
let out: GainNode | null = null
const outSubs = new Set<(node: AudioNode) => void>()

/** The output node, `null` until the context exists (first `unlock`). */
export const outputNode = (): AudioNode | null => out

/** `cb(outputNode)` now if it exists, else once it does. Returns the unsubscribe. */
export function onOutputReady(cb: (node: AudioNode) => void): () => void {
  if (out) cb(out)
  else outSubs.add(cb)
  return () => {
    outSubs.delete(cb)
  }
}

/**
 * 83 §1: the agent's voice — an analyser on the output node, every TTS packet this client plays. The node exists
 * from the first `unlock`; the relay covers a view opened before it (then a silent tap is a flat line, as a
 * `device`-sink talk, whose audio never reaches this client, is).
 */
export function speakerSource(): VisualSource {
  const relay = createFrameRelay<VisualFrame>()
  let tap: VisualSource | null = null
  const off = onOutputReady((node) => {
    tap = analyserNodeSource(node.context, node)
    relay.setSource(tap.source)
  })
  return {
    source: relay,
    dispose: () => {
      off()
      tap?.dispose()
    },
  }
}
/** `prime`'s decoder: warms the wasm before the utterance's id and rate are known; `begin` replaces it. */
let warm: OpusDecoder<OpusDecoderSampleRate> | null = null
/** `ctx` time the next packet starts at; carries over between utterances, so queued sentences join with no gap and no overlap. */
let next = 0

/**
 * One utterance of the playback queue. Every packet is routed to its entry by the packet's own `SpeechId`, never
 * to "the current decoder": a talk's `SpeechStarted` for sentence N+1 lands in the same dispatch batch as the last
 * packets of sentence N, and must not discard them.
 */
type Entry = {
  speech: string
  /** Rate of the utterance's packets. */
  rate: number
  /** Freed once the utterance is `finished` and every pushed packet has been decoded (`pending` is 0). */
  dec: OpusDecoder<OpusDecoderSampleRate> | null
  /** Packets pushed whose decode + schedule has not run yet (behind the decoder's `ready`, or behind an earlier entry's). */
  pending: number
  /** Packets decoder-ready but held until every earlier entry has scheduled its own: the order of the queue is the order of the audio. */
  waiting: (() => void)[]
  /** `SpeechFinished` seen (any reason): no packets are coming. */
  finished: boolean
  /**
   * Sources scheduled and not yet ended. `cut` stops them: a source that is merely disconnected, or left
   * scheduled through `suspend`, plays on (iOS: from where it stopped) the next time the context resumes —
   * which is why `unlock` cuts whatever a non-running context still holds (117 D2).
   */
  sources: Set<AudioBufferSourceNode>
  /** Highest `seq` of this utterance whose packet has finished playing; `-1` before the first. */
  played: number
  /** `cut` dropped the entry: its late decodes are ignored. */
  dead: boolean
}
/**
 * Utterances in play order (the playback queue), oldest first. An entry leaves once it is finished and its last source ended (memory
 * stays bounded by the sentences in flight); `cut` empties it.
 */
const playing: Entry[] = []
/** The (speech, seq) the last retired entry ended on: the position once nothing is left to play. */
let lastPlayed: { speech: string; seq: number } | null = null
/**
 * 117 D1: what `onended` does not account for — WebKit's render-ahead ring buffer and the device output latency
 * (`armTail` adds `outputLatency` on top). Suspending on the spot froze the last words in the output path, to come
 * out at the next `resume` (the next mic press).
 */
export const TAIL_MS = 400
let tailTimer = 0
/** 117 D2 R1: our `ctx.resume()` still pending; `state` lags it by the session's activation time (iOS: up to hundreds of ms). */
let resuming: Promise<void> | null = null

/** Who holds the audio session: read-aloud, a dictation's mic tap (54 §4.5), a voice-note recording (45 §7.2), a talk's mic tap (76 §5.3). */
export type Use = 'speak' | 'dictate' | 'record' | 'talk'
const uses = new Set<Use>()
/** The chat a holder named as its owner (`talk`, `speak`); the others belong to the chat on screen. */
const owners = new Map<ActivityMode, string>()

/**
 * iOS: the audio Live Activity (theuth's icon in the Dynamic Island) follows the holders. Every change of
 * `uses`, the native call or an owner lands here; `ios-live-activity.ts` drops repeats and is a no-op elsewhere.
 */
function activity(): void {
  sendActivity(
    buildReport({
      uses,
      nativeCall: nativeCallActive,
      owners,
      pathname: globalThis.location?.pathname ?? '',
      title: (s) => useSessions.getState().sessions[s]?.title,
      isPrivate,
    }),
  )
}

/**
 * True while a native iOS CallKit call owns the process-wide `AVAudioSession` and `CallAudioEngine`.
 * While active, WKWebView MUST NOT mutate `navigator.audioSession.type`, start Web Audio playback,
 * or enqueue voice-mode read-aloud blocks (which would fight CallKit for audio focus or play silently).
 */
let nativeCallActive = false

/** Inform `speech.ts` whether a native iOS CallKit call currently owns the audio session. */
export function setNativeCallActive(active: boolean): void {
  nativeCallActive = active
  activity()
  if (active && playing.length > 0) {
    cut()
    clearTail()
    uses.delete('speak')
  }
}

/**
 * iOS WKWebView files bare Web Audio under `AmbientSound`, which the ringer switch mutes (WebKit#251532);
 * `playback` plays like media, `play-and-record` keeps the mic open. The type is a hard override, so it
 * follows the holders: a mic use wins while speaking, and none → `auto` (WebKit's default), which lets iOS
 * deactivate the session and drop the Now Playing island. No-op where the API is absent or while CallKit
 * owns the native iOS audio session.
 */
function session(): void {
  activity()
  if (nativeCallActive) return
  const nav = navigator as Navigator & { audioSession?: { type: string } }
  if (!nav.audioSession) return
  nav.audioSession.type =
    uses.has('dictate') || uses.has('record') || uses.has('talk') ? 'play-and-record' : uses.has('speak') ? 'playback' : 'auto'
}

/**
 * Hold the session for `use`: set the type, create (once) and resume the context. Mic uses call it inside
 * the tap, before `getUserMedia`; the context comes back so dictation's tap shares the one device-rate
 * context instead of opening a second one (WKWebView). Pair with `release(use)`.
 */
export function unlock(use: Use): AudioContext {
  // Nothing held: whatever is still scheduled belongs to a finished utterance and must not resume with us.
  // 117 D2: the same for a context iOS suspended or interrupted under us (route change, lock screen): what is
  // frozen in it plays on `resume()`, ahead of what `use` is starting — a recording, a dictation, a talk, a new
  // utterance. A mic use gives the frozen reply up; for `speak`, `start`/`begin` take over from the cut.
  // `suspended` while our own resume is in flight is not frozen (mic-tap unlocks twice around `getUserMedia`);
  // `interrupted` is, even then: WebKit's resume stays pending until the interruption ends.
  const frozen = ctx !== null && ctx.state !== 'running' && !(resuming !== null && ctx.state === 'suspended')
  if (uses.size === 0 || frozen) {
    if (frozen && use !== 'speak' && playing.length > 0) abandon()
    cut()
  }
  if (use === 'speak') clearTail()
  uses.add(use)
  session()
  if (!ctx) {
    ctx = new AudioContext()
    out = ctx.createGain()
    out.gain.value = 1
    out.connect(ctx.destination)
    for (const cb of outSubs) cb(out)
    outSubs.clear()
  }
  const p = ctx.resume()
  resuming = p
  const settled = () => {
    if (resuming === p) resuming = null
  }
  void p.then(settled, settled)
  return ctx
}

/**
 * Let go of `use`. With no holder left, suspend the context and reset the type: a running context (or a
 * `play-and-record` type) left behind keeps iOS's Now Playing ("localhost") up. Suspended, not closed —
 * `unlock` resumes it without a gesture. Idempotent; a use never held releases nothing but the idle state.
 */
export async function release(use: Use): Promise<void> {
  if (use === 'speak') clearTail()
  uses.delete(use)
  owners.delete(use)
  if (uses.size === 0) {
    cut()
    await ctx?.suspend()
    resuming = null
  }
  session()
}

/** Stop every scheduled source, free every decoder and forget the queue; no `drain` fires for them. */
function cut(): void {
  for (const e of playing) {
    e.dead = true
    for (const src of e.sources) {
      src.onended = null
      src.stop()
      src.disconnect()
    }
    e.sources.clear()
    e.dec?.free()
    e.dec = null
  }
  playing.length = 0
  lastPlayed = null
  next = 0
  if (heardNow !== null) {
    heardNow = null
    onHeard?.(null, true)
  }
}

/**
 * The utterance the speaker plays NOW is the oldest with a source not ended. A talk's sentences arrive seconds
 * ahead of playback (synthesis outruns speech), so the agent subtitle follows this, not the engine's `Saying`
 * (TALK-UI-A A1); `onHeard` is the talk store's callback.
 */
let heardNow: string | null = null
/** `cut`: the `null` is a stop (`Flush`, a new read-aloud), not the tail running out. */
let onHeard: ((speech: string | null, cut?: boolean) => void) | null = null

/** Report a change of the utterance heard. An empty schedule with packets still to come (underrun) is not the end. */
function heard(): void {
  const head = playing.find((e) => e.sources.size > 0)?.speech ?? null
  if (head === null && heardNow !== null && mine.has(heardNow)) return
  if (head === heardNow) return
  heardNow = head
  onHeard?.(head)
}

/** Unlock Web Audio on the click that starts speak (43 §2.3) and warm the decoder during the RPC round-trip. */
export function prime(sampleRate = SAMPLE_RATE): void {
  unlock('speak')
  if (!warm) warm = new OpusDecoder({ channels: 1, sampleRate: sampleRate as OpusDecoderSampleRate })
}

/** Begin utterance `speech`: cut previous audio, keep the unlocked context, open a decoder. */
export function start(speech: string, sampleRate: number): void {
  unlock('speak')
  cut()
  begin(speech, sampleRate)
}

/**
 * Begin utterance `speech` behind whatever is still scheduled (76 §0.4: a talk's sentences are queued, each its
 * own id, published back-to-back): no cut, `next` carries over, so the join is gapless.
 */
function startQueued(speech: string, sampleRate: number): void {
  unlock('speak')
  begin(speech, sampleRate)
}

function begin(speech: string, sampleRate: number): void {
  warm?.free()
  warm = null
  playing.push({
    speech,
    rate: sampleRate,
    dec: new OpusDecoder({ channels: 1, sampleRate: sampleRate as OpusDecoderSampleRate }),
    pending: 0,
    waiting: [],
    finished: false,
    sources: new Set(),
    played: -1,
    dead: false,
  })
}

/**
 * `talk_audio`'s `played_seq` + `played_speech` (76 §4.6): where this client's speaker is — the (utterance, seq)
 * of the newest packet that finished playing, in the oldest utterance that still has audio to play (or the last
 * one when all ended). `null` before anything played.
 */
export function playedPosition(): { speech: string; seq: number } | null {
  let pos = lastPlayed
  for (const e of playing) {
    if (e.played >= 0) pos = { speech: e.speech, seq: e.played }
    if (e.sources.size > 0 || e.pending > 0) return pos
  }
  return pos
}

/** Decode one base64 Opus packet (`seq` within `speech`) and schedule it after the previous one; ignored for an utterance not in the queue. */
export function push(speech: string, b64: string, seq = -1): void {
  const e = playing.find((x) => x.speech === speech)
  const d = e?.dec
  if (!e || !d) return
  e.pending++
  // `ready` is the wasm instantiation (ms; cached after the first utterance). `.then` on a settled
  // promise keeps packet order, and lets the first packets of an utterance queue behind it.
  void d.ready.then(() => {
    if (e.dead) return
    e.waiting.push(() => play(e, d, b64, seq))
    pump()
  })
}

/** Run the decoded-and-ready packets, oldest utterance first; a later utterance waits while an earlier one still has packets in decode. */
function pump(): void {
  for (const e of [...playing]) {
    for (let job = e.waiting.shift(); job; job = e.waiting.shift()) {
      e.pending--
      try {
        job()
      } catch (err) {
        console.warn('speech packet', err)
      }
    }
    if (e.pending > 0) break
  }
  for (const e of [...playing]) retire(e)
}

function play(e: Entry, d: OpusDecoder<OpusDecoderSampleRate>, b64: string, seq: number): void {
  if (!ctx || !out) return
  const { channelData } = d.decodeFrame(decode(b64))
  const pcm = channelData[0]
  if (!pcm?.length) return
  const buf = ctx.createBuffer(1, pcm.length, e.rate)
  // The decoder copies out of wasm memory into a plain `Float32Array`; the lib types leave the buffer kind open.
  buf.copyToChannel(pcm as Float32Array<ArrayBuffer>, 0)
  const src = ctx.createBufferSource()
  src.buffer = buf
  src.connect(out)
  const at = Math.max(ctx.currentTime + 0.02, next)
  src.start(at)
  next = at + buf.duration
  e.sources.add(src)
  heard()
  src.onended = () => {
    e.sources.delete(src)
    if (seq > e.played) e.played = seq
    heard()
    retire(e)
  }
}

/**
 * A finished utterance whose every packet is decoded frees its decoder; once its last source also ended it leaves
 * the queue and ends (117 D1). Not a timer off `currentTime`, which iOS lets drift from what has actually played.
 */
function retire(e: Entry): void {
  if (!e.finished || e.pending > 0) return
  e.dec?.free()
  e.dec = null
  if (e.sources.size > 0) return
  const i = playing.indexOf(e)
  if (i < 0) return
  playing.splice(i, 1)
  if (e.played >= 0) lastPlayed = { speech: e.speech, seq: e.played }
  end(e.speech)
}

/**
 * 117 D1: the natural end of `speech`. The badge drops now (so a queued block proceeds at once); the `speak` hold
 * goes after the tail grace once nothing else is queued. No `cut`: its sources have ended and `heard` has reported
 * it; `next` carries over.
 */
function end(speech: string): void {
  if (speaking?.id === speech) setSpeaking(null)
  // An empty queue: the last utterance is over, or `speech` finished (error) before its `SpeechStarted` and only
  // `prime`'s hold is let go.
  if (playing.length === 0) armTail()
}

/** Release `speak` once what is rendered has left the speaker; `unlock('speak')` within the grace keeps the hold. */
function armTail(): void {
  clearTail()
  // `outputLatency` is absent on older WebKits.
  const latency = (ctx as { outputLatency?: number } | null)?.outputLatency ?? 0
  tailTimer = window.setTimeout(() => {
    tailTimer = 0
    void release('speak')
  }, TAIL_MS + latency * 1000)
}

function clearTail(): void {
  window.clearTimeout(tailTimer)
  tailTimer = 0
}

/** 117 D2: give up the utterances frozen in a non-running context: badge off, decoders freed, `speak` let go at once (no tail). */
function abandon(): void {
  setSpeaking(null)
  cut()
  clearTail()
  uses.delete('speak')
}

/** Utterance `speech` is over before its end (error, interrupted): drop the badge and, if it is the newest (or none is queued), stop. */
function clear(speech: string): void {
  if (speaking?.id === speech) setSpeaking(null)
  const e = playing.find((x) => x.speech === speech)
  // No entry: finished (error) before its `SpeechStarted`; `stop` only drops `prime`'s hold then (an older
  // utterance still queued plays on).
  if (!e) {
    if (playing.length === 0) stop()
    return
  }
  if (e === playing.at(-1)) stop()
  else {
    // An earlier sentence failed under a newer one: let its sources play out and drop it.
    e.finished = true
    retire(e)
  }
}

/** Halt playback now, release the decoders and the session's `speak` hold at once — no tail grace (see `release`). */
export function stop(): void {
  cut()
  void release('speak')
  warm?.free()
  warm = null
}

/** The utterance the UI shows as speaking: its `SpeechId` and the assistant entry it reads. */
export type Speaking = { id: string; entry: string } | null

let speaking: Speaking = null
const subs = new Set<() => void>()
/** `idle()` waiters, released when `speaking` clears. */
let idlers: (() => void)[] = []

/** Set (or clear) what the buttons show as speaking. */
export function setSpeaking(s: Speaking): void {
  speaking = s
  for (const f of subs) f()
  if (s) return
  const waiting = idlers
  idlers = []
  for (const r of waiting) r()
}

/** Resolves once nothing is speaking: `retire` clears `speaking` after the scheduled tail has played. */
function idle(): Promise<void> {
  if (!speaking) return Promise.resolve()
  const { promise, resolve } = Promise.withResolvers<void>()
  idlers.push(resolve)
  return promise
}

/**
 * Utterances this client asked for. The engine publishes every `Speech*` event to every subscriber
 * (desktop and phone alike); only the requester plays them, or a phone's tap comes out of the laptop.
 */
const mine = new Set<string>()
let inflight = 0
/** A `SpeechStarted` that arrived while a `speak` reply was in flight: held until the id is claimed. */
let held: { id: string; sampleRate: number; packets: string[] } | null = null
/**
 * Session whose speech this client plays for a talk it started with `sink: client` (76 §5.3); `null` otherwise.
 * Its `client`-sink utterances are claimed on `SpeechStarted` by session, ahead of any `Saying`, and queued gaplessly;
 * a `device` one on the same session (a talk on the daemon's speaker) is not this client's to play.
 */
let talkSession: string | null = null

/**
 * Enter (`session`) or leave (`null`) talk playback; leaving cuts and frees the decoder. `Flush` mid-talk is `stop()`.
 * `heard(speech | null, cut?)` reports the utterance the speaker plays now (see `sched`); `cut` marks a stop.
 */
export function setTalk(session: string | null, heard?: (speech: string | null, cut?: boolean) => void): void {
  talkSession = session
  onHeard = heard ?? null
  if (session === null) owners.delete('talk')
  else owners.set('talk', session)
  activity()
  if (session === null) stop()
}

/** `speak` over RPC, claiming the returned id for playback here; `entry` is the assistant entry it reads. */
export async function speak(api: Api, session: string, entry: string, text: string): Promise<void> {
  inflight++
  try {
    const sid = await api.speak(session, text)
    mine.add(sid)
    if (uses.has('speak')) {
      owners.set('speak', session)
      activity()
    }
    setSpeaking({ id: sid, entry })
    if (held?.id === sid) {
      start(sid, held.sampleRate)
      for (const p of held.packets) push(sid, p)
    }
    held = null
  } catch (e) {
    // `prime` took the `speak` hold on the tap; nothing will play, so give it back (unless another utterance is on).
    if (playing.length === 0) stop()
    throw e
  } finally {
    inflight--
  }
}

let queue: Promise<void> = Promise.resolve()

/**
 * Speak `text` (a prose block of assistant `entry`) after whatever is speaking finishes (45 §7.3):
 * `Speak` replaces the current utterance, so blocks wait their turn instead of cutting each other off.
 */
// ponytail: a `SpeechFinished` that never arrives stalls the queue for the session's life; reload clears it.
export function enqueue(session: string, entry: string, text: string): void {
  queue = queue
    .then(idle)
    .then(async () => {
      const api = useConnection.getState().api
      if (api) await speak(api, session, entry, text)
    })
    .catch((e: unknown) => console.warn('speak block', e))
}

/** Sessions in voice mode (last input was a voice note) → id of the assistant entry last queued, so a block is spoken once. */
const voiceMode = new Map<string, string | null>()

/** Enter or leave voice mode for `session`; a voice send enters, a typed one leaves (45 §7.2). Not persisted. */
export function setVoiceMode(session: string, on: boolean): void {
  if (on) voiceMode.set(session, null)
  else voiceMode.delete(session)
}

/**
 * Block boundary (`ToolCallPending`, `TurnFinished`): the reducer has already closed the prose before it into
 * its own assistant entry, so the newest assistant entry since the user's line is the block; speak it once.
 */
function speakBlock(session: string): void {
  // `Speak` (queue: false) flushes the talk: the talk's own sentences are this session's reading aloud.
  // On iOS CallKit calls, `CallAudioEngine` owns all speech playback natively.
  if (nativeCallActive || session === talkSession) return
  if (!voiceMode.has(session)) return
  const entries = useSessions.getState().sessions[session]?.entries ?? []
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i]
    if (!e || e.kind === 'user') return
    if (e.kind !== 'assistant') continue
    if (voiceMode.get(session) === e.id) return
    voiceMode.set(session, e.id)
    if (e.text.trim()) enqueue(session, e.id, e.text)
    return
  }
}

const subscribe = (cb: () => void) => {
  subs.add(cb)
  return () => {
    subs.delete(cb)
  }
}

/** The utterance in flight, re-rendering on change. */
export function useSpeaking(): Speaking {
  return useSyncExternalStore(subscribe, () => speaking)
}

const MODEL_TOAST = 'voice-model'

function onModel(state: ModelState): void {
  if (state.state === 'loading') toast.loading('Loading voice model…', { id: MODEL_TOAST })
  else if (state.state === 'ready') toast.dismiss(MODEL_TOAST)
  else if (state.state === 'failed') toast.error(state.message, { id: MODEL_TOAST })
}

function onFinished(speech: string, reason: FinishReason): void {
  mine.delete(speech)
  const e = playing.find((x) => x.speech === speech)
  if (reason.reason === 'done') {
    // Every packet is published but the tail is still scheduled: the entry retires on its last `onended`, once
    // its queued decodes have run. Not queued (finished before its `SpeechStarted`): nothing to wait for.
    if (e) {
      e.finished = true
      retire(e)
    } else end(speech)
    return
  }
  if (reason.reason === 'error') toast.error(reason.message)
  clear(speech)
}

/** Wire `VoiceEvent`s to the player and the toasts, and block boundaries to the speaking queue; once per app boot. Returns the unsubscribe. */
export function installSpeechListeners(): () => void {
  const offs = [
    on("voice.events@1", 'VoiceModel', (e) => onModel(e.state)),
    on("voice.events@1", 'SpeechStarted', (e) => {
      if (nativeCallActive) return
      if (mine.has(e.id)) start(e.id, e.sample_rate)
      else if (talkSession !== null && e.session === talkSession && e.sink === 'client') {
        mine.add(e.id)
        startQueued(e.id, e.sample_rate)
      } else if (inflight > 0) held = { id: e.id, sampleRate: e.sample_rate, packets: [] }
    }),
    on("voice.events@1", 'SpeechAudio', (e) => {
      if (nativeCallActive) return
      if (mine.has(e.id)) push(e.id, e.opus, e.seq)
      else if (held?.id === e.id) held.packets.push(e.opus)
    }),
    on("voice.events@1", 'SpeechFinished', (e) => {
      if (nativeCallActive) return
      if (held?.id === e.id) held = null
      if (mine.has(e.id) || speaking?.id === e.id) onFinished(e.id, e.reason)
    }),
    on("agent.events@1", 'ToolCallPending', (e) => speakBlock(e.session)),
    on("agent.events@1", 'TurnFinished', (e) => speakBlock(e.session)),
    // The Live Activity's Stop button (iOS): read-aloud stops here, the mic holders in their own modules.
    installLiveActivityListener(),
    onAudioStop(() => {
      if (uses.has('speak')) stop()
    }),
  ]
  // Belt and braces: backgrounded with nothing held, make sure the session is idle (a missed release would
  // otherwise keep the island up until the next tap). Never touch `AVAudioSession` while CallKit owns it.
  const hidden = () => {
    if (!nativeCallActive && document.visibilityState === 'hidden' && uses.size === 0) void release('speak')
  }
  document.addEventListener('visibilitychange', hidden)
  return () => {
    for (const off of offs) off()
    document.removeEventListener('visibilitychange', hidden)
  }
}

/** Whether this engine reads aloud: `voice_status` answered. `-32001` (plugin disabled) is final; other failures retry. */
export function useVoice(): boolean {
  const canQuery1 = useQuerySupport(["voice_status"])
  const api = useApi()
  return useQuery({ enabled: canQuery1,
    queryKey: queryKeys.voice,
    queryFn: () => api.voice_status(),
    staleTime: Number.POSITIVE_INFINITY,
    retry: (n, e) => n < 3 && !(e instanceof UnsupportedCapability || e instanceof RpcError && (e.code === -32001 || e.code === -32601)),
  }).isSuccess
}
