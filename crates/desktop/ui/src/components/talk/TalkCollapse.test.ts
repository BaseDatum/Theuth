import '@/components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { NO_SUBTITLES, OFF, orbState, phaseLine, orbHint } from '@/lib/talk'
import { COMPOSER_COLLAPSED_KEY, useTalkSettings } from '@/lib/talk-settings'
import type { State } from '@/rpc/bindings/method.talk.output'
import {
  TalkCollapsedBar,
  TalkColumn,
  type TalkSessionView,
  isTalkCollapsible,
  talkAriaLabel,
  talkOrbAction,
} from './TalkColumn'

vi.mock('@/components/orbs/orb-16', () => ({
  Orb16: () => null,
}))

const storage = new Map<string, string>()

beforeEach(() => {
  storage.clear()
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => {
      storage.set(k, v)
    },
    removeItem: (k: string) => {
      storage.delete(k)
    },
    clear: () => storage.clear(),
  })
  useTalkSettings.setState({ composerCollapsed: false })
})

let root: Root | undefined
let host: HTMLDivElement | undefined

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount())
    root = undefined
  }
  host?.remove()
  host = undefined
  vi.unstubAllGlobals()
})

function makeView(opts: {
  phase?: 'off' | 'starting' | 'on' | 'stopping'
  state?: State
  agentSub?: string
  userSub?: string
  caption?: string | null
  session?: string | null
  onAction?: (action: 'start' | 'stop' | 'noop') => void
}): TalkSessionView {
  const phase = opts.phase ?? 'on'
  const state = opts.state ?? 'listening'
  const session = opts.session === undefined ? 's1' : opts.session
  const here = phase !== 'off' && session !== null
  const elsewhere = false
  const connecting = here && phase === 'starting'
  const agentSub = opts.agentSub ?? ''
  const userSub = opts.userSub ?? ''
  const toggle = vi.fn(() => {
    const actKind = talkOrbAction(here, elsewhere, phase, session)
    opts.onAction?.(actKind)
  })
  return {
    talk: { ...OFF, phase, id: here ? 't1' : null, session, state, subs: { ...NO_SUBTITLES, agent: agentSub, user: userSub } },
    here,
    elsewhere,
    otherTitle: undefined,
    state,
    orb: orbState(state),
    wave: state === 'thinking' || state === 'speaking' ? state : state === 'listening' ? 'listening' : 'idle',
    source: null,
    phase: connecting ? 'Connecting…' : here ? phaseLine(state, false, agentSub !== '') : '',
    hint: connecting ? null : orbHint(state),
    label: talkAriaLabel(here, elsewhere, undefined, phase),
    agentSub,
    userSub,
    caption: opts.caption ?? null,
    toggle,
    stop: vi.fn(),
  }
}

function PhoneTalkHarness({ view, isMobile = true, ios = false, ipad = false, desktop = false }: { view: TalkSessionView; isMobile?: boolean; ios?: boolean; ipad?: boolean; desktop?: boolean }) {
  const collapsed = useTalkSettings((s) => s.composerCollapsed)
  const setCollapsed = useTalkSettings((s) => s.setComposerCollapsed)
  const canCollapse = isTalkCollapsible(isMobile, ios, ipad, desktop)
  if (canCollapse && collapsed) {
    return h(TalkCollapsedBar, { view, onExpand: () => setCollapsed(false) })
  }
  return h(TalkColumn, { view, compact: true, onCollapse: canCollapse ? () => setCollapsed(true) : undefined })
}

async function mount(node: ReturnType<typeof h>) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  await act(async () => root!.render(node))
  return host
}

describe('Talk-mode phone collapse interactions', () => {
  test('collapsing persists to localStorage and expanding via chevron or preview restores TalkColumn', async () => {
    const view = makeView({ state: 'listening', userSub: 'Remind me about the deployment checklist' })
    const el = await mount(h(PhoneTalkHarness, { view }))

    // Expanded initially with collapse chevron.
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).toBeNull()
    const collapseBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Collapse talk composer"]')
    expect(collapseBtn).not.toBeNull()
    expect(collapseBtn!.getAttribute('aria-expanded')).toBe('true')

    // Click collapse chevron -> compact bar + persisted pref.
    await act(async () => collapseBtn!.click())
    expect(el.querySelector('[data-talk-column]')).toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).not.toBeNull()
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('true')
    expect(el.querySelector('[data-talk-status]')?.textContent).toContain('Listening')
    expect(el.querySelector('[data-talk-preview-text]')?.textContent).toBe('Remind me about the deployment checklist')

    // Expand via chevron button.
    const expandBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Expand talk composer"]')
    expect(expandBtn).not.toBeNull()
    expect(expandBtn!.getAttribute('aria-expanded')).toBe('false')
    await act(async () => expandBtn!.click())
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).toBeNull()
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('false')

    // Collapse again, then expand by tapping the preview area.
    await act(async () => el.querySelector<HTMLButtonElement>('button[aria-label="Collapse talk composer"]')!.click())
    expect(el.querySelector('[data-talk-collapsed]')).not.toBeNull()
    await act(async () => el.querySelector<HTMLElement>('[data-talk-preview]')!.click())
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('false')
  })

  test('tapping the mini orb in collapsed mode fires talkOrbAction semantics without expanding', async () => {
    const actions: Array<'start' | 'stop' | 'noop'> = []
    const onExpand = vi.fn()

    // Active listening/speaking talk: orb tap -> stop.
    const activeView = makeView({ phase: 'on', state: 'listening', userSub: 'Testing orb tap', onAction: (a) => actions.push(a) })
    const el = await mount(h(TalkCollapsedBar, { view: activeView, onExpand }))
    const orbBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Stop talking"]')
    expect(orbBtn).not.toBeNull()
    await act(async () => orbBtn!.click())
    expect(activeView.toggle).toHaveBeenCalledTimes(1)
    expect(actions).toEqual(['stop'])
    expect(onExpand).not.toHaveBeenCalled()

    // Connecting (`starting`): orb tap -> noop (never accidentally hangs up).
    actions.length = 0
    const connectingView = makeView({ phase: 'starting', state: 'idle', onAction: (a) => actions.push(a) })
    await act(async () => root!.render(h(TalkCollapsedBar, { view: connectingView, onExpand })))
    expect(el.querySelector('[data-talk-status]')?.textContent).toContain('Connecting…')
    const connectingOrb = el.querySelector<HTMLButtonElement>('button[aria-label="Connecting…"]')
    expect(connectingOrb).not.toBeNull()
    await act(async () => connectingOrb!.click())
    expect(connectingView.toggle).toHaveBeenCalledTimes(1)
    expect(actions).toEqual(['noop'])
    expect(onExpand).not.toHaveBeenCalled()

    // Idle (`off`): orb tap -> start.
    actions.length = 0
    const idleView = makeView({ phase: 'off', state: 'idle', onAction: (a) => actions.push(a) })
    await act(async () => root!.render(h(TalkCollapsedBar, { view: idleView, onExpand })))
    const startOrb = el.querySelector<HTMLButtonElement>('button[aria-label="Start talking"]')
    expect(startOrb).not.toBeNull()
    await act(async () => startOrb!.click())
    expect(idleView.toggle).toHaveBeenCalledTimes(1)
    expect(actions).toEqual(['start'])
    expect(onExpand).not.toHaveBeenCalled()
  })

  test('tablet and desktop never render collapse control or collapsed bar even if persisted pref is true', async () => {
    useTalkSettings.getState().setComposerCollapsed(true)
    const view = makeView({ state: 'thinking' })

    // Desktop (wide and narrow window)
    const el = await mount(h(PhoneTalkHarness, { view, isMobile: false, ios: false, ipad: false, desktop: true }))
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).toBeNull()
    expect(el.querySelector('[data-talk-collapse]')).toBeNull()

    await act(async () => root!.render(h(PhoneTalkHarness, { view, isMobile: true, ios: false, ipad: false, desktop: true })))
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).toBeNull()
    expect(el.querySelector('[data-talk-collapse]')).toBeNull()

    // iPad (data-container="ios" + iPad)
    await act(async () => root!.render(h(PhoneTalkHarness, { view, isMobile: false, ios: true, ipad: true })))
    expect(el.querySelector('[data-talk-column]')).not.toBeNull()
    expect(el.querySelector('[data-talk-collapsed]')).toBeNull()
    expect(el.querySelector('[data-talk-collapse]')).toBeNull()
  })

  test('persisted collapsed state restores across fresh module load', async () => {
    storage.set(COMPOSER_COLLAPSED_KEY, 'true')
    vi.resetModules()
    const fresh = await import('@/lib/talk-settings')
    expect(fresh.useTalkSettings.getState().composerCollapsed).toBe(true)
  })
})
