// The first chat's send (Wizard `start`) waits for the connection like any other: no "Could not start the chat" while it
// is held, and a "Try again" can never queue a second copy behind it.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { queueing, useOutbox } from '@/lib/outbox'
import { useOnboarding } from '@/lib/onboarding/state'
import type * as Rpc from '@/lib/rpc'
import { type Api, makeApi } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { scope } from '@/store/engine-scope'
import { Wizard } from './Wizard'

const h0 = vi.hoisted(() => ({ api: null as unknown, navigate: vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => h0.navigate }))
vi.mock('@/components/agents/queries', async (original) => ({ ...(await original<object>()), useModels: () => ({ data: [{ id: 'm' }] }) }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@/lib/onboarding/state', async (original) => ({
  ...(await original<typeof import('@/lib/onboarding/state')>()),
  useOnboardingCompleted: () => ({ setCompleted: async () => undefined }),
}))

const conn = scope('local').connection
const wire = vi.fn<(method: string, params: unknown[]) => Promise<unknown>>()
let root: Root | null = null
let host: HTMLDivElement
const sent = () => wire.mock.calls.filter(([m]) => m === 'send_input')
const wait = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))

beforeEach(async () => {
  vi.useFakeTimers()
  useOutbox.setState({ held: [] })
  wire.mockReset().mockImplementation(async (method) => {
    // The new chat is created on an open socket; the socket drops right after, before the first message goes.
    if (method === 'new_session') {
      conn.getState().setConnState('reconnecting')
      return 'chat-1'
    }
    return method === 'send_input' ? 'chat-1' : null
  })
  h0.api = makeApi(queueing(conn, { call: <T>(method: string, params: unknown[]) => wire(method, params) as Promise<T> })) as Api
  conn.setState({ state: 'open', info: { default_model: 'm', default_effort: null } as unknown as Info })
  useOnboarding.setState({ wizardOpen: true, step: 'first-chat' })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: new QueryClient() }, h(Wizard))))
})
afterEach(() => {
  act(() => root?.unmount())
  host.remove()
  document.body.innerHTML = ''
  vi.useRealTimers()
})

test('the first send held for the connection is not "Could not start the chat" after 15 s, and goes exactly once when it returns', async () => {
  const card = [...document.querySelectorAll('button')].find((b) => b.textContent?.includes('Tour'))!
  await act(async () => void card.click())
  await wait(0)
  expect(sent()).toEqual([])
  expect(useOutbox.getState().held).toHaveLength(1)
  await wait(20_000)
  expect(document.body.textContent).not.toContain('Could not start the chat')
  await act(async () => conn.getState().setConnState('open'))
  await wait(0)
  expect(sent()).toHaveLength(1)
  expect(document.body.textContent).not.toContain('Could not start the chat')
})
