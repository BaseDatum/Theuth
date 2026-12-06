import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { libraryTypes } from './libraryFilter'
import type { LibraryRow } from './librarySources'
import type { UseLibraryItemsOptions, UseLibraryItemsResult } from './useLibraryItems'

const NOW = new Date(2026, 11, 3, 15, 0, 0).getTime()

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  terminalActiveCalls: [] as boolean[],
  extraItems: [] as LibraryRow[],
  search: {} as Record<string, unknown>,
}))

const MOCK_ITEMS: LibraryRow[] = [
  {
    key: 'note:n1',
    id: 'n1',
    type: 'note',
    title: 'Unified Library Plan',
    project: 'theuth',
    updatedAt: NOW - 10 * 60_000,
    open: () => void mocks.navigate({ to: '/notes/$id', params: { id: 'n1' } }),
  },
  {
    key: 'artifact:call-1',
    id: 'call-1',
    type: 'artifact',
    sub: 'pdf',
    title: 'Latency Benchmark PDF',
    meta: '9 pages · 412 KB',
    project: 'infra',
    updatedAt: NOW - 60 * 60_000,
    open: () => void mocks.navigate({ to: '/artifacts/$callId', params: { callId: 'call-1' } }),
  },
  {
    key: 'knowledge:decisions/library',
    id: 'decisions/library',
    type: 'knowledge',
    sub: 'decision',
    title: 'Collapse Library Tabs',
    meta: 'decisions/library · fresh',
    updatedAt: NOW - 2 * 60 * 60_000,
    open: () => void mocks.navigate({ to: '/knowledge/$', params: { _splat: 'decisions/library' } }),
  },
  {
    key: 'meeting:m1',
    id: 'm1',
    type: 'meeting',
    title: 'Design Critique',
    meta: 'Zoom · 34 min',
    project: 'theuth',
    updatedAt: NOW - 3 * 60 * 60_000,
    open: () => void mocks.navigate({ to: '/meetings/$id', params: { id: 'm1' } }),
  },
  {
    key: 'brief:b1',
    id: 'b1',
    type: 'brief',
    title: 'Acme Security Brief',
    meta: 'used 3x',
    updatedAt: NOW - 4 * 60 * 60_000,
    open: () => void mocks.navigate({ to: '/meetings/briefs', search: { id: 'b1' } }),
  },
  {
    key: 'note:n2',
    id: 'n2',
    type: 'note',
    title: 'Release Checklist',
    project: 'infra',
    updatedAt: NOW - 24 * 60 * 60_000,
    open: () => void mocks.navigate({ to: '/notes/$id', params: { id: 'n2' } }),
  },
]

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ to, children, ...rest }: { to: string; children?: ReactNode; [k: string]: unknown }) =>
    h('a', { href: to, ...rest }, children),
  useNavigate: () => mocks.navigate,
  useRouterState: ({ select }: { select: (s: { location: { pathname: string; search: object } }) => unknown }) =>
    select({ location: { pathname: '/library', search: mocks.search } }),
}))

vi.mock('@/components/library/useLibraryItems', () => ({
  useLibraryItems: (opts: UseLibraryItemsOptions = {}): UseLibraryItemsResult => {
    const terminalSelected = Boolean(opts.activeTypes?.has('terminal'))
    mocks.terminalActiveCalls.push(terminalSelected)
    return {
      items: terminalSelected
        ? [
            ...MOCK_ITEMS,
            ...mocks.extraItems,
            {
              key: 'terminal:session:local:1',
              id: 'local:1',
              type: 'terminal',
              sub: 'live',
              title: 'local — zsh',
              updatedAt: NOW - 60_000,
              statusTone: 'live',
              badge: 'active',
              open: () => void mocks.navigate({ to: '/terminals' }),
            },
            {
              key: 'terminal:node:self',
              id: 'self',
              type: 'terminal',
              sub: 'node',
              title: 'mac-studio',
              updatedAt: 0,
              badge: 'reachable',
              open: () => {},
            },
          ]
        : [...MOCK_ITEMS, ...mocks.extraItems],
      availableTypes: [...libraryTypes()],
      projects: ['infra', 'theuth'],
      capabilities: {
        note: true,
        whiteboard: true,
        deck: true,
        notebook: true,
        skill: true,
        meeting: true,
        terminal: true,
        brief: true,
      },
      isLoading: false,
      isFetching: false,
      loadingNotices: [],
    }
  },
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

async function mountLibrary() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(SidebarProvider, { defaultOpen: true }, h(UnifiedLibrary)),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  return host
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set
  setter?.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

beforeEach(() => {
  mocks.navigate.mockReset()
  mocks.terminalActiveCalls = []
  mocks.extraItems = []
  mocks.search = {}
})

afterEach(async () => {
  await unmount()
})

describe('UnifiedLibrary', () => {
  test('/library?type=artifact mounts with the Artifacts chip selected, together with q and sort', async () => {
    mocks.search = { type: 'artifact', q: 'latency', sort: 'name' }
    const host = await mountLibrary()

    expect(host.querySelector('[data-type-chip="artifact"]')?.getAttribute('aria-pressed')).toBe('true')
    expect(host.querySelector('[data-type-chip="note"]')?.getAttribute('aria-pressed')).toBe('false')
    expect(host.querySelector('[data-type-chip="all"]')?.getAttribute('aria-pressed')).toBe('false')
    const rows = [...host.querySelectorAll('[data-library-row]')].map((el) => el.getAttribute('data-library-row'))
    expect(rows).toEqual(['artifact:call-1'])
  })

  test('renders unified list newest-first with live counts and omits secrets and the retired header vault link', async () => {
    const host = await mountLibrary()

    const rows = [...host.querySelectorAll('[data-library-row]')].map((el) => el.getAttribute('data-library-row'))
    expect(rows).toEqual([
      'note:n1',
      'artifact:call-1',
      'knowledge:decisions/library',
      'meeting:m1',
      'brief:b1',
      'note:n2',
    ])

    // Live chip counts
    expect(host.querySelector('[data-type-chip="all"]')?.textContent).toContain('6')
    expect(host.querySelector('[data-type-chip="note"]')?.textContent).toContain('2')
    expect(host.querySelector('[data-type-chip="artifact"]')?.textContent).toContain('1')

    // Secrets remain excluded from chips, list, and counts; Vault now lives in its own sidebar item, not the header
    expect(host.querySelector('[data-type-chip="secret"]')).toBeNull()
    expect(host.querySelector('[data-type-chip="secrets"]')).toBeNull()
    expect(host.querySelector('[data-secrets-vault-link]')).toBeNull()
    expect(host.querySelector('header a[href="/secrets"]')).toBeNull()
  })

  test('type chips and omnibox tokens share the exact same state', async () => {
    const host = await mountLibrary()

    // Click Notes chip -> adds `type:note` token and filters rows
    const notesChip = host.querySelector<HTMLButtonElement>('[data-type-chip="note"]')!
    await act(async () => notesChip.click())

    expect(host.querySelector('[data-library-token="type:note"]')).not.toBeNull()
    expect([...host.querySelectorAll('[data-library-row]')].map((r) => r.getAttribute('data-library-row'))).toEqual([
      'note:n1',
      'note:n2',
    ])

    // Multi-select Meetings chip -> adds `type:meeting` token alongside `type:note`
    const meetingsChip = host.querySelector<HTMLButtonElement>('[data-type-chip="meeting"]')!
    await act(async () => meetingsChip.click())
    expect(host.querySelector('[data-library-token="type:meeting"]')).not.toBeNull()
    expect(host.querySelectorAll('[data-library-row]')).toHaveLength(3)

    // Remove token chip from omnibox -> deactivates Meetings chip
    const rmBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Remove type:meeting"]')!
    await act(async () => rmBtn.click())
    expect(meetingsChip.getAttribute('aria-pressed')).toBe('false')
    expect(host.querySelectorAll('[data-library-row]')).toHaveLength(2)

    // Clicking All chip clears remaining type tokens
    const allChip = host.querySelector<HTMLButtonElement>('[data-type-chip="all"]')!
    await act(async () => allChip.click())
    expect(host.querySelectorAll('[data-library-token]')).toHaveLength(0)
    expect(host.querySelectorAll('[data-library-row]')).toHaveLength(6)
  })

  test('omnibox keyboard autocomplete: typing type:, ArrowDown, Enter/Tab, Backspace, Escape', async () => {
    const host = await mountLibrary()
    const input = host.querySelector<HTMLInputElement>('input[aria-label="Search library"]')!

    await act(async () => {
      input.focus()
      setInputValue(input, 'type:no')
    })

    // Dropdown ranks prefix matches (`type:note`, `type:notebook`) before substring matches (`type:knowledge`)
    const options = [...host.querySelectorAll('[role="option"]')].map((o) => o.getAttribute('data-suggestion'))
    expect(options).toEqual(['type:note', 'type:notebook', 'type:knowledge'])

    // Accept first suggestion (`type:note`) with Tab
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }))
    })
    expect(host.querySelector('[data-library-token="type:note"]')).not.toBeNull()
    expect(input.value).toBe('')

    // Type `project:` and accept `project:theuth` via ArrowDown + Enter
    await act(async () => {
      setInputValue(input, 'project:')
    })
    expect([...host.querySelectorAll('[role="option"]')].map((o) => o.getAttribute('data-suggestion'))).toEqual([
      'project:infra',
      'project:theuth',
    ])
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    })
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    })
    expect(host.querySelector('[data-library-token="project:theuth"]')).not.toBeNull()
    expect([...host.querySelectorAll('[data-library-row]')].map((r) => r.getAttribute('data-library-row'))).toEqual([
      'note:n1',
    ])

    // Escape closes suggestion dropdown
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    })
    expect(host.querySelector('[role="listbox"]')).toBeNull()

    // Backspace on empty input removes last token (`project:theuth`)
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true }))
    })
    expect(host.querySelector('[data-library-token="project:theuth"]')).toBeNull()
    expect(host.querySelector('[data-library-token="type:note"]')).not.toBeNull()
  })

  test('free text filters titles case-insensitively and updates live counts', async () => {
    const host = await mountLibrary()
    const input = host.querySelector<HTMLInputElement>('input[aria-label="Search library"]')!

    await act(async () => {
      input.focus()
      setInputValue(input, 'benchmark')
    })

    expect([...host.querySelectorAll('[data-library-row]')].map((r) => r.getAttribute('data-library-row'))).toEqual([
      'artifact:call-1',
    ])
    expect(host.querySelector('[data-type-chip="all"]')?.textContent).toContain('1')
    expect(host.querySelector('[data-type-chip="artifact"]')?.textContent).toContain('1')
    expect(host.querySelector('[data-type-chip="note"]')?.textContent).toContain('0')
  })

  test('clicking rows invokes row.open() for each type', async () => {
    const host = await mountLibrary()

    const clickRow = async (key: string) => {
      const btn = host.querySelector<HTMLButtonElement>(`[data-library-row="${key}"] button`)!
      await act(async () => btn.click())
    }

    await clickRow('note:n1')
    expect(mocks.navigate).toHaveBeenLastCalledWith({ to: '/notes/$id', params: { id: 'n1' } })

    await clickRow('artifact:call-1')
    expect(mocks.navigate).toHaveBeenLastCalledWith({ to: '/artifacts/$callId', params: { callId: 'call-1' } })

    await clickRow('knowledge:decisions/library')
    expect(mocks.navigate).toHaveBeenLastCalledWith({ to: '/knowledge/$', params: { _splat: 'decisions/library' } })

    await clickRow('meeting:m1')
    expect(mocks.navigate).toHaveBeenLastCalledWith({ to: '/meetings/$id', params: { id: 'm1' } })

    await clickRow('brief:b1')
    expect(mocks.navigate).toHaveBeenLastCalledWith({ to: '/meetings/briefs', search: { id: 'b1' } })
  })

  test('selects Terminals chip lazily, shows derived sub-type pills, and filters by sub:live', async () => {
    const host = await mountLibrary()
    expect(mocks.terminalActiveCalls[mocks.terminalActiveCalls.length - 1]).toBe(false)
    expect(host.querySelector('[data-library-sub-chips]')).toBeNull()

    const termChip = host.querySelector<HTMLButtonElement>('[data-type-chip="terminal"]')!
    await act(async () => termChip.click())
    expect(mocks.terminalActiveCalls[mocks.terminalActiveCalls.length - 1]).toBe(true)

    // Sub-type pills derived from terminalsSource.subTypes appear automatically
    const liveSub = host.querySelector<HTMLButtonElement>('[data-sub-chip="live"]')!
    expect(liveSub).not.toBeNull()
    expect(host.querySelectorAll('[data-library-row]')).toHaveLength(2)

    await act(async () => liveSub.click())
    expect(host.querySelector('[data-library-token="sub:live"]')).not.toBeNull()
    expect([...host.querySelectorAll('[data-library-row]')].map((r) => r.getAttribute('data-library-row'))).toEqual([
      'terminal:session:local:1',
    ])

    // Clicking All clears both type and sub tokens
    const allChip = host.querySelector<HTMLButtonElement>('[data-type-chip="all"]')!
    await act(async () => allChip.click())
    expect(host.querySelectorAll('[data-library-token]')).toHaveLength(0)
  })

  test('Artifacts chip shows a sub-type chip with a count per kind present (none for absent kinds); clicking PDF keeps only PDFs', async () => {
    const art = (id: string, sub: string): LibraryRow => ({
      key: `artifact:${id}`,
      id,
      type: 'artifact',
      sub,
      title: `Artifact ${id}`,
      updatedAt: NOW - 5 * 60_000,
      open: () => {},
    })
    mocks.extraItems = [art('img1', 'image'), art('img2', 'image'), art('md1', 'markdown')]
    const host = await mountLibrary()
    expect(host.querySelector('[data-library-sub-chips]')).toBeNull()

    await act(async () => host.querySelector<HTMLButtonElement>('[data-type-chip="artifact"]')!.click())

    const chips = [...host.querySelectorAll('[data-sub-chip]')].map((el) => [el.getAttribute('data-sub-chip'), el.textContent])
    expect(chips).toEqual([
      ['markdown', 'Markdown1'],
      ['image', 'Image2'],
      ['pdf', 'PDF1'],
    ])

    await act(async () => host.querySelector<HTMLButtonElement>('[data-sub-chip="pdf"]')!.click())
    expect(host.querySelector('[data-library-token="sub:pdf"]')).not.toBeNull()
    expect([...host.querySelectorAll('[data-library-row]')].map((r) => r.getAttribute('data-library-row'))).toEqual([
      'artifact:call-1',
    ])
    // Sibling chips stay visible so the user can switch kind.
    expect(host.querySelectorAll('[data-sub-chip]')).toHaveLength(3)
  })
})
