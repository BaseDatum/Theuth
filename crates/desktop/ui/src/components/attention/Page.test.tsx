// Design 248 P1 acceptance tests: three lanes & counts, printed order rule, NO GraphRegion in /attention,
// digest Mark seen empties the digest, zero lane-1 empty state, and identical order on desktop & phone.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { flush } from '@/components/settings/link-test-kit'
import { ATTENTION_FIXTURE_NOW as NOW, design248Fixture } from '@/components/settings/attention-fixtures'
import { SidebarInset, SidebarProvider } from '@/components/ui/sidebar'
import { safeChromeClass } from '@/components/ui/safe-chrome'
import { clearancePx, insetAncestor, PHONE_LANDSCAPE, PHONE_PORTRAIT, setInsets } from '@/components/ui/safe-chrome-contract'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { ORDER_RULE, laneOf } from './model'
import { Page } from './Page'

notifyManager.setScheduler(queueMicrotask)
const store = vi.hoisted(() => {
  const m = new Map<string, string>()
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => {
      m.set(k, v)
    },
    removeItem: (k: string) => {
      m.delete(k)
    },
    clear: () => m.clear(),
  })
  return m
})
const mobileMock = vi.hoisted(() => ({ value: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => mobileMock.value }))

const api = vi.hoisted(() => ({
  attention_list: vi.fn(),
  attention_dismiss_many: vi.fn(),
  profile_offers_list: vi.fn(),
  workspaces_list: vi.fn(),
  sandboxes_list: vi.fn(),
  secret_requests_list: vi.fn(),
  load_session: vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
window.HTMLElement.prototype.scrollIntoView = () => {}
window.scrollTo = () => {}

let root: Root | undefined
let host: HTMLElement

beforeEach(() => {
  store.clear()
  mobileMock.value = false
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
  api.profile_offers_list.mockResolvedValue([])
  api.workspaces_list.mockResolvedValue([])
  api.sandboxes_list.mockResolvedValue([])
  api.secret_requests_list.mockResolvedValue([])
  api.attention_dismiss_many.mockImplementation(async (target: { ids: string[] }) =>
    target.ids.map((id) => ({ id, resolution: 'hidden', error: null })),
  )
})

afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  vi.clearAllMocks()
})

async function mount(items: AttentionItem[]) {
  api.attention_list.mockResolvedValue(items)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const top = createRootRoute({
    component: () =>
      h(
        TooltipProvider,
        null,
        h(
          SidebarProvider,
          null,
          h(SidebarInset, { className: `min-h-0 overflow-hidden ${safeChromeClass(['top', 'right', 'left'])}` }, h(Outlet)),
        ),
      ),
  })
  const attention = createRoute({ getParentRoute: () => top, path: '/attention', component: Page })
  const router = createRouter({ routeTree: top.addChildren([attention]), history: createMemoryHistory({ initialEntries: ['/attention'] }) })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(RouterProvider, { router }))))
  await flush()
}

test('desktop Inbox shows three lanes, printed order rule, effort cards, NO GraphRegion, and Mark seen empties the digest', async () => {
  const items = design248Fixture(NOW)
  await mount(items)

  expect(host.querySelector('h1')?.textContent).toBe('Needs you')
  expect(host.querySelector('[data-testid="inbox-summary"]')?.textContent).toContain('4 stopped on you')
  expect(host.querySelector('[data-testid="order-rule"]')?.textContent).toBe(ORDER_RULE.effort)

  // Three lanes present
  const headings = [...host.querySelectorAll('h2')].map((h) => h.textContent)
  expect(headings).toEqual(['Stopped on you', 'When you can', 'Since you looked'])

  // GraphRegion is NOT mounted inside /attention
  expect(host.querySelector('[aria-label="Agent graph"]')).toBeNull()
  expect(host.querySelector('[aria-label="Agent graph, full screen"]')).toBeNull()

  // No per-card load_session call
  expect(api.load_session).not.toHaveBeenCalled()

  // Mark seen on digest dismisses all 12 digest items and removes the digest card
  const digestEl = host.querySelector('[data-testid="inbox-digest"]')!
  expect(digestEl).not.toBeNull()
  const markSeenBtn = [...digestEl.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Mark seen')!
  await act(async () => markSeenBtn.click())
  await flush()

  const digestIds = items.filter((i) => laneOf(i) === 'digest').map((i) => i.id)
  expect(api.attention_dismiss_many).toHaveBeenCalledWith({ ids: digestIds })
  expect(host.querySelector('[data-testid="inbox-digest"]')).toBeNull()
})

test('zero lane-1 items renders "Nothing is stopped on you." while keeping the digest', async () => {
  const items = design248Fixture(NOW).filter((i) => laneOf(i) !== 'stopped')
  await mount(items)
  expect(host.querySelector('[data-testid="lane1-empty"]')?.textContent).toContain('Nothing is stopped on you.')
  expect(host.querySelector('[data-testid="inbox-digest"]')).not.toBeNull()
})

test('same input produces identical lane-1 order on desktop and phone', async () => {
  const items = design248Fixture(NOW)
  await mount(items)
  const desktopKeys = [...host.querySelectorAll('[data-effort-id]')].map((el) => el.getAttribute('data-effort-id'))

  await act(async () => root?.unmount())
  host.remove()

  mobileMock.value = true
  await mount(items)
  const phoneKeys = [...host.querySelectorAll('[data-effort-id]')].map((el) => el.getAttribute('data-effort-id'))
  expect(phoneKeys).toEqual(desktopKeys)
  // Three-segment lane control on phone
  const tabs = [...host.querySelectorAll('[role="tab"]')].map((el) => el.textContent)
  expect(tabs).toEqual(['Stopped · 4', 'When you can · 3', 'Digest · 12'])
})

test.each([
  ['portrait', PHONE_PORTRAIT],
  ['landscape', PHONE_LANDSCAPE],
] as const)('phone Inbox header applies the iOS top/side safe-area inset exactly once (%s)', async (_name, insets) => {
  const prevContainer = document.documentElement.dataset.container
  document.documentElement.dataset.container = 'ios'
  const restore = setInsets(insets)
  try {
    mobileMock.value = true
    await mount(design248Fixture(NOW))
    const header = host.querySelector('header')!
    expect(header).not.toBeNull()
    expect(insetAncestor(header, 'top')?.getAttribute('data-slot')).toBe('sidebar-inset')
    // Header has its own pt-2 (8px), not a second --safe-top; total inset-derived clearance must equal the single shell inset.
    expect(clearancePx(header, 'top')).toBe(insets.top)
    expect(clearancePx(header, 'left')).toBe(insets.left)
    expect(clearancePx(header, 'right')).toBe(insets.right)
    // Bottom inset is owned by PhoneStatusLine in MainShell, never stacked on the page article.
    expect(clearancePx(header, 'bottom')).toBe(0)
  } finally {
    restore()
    if (prevContainer === undefined) delete document.documentElement.dataset.container
    else document.documentElement.dataset.container = prevContainer
  }
})
