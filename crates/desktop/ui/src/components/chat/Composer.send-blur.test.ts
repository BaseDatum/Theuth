// Mobile keyboard dismissal on send: in the touch layout (phone, or iPad without a hardware keyboard),
// sending from the composer blurs the textarea once the gesture resolves to a send/queue/interrupt/fork
// (never on pointerdown, so hold and drag-up gestures stay intact), and desktop keeps focus in the composer.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { _resetHardwareKeyboardForTest, initHardwareKeyboard } from '@/lib/mobile'
import { queryKeys } from '@/lib/rpc'
import type * as Rpc from '@/lib/rpc'
import { CANCEL_X_PX, DRAG_UP_PX, HOLD_MS } from '@/lib/send-gesture'
import { resetViewportWrites, SETTLE_MS, trackViewport } from '@/lib/viewport'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => {
  const calls = {
    send_input: vi.fn(),
    steer: vi.fn(),
    cancel: vi.fn(),
    new_session: vi.fn(),
    create_session: vi.fn(),
    fork_stream_send: vi.fn(),
    list_models: vi.fn(),
    list_sessions: vi.fn(),
  }
  const rest = new Map<string, Mock>()
  const api = new Proxy(calls as Record<string, Mock>, {
    get: (t, k: string) => {
      if (k in t) return t[k]
      if (!rest.has(k)) rest.set(k, vi.fn(async () => (k.startsWith('list_') ? [] : null)))
      return rest.get(k)
    },
  })
  return {
    calls,
    api,
    navigate: vi.fn(),
    desktop: false,
    ios: false,
    hwConnected: null as boolean | null,
  }
})

const api = h0.calls
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn().mockResolvedValue(1) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => h0.navigate,
  useRouterState: () => '/',
}))
vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }),
}))
vi.mock('@/lib/speech', async (original) => ({
  ...(await original<object>()),
  useVoice: () => false,
  release: async () => undefined,
}))
vi.mock('@/lib/platform', async (original) => {
  const actual = await original<typeof import('@/lib/platform')>()
  return {
    ...actual,
    isDesktop: () => h0.desktop,
    isIos: () => h0.ios,
  }
})
vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<object>()),
  hardwareKeyboardConnected: () =>
    h0.hwConnected === null ? new Promise<boolean>(() => {}) : Promise.resolve(h0.hwConnected),
  onHardwareKeyboard: async () => () => {},
}))

window.HTMLElement.prototype.scrollIntoView = () => {}

const SESSION = 'chat-send-blur'
const roots: Root[] = []
const hosts: HTMLElement[] = []

let mobileMatch = false
let coarseMatch = false

function setMedia(opts: { mobile?: boolean; coarse?: boolean }) {
  mobileMatch = opts.mobile ?? false
  coarseMatch = opts.coarse ?? false
  const mql = (query: string) => ({
    media: query,
    matches: query.includes('pointer: coarse')
      ? coarseMatch
      : query.includes('max-width: 767px')
        ? mobileMatch
        : false,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
  })
  window.matchMedia = mql as unknown as typeof window.matchMedia
}

const sessionRow = (id: string, extra: Partial<SessionSummary> = {}): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    created_at: '2026-12-25T09:00:00Z',
    updated_at: '2026-12-25T09:05:00Z',
    title: 'Mobile chat',
    tags: [],
    model: 'claude-sonnet-4',
    parent: null,
    name: null,
    effort: null,
    agent: null,
    cwd: null,
    pinned: false,
    archived: false,
    project: null,
    notebook: null,
    retention: 'durable',
    running: false,
    owner: '',
    epoch: 1,
    memory: 'log',
    here: true,
    observed: null,
    desk: null,
    ...extra,
  })

async function mount(node: ReactNode, rows: SessionSummary[] = [sessionRow(SESSION)]) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  qc.setQueryData(queryKeys.sessions, rows)
  api.list_sessions.mockResolvedValue(rows)
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  roots.push(root)
  hosts.push(host)
  await act(async () =>
    root.render(h(QueryClientProvider, { client: qc }, h(SidebarProvider, null, h(TooltipProvider, null, node)))),
  )
  return host
}

function sendBtn(host: HTMLElement): HTMLButtonElement {
  const btn = host.querySelector<HTMLButtonElement>('[data-send-gesture]')
  if (!btn) throw new Error('Expected [data-send-gesture] button to exist')
  btn.setPointerCapture = () => {}
  btn.hasPointerCapture = () => false
  btn.releasePointerCapture = () => {}
  return btn
}

function ptr(type: string, x: number, y: number) {
  return new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y })
}

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  h0.desktop = false
  h0.ios = false
  h0.hwConnected = null
  _resetHardwareKeyboardForTest()
  setMedia({ mobile: false, coarse: false })
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [SESSION]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: false }, 'replace')
  for (const f of Object.values(api)) f.mockReset().mockResolvedValue(null)
  api.list_models.mockResolvedValue([])
  api.send_input.mockResolvedValue(SESSION)
  api.new_session.mockResolvedValue('s-new')
  api.fork_stream_send.mockResolvedValue('stream-1')
  h0.navigate.mockReset().mockResolvedValue(undefined)
  useConnection.setState({
    state: 'open',
    discovery: { phase: 'ready', capabilities: null, document: null, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
  for (const r of roots.splice(0)) act(() => r.unmount())
  for (const el of hosts.splice(0)) el.remove()
  document.body.innerHTML = ''
  _resetHardwareKeyboardForTest()
  setMedia({ mobile: false, coarse: false })
})

test('touch layout (phone): tapping Send blurs the textarea after pointerup, not on pointerdown', async () => {
  setMedia({ mobile: true, coarse: true })
  useDrafts.getState().setText(SESSION, 'hello mobile')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
  })
  // Never blur on pointerdown: the gesture has not resolved yet.
  expect(document.activeElement).toBe(ta)
  expect(api.send_input).not.toHaveBeenCalled()

  await act(async () => {
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(api.send_input.mock.calls[0]![1]).toBe('hello mobile')
  expect(document.activeElement).not.toBe(ta)
})

test('touch layout (iPad without hardware keyboard): tapping Send blurs the textarea', async () => {
  h0.ios = true
  h0.hwConnected = false
  setMedia({ mobile: false, coarse: true })
  initHardwareKeyboard()
  await act(async () => {
    await Promise.resolve()
  })

  useDrafts.getState().setText(SESSION, 'ipad touch')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(document.activeElement).not.toBe(ta)
})

test('iPad with hardware keyboard attached: sending keeps focus in the textarea', async () => {
  h0.ios = true
  h0.hwConnected = true
  setMedia({ mobile: false, coarse: true })
  initHardwareKeyboard()
  await act(async () => {
    await Promise.resolve()
  })

  useDrafts.getState().setText(SESSION, 'ipad hw kb')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(document.activeElement).toBe(ta)
})

test('desktop layout: sending via button or Enter keeps focus in the textarea', async () => {
  setMedia({ mobile: false, coarse: false })
  useDrafts.getState().setText(SESSION, 'hello desktop')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(document.activeElement).toBe(ta)

  await act(async () => useDrafts.getState().setText(SESSION, 'enter desktop'))
  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(api.send_input).toHaveBeenCalledTimes(2)
  expect(document.activeElement).toBe(ta)
})

test('desktop shell in a narrow window (< 768 px): keeps focus in the textarea on send', async () => {
  h0.desktop = true
  setMedia({ mobile: true, coarse: false })
  useDrafts.getState().setText(SESSION, 'narrow desktop window')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(document.activeElement).toBe(ta)
})

test('touch layout with Return-to-send (narrow fine-pointer web): Enter sends and blurs the textarea', async () => {
  setMedia({ mobile: true, coarse: false })
  useDrafts.getState().setText(SESSION, 'enter mobile web')
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const ta = host.querySelector('textarea')!

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(api.send_input.mock.calls[0]![1]).toBe('enter mobile web')
  expect(document.activeElement).not.toBe(ta)
})

test('touch layout: hold-to-interrupt and hold-drag-up-for-new-stream keep focus until release, cancel does not blur', async () => {
  vi.useFakeTimers()
  setMedia({ mobile: true, coarse: true })
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: true }, 'replace')
  useDrafts.getState().setText(SESSION, 'steer or fork')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'log', running: true }),
  ])
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  // 1. Hold + drag sideways (cancel): never blurs.
  await act(async () => ta.focus())
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
  })
  expect(document.activeElement).toBe(ta)
  expect(document.body.textContent).toContain('Release to interrupt')

  await act(async () => {
    btn.dispatchEvent(ptr('pointermove', 200 - CANCEL_X_PX - 10, 300))
    btn.dispatchEvent(ptr('pointerup', 200 - CANCEL_X_PX - 10, 300))
  })
  expect(api.steer).not.toHaveBeenCalled()
  expect(api.cancel).not.toHaveBeenCalled()
  expect(document.activeElement).toBe(ta)

  // 2. Hold + release (interrupt): stays focused during hold, blurs on release.
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
  })
  expect(document.activeElement).toBe(ta)
  await act(async () => {
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.cancel).toHaveBeenCalledWith(SESSION, null, 'input')
  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(document.activeElement).not.toBe(ta)

  // Wait out the 1400 ms send-mark animation so running SendGestureButton returns.
  await act(async () => {
    vi.advanceTimersByTime(1500)
  })

  // 3. Hold + drag up + release (new stream): stays focused while dragging, blurs on release.
  await act(async () => {
    useDrafts.getState().setText(SESSION, 'fork this')
    ta.focus()
  })
  expect(document.activeElement).toBe(ta)
  const btn2 = sendBtn(host)
  await act(async () => {
    btn2.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
    btn2.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 5))
  })
  expect(document.body.textContent).toContain('Release for new stream')
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn2.dispatchEvent(ptr('pointerup', 200, 300 - DRAG_UP_PX - 5))
  })
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'fork this', null)
  expect(document.activeElement).not.toBe(ta)
})

test('touch layout: new-chat composer (session=null) blurs on send', async () => {
  setMedia({ mobile: true, coarse: true })
  useDrafts.getState().setText('', 'first message')
  const host = await mount(h(Composer, { session: null, pane: null }))
  const ta = host.querySelector('textarea')!
  const btn = sendBtn(host)

  await act(async () => ta.focus())
  expect(document.activeElement).toBe(ta)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(api.send_input.mock.calls[0]!.slice(0, 2)).toEqual(['s-new', 'first message'])
  expect(document.activeElement).not.toBe(ta)
})

test('touch layout: after blur on send, --visible-band returns to full height and clears data-keyboard-open', async () => {
  vi.useFakeTimers()
  setMedia({ mobile: true, coarse: true })

  const vvTarget = document.createElement('div')
  let vvHeight = 844
  Object.defineProperty(vvTarget, 'height', { configurable: true, get: () => vvHeight })
  const origInnerHeight = Object.getOwnPropertyDescriptor(window, 'innerHeight')
  const origInnerWidth = Object.getOwnPropertyDescriptor(window, 'innerWidth')
  const origVV = Object.getOwnPropertyDescriptor(window, 'visualViewport')
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 })
  Object.defineProperty(window, 'innerHeight', { configurable: true, value: 844 })
  Object.defineProperty(window, 'visualViewport', { configurable: true, value: vvTarget })
  window.scrollTo = vi.fn()
  resetViewportWrites()

  const stopTracking = trackViewport()
  try {
    useDrafts.getState().setText(SESSION, 'glass drop check')
    const host = await mount(h(Composer, { session: SESSION, pane: null }))
    const ta = host.querySelector('textarea')!
    const btn = sendBtn(host)

    // Keyboard opens while textarea is focused.
    await act(async () => {
      ta.focus()
      vvHeight = 508
      vvTarget.dispatchEvent(new Event('resize'))
      vi.advanceTimersByTime(SETTLE_MS + 20)
    })
    expect(document.documentElement.style.getPropertyValue('--visible-band')).toBe('508px')
    expect(document.documentElement.hasAttribute('data-keyboard-open')).toBe(true)

    // Send blurs textarea; even if WebKit leaves visualViewport short momentarily, band returns to 844px.
    await act(async () => {
      btn.dispatchEvent(ptr('pointerdown', 200, 300))
      btn.dispatchEvent(ptr('pointerup', 200, 300))
      vi.advanceTimersByTime(SETTLE_MS + 20)
    })
    expect(document.activeElement).not.toBe(ta)
    expect(document.documentElement.style.getPropertyValue('--visible-band')).toBe('844px')
    expect(document.documentElement.hasAttribute('data-keyboard-open')).toBe(false)
  } finally {
    stopTracking()
    if (origInnerHeight) Object.defineProperty(window, 'innerHeight', origInnerHeight)
    if (origInnerWidth) Object.defineProperty(window, 'innerWidth', origInnerWidth)
    if (origVV) Object.defineProperty(window, 'visualViewport', origVV)
    else Reflect.deleteProperty(window, 'visualViewport')
    document.documentElement.style.removeProperty('--visible-band')
    document.documentElement.removeAttribute('data-keyboard-open')
    resetViewportWrites()
  }
})
