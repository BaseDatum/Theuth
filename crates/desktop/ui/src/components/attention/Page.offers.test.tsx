import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { flush } from '@/components/settings/link-test-kit'
import { buttonByText, builtinCategories, click, summary } from '@/components/profiles/test-kit'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { ProfileOffer } from '@/rpc/bindings/method.agent.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { Page } from './Page'

notifyManager.setScheduler(queueMicrotask)
vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
const api = vi.hoisted(() => ({
  attention_list: vi.fn(),
  profiles_list: vi.fn(),
  profile_offers_list: vi.fn(),
  profile_offer_accept: vi.fn(),
  profile_offer_dismiss: vi.fn(),
  list_builtins: vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
window.HTMLElement.prototype.scrollIntoView = () => {}
window.scrollTo = () => {}

const offer: ProfileOffer = { id: 'plugin:demo:1', source: 'plugin:demo', content_sha256: 'x', offered_at_ms: 1, profile: { name: 'demo-reader', groups: { files: 'included' }, skills: ['rust'], mcp: [], tools: [] } }
let root: Root | undefined
let host: HTMLElement

beforeEach(() => {
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
  let pending = [offer]
  api.attention_list.mockResolvedValue([])
  api.profiles_list.mockResolvedValue([summary('research')])
  api.profile_offers_list.mockImplementation(async () => pending)
  api.profile_offer_dismiss.mockImplementation(async () => ((pending = []), null))
  api.list_builtins.mockResolvedValue(builtinCategories())
})
afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  vi.clearAllMocks()
})

async function mount() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const top = createRootRoute({ component: () => h(TooltipProvider, null, h(SidebarProvider, null, h(Outlet))) })
  const attention = createRoute({ getParentRoute: () => top, path: '/attention', component: Page })
  const router = createRouter({ routeTree: top.addChildren([attention]), history: createMemoryHistory({ initialEntries: ['/attention'] }) })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(RouterProvider, { router }))))
  await flush()
}

test('the Inbox page shows the offer on top of an otherwise empty list, counts it, and acting on it removes it', async () => {
  await mount()
  const list = host.querySelector('ul[aria-label="Suggested profiles"]')!
  expect(list.textContent).toContain('Suggested profile')
  expect(list.textContent).toContain('demo-reader')
  expect(host.querySelector('[data-testid="inbox-summary"]')!.textContent).toContain('1 stopped on you')
  await click(buttonByText(list, 'Dismiss')!)
  await flush()
  expect(api.profile_offer_dismiss).toHaveBeenCalledWith('plugin:demo:1')
  expect(host.querySelector('ul[aria-label="Suggested profiles"]')).toBeNull()
  expect(host.querySelector('[data-testid="inbox-summary"]')!.textContent).toContain('0 stopped on you')
})
