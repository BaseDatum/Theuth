// T-818: Set C call audio cues (minimal ticks) for desktop and web Talk.
// Uses the same 48 kHz mono PCM WAV assets and state machine rules as native iOS (`ios_call.rs`),
// routed through `speech.ts`'s shared output node so platform AEC cancels them alongside TTS.

import {
  type CueMode,
  MAX_CUE_VOLUME_DB,
  MIN_CUE_VOLUME_DB,
} from '@/lib/talk-settings'
import type { TalkEvent } from '@/rpc/bindings/event.talk_2eevents.output'
import type { State } from '@/rpc/bindings/method.talk.output'

/** Delay before the thinking loop starts (~1.2 s). */
export const THINKING_LOOP_DELAY_MS = 1_200
/** After 30 s of continuous thinking loop, thin out to one quiet tick every 5 s. */
export const THINKING_LOOP_THIN_AFTER_MS = 30_000
/** Interval between thinned ticks after 30 s. */
export const THINKING_THIN_INTERVAL_MS = 5_000
/** Fade-out duration when agent speech begins while the thinking loop is running. */
export const LOOP_FADE_OUT_MS = 120
/** Thinking loop plays −8 dB below the one-shot cues (~−22 dBFS at 0 dB offset). */
export const LOOP_RELATIVE_DB = -8
/** Length in seconds of the thinned single-tick slice from the start of `C-thinking-loop.wav`. */
const THIN_TICK_SECONDS = 0.5

export type CueKind =
  | 'listening'
  | 'sent'
  | 'thinking'
  | 'thinking_loop'
  | 'thinking_tick'
  | 'done'
  | 'error'
  | 'ended'

export type CueAssetKey = Exclude<CueKind, 'thinking_tick'>

/** Public URLs of the bundled Set C WAV assets (`crates/desktop/ui/public/cues/`). */
export const CUE_ASSETS: Record<CueAssetKey, string> = {
  listening: '/cues/C-listening.wav',
  sent: '/cues/C-sent.wav',
  thinking: '/cues/C-thinking.wav',
  thinking_loop: '/cues/C-thinking-loop.wav',
  done: '/cues/C-done.wav',
  error: '/cues/C-error.wav',
  ended: '/cues/C-ended.wav',
}

/** Convert a cue volume offset in dB (`-12..+6`) to a linear amplitude multiplier. */
export function cueDbToGain(volumeDb: number): number {
  const clamped = Number.isFinite(volumeDb)
    ? Math.max(MIN_CUE_VOLUME_DB, Math.min(MAX_CUE_VOLUME_DB, volumeDb))
    : 0
  return 10 ** (clamped / 20)
}

export type CueCommand =
  | { type: 'play_one_shot'; kind: Exclude<CueKind, 'thinking_loop'>; gain: number }
  | { type: 'start_loop'; gain: number }
  | { type: 'stop_loop'; fadeMs: number }
  | { type: 'arm_thinking_timer'; delayMs: number }
  | { type: 'cancel_thinking_timer' }
  | { type: 'arm_thin_timer'; delayMs: number }
  | { type: 'cancel_thin_timer' }

export type CueInputEvent =
  | TalkEvent
  | { type: 'Playing'; speech: string | null; cut?: boolean }

export type CueSettings = {
  cueMode: CueMode
  cueVolumeDb: number
}

/**
 * Pure, deterministic state machine mapping Talk events to Set C audio cues.
 * Mirrors `CueStateMachine` in `crates/desktop/src/ios_call.rs`:
 * - `listening`: once when Talk opens (`Full`).
 * - `sent`: when `Listening → Thinking` after `Submitted` (`Minimal`, `Full`).
 * - `thinking`: one-shot on `Speaking → Working`, then `thinking_loop` after 1.2 s (`Full`).
 * - `thinking_loop`: only after 1.2 s of waiting, fades out over 120 ms when speech starts,
 *   thins to one tick every 5 s after 30 s (`Full`).
 * - `done`: back to `listening` after a completed turn (waits for `Playing(null, cut=false)` when
 *   client playback is active), never after an interrupt/barge-in/late-addition (`Minimal`, `Full`).
 * - `error` (`Minimal`, `Full`) and `ended` (`Full`).
 * - Nothing plays while the user is speaking.
 */
export class CueStateMachine {
  private mode: CueMode = 'full'
  private gain = 1
  private loopGain = 10 ** (LOOP_RELATIVE_DB / 20)
  private state: State = 'idle'
  private listeningPlayed = false
  private committed = false
  private userSpeaking = false
  private userSpokeInTurn = false
  private speechPlaying = false
  private pendingDone = false
  private pendingWorkingCue = false
  private waitingForLoop = false
  private loopPlaying = false
  private thinned = false
  private terminalCuePlayed = false

  constructor(settings?: CueSettings) {
    if (settings) this.configure(settings)
  }

  configure(settings: CueSettings): void {
    this.mode = settings.cueMode
    this.gain = cueDbToGain(settings.cueVolumeDb)
    this.loopGain = this.gain * 10 ** (LOOP_RELATIVE_DB / 20)
  }

  reset(settings?: CueSettings): void {
    if (settings) this.configure(settings)
    this.state = 'idle'
    this.listeningPlayed = false
    this.committed = false
    this.userSpeaking = false
    this.userSpokeInTurn = false
    this.speechPlaying = false
    this.pendingDone = false
    this.pendingWorkingCue = false
    this.waitingForLoop = false
    this.loopPlaying = false
    this.thinned = false
    this.terminalCuePlayed = false
  }

  private allowsMinimal(): boolean {
    return this.mode === 'minimal' || this.mode === 'full'
  }

  private allowsFull(): boolean {
    return this.mode === 'full'
  }

  private stopThinking(fadeMs: number, out: CueCommand[]): void {
    if (this.waitingForLoop) {
      this.waitingForLoop = false
      out.push({ type: 'cancel_thinking_timer' })
    }
    if (this.loopPlaying || this.thinned) {
      const wasLooping = this.loopPlaying
      this.loopPlaying = false
      this.thinned = false
      out.push({ type: 'cancel_thin_timer' })
      if (wasLooping) out.push({ type: 'stop_loop', fadeMs })
    }
  }

  private armThinkingLoop(out: CueCommand[]): void {
    if (
      !this.allowsFull() ||
      this.userSpeaking ||
      this.speechPlaying ||
      this.loopPlaying ||
      this.thinned ||
      this.waitingForLoop
    ) {
      return
    }
    this.waitingForLoop = true
    out.push({ type: 'arm_thinking_timer', delayMs: THINKING_LOOP_DELAY_MS })
  }

  onEvent(e: CueInputEvent, settings?: CueSettings): CueCommand[] {
    if (settings) this.configure(settings)
    const out: CueCommand[] = []

    switch (e.type) {
      case 'TalkStarted':
        this.committed = false
        this.userSpeaking = false
        this.userSpokeInTurn = false
        this.speechPlaying = false
        this.pendingDone = false
        this.pendingWorkingCue = false
        this.terminalCuePlayed = false
        this.state = 'listening'
        if (!this.listeningPlayed && this.allowsFull()) {
          this.listeningPlayed = true
          out.push({ type: 'play_one_shot', kind: 'listening', gain: this.gain })
        }
        return out

      case 'Heard': {
        const text = e.text.trim()
        if (text.length > 0) {
          if (!e.final) {
            this.userSpeaking = true
            this.pendingDone = false
            this.stopThinking(0, out)
          } else {
            this.userSpeaking = false
          }
          if (
            this.state === 'thinking' ||
            this.state === 'working' ||
            this.state === 'speaking' ||
            this.state === 'holding'
          ) {
            this.userSpokeInTurn = true
            this.pendingDone = false
            this.stopThinking(0, out)
          }
        }
        return out
      }

      case 'Submitted':
        this.committed = true
        this.userSpeaking = false
        this.userSpokeInTurn = false
        this.pendingDone = false
        return out

      case 'Holding':
        this.userSpeaking = true
        this.userSpokeInTurn = true
        this.pendingDone = false
        this.pendingWorkingCue = false
        this.stopThinking(0, out)
        return out

      case 'Resumed':
        this.userSpeaking = false
        this.userSpokeInTurn = false
        return out

      case 'Interrupted':
      case 'Flush':
        this.userSpokeInTurn = true
        this.pendingDone = false
        this.pendingWorkingCue = false
        this.speechPlaying = false
        this.stopThinking(0, out)
        return out

      case 'Saying':
        this.stopThinking(LOOP_FADE_OUT_MS, out)
        return out

      case 'Playing':
        if (e.speech !== null) {
          this.speechPlaying = true
          this.stopThinking(LOOP_FADE_OUT_MS, out)
          return out
        }
        this.speechPlaying = false
        if (e.cut) {
          this.pendingDone = false
          this.pendingWorkingCue = false
          return out
        }
        if (
          this.pendingDone &&
          this.state === 'listening' &&
          !this.userSpeaking &&
          !this.userSpokeInTurn
        ) {
          this.pendingDone = false
          if (this.allowsMinimal()) {
            out.push({ type: 'play_one_shot', kind: 'done', gain: this.gain })
          }
        } else if (this.pendingWorkingCue && this.state === 'working' && !this.userSpeaking) {
          this.pendingWorkingCue = false
          if (this.allowsFull()) {
            out.push({ type: 'play_one_shot', kind: 'thinking', gain: this.gain })
          }
          this.armThinkingLoop(out)
        }
        return out

      case 'TalkState': {
        const prev = this.state
        this.state = e.state
        switch (e.state) {
          case 'thinking': {
            const wasCommitted = this.committed
            this.committed = false
            this.pendingDone = false
            this.pendingWorkingCue = false
            this.userSpokeInTurn = false
            if (prev === 'listening' && wasCommitted) {
              this.userSpeaking = false
              if (this.allowsMinimal()) {
                out.push({ type: 'play_one_shot', kind: 'sent', gain: this.gain })
              }
              this.armThinkingLoop(out)
            } else if (prev !== 'thinking' && prev !== 'working') {
              this.armThinkingLoop(out)
            }
            return out
          }
          case 'working':
            this.committed = false
            this.pendingDone = false
            if (prev === 'speaking') {
              if (this.speechPlaying) {
                this.pendingWorkingCue = true
              } else if (!this.userSpeaking) {
                if (this.allowsFull()) {
                  out.push({ type: 'play_one_shot', kind: 'thinking', gain: this.gain })
                }
                this.armThinkingLoop(out)
              }
            } else {
              this.armThinkingLoop(out)
            }
            return out
          case 'speaking':
            this.committed = false
            this.pendingDone = false
            this.pendingWorkingCue = false
            this.stopThinking(LOOP_FADE_OUT_MS, out)
            return out
          case 'holding':
          case 'interrupted':
            this.committed = false
            this.userSpeaking = true
            this.userSpokeInTurn = true
            this.pendingDone = false
            this.pendingWorkingCue = false
            this.stopThinking(0, out)
            return out
          case 'listening': {
            this.stopThinking(0, out)
            this.pendingWorkingCue = false
            const fromActiveTurn = prev === 'speaking' || prev === 'thinking' || prev === 'working'
            if (fromActiveTurn && !this.userSpeaking && !this.userSpokeInTurn) {
              if (this.speechPlaying) {
                this.pendingDone = true
              } else if (this.allowsMinimal()) {
                out.push({ type: 'play_one_shot', kind: 'done', gain: this.gain })
              }
            }
            this.userSpokeInTurn = false
            return out
          }
          case 'idle':
            this.committed = false
            this.pendingDone = false
            this.pendingWorkingCue = false
            this.stopThinking(0, out)
            return out
        }
        return out
      }

      case 'TalkFinished': {
        this.stopThinking(0, out)
        this.pendingDone = false
        this.pendingWorkingCue = false
        this.speechPlaying = false
        this.state = 'idle'
        const isError = e.reason.reason === 'error' || e.reason.reason === 'disconnected'
        if (!this.terminalCuePlayed) {
          if (isError && this.allowsMinimal()) {
            this.terminalCuePlayed = true
            out.push({ type: 'play_one_shot', kind: 'error', gain: this.gain })
          } else if (!isError && this.allowsFull()) {
            this.terminalCuePlayed = true
            out.push({ type: 'play_one_shot', kind: 'ended', gain: this.gain })
          }
        }
        return out
      }

      default:
        return out
    }
  }

  onThinkingTimer(settings?: CueSettings): CueCommand[] {
    if (settings) this.configure(settings)
    const out: CueCommand[] = []
    if (!this.waitingForLoop) return out
    this.waitingForLoop = false
    if (
      (this.state === 'thinking' || this.state === 'working') &&
      !this.userSpeaking &&
      !this.speechPlaying &&
      this.allowsFull()
    ) {
      this.loopPlaying = true
      this.thinned = false
      out.push({ type: 'start_loop', gain: this.loopGain })
      out.push({ type: 'arm_thin_timer', delayMs: THINKING_LOOP_THIN_AFTER_MS })
    }
    return out
  }

  onThinTimer(settings?: CueSettings): CueCommand[] {
    if (settings) this.configure(settings)
    const out: CueCommand[] = []
    if (
      (this.state !== 'thinking' && this.state !== 'working') ||
      this.userSpeaking ||
      this.speechPlaying ||
      !this.allowsFull()
    ) {
      this.loopPlaying = false
      this.thinned = false
      return out
    }
    if (!this.thinned && this.loopPlaying) {
      this.loopPlaying = false
      this.thinned = true
      out.push({ type: 'stop_loop', fadeMs: LOOP_FADE_OUT_MS })
      out.push({ type: 'arm_thin_timer', delayMs: THINKING_THIN_INTERVAL_MS })
    } else if (this.thinned) {
      out.push({ type: 'play_one_shot', kind: 'thinking_tick', gain: this.loopGain })
      out.push({ type: 'arm_thin_timer', delayMs: THINKING_THIN_INTERVAL_MS })
    }
    return out
  }
}

export interface CueAudioBackend {
  preload(ctx: BaseAudioContext): void
  playOneShot(ctx: BaseAudioContext, kind: Exclude<CueKind, 'thinking_loop'>, gain: number, dest?: AudioNode): void
  startLoop(ctx: BaseAudioContext, gain: number, dest?: AudioNode): void
  stopLoop(ctx: BaseAudioContext, fadeMs: number): void
  stopAll(): void
}

/** Decodes and caches the bundled Set C WAV assets on a `BaseAudioContext`. */
export class WebCuePlayer implements CueAudioBackend {
  private cache = new WeakMap<BaseAudioContext, Map<CueAssetKey, Promise<AudioBuffer | null>>>()
  private loopSource: AudioBufferSourceNode | null = null
  private loopGainNode: GainNode | null = null
  private loopGen = 0

  private load(ctx: BaseAudioContext, key: CueAssetKey): Promise<AudioBuffer | null> {
    let map = this.cache.get(ctx)
    if (!map) {
      map = new Map()
      this.cache.set(ctx, map)
    }
    const existing = map.get(key)
    if (existing) return existing
    const pending = (async () => {
      try {
        const res = await fetch(CUE_ASSETS[key])
        if (!res.ok) return null
        const raw = await res.arrayBuffer()
        return await ctx.decodeAudioData(raw)
      } catch {
        return null
      }
    })()
    map.set(key, pending)
    return pending
  }

  preload(ctx: BaseAudioContext): void {
    for (const key of Object.keys(CUE_ASSETS) as CueAssetKey[]) {
      void this.load(ctx, key)
    }
  }

  playOneShot(
    ctx: BaseAudioContext,
    kind: Exclude<CueKind, 'thinking_loop'>,
    gain: number,
    dest?: AudioNode,
  ): void {
    const assetKey: CueAssetKey = kind === 'thinking_tick' ? 'thinking_loop' : kind
    void this.load(ctx, assetKey).then((buf) => {
      if (!buf) return
      const target = dest ?? ctx.destination
      const src = ctx.createBufferSource()
      src.buffer = buf
      const g = ctx.createGain()
      const now = ctx.currentTime
      g.gain.setValueAtTime(gain, now)
      src.connect(g).connect(target)
      if (kind === 'thinking_tick') {
        const dur = Math.min(THIN_TICK_SECONDS, buf.duration)
        g.gain.setValueAtTime(gain, now + Math.max(0, dur - 0.02))
        g.gain.linearRampToValueAtTime(0.0001, now + dur)
        src.start(now, 0, dur)
      } else {
        src.start(now)
      }
    })
  }

  startLoop(ctx: BaseAudioContext, gain: number, dest?: AudioNode): void {
    this.stopLoop(ctx, 0)
    const gen = ++this.loopGen
    void this.load(ctx, 'thinking_loop').then((buf) => {
      if (!buf || gen !== this.loopGen) return
      const target = dest ?? ctx.destination
      const src = ctx.createBufferSource()
      src.buffer = buf
      src.loop = true
      const g = ctx.createGain()
      g.gain.setValueAtTime(gain, ctx.currentTime)
      src.connect(g).connect(target)
      src.start(ctx.currentTime)
      this.loopSource = src
      this.loopGainNode = g
    })
  }

  stopLoop(ctx: BaseAudioContext, fadeMs: number): void {
    this.loopGen++
    const src = this.loopSource
    const g = this.loopGainNode
    this.loopSource = null
    this.loopGainNode = null
    if (!src || !g) return
    const now = ctx.currentTime
    if (fadeMs <= 0) {
      try {
        src.stop(now)
        src.disconnect()
      } catch {
        // already stopped
      }
      return
    }
    const end = now + fadeMs / 1000
    g.gain.setValueAtTime(g.gain.value, now)
    g.gain.linearRampToValueAtTime(0.0001, end)
    try {
      src.stop(end)
    } catch {
      // already stopped
    }
  }

  stopAll(): void {
    this.loopGen++
    const src = this.loopSource
    this.loopSource = null
    this.loopGainNode = null
    if (src) {
      try {
        src.stop()
        src.disconnect()
      } catch {
        // already stopped
      }
    }
  }
}

export interface CueTarget {
  ctx: BaseAudioContext
  dest?: AudioNode
}

/** Connects `CueStateMachine`, timers, and `CueAudioBackend` for desktop/web Talk. */
export class CueController {
  private readonly sm = new CueStateMachine()
  private thinkingTimer: ReturnType<typeof setTimeout> | null = null
  private thinTimer: ReturnType<typeof setTimeout> | null = null
  private readonly player: CueAudioBackend

  constructor(player: CueAudioBackend = new WebCuePlayer()) {
    this.player = player
  }

  preload(ctx: BaseAudioContext): void {
    this.player.preload(ctx)
  }

  reset(): void {
    this.clearTimers()
    this.player.stopAll()
    this.sm.reset()
  }

  /**
   * Process one Talk/Playing event and execute any resulting cue commands.
   * Returns `true` if a terminal cue (`ended` or `error`) was played (so caller can let it
   * finish playing before suspending the `AudioContext`).
   */
  handle(
    e: CueInputEvent,
    settings: CueSettings,
    getTarget: () => CueTarget | null,
    getSettings: () => CueSettings = () => settings,
  ): boolean {
    const cmds = this.sm.onEvent(e, settings)
    return this.execute(cmds, getTarget, getSettings)
  }

  private clearTimers(): void {
    if (this.thinkingTimer !== null) {
      clearTimeout(this.thinkingTimer)
      this.thinkingTimer = null
    }
    if (this.thinTimer !== null) {
      clearTimeout(this.thinTimer)
      this.thinTimer = null
    }
  }

  private execute(
    cmds: CueCommand[],
    getTarget: () => CueTarget | null,
    getSettings: () => CueSettings,
  ): boolean {
    let playedTerminal = false
    for (const cmd of cmds) {
      switch (cmd.type) {
        case 'play_one_shot': {
          const target = getTarget()
          if (target) this.player.playOneShot(target.ctx, cmd.kind, cmd.gain, target.dest)
          if (cmd.kind === 'ended' || cmd.kind === 'error') playedTerminal = true
          break
        }
        case 'start_loop': {
          const target = getTarget()
          if (target) this.player.startLoop(target.ctx, cmd.gain, target.dest)
          break
        }
        case 'stop_loop': {
          const target = getTarget()
          if (target) this.player.stopLoop(target.ctx, cmd.fadeMs)
          else this.player.stopAll()
          break
        }
        case 'arm_thinking_timer':
          if (this.thinkingTimer !== null) clearTimeout(this.thinkingTimer)
          this.thinkingTimer = setTimeout(() => {
            this.thinkingTimer = null
            const next = this.sm.onThinkingTimer(getSettings())
            this.execute(next, getTarget, getSettings)
          }, cmd.delayMs)
          break
        case 'cancel_thinking_timer':
          if (this.thinkingTimer !== null) {
            clearTimeout(this.thinkingTimer)
            this.thinkingTimer = null
          }
          break
        case 'arm_thin_timer':
          if (this.thinTimer !== null) clearTimeout(this.thinTimer)
          this.thinTimer = setTimeout(() => {
            this.thinTimer = null
            const next = this.sm.onThinTimer(getSettings())
            this.execute(next, getTarget, getSettings)
          }, cmd.delayMs)
          break
        case 'cancel_thin_timer':
          if (this.thinTimer !== null) {
            clearTimeout(this.thinTimer)
            this.thinTimer = null
          }
          break
      }
    }
    return playedTerminal
  }
}

const sharedPlayer = new WebCuePlayer()

/** Process-wide cue controller used by `lib/talk.ts` for desktop and web Talk. */
export const talkCues = new CueController(sharedPlayer)

/** Play a single `sent` tick to preview the selected cue volume in Settings › Voice. */
export function previewCue(volumeDb: number): void {
  if (typeof AudioContext === 'undefined') return
  const ctx = new AudioContext()
  const gain = cueDbToGain(volumeDb)
  void ctx.resume().catch(() => undefined)
  sharedPlayer.playOneShot(ctx, 'sent', gain)
  setTimeout(() => {
    void ctx.close().catch(() => undefined)
  }, 500)
}
