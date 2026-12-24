import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { AGENTS, MESH } from '@/components/tasks/mock'
import { makeApi } from '@/rpc/bindings/client'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { ORG_COLLAPSED_KEY } from './org-groups'

const navigate = vi.fn()
let isMobile = false

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, ...rest }: { to: string; params?: Record<string, string>; children: unknown }) =>
    h('a', { href: to.replace(/\$(\w+)/g, (_, k: string) => params?.[k] ?? ''), ...rest }, children as never),
  useNavigate: () => navigate,
}))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('@/components/ui/sidebar', () => ({
  useSidebar: () => ({ isMobile }),
  useSidebarIsMobile: () => isMobile,
}))

import { AgentsView } from './AgentsView'

const BASE = AGENTS[0]!
const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })

const member = (
  name: string,
  opts: { reports_to?: string; org?: string | null; status?: AgentSummary['status']; proposed_by?: string | null } = {},
): AgentSummary => ({
  ...BASE,
  status: opts.status ?? 'idle',
  file: {
    ...BASE.file,
    name,
    title: name,
    reports_to: opts.reports_to ?? 'theuth',
    proposed_by: opts.proposed_by ?? null,
    ...(opts.org !== undefined ? { org: opts.org } : {}),
  },
  desk: null,
  open_tasks: 0,
})

const flatRoster: AgentSummary[] = [
  member('theuth', { reports_to: '' }),
  member('ops'),
  member('writer', { reports_to: 'ops' }),
]

const orgRoster: AgentSummary[] = [
  member('theuth', { reports_to: '' }),
  member('usage-watch', { reports_to: 'theuth' }),
  member('cos-4aday', { reports_to: 'theuth', org: '4aDay' }),
  member('eng-4aday', { reports_to: 'cos-4aday', org: '4aDay' }),
  member('ops-gsc', { reports_to: 'theuth', org: 'GSC' }),
]

let host: HTMLElement | null = null
let root: ReturnType<typeof createRoot> | null = null
const call = vi.fn()

const wire = (roster: AgentSummary[]) =>
  call.mockImplementation(async (method: string) => {
    if (method === 'agents_list') return roster
    if (method === 'mesh_status') return MESH
    if (method === 'engine_agents_list') return roster.map((r) => ({ engine: MESH.self_id, file: r.file }))
    if (method === 'tasks_list') return []
    if (method === 'team_health') return { window_ms: 3_600_000, generated_ms: 0, agents: [] }
    return null
  })

async function mount() {
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(AgentsView))))
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20))
  })
}

async function unmount() {
  if (root) {
    await act(async () => root!.unmount())
    root = null
  }
  if (host) {
    host.remove()
    host = null
  }
}

beforeEach(() => {
  isMobile = false
  call.mockReset()
  navigate.mockReset()
  localStorage.clear()
  useConnection.setState({ client: { call } as never, api: makeApi({ call }), discovery: legacy() })
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
})

const toggleLabels = () =>
  [...host!.querySelectorAll<HTMLButtonElement>('[aria-label="Agent view"] button')].map((b) => b.getAttribute('aria-label'))

describe('AgentsView org grouping', () => {
  test('zero-org fallback: renders no org groups, no Ungrouped heading, no org badges, and only 2 toggle buttons', async () => {
    wire(flatRoster)
    await mount()

    expect(host!.querySelectorAll('[data-org-group]')).toHaveLength(0)
    expect(host!.textContent).not.toContain('Ungrouped')
    expect(host!.querySelectorAll('[data-slot="org-badge"]')).toHaveLength(0)
    expect(toggleLabels()).toEqual(['Org chart', 'List'])
    expect(host!.querySelector('svg')).not.toBeNull()
    expect(host!.querySelector('a[href="/agents/ops/overview"]')).not.toBeNull()
  })

  test('grouped default on desktop: defaults to Groups view with 3 ordered sections, exact casing, counts, and org badges', async () => {
    wire(orgRoster)
    await mount()

    expect(toggleLabels()).toEqual(['Groups', 'Org chart', 'List'])

    const sections = [...host!.querySelectorAll<HTMLElement>('[data-org-group]')]
    expect(sections.map((s) => s.getAttribute('data-org-group'))).toEqual(['4aday', 'gsc', ''])

    const headers = sections.map((s) => {
      const btn = s.querySelector<HTMLButtonElement>('[data-org-toggle]')!
      const labelSpan = btn.querySelectorAll('span')[0]!
      const countSpan = btn.querySelector('[data-org-count]')!
      expect(btn.getAttribute('aria-expanded')).toBe('true')
      expect(btn.className).toContain('min-h-11')
      expect(labelSpan.className).not.toContain('uppercase')
      return [labelSpan.textContent, countSpan.textContent]
    })
    expect(headers).toEqual([
      ['4aDay', '2'],
      ['GSC', '1'],
      ['Ungrouped', '2'],
    ])

    const badges = [...host!.querySelectorAll('[data-slot="org-badge"]')].map((b) => b.textContent)
    expect(badges).toEqual(['4aDay', '4aDay', 'GSC'])

    // Untagged agents in Ungrouped have no org badge.
    const ungroupedSection = host!.querySelector<HTMLElement>('[data-org-group=""]')!
    expect(ungroupedSection.querySelectorAll('[data-slot="org-badge"]')).toHaveLength(0)
    expect(ungroupedSection.querySelector('a[href="/agents/theuth/overview"]')).not.toBeNull()
    expect(ungroupedSection.querySelector('a[href="/agents/usage-watch/overview"]')).not.toBeNull()
  })

  test('collapse/expand & persistence: clicking toggle hides cards, persists to localStorage, and survives remount', async () => {
    wire(orgRoster)
    await mount()

    const toggle = host!.querySelector<HTMLButtonElement>('[data-org-toggle="4aday"]')!
    expect(toggle.getAttribute('aria-expanded')).toBe('true')
    expect(host!.querySelector('a[href="/agents/cos-4aday/overview"]')).not.toBeNull()
    expect(host!.querySelector('a[href="/agents/eng-4aday/overview"]')).not.toBeNull()

    await act(async () => toggle.click())

    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    expect(host!.querySelector('a[href="/agents/cos-4aday/overview"]')).toBeNull()
    expect(host!.querySelector('a[href="/agents/eng-4aday/overview"]')).toBeNull()
    expect(host!.querySelector('a[href="/agents/ops-gsc/overview"]')).not.toBeNull()
    expect(localStorage.getItem(ORG_COLLAPSED_KEY)).toBe('["4aday"]')

    // Remount fresh and confirm collapsed state persists.
    await unmount()
    await mount()

    const remountedToggle = host!.querySelector<HTMLButtonElement>('[data-org-toggle="4aday"]')!
    expect(remountedToggle.getAttribute('aria-expanded')).toBe('false')
    expect(host!.querySelector('a[href="/agents/cos-4aday/overview"]')).toBeNull()
    expect(host!.querySelector('a[href="/agents/eng-4aday/overview"]')).toBeNull()

    // Clicking again re-expands and clears persistence.
    await act(async () => remountedToggle.click())
    expect(remountedToggle.getAttribute('aria-expanded')).toBe('true')
    expect(host!.querySelector('a[href="/agents/cos-4aday/overview"]')).not.toBeNull()
    expect(localStorage.getItem(ORG_COLLAPSED_KEY)).toBe('[]')
  })

  test('List view renders collapsible table sections with intra-org indented rows', async () => {
    wire(orgRoster)
    await mount()

    const listBtn = host!.querySelector<HTMLButtonElement>('[aria-label="Agent view"] button[aria-label="List"]')!
    await act(async () => listBtn.click())

    expect(host!.querySelector('table')).not.toBeNull()
    const tbodies = [...host!.querySelectorAll<HTMLTableSectionElement>('tbody[data-org-group]')]
    expect(tbodies.map((b) => b.getAttribute('data-org-group'))).toEqual(['4aday', 'gsc', ''])

    const fourADayBody = host!.querySelector<HTMLTableSectionElement>('tbody[data-org-group="4aday"]')!
    const dataRows = [...fourADayBody.querySelectorAll('tr')].slice(1)
    expect(dataRows).toHaveLength(2)
    expect(dataRows[0]!.textContent).toContain('cos-4aday')
    expect(dataRows[0]!.querySelector<HTMLElement>('td > span')!.style.paddingLeft).toBe('0px')
    expect(dataRows[1]!.textContent).toContain('eng-4aday')
    expect(dataRows[1]!.querySelector<HTMLElement>('td > span')!.style.paddingLeft).toBe('18px')

    // Collapsing hides the rows in that section.
    const toggle = fourADayBody.querySelector<HTMLButtonElement>('[data-org-toggle="4aday"]')!
    await act(async () => toggle.click())
    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    expect(fourADayBody.querySelectorAll('tr')).toHaveLength(1)
  })

  test('Mobile/iOS viewport forces collapsible grouped table view with touch-friendly headers even when VIEW_KEY is unset', async () => {
    isMobile = true
    wire(orgRoster)
    await mount()

    expect(localStorage.getItem('theuth.agents-view')).toBeNull()
    expect(host!.querySelector('table')).not.toBeNull()

    const fourADayBody = host!.querySelector<HTMLTableSectionElement>('tbody[data-org-group="4aday"]')!
    const toggle = fourADayBody.querySelector<HTMLButtonElement>('[data-org-toggle="4aday"]')!
    expect(toggle.className).toContain('min-h-11')
    expect(toggle.getAttribute('aria-expanded')).toBe('true')
    expect(fourADayBody.querySelectorAll('tr')).toHaveLength(3)

    await act(async () => toggle.click())
    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    expect(fourADayBody.querySelectorAll('tr')).toHaveLength(1)

    await act(async () => toggle.click())
    expect(toggle.getAttribute('aria-expanded')).toBe('true')
    expect(fourADayBody.querySelectorAll('tr')).toHaveLength(3)
  })

  test('Org chart view renders pan/zoom tree with org badges on tagged cards', async () => {
    wire(orgRoster)
    await mount()

    const orgChartBtn = host!.querySelector<HTMLButtonElement>('[aria-label="Agent view"] button[aria-label="Org chart"]')!
    await act(async () => orgChartBtn.click())

    expect(localStorage.getItem('theuth.agents-view')).toBe('org')
    expect(host!.querySelectorAll('[data-org-group]')).toHaveLength(0)
    expect(host!.querySelector('svg')).not.toBeNull()

    const cardFor = (name: string) => host!.querySelector<HTMLElement>(`a[href="/agents/${name}/overview"]`)!.parentElement!
    expect(cardFor('cos-4aday').querySelector('[data-slot="org-badge"]')?.textContent).toBe('4aDay')
    expect(cardFor('eng-4aday').querySelector('[data-slot="org-badge"]')?.textContent).toBe('4aDay')
    expect(cardFor('ops-gsc').querySelector('[data-slot="org-badge"]')?.textContent).toBe('GSC')
    expect(cardFor('theuth').querySelector('[data-slot="org-badge"]')).toBeNull()
    expect(cardFor('usage-watch').querySelector('[data-slot="org-badge"]')).toBeNull()
  })

  test('HiringInbox displays OrgBadge on proposed agents with org set', async () => {
    const proposedHire = member('new-4aday', { status: 'proposed', proposed_by: 'agent:theuth', org: '4aDay' })
    wire([...orgRoster, proposedHire])
    await mount()

    const hiring = host!.querySelector<HTMLElement>('section[aria-label="Hiring"]')!
    expect(hiring).not.toBeNull()
    expect(hiring.querySelector('[data-slot="org-badge"]')?.textContent).toBe('4aDay')
    // Proposed agent does not leak into grouped sections.
    expect(host!.querySelector('[data-org-group="4aday"] a[href="/agents/new-4aday/overview"]')).toBeNull()
  })
})
