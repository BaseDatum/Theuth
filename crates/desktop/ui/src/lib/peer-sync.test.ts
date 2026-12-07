import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { PeerSync, SnapshotProgress } from '@/rpc/bindings/method.sessionsync.receiver'
import { type Discovery, disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import {
  BOOTSTRAPPING_LABEL,
  PEER_SYNC_BOOTSTRAPPING_MS,
  PEER_SYNC_IDLE_MS,
  bootstrappingLabel,
  isPeerBootstrapping,
  isSnapshotRunning,
  peerSyncBadge,
  peerSyncById,
  peerSyncQueryKey,
  snapshotLine,
  snapshotPercent,
  upgradeRequired,
  usePeerSync,
} from './peer-sync'

const sessionsSync = vi.fn<() => Promise<PeerSync[]>>(async () => [])

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({ sessions_sync: sessionsSync }),
}))

const discoveryWith = (methods: string[]): Discovery => ({
  phase: 'ready',
  capabilities: null,
  unavailable: new Set(),
  document: {
    openrpc: '1.3.2',
    info: { title: 'test', version: '0.0.0' },
    methods: methods.map((name) => ({ name, params: [], result: { schema: true, 'x-theuth-receiverSchema': true } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  },
})

const syncRow = (over: Partial<PeerSync> = {}): PeerSync => ({
  peer: 'cloud-1',
  up: true,
  head: 1000,
  acked: 0,
  behind_out: 1000,
  held: false,
  held_by_peer: false,
  ...over,
})

test('isPeerBootstrapping: true only for unheld peer with head > 0 and acked null/undefined/0', () => {
  // Freshly connected before Hello (`acked: null`) and after Hello while snapshot is in flight (`acked: 0`).
  expect(isPeerBootstrapping(syncRow({ acked: 0, behind_out: 1000 }))).toBe(true)
  expect(isPeerBootstrapping(syncRow({ up: false, acked: null, behind_out: null }))).toBe(true)
  expect(isPeerBootstrapping(syncRow({ acked: undefined }))).toBe(true)

  // Initial snapshot already landed (`acked > 0`), even if still catching up on recent rows.
  expect(isPeerBootstrapping(syncRow({ acked: 1, behind_out: 999 }))).toBe(false)
  expect(isPeerBootstrapping(syncRow({ acked: 1000, behind_out: 0 }))).toBe(false)

  // Empty mesh (`head === 0`): nothing to bootstrap.
  expect(isPeerBootstrapping(syncRow({ head: 0, acked: 0, behind_out: 0 }))).toBe(false)
  expect(isPeerBootstrapping(syncRow({ head: 0, acked: null, behind_out: null }))).toBe(false)

  // Older-schema peer held by us: not bootstrapping.
  expect(isPeerBootstrapping(syncRow({ held: true, acked: 0 }))).toBe(false)
  expect(isPeerBootstrapping(syncRow({ held: true, acked: null }))).toBe(false)

  // Missing entry.
  expect(isPeerBootstrapping(undefined)).toBe(false)
})

test('peerSyncById and bootstrappingLabel', () => {
  const a = syncRow({ peer: 'a', acked: 0 })
  const b = syncRow({ peer: 'b', acked: 500 })
  const map = peerSyncById([a, b])
  expect(map.get('a')).toEqual(a)
  expect(map.get('b')).toEqual(b)
  expect(map.get('missing')).toBeUndefined()
  expect(peerSyncById(undefined).size).toBe(0)
  expect(bootstrappingLabel(a)).toBe(BOOTSTRAPPING_LABEL)
  expect(BOOTSTRAPPING_LABEL).toBe('Syncing mesh history…')
})

let root: Root | null = null

beforeEach(() => {
  vi.clearAllMocks()
  sessionsSync.mockResolvedValue([])
  useConnection.getState().setDiscovery(discoveryWith(['sessions_sync']))
})

afterEach(async () => {
  if (root) {
    await act(async () => root?.unmount())
    root = null
  }
  useConnection.getState().setDiscovery(disconnected())
  document.body.innerHTML = ''
  vi.useRealTimers()
})

test('usePeerSync: degrades to empty map when engine lacks sessions_sync capability', async () => {
  useConnection.getState().setDiscovery(discoveryWith(['mesh_status']))
  let result!: ReturnType<typeof usePeerSync>
  function Probe() {
    result = usePeerSync()
    return null
  }
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(Probe))))
  expect(sessionsSync).not.toHaveBeenCalled()
  expect(result.byPeer.size).toBe(0)
  expect(result.anyBootstrapping).toBe(false)
  expect(result.data).toBeUndefined()
})

test('usePeerSync: polls every 3 s while bootstrapping and slows to 30 s once acked > 0', async () => {
  vi.useFakeTimers()
  const flush = async (ms = 0) => {
    if (ms > 0) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ms)
      })
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
  }
  sessionsSync.mockResolvedValue([syncRow({ peer: 'cloud-1', head: 1000, acked: 0 })])
  let result!: ReturnType<typeof usePeerSync>
  function Probe() {
    result = usePeerSync()
    return null
  }
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(Probe))))
  await flush()
  expect(sessionsSync).toHaveBeenCalledTimes(1)
  expect(result.anyBootstrapping).toBe(true)
  expect(result.byPeer.get('cloud-1')?.acked).toBe(0)

  // Fast 3 s polling while bootstrapping.
  const settled = [syncRow({ peer: 'cloud-1', head: 1000, acked: 1000, behind_out: 0 })]
  sessionsSync.mockResolvedValue(settled)
  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(2)
  expect(qc.getQueryData(peerSyncQueryKey)).toEqual(settled)
  expect(result.anyBootstrapping).toBe(false)
  expect(result.byPeer.get('cloud-1')?.acked).toBe(1000)

  // Once settled, no poll at 3 s; next poll happens at 30 s.
  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(2)
  await flush(PEER_SYNC_IDLE_MS - PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(3)
  expect(qc.getQueryData(peerSyncQueryKey)).toHaveLength(1)
})

const NOW = Date.UTC(2026, 0, 5, 14, 30, 0)
const at = (ms: number) => new Date(ms).toISOString()
/** `HH:mm` of an instant in the machine's own zone, as the UI prints it. */
const hhmm = (ms: number) => `${String(new Date(ms).getHours()).padStart(2, '0')}:${String(new Date(ms).getMinutes()).padStart(2, '0')}`
const n = (v: number) => v.toLocaleString()
const snap = (over: Partial<SnapshotProgress> = {}): SnapshotProgress => ({
  state: 'running',
  chunks_acked: 310,
  rows_acked: 1_240_000,
  rows_total_est: 2_000_000,
  started: at(NOW - 600_000),
  last_ack: at(NOW - 2_000),
  rows_per_sec: 4_100,
  ...over,
})
const withSnap = (over: Partial<SnapshotProgress> = {}, row: Partial<PeerSync> = {}) => syncRow({ snapshot: snap(over), ...row })

test('snapshotPercent: rows_acked of rows_total_est, clamped to 0..99 while running; null when there is no usable total', () => {
  expect(snapshotPercent(withSnap({ rows_acked: 0 }))).toBe(0)
  expect(snapshotPercent(withSnap())).toBe(62)
  expect(snapshotPercent(withSnap({ rows_acked: 1, rows_total_est: 3 }))).toBe(33)
  // Never 100 while the copy still runs, even at or past the estimate's edge.
  expect(snapshotPercent(withSnap({ rows_acked: 1_999_999 }))).toBe(99)
  expect(snapshotPercent(withSnap({ rows_acked: 2_000_000 }))).toBe(99)
  // Unknown, zero, or an estimate the copy already passed: indeterminate.
  expect(snapshotPercent(withSnap({ rows_total_est: null }))).toBeNull()
  expect(snapshotPercent(withSnap({ rows_total_est: undefined }))).toBeNull()
  expect(snapshotPercent(withSnap({ rows_total_est: 0 }))).toBeNull()
  expect(snapshotPercent(withSnap({ rows_acked: 2_000_001 }))).toBeNull()
  // Not running, or an older engine without the field.
  expect(snapshotPercent(withSnap({ state: 'done' }))).toBeNull()
  expect(snapshotPercent(withSnap({ state: 'failed' }))).toBeNull()
  expect(snapshotPercent(syncRow())).toBeNull()
  expect(snapshotPercent(syncRow({ snapshot: null }))).toBeNull()
  expect(snapshotPercent(undefined)).toBeNull()
})

test('snapshotLine running: numbers left, rate and last ack right; each part dropped when its field is null', () => {
  expect(snapshotLine(withSnap(), NOW)).toEqual({
    left: `${n(1_240_000)} of ~${n(2_000_000)} rows · 310 chunks`,
    right: `${n(4_100)} rows/s · last ack 2s ago`,
  })
  expect(snapshotLine(withSnap({ rows_total_est: null, rows_acked: 85_000, chunks_acked: 21, rows_per_sec: 3_300, last_ack: at(NOW - 1_000) }), NOW)).toEqual({
    left: `${n(85_000)} rows · 21 chunks (total unknown)`,
    right: `${n(3_300)} rows/s · last ack 1s ago`,
  })
  // A total the copy already passed reads as unknown, like the bar.
  expect(snapshotLine(withSnap({ rows_total_est: 10 }), NOW)?.left).toBe(`${n(1_240_000)} rows · 310 chunks (total unknown)`)
  expect(snapshotLine(withSnap({ chunks_acked: 1 }), NOW)?.left).toBe(`${n(1_240_000)} of ~${n(2_000_000)} rows · 1 chunk`)
  expect(snapshotLine(withSnap({ rows_per_sec: null }), NOW)?.right).toBe('last ack 2s ago')
  expect(snapshotLine(withSnap({ last_ack: null }), NOW)?.right).toBe(`${n(4_100)} rows/s`)
  expect(snapshotLine(withSnap({ last_ack: null, rows_per_sec: undefined }), NOW)?.right).toBeNull()
  expect(snapshotLine(withSnap({ last_ack: 'not a date', rows_per_sec: null }), NOW)?.right).toBeNull()
  expect(snapshotLine(withSnap({ rows_per_sec: 4_100.6, last_ack: at(NOW + 5_000) }), NOW)?.right).toBe(`${n(4_101)} rows/s · last ack 0s ago`)
  expect(snapshotLine(undefined, NOW)).toBeNull()
  expect(snapshotLine(syncRow(), NOW)).toBeNull()
})

test('snapshotLine failed and done', () => {
  const started = NOW - 3_600_000
  expect(snapshotLine(withSnap({ state: 'failed', rows_acked: 410_000, started: at(started), last_ack: at(NOW - 180_000) }), NOW)).toEqual({
    left: `Stopped at ${n(410_000)} of ~${n(2_000_000)} rows · started ${hhmm(started)}`,
    right: 'last ack 3m ago',
  })
  expect(snapshotLine(withSnap({ state: 'failed', rows_total_est: null, last_ack: null, started: at(started) }), NOW)).toEqual({
    left: `Stopped at ${n(1_240_000)} rows · started ${hhmm(started)}`,
    right: null,
  })
  const finished = NOW - 60_000
  expect(snapshotLine(withSnap({ state: 'done', rows_acked: 2_000_000, last_ack: at(finished) }), NOW)).toEqual({
    left: `History copied ${hhmm(finished)} · ${n(2_000_000)} rows`,
    right: null,
  })
  // No last ack on a finished copy: the start time stands in.
  expect(snapshotLine(withSnap({ state: 'done', last_ack: null, started: at(started) }), NOW)?.left).toBe(`History copied ${hhmm(started)} · ${n(1_240_000)} rows`)
})

test('peerSyncBadge: Upgrade required beats a running or failed snapshot; running is warn, failed is danger; quiet otherwise', () => {
  const msg = 'peer 7f3a91c2 does not support chunked snapshots; upgrade it to v2.42.2 or later'
  expect(upgradeRequired(syncRow({ upgrade_required: msg }))).toBe(msg)
  expect(upgradeRequired(syncRow({ upgrade_required: '' }))).toBeNull()
  expect(upgradeRequired(syncRow({ upgrade_required: '  ' }))).toBeNull()
  expect(upgradeRequired(syncRow({ upgrade_required: null }))).toBeNull()
  expect(upgradeRequired(syncRow())).toBeNull()
  expect(upgradeRequired(undefined)).toBeNull()

  expect(peerSyncBadge(syncRow({ upgrade_required: msg }))).toEqual({ kind: 'upgrade', text: 'Upgrade required', tone: 'bad' })
  expect(peerSyncBadge(withSnap({}, { upgrade_required: msg }))).toEqual({ kind: 'upgrade', text: 'Upgrade required', tone: 'bad' })
  expect(peerSyncBadge(withSnap({ state: 'failed' }, { upgrade_required: msg }))?.kind).toBe('upgrade')
  expect(peerSyncBadge(withSnap())).toEqual({ kind: 'copying', text: 'Copying history… 62%', tone: 'warn' })
  expect(peerSyncBadge(withSnap({ rows_total_est: null }))).toEqual({ kind: 'copying', text: 'Copying history…', tone: 'warn' })
  expect(peerSyncBadge(withSnap({ rows_total_est: 0 }))?.text).toBe('Copying history…')
  expect(peerSyncBadge(withSnap({ rows_acked: 5_000_000 }))?.text).toBe('Copying history…')
  expect(peerSyncBadge(withSnap({ rows_acked: 2_000_000 }))?.text).toBe('Copying history… 99%')
  expect(peerSyncBadge(withSnap({ state: 'failed' }))).toEqual({ kind: 'failed', text: 'Snapshot failed', tone: 'bad' })
  expect(peerSyncBadge(withSnap({ state: 'done' }))).toBeNull()
  expect(peerSyncBadge(syncRow())).toBeNull()
  expect(peerSyncBadge(undefined)).toBeNull()
  expect(isSnapshotRunning(withSnap())).toBe(true)
  expect(isSnapshotRunning(withSnap({ state: 'done' }))).toBe(false)
  expect(isSnapshotRunning(undefined)).toBe(false)
})

test('isPeerBootstrapping ignores the snapshot fields: rows without them, and with them, answer from head/acked/held alone', () => {
  expect(isPeerBootstrapping(withSnap({}, { acked: 0 }))).toBe(true)
  expect(isPeerBootstrapping(withSnap({ state: 'done' }, { acked: 1000, behind_out: 0 }))).toBe(false)
  expect(isPeerBootstrapping(syncRow({ snapshot: null, upgrade_required: null, acked: 0 }))).toBe(true)
})

test('usePeerSync: keeps the 3 s poll while a snapshot runs even after acked > 0, and returns to 30 s once it is done', async () => {
  vi.useFakeTimers()
  const flush = async (ms = 0) => {
    if (ms > 0) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ms)
      })
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
  }
  // acked > 0: isPeerBootstrapping is false, so only the running snapshot can keep the fast poll.
  const running = [withSnap({}, { acked: 500, behind_out: 500 })]
  sessionsSync.mockResolvedValue(running)
  let result!: ReturnType<typeof usePeerSync>
  function Probe() {
    result = usePeerSync()
    return null
  }
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(Probe))))
  await flush()
  expect(sessionsSync).toHaveBeenCalledTimes(1)
  expect(result.anyBootstrapping).toBe(false)
  expect(result.byPeer.get('cloud-1')?.snapshot?.state).toBe('running')

  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(2)
  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(3)

  // The copy finishes: the next poll sees `done` and the cadence drops to 30 s.
  sessionsSync.mockResolvedValue([withSnap({ state: 'done' }, { acked: 1000, behind_out: 0 })])
  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(4)
  expect(result.byPeer.get('cloud-1')?.snapshot?.state).toBe('done')
  await flush(PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(4)
  await flush(PEER_SYNC_IDLE_MS - PEER_SYNC_BOOTSTRAPPING_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(5)
})

test('usePeerSync: a done or failed snapshot alone does not speed up polling', async () => {
  vi.useFakeTimers()
  const flush = async (ms: number) => {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms)
    })
  }
  sessionsSync.mockResolvedValue([withSnap({ state: 'failed' }, { acked: 400, behind_out: 600 }), withSnap({ state: 'done' }, { peer: 'b', acked: 1000, behind_out: 0 })])
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  function Probe() {
    usePeerSync()
    return null
  }
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(Probe))))
  await flush(1)
  expect(sessionsSync).toHaveBeenCalledTimes(1)
  await flush(PEER_SYNC_BOOTSTRAPPING_MS * 2)
  expect(sessionsSync).toHaveBeenCalledTimes(1)
  await flush(PEER_SYNC_IDLE_MS)
  expect(sessionsSync).toHaveBeenCalledTimes(2)
})
