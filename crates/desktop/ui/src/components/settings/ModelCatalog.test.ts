import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import {
  catalogAutoRefreshText,
  catalogDiffLines,
  catalogErrorText,
  catalogFetchedText,
  catalogSourceText,
  catalogToastText,
} from '@/components/settings/model-catalog'
import type {
  ModelCatalogRefreshResult,
  ModelCatalogStatus,
} from '@/components/settings/model-catalog-contract'
import { queryKeys } from '@/lib/rpc'
import type * as Rpc from '@/lib/rpc'
import { disconnected, type DiscoveryDocument } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { ModelCatalog } from './ModelCatalog'

const makeStatus = (over: Partial<ModelCatalogStatus> = {}): ModelCatalogStatus => ({
  source: 'bundled',
  fetched_at_ms: null,
  last_attempt_at_ms: null,
  last_error: null,
  last_error_at_ms: null,
  etag: null,
  provider_count: 24,
  model_count: 412,
  auto_refresh: true,
  refresh_interval_hours: 24,
  refreshing: false,
  last_changed_at_ms: null,
  last_diff: [],
  ...over,
})

const api = vi.hoisted(() => ({
  model_catalog_status: vi.fn(async () => ({}) as ModelCatalogStatus),
  refresh_model_catalog: vi.fn(async () => ({}) as ModelCatalogRefreshResult),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

let host: HTMLDivElement | null = null
let root: Root | null = null

async function renderCatalog(client: QueryClient): Promise<HTMLDivElement> {
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client }, createElement(ModelCatalog))))
  return host
}

beforeEach(() => {
  vi.clearAllMocks()
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
})

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount())
    root = null
  }
  host?.remove()
  host = null
  useConnection.setState({ discovery: disconnected() })
})

test('formats source, fetched time, auto-refresh, error, diff lines, and toast strings', () => {
  expect(catalogSourceText(makeStatus({ source: 'fetched', provider_count: 24, model_count: 412 }))).toBe(
    'Live catalog (models.dev) · 24 providers, 412 models',
  )
  expect(catalogSourceText(makeStatus({ source: 'bundled', provider_count: 1, model_count: 1 }))).toBe(
    'Bundled catalog (offline fallback) · 1 provider, 1 model',
  )

  const now = 1_798_146_000_000
  expect(catalogFetchedText(null, now)).toBe('Never fetched')
  expect(catalogFetchedText(now - 10_000, now)).toBe('Last fetched just now')
  expect(catalogFetchedText(now + 5_000, now)).toBe('Last fetched just now')
  expect(catalogFetchedText(now - 5 * 60_000, now)).toBe('Last fetched 5m ago')
  expect(catalogFetchedText(now - 3 * 3_600_000, now)).toBe('Last fetched 3h ago')
  expect(catalogFetchedText(now - 2 * 86_400_000, now)).toBe('Last fetched 2d ago')

  expect(catalogAutoRefreshText({ auto_refresh: true, refresh_interval_hours: 24 })).toBe('Auto-refresh every 24h')
  expect(catalogAutoRefreshText({ auto_refresh: false, refresh_interval_hours: 24 })).toBe('Auto-refresh off')
  expect(catalogAutoRefreshText({ auto_refresh: true, refresh_interval_hours: 0 })).toBe('Auto-refresh off')

  expect(catalogErrorText('HTTP 403 Forbidden')).toBe(
    'Last refresh failed: HTTP 403 Forbidden (using last good catalog)',
  )

  expect(
    catalogDiffLines([
      { provider: 'empty', added: [], removed: [] },
      { provider: 'anthropic', added: ['m1', 'm2', 'm3', 'm4', 'm5'], removed: ['old-1'] },
      { provider: 'openai', added: [], removed: ['legacy-a', 'legacy-b'] },
    ]),
  ).toEqual([
    'anthropic: +5 (m1, m2, m3, m4, +1 more), −1 (old-1)',
    'openai: −2 (legacy-a, legacy-b)',
  ])

  const status = makeStatus({ source: 'fetched' })
  expect(catalogToastText({ outcome: 'not_modified', diff: [], status })).toBe('Model catalog is up to date')
  expect(
    catalogToastText({
      outcome: 'updated',
      diff: [{ provider: 'anthropic', added: ['claude-opus-5-6', 'claude-sonnet-5-6'], removed: [] }],
      status,
    }),
  ).toBe('Model catalog updated (+2, −0 across 1 provider)')
  expect(
    catalogToastText({
      outcome: 'updated',
      diff: [
        { provider: 'anthropic', added: ['claude-opus-5-6'], removed: [] },
        { provider: 'openai', added: [], removed: ['gpt-3.5', 'gpt-4-0314'] },
      ],
      status,
    }),
  ).toBe('Model catalog updated (+1, −2 across 2 providers)')
})

test('renders live catalog status, error banner, and last diff', async () => {
  const liveStatus = makeStatus({
    source: 'fetched',
    fetched_at_ms: Date.now() - 5 * 60_000,
    last_attempt_at_ms: Date.now() - 60_000,
    last_error: 'HTTP 403 Forbidden',
    last_error_at_ms: Date.now() - 60_000,
    provider_count: 24,
    model_count: 412,
    auto_refresh: true,
    refresh_interval_hours: 24,
    last_changed_at_ms: Date.now() - 5 * 60_000,
    last_diff: [{ provider: 'anthropic', added: ['claude-opus-5-6'], removed: [] }],
  })
  api.model_catalog_status.mockResolvedValue(liveStatus)

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  client.setQueryData(queryKeys.modelCatalog, liveStatus)
  const container = await renderCatalog(client)

  expect(container.textContent).toContain('Model catalog')
  expect(container.textContent).toContain('Live catalog (models.dev) · 24 providers, 412 models')
  expect(container.textContent).toContain('Last fetched 5m ago')
  expect(container.textContent).toContain('Auto-refresh every 24h')
  expect(container.textContent).toContain('Last refresh failed: HTTP 403 Forbidden (using last good catalog)')
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Last refresh failed: HTTP 403 Forbidden (using last good catalog)',
  )
  expect(container.textContent).toContain('anthropic: +1 (claude-opus-5-6)')
})

test('clicking Refresh model catalog calls refresh_model_catalog, updates status, and displays diff', async () => {
  const initialStatus = makeStatus({
    source: 'bundled',
    fetched_at_ms: null,
    provider_count: 24,
    model_count: 410,
  })
  const updatedDiff = [{ provider: 'anthropic', added: ['claude-opus-5-6', 'claude-sonnet-5-6'], removed: [] }]
  const updatedStatus = makeStatus({
    source: 'fetched',
    fetched_at_ms: Date.now(),
    provider_count: 24,
    model_count: 412,
    last_changed_at_ms: Date.now(),
    last_diff: updatedDiff,
  })
  const refreshResult: ModelCatalogRefreshResult = {
    outcome: 'updated',
    diff: updatedDiff,
    status: updatedStatus,
  }

  let currentStatus = initialStatus
  api.model_catalog_status.mockImplementation(async () => currentStatus)
  api.refresh_model_catalog.mockImplementation(async () => {
    currentStatus = updatedStatus
    return refreshResult
  })

  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } })
  const container = await renderCatalog(client)

  await vi.waitFor(() => expect(container.textContent).toContain('Bundled catalog (offline fallback)'))
  expect(container.textContent).toContain('Never fetched')
  const button = [...container.querySelectorAll('button')].find(
    (b) => b.textContent?.trim() === 'Refresh model catalog',
  )
  expect(button).toBeDefined()

  await act(async () => button!.click())
  await vi.waitFor(() => expect(container.textContent).toContain('Live catalog (models.dev)'))

  expect(api.refresh_model_catalog).toHaveBeenCalledOnce()
  expect(container.textContent).toContain('Live catalog (models.dev)')
  expect(container.textContent).toContain('Last fetched just now')
  expect(container.textContent).toContain('anthropic: +2 (claude-opus-5-6, claude-sonnet-5-6)')
})

test('clicking Refresh model catalog on failure keeps last good catalog and surfaces error state', async () => {
  const fetchedAt = Date.now() - 5 * 60_000
  const goodStatus = makeStatus({
    source: 'fetched',
    fetched_at_ms: fetchedAt,
    provider_count: 24,
    model_count: 412,
    last_error: null,
  })
  const failedStatus = makeStatus({
    ...goodStatus,
    last_error: 'HTTP 403 Forbidden',
    last_error_at_ms: Date.now(),
  })

  let currentStatus = goodStatus
  api.model_catalog_status.mockImplementation(async () => currentStatus)
  api.refresh_model_catalog.mockImplementation(async () => {
    currentStatus = failedStatus
    throw new Error('HTTP 403 Forbidden')
  })

  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } })
  const container = await renderCatalog(client)

  await vi.waitFor(() => expect(container.textContent).toContain('Live catalog (models.dev) · 24 providers, 412 models'))
  expect(container.textContent).toContain('Last fetched 5m ago')
  expect(container.querySelector('[role="alert"]')).toBeNull()

  const button = [...container.querySelectorAll('button')].find(
    (b) => b.textContent?.trim() === 'Refresh model catalog',
  )
  expect(button).toBeDefined()

  await act(async () => button!.click())
  await vi.waitFor(() =>
    expect(container.querySelector('[role="alert"]')?.textContent).toBe(
      'Last refresh failed: HTTP 403 Forbidden (using last good catalog)',
    ),
  )

  expect(container.textContent).toContain('Live catalog (models.dev) · 24 providers, 412 models')
  expect(container.textContent).toContain('Last fetched 5m ago')
})

test('hides section when engine lacks model_catalog_status capability', async () => {
  const doc: DiscoveryDocument = {
    openrpc: '1.3.2',
    info: { title: 'theuth-test', version: '1.0.0' },
    methods: [
      { name: 'list_providers', params: [], result: { schema: true, 'x-theuth-receiverSchema': true } },
    ],
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor: 0 },
      plugins: [],
      events: [],
      subscriptions: [],
    },
  }
  useConnection.setState({
    discovery: { phase: 'ready', capabilities: null, document: doc, unavailable: new Set() },
  })

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const container = await renderCatalog(client)

  expect(container.textContent).toBe('')
  expect(api.model_catalog_status).not.toHaveBeenCalled()
})
