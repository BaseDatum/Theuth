import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { LIBRARY_TYPES, type LibraryItem } from './libraryFilter'
import type { UseLibraryItemsOptions, UseLibraryItemsResult } from './useLibraryItems'

const NOW = new Date(2026, 11, 3, 15, 0, 0).getTime()

const MOCK_ITEMS: LibraryItem[] = [
  {
    key: 'note:n1',
    id: 'n1',
    type: 'note',
    title: 'Unified Library Plan',
    project: 'theuth',
    updatedMs: NOW - 10 * 60_000,
    raw: { kind: 'note', doc: { id: 'n1', title: 'Unified Library Plan', kind: 'note', updated_ms: NOW - 10 * 60_000, created_ms: NOW - 10 * 60_000, bytes: 120, project: 'theuth' } },
  },
  {
    key: 'artifact:call-1',
    id: 'call-1',
    type: 'artifact',
    title: 'Latency Benchmark PDF',
    subLabel: 'pdf',
    meta: '9 pages · 412 KB',
    project: 'infra',
    updatedMs: NOW - 60 * 60_000,
    raw: { kind: 'artifact', artifact: { call_id: 'call-1', title: 'Latency Benchmark PDF', name: 'latency.pdf', kind: 'pdf', bytes: 421888, version: 2, created_at: Math.floor((NOW - 60 * 60_000) / 1000) } },
  },
  {
    key: 'knowledge:decisions/library',
    id: 'decisions/library',
    type: 'knowledge',
    title: 'Collapse Library Tabs',
    subLabel: 'decision',
    meta: 'decisions/library · fresh',
    project: null,
    updatedMs: NOW - 2 * 60 * 60_000,
    raw: { kind: 'knowledge', meta: { id: 'decisions/library', title: 'Collapse Library Tabs', type: 'decision' } },
  },
  {
    key: 'meeting:m1',
    id: 'm1',
    type: 'meeting',
    title: 'Design Critique',
    meta: 'Zoom · 34 min',
    project: 'theuth',
    updatedMs: NOW - 3 * 60 * 60_000,
    raw: { kind: 'meeting', meeting: { id: 'm1', title: 'Design Critique' } },
  },
  {
    key: 'brief:b1',
    id: 'b1',
    type: 'brief',
    title: 'Acme Security Brief',
    meta: 'used 3x',
    project: null,
    updatedMs: NOW - 4 * 60 * 60_000,
    raw: { kind: 'brief', brief: { id: 'b1', title: 'Acme Security Brief' } },
  },
  {
    key: 'note:n2',
    id: 'n2',
    type: 'note',
    title: 'Release Checklist',
    project: 'infra',
    updatedMs: NOW - 24 * 60 * 60_000,
    raw: { kind: 'note', doc: { id: 'n2', title: 'Release Checklist', kind: 'note', updated_ms: NOW - 24 * 60 * 60_000, created_ms: NOW - 24 * 60 * 60_000, bytes: 80, project: 'infra' } },
  },
]

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  loadMeshCalls: [] as boolean[],
  canSecrets: true,
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ to, children, ...rest }: { to: string; children?: ReactNode; [k: string]: unknown }) =>
    h('a', { href: to, ...rest }, children),
  useNavigate: () => mocks.navigate,
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: '/library' } }),
}))

vi.mock('@/components/library/useLibraryItems', () => ({
  useLibraryItems: (opts: UseLibraryItemsOptions): UseLibraryItemsResult => {
    mocks.loadMeshCalls.push(opts.loadMeshTerminals)
    return {
      items: MOCK_ITEMS,
      availableTypes: [...LIBRARY_TYPES],
      projects: ['infra', 'theuth'],
      canSecrets: mocks.canSecrets,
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
      meshTerminalsLoading: false,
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
  mocks.loadMeshCalls = []
  mocks.canSecrets = true
})

afterEach(async () => {
  await unmount()
})

describe('UnifiedLibrary', () => {
  test('renders unified list newest-first with live counts and quiet Secrets vault link (no secrets in list or chips)', async () => {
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

    // Secrets excluded from chips, list, and counts — only the quiet link to /secrets exists
    expect(host.querySelector('[data-type-chip="secret"]')).toBeNull()
    expect(host.querySelector('[data-type-chip="secrets"]')).toBeNull()
    const vaultLink = host.querySelector<HTMLAnchorElement>('[data-secrets-vault-link]')
    expect(vaultLink).not.toBeNull()
    expect(vaultLink?.getAttribute('href')).toBe('/secrets')
    expect(vaultLink?.textContent).toContain('Secrets vault')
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

  test('clicking rows navigates using existing per-type routes', async () => {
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

  test('loads mesh terminal nodes lazily only when the Terminals chip is active', async () => {
    const host = await mountLibrary()
    expect(mocks.loadMeshCalls[mocks.loadMeshCalls.length - 1]).toBe(false)

    const termChip = host.querySelector<HTMLButtonElement>('[data-type-chip="terminal"]')!
    await act(async () => termChip.click())
    expect(mocks.loadMeshCalls[mocks.loadMeshCalls.length - 1]).toBe(true)
  })
})
