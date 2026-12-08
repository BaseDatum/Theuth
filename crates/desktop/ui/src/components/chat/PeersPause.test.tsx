import '../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useToolRuns } from '@/lib/tool-runs'
import type { PauseAll } from '@/store/pause-all'
import { DisclosureScope } from './disclosure'
import { MessagePeer, useAnswerDrafts } from './MessagePeer'
import { Peers } from './Peers'

notifyManager.setScheduler(queueMicrotask)

// The two owner answer boxes (the chat's peer card, Settings › Peers) while the master kill switch is thrown: the engine
// holds an owner's answer to a peer request, so each box carries the switch's banner, and nothing in it is disabled.
// Mocked engine only (`pause_all_get` for the switch, the peer methods for the boxes); nothing reaches a real one.
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn(), Link: ({ children }: { children: unknown }) => children }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { message: vi.fn(), error: vi.fn() }) }))
const peerApi = vi.hoisted(() => ({}) as Record<string, ReturnType<typeof vi.fn>>)
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => peerApi }))

const IDLE: PauseAll = { paused: false, since_ms: null, set_by: null }
const PAUSED: PauseAll = { paused: true, since_ms: new Date(2026, 11, 6, 14, 59).getTime(), set_by: '333' }
const engine = { state: IDLE }
const pauseApi = { pause_all_get: vi.fn(async () => engine.state), pause_all_set: vi.fn() } as unknown as Api

const METHODS = ['pause_all_get', 'pause_all_set', 'list_peers', 'list_peer_messages', 'peer_message', 'answer_peer_request']
function discovery(): Discovery {
  const document = {
    openrpc: '1.3.2',
    info: { title: 'theuth', version: '2.33.5' },
    methods: METHODS.map((name) => ({ name, params: [], result: { schema: {}, 'x-theuth-receiverSchema': {} } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  } as unknown as DiscoveryDocument
  return {
    phase: 'ready',
    capabilities: { serverVersion: '2.33.5', protocolVersion: { major: 1, minor: 0 }, schemaHash: '0'.repeat(64), plugins: [] },
    document,
    unavailable: new Set(),
  }
}

const SESSION = 'recipient'
const ORIGIN = { id: 'request', from: 'session:sender', reply_to: null, scope: null, contact_mode: null }
const RECORD = {
  receipt: { id: ORIGIN.id, to: 'session:recipient', state: 'delivered', reply_to: null, reply: null, error: null, task_id: null, answered_by: null },
  session: SESSION,
  from: ORIGIN.from,
  text: 'Please review this change',
  request_scope: null,
  created_at: '2026-09-18T00:00:00Z',
}

const st = scope('local')
const roots: { root: Root; host: HTMLElement }[] = []

/** `answerSide`: the request is one this chat owes an answer to (`awaiting_answer`) or one it waits on (`awaiting_reply`). */
const serve = (answerSide: boolean) => {
  peerApi.list_peer_messages = vi.fn(async () => ({
    messages: [RECORD],
    awaiting_answer: answerSide ? [ORIGIN.id] : [],
    awaiting_reply: answerSide ? [] : [ORIGIN.id],
    cursor: null,
  }))
}

beforeEach(() => {
  engine.state = IDLE
  vi.mocked(pauseApi.pause_all_get).mockClear()
  for (const k of Object.keys(peerApi)) delete peerApi[k]
  peerApi.list_peers = vi.fn(async () => ({ peers: [], cursor: null, partial: [] }))
  peerApi.peer_message = vi.fn(async () => RECORD)
  peerApi.answer_peer_request = vi.fn(async () => ({ ...RECORD.receipt, state: 'replied' }))
  serve(true)
  useToolRuns.setState({ disclosed: {} })
  useAnswerDrafts.setState({}, true)
  st.pauseAll.setState({ paused: false, sinceMs: null, setBy: null, pending: false, error: null, missing: false, unknown: false, retrying: false })
  st.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: null, api: pauseApi, client: { generation: 1, retryNow: vi.fn() } as unknown as RpcClient, discovery: discovery() })
})
afterEach(() => {
  for (const { root, host } of roots.splice(0)) {
    act(() => root.unmount())
    host.remove()
  }
  document.body.innerHTML = ''
})

async function mount(el: ReactElement) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  roots.push({ root, host })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, el)))
  await act(async () => void (await new Promise((r) => setTimeout(r, 0))))
  return host
}
const click = (el: Element | null | undefined) => act(async () => void (el as HTMLElement).click())
const banners = () => document.querySelectorAll('[data-pause-all-banner]')
const button = (name: string) => [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === name) ?? null

/** The chat's peer card, its answer box opened as a user does. */
async function chatBox() {
  await mount(h(DisclosureScope, { value: 'p1' }, h(MessagePeer, { session: SESSION, origin: ORIGIN, from: 'sender', text: RECORD.text })))
  await click(button('Answer as this chat'))
  expect(document.querySelector('textarea[aria-label^="Answer request"]')).not.toBeNull()
}
const settingsBox = () => mount(h(Peers, { session: SESSION, focus: null }))
const answerBox = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label^="Answer request"]')!

for (const [name, open, submit] of [
  ['the chat peer card', chatBox, 'Send answer'],
  ['the Settings peer request row (answer side)', settingsBox, 'Answer as this chat'],
] as const) {
  test(`${name}: the answer box carries the paused banner above its textarea while paused, and none while running`, async () => {
    await open()
    expect(banners()).toHaveLength(0)
    await act(async () => void st.pauseAll.setState({ paused: true, sinceMs: PAUSED.since_ms, setBy: PAUSED.set_by }))
    expect(banners()).toHaveLength(1)
    expect(banners()[0]!.textContent).toContain('Automation paused')
    expect(banners()[0]!.closest('form')).toBe(answerBox().closest('form'))
    expect(banners()[0]!.compareDocumentPosition(answerBox()) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    await act(async () => void st.pauseAll.setState({ paused: false, sinceMs: null, setBy: null }))
    expect(banners()).toHaveLength(0)
  })

  test(`${name}: paused, Send stays enabled and still calls answer_peer_request`, async () => {
    engine.state = PAUSED
    await open()
    await act(async () => void st.pauseAll.setState({ paused: true, sinceMs: PAUSED.since_ms, setBy: PAUSED.set_by }))
    expect(banners()).toHaveLength(1)
    const box = answerBox()
    expect(box.disabled).toBe(false)
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(box, 'Go ahead')
      box.dispatchEvent(new window.Event('input', { bubbles: true }))
    })
    const send = button(submit)!
    expect(send.hasAttribute('disabled')).toBe(false)
    await click(send)
    expect(peerApi.answer_peer_request).toHaveBeenCalledExactlyOnceWith(SESSION, ORIGIN.id, 'Go ahead')
  })
}

test('the Settings row on the resolve side (a different call) shows no banner even while paused', async () => {
  serve(false)
  await settingsBox()
  await act(async () => void st.pauseAll.setState({ paused: true, sinceMs: PAUSED.since_ms, setBy: PAUSED.set_by }))
  expect(document.querySelector('textarea[aria-label^="Resolve this chat"]')).not.toBeNull()
  expect(button('Resolve wait')).not.toBeNull()
  expect(banners()).toHaveLength(0)
})
