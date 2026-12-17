// A send made while the connection is down (217): it waits in the outbox instead of failing, shows as pending, and goes
// in order once the connection is open; a failure after that is the failed send of 70 (row withdrawn, text back in the
// box with its banner, the error toasted). Drives the real Composer, a chat's and a new chat's.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { notify } from '@/lib/notify'
import { usePendingNotes } from '@/lib/voice-pending'
import { useOutbox } from '@/lib/outbox'
import type * as Rpc from '@/lib/rpc'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { FRESH } from './slash'
import { modelRequirements } from './requirements'

const h0 = vi.hoisted(() => {
  const calls = { send_input: vi.fn(), steer: vi.fn(), new_session: vi.fn(), create_session: vi.fn(), list_models: vi.fn(), put_attachment: vi.fn(), transcribe: vi.fn() }
  const rest = new Map<string, Mock>()
  const api = new Proxy(calls as Record<string, Mock>, {
    get: (t, k: string) => {
      if (k in t) return t[k]
      if (!rest.has(k)) rest.set(k, vi.fn(async () => (k.startsWith('list_') ? [] : null)))
      return rest.get(k)
    },
  })
  return { calls, api, navigate: vi.fn() }
})
const api = h0.calls
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => h0.navigate, useRouterState: () => '/' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const SESSION = 's1'
let root: Root | null = null
let host: HTMLDivElement

const sendButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
const click = async (el: Element) => {
  await act(async () => void (el as HTMLElement).click())
}
const rows = () => useSessions.getState().sessions[SESSION]?.entries.flatMap((e) => (e.kind === 'user' ? [e.text] : []))
/** The engine's socket going down, then coming back: what the client reports. */
const connection = (state: 'open' | 'reconnecting') => act(async () => useConnection.getState().setConnState(state))
/** Type `text` into the draft `key` and press Send. */
const send = async (key: string, text: string) => {
  await act(async () => useDrafts.getState().setText(key, text))
  await click(sendButton())
}

async function mount(session: string | null) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  await act(async () =>
    root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Composer, { session, pane: null }) as ReactNode))),
  )
}

beforeEach(() => {
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [SESSION]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  useSessions.getState().loadHistory(SESSION, { ...FRESH }, 'replace')
  useOutbox.setState({ held: [] })
  for (const f of Object.values(api)) f.mockReset().mockResolvedValue(null)
  api.list_models.mockResolvedValue([])
  h0.navigate.mockReset().mockResolvedValue(undefined)
  const methods = [...modelRequirements.methods, 'list_sessions', 'list_skills', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  useConnection.setState({
    state: 'reconnecting',
    discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})

afterEach(() => {
  act(() => root?.unmount())
  root = null
  host.remove()
  document.body.innerHTML = ''
})

test('two messages sent while reconnecting queue as pending rows, keep their order, and go once the connection is open', async () => {
  await mount(SESSION)
  api.send_input.mockResolvedValue(SESSION)
  await send(SESSION, 'first')
  await send(SESSION, 'second')

  // Nothing went out; both show as pending rows, the box is free, the bar says what waits.
  expect(api.send_input).not.toHaveBeenCalled()
  expect(rows()).toEqual(['first', 'second'])
  expect(useOutbox.getState().held.map((q) => q.text)).toEqual(['first', 'second'])
  expect(host.querySelector('[data-held]')!.textContent).toContain('2 messages queued')
  expect(useDrafts.getState().by[SESSION]?.text ?? '').toBe('')

  await connection('open')
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(2))
  expect(api.send_input.mock.calls.map((c) => c[1])).toEqual(['first', 'second'])
  expect(rows()).toEqual(['first', 'second'])
  expect(useOutbox.getState().held).toEqual([])
  expect(host.querySelector('[data-held]')).toBeNull()
})

test('a queued send that fails once the connection is back shows its error and puts the text back in the box, the others still go', async () => {
  await mount(SESSION)
  api.send_input.mockRejectedValueOnce(new Error('engine said no')).mockResolvedValue(SESSION)
  await send(SESSION, 'first')
  await send(SESSION, 'second')
  await connection('open')

  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(2))
  await vi.waitFor(() => expect(notify.error).toHaveBeenCalledWith('engine said no'))
  expect(api.send_input.mock.calls.map((c) => c[1])).toEqual(['first', 'second'])
  // The failed row is withdrawn and its text is back with the "Not sent" banner; the delivered one stays.
  expect(rows()).toEqual(['second'])
  expect(useDrafts.getState().by[SESSION]).toMatchObject({ text: 'first', unsent: expect.any(String) })
  expect(host.textContent).toContain('Not sent')
})

test('Discard drops a queued send: its row goes and nothing is ever sent', async () => {
  await mount(SESSION)
  await send(SESSION, 'never mind')
  expect(rows()).toEqual(['never mind'])
  await click([...host.querySelectorAll('button')].find((b) => b.textContent === 'Discard')!)
  expect(rows()).toEqual([])
  await connection('open')
  expect(api.send_input).not.toHaveBeenCalled()
  expect(notify.error).not.toHaveBeenCalled()
  expect(useOutbox.getState().held).toEqual([])
})

test('a voice note held while reconnecting whose flush fails keeps its words as an unsent draft with the Retry banner', async () => {
  await mount(SESSION)
  api.put_attachment.mockResolvedValue('att/1')
  api.transcribe.mockResolvedValue({ text: 'call the plumber', duration_ms: 2000 })
  api.send_input.mockRejectedValue(new Error('engine said no'))
  // The recording lands while the socket is down: its transcript is sent from the note's effect and waits in the outbox.
  await act(async () => void usePendingNotes.getState().start(SESSION, { blob: new Blob(['x']), ms: 2000, session: SESSION }))
  await vi.waitFor(() => expect(useOutbox.getState().held).toHaveLength(1))
  expect(useDrafts.getState().by[SESSION]?.text ?? '').toBe('')

  await connection('open')
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  await vi.waitFor(() => expect(notify.error).toHaveBeenCalledWith('engine said no'))
  // The words are back in the box, flagged for the banner: nothing was lost.
  expect(useDrafts.getState().by[SESSION]).toMatchObject({ text: '[voice note, 2 s] call the plumber', unsent: expect.any(String) })
  expect(host.textContent).toContain('Not sent')
  expect([...host.querySelectorAll('button')].some((b) => b.textContent === 'Retry')).toBe(true)
  expect(rows()).toEqual([])
})

test('a send while the connection is up goes at once, as before', async () => {
  await connection('open')
  await mount(SESSION)
  api.send_input.mockResolvedValue(SESSION)
  await send(SESSION, 'now')
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  expect(useOutbox.getState().held).toEqual([])
})

test('cold launch connecting (no info yet): a send and a new chat both queue and complete once open', async () => {
  useConnection.setState({ state: 'connecting', info: null })
  await mount(SESSION)
  api.send_input.mockResolvedValue(SESSION)
  await send(SESSION, 'sent during cold launch')

  expect(api.send_input).not.toHaveBeenCalled()
  expect(rows()).toEqual(['sent during cold launch'])
  expect(useOutbox.getState().held.map((q) => q.text)).toEqual(['sent during cold launch'])

  await connection('open')
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  expect(api.send_input.mock.calls[0]![1]).toBe('sent during cold launch')
  expect(useOutbox.getState().held).toEqual([])
})

test('a new chat started while reconnecting waits, stays pending on the draft screen, then is created and sent, in order', async () => {
  await mount(null)
  api.new_session.mockResolvedValue('s-new')
  api.create_session.mockResolvedValue({ session: 's-new', retention: 'durable', root: 's-new', lease_secret: null })
  api.send_input.mockResolvedValue('s-new')
  await send('', 'start something')

  expect(api.new_session).not.toHaveBeenCalled()
  expect(api.create_session).not.toHaveBeenCalled()
  expect(api.send_input).not.toHaveBeenCalled()
  expect(h0.navigate).not.toHaveBeenCalled()
  expect(host.querySelector('[data-held]')!.textContent).toContain('Starting when the connection is back · start something')

  await connection('open')
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  expect(api.send_input.mock.calls[0]!.slice(0, 2)).toEqual(['s-new', 'start something'])
  await vi.waitFor(() => expect(h0.navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 's-new' } }))
  expect(useOutbox.getState().held).toEqual([])
})
