// Which text boxes that bypass the chat Composer carry the master switch's banner while paused. Pause holds automation
// (board wakes, agent-to-agent wakes, reminders, routines), never the owner's own work, so a banner belongs only where
// the send starts or wakes an agent the engine holds:
//   - task create form, agent owner: `task_create` → `Assigned` wake of the owner's desk (`Ledger::create`/`update`) — held.
//   - AskCard: `answer_ask` settles the pending call or lands as an owner-origin input (`LateAnswer`) — runs.
//   - autoresearch steer box: `autoresearch.steer` only stores a steer row; no agent starts or wakes — not held.
//   - deck section editor / add form: `deck_section_patch` / `deck_section_add` edit the document — not held.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeAll, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { AskRequested } from '@/rpc/bindings/method.roster.output'
import { AskCard } from '@/components/chat/AskCard'
import { SidePanel } from '@/components/autoresearch/SidePanel'
import { studies } from '@/components/autoresearch/fixtures'
import { makeDetail, makeStub, DECK_UUID } from '@/components/decks/deck.fixtures'
import { DeckView } from '@/components/decks/DeckView'
import { TaskModal } from '@/components/tasks/TaskModal'
import { useConnection } from '@/store/connection'

vi.mock('@/store/pause-all', async (original) => ({
  ...(await original<object>()),
  usePauseAll: () => ({ available: true, paused: true, unknown: false, pending: false, error: null, set: vi.fn(), clearError: vi.fn(), retry: vi.fn(), retrying: false, sinceMs: null, setBy: null }),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string; search: object } }) => unknown }) => select({ location: { pathname: '/', search: {} } }),
  Link: ({ children }: { children?: unknown }) => h('a', { href: '#' }, children as never),
}))
vi.mock('@/components/tasks/queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: [] }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => [] as string[],
}))
// A native select for the owner and reviewer pickers: the Radix one needs pointer events jsdom lacks.
vi.mock('@/components/tasks/OwnerSelect', () => ({
  OwnerSelect: ({ id, value, onChange }: { id: string; value: string; onChange(v: string): void }) =>
    h('select', { id, 'aria-label': id, value, onChange: (e: { target: { value: string } }) => onChange(e.target.value) }, ['user', 'agent:ops'].map((v) => h('option', { key: v, value: v }, v))),
}))
notifyManager.setScheduler(queueMicrotask)

beforeAll(() => {
  Element.prototype.hasPointerCapture ??= () => false
  Element.prototype.releasePointerCapture ??= () => undefined
  Element.prototype.scrollIntoView ??= () => undefined
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
})

let root: Root | undefined
let host: HTMLElement | undefined
afterEach(() => {
  if (root) act(() => root!.unmount())
  host?.remove()
  root = host = undefined
  document.body.innerHTML = ''
})
async function mount(el: ReturnType<typeof h>) {
  useConnection.setState({ api: {} as never })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, el)))
}
const banner = () => document.querySelector('[data-pause-all-banner]') !== null
const click = (el: Element | null) => act(async () => void (el as HTMLElement).click())
const pick = (id: string, value: string) =>
  act(async () => {
    const sel = document.getElementById(id) as HTMLSelectElement
    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(sel, value)
    sel.dispatchEvent(new Event('change', { bubbles: true }))
  })

const ask: AskRequested = { type: 'AskRequested', id: 'a1', session: 's1', questions: [{ id: 'q', question: 'which?', options: [{ label: 'one', description: '' }] }] } as unknown as AskRequested
const live = studies().find((s) => s.detail.info.state.state === 'running')!

/** [box, how it is shown, whether the engine holds its send while paused]. */
const BOXES: [string, () => Promise<void>, boolean][] = [
  ['task create form, owner is you', async () => {
    await mount(h(TaskModal, { mode: 'create', open: true, onOpenChange: () => undefined }))
  }, false],
  ['task create form, owner is an agent', async () => {
    await mount(h(TaskModal, { mode: 'create', open: true, onOpenChange: () => undefined }))
    await pick('tm-owner', 'agent:ops')
  }, true],
  ['AskCard (answering the agent that asked)', async () => {
    await mount(h(AskCard, { ask }))
    expect(document.querySelector('textarea')).not.toBeNull()
  }, false],
  ['autoresearch steer box', async () => {
    await mount(h(SidePanel, { detail: live.detail, rows: [], onPick: () => undefined }))
    expect(document.querySelector('textarea[aria-label="Steer the study"]')).not.toBeNull()
  }, false],
  ['deck section editor', async () => {
    await mount(h(DeckView, { deckId: DECK_UUID, liveState: makeStub(makeDetail()) }))
    await click(document.querySelector('button[aria-label="Edit Status Summary"]'))
    expect(document.querySelector('textarea[aria-label="Section content"]')).not.toBeNull()
  }, false],
]

describe('paused: the banner above a Composer-bypassing text box stands only where the engine holds its send', () => {
  test.each(BOXES)('%s', async (_name, show, held) => {
    await show()
    expect(banner()).toBe(held)
  })
})
