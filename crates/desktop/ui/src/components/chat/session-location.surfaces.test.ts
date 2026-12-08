// One definition of where a session is: the engine that runs its turns. A helper spawned on a node (`agent: "<node>"`,
// the proxy row carries `remote_engine`) has its record on the caller's engine and runs on the node; the sidebar row,
// the chat header and the composer placeholder must all name the node, never the record's engine.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ComponentProps, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SessionItem } from '@/components/sidebar/SessionItem'
import { AgentTree } from '@/components/sidebar/AgentTree'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import type * as Rpc from '@/lib/rpc'
import { queryKeys } from '@/lib/rpc'
import { keys } from '@/components/tasks/queries'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useConnection } from '@/store/connection'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { Header } from './Header'

const rpc = vi.hoisted(() => ({ rows: [] as object[], agents: [] as object[] }))
const api = new Proxy({} as Record<string, unknown>, {
  get: (_t, k: string) => {
    if (k === 'list_sessions') return async () => rpc.rows
    if (k === 'list_agents') return async () => rpc.agents
    if (k === 'mesh_status') return async () => MESH
    return async () => (k.startsWith('list_') ? [] : null)
  },
})
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: () => '/c',
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => h('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))
window.HTMLElement.prototype.scrollIntoView = () => {}

const HUB = 'engine-333'
const CLOUD = 'engine-sky-cloud'
const OTHER = 'engine-xeus'
const MESH = {
  self_id: HUB,
  self_name: '333',
  peers: [
    { id: CLOUD, name: 'sky-cloud', reachable: true },
    { id: OTHER, name: 'xeus', reachable: true },
  ],
  stats: [],
}
const DESK = 'desk'
const KID = 'sc-oauth'
const row = (over: object) => ({ id: KID, title: 'sc-oauth', name: 'sc-oauth', created_at: '2026-12-08T10:00:00Z', updated_at: '2026-12-08T10:01:00Z', epoch: 4, parent: DESK, agent: 'sky-cloud', model: 'sky-cloud', here: true, owner: HUB, running: false, ...over })
const desk = row({ id: DESK, title: 'theuth desk', name: null, parent: null, agent: null, model: 'm' })

let root: Root
let host: HTMLDivElement
let qc: QueryClient

function engine() {
  const methods = ['list_sessions', 'list_agents', 'mesh_status', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() }, info: { default_model: 'm', default_effort: null, favorite_models: [] } as never })
}

beforeEach(() => {
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  engine()
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
})
afterEach(async () => {
  await act(async () => root.unmount())
  qc.clear()
  document.body.innerHTML = ''
})

/** Mounts `el` over a cache that already holds `list_sessions` and `mesh_status`, so no surface waits on a fetch. */
async function render(el: ReactElement) {
  qc.setQueryData(queryKeys.sessions, rpc.rows)
  qc.setQueryData(keys.mesh, MESH)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(SidebarProvider, null, el)))))
}

/** The sidebar's subagent row: its machine chip. */
async function sidebarChip(): Promise<string | null> {
  rpc.agents = [receiveComponent('method.agent.output.AgentInfo', { id: KID, parent: DESK, depth: 1, name: 'sc-oauth', agent: 'sky-cloud', model: 'm', state: { state: 'running' }, started_at: '2026-12-08T10:00:00Z', finished_at: null, last: '' })]
  await render(h(AgentTree, { session: DESK, active: undefined }))
  return await chip()
}

/** The sidebar chip once the subtree's `list_agents` has landed. */
async function chip(): Promise<string | null> {
  await vi.waitFor(() => expect(host.querySelector('a[href="/c/sc-oauth"]')).not.toBeNull())
  return host.querySelector('span[title^="runs on"]')?.textContent ?? null
}

/** The chat header's `on HOST` badge. */
async function headerChip(): Promise<string | null> {
  useSessions.setState((s) => ({ sessions: { ...s.sessions, [KID]: { ...empty(KID), agent: 'sky-cloud', model: 'sky-cloud' } as never } }))
  await render(h(Header, { session: KID }))
  return [...host.querySelectorAll('span')].map((e) => e.textContent ?? '').find((t) => /^on /.test(t)) ?? null
}

/** The composer's idle placeholder. */
async function placeholder(agent: string | null = 'sky-cloud'): Promise<string> {
  useSessions.setState((s) => ({ sessions: { ...s.sessions, [KID]: { ...empty(KID), agent, model: agent ?? 'm' } as never } }))
  await render(h(Composer, { session: KID, pane: null }))
  const el = host.querySelector('[data-placeholder], textarea[placeholder], [placeholder]')
  // The name never breaks (a word joiner after its hyphen); the words are what a reader sees.
  return (el?.getAttribute('data-placeholder') ?? el?.getAttribute('placeholder') ?? '').replace(/\u2060/g, '')
}

/** Record on this engine (the proxy the desk holds), and the same record replicated to a third engine. */
const SHAPES = {
  'proxy on the engine that spawned it': [desk, row({ remote_engine: CLOUD })],
  'proxy replicated from another engine': [desk, row({ remote_engine: CLOUD, here: false, owner: OTHER })],
} as const

for (const [shape, rows] of Object.entries(SHAPES)) {
  test(`a node-hosted child (${shape}): the sidebar row names sky-cloud, not the record's engine`, async () => {
    rpc.rows = [...rows]
    expect(await sidebarChip()).toBe('sky-cloud')
  })
  test(`a node-hosted child (${shape}): the chat header names sky-cloud`, async () => {
    rpc.rows = [...rows]
    expect(await headerChip()).toBe('on sky-cloud')
  })
  test(`a node-hosted child (${shape}): the composer placeholder names sky-cloud`, async () => {
    rpc.rows = [...rows]
    expect(await placeholder()).toBe('Message — runs on sky-cloud')
  })
}

test('a local session is unchanged: the sidebar names this engine, the header and composer name no machine', async () => {
  rpc.rows = [desk, row({ id: KID, agent: null, model: 'm' })]
  rpc.agents = [receiveComponent('method.agent.output.AgentInfo', { id: KID, parent: DESK, depth: 1, name: 'sc-oauth', agent: null, model: 'm', state: { state: 'running' }, started_at: '2026-12-08T10:00:00Z', finished_at: null, last: '' })]
  await render(h(AgentTree, { session: DESK, active: undefined }))
  expect(await chip()).toBe('333')
  await act(async () => root.render(h('div')))
  useSessions.setState((s) => ({ sessions: { ...s.sessions, [KID]: { ...empty(KID), agent: null, model: 'm' } as never } }))
  await render(h(Header, { session: KID }))
  expect([...host.querySelectorAll('span')].some((e) => /^on /.test(e.textContent ?? ''))).toBe(false)
  await act(async () => root.render(h('div')))
  expect(await placeholder(null)).toBe('…')
})

test('a top-level chat row of a node-hosted session names the node too', async () => {
  const r = row({ remote_engine: CLOUD, parent: null })
  await render(
    h(SessionItem, { id: KID, title: 'sc-oauth', created: r.created_at, tags: [], pinned: false, archived: false, project: null, owner: HUB, epoch: 4, here: true, remoteEngine: CLOUD, running: false, endless: false, agent: 'sky-cloud', subagents: undefined, active: false, selected: false, selecting: false, select: vi.fn() } as never),
  )
  expect(host.querySelector('span[title^="runs on"]')?.textContent).toBe('sky-cloud')
})

/** The hover of the header's `on HOST` chip. */
async function headerChipTitle(): Promise<string | null> {
  await headerChip()
  return [...host.querySelectorAll('span')].find((e) => /^on /.test(e.textContent ?? ''))?.getAttribute('title') ?? null
}

test.each([
  ['this engine', { remote_engine: CLOUD }, 'record on 333'],
  ['a peer', { remote_engine: CLOUD, here: false, owner: OTHER }, 'record on xeus'],
])('the header chip hover names the engine holding the record by name when it is %s', async (_where, over, text) => {
  rpc.rows = [desk, row(over)]
  expect(await headerChipTitle()).toContain(text)
})
