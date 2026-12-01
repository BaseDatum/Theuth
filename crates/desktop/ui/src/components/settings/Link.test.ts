import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, type Engine, useEngines } from '@/link/engines'
import { usePush } from '@/lib/push'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import type { Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

const env = vi.hoisted(() => ({
  mobile: false,
  pushOnNode: true,
}))

const mockNavigate = vi.hoisted(() => vi.fn())
const mockClientCall = vi.hoisted(() => vi.fn(async () => undefined))
const mockApi = vi.hoisted(() => ({
  link_status: vi.fn(async () => ({
    enabled: true,
    connected: true,
    relay: 'https://relay.theuth.io',
    name: 'laptop',
    harness_id: 'abcd1234efgh5678',
    mesh: null,
    devices: [],
    pairing: null,
    push: env.pushOnNode,
  })),
  devices_list: vi.fn(async () => []),
  mesh_status: vi.fn(async () => null),
}))

vi.mock('@tanstack/react-router', async (actual) => ({
  ...(await actual<object>()),
  useNavigate: () => mockNavigate,
}))
vi.mock('@/lib/rpc', async (actual) => ({
  ...(await actual<typeof import('@/lib/rpc')>()),
  useApi: () => mockApi as unknown as Api,
}))
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return {
    ...mod,
    isMobile: () => env.mobile,
    isIos: () => false,
    isAndroid: () => env.mobile,
    isDesktop: () => !env.mobile,
  }
})

import { DevicesTab } from './Link'

function discoveryWith(methods: readonly string[]): Discovery {
  return {
    phase: 'ready',
    capabilities: null,
    unavailable: new Set(),
    document: {
      methods: methods.map((name) => ({ name, params: [], result: { schema: {} } })),
      'x-theuth': { events: [], subscriptions: [] },
    } as never,
  }
}

function fakeEngine(id: string, name: string): Engine {
  return { id, name, relayHost: 'relay.theuth.io', secure: true, pairedAt: 1000, lastSeen: 1000, order: 0, kind: 'mesh' }
}

const tick = () => new Promise<void>((r) => setTimeout(r, 0))
let root: Root | null = null

async function mountDevices() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(DevicesTab)))
    await tick()
  })
  await act(async () => {
    await tick()
  })
  return host
}

beforeEach(() => {
  env.mobile = false
  env.pushOnNode = true
  vi.clearAllMocks()
  useEngines.setState({ engines: [], active: LOCAL, hydrated: true })
  usePush.setState({ reg: undefined, off: false, states: {}, hashes: {} })
  useConnection.setState({
    api: mockApi as unknown as Api,
    client: { call: mockClientCall } as unknown as RpcClient,
    state: 'open',
    discovery: discoveryWith(['link_status', 'devices_list', 'link_set_push']),
  })
})

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.innerHTML = ''
})

test('NodeSide renders Push notifications switch calling link_set_push and includes push disclosure', async () => {
  const host = await mountDevices()
  expect(host.textContent).toContain('asks Apple or Google to wake paired phones')

  const sw = host.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Push notifications"]')
  expect(sw).toBeTruthy()
  expect(sw?.getAttribute('aria-checked')).toBe('true')

  await act(async () => {
    sw!.click()
    await tick()
  })
  expect(mockClientCall).toHaveBeenCalledWith('link_set_push', [false])
})

test('NodeSide hides Push notifications switch when engine does not advertise link_set_push', async () => {
  useConnection.setState({
    discovery: discoveryWith(['link_status', 'devices_list']),
  })
  const host = await mountDevices()
  expect(host.querySelector('[role="switch"][aria-label="Push notifications"]')).toBeNull()
})

test('Reachable on mobile shows per-engine push status badge linking to /settings/notifications', async () => {
  env.mobile = true
  useConnection.setState({
    discovery: discoveryWith([]),
  })
  useEngines.setState({
    engines: [fakeEngine('e1', 'Home Mesh'), fakeEngine('e2', 'No Push Relay')],
    active: LOCAL,
    hydrated: true,
  })
  usePush.setState({
    off: false,
    reg: { family: 2, token: 'fcm-fid-123', app: 'io.theuth.android', sandbox: false },
    states: {
      e1: { enabled: true, relay_push: true },
      e2: { enabled: true, relay_push: false },
    },
    hashes: {},
  })

  const host = await mountDevices()
  expect(host.textContent).toContain('Meshes this device can reach')
  expect(host.textContent).toContain('Push active')
  expect(host.textContent).toContain('No relay push')

  const badge = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Push active'))
  expect(badge).toBeTruthy()
  await act(async () => {
    badge!.click()
  })
  expect(mockNavigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'notifications' } })
})
