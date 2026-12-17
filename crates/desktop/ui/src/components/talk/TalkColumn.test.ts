import { readFileSync } from 'node:fs'
import { createElement as h } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'

vi.mock('@/store/sessions', () => ({ on: () => () => undefined, useSessionField: () => undefined }))
vi.mock('@/lib/rpc', () => ({ useApi: () => ({}) }))
vi.mock('@/lib/speech', () => ({
  setTalk: () => undefined,
  stop: () => undefined,
  release: () => Promise.resolve(),
  playedPosition: () => null,
  unlock: () => 'ctx',
  speakerSource: () => ({ source: { subscribe: () => () => undefined }, dispose: () => undefined }),
}))
vi.mock('@/lib/mic-tap', () => ({}))
vi.mock('@/link/engines', () => ({ LOCAL: 'local', useEngines: { getState: () => ({ active: 'local' }) } }))
vi.mock('@/lib/notify', () => ({ notify: { error: () => undefined } }))
vi.mock('@/lib/cue', () => ({
  talkCues: { preload: () => undefined, reset: () => undefined, handle: () => false },
}))
vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })

import { NO_SUBTITLES, OFF } from '@/lib/talk'
import { Subtitles } from './Subtitles'
import {
  COMPACT_ORB_BREAKPOINT_PX,
  COMPACT_ORB_NARROW_PX,
  COMPACT_ORB_PX,
  TalkColumn,
  type TalkSessionView,
  canCancelTalkOnEsc,
  compactOrbSize,
  talkAriaLabel,
  talkOpenAction,
  talkOrbAction,
} from './TalkColumn'

test('compactOrbSize uses 104 px normally and 80 px under 360 px width', () => {
  expect(compactOrbSize(undefined)).toBe(COMPACT_ORB_PX)
  expect(compactOrbSize(500)).toBe(COMPACT_ORB_PX)
  expect(compactOrbSize(COMPACT_ORB_BREAKPOINT_PX)).toBe(COMPACT_ORB_PX)
  expect(compactOrbSize(COMPACT_ORB_BREAKPOINT_PX - 1)).toBe(COMPACT_ORB_NARROW_PX)
  expect(compactOrbSize(280)).toBe(COMPACT_ORB_NARROW_PX)
})

test('canCancelTalkOnEsc is true only when talking here and the agent turn is active', () => {
  expect(canCancelTalkOnEsc(false, 'thinking')).toBe(false)
  expect(canCancelTalkOnEsc(false, 'speaking')).toBe(false)
  expect(canCancelTalkOnEsc(true, 'idle')).toBe(false)
  expect(canCancelTalkOnEsc(true, 'listening')).toBe(false)
  expect(canCancelTalkOnEsc(true, 'interrupted')).toBe(false)
  expect(canCancelTalkOnEsc(true, 'thinking')).toBe(true)
  expect(canCancelTalkOnEsc(true, 'working')).toBe(true)
  expect(canCancelTalkOnEsc(true, 'speaking')).toBe(true)
  expect(canCancelTalkOnEsc(true, 'holding')).toBe(true)
})

test('talkAriaLabel matches active, elsewhere, and idle states', () => {
  expect(talkAriaLabel(true, false, 'Other')).toBe('Stop talking')
  expect(talkAriaLabel(false, true, 'Design review')).toBe('Talking in Design review')
  expect(talkAriaLabel(false, true, '')).toBe('Talking in another chat')
  expect(talkAriaLabel(false, true, undefined)).toBe('Talking in another chat')
  expect(talkAriaLabel(false, false, undefined)).toBe('Start talking')
  expect(talkAriaLabel(true, false, undefined, 'starting')).toBe('Connecting…')
})

test('talkOrbAction ignores taps while starting/stopping so connecting calls are never accidentally hung up', () => {
  expect(talkOrbAction(true, false, 'starting', 's1')).toBe('noop')
  expect(talkOrbAction(true, false, 'stopping', 's1')).toBe('noop')
  expect(talkOrbAction(true, false, 'on', 's1')).toBe('stop')
  expect(talkOrbAction(false, false, 'off', 's1')).toBe('start')
  expect(talkOrbAction(false, true, 'on', 's1')).toBe('noop')
  expect(talkOrbAction(false, false, 'off', null)).toBe('noop')
})

test('talkOpenAction keeps same-session inline, opens chat for draft, and opens talk view for elsewhere', () => {
  expect(talkOpenAction('s1', 's1', false)).toEqual({ kind: 'inline' })
  expect(talkOpenAction(null, 's-new', false)).toEqual({ kind: 'open-chat', session: 's-new' })
  expect(talkOpenAction('s1', 's2', true)).toEqual({ kind: 'open-elsewhere', session: 's2' })
  expect(talkOpenAction(null, 's2', true)).toEqual({ kind: 'open-elsewhere', session: 's2' })
  // Race: another talk became active on s2 while opening from s1.
  expect(talkOpenAction('s1', 's2', false)).toEqual({ kind: 'open-elsewhere', session: 's2' })
})

test('Subtitles keeps default sizing unchanged and tightens typography/width/empty-caption in compact mode', () => {
  const full = renderToStaticMarkup(h(Subtitles, { agent: 'Hello', user: 'Hi', caption: null }))
  expect(full).toContain('max-w-[42rem]')
  expect(full).toContain('px-6')
  expect(full).toContain('text-lg')
  expect(full.match(/<p\b/g)).toHaveLength(3)

  const compactNoCaption = renderToStaticMarkup(h(Subtitles, { agent: 'Hello', user: 'Hi', caption: null, compact: true }))
  expect(compactNoCaption).toContain('max-w-[32rem]')
  expect(compactNoCaption).toContain('px-2')
  expect(compactNoCaption).toContain('text-[15px]')
  expect(compactNoCaption).not.toContain('text-lg')
  expect(compactNoCaption.match(/<p\b/g)).toHaveLength(2)

  const compactWithCaption = renderToStaticMarkup(
    h(Subtitles, { agent: 'Hello', user: 'Hi', caption: 'No echo cancellation', compact: true }),
  )
  expect(compactWithCaption.match(/<p\b/g)).toHaveLength(3)
  expect(compactWithCaption).toContain('No echo cancellation')
})

test('TalkColumn renders phase, orb, waveform, subtitles, and hint in order for both compact and full modes', () => {
  const view: TalkSessionView = {
    talk: { ...OFF, phase: 'on', id: 't1', session: 's1', state: 'speaking', subs: { ...NO_SUBTITLES, agent: 'Working on it.', user: 'Thanks' } },
    here: true,
    elsewhere: false,
    otherTitle: undefined,
    state: 'speaking',
    orb: 'speaking',
    wave: 'speaking',
    source: null,
    phase: 'Speaking',
    hint: 'Tap the orb to stop',
    label: 'Stop talking',
    agentSub: 'Working on it.',
    userSub: 'Thanks',
    caption: null,
    toggle: vi.fn(),
    stop: vi.fn(),
  }

  const compactHtml = renderToStaticMarkup(h(TalkColumn, { view, compact: true }))
  expect(compactHtml).toContain('data-talk-column=""')
  expect(compactHtml).toContain('gap-3')
  expect(compactHtml).toContain('h-7')
  expect(compactHtml).toContain(`width:${COMPACT_ORB_PX}px;height:${COMPACT_ORB_PX}px`)
  expect(compactHtml).toContain(`style="width:${COMPACT_ORB_PX}px"`)
  expect(compactHtml).toContain('text-[15px]')
  // Order: phase → orb → waveform → subtitles → hint.
  const order = ['Speaking', 'aria-label="Stop talking"', 'data-slot="waveform"', 'max-w-[32rem]', 'Tap the orb to stop']
  const idxs = order.map((s) => compactHtml.indexOf(s))
  for (const [i, idx] of idxs.entries()) expect(idx, order[i]).toBeGreaterThan(0)
  expect([...idxs].sort((a, b) => a - b)).toEqual(idxs)

  // Narrow explicit size (80 px under 360 px width).
  const narrowHtml = renderToStaticMarkup(h(TalkColumn, { view, size: COMPACT_ORB_NARROW_PX, compact: true }))
  expect(narrowHtml).toContain(`width:${COMPACT_ORB_NARROW_PX}px;height:${COMPACT_ORB_NARROW_PX}px`)
  expect(narrowHtml).toContain(`style="width:${COMPACT_ORB_NARROW_PX}px"`)

  // Full view keeps gap-10, tall wave, and text-lg subtitles.
  const fullHtml = renderToStaticMarkup(h(TalkColumn, { view, size: 240 }))
  expect(fullHtml).toContain('gap-10')
  expect(fullHtml).toContain('h-14')
  expect(fullHtml).toContain('width:240px;height:240px')
  expect(fullHtml).toContain('text-lg')
})

test('Composer hosts TalkColumn inline without opening the talk view for this session, and talk.$session shares TalkColumn', () => {
  const composer = readFileSync(new URL('../chat/Composer.tsx', import.meta.url), 'utf8')
  const route = readFileSync(new URL('../../routes/talk.$session.tsx', import.meta.url), 'utf8')

  // Composer uses shared hook & column, replaces textarea area when talkColumn, and removes the old open-talk-view indicator.
  expect(composer).toContain('const talkView = useTalkSession(session, !readOnly)')
  expect(composer).toContain('<TalkColumn view={talkView} compact />')
  expect(composer).not.toContain('aria-label="Talk running — open"')
  expect(composer).toContain("aria-label={talkTyping ? 'Talk view' : 'Type'}")
  expect(composer).toContain('aria-label="End talk"')
  expect(composer).toContain('const act = talkOpenAction(session, target, wasElsewhere)')
  expect(composer).toContain('if (canCancelTalkOnEsc(true, talking.state))')

  // talk.$session.tsx reuses the same extracted hook & column.
  expect(route).toContain('const talkView = useTalkSession(session)')
  expect(route).toContain('<TalkColumn view={talkView} size={size} />')
  expect(route).toContain('if (canCancelTalkOnEsc(here, state))')
})
