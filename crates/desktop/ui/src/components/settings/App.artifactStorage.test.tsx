import './test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import type * as PlatformModule from '@/lib/platform'
import type * as RpcModule from '@/lib/rpc'
import type * as TauriModule from '@/lib/tauri'
import type * as ConnectionModule from '@/store/connection'
import {
  ARTIFACT_STORAGE_METHOD,
  formatArtifactStorageBreakdown,
  type ArtifactStorageStats,
} from '@/lib/artifactStorage'

notifyManager.setScheduler(queueMicrotask)

const hoisted = vi.hoisted(() => {
  const mockRpcCall = vi.fn<(method: string, params: unknown[]) => Promise<unknown>>()
  const mockApi = {
    update_status: vi.fn(async () => null),
    documents_status: vi.fn(async () => null),
    update_settings_get: vi.fn(async () => ({ channel: 'stable', enabled: true })),
    update_settings_set: vi.fn(async (channel: 'stable' | 'dev') => ({ channel, enabled: true })),
  }
  const mockInfo = {
    name: 'studio',
    version: '2.33.5',
    data_dir: '/Users/sky/.theuth',
  } as unknown as Info
  const state = {
    connectionStore: undefined as unknown as ConnectionModule.ConnectionApi,
  }
  return { mockRpcCall, mockApi, mockInfo, state }
})

function makeDiscovery(methods: string[]): Discovery {
  const document = {
    openrpc: '1.3.2',
    info: { title: 'theuth', version: '2.33.5' },
    methods: methods.map((name) => ({
      name,
      params: [],
      result: { schema: {}, 'x-theuth-receiverSchema': {} },
    })),
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor: 0 },
      plugins: [],
      events: [],
      subscriptions: [],
    },
  } as unknown as DiscoveryDocument
  return {
    phase: 'ready',
    capabilities: {
      serverVersion: '2.33.5',
      protocolVersion: { major: 1, minor: 0 },
      schemaHash: '0'.repeat(64),
      plugins: [],
    },
    document,
    unavailable: new Set(),
  }
}

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof RpcModule>()),
  useApi: () => hoisted.mockApi as unknown as Api,
}))

vi.mock('@/lib/platform', async (original) => ({
  ...(await original<typeof PlatformModule>()),
  isDesktop: () => false,
}))

vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<typeof TauriModule>()),
  isTauri: () => false,
}))

vi.mock('@/components/onboarding/OnboardingHost', () => ({ useOnboardingHere: () => false }))

vi.mock('@/store/connection', async (original) => {
  const mod = await original<typeof ConnectionModule>()
  hoisted.state.connectionStore = mod.createConnection()
  return {
    ...mod,
    useConnection: (selector: (s: ReturnType<ConnectionModule.ConnectionApi['getState']>) => unknown) =>
      selector(hoisted.state.connectionStore.getState()),
  }
})

import { App } from './App'

const flush = () => new Promise<void>((r) => setTimeout(r, 0))

let root: Root | undefined

async function mountApp() {
  const div = document.createElement('div')
  document.body.append(div)
  root = createRoot(div)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root!.render(
      <QueryClientProvider client={qc}>
        <App />
      </QueryClientProvider>,
    )
    await flush()
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  hoisted.state.connectionStore.setState({
    info: hoisted.mockInfo,
    client: { call: hoisted.mockRpcCall } as unknown as RpcClient,
    api: hoisted.mockApi as unknown as Api,
    discovery: makeDiscovery(['update_status', 'documents_status', ARTIFACT_STORAGE_METHOD]),
  })
})

afterEach(async () => {
  await act(async () => {
    root?.unmount()
    await flush()
  })
  root = undefined
  document.body.innerHTML = ''
})

describe('Settings › General › App › Artifact storage row', () => {
  it('formats per-kind breakdown largest first and handles empty storage', () => {
    expect(formatArtifactStorageBreakdown({ kinds: [], total_bytes: 0 })).toBe(
      'No artifacts stored yet.',
    )
    expect(
      formatArtifactStorageBreakdown({
        total_bytes: 95_000_000,
        kinds: [
          { kind: 'audio', bytes: 3_200_000, count: 5 },
          { kind: 'video', bytes: 80_000_000, count: 3 },
          { kind: 'image', bytes: 11_800_000, count: 14 },
          { kind: 'empty', bytes: 0, count: 0 },
        ],
      }),
    ).toBe('video 80.0 MB (3) · image 11.8 MB (14) · audio 3.2 MB (5)')
  })

  it('renders total bytes and per-kind breakdown when artifacts.storage_stats is supported', async () => {
    const stats: ArtifactStorageStats = {
      total_bytes: 45_600_000,
      kinds: [
        { kind: 'image', bytes: 10_600_000, count: 12 },
        { kind: 'video', bytes: 35_000_000, count: 2 },
      ],
    }
    hoisted.mockRpcCall.mockResolvedValueOnce(stats)

    await mountApp()

    expect(hoisted.mockRpcCall).toHaveBeenCalledWith(ARTIFACT_STORAGE_METHOD, [])
    expect(document.body.textContent).toContain('Artifact storage')
    expect(document.body.textContent).toContain('45.6 MB')
    expect(document.body.textContent).toContain('video 35.0 MB (2) · image 10.6 MB (12)')
  })

  it('omits the row and skips RPC when artifacts.storage_stats is not advertised', async () => {
    hoisted.state.connectionStore.setState({
      discovery: makeDiscovery(['update_status', 'documents_status']),
    })

    await mountApp()

    expect(hoisted.mockRpcCall).not.toHaveBeenCalled()
    expect(document.body.textContent).not.toContain('Artifact storage')
  })
})
