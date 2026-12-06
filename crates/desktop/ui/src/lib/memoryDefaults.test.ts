import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { EndlessConfig, MemoryDefaults } from '@/rpc/bindings/method.agent.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { Discovery } from '@/rpc/discovery'
import type * as Connection from '@/store/connection'
import {
  DEFAULT_MEMORY_DEFAULTS,
  MEMORY_MODES,
  type MemoryDefaultsResult,
  defaultsFromEndless,
  setMemoryDefaults,
  useMemoryDefaults,
} from './memoryDefaults'

const baseEndless: EndlessConfig = receiveComponent('method.agent.output.EndlessConfig', {
  default_chat: false,
  default_desk: true,
  default_meeting: false,
  view_bytes: 128_000,
  meeting_view_bytes: 32_000,
  node_bytes: 512,
  slack: 0.125,
  settle_secs: 45,
  jobs: 8,
  tries: 5,
  retry_secs: 10,
  cap_chars: 30_000,
  backfill_max_units: 2_000,
  model: null,
})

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
    return {
      ...base,
      ...(state.discovery ? { discovery: state.discovery } : {}),
      ...(state.api ? { api: state.api as Api } : {}),
    }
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

async function runHook(): Promise<MemoryDefaultsResult> {
  let latest: MemoryDefaultsResult | undefined
  function Probe() {
    latest = useMemoryDefaults()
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

test('MEMORY_MODES uses exact one-word labels and defaultsFromEndless maps booleans', () => {
  expect(MEMORY_MODES).toEqual([
    ['epochs', 'Epochs'],
    ['endless', 'Fractal'],
    ['log', 'Log'],
  ])
  expect(DEFAULT_MEMORY_DEFAULTS).toEqual({ chat: 'epochs', desk: 'endless', meeting: 'epochs' })
  expect(defaultsFromEndless({ default_chat: true, default_desk: false, default_meeting: true })).toEqual({
    chat: 'endless',
    desk: 'epochs',
    meeting: 'endless',
  })
})

test('useMemoryDefaults reads memory_defaults_get on engines that support it', async () => {
  const expected: MemoryDefaults = { chat: 'log', desk: 'endless', meeting: 'log' }
  const getDefaults = vi.fn(async () => expected)
  const getEndless = vi.fn(async () => baseEndless)
  state.discovery = discoveryWith(['endless_settings_get', 'memory_defaults_get', 'memory_defaults_set'])
  state.api = { memory_defaults_get: getDefaults, endless_settings_get: getEndless }

  const res = await runHook()
  expect(res.legacy).toBe(false)
  expect(res.data).toEqual(expected)
  expect(getDefaults).toHaveBeenCalledTimes(1)
  expect(getEndless).not.toHaveBeenCalled()
})

test('useMemoryDefaults falls back to endless_settings_get booleans on older engines', async () => {
  const getDefaults = vi.fn(async () => ({ chat: 'log', desk: 'log', meeting: 'log' }) satisfies MemoryDefaults)
  const getEndless = vi.fn(async () => ({ ...baseEndless, default_chat: true, default_desk: false, default_meeting: true }))
  state.discovery = discoveryWith(['endless_settings_get', 'endless_settings_set'])
  state.api = { memory_defaults_get: getDefaults, endless_settings_get: getEndless }

  const res = await runHook()
  expect(res.legacy).toBe(true)
  expect(res.data).toEqual({ chat: 'endless', desk: 'epochs', meeting: 'endless' })
  expect(getEndless).toHaveBeenCalledTimes(1)
  expect(getDefaults).not.toHaveBeenCalled()
})

test('setMemoryDefaults calls memory_defaults_set on modern engines with single-arg contract signature', async () => {
  const setDefaults = vi.fn(async (d: MemoryDefaults) => d)
  state.discovery = discoveryWith(['memory_defaults_get', 'memory_defaults_set'])
  state.api = { memory_defaults_set: setDefaults }

  const saved = await setMemoryDefaults({ chat: 'log', desk: 'endless', meeting: 'epochs' })
  expect(saved).toEqual({ chat: 'log', desk: 'endless', meeting: 'epochs' })
  expect(setDefaults).toHaveBeenCalledWith({ chat: 'log', desk: 'endless', meeting: 'epochs' })
})

test('setMemoryDefaults falls back to endless_settings_set on legacy engines and rejects log mode', async () => {
  const setEndless = vi.fn(async (next: Parameters<Api['endless_settings_set']>[0]) => receiveComponent('method.agent.output.EndlessConfig', next))
  const getEndless = vi.fn(async () => baseEndless)
  state.discovery = discoveryWith(['endless_settings_get', 'endless_settings_set'])
  state.api = { endless_settings_get: getEndless, endless_settings_set: setEndless }

  const saved = await setMemoryDefaults({ chat: 'endless', desk: 'epochs', meeting: 'endless' })
  expect(saved).toEqual({ chat: 'endless', desk: 'epochs', meeting: 'endless' })
  expect(setEndless).toHaveBeenCalledTimes(1)
  const payload = setEndless.mock.calls[0]![0]
  expect(payload.default_chat).toBe(true)
  expect(payload.default_desk).toBe(false)
  expect(payload.default_meeting).toBe(true)
  expect(payload.view_bytes).toBe(128_000)

  await expect(setMemoryDefaults({ chat: 'log', desk: 'endless', meeting: 'epochs' })).rejects.toThrow(/newer engine/i)
})

test('setMemoryDefaults sends subagent on modern engines and never writes it on the legacy path', async () => {
  const setDefaults = vi.fn(async (d: MemoryDefaults) => d)
  state.discovery = discoveryWith(['memory_defaults_get', 'memory_defaults_set'])
  state.api = { memory_defaults_set: setDefaults }
  await setMemoryDefaults({ chat: 'epochs', desk: 'endless', meeting: 'epochs', subagent: 'log' })
  expect(setDefaults).toHaveBeenCalledWith({ chat: 'epochs', desk: 'endless', meeting: 'epochs', subagent: 'log' })

  const setEndless = vi.fn(async (next: Parameters<Api['endless_settings_set']>[0]) => receiveComponent('method.agent.output.EndlessConfig', next))
  state.discovery = discoveryWith(['endless_settings_get', 'endless_settings_set'])
  state.api = { endless_settings_get: async () => baseEndless, endless_settings_set: setEndless }
  const saved = await setMemoryDefaults({ chat: 'endless', desk: 'epochs', meeting: 'epochs', subagent: 'endless' })
  expect(saved.subagent).toBeUndefined()
  expect(JSON.stringify(setEndless.mock.calls)).not.toMatch(/subagent/i)
})
