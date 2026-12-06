import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { applyLibraryFilter, defaultLibraryRegistry, INITIAL_FILTER_STATE, libraryTypes } from './libraryFilter'
import type { LibraryRow } from './librarySources'
import type { UseLibraryItemsResult } from './useLibraryItems'

const NOW = new Date(2026, 11, 3, 15, 0, 0).getTime()
const PROJECTS = ['theuth', 'infra', 'q4-launch', 'design', 'mobile', 'analytics']
const WORDS = ['Latency', 'Architecture', 'Quarterly', 'Pipeline', 'Release', 'Benchmark', 'Roadmap', 'Retrospective', 'Migration', 'Dashboard']

function makeSyntheticRows(count: number): LibraryRow[] {
  const rows: LibraryRow[] = new Array(count)
  const noop = () => {}
  for (let i = 0; i < count; i++) {
    const type = libraryTypes()[i % libraryTypes().length]!
    const w1 = WORDS[i % WORDS.length]!
    const w2 = WORDS[(i * 7 + 3) % WORDS.length]!
    rows[i] = {
      key: `${type}:row-${i}`,
      id: `row-${i}`,
      type,
      sub: type === 'terminal' ? (i % 2 === 0 ? 'live' : 'node') : type === 'knowledge' ? 'decision' : undefined,
      title: `${w1} ${w2} Item #${i}`,
      meta: `details · ${i % 42} KB`,
      project: i % 5 === 0 ? undefined : PROJECTS[i % PROJECTS.length],
      updatedAt: NOW - (i % 900) * 60_000,
      badge: i % 7 === 0 ? 'active' : undefined,
      statusTone: i % 7 === 0 ? 'live' : null,
      open: noop,
    }
  }
  return rows
}

const SYNTHETIC_3000 = makeSyntheticRows(3000)

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ to, children, ...rest }: { to: string; children?: ReactNode; [k: string]: unknown }) =>
    h('a', { href: to, ...rest }, children),
  useNavigate: () => mocks.navigate,
  useRouterState: ({ select }: { select: (s: { location: { pathname: string; search: object } }) => unknown }) =>
    select({ location: { pathname: '/library', search: {} } }),
}))

vi.mock('@/components/library/useLibraryItems', () => ({
  useLibraryItems: (): UseLibraryItemsResult => ({
    items: SYNTHETIC_3000,
    availableTypes: [...libraryTypes()],
    projects: PROJECTS,
    capabilities: { note: true, whiteboard: true, deck: true, notebook: true, skill: true, meeting: true, terminal: true, brief: true },
    isLoading: false,
    isFetching: false,
    loadingNotices: [],
  }),
}))

vi.mock('@/components/decks/useDeckLive', () => ({
  decksKey: ['decks'],
  useCreateDeck: () => ({ mutate: vi.fn(), isPending: false }),
}))

vi.mock('@/components/meeting/MeetingList', () => ({
  useCanRecord: () => false,
}))

vi.mock('@/components/notebooks/useNotebooks', () => ({
  useCreateNotebook: () => ({ mutate: vi.fn(), isPending: false }),
}))

vi.mock('@/components/whiteboard/useWhiteboards', () => ({
  whiteboardsKey: ['whiteboards'],
  useCreateWhiteboard: () => vi.fn(),
}))

vi.mock('@/components/sidebar/ProjectStyle', () => ({
  ProjectIcon: ({ project }: { project: string }) => h('span', { 'data-project-icon': project }),
}))

vi.mock('@/components/notes/ChatPicker', () => ({
  ChatPicker: () => null,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({}),
}))

vi.mock('@/lib/popout', () => ({
  POPOUT: false,
  canPopout: () => false,
  isPopout: () => false,
  openPopout: vi.fn(),
}))

vi.mock('@/lib/hotkeys', () => ({
  isMacDesktop: () => false,
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn() }),
}))

import { UnifiedLibrary } from './UnifiedLibrary'

let unmount = async () => {}

afterEach(async () => {
  await unmount()
})

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set
  setter?.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

describe('UnifiedLibrary performance (3,000 synthetic rows)', () => {
  test('benchmarks filter pipeline and initial render / keystroke', async () => {
    // Warm up JIT slightly
    applyLibraryFilter(SYNTHETIC_3000, { ...INITIAL_FILTER_STATE, text: 'ben' }, NOW, defaultLibraryRegistry())

    const runs = 10
    const tFilterStart = performance.now()
    for (let i = 0; i < runs; i++) {
      applyLibraryFilter(SYNTHETIC_3000, { ...INITIAL_FILTER_STATE, text: 'bench', sort: 'updated' }, NOW, defaultLibraryRegistry())
    }
    const filterUpdatedMs = (performance.now() - tFilterStart) / runs

    const tNameStart = performance.now()
    for (let i = 0; i < runs; i++) {
      applyLibraryFilter(SYNTHETIC_3000, { ...INITIAL_FILTER_STATE, text: '', sort: 'name' }, NOW, defaultLibraryRegistry())
    }
    const filterNameMs = (performance.now() - tNameStart) / runs

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    const tMountStart = performance.now()
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(SidebarProvider, { defaultOpen: true }, h(UnifiedLibrary))))
    })
    const mountMs = performance.now() - tMountStart
    const mountedRows = host.querySelectorAll('[data-library-row]').length

    const input = host.querySelector<HTMLInputElement>('input[aria-label="Search library"]')!
    const tKeyStart = performance.now()
    await act(async () => {
      input.focus()
      setInputValue(input, 'bench')
    })
    const keystrokeMs = performance.now() - tKeyStart
    const filteredMountedRows = host.querySelectorAll('[data-library-row]').length

    console.info(
      `[PERF] 3000 rows | filter(updated): ${filterUpdatedMs.toFixed(2)}ms | filter(name): ${filterNameMs.toFixed(2)}ms | mount: ${mountMs.toFixed(1)}ms (${mountedRows} DOM rows) | keystroke: ${keystrokeMs.toFixed(1)}ms (${filteredMountedRows} DOM rows)`,
    )

    // Virtualization: only a windowed slice of DOM rows is mounted for 3,000 items.
    expect(mountedRows).toBeGreaterThan(0)
    expect(mountedRows).toBeLessThan(100)
    expect(filteredMountedRows).toBeGreaterThan(0)
    expect(filteredMountedRows).toBeLessThan(100)

    // Total count reflects all matching items even though only the visible window is mounted.
    expect(host.querySelector('[data-library-count]')?.textContent).toBe('600 of 3000')
    expect(host.querySelector('[data-type-chip="all"]')?.textContent).toContain('600')

    // Lazy row overflow menus: no Radix menu content mounted before user interaction.
    expect(document.querySelector('[data-slot="dropdown-menu-content"]')).toBeNull()
  })
})
