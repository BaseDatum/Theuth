import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { flush } from '@/components/settings/link-test-kit'
import { buttonByText, click } from '@/components/profiles/test-kit'
import type { ContactMail } from '@/rpc/bindings/method.a2a.output'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { ContactMailScreen } from './ContactMailScreen'
import { handText, mailOf, sentLine } from './contact-mail'

notifyManager.setScheduler(queueMicrotask)
vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
const api = vi.hoisted(() => ({
  contact_mail_list: vi.fn(),
  contact_mail_dismiss: vi.fn(),
  contact_file_export: vi.fn(),
  contact_send: vi.fn(),
  create_session: vi.fn(),
  rename_session: vi.fn(),
  send_input: vi.fn(),
}))
const dialog = vi.hoisted(() => ({ save: vi.fn(), open: vi.fn() }))
vi.mock('@tauri-apps/plugin-dialog', () => dialog)
vi.mock('@/lib/open-path', () => ({ openPath: vi.fn(async () => undefined) }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
window.HTMLElement.prototype.scrollIntoView = () => {}
window.scrollTo = () => {}

const mail: ContactMail = {
  id: 'm1',
  holder: 'eid-b',
  contact: 'maya',
  machine: 'studio',
  text: 'the plan, as promised',
  state: 'open',
  created_ms: 1,
  files: [
    {
      id: 'f1',
      holder: 'eid-b',
      state: { direction: 'in', state: 'received' },
      exchange: '00000000-0000-0000-0000-000000000000',
      contact_id: 'c1',
      contact: 'maya',
      name: 'plan.pdf',
      media_type: 'application/pdf',
      size: 50_009,
      blake3: null,
      done: 50_009,
      error: null,
      path: '/data/files/received/maya/plan.pdf',
      machine: 'b',
      deadline: '2026-12-24T00:00:00Z',
    },
  ],
} as unknown as ContactMail

const item = {
  id: 'contact_mail:maya:m1',
  kind: 'contact_mail',
  title: 'maya (studio) sent you a message and a file',
  detail: 'the plan, as promised · plan.pdf',
  at_ms: 1,
  params: { contact: 'maya', holder: 'eid-b', mail: 'm1' },
} as unknown as AttentionItem

let root: Root | undefined
let host: HTMLElement

beforeEach(() => {
  api.contact_mail_list.mockResolvedValue([mail])
  api.contact_mail_dismiss.mockResolvedValue(null)
  api.contact_file_export.mockImplementation(async (_h: string, _id: string, dest: string) => dest)
  api.contact_send.mockResolvedValue({ state: 'consumed', files: [] })
  api.create_session.mockResolvedValue({ session: 's-new' })
  api.rename_session.mockResolvedValue(null)
  api.send_input.mockResolvedValue(null)
  dialog.save.mockResolvedValue('/Users/me/Desktop/plan.pdf')
})
afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  vi.clearAllMocks()
})

async function mount() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const top = createRootRoute()
  const screen = createRoute({ getParentRoute: () => top, path: '/attention/$id', component: () => h(ContactMailScreen, { item }) })
  const chat = createRoute({ getParentRoute: () => top, path: '/c/$session', component: () => h('p', null, 'chat') })
  const router = createRouter({ routeTree: top.addChildren([screen, chat]), history: createMemoryHistory({ initialEntries: [`/attention/${item.id}`] }) })
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(RouterProvider, { router }))))
  await flush()
  return router
}

const setText = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!

test('a drop shows its message and file with Open, Save as…, Reply, Hand to agent and Done', async () => {
  await mount()
  expect(host.textContent).toContain('the plan, as promised')
  expect(host.textContent).toContain('plan.pdf')
  for (const label of ['Open', 'Save as…', 'Reply', 'Hand to agent', 'Done']) expect(buttonByText(host, label), label).toBeDefined()

  await click(buttonByText(host, 'Save as…')!)
  await flush()
  expect(api.contact_file_export).toHaveBeenCalledWith('eid-b', 'f1', '/Users/me/Desktop/plan.pdf')

  await click(buttonByText(host, 'Done')!)
  await flush()
  expect(api.contact_mail_dismiss).toHaveBeenCalledWith('m1')
})

test('Hand to agent starts one chat with the message and the saved file attached', async () => {
  const router = await mount()
  await click(buttonByText(host, 'Hand to agent')!)
  await flush()
  expect(api.create_session).toHaveBeenCalledTimes(1)
  expect(api.rename_session).toHaveBeenCalledWith('s-new', 'From maya')
  const [session, text, files] = api.send_input.mock.calls[0]
  expect(session).toBe('s-new')
  expect(text).toBe(handText(mail))
  expect(text).toContain('the plan, as promised')
  expect(files).toEqual(['/data/files/received/maya/plan.pdf'])
  expect(router.state.location.pathname).toBe('/c/s-new')
})

test('Reply composes a drop with text and files back into the contact Inbox through contact_send', async () => {
  dialog.open.mockResolvedValue(['/Users/me/answer.pdf'])
  await mount()
  await click(buttonByText(host, 'Reply')!)
  const box = host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!
  await act(async () => {
    setText.call(box, 'thanks, got it')
    box.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await click(buttonByText(host, 'Attach files')!)
  await flush()
  expect(host.textContent).toContain('answer.pdf')
  await click([...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Send')!)
  await flush()
  expect(api.contact_send).toHaveBeenCalledWith('maya', 'thanks, got it', ['/Users/me/answer.pdf'])
  expect(host.querySelector('textarea[aria-label="Message"]')).toBeNull()
})

test('an item names its drop; the compose line says delivered or held', () => {
  expect(mailOf(item)).toEqual({ contact: 'maya', holder: 'eid-b', mail: 'm1' })
  expect(mailOf({ id: 'contact_mail:maya:m2', params: {} })).toEqual({ contact: 'maya', holder: '', mail: 'm2' })
  expect(mailOf({ id: 'contact_first:maya:~inbox', params: {} })).toBeNull()
  expect(sentLine('maya', { state: 'consumed', files: [] })).toBe("Message delivered to maya's Inbox")
  expect(sentLine('maya', { state: 'held', files: mail.files })).toBe('Message and 1 file waiting for maya to allow you (first contact)')
})
