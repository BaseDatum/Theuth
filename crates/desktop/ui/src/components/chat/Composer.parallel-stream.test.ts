import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { haptics } from '@/lib/haptics'
import { queryKeys } from '@/lib/rpc'
import type * as Rpc from '@/lib/rpc'
import { CANCEL_X_PX, DRAG_UP_PX, HOLD_MS } from '@/lib/send-gesture'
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
  return { calls, api, navigate: vi.fn() }
})
const api = h0.calls
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn().mockResolvedValue(1) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => h0.navigate, useRouterState: () => '/' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const SESSION = 'chat-log-1'
const roots: Root[] = []
const hosts: HTMLElement[] = []

const sessionRow = (id: string, extra: Partial<SessionSummary> = {}): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    created_at: '2026-12-16T01:00:00Z',
    updated_at: '2026-12-16T01:05:00Z',
    title: 'Main chat',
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
    running: true,
    owner: '',
    epoch: 1,
    memory: 'log',
    here: true,
    observed: null,
    desk: null,
    ...extra,
  })

async function mount(node: ReactNode, rows: SessionSummary[]) {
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

function ptr(type: string, x: number, y: number, extra: Partial<MouseEventInit> = {}) {
  return new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y, ...extra })
}

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  Object.defineProperty(navigator, 'platform', { configurable: true, value: 'MacIntel' })
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [SESSION]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: true }, 'replace')
  for (const f of Object.values(api)) f.mockReset().mockResolvedValue(null)
  api.list_models.mockResolvedValue([])
  api.fork_stream_send.mockResolvedValue('stream-s1')
  api.send_input.mockResolvedValue(SESSION)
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
  if (origPlatform) Object.defineProperty(navigator, 'platform', origPlatform)
})

test('separate parallel-stream button is removed; one send gesture button carries chord aria-description', async () => {
  useDrafts.getState().setText(SESSION, 'check staging deploy')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])

  expect(host.querySelector('[data-parallel-stream-send]')).toBeNull()
  expect(host.querySelector('[data-parallel-stream-wrap]')).toBeNull()

  const btn = sendBtn(host)
  expect(btn.getAttribute('aria-label')).toBeTruthy()
  const desc = btn.getAttribute('aria-description') ?? ''
  expect(desc).toContain('⏎')
  expect(desc).toContain('⌘⏎')
  expect(desc).toContain('⌥⏎')
})

test('while running: tap queues via api.steer without cancelling or forking', async () => {
  vi.useFakeTimers()
  useDrafts.getState().setText(SESSION, 'queued follow-up')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])
  const btn = sendBtn(host)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(100)
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })

  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(api.steer.mock.calls[0]![1]).toBe('queued follow-up')
  expect(api.cancel).not.toHaveBeenCalled()
  expect(api.fork_stream_send).not.toHaveBeenCalled()
})

test('while running: hold (400 ms) and release interrupts via api.cancel + api.steer', async () => {
  vi.useFakeTimers()
  const tickSpy = vi.spyOn(haptics, 'tick').mockImplementation(() => {})
  useDrafts.getState().setText(SESSION, 'stop and pivot')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])
  const btn = sendBtn(host)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
  })

  expect(tickSpy).toHaveBeenCalledTimes(1)
  expect(document.body.textContent).toContain('Release to interrupt')
  expect(document.body.textContent).toContain('New stream')

  await act(async () => {
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })

  expect(api.cancel).toHaveBeenCalledWith(SESSION, null, 'input')
  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(api.steer.mock.calls[0]![1]).toBe('stop and pivot')
  expect(api.fork_stream_send).not.toHaveBeenCalled()
})

test('while running: hold + drag up past threshold forks a new parallel stream', async () => {
  vi.useFakeTimers()
  const tickSpy = vi.spyOn(haptics, 'tick').mockImplementation(() => {})
  useDrafts.getState().setText(SESSION, 'check staging deploy')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])
  const btn = sendBtn(host)

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
    btn.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 4))
  })

  // Light haptic on hold and again on crossing the drag-up threshold
  expect(tickSpy).toHaveBeenCalledTimes(2)
  expect(document.body.textContent).toContain('Release for new stream')
  expect(document.querySelector('[data-send-stream-target]')?.getAttribute('data-armed')).toBe('true')

  await act(async () => {
    btn.dispatchEvent(ptr('pointerup', 200, 300 - DRAG_UP_PX - 4))
  })

  expect(api.fork_stream_send).toHaveBeenCalledTimes(1)
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'check staging deploy', null)
  expect(api.steer).not.toHaveBeenCalled()
  expect(api.cancel).not.toHaveBeenCalled()
  expect(useDrafts.getState().by[SESSION]?.text ?? '').toBe('')
})

test('while running: dragging back down returns to interrupt; dragging sideways cancels', async () => {
  vi.useFakeTimers()
  useDrafts.getState().setText(SESSION, 'maybe fork')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])
  const btn = sendBtn(host)

  // Drag up, then sideways -> cancelled, nothing sent
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
    btn.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 5))
    btn.dispatchEvent(ptr('pointermove', 200 - CANCEL_X_PX - 5, 300 - DRAG_UP_PX - 5))
    btn.dispatchEvent(ptr('pointerup', 200 - CANCEL_X_PX - 5, 300 - DRAG_UP_PX - 5))
  })
  expect(api.fork_stream_send).not.toHaveBeenCalled()
  expect(api.steer).not.toHaveBeenCalled()
  expect(api.cancel).not.toHaveBeenCalled()
  expect(useDrafts.getState().by[SESSION]?.text).toBe('maybe fork')

  // Drag up, then back down below threshold -> interrupts
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
    btn.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 5))
    btn.dispatchEvent(ptr('pointermove', 200, 300 - 10))
  })
  expect(document.body.textContent).toContain('Release to interrupt')

  await act(async () => {
    btn.dispatchEvent(ptr('pointerup', 200, 300 - 10))
  })
  expect(api.cancel).toHaveBeenCalledWith(SESSION, null, 'input')
  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(api.fork_stream_send).not.toHaveBeenCalled()
})

test('refused sessions show disabled target with refusal reason on drag-up and releasing there does nothing', async () => {
  vi.useFakeTimers()
  const cases: [string, Partial<SessionSummary>, string][] = [
    ['Epochs', { memory: 'epochs' }, 'desk streams require log memory mode'],
    ['Fractal', { memory: 'endless' }, 'desk streams require log memory mode'],
    ['Private', { retention: 'private', memory: 'epochs' }, 'cannot fork stream from private session'],
    ['Nested stream', { kind: 'stream', stream_of: 'root-0', memory: 'log' }, 'streams cannot fork'],
  ]

  for (const [, overrides, expectedRefusal] of cases) {
    api.fork_stream_send.mockClear()
    api.steer.mockClear()
    api.cancel.mockClear()
    await act(async () => {
      useDrafts.getState().setText(SESSION, 'parallel question')
    })
    const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, overrides)])
    const btn = sendBtn(host)

    await act(async () => {
      btn.dispatchEvent(ptr('pointerdown', 200, 300))
      vi.advanceTimersByTime(HOLD_MS)
      btn.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 4))
    })

    const target = document.querySelector<HTMLElement>('[data-send-stream-target]')
    expect(target).not.toBeNull()
    expect(target?.getAttribute('data-refusal')).toBe(expectedRefusal)
    expect(document.body.textContent).toContain(expectedRefusal)

    await act(async () => {
      btn.dispatchEvent(ptr('pointerup', 200, 300 - DRAG_UP_PX - 4))
    })

    expect(api.fork_stream_send).not.toHaveBeenCalled()
    expect(api.steer).not.toHaveBeenCalled()
    expect(api.cancel).not.toHaveBeenCalled()
  }
})

test('when idle: tap sends via send_input; Log-mode hold+drag-up forks; Epochs hold does nothing extra', async () => {
  vi.useFakeTimers()
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: false }, 'replace')
  useDrafts.getState().setText(SESSION, 'hello idle')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'log', running: false }),
  ])

  expect(host.querySelector('[data-parallel-stream-send]')).toBeNull()
  const btn = sendBtn(host)
  expect(btn.getAttribute('aria-label')).toBe('Send')

  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    btn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(1)
  expect(api.send_input.mock.calls[0]![1]).toBe('hello idle')

  // Idle Log-mode: hold + drag up forks a new stream
  await act(async () => {
    useDrafts.getState().setText(SESSION, 'idle fork')
  })
  await act(async () => {
    btn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS)
    btn.dispatchEvent(ptr('pointermove', 200, 300 - DRAG_UP_PX - 4))
    btn.dispatchEvent(ptr('pointerup', 200, 300 - DRAG_UP_PX - 4))
  })
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'idle fork', null)

  // Idle Epochs: hold does nothing extra, release still sends normally
  const epochsHost = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'epochs', running: false }),
  ])
  await act(async () => {
    useDrafts.getState().setText(SESSION, 'idle epochs hold')
  })
  const epochsBtn = sendBtn(epochsHost)
  await act(async () => {
    epochsBtn.dispatchEvent(ptr('pointerdown', 200, 300))
    vi.advanceTimersByTime(HOLD_MS + 100)
  })
  expect(document.querySelector('[data-send-gesture-affordance]')).toBeNull()
  await act(async () => {
    epochsBtn.dispatchEvent(ptr('pointerup', 200, 300))
  })
  expect(api.send_input).toHaveBeenCalledTimes(2)
  expect(api.send_input.mock.calls[1]![1]).toBe('idle epochs hold')
})

test('keyboard chords still work while running: Enter queues, Mod+Enter interrupts, Alt+Enter forks', async () => {
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])
  const ta = host.querySelector('textarea')!

  // Alt+Enter forks
  await act(async () => useDrafts.getState().setText(SESSION, 'audit nginx config'))
  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', altKey: true, bubbles: true, cancelable: true }))
  })
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'audit nginx config', null)
  expect(api.steer).not.toHaveBeenCalled()

  // Enter queues
  await act(async () => useDrafts.getState().setText(SESSION, 'queue me'))
  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(api.steer.mock.calls[0]![1]).toBe('queue me')
  expect(api.cancel).not.toHaveBeenCalled()

  // Meta+Enter interrupts (macOS platform)
  await act(async () => useDrafts.getState().setText(SESSION, 'interrupt me'))
  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', metaKey: true, bubbles: true, cancelable: true }))
  })
  expect(api.cancel).toHaveBeenCalledWith(SESSION, null, 'input')
  expect(api.steer).toHaveBeenCalledTimes(2)
  expect(api.steer.mock.calls[1]![1]).toBe('interrupt me')
})

test('context menu on right-click exposes Queue, Interrupt and send, and Send as new stream', async () => {
  vi.useFakeTimers()
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])

  const openMenu = async () => {
    const btn = sendBtn(host)
    await act(async () => {
      btn.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 200, clientY: 300 }))
    })
  }
  const menuItem = (label: string) =>
    [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((el) => el.textContent?.includes(label))

  // 1. Queue
  await act(async () => useDrafts.getState().setText(SESSION, 'via menu queue'))
  await openMenu()
  expect(menuItem('Queue')).toBeDefined()
  expect(menuItem('Interrupt and send')).toBeDefined()
  expect(menuItem('Send as new stream')).toBeDefined()
  await act(async () => {
    menuItem('Queue')!.click()
  })
  expect(api.steer).toHaveBeenCalledTimes(1)
  expect(api.steer.mock.calls[0]![1]).toBe('via menu queue')
  expect(api.cancel).not.toHaveBeenCalled()

  // Let the 1400 ms send-mark animation settle so Composer returns to running controls
  await act(async () => {
    vi.advanceTimersByTime(1500)
  })

  // 2. Interrupt and send
  await act(async () => useDrafts.getState().setText(SESSION, 'via menu interrupt'))
  await openMenu()
  await act(async () => {
    menuItem('Interrupt and send')!.click()
  })
  expect(api.cancel).toHaveBeenCalledWith(SESSION, null, 'input')
  expect(api.steer).toHaveBeenCalledTimes(2)
  expect(api.steer.mock.calls[1]![1]).toBe('via menu interrupt')

  await act(async () => {
    vi.advanceTimersByTime(1500)
  })

  // 3. Send as new stream
  await act(async () => useDrafts.getState().setText(SESSION, 'via menu stream'))
  await openMenu()
  await act(async () => {
    menuItem('Send as new stream')!.click()
  })
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'via menu stream', null)
})
