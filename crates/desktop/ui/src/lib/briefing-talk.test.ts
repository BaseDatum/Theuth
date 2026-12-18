import { describe, expect, test, vi } from 'vitest'

vi.mock('@/store/sessions', () => ({
  onTopic: () => () => undefined,
  on: () => () => undefined,
  useSessions: { getState: () => ({ sessions: {} }) },
}))
vi.mock('@/lib/talk', () => ({
  currentTalk: () => ({ phase: 'off', id: null }),
  subscribeTalk: () => () => undefined,
  open: vi.fn(),
  stop: vi.fn(),
}))

import type { BriefingState, BriefingStep } from './briefing'
import { currentBriefings, resetBriefings } from './briefing'
import { runBriefMe, waitTalkOn } from './briefing-talk'

const state = (over: Partial<BriefingState> = {}): BriefingState => ({
  id: 'brf_1',
  surface: 'desktop',
  status: 'running',
  started_ms: 0,
  cursor: 0,
  items: [],
  said: [],
  heard: [],
  undo_until_ms: null,
  recap: null,
  push_to_talk: true,
  ...over,
})

describe('runBriefMe', () => {
  test('starts the briefing on the talk, then hands the talk to it', async () => {
    resetBriefings()
    const calls: [string, unknown[]][] = []
    const step: BriefingStep = { state: state({ push_to_talk: false }), say: [], list: [] }
    const call = async <T>(method: string, params: unknown[]): Promise<T> => {
      calls.push([method, params])
      return (method === 'briefing_start' ? step : null) as T
    }
    const got = await runBriefMe({ talk: async () => ({ id: 'talk_9', aec: 'vpio' }), call })
    expect(got).toBe(step)
    expect(calls).toEqual([
      ['briefing_start', [{ surface: 'desktop', resume: true, aec: true, talk: 'talk_9' }]],
      ['talk_set_responder', ['talk_9', { kind: 'briefing', id: 'brf_1' }]],
    ])
    expect(currentBriefings().current).toBe('brf_1')
  })

  test('no echo cancellation is reported as aec false', async () => {
    const seen: unknown[] = []
    const call = async <T>(method: string, params: unknown[]): Promise<T> => {
      if (method === 'briefing_start') seen.push(params[0])
      return (method === 'briefing_start' ? { state: state(), say: [] } : null) as T
    }
    await runBriefMe({ talk: async () => ({ id: 't', aec: null }), call })
    expect(seen).toEqual([{ surface: 'desktop', resume: true, aec: false, talk: 't' }])
  })

  test('the phone (CallKit call) briefs as surface phone with echo cancellation on, whatever the talk reports', async () => {
    const seen: unknown[] = []
    const call = async <T>(method: string, params: unknown[]): Promise<T> => {
      seen.push([method, params])
      return (method === 'briefing_start' ? { state: state({ surface: 'phone' }), say: [] } : null) as T
    }
    await runBriefMe({ talk: async () => ({ id: 'call_1', aec: 'none' }), call }, 'phone')
    expect(seen).toEqual([
      ['briefing_start', [{ surface: 'phone', resume: true, aec: true, talk: 'call_1' }]],
      ['talk_set_responder', ['call_1', { kind: 'briefing', id: 'brf_1' }]],
    ])
  })

  test('a failed talk start never reaches the engine', async () => {
    const call = vi.fn()
    await expect(runBriefMe({ talk: async () => Promise.reject(new Error('no mic')), call })).rejects.toThrow('no mic')
    expect(call).not.toHaveBeenCalled()
  })
})

describe('waitTalkOn', () => {
  const store = (initial: { phase: string; id: string | null; aec?: 'vpio' | 'none' | null }) => {
    let v = initial
    const subs = new Set<() => void>()
    return {
      get: () => v,
      subscribe: (cb: () => void) => {
        subs.add(cb)
        return () => void subs.delete(cb)
      },
      set: (next: typeof initial) => {
        v = next
        for (const cb of subs) cb()
      },
      subs,
    }
  }

  test('resolves at once when the talk is on', async () => {
    const s = store({ phase: 'on', id: 't1', aec: 'vpio' })
    await expect(waitTalkOn(s.get, s.subscribe, 1000)).resolves.toEqual({ id: 't1', aec: 'vpio' })
  })

  test('waits for the id, then unsubscribes', async () => {
    const s = store({ phase: 'starting', id: null })
    const p = waitTalkOn(s.get, s.subscribe, 1000)
    s.set({ phase: 'on', id: 't2', aec: 'none' })
    await expect(p).resolves.toEqual({ id: 't2', aec: 'none' })
    expect(s.subs.size).toBe(0)
  })

  test('rejects when the talk ends before it is on, or on timeout', async () => {
    const s = store({ phase: 'starting', id: null })
    const p = waitTalkOn(s.get, s.subscribe, 1000)
    s.set({ phase: 'off', id: null })
    await expect(p).rejects.toThrow('Talk did not start')
    vi.useFakeTimers()
    try {
      const q = waitTalkOn(s.get, s.subscribe, 50)
      vi.advanceTimersByTime(60)
      await expect(q).rejects.toThrow('Talk did not start')
      expect(s.subs.size).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })
})
