// Coverage for Copy link actions across tasks, notes, Deck sections, and attention items.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { Card } from '@/components/attention/Card'
import { Source } from '@/components/attention/source'
import { DeckView } from '@/components/decks/DeckView'
import { makeDetail, makeStub } from '@/components/decks/deck.fixtures'
import { ATTENTION_FIXTURE, ATTENTION_FIXTURE_NOW as NOW } from '@/components/settings/attention-fixtures'
import { SANDBOXES_SIM, SECRET_REQUESTS_SIM } from '@/components/settings/sandbox-queries'
import { CardMenu, TaskMenu } from '@/components/tasks/MoveHome'
import type { AttentionItem, Task } from '@/rpc/bindings/method.roster.output'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'

const notifyMock = vi.hoisted(() =>
  Object.assign(vi.fn(), {
    error: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
    info: vi.fn(),
  }),
)
vi.mock('@/lib/notify', () => ({ notify: notifyMock }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    sandboxes_list: async () => SANDBOXES_SIM,
    secret_requests_list: async () => SECRET_REQUESTS_SIM,
  }),
}))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children }: { children: ReactNode }) => createElement('a', null, children),
  useNavigate: () => () => undefined,
  useRouterState: () => false,
}))
vi.mock('@/components/tasks/queries', async (original) => ({
  ...(await original<object>()),
  useMesh: () => ({ data: undefined, refetch: vi.fn() }),
  useEngineAgents: () => ({ data: [], refetch: vi.fn() }),
  useFixedSessions: () => new Set<string>(),
  useMoveHome: () => ({ isPending: false, mutate: vi.fn() }),
  useTask: () => ({ data: undefined }),
  useTasks: () => ({ data: undefined }),
}))

const writeText = vi.fn(async () => {})
let container: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null

beforeEach(() => {
  writeText.mockClear()
  notifyMock.mockClear()
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
  container = document.createElement('div')
  document.body.appendChild(container)
  root = createRoot(container)
})

afterEach(() => {
  if (root) act(() => root!.unmount())
  container?.remove()
  root = null
  container = null
})

function wrap(node: ReactNode): ReactNode {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  return createElement(QueryClientProvider, { client: qc }, node)
}

describe('Copy link actions across tasks, Deck sections, and attention items', () => {
  test('Attention Card and Source render Copy link buttons that copy theuth://attention/<id>', async () => {
    const item = ATTENTION_FIXTURE[0] as AttentionItem

    // Attention detail Source header
    await act(async () => {
      root!.render(wrap(createElement(Source, { item })))
    })
    const sourceBtn = container!.querySelector<HTMLButtonElement>('button[aria-label="Copy link"]')
    expect(sourceBtn).not.toBeNull()
    await act(async () => {
      sourceBtn!.click()
    })
    expect(writeText).toHaveBeenCalledWith(`theuth://attention/${item.id}`)
    expect(notifyMock).toHaveBeenCalledWith('Copied attention link')

    // Attention inbox list Card
    writeText.mockClear()
    await act(async () => {
      root!.render(wrap(createElement(Card, { item, now: NOW, onSelect: () => undefined })))
    })
    const cardBtn = container!.querySelector<HTMLButtonElement>('button[aria-label="Copy link"]')
    expect(cardBtn).not.toBeNull()
    await act(async () => {
      cardBtn!.click()
    })
    expect(writeText).toHaveBeenCalledWith(`theuth://attention/${item.id}`)
  })

  test('Task CardMenu renders even with no move targets and TaskMenu is mounted cleanly', () => {
    const task = {
      id: '01a27c87-9437-7405-b967-a26adacec86e',
      title: 'Deep links',
      state: 'todo',
      owner: { type: 'user' },
      checkout: null,
    } as unknown as Task
    const cardHtml = renderToStaticMarkup(wrap(createElement(CardMenu, { task })))
    expect(cardHtml).toContain('aria-label="Task actions"')

    const taskHtml = renderToStaticMarkup(wrap(createElement(TaskMenu, { task, onCancel: null })))
    expect(taskHtml).toContain('aria-label="Task menu"')
  })

  test('DeckView highlights a section targeted by hashSection (#<section>) and renders section menu trigger', async () => {
    const detail = makeDetail({
      doc: {
        id: 'dk-deep',
        title: '4aDay Command Center',
        sections: [
          {
            id: 'sec-overview',
            alias: 'overview',
            kind: 'note',
            title: 'Overview',
            col_span: 12,
            content: 'Summary',
            rev: 1,
            updated_at: '2026-12-16T01:00:00Z',
            updated_by: 'owner',
          },
        ],
        archived_sections: [],
        focus: null,
      },
    } as never)
    const state = makeStub(detail)
    await act(async () => {
      root!.render(wrap(createElement(DeckView, { deckId: 'dk-deep', hashSection: 'overview', liveState: state })))
    })
    const sec = container!.querySelector('[data-deck-section="sec-overview"]')
    expect(sec).not.toBeNull()
    expect(sec!.className).toContain('border-fg-accent')
    expect(container!.querySelector('button[aria-label="More actions for Overview"]')).not.toBeNull()
  })
})
