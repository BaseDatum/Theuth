// The Environments panel on a long mesh (the owner's 45-environment report: only the top three rows reachable, no way
// to scroll or search). A 50-environment fixture: 2 active, 2 drafts, 1 archived, one very long name, one login-expired.
// jsdom has no layout, so the structure that caused the bug is asserted on the class chain: the scroll body must be the
// one `overflow-y-auto` element, a plain block (a flex column shrank its `overflow-hidden` list to the cap, so nothing
// ever overflowed), with header, search, chips and footer outside it.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import { Composer } from '@/components/chat/Composer'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import type { ActiveEnvSummary, EnvironmentSummary, SessionEnvironmentsState } from './types'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => new Proxy({}, { get: (_t, k: string) => vi.fn(async () => (k.startsWith('list_') ? [] : null)) }),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to, className, tabIndex }: { children: ReactNode; to?: string; className?: string; tabIndex?: number }) =>
    h('a', { href: to ?? '#', className, tabIndex, onClick: (e: Event) => e.preventDefault() }, children),
  useNavigate: () => vi.fn(),
  useRouterState: () => '/c/sess-1',
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn(), info: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }),
}))

vi.mock('@/lib/speech', async (original) => ({
  ...(await original<object>()),
  useVoice: () => false,
  release: async () => undefined,
}))

window.HTMLElement.prototype.scrollIntoView = () => {}

const LONG_TITLE = 'account-prod-eu-west-1-a-very-long-environment-name-that-truncates-in-the-row'

const env = (name: string, extra: Partial<EnvironmentSummary> = {}): EnvironmentSummary => ({
  name,
  title: name,
  parent: 'machine',
  color: 'blue',
  status: 'approved',
  rules: 'normal',
  fence: 'open',
  guard: 'off',
  auto_off: null,
  primitive_counts: { var: 1, secret: 1, file: 0, path: 0, host: 0, mcp: 0 },
  checks_passed: true,
  active_sessions: [],
  ...extra,
})

const FILLER = Array.from({ length: 42 }, (_, i) => `env-${String(i).padStart(2, '0')}`)
const APPROVED: EnvironmentSummary[] = [
  env('zeta-prod', { guard: 'sandboxed', rules: 'ask_all' }),
  env('beta-dev'),
  env('aml-euc-prod1', { title: 'AML EUC Prod (acct 123456789012)', needs_login: true }),
  env('account-prod-eu-west-1-long', { title: LONG_TITLE }),
  env('cust-4471-dev', { title: 'Customer Foxtrot Dev' }),
  ...FILLER.map((n) => env(n)),
]
const ALL: EnvironmentSummary[] = [
  ...APPROVED,
  env('wip-a', { status: 'draft' }),
  env('wip-b', { status: 'draft' }),
  env('old-one', { status: 'archived', archived: true }),
]
const ACTIVE_NAMES = ['zeta-prod', 'beta-dev']
const activeSummary = (e: EnvironmentSummary): ActiveEnvSummary => ({
  name: e.name,
  title: e.title,
  parent: 'machine',
  color: e.color,
  rules: e.rules,
  fence: e.fence,
  guard: e.guard,
  expires_at_ms: e.name === 'beta-dev' ? Date.now() + 25 * 60_000 : null,
  paused: false,
})
const SESSION_STATE: SessionEnvironmentsState = {
  active: ACTIVE_NAMES.map((n) => activeSummary(ALL.find((e) => e.name === n)!)),
  inherited: [],
  pending_off: [],
  running_jobs: {},
  available: [],
}

let root: Root | null = null
let host: HTMLDivElement | null = null
const toggleCalls: unknown[][] = []
const onOpenChange = vi.fn()
let available: string[] = []

function connect() {
  toggleCalls.length = 0
  available = []
  useConnection.setState({
    client: {
      call: async (method: string, params: unknown[] = []) => {
        if (method === 'list_environments') return ALL
        if (method === 'get_session_environments') return { ...SESSION_STATE, available }
        if (method === 'set_session_environments') {
          toggleCalls.push(params)
          return SESSION_STATE
        }
        if (method === 'list_sessions') return [{ id: 'sess-1', here: true, owner: 'mac-1' }]
        return null
      },
    } as never,
    api: null,
    discovery: { phase: 'legacy' } as never,
  })
}

const settle = async (ms = 20) => {
  for (let i = 0; i < 3; i++)
    await act(async () => {
      await new Promise((r) => setTimeout(r, ms))
    })
}

async function mount(node: ReactNode) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, node)))
  })
  await settle()
}

const openPopover = () => mount(h(EnvironmentsPopover, { session: 'sess-1', open: true, onOpenChange }))

const panel = () => document.querySelector<HTMLElement>('[data-environments-popover]')!
const scrollBody = () => document.querySelector<HTMLElement>('[data-environments-scroll]')!
const searchInput = () => document.querySelector<HTMLInputElement>('input[aria-label="Search environments"]')!
const rows = () => [...document.querySelectorAll<HTMLElement>('[data-env-row]')]
const rowNames = () => rows().map((r) => r.dataset.envRow!)
const row = (name: string) => document.querySelector<HTMLElement>(`[data-env-row="${name}"]`)!
const chip = (id: string) => document.querySelector<HTMLButtonElement>(`[data-env-filter="${id}"]`)!
const tokens = (el: Element) => el.className.split(/\s+/)

async function type(input: HTMLInputElement, text: string) {
  await act(async () => {
    const set = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
    set.call(input, text)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
}
async function key(el: Element, k: string) {
  await act(async () => {
    el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }))
  })
}
async function click(el: Element) {
  await act(async () => {
    ;(el as HTMLElement).click()
    await new Promise((r) => setTimeout(r, 20))
  })
}

beforeEach(() => {
  localStorage.clear()
  onOpenChange.mockReset()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  connect()
})

afterEach(async () => {
  if (root) await act(async () => root!.unmount())
  root = null
  host?.remove()
  host = null
  useConnection.setState({ client: null, api: null })
  document.body.innerHTML = ''
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }) as never
})

describe('Environments panel with 50 environments', () => {
  test('lists every non-draft, non-archived environment (47 rows) and never a draft or archived one', async () => {
    await openPopover()
    expect(rows()).toHaveLength(47)
    expect(rowNames()).not.toContain('wip-a')
    expect(rowNames()).not.toContain('wip-b')
    expect(rowNames()).not.toContain('old-one')
    // Drafts keep their own collapsed section.
    expect(panel().textContent).toContain('Drafts (2)')
  })

  test('the list scrolls in one overflow-y-auto block with no overflow-hidden or flex-shrink chain around it, and header, search, chips and footer sit outside it', async () => {
    await openPopover()
    const scroll = scrollBody()
    // Exactly one scroller in the panel.
    expect(panel().querySelectorAll('[class*="overflow-y-auto"], [class*="overflow-auto"], [class*="overflow-y-scroll"]')).toHaveLength(1)
    expect(tokens(scroll)).toContain('overflow-y-auto')
    expect(tokens(scroll)).toContain('overscroll-contain')
    expect(tokens(scroll)).toContain('[-webkit-overflow-scrolling:touch]')
    // The cause: a flex column shrank an `overflow-hidden` list to the cap. The body is a plain block now.
    expect(tokens(scroll)).not.toContain('flex')
    expect(tokens(scroll)).not.toContain('flex-col')
    // Nothing between the scroller and a row clips or shrinks.
    for (let el: Element | null = row('env-05'); el && el !== scroll; el = el.parentElement) {
      expect(tokens(el)).not.toContain('overflow-hidden')
      expect(tokens(el)).not.toContain('overflow-y-auto')
    }
    // Nothing from the scroller up to the popover (Liquid Glass: the popover itself never overflows) clips it.
    const popover = document.querySelector<HTMLElement>('[data-slot="popover-content"]')!
    for (let el: Element | null = scroll.parentElement; el && el !== popover.parentElement; el = el.parentElement) {
      expect(tokens(el)).not.toContain('overflow-hidden')
      expect(tokens(el)).not.toContain('overflow-y-auto')
    }
    // The cap that bounds it is on the scroller itself.
    expect(tokens(scroll).some((t) => t.startsWith('max-h-'))).toBe(true)
    // Pinned: header (title), search, chips and the New / Manage / Done footer are not inside the scroller.
    const footer = document.querySelector<HTMLElement>('[data-environments-footer]')!
    for (const pinned of [searchInput(), chip('all'), footer, document.querySelector('[data-environments-popover-new]')!]) {
      expect(scroll.contains(pinned)).toBe(false)
    }
    expect(scroll.contains(panel().querySelector('span'))).toBe(false)
    expect(footer.textContent).toContain('New')
    expect(footer.textContent).toContain('Manage')
    expect(footer.textContent).toContain('Done')
    expect(scroll.contains(row('env-41'))).toBe(true)
  })

  test('orders active environments first, then the rest alphabetically by name', async () => {
    await openPopover()
    const rest = APPROVED.map((e) => e.name).filter((n) => !ACTIVE_NAMES.includes(n)).sort()
    expect(rowNames()).toEqual(['beta-dev', 'zeta-prod', ...rest])
    expect(rowNames().slice(0, 6)).toEqual(['beta-dev', 'zeta-prod', 'account-prod-eu-west-1-long', 'aml-euc-prod1', 'cust-4471-dev', 'env-00'])
  })

  test('search filters as you type by name, by title and by account id, case-insensitively, and clearing restores the list', async () => {
    await openPopover()
    const input = searchInput()
    await type(input, 'CUST-44')
    expect(rowNames()).toEqual(['cust-4471-dev'])
    await type(input, 'foxtrot') // title only
    expect(rowNames()).toEqual(['cust-4471-dev'])
    await type(input, '123456789012') // account id carried in the title
    expect(rowNames()).toEqual(['aml-euc-prod1'])
    await type(input, '4471') // account id carried in the slug
    expect(rowNames()).toEqual(['cust-4471-dev'])
    await type(input, 'env-0')
    expect(rows().length).toBe(10)
    await type(input, '')
    expect(rows()).toHaveLength(47)
  })

  test('shows "No environments match" for a search with no hits and for an empty chip, and drafts stay out of search results', async () => {
    await openPopover()
    await type(searchInput(), 'wip-')
    expect(rows()).toHaveLength(0)
    expect(panel().textContent).toContain('No environments match')
    await type(searchInput(), 'zzz-nothing')
    expect(panel().textContent).toContain('No environments match')
    await type(searchInput(), '')
    expect(panel().textContent).not.toContain('No environments match')
  })

  test('All / Active / Approved chips filter with correct counts (Approved = approved and not active) and report aria-pressed', async () => {
    await openPopover()
    expect(chip('all').textContent).toContain('47')
    expect(chip('active').textContent).toContain('2')
    expect(chip('approved').textContent).toContain('45')
    expect(chip('all').getAttribute('aria-pressed')).toBe('true')
    expect(document.querySelector('[role="group"][aria-label="Filter environments"]')).not.toBeNull()

    await click(chip('active'))
    expect(rowNames()).toEqual(['beta-dev', 'zeta-prod'])
    expect(chip('active').getAttribute('aria-pressed')).toBe('true')
    expect(chip('all').getAttribute('aria-pressed')).toBe('false')

    await click(chip('approved'))
    expect(rows()).toHaveLength(45)
    expect(rowNames()).not.toContain('beta-dev')
    expect(rowNames()).not.toContain('zeta-prod')

    // Counts follow the search.
    await click(chip('all'))
    await type(searchInput(), 'prod')
    expect(chip('all').textContent).toContain('3') // zeta-prod, aml-euc-prod1, account-prod-eu-west-1-long
    expect(chip('active').textContent).toContain('1')
    expect(chip('approved').textContent).toContain('2')
  })

  test('toggling a row calls set_session_environments exactly once', async () => {
    await openPopover()
    await click(row('env-05').querySelector('button[role="switch"]')!)
    expect(toggleCalls).toEqual([['sess-1', 'env-05', true]])
  })

  test('Space on a focused row toggles it once, and Enter does not toggle', async () => {
    await openPopover()
    const r = row('env-07')
    await act(async () => r.focus())
    await key(r, 'Enter')
    expect(toggleCalls).toEqual([])
    await key(r, ' ')
    await settle()
    expect(toggleCalls).toEqual([['sess-1', 'env-07', true]])
  })

  test('ArrowDown from the search moves focus to the first row, arrows move between rows, ArrowUp from the first row returns to the search', async () => {
    await openPopover()
    const input = searchInput()
    await act(async () => input.focus())
    await key(input, 'ArrowDown')
    expect(document.activeElement).toBe(row('beta-dev'))
    await key(document.activeElement!, 'ArrowDown')
    expect(document.activeElement).toBe(row('zeta-prod'))
    await key(document.activeElement!, 'ArrowDown')
    expect(document.activeElement).toBe(row('account-prod-eu-west-1-long'))
    await key(document.activeElement!, 'ArrowUp')
    expect(document.activeElement).toBe(row('zeta-prod'))
    await key(row('beta-dev'), 'ArrowUp')
    expect(document.activeElement).toBe(input)
    // Roving tabindex: one row is a tab stop, the rest are not.
    expect(rows().filter((r) => r.tabIndex === 0)).toHaveLength(1)
  })

  test('Enter or a tap on the row body expands the details and collapses them again; the toggle and the name link do not expand, and the toggle still works expanded', async () => {
    await openPopover()
    const r = row('zeta-prod')
    const details = () => r.querySelector<HTMLElement>('[data-env-details]')!
    expect(details().hidden).toBe(true)

    await click(r.firstElementChild!) // the row body
    expect(details().hidden).toBe(false)
    expect(details().textContent).toContain('network: normal')
    expect(r.querySelector('button[aria-expanded]')!.getAttribute('aria-expanded')).toBe('true')

    await act(async () => r.focus())
    await key(r, 'Enter')
    expect(details().hidden).toBe(true)
    await key(r, 'Enter')
    expect(details().hidden).toBe(false)

    await click(r.querySelector('a')!)
    expect(details().hidden).toBe(false) // the link did not collapse it
    await click(r.querySelector('button[role="switch"]')!)
    expect(details().hidden).toBe(false) // the toggle did not collapse it, and it toggled
    expect(toggleCalls).toEqual([['sess-1', 'zeta-prod', false]])
  })

  test('a very long name truncates in its own min-w-0 column and never pushes the toggle off (shrink-0)', async () => {
    await openPopover()
    const r = row('account-prod-eu-west-1-long')
    const link = r.querySelector('a')!
    expect(link.textContent).toBe(LONG_TITLE)
    expect(tokens(link)).toContain('truncate')
    expect(tokens(link.parentElement!)).toContain('min-w-0')
    const sw = r.querySelector<HTMLElement>('button[role="switch"]')!
    expect(tokens(sw)).toContain('shrink-0')
    expect(tokens(sw.parentElement!)).toContain('shrink-0')
  })

  test('a login-expired row keeps its Sign in button in the collapsed row, and an active row keeps its auto-off countdown with Extend', async () => {
    await openPopover()
    const login = row('aml-euc-prod1')
    expect(login.querySelector('[data-env-sign-in="aml-euc-prod1"]')).not.toBeNull()
    expect(login.textContent).toContain('sign-in required')
    expect(login.querySelector<HTMLElement>('[data-env-details]')!.hidden).toBe(true)
    const timed = row('beta-dev')
    expect(timed.querySelector('[data-env-auto-off-row]')!.textContent).toContain('auto-off in')
    expect(timed.querySelector('[data-env-extend="beta-dev"]')).not.toBeNull()
    expect(timed.querySelector<HTMLElement>('[data-env-details]')!.hidden).toBe(true)
  })

  test('many pinned one-tap defaults fold behind a single header so they do not eat the viewport, and a few stay open', async () => {
    available = FILLER.slice(0, 8)
    await openPopover()
    const block = document.querySelector<HTMLElement>('[data-available-envs]')!
    const header = block.querySelector<HTMLButtonElement>('button[aria-expanded]')!
    expect(header.getAttribute('aria-expanded')).toBe('false')
    expect(block.querySelectorAll('button')).toHaveLength(1)
    expect(block.textContent).toContain('8')
    await click(header)
    expect(block.querySelectorAll('button')).toHaveLength(9)
    expect(scrollBody().contains(block)).toBe(true)

    await act(async () => root!.unmount())
    root = null
    host?.remove()
    document.body.innerHTML = ''
    available = FILLER.slice(0, 3)
    await openPopover()
    expect(document.querySelector('[data-available-envs]')!.querySelectorAll('button')).toHaveLength(3)
  })

  test('Escape in a non-empty search clears it and keeps the popover open; a second Escape closes it', async () => {
    await openPopover()
    const input = searchInput()
    await type(input, 'cust')
    expect(rows()).toHaveLength(1)
    await act(async () => input.focus())
    await key(input, 'Escape')
    expect(searchInput().value).toBe('')
    expect(rows()).toHaveLength(47)
    expect(onOpenChange).not.toHaveBeenCalledWith(false)
    await key(searchInput(), 'Escape')
    await settle()
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  test('the search is focused on open on a desktop pointer but not on a coarse pointer (no iOS keyboard)', async () => {
    await openPopover()
    expect(document.activeElement).toBe(searchInput())
    await act(async () => root!.unmount())
    root = null
    host?.remove()
    document.body.innerHTML = ''
    window.matchMedia = ((q: string) => ({ matches: q.includes('pointer: coarse'), addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as never
    await openPopover()
    expect(searchInput()).not.toBeNull()
    expect(document.activeElement).not.toBe(searchInput())
  })

  test('the Composer + menu Environments step hosts the same pinned search / footer and the scrolling list (47 rows) with no clipping ancestor up to the popover', async () => {
    await mount(h(Composer, { session: 'sess-1', pane: null }))
    await act(async () => {
      host!.querySelector<HTMLButtonElement>('button[aria-label="Add"]')!.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-environments-menu-entry]')!.click()
      await new Promise((r) => setTimeout(r, 40))
    })
    await settle()
    const scroll = scrollBody()
    expect(rows()).toHaveLength(47)
    expect(scroll.contains(searchInput())).toBe(false)
    expect(tokens(scroll)).toContain('overflow-y-auto')
    const popover = document.querySelector<HTMLElement>('[data-slot="popover-content"]')!
    expect(tokens(popover)).not.toContain('overflow-hidden')
    for (let el: Element | null = scroll.parentElement; el && el !== popover.parentElement; el = el.parentElement) {
      expect(tokens(el)).not.toContain('overflow-hidden')
    }
  })
})
