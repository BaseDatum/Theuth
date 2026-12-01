import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { type ReactNode, act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { GraphData } from '@/lib/graph-layout'
import type * as Rpc from '@/lib/rpc'
import type { EngineStats, LinkStatus, MeshStatus } from '@/rpc/bindings/method.nodes.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { LINK_UPLINK_ID, MeshTopology, buildMeshTopologyGraph, leaseDisagreements } from './MeshTopology'

// Render GraphView as inspectable DOM nodes/edges so jsdom tests can verify rendered nodes, edges, styles, and click selection without a Web Worker.
vi.mock('@/components/chat/surface/Graph', () => ({
  GraphView: ({
    props,
    highlight,
    onSelect,
  }: {
    props: GraphData
    highlight?: readonly string[]
    onSelect?: (id: string) => void
  }) =>
    createElement(
      'div',
      { 'data-graph-direction': props.direction, 'data-graph-highlight': highlight?.join(',') ?? '' },
      props.nodes.map((n) =>
        createElement(
          'button',
          {
            key: n.id,
            type: 'button',
            'data-graph-node': n.id,
            'data-node-state': n.state,
            'data-node-icon': n.icon,
            'data-node-tag': n.tag ?? '',
            onClick: () => onSelect?.(n.id),
          },
          n.label,
        ),
      ),
      props.edges.map((e, i) =>
        createElement(
          'button',
          {
            key: `${e.from}->${e.to}:${i}`,
            type: 'button',
            'data-graph-edge': `${e.from}->${e.to}`,
            'data-edge-style': e.style ?? 'solid',
            'data-edge-state': e.state ?? 'default',
            onClick: () => onSelect?.(`edge:${e.from}:${e.to}`),
          },
          e.label ?? '',
        ),
      ),
    ),
}))

const NOW = Date.now()
const H = 3_600_000
const stat = (
  id: string,
  cls: EngineStats['class'],
  extra: Partial<EngineStats> = {},
): EngineStats => ({
  id,
  uptime_since_ms: 0,
  class: cls,
  class_pinned: false,
  hub_pref: 'eligible',
  availability_30d: 1,
  harnesses: [],
  repos: [],
  display: false,
  gpu: false,
  os: 'linux',
  os_name: 'Linux',
  arch: 'x86_64',
  host: '',
  ...extra,
})

const BASE_MESH: MeshStatus = {
  self_id: 'mac-self',
  self_name: "Sky's MacBook",
  self_hub_pref: 'eligible',
  self_class_override: null,
  mesh_name: 'home',
  peers: [
    { id: 'xeus', name: 'xeus', addrs: [], reachable: true, last_seen_ms: NOW, hub_pref: 'prefer', path: 'lan', rtt_ms: 2 },
    { id: 'cloud', name: 'cloud-1', addrs: [], reachable: true, last_seen_ms: NOW, hub_pref: 'eligible', path: 'relay', rtt_ms: 41 },
    { id: 'studio', name: 'studio', addrs: [], reachable: false, last_seen_ms: NOW - 3 * H, hub_pref: 'eligible', path: 'offline', rtt_ms: null },
  ],
  lease: { holder: 'xeus', since_ms: NOW - H, reason: 'prefer' },
  traffic: [],
  replica: null,
  stats: [
    stat('mac-self', 'laptop', { os: 'macos', os_name: 'macOS' }),
    stat('xeus', 'desktop', { hub_pref: 'prefer' }),
    stat('cloud', 'server'),
    stat('studio', 'vm'),
  ],
  relay: { url: 'https://iroh.relay.theuth.io', connected: true, rtt_ms: 38, error: null },
  messaging_off: [],
  nearby: true,
  quarantined: [],
  docs_homes_on: false,
}

const api = {
  engine_call_all: vi.fn(async (_method: string, _params: unknown, _timeout: unknown): Promise<unknown[]> => []),
  link_status: vi.fn(async (): Promise<LinkStatus | null> => null),
}
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const realTimeout = setTimeout
const tick = () => new Promise<void>((r) => realTimeout(r, 0))
const run = (fn: () => unknown) =>
  act(async () => {
    await fn()
    await tick()
  })

const roots: (() => Promise<void>)[] = []
async function mount(el: ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await run(async () => root.render(createElement(QueryClientProvider, { client: qc, children: el })))
  roots.push(() => run(() => root.unmount()))
  return { qc }
}

beforeEach(() => {
  useConnection.setState({ state: 'open', discovery: { ...disconnected(), phase: 'legacy' } })
  vi.clearAllMocks()
  api.engine_call_all.mockImplementation(async () => [])
  api.link_status.mockImplementation(async () => null)
})

afterEach(async () => {
  for (const u of roots.splice(0)) await u()
  document.body.innerHTML = ''
})

test('buildMeshTopologyGraph: hub-centred ordering, class icons, LAN solid w/ RTT, relay dashed, offline muted, and Link uplink', () => {
  const linkStatus: LinkStatus = {
    enabled: true,
    connected: true,
    relay: 'https://relay.theuth.io',
    name: 'xeus',
    harness_id: 'xeus',
    mesh: { connected: true, device_id: 'mesh-dev-1234' },
    devices: [],
    pairing: null,
    push: true,
  }
  const g = buildMeshTopologyGraph(BASE_MESH, [], linkStatus)
  expect(g.direction).toBe('TB')
  // Hub first, then self, then online peers, then offline peers, then Link uplink.
  expect(g.nodes.map((n) => [n.id, n.state, n.icon, n.tag])).toEqual([
    ['xeus', 'active', 'cpu', 'hub'],
    ['mac-self', 'done', 'laptop', 'this machine'],
    ['cloud', 'done', 'server', undefined],
    ['studio', 'muted', 'cloud', 'offline'],
    [LINK_UPLINK_ID, 'done', 'globe', undefined],
  ])

  const byPair = Object.fromEntries(g.edges.map((e) => [`${e.from}->${e.to}`, e]))
  // Hub-oriented LAN solid edge with RTT.
  expect(byPair['xeus->mac-self']).toMatchObject({ style: 'solid', state: 'done', label: 'LAN · 2 ms' })
  // Relay dashed edge with RTT.
  expect(byPair['mac-self->cloud']).toMatchObject({ style: 'dashed', state: 'default', label: 'Relay · 41 ms' })
  // Offline dashed muted edge.
  expect(byPair['mac-self->studio']).toMatchObject({ style: 'dashed', state: 'muted', label: 'offline' })
  // Link uplink anchored at hub.
  expect(byPair[`xeus->${LINK_UPLINK_ID}`]).toMatchObject({ style: 'dashed', state: 'active', label: 'Link' })
})

test('buildMeshTopologyGraph merges peer-to-peer edges from engine_call_all without duplicating undirected links', () => {
  const xeusStatus: MeshStatus = {
    ...BASE_MESH,
    self_id: 'xeus',
    self_name: 'xeus',
    peers: [
      { id: 'mac-self', name: "Sky's MacBook", addrs: [], reachable: true, last_seen_ms: NOW, hub_pref: 'eligible', path: 'lan', rtt_ms: 4 },
      { id: 'cloud', name: 'cloud-1', addrs: [], reachable: true, last_seen_ms: NOW, hub_pref: 'eligible', path: 'lan', rtt_ms: 6 },
    ],
  }
  const g = buildMeshTopologyGraph(BASE_MESH, [xeusStatus])
  // Undirected xeus<->mac-self stays a single edge with averaged RTT (2 + 4) / 2 = 3 ms.
  const macXeus = g.edges.filter((e) => [e.from, e.to].sort().join(':') === 'mac-self:xeus')
  expect(macXeus).toHaveLength(1)
  expect(macXeus[0]?.label).toBe('LAN · 3 ms')

  // New peer-to-peer edge xeus->cloud appears as LAN 6 ms.
  const xeusCloud = g.edges.find((e) => e.from === 'xeus' && e.to === 'cloud')
  expect(xeusCloud).toMatchObject({ style: 'solid', state: 'done', label: 'LAN · 6 ms' })
})

test('leaseDisagreements flags peers reporting a different hub holder', () => {
  const disagree: MeshStatus = {
    ...BASE_MESH,
    self_id: 'cloud',
    self_name: 'cloud-1',
    lease: { holder: 'cloud', since_ms: NOW, reason: 'partition' },
  }
  const agree: MeshStatus = {
    ...BASE_MESH,
    self_id: 'xeus',
    self_name: 'xeus',
    lease: { holder: 'xeus', since_ms: NOW, reason: 'prefer' },
  }
  expect(leaseDisagreements(BASE_MESH, [agree])).toEqual([])
  expect(leaseDisagreements(BASE_MESH, [agree, disagree])).toEqual(['cloud-1'])
})

test('MeshTopology renders immediately without blocking on engine_call_all, enriches when it resolves, and selects only engine nodes', async () => {
  let resolveAll!: (v: unknown[]) => void
  api.engine_call_all.mockImplementation(
    () =>
      new Promise<unknown[]>((r) => {
        resolveAll = r
      }),
  )
  const onSelect = vi.fn()
  await mount(createElement(MeshTopology, { status: BASE_MESH, selectedId: null, onSelectNode: onSelect }))

  // First render immediately shows all 4 engine nodes and 3 star edges while engine_call_all is still pending.
  expect(api.engine_call_all).toHaveBeenCalledWith('mesh_status', {}, null)
  expect([...document.querySelectorAll('[data-graph-node]')].map((el) => el.getAttribute('data-graph-node'))).toEqual([
    'xeus',
    'mac-self',
    'cloud',
    'studio',
  ])
  expect(document.querySelector('[data-graph-edge="xeus->mac-self"]')?.textContent).toBe('LAN · 2 ms')
  expect(document.querySelector('[data-graph-edge="xeus->mac-self"]')?.getAttribute('data-edge-style')).toBe('solid')
  expect(document.querySelector('[data-graph-edge="mac-self->cloud"]')?.textContent).toBe('Relay · 41 ms')
  expect(document.querySelector('[data-graph-edge="mac-self->cloud"]')?.getAttribute('data-edge-style')).toBe('dashed')
  expect(document.querySelector('[data-graph-edge="mac-self->studio"]')?.getAttribute('data-edge-state')).toBe('muted')
  expect(document.querySelector('[data-graph-edge="xeus->cloud"]')).toBeNull()

  // Clicking a node selects it; clicking an edge is ignored.
  await run(async () => document.querySelector<HTMLButtonElement>('[data-graph-node="cloud"]')!.click())
  expect(onSelect).toHaveBeenCalledWith('cloud')
  onSelect.mockClear()
  await run(async () => document.querySelector<HTMLButtonElement>('[data-graph-edge="xeus->mac-self"]')!.click())
  expect(onSelect).not.toHaveBeenCalled()

  // Resolve engine_call_all with peer mesh_status containing xeus<->cloud LAN edge + a lease disagreement on cloud.
  const xeusStatus: MeshStatus = {
    ...BASE_MESH,
    self_id: 'xeus',
    self_name: 'xeus',
    peers: [{ id: 'cloud', name: 'cloud-1', addrs: [], reachable: true, last_seen_ms: NOW, hub_pref: 'eligible', path: 'lan', rtt_ms: 9 }],
  }
  const cloudStatus: MeshStatus = {
    ...BASE_MESH,
    self_id: 'cloud',
    self_name: 'cloud-1',
    lease: { holder: 'cloud', since_ms: NOW, reason: 'partition' },
    peers: [],
  }
  await run(async () =>
    resolveAll([
      { engine: 'xeus', name: 'xeus', status: 'ok', value: xeusStatus, restart_required: false },
      { engine: 'cloud', name: 'cloud-1', status: 'ok', value: cloudStatus, restart_required: false },
      { engine: 'studio', name: 'studio', status: 'unreachable', message: 'offline', restart_required: false },
    ]),
  )

  await vi.waitFor(() => {
    expect(document.querySelector('[data-graph-edge="xeus->cloud"]')?.textContent).toBe('LAN · 9 ms')
  })
  expect(document.body.textContent).toContain('Hub lease view differs on cloud-1')
})
