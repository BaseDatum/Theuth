import { describe, expect, it } from 'vitest'
import type { BriefingHeard, BriefingState, BriefingUtterance } from '@/lib/briefing'
import { callLine, currentCard, phoneCounts, phoneKeys, transcriptLines } from './model'

const A = 'approval:1'
const B = 'ask:2'
const C = 'secret:3'

const u = (
  seq: number,
  kind: BriefingUtterance['kind'],
  item: string | null,
  texts: string[],
  extra: Partial<BriefingUtterance> = {},
): BriefingUtterance => ({
  seq,
  kind,
  item,
  sentences: texts.map((text) => ({ text, refs: item ? [`${item}.ask_line`] : [], item })),
  expects_answer: false,
  labels: [],
  words: texts.join(' ').split(' ').length,
  earcon: null,
  polished: false,
  ...extra,
})

const heard = (after_seq: number, transcript: string, outcome: BriefingHeard['outcome']): BriefingHeard => ({
  after_seq,
  transcript,
  answer: null,
  outcome,
  at_ms: after_seq,
})

const state = (over: Partial<BriefingState> = {}): BriefingState => ({
  id: 'brf_1',
  surface: 'phone',
  status: 'running',
  started_ms: 1_000,
  cursor: 1,
  items: [
    { item: A, lane: 'stopped', state: 'acted', action: 'allow' },
    { item: B, lane: 'stopped', state: 'current', action: null },
    { item: C, lane: 'stopped', state: 'needs_screen', action: null },
  ],
  said: [
    u(0, 'overview', null, ['Three things have agents stopped on you.']),
    u(1, 'item', A, ['Build fixer wants to delete target.', 'Allow or deny?'], {
      expects_answer: true,
      labels: ['allow', 'deny'],
    }),
    u(2, 'confirm', A, ['Allowed.'], { earcon: 'done' }),
    u(3, 'item', B, ['Migration writer asks: keep v1?', 'Keep, or remove?'], {
      expects_answer: true,
      labels: ['keep', 'remove'],
    }),
  ],
  heard: [heard(1, 'allow', { kind: 'acted', action: 'allow', undo_until_ms: 9_000 })],
  undo_until_ms: 9_000,
  recap: null,
  push_to_talk: false,
  ...over,
})

describe('phone briefing model', () => {
  it('call line: elapsed clock and the current item ordinal, or the status when not running', () => {
    expect(callLine(state(), 109_000)).toBe('Briefing · 1:48 · item 2 of 3')
    expect(callLine(state({ status: 'paused' }), 109_000)).toBe('Paused · 1:48 · item 2 of 3')
    expect(callLine(state({ status: 'done', cursor: 3 }), 109_000)).toBe('Done · 1:48')
  })

  it('counts: done, needs screen and left, as on the mock', () => {
    expect(phoneCounts(state())).toBe('Done: 1 · Needs screen: 1 · Left: 1')
  })

  it('current card: the newest item utterance, its effort item, what you said after it and the read-back', () => {
    const card = currentCard(state())
    expect(card?.item).toBe(B)
    expect(card?.say).toBe('Migration writer asks: keep v1? Keep, or remove?')
    expect(card?.you).toBeNull()
    expect(card?.chips).toEqual(['keep', 'remove'])
    expect(card?.readBack).toBeNull()

    const rb = state({
      status: 'awaiting_read_back',
      said: [
        ...state().said,
        u(4, 'read_back', B, ['Remove it — remove, right?'], { expects_answer: true, labels: ['yes', 'no'] }),
      ],
      heard: [...state().heard, heard(3, 'yeah get rid of it', { kind: 'read_back' })],
    })
    const c2 = currentCard(rb)
    expect(c2?.say).toBe('Migration writer asks: keep v1? Keep, or remove?')
    expect(c2?.you).toBe('yeah get rid of it')
    expect(c2?.readBack).toBe('Remove it — remove, right?')
    expect(c2?.chips).toEqual([])
  })

  it('current card is the recap once done', () => {
    const done = state({
      status: 'done',
      recap: {
        acted: 1,
        forwarded: 0,
        later: 0,
        skipped: 1,
        needs_screen: 1,
        answered_elsewhere: 0,
        failed: 0,
        text: 'One allowed, one skipped.',
      },
    })
    expect(currentCard(done)).toBeNull()
  })

  it('transcript lines: every sentence with its item, and what was heard with its outcome', () => {
    const lines = transcriptLines(state())
    expect(lines.map((l) => [l.who, l.text, l.item])).toEqual([
      ['theuth', 'Three things have agents stopped on you.', null],
      ['theuth', 'Build fixer wants to delete target.', A],
      ['theuth', 'Allow or deny?', A],
      ['you', 'allow', A],
      ['theuth', 'Allowed.', A],
      ['theuth', 'Migration writer asks: keep v1?', B],
      ['theuth', 'Keep, or remove?', B],
    ])
    expect(lines[3]?.note).toBe('Acted: allow')
  })

  it('keys: undo only inside its window; pause ↔ resume by status; none but end once done', () => {
    expect(phoneKeys(state(), 5_000)).toEqual(['mute', 'undo', 'skip', 'pause', 'queue', 'end'])
    expect(phoneKeys(state(), 9_500)).toEqual(['mute', 'skip', 'pause', 'queue', 'end'])
    expect(phoneKeys(state({ status: 'paused' }), 9_500)).toEqual(['mute', 'skip', 'resume', 'queue', 'end'])
    expect(phoneKeys(state({ status: 'done', undo_until_ms: null }), 9_500)).toEqual(['queue', 'end'])
  })
})
