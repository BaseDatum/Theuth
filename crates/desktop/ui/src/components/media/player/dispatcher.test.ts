import { describe, expect, it, vi } from 'vitest'
import {
  checkAbLoopWrap,
  computeFrameStepMs,
  dispatchMediaControl,
  formatFeedbackMessage,
  parseLoopArgs,
  type MediaControlTarget,
} from './dispatcher'
import { normalizePeaksForWaveSurfer } from './peaks'
import { classifyMediaArtifact, type MediaLoopState, type MediaNote, type MediaPlaybackState, type MediaRegion } from './types'

function createMockTarget(kind: 'video' | 'audio' = 'video', overrides?: Partial<MediaControlTarget>) {
  const state: MediaPlaybackState = {
    time_ms: 1000,
    duration_ms: 10_000,
    playing: false,
    rate: 1,
    muted: false,
    volume: 0.8,
    loop: { mode: 'off' },
    captions: null,
    zoom: 1,
    regions: [],
    annotations: [],
  }
  const agentActions: Array<{ action: string; label: string }> = []
  let regionSeq = 1

  const target: MediaControlTarget = {
    kind,
    fps: 25,
    play: vi.fn(() => {
      state.playing = true
    }),
    pause: vi.fn(() => {
      state.playing = false
    }),
    seek: vi.fn((ms: number) => {
      state.time_ms = ms
    }),
    setRate: vi.fn((rate: number) => {
      state.rate = rate
    }),
    setLoop: vi.fn((loop: MediaLoopState) => {
      state.loop = loop
    }),
    setMuted: vi.fn((muted: boolean) => {
      state.muted = muted
    }),
    setVolume: vi.fn((volume: number) => {
      state.volume = volume
    }),
    setCaptions:
      kind === 'video'
        ? vi.fn((lang: string | null) => {
            if (lang !== null && lang !== 'en' && lang !== 'es') return false
            state.captions = lang
            return true
          })
        : undefined,
    setZoom:
      kind === 'audio'
        ? vi.fn((factor: number) => {
            state.zoom = factor
          })
        : undefined,
    addRegion: vi.fn((r) => {
      const created: MediaRegion = {
        id: r.id ?? `reg-${regionSeq++}`,
        a_ms: r.a_ms,
        b_ms: r.b_ms,
        label: r.label,
        author: r.author,
      }
      state.regions = [...state.regions, created]
      return created
    }),
    captureSnapshot: kind === 'video' ? vi.fn(async () => '/tmp/snap-1.png') : undefined,
    getState: () => state,
    onAgentAction: (action, label) => {
      agentActions.push({ action, label })
    },
    ...overrides,
  }

  return { target, state, agentActions }
}

describe('dispatchMediaControl (video)', () => {
  it('handles play, pause, seek, and clamps seek to duration', async () => {
    const { target, state, agentActions } = createMockTarget('video')

    const playRes = await dispatchMediaControl({ card: 'c1', action: 'play', request_id: 'r1' }, target)
    expect(playRes).toEqual({ request_id: 'r1', ok: true, result: { playing: true } })
    expect(state.playing).toBe(true)

    const pauseRes = await dispatchMediaControl({ card: 'c1', action: 'pause', request_id: 'r2' }, target)
    expect(pauseRes).toEqual({ request_id: 'r2', ok: true, result: { playing: false } })
    expect(state.playing).toBe(false)

    const seekRes = await dispatchMediaControl({ card: 'c1', action: 'seek', args: { ms: 2500 }, request_id: 'r3' }, target)
    expect(seekRes).toEqual({ request_id: 'r3', ok: true, result: { time_ms: 2500 } })
    expect(state.time_ms).toBe(2500)

    const overRes = await dispatchMediaControl({ card: 'c1', action: 'seek', args: { ms: 99_999 }, request_id: 'r4' }, target)
    expect(overRes).toEqual({ request_id: 'r4', ok: true, result: { time_ms: 10_000 } })

    const badSeek = await dispatchMediaControl({ card: 'c1', action: 'seek', args: { ms: -50 }, request_id: 'r5' }, target)
    expect(badSeek.ok).toBe(false)
    expect(agentActions.map((a) => a.action)).toEqual(['play', 'pause', 'seek', 'seek'])
  })

  it('handles frame_step pausing first and computing exact fps delta', async () => {
    const { target, state } = createMockTarget('video')
    state.playing = true
    state.time_ms = 1000 // at 25fps, 1 frame = 40ms

    const fwd = await dispatchMediaControl({ card: 'c1', action: 'frame_step', args: { n: 2 }, request_id: 'f1' }, target)
    expect(fwd).toEqual({ request_id: 'f1', ok: true, result: { time_ms: 1080, frames: 2 } })
    expect(state.playing).toBe(false)
    expect(state.time_ms).toBe(1080)

    const back = await dispatchMediaControl({ card: 'c1', action: 'frame_step', args: { n: -50 }, request_id: 'f2' }, target)
    expect(back).toEqual({ request_id: 'f2', ok: true, result: { time_ms: 0, frames: -50 } })

    const bad = await dispatchMediaControl({ card: 'c1', action: 'frame_step', args: { n: 1.5 }, request_id: 'f3' }, target)
    expect(bad.ok).toBe(false)
  })

  it('handles rate, mute, volume, loop (A-B, all, off), captions, region, snapshot, and state', async () => {
    const { target, state } = createMockTarget('video')

    expect(await dispatchMediaControl({ card: 'c1', action: 'rate', args: { x: 1.5 }, request_id: '1' }, target)).toEqual({
      request_id: '1',
      ok: true,
      result: { rate: 1.5 },
    })
    // Clamp extreme rates
    expect(await dispatchMediaControl({ card: 'c1', action: 'rate', args: { x: 12 }, request_id: '1b' }, target)).toEqual({
      request_id: '1b',
      ok: true,
      result: { rate: 4 },
    })

    expect(await dispatchMediaControl({ card: 'c1', action: 'mute', args: { bool: true }, request_id: '2' }, target)).toEqual({
      request_id: '2',
      ok: true,
      result: { muted: true },
    })

    expect(await dispatchMediaControl({ card: 'c1', action: 'volume', args: { value: 0.45 }, request_id: '3' }, target)).toEqual({
      request_id: '3',
      ok: true,
      result: { volume: 0.45 },
    })

    expect(
      await dispatchMediaControl({ card: 'c1', action: 'loop', args: { a_ms: 1500, b_ms: 4500 }, request_id: '4' }, target),
    ).toEqual({
      request_id: '4',
      ok: true,
      result: { loop: { mode: 'ab', a_ms: 1500, b_ms: 4500 } },
    })

    expect(await dispatchMediaControl({ card: 'c1', action: 'loop', args: { off: true }, request_id: '4b' }, target)).toEqual({
      request_id: '4b',
      ok: true,
      result: { loop: { mode: 'off' } },
    })

    expect(await dispatchMediaControl({ card: 'c1', action: 'captions', args: { lang: 'en' }, request_id: '5' }, target)).toEqual({
      request_id: '5',
      ok: true,
      result: { captions: 'en' },
    })

    const missingCap = await dispatchMediaControl({ card: 'c1', action: 'captions', args: { lang: 'ja' }, request_id: '5b' }, target)
    expect(missingCap.ok).toBe(false)

    expect(await dispatchMediaControl({ card: 'c1', action: 'captions', args: 'off', request_id: '5c' }, target)).toEqual({
      request_id: '5c',
      ok: true,
      result: { captions: null },
    })

    const regRes = await dispatchMediaControl(
      { card: 'c1', action: 'region', args: { a_ms: 2000, b_ms: 3500, label: 'Intro' }, request_id: '6' },
      target,
    )
    expect(regRes.ok).toBe(true)
    expect(state.regions).toHaveLength(1)
    expect(state.regions[0]?.label).toBe('Intro')

    const snapRes = await dispatchMediaControl({ card: 'c1', action: 'snapshot', request_id: '7' }, target)
    expect(snapRes).toEqual({ request_id: '7', ok: true, result: { path: '/tmp/snap-1.png' } })

    const b64Target = createMockTarget('video', {
      captureSnapshot: vi.fn(async () => ({ png_base64: 'iVBORw0KGgo=' })),
    })
    const b64SnapRes = await dispatchMediaControl({ card: 'c1', action: 'snapshot', request_id: '7b' }, b64Target.target)
    expect(b64SnapRes).toEqual({ request_id: '7b', ok: true, result: { png_base64: 'iVBORw0KGgo=' } })

    const stateRes = await dispatchMediaControl({ card: 'c1', action: 'state', request_id: '8' }, target)
    expect(stateRes.ok).toBe(true)
    expect(stateRes.result).toMatchObject({
      time_ms: 1000,
      playing: false,
      rate: 4,
      loop: { mode: 'off' },
      regions: state.regions,
      annotations: [],
    })
  })
})

describe('dispatchMediaControl (audio)', () => {
  it('supports zoom and rejects video-only actions cleanly', async () => {
    const { target, state } = createMockTarget('audio')

    const zoomRes = await dispatchMediaControl({ card: 'a1', action: 'zoom', args: { factor: 3.5 }, request_id: 'z1' }, target)
    expect(zoomRes).toEqual({ request_id: 'z1', ok: true, result: { zoom: 3.5 } })
    expect(state.zoom).toBe(3.5)

    const frameRes = await dispatchMediaControl({ card: 'a1', action: 'frame_step', args: { n: 1 }, request_id: 'z2' }, target)
    expect(frameRes.ok).toBe(false)

    const snapRes = await dispatchMediaControl({ card: 'a1', action: 'snapshot', request_id: 'z3' }, target)
    expect(snapRes.ok).toBe(false)

    const capRes = await dispatchMediaControl({ card: 'a1', action: 'captions', args: { lang: 'en' }, request_id: 'z4' }, target)
    expect(capRes.ok).toBe(false)
  })
})

describe('pure helpers', () => {
  it('computes A-B loop wrap and parses loop variants', () => {
    expect(parseLoopArgs({ a_ms: 500, b_ms: 2500 })).toEqual({ ok: true, loop: { mode: 'ab', a_ms: 500, b_ms: 2500 } })
    expect(parseLoopArgs({ a_ms: 2500, b_ms: 500 }).ok).toBe(false)
    expect(parseLoopArgs({ off: true })).toEqual({ ok: true, loop: { mode: 'off' } })
    expect(parseLoopArgs('off')).toEqual({ ok: true, loop: { mode: 'off' } })
    expect(parseLoopArgs({})).toEqual({ ok: true, loop: { mode: 'all' } })

    const loop: MediaLoopState = { mode: 'ab', a_ms: 1000, b_ms: 3000 }
    expect(checkAbLoopWrap(2999, loop)).toBeNull()
    expect(checkAbLoopWrap(3000, loop)).toBe(1000)
    expect(checkAbLoopWrap(3150, loop)).toBe(1000)
    expect(checkAbLoopWrap(3150, { mode: 'off' })).toBeNull()
  })

  it('computes frame steps safely', () => {
    expect(computeFrameStepMs(1000, 1, 30, 5000)).toBe(1033)
    expect(computeFrameStepMs(10, -1, 30, 5000)).toBe(0)
    expect(computeFrameStepMs(4990, 5, 30, 5000)).toBe(5000)
  })

  it('formats feedback message matching contract §3', () => {
    const notes: MediaNote[] = [
      {
        id: 'n1',
        card: 'call_42',
        t_ms: 12_400,
        target: { selector: { type: 'FragmentSelector', value: 'xywh=percent:10,20,30,40' } },
        body: { text: 'Logo is clipped', tags: ['visual'] },
        author: 'user',
        created: '2026-12-04T12:00:00Z',
      },
    ]
    const msg = formatFeedbackMessage('call_42', notes)
    expect(msg).toContain('[media feedback call_42 · 1 note]')
    expect(msg).toContain('@ 0:12.4 Logo is clipped [visual]')
    expect(msg).toContain('xywh=percent:10,20,30,40')
  })

  it('normalizes contract §1 [[min, max], ...] peaks for WaveSurfer', () => {
    const result = normalizePeaksForWaveSurfer({
      peaks: [
        [-0.2, 0.4],
        [-0.8, 0.9],
        [-0.1, 0.2],
        [-1.5, 2.0],
      ],
      per_second: 2,
    })
    expect(result).toEqual({
      peaks: [[-0.2, 0.4, -0.8, 0.9, -0.1, 0.2, -1, 1]],
      durationSec: 2,
    })
  })

  it('classifies video and audio artifacts cleanly without touching image artifacts', () => {
    expect(classifyMediaArtifact({ kind: 'video' as never, mime: 'video/mp4', path: '/a.mp4', name: 'a.mp4' })).toBe('video')
    expect(classifyMediaArtifact({ kind: 'audio' as never, mime: 'audio/mpeg', path: '/a.mp3', name: 'a.mp3' })).toBe('audio')
    expect(classifyMediaArtifact({ kind: 'file', mime: 'video/webm', path: '/b.webm', name: 'b.webm' })).toBe('video')
    expect(classifyMediaArtifact({ kind: 'file', mime: 'audio/flac', path: '/b.flac', name: 'b.flac' })).toBe('audio')
    expect(classifyMediaArtifact({ kind: 'image', mime: 'image/png', path: '/c.png', name: 'c.png' })).toBeNull()
  })
})
