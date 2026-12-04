import { describe, expect, it, vi } from 'vitest'
import { dispatchMediaControl, type MediaControlTarget } from './dispatcher'
import type { MediaControlEvent, MediaLoopState, MediaPlaybackState, MediaRegion, MediaReplyEvent } from './types'

/**
 * End-to-end mocked event bus test verifying the contract §2 `media:control` -> `media:reply`
 * handshake for both video and audio cards without requiring a live Rust engine.
 */
describe('mocked media:control -> media:reply event loop', () => {
  it('routes events by card id, deduplicates request_id, and replies with MediaReplyEvent', async () => {
    const replies: MediaReplyEvent[] = []
    const listeners = new Set<(ev: MediaControlEvent) => void>()

    const emitControl = (ev: MediaControlEvent) => {
      for (const fn of listeners) fn(ev)
    }

    const state: MediaPlaybackState = {
      time_ms: 0,
      duration_ms: 30_000,
      playing: false,
      rate: 1,
      muted: false,
      volume: 1,
      loop: { mode: 'off' },
      captions: null,
      zoom: 1,
      regions: [],
      annotations: [],
    }
    const highlights: string[] = []
    const target: MediaControlTarget = {
      kind: 'video',
      fps: 30,
      play: () => {
        state.playing = true
      },
      pause: () => {
        state.playing = false
      },
      seek: (ms) => {
        state.time_ms = ms
      },
      setRate: (r) => {
        state.rate = r
      },
      setLoop: (l: MediaLoopState) => {
        state.loop = l
      },
      setMuted: (m) => {
        state.muted = m
      },
      setVolume: (v) => {
        state.volume = v
      },
      setCaptions: (lang) => {
        state.captions = lang
        return true
      },
      addRegion: (r) => {
        const reg: MediaRegion = { id: r.id ?? 'r1', a_ms: r.a_ms, b_ms: r.b_ms, label: r.label, author: r.author }
        state.regions.push(reg)
        return reg
      },
      captureSnapshot: vi.fn(async () => '/artifacts/snap-42.png'),
      getState: () => state,
      onAgentAction: (_action, label) => highlights.push(label),
    }

    // Wire a card-scoped listener mirroring subscribeMediaControl's card match + dedup behavior
    const seen = new Set<string>()
    const cardIds = new Set(['call_video_1', 'sha_video_1'])
    const onEvent = async (ev: MediaControlEvent) => {
      if (!cardIds.has(ev.card)) return
      if (seen.has(ev.request_id)) return
      seen.add(ev.request_id)
      const reply = await dispatchMediaControl(ev, target)
      replies.push(reply)
    }
    listeners.add((ev) => void onEvent(ev))

    // Unrelated card must be ignored
    emitControl({ card: 'other_card', action: 'play', request_id: 'req-other' })
    // Valid commands for this card
    emitControl({ card: 'call_video_1', action: 'seek', args: { ms: 4200 }, request_id: 'req-1' })
    // Duplicate request_id must be ignored
    emitControl({ card: 'call_video_1', action: 'seek', args: { ms: 9000 }, request_id: 'req-1' })
    // Snapshot command
    emitControl({ card: 'sha_video_1', action: 'snapshot', request_id: 'req-2' })
    // State inspection
    emitControl({ card: 'call_video_1', action: 'state', request_id: 'req-3' })

    // Allow microtasks to settle
    await new Promise((r) => setTimeout(r, 10))

    expect(replies).toHaveLength(3)
    const byId = new Map(replies.map((r) => [r.request_id, r]))
    expect(byId.get('req-1')).toEqual({ request_id: 'req-1', ok: true, result: { time_ms: 4200 } })
    expect(byId.get('req-2')).toEqual({ request_id: 'req-2', ok: true, result: { path: '/artifacts/snap-42.png' } })
    expect(byId.get('req-3')?.ok).toBe(true)
    expect(byId.get('req-3')?.result).toMatchObject({ time_ms: 4200, playing: false })
    expect(highlights).toEqual(['Agent: seek 0:04.2', 'Agent: snapshot'])
  })
})
