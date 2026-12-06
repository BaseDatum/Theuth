import './test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { Loop } from './Loop'

// React Query notifies observers on a macrotask by default; on a microtask they settle inside one `act`.
notifyManager.setScheduler(queueMicrotask)

// Settings › Agent › Loop › Agent-to-agent › Peer chain limit, mounted for real: the engine contract is
// `peer_chain_limit()` -> u32 (0 = no limit) and `set_peer_chain_limit(n)` (non-zero below 16 is rejected).
const engine = vi.hoisted(() => ({
  limit: 256,
  read: undefined as undefined | (() => Promise<number>),
  set: undefined as unknown as (n: number) => Promise<number>,
  errors: [] as string[],
}))
const set = vi.fn(async (n: number) => ((engine.limit = n), n))
engine.set = set
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () =>
    new Proxy({} as Record<string, unknown>, {
      get: (_, method: string) => {
        if (method === 'peer_chain_limit') return async () => engine.limit
        if (method === 'set_peer_chain_limit') return (n: number) => engine.set(n)
        if (method === 'config_flag_get') return async (key: string) => ({ key, enabled: true, running: true, restart_required: false })
        if (method === 'info') return async () => null
        return async () => null
      },
    }),
}))
vi.mock('@/lib/notify', () => ({ notify: { error: (text: string) => engine.errors.push(text) } }))

const METHODS = ['peer_chain_limit', 'set_peer_chain_limit']
function discovery(methods: string[]): Discovery {
  const document = {
    openrpc: '1.3.2',
    info: { title: 'theuth', version: '2.33.5' },
    methods: methods.map((name) => ({ name, params: [], result: { schema: {}, 'x-theuth-receiverSchema': {} } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  } as unknown as DiscoveryDocument
  return {
    phase: 'ready',
    capabilities: { serverVersion: '2.33.5', protocolVersion: { major: 1, minor: 0 }, schemaHash: '0'.repeat(64), plugins: [] },
    document,
    unavailable: new Set(),
  }
}

let root: Root | undefined
let host: HTMLElement | undefined
async function mount(methods: string[] = METHODS) {
  useConnection.setState({ discovery: discovery(methods) })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(Loop))))
}
beforeEach(() => {
  engine.limit = 256
  engine.errors = []
  engine.set = set
  set.mockClear()
})
afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = host = undefined
})

const input = () => document.querySelector<HTMLInputElement>('input[aria-label="Peer chain limit"]')
const toggle = () => document.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Unlimited"]')
const alert = () => document.querySelector('[role="alert"]')
const type = (value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), value)
    input()!.dispatchEvent(new Event('input', { bubbles: true }))
  })
const commit = () =>
  act(async () => {
    input()!.focus()
    input()!.blur()
  })
const click = (el: HTMLElement | null) => act(async () => void el!.click())

test('the Peer chain limit row appears when the engine has both methods and is absent otherwise', async () => {
  await mount()
  expect(document.body.textContent).toContain('Agent-to-agent')
  expect(document.body.textContent).toContain('Peer chain limit')
  expect(document.body.textContent).toContain("How many agent-to-agent hand-offs can run before you speak again. When it's reached, agents can't message each other until you send any message.")
  expect(input()).not.toBeNull()
  expect(toggle()).not.toBeNull()
  for (const missing of METHODS) {
    act(() => root!.unmount())
    host!.remove()
    await mount(METHODS.filter((m) => m !== missing))
    expect(document.body.textContent).not.toContain('Agent-to-agent')
    expect(input()).toBeNull()
    expect(toggle()).toBeNull()
  }
})

test('it reads peer_chain_limit and shows 256 with Unlimited off; the input comes before the switch in tab order', async () => {
  await mount()
  expect(input()!.value).toBe('256')
  expect(input()!.min).toBe('16')
  expect(input()!.disabled).toBe(false)
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  expect(input()!.compareDocumentPosition(toggle()!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  expect(set).not.toHaveBeenCalled()
})

test('changing to 64 and committing calls set_peer_chain_limit(64)', async () => {
  await mount()
  await type('64')
  expect(alert()).toBeNull()
  await commit()
  expect(set).toHaveBeenCalledExactlyOnceWith(64)
  expect(input()!.value).toBe('64')
})

test('Enter commits a valid number', async () => {
  await mount()
  await type('100')
  await act(async () => {
    input()!.focus()
    input()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  })
  expect(set).toHaveBeenCalledExactlyOnceWith(100)
})

test.each(['8', '0', '15', '1.5', ''])('typing %j is refused inline and nothing is sent', async (raw) => {
  await mount()
  await type(raw)
  expect(alert()!.textContent).toBe('Must be at least 16, or turn on Unlimited.')
  expect(input()!.getAttribute('aria-invalid')).toBe('true')
  await commit()
  expect(set).not.toHaveBeenCalled()
  await type('16')
  expect(alert()).toBeNull()
  expect(input()!.getAttribute('aria-invalid')).not.toBe('true')
})

test('Unlimited on writes 0 and disables the input, keeping the last number as its text', async () => {
  await mount()
  await click(toggle())
  expect(set).toHaveBeenCalledExactlyOnceWith(0)
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(input()!.disabled).toBe(true)
  expect(input()!.value).toBe('256')
})

test('a read of 0 starts with Unlimited on and the input disabled', async () => {
  engine.limit = 0
  await mount()
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(input()!.disabled).toBe(true)
  expect(input()!.value).toBe('256')
  expect(set).not.toHaveBeenCalled()
})

test('Unlimited off writes the last valid number: 256 by default, the committed one after an edit', async () => {
  engine.limit = 0
  await mount()
  await click(toggle())
  expect(set).toHaveBeenLastCalledWith(256)
  expect(input()!.disabled).toBe(false)
  await type('64')
  await commit()
  await click(toggle())
  expect(set).toHaveBeenLastCalledWith(0)
  expect(input()!.value).toBe('64')
  await click(toggle())
  expect(set).toHaveBeenLastCalledWith(64)
})

test('Unlimited off with an invalid number typed writes 256, never a value below 16', async () => {
  await mount()
  await type('3')
  await click(toggle())
  await click(toggle())
  expect(set.mock.calls.map(([n]) => n)).toEqual([0, 256])
})

test('a refused write toasts the engine error and keeps the previous value displayed', async () => {
  engine.set = async () => {
    throw new Error('peer chain limit below 16')
  }
  await mount()
  await type('64')
  await commit()
  expect(engine.errors).toEqual(['peer chain limit below 16'])
  expect(input()!.value).toBe('256')
  await click(toggle())
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
})
