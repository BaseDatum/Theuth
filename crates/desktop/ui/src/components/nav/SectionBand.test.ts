import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { Contact, Monitor } from 'lucide-react'
import { expect, test, vi } from 'vitest'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { rememberLibraryReturn, resetLibraryReturn, withLibraryOrigin } from '@/components/library/origin'
import { LibraryOriginBand, SectionBand, TabBand } from './SectionBand'

type State = { location: { pathname: string; search: Record<string, unknown> } }
const env = vi.hoisted(() => ({ pathname: '/agents', popout: null as { kind: string } | null, open: true, isMobile: false, mac: false, rail: false, search: {} as Record<string, unknown> }))
vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, search, children, ...rest }: { to: string; search?: Record<string, string>; children?: React.ReactNode; [k: string]: unknown }) =>
    createElement('a', { href: search && Object.keys(search).length ? `${to}?${new URLSearchParams(search)}` : to, ...rest }, children),
  useNavigate: () => () => Promise.resolve(),
  useRouterState: ({ select }: { select: (s: State) => string }) => select({ location: { pathname: env.pathname, search: env.search } }),
}))
vi.mock('@/components/ui/sidebar', () => ({
  useSidebar: () => ({ open: env.open, isMobile: env.isMobile, rail: env.rail, toggleSidebar: () => {} }),
}))
vi.mock('@/components/sidebar/SearchTrigger', () => ({ SearchTrigger: () => null }))
// 215's Library overview strip under the band has its own data; the band's tests are about the band.
vi.mock('@/components/library/Overview', () => ({ LibraryOverview: () => null }))
vi.mock('@/lib/popout', () => ({ isPopout: () => env.popout !== null, get POPOUT() { return env.popout } }))
vi.mock('@/lib/hotkeys', () => ({ isMacDesktop: () => env.mac }))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})

const render = (group: 'agents' | 'projects' | 'library') => renderToStaticMarkup(createElement(SectionBand, { group }))
const active = (html: string) => [...html.matchAll(/<button[^>]*data-state="active"[^>]*aria-label="([^"]+)"/g)].map((m) => m[1])
const tabs = (html: string) => html.match(/role="tab"/g)?.length ?? 0

test('agents group: six full-width tabs (including Activity and Costs, T-814; Tasks moved to Projects, 223), active tab follows route, labels hidden below md', () => {
  env.pathname = '/routines/x'
  const html = render('agents')
  expect(tabs(html)).toBe(6)
  expect(active(html)).toEqual(['Routines'])
  expect(html).toContain('title="Graphs"')
  expect(html).toContain('title="Autoresearch"')
  expect(html).toContain('title="Activity"')
  expect(html).toContain('title="Costs"')
  expect(html).not.toContain('title="Tasks"')
  expect(html.match(/<span class="hidden md:inline">/g)?.length).toBe(6)
  expect(html).toContain('h-[52px]')
  expect(html).not.toContain('@container')
  expect(html).not.toContain('Show sidebar')

  env.pathname = '/activity'
  expect(active(render('agents'))).toEqual(['Activity'])
  env.pathname = '/costs'
  expect(active(render('agents'))).toEqual(['Costs'])
})

test('223 projects group: Projects then Tasks; Tasks active under /tasks/abc, Projects under a project page', () => {
  env.pathname = '/tasks/abc'
  const html = render('projects')
  expect(tabs(html)).toBe(2)
  expect(active(html)).toEqual(['Tasks'])
  expect(html.indexOf('title="Projects"')).toBeLessThan(html.indexOf('title="Tasks"'))
  expect(html).toContain('lucide-hourglass')
  expect(html).not.toContain('lucide-list-checks')
  env.pathname = '/projects/theuth'
  expect(active(render('projects'))).toEqual(['Projects'])
})

test('library group renders a compact back-to-Library band instead of the retired 10-tab strip', () => {
  env.pathname = '/meetings/briefs'
  const html = render('library')
  expect(tabs(html)).toBe(0)
  expect(html).toContain('data-library-back-band')
  expect(html).toContain('href="/library"')
  expect(html).toContain('Meetings')

  env.pathname = '/whiteboards'
  expect(render('library')).toContain('Boards')
})

test('vault routes (/secrets and /vault) render a top-level Vault header without the Library back-bar', () => {
  for (const path of ['/secrets', '/vault']) {
    env.pathname = path
    const html = render('library')
    expect(tabs(html)).toBe(0)
    expect(html).toContain('data-vault-band')
    expect(html).not.toContain('data-library-back-band')
    expect(html).not.toContain('href="/library"')
    expect(html).toContain('Vault')
    expect(html).toContain('lucide-vault')
    expect(html).not.toContain('lucide-lock')
  }

  env.pathname = '/secrets'
  env.isMobile = true
  expect(render('library')).toContain('aria-label="Show sidebar"')
  env.isMobile = false

  env.popout = { kind: 'note' }
  expect(render('library')).toBe('')
  env.popout = null
})

test('no tab active on a foreign path', () => {
  env.pathname = '/settings/general'
  expect(active(render('agents'))).toEqual([])
})

test('a popped window renders nothing', () => {
  env.popout = { kind: 'note' }
  expect(render('library')).toBe('')
  env.popout = null
})

test('a page window keeps the header without a sidebar toggle even when narrow', () => {
  env.popout = { kind: 'page' }
  env.pathname = '/notes'
  env.isMobile = true
  const html = render('library')
  expect(html).toContain('data-library-back-band')
  expect(html).toContain('Notes')
  expect(html).not.toContain('Show sidebar')
  env.isMobile = false
  env.popout = null
})

test('the sidebar toggle shows on a phone or when the rail is closed', () => {
  env.pathname = '/notes'
  env.isMobile = true
  expect(render('library')).toContain('aria-label="Show sidebar"')
  env.isMobile = false
  env.open = false
  expect(render('library')).toContain('aria-label="Show sidebar"')
  env.open = true
  expect(render('library')).not.toContain('aria-label="Show sidebar"')
})

test('beside the collapsed icon rail: no toggle (the rail has its own), and only the traffic lights\' overhang as inset', () => {
  env.pathname = '/notes'
  env.open = false
  env.rail = true
  env.mac = true
  const html = render('library')
  expect(html).not.toContain('aria-label="Show sidebar"')
  expect(html).toContain('pl-6')
  expect(html).not.toContain('pl-20')
  env.open = true
  env.rail = false
  env.mac = false
})

test('188: a band of any tabs marks its value active; beside a column it leaves the traffic-light inset to the column', () => {
  const band = (inset?: boolean) =>
    renderToStaticMarkup(
      createElement(TabBand, {
        tabs: [
          { id: 'machine', label: 'This machine', icon: Monitor },
          { id: 'contacts', label: 'Contacts', icon: Contact },
        ],
        value: 'contacts',
        onValueChange: () => {},
        inset,
      }),
    )
  env.mac = true
  env.open = false
  expect(tabs(band())).toBe(2)
  expect(active(band())).toEqual(['Contacts'])
  expect(band()).toContain('pl-20')
  expect(band(false)).not.toContain('pl-20')
  // The rail is closed: the toggle still shows, so the sidebar can come back.
  expect(band(false)).toContain('aria-label="Show sidebar"')
  env.mac = false
  env.open = true
})

test('narrow bands wrap every tab with a 40px minimum instead of clipping later tabs', () => {
  const html = renderToStaticMarkup(createElement(TabBand, {
    tabs: Array.from({ length: 6 }, (_, i) => ({ id: String(i), label: `Tab ${i}`, icon: Monitor })),
    value: '5',
    onValueChange: () => {},
  }))
  expect(tabs(html)).toBe(6)
  expect(active(html)).toEqual(['Tab 5'])
  expect(html).toContain('max-lg:flex-wrap')
  expect(html).toContain('max-lg:group-data-[orientation=horizontal]/tabs:h-auto')
  expect(html.match(/max-lg:min-w-10/g)).toHaveLength(6)
  expect(html.match(/max-lg:h-\[52px\]/g)).toHaveLength(6)
})

test('inside a tile, SectionBand suppresses SidebarLead, cornerPad, and data-tauri-drag-region while keeping compact draggable tabs', () => {
  env.pathname = '/tasks'
  env.mac = true
  env.open = false
  env.rail = false
  const html = renderToStaticMarkup(createElement(InsideTileProvider, null, createElement(SectionBand, { group: 'projects' })))
  expect(tabs(html)).toBe(2)
  expect(active(html)).toEqual(['Tasks'])
  expect(html).not.toContain('data-tauri-drag-region')
  expect(html).not.toContain('pl-20')
  expect(html).not.toContain('Show sidebar')
  expect(html).toContain('h-10')
  expect(html).toContain('data-drag-row="true"')
  env.mac = false
  env.open = true
})

test('at a phone width on macOS the band clears the traffic lights even with the desktop sidebar state expanded; wide, in a tile and off macOS it does not', () => {
  const band = (tile = false) => {
    const el = createElement(TabBand, { tabs: [{ id: 'a', label: 'A', icon: Monitor }], value: 'a', onValueChange: () => {} })
    return renderToStaticMarkup(tile ? createElement(InsideTileProvider, null, el) : el)
  }
  env.mac = true
  env.open = true
  env.isMobile = true
  expect(band()).toContain('pl-20')
  expect(band(true)).not.toContain('pl-20')
  env.mac = false
  expect(band()).not.toContain('pl-20')
  env.mac = true
  env.isMobile = false
  expect(band()).not.toContain('pl-20')
  env.mac = false
})

// 695f: a page opened from the full Library (`?from=library`) shows the Library band once, whatever the page.
const ORIGIN_PAGES = [
  '/decks/d1',
  '/whiteboards/w1',
  '/artifacts/call-1',
  '/skills/my-skill',
  '/meetings/m1',
  '/ask/s1',
  '/knowledge/a/b',
  '/notes/n1',
  '/notebooks/nb1',
  '/meetings/briefs',
  '/terminals/h1',
  '/terminal/self/term-1',
]
const renderOrigin = (pathname: string, search: Record<string, unknown>) => {
  env.pathname = pathname
  env.search = search
  return renderToStaticMarkup(createElement(LibraryOriginBand))
}

test.each(ORIGIN_PAGES)('695f %s: Library band when opened from the Library, none otherwise', (path) => {
  resetLibraryReturn()
  const withOrigin = renderOrigin(path, { from: 'library' })
  expect(withOrigin).toContain('data-library-back-band')
  expect(withOrigin).toContain('href="/library"')
  expect(renderOrigin(path, {})).toBe('')
  expect(renderOrigin(path, { from: 'search' })).toBe('')
  env.search = {}
})

test('695f Back keeps the Library chips and search (the remembered filter rides on the link)', () => {
  rememberLibraryReturn({ q: 'type:artifact sub:pdf budget', sort: 'name' })
  const html = renderOrigin('/terminal/self/term-1', { from: 'library' })
  const href = /href="([^"]+)"/.exec(html)![1]!.replaceAll('&amp;', '&')
  const url = new URL(href, 'http://x')
  expect(url.pathname).toBe('/library')
  expect(url.searchParams.get('q')).toBe('type:artifact sub:pdf budget')
  expect(url.searchParams.get('sort')).toBe('name')
  resetLibraryReturn()
  env.search = {}
})

test('695f a page that draws its own Library SectionBand defers to the shell band when opened from the Library', () => {
  env.pathname = '/notes/n1'
  env.search = { from: 'library' }
  expect(render('library')).toBe('')
  env.search = {}
  expect(render('library')).toContain('data-library-back-band')
})

test('695f the origin band stays out of every pop-out; LibraryBackBand itself stays null in non-page pop-outs', () => {
  env.popout = { kind: 'artifact' }
  expect(renderOrigin('/artifacts/call-1', { from: 'library' })).toBe('')
  expect(render('library')).toBe('')
  env.popout = { kind: 'page' }
  expect(renderOrigin('/artifacts/call-1', { from: 'library' })).toBe('')
  expect(render('library')).toContain('data-library-back-band')
  env.popout = null
  env.search = {}
})

test('695f inside a view tile there is no origin band, and a page SectionBand keeps its own', () => {
  env.pathname = '/decks/d1'
  env.search = { from: 'library' }
  expect(renderToStaticMarkup(createElement(InsideTileProvider, null, createElement(LibraryOriginBand)))).toBe('')
  expect(renderToStaticMarkup(createElement(InsideTileProvider, null, createElement(SectionBand, { group: 'library' })))).toContain('data-library-back-band')
  env.search = {}
})

// A plain "← Library" (the page's own band, `from` lost) falls back to the saved filter only when the user opened an item
// from the Library recently; `from=library` itself (a tile or pop-out page, where the shell band is absent) always restores.
const plainHref = () => {
  env.pathname = '/notes/n1'
  const html = render('library')
  return /data-library-back-band[\s\S]*?href="([^"]+)"/.exec(html)![1]!.replaceAll('&amp;', '&')
}

test('plain Library band: bare /library when nothing was opened from the Library', () => {
  resetLibraryReturn()
  rememberLibraryReturn({ q: 'budget', sort: 'name' })
  env.search = {}
  expect(plainHref()).toBe('/library')
  resetLibraryReturn()
})

test('plain Library band: restores the saved filter after an item was opened from the Library, until that goes stale', () => {
  resetLibraryReturn()
  rememberLibraryReturn({ q: 'budget', sort: 'name' })
  const now = vi.spyOn(Date, 'now')
  const t0 = 1_800_000_000_000
  now.mockReturnValue(t0)
  void withLibraryOrigin((() => Promise.resolve()) as never)({ to: '/notes/$id', params: { id: 'n1' } } as never)
  env.search = {}
  now.mockReturnValue(t0 + 5 * 60_000)
  const fresh = new URL(plainHref(), 'http://x')
  expect(fresh.pathname).toBe('/library')
  expect(fresh.searchParams.get('q')).toBe('budget')
  expect(fresh.searchParams.get('sort')).toBe('name')
  now.mockReturnValue(t0 + 31 * 60_000)
  expect(plainHref()).toBe('/library')
  now.mockRestore()
  resetLibraryReturn()
})

test('plain Library band: with ?from=library present (no shell band: a tile) the saved filter is restored regardless of age', () => {
  resetLibraryReturn()
  rememberLibraryReturn({ q: 'budget' })
  env.search = { from: 'library' }
  env.popout = { kind: 'page' }
  expect(new URL(plainHref(), 'http://x').searchParams.get('q')).toBe('budget')
  env.popout = null
  env.search = {}
  resetLibraryReturn()
})
