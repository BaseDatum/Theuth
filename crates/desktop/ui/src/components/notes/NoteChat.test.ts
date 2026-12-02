import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { NO_PICK, useDrafts } from '@/lib/drafts'
import { EMPTY, useNoteChat } from '@/lib/note-chat'
import type { ModelInfo, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { NoteChat } from './NoteChat'

const rpc = vi.hoisted(() => ({ api: {} as Record<string, unknown>, navigate: vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => rpc.api }))
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => rpc.navigate, useRouterState: () => '/' }))
// Stub Composer to render the floating dock's top strip, a real textarea (for focus/note-ask),
// a Send trigger wired to deliver/onSent, and ComposerModel (for #8 model picker assertions).
vi.mock('@/components/chat/Composer', async () => {
  const { ComposerModel } = await import('@/components/chat/ModelMenu')
  const { createElement } = await import('react')
  return {
    Composer: ({
      session,
      strip,
      deliver,
      onSent,
    }: {
      session: string | null
      strip?: ReactNode
      deliver?: (m: { text: string; files: string[]; clientId: string }) => Promise<string>
      onSent?: (session: string) => void
    }) =>
      createElement(
        'div',
        { 'data-composer': '' },
        strip,
        createElement('textarea', { placeholder: '…' }),
        createElement(
          'button',
          {
            type: 'button',
            'aria-label': 'Send',
            onClick: () => {
              if (!deliver) return
              void deliver({ text: '[attached note n1 "Plan"]\nhello', files: [], clientId: 'cid-1' }).then((id) => onSent?.(id))
            },
          },
          'Send',
        ),
        createElement('div', { 'data-model-slot': '' }, createElement(ComposerModel, { session, own: true })),
      ),
  }
})
vi.mock('@/components/chat/ToolsSheet', () => ({ ToolsSheet: () => null }))
vi.mock('@/components/chat/advisor', () => ({ useAdvisor: () => undefined, useSetAdvisor: () => ({ mutate: () => {} }) }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), Capability: ({ children }: { children: unknown }) => children }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const catalog: ModelInfo[] = [
  { id: 'openai/gpt-5.4', name: 'GPT-5.4', provider: 'openai', context: 0, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-opus-4-1', name: 'Claude Opus 4.1', provider: 'anthropic', context: 0, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
]
const sess = (id: string, over: Partial<SessionSummary> = {}): SessionSummary =>
  ({
    id,
    name: id,
    title: `Title ${id}`,
    project: null,
    archived: false,
    parent: null,
    desk: null,
    kind: 'chat',
    owner: 'local',
    here: true,
    running: false,
    updated_at: '2026-12-01T00:00:00Z',
    ...over,
  }) as SessionSummary

const doc = { kind: 'note' as const, id: 'n1', title: 'Plan', meta: '' }
const calls: unknown[][] = []
let sessionsList: SessionSummary[] = []
let roots: Root[] = []

beforeEach(() => {
  calls.length = 0
  rpc.navigate.mockReset()
  sessionsList = [sess('s1', { title: 'Plan chat' }), sess('s2', { title: 'Other chat' })]
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, phase: 'legacy' }, info: { favorite_models: [], default_model: 'anthropic/claude-opus-4-1' } as never })
  useDrafts.setState({ pick: NO_PICK, settings: {} })
  useNoteChat.setState({ notes: {} })
  useSessions.setState({ sessions: {} })
  rpc.api = {
    list_sessions: async () => sessionsList,
    list_models: async () => catalog,
    load_session: () => new Promise(() => {}),
    set_model: async (s: string, id: string) => void calls.push(['set_model', s, id]),
    create_session: async (opts: unknown) => {
      calls.push(['create_session', opts])
      return { session: 's-new' }
    },
    rename_session: async (s: string, title: string) => void calls.push(['rename_session', s, title]),
    send_input: async (s: string, text: string, files: string[], mode: unknown, clientId: string) => {
      calls.push(['send_input', s, text, files, mode, clientId])
      return s
    },
    steer: async (s: string, text: string, clientId: string, files: string[]) => {
      calls.push(['steer', s, text, clientId, files])
      return null
    },
  }
})

afterEach(() => {
  for (const r of roots) act(() => r.unmount())
  roots = []
  document.body.innerHTML = ''
})

async function mount(props: { pinnedSession?: string | null } = {}) {
  const host = document.createElement('div')
  document.body.append(host)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const root = createRoot(host)
  roots.push(root)
  await act(async () =>
    root.render(
      createElement(
        QueryClientProvider,
        { client: qc },
        createElement(TooltipProvider, null, createElement(NoteChat, { note: 'n1', doc, ...props })),
      ),
    ),
  )
  const trigger = () => host.querySelector<HTMLButtonElement>('[data-model-slot] button')!
  const click = (el: Element | null) =>
    act(async () => {
      expect(el).not.toBeNull()
      ;(el as HTMLElement).click()
    })
  const pickModel = async (provider: string, id: string) => {
    await click(trigger())
    await click(document.querySelector(`[data-value="provider:${provider}"]`))
    await click(document.querySelector(`[data-value="model:${id}"]`))
  }
  return { host, trigger, click, pickModel }
}

test('#8: before its first message the note chat picks a model for the chat it will create (the draft pick)', async () => {
  useNoteChat.setState({ notes: { n1: { ...EMPTY, session: null } } })
  const p = await mount()
  await vi.waitFor(() => expect(p.trigger().textContent).toBe('Claude Opus 4.1'))
  await p.pickModel('openai', 'openai/gpt-5.4')
  expect(useDrafts.getState().pick).toEqual({ model: 'openai/gpt-5.4', effort: null })
  expect(calls).toEqual([])
  await vi.waitFor(() => expect(p.trigger().textContent).toBe('GPT-5.4'))
})

test('#8: with a session the note chat’s picker shows and switches that session’s model', async () => {
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1, model: 'anthropic/claude-opus-4-1', effort: null } as never } }))
  useNoteChat.setState({ notes: { n1: { ...EMPTY, session: 's1' } } })
  const p = await mount()
  await vi.waitFor(() => expect(p.trigger().textContent).toBe('Claude Opus 4.1'))
  await p.pickModel('openai', 'openai/gpt-5.4')
  expect(calls).toEqual([['set_model', 's1', 'openai/gpt-5.4']])
})

test('collapse and expand toggle between the floating dock and the compact glass pill', async () => {
  useNoteChat.setState({ notes: { n1: { open: true, session: 's1' } } })
  const p = await mount()

  expect(p.host.querySelector('[data-note-composer]')).not.toBeNull()
  expect(p.host.querySelector('[data-note-composer-collapsed]')).toBeNull()

  await p.click(p.host.querySelector('button[aria-label="Collapse composer"]'))
  expect(useNoteChat.getState().notes.n1?.open).toBe(false)
  expect(p.host.querySelector('[data-note-composer]')).toBeNull()
  const pill = p.host.querySelector('[data-note-composer-collapsed]')
  expect(pill).not.toBeNull()
  await vi.waitFor(() => expect(pill?.textContent).toContain('Plan chat'))

  await p.click(p.host.querySelector('button[aria-label="Expand composer"]'))
  expect(useNoteChat.getState().notes.n1?.open).toBe(true)
  expect(p.host.querySelector('[data-note-composer]')).not.toBeNull()
  expect(p.host.querySelector('[data-note-composer-collapsed]')).toBeNull()
})

test('theuth:note-ask expands a collapsed dock and focuses its textarea', async () => {
  useNoteChat.setState({ notes: { n1: { open: false, session: null } } })
  const p = await mount()
  expect(p.host.querySelector('[data-note-composer-collapsed]')).not.toBeNull()

  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:note-ask', { detail: { note: 'n1' } }))
  })

  expect(useNoteChat.getState().notes.n1?.open).toBe(true)
  const ta = p.host.querySelector<HTMLTextAreaElement>('[data-note-composer] textarea')
  expect(ta).not.toBeNull()
  expect(document.activeElement).toBe(ta)
})

test('first send creates a session with the draft pick, renames it to the note title, binds it, and does not navigate away', async () => {
  useDrafts.setState({ pick: { model: 'openai/gpt-5.4', effort: 'high' }, settings: {} })
  useNoteChat.setState({ notes: { n1: { open: true, session: null } } })
  const p = await mount()

  await p.click(p.host.querySelector('button[aria-label="Send"]'))

  await vi.waitFor(() => expect(calls.some((c) => c[0] === 'send_input')).toBe(true))
  expect(calls.find((c) => c[0] === 'create_session')?.[1]).toMatchObject({
    retention: 'durable',
    model: 'openai/gpt-5.4',
    effort: 'high',
  })
  expect(calls.find((c) => c[0] === 'rename_session')).toEqual(['rename_session', 's-new', 'Plan'])
  expect(useNoteChat.getState().notes.n1?.session).toBe('s-new')
  expect(useDrafts.getState().pick).toEqual(NO_PICK)
  expect(rpc.navigate).not.toHaveBeenCalled()
})

test('pinned meeting session locks the session chip so New/switch are not offered', async () => {
  sessionsList = [sess('m-sess', { title: 'Weekly Sync' }), sess('s2', { title: 'Other chat' })]
  useNoteChat.setState({ notes: { n1: { open: true, session: 'm-sess' } } })
  const p = await mount({ pinnedSession: 'm-sess' })

  await vi.waitFor(() => expect(p.host.querySelector('button[aria-label="Session: Weekly Sync"]')).not.toBeNull())
  await p.click(p.host.querySelector('button[aria-label="Session: Weekly Sync"]'))

  const list = document.querySelector('ul[aria-label="Sessions"]')
  expect(list?.textContent).toContain('Open in chat')
  expect(list?.textContent).not.toContain('New session')
  expect(list?.textContent).not.toContain('Other chat')
})

test('clears a stale or archived session remembered on the note', async () => {
  sessionsList = [sess('s-archived', { archived: true })]
  useNoteChat.setState({ notes: { n1: { open: true, session: 's-archived' } } })
  await mount()
  await vi.waitFor(() => expect(useNoteChat.getState().notes.n1?.session).toBeNull())
})
