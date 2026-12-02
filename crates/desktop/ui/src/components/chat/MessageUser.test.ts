import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import type { ContextEntry, HistoryEntry } from '@/rpc/bindings/method.agent.output'
import { useSessions } from '@/store/sessions'
import { MessageUser } from './MessageUser'
import { FRESH } from './slash'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const api = {
  regenerate: vi.fn<(session: string, turn: number) => Promise<void>>(),
  edit_turn: vi.fn(),
  fork_session: vi.fn(),
}

vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }))
vi.mock('@/lib/mobile', () => ({ usePointerCoarse: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const flush = () => act(async () => {})

let host: HTMLDivElement
let root: ReturnType<typeof createRoot>

beforeEach(() => {
  api.regenerate.mockReset().mockResolvedValue(undefined)
  api.edit_turn.mockReset().mockResolvedValue(undefined)
  api.fork_session.mockReset().mockResolvedValue('forked')
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
})

afterEach(() => {
  act(() => root.unmount())
  host.remove()
})

function mount(props: Parameters<typeof MessageUser>[0]) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  act(() => {
    root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(MessageUser, props))))
  })
}

const button = (label: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)

function seed(
  session: string,
  opts: {
    running?: boolean
    agent?: string | null
    history?: HistoryEntry[]
  } = {},
) {
  useSessions.getState().loadHistory(
    session,
    {
      ...FRESH,
      running: opts.running ?? false,
      agent: opts.agent ?? null,
      history: opts.history ?? [],
    },
    'replace',
  )
}

test('renders Regenerate beside Edit on an idle user message and rewinds + calls api.regenerate on click', async () => {
  const S = 'regen-user-idle'
  seed(S, {
    running: false,
    history: [
      { role: 'user', text: 'first prompt', turn: 1 } as unknown as HistoryEntry,
      { role: 'assistant', text: 'first reply', turn: 1 } as unknown as HistoryEntry,
      { role: 'user', text: 'wrong model prompt', turn: 3 } as unknown as HistoryEntry,
      { role: 'assistant', text: 'partial reply', turn: 3 } as unknown as HistoryEntry,
    ],
  })

  mount({ id: 'u-3', text: 'wrong model prompt', session: S, turn: 3 })

  const editBtn = button('Edit')
  const regenBtn = button('Regenerate')
  expect(editBtn).not.toBeNull()
  expect(regenBtn).not.toBeNull()
  expect(regenBtn?.getAttribute('aria-disabled')).toBeNull()

  act(() => {
    regenBtn?.click()
  })
  await flush()

  expect(api.regenerate).toHaveBeenCalledTimes(1)
  expect(api.regenerate).toHaveBeenCalledWith(S, 3)
  // Optimistic rewind truncates from turn 3 onward, keeping turn 1 intact.
  const entries = useSessions.getState().sessions[S]?.entries ?? []
  expect(entries.map((e) => (e.kind === 'user' || e.kind === 'assistant' ? `${e.kind}:${e.turn}` : e.kind))).toEqual(['user:1', 'assistant:1'])
})

test('hides Regenerate while a turn is running (same eligibility rules as Edit)', () => {
  const S = 'regen-user-running'
  seed(S, { running: true })

  mount({ id: 'u-1', text: 'sent with wrong model', session: S, turn: 1 })
  expect(button('Edit')).toBeNull()
  expect(button('Regenerate')).toBeNull()

  // Stopping the turn makes both Edit and Regenerate available again (even with no assistant reply).
  act(() => {
    seed(S, { running: false })
  })
  expect(button('Edit')).not.toBeNull()
  expect(button('Regenerate')).not.toBeNull()
})

test('hides Regenerate when Edit is ineligible (no turn, readOnly, or removed context)', () => {
  const S = 'regen-user-ineligible'
  seed(S, { running: false })

  mount({ id: 'steer', text: 'injected steer', session: S })
  expect(button('Edit')).toBeNull()
  expect(button('Regenerate')).toBeNull()

  mount({ id: 'ro', text: 'archived message', session: S, turn: 1, readOnly: true })
  expect(button('Edit')).toBeNull()
  expect(button('Regenerate')).toBeNull()

  const removed = { target: { kind: 'message', seq: 1 }, active: false, removed: true, remove_with: [], attachments: [] } as unknown as ContextEntry
  mount({ id: 'rm', text: 'removed message', session: S, turn: 1, context: removed })
  expect(button('Edit')).toBeNull()
  expect(button('Regenerate')).toBeNull()
})

test('disables Regenerate on external harness sessions and ignores clicks', async () => {
  const S = 'regen-user-harness'
  seed(S, { running: false, agent: 'claude-code' })

  mount({ id: 'u-1', text: 'hello harness', session: S, turn: 1 })
  const regenBtn = button('Regenerate')
  expect(regenBtn).not.toBeNull()
  expect(regenBtn?.getAttribute('aria-disabled')).toBe('true')

  act(() => {
    regenBtn?.click()
  })
  await flush()

  expect(api.regenerate).not.toHaveBeenCalled()
})
