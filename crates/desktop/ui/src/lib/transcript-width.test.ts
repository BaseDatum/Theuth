import '../components/settings/test-dom'
import { readFileSync } from 'node:fs'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useSessions } from '@/store/sessions'
import { canShowWideToggle, ComposerRow } from '../components/chat/LiveSession'
import { Transcript } from '../components/chat/Transcript'
import { TRANSCRIPT_MAX_WIDTH, TRANSCRIPT_WIDE_MAX_WIDTH, useTranscriptWidth } from './transcript-width'

const apiMock = vi.hoisted(
  () =>
    new Proxy(
      {},
      {
        get: () => vi.fn(async () => null),
      },
    ),
)
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => apiMock }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), useRouterState: () => '/' }))

let root: Root | null = null
let host: HTMLDivElement | null = null

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount())
    root = null
  }
  host?.remove()
  host = null
  localStorage.clear()
  useTranscriptWidth.setState({ by: {} })
  useSessions.getState().unload()
  vi.restoreAllMocks()
})

test('defaults to false per session, exports width constants, and persists setWide/toggle under ui.transcript-wide', () => {
  expect(TRANSCRIPT_MAX_WIDTH).toBe(768)
  expect(TRANSCRIPT_WIDE_MAX_WIDTH).toBe(1229)
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)

  useTranscriptWidth.getState().setWide('sess-a', true)
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(true)
  expect(localStorage.getItem('ui.transcript-wide')).toBe(JSON.stringify({ 'sess-a': true }))

  useTranscriptWidth.getState().toggle('sess-a')
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)
  expect(localStorage.getItem('ui.transcript-wide')).toBe(JSON.stringify({}))

  useTranscriptWidth.getState().toggle('sess-a')
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(true)
  expect(localStorage.getItem('ui.transcript-wide')).toBe(JSON.stringify({ 'sess-a': true }))
})

test('two different session ids hold independent wide settings and toggling one does not change the other', () => {
  const store = useTranscriptWidth.getState()
  expect(store.isWide('sess-1')).toBe(false)
  expect(store.isWide('sess-2')).toBe(false)

  store.toggle('sess-1')
  expect(useTranscriptWidth.getState().isWide('sess-1')).toBe(true)
  expect(useTranscriptWidth.getState().isWide('sess-2')).toBe(false)
  expect(JSON.parse(localStorage.getItem('ui.transcript-wide') ?? '{}')).toEqual({ 'sess-1': true })

  useTranscriptWidth.getState().toggle('sess-2')
  expect(useTranscriptWidth.getState().isWide('sess-1')).toBe(true)
  expect(useTranscriptWidth.getState().isWide('sess-2')).toBe(true)
  expect(JSON.parse(localStorage.getItem('ui.transcript-wide') ?? '{}')).toEqual({ 'sess-1': true, 'sess-2': true })

  useTranscriptWidth.getState().toggle('sess-1')
  expect(useTranscriptWidth.getState().isWide('sess-1')).toBe(false)
  expect(useTranscriptWidth.getState().isWide('sess-2')).toBe(true)
  expect(JSON.parse(localStorage.getItem('ui.transcript-wide') ?? '{}')).toEqual({ 'sess-2': true })
})

test('hydrates persisted per-session map from localStorage on load and tolerates write errors', async () => {
  localStorage.setItem('ui.transcript-wide', JSON.stringify({ 'sess-wide': true, 'sess-narrow': false, 'sess-bad': 'yes' }))
  vi.resetModules()
  const mod = await import('./transcript-width')
  expect(mod.useTranscriptWidth.getState().isWide('sess-wide')).toBe(true)
  expect(mod.useTranscriptWidth.getState().isWide('sess-narrow')).toBe(false)
  expect(mod.useTranscriptWidth.getState().isWide('sess-bad')).toBe(false)
  expect(mod.useTranscriptWidth.getState().isWide('sess-other')).toBe(false)

  vi.spyOn(localStorage, 'setItem').mockImplementation(() => {
    throw new Error('QuotaExceededError')
  })
  expect(() => mod.useTranscriptWidth.getState().setWide('sess-wide', false)).not.toThrow()
  expect(mod.useTranscriptWidth.getState().isWide('sess-wide')).toBe(false)
})

test('ignores legacy global boolean persisted value on load and overwrites with per-session map on toggle', async () => {
  localStorage.setItem('ui.transcript-wide', 'true')
  vi.resetModules()
  const mod = await import('./transcript-width')
  expect(mod.useTranscriptWidth.getState().by).toEqual({})
  expect(mod.useTranscriptWidth.getState().isWide('sess-a')).toBe(false)
  expect(mod.useTranscriptWidth.getState().isWide('sess-b')).toBe(false)

  mod.useTranscriptWidth.getState().toggle('sess-a')
  expect(mod.useTranscriptWidth.getState().isWide('sess-a')).toBe(true)
  expect(mod.useTranscriptWidth.getState().isWide('sess-b')).toBe(false)
  expect(localStorage.getItem('ui.transcript-wide')).toBe(JSON.stringify({ 'sess-a': true }))
})

test('syncs per-session wide state from cross-window storage events and ignores unrelated or legacy values', () => {
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)
  expect(useTranscriptWidth.getState().isWide('sess-b')).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'other.key', newValue: JSON.stringify({ 'sess-a': true }) }))
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: 'true' }))
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: JSON.stringify({ 'sess-a': true }) }))
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(true)
  expect(useTranscriptWidth.getState().isWide('sess-b')).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: JSON.stringify({ 'sess-b': true }) }))
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)
  expect(useTranscriptWidth.getState().isWide('sess-b')).toBe(true)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: null }))
  expect(useTranscriptWidth.getState().isWide('sess-a')).toBe(false)
  expect(useTranscriptWidth.getState().isWide('sess-b')).toBe(false)
})

test('canShowWideToggle requires both pane width > 800 and a left gutter >= 48 px beside the 768 px composer', () => {
  expect(canShowWideToggle(0)).toBe(false)
  expect(canShowWideToggle(768)).toBe(false)
  expect(canShowWideToggle(800)).toBe(false)
  // Pane > 800, but left gutter ((820 - 768) / 2 = 26 px) would crowd/overlap the composer.
  expect(canShowWideToggle(820)).toBe(false)
  expect(canShowWideToggle(863)).toBe(false)
  // Left gutter = (864 - 768) / 2 = 48 px: 12 px (left-3) + 24 px (size-6) + 12 px clearance.
  expect(canShowWideToggle(864)).toBe(true)
  expect(canShowWideToggle(1200)).toBe(true)
})

test('ComposerRow hides the wide toggle when the left gutter is too narrow and reveals it on resize', async () => {
  let width = 820
  const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientWidth')
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => width })
  const callbacks: ResizeObserverCallback[] = []
  const origRO = globalThis.ResizeObserver
  globalThis.ResizeObserver = class {
    constructor(cb: ResizeObserverCallback) {
      callbacks.push(cb)
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  try {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    await act(async () => {
      root!.render(
        h(
          TooltipProvider,
          null,
          h(ComposerRow, { session: 'sess-resize', children: h('div', { 'data-composer': '' }) }),
        ),
      )
    })

    expect(host.querySelector('button[aria-pressed]')).toBeNull()

    // Widen the pane past the gutter threshold and trigger ResizeObserver.
    width = 864
    await act(async () => {
      for (const cb of callbacks) cb([], {} as ResizeObserver)
    })
    const btn = host.querySelector<HTMLButtonElement>('button[aria-pressed]')
    expect(btn).not.toBeNull()
    expect(btn!.getAttribute('aria-label')).toBe('Wide layout')

    // Narrow again: button hides so it never overlaps the composer.
    width = 840
    await act(async () => {
      for (const cb of callbacks) cb([], {} as ResizeObserver)
    })
    expect(host.querySelector('button[aria-pressed]')).toBeNull()
  } finally {
    globalThis.ResizeObserver = origRO
    if (desc) Object.defineProperty(HTMLElement.prototype, 'clientWidth', desc)
    else delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth
  }
})

test('Chat panes share wide layout for the same session via ComposerRow and stay independent across different sessions', async () => {
  // Give every container a clientWidth >= 864 so the wide toggle button renders in jsdom.
  const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientWidth')
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 1200 })
  try {
    useSessions.getState().ensure('sess-a')
    useSessions.getState().ensure('sess-b')
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const paneTree = (id: string, session: string) =>
      h(
        'div',
        { 'data-pane': id },
        h('div', { 'data-transcript-wrap': '' }, h(Transcript, { session }) as ReactNode),
        h(ComposerRow, { session, children: h('div', { 'data-composer': '' }) }),
      )
    await act(async () => {
      root!.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(
            TooltipProvider,
            null,
            paneTree('a1', 'sess-a'),
            paneTree('a2', 'sess-a'),
            paneTree('b1', 'sess-b'),
          ),
        ),
      )
    })

    const pane = (id: string) => host!.querySelector<HTMLElement>(`[data-pane="${id}"]`)!
    const btn = (id: string) => pane(id).querySelector<HTMLButtonElement>('button[aria-pressed]')!
    const isWideCol = (id: string) => pane(id).innerHTML.includes('md:max-w-[1229px]')

    // Button lives beside the composer, not inside Transcript.
    expect(pane('a1').querySelector('[data-transcript-wrap] button[aria-pressed]')).toBeNull()
    expect(btn('a1').getAttribute('aria-pressed')).toBe('false')
    expect(btn('a2').getAttribute('aria-pressed')).toBe('false')
    expect(btn('b1').getAttribute('aria-pressed')).toBe('false')
    expect(isWideCol('a1')).toBe(false)
    expect(isWideCol('a2')).toBe(false)
    expect(isWideCol('b1')).toBe(false)

    // Toggling pane a1 updates both panes showing sess-a, leaving sess-b narrow.
    await act(async () => {
      btn('a1').click()
    })
    expect(btn('a1').getAttribute('aria-pressed')).toBe('true')
    expect(btn('a2').getAttribute('aria-pressed')).toBe('true')
    expect(btn('b1').getAttribute('aria-pressed')).toBe('false')
    expect(isWideCol('a1')).toBe(true)
    expect(isWideCol('a2')).toBe(true)
    expect(isWideCol('b1')).toBe(false)

    // Toggling pane b1 widens sess-b without affecting sess-a.
    await act(async () => {
      btn('b1').click()
    })
    expect(btn('a1').getAttribute('aria-pressed')).toBe('true')
    expect(btn('a2').getAttribute('aria-pressed')).toBe('true')
    expect(btn('b1').getAttribute('aria-pressed')).toBe('true')
    expect(isWideCol('b1')).toBe(true)
  } finally {
    if (desc) Object.defineProperty(HTMLElement.prototype, 'clientWidth', desc)
    else delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth
  }
})

test('Transcript emits wide column class, Composer keeps its 768 px cap, and wide toggle lives in LiveSession beside the composer', () => {
  const transcript = readFileSync(new URL('../components/chat/Transcript.tsx', import.meta.url), 'utf8')
  const composer = readFileSync(new URL('../components/chat/Composer.tsx', import.meta.url), 'utf8')
  const liveSession = readFileSync(new URL('../components/chat/LiveSession.tsx', import.meta.url), 'utf8')
  expect(transcript).toContain('md:max-w-[1229px]')
  expect(transcript).toContain('md:max-w-[768px]')
  expect(transcript).not.toContain('FoldHorizontal')
  expect(transcript).not.toContain('UnfoldHorizontal')
  expect(composer).toContain('max-w-[768px]')
  expect(composer).not.toContain('1229')
  expect(liveSession).toContain('<ComposerRow session={session}>')
  expect(liveSession).toContain('FoldHorizontal')
  expect(liveSession).toContain('UnfoldHorizontal')
})
