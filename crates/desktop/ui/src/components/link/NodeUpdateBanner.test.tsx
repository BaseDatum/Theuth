import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Platform from '@/lib/platform'
import type * as Rpc from '@/lib/rpc'
import { type NodeStage, type StageId, setNodeStageReader } from '@/lib/node-stage'
import { type Engine, useEngines } from '@/link/engines'
import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import { engineUpdating, useUpdateWindow } from '@/store/update-window'
import { NodeUpdateBanner } from './NodeUpdateBanner'

const NOW = 1_700_000_000_000
const status = (o: Partial<NodeUpdateStatus> = {}): NodeUpdateStatus => ({
  peer: '',
  name: 'mac-studio',
  state: 'available',
  current_version: '2.44.1',
  latest_version: '2.44.2',
  applied: false,
  can_update: true,
  ...o,
})
const api = { node_update_status: vi.fn(async (_peer?: string): Promise<NodeUpdateStatus> => status()) }
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<typeof Platform>()), isMobile: () => true }))

const engine = (id: string): Engine => ({ id, name: id, relayHost: 'r', secure: true, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' })
let unmount: (() => Promise<void>) | undefined

beforeEach(() => {
  vi.useFakeTimers()
  vi.setSystemTime(NOW)
  localStorage.clear()
  useUpdateWindow.setState({ windows: {}, tick: 0, ownerRefused: false })
  useEngines.setState({ engines: [engine('e1')], active: 'e1', link: {}, presence: {} })
  api.node_update_status.mockReset()
  api.node_update_status.mockImplementation(async () => status())
  setNodeStageReader(null)
})
afterEach(async () => {
  await unmount?.()
  unmount = undefined
  document.body.innerHTML = ''
  setNodeStageReader(null)
  vi.useRealTimers()
})

const flush = (ms = 0) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))
async function mount() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(NodeUpdateBanner))))
  unmount = () => act(async () => root.unmount())
  await flush(1)
  return host
}
const text = () => document.querySelector('[data-node-update-banner]')?.textContent ?? ''

test("a phone's only node updating: the banner follows the relay's stage, nothing reads as an error, and it ends on the new version", async () => {
  let at: StageId | null = null
  const reader = vi.fn(
    async (_e: string): Promise<NodeStage> =>
      at === null ? { state: 'unknown' } : { state: 'known', stage_id: 'u', last: { stage: at, version: '2.44.1', target_version: '2.44.2', error: null, at_ms: NOW }, history: [], updated_ms: NOW },
  )
  setNodeStageReader(reader)
  useUpdateWindow.getState().begin('', '2.44.1', '2.44.2', NOW + 600_000, { engine: 'e1', name: 'mac-studio', now: NOW })
  await mount()
  expect(text()).toContain('Updating mac-studio · Downloading. This phone reconnects by itself.')
  expect(document.querySelector('[data-node-update-banner]')?.getAttribute('role')).toBe('status')
  expect(document.querySelector('ol[aria-label="Update progress"]')).not.toBeNull()

  for (const [stage, word] of [['installing', 'Installing'], ['restarting', 'Restarting'], ['starting', 'Starting']] as const) {
    at = stage
    await flush(2_000)
    expect(text()).toContain(`Updating mac-studio · ${word}. This phone reconnects by itself.`)
  }
  expect(reader).toHaveBeenCalledWith('e1')
  expect(document.body.textContent).not.toMatch(/error|failed|disconnected|Reconnecting\b/i)
  expect(document.querySelector('[role="alert"]')).toBeNull()
  expect(engineUpdating(useUpdateWindow.getState().windows, 'e1')).toBe(true)

  // The socket is back and the node answers on the new version: the banner says so, then clears itself.
  at = 'ready'
  api.node_update_status.mockImplementation(async () => status({ state: 'up_to_date', current_version: '2.44.2' }))
  await flush(2_000)
  expect(text()).toBe('Updated mac-studio to v2.44.2.')
  expect(engineUpdating(useUpdateWindow.getState().windows, 'e1')).toBe(false)
  await flush(7_000)
  expect(document.querySelector('[data-node-update-banner]')).toBeNull()
  expect(useUpdateWindow.getState().windows['']).toBeUndefined()
})

test('no word within the window: the banner says so and offers Keep waiting; it is still no error', async () => {
  useUpdateWindow.getState().begin('', '2.44.1', '2.44.2', NOW + 60_000, { engine: 'e1', name: 'mac-studio', now: NOW })
  await mount()
  await flush(61_000)
  expect(text()).toMatch(/No word from mac-studio yet\. No word since Restarting at \d{1,2}:\d{2}/)
  const wait = [...document.querySelectorAll('button')].find((b) => b.textContent === 'Keep waiting')!
  await act(async () => void wait.click())
  expect(text()).toContain('Updating mac-studio')
  expect(document.querySelector('[role="alert"]')).toBeNull()
})

test('the banner follows the engine on screen: an update of another engine of the device leaves it alone', async () => {
  useEngines.setState({ engines: [engine('e1'), engine('e2')], active: 'e2' })
  useUpdateWindow.getState().begin('', '2.44.1', '2.44.2', NOW + 600_000, { engine: 'e1', name: 'mac-studio', now: NOW })
  await mount()
  expect(document.querySelector('[data-node-update-banner]')).toBeNull()
})
