import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { NodeUpdateBanner } from '@/components/link/NodeUpdateBanner'
import { NodeUpdates } from '@/components/settings/NodeUpdates'
import type * as Platform from '@/lib/platform'
import type * as Rpc from '@/lib/rpc'
import { readNodeStage as readStageOrUnknown, setNodeStageReader } from '@/lib/node-stage'
import type { MeshStatus } from '@/rpc/bindings/method.nodes.output'
import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import { useConnection } from '@/store/connection'
import { disconnected } from '@/rpc/discovery'
import { useUpdateWindow } from '@/store/update-window'
import { type Engine, useEngines } from './engines'
import { type Identity, MLDSA65_SEED_LEN, b64url, generateIdentity, mldsaKeypairFromSeed } from './keys'
import { createStageReader, installStageReader } from './stage-reader'
import { type StageName, stageIdForPub } from './stage-read'

vi.mock('./idb', () => ({ idbGet: async () => undefined, idbPut: async () => undefined }))

const NOW = 1_700_000_000_000
const realSetTimeout = globalThis.setTimeout

const node = (o: Partial<NodeUpdateStatus>): NodeUpdateStatus => ({
  peer: 'edge',
  name: 'edge-1',
  state: 'available',
  current_version: '2.44.1',
  latest_version: '2.44.2',
  applied: false,
  install_kind: 'linux_headless',
  can_update: true,
  ...o,
})
const SELF = node({ peer: 'self', name: 'mac-studio', install_kind: 'macos_app' })
const EDGE = node({})
const api = {
  node_update_status_all: vi.fn(async (): Promise<NodeUpdateStatus[]> => [SELF, EDGE]),
  node_update_status: vi.fn(async (_peer?: string): Promise<NodeUpdateStatus> => EDGE),
  update_apply: vi.fn(async (): Promise<unknown> => ({})),
  engine_call: vi.fn(async (): Promise<unknown> => ({ status: 'applied', from: '2.44.1', to: '2.44.2', restarting: true })),
}
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<typeof Platform>()), isMobile: () => true }))
const MESH = { self_id: 'self', stats: [{ id: 'self', os: 'macos', os_name: 'macOS' }, { id: 'edge', os: 'linux', os_name: 'Ubuntu' }] } as unknown as MeshStatus

// The relay, as the fake fetch answers it.
type Relay = { kind: 'stage'; stage: StageName } | { kind: 'status'; status: number } | { kind: 'network' }
let relay: Relay = { kind: 'status', status: 404 }
let device: Identity
let enginePub: string
let stageId: string
const fetchCalls: string[] = []
const fakeFetch: typeof fetch = async (input) => {
  fetchCalls.push(String(input))
  if (relay.kind === 'network') throw new TypeError('Failed to fetch')
  if (relay.kind === 'status') return new Response('', { status: relay.status })
  const rec = { stage: relay.stage, version: '2.44.1', target_version: '2.44.2', error: null, at_ms: NOW }
  return new Response(JSON.stringify({ stage_id: stageId, last: rec, history: [rec], updated_ms: NOW }), { status: 200, headers: { 'content-type': 'application/json' } })
}
const deps = { fetch: fakeFetch, now: () => NOW, identity: async () => device }

const engine = (id: string, o: Partial<Engine> = {}): Engine => ({ id, name: id, relayHost: 'relay.example:8787', secure: true, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine', mldsaPub: enginePub, ...o })

let unmount: (() => Promise<void>) | undefined

beforeEach(async () => {
  device ??= await generateIdentity(false, undefined, new Uint8Array(MLDSA65_SEED_LEN).fill(0x22))
  if (!enginePub) {
    enginePub = b64url(mldsaKeypairFromSeed(new Uint8Array(MLDSA65_SEED_LEN).fill(0x11)).mldsaPub)
    stageId = await stageIdForPub(enginePub)
  }
  vi.useFakeTimers()
  vi.setSystemTime(NOW)
  localStorage.clear()
  relay = { kind: 'status', status: 404 }
  fetchCalls.length = 0
  useUpdateWindow.setState({ windows: {}, tick: 0, ownerRefused: false })
  useEngines.setState({ engines: [engine('edge'), engine('e1')], active: 'e1', link: {}, presence: {} })
  // Switching the active engine restarts discovery: say it is a legacy engine afterwards.
  useConnection.getState().setDiscovery({ ...disconnected(), phase: 'legacy' })
  vi.clearAllMocks()
  api.node_update_status_all.mockImplementation(async () => [SELF, EDGE])
  api.node_update_status.mockImplementation(async () => EDGE)
  vi.stubGlobal('fetch', fakeFetch)
  setNodeStageReader(null)
  installStageReader()
})
afterEach(async () => {
  await unmount?.()
  unmount = undefined
  document.body.innerHTML = ''
  setNodeStageReader(null)
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

const flush = (ms = 0) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))
/** One poll tick: the fake clock moves, and the real WebCrypto digest behind the signed read gets a moment to answer. */
const tick = async () => {
  await flush(2_000)
  await act(async () => void (await new Promise((r) => realSetTimeout(r, 40))))
  await flush(0)
}
async function mount(el: ReturnType<typeof h>) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, el)))
  unmount = () => act(async () => root.unmount())
  await flush(1)
  return host
}
const rowOf = (peer: string) => document.querySelector<HTMLElement>(`[data-node-update="${peer}"]`)!
const stepNow = (peer: string) => rowOf(peer).querySelector('[data-state="now"]')?.getAttribute('data-step')
const banner = () => document.querySelector('[data-node-update-banner]')?.textContent ?? ''
/** Press Update on the peer; the call never answers, so the window stays at its own stage until the relay says more. */
async function updateRow() {
  api.engine_call.mockImplementation(() => new Promise(() => {}))
  await mount(h(NodeUpdates, { status: MESH }))
  await act(async () => void (await new Promise((r) => realSetTimeout(r, 40))))
  await flush(1)
  await act(async () => void document.querySelector<HTMLButtonElement>('button[aria-label="Update edge-1"]')!.click())
  await flush(0)
}
const noError = () => {
  expect(document.body.textContent).not.toMatch(/Update failed|Could not|Offline|Failed to fetch|No word/)
  expect(document.querySelector('[role="alert"]')).toBeNull()
}

test("a stage the relay holds for the node shows on its row, read through the device's signed relay read", async () => {
  await updateRow()
  expect(stepNow('edge')).toBe('downloading')
  relay = { kind: 'stage', stage: 'installing' }
  await tick()
  expect(stepNow('edge')).toBe('installing')
  expect(fetchCalls.at(-1)).toBe(`https://relay.example:8787/stage/v1/${stageId}/read`)
  relay = { kind: 'stage', stage: 'restarting' }
  await tick()
  expect(stepNow('edge')).toBe('restarting')
  noError()
})

test("a phone's only node updating: the banner shows the stage the relay holds", async () => {
  useUpdateWindow.getState().begin('', '2.44.1', '2.44.2', NOW + 600_000, { engine: 'e1', name: 'mac-studio', now: NOW })
  await mount(h(NodeUpdateBanner))
  expect(banner()).toContain('Updating mac-studio · Downloading.')
  relay = { kind: 'stage', stage: 'installing' }
  await tick()
  expect(banner()).toContain('Updating mac-studio · Installing. This phone reconnects by itself.')
  relay = { kind: 'stage', stage: 'starting' }
  await tick()
  expect(banner()).toContain('Updating mac-studio · Starting.')
  expect(fetchCalls.length).toBeGreaterThan(1)
  noError()
})

test.each([
  ['404', { kind: 'status', status: 404 }],
  ['403', { kind: 'status', status: 403 }],
] as const)('the relay answering %s is unknown: no stage on the row, no error, polling goes on', async (_n, answer) => {
  relay = answer
  await updateRow()
  await tick()
  await tick()
  expect(fetchCalls.length).toBeGreaterThanOrEqual(3)
  expect(stepNow('edge')).toBe('downloading')
  noError()
})

test('a device with no key reads unknown without asking the relay', async () => {
  setNodeStageReader(createStageReader({ ...deps, identity: async () => null as unknown as Identity }))
  relay = { kind: 'stage', stage: 'installing' }
  await updateRow()
  await tick()
  expect(fetchCalls).toEqual([])
  expect(stepNow('edge')).toBe('downloading')
  noError()
})

test('a network error is no error state: polling goes on, the stage already known stays on screen, and the next good poll updates it', async () => {
  await updateRow()
  relay = { kind: 'stage', stage: 'installing' }
  await tick()
  expect(stepNow('edge')).toBe('installing')

  relay = { kind: 'network' }
  const before = fetchCalls.length
  await tick()
  expect(fetchCalls.length).toBeGreaterThan(before)
  expect(stepNow('edge')).toBe('installing')
  noError()
  relay = { kind: 'status', status: 503 }
  await tick()
  expect(stepNow('edge')).toBe('installing')
  noError()

  relay = { kind: 'stage', stage: 'restarting' }
  await tick()
  expect(stepNow('edge')).toBe('restarting')
  noError()
})

test('a network error before any stage is known leaves the row waiting with no error', async () => {
  relay = { kind: 'network' }
  await updateRow()
  await tick()
  await tick()
  expect(fetchCalls.length).toBeGreaterThanOrEqual(3)
  expect(stepNow('edge')).toBe('downloading')
  noError()
  relay = { kind: 'stage', stage: 'installing' }
  await tick()
  expect(stepNow('edge')).toBe('installing')
})

test('the adapter lets a network failure through as a retryable error; any other throw reads unknown', async () => {
  relay = { kind: 'network' }
  await expect(createStageReader(deps)('edge')).rejects.toMatchObject({ name: 'StageReadNetworkError', retryable: true })
  expect(await readStageOrUnknown('edge')).toEqual({ state: 'unknown' })
  setNodeStageReader(async () => {
    throw new Error('boom')
  })
  expect(await readStageOrUnknown('edge')).toEqual({ state: 'unknown' })
})

test('an id with no paired engine, or one without a relay host or pinned key, reads unknown and asks nobody', async () => {
  relay = { kind: 'stage', stage: 'installing' }
  const read = createStageReader(deps)
  expect(await read('some-mesh-peer')).toEqual({ state: 'unknown' })
  useEngines.setState({ engines: [engine('old', { mldsaPub: undefined }), engine('norelay', { relayHost: '' })] })
  expect(await read('old')).toEqual({ state: 'unknown' })
  expect(await read('norelay')).toEqual({ state: 'unknown' })
  expect(fetchCalls).toEqual([])

  // On a row: the peer is no paired engine, so its window never shows a stage.
  useEngines.setState({ engines: [engine('e1')] })
  await updateRow()
  await tick()
  expect(fetchCalls).toEqual([])
  expect(stepNow('edge')).toBe('downloading')
  noError()
})

test('installStageReader installs the adapter, idempotently: before it the app reads unknown, after it a read goes to the relay', async () => {
  relay = { kind: 'stage', stage: 'installing' }
  setNodeStageReader(null)
  expect(await readStageOrUnknown('edge')).toEqual({ state: 'unknown' })
  expect(fetchCalls).toEqual([])
  installStageReader()
  installStageReader()
  const stage = await readStageOrUnknown('edge')
  expect(stage).toMatchObject({ state: 'known', stage_id: stageId, last: { stage: 'installing' } })
  expect(fetchCalls).toEqual([`https://relay.example:8787/stage/v1/${stageId}/read`])
})
