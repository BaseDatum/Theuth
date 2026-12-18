import { describe, expect, test, vi } from 'vitest'

vi.mock('@/store/sessions', () => ({ onTopic: () => () => undefined, on: () => () => undefined }))

import type { BriefingState } from './briefing'
import { pttTarget } from './briefing-ptt'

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

describe('pttTarget', () => {
  test('the talk id only while a push-to-talk briefing is live on a running talk', () => {
    expect(pttTarget(state(), 't')).toBe('t')
    expect(pttTarget(state({ status: 'awaiting_read_back' }), 't')).toBe('t')
    expect(pttTarget(state({ push_to_talk: false }), 't')).toBeNull()
    expect(pttTarget(state({ status: 'done' }), 't')).toBeNull()
    expect(pttTarget(state({ status: 'paused' }), 't')).toBeNull()
    expect(pttTarget(state(), null)).toBeNull()
    expect(pttTarget(null, 't')).toBeNull()
  })
})
