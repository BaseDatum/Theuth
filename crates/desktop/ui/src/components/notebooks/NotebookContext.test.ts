import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import type * as QueryModule from '@tanstack/react-query'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { useDrafts } from '@/lib/drafts'
import { useContextDefaults } from '@/lib/notebook-context'
import type { MemoryMode } from '@/rpc/bindings/method.agent.output'
import { ensureCreateOptions, useEnsureNotebookSession, useOpenThread } from './NotebookContext'

// Hoisted with the mocks so the store's `load()` at module init sees the remembered thread of `nb3`.
vi.hoisted(() => {
  const s: Record<string, string> = { 'notebook-chat': JSON.stringify({ nb3: 'kept1' }) }
  globalThis.localStorage = { getItem: (k: string) => s[k] ?? null, setItem: (k: string, v: string) => void (s[k] = v) } as unknown as Storage
})

// `vi.mock` is hoisted above the imports: the doubles the factories close over must be hoisted with them.
const m = vi.hoisted(() => ({
  api: {
    create_session: vi.fn(async (_opts: Record<string, unknown>) => ({ session: 'fresh1', retention: 'durable' })),
    rename_session: vi.fn(async () => null),
    endless_settings_get: vi.fn(async () => ({ default_chat: false })),
    memory_defaults_get: vi.fn(async () => ({ chat: 'epochs' as MemoryMode, desk: 'endless' as MemoryMode, meeting: 'epochs' as MemoryMode })),
  },
  ctx: { notebook_context_set: vi.fn(async () => null) },
  invalidateQueries: vi.fn(),
  chats: [] as { id: string }[],
  /** What `useMemoryDefaults` answers for `chat` (engine default). */
  chatDefault: 'epochs' as MemoryMode,
}))
const { api, ctx, invalidateQueries } = m

vi.mock('@tanstack/react-query', async (original) => ({
  ...(await original<typeof QueryModule>()),
  useQueryClient: () => ({ invalidateQueries: m.invalidateQueries }),
  useQuery: () => ({ data: { default_chat: m.chatDefault === 'endless' } }),
}))
vi.mock('@/lib/memoryDefaults', () => ({
  useMemoryDefaults: () => ({
    data: { chat: m.chatDefault, desk: 'endless' as MemoryMode, meeting: 'epochs' as MemoryMode },
    legacy: false,
    isLoading: false,
    isError: false,
    error: null,
  }),
}))
vi.mock('@/lib/rpc', () => ({ useApi: () => m.api, queryKeys: { endlessSettings: ['endless-settings'] } }))
vi.mock('@/lib/notebooks-rpc', () => ({ useContextApi: () => m.ctx, notebookKeys: { chats: (id: string) => ['notebooks', 'chats', id] } }))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})
vi.mock('@/components/notebooks/useNotebook', () => ({
  useNotebook: () => ({ data: { doc: { title: 'Vendor review' } } }),
  useNotebookChats: () => ({ data: m.chats }),
}))

/** Renders the hook once and hands back what it returned (no DOM in this tree). */
function ensureFor(notebook: string): () => Promise<string> {
  let got: (() => Promise<string>) | undefined
  const Probe = () => {
    got = useEnsureNotebookSession(notebook)
    return null
  }
  renderToStaticMarkup(createElement(Probe))
  return got!
}

test('144 §5.1 (Z2): a dial touched before the first message creates the bound thread, titles it, writes the device defaults and remembers it', async () => {
  useContextDefaults.getState().set('nb1', 's1', 'source', 'off')
  useContextDefaults.getState().set('nb1', 'n1', 'note', 'full')
  const id = await ensureFor('nb1')()
  expect(id).toBe('fresh1')
  expect(api.create_session).toHaveBeenCalledTimes(1)
  expect(api.create_session.mock.calls[0]![0]).toMatchObject({ notebook: 'nb1', retention: 'durable', model: null, effort: null, memory: 'epochs' })
  expect(api.rename_session).toHaveBeenCalledWith('fresh1', 'Vendor review')
  expect(ctx.notebook_context_set.mock.calls.map((c) => c.slice(0, 4))).toEqual([
    ['fresh1', 's1', 'source', 'off'],
    ['fresh1', 'n1', 'note', 'full'],
  ])
  expect(useOpenThread.getState().open['nb1']).toBe('fresh1')
  expect(invalidateQueries).toHaveBeenCalledWith({ queryKey: ['notebooks', 'chats', 'nb1'] })
})

test('an existing thread — remembered on this device or the newest chat — is answered; nothing is created', async () => {
  // `renderToStaticMarkup` reads a zustand store's initial state, hence the seed before the module loaded.
  expect(await ensureFor('nb3')()).toBe('kept1')
  m.chats.push({ id: 'chat9' })
  expect(await ensureFor('nb2')()).toBe('chat9')
  expect(api.create_session).not.toHaveBeenCalled()
  m.chats.length = 0
})

test('157 D2: the dial path sends the draft pick and the context mode choice, then spends the pick like the composer path', async () => {
  useDrafts.getState().setPick({ model: 'openai/gpt-5.4', effort: 'high' })
  useOpenThread.getState().setMemory('nb4', 'endless')
  await ensureFor('nb4')()
  expect(api.create_session.mock.calls[0]![0]).toMatchObject({ notebook: 'nb4', model: 'openai/gpt-5.4', effort: 'high', memory: 'endless' })
  expect(useDrafts.getState().pick).toEqual({ model: null, effort: null })
  // Remembering the created thread ends the draft: its mode choice is forgotten.
  expect(useOpenThread.getState().memory['nb4']).toBeUndefined()
})

test('157 D3: the default follows memory_defaults_get().chat (including log) until touched; New chat (set null) forgets the touch', async () => {
  m.chatDefault = 'log'
  await ensureFor('nb5')()
  expect(api.create_session.mock.calls[0]![0]).toMatchObject({ memory: 'log' })
  useOpenThread.getState().set('nb5', null)
  useOpenThread.getState().setMemory('nb5', 'epochs')
  await ensureFor('nb5')()
  expect(api.create_session.mock.calls[1]![0]).toMatchObject({ memory: 'epochs' })
  useOpenThread.getState().set('nb5', null)
  expect(useOpenThread.getState().memory['nb5']).toBeUndefined()
  m.chatDefault = 'epochs'
})

test('ensureCreateOptions is pure: pick, notebook, and explicit memory mode (epochs | endless | log)', () => {
  expect(ensureCreateOptions('nb', { model: null, effort: null }, 'epochs')).toEqual({
    retention: 'durable',
    project: null,
    notebook: 'nb',
    view: null,
    cwd: null,
    model: null,
    effort: null,
    parent_session: null,
    parent_engine: null,
    memory: 'epochs',
  })
  expect(ensureCreateOptions('nb', { model: 'm', effort: 'low' }, 'endless')).toMatchObject({ notebook: 'nb', model: 'm', effort: 'low', memory: 'endless' })
  expect(ensureCreateOptions('nb', { model: null, effort: null }, 'log')).toMatchObject({ notebook: 'nb', memory: 'log' })
})
