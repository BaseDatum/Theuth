import './test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { RpcError } from '@/rpc/client'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import type * as PlatformModule from '@/lib/platform'
import type * as RpcModule from '@/lib/rpc'
import type * as TauriModule from '@/lib/tauri'
import type * as ConnectionModule from '@/store/connection'
import { useUpdate } from '@/lib/update'
import { getUpdateSettings, setUpdateChannel, type UpdateSettings } from '@/lib/updateChannel'

// React Query notifies observers on a macrotask by default; on a microtask they settle inside one `act`.
notifyManager.setScheduler(queueMicrotask)

const hoisted = vi.hoisted(() => {
  const mockCheckUpdate = vi.fn<() => Promise<string | null>>(async () => null)
  const mockInstallUpdate = vi.fn<() => Promise<void>>(async () => undefined)
  const mockApi = {
    update_status: vi.fn(async () => null),
    documents_status: vi.fn(async () => ({ found: true, path: '/usr/local/bin/theuth-documents', version: '1.0.0' })),
    update_settings_get: vi.fn<() => Promise<UpdateSettings>>(async () => ({ channel: 'stable', enabled: true })),
    update_settings_set: vi.fn<(channel: 'stable' | 'dev') => Promise<UpdateSettings>>(async (channel) => ({
      channel,
      enabled: true,
    })),
  }
  const mockInfo = {
    name: 'test-node',
    version: '2.33.5',
    data_dir: '/Users/sky/.theuth',
  } as unknown as Info
  const state = {
    isDesktop: true,
    isTauri: true,
    connectionStore: undefined as unknown as ConnectionModule.ConnectionApi,
  }
  return { mockCheckUpdate, mockInstallUpdate, mockApi, mockInfo, state }
})

const { mockCheckUpdate, mockApi, mockInfo, state } = hoisted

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

const ALL_METHODS = ['update_status', 'documents_status', 'update_settings_get', 'update_settings_set']

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof RpcModule>()),
  useApi: () => hoisted.mockApi as unknown as Api,
}))

vi.mock('@/lib/platform', async (original) => ({
  ...(await original<typeof PlatformModule>()),
  isDesktop: () => hoisted.state.isDesktop,
}))

vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<typeof TauriModule>()),
  isTauri: () => hoisted.state.isTauri,
  checkUpdate: () => hoisted.mockCheckUpdate(),
  installUpdate: () => hoisted.mockInstallUpdate(),
}))

vi.mock('@tauri-apps/api/app', () => ({
  getVersion: async () => '2.33.5',
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: async () => () => {},
}))

vi.mock('@tauri-apps/plugin-autostart', () => ({
  isEnabled: async () => false,
  enable: async () => undefined,
  disable: async () => undefined,
}))

vi.mock('@/components/onboarding/OnboardingHost', () => ({
  useOnboardingHere: () => false,
}))

vi.mock('@/components/settings/Licences', () => ({
  Licences: () => null,
}))

vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  const { useStore } = await import('zustand')
  const store = m.createConnection()
  store.setState({
    state: 'open',
    info: hoisted.mockInfo,
    api: hoisted.mockApi as unknown as Api,
  })
  hoisted.state.connectionStore = store
  const hook = Object.assign(
    <T,>(select: (s: ReturnType<typeof store.getState>) => T) => useStore(store, select),
    store,
  )
  return { ...m, useConnection: hook }
})

// Import component after mocks are declared.
const { App } = await import('./App')

describe('updateChannel RPC wrapper', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    state.connectionStore.setState({ api: mockApi as unknown as Api })
  })

  it('calls update_settings_get and update_settings_set with expected shapes', async () => {
    mockApi.update_settings_get.mockResolvedValueOnce({ channel: 'dev', enabled: true })
    const current = await getUpdateSettings()
    expect(current).toEqual({ channel: 'dev', enabled: true })
    expect(mockApi.update_settings_get).toHaveBeenCalledTimes(1)

    mockApi.update_settings_set.mockResolvedValueOnce({ channel: 'stable', enabled: true })
    const updated = await setUpdateChannel('stable')
    expect(updated).toEqual({ channel: 'stable', enabled: true })
    expect(mockApi.update_settings_set).toHaveBeenCalledWith('stable')
  })
})

describe('Settings › General › App update channel', () => {
  let host: HTMLDivElement
  let root: Root

  async function renderApp() {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    await act(async () => {
      root.render(
        <QueryClientProvider client={qc}>
          <App />
        </QueryClientProvider>,
      )
    })
    // Flush query resolution microtasks.
    await act(async () => {
      await Promise.resolve()
    })
  }

  function findToggleButton(label: 'Stable' | 'Dev'): HTMLButtonElement {
    const btn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent?.trim() === label)
    if (!btn) throw new Error(`Button "${label}" not found`)
    return btn
  }

  beforeEach(() => {
    vi.clearAllMocks()
    state.isDesktop = true
    state.isTauri = true
    useUpdate.setState({ pending: null })
    mockApi.update_status.mockResolvedValue(null)
    mockApi.documents_status.mockResolvedValue({ found: true, path: '/usr/local/bin/theuth-documents', version: '1.0.0' })
    mockApi.update_settings_get.mockResolvedValue({ channel: 'stable', enabled: true })
    mockApi.update_settings_set.mockImplementation(async (channel) => ({ channel, enabled: true }))
    mockCheckUpdate.mockResolvedValue(null)
    state.connectionStore.setState({
      state: 'open',
      info: mockInfo,
      api: mockApi as unknown as Api,
      discovery: makeDiscovery(ALL_METHODS),
    })
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
  })

  afterEach(async () => {
    await act(async () => {
      root.unmount()
    })
    host.remove()
  })

  it('loads update settings on mount and shows Stable subtext', async () => {
    await renderApp()
    expect(mockApi.update_settings_get).toHaveBeenCalledTimes(1)
    expect(host.textContent).toContain('Update channel')
    expect(host.textContent).toContain('Releases from GitHub CD.')
    expect(findToggleButton('Stable').getAttribute('data-state')).toBe('on')
    expect(findToggleButton('Dev').getAttribute('data-state')).toBe('off')
  })

  it('switches to Dev, displays returned channel + subtext, and triggers desktop check_update', async () => {
    mockCheckUpdate.mockResolvedValueOnce('2.33.5-dev.202611301351')
    await renderApp()

    await act(async () => {
      findToggleButton('Dev').click()
    })
    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApi.update_settings_set).toHaveBeenCalledWith('dev')
    expect(mockCheckUpdate).toHaveBeenCalledTimes(1)
    expect(findToggleButton('Dev').getAttribute('data-state')).toBe('on')
    expect(findToggleButton('Stable').getAttribute('data-state')).toBe('off')
    expect(host.textContent).toContain('Local builds from latest-dev.json; newer stable releases still install.')
    expect(useUpdate.getState().pending).toBe('2.33.5-dev.202611301351')
    expect(host.textContent).toContain('Install and restart')
  })

  it('switches back from Dev to Stable and displays the returned value', async () => {
    mockApi.update_settings_get.mockResolvedValueOnce({ channel: 'dev', enabled: true })
    mockApi.update_settings_set.mockResolvedValueOnce({ channel: 'stable', enabled: true })
    await renderApp()

    expect(findToggleButton('Dev').getAttribute('data-state')).toBe('on')
    expect(host.textContent).toContain('Local builds from latest-dev.json; newer stable releases still install.')

    await act(async () => {
      findToggleButton('Stable').click()
    })
    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApi.update_settings_set).toHaveBeenCalledWith('stable')
    expect(mockCheckUpdate).toHaveBeenCalledTimes(1)
    expect(findToggleButton('Stable').getAttribute('data-state')).toBe('on')
    expect(host.textContent).toContain('Releases from GitHub CD.')
  })

  it('ignores clicking the already-selected channel', async () => {
    await renderApp()

    await act(async () => {
      findToggleButton('Stable').click()
    })

    expect(mockApi.update_settings_set).not.toHaveBeenCalled()
    expect(findToggleButton('Stable').getAttribute('data-state')).toBe('on')
  })

  it('shows an inline error and reverts to the prior channel on failure', async () => {
    mockApi.update_settings_set.mockRejectedValueOnce(new Error('config.yaml is read-only'))
    await renderApp()

    await act(async () => {
      findToggleButton('Dev').click()
    })
    await act(async () => {
      await Promise.resolve()
    })

    expect(mockApi.update_settings_set).toHaveBeenCalledWith('dev')
    expect(mockCheckUpdate).not.toHaveBeenCalled()
    expect(findToggleButton('Stable').getAttribute('data-state')).toBe('on')
    expect(findToggleButton('Dev').getAttribute('data-state')).toBe('off')
    expect(host.textContent).toContain('Releases from GitHub CD.')
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('config.yaml is read-only')
  })

  it('hides the row when discovery reports an older daemon without update_settings RPCs', async () => {
    state.connectionStore.setState({
      discovery: makeDiscovery(['update_status', 'documents_status']),
    })

    await renderApp()

    expect(mockApi.update_settings_get).not.toHaveBeenCalled()
    expect(host.textContent).not.toContain('Update channel')
  })

  it('hides the row when a legacy daemon returns Method not found (-32601)', async () => {
    state.connectionStore.setState({
      discovery: { phase: 'legacy', capabilities: null, document: null, unavailable: new Set() },
    })
    mockApi.update_settings_get.mockRejectedValueOnce(new RpcError(-32601, 'Method not found'))

    await renderApp()

    expect(mockApi.update_settings_get).toHaveBeenCalledTimes(1)
    expect(host.textContent).not.toContain('Update channel')
  })
})
