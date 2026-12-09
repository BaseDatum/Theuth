import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { NodeStage, StageId } from '@/lib/node-stage'
import { setNodeStageReader } from '@/lib/node-stage'
import type { MeshStatus } from '@/rpc/bindings/method.nodes.output'
import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { disconnected } from '@/rpc/discovery'
import { engineUpdating, useUpdateWindow } from '@/store/update-window'
import { NodeUpdates } from './NodeUpdates'
import { OWNER_ONLY, STORE_TEXT } from './node-update'

const NOW = 1_700_000_000_000

const node = (o: Partial<NodeUpdateStatus>): NodeUpdateStatus => ({
  peer: 'x',
  name: 'x',
  state: 'up_to_date',
  current_version: '2.44.1',
  latest_version: '2.44.2',
  applied: false,
  install_kind: 'linux_headless',
  can_update: true,
  ...o,
})
const SELF = node({ peer: 'self', name: 'mac-studio', state: 'available', install_kind: 'macos_app' })
const EDGE = node({ peer: 'edge', name: 'edge-1', state: 'available' })
const REASON = "Can't update remotely: it runs in a container; pull the new image and recreate it."
const LIST: NodeUpdateStatus[] = [
  SELF,
  EDGE,
  node({ peer: 'box', name: 'build-box', current_version: '2.44.2' }),
  node({ peer: 'ct', name: 'edge-2', state: 'available', can_update: false, reason: REASON, install_kind: 'container' }),
  node({ peer: 'lab', name: 'lab-vm', state: 'unreachable', can_update: false, reason: 'unreachable: peer is offline', install_kind: null }),
  node({ peer: 'phone', name: 'iPhone', state: 'available', can_update: false, install_kind: null }),
]
const MESH = {
  self_id: 'self',
  stats: [
    { id: 'self', os: 'macos', os_name: 'macOS' },
    { id: 'edge', os: 'linux', os_name: 'Ubuntu' },
    { id: 'phone', os: 'ios', os_name: 'iOS' },
  ],
} as unknown as MeshStatus

const APPLIED = { status: 'applied', from: '2.44.1', to: '2.44.2', restarting: true }
const api = {
  node_update_status_all: vi.fn(async (): Promise<NodeUpdateStatus[]> => LIST),
  node_update_status: vi.fn(async (_peer?: string): Promise<NodeUpdateStatus> => SELF),
  update_apply: vi.fn(async (): Promise<unknown> => APPLIED),
  engine_call: vi.fn(async (_peer: string, _method: string, _params: unknown): Promise<unknown> => null),
}
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

let unmount: (() => Promise<void>) | undefined

beforeEach(() => {
  vi.useFakeTimers()
  vi.setSystemTime(NOW)
  localStorage.clear()
  useUpdateWindow.setState({ windows: {}, tick: 0, ownerRefused: false })
  useConnection.getState().setDiscovery({ ...disconnected(), phase: 'legacy' })
  vi.clearAllMocks()
  api.node_update_status_all.mockImplementation(async () => LIST)
  api.node_update_status.mockImplementation(async () => SELF)
  api.update_apply.mockImplementation(async () => APPLIED)
  api.engine_call.mockImplementation(async () => APPLIED)
  setNodeStageReader(null)
})
afterEach(async () => {
  await unmount?.()
  unmount = undefined
  document.body.innerHTML = ''
  setNodeStageReader(null)
  vi.useRealTimers()
})

/** Advance the fake clock, letting queries and effects settle on the way. */
const flush = (ms = 0) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))

async function mount() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(NodeUpdates, { status: MESH }))))
  unmount = () => act(async () => root.unmount())
  await flush(1)
  return host
}
const rowOf = (peer: string) => document.querySelector<HTMLElement>(`[data-node-update="${peer}"]`)!
const kind = (peer: string) => rowOf(peer)?.dataset.kind
const press = (label: string) => act(async () => void document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click())
const stepNow = (peer: string) => rowOf(peer).querySelector('[data-state="now"]')?.getAttribute('data-step')
const stepState = (peer: string, step: string) => rowOf(peer).querySelector(`[data-step="${step}"]`)?.getAttribute('data-state')

/** A stage reader the test steps by hand. */
function fakeStage() {
  const feed: { stage: StageId | null; at: number; error: string | null } = { stage: null, at: NOW, error: null }
  const reader = vi.fn(
    async (_engine: string): Promise<NodeStage> =>
      feed.stage === null
        ? { state: 'unknown' }
        : {
            state: 'known',
            stage_id: 'u1',
            last: { stage: feed.stage, version: '2.44.1', target_version: '2.44.2', error: feed.error, at_ms: feed.at },
            history: [],
            updated_ms: feed.at,
          },
  )
  setNodeStageReader(reader)
  return { feed, reader }
}

test('one row per node: every state of the list, each with only the controls it may have', async () => {
  await mount()
  expect([...document.querySelectorAll<HTMLElement>('[data-node-update]')].map((r) => `${r.dataset.nodeUpdate}:${r.dataset.kind}`)).toEqual([
    'self:available',
    'box:up_to_date',
    'edge:available',
    'ct:blocked',
    'phone:store',
    'lab:offline',
  ])
  // The local row leads, says so, and has the version, the chip and a real, named button.
  expect(rowOf('self').textContent).toContain('this machine')
  expect(rowOf('self').textContent).toContain('v2.44.1')
  expect(rowOf('self').textContent).toContain('v2.44.2 available')
  const update = document.querySelector<HTMLButtonElement>('button[aria-label="Update mac-studio"]')!
  expect(update.tagName).toBe('BUTTON')
  expect(update.textContent).toBe('Update')
  expect(update.className).toContain('pointer-coarse:min-h-11')
  expect(rowOf('self').textContent).toContain('Installs v2.44.2 and restarts the node.')
  // Peers: a button each for the updatable ones, none for the rest.
  expect([...document.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'))).toEqual(['Update mac-studio', 'Update edge-1'])
  expect(rowOf('box').textContent).toContain('Up to date')
  expect(rowOf('ct').textContent).toContain(REASON)
  expect(rowOf('lab').textContent).toContain('Offline')
  expect(rowOf('lab').querySelector('[role="alert"]')).toBeNull()
  expect(rowOf('phone').textContent).toContain(STORE_TEXT)
  // A node's text wraps instead of widening the row (390 px): every flex child that carries text may shrink.
  for (const col of document.querySelectorAll('[data-node-update] > div')) expect(col.className).toContain('min-w-0')
  expect(api.node_update_status_all).toHaveBeenCalledOnce()
})

test('the list is read again every 30 s', async () => {
  await mount()
  await flush(30_000)
  expect(api.node_update_status_all.mock.calls.length).toBeGreaterThanOrEqual(2)
})

test('Update on a peer runs update_apply there through the mesh; the stepper follows the node, restarting while it is unreachable is no error, and it ends Rejoined', async () => {
  const { feed, reader } = fakeStage()
  const ack = Promise.withResolvers<unknown>()
  api.engine_call.mockImplementation(async () => ack.promise)
  await mount()

  await press('Update edge-1')
  expect(api.engine_call).toHaveBeenCalledWith('edge', 'update_apply', {})
  expect(api.update_apply).not.toHaveBeenCalled()
  expect(kind('edge')).toBe('updating')
  expect(rowOf('edge').textContent).toContain('v2.44.1 → v2.44.2')
  expect(stepNow('edge')).toBe('downloading')
  expect(rowOf('edge').querySelector('[role="status"]')).not.toBeNull()
  expect(rowOf('edge').querySelector('ol[aria-label="Update progress"]')).not.toBeNull()
  // No button while it runs.
  expect(rowOf('edge').querySelector('button')).toBeNull()

  feed.stage = 'downloading'
  await flush(2_000)
  expect(stepNow('edge')).toBe('downloading')
  feed.stage = 'installing'
  await flush(2_000)
  expect(stepNow('edge')).toBe('installing')
  expect(stepState('edge', 'verifying')).toBe('done')
  expect(reader).toHaveBeenCalledWith('edge')
  expect(api.node_update_status).toHaveBeenCalledWith('edge')

  // update_apply acks: the node is on its way down.
  await act(async () => ack.resolve({ status: 'applied', from: '2.44.1', to: '2.44.2', restarting: true }))
  await flush(0)
  expect(kind('edge')).toBe('restarting')
  expect(stepNow('edge')).toBe('restarting')

  // The node does not answer: still Restarting, in the info tone, with no alert and no Offline anywhere in the row.
  api.node_update_status.mockImplementation(async () => node({ peer: 'edge', name: 'edge-1', state: 'unreachable', can_update: false, reason: 'unreachable: peer is offline' }))
  feed.stage = 'restarting'
  await flush(2_000)
  feed.stage = 'starting'
  await flush(2_000)
  expect(kind('edge')).toBe('restarting')
  expect(rowOf('edge').textContent).not.toMatch(/Offline|failed|Could not/i)
  expect(rowOf('edge').querySelector('[role="alert"]')).toBeNull()

  // It answers on the target version: Rejoined, the window settles and the list is read again.
  const back = node({ peer: 'edge', name: 'edge-1', current_version: '2.44.2', latest_version: '2.44.2' })
  api.node_update_status.mockImplementation(async () => back)
  api.node_update_status_all.mockImplementation(async () => LIST.map((n) => (n.peer === 'edge' ? back : n)))
  feed.stage = 'ready'
  const reads = api.node_update_status_all.mock.calls.length
  await flush(2_000)
  expect(kind('edge')).toBe('rejoined')
  expect(rowOf('edge').textContent).toContain('Rejoined on v2.44.2')
  expect(useUpdateWindow.getState().windows.edge?.settled?.kind).toBe('rejoined')
  expect(api.node_update_status_all.mock.calls.length).toBeGreaterThan(reads)
  // Settled: nothing polls any more.
  const polls = api.node_update_status.mock.calls.length
  await flush(10_000)
  expect(api.node_update_status.mock.calls.length).toBe(polls)
})

test("Update on this machine: the socket dropping under the call is not an error; the engine's disconnect surfaces are held back until it is back on the new version", async () => {
  api.update_apply.mockImplementation(async () => {
    throw new RpcError(-32300, 'connection closed')
  })
  await mount()
  await press('Update mac-studio')
  expect(api.update_apply).toHaveBeenCalledOnce()
  expect(api.engine_call).not.toHaveBeenCalled()
  expect(kind('self')).toBe('restarting')
  expect(rowOf('self').querySelector('[role="alert"]')).toBeNull()
  expect(rowOf('self').textContent).not.toMatch(/connection closed|failed|Offline/i)
  expect(useUpdateWindow.getState().windows.self?.engine).toBe('local')
  expect(engineUpdating(useUpdateWindow.getState().windows, 'local')).toBe(true)

  api.node_update_status.mockImplementation(async () => node({ ...SELF, state: 'up_to_date', current_version: '2.44.2' }))
  await flush(2_000)
  expect(kind('self')).toBe('rejoined')
  expect(engineUpdating(useUpdateWindow.getState().windows, 'local')).toBe(false)
})

test('a refusal from a viewer who is not the owner hides every control and says who can update', async () => {
  api.engine_call.mockImplementation(async () => {
    throw new RpcError(-32002, 'unauthorized')
  })
  await mount()
  expect(document.body.textContent).not.toContain(OWNER_ONLY)
  await press('Update edge-1')
  await flush(0)
  expect(document.querySelectorAll('button')).toHaveLength(0)
  expect(document.body.textContent).toContain(OWNER_ONLY)
  // Version and badge stay; the refused call left no window and no error row behind.
  expect(rowOf('edge').textContent).toContain('v2.44.1')
  expect(rowOf('edge').textContent).toContain('v2.44.2 available')
  expect(kind('edge')).toBe('available')
  expect(useUpdateWindow.getState().windows.edge).toBeUndefined()
})

test('an update that never started (the engine said no) is a failed row with its reason and Try again', async () => {
  api.engine_call.mockImplementation(async () => {
    throw new RpcError(-32052, 'the vault is sealed')
  })
  await mount()
  await press('Update edge-1')
  await flush(0)
  expect(kind('edge')).toBe('failed')
  expect(rowOf('edge').textContent).toContain('the vault is sealed')
  expect(useUpdateWindow.getState().windows.edge).toBeUndefined()
  api.engine_call.mockImplementation(async () => APPLIED)
  await press('Try again edge-1')
  await flush(0)
  expect(api.engine_call).toHaveBeenCalledTimes(2)
  expect(kind('edge')).toBe('restarting')
})

test("the node's stage record failing, with the old version still answering, is Update failed with the node's own text and Try again", async () => {
  const { feed } = fakeStage()
  await mount()
  await press('Update edge-1')
  api.node_update_status.mockImplementation(async () => EDGE)
  feed.stage = 'failed'
  feed.error = 'Signature check failed for the downloaded release.'
  feed.at = NOW + 1_000
  await flush(2_000)
  expect(kind('edge')).toBe('failed')
  expect(rowOf('edge').textContent).toContain('Signature check failed for the downloaded release.')
  expect(document.querySelector('button[aria-label="Try again edge-1"]')).not.toBeNull()
  expect(useUpdateWindow.getState().windows.edge?.settled?.kind).toBe('failed')
})

test('no word within the window: the last stage and its time, Keep waiting and Retry; never a bare error', async () => {
  localStorage.setItem('ui.node-update-window-min', '1')
  const { feed } = fakeStage()
  feed.stage = 'installing'
  feed.at = NOW + 500
  api.node_update_status.mockImplementation(async () => node({ peer: 'edge', name: 'edge-1', state: 'unreachable', can_update: false }))
  await mount()
  await press('Update edge-1')
  await flush(30_000)
  expect(kind('edge')).toBe('restarting')
  await flush(31_000)
  expect(kind('edge')).toBe('timeout')
  expect(rowOf('edge').textContent).toMatch(/No word since Installing at \d{1,2}:\d{2}/)
  expect(rowOf('edge').querySelector('[role="alert"]')).toBeNull()
  expect([...rowOf('edge').querySelectorAll('button')].map((b) => b.getAttribute('aria-label'))).toEqual(['Retry edge-1', 'Keep waiting edge-1'])

  // Keep waiting gives the node another window.
  await press('Keep waiting edge-1')
  expect(kind('edge')).toBe('restarting')
  await flush(61_000)
  expect(kind('edge')).toBe('timeout')

  // Retry presses Update again.
  api.engine_call.mockClear()
  await press('Retry edge-1')
  expect(api.engine_call).toHaveBeenCalledWith('edge', 'update_apply', {})
})

test('a node that is applied and waiting offers Restart now: the same verb, once', async () => {
  const applied = node({ peer: 'edge', name: 'edge-1', state: 'applied', applied: true })
  api.node_update_status_all.mockImplementation(async () => [SELF, applied])
  await mount()
  expect(rowOf('edge').textContent).toContain('v2.44.2')
  expect(document.querySelector('button[aria-label="Update edge-1"]')).toBeNull()
  await press('Restart now edge-1')
  expect(api.engine_call).toHaveBeenCalledWith('edge', 'update_apply', {})
  expect(api.engine_call).toHaveBeenCalledTimes(1)
})

test('an engine without node_update_status_all shows no section', async () => {
  useConnection.getState().setDiscovery({ phase: 'ready', methods: [] } as never)
  try {
    await mount()
    expect(document.querySelector('[data-node-updates]')).toBeNull()
    expect(api.node_update_status_all).not.toHaveBeenCalled()
  } finally {
    useConnection.getState().setDiscovery({ ...disconnected(), phase: 'legacy' })
  }
})
