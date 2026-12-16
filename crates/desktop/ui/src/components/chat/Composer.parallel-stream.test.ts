import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { queryKeys } from '@/lib/rpc'
import type * as Rpc from '@/lib/rpc'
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
  useConnection.setState({
    state: 'open',
    discovery: { phase: 'ready', capabilities: null, document: null, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})

afterEach(() => {
  for (const r of roots.splice(0)) act(() => r.unmount())
  for (const el of hosts.splice(0)) el.remove()
  document.body.innerHTML = ''
  if (origPlatform) Object.defineProperty(navigator, 'platform', origPlatform)
})

test('busy Log-mode chat enables "Send as parallel stream", calls fork_stream_send without steering or cancelling', async () => {
  useDrafts.getState().setText(SESSION, 'check staging deploy')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])

  const btn = host.querySelector<HTMLButtonElement>('[data-parallel-stream-send]')!
  expect(btn).not.toBeNull()
  expect(btn.disabled).toBe(false)
  expect(btn.getAttribute('aria-label')).toBe('Send as parallel stream')
  expect(btn.getAttribute('data-refusal')).toBeNull()

  await act(async () => {
    btn.click()
  })

  expect(api.fork_stream_send).toHaveBeenCalledTimes(1)
  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'check staging deploy', null)
  expect(api.steer).not.toHaveBeenCalled()
  expect(api.cancel).not.toHaveBeenCalled()
  expect(useDrafts.getState().by[SESSION]?.text ?? '').toBe('')
})

test('Alt+Enter on busy Log-mode chat sends as parallel stream', async () => {
  useDrafts.getState().setText(SESSION, 'audit nginx config')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [sessionRow(SESSION, { memory: 'log' })])

  const ta = host.querySelector('textarea')!
  await act(async () => {
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', altKey: true, bubbles: true, cancelable: true }))
  })

  expect(api.fork_stream_send).toHaveBeenCalledWith(SESSION, 'audit nginx config', null)
  expect(api.steer).not.toHaveBeenCalled()
})

test('Epochs, Fractal (endless), and private chats disable "Send as parallel stream" with fork_stream_before refusal reason', async () => {
  useDrafts.getState().setText(SESSION, 'parallel question')

  // Epochs
  const epochsHost = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'epochs' }),
  ])
  const epochsBtn = epochsHost.querySelector<HTMLButtonElement>('[data-parallel-stream-send]')!
  const epochsWrap = epochsHost.querySelector<HTMLElement>('[data-parallel-stream-wrap]')!
  expect(epochsBtn.disabled).toBe(true)
  expect(epochsBtn.getAttribute('data-refusal')).toBe('desk streams require log memory mode')
  expect(epochsWrap.getAttribute('aria-label')).toBe('desk streams require log memory mode')

  // Fractal (`endless`)
  const fractalHost = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'endless' }),
  ])
  const fractalBtn = fractalHost.querySelector<HTMLButtonElement>('[data-parallel-stream-send]')!
  const fractalWrap = fractalHost.querySelector<HTMLElement>('[data-parallel-stream-wrap]')!
  expect(fractalBtn.disabled).toBe(true)
  expect(fractalBtn.getAttribute('data-refusal')).toBe('desk streams require log memory mode')
  expect(fractalWrap.getAttribute('aria-label')).toBe('desk streams require log memory mode')

  // Private
  const privHost = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { retention: 'private', memory: 'epochs' }),
  ])
  const privBtn = privHost.querySelector<HTMLButtonElement>('[data-parallel-stream-send]')!
  const privWrap = privHost.querySelector<HTMLElement>('[data-parallel-stream-wrap]')!
  expect(privBtn.disabled).toBe(true)
  expect(privBtn.getAttribute('data-refusal')).toBe('cannot fork stream from private session')
  expect(privWrap.getAttribute('aria-label')).toBe('cannot fork stream from private session')

  // Nested stream
  const streamHost = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { kind: 'stream', stream_of: 'root-0', memory: 'log' }),
  ])
  const streamBtn = streamHost.querySelector<HTMLButtonElement>('[data-parallel-stream-send]')!
  expect(streamBtn.disabled).toBe(true)
  expect(streamBtn.getAttribute('data-refusal')).toBe('streams cannot fork')
})

test('idle chat does not show "Send as parallel stream" button', async () => {
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: false }, 'replace')
  const host = await mount(h(Composer, { session: SESSION, pane: null }), [
    sessionRow(SESSION, { memory: 'log', running: false }),
  ])
  expect(host.querySelector('[data-parallel-stream-send]')).toBeNull()
})
