import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, ...rest }: { to: string; params?: Record<string, string>; children: unknown }) =>
    h('a', { href: to.replace(/\$(\w+)/g, (_, k: string) => params?.[k] ?? ''), ...rest }, children as never),
  useNavigate: () => () => undefined,
}))

import { TeamHealth } from './TeamHealth'
import { TEAM_HEALTH_REFETCH_MS, type AgentHealth, type TeamHealth as Payload } from './health'

const agent = (over: Partial<AgentHealth>): AgentHealth => ({
  agent: 'a', manager: 'eng-lead', spawns: 0, live_children: 0, model_calls: 0, tokens: 0, tool_errors: 0,
  stale_doing: [], repeated_calls: 0, sessions: [], anomalies: [], ...over,
})
const calm = agent({
  agent: 'ops', spawns: 2, live_children: 1, model_calls: 34, tokens: 412_000, tool_errors: 1,
  stale_doing: ['0192a000-0000-7000-8000-000000000001'], sessions: ['01a24f13-aaaa-7000-8000-000000000001'],
})
const hot = agent({
  agent: 'backend-b', spawns: 12, live_children: 3, model_calls: 180, tokens: 1_240_000, tool_errors: 4, repeated_calls: 2,
  sessions: ['01a25270-bbbb-7000-8000-000000000004'],
  anomalies: [{ rule: 'spawns', value: 12, threshold: 10, sessions: ['01a25270-bbbb-7000-8000-000000000004'], since_ms: 1 }],
})
const payload = (agents: AgentHealth[]): Payload => ({ window_ms: 3_600_000, generated_ms: Date.UTC(2026, 11, 8, 12, 30), agents })

const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })
// `ready` with a document that lists no `team_health`: the engine predates the method.
const withoutMethod = (): Discovery => ({ ...disconnected(), phase: 'ready', document: { methods: [], 'x-theuth': { subscriptions: [], events: [] } } as never })

let host: HTMLElement
let root: ReturnType<typeof createRoot>
let qc: QueryClient
const call = vi.fn()

async function mount() {
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(TeamHealth))))
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0))
  })
}

beforeEach(() => {
  call.mockReset()
  localStorage.clear()
  useConnection.setState({ client: { call } as never, api: makeApi({ call }), discovery: legacy() })
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
})

const cell = (card: string, rule: string) => host.querySelector<HTMLElement>(`[aria-label="${card} health"] [data-rule="${rule}"]`)!
const links = (scope: Element) => [...scope.querySelectorAll('a')].map((a) => [a.textContent, a.getAttribute('href'), a.getAttribute('title')])

describe('Team health panel', () => {
  test('calls team_health with no params and renders every agent in order with its counters', async () => {
    call.mockResolvedValue(payload([calm, hot]))
    await mount()
    expect(call).toHaveBeenCalledWith('team_health', [])
    const region = host.querySelector('section[role="region"]')!
    expect(region.getAttribute('aria-labelledby')).toBeTruthy()
    expect(document.getElementById(region.getAttribute('aria-labelledby')!)!.textContent).toContain('Team health')
    expect(host.textContent).toContain('last hour · refreshed ')
    const names = [...host.querySelectorAll('article b')].map((b) => b.textContent)
    expect(names).toEqual(['ops', 'backend-b'])
    expect(host.textContent).toContain('→ eng-lead')
    const num = (card: string, rule: string) => cell(card, rule).querySelector('dd span')!.textContent
    expect(num('ops', 'spawns')).toBe('2')
    expect(num('ops', 'live_children')).toBe('1')
    expect(num('ops', 'model_calls')).toBe('34')
    expect(num('ops', 'tokens')).toBe('412k')
    expect(num('ops', 'tool_errors')).toBe('1')
    expect(num('ops', 'stale_doing')).toBe('1')
    expect(num('backend-b', 'tokens')).toBe('1.2M')
    expect(num('backend-b', 'repeated_calls')).toBe('2')
    // The label is the cell's term, tied to its number by the dl.
    expect(cell('ops', 'spawns').querySelector('dt')!.textContent).toBe('spawns / h')
  })

  test('the anomalous cell says so in text and the card badge counts it; a calm agent says "no anomalies"', async () => {
    call.mockResolvedValue(payload([calm, hot]))
    await mount()
    expect(cell('backend-b', 'spawns').textContent).toContain('spawns 12 ≥ 10')
    expect(cell('backend-b', 'spawns').hasAttribute('data-anomaly')).toBe(true)
    expect(cell('backend-b', 'tokens').hasAttribute('data-anomaly')).toBe(false)
    const hotCard = host.querySelector('[aria-label="backend-b health"]')!
    const calmCard = host.querySelector('[aria-label="ops health"]')!
    expect(hotCard.querySelector('header')!.textContent).toContain('1 anomaly')
    expect(hotCard.textContent).not.toContain('no anomalies')
    expect(calmCard.querySelector('header')!.textContent).toContain('no anomalies')
    expect(calmCard.textContent).not.toContain('≥')
  })

  test('session ids link to /c/<id> (8 chars shown) and stale doing ids link to their task', async () => {
    call.mockResolvedValue(payload([calm, hot]))
    await mount()
    const calmCard = host.querySelector('[aria-label="ops health"]')!
    expect(links(cell('ops', 'stale_doing'))).toEqual([['000001', '/tasks/0192a000-0000-7000-8000-000000000001', '0192a000-0000-7000-8000-000000000001']])
    expect(links(calmCard.querySelector('p')!)).toEqual([['01a24f13…', '/c/01a24f13-aaaa-7000-8000-000000000001', '01a24f13-aaaa-7000-8000-000000000001']])
    expect(calmCard.textContent).toContain('sessions:')
  })

  test('at most six sessions are linked, the rest counted', async () => {
    const many = Array.from({ length: 9 }, (_, i) => `01a2000${i}-0000-7000-8000-000000000000`)
    call.mockResolvedValue(payload([agent({ agent: 'busy', model_calls: 5, sessions: many })]))
    await mount()
    const p = host.querySelector('[aria-label="busy health"] p')!
    expect(p.querySelectorAll('a')).toHaveLength(6)
    expect(p.textContent).toContain('+3 more')
  })

  test('an agent with nothing to report shows one quiet line instead of the grid; an empty roster shows it once', async () => {
    call.mockResolvedValue(payload([agent({ agent: 'idle' })]))
    await mount()
    const card = host.querySelector('[aria-label="idle health"]')!
    expect(card.textContent).toContain('No activity in the last hour')
    expect(card.querySelector('dl')).toBeNull()
    await act(async () => root.unmount())
    host.remove()
    call.mockResolvedValue(payload([]))
    await mount()
    expect(host.textContent!.match(/No activity in the last hour/g)).toHaveLength(1)
    expect(host.querySelector('article')).toBeNull()
  })

  test('a failed call keeps the panel and shows the message', async () => {
    call.mockRejectedValue(new Error('engine exploded'))
    await mount()
    expect(host.querySelector('section[role="region"]')!.textContent).toContain('engine exploded')
  })

  test('the collapse choice is remembered', async () => {
    call.mockResolvedValue(payload([calm]))
    await mount()
    const body = () => host.querySelector<HTMLElement>('[id$="-body"]')!
    const toggle = host.querySelector<HTMLButtonElement>('h2 button')!
    expect(toggle.getAttribute('aria-expanded')).toBe('true')
    await act(async () => toggle.click())
    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    expect(body().hidden).toBe(true)
    expect(localStorage.getItem('theuth.agents-team-health')).toBe('0')
    await act(async () => root.unmount())
    host.remove()
    await mount()
    expect(host.querySelector('h2 button')!.getAttribute('aria-expanded')).toBe('false')
  })

  test('refetches every 60 s and is always stale on mount', async () => {
    call.mockResolvedValue(payload([calm]))
    await mount()
    const query = qc.getQueryCache().find({ queryKey: ['roster', 'health', 'team'] })!
    const o = query.observers[0]!.options
    expect(o.refetchInterval).toBe(TEAM_HEALTH_REFETCH_MS)
    expect(TEAM_HEALTH_REFETCH_MS).toBe(60_000)
    expect(o.staleTime).toBe(0)
  })

  test('an engine without team_health renders no panel and is never called', async () => {
    useConnection.setState({ discovery: withoutMethod() })
    call.mockResolvedValue(payload([calm]))
    await mount()
    expect(host.innerHTML).toBe('')
    expect(call).not.toHaveBeenCalled()
  })

  test('a legacy engine that answers -32601 renders no panel instead of an error', async () => {
    call.mockRejectedValue(new RpcError(-32601, 'method not found'))
    await mount()
    expect(host.innerHTML).toBe('')
  })
})
