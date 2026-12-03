import '../settings/test-dom'
import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { EndlessConfig, SessionMemory, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { empty } from '@/store/reduce'
import { dispatch, useSessions } from '@/store/sessions'
import {
  band,
  ContextMeter,
  type ContextReading,
  isTailReading,
  meterSource,
  resolveTailMarks,
  tailReading,
  useContextReading,
} from './ContextMeter'

const mockApi = {
  list_models: vi.fn(async () => [{ id: 'm1', context: 200_000 }]),
  session_memory: vi.fn<(id: string) => Promise<SessionMemory>>(),
  endless_settings_get: vi.fn<() => Promise<EndlessConfig>>(),
  log_index_status: vi.fn(),
}

vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => mockApi }))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})

beforeEach(() => {
  mockApi.list_models.mockClear()
  mockApi.session_memory.mockReset().mockResolvedValue(sampleMemory())
  mockApi.endless_settings_get.mockReset()
  mockApi.log_index_status.mockReset().mockResolvedValue(sampleLogStatus())
})

function sampleLogStatus(overrides: Partial<import('@/lib/logIndex').LogIndexStatus> = {}): import('@/lib/logIndex').LogIndexStatus {
  return {
    state: 'ready',
    percent: 100,
    rows: 42,
    sessions: 3,
    bytes: 1024,
    path: '/tmp/log.db',
    last_optimize: null,
    error: null,
    ...overrides,
  }
}

function sampleMemory(overrides: Partial<SessionMemory> = {}): SessionMemory {
  return {
    mode: 'log',
    model: '',
    model_override: null,
    model_source: '',
    effort: null,
    effort_override: null,
    view: [
      { id: 1, n: 4, level: 0, text: '<log seq="1-4" turns="4">first marker</log>', mechanical: false, built: true, at: null },
      { id: 5, n: 4, level: 0, text: '<log seq="5-8" turns="4">second marker</log>', mechanical: false, built: true, at: null },
    ],
    view_bytes: 16_000,
    units: 8,
    unbuilt: 0,
    settling: false,
    backfill: null,
    backlog: null,
    stalled: null,
    spend_today_usd: 0,
    stats: { calls: 0, input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 0, usd_estimate: 0, guard_trips: { copy: 0, grounding: 0, status: 0, format: 0, empty: 0, size: 0 } },
    tail_bytes: 24_000,
    tail_low: 24_000,
    tail_high: 64_000,
    tail_mode: 'fixed',
    tail_override: null,
    generation: 3,
    drafts: 0,
    profile: 'standard',
    profile_reason: '',
    ledger: null,
    zooms: 0,
    tools_pending: false,
    ...overrides,
  }
}

test('bands at 75 / 90 / 95 % (75 §5); no limit is normal', () => {
  expect([null, 0, 74, 75, 89, 90, 95, 96, 120].map(band)).toEqual([
    'normal',
    'normal',
    'normal',
    'warning',
    'warning',
    'danger',
    'danger',
    'critical',
    'critical',
  ])
})

test('141 R3 T14: a watch-only omp child reads its own contextTokens/contextWindow; without them the session figures stand', () => {
  const omp = { detail: { contextTokens: 9037, contextWindow: 1_000_000 } }
  expect(meterSource(omp, 0, true, undefined)).toEqual({ used: 9037, estimated: false, limit: 1_000_000 })
  // Tail-only (no window from feed 1): the harness's tokens over the stored size.
  expect(meterSource({ detail: { contextTokens: 717 } }, 0, true, 200_000)).toEqual({ used: 717, estimated: false, limit: 200_000 })
  expect(meterSource({ detail: null }, 1234, true, 200_000)).toEqual({ used: 1234, estimated: true, limit: 200_000 })
  expect(meterSource(null, undefined, undefined, undefined)).toEqual({ used: undefined, estimated: false, limit: undefined })
})

test('Sky 2026-11-17: the meter shows for an epochs session and not for an endless (autocontext) one, in either header form', async () => {
  useSessions.setState({ sessions: { s1: { ...empty('s1'), context: 50_000, contextSize: 200_000 } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const meter = async (memory: 'epochs' | 'endless' | 'log' | undefined, compact: boolean) => {
    await act(async () => root.render(createElement(QueryClientProvider, { client, children: createElement(ContextMeter, { session: 's1', memory, compact }) })))
    return host.querySelector('span[title]')?.getAttribute('title') ?? null
  }
  for (const compact of [false, true]) {
    expect(await meter('epochs', compact)).toMatch(/^Context window used/)
    expect(await meter(undefined, compact)).toMatch(/^Context window used/)
    expect(await meter('endless', compact)).toBeNull()
    expect(host.innerHTML).toBe('')
    expect(await meter('log', compact)).toBeNull()
    expect(host.innerHTML).toBe('')
  }
  await act(async () => root.unmount())
})

test('resolveTailMarks prefers SessionMemory marks, falls back to fixed settings, and returns null for unresolved scaled mode', () => {
  expect(
    resolveTailMarks({ tail_low: 24_000, tail_high: 64_000, tail_mode: 'fixed', tail_override: null }),
  ).toEqual({ low: 24_000, high: 64_000 })

  // Resolved scaled marks from SessionMemory are used directly.
  expect(
    resolveTailMarks({ tail_low: 48_000, tail_high: 120_000, tail_mode: 'scaled', tail_override: null }),
  ).toEqual({ low: 48_000, high: 120_000 })

  // Missing marks + fixed mode falls back to endless_settings_get bytes.
  expect(
    resolveTailMarks(
      { tail_low: 0, tail_high: 0, tail_mode: 'fixed', tail_override: null },
      { tail_mode: 'fixed', tail_low_bytes: 16_000, tail_high_bytes: 48_000 },
    ),
  ).toEqual({ low: 16_000, high: 48_000 })

  // Missing marks + fixed override uses the override directly.
  expect(
    resolveTailMarks({
      tail_low: 0,
      tail_high: 0,
      tail_mode: 'fixed',
      tail_override: { mode: 'fixed', low: 32_000, high: 96_000 },
    }),
  ).toEqual({ low: 32_000, high: 96_000 })

  // Unresolved scaled mode falls back to showing tail_bytes only (null marks).
  expect(
    resolveTailMarks(
      { tail_low: 0, tail_high: 0, tail_mode: 'scaled', tail_override: null },
      { tail_mode: 'fixed', tail_low_bytes: 24_000, tail_high_bytes: 64_000 },
    ),
  ).toEqual({ low: null, high: null })

  expect(
    resolveTailMarks(
      { tail_low: 0, tail_high: 0, tail_mode: '' as never, tail_override: null },
      { tail_mode: 'scaled', tail_low_bytes: 24_000, tail_high_bytes: 64_000 },
    ),
  ).toEqual({ low: null, high: null })
})

test('tailReading builds log, fractal (endless), and scaled readings with marker/view stats', () => {
  const logMem = sampleMemory({
    mode: 'log',
    tail_bytes: 24_000,
    tail_low: 24_000,
    tail_high: 64_000,
    generation: 4,
    view: [
      { id: 1, n: 4, level: 0, text: '<log seq="1-4">one</log>', mechanical: false, built: true, at: null },
      { id: 5, n: 4, level: 0, text: '<log_hits>prefetch only</log_hits>', mechanical: false, built: true, at: null },
      { id: 9, n: 4, level: 0, text: '<log seq="9-12">two</log>', mechanical: false, built: true, at: null },
    ],
  })
  const log = tailReading('log', logMem, undefined, sampleLogStatus())
  expect(log).toMatchObject({
    mode: 'log',
    tailBytes: 24_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 38,
    generation: 4,
    viewLines: 2,
    logStatus: { state: 'ready', percent: 100 },
  })
  expect(isTailReading(log)).toBe(true)

  const fractalMem = sampleMemory({
    mode: 'endless',
    tail_bytes: 48_000,
    tail_low: 24_000,
    tail_high: 64_000,
    generation: 2,
    view: [
      { id: 1, n: 2, level: 1, text: 'summary line one', mechanical: false, built: true, at: null },
      { id: 3, n: 2, level: 1, text: 'summary line two', mechanical: false, built: true, at: null },
    ],
  })
  const fractal = tailReading('endless', fractalMem)
  expect(fractal).toMatchObject({
    mode: 'endless',
    tailBytes: 48_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 75,
    generation: 2,
    viewLines: 2,
  })
  expect(fractal.viewBytes).toBeGreaterThan(0)
  expect(fractal.logStatus).toBeUndefined()

  const scaled = tailReading(
    'log',
    sampleMemory({ tail_bytes: 18_000, tail_low: 0, tail_high: 0, tail_mode: 'scaled' }),
  )
  expect(scaled.pct).toBeNull()
  expect(scaled.tailBytes).toBe(18_000)
  expect(scaled.tailHigh).toBeNull()
})

test('useContextReading returns readings for epochs, log, and endless, and refreshes on TurnFinished', async () => {
  useSessions.setState({ sessions: { s1: { ...empty('s1'), context: 50_000, contextSize: 200_000, model: 'm1' } } })
  let latest: ContextReading | null = null
  function Probe({ session, memory }: { session: string; memory?: SessionSummary['memory'] }) {
    latest = useContextReading(session, memory)
    return null
  }
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const render = async (memory?: SessionSummary['memory']) => {
    await act(async () =>
      root.render(createElement(QueryClientProvider, { client, children: createElement(Probe, { session: 's1', memory }) })),
    )
  }

  // Epochs reading
  await render('epochs')
  expect(latest).toEqual({ used: 50_000, limit: 200_000, pct: 25, cache: null, estimated: false })

  // Log reading + TurnFinished invalidation
  mockApi.session_memory.mockResolvedValueOnce(sampleMemory({ mode: 'log', tail_bytes: 24_000, tail_low: 24_000, tail_high: 64_000, generation: 1 }))
  mockApi.log_index_status.mockResolvedValue({ state: 'building', percent: 45, rows: 10, bytes: 512, path: '/tmp/log.db', error: null })
  await render('log')
  await vi.waitFor(() => expect(latest && isTailReading(latest) ? latest.pct : null).toBe(38))
  expect(latest).toMatchObject({
    mode: 'log',
    tailBytes: 24_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 38,
    generation: 1,
    viewLines: 2,
    logStatus: { state: 'building', percent: 45 },
  })

  mockApi.session_memory.mockResolvedValueOnce(sampleMemory({ mode: 'log', tail_bytes: 40_000, tail_low: 24_000, tail_high: 64_000, generation: 2 }))
  act(() => {
    dispatch([
      {
        key: 'agent.events@1',
        event: { type: 'TurnFinished', session: 's1', turn: 't1', stop_reason: 'end_turn', usage: { prompt: 100, completion: 20, cached: 0 }, context: 120 },
      },
    ])
  })
  await vi.waitFor(() => expect(latest && isTailReading(latest) ? latest.tailBytes : null).toBe(40_000))
  expect(latest).toMatchObject({ mode: 'log', pct: 63, generation: 2 })

  // Endless reading with fallback to endless_settings_get when SessionMemory omits tail_high
  mockApi.session_memory.mockResolvedValueOnce(
    sampleMemory({ mode: 'endless', tail_bytes: 32_000, tail_low: 0, tail_high: 0, tail_mode: 'fixed', generation: 5 }),
  )
  mockApi.endless_settings_get.mockResolvedValueOnce({
    tail_mode: 'fixed',
    tail_low_bytes: 24_000,
    tail_high_bytes: 64_000,
  } as EndlessConfig)
  client.removeQueries({ queryKey: ['session-memory', 's1'] })
  await render('endless')
  await vi.waitFor(() => expect(latest && isTailReading(latest) ? latest.pct : null).toBe(50))
  expect(latest).toMatchObject({
    mode: 'endless',
    tailBytes: 32_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 50,
    generation: 5,
  })

  await act(async () => root.unmount())
  host.remove()
})
