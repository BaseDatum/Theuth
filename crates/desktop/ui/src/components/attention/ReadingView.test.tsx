// T-815 Variant B acceptance tests:
// - Unified full-width reading view opening across desktop (1280/1600), iPad (1024/820 — no 768–1023 px dead zone), and phone (390)
// - Phone body never collapses to 0 px (inline-size container query, full-page SafeChrome layout, no auto-height bottom sheet)
// - Sticky single-row ActionDock outside scrollable Body for Review, Decision (single + bundle), Approval, and Ask
// - Stepper navigation (↑/↓ buttons, J/K & Arrow keys, Escape & Inbox breadcrumb back)
// - Bundle collapses all "Type your own…" inputs until "+ Custom…" is chosen
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE_NOW as NOW, design248Fixture } from '@/components/settings/attention-fixtures'
import { flush } from '@/components/settings/link-test-kit'
import { ATTENTION_SIM, PACKET_SIM } from '@/components/settings/sandbox-queries'
import { SidebarInset, SidebarProvider } from '@/components/ui/sidebar'
import { safeChromeClass } from '@/components/ui/safe-chrome'
import { clearancePx, PHONE_PORTRAIT, setInsets } from '@/components/ui/safe-chrome-contract'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { Page, useAttentionView } from './Page'
import { PeekPane } from './PeekPane'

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
vi.mock('@/components/attention/PacketBoard', () => ({
  PacketBoard: ({ summary }: { summary: string }) => h('div', { 'data-testid': 'packet-board-stub' }, summary),
}))

const api = vi.hoisted(() => ({
  attention_list: vi.fn(),
  attention_dismiss_many: vi.fn(),
  attention_snooze_many: vi.fn(),
  profile_offers_list: vi.fn(),
  workspaces_list: vi.fn(),
  sandboxes_list: vi.fn(),
  secret_requests_list: vi.fn(),
  tasks_list: vi.fn(),
  task_get: vi.fn(),
  mesh_status: vi.fn(),
  packet_get: vi.fn(),
  resolve_approval: vi.fn(),
  task_decide: vi.fn(),
  task_move: vi.fn(),
  answer_ask: vi.fn(),
}))

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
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
  api.tasks_list.mockResolvedValue([])
  api.task_get.mockResolvedValue(null)
  api.mesh_status.mockResolvedValue(null)
  api.packet_get.mockImplementation(async (key: string) => PACKET_SIM[key] ?? null)
  api.attention_dismiss_many.mockImplementation(async (target: { ids: string[] }) =>
    target.ids.map((id) => ({ id, resolution: 'hidden', error: null })),
  )
  api.attention_snooze_many.mockImplementation(async (target: { ids: string[] }) =>
    target.ids.map((id) => ({ id, resolution: 'snoozed', error: null })),
  )
  api.resolve_approval.mockResolvedValue(true)
  api.task_decide.mockResolvedValue(null)
  api.task_move.mockResolvedValue(null)
  api.answer_ask.mockResolvedValue(true)
})

afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  vi.clearAllMocks()
})

async function mountApp(items: AttentionItem[], initialPath = '/attention') {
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
  const index = createRoute({ getParentRoute: () => attention, path: '/', component: () => null })
  const detail = createRoute({
    getParentRoute: () => attention,
    path: '$id',
    component: function Selected() {
      const { id } = detail.useParams()
      const view = useAttentionView()
      const item = items.find((i) => i.id === id)
      return item ? h(PeekPane, { key: item.id, item, now: view?.now ?? NOW }) : null
    },
  })
  const router = createRouter({
    routeTree: top.addChildren([attention.addChildren([index, detail])]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
  })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(RouterProvider, { router }))))
  await flush()
  await flush()
  return router
}

test('opening an item works identically across desktop/iPad (no 768–1023px dead zone) and phone (full-page, no sheet)', async () => {
  const items = design248Fixture(NOW)

  // Desktop / iPad (mobile = false): no fixed 372px aside on queue; clicking opens full-width reading view
  mobileMock.value = false
  let router = await mountApp(items, '/attention')
  expect(host.querySelector('aside.w-\\[372px\\]')).toBeNull()
  expect(host.querySelector('[data-testid="attention-reading-view"]')).toBeNull()

  const firstRow = host.querySelector<HTMLElement>('[data-entry-key="approval:248-build-fixer"] > div')!
  expect(firstRow).not.toBeNull()
  await act(async () => firstRow.click())
  await flush()

  expect(router.state.location.pathname).toBe('/attention/approval%3A248-build-fixer')
  // Full-width reading view renders directly without any `hidden ... lg:flex` gate that caused the 768–1023px dead zone
  const reading = host.querySelector<HTMLElement>('[data-testid="attention-reading-view"]')!
  expect(reading).not.toBeNull()
  expect(reading.closest('.hidden')).toBeNull()
  // Unified approval screen shows command, outcomes, AND Allow/Deny together (no Overview/Full-details split)
  expect(reading.textContent).toContain('rm -rf target/')
  expect(reading.textContent).toContain('What happens when you answer')
  expect(reading.textContent).toContain('Allow')
  expect(reading.textContent).toContain('Deny')
  expect(reading.textContent).not.toContain('Full details')

  // Unmount and test phone (mobile = true): same full-page route, NO auto-height bottom sheet
  await act(async () => root?.unmount())
  host.remove()

  const prevContainer = document.documentElement.dataset.container
  document.documentElement.dataset.container = 'ios'
  const restore = setInsets(PHONE_PORTRAIT)
  try {
    mobileMock.value = true
    router = await mountApp(items, '/attention')
    const phoneRow = host.querySelector<HTMLElement>('[data-entry-key="approval:248-build-fixer"] > div')!
    await act(async () => phoneRow.click())
    await flush()

    expect(router.state.location.pathname).toBe('/attention/approval%3A248-build-fixer')
    expect(host.querySelector('[role="dialog"]')).toBeNull()
    const phoneReading = host.querySelector('[data-testid="attention-reading-view"]')!
    expect(phoneReading).not.toBeNull()
    // Reading view sits inside MainShell's SidebarInset, so top inset is applied once, never doubled.
    expect(clearancePx(phoneReading.querySelector('header')!, 'top')).toBe(PHONE_PORTRAIT.top)
    expect(clearancePx(phoneReading.querySelector('header')!, 'bottom')).toBe(0)
  } finally {
    restore()
    if (prevContainer === undefined) delete document.documentElement.dataset.container
    else document.documentElement.dataset.container = prevContainer
  }
})

test('phone body never collapses: uses container-type inline-size (not size) and renders full screen content', async () => {
  mobileMock.value = true
  const reviewItem = ATTENTION_SIM.find((i) => i.kind === 'review')!
  await mountApp(ATTENTION_SIM, `/attention/${encodeURIComponent(reviewItem.id)}`)

  const body = host.querySelector<HTMLElement>('[data-testid="attention-body"]')!
  expect(body).not.toBeNull()
  expect(body.className).toContain('[container-type:inline-size]')
  expect(body.className).not.toContain('[container-type:size]')

  // Review content, acceptance checks, single-gutter diff, and inline context disclosure are all rendered
  expect(body.textContent).toContain('Write the Q4 release notes')
  expect(body.textContent).toContain('CHANGELOG.md')
  expect(host.querySelector('[data-testid="inline-context"]')).not.toBeNull()
  // Only ONE header bar (the queue bar), never triple-stacked headers
  expect(host.querySelectorAll('header')).toHaveLength(1)
})

test('sticky single-row action bar sits outside scrollable Body on Decision (single & bundle), Review, Approval, and Ask', async () => {
  const decisionSingle = ATTENTION_SIM.find((i) => i.id.includes('apr-7f3a'))!
  const decisionBundle = ATTENTION_SIM.find((i) => i.id.includes('dns-9c21'))!
  const review = ATTENTION_SIM.find((i) => i.kind === 'review')!
  const ask = ATTENTION_SIM.find((i) => i.kind === 'ask')!

  // Decision single: ActionDock is a sibling outside Body, with slim IfWrong ribbon and Answer button
  await mountApp(ATTENTION_SIM, `/attention/${encodeURIComponent(decisionSingle.id)}`)
  let body = host.querySelector('[data-testid="attention-body"]')!
  let dock = host.querySelector('[data-testid="attention-action-dock"]')!
  expect(dock).not.toBeNull()
  expect(body.contains(dock)).toBe(false)
  expect(dock.querySelector('[data-testid="if-wrong-ribbon"]')?.textContent).toContain('If wrong:')
  expect(dock.textContent).toContain('Answer · Side by side for a day')

  // Decision bundle (10 items): sticky dock outside Body + all 10 "Type your own…" inputs collapsed until chosen
  await act(async () => root?.unmount())
  host.remove()
  await mountApp(ATTENTION_SIM, `/attention/${encodeURIComponent(decisionBundle.id)}`)
  body = host.querySelector('[data-testid="attention-body"]')!
  dock = host.querySelector('[data-testid="attention-action-dock"]')!
  expect(body.contains(dock)).toBe(false)
  expect(dock.textContent).toContain('Approve all as recommended')
  // Zero always-open "Type your own…" inputs at rest!
  expect(body.querySelectorAll('input[placeholder="Type your own…"]')).toHaveLength(0)
  const customButtons = [...body.querySelectorAll('button')].filter((b) => b.textContent?.includes('+ Custom…'))
  expect(customButtons.length).toBe(10)
  // Clicking one "+ Custom…" reveals only that item's input
  await act(async () => customButtons[0]!.click())
  expect(body.querySelectorAll('input[placeholder="Type your own…"]')).toHaveLength(1)

  // Review: sticky dock outside Body with slim IfWrong ribbon
  await act(async () => root?.unmount())
  host.remove()
  await mountApp(ATTENTION_SIM, `/attention/${encodeURIComponent(review.id)}`)
  body = host.querySelector('[data-testid="attention-body"]')!
  dock = host.querySelector('[data-testid="attention-action-dock"]')!
  expect(body.contains(dock)).toBe(false)
  expect(dock.querySelector('[data-testid="if-wrong-ribbon"]')?.textContent).toContain('If wrong:')
  expect(dock.textContent).toContain('Approve →')

  // Ask: sticky dock outside Body with Send button
  await act(async () => root?.unmount())
  host.remove()
  await mountApp(ATTENTION_SIM, `/attention/${encodeURIComponent(ask.id)}`)
  body = host.querySelector('[data-testid="attention-body"]')!
  dock = host.querySelector('[data-testid="attention-action-dock"]')!
  expect(body.contains(dock)).toBe(false)
  expect(dock.textContent).toContain('Send')
})

test('stepper navigation: ↑/↓ buttons, J/K & Arrow keys step through items, and Esc / Inbox breadcrumb returns to queue', async () => {
  const items = design248Fixture(NOW)
  const first = items[0]!
  const second = items[1]!
  const router = await mountApp(items, `/attention/${encodeURIComponent(first.id)}`)

  const pos = () => host.querySelector('[data-testid="queue-position"]')?.textContent?.trim()
  expect(pos()).toContain('1 of 4')
  expect(pos()).toContain('Stopped on you')

  // Previous button disabled on first item; Next button advances to item 2
  const prevBtn = () => host.querySelector<HTMLButtonElement>('button[aria-label="Previous item"]')!
  const nextBtn = () => host.querySelector<HTMLButtonElement>('button[aria-label="Next item"]')!
  expect(prevBtn().disabled).toBe(true)
  expect(nextBtn().disabled).toBe(false)

  await act(async () => nextBtn().click())
  await flush()
  expect(router.state.location.pathname).toBe(`/attention/${encodeURIComponent(second.id)}`)
  expect(pos()).toContain('2 of 4')

  // K key steps back to item 1
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true }))
  })
  await flush()
  expect(router.state.location.pathname).toBe(`/attention/${encodeURIComponent(first.id)}`)
  expect(pos()).toContain('1 of 4')

  // ArrowDown steps forward to item 2
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
  })
  await flush()
  expect(router.state.location.pathname).toBe(`/attention/${encodeURIComponent(second.id)}`)

  // ArrowUp steps back to item 1
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }))
  })
  await flush()
  expect(router.state.location.pathname).toBe(`/attention/${encodeURIComponent(first.id)}`)

  // J steps forward to item 2, then Escape returns to /attention
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }))
  })
  await flush()
  expect(router.state.location.pathname).toBe(`/attention/${encodeURIComponent(second.id)}`)

  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
  })
  await flush()
  expect(router.state.location.pathname).toBe('/attention')
  expect(host.querySelector('[data-testid="attention-reading-view"]')).toBeNull()

  // Re-open and verify "< Inbox" breadcrumb also returns to queue
  const row = host.querySelector<HTMLElement>(`[data-entry-key="${first.id}"] > div`)!
  await act(async () => row.click())
  await flush()
  expect(host.querySelector('[data-testid="attention-reading-view"]')).not.toBeNull()

  const backBtn = host.querySelector<HTMLButtonElement>('[data-testid="reading-back"]')!
  await act(async () => backBtn.click())
  await flush()
  expect(router.state.location.pathname).toBe('/attention')
})
