import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { AGENTS, MESH } from '@/components/tasks/mock'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, ...rest }: { to: string; params?: Record<string, string>; children: unknown }) =>
    h('a', { href: to.replace(/\$(\w+)/g, (_, k: string) => params?.[k] ?? ''), ...rest }, children as never),
  useNavigate: () => navigate,
}))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('@/components/ui/sidebar', () => ({ useSidebar: () => ({ isMobile: false }) }))
vi.mock('./HiringInbox', () => ({ HiringInbox: () => null }))

import { AgentsView } from './AgentsView'
import type { AgentHealth, TeamHealth } from './health'

const navigate = vi.fn()
const stamp = new Date(2026, 11, 8, 12, 30).getTime()
const NEXT = AGENTS[0]!

const health = (over: Partial<AgentHealth>): AgentHealth => ({
  agent: 'a', manager: 'theuth', spawns: 0, live_children: 0, model_calls: 0, tokens: 0, tool_errors: 0,
  stale_doing: [], repeated_calls: 0, sessions: [], anomalies: [], ...over,
})
const busy = health({
  agent: 'ops', spawns: 2, live_children: 1, model_calls: 34, tokens: 412_000, tool_errors: 1, repeated_calls: 7,
  stale_doing: ['0192a000-0000-7000-8000-000000000001'], sessions: ['01a24f13-aaaa-7000-8000-000000000001'],
})
const hot = health({
  agent: 'backend-b', spawns: 12, model_calls: 180, tokens: 1_240_000, tool_errors: 4,
  anomalies: [
    { rule: 'spawns', value: 12, threshold: 10, sessions: [], since_ms: 1 },
    { rule: 'tool_errors', value: 4, threshold: 3, sessions: [], since_ms: 1 },
  ],
})
const idle = health({ agent: 'idle' })
const payload = (agents: AgentHealth[]): TeamHealth => ({ window_ms: 3_600_000, generated_ms: stamp, agents })

// A roster of five local agents (`ops` has a row, so do `backend-b` and `idle`; `writer` and `plain` do not) plus one on another engine.
const member = (name: string, reports_to = 'theuth') => ({ ...NEXT, file: { ...NEXT.file, name, title: name, reports_to }, desk: null, open_tasks: 0 })
const roster = [
  { ...NEXT, file: { ...NEXT.file, name: 'theuth', title: 'theuth', reports_to: '' }, desk: null },
  member('ops'), member('backend-b'), member('idle'), member('writer', 'ops'), member('plain'),
]
const REMOTE = 'b1ea5e0000000000000000000000000000000000000000000000000000buildA'
const remote = { engine: REMOTE, file: { ...NEXT.file, name: 'ops', title: 'ops', reports_to: 'theuth' } }

const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })
// `ready` with a document that lists no `team_health`: the engine predates the method.
const withoutMethod = (): Discovery => ({
  ...disconnected(),
  phase: 'ready',
  document: { methods: ['agents_list', 'mesh_status', 'engine_agents_list', 'tasks_list'].map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
})

let host: HTMLElement
let root: ReturnType<typeof createRoot>
const call = vi.fn()
const wire = (rows: AgentHealth[] | Error) =>
  call.mockImplementation(async (method: string) => {
    if (method === 'agents_list') return roster
    if (method === 'mesh_status') return MESH
    if (method === 'engine_agents_list') return [...roster.map((r) => ({ engine: MESH.self_id, file: r.file })), remote]
    if (method === 'tasks_list') return []
    if (method === 'team_health') {
      if (rows instanceof Error) throw rows
      return payload(rows)
    }
    return null
  })

async function mount(view: 'org' | 'list' = 'org') {
  localStorage.setItem('theuth.agents-view', view)
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(AgentsView))))
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20))
  })
  vi.useFakeTimers()
}
const flush = (ms: number) => act(async () => void vi.advanceTimersByTime(ms))

beforeEach(() => {
  call.mockReset()
  navigate.mockReset()
  localStorage.clear()
  useConnection.setState({ client: { call } as never, api: makeApi({ call }), discovery: legacy() })
})
afterEach(async () => {
  vi.useRealTimers()
  await act(async () => root.unmount())
  host.remove()
  document.body.innerHTML = ''
})

/** The org chart card of an agent: the element that carries its link to the agent page. */
const card = (name: string) => host.querySelector<HTMLElement>(`a[href="/agents/${name}/overview"]`)!.parentElement!
const popover = () => document.querySelector<HTMLElement>('[data-slot="popover-content"]')
// jsdom has no PointerEvent: React derives enter/leave from `pointerover`/`pointerout` and reads `buttons` off a mouse event just the same.
const over = (el: Element, init: MouseEventInit = {}) => act(async () => void el.dispatchEvent(new MouseEvent('pointerover', { bubbles: true, ...init })))
const out = (el: Element) => act(async () => void el.dispatchEvent(new MouseEvent('pointerout', { bubbles: true })))
const hover = async (name: string) => {
  await over(card(name))
  await flush(250)
}
// A press is `pointerdown` then `click`: Radix defers an outside dismissal to the click, and arms its document listener from a
// `window.setTimeout(0)` (jsdom drives it from the faked clock, hence the flush first).
const press = async (el: Element) => {
  await flush(1)
  await act(async () => void el.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })))
  await act(async () => void el.dispatchEvent(new MouseEvent('click', { bubbles: true })))
  await flush(1)
}
const statsButton = (name: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="Show ${name} health"]`)
const values = (scope: Element) => Object.fromEntries([...scope.querySelectorAll('[data-rule]')].map((c) => [c.querySelector('dt')!.textContent, c.querySelector('dd')!.textContent]))

describe('the dashboard is gone', () => {
  test('the Agents page has no Team health region or heading', async () => {
    wire([busy, hot, idle])
    await mount()
    expect(host.querySelector('section[role="region"]')).toBeNull()
    expect(host.textContent).not.toContain('Team health')
    expect(host.querySelector('[aria-label$=" health"]')).toBeNull()
    expect(localStorage.getItem('theuth.agents-team-health')).toBeNull()
  })
})

describe('health popover on an org chart card', () => {
  test('hovering a card shows that agent\'s seven counters, compact, with the refresh stamp', async () => {
    wire([busy, hot, idle])
    await mount()
    expect(popover()).toBeNull()
    await hover('ops')
    const p = popover()!
    expect(p.getAttribute('aria-label')).toBe('ops health, last hour')
    expect(values(p)).toEqual({
      'spawns / h': '2',
      'live children': '1',
      'model calls / h': '34',
      'tokens / h': '412k',
      'tool errors / h': '1',
      'stale doing': '1',
      'repeated calls': '7',
    })
    expect(p.textContent).toContain('refreshed 12:30')
    expect(p.textContent).not.toContain('≥')
    expect(p.querySelector('a[href="/tasks/0192a000-0000-7000-8000-000000000001"]')).not.toBeNull()
  })

  test('the popover opens after a delay, not on the first pixel, and never with a button down', async () => {
    wire([busy])
    await mount()
    await over(card('ops'))
    await flush(150)
    expect(popover()).toBeNull()
    await flush(100)
    expect(popover()).not.toBeNull()
    await out(card('ops'))
    await flush(200)
    expect(popover()).toBeNull()
    await over(card('ops'), { buttons: 1 })
    await flush(400)
    expect(popover()).toBeNull()
  })

  test('the popover is portaled out of the chart, and a wheel step over the card dismisses it', async () => {
    wire([busy])
    await mount()
    await hover('ops')
    expect(popover()).not.toBeNull()
    expect(host.contains(popover())).toBe(false)
    await act(async () => void card('ops').dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 40 })))
    expect(popover()).toBeNull()
  })

  test('a press outside the popover closes it', async () => {
    wire([busy])
    await mount()
    await hover('ops')
    expect(popover()).not.toBeNull()
    await press(document.body)
    expect(popover()).toBeNull()
  })

  test('a press on the card closes it', async () => {
    wire([busy])
    await mount()
    await hover('ops')
    expect(popover()).not.toBeNull()
    await press(card('ops'))
    expect(popover()).toBeNull()
  })

  test('a press inside the popover leaves it open', async () => {
    wire([busy])
    await mount()
    await hover('ops')
    expect(popover()).not.toBeNull()
    await press(popover()!.querySelector('dl')!)
    expect(popover()).not.toBeNull()
  })

  test('a press outside closes a popover opened by focus, too', async () => {
    wire([busy])
    await mount()
    await act(async () => host.querySelector<HTMLElement>('a[href="/agents/ops/overview"]')!.focus())
    expect(popover()).not.toBeNull()
    await press(document.body)
    expect(popover()).toBeNull()
  })

  test('focusing a card opens it at once and Escape closes it', async () => {
    wire([busy])
    await mount()
    const link = host.querySelector<HTMLElement>('a[href="/agents/ops/overview"]')!
    await act(async () => link.focus())
    expect(popover()!.getAttribute('aria-label')).toBe('ops health, last hour')
    await act(async () => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })))
    expect(popover()).toBeNull()
  })

  test('blurring a focused card closes the popover', async () => {
    wire([busy])
    await mount()
    const link = host.querySelector<HTMLElement>('a[href="/agents/ops/overview"]')!
    await act(async () => link.focus())
    expect(popover()).not.toBeNull()
    await act(async () => link.blur())
    expect(popover()).toBeNull()
  })

  test('a long stale-doing list shows six task links and "+N more"; the body scrolls, not the popover surface', async () => {
    const ids = Array.from({ length: 40 }, (_, i) => `0192a000-0000-7000-8000-${String(i).padStart(12, '0')}`)
    wire([health({ agent: 'ops', stale_doing: ids })])
    await mount()
    await hover('ops')
    const p = popover()!
    expect(p).not.toBeNull()
    expect(p.querySelectorAll('a[href^="/tasks/"]')).toHaveLength(6)
    expect(p.querySelector('a[href="/tasks/0192a000-0000-7000-8000-000000000005"]')).not.toBeNull()
    expect(p.textContent).toContain('+34 more')
    // jsdom has no layout: the classes are what is asserted.
    const body = p.querySelector<HTMLElement>('[data-slot="health-body"]')!
    expect(body).not.toBeNull()
    expect(body).not.toBe(p)
    expect(body.className).toContain('overflow-y-auto')
    expect(body.className).toMatch(/\bmax-h-\[/)
    expect(p.className).not.toMatch(/overflow|\bmax-h-/)
  })

  test('an anomalous agent shows a warning dot on the card and an anomaly line per rule in the popover', async () => {
    wire([busy, hot, idle])
    await mount()
    expect(card('backend-b').querySelector('[role="img"][aria-label="2 anomalies"]')).not.toBeNull()
    expect(card('ops').querySelector('[role="img"]')).toBeNull()
    await hover('backend-b')
    const p = popover()!
    expect([...p.querySelectorAll('ul li')].map((li) => li.textContent)).toEqual(['spawns 12 ≥ 10', 'tool errors 4 ≥ 3'])
    expect(p.querySelector('[data-rule="spawns"]')!.hasAttribute('data-anomaly')).toBe(true)
    expect(p.querySelector('[data-rule="tokens"]')!.hasAttribute('data-anomaly')).toBe(false)
  })

  test('a quiet agent says so instead of listing zeros', async () => {
    wire([busy, hot, idle])
    await mount()
    await hover('idle')
    expect(popover()!.textContent).toContain('No activity in the last hour')
    expect(popover()!.querySelector('dl')).toBeNull()
  })

  test('an agent without a health row has no popover and no dot; neither has another engine\'s agent', async () => {
    wire([busy, hot, idle])
    await mount()
    await hover('plain')
    expect(popover()).toBeNull()
    await act(async () => host.querySelector<HTMLElement>('a[href="/agents/writer/overview"]')!.focus())
    expect(popover()).toBeNull()
    // The remote `ops` card shares its name with a local one that has a row: only the local card is anchored.
    const remoteCard = [...host.querySelectorAll('div')].find((d) => d.textContent?.includes('on build-A') && d.className.includes('border-dashed'))!
    await over(remoteCard)
    await flush(400)
    expect(popover()).toBeNull()
    await hover('theuth')
    expect(popover()).toBeNull()
  })

  test('an engine without team_health shows no popover, no button, and is never asked', async () => {
    useConnection.setState({ discovery: withoutMethod() })
    wire([busy])
    await mount()
    await hover('ops')
    expect(popover()).toBeNull()
    expect(call.mock.calls.map((c) => c[0])).not.toContain('team_health')
  })

  test('one team_health request serves every card', async () => {
    wire([busy, hot, idle])
    await mount()
    expect(host.querySelectorAll('a[href^="/agents/"][href$="/overview"]').length).toBeGreaterThanOrEqual(5)
    expect(call.mock.calls.filter((c) => c[0] === 'team_health')).toEqual([['team_health', []]])
  })
})

describe('health popover in the list view', () => {
  test('a stats button opens the same content on click, and the row does not navigate', async () => {
    wire([busy, hot, idle])
    await mount('list')
    expect(host.querySelector('[role="region"]')).toBeNull()
    const button = statsButton('ops')!
    await act(async () => button.click())
    const p = popover()!
    expect(p.getAttribute('aria-label')).toBe('ops health, last hour')
    expect(values(p)['tokens / h']).toBe('412k')
    expect(p.textContent).toContain('refreshed 12:30')
    expect(navigate).not.toHaveBeenCalled()
    await act(async () => p.querySelector<HTMLElement>('dl')!.click())
    expect(navigate).not.toHaveBeenCalled()
  })

  test('the list popover pads once: no padded wrapper between its surface and the body', async () => {
    wire([busy])
    await mount('list')
    await act(async () => statsButton('ops')!.click())
    const p = popover()!
    for (let el = p.querySelector<HTMLElement>('[data-slot="health-body"]')!.parentElement!; el !== p; el = el.parentElement!) expect(el.className).not.toMatch(/(^|\s)p[xytblr]?-/)
    expect(p.className).toMatch(/(^|\s)p-3(\s|$)/)
  })

  test('the button of an anomalous agent carries the dot; an agent without a row has no button', async () => {
    wire([busy, hot, idle])
    await mount('list')
    expect(statsButton('backend-b')!.querySelector('[role="img"][aria-label="2 anomalies"]')).not.toBeNull()
    expect(statsButton('ops')!.querySelector('[role="img"]')).toBeNull()
    expect(statsButton('plain')).toBeNull()
    expect(statsButton('writer')).toBeNull()
    expect(statsButton('theuth')).toBeNull()
    expect(host.querySelectorAll('button[aria-label^="Show "]')).toHaveLength(3)
    expect(call.mock.calls.filter((c) => c[0] === 'team_health')).toHaveLength(1)
  })

  test('an engine without team_health has no stats buttons', async () => {
    useConnection.setState({ discovery: withoutMethod() })
    wire([busy])
    await mount('list')
    expect(host.querySelectorAll('button[aria-label^="Show "]')).toHaveLength(0)
  })
})
