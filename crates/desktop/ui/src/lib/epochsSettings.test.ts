import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { EpochsSettings } from '@/rpc/bindings/method.agent.output'
import type { Discovery } from '@/rpc/discovery'
import type * as Connection from '@/store/connection'
import {
  EPOCHS_DEFAULTS,
  EPOCHS_RANGES,
  compactAtPercentError,
  compactAtToPercent,
  epochsSettingsSet,
  percentToCompactAt,
  useEpochsSettings,
} from './epochsSettings'

const state = vi.hoisted(() => ({
  discovery: null as Discovery | null,
  api: null as Partial<Api> | null,
}))

function discoveryWith(methods: readonly string[]): Discovery {
  return {
    phase: 'ready',
    capabilities: null,
    document: {
      openrpc: '1.3.2',
      info: { title: 'theuth-test', version: '1.0.0' },
      methods: methods.map((name) => ({ name, params: [], result: { schema: true, 'x-theuth-receiverSchema': true } })),
      components: { schemas: {} },
      'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
    },
    unavailable: new Set(),
  }
}

vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof Connection>()
  const live = m.useConnection
  const snapshot = () => {
    const base = live.getState()
    return { ...base, ...(state.discovery ? { discovery: state.discovery } : {}) }
  }
  const hook = (selector: (s: ReturnType<typeof snapshot>) => unknown = (s) => s) => selector(snapshot())
  Object.defineProperty(hook, 'getState', { value: snapshot })
  for (const k of ['getInitialState', 'setState', 'subscribe'] as const) Object.defineProperty(hook, k, { get: () => live[k] })
  return { ...m, useConnection: hook }
})

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => state.api as Api,
}))

afterEach(() => {
  state.discovery = null
  state.api = null
})

async function runHook() {
  let latest: ReturnType<typeof useEpochsSettings> | undefined
  function Probe() {
    latest = useEpochsSettings()
    return null
  }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(Probe) as ReactNode }))
  paint()
  for (const q of qc.getQueryCache().findAll()) {
    if ((q.options as { enabled?: boolean }).enabled !== false) {
      await qc.fetchQuery({ ...q.options, queryKey: q.queryKey })
    }
  }
  paint()
  return latest!
}

test('compactAt conversion and range validation match backend contract', () => {
  expect(EPOCHS_DEFAULTS).toEqual({
    compact_at: 0.8,
    tail_tokens: 40_000,
    image_tokens: 30_000,
    target_tokens: 120_000,
  })
  expect(EPOCHS_RANGES.tail_tokens).toEqual([2_000, 200_000])
  expect(EPOCHS_RANGES.image_tokens).toEqual([0, 200_000])
  expect(EPOCHS_RANGES.target_tokens).toEqual([20_000, 1_000_000])

  expect(compactAtToPercent(0)).toBe(0)
  expect(compactAtToPercent(0.8)).toBe(80)
  expect(compactAtToPercent(0.98)).toBe(98)

  expect(percentToCompactAt(0)).toBe(0)
  expect(percentToCompactAt(30)).toBe(0.3)
  expect(percentToCompactAt(80)).toBe(0.8)
  expect(percentToCompactAt(98)).toBe(0.98)
  expect(percentToCompactAt(10)).toBeNull()
  expect(percentToCompactAt(29)).toBeNull()
  expect(percentToCompactAt(99)).toBeNull()
  expect(percentToCompactAt(-5)).toBeNull()

  expect(compactAtPercentError(0)).toBeNull()
  expect(compactAtPercentError(75)).toBeNull()
  expect(compactAtPercentError(20)).toMatch(/0 \(off\) or 30–98 %/)
})

test('useEpochsSettings fetches when epochs_settings_get is supported and stays disabled on older engines', async () => {
  const sample: EpochsSettings = { compact_at: 0.75, tail_tokens: 50_000, image_tokens: 20_000, target_tokens: 150_000 }
  const getEpochs = vi.fn(async () => sample)
  const setEpochs = vi.fn(async (next: EpochsSettings) => next)
  state.discovery = discoveryWith(['epochs_settings_get', 'epochs_settings_set'])
  state.api = { epochs_settings_get: getEpochs, epochs_settings_set: setEpochs }

  const res = await runHook()
  expect(res.supported).toBe(true)
  expect(res.data).toEqual(sample)
  expect(await epochsSettingsSet(state.api as Pick<Api, 'epochs_settings_set'>, sample)).toEqual(sample)

  getEpochs.mockClear()
  state.discovery = discoveryWith(['endless_settings_get'])
  const legacy = await runHook()
  expect(legacy.supported).toBe(false)
  expect(legacy.data).toBeUndefined()
  expect(getEpochs).not.toHaveBeenCalled()
})
