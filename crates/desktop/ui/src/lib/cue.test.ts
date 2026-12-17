import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import {
  CUE_ASSETS,
  type CueAudioBackend,
  CueController,
  CueStateMachine,
  LOOP_FADE_OUT_MS,
  LOOP_RELATIVE_DB,
  THINKING_LOOP_DELAY_MS,
  THINKING_LOOP_THIN_AFTER_MS,
  THINKING_THIN_INTERVAL_MS,
  WebCuePlayer,
  cueDbToGain,
} from './cue'
import type { TalkEvent } from '@/rpc/bindings/event.talk_2eevents.output'

const id = 't1'

function fakeAudioContext() {
  const sources: Array<{
    buffer: unknown
    loop: boolean
    started: Array<{ when: number; offset?: number; duration?: number }>
    stopped: number[]
    connectedTo: unknown[]
  }> = []
  const gains: Array<{
    value: number
    sets: Array<[number, number]>
    ramps: Array<[number, number]>
    connectedTo: unknown[]
  }> = []
  const destination = { name: 'destination' } as unknown as AudioDestinationNode
  const ttsOutput = { name: 'tts-output' } as unknown as AudioNode

  const ctx = {
    currentTime: 10,
    destination,
    decodeAudioData: vi.fn(async () => ({ duration: 1.5 }) as unknown as AudioBuffer),
    createBufferSource: () => {
      const rec = {
        buffer: null as unknown,
        loop: false,
        started: [] as Array<{ when: number; offset?: number; duration?: number }>,
        stopped: [] as number[],
        connectedTo: [] as unknown[],
      }
      sources.push(rec)
      return {
        get buffer() {
          return rec.buffer
        },
        set buffer(v: unknown) {
          rec.buffer = v
        },
        get loop() {
          return rec.loop
        },
        set loop(v: boolean) {
          rec.loop = v
        },
        connect: (n: unknown) => {
          rec.connectedTo.push(n)
          return n
        },
        disconnect: () => undefined,
        start: (when = 0, offset?: number, duration?: number) => {
          rec.started.push({ when, offset, duration })
        },
        stop: (when = 0) => {
          rec.stopped.push(when)
        },
      }
    },
    createGain: () => {
      const rec = {
        value: 1,
        sets: [] as Array<[number, number]>,
        ramps: [] as Array<[number, number]>,
        connectedTo: [] as unknown[],
      }
      gains.push(rec)
      const node = {
        connect: (n: unknown) => {
          rec.connectedTo.push(n)
          return n
        },
        gain: {
          get value() {
            return rec.value
          },
          set value(v: number) {
            rec.value = v
          },
          setValueAtTime: (v: number, t: number) => {
            rec.value = v
            rec.sets.push([v, t])
          },
          linearRampToValueAtTime: (v: number, t: number) => {
            rec.ramps.push([v, t])
          },
        },
      }
      return node
    },
  } as unknown as BaseAudioContext

  return { ctx, destination, ttsOutput, sources, gains }
}

describe('CueStateMachine', () => {
  test('Full mode: listening once, sent on Thinking after Submitted, 1.2s loop, fade on speech, playback-drained done, ended', () => {
    const sm = new CueStateMachine({ cueMode: 'full', cueVolumeDb: 0 })

    // 1. Call opens -> listening once.
    expect(
      sm.onEvent({ type: 'TalkStarted', id, session: 's1', sink: 'client', aec: 'vpio', since_ms: 0 }),
    ).toEqual([{ type: 'play_one_shot', kind: 'listening', gain: 1 }])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([])

    // 2. User speaks -> nothing plays.
    expect(sm.onEvent({ type: 'Heard', id, utterance: 0, text: 'hello', final: false })).toEqual([])
    expect(sm.onEvent({ type: 'Heard', id, utterance: 0, text: 'hello?', final: true })).toEqual([])

    // 3. Turn committed -> sent + arm 1.2 s timer.
    expect(sm.onEvent({ type: 'Submitted', id, text: 'hello?', interrupted: false })).toEqual([])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'thinking' })).toEqual([
      { type: 'play_one_shot', kind: 'sent', gain: 1 },
      { type: 'arm_thinking_timer', delayMs: THINKING_LOOP_DELAY_MS },
    ])

    // 4. After 1.2 s -> thinking loop at -8 dB + arm 30 s thin timer.
    const loopCmds = sm.onThinkingTimer()
    expect(loopCmds).toHaveLength(2)
    expect(loopCmds[0]).toMatchObject({ type: 'start_loop' })
    if (loopCmds[0]?.type === 'start_loop') {
      expect(loopCmds[0].gain).toBeCloseTo(10 ** (LOOP_RELATIVE_DB / 20), 4)
    }
    expect(loopCmds[1]).toEqual({ type: 'arm_thin_timer', delayMs: THINKING_LOOP_THIN_AFTER_MS })

    // 5. Speech starts -> fade out loop over 120 ms.
    expect(sm.onEvent({ type: 'Saying', id, speech: 'sp-1', text: 'Hi there.' })).toEqual([
      { type: 'cancel_thin_timer' },
      { type: 'stop_loop', fadeMs: LOOP_FADE_OUT_MS },
    ])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'speaking' })).toEqual([])
    expect(sm.onEvent({ type: 'Playing', speech: 'sp-1', cut: false })).toEqual([])

    // 6. TalkState(listening) arrives while client speaker is still playing -> waits for Playing(null, cut=false).
    expect(sm.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([])
    expect(sm.onEvent({ type: 'Playing', speech: null, cut: false })).toEqual([
      { type: 'play_one_shot', kind: 'done', gain: 1 },
    ])

    // 7. Call ends normally -> ended once.
    expect(sm.onEvent({ type: 'TalkFinished', id, reason: { reason: 'stopped' } })).toEqual([
      { type: 'play_one_shot', kind: 'ended', gain: 1 },
    ])
  })

  test('Nothing plays while user is speaking, during barge-in, or on late-addition cancel', () => {
    const sm = new CueStateMachine({ cueMode: 'full', cueVolumeDb: 0 })
    sm.onEvent({ type: 'TalkStarted', id, session: 's1', sink: 'client', aec: 'vpio', since_ms: 0 })

    // Submit -> Thinking -> loop starts -> user interrupts with late addition.
    sm.onEvent({ type: 'Submitted', id, text: 'wait', interrupted: false })
    sm.onEvent({ type: 'TalkState', id, state: 'thinking' })
    sm.onThinkingTimer()

    expect(sm.onEvent({ type: 'Heard', id, utterance: 1, text: 'actually', final: false })).toEqual([
      { type: 'cancel_thin_timer' },
      { type: 'stop_loop', fadeMs: 0 },
    ])
    // Late addition returns Thinking -> Listening without playing `done`.
    expect(sm.onEvent({ type: 'Flush', id })).toEqual([])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([])

    // Barge-in during Speaking -> Holding -> Flush -> Interrupted -> Listening: never plays `done`.
    sm.onEvent({ type: 'Submitted', id, text: 'actually', interrupted: false })
    sm.onEvent({ type: 'TalkState', id, state: 'thinking' })
    sm.onEvent({ type: 'TalkState', id, state: 'speaking' })
    sm.onEvent({ type: 'Playing', speech: 'sp-2', cut: false })
    expect(sm.onEvent({ type: 'Holding', id, since_speech_ms: 400 })).toEqual([])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'holding' })).toEqual([])
    expect(sm.onEvent({ type: 'Flush', id })).toEqual([])
    expect(sm.onEvent({ type: 'Playing', speech: null, cut: true })).toEqual([])
    expect(sm.onEvent({ type: 'Interrupted', id, heard_sentences: 0, dropped_sentences: 1 })).toEqual([])
    expect(sm.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([])
  })

  test('Off and Minimal modes filter cues accurately and apply dB volume offset', () => {
    const off = new CueStateMachine({ cueMode: 'off', cueVolumeDb: 0 })
    expect(off.onEvent({ type: 'TalkStarted', id, session: 's1', sink: 'device', aec: 'none', since_ms: 0 })).toEqual([])
    off.onEvent({ type: 'Submitted', id, text: 'hi', interrupted: false })
    expect(off.onEvent({ type: 'TalkState', id, state: 'thinking' })).toEqual([])
    expect(off.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([])
    expect(off.onEvent({ type: 'TalkFinished', id, reason: { reason: 'error', message: 'boom' } })).toEqual([])

    const gain = cueDbToGain(-6)
    expect(gain).toBeCloseTo(0.5012, 3)
    const min = new CueStateMachine({ cueMode: 'minimal', cueVolumeDb: -6 })
    expect(min.onEvent({ type: 'TalkStarted', id, session: 's1', sink: 'device', aec: 'none', since_ms: 0 })).toEqual([])
    min.onEvent({ type: 'Submitted', id, text: 'hi', interrupted: false })
    expect(min.onEvent({ type: 'TalkState', id, state: 'thinking' })).toEqual([
      { type: 'play_one_shot', kind: 'sent', gain },
    ])
    expect(min.onEvent({ type: 'TalkState', id, state: 'listening' })).toEqual([
      { type: 'play_one_shot', kind: 'done', gain },
    ])
    expect(min.onEvent({ type: 'TalkFinished', id, reason: { reason: 'error', message: 'boom' } })).toEqual([
      { type: 'play_one_shot', kind: 'error', gain },
    ])
  })
})

describe('CueController timers', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  test('thinking loop starts only after 1.2 s, thins after 30 s, and stops when speech begins', () => {
    const calls: Array<string> = []
    const backend: CueAudioBackend = {
      preload: vi.fn(),
      playOneShot: (_ctx, kind) => calls.push(`shot:${kind}`),
      startLoop: () => calls.push('loop:start'),
      stopLoop: (_ctx, fadeMs) => calls.push(`loop:stop:${fadeMs}`),
      stopAll: () => calls.push('stop:all'),
    }
    const ctrl = new CueController(backend)
    const { ctx, ttsOutput } = fakeAudioContext()
    const target = () => ({ ctx, dest: ttsOutput })
    const settings = { cueMode: 'full' as const, cueVolumeDb: 0 }

    const send = (e: TalkEvent) => ctrl.handle(e, settings, target)

    send({ type: 'TalkStarted', id, session: 's1', sink: 'device', aec: 'none', since_ms: 0 })
    send({ type: 'Submitted', id, text: 'compute', interrupted: false })
    send({ type: 'TalkState', id, state: 'thinking' })

    // At 1150 ms: loop has NOT started yet.
    vi.advanceTimersByTime(1_150)
    expect(calls).toEqual(['shot:listening', 'shot:sent'])

    // At 1200 ms: loop starts.
    vi.advanceTimersByTime(50)
    expect(calls).toEqual(['shot:listening', 'shot:sent', 'loop:start'])

    // After 30 s: continuous loop fades out, then 5 s later a single thinned tick plays.
    vi.advanceTimersByTime(THINKING_LOOP_THIN_AFTER_MS)
    expect(calls).toEqual(['shot:listening', 'shot:sent', 'loop:start', `loop:stop:${LOOP_FADE_OUT_MS}`])
    vi.advanceTimersByTime(THINKING_THIN_INTERVAL_MS)
    expect(calls).toEqual([
      'shot:listening',
      'shot:sent',
      'loop:start',
      `loop:stop:${LOOP_FADE_OUT_MS}`,
      'shot:thinking_tick',
    ])

    // Speech begins -> cancels thinning timer, no more ticks fire.
    send({ type: 'Saying', id, speech: 'sp-1', text: 'Done.' })
    vi.advanceTimersByTime(15_000)
    expect(calls).toHaveLength(5)
  })
})

describe('WebCuePlayer', () => {
  test('loads Set C WAV assets, routes through shared TTS output node, loops gaplessly, and fades out', async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      arrayBuffer: async () => new ArrayBuffer(64),
    }))
    vi.stubGlobal('fetch', fetchMock)

    const { ctx, ttsOutput, sources, gains } = fakeAudioContext()
    const player = new WebCuePlayer()

    player.playOneShot(ctx, 'sent', 1.0, ttsOutput)
    await vi.waitFor(() => expect(sources).toHaveLength(1))
    expect(fetchMock).toHaveBeenCalledWith(CUE_ASSETS.sent)
    expect(sources[0]!.loop).toBe(false)
    expect(gains[0]!.connectedTo).toEqual([ttsOutput])

    player.startLoop(ctx, 0.4, ttsOutput)
    await vi.waitFor(() => expect(sources).toHaveLength(2))
    expect(fetchMock).toHaveBeenCalledWith(CUE_ASSETS.thinking_loop)
    expect(sources[1]!.loop).toBe(true)
    expect(gains[1]!.connectedTo).toEqual([ttsOutput])

    player.stopLoop(ctx, LOOP_FADE_OUT_MS)
    expect(gains[1]!.ramps).toEqual([[0.0001, 10 + LOOP_FADE_OUT_MS / 1000]])
    expect(sources[1]!.stopped).toEqual([10 + LOOP_FADE_OUT_MS / 1000])

    vi.unstubAllGlobals()
  })
})
