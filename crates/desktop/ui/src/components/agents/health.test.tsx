import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import {
  TEAM_HEALTH_REFETCH_MS,
  type AgentHealth,
  type HealthIndex,
  anomalyCount,
  anomalyText,
  compact,
  counters,
  isUnsupported,
  quiet,
  useHealthIndex,
} from './health'

const agent = (over: Partial<AgentHealth>): AgentHealth => ({
  agent: 'a', manager: 'eng-lead', spawns: 0, live_children: 0, model_calls: 0, tokens: 0, tool_errors: 0,
  stale_doing: [], repeated_calls: 0, sessions: [], anomalies: [], ...over,
})

describe('health helpers', () => {
  test('counters list the seven cells in order with their anomaly', () => {
    const a = agent({ spawns: 12, stale_doing: ['t1', 't2'], anomalies: [{ rule: 'spawns', value: 12, threshold: 10, sessions: [], since_ms: 1 }] })
    expect(counters(a).map((c) => [c.rule, c.label, c.value, c.anomaly?.rule ?? null])).toEqual([
      ['spawns', 'spawns / h', 12, 'spawns'],
      ['live_children', 'live children', 0, null],
      ['model_calls', 'model calls / h', 0, null],
      ['tokens', 'tokens / h', 0, null],
      ['tool_errors', 'tool errors / h', 0, null],
      ['stale_doing', 'stale doing', 2, null],
      ['repeated_calls', 'repeated calls', 0, null],
    ])
  })

  test('quiet means every counter zero and nothing anomalous', () => {
    expect(quiet(agent({}))).toBe(true)
    expect(quiet(agent({ tokens: 1 }))).toBe(false)
    expect(quiet(agent({ stale_doing: ['t'] }))).toBe(false)
    expect(quiet(agent({ anomalies: [{ rule: 'tokens', value: 1, threshold: 1, sessions: [], since_ms: 1 }] }))).toBe(false)
  })

  test('numbers are compact above a thousand; anomalies read "rule value ≥ threshold"', () => {
    expect([0, 999, 1000, 412_000, 1_240_000, 999_500].map(compact)).toEqual(['0', '999', '1k', '412k', '1.2M', '1M'])
    expect(anomalyText({ rule: 'tool_errors', value: 12, threshold: 10, sessions: [], since_ms: 1 })).toBe('tool errors 12 ≥ 10')
    expect([1, 2].map(anomalyCount)).toEqual(['1 anomaly', '2 anomalies'])
  })

  test('only an unsupported capability or a -32601 is "unsupported"', () => {
    expect(isUnsupported(new RpcError(-32601, 'method not found'))).toBe(true)
    expect(isUnsupported(new RpcError(-32000, 'boom'))).toBe(false)
    expect(isUnsupported(new Error('x'))).toBe(false)
  })
})

describe('useHealthIndex', () => {
  const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })
  // `ready` with a document that lists no `team_health`: the engine predates the method.
  const withoutMethod = (): Discovery => ({ ...disconnected(), phase: 'ready', document: { methods: [], 'x-theuth': { subscriptions: [], events: [] } } as never })
  const call = vi.fn()
  let host: HTMLElement
  let root: ReturnType<typeof createRoot>
  let qc: QueryClient
  let seen: HealthIndex

  function Probe() {
    seen = useHealthIndex()
    return null
  }
  async function mount() {
    host = document.body.appendChild(document.createElement('div'))
    root = createRoot(host)
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(Probe))))
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
  }

  beforeEach(() => {
    call.mockReset()
    useConnection.setState({ client: { call } as never, api: makeApi({ call }), discovery: legacy() })
  })
  afterEach(async () => {
    await act(async () => root.unmount())
    host.remove()
  })

  test('indexes the rows by agent name with the engine\'s stamp, from one call with no params', async () => {
    call.mockResolvedValue({ window_ms: 3_600_000, generated_ms: 1234, agents: [agent({ agent: 'ops', spawns: 2 }), agent({ agent: 'writer' })] })
    await mount()
    expect(call).toHaveBeenCalledTimes(1)
    expect(call).toHaveBeenCalledWith('team_health', [])
    expect([...seen.byAgent.keys()]).toEqual(['ops', 'writer'])
    expect(seen.byAgent.get('ops')!.spawns).toBe(2)
    expect(seen.stamp).toBe(1234)
  })

  test('refetches every 60 s and is always stale on mount', async () => {
    call.mockResolvedValue({ window_ms: 1, generated_ms: 1, agents: [] })
    await mount()
    const o = qc.getQueryCache().find({ queryKey: ['roster', 'health', 'team'] })!.observers[0]!.options
    expect(o.refetchInterval).toBe(TEAM_HEALTH_REFETCH_MS)
    expect(TEAM_HEALTH_REFETCH_MS).toBe(60_000)
    expect(o.staleTime).toBe(0)
  })

  test('an engine without team_health is never called and indexes nothing', async () => {
    useConnection.setState({ discovery: withoutMethod() })
    await mount()
    expect(call).not.toHaveBeenCalled()
    expect(seen.byAgent.size).toBe(0)
  })

  test('a failed call, or a legacy engine answering -32601, indexes nothing', async () => {
    call.mockRejectedValue(new RpcError(-32601, 'method not found'))
    await mount()
    expect(seen.byAgent.size).toBe(0)
    expect(seen.stamp).toBe(0)
  })
})
