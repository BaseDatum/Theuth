import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, useNavigate, useParams, useSearch } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import * as Y from 'yjs'
import { FRAGMENT } from '@theuth/documents/schema'
import type { LiveDocument } from '@/components/editor/useDocument'
import type { DocStatus } from '@/lib/doc/provider'
import { receiveComponent } from '@/rpc/bindings/receive'

const ID = 'facts/prod-jumpwin-aws-rdp-port-3360-and-credentials'
const BODY = 'Jumpwin RDP is on port 3360.'
const meta = receiveComponent('method.knowledge.output.Meta', { id: ID, title: 'Jumpwin RDP', type: 'fact', description: '', tags: [], owner: 'user', visibility: 'private', source: 'model', timestamp: '2026-11-14T12:00:00Z', scope: null, evidence: [] })
let text = `---\ntype: fact\n---\n${BODY}`

let live: LiveDocument
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  getRouteApi: () => ({ useParams: () => useParams({ strict: false }), useSearch: () => useSearch({ strict: false }), useNavigate: () => useNavigate() }),
}))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({ knowledge_get: async () => ({ meta, links: [], cited_by: [], text }) }),
}))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => live }))
// The editor column itself (BlockNote) is not under test: `fallback ?? editor` is the decision `Document` makes.
vi.mock('@/components/editor/DocumentPage', () => ({
  Frame: ({ children }: { children: unknown }) => h('article', null, children as never),
  Action: () => null,
  DocumentPage: ({ fallback }: { fallback?: unknown }) => h('div', null, (fallback as never) ?? h('div', { 'data-testid': 'live-editor' }, 'editor')),
}))
vi.mock('@/components/knowledge/Editor', () => ({ Editor: () => null }))

import { Document } from './Document'
import { UNAVAILABLE_AFTER_MS } from './liveStatus'

notifyManager.setScheduler(queueMicrotask)

/** What BlockNote's Y.XmlFragment looks like for `blocks` (`<blockcontainer><type/></blockcontainer>` each), as the engine's import writes it. */
function provider(blocks: { type: string; text?: string; attrs?: Record<string, string> }[]) {
  const doc = new Y.Doc()
  const fragment = doc.getXmlFragment(FRAGMENT)
  const group = new Y.XmlElement('blockgroup')
  fragment.insert(0, [group])
  const container = (b: (typeof blocks)[number]) => {
    const c = new Y.XmlElement('blockcontainer')
    const block = new Y.XmlElement(b.type)
    for (const [k, v] of Object.entries(b.attrs ?? {})) block.setAttribute(k, v)
    c.insert(0, [block])
    if (b.text !== undefined) block.insert(0, [new Y.XmlText(b.text)])
    return c
  }
  group.insert(0, blocks.map(container))
  let error: string | null = null
  const listeners = new Set<() => void>()
  const saveState = () => ({ pending: 0, lastSavedAt: null, error })
  let snapshot = saveState()
  return {
    doc,
    get saveState() {
      return snapshot
    },
    onSaveState: (cb: () => void) => (listeners.add(cb), () => listeners.delete(cb)),
    fail(message: string) {
      error = message
      snapshot = saveState()
      listeners.forEach((cb) => cb())
    },
  }
}
type Fake = ReturnType<typeof provider>
const asLive = (p: Fake | null, status: DocStatus, error: Error | null = null): LiveDocument => ({ provider: p as never, status, error })

const FRONTMATTER = { type: 'frontmatter', attrs: { yaml: 'type: fact' } }
const EMPTY_PARAGRAPH = { type: 'paragraph' }

let root: Root | undefined
let host: HTMLElement
let qc: QueryClient
async function mount() {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  const rootRoute = createRootRoute({ component: () => h(QueryClientProvider, { client: qc }, h('div', null, h(Document))) })
  const route = createRoute({ getParentRoute: () => rootRoute, path: '/knowledge/$', component: () => null })
  const router = createRouter({ routeTree: rootRoute.addChildren([route]), history: createMemoryHistory({ initialEntries: [`/knowledge/${ID}`] }) })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(RouterProvider, { router })))
  await vi.waitFor(() => expect(host.querySelector('[data-testid="live-editor"], [data-testid="knowledge-readonly"]')).not.toBeNull())
}
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))
const readonly = () => host.querySelector('[data-testid="knowledge-readonly"]')
const notice = () => host.querySelector('[data-testid="knowledge-live-unavailable"]')?.textContent ?? null

beforeEach(() => {
  text = `---\ntype: fact\n---\n${BODY}`
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  host?.remove()
  vi.useRealTimers()
})

describe('a knowledge page whose live document is empty', () => {
  test('keeps the body visible and says so with the engine\'s own error, not the old helper wording', async () => {
    const p = provider([FRONTMATTER, EMPTY_PARAGRAPH])
    live = asLive(p, { kind: 'live' })
    await mount()
    expect(host.querySelector('[data-testid="live-editor"]')).not.toBeNull()
    await advance(UNAVAILABLE_AFTER_MS + 1)
    expect(readonly()?.textContent).toContain(BODY)
    expect(notice()).toBe('live editing unavailable: the live document stayed empty although the file has a body (the engine reported no error)')
    await act(async () => p.fail('doc_sync: import refused: bad frontmatter'))
    expect(notice()).toBe('live editing unavailable: doc_sync: import refused: bad frontmatter')
    expect(readonly()?.textContent).toContain(BODY)
    expect(host.textContent).not.toContain('documents helper')
  })

  test('a refused binding keeps the body too, with the refusal as the notice', async () => {
    live = asLive(null, { kind: 'connecting' }, new Error('doc_resolve: knowledge is not open on this engine'))
    await mount()
    expect(readonly()?.textContent).toContain(BODY)
    expect(notice()).toBe('live editing unavailable: doc_resolve: knowledge is not open on this engine')
  })
})

describe('content already shown is never replaced by an error', () => {
  test('an editor that went live with content keeps it past the 3 s clock', async () => {
    live = asLive(provider([FRONTMATTER, { type: 'paragraph', text: BODY }]), { kind: 'live' })
    await mount()
    await advance(UNAVAILABLE_AFTER_MS * 2)
    expect(host.querySelector('[data-testid="live-editor"]')).not.toBeNull()
    expect(readonly()).toBeNull()
  })

  test('text that arrived after the clock was armed, then deleted, does not turn the editor into an error', async () => {
    const p = provider([FRONTMATTER, EMPTY_PARAGRAPH])
    live = asLive(p, { kind: 'live' })
    await mount()
    const group = p.doc.getXmlFragment(FRAGMENT).get(0) as Y.XmlElement
    await act(async () => {
      p.doc.transact(() => {
        const block = new Y.XmlElement('paragraph')
        block.insert(0, [new Y.XmlText(BODY)])
        const c = new Y.XmlElement('blockcontainer')
        c.insert(0, [block])
        group.insert(group.length, [c])
      })
    })
    await advance(UNAVAILABLE_AFTER_MS - 1)
    await act(async () => p.doc.transact(() => group.delete(1, group.length - 1)))
    await advance(2)
    expect(host.querySelector('[data-testid="live-editor"]')).not.toBeNull()
    expect(readonly()).toBeNull()
  })
})

describe('regression: a concept whose whole body is an image goes live with it (01a251dd-55a7)', () => {
  // The engine's import of `![](attachments/…png)` is an `image` block with a `url` and no text at all; the 3 s check
  // read "no text" as "the import failed" and replaced the editor that showed the image with the error screen.
  test('an image-only body is content: no fallback, no notice', async () => {
    text = '---\ntype: fact\n---\n![](attachments/0123456789abcdef.png)\n'
    live = asLive(provider([FRONTMATTER, { type: 'image', attrs: { url: 'attachments/0123456789abcdef.png', caption: '' } }]), { kind: 'live' })
    await mount()
    await advance(UNAVAILABLE_AFTER_MS * 2)
    expect(host.querySelector('[data-testid="live-editor"]')).not.toBeNull()
    expect(notice()).toBeNull()
  })
})
