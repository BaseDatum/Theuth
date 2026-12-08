import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useConnection } from '@/store/connection'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'
import { Header, OwnerDetail } from './Header'

const rpc = vi.hoisted(() => ({ api: {} as Record<string, unknown> }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => rpc.api }))

const mounted: ReturnType<typeof createRoot>[] = []
afterEach(async () => {
  while (mounted.length) await act(async () => mounted.pop()!.unmount())
  document.body.innerHTML = ''
})

const P50 = 'engine-p50'
const ME = 'engine-me'
const mesh = { self_id: ME, self_name: 'eng-lead', peers: [{ id: P50, name: 'P50', reachable: true }] }
const row = (over: object) => ({ id: 's', title: 'A chat', created_at: '2026-01-01T00:00:00Z', here: true, owner: ME, epoch: 1, agent: null, ...over })

function engine() {
  const methods = ['list_sessions', 'mesh_status', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() }, info: { favorite_models: [] } as never })
}

/** The header of session `id` over `rows`, and the text of its `on HOST` badge (empty when there is none). */
async function badge(id: string, rows: object[], agent: string | null) {
  engine()
  rpc.api = { list_sessions: async () => rows, mesh_status: async () => mesh }
  useSessions.setState((s) => ({ sessions: { ...s.sessions, [id]: { ...empty(id), agent, model: agent ?? 'anthropic/claude-opus-4-1' } as never } }))
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  mounted.push(root)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const el: ReactElement = createElement(QueryClientProvider, { client: qc }, createElement(TooltipProvider, null, createElement(SidebarProvider, null, createElement(Header, { session: id }))))
  await act(async () => root.render(el))
  await vi.waitFor(() => expect(host.textContent).toContain('A chat'))
  await act(async () => void (await new Promise((r) => setTimeout(r, 50))))
  return [...host.querySelectorAll('span')].map((e) => e.textContent ?? '').find((t) => /^on /.test(t)) ?? ''
}

test('the header names the machine a helper spawned on a node runs on: "on P50"', async () => {
  expect(await badge('n1', [row({ id: 'n1', agent: 'P50', remote_engine: P50 })], 'P50')).toBe('on P50')
})

test('the header still names the owner of a chat homed on another machine: "on P50"', async () => {
  expect(await badge('r1', [row({ id: 'r1', here: false, owner: P50 })], null)).toBe('on P50')
})

test('a local chat, and a harness chat on this machine, show no machine badge', async () => {
  expect(await badge('l1', [row({ id: 'l1' })], null)).toBe('')
  expect(await badge('l2', [row({ id: 'l2', agent: 'omp' })], 'omp')).toBe('')
})

test.each([
  ['this engine (self_id)', ME, 'record on eng-lead'],
  ['a peer', P50, 'record on P50'],
])('the compact menu Owner hover names the record engine by name when it is %s', async (_where, home, text) => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  mounted.push(root)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  engine()
  rpc.api = { mesh_status: async () => mesh }
  qc.setQueryData(['mesh'], mesh)
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, createElement(OwnerDetail, { owner: 'engine-far', epoch: 2, home }))))
  expect(host.querySelector('span')?.getAttribute('title')).toContain(text)
})
