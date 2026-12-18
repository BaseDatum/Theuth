import { describe, expect, test, vi } from 'vitest'

vi.mock('@/store/sessions', () => ({ onTopic: () => () => undefined }))

import {
  type BriefingEvent,
  type BriefingState,
  type BriefingStep,
  type BriefingUtterance,
  applyEvent,
  applyStep,
  briefingApi,
  EMPTY,
  undoLeftMs,
} from './briefing'

const utt = (
  seq: number,
  text: string,
  item: string | null = null,
  extra: Partial<BriefingUtterance> = {},
): BriefingUtterance => ({
  seq,
  kind: item ? 'item' : 'overview',
  item,
  sentences: [{ text, refs: item ? [`${item}.ask_line`] : [], item }],
  earcon: null,
  expects_answer: true,
  labels: [],
  words: text.split(' ').length,
  polished: false,
  ...extra,
})

const state = (over: Partial<BriefingState> = {}): BriefingState => ({
  id: 'brf_1',
  surface: 'desktop',
  status: 'running',
  started_ms: 1000,
  cursor: 0,
  items: [{ item: 'approval:1', lane: 'stopped', state: 'current', action: null }],
  said: [utt(0, 'One thing is stopped on you.')],
  heard: [],
  undo_until_ms: null,
  recap: null,
  push_to_talk: false,
  ...over,
})

describe('briefing store', () => {
  test('a step replaces the state of its briefing and becomes current', () => {
    const step: BriefingStep = { state: state(), say: [utt(0, 'One thing is stopped on you.')], list: [] }
    const s = applyStep(EMPTY, step)
    expect(s.current).toBe('brf_1')
    expect(s.byId.brf_1?.said).toHaveLength(1)
  })

  test('Said events append once per seq (a step and its event may both arrive)', () => {
    const s0 = applyStep(EMPTY, { state: state(), say: [], list: [] })
    const said: BriefingEvent = {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: { kind: 'said', utterance: utt(1, 'Build fixer wants to delete target.', 'approval:1') },
    }
    const s1 = applyEvent(applyEvent(s0, said), said)
    expect(s1.byId.brf_1?.said.map((u) => u.seq)).toEqual([0, 1])
  })

  test('an Acted answer opens the undo window; Undone and Ended close the briefing state', () => {
    const s0 = applyStep(EMPTY, { state: state(), say: [], list: [] })
    const s1 = applyEvent(s0, {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: {
        kind: 'answered',
        heard: {
          after_seq: 0,
          transcript: 'allow',
          answer: { label: 'allow', action: 'allow', confidence: 0.9, note: null, classifier: 'keywords' },
          outcome: { kind: 'acted', action: 'allow', undo_until_ms: 6000 },
          at_ms: 1000,
        },
      },
    })
    expect(s1.byId.brf_1?.heard).toHaveLength(1)
    expect(s1.byId.brf_1?.undo_until_ms).toBe(6000)
    expect(undoLeftMs(s1.byId.brf_1!, 2000)).toBe(4000)
    expect(undoLeftMs(s1.byId.brf_1!, 7000)).toBe(0)
    const s2 = applyEvent(s1, {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: { kind: 'undone', action: 'allow' },
    })
    expect(s2.byId.brf_1?.undo_until_ms).toBeNull()
    const recap = {
      acted: 1,
      forwarded: 0,
      later: 0,
      skipped: 0,
      needs_screen: 0,
      answered_elsewhere: 0,
      failed: 0,
      text: 'One allowed.',
    }
    const s3 = applyEvent(s2, {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: { kind: 'ended', recap },
    })
    expect(s3.byId.brf_1?.status).toBe('done')
    expect(s3.byId.brf_1?.recap?.text).toBe('One allowed.')
  })

  test('paused / resumed flip the status; events of an unknown briefing are kept for a later fetch', () => {
    const s0 = applyStep(EMPTY, { state: state(), say: [], list: [] })
    const s1 = applyEvent(s0, {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: { kind: 'paused' },
    })
    expect(s1.byId.brf_1?.status).toBe('paused')
    const s2 = applyEvent(s1, {
      type: 'BriefingEvent',
      briefing: 'brf_1',
      surface: 'desktop',
      event: { kind: 'resumed' },
    })
    expect(s2.byId.brf_1?.status).toBe('running')
    const s3 = applyEvent(s2, {
      type: 'BriefingEvent',
      briefing: 'brf_2',
      surface: 'phone',
      event: { kind: 'started' },
    })
    expect(s3.byId.brf_2).toBeUndefined()
    expect(s3.stale).toContain('brf_2')
  })
})

describe('briefing RPCs', () => {
  test('positional params per contract §4', async () => {
    const calls: [string, unknown[]][] = []
    const api = briefingApi({ call: async <T>(m: string, p: unknown[]) => (calls.push([m, p]), null as T) })
    await api.start({ surface: 'desktop', resume: true })
    await api.next('brf_1')
    await api.answer({ briefing: 'brf_1', transcript: 'allow', source: 'button', label: 'allow' })
    await api.undo('brf_1')
    await api.stop('brf_1')
    await api.state()
    await api.heard('brf_1', 3)
    await api.log('brf_1')
    expect(calls).toEqual([
      ['briefing_start', [{ surface: 'desktop', resume: true }]],
      ['briefing_next', ['brf_1']],
      ['briefing_answer', [{ briefing: 'brf_1', transcript: 'allow', source: 'button', label: 'allow' }]],
      ['briefing_undo', ['brf_1']],
      ['briefing_stop', ['brf_1']],
      ['briefing_state', [null]],
      ['briefing_heard', ['brf_1', 3]],
      ['briefing_log', ['brf_1']],
    ])
  })
})
