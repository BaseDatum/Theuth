import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, useNavigate, useParams, useSearch } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { notify } from '@/lib/notify'
import { makeApi } from '@/rpc/bindings/client'
import type { Meta } from '@/rpc/bindings/method.knowledge.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

// Real `makeApi` over a recording transport: pins the positional `knowledge_approve(id)` the engine takes, and that the
// list and the concept are read again afterwards.
vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  getRouteApi: () => ({ useParams: () => useParams({ strict: false }), useSearch: () => useSearch({ strict: false }), useNavigate: () => useNavigate() }),
}))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => ({ provider: null, status: { kind: 'connecting' } }) }))
vi.mock('@/components/editor/Editor', () => ({ Editor: () => null }))
vi.mock('@/components/knowledge/Editor', () => ({ Editor: () => null }))
window.HTMLElement.prototype.scrollIntoView = () => {}

import { Document } from './Document'
import { Explorer } from './Explorer'
import { approvedByLabel } from './status'

notifyManager.setScheduler(queueMicrotask)

const PROPOSED = 'procedures/restart-the-fleet'
const TIDY = 'facts/prod-port'
const DREAMT = 'facts/merged-by-dreaming'

const concept = (id: string, over: Record<string, unknown> = {}): Meta =>
  receiveComponent('method.knowledge.output.Meta', { id, title: id.split('/')[1]!, type: 'procedure', description: '', tags: [], owner: 'user', visibility: 'team', source: 'harvest', timestamp: '2026-11-14T12:00:00Z', scope: null, evidence: [], ...over })

type Call = { method: string; params: unknown[] }
type Engine = { calls: Call[]; metas: Meta[]; refuse?: Error; sent: (method: string) => Call[] }

function engine(metas: Meta[]): Engine {
  const e: Engine = { calls: [], metas, sent: (m) => e.calls.filter((c) => c.method === m) }
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      e.calls.push({ method, params })
      switch (method) {
        case 'knowledge_list':
          return e.metas.map((m) => ({ ...m })) as T
        case 'knowledge_get': {
          const meta = e.metas.find((m) => m.id === params[0])!
          return { meta: { ...meta }, links: [], cited_by: [], text: `---\ntype: ${meta.type}\n---\nBody of ${meta.id}.` } as T
        }
        case 'knowledge_approve': {
          if (e.refuse) throw e.refuse
          const i = e.metas.findIndex((m) => m.id === params[0])
          e.metas[i] = { ...e.metas[i]!, status: 'tidy', approved_by: 'user' }
          return e.metas[i] as T
        }
        case 'knowledge_sync':
          return { added: 0, updated: 0, removed: 0 } as T
        default:
          return [] as T
      }
    },
  }
  useConnection.setState({ api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  return e
}

let root: Root | undefined
let host: HTMLElement
let qc: QueryClient
/** Explorer (rail + Outlet) over Document at `/knowledge/$`, as the app routes them. */
async function mount(path: string) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  const rootRoute = createRootRoute({
    component: () => h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(SidebarProvider, null, h(Outlet)))),
  })
  const explorer = createRoute({ getParentRoute: () => rootRoute, path: '/knowledge', component: Explorer })
  const doc = createRoute({ getParentRoute: () => explorer, path: '$', component: Document })
  const router = createRouter({ routeTree: rootRoute.addChildren([explorer.addChildren([doc])]), history: createMemoryHistory({ initialEntries: [path] }) })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(RouterProvider, { router })))
  await settle()
}
const settle = async () => {
  for (let i = 0; i < 12; i++) await act(async () => void (await Promise.resolve()))
}
const button = (name: string) => [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => (b.getAttribute('aria-label') ?? b.textContent) === name)
const click = async (el: Element | undefined) => {
  await act(async () => el!.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })))
  await settle()
}
const rows = () => [...host.querySelectorAll<HTMLAnchorElement>('nav[aria-label="Documents"] a')]
const rowFor = (id: string) => rows().find((a) => a.getAttribute('href')?.endsWith(id))
const approve = () => button('Approve')

let e: Engine
beforeEach(() => {
  e = engine([
    concept(PROPOSED, { status: 'proposed' }),
    concept(TIDY, { type: 'fact', visibility: 'private' }),
    concept(DREAMT, { type: 'fact', source: 'dreaming' }),
  ])
  vi.mocked(notify.error).mockClear()
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  host?.remove()
})

describe('(b) the tree', () => {
  test('a proposed concept\'s row carries a proposed badge; a tidy one carries none', async () => {
    await mount('/knowledge')
    expect(rowFor(PROPOSED)?.textContent).toContain('proposed')
    expect(rowFor(TIDY)?.textContent).not.toContain('proposed')
  })
})

describe('(c) the open document', () => {
  test('a proposed concept shows its badge and an Approve button', async () => {
    await mount(`/knowledge/${PROPOSED}`)
    expect(approve()).toBeDefined()
    expect(host.textContent).toContain('Awaiting approval')
    expect([...host.querySelectorAll('[data-slot="badge"]')].some((b) => b.textContent === 'proposed' && !rowFor(PROPOSED)?.contains(b))).toBe(true)
  })

  test('a concept that is not proposed has no Approve button', async () => {
    await mount(`/knowledge/${TIDY}`)
    expect(e.sent('knowledge_get')).toHaveLength(1)
    expect(approve()).toBeUndefined()
    expect(host.textContent).not.toContain('Awaiting approval')
    expect(host.textContent).not.toContain('Approved by')
  })
})

describe('(d) pressing Approve', () => {
  test('sends knowledge_approve([id]) once, disables while pending, refetches list and concept, then badge and button are gone and Approved by you shows', async () => {
    let release: () => void = () => {}
    const gate = new Promise<void>((r) => (release = r))
    const inner = useConnection.getState().api!
    useConnection.setState({ api: { ...inner, knowledge_approve: async (id: string) => (await gate, inner.knowledge_approve(id)) } as typeof inner })
    await mount(`/knowledge/${PROPOSED}`)
    const lists = e.sent('knowledge_list').length
    const gets = e.sent('knowledge_get').length
    const btn = approve()!
    await click(btn)
    expect(btn.disabled).toBe(true)
    await click(btn)
    await act(async () => release())
    await settle()
    expect(e.sent('knowledge_approve')).toHaveLength(1)
    expect(JSON.parse(JSON.stringify(e.sent('knowledge_approve')[0]))).toEqual({ method: 'knowledge_approve', params: [PROPOSED] })
    expect(e.sent('knowledge_list').length).toBeGreaterThan(lists)
    expect(e.sent('knowledge_get').length).toBeGreaterThan(gets)
    expect(approve()).toBeUndefined()
    expect(host.textContent).not.toContain('Awaiting approval')
    expect(host.textContent).toContain('Approved by you')
    expect(rowFor(PROPOSED)?.textContent).not.toContain('proposed')
  })
})

describe('(e) Approved by', () => {
  test.each([
    [null, null],
    [undefined, null],
    ['user', 'you'],
    ['agent:eng-lead', 'eng-lead'],
  ])('approvedByLabel(%s) is %s', (by, label) => {
    expect(approvedByLabel(by)).toBe(label)
  })

  test.each([
    ['user', 'Approved by you'],
    ['agent:eng-lead', 'Approved by eng-lead'],
  ])('a concept approved_by %s reads "%s" without any press', async (by, text) => {
    e.metas[0] = concept(PROPOSED, { approved_by: by })
    await mount(`/knowledge/${PROPOSED}`)
    expect(host.textContent).toContain(text)
    expect(approve()).toBeUndefined()
  })

  test('no approved_by: nothing', async () => {
    await mount(`/knowledge/${TIDY}`)
    expect(host.textContent).not.toContain('Approved by')
  })
})

describe('(f) the engine refuses', () => {
  test('its message is toasted, the concept stays proposed and Approve is pressable again', async () => {
    e.refuse = new Error('knowledge_approve: only the owner or the author\'s manager may approve')
    await mount(`/knowledge/${PROPOSED}`)
    await click(approve())
    expect(notify.error).toHaveBeenCalledWith('knowledge_approve: only the owner or the author\'s manager may approve')
    expect(approve()?.disabled).toBe(false)
    expect(host.textContent).toContain('Awaiting approval')
    expect(host.textContent).not.toContain('Approved by')
    expect(rowFor(PROPOSED)?.textContent).toContain('proposed')
  })
})

describe('(g) the Proposed filter', () => {
  test('shows only proposed concepts and clears the dreaming filter; a second press clears it', async () => {
    await mount('/knowledge')
    expect(rows()).toHaveLength(3)
    const dreaming = button('Changed by dreaming')!
    const proposed = button('Proposed — awaiting approval')!
    expect(proposed.getAttribute('aria-pressed')).toBe('false')
    await click(dreaming)
    expect(rows().map((a) => a.getAttribute('href'))).toEqual([`/knowledge/${DREAMT}`, `/knowledge/${PROPOSED}`])
    await click(proposed)
    expect(proposed.getAttribute('aria-pressed')).toBe('true')
    expect(dreaming.getAttribute('aria-pressed')).toBe('false')
    expect(rows().map((a) => a.getAttribute('href'))).toEqual([`/knowledge/${PROPOSED}`])
    await click(dreaming)
    expect(proposed.getAttribute('aria-pressed')).toBe('false')
    expect(dreaming.getAttribute('aria-pressed')).toBe('true')
    await click(dreaming)
    await click(proposed)
    await click(proposed)
    expect(rows()).toHaveLength(3)
  })

  test('with nothing proposed the list says so', async () => {
    e.metas.splice(0, 1)
    await mount('/knowledge')
    await click(button('Proposed — awaiting approval'))
    expect(host.textContent).toContain('Nothing awaiting approval')
  })
})
