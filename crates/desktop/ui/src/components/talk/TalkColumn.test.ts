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
  COLLAPSED_ORB_PX,
  COMPACT_ORB_BREAKPOINT_PX,
  COMPACT_ORB_NARROW_PX,
  COMPACT_ORB_PX,
  TalkCollapsedBar,
  TalkColumn,
  type TalkSessionView,
  canCancelTalkOnEsc,
  collapsedTalkPreview,
  compactOrbSize,
  isTalkCollapsible,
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

  // Compact mode omits empty agent/user lines so listening never leaves a blank void between waveform and transcript.
  const compactUserOnly = renderToStaticMarkup(h(Subtitles, { agent: '', user: 'Listening now', caption: null, compact: true }))
  expect(compactUserOnly.match(/<p\b/g)).toHaveLength(1)
  expect(compactUserOnly).toContain('max-h-[2lh]')
  expect(compactUserOnly).not.toMatch(/(?:^|[\s"])h-\[2lh\]/)

  const compactEmpty = renderToStaticMarkup(h(Subtitles, { agent: '', user: '', caption: null, compact: true }))
  expect(compactEmpty).toBe('')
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
  expect(composer).toContain('<TalkColumn view={talkView} compact onCollapse={canCollapseTalk ? () => setComposerCollapsed(true) : undefined} />')
  expect(composer).toContain('<TalkCollapsedBar view={talkView} onExpand={() => setComposerCollapsed(false)} />')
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

test('isTalkCollapsible enables collapse only on phones and leaves iPad and desktop shells unchanged', () => {
  expect(isTalkCollapsible(true, false, false, false)).toBe(true) // mobile web / Android phone
  expect(isTalkCollapsible(true, true, false, false)).toBe(true) // iPhone portrait
  expect(isTalkCollapsible(false, true, false, false)).toBe(true) // iPhone landscape
  expect(isTalkCollapsible(false, true, true, false)).toBe(false) // iPad
  expect(isTalkCollapsible(false, false, false, false)).toBe(false) // wide web
  expect(isTalkCollapsible(false, false, false, true)).toBe(false) // desktop shell
  expect(isTalkCollapsible(true, false, false, true)).toBe(false) // narrow desktop shell window
})

test('collapsedTalkPreview picks speaking agent reply, listening user partial, frozen agent, caption, or hint', () => {
  expect(
    collapsedTalkPreview({ state: 'speaking', agentSub: 'Building the patch now.', userSub: 'Go ahead', caption: null, hint: 'Tap the orb to stop' }),
  ).toEqual({ text: 'Building the patch now.', tone: 'agent' })

  expect(
    collapsedTalkPreview({ state: 'listening', agentSub: 'Previous answer', userSub: 'Can you check the logs?', caption: null, hint: 'Tap the orb to stop listening' }),
  ).toEqual({ text: 'Can you check the logs?', tone: 'user' })

  expect(
    collapsedTalkPreview({ state: 'listening', agentSub: 'Interrupted reply.', userSub: '', caption: null, hint: 'Tap the orb to stop listening' }),
  ).toEqual({ text: 'Interrupted reply.', tone: 'agent' })

  expect(
    collapsedTalkPreview({ state: 'thinking', agentSub: '', userSub: '', caption: 'No echo cancellation', hint: 'Tap the orb to stop' }),
  ).toEqual({ text: 'No echo cancellation', tone: 'caption' })

  expect(
    collapsedTalkPreview({ state: 'listening', agentSub: '', userSub: '', caption: null, hint: 'Tap the orb to stop listening' }),
  ).toEqual({ text: 'Tap the orb to stop listening', tone: 'hint' })
})

test('TalkColumn renders collapse chevron only when onCollapse is provided', () => {
  const view: TalkSessionView = {
    talk: { ...OFF, phase: 'on', id: 't1', session: 's1', state: 'listening', subs: { ...NO_SUBTITLES, user: 'Hello there' } },
    here: true,
    elsewhere: false,
    otherTitle: undefined,
    state: 'listening',
    orb: 'idle',
    wave: 'listening',
    source: null,
    phase: 'Listening',
    hint: 'Tap the orb to stop listening',
    label: 'Stop talking',
    agentSub: '',
    userSub: 'Hello there',
    caption: null,
    toggle: vi.fn(),
    stop: vi.fn(),
  }

  const desktopHtml = renderToStaticMarkup(h(TalkColumn, { view, compact: true }))
  expect(desktopHtml).not.toContain('data-talk-collapse')
  expect(desktopHtml).not.toContain('Collapse talk composer')

  const phoneHtml = renderToStaticMarkup(h(TalkColumn, { view, compact: true, onCollapse: vi.fn() }))
  expect(phoneHtml).toContain('data-talk-collapse=""')
  expect(phoneHtml).toContain('aria-label="Collapse talk composer"')
  expect(phoneHtml).toContain('aria-expanded="true"')
  expect(phoneHtml).toContain('top-0 left-0')
  expect(phoneHtml).not.toContain('top-0 right-0')
})

test('TalkCollapsedBar renders left mini orb, status indicator, truncated preview, expand control, and bottom waveform strip', () => {
  const view: TalkSessionView = {
    talk: { ...OFF, phase: 'on', id: 't1', session: 's1', state: 'speaking', subs: { ...NO_SUBTITLES, agent: 'I checked the CI run and the build is green.' } },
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
    agentSub: 'I checked the CI run and the build is green.',
    userSub: '',
    caption: null,
    toggle: vi.fn(),
    stop: vi.fn(),
  }

  const html = renderToStaticMarkup(h(TalkCollapsedBar, { view, onExpand: vi.fn() }))
  expect(html).toContain('data-talk-collapsed=""')
  expect(html).toContain(`width:${COLLAPSED_ORB_PX}px;height:${COLLAPSED_ORB_PX}px`)
  expect(html).toContain('data-size="sm"')
  expect(html).toContain('aria-label="Stop talking"')
  expect(html).toContain('data-talk-status=""')
  expect(html).toContain('Speaking')
  expect(html).toContain('data-talk-preview-text=""')
  expect(html).toContain('line-clamp-2')
  expect(html).toContain('I checked the CI run and the build is green.')
  expect(html).toContain('aria-label="Expand talk composer"')
  expect(html).toContain('aria-expanded="false"')
  expect(html).toContain('data-slot="waveform"')
  expect(html).toContain('h-3.5 w-full')

  // DOM order: expand chevron (top-left) → mini orb (left) → status → preview text → bottom waveform strip.
  const order = [
    'aria-label="Expand talk composer"',
    'aria-label="Stop talking"',
    'data-talk-status=""',
    'data-talk-preview-text=""',
    'data-slot="waveform"',
  ]
  const idxs = order.map((s) => html.indexOf(s))
  for (const [i, idx] of idxs.entries()) expect(idx, order[i]).toBeGreaterThan(0)
  expect([...idxs].sort((a, b) => a - b)).toEqual(idxs)
})
