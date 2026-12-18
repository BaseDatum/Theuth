import { describe, expect, test, vi } from 'vitest'

vi.mock('@/store/sessions', () => ({ onTopic: () => () => undefined }))

import type { BriefingHeard, BriefingState, BriefingUtterance } from '@/lib/briefing'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import {
  briefItemInfo,
  chipAnswer,
  classifierLabel,
  clock,
  currentChips,
  fieldLabel,
  heardAfter,
  itemOrdinal,
  outcomeLine,
  parseHover,
  progress,
  queueTag,
  splitRef,
  statusLine,
  undoFraction,
  undoSeconds,
  validatorVerdict,
} from './model'

const utt = (seq: number, item: string | null, over: Partial<BriefingUtterance> = {}): BriefingUtterance => ({
  seq,
  kind: item ? 'item' : 'overview',
  item,
  sentences: [{ text: 'x', refs: [], item }],
  expects_answer: true,
  labels: [],
  words: 1,
  earcon: null,
  polished: false,
  ...over,
})

const heard = (after_seq: number, over: Partial<BriefingHeard> = {}): BriefingHeard => ({
  after_seq,
  transcript: 'allow',
  answer: { label: 'allow', action: 'allow', confidence: 0.97, note: null, classifier: 'decision:v3' },
  outcome: { kind: 'acted', action: 'allow', undo_until_ms: 10_000 },
  at_ms: 1,
  ...over,
})

const state = (over: Partial<BriefingState> = {}): BriefingState => ({
  id: 'brf_1',
  surface: 'desktop',
  status: 'running',
  started_ms: 0,
  cursor: 1,
  items: [
    { item: 'approval:7f2', lane: 'stopped', state: 'acted', action: 'allow' },
    { item: 'ask:91c', lane: 'stopped', state: 'current', action: null },
    { item: 'approval:7f9', lane: 'stopped', state: 'pending', action: null },
  ],
  said: [utt(0, null), utt(1, 'approval:7f2', { labels: ['allow', 'deny'] })],
  heard: [],
  undo_until_ms: null,
  recap: null,
  push_to_talk: false,
  ...over,
})

describe('splitRef', () => {
  test('splits a known item id from its field, even when the id holds dots', () => {
    expect(splitRef('approval:42.asker.role', ['approval:42'])).toEqual({ item: 'approval:42', field: 'asker.role' })
    expect(splitRef('contact_first:maria:a.b.ask_line', ['contact_first:maria:a.b'])).toEqual({
      item: 'contact_first:maria:a.b',
      field: 'ask_line',
    })
  })
  test('prefers the longest known id', () => {
    expect(splitRef('ask:1.2.outcomes', ['ask:1', 'ask:1.2'])).toEqual({ item: 'ask:1.2', field: 'outcomes' })
  })
  test('falls back to the first dot after an id-looking head, else a bare field', () => {
    expect(splitRef('secret:c04.title', [])).toEqual({ item: 'secret:c04', field: 'title' })
    expect(splitRef('lane_counts', [])).toEqual({ item: null, field: 'lane_counts' })
    expect(splitRef('approval:7f2', [])).toEqual({ item: 'approval:7f2', field: '' })
  })
})

describe('fieldLabel', () => {
  test('names the attention fields a sentence is read from', () => {
    expect(fieldLabel('asker.role')).toBe('asker role')
    expect(fieldLabel('ask_line')).toBe('ask line')
    expect(fieldLabel('waiting_behind')).toBe('waiting behind')
    expect(fieldLabel('double')).toBe("double's guess")
    expect(fieldLabel('outcomes[0].label')).toBe('outcome 1 label')
    expect(fieldLabel('')).toBe('whole item')
  })
})

describe('progress and status', () => {
  test('counts settled items out of the queue', () => {
    expect(progress(state())).toEqual({ done: 1, total: 3 })
    expect(progress(state({ items: [] }))).toEqual({ done: 0, total: 0 })
  })
  test('status line per briefing status', () => {
    expect(statusLine(state())).toBe('Running')
    expect(statusLine(state({ status: 'awaiting_read_back' }))).toBe('Awaiting read-back')
    expect(statusLine(state({ status: 'paused' }))).toBe('Paused')
    expect(statusLine(state({ status: 'done' }))).toBe('Done')
  })
  test('clock formats elapsed m:ss, never negative', () => {
    expect(clock(0, 72_400)).toBe('1:12')
    expect(clock(5_000, 0)).toBe('0:00')
    expect(clock(0, 3_725_000)).toBe('62:05')
  })
  test('item ordinal among the queue', () => {
    expect(itemOrdinal(state(), 'ask:91c')).toEqual({ n: 2, of: 3 })
    expect(itemOrdinal(state(), 'nope')).toBeNull()
  })
})

describe('undo countdown', () => {
  test('whole seconds left, rounded up; zero when over', () => {
    expect(undoSeconds(0)).toBe(0)
    expect(undoSeconds(1)).toBe(1)
    expect(undoSeconds(3000)).toBe(3)
    expect(undoSeconds(3001)).toBe(4)
  })
  test('bar fraction of the 5 s window, clamped', () => {
    expect(undoFraction(2500)).toBe(0.5)
    expect(undoFraction(9000)).toBe(1)
    expect(undoFraction(-1)).toBe(0)
  })
})

describe('answers', () => {
  test('a chip is a button answer carrying its label', () => {
    expect(chipAnswer('allow')).toEqual(['allow', { source: 'button', label: 'allow' }])
  })
  test('chips come from the newest utterance that expects an answer, not while a read-back waits', () => {
    expect(currentChips(state())).toEqual(['allow', 'deny'])
    expect(
      currentChips(state({ said: [utt(0, null), utt(1, 'x', { expects_answer: false, labels: ['ok'] })] })),
    ).toEqual([])
    expect(currentChips(state({ status: 'awaiting_read_back' }))).toEqual([])
    expect(currentChips(state({ status: 'done' }))).toEqual([])
  })
  test('heard rows follow the utterance they answered', () => {
    const st = state({ heard: [heard(1), heard(0, { transcript: 'go' }), heard(1, { transcript: 'yes', at_ms: 2 })] })
    expect(heardAfter(st, 1).map((h) => h.transcript)).toEqual(['allow', 'yes'])
  })
  test('classifier names', () => {
    expect(classifierLabel('decision:v3')).toBe('decision model · v3')
    expect(classifierLabel('keywords')).toBe('keywords')
    expect(classifierLabel('button')).toBe('button')
  })
  test('outcome lines', () => {
    expect(outcomeLine({ kind: 'acted', action: 'allow', undo_until_ms: 1 })).toEqual({
      text: 'Acted: allow',
      tone: 'ok',
    })
    expect(outcomeLine({ kind: 'read_back' })).toEqual({ text: 'Read-back', tone: 'warn' })
    expect(outcomeLine({ kind: 'forwarded', session: 's1' })).toEqual({ text: 'Sent to the agent', tone: 'ok' })
    expect(outcomeLine({ kind: 'ignored', reason: 'echo' })).toEqual({ text: 'Ignored (echo)', tone: 'muted' })
    expect(outcomeLine({ kind: 'needs_screen', reason: 'secret' })).toEqual({
      text: 'Needs your screen (secret)',
      tone: 'warn',
    })
    expect(outcomeLine({ kind: 'failed', error: 'boom' })).toEqual({ text: 'Failed: boom', tone: 'danger' })
  })
})

describe('queue and log', () => {
  test('queue tag per item state', () => {
    expect(queueTag('acted')).toEqual({ text: 'Done', tone: 'ok' })
    expect(queueTag('current')).toEqual({ text: 'Now', tone: 'accent' })
    expect(queueTag('pending')).toEqual({ text: 'Next', tone: 'muted' })
    expect(queueTag('needs_screen')).toEqual({ text: 'Screen', tone: 'warn' })
    expect(queueTag('answered_elsewhere')).toEqual({ text: 'On screen', tone: 'muted' })
  })
  test('validator verdicts', () => {
    expect(validatorVerdict('template')).toEqual({ text: 'template', tone: 'muted' })
    expect(validatorVerdict('accepted')).toEqual({ text: 'polish accepted', tone: 'ok' })
    expect(validatorVerdict('rejected:unknown name Vault')).toEqual({
      text: 'rejected: unknown name Vault',
      tone: 'danger',
    })
  })
  test('hover param is seq.sentence', () => {
    expect(parseHover('1.2')).toEqual({ seq: 1, sentence: 2 })
    expect(parseHover('x')).toBeNull()
    expect(parseHover(null)).toBeNull()
  })
})

describe('briefItemInfo', () => {
  const item = (over: Partial<AttentionItem>) =>
    ({ id: 'approval:1', title: 'ops wants to run rm', agent: 'ops', ...over }) as AttentionItem
  test('names an item by its asker, with the ask line and the effort hue', () => {
    expect(
      briefItemInfo(
        item({
          asker: { role: 'Build fixer' } as AttentionItem['asker'],
          ask_line: 'delete the target folder',
          effort: { hue: 3, id: 'item:e', kind: 'item', name: 'Vault' },
        }),
      ),
    ).toEqual({ title: 'Build fixer', detail: 'delete the target folder', hue: 3 })
  })
  test('falls back to the agent, then the title', () => {
    expect(briefItemInfo(item({}))).toEqual({ title: 'ops', detail: 'ops wants to run rm' })
    expect(briefItemInfo(item({ agent: null }))).toEqual({ title: 'ops wants to run rm' })
  })
})
